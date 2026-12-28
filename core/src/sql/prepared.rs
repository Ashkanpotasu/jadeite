//! `PREPARE`, `EXECUTE`, `DEALLOCATE`, `DISCARD` i `LOCK TABLE` (0.14.0, 26b).
//!
//! Przygotowana instrukcja to tekst zapamiętany w sesji ([`Temp`]) razem z typami parametrów. `EXECUTE` nie wykonuje nic samo: zamienia się w ten
//! tekst i wartości ([`Shared::expand`]), a dalej idzie zwykłą drogą, więc plany z pamięci, blokady i wyniki porcjami działają bez osobnego
//! kodu. Dlatego **każde wejście wykonujące SQL musi najpierw zapytać [`Prepared::runs_prepared`]**.

use std::cell::OnceCell;
use std::collections::BTreeMap;

use super::base_type;
use super::tsobject;
use super::ast::{Discard, Execute, LockTable, Name, ObjectName, Prepare, Statement};
use super::catalog::{Table, View};
use super::exec::{Env, Relation};
use super::expr::{Session, Ty, eval};
use super::privileges::{self, Object};
use super::settings::{SessionHandle, Settings};
use super::types::{DataType, Value};
use super::{Prepared, RoleSource, Shared, composite, ddl, domain, enum_type, inherit, roles, routine, seqmem, zone};
use crate::SyncMode;
use crate::btree::Source;
use crate::cache::lock;
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::pager::{PageRead, WriteView};
use crate::rowlock;
use crate::sync::atomic::{AtomicU64, Ordering::Relaxed};
use crate::sync::{Arc, Mutex};

/// Instrukcja z `PREPARE`.
#[derive(Debug)]
pub(crate) struct Stored {
    /// To, co stało za `AS`.
    text: String,
    /// Całe `PREPARE` (`pg_prepared_statements.statement`).
    pub source: String,
    pub types: Vec<DataType>,
    pub results: Option<Vec<DataType>>,
    /// Ile z parametrów instrukcja naprawdę czyta (`PREPARE p(int, int) AS SELECT $1`).
    used: usize,
    pub since: i64,
    pub uses: AtomicU64,
}

pub(crate) type Statements = Mutex<BTreeMap<String, Arc<Stored>>>;

pub(super) fn no_session() -> Error {
    sql_err("0A000", "prepared statements require a session: execute them through Db::session()")
}

fn unknown(name: &str) -> Error {
    sql_err("26000", format!("prepared statement \"{name}\" does not exist"))
}

fn find(settings: &Settings, x: &Execute) -> Result<Arc<Stored>> {
    let temp = settings.temp().ok_or_else(no_session)?;
    lock(&temp.prepared).get(&x.name).cloned().ok_or_else(|| unknown(&x.name))
}

/// `EXECUTE` w tej instrukcji: samo, pod `EXPLAIN` albo jako źródło `CREATE TABLE ... AS`.
fn inside(stmt: &Statement) -> Option<&Execute> {
    match stmt {
        Statement::Execute(x) => Some(x),
        Statement::Explain(_, inner) => inside(inner),
        Statement::CreateTableAs(c) => inside(&c.query),
        _ => None,
    }
}

impl Prepared {
    pub fn outside_session(&self) -> Error {
        no_session()
    }

    /// Czy to `EXECUTE`? Przed wykonaniem trzeba je zamienić na przygotowaną instrukcję ([`Shared::expand`]).
    pub fn runs_prepared(&self) -> bool {
        matches!(&self.0.stmt, Statement::Execute(_) | Statement::Explain(..) | Statement::CreateTableAs(_)) && inside(&self.0.stmt).is_some()
    }

    pub(crate) fn is_prepare(&self) -> bool {
        matches!(self.0.stmt, Statement::Prepare(_))
    }

    /// `DISCARD ALL` działa tylko poza transakcją.
    pub(crate) fn discards_all(&self) -> bool {
        matches!(self.0.stmt, Statement::Discard(Discard::All))
    }

    /// `LOCK TABLE`: `Some(NOWAIT)`.
    pub(crate) fn locks_tables(&self) -> Option<bool> {
        if let Statement::LockTable(l) = &self.0.stmt { Some(l.nowait) } else { None }
    }
}

