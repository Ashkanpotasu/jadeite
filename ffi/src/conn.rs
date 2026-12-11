//! Połączenie JDBC po stronie Rusta: tryb autocommit, transakcje, izolacja, tylko do odczytu.
//!
//! Zachowanie jak w PostgreSQL przy domyślnym READ COMMITTED: w transakcji (`setAutoCommit(false)`)
//! każdy odczyt bierze świeży snapshot, a transakcja pisząca zaczyna się dopiero przy pierwszej
//! zmianie danych (pisarz jest jeden, więc transakcja, która tylko czyta, nikogo nie blokuje).
//! SERIALIZABLE i REPEATABLE READ: pisarz od pierwszej instrukcji (jeden pisarz naraz = pełna
//! serializowalność), a w transakcji tylko do odczytu – jeden snapshot na całą transakcję.
//! Po błędzie w transakcji kolejne instrukcje dają 25P02 aż do `rollback`, jak w PostgreSQL.
//!
//! Każde połączenie ma własną sesję (ustawienia `SET`). Transakcja JDBC to jeden blok ustawień sesji,
//! choć w READ COMMITTED składa się z wielu snapshotów i dopiero potem pisarza: rollback przywraca
//! wartości sprzed niej, `SET LOCAL` kończy się z nią.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use jadeite::{
    ColumnInfo, Db, Error, IndexInfo, Options, ReadTransaction, Row, RowLock, Rows, SessionHandle, StatementInfo, SyncMode, Transaction,
    Value,
};
use self_cell::self_cell;
use zeroize::Zeroizing;

use crate::wire::{In, sql_error};

type Tx<'a> = Option<Transaction<'a>>;
type RowsOf<'a> = Rows<'a>;

self_cell!(
    /// Transakcja pisząca razem z bazą, od której pożycza (`Transaction<'db>` pożycza `&Db`).
    struct Writer {
        owner: Arc<Db>,
        #[not_covariant]
        dependent: Tx,
    }
);

self_cell!(
    /// Snapshot transakcji tylko do odczytu (REPEATABLE READ / SERIALIZABLE).
    struct Reader {
        owner: Arc<Db>,
        #[not_covariant]
        dependent: ReadTransaction,
    }
);

self_cell!(
    /// Wynik czytany na bieżąco z własnego snapshotu bazy.
    pub struct Streaming {
        owner: Arc<Db>,
        #[not_covariant]
        dependent: RowsOf,
    }
);

/// Otwarty wynik zapytania.
pub enum Cursor {
    Streaming(Streaming),
    /// Wynik policzony od razu (w transakcji piszącej albo zmiana z RETURNING).
    Ready(Rows<'static>),
    /// Wynik z transakcji tylko do odczytu, zebrany w całości.
    Buffered(std::vec::IntoIter<Row>),
}

impl Cursor {
    pub fn next_row(&mut self) -> Option<Result<Row, Error>> {
        match self {
            Cursor::Streaming(s) => s.with_dependent_mut(|_, rows| rows.next()),
            Cursor::Ready(rows) => rows.next(),
            Cursor::Buffered(rows) => rows.next().map(Ok),
        }
    }
}

/// Wynik wykonania instrukcji.
pub enum Outcome {
    Count(u64),
    Rows(Vec<ColumnInfo>, Cursor),
}

/// Poziom izolacji (`Connection.setTransactionIsolation`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    /// Także READ UNCOMMITTED – PostgreSQL traktuje go tak samo.
    ReadCommitted,
    /// Także REPEATABLE READ.
    Serializable,
}

pub struct Conn {
    db: Arc<Db>,
    autocommit: bool,
    read_only: bool,
    isolation: Isolation,
    writer: Option<Writer>,
    reader: Option<Reader>,
    /// Błąd w transakcji – czekamy na rollback.
    failed: bool,
    /// Ustawienia sesji (`SET`) tego połączenia.
    session: SessionHandle,
    /// Otwarty blok ustawień transakcji JDBC (`setAutoCommit(false)`).
    block: bool,
}

