//! Kursory sesji (0.14.0, 26d): `DECLARE`, `FETCH`, `MOVE`, `CLOSE` i zmienne `refcursor` w PL/pgSQL.
//!
//! Kursor ma od razu wszystkie wiersze: widzi stan z chwili otwarcia, a późniejsze zmiany nic w nim nie psują. `FETCH`, `MOVE` i `CLOSE` nie
//! potrzebują więc bazy, tylko sesji ([`Temp`](super::temp::Temp)), i działają obok trwającej transakcji czytającej i piszącej tak samo.
//! Kursor bez `WITH HOLD` znika z końcem transakcji, a w autocommit z końcem instrukcji.
//!
//! Funkcje PL/pgSQL otwierają kursory w tym samym miejscu, dlatego otwarty w funkcji można czytać po jej zakończeniu. Bez sesji
//! ([`Db::query`](crate::Db::query)) mają zastępcze miejsce w zmiennej wątku, które znika razem z najbardziej zewnętrzną funkcją ([`Inside`]).

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt;

use super::ast::{BinOp, Declare, Direction, Expr, Fetch, Name, Select, SelectItem, Statement};
use super::domain::DomainMap;
use super::enum_type::EnumMap;
use super::exec::{Env, Rows};
use super::collation::Derivation;
use super::expr::{Binder, Bound, Ty, Typed, binary, typed};
use super::plpgsql::Shape as Columns;
use super::record;
use super::types::{DataType, Value};
use super::zone::SessionZone;
use super::{ColumnInfo, domain, enum_type, seqmem};
use crate::cache::lock;
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::sync::atomic::{AtomicBool, Ordering::Relaxed};
use crate::sync::{Arc, Mutex};

/// To, co w kursorze się nie zmienia.
pub(crate) struct Content {
    pub columns: Arc<[ColumnInfo]>,
    /// Te same kolumny dla zmiennych PL/pgSQL.
    pub shape: Arc<Columns>,
    /// Za kolumnami może stać jeszcze wiersz z kluczami tabel ([`Expr::RowKeys`]).
    pub rows: super::spill::IndexedSpill,
    pub enums: Option<Arc<EnumMap>>,
    pub domains: Option<Arc<DomainMap>>,
    /// Instrukcja albo zapytanie, które go otworzyło (`pg_cursors.statement`).
    pub source: String,
    pub scroll: Option<bool>,
    pub hold: bool,
    pub binary: bool,
    pub since: i64,
}

impl Content {
    pub fn new(columns: Arc<[ColumnInfo]>, rows: Vec<Vec<Value>>, source: String) -> Content {
        Content::from_spill(columns, super::spill::IndexedSpill::in_memory(rows), source)
    }

    pub(crate) fn from_spill(columns: Arc<[ColumnInfo]>, rows: super::spill::IndexedSpill, source: String) -> Content {
        let shown = columns.iter().take_while(|c| c.name != KEYS).count();
        let columns: Arc<[ColumnInfo]> = if shown == columns.len() { columns } else { columns[..shown].into() };
        let shape = Arc::new(columns.iter().map(|c| (c.name.clone(), c.data_type)).collect());
        let (enums, domains) = (enum_type::current(), domain::current());
        Content { columns, shape, rows, enums, domains, source, scroll: None, hold: false, binary: false, since: seqmem::statement_start() }
    }

    /// Widoczne kolumny wiersza.
    pub fn row(&self, i: usize) -> Result<Vec<Value>> {
        let mut r = self.rows.get(i)?.ok_or_else(|| Error::Corruption("cursor row out of range".into()))?;
        r.truncate(self.columns.len());
        Ok(r)
    }
}

#[derive(Clone)]
pub(crate) struct Portal {
    pub content: Arc<Content>,
    /// Bieżący wiersz: `-1` przed pierwszym, liczba wierszy za ostatnim.
    pos: isize,
    /// Kolejny numer w sesji: savepoint pamięta ostatni i usuwa późniejsze.
    serial: u64,
    /// Przeżył już zatwierdzenie transakcji, w której powstał (`WITH HOLD`).
    kept: bool,
}

