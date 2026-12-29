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

use jadeite::__ffi::{Description, Loader, Prepared, RowLock, RowsEnums, RowsZone, SavepointCommand, SessionHandle, Settled, SettingsMark, check_interrupt, refuse_login};
use jadeite::{
    ColumnInfo, Db, Error, IndexInfo, Options, ReadTransaction, Row, Rows,
    StatementInfo, SyncMode, Transaction, Value,
};
use self_cell::self_cell;
use zeroize::Zeroizing;

use crate::wire::{In, Params, sql_error};

type Tx<'a> = Option<Transaction<'a>>;
type RowsOf<'a> = Rows<'a>;

/// Odwołanie do bazy z własnym licznikiem połączenia (`Arc<Link>`), klonowane dla każdego wyniku. Wspólny licznik bazy,
/// zmieniany przy każdym zapytaniu, spowalniałby wszystkie wątki naraz: jego linia pamięci krążyłaby między rdzeniami.
pub struct Link(Arc<Db>);

impl Drop for Link {
    /// Koniec połączenia: jego tabele tymczasowe znikają od razu, o ile nikt inny akurat nie pisze.
    fn drop(&mut self) {
        self.0.tidy();
    }
}

impl std::ops::Deref for Link {
    type Target = Db;

    fn deref(&self) -> &Db {
        &self.0
    }
}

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
        owner: Arc<Link>,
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
    Buffered(Vec<ColumnInfo>, std::vec::IntoIter<Row>, RowsZone, RowsEnums),
}

impl Cursor {
    pub fn next_row(&mut self) -> Option<Result<Row, Error>> {
        match self {
            Cursor::Streaming(s) => s.with_dependent_mut(|_, rows| rows.next()),
            Cursor::Ready(rows) => rows.next(),
            Cursor::Buffered(_, rows, _, _) => rows.next().map(Ok),
        }
    }

    /// Wynik zmiany z `RETURNING` w autocommit: transakcja jest już zatwierdzona, więc nie wolno zgłosić, że ją anulowano.
    pub fn is_committed(&self) -> bool {
        match self {
            Cursor::Streaming(s) => s.with_dependent(|_, rows| rows.is_ready()),
            Cursor::Ready(_) | Cursor::Buffered(..) => false,
        }
    }

    /// Strefa sesji, w której powstał wynik.
    pub fn zone(&self) -> RowsZone {
        match self {
            Cursor::Streaming(s) => s.with_dependent(|_, rows| rows.zone()),
            Cursor::Ready(rows) => rows.zone(),
            Cursor::Buffered(_, _, zone, _) => zone.clone(),
        }
    }

    /// Nazwy typów `ENUM` z chwili wykonania zapytania.
    pub fn enums(&self) -> RowsEnums {
        match self {
            Cursor::Streaming(s) => s.with_dependent(|_, rows| rows.enums()),
            Cursor::Ready(rows) => rows.enums(),
            Cursor::Buffered(_, _, _, enums) => enums.clone(),
        }
    }

    pub fn with_columns(&self, f: impl FnOnce(&[ColumnInfo])) {
        match self {
            Cursor::Streaming(s) => s.with_dependent(|_, rows| f(rows.columns())),
            Cursor::Ready(rows) => f(rows.columns()),
            Cursor::Buffered(columns, ..) => f(columns),
        }
    }
}

/// Wynik wykonania instrukcji.
pub enum Outcome {
    Count(u64),
    Rows(Cursor),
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
    /// Savepointy transakcji JDBC, od najstarszego.
    savepoints: Vec<Savepoint>,
    /// Licznik nazw savepointów w transakcji rdzenia (nazwy użytkownika mogą się powtarzać).
    next_savepoint: u64,
    /// Typy wartości, o których decyduje instrukcja ([`Params::open`]), zapamiętane dla ostatniej.
    settled: Settled,
    /// Opis ostatniej instrukcji: pochodzi wyłącznie z drzewa składni, więc ten sam tekst daje ten sam wynik.
    /// Sterownik wykonuje tę samą instrukcję tysiące razy (PreparedStatement) – bez szukania w pamięci instrukcji.
    described: Option<(Box<str>, StatementInfo, Option<Prepared>)>,
    /// Skrypt, którego kawałki właśnie przychodzą ([`Conn::import_start`]).
    import: Option<Box<Loader>>,
    /// Trwa wsad ([`Conn::set_batch`]).
    batch: bool,
    /// Ostatnie pole: pola znikają po kolei, a tabele tymczasowe da się usunąć dopiero po sesji ([`Link`]).
    db: Arc<Link>,
}