pub(crate) fn discard_in_transaction() -> Error {
    sql_err("25001", "DISCARD ALL cannot run inside a transaction block")
}

pub(crate) fn lock_outside_transaction() -> Error {
    sql_err("25P01", "LOCK TABLE can only be used in transaction blocks")
}

impl SessionHandle {
    /// `DEALLOCATE` i `DISCARD` bez obiektów tymczasowych.
    pub(crate) fn forget(&self, stmt: &Statement, sync: SyncMode, known: RoleSource) -> Result<()> {
        let temp = self.current().temp_handle().ok_or_else(no_session)?;
        match stmt {
            Statement::Deallocate(Some(name)) => lock(&temp.prepared).remove(name).map(drop).ok_or_else(|| unknown(name)),
            Statement::Deallocate(None) => {
                lock(&temp.prepared).clear();
                Ok(())
            }
            // planów sesja nie ma: są wspólne i same tracą ważność
            Statement::Discard(Discard::Plans) => Ok(()),
            Statement::Discard(Discard::Sequences) => {
                *lock(&temp.sequences) = seqmem::Seen::default();
                Ok(())
            }
            Statement::Discard(Discard::All) => {
                self.command(&Statement::SetRole { session: true, role: None, local: false }, sync, known)?;
                self.reset_all();
                lock(&temp.prepared).clear();
                temp.cursors.close_all();
                *lock(&temp.sequences) = seqmem::Seen::default();
                self.notify(&Statement::Unlisten(None))
            }
            _ => Err(sql_err("XX000", "not a session command")),
        }
    }
}

impl Shared {
    /// `PREPARE`: sprawdza instrukcję, ustala typy parametrów i zapamiętuje ją w sesji. Rollback jej nie usuwa, jak w PostgreSQL.
    pub(crate) fn define<P: PageRead>(&self, p: &mut P, private: bool, prepared: &Prepared, sql: &str, settings: &Settings) -> Result<()> {
        let Statement::Prepare(new) = &prepared.0.stmt else { return Err(sql_err("XX000", "not a PREPARE statement")) };
        let temp = settings.temp().ok_or_else(no_session)?;
        let Prepare { name, types, text, start } = &**new;
        let taken = || sql_err("42P05", format!("prepared statement \"{name}\" already exists"));
        if lock(&temp.prepared).contains_key(name) {
            return Err(taken());
        }
        let mut declared = Vec::with_capacity(types.len());
        if !types.is_empty() {
            self.reading(p, private, settings, &[], |p, env| {
                let session = Session::new(p, &env.shared.objects, private, false).with_search_path(env.search_path());
                let b = env.binder(&session);
                types.iter().try_for_each(|ty| b.resolve_type_name(ty).map(|ty| declared.push(Some(ty))))
            })
            .map_err(|e| e.with_char_position(sql))?;
        }
        let inner = Prepared(self.parse(text).map_err(|e| shifted(e, &sql[..*start]))?);
        let used = inner.0.params;
        declared.resize(declared.len().max(used), None);
        let found = self.describe_typed(p, private, &inner, text, &vec![Value::Null; used], &declared[..used], settings).map_err(|e| shifted(e, &sql[..*start]))?;
        let types = found.params.iter().copied().chain(declared[used..].iter().map(|t| t.unwrap_or(DataType::Text))).collect();
        let results = found.columns.map(|c| c.iter().map(|c| c.data_type).collect());
        let stored = Stored { text: text.clone(), source: sql.to_string(), types, results, used, since: super::now(), uses: AtomicU64::new(0) };
        match lock(&temp.prepared).entry(name.clone()) {
            std::collections::btree_map::Entry::Occupied(_) => Err(taken()),
            std::collections::btree_map::Entry::Vacant(v) => {
                v.insert(Arc::new(stored));
                Ok(())
            }
        }
    }