impl Conn {
    pub fn new(db: Arc<Db>) -> Conn {
        Conn {
            db,
            autocommit: true,
            read_only: false,
            isolation: Isolation::ReadCommitted,
            writer: None,
            reader: None,
            failed: false,
            session: SessionHandle::default(),
            block: false,
        }
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    /// Baza dla długich operacji (kopia zapasowa) wykonywanych bez blokady połączenia.
    pub fn db_arc(&self) -> Arc<Db> {
        self.db.clone()
    }

    /// Czy trwa transakcja (jest pisarz, snapshot albo błąd czekający na rollback).
    pub fn in_transaction(&self) -> bool {
        self.writer.is_some() || self.reader.is_some() || self.failed
    }

    pub fn execute(&mut self, sql: &str, params: &[Value]) -> Result<Outcome, Error> {
        if self.failed {
            return Err(sql_error("25P02", "current transaction is aborted, commands ignored until end of transaction block"));
        }
        let result = self.run(sql, params);
        if result.is_err() && !self.autocommit {
            self.failed = true;
            self.end();
        }
        result
    }

    fn run(&mut self, sql: &str, params: &[Value]) -> Result<Outcome, Error> {
        let info = self.db.describe(sql)?;
        if !self.autocommit && !self.block {
            self.db.attach(&self.session).open_block();
            self.block = true;
        }
        if info.session {
            return self.session_command(sql, params, info);
        }
        if let Some(w) = &mut self.writer {
            return w.with_dependent_mut(|_, tx| {
                let tx = tx.as_mut().ok_or(Error::TransactionAborted)?;
                if info.returns_rows {
                    let rows = tx.query(sql, params)?;
                    Ok(Outcome::Rows(rows.columns().to_vec(), Cursor::Ready(rows)))
                } else {
                    Ok(Outcome::Count(tx.execute(sql, params)?))
                }
            });
        }
        if info.writes && self.read_only {
            let verb = match info.lock {
                Some(l) => format!("SELECT {}", l.clause),
                None => sql.split_whitespace().next().unwrap_or("").to_uppercase(),
            };
            return Err(sql_error("25006", format!("cannot execute {verb} in a read-only transaction")));
        }
        if let Some(r) = &self.reader {
            return r.with_dependent(|_, r| buffered(r.query(sql, params)?));
        }
        if !self.autocommit && self.isolation == Isolation::Serializable {
            if self.read_only {
                let reader = Reader::new(self.db.clone(), |db| db.attach(&self.session).read());
                let result = reader.with_dependent(|_, r| buffered(r.query(sql, params)?));
                self.reader = Some(reader);
                return result;
            }
            self.begin(info.lock)?;
            return self.run(sql, params);
        }
        if !self.autocommit && info.writes {
            // także SELECT ... FOR UPDATE: blokadą jest pisarz trzymany do końca transakcji
            self.begin(info.lock)?;
            return self.run(sql, params);
        }
        if info.returns_rows {
            // także zmiana z RETURNING w autocommit: `Db::query` wykonuje ją od razu jako osobną transakcję
            return self.stream(sql, params);
        }
        Ok(Outcome::Count(self.db.attach(&self.session).execute(sql, params)?))
    }

    fn stream(&self, sql: &str, params: &[Value]) -> Result<Outcome, Error> {
        let rows = Streaming::try_new(self.db.clone(), |db| db.attach(&self.session).query(sql, params))?;
        let columns = rows.with_dependent(|_, r| r.columns().to_vec());
        Ok(Outcome::Rows(columns, Cursor::Streaming(rows)))
    }

    /// `SET`, `RESET`, `SHOW`: zawsze przez sesję – w transakcji JDBC trafiają do jej bloku,
    /// także gdy trwa pisarz albo snapshot tylko do odczytu (PostgreSQL pozwala na `SET` w takiej transakcji).
    fn session_command(&self, sql: &str, params: &[Value], info: StatementInfo) -> Result<Outcome, Error> {
        if info.returns_rows {
            return self.stream(sql, params);
        }
        Ok(Outcome::Count(self.db.attach(&self.session).execute(sql, params)?))
    }

    /// Indeksy widziane przez to połączenie: w transakcji piszącej razem z jej zmianami schematu.
    pub fn indexes(&mut self) -> Result<Vec<IndexInfo>, Error> {
        if self.failed {
            return Err(sql_error("25P02", "current transaction is aborted, commands ignored until end of transaction block"));
        }
        let result = if let Some(w) = &mut self.writer {
            w.with_dependent_mut(|_, tx| tx.as_mut().ok_or(Error::TransactionAborted)?.indexes())
        } else if let Some(r) = &self.reader {
            r.with_dependent(|_, r| r.indexes())
        } else {
            self.db.indexes()
        };
        if result.is_err() && !self.autocommit {
            self.failed = true;
            self.end();
        }
        result
    }

    fn begin(&mut self, lock: Option<RowLock>) -> Result<(), Error> {
        let writer = if lock.is_some_and(|l| l.nowait) {
            Writer::try_new(self.db.clone(), |db| db.attach(&self.session).try_begin().map(Some)).map_err(|e| match e {
                Error::Busy => sql_error("55P03", "could not obtain lock on row: another transaction is writing"),
                e => e,
            })?
        } else {
            Writer::try_new(self.db.clone(), |db| db.attach(&self.session).begin().map(Some))?
        };
        self.writer = Some(writer);
        Ok(())
    }

    /// Kończy transakcję bez zatwierdzania.
    fn end(&mut self) {
        self.writer = None; // Drop transakcji = rollback
        self.reader = None;
        self.close_block(false);
    }

    fn close_block(&mut self, commit: bool) {
        if self.block {
            self.db.attach(&self.session).close_block(commit);
            self.block = false;
        }
    }

    pub fn commit(&mut self) -> Result<(), Error> {
        if self.failed {
            self.failed = false;
            self.end();
            return Err(sql_error("25P02", "the transaction was aborted after an earlier error and has been rolled back"));
        }
        self.reader = None;
        let result = match self.writer.take() {
            Some(mut w) => w.with_dependent_mut(|_, tx| tx.take().map_or(Ok(()), Transaction::commit)),
            None => Ok(()),
        };
        self.close_block(result.is_ok());
        result
    }

    pub fn rollback(&mut self) {
        self.failed = false;
        self.end();
    }

    /// `setAutoCommit`: włączenie w trakcie transakcji ją zatwierdza (wymóg JDBC).
    pub fn set_autocommit(&mut self, on: bool) -> Result<(), Error> {
        if on && !self.autocommit {
            self.commit()?;
        }
        self.autocommit = on;
        Ok(())
    }

    pub fn set_read_only(&mut self, on: bool) -> Result<(), Error> {
        if on != self.read_only && self.in_transaction() {
            return Err(sql_error("25001", "cannot change the read-only mode in the middle of a transaction"));
        }
        self.read_only = on;
        Ok(())
    }

    pub fn set_isolation(&mut self, level: Isolation) -> Result<(), Error> {
        if level != self.isolation && self.in_transaction() {
            return Err(sql_error("25001", "cannot change the isolation level in the middle of a transaction"));
        }
        self.isolation = level;
        Ok(())
    }
}

fn buffered(rows: Rows<'_>) -> Result<Outcome, Error> {
    let columns = rows.columns().to_vec();
    let rows = rows.collect::<Result<Vec<_>, _>>()?;
    Ok(Outcome::Rows(columns, Cursor::Buffered(rows.into_iter())))
}

/// Ustawienia połączenia z adresu JDBC i `Properties` (klucze sprawdza sterownik w Javie).
pub struct Settings {
    pub options: Options,
    password: Option<Zeroizing<String>>,
    /// `keepAlive=true`: nazwana baza w pamięci żyje do końca procesu, nie do zamknięcia ostatniego połączenia.
    keep_alive: bool,
}

impl Settings {
    /// `[n u32][n × (klucz, wartość)]`.
    pub fn decode(buf: &[u8]) -> Result<Settings, Error> {
        let mut r = In::new(buf);
        let mut options = Options::default();
        let mut password = None;
        let mut keep_alive = false;
        for _ in 0..r.u32()? {
            let (key, value) = (r.str()?, r.str()?);
            let bad = || sql_error("22023", format!("invalid value for connection property {key}: \"{value}\""));
            match key {
                "password" if !value.is_empty() => password = Some(Zeroizing::new(value.to_string())),
                "password" => password = None,
                "cachePages" => options.cache_pages = value.parse().ok().filter(|&n| n > 0).ok_or_else(bad)?,
                "sync" => {
                    options.sync = match value.to_ascii_lowercase().as_str() {
                        "full" => SyncMode::Full,
                        "normal" => SyncMode::Normal,
                        _ => return Err(bad()),
                    }
                }
                "busyTimeout" => options.busy_timeout = Duration::from_millis(value.parse().map_err(|_| bad())?),
                "compression" => options.compression = value.parse().map_err(|_| bad())?,
                "walArchive" if !value.is_empty() => options.wal_archive = Some(value.into()),
                "walArchive" => options.wal_archive = None,
                "keepAlive" => keep_alive = value.parse().map_err(|_| bad())?,
                _ => return Err(sql_error("22023", format!("unknown connection property {key}"))),
            }
        }
        if !r.is_empty() {
            return Err(sql_error("08P01", "invalid message from the JDBC driver: trailing bytes"));
        }
        options.password = password.as_ref().map(|p| p.as_str().into());
        Ok(Settings { options, password, keep_alive })
    }
}

/// Bazy otwarte w tym procesie: wiele połączeń do jednego pliku dzieli jedną instancję `Db`
/// (plik jest zablokowany na wyłączność, drugie `Db::open` dałoby `Locked`). Tak samo połączenia
/// do nazwanej bazy w pamięci (`mem:nazwa`) – inaczej każde widziałoby własną, pustą bazę.
struct Open {
    db: Weak<Db>,
    password: Option<Zeroizing<String>>,
    /// Odwołanie trzymające bazę w pamięci przy życiu bez połączeń (`keepAlive=true`).
    keep: Option<Arc<Db>>,
}

#[derive(PartialEq, Eq, Hash)]
enum Key {
    File(PathBuf),
    Memory(String),
}

static OPEN: Mutex<Option<HashMap<Key, Open>>> = Mutex::new(None);

/// Przedrostek bazy w pamięci w adresie: `jdbc:jadeite:mem:nazwa` (bez nazwy – prywatna baza połączenia).
const MEMORY: &str = "mem:";

/// Ścieżka jako klucz rejestru: bezwzględna, bez `..` i dowiązań (plik może jeszcze nie istnieć).
fn file_key(path: &Path) -> Result<PathBuf, Error> {
    if let Ok(p) = path.canonicalize() {
        return Ok(p);
    }
    let name = path.file_name().ok_or_else(|| sql_error("08001", format!("invalid database path: {}", path.display())))?;
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.canonicalize()?,
        _ => std::env::current_dir()?,
    };
    Ok(parent.join(name))
}