impl fmt::Debug for Portal {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Portal {{ serial: {}, pos: {} }}", self.serial, self.pos)
    }
}

type Portals = BTreeMap<String, Portal>;

#[derive(Debug, Default)]
struct List {
    portals: Portals,
    serial: u64,
    /// Ile kursorów dostało nazwę od nas.
    unnamed: u64,
}

/// Otwarte kursory jednej sesji.
#[derive(Debug, Default)]
pub(crate) struct Cursors {
    /// Czy sesja miała już jakiś kursor? Pytane przy każdej instrukcji, więc bez blokady.
    used: AtomicBool,
    block: AtomicBool,
    list: Mutex<List>,
}

/// Kursory w chwili savepointu albo przed instrukcją.
#[derive(Debug, Clone, Default)]
pub(crate) struct Mark {
    serial: u64,
    /// Wszystkie z pozycjami; tylko dla instrukcji, która może zacząć się od nowa.
    all: Option<Portals>,
}

/// Wiersze, przez które przeszedł `FETCH`.
pub(crate) struct Moved {
    pub content: Arc<Content>,
    pub rows: Vec<usize>,
    /// Liczba wierszy dla `MOVE` i `ROW_COUNT`.
    pub count: u64,
}

impl Cursors {
    pub(crate) fn begin_block(&self) {
        self.block.store(true, Relaxed);
    }

    pub(crate) fn in_block(&self) -> bool {
        self.block.load(Relaxed)
    }

    pub(crate) fn end_block(&self, commit: bool) {
        self.block.store(false, Relaxed);
        self.finish(commit);
    }

    /// Koniec instrukcji; w autocommit także koniec transakcji.
    pub(crate) fn end_statement(&self, ok: bool) {
        if !self.in_block() {
            self.finish(ok);
        }
    }

    /// Koniec transakcji, także `COMMIT` i `ROLLBACK` w procedurze.
    pub(crate) fn finish(&self, commit: bool) {
        if self.used.load(Relaxed) {
            lock(&self.list).portals.retain(|_, p| {
                p.kept |= commit && p.content.hold;
                p.kept
            });
        }
    }

    pub(crate) fn mark(&self) -> Mark {
        let serial = if self.used.load(Relaxed) { lock(&self.list).serial } else { 0 };
        Mark { serial, all: None }
    }

    pub(crate) fn mark_all(&self) -> Mark {
        if !self.used.load(Relaxed) {
            return Mark::default();
        }
        let list = lock(&self.list);
        Mark { serial: list.serial, all: Some(list.portals.clone()) }
    }

    /// `ROLLBACK TO SAVEPOINT`: kursory otwarte później znikają. Zamknięte nie wracają, a pozycje zostają, jak w PostgreSQL.
    pub(crate) fn restore(&self, mark: &Mark) {
        if self.used.load(Relaxed) {
            lock(&self.list).portals.retain(|_, p| p.serial <= mark.serial);
        }
    }

    /// Instrukcja zacznie się od nowa.
    pub(crate) fn restore_all(&self, mark: &Mark) {
        if self.used.load(Relaxed) {
            lock(&self.list).portals = mark.all.clone().unwrap_or_default();
        }
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.used.load(Relaxed) && lock(&self.list).portals.contains_key(name)
    }

    /// Otwiera kursor; bez nazwy dostaje ją od nas, jak w PostgreSQL. Zwraca nazwę.
    pub(crate) fn open(&self, name: Option<String>, content: Content) -> Result<String> {
        self.used.store(true, Relaxed);
        let mut list = lock(&self.list);
        let name = match name {
            Some(n) if list.portals.contains_key(&n) => return Err(sql_err("42P03", format!("cursor \"{n}\" already exists"))),
            Some(n) => n,
            None => loop {
                list.unnamed += 1;
                let n = format!("<unnamed portal {}>", list.unnamed);
                if !list.portals.contains_key(&n) {
                    break n;
                }
            },
        };
        list.serial += 1;
        let serial = list.serial;
        list.portals.insert(name.clone(), Portal { content: Arc::new(content), pos: -1, serial, kept: false });
        Ok(name)
    }