/// Savepoint połączenia. Utworzony przed pierwszym zapisem transakcji (READ COMMITTED bierze pisarza leniwie)
/// nie ma odpowiednika w transakcji rdzenia: powrót do niego porzuca całego pisarza.
struct Savepoint {
    name: String,
    /// Nazwa w transakcji rdzenia (`None` = sprzed pisarza).
    core: Option<String>,
    settings: SettingsMark,
}

/// Wynik `CALL`: wiersz z parametrami `OUT` albo nic.
fn called(rows: Option<jadeite::Rows<'static>>) -> Outcome {
    rows.map_or(Outcome::Count(0), |r| Outcome::Rows(Cursor::Ready(r)))
}

fn aborted() -> Error {
    sql_error("25P02", "current transaction is aborted, commands ignored until end of transaction block")
}

impl Conn {
    /// `server_dir`: katalog serwera, poza którym `BACKUP TO` nie może pisać.
    pub fn new(db: Arc<Db>, server_dir: Option<PathBuf>) -> Conn {
        let session = db.session().handle().clone();
        Conn::with_session(db, session, server_dir)
    }

    fn with_session(db: Arc<Db>, session: SessionHandle, server_dir: Option<PathBuf>) -> Conn {
        if let Some(dir) = server_dir {
            session.confine_to(dir);
        }
        Conn {
            db: Arc::new(Link(db)),
            autocommit: true,
            read_only: false,
            isolation: Isolation::ReadCommitted,
            writer: None,
            reader: None,
            failed: false,
            session,
            block: false,
            savepoints: Vec::new(),
            next_savepoint: 0,
            settled: Settled::default(),
            described: None,
            import: None,
            batch: false,
        }
    }

    /// W trakcie wczytywania skryptu połączenie nie przyjmuje niczego innego: trafiłoby między jego instrukcje.
    fn idle(&self) -> Result<(), Error> {
        if self.import.is_some() {
            return Err(sql_error("55006", "the connection is loading a script"));
        }
        Ok(())
    }

    /// Zaczyna wczytywanie skryptu: w autocommit we własnej transakcji, inaczej w bieżącej.
    pub fn import_start(&mut self, continue_on_error: bool) -> Result<(), Error> {
        self.idle()?;
        if self.failed {
            return Err(aborted());
        }
        if self.read_only {
            return Err(sql_error("25006", "cannot load a script in a read-only transaction"));
        }
        self.open_block();
        self.described = None;
        if self.writer.is_none() {
            self.begin_alone()?; // skrypt zmienia schemat i dużo danych
        }
        self.import = Some(Box::new(Loader::new(jadeite::ImportOptions::default().continue_on_error(continue_on_error))));
        Ok(())
    }

    /// Kolejny kawałek skryptu, a z `last` także jego koniec (w autocommit z zatwierdzeniem). Błąd kończy wczytywanie.
    pub fn import_data(&mut self, data: &[u8], last: bool) -> Result<Option<jadeite::Imported>, Error> {
        let mut loader = self.import.take().ok_or_else(|| sql_error("55000", "no script is being loaded"))?;
        let result = match &mut self.writer {
            Some(w) => w.with_dependent_mut(|_, tx| {
                let tx = tx.as_mut().ok_or(Error::TransactionAborted)?;
                loader.feed(tx, data)?;
                if last { loader.finish(tx).map(Some) } else { Ok(None) }
            }),
            None => Err(Error::TransactionAborted),
        };
        match result {
            Ok(None) => self.import = Some(loader),
            Ok(Some(_)) if self.autocommit => self.commit()?,
            Ok(Some(_)) => {}
            Err(_) => self.import_failed(),
        }
        result
    }

    /// Porzuca skrypt; w transakcji JDBC działa to jak błąd instrukcji.
    pub fn import_abort(&mut self) {
        if self.import.take().is_some() {
            self.import_failed();
        }
    }

    fn import_failed(&mut self) {
        if self.autocommit {
            self.writer = None;
        } else if let Some(w) = &mut self.writer {
            w.with_dependent_mut(|_, tx| tx.as_mut().map(Transaction::abort));
        }
        self.on_error();
    }