/// Otwiera bazę z adresu JDBC (ścieżka pliku albo `mem:[nazwa]`) albo zwraca już otwartą w tym procesie.
pub fn open(path: &str, settings: Settings) -> Result<Arc<Db>, Error> {
    let invalid = |message: &str| Err(sql_error("22023", message));
    let key = match path.strip_prefix(MEMORY) {
        Some(name) => {
            if settings.password.is_some() {
                return invalid("an in-memory database cannot have a password");
            }
            if settings.options.wal_archive.is_some() {
                return invalid("an in-memory database cannot have a WAL archive");
            }
            if name.is_empty() {
                if settings.keep_alive {
                    return invalid("keepAlive needs a named in-memory database (jdbc:jadeite:mem:<name>)");
                }
                // prywatna baza tego połączenia: nikt inny jej nie znajdzie, znika razem z nim
                return Ok(Arc::new(Db::memory_with(settings.options)?));
            }
            Key::Memory(name.to_string())
        }
        None => {
            if settings.keep_alive {
                return invalid("keepAlive applies only to in-memory databases (jdbc:jadeite:mem:<name>)");
            }
            Key::File(file_key(Path::new(path))?)
        }
    };
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    let open = open.get_or_insert_with(HashMap::new);
    if let Some(o) = open.get_mut(&key)
        && let Some(db) = o.db.upgrade()
    {
        // to samo hasło co przy pierwszym otwarciu (inaczej każdy w procesie by je ominął)
        let same = o.password.as_ref().map(|p| p.as_bytes()) == settings.password.as_ref().map(|p| p.as_bytes());
        if !same {
            return Err(Error::WrongPassword);
        }
        if settings.keep_alive {
            o.keep = Some(db.clone());
        }
        return Ok(db);
    }
    let db = Arc::new(match &key {
        Key::File(path) => Db::open_with(path, settings.options)?,
        Key::Memory(_) => Db::memory_with(settings.options)?,
    });
    open.retain(|_, o| o.db.strong_count() > 0);
    let keep = settings.keep_alive.then(|| db.clone());
    open.insert(key, Open { db: Arc::downgrade(&db), password: settings.password, keep });
    Ok(db)
}

/// Porzuca odwołanie do bazy pod blokadą rejestru: gdy to ostatnie, `Db` zamyka plik, zanim
/// ktokolwiek spróbuje go otworzyć od nowa (inaczej mógłby trafić na jeszcze zablokowany plik).
pub fn release<T>(holder: T) {
    let _open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    drop(holder);
}

/// Zmienia hasło bazy i to zapamiętane w rejestrze (następne połączenia podają już nowe).
pub fn change_password(db: &Arc<Db>, new: &str) -> Result<(), Error> {
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    db.change_password(new)?;
    let entry = open.as_mut().and_then(|o| o.values_mut().find(|o| std::ptr::eq(o.db.as_ptr(), Arc::as_ptr(db))));
    if let Some(o) = entry {
        o.password = Some(Zeroizing::new(new.to_string()));
    }
    Ok(())
}
