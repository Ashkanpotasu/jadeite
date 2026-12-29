//! Sesja SQL (8d2a): połączenie z własnymi ustawieniami `SET`, jak sesja w PostgreSQL.



use std::path::Path;
use std::time::Duration;

use crate::rowlock::{self, Keep};
use crate::backup;
use crate::sql::{self, Prepared, RoleSource, SessionHandle, Settings};
use crate::{Db, Error, Notification, ReadTransaction, Result, Rows, StatementInfo, SyncMode, Transaction, Value};

/// A SQL session that executes statements like [`Db`] while retaining `SET` configuration values
/// (for example `SET TIME ZONE 'Europe/Warsaw'`) until reset or dropped.
///
/// ```no_run
/// # let db = jadeite::Db::open("app.jdt")?;
/// let s = db.session();
/// s.execute("SET hnsw.ef_search = 100", &[])?;
/// let mut tx = s.begin()?;
/// tx.execute("SET LOCAL hnsw.ef_search = 200", &[])?; // scoped to this transaction
/// tx.commit()?;
/// assert_eq!(s.query("SHOW hnsw.ef_search", &[])?.next().unwrap()?[0], "100".into());
/// # Ok::<(), jadeite::Error>(())
/// ```
///
/// Cloning a `Session` shares its underlying settings state.
#[derive(Clone)]
pub struct Session<'db> {
    handle: SessionHandle,
    /// Za uchwytem: pola znikają po kolei, a sprzątać można dopiero, gdy sesji już nie ma.
    db: Tidy<'db>,
}

impl std::fmt::Debug for Session<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

/// Baza sesji; z końcem sesji od razu usuwa jej tabele tymczasowe, o ile nikt inny akurat nie pisze.
#[derive(Clone)]
struct Tidy<'db>(&'db Db);

impl<'db> std::ops::Deref for Tidy<'db> {
    type Target = &'db Db;

    fn deref(&self) -> &&'db Db {
        &self.0
    }
}

impl Drop for Tidy<'_> {
    fn drop(&mut self) {
        self.0.tidy();
    }
}

impl Db {
    /// Opens a new session with default settings.
    #[must_use]
    pub fn session(&self) -> Session<'_> {
        let handle = SessionHandle::default();
        handle.belongs_to(self.pager.sync_mode(), &self.hub);
        self.attach(&handle)
    }

    /// Opens a session authenticated as `role` (`CREATE ROLE ... LOGIN PASSWORD '...'`).
    /// Applies the role's privileges and `ALTER ROLE ... SET` defaults. Errors match PostgreSQL
    /// SQLSTATE codes (`28P01` bad password/expired/unknown, `28000` no LOGIN, `53300` connection limit,
    /// `42501` no CONNECT privilege). Verification takes ~0.1 s (Argon2id).
    ///
    /// ```
    /// let db = jadeite::Db::memory()?;
    /// db.execute("CREATE ROLE anna LOGIN PASSWORD 'secret'", &[])?;
    /// let s = db.login("anna", "secret")?;
    /// assert_eq!(s.query("SELECT current_user", &[])?.next().unwrap()?[0], "anna".into());
    /// assert_eq!(db.login("anna", "wrong").err().unwrap().sqlstate(), "28P01");
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub fn login(&self, role: &str, password: &str) -> Result<Session<'_>> {
        let s = self.session();
        self.sql.log_in(&mut self.pager.snapshot().view(), &self.logins, &s.handle, role, password)?;
        Ok(s)
    }

    /// Czy jest taka rola? (Serwer bez hasła wpuszcza administratora, ale nie pod nazwą istniejącej roli.)
    #[doc(hidden)]
    pub fn has_role(&self, name: &str) -> Result<bool> {
        self.sql.has_role(&mut self.pager.snapshot().view(), name)
    }

    /// Sesja o istniejących ustawieniach (sterownik JDBC: uchwyt żyje w połączeniu, a `Db` w `Arc`).
    #[doc(hidden)]
    pub fn attach(&self, handle: &SessionHandle) -> Session<'_> {
        Session { handle: handle.clone(), db: Tidy(self) }
    }
}