    /// `EXECUTE` jako zwykła instrukcja: jej tekst i wartości parametrów.
    pub(crate) fn expand<P: PageRead>(&self, p: &mut P, private: bool, prepared: &Prepared, sql: &str, params: &[Value], settings: &Settings) -> Result<(String, Vec<Value>)> {
        let Some(x) = inside(&prepared.0.stmt) else { return Err(sql_err("XX000", "not an EXECUTE statement")) };
        let found = find(settings, x)?;
        if !matches!(prepared.0.stmt, Statement::Execute(_) | Statement::Explain(..)) && !matches!(self.parse(&found.text)?.stmt, Statement::Select(_)) {
            return Err(sql_err("42809", "prepared statement is not a SELECT"));
        }
        let values = self.reading(p, private, settings, params, |p, env| {
            let args = arguments(p, env, x, &found.types)?;
            let cx = env.cx_read_only(Source::Borrowed(p));
            let values = args.iter().map(|e| Ok(eval(e, &[], Some(&cx))?.into_owned())).collect::<Result<Vec<_>>>()?;
            Ok((values, base_type::with_casts(&found.text, |i| found.types.get(i).copied())?))
        });
        let (mut values, cast) = values.map_err(|e| e.with_char_position(sql))?;
        values.truncate(found.used);
        found.uses.fetch_add(1, Relaxed);
        Ok((format!("{}{}{}", &sql[..x.start], cast.as_deref().unwrap_or(&found.text), &sql[x.end..]), values))
    }

    /// Wykonuje `op` poza instrukcją, z tym, co widziałaby instrukcja tej sesji.
    fn reading<P: PageRead, T>(&self, p: &mut P, private: bool, settings: &Settings, params: &[Value], op: impl FnOnce(&mut P, Env) -> Result<T>) -> Result<T> {
        routine::enter();
        let _zone = (settings.zone.is_some() || !zone::is_default()).then(|| zone::enter(&settings.zone));
        let _acting = roles::enter(settings.identity());
        let _seen = seqmem::enter(settings);
        let (enums, domains) = self.objects.type_maps(p, private)?;
        let (_enums, _domains) = (enum_type::enter(enums), domain::enter(domains));
        let _texts = tsobject::in_path(settings.search_path());
        composite::check_params(params)?;
        let clock = OnceCell::new();
        op(p, Env { shared: self, params, now: &clock, private, settings, ctes: None, changes: None, deferred: None, vars: None, tx_control: false, read_only_fn: true, in_use: None })
    }
}

/// Błąd z tekstu za `AS` z miejscem w całym `PREPARE`.
fn shifted(mut e: Error, before: &str) -> Error {
    if let Error::Sql(s) = &mut e {
        s.position = s.position.map(|p| p + before.chars().count());
    }
    e
}

/// Argumenty `EXECUTE` zamienione na typy parametrów.
fn arguments<P: PageRead>(p: &mut P, env: Env, x: &Execute, types: &[DataType]) -> Result<Vec<super::expr::Bound>> {
    if x.args.len() != types.len() {
        let e = sql_err_at("42601", format!("wrong number of parameters for prepared statement \"{}\"", x.name), x.start);
        return Err(e.with_detail(format!("Expected {} parameters but got {}.", types.len(), x.args.len())));
    }
    let session = Session::new(p, &env.shared.objects, env.private, false).with_search_path(env.search_path());
    let b = env.binder(&session);
    let one = |(i, (e, ty)): (usize, (&super::ast::Expr, &DataType))| {
        let bound = b.bind(e)?;
        let from = bound.1;
        b.assign_bound(bound, "", *ty).map_err(|e| match from {
            Ty::Is(from) if e.sqlstate() == "42804" => {
                let name = enum_type::display_type_name;
                sql_err("42804", format!("parameter ${} of type {} cannot be coerced to the expected type {}", i + 1, name(from), name(*ty)))
                    .with_hint("You will need to rewrite or cast the expression.")
            }
            _ => e,
        })
    };
    x.args.iter().zip(types).enumerate().map(one).collect()
}

/// Kolumny wyniku `EXECUTE` dla opisu instrukcji; typy swoich parametrów dostają przy okazji argumenty.
pub(super) fn describe<P: PageRead>(p: &mut P, env: Env, x: &Execute) -> Result<Vec<super::ColumnInfo>> {
    let found = find(env.settings, x)?;
    arguments(p, env, x, &found.types)?;
    let inner = Prepared(env.shared.parse(&found.text)?);
    let types: Vec<_> = found.types[..found.used].iter().map(|t| Some(*t)).collect();
    let described = env.shared.describe_typed(p, env.private, &inner, &found.text, &vec![Value::Null; found.used], &types, env.settings);
    let described = described.map_err(|mut e| {
        if let Error::Sql(s) = &mut e {
            s.position = None; // to miejsce w innym tekście
        }
        e
    })?;
    Ok(described.columns.unwrap_or_default())
}

