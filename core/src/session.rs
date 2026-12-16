//! Sesja SQL (8d2a): połączenie z własnymi ustawieniami `SET`, jak sesja w PostgreSQL.



use crate::sql::{self, Prepared, SessionHandle, Settings};
use crate::{Db, ReadTransaction, Result, Rows, StatementInfo, Transaction, Value};

/// Sesja: wykonuje SQL jak [`Db`], ale pamięta ustawienia zmienione przez `SET`
/// (np. `SET TIME ZONE 'Europe/Warsaw'`), aż do końca sesji albo `RESET`. Odpowiednik jednego
/// połączenia z PostgreSQL – sterownik JDBC daje każdemu połączeniu osobną sesję.
///
/// ```no_run
/// # let db = jadeite::Db::open("app.jdt")?;
/// let s = db.session();
/// s.execute("SET hnsw.ef_search = 100", &[])?;
/// let mut tx = s.begin()?;
/// tx.execute("SET LOCAL hnsw.ef_search = 200", &[])?; // tylko do końca transakcji
/// tx.commit()?;
/// assert_eq!(s.query("SHOW hnsw.ef_search", &[])?.next().unwrap()?[0], "100".into());
/// # Ok::<(), jadeite::Error>(())
/// ```
///
/// `SET` w transakcji z sesji ([`Session::begin`]) wycofuje rollback, `SET LOCAL` obowiązuje do końca
/// transakcji, a poza nią nic nie zmienia (jak w PostgreSQL). Klon sesji dzieli z nią ustawienia.
#[derive(Clone)]
pub struct Session<'db> {
    db: &'db Db,
    handle: SessionHandle,
}

impl Db {
    /// Nowa sesja z domyślnymi ustawieniami.
    pub fn session(&self) -> Session<'_> {
        Session { db: self, handle: SessionHandle::default() }
    }

    /// Sesja o istniejących ustawieniach (sterownik JDBC: uchwyt żyje w połączeniu, a `Db` w `Arc`).
    #[doc(hidden)]
    pub fn attach(&self, handle: &SessionHandle) -> Session<'_> {
        Session { db: self, handle: handle.clone() }
    }
}

impl<'db> Session<'db> {
    /// Jak [`Db::execute`]; przyjmuje też `SET` i `RESET`.
    pub fn execute(&self, sql: &str, params: &[Value]) -> Result<u64> {
        let p = self.db.sql.prepare(sql, params)?;
        if p.is_session_command() && !p.is_select() {
            p.session_command_in(&self.handle)?;
            return Ok(0);
        }
        self.db.execute_prepared(&p, sql, params, &self.handle.current())
    }

    /// Jak [`Db::query`]; przyjmuje też `SHOW`.
    pub fn query(&self, sql: &str, params: &[Value]) -> Result<Rows<'db>> {
        let p = self.db.sql.prepare(sql, params)?;
        if p.is_session_command() {
            if !p.is_select() {
                return Err(sql::no_rows());
            }
            return p.session_command_in(&self.handle)?.ok_or_else(sql::no_rows)?.into_ready();
        }
        self.db.query_prepared(&p, sql, params, &self.handle.current())
    }

    /// Transakcja pisząca z ustawieniami tej sesji – patrz [`Db::begin`].
    pub fn begin(&self) -> Result<Transaction<'db>> {
        self.with_scope(self.db.begin()?)
    }

    /// Jak [`begin`](Session::begin), ale bez czekania – patrz [`Db::try_begin`].
    pub fn try_begin(&self) -> Result<Transaction<'db>> {
        self.with_scope(self.db.try_begin()?)
    }

    fn with_scope(&self, mut tx: Transaction<'db>) -> Result<Transaction<'db>> {
        let owns = self.handle.open_block();
        tx.scope = Scope::Session { handle: self.handle.clone(), owns };
        Ok(tx)
    }

    /// Transakcja czytająca z ustawieniami tej sesji – patrz [`Db::read`].
    pub fn read(&self) -> ReadTransaction<'db> {
        let mut r = self.db.read();
        r.session = Some(self.handle.clone());
        r
    }

    /// Jak [`Db::describe`].
    pub fn describe(&self, sql: &str) -> Result<StatementInfo> {
        self.db.describe(sql)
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
    Session((Settings, Option<Settings>)),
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

    pub(crate) fn command(&mut self, p: &Prepared) -> Result<Option<Rows<'static>>> {
        match self {
            Scope::Detached(local) => p.session_command(None, Some(local)),
            Scope::Session { handle, .. } => p.session_command_in(handle),
        }
    }

    /// Ustawienia w chwili savepointu.
    pub(crate) fn mark(&self) -> ScopeMark {
        match self {
            Scope::Detached(local) => ScopeMark::Detached(local.clone()),
            Scope::Session { handle, .. } => ScopeMark::Session(handle.mark()),
        }
    }

    /// ROLLBACK TO SAVEPOINT: ustawienia jak w chwili savepointu.
    pub(crate) fn restore(&mut self, mark: &ScopeMark) {
        match (self, mark) {
            (Scope::Detached(local), ScopeMark::Detached(saved)) => local.clone_from(saved),
            (Scope::Session { handle, .. }, ScopeMark::Session(saved)) => handle.restore(saved.clone()),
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