/// Odmowa logowania do bazy, której nie ma: taka sama i tak samo długa jak przy złym haśle.
#[doc(hidden)]
pub fn refuse_login(role: &str, password: &str) -> Error {
    crate::crypto::PasswordHash::verify(None, password).err().unwrap_or_else(|| sql::wrong_login(role))
}

impl<'db> Session<'db> {
    /// Executes a SQL statement in this session (including `SET` and `RESET`). See [`Db::execute`].
    pub fn execute(&self, sql: &str, params: &[Value]) -> Result<u64> {
        let p = self.db.sql.prepare(sql, params)?;
        if p.is_session_command() && !p.is_select() {
            return Ok(self.command(&p, sql)?.0);
        }
        if p.runs_prepared() {
            let (text, values) = self.expand(&p, sql, params)?;
            return self.execute(&text, &values);
        }
        if let Some(path) = p.backup_target(params)? {
            self.check_superuser("back up the database")?;
            let path = match self.handle.directory() {
                Some(directory) => backup::confine(&directory, Path::new(&path))?,
                None => path.into(),
            };
            return self.db.backup_to(path).map(|()| 0);
        }
        if p.is_script() {
            let mut tx = self.begin()?;
            let rows = tx.run_script(&p, params)?;
            tx.commit()?;
            return Ok(rows);
        }
        if let Some(err) = p.concurrent_index_in_transaction()
            && self.handle.block_owner().is_some()
        {
            return Err(err);
        }
        let owner = self.handle.block_owner().unwrap_or_else(rowlock::new_owner);
        let result = self.db.execute_prepared(&p, sql, params, &self.handle.current(), owner);
        self.handle.end_statement(result.is_ok());
        result
    }

    /// `EXECUTE` zamienione na przygotowaną instrukcję i wartości jej parametrów.
    #[cold]
    fn expand(&self, p: &Prepared, sql: &str, params: &[Value]) -> Result<(String, Vec<Value>)> {
        self.db.sql.expand(&mut self.db.pager.snapshot().view(), false, p, sql, params, &self.handle.current())
    }

    /// `SET`, `RESET`, `SHOW`, `LISTEN`, `FETCH` i podobne: liczba wierszy (dla `MOVE`) i wynik.
    fn command(&self, p: &Prepared, sql: &str) -> Result<(u64, Option<Rows<'static>>)> {
        let snap = self.db.pager.snapshot();
        if p.is_prepare() {
            return self.db.sql.define(&mut snap.view(), false, p, sql, &self.handle.current()).map(|()| (0, None));
        }
        if p.discards_all() {
            if self.handle.block_owner().is_some() {
                return Err(sql::discard_in_transaction());
            }
            p.session_command_in(&self.handle, self.db.pager.sync_mode(), self.db.sql.role_source(&mut snap.view()))?;
            if let Some(t) = self.handle.current().temp() {
                t.advisory.release_all(self.db.sql.advisory());
            }
            return self.execute("DISCARD TEMP", &[]).map(|_| (0, None));
        }
        p.session_command_in(&self.handle, self.db.pager.sync_mode(), self.db.sql.role_source(&mut snap.view()))
    }