    /// [`Db::describe`] z pamięcią ostatniego tekstu i przygotowanej instrukcji (klon opisu to kilka liczb i flag).
    fn describe_cached(&mut self, sql: &str) -> Result<StatementInfo, Error> {
        if let Some((cached, info, _)) = &self.described
            && cached.as_ref() == sql
            && !(((!self.autocommit && self.writer.is_none()) || self.read_only) && info.returns_rows && !info.writes)
        {
            return Ok(info.clone());
        }
        let info = self.db.describe(sql)?;
        self.described = Some((sql.into(), info.clone(), None));
        Ok(info)
    }

    /// Baza dla długich operacji (kopia zapasowa) wykonywanych bez blokady połączenia.
    pub fn db_arc(&self) -> Arc<Db> {
        self.db.0.clone()
    }

    /// Baza dla czynności, którą wolno wykonać tylko administratorowi (`what` jak w SQL).
    pub fn administered(&self, what: &str) -> Result<Arc<Db>, Error> {
        self.db.attach(&self.session).check_superuser(what)?;
        Ok(self.db_arc())
    }

    /// Czy baza jest szyfrowana.
    pub fn is_encrypted(&self) -> bool {
        self.db.is_encrypted()
    }

    /// Nazwa roli, do której należy sesja.
    pub fn user(&self) -> Result<String, Error> {
        let row = self.db.attach(&self.session).query("SELECT session_user", &[])?.next().transpose()?;
        Ok(row.and_then(|r| r[0].as_str().map(String::from)).unwrap_or_default())
    }

    /// Czy trwa transakcja (jest pisarz, snapshot, savepoint albo błąd czekający na rollback). Savepoint sprzed
    /// pisarza w READ COMMITTED blokuje zmianę izolacji: w SERIALIZABLE każdy savepoint musi mieć odpowiednik w rdzeniu.
    pub fn in_transaction(&self) -> bool {
        self.writer.is_some() || self.reader.is_some() || self.failed || !self.savepoints.is_empty() || self.session.holds_locks()
    }

    pub fn execute(&mut self, sql: &str, params: Params) -> Result<Outcome, Error> {
        self.idle()?;
        if self.autocommit {
            self.writer = None; // został tylko po panice w trakcie wczytywania skryptu
        }
        let result = self.settle(sql, params).and_then(|(params, text)| self.run(text.as_deref().unwrap_or(sql), &params));
        if result.is_err() {
            self.on_error();
        }
        result
    }

    /// Początek i koniec wsadu JDBC: przy `concurrentWrites` pisarz zostaje przy transakcji na cały wsad, a nie na jeden wiersz.
    pub fn set_batch(&mut self, on: bool) {
        self.batch = on;
        if let Some(w) = &mut self.writer {
            w.with_dependent_mut(|_, tx| match tx {
                Some(tx) if on => tx.start_batch(),
                Some(tx) => tx.end_batch(),
                None => {}
            });
        }
    }

    /// Wykonuje pojedynczy wiersz wsadu JDBC, używając zapamiętanego `Prepared` w ramach jednej transakcji piszącej.
    pub fn execute_batch_row(&mut self, sql: &str, params: &mut Params, cache: &mut Option<Prepared>) -> Result<Outcome, Error> {
        if !params.open.is_empty() || self.failed || self.writer.is_none() || self.import.is_some() {
            *cache = None;
            let owned = Params { values: std::mem::take(&mut params.values), open: std::mem::take(&mut params.open) };
            return self.execute(sql, owned);
        }
        if cache.is_none() {
            let result = (|| -> Result<Option<Outcome>, Error> {
                check_interrupt()?;
                let Some(w) = &mut self.writer else { return Ok(None) };
                w.with_dependent_mut(|_, tx| {
                    let tx = tx.as_mut().ok_or(Error::TransactionAborted)?;
                    let Some(p) = tx.prepare_for_batch(sql, &params.values)? else { return Ok(None) };
                    let count = tx.execute_prepared(&p, sql, &params.values)?;
                    *cache = Some(p);
                    Ok(Some(Outcome::Count(count)))
                })
            })();
            match result {
                Ok(Some(out)) => return Ok(out),
                Ok(None) => {
                    let owned = Params { values: std::mem::take(&mut params.values), open: std::mem::take(&mut params.open) };
                    return self.execute(sql, owned);
                }
                Err(e) => {
                    self.on_error();
                    return Err(e);
                }
            }
        }
        let result = (|| -> Result<Outcome, Error> {
            check_interrupt()?;
            let p = cache.as_ref().unwrap();
            let w = self.writer.as_mut().unwrap();
            w.with_dependent_mut(|_, tx| {
                let tx = tx.as_mut().ok_or(Error::TransactionAborted)?;
                Ok(Outcome::Count(tx.execute_prepared(p, sql, &params.values)?))
            })
        })();
        if result.is_err() {
            self.on_error();
        }
        result
    }