    pub(crate) fn close(&self, name: &str) -> Result<()> {
        lock(&self.list).portals.remove(name).map(drop).ok_or_else(|| unknown(name))
    }

    pub(crate) fn close_all(&self) {
        lock(&self.list).portals.clear();
    }

    pub(crate) fn content(&self, name: &str) -> Result<Arc<Content>> {
        lock(&self.list).portals.get(name).map(|p| p.content.clone()).ok_or_else(|| unknown(name))
    }

    /// Przesuwa kursor. `moving` = `MOVE`, które wierszy nie potrzebuje.
    pub(crate) fn walk(&self, name: &str, dir: Direction, count: i64, moving: bool) -> Result<Moved> {
        let mut list = lock(&self.list);
        let p = list.portals.get_mut(name).ok_or_else(|| unknown(name))?;
        let content = p.content.clone();
        let mut walk = Walk { pos: p.pos, len: content.rows.len() as isize, forward_only: content.scroll == Some(false) };
        let step = walk.go(dir, count, moving)?;
        p.pos = walk.pos;
        let count = step.count as u64;
        let rows = match step {
            _ if moving => Vec::new(),
            Step { forward: true, first, count } => (first..first + count).map(|i| i as usize).collect(),
            Step { first, count, .. } => (0..count).map(|i| (first - i) as usize).collect(),
        };
        Ok(Moved { content, rows, count })
    }

    /// Lista dla `pg_cursors`.
    pub(crate) fn all(&self) -> Vec<(String, Arc<Content>)> {
        lock(&self.list).portals.iter().map(|(n, p)| (n.clone(), p.content.clone())).collect()
    }

    /// Klucz wiersza tabeli `table`, na którym stoi kursor (`WHERE CURRENT OF`).
    fn current(&self, name: &str, table: u32, table_name: &str) -> Result<Vec<Value>> {
        let list = lock(&self.list);
        let p = list.portals.get(name).ok_or_else(|| unknown(name))?;
        if p.kept {
            return Err(sql_err("24000", format!("cursor \"{name}\" is held from a previous transaction")));
        }
        let unusable = || sql_err("24000", format!("cursor \"{name}\" is not a simply updatable scan of table \"{table_name}\""));
        let off_row = || sql_err("24000", format!("cursor \"{name}\" is not positioned on a row"));
        let Some(row) = usize::try_from(p.pos).ok().map(|i| p.content.rows.get(i)).transpose()?.flatten() else {
            return Err(off_row());
        };
        let Some(Value::Record(tables)) = row.get(p.content.columns.len()) else { return Err(unusable()) };
        let mut found = tables.values().iter().filter_map(|v| if let Value::Record(r) = v { Some(r.values()) } else { None });
        let mine = |v: &&[Value]| matches!(v.first(), Some(Value::BigInt(id)) if *id == i64::from(table));
        let key = found.find(mine).ok_or_else(unusable)?;
        if found.any(|v| mine(&v)) {
            return Err(unusable()); // ta sama tabela dwa razy
        }
        if key[1..].iter().any(Value::is_null) {
            return Err(off_row()); // strona NULL-i złączenia zewnętrznego
        }
        Ok(key[1..].to_vec())
    }
}

/// Wynik jednego przejścia: `count` wierszy od `first` w tę albo drugą stronę.
struct Step {
    forward: bool,
    first: isize,
    count: isize,
}

/// Poruszanie się po wierszach dokładnie jak w PostgreSQL (`DoPortalRunFetch`): od tego zależy, kiedy kursor bez cofania zgłosi błąd.
struct Walk {
    pos: isize,
    len: isize,
    forward_only: bool,
}