    /// Executes a query in this session (including `SHOW`). See [`Db::query`].
    pub fn query(&self, sql: &str, params: &[Value]) -> Result<Rows<'db>> {
        let p = self.db.sql.prepare(sql, params)?;
        if p.is_session_command() {
            if !p.is_select() {
                return Err(sql::no_rows());
            }
            return self.command(&p, sql)?.1.ok_or_else(sql::no_rows)?.into_ready();
        }
        if p.runs_prepared() {
            let (text, values) = self.expand(&p, sql, params)?;
            return self.query(&text, &values);
        }
        let owner = self.handle.block_owner().unwrap_or_else(rowlock::new_owner);
        let result = self.db.query_prepared(&p, sql, params, &self.handle.current(), owner);
        match result {
            // `SELECT pg_notify(...)` ma wysłać wszystko, nawet gdy nikt nie przeczyta wyniku
            Ok(rows) if !rows.is_ready() && !p.notifies() => Ok(rows.whole_statement()),
            result => {
                let result = result.and_then(Rows::into_ready);
                self.handle.end_statement(result.is_ok());
                result
            }
        }
    }

    /// `CALL` razem z wierszem parametrów `OUT`, jeśli procedura je ma (dla sterownika JDBC).
    #[doc(hidden)]
    pub fn call(&self, sql: &str, params: &[Value]) -> Result<Option<Rows<'static>>> {
        let p = self.db.sql.prepare(sql, params)?;
        let owner = self.handle.block_owner().unwrap_or_else(rowlock::new_owner);
        let result = self.db.run_prepared(&p, sql, params, &self.handle.current(), owner);
        self.handle.end_statement(result.is_ok());
        Ok(result?.1)
    }

    /// Starts a write transaction bound to this session's settings. See [`Db::begin`].
    pub fn begin(&self) -> Result<Transaction<'db>> {
        self.begin_within(None)
    }

    /// Like [`Session::begin`], but returns [`Error::Busy`] immediately if another writer is active.
    pub fn try_begin(&self) -> Result<Transaction<'db>> {
        self.begin_within(Some(Duration::ZERO))
    }

    /// Starts a concurrent write transaction when [`Options::concurrent_writes`](crate::Options::concurrent_writes) is enabled.
    /// Each statement releases the writer lock between statements while holding row locks until commit or rollback.
    /// Falls back to [`Session::begin`] when `concurrent_writes` is `false`.
    ///
    /// ```
    /// use jadeite::{Db, Options};
    /// let db = Db::memory_with(Options::new().concurrent_writes(true))?;
    /// db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[])?;
    /// let (a, b) = (db.session(), db.session());
    /// let (mut first, mut second) = (a.begin_concurrent()?, b.begin_concurrent()?);
    /// first.execute("INSERT INTO t VALUES (1)", &[])?;
    /// second.execute("INSERT INTO t VALUES (2)", &[])?; // does not wait for `first`
    /// first.commit()?;
    /// second.commit()?;
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub fn begin_concurrent(&self) -> Result<Transaction<'db>> {
        if !self.db.locks.concurrent {
            return self.begin();
        }
        let owns = self.handle.open_block();
        let owner = self.handle.block_owner().unwrap_or_else(rowlock::new_owner);
        let view = self.db.pager.draft();
        let mut tx = Transaction::new(view, self.db.0, owner).concurrent();
        tx.scope = Scope::Session { handle: self.handle.clone(), owns };
        Ok(tx)
    }

    /// Transakcja należy do bloku sesji: blokady wierszy założone w nim wcześniej są jej własne.
    fn begin_within(&self, timeout: Option<Duration>) -> Result<Transaction<'db>> {
        let owns = self.handle.open_block();
        let owner = self.handle.block_owner().unwrap_or_else(rowlock::new_owner);
        let view = match self.db.writer_alone(owner, timeout) {
            Ok(v) => v,
            Err(e) => {
                if owns {
                    self.handle.close_block(false);
                }
                return Err(e);
            }
        };
        let mut tx = Transaction::new(view, self.db.0, owner);
        tx.scope = Scope::Session { handle: self.handle.clone(), owns };
        Ok(tx)
    }

    /// `SELECT ... FOR UPDATE` w otwartym bloku transakcji bez trzymania pisarza (READ COMMITTED sterownika JDBC):
    /// pisarz tylko na czas instrukcji, zablokowane wiersze zostają w bloku do jego końca. `None` = tych wierszy nie da się
    /// zablokować pojedynczo (np. tabela bez klucza głównego) – wtedy wołający bierze pisarza na całą transakcję, jak dawniej.
    #[doc(hidden)]
    pub fn lock_rows(&self, sql: &str, params: &[Value]) -> Result<Option<Rows<'static>>> {
        let p = self.db.sql.prepare(sql, params)?;
        let Some(owner) = self.handle.block_owner() else { return Ok(None) };
        if p.lock().is_none() || p.locks_tables().is_some() || p.has_modifying_cte() || p.changes_state() || self.db.sql.calls_writer(&mut self.db.pager.snapshot().view(), false, &p)? {
            return Ok(None);
        }
        let locks = &self.db.locks;
        let mark = locks.count(owner);
        let settings = self.handle.current();
        let before = settings.temp().map(|t| t.before_statement());
        let nowait = p.lock().is_some_and(|l| l.nowait).then_some(Duration::ZERO).filter(|_| !locks.concurrent); // tam zajęty pisarz nie znaczy, że zajęty jest wiersz
        loop {
            if locks.concurrent {
                locks.pass_gate(owner)?;
            }
            let mut view = self.db.take_writer(owner, nowait).map_err(|e| match e {
                Error::Busy if nowait.is_some() => crate::error::sql_err("55P03", p.lock().map_or("", |l| l.unavailable())),
                e => e,
            })?;
            let guard = rowlock::enter(locks, owner, Keep::Selected, true);
            let result = self.db.sql.run(&mut view, &p, sql, params, None, &settings, None, false);
            // `DECLARE ... FOR UPDATE` nie zwraca wierszy, tylko je blokuje
            let result = result.and_then(|(_, rows)| rows.unwrap_or_else(|| Rows::ready([].into(), Vec::new())).into_ready::<'static>());
            let (blocker, whole) = (rowlock::take_retry(), rowlock::take_whole());
            drop(guard);
            drop(view); // nic nie zmieniono: oddanie pisarza
            if locks.count(owner) > mark {
                self.handle.keep_locks(locks);
            }
            if whole {
                if let (Some(t), Some(before)) = (settings.temp(), &before) {
                    t.undo_statement(before); // instrukcja wykona się jeszcze raz
                }
                locks.release_after(owner, mark);
                return Ok(None);
            }
            match (result, blocker) {
                (Err(_), Some(b)) => locks.wait_owner(owner, b)?,
                (result, _) => return result.map(Some),
            }
        }
    }

    /// Receives pending notifications for channels subscribed with `LISTEN`, oldest first.
    /// Waits up to `wait` if none are queued (`Duration::ZERO` returns immediately).
    /// Notifications are not delivered while this session has an open transaction.
    ///
    /// ```
    /// use std::time::Duration;
    /// let db = jadeite::Db::memory()?;
    /// let (listener, sender) = (db.session(), db.session());
    /// listener.execute("LISTEN orders", &[])?;
    /// sender.execute("NOTIFY orders, '17'", &[])?;
    /// let got = listener.notifications(Duration::from_secs(5));
    /// assert_eq!((got[0].channel.as_str(), got[0].payload.as_str()), ("orders", "17"));
    /// # Ok::<(), jadeite::Error>(())
    /// ```
    pub fn notifications(&self, wait: Duration) -> Vec<Notification> {
        self.handle.mailbox().take(wait)
    }

    /// Opens a read transaction bound to this session's settings. See [`Db::read`].
    #[must_use]
    pub fn read(&self) -> ReadTransaction<'db> {
        let mut r = self.db.read();
        r.session = Some(self.handle.clone());
        r
    }

    /// Lists indexes visible in this session (including primary keys).
    pub fn indexes(&self) -> Result<Vec<crate::IndexInfo>> {
        self.read().indexes()
    }

    /// Describes a SQL statement without executing it. See [`Db::describe`].
    pub fn describe(&self, sql: &str) -> Result<StatementInfo> {
        self.db.describe(sql)
    }

    /// To, co wolno tylko administratorowi, a czego nie robi SQL (kopia, hasło bazy, checkpoint z JDBC): `what` = np. "back up the database".
    #[doc(hidden)]
    pub fn check_superuser(&self, what: &str) -> Result<()> {
        self.db.sql.check_file(&mut self.db.pager.snapshot().view(), false, &self.handle.current(), what)
    }

    /// Uchwyt ustawień (sterownik JDBC trzyma go w połączeniu).
    #[doc(hidden)]
    pub fn handle(&self) -> &SessionHandle {
        &self.handle
    }

    /// Otwiera blok transakcji obejmujący kilka transakcji rdzenia (JDBC w READ COMMITTED: świeże snapshoty
    /// i leniwy pisarz). Transakcje z tej sesji dołączają do niego. `false` = blok już trwał.
    #[doc(hidden)]
    pub fn open_block(&self) -> bool {
        self.handle.open_block()
    }

    /// Kończy blok: `commit` zostawia wartości z `SET`, inaczej przywraca stan sprzed bloku.
    #[doc(hidden)]
    pub fn close_block(&self, commit: bool) {
        self.handle.close_block(commit);
    }
}