    /// Błąd w transakcji: bez savepointów koniec transakcji (czeka na rollback), z nimi – na `ROLLBACK TO`.
    fn on_error(&mut self) {
        if !self.autocommit && !self.failed {
            self.failed = true;
            if self.savepoints.is_empty() {
                self.end();
            }
        }
    }

    /// Nadaje wartości parametrom, których typ wyznacza dopiero instrukcja; razem z nimi jej tekst, gdy musiał się zmienić.
    fn settle(&mut self, sql: &str, Params { mut values, open }: Params) -> Result<(Vec<Value>, Option<String>), Error> {
        if open.is_empty() || self.failed {
            return Ok((values, None)); // po błędzie instrukcja i tak da 25P02
        }
        if let Some(w) = &mut self.writer {
            w.with_dependent_mut(|_, tx| tx.as_mut().ok_or(Error::TransactionAborted)?.settle(sql, &mut values, open, &mut self.settled))?;
        } else if let Some(r) = &self.reader {
            r.with_dependent(|_, r| r.settle(sql, &mut values, open, &mut self.settled))?;
        } else {
            self.db.attach(&self.session).read().settle(sql, &mut values, open, &mut self.settled)?;
        }
        let text = self.settled.sql(sql);
        let text = (text != sql).then(|| text.to_string());
        Ok((values, text))
    }