impl Walk {
    fn no_backward(&self) -> Result<()> {
        if self.forward_only {
            return Err(sql_err("55000", "cursor can only scan forward").with_hint("Declare it with SCROLL option to enable backward scan."));
        }
        Ok(())
    }

    fn rewind(&mut self) -> Result<()> {
        if self.pos != -1 {
            self.no_backward()?;
            self.pos = -1;
        }
        Ok(())
    }

    fn forward(&mut self, n: i64) -> Step {
        let first = self.pos + 1;
        let n = isize::try_from(n).unwrap_or(isize::MAX);
        let count = n.min((self.len - first).max(0));
        self.pos = if count < n { self.len } else { self.pos + n };
        Step { forward: true, first, count }
    }

    fn backward(&mut self, n: i64) -> Result<Step> {
        self.no_backward()?;
        let first = self.pos - 1;
        let n = isize::try_from(n).unwrap_or(isize::MAX);
        let count = n.min((first + 1).max(0));
        self.pos = if count < n { -1 } else { self.pos - n };
        Ok(Step { forward: false, first, count })
    }

    fn go(&mut self, dir: Direction, n: i64, moving: bool) -> Result<Step> {
        let none = Step { forward: true, first: 0, count: 0 };
        let (forward, n) = match dir {
            Direction::Absolute if n > 0 => {
                let before = (self.pos + 1).min(self.len) as i64;
                if n - 1 <= before / 2 {
                    self.rewind()?;
                    self.forward(n - 1);
                } else if n <= self.pos as i64 + 1 {
                    self.backward(self.pos as i64 + 2 - n)?;
                } else {
                    self.forward(n - self.pos as i64 - 2);
                }
                return Ok(self.forward(1));
            }
            Direction::Absolute if n < 0 => {
                self.forward(i64::MAX);
                if n < -1 {
                    self.backward(n.saturating_neg() - 1)?;
                }
                return self.backward(1);
            }
            Direction::Absolute => {
                self.rewind()?;
                return Ok(none);
            }
            Direction::Relative if n > 0 => {
                self.forward(n - 1);
                return Ok(self.forward(1));
            }
            Direction::Relative if n < 0 => {
                if n < -1 {
                    self.backward(n.saturating_neg() - 1)?;
                }
                return self.backward(1);
            }
            Direction::Relative => (true, 0),
            Direction::Forward => (n >= 0, n.saturating_abs()),
            Direction::Backward => (n < 0, n.saturating_abs()),
        };
        // zero = jeszcze raz bieżący wiersz
        if n == 0 {
            if !(0..self.len).contains(&self.pos) {
                return Ok(none);
            }
            if !moving {
                self.no_backward()?;
            }
            return Ok(Step { forward: true, first: self.pos, count: 1 });
        }
        if forward { Ok(self.forward(n)) } else { self.backward(n) }
    }
}

fn unknown(name: &str) -> Error {
    sql_err("34000", format!("cursor \"{name}\" does not exist"))
}

pub(super) fn no_session() -> Error {
    sql_err("0A000", "cursors require a session: execute them through Db::session()")
}