/// `DISCARD TEMP`.
pub(super) fn discard_temp(w: &mut WriteView, env: Env) -> Result<()> {
    let Some(temp) = env.settings.temp().filter(|t| t.is_active()) else { return Ok(()) };
    let _guard = privileges::trusted();
    if super::catalog::schema_exists(&mut *w, &temp.schema)? {
        ddl::drop_schema_contents(w, env, &temp.schema, 0)?;
        privileges::tidy(w)?;
    }
    Ok(())
}

/// `LOCK TABLE`. Pisze jedna transakcja naraz, więc samą blokadą jest pisarz trzymany do końca transakcji. Mocne tryby czekają jeszcze na tych,
/// którzy mają zajęte wiersze tej tabeli, a przy kilku piszących naraz na bazę dla siebie. Czytelników nic nie zatrzymuje.
#[inline(never)]
pub(super) fn lock_table(w: &mut WriteView, env: Env, l: &LockTable) -> Result<()> {
    let mut tables: Vec<Arc<Table>> = Vec::new();
    for name in &l.tables {
        match env.lockable(w, name, false)? {
            Relation::Table(t) => {
                allowed(w, env, l, || Object::table(&t))?;
                tables.push(t);
            }
            Relation::View(v) => {
                allowed(w, env, l, || Object::view(&v))?;
                under(w, env, v, &mut tables)?;
            }
        }
    }
    for i in 0..tables.len() {
        if tables[i].has_family() {
            let mut parts = ddl::partitions::descendants(w, &tables[i])?;
            parts.extend(inherit::descendants(w, &tables[i])?);
            tables.extend(parts.into_iter().map(Arc::new));
        }
    }
    if !l.mode.stops_writers() {
        return Ok(());
    }
    for t in &tables {
        if l.nowait && rowlock::is_held(t.id) {
            return Err(sql_err("55P03", format!("could not obtain lock on relation \"{}\"", t.name)));
        }
        rowlock::table(t.id, &t.name)?;
    }
    rowlock::whole()
}

/// Tabele, z których czyta widok, także przez inne widoki. Praw do nich nikt już nie sprawdza: ma je właściciel widoku.
fn under(w: &mut WriteView, env: Env, v: Arc<View>, tables: &mut Vec<Arc<Table>>) -> Result<()> {
    let mut left = vec![v];
    while let Some(v) = left.pop() {
        for d in &v.deps {
            let part = |text: &str| Name { text: text.to_string(), pos: 0 };
            let name = ObjectName::qualified(part(&d.schema), part(&d.relation));
            if let Some(t) = env.shared.objects.resolve_table(w, env.private, env.search_path(), &name)? {
                tables.push(t);
            } else if let Some(v) = env.shared.objects.resolve_view(w, env.private, env.search_path(), &name)? {
                left.push(v);
            }
        }
    }
    Ok(())
}

fn allowed(w: &mut WriteView, env: Env, l: &LockTable, object: impl Fn() -> Object) -> Result<()> {
    use super::ast::TableLock;
    let mut rights = vec![privileges::UPDATE, privileges::DELETE, privileges::TRUNCATE, privileges::MAINTAIN];
    if l.mode <= TableLock::RowExclusive {
        rights.push(privileges::INSERT);
    }
    if l.mode == TableLock::AccessShare {
        rights.push(privileges::SELECT);
    }
    for r in rights {
        if env.shared.objects.allows(&mut *w, env.private, &object, r)? {
            return Ok(());
        }
    }
    Err(privileges::denied(&object()))
}

/// `ANALYZE`: statystyk nie ma, bo planer szacuje z samych drzew; sprawdzane są tylko nazwy.
pub(super) fn analyze(w: &mut WriteView, env: Env, tables: &[ObjectName]) -> Result<()> {
    tables.iter().try_for_each(|n| env.lockable(w, n, true).map(drop))
}