    fn run(&mut self, sql: &str, params: &[Value]) -> Result<Outcome, Error> {
        let info = match self.describe_cached(sql) {
            Err(_) if self.failed => return Err(aborted()),
            info => info?,
        };
        if self.failed && !matches!(info.savepoint(), Some(SavepointCommand::RollbackTo(_))) {
            return Err(aborted());
        }
        if info.executes() {
            let (text, values) = if let Some(w) = &mut self.writer {
                w.with_dependent_mut(|_, tx| tx.as_mut().ok_or(Error::TransactionAborted)?.expand(sql, params))?
            } else if let Some(r) = &self.reader {
                r.with_dependent(|_, r| r.expand(sql, params))?
            } else {
                self.db.attach(&self.session).read().expand(sql, params)?
            };
            return self.run(&text, &values);
        }
        if let Some(command) = info.savepoint() {
            if self.autocommit {
                let what = match command {
                    SavepointCommand::Create(_) => "SAVEPOINT",
                    SavepointCommand::RollbackTo(_) => "ROLLBACK TO SAVEPOINT",
                    SavepointCommand::Release(_) => "RELEASE SAVEPOINT",
                };
                return Err(sql_error("25P01", format!("{what} can only be used in transaction blocks")));
            }
            self.open_block();
            // SERIALIZABLE: pisarz od pierwszej instrukcji, także od SAVEPOINT. Savepoint sprzed pisarza nie ma
            // odpowiednika w rdzeniu, więc powrót do niego porzuciłby pisarza razem z blokadą – a transakcja
            // czytałaby dalej stan zmieniony w międzyczasie przez innych (zgubiona aktualizacja).
            if matches!(command, SavepointCommand::Create(_))
                && self.writer.is_none()
                && self.isolation == Isolation::Serializable
                && !self.read_only
            {
                self.begin(None)?;
            }
            self.savepoint_command(command)?;
            return Ok(Outcome::Count(0));
        }
        if info.backup() && !self.autocommit {
            return Err(sql_error("25001", "BACKUP cannot run inside a transaction block"));
        }
        self.open_block();
        check_interrupt()?; // anulowana w kolejce do połączenia albo między instrukcjami wsadu
        // rola mogła powstać w tej transakcji, więc wybiera ją pisarz
        if info.session() && !(info.role() && self.writer.is_some()) {
            return self.session_command(sql, params, info);
        }
        if let Some(w) = &mut self.writer {
            if !info.call() && !info.returns_rows {
                let cached_p = self.described.as_ref().filter(|(s, _, _)| s.as_ref() == sql).and_then(|(_, _, p)| p.clone());
                let (count, new_p) = w.with_dependent_mut(|_, tx| {
                    let tx = tx.as_mut().ok_or(Error::TransactionAborted)?;
                    if let Some(p) = cached_p {
                        return Ok::<_, Error>((tx.execute_prepared(&p, sql, params)?, None));
                    }
                    match tx.prepare_for_batch(sql, params)? {
                        Some(p) => Ok((tx.execute_prepared(&p, sql, params)?, Some(p))),
                        None => Ok((tx.execute(sql, params)?, None)),
                    }
                })?;
                if let Some(p) = new_p
                    && let Some((s, _, slot)) = &mut self.described
                    && s.as_ref() == sql
                {
                    *slot = Some(p);
                }
                return Ok(Outcome::Count(count));
            }
            return w.with_dependent_mut(|_, tx| {
                let tx = tx.as_mut().ok_or(Error::TransactionAborted)?;
                if info.call() {
                    return Ok(called(tx.call(sql, params)?));
                }
                let rows = tx.query(sql, params)?;
                Ok(Outcome::Rows(Cursor::Ready(rows)))
            });
        }
        if info.constraints() && self.read_only {
            return Ok(Outcome::Count(0)); // bez zapisów nie ma czego odkładać
        }
        if info.writes && self.read_only {
            let verb = match info.lock() {
                Some(l) => format!("SELECT {}", l.clause),
                None => sql.split_whitespace().next().unwrap_or("").to_uppercase(),
            };
            return Err(sql_error("25006", format!("cannot execute {verb} in a read-only transaction")));
        }
        if let Some(r) = &self.reader {
            return r.with_dependent(|_, r| from_snapshot(r.query(sql, params)?, &info));
        }
        if !self.autocommit && self.isolation == Isolation::Serializable {
            if self.read_only {
                let reader = Reader::new(self.db_arc(), |db| db.attach(&self.session).read());
                let result = reader.with_dependent(|_, r| from_snapshot(r.query(sql, params)?, &info));
                self.reader = Some(reader);
                return result;
            }
            self.begin(info.lock())?;
            return self.run(sql, params);
        }
        if !self.autocommit && info.lock().is_some() {
            // SELECT ... FOR UPDATE: blokady pojedynczych wierszy, pisarz tylko na czas instrukcji
            if let Some(rows) = self.db.attach(&self.session).lock_rows(sql, params)? {
                return Ok(if info.returns_rows { Outcome::Rows(Cursor::Ready(rows)) } else { Outcome::Count(0) });
            }
            // wierszy nie da się wskazać (np. tabela bez klucza głównego): blokadą jest pisarz do końca transakcji, jak dawniej
        }
        if !self.autocommit && info.writes {
            self.begin(info.lock())?;
            return self.run(sql, params);
        }
        if info.returns_rows {
            // także zmiana z RETURNING w autocommit: `Db::query` wykonuje ją od razu jako osobną transakcję
            return self.stream(sql, params);
        }
        if info.call() {
            return Ok(called(self.db.attach(&self.session).call(sql, params)?));
        }
        Ok(Outcome::Count(self.db.attach(&self.session).execute(sql, params)?))
    }

    fn open_block(&mut self) {
        if !self.autocommit && !self.block {
            self.db.attach(&self.session).open_block();
            self.block = true;
        }
    }

    /// `SAVEPOINT`, `ROLLBACK TO`, `RELEASE` w transakcji JDBC.
    fn savepoint_command(&mut self, command: &SavepointCommand) -> Result<(), Error> {
        let find = |list: &[Savepoint], name: &str| {
            list.iter().rposition(|s| s.name == name).ok_or_else(|| sql_error("3B001", format!("savepoint \"{name}\" does not exist")))
        };
        match command {
            SavepointCommand::Create(name) => {
                let settings = self.session.settings_mark();
                let core = match &mut self.writer {
                    Some(w) => {
                        self.next_savepoint += 1;
                        let core = format!("jdbc {}", self.next_savepoint);
                        w.with_dependent_mut(|_, tx| tx.as_mut().ok_or(Error::TransactionAborted)?.savepoint(&core))?;
                        Some(core)
                    }
                    None => None,
                };
                self.savepoints.push(Savepoint { name: name.clone(), core, settings });
            }
            SavepointCommand::RollbackTo(name) => {
                let i = find(&self.savepoints, name)?;
                match (&self.savepoints[i].core, &mut self.writer) {
                    (Some(core), Some(w)) => {
                        w.with_dependent_mut(|_, tx| tx.as_mut().ok_or(Error::TransactionAborted)?.rollback_to(core))?
                    }
                    // savepoint sprzed pisarza: wszystkie zapisy transakcji są późniejsze
                    _ => self.writer = None,
                }
                self.session.restore_settings(&self.savepoints[i].settings);
                self.described = None;
                self.savepoints.truncate(i + 1);
                self.failed = false;
            }
            SavepointCommand::Release(name) => {
                let i = find(&self.savepoints, name)?;
                // w rdzeniu zwalniamy najstarszy z zwalnianych, który tam jest (i wszystkie późniejsze)
                if let (Some(core), Some(w)) = (self.savepoints[i..].iter().find_map(|s| s.core.as_ref()), &mut self.writer) {
                    w.with_dependent_mut(|_, tx| tx.as_mut().ok_or(Error::TransactionAborted)?.release(core))?;
                }
                self.savepoints.truncate(i);
            }
        }
        Ok(())
    }