/// Ustawienia transakcji zapamiętane przez savepoint.
pub(crate) enum ScopeMark {
    Detached(Option<Settings>),
    Session(Box<sql::Marked>),
}

/// Ustawienia widziane przez transakcję piszącą.
pub(crate) enum Scope {
    /// Transakcja bez sesji ([`Db::begin`]): tylko `SET LOCAL`.
    Detached(Option<Settings>),
    /// Transakcja z sesji; `owns` = sama otworzyła blok i go zamknie.
    Session { handle: SessionHandle, owns: bool },
}

impl Scope {
    pub(crate) fn current(&self) -> Settings {
        match self {
            Scope::Detached(local) => local.clone().unwrap_or_default(),
            Scope::Session { handle, .. } => handle.current(),
        }
    }

    pub(crate) fn command(&mut self, p: &Prepared, sync: SyncMode, known: RoleSource) -> Result<(u64, Option<Rows<'static>>)> {
        match self {
            Scope::Detached(local) => p.session_command(None, Some(local), sync, Some(known)).map(|rows| (0, rows)),
            Scope::Session { handle, .. } => p.session_command_in(handle, sync, known),
        }
    }

    /// Ustawienia w chwili savepointu.
    pub(crate) fn mark(&self) -> ScopeMark {
        match self {
            Scope::Detached(local) => ScopeMark::Detached(local.clone()),
            Scope::Session { handle, .. } => ScopeMark::Session(Box::new(handle.mark())),
        }
    }

    /// ROLLBACK TO SAVEPOINT: ustawienia jak w chwili savepointu.
    pub(crate) fn restore(&mut self, mark: &ScopeMark) {
        match (self, mark) {
            (Scope::Detached(local), ScopeMark::Detached(saved)) => local.clone_from(saved),
            (Scope::Session { handle, .. }, ScopeMark::Session(saved)) => handle.restore((**saved).clone()),
            _ => debug_assert!(false, "a savepoint mark always comes from the same transaction"),
        }
    }

    /// Zatwierdzenie transakcji: blok zostawia wartości z `SET`.
    pub(crate) fn commit(&mut self) {
        if let Scope::Session { handle, owns: owns @ true } = self {
            handle.close_block(true);
            *owns = false;
        }
    }
}

impl Drop for Scope {
    /// Transakcja wycofana (albo porzucona): ustawienia wracają do stanu sprzed niej.
    fn drop(&mut self) {
        if let Scope::Session { handle, owns: true } = self {
            handle.close_block(false);
        }
    }
}