thread_local! {
    /// Kursory funkcji wykonywanych bez sesji.
    static LOCAL: Cursors = const { Cursors { used: AtomicBool::new(false), block: AtomicBool::new(false), list: Mutex::new(List { portals: BTreeMap::new(), serial: 0, unnamed: 0 }) } };
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Trwa wykonanie funkcji PL/pgSQL.
pub(crate) struct Inside;

impl Inside {
    pub(crate) fn enter() -> Inside {
        DEPTH.set(DEPTH.get() + 1);
        Inside
    }
}

impl Drop for Inside {
    fn drop(&mut self) {
        DEPTH.set(DEPTH.get() - 1);
        if DEPTH.get() == 0 {
            LOCAL.with(|c| {
                if c.used.swap(false, Relaxed) {
                    *lock(&c.list) = List::default();
                }
            });
        }
    }
}

/// Kursory bieżącej instrukcji.
pub(crate) fn with<T>(op: impl FnOnce(&Cursors) -> Result<T>) -> Result<T> {
    match seqmem::current_session() {
        Some(t) => op(&t.cursors),
        None if DEPTH.get() > 0 => LOCAL.with(op),
        None => Err(no_session()),
    }
}

/// `FETCH`, `MOVE` albo `CLOSE`.
pub(super) fn run(cursors: &Cursors, stmt: &Statement, zone: &Option<Arc<SessionZone>>) -> Result<(u64, Option<Rows<'static>>)> {
    match stmt {
        Statement::Fetch(Fetch { cursor, dir, count, moving }) => {
            let Moved { content: c, rows, count } = cursors.walk(cursor, *dir, *count, *moving)?;
            if *moving {
                return Ok((count, None));
            }
            let rows = rows.into_iter().map(|i| c.row(i)).collect::<Result<Vec<_>>>()?;
            Ok((count, Some(Rows::kept(c.columns.clone(), rows, c.enums.clone(), c.domains.clone()).in_zone(zone))))
        }
        Statement::CloseCursor(Some(name)) => cursors.close(name).map(|()| (0, None)),
        Statement::CloseCursor(None) => {
            cursors.close_all();
            Ok((0, None))
        }
        _ => Err(sql_err("XX000", "not a cursor command")),
    }
}

/// Kolumny, które da `FETCH`.
pub(super) fn describe(env: Env, stmt: &Statement) -> Result<Vec<ColumnInfo>> {
    match stmt {
        Statement::Fetch(f) if !f.moving => {
            let temp = env.settings.temp().ok_or_else(no_session)?;
            Ok(temp.cursors.content(&f.cursor)?.columns.to_vec())
        }
        _ => Ok(Vec::new()),
    }
}

/// `DECLARE`: `rows` = całe zapytanie policzone na snapshocie albo w transakcji piszącej.
pub(super) fn declare(env: Env, d: &Declare, encrypted: bool, rows: impl FnOnce() -> Result<Rows<'static>>) -> Result<()> {
    with(|cursors| {
        if !d.hold && !cursors.in_block() && DEPTH.get() == 0 {
            return Err(sql_err("25P01", "DECLARE CURSOR can only be used in transaction blocks"));
        }
        if d.name.is_empty() {
            return Err(sql_err("34000", "invalid cursor name: must not be empty"));
        }
        if cursors.contains(&d.name) {
            return Err(sql_err("42P03", format!("cursor \"{}\" already exists", d.name)));
        }
        env.now.get_or_init(super::now);
        let rows = rows()?;
        let columns = rows.shared_columns();
        let mut spilled = super::spill::IndexedSpill::new(env.settings.work_mem(), encrypted);
        for r in rows {
            spilled.push(r?.into_values())?;
        }
        spilled.finish()?;
        let content = Content { scroll: d.scroll, hold: d.hold, binary: d.binary, ..Content::from_spill(columns, spilled, d.source.clone()) };
        cursors.open(Some(d.name.clone()), content).map(drop)
    })
}

/// Nazwa ukrytej kolumny z kluczami. Użytkownik nie może mieć takiej: nazwa nie może zawierać znaku zerowego.
const KEYS: &str = "\0keys";

/// Dopisuje do zapytania kursora ukrytą kolumnę z kluczami wierszy tabel, dzięki której działa `WHERE CURRENT OF`. Zapytania, w których wiersz
/// wyniku nie jest wierszem tabeli, zostają bez niej.
pub(super) fn with_keys(s: &mut Select) {
    let plain = s.set.is_none() && !s.distinct && !s.is_grouped() && s.having.is_none() && s.from.is_some();
    // `VALUES` też jest listą wyrażeń, ale bez FROM
    if plain {
        s.items.push(SelectItem::Expr { expr: Expr::RowKeys, alias: Some(KEYS.into()), end: 0 });
    }
}

pub(super) fn has_keys(s: &Select) -> bool {
    matches!(s.items.last(), Some(SelectItem::Expr { expr: Expr::RowKeys, .. }))
}

pub(super) fn without_keys(query: &mut Statement) {
    if let Statement::Select(s) = query
        && has_keys(s)
    {
        s.items.pop();
    }
}

impl Binder<'_> {
    /// [`Expr::RowKeys`]: wiersz, w którym na każdą tabelę z kluczem głównym przypada `(numer tabeli, klucz...)`.
    #[cold]
    #[inline(never)]
    pub(super) fn row_keys(&self) -> Typed {
        let field = |ty: DataType, deriv: Derivation| record::Field { name: String::new(), ty, deriv };
        let row = |parts: Vec<Bound>, fields: Vec<record::Field>| record::build_as(parts, record::Shape::new(fields), false, Vec::new());
        let (mut parts, mut fields) = (Vec::new(), Vec::new());
        for t in self.tables.iter().filter(|t| !t.table.schema.is_empty() && !t.table.primary_key.is_empty()) {
            let key: Result<Vec<Bound>> = t.table.primary_key.iter().map(|&c| t.value(c)).collect();
            let Ok(mut key) = key else { continue }; // rola nie może czytać klucza
            key.insert(0, Bound::Const(Value::BigInt(t.table.id.into())));
            let types = t.table.primary_key.iter().map(|&c| &t.table.columns[c]).map(|c| field(c.ty, c.derivation()));
            let (e, _, d) = row(key, std::iter::once(field(DataType::BigInt, Derivation::None)).chain(types).collect());
            parts.push(e);
            fields.push(field(DataType::Record, d));
        }
        row(parts, fields)
    }

    /// `WHERE CURRENT OF kursor`: porównanie klucza głównego zmienianej tabeli z kluczem wiersza, na którym stoi kursor.
    #[cold]
    #[inline(never)]
    pub(super) fn current_of(&self, name: &Name) -> Result<Typed> {
        let Some(t) = self.tables.first() else { return Err(sql_err("XX000", "WHERE CURRENT OF without a table")) };
        // w PL/pgSQL to zwykle zmienna z nazwą kursora
        let cursor = match self.vars.map(|v| v.find(None, name)).transpose()?.flatten() {
            Some((Bound::Const(Value::Text(s)), Ty::Is(DataType::RefCursor | DataType::Text), _)) => s,
            Some((Bound::Const(Value::Null), Ty::Is(DataType::RefCursor), _)) => return Err(null_variable(&name.text)),
            _ => name.text.clone(),
        };
        if t.table.id == 0 {
            return Err(sql_err_at("0A000", "WHERE CURRENT OF on a view is not supported", name.pos));
        }
        if t.table.primary_key.is_empty() {
            return Err(sql_err_at("0A000", format!("WHERE CURRENT OF requires a primary key on table \"{}\"", t.table.name), name.pos));
        }
        if super::exec::describing() {
            return Ok(typed(Bound::Const(Value::Boolean(true)), Ty::Is(DataType::Boolean)));
        }
        let key = with(|c| c.current(&cursor, t.table.id, &t.table.name))?;
        let mut all = Vec::with_capacity(key.len());
        for (&c, v) in t.table.primary_key.iter().zip(key) {
            let column = &t.table.columns[c];
            let left = (t.value(c)?, Ty::Is(column.ty), column.derivation());
            all.push(binary(BinOp::Eq, left, (Bound::Const(v), Ty::Is(column.ty), column.derivation()))?.0);
        }
        let all = if all.len() == 1 { all.swap_remove(0) } else { Bound::And(all) };
        Ok(typed(all, Ty::Is(DataType::Boolean)))
    }
}

/// Zmienna `refcursor`, do której nic nie przypisano.
pub(super) fn null_variable(name: &str) -> Error {
    sql_err("22004", format!("cursor variable \"{name}\" is null"))
}