    fn stream(&self, sql: &str, params: &[Value]) -> Result<Outcome, Error> {
        let rows = Streaming::try_new(self.db.clone(), |db| db.attach(&self.session).query(sql, params))?;
        Ok(Outcome::Rows(Cursor::Streaming(rows)))
    }

    /// `SET`, `RESET`, `SHOW`: zawsze przez sesję – w transakcji JDBC trafiają do jej bloku,
    /// także gdy trwa pisarz albo snapshot tylko do odczytu (PostgreSQL pozwala na `SET` w takiej transakcji).
    fn session_command(&mut self, sql: &str, params: &[Value], info: StatementInfo) -> Result<Outcome, Error> {
        if info.returns_rows {
            return self.stream(sql, params);
        }
        self.described = None;
        Ok(Outcome::Count(self.db.attach(&self.session).execute(sql, params)?))
    }

    /// Indeksy widziane przez to połączenie: w transakcji piszącej razem z jej zmianami schematu.
    pub fn indexes(&mut self) -> Result<Vec<IndexInfo>, Error> {
        self.idle()?;
        if self.failed {
            return Err(aborted());
        }
        let result = if let Some(w) = &mut self.writer {
            w.with_dependent_mut(|_, tx| tx.as_mut().ok_or(Error::TransactionAborted)?.indexes())
        } else if let Some(r) = &self.reader {
            r.with_dependent(|_, r| r.indexes())
        } else {
            self.db.attach(&self.session).read().indexes()
        };
        if result.is_err() {
            self.on_error();
        }
        result
    }

    /// Typy parametrów i kolumny wyniku instrukcji, której nie wykonujemy. Nigdy nie bierze pisarza; błąd działa jak błąd wykonania.
    pub fn describe(&mut self, sql: &str, params: &[Value]) -> Result<Description, Error> {
        self.idle()?;
        if self.failed {
            return Err(aborted());
        }
        let result = if let Some(w) = &mut self.writer {
            w.with_dependent_mut(|_, tx| tx.as_mut().ok_or(Error::TransactionAborted)?.describe_for_ffi(sql, params))
        } else if let Some(r) = &self.reader {
            r.with_dependent(|_, r| r.describe_for_ffi(sql, params))
        } else {
            self.db.attach(&self.session).read().describe_for_ffi(sql, params)
        };
        if result.is_err() {
            self.on_error();
        }
        result
    }

    fn begin(&mut self, lock: Option<RowLock>) -> Result<(), Error> {
        let writer = if lock.is_some_and(|l| l.nowait) {
            Writer::try_new(self.db_arc(), |db| db.attach(&self.session).try_begin().map(Some)).map_err(|e| match e {
                Error::Busy => sql_error("55P03", lock.map_or("", |l| l.unavailable())),
                e => e,
            })?
        } else if lock.is_none() && self.isolation == Isolation::ReadCommitted {
            // bez `concurrentWrites` to zwykłe `begin`
            Writer::try_new(self.db_arc(), |db| {
                let mut tx = db.attach(&self.session).begin_concurrent()?;
                if self.batch {
                    tx.start_batch();
                }
                Ok::<_, Error>(Some(tx))
            })?
        } else {
            return self.begin_alone();
        };
        self.writer = Some(writer);
        Ok(())
    }

    /// Pisarz do końca transakcji.
    fn begin_alone(&mut self) -> Result<(), Error> {
        self.writer = Some(Writer::try_new(self.db_arc(), |db| db.attach(&self.session).begin().map(Some))?);
        Ok(())
    }

    /// Kończy transakcję bez zatwierdzania.
    fn end(&mut self) {
        self.writer = None; // Drop transakcji = rollback
        self.batch = false;
        self.reader = None;
        self.described = None;
        self.savepoints.clear();
        self.close_block(false);
    }

    fn close_block(&mut self, commit: bool) {
        if self.block {
            self.db.attach(&self.session).close_block(commit);
            self.block = false;
        }
    }

    /// Skrzynka na powiadomienia: czeka się na niej już bez połączenia w ręku.
    pub fn mailbox(&self) -> jadeite::__ffi::Mailbox {
        self.session.mailbox()
    }

    pub fn commit(&mut self) -> Result<(), Error> {
        self.idle()?;
        if self.failed {
            self.failed = false;
            self.end();
            return Err(sql_error("25P02", "the transaction was aborted after an earlier error and has been rolled back"));
        }
        self.reader = None;
        self.described = None;
        self.savepoints.clear();
        let result = match self.writer.take() {
            Some(mut w) => w.with_dependent_mut(|_, tx| tx.take().map_or(Ok(()), Transaction::commit)),
            None => Ok(()),
        };
        self.close_block(result.is_ok());
        result
    }

    pub fn rollback(&mut self) {
        self.import = None;
        self.failed = false;
        self.end();
    }

    /// `setAutoCommit`: włączenie w trakcie transakcji ją zatwierdza (wymóg JDBC).
    pub fn set_autocommit(&mut self, on: bool) -> Result<(), Error> {
        self.idle()?;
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

/// Wynik instrukcji na snapshocie transakcji; `COPY ... TO 'plik'` i `DECLARE` dają tam wiersz z liczbą wierszy.
fn from_snapshot(mut rows: Rows<'_>, info: &StatementInfo) -> Result<Outcome, Error> {
    if info.returns_rows {
        return buffered(rows);
    }
    let row = rows.next().transpose()?;
    Ok(Outcome::Count(row.and_then(|r| r[0].as_i64()).unwrap_or(0) as u64))
}

fn buffered(rows: Rows<'_>) -> Result<Outcome, Error> {
    let columns = rows.columns().to_vec();
    let zone = rows.zone();
    let enums = rows.enums();
    let rows = rows.collect::<Result<Vec<_>, _>>()?;
    Ok(Outcome::Rows(Cursor::Buffered(columns, rows.into_iter(), zone, enums)))
}

/// Ustawienia połączenia z adresu JDBC i `Properties` (klucze sprawdza sterownik w Javie).
#[derive(Clone)]
pub struct Settings {
    pub options: Options,
    /// Hasło szyfrowania bazy (`databasePassword` albo `password`), a przy logowaniu rolą `password` jest hasłem tej roli.
    password: Option<Zeroizing<String>>,
    database_password: Option<Zeroizing<String>>,
    login: Option<Login>,
    /// Pierwsze ustawienie, które dotyczy całej bazy, a nie tylko tego połączenia.
    shared: Option<String>,
    /// `keepAlive=true`: nazwana baza w pamięci żyje do końca procesu albo [`stop_keep_alive`], nie do zamknięcia ostatniego połączenia.
    keep_alive: bool,
    /// `serverDir`: dodaje go tylko `JadeiteServer` (z adresu JDBC nie przejdzie).
    pub server_dir: Option<PathBuf>,
}

/// Rola, którą chce się zalogować klient serwera; dodaje ją tylko `JadeiteServer`.
#[derive(Clone)]
struct Login {
    role: String,
    /// Serwer bez hasła: kto nie podaje istniejącej roli, jest administratorem, jak dawniej.
    optional: bool,
}

impl Settings {
    /// `[n u32][n × (klucz, wartość)]`.
    pub fn decode(buf: &[u8]) -> Result<Settings, Error> {
        let mut r = In::new(buf);
        let mut options = Options::default();
        let mut password = None;
        let mut keep_alive = false;
        let mut server_dir = None;
        let (mut database_password, mut login, mut optional, mut shared) = (None, None, false, None);
        for _ in 0..r.u32()? {
            let (key, value) = (r.str()?, r.str()?);
            let bad = || sql_error("22023", format!("invalid value for connection property {key}: \"{value}\""));
            if !matches!(key, "password" | "databasePassword" | "login" | "loginOptional" | "serverDir") {
                shared.get_or_insert_with(|| key.to_string());
            }
            match key {
                "databasePassword" => database_password = Some(Zeroizing::new(value.to_string())).filter(|p| !p.is_empty()),
                "login" => login = Some(value.to_string()),
                "loginOptional" => optional = true,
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
                "serverDir" => server_dir = Some(value.into()),
                "concurrentWrites" => options.concurrent_writes = value.parse().map_err(|_| bad())?,
                "keepAlive" => keep_alive = value.parse().map_err(|_| bad())?,
                _ => return Err(sql_error("22023", format!("unknown connection property {key}"))),
            }
        }
        if !r.is_empty() {
            return Err(sql_error("08P01", "invalid message from the JDBC driver: trailing bytes"));
        }
        let login = login.map(|role| Login { role, optional });
        Ok(Settings { options, password, database_password, login, shared, keep_alive, server_dir })
    }

    /// To samo z ustalonym hasłem szyfrowania.
    fn encrypted_with(mut self, password: Option<Zeroizing<String>>) -> Settings {
        self.options.password = password.as_ref().map(|p| p.as_str().into());
        self.password = password;
        self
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

/// Otwiera połączenie: administratora albo zalogowanej roli.
pub fn connect(path: &str, mut settings: Settings) -> Result<Conn, Error> {
    let dir = settings.server_dir.take();
    let own = settings.password.take();
    let encryption = settings.database_password.take();
    let Some(login) = settings.login.take() else {
        return Ok(Conn::new(open(path, settings.encrypted_with(encryption.or(own)))?, dir));
    };
    let secret = own.as_ref().map_or("", |p| p.as_str());
    if login.optional {
        // nie wiadomo, czym jest `password`, dopóki nie wiadomo, czy jest taka rola
        let first = open(path, settings.clone().encrypted_with(encryption.clone().or(own.clone())));
        let db = match first {
            Err(e) if encryption.is_none() && own.is_some() => {
                let db = open(path, settings.encrypted_with(None)).ok();
                db.and_then(|db| if db.has_role(&login.role).unwrap_or(false) { Some(db) } else { release(db); None }).ok_or(e)?
            }
            r => r?,
        };
        return match db.has_role(&login.role) {
            Ok(false) => Ok(Conn::new(db, dir)),
            Ok(true) => log_in(db, &login.role, secret, dir),
            Err(e) => {
                release(db);
                Err(e)
            }
        };
    }
    if let Some(key) = &settings.shared {
        return Err(sql_error("42501", format!("connection property {key} can only be set by the server administrator")));
    }
    if !exists(path)? {
        // o tym, że bazy nie ma, dowie się tylko ktoś z hasłem serwera
        return Err(refuse_login(&login.role, secret));
    }
    log_in(open(path, settings.encrypted_with(encryption))?, &login.role, secret, dir)
}

fn log_in(db: Arc<Db>, role: &str, password: &str, dir: Option<PathBuf>) -> Result<Conn, Error> {
    let session = db.login(role, password).map(|s| s.handle().clone());
    match session {
        Ok(session) => Ok(Conn::with_session(db, session, dir)),
        Err(e) => {
            release(db);
            Err(e)
        }
    }
}

/// Czy jest już taka baza? Zalogowanie się rolą nigdy żadnej nie tworzy.
fn exists(path: &str) -> Result<bool, Error> {
    let Some(name) = path.strip_prefix(MEMORY) else {
        return Ok(std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0));
    };
    let open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    Ok(open.as_ref().and_then(|o| o.get(&Key::Memory(name.into()))).is_some_and(|o| o.db.strong_count() > 0))
}

/// Otwiera bazę z adresu JDBC (ścieżka pliku albo `mem:[nazwa]`) albo zwraca już otwartą w tym procesie.
fn open(path: &str, settings: Settings) -> Result<Arc<Db>, Error> {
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

/// Wyłącza `keepAlive` nazwanej bazy w pamięci: od teraz znika z ostatnim połączeniem. Bez `keepAlive` nic nie zmienia.
pub fn stop_keep_alive(db: &Arc<Db>) -> Result<(), Error> {
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    let entry = open.as_mut().and_then(|o| o.iter_mut().find(|(_, o)| std::ptr::eq(o.db.as_ptr(), Arc::as_ptr(db))));
    match entry {
        Some((Key::Memory(_), o)) => {
            o.keep = None; // wołający trzyma `db`, więc to nigdy nie jest ostatnie odwołanie
            Ok(())
        }
        _ => Err(sql_error("22023", "keepAlive applies only to named in-memory databases (jdbc:jadeite:mem:<name>)")),
    }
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
