//! Wykonywanie instrukcji SQL na widoku stron (snapshot czytelnika albo transakcja pisarza).

pub mod copy;
mod describe;
mod spots;

use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Index;
use super::tsobject;
use crate::sync::{Arc, Mutex};

use super::record::RecordOp;
use super::Shared;
use super::access;
use super::arrayfn::{self, Part};
use super::ast::*;
use super::catalog::{self, PolicyCommand, Sequence, Table, View};
use super::codec::{Columns, Entries, decode_columns_into, decode_row, encode_row, encode_row_into, index_entries, index_entry, index_entry_into, index_target, part_values, patch_row_into, push_key_collated, row_key, row_key_into};
use super::collation::{Collation, Derivation};
use super::ddl::{self, join_names};
use super::domain::{self, DomainMap, TypeChecks};
use super::enum_type::{self, EnumMap};
use super::gist;
use super::matview;
use super::operator;
use super::explain;
use super::extension;
use super::expr::{Binder, Bound, Lookup, Merged, RunSubquery, ScopeTable, TableRow, Session, SharedRow, Subqueries, Subquery, SubqueryKind, Ty, assign, eval, eval_bool, in_schema, typed};
use super::foreign::{self, Deferred, Effects};
use super::parser::{ChangeKind, Parsed, PlanKey, SharedChange, SharedPlan};
use super::policy::{self, Rules, Subject};
use super::privileges::{self, Object, Writes};
use super::roles;
use super::routine::{self, Host, InUse};
use super::partition;
use super::plan::{self, Context, bind_items_with_derivations};
use super::run::{Cx, KeyedRow, Query, bucket, column_set, mark, project};
use super::sets::Ctes;
use super::trigger::{self, Event, RowRunner};
use super::types::{DataType, Value};
use super::view;
use super::seqmem;
use super::zone::{self, RowsZone, SessionZone};
use crate::btree::{BTree, MAX_KEY_SIZE, Root, Source};
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::interrupt;
use crate::pager::{PageRead, ReadSnapshot, WriteView};
use crate::rowlock::{self, Mode};

pub(crate) use copy::{copy_piece, copy_to, open_script};
pub use describe::{Description, Open, Settled};
pub(super) use spots::{Change, Spots};
pub(super) use describe::{describe, describing, expected_type, infer, preferred_moment, unset};

// ---------------------------------------------------------------- wynik zapytania

/// Result column metadata.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ColumnInfo {
    /// Column name.
    pub name: String,
    /// Column data type.
    pub data_type: DataType,
}

/// A single result row accessible by index (`row[0]`) or exact column name (`row.get("name")`).
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    columns: Arc<[ColumnInfo]>,
    values: Vec<Value>,
}

impl Row {
    /// Returns the value of the first column matching `name` (case-sensitive).
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.columns.iter().position(|c| c.name == name).map(|i| &self.values[i])
    }

    /// Returns the number of columns in the row.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Returns whether the row has zero columns.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Returns the column values as a slice.
    pub fn values(&self) -> &[Value] {
        &self.values
    }

    pub fn into_values(self) -> Vec<Value> {
        self.values
    }

    pub fn columns(&self) -> &[ColumnInfo] {
        &self.columns
    }
}

impl Index<usize> for Row {
    type Output = Value;
    fn index(&self, i: usize) -> &Value {
        &self.values[i]
    }
}

/// Lazy row iterator returned by `SELECT` queries.
pub struct Rows<'a> {
    columns: Arc<[ColumnInfo]>,
    state: State<'a>,
    /// Strefa sesji, w której działa zapytanie (wiersze powstają dopiero przy czytaniu).
    zone: Option<Arc<SessionZone>>,
    /// Role, z którymi działa instrukcja (`current_user` w wierszach czytanych później).
    acting: roles::Identity,
    /// Mapa typów `ENUM` z chwili wykonania zapytania (do nazw kolumn i leniwego czytania).
    enums: Option<Arc<EnumMap>>,
    /// Mapa domen z chwili wykonania zapytania (do leniwego czytania i protokołu).
    domains: Option<Arc<DomainMap>>,
    /// Ścieżka, na której zapytanie szuka własnych konfiguracji pełnego tekstu.
    path: Option<Arc<[String]>>,
    /// Sesja, której numery z sekwencji widzi `currval` przy leniwym czytaniu.
    seen: seqmem::Reading,
}

impl std::fmt::Debug for Rows<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rows").field("columns", &self.columns).finish_non_exhaustive()
    }
}

enum State<'a> {
    Running(Box<(Cx<'a>, Query)>),
    /// `COPY ... TO STDOUT`: wynikiem są kawałki tekstu z tych wierszy.
    Copy(Box<(Cx<'a>, Query)>, Box<copy::Output>),
    /// Wiersze już policzone (zapytanie w transakcji piszącej).
    Ready(std::vec::IntoIter<Row>),
    /// Wiersze już policzone i rozlane na dysk (`work_mem`).
    Spilled(Box<super::spill::SpillListReader>),
    Done,
}

impl<'a> Rows<'a> {
    pub(crate) fn ready(columns: Arc<[ColumnInfo]>, rows: Vec<Vec<Value>>) -> Rows<'a> {
        let rows: Vec<Row> = rows.into_iter().map(|values| Row { columns: columns.clone(), values }).collect();
        Rows { columns, state: State::Ready(rows.into_iter()), zone: None, acting: roles::acting(), enums: enum_type::current(), domains: domain::current(), path: tsobject::current_path(), seen: seqmem::Reading::NONE }
    }

    pub(crate) fn spilled(columns: Arc<[ColumnInfo]>, reader: super::spill::SpillListReader) -> Rows<'a> {
        let state = match reader {
            super::spill::SpillListReader::Memory(it, _) => {
                let rows: Vec<Row> = it.map(|values| Row { columns: columns.clone(), values }).collect();
                State::Ready(rows.into_iter())
            }
            disk => State::Spilled(Box::new(disk)),
        };
        Rows { columns, state, zone: None, acting: roles::acting(), enums: enum_type::current(), domains: domain::current(), path: tsobject::current_path(), seen: seqmem::Reading::NONE }
    }

    /// Wiersze otwartego kursora, z mapami typów z chwili jego otwarcia.
    pub(super) fn kept(columns: Arc<[ColumnInfo]>, rows: Vec<Vec<Value>>, enums: Option<Arc<EnumMap>>, domains: Option<Arc<DomainMap>>) -> Rows<'a> {
        Rows { enums, domains, ..Rows::ready(columns, rows) }
    }

    pub(super) fn shared_columns(&self) -> Arc<[ColumnInfo]> {
        self.columns.clone()
    }

    /// Liczba wierszy gotowego wyniku.
    fn ready_len(&self) -> usize {
        match &self.state {
            State::Ready(rows) => rows.len(),
            State::Spilled(r) => r.len(),
            _ => 0,
        }
    }

    /// Ten sam wynik ze strefą sesji.
    pub(crate) fn in_zone(mut self, zone: &Option<Arc<SessionZone>>) -> Rows<'a> {
        self.zone.clone_from(zone);
        self
    }

    /// Strefa sesji tego wyniku – sterownik JDBC zapisuje w niej odczytane wartości.
    #[doc(hidden)]
    pub fn zone(&self) -> RowsZone {
        RowsZone(self.zone.clone())
    }

    /// Returns the column type name resolved with user-defined `ENUM` names (for example `mood` or `mood[]`).
    pub fn type_name(&self, ty: DataType) -> String {
        let _domains = domain::enter(self.domains.clone());
        enum_type::type_name_in(self.enums.as_deref(), ty)
    }

    /// Mapa typów użytkownika tego wyniku (używana przez FFI dla buforowanych kursorów).
    #[doc(hidden)]
    pub fn enums(&self) -> enum_type::RowsEnums {
        enum_type::RowsEnums::new(self.enums.clone(), self.domains.clone())
    }

    pub fn columns(&self) -> &[ColumnInfo] {
        &self.columns
    }

    /// Wiersze są już policzone, a instrukcja skończona.
    #[doc(hidden)]
    pub fn is_ready(&self) -> bool {
        matches!(self.state, State::Ready(_) | State::Spilled(_))
    }

    /// Wynik całej instrukcji sesji: jej koniec to koniec czytania.
    pub(crate) fn whole_statement(mut self) -> Self {
        self.seen.whole = true;
        self
    }

    /// Liczy wszystkie wiersze od razu i uwalnia źródło danych (po przekroczeniu `work_mem` na dysk).
    pub(crate) fn into_ready<'b>(self) -> Result<Rows<'b>> {
        let (columns, zone, acting, enums, domains, path) = (self.columns.clone(), self.zone.clone(), self.acting, self.enums.clone(), self.domains.clone(), self.path.clone());
        let (work_mem, encrypted) = match &self.state {
            State::Done => return Ok(Rows { columns, state: State::Done, zone, acting, enums, domains, path, seen: seqmem::Reading::NONE }),
            State::Ready(_) | State::Spilled(_) => {
                let state = match self.state {
                    State::Ready(it) => State::Ready(it),
                    State::Spilled(r) => State::Spilled(r),
                    _ => unreachable!(),
                };
                return Ok(Rows { columns, state, zone, acting, enums, domains, path, seen: seqmem::Reading::NONE });
            }
            State::Running(r) => (r.0.settings.work_mem(), r.0.is_encrypted()),
            State::Copy(r, _) => (r.0.settings.work_mem(), r.0.is_encrypted()),
        };
        let mut list = super::spill::SpillList::new(work_mem, encrypted);
        for r in self {
            list.push(r?.into_values())?;
        }
        let reader = list.into_reader()?;
        let state = match reader {
            super::spill::SpillListReader::Memory(it, _) => {
                let rows: Vec<Row> = it.map(|values| Row { columns: columns.clone(), values }).collect();
                State::Ready(rows.into_iter())
            }
            disk => State::Spilled(Box::new(disk)),
        };
        Ok(Rows { columns, state, zone, acting, enums, domains, path, seen: seqmem::Reading::NONE })
    }
}

impl Iterator for Rows<'_> {
    type Item = Result<Row>;

    fn next(&mut self) -> Option<Self::Item> {
        let result = match &mut self.state {
            State::Done => return None,
            State::Ready(rows) => return rows.next().map(Ok),
            State::Spilled(reader) => {
                let next = reader.next_row().transpose();
                if !matches!(next, Some(Ok(_))) {
                    self.state = State::Done;
                }
                return next.map(|r| r.map(|values| Row { columns: self.columns.clone(), values }));
            }
            state => {
                super::routine::enter();
                // UTC jest zwykle już ustawione, a zmiana strefy kosztuje
                let _zone = (self.zone.is_some() || !zone::is_default()).then(|| zone::enter(&self.zone));
                let _acting = roles::enter(self.acting);
                let _enums = self.enums.as_ref().map(|_| enum_type::enter(self.enums.clone()));
                let _domains = self.domains.as_ref().map(|_| domain::enter(self.domains.clone()));
                let _texts = self.path.as_deref().and_then(tsobject::in_path);
                let _seen = seqmem::Swapped::new(&mut self.seen.session);
                match state {
                    State::Running(r) => r.1.next(&r.0).transpose(),
                    State::Copy(r, out) => out.chunk(|| r.1.next(&r.0)).transpose(),
                    State::Ready(_) | State::Spilled(_) | State::Done => None, // są wyżej
                }
            }
        };
        if !matches!(result, Some(Ok(_))) {
            self.state = State::Done; // zwalnia snapshot od razu, nie dopiero w Drop
            self.seen.failed |= result.is_some();
            self.seen.end();
        }
        result.map(|r| r.map(|values| Row { columns: self.columns.clone(), values }))
    }
}

/// Wspólne dane wykonywanej instrukcji.
#[derive(Clone, Copy)]
pub(crate) struct Env<'a> {
    pub shared: &'a Shared,
    pub params: &'a [Value],
    /// Początek transakcji (mikrosekundy od 1970) – wartość `now()`.
    pub now: &'a OnceCell<i64>,
    /// Transakcja zmieniła schemat, więc nie może używać wspólnej pamięci opisów.
    pub private: bool,
    /// Ustawienia sesji (`SET`) obowiązujące w tej instrukcji.
    pub settings: &'a super::settings::Settings,
    /// Nazwy z WITH widoczne dla zmiany danych, która sama stoi w WITH.
    pub ctes: Option<&'a Ctes<'a>>,
    /// Wspólny stan zmian danych, gdy w jednej instrukcji (WITH) jest ich kilka.
    pub changes: Option<&'a Changes>,
    /// Sprawdzenia odkładane do końca transakcji; `None` = autocommit, w którym koniec instrukcji jest końcem transakcji.
    pub deferred: Option<&'a Mutex<Deferred>>,
    /// Zmienne/argumenty funkcji (dla DML w treści funkcji SQL i PL/pgSQL).
    pub vars: Option<&'a (dyn routine::Names + 'a)>,
    /// Czy dozwolone jest `COMMIT`/`ROLLBACK` (tylko w najwyższym `CALL`/`DO` poza jawną transakcją).
    pub tx_control: bool,
    /// Czy działamy w funkcji `STABLE`/`IMMUTABLE` (lub wołanej z niej): zapisy są zabronione (`0A000`).
    pub read_only_fn: bool,
    /// Instrukcje i wyzwalacze, w których trakcie działa ta instrukcja: ich tabel nie wolno przebudować.
    pub in_use: Option<&'a InUse<'a>>,
}

type TableKey = (String, String);
type BeganTrigger = (TableKey, Event, String);

/// Zmiany danych z jednej listy WITH. Każda czyta stan sprzed instrukcji, więc musi wiedzieć, których wierszy
/// dotknęły poprzednie: jak w PostgreSQL wiersz zmienia tylko pierwsza z nich, następne go pomijają.
#[derive(Default)]
pub(crate) struct Changes {
    /// Klucze wierszy wstawionych, zmienionych i usuniętych: ((schemat, tabela), klucz).
    touched: RefCell<HashMap<TableKey, HashSet<Vec<u8>>>>,
    /// Klucze obce: kaskady i sprawdzenia działają dopiero po wszystkich zmianach.
    effects: RefCell<Effects>,
    /// Które wyzwalacze `BEFORE ... FOR EACH STATEMENT` już się uruchomiły: `((schemat, tabela), zdarzenie, nazwa)`.
    began: RefCell<Vec<BeganTrigger>>,
}

impl<'a> Env<'a> {
    pub(super) fn search_path(&self) -> &[String] {
        self.settings.search_path()
    }

    pub(super) fn context<'b>(&'b self, session: &'b (dyn Lookup + 'b)) -> Context<'b> {
        Context { session, params: self.params, reusable: false, now: self.now, outer: None, ctes: self.ctes, level: 0, deepest: None, vars: self.vars }
    }

    /// Czy ten wiersz zmieniła już inna zmiana danych z tej samej instrukcji?
    fn is_touched(&self, t: &Table, key: &[u8]) -> bool {
        self.changes.is_some_and(|c| {
            let Ok((t, key)) = partition::place(t, key) else { return false };
            c.touched.borrow().get(&(t.schema.clone(), t.name.clone())).is_some_and(|keys| keys.contains(key))
        })
    }

    pub(super) fn touch(&self, t: &Table, key: &[u8]) {
        if let Some(c) = self.changes {
            c.touched.borrow_mut().entry((t.schema.clone(), t.name.clone())).or_default().insert(key.to_vec());
        }
    }

    /// Czy ten wyzwalacz `BEFORE ... FOR EACH STATEMENT` jeszcze nie był uruchamiany w tej instrukcji?
    pub(super) fn begins_trigger(&self, t: &Table, event: Event, name: &str) -> bool {
        let Some(c) = self.changes else { return true };
        let mut began = c.began.borrow_mut();
        let first = !began.iter().any(|((s, tbl), e, n)| *e == event && s == &t.schema && tbl == &t.name && n == name);
        if first {
            began.push(((t.schema.clone(), t.name.clone()), event, name.to_string()));
        }
        first
    }

    /// Kaskady i sprawdzenia kluczy obcych po zmianie danych; w WITH czekają na koniec całej instrukcji.
    fn settle(&self, w: &mut WriteView, effects: Effects) -> Result<()> {
        match self.changes {
            Some(c) => {
                c.effects.borrow_mut().append(effects);
                Ok(())
            }
            None => effects.settle(w, *self),
        }
    }

    /// Czy tabelę wolno zmienić: nie używa jej trwająca instrukcja i nie czekają na nią odłożone sprawdzenia?
    pub(super) fn check_unused(&self, w: &mut WriteView, schema: &str, table: &str, command: &str) -> Result<()> {
        self.check_idle(w, schema, table, command)?;
        self.deferred.map_or(Ok(()), |d| crate::cache::lock(d).check_unused(schema, table, command))
    }

    /// Czy tabeli nie używa instrukcja, w której trakcie działamy? Bez tego `EXECUTE 'DROP INDEX ...'` w wyzwalaczu zwolniłoby
    /// strony, do których zaraz trafi wiersz. Samo to wystarcza zmianom indeksów: odłożonym sprawdzeniom nie przeszkadzają.
    pub(super) fn check_idle(&self, w: &mut WriteView, schema: &str, table: &str, command: &str) -> Result<()> {
        if let Some(u) = self.in_use
            && u.contains(w, schema, table)?
        {
            return Err(sql_err("55006", format!("cannot {command} \"{table}\" because it is being used by active queries in this session")));
        }
        Ok(())
    }

    /// To, czego potrzebują wywoływane stąd funkcje i wyzwalacze.
    pub(super) fn host(&self, now: Option<i64>) -> Host<'a> {
        Host { in_use: self.in_use, read_only_fn: self.read_only_fn, ..Host::new(self.shared, self.private, now, self.deferred) }
    }

    /// Kontekst wykonania z tym, czego potrzebują funkcje użytkownika; wartości parametrów są już w planie.
    pub(super) fn cx<'b>(&self, source: Source<'b>) -> Cx<'b>
    where
        'a: 'b,
    {
        self.cx_with(source, Cow::Borrowed(&[]))
    }

    /// To samo dla planu z pamięci, który bierze wartości parametrów przy wykonaniu.
    fn cx_with<'b>(&self, source: Source<'b>, params: Cow<'b, [Value]>) -> Cx<'b>
    where
        'a: 'b,
    {
        Cx::with_params(source, params)
            .with_settings(self.settings)
            .with_host(self.host(self.now.get().copied()))
    }

    /// Kontekst dla wyrażeń zapisanych w opisie tabeli (CHECK, indeksy, WHEN, USING): funkcje użytkownika mogą czytać bazę, ale nie
    /// zmieniać. Liczymy je w środku zapisu wiersza, a PostgreSQL i tak zakłada, że ich wynik zależy tylko od argumentów.
    pub(super) fn cx_read_only<'b>(&self, source: Source<'b>) -> Cx<'b>
    where
        'a: 'b,
    {
        let host = Host { read_only_fn: true, ..self.host(self.now.get().copied()) };
        Cx::new(source).with_settings(self.settings).with_host(host)
    }

    /// Kontekst wykonania z czytaniem ze snapshotu `read` (albo z `w`), a gdy `read` jest snapshotem – z pisarzem `w`,
    /// żeby funkcje `VOLATILE` mogły zmieniać dane w trakcie `INSERT`/`UPDATE`/`DELETE`/`MERGE`.
    fn cx_rw<'b, 'r>(&self, read: &'b mut Option<&'r mut (dyn PageRead + 'r)>, w: &'b mut WriteView<'_>) -> Cx<'b>
    where
        'a: 'b,
        'r: 'b,
    {
        match read {
            Some(r) => self.cx(Source::Borrowed(&mut **r)).with_writer(w),
            None => self.cx(Source::Borrowed(w)),
        }
    }

    /// Wiązanie wyrażeń zmiany danych (bez kolumn tabeli).
    pub(super) fn binder<'b>(&'b self, session: &'b (dyn Lookup + 'b)) -> Binder<'b> {
        Binder { ctes: self.ctes, vars: self.vars, ..Binder::plain(self.params, self.now, Some(session)) }
    }

    /// Tabela albo widok zmieniany instrukcją INSERT, UPDATE lub DELETE.
    /// Cel z instrukcji, z uwzględnieniem `ONLY`.
    fn named<P: PageRead>(&self, p: &mut P, t: &TableRef) -> Result<Relation> {
        Ok(match self.relation(p, &t.name)? {
            Relation::Table(found) => Relation::Table(Table::named(found, t)),
            r => r,
        })
    }

    /// Tabela albo widok dla `LOCK TABLE` i `ANALYZE`; `stored` = także widok zmaterializowany.
    pub(super) fn lockable(&self, w: &mut WriteView, name: &ObjectName, stored: bool) -> Result<Relation> {
        let refused = |what: &str| {
            let e = sql_err_at("42809", format!("cannot lock relation \"{}\"", name.name.text), name.pos());
            Err(e.with_detail(format!("This operation is not supported for {what}.")))
        };
        if let Some(t) = self.shared.objects.resolve_table(w, self.private, self.search_path(), name)? {
            return match t.materialized {
                Some(_) if !stored => refused("materialized views"),
                _ => Ok(Relation::Table(t)),
            };
        }
        let found = self.relation(w, name);
        if !stored
            && matches!(&found, Err(e) if e.sqlstate() == "42P01")
            && self.shared.objects.resolve_sequence(w, self.private, self.search_path(), name.schema_str(), &name.name.text)?.is_some()
        {
            return refused("sequences");
        }
        found
    }

    fn relation<P: PageRead>(&self, p: &mut P, name: &ObjectName) -> Result<Relation> {
        if name.schema.is_none() && self.ctes.is_some_and(|c| c.is_transition(&name.name.text)) {
            let msg = format!("relation \"{}\" cannot be the target of a modifying statement", name.name.text);
            return Err(sql_err_at("42809", msg, name.pos()));
        }
        if name.is_catalog() && super::pg::is_catalog(&name.name.text) {
            return Err(sql_err_at("42501", format!("permission denied: \"{}\" is a system catalog", name.name.text), name.pos()));
        }
        if name.is_system() && super::system::columns(&name.name.text).is_some() {
            return Err(sql_err_at("42501", format!("permission denied for view {}", name.name.text), name.pos()));
        }
        if let Some(t) = self.shared.objects.resolve_table(p, self.private, self.search_path(), name)? {
            if t.materialized.is_some() {
                return Err(sql_err_at("42809", format!("cannot change materialized view \"{}\"", name.name.text), name.pos()));
            }
            return Ok(Relation::Table(t));
        }
        if let Some(v) = self.shared.objects.resolve_view(p, self.private, self.search_path(), name)? {
            return Ok(Relation::View(v));
        }
        if name.schema.is_none()
            && self.search_path().iter().any(|s| s == "information_schema")
            && super::system::columns(&name.name.text).is_some()
        {
            return Err(sql_err_at("42501", format!("permission denied for view {}", name.name.text), name.pos()));
        }
        let shown = match &name.schema {
            Some(s) => format!("{}.{}", s.text, name.name.text),
            None => name.name.text.clone(),
        };
        Err(sql_err_at("42P01", format!("relation \"{shown}\" does not exist"), name.pos()))
    }

    /// Czy polityki ograniczają bieżącą rolę przy tej tabeli?
    fn limited<P: PageRead>(&self, p: &mut P, t: &Table) -> Result<bool> {
        let Some(who) = privileges::reader().filter(|_| t.row_security) else { return Ok(false) };
        let (roles, access) = (self.shared.objects.roles(p, self.private)?, self.shared.objects.access(p, self.private)?);
        Ok(policy::subject(&roles, &access, who, t).is_some())
    }

    /// Tabela, która musi istnieć (wskazuje na nią klucz obcy).
    pub(super) fn existing<P: PageRead>(&self, p: &mut P, schema: &str, name: &str) -> Result<Arc<Table>> {
        let t = self.shared.objects.table_in(p, self.private, schema, name)?;
        t.ok_or_else(|| Error::Corruption(format!("foreign key points to a missing table \"{schema}.{name}\"")))
    }
}

pub(super) enum Relation {
    Table(Arc<Table>),
    View(Arc<View>),
}

/// Cel zmiany danych: tabela albo widok sprowadzony do swojej tabeli bazowej ([`view::Writable`]).
struct Target {
    table: Arc<Table>,
    view: Option<Box<view::Writable>>,
    /// Numer odczytu wierszy w opisie `EXPLAIN` (0 = bez opisu).
    scan: Cell<u32>,
    /// Opisane w nim zapytanie widoku z `INSTEAD OF`, żeby wykonało się to samo.
    query: OnceCell<Arc<plan::SelectPlan>>,
    /// Uprawnienia bieżącej roli i polityki; `None` = nie ma czego sprawdzać.
    access: Option<Box<TargetAccess>>,
}

struct TargetAccess {
    /// Kolumny celu z zaznaczonymi tymi, których nie wolno czytać.
    shape: Arc<Table>,
    writes: Option<Writes>,
    /// Polityki tabeli (przy widoku te, które obowiązują jego właściciela).
    rules: Option<Rules>,
}

/// Warunki polityk na zapisywane wiersze ([`Target::row_checks`]).
#[derive(Default)]
struct RowChecks {
    insert: Vec<policy::Check>,
    update: Vec<policy::Check>,
    /// Wiersz zmieniany przez `ON CONFLICT DO UPDATE` albo `MERGE`, zanim się zmieni.
    old_update: Vec<policy::Check>,
    old_delete: Vec<policy::Check>,
}

impl RowChecks {
    fn exprs(&self) -> impl Iterator<Item = &Bound> {
        [&self.insert, &self.update, &self.old_update, &self.old_delete].into_iter().flatten().map(|c| &c.expr)
    }

    fn has_subquery(&self) -> bool {
        self.exprs().any(Bound::has_subquery)
    }
}

/// Sprawdza wiersz według polityk; podzapytania widzą stan sprzed instrukcji.
#[inline]
fn enforce(w: &mut WriteView, read: &mut Option<&mut dyn PageRead>, env: Env, t: &Table, checks: &[policy::Check], subject: Subject, row: &[Value]) -> Result<()> {
    if checks.is_empty() {
        return Ok(());
    }
    policy::enforce(checks, subject, t, row, Some(&env.cx_rw(read, w)))
}

/// Skąd zmiana danych bierze swoje wiersze (dla `EXPLAIN`).
#[derive(Default)]
struct Noted<'a> {
    verb: &'static str,
    /// Czy czyta wiersze celu, i jaki warunek je wybiera.
    reads: bool,
    filter: Option<&'a Bound>,
    /// Wiersze celu szukane po kluczach ze źródła: nazwa klucza albo indeksu.
    key: Option<String>,
    source: Option<&'a plan::SelectPlan>,
    values: Option<usize>,
    exprs: Vec<&'a Bound>,
}

/// Czy opisać tę zmianę danych? Instrukcje z wnętrza funkcji i wyzwalaczy nie należą do opisu.
fn noting(env: Env) -> bool {
    explain::active() && env.vars.is_none()
}

impl Target {
    /// Dopisuje zmianę danych do opisu `EXPLAIN`.
    #[cold]
    fn note(&self, cx: &Cx, n: Noted) -> Result<()> {
        let target = match (n.reads, self.scan_plan(n.filter), n.key) {
            (false, ..) => explain::Target::Nothing,
            (_, Some(p), _) => explain::Target::View(self.query.get_or_init(|| Arc::new(p))),
            (_, None, Some(name)) => explain::Target::Keys(&self.table, name),
            (_, None, None) => explain::Target::Table(&self.table, n.filter),
        };
        let c = explain::Change { verb: n.verb, table: &self.table.name, target, source: n.source, values: n.values, exprs: n.exprs };
        self.scan.set(explain::change(c, cx)?);
        Ok(())
    }

    /// Zapytanie widoku z wyzwalaczami `INSTEAD OF`, które daje wiersze celu.
    fn scan_plan(&self, filter: Option<&Bound>) -> Option<plan::SelectPlan> {
        self.instead().map(|kind| plan::SelectPlan::scan(kind.clone(), self.table.columns.len(), filter.cloned()))
    }

    /// Czy widok, przez który idzie zapis, ma podzapytania.
    fn has_subquery(&self) -> bool {
        self.view.as_ref().is_some_and(|v| v.has_subquery())
    }

    fn new(r: Relation, b: &Binder, op: view::Op) -> Result<Target> {
        Target::resolve(r, b, op, None)
    }

    fn for_merge(r: Relation, b: &Binder, m: &Merge) -> Result<Target> {
        let events = m.clauses.iter().fold(0, |all, c| {
            all | match c.action {
                MergeAction::DoNothing => 0,
                MergeAction::Insert { .. } => TRIG_INSERT,
                MergeAction::Update(_) => TRIG_UPDATE,
                MergeAction::Delete => TRIG_DELETE,
            }
        });
        Target::resolve(r, b, view::Op::Update, Some(events))
    }

    fn resolve(r: Relation, b: &Binder, op: view::Op, merge: Option<u8>) -> Result<Target> {
        let checked = privileges::reader().is_some();
        let object = (checked || matches!(r, Relation::View(_))).then(|| match &r {
            Relation::Table(t) => Object::table(t),
            Relation::View(v) => Object::view(v),
        });
        let mut rules = None;
        let mut target = match r {
            Relation::Table(table) => {
                if table.row_security
                    && let Some(session) = b.session
                {
                    rules = Rules::of(session, &table)?;
                }
                Target::plain(table)
            }
            Relation::View(v) => {
                let mut w = view::writable(b, &v, op, merge)?;
                rules = w.rules.take();
                let table = w.table.clone();
                Target { view: Some(Box::new(w)), ..Target::plain(table) }
            }
        };
        let (Some(o), Some(session)) = (object, b.session) else { return Ok(target) };
        let writes = if checked { Writes::of(session, || o.clone(), target.shape())? } else { None };
        if writes.is_some() || rules.is_some() {
            let mut shape = target.plain_shape().clone();
            if writes.is_some() {
                shape = privileges::readable(session, || o.clone(), shape, false)?;
            }
            if rules.is_some() {
                shape = privileges::watched(shape, o);
            }
            target.access = Some(Box::new(TargetAccess { shape, writes, rules }));
        }
        Ok(target)
    }

    /// Wartość domyślna kolumny `c` tabeli: widok, przez który idzie zapis, może mieć własną.
    fn default(&self, b: &Binder, c: usize, overriding: bool) -> Result<Bound> {
        let Some(d) = self.view.as_ref().and_then(|v| v.defaults.iter().find(|d| d.slot == c)) else { return default_expr(b, &self.table, c) };
        let col = &self.table.columns[c];
        check_given(col, overriding)?;
        let b = Binder::plain(&[], b.now, b.session);
        let _guard = privileges::stored();
        let _literals = zone::literals(zone::Literals::Utc);
        in_schema(b.session, &d.schema, || b.assign(&d.expr, &d.column, col.ty))
    }

    /// Kolumny, których `INSERT` nie podał, i ich wartości domyślne.
    fn omitted(&self, b: &Binder, given: &[usize], overriding: bool) -> Result<Vec<(usize, Bound)>> {
        if let Some(v) = &self.view {
            v.check_defaults()?;
        }
        (0..self.table.columns.len()).filter(|c| !given.contains(c)).map(|c| Ok((c, self.default(b, c, overriding)?))).collect()
    }

    fn plain(table: Arc<Table>) -> Target {
        Target { table, view: None, scan: Cell::new(0), query: OnceCell::new(), access: None }
    }

    /// Kolumny celu bez uprawnień.
    fn plain_shape(&self) -> &Arc<Table> {
        self.view.as_ref().map_or(&self.table, |v| &v.shape)
    }

    fn writes(&self) -> Option<&Writes> {
        self.access.as_ref()?.writes.as_ref()
    }

    fn rules(&self) -> Option<&Rules> {
        self.access.as_ref()?.rules.as_ref()
    }

    /// Czy instrukcja czyta kolumny celu? Pytaj dopiero po związaniu wszystkich jej wyrażeń.
    fn is_read(&self) -> bool {
        self.access.as_ref().and_then(|a| a.shape.denied.as_ref()).is_some_and(|d| d.read.get())
    }

    /// Dokłada przed `filter` warunki polityk na wiersze celu. `command` = `None`: `MERGE`, w którym polityki polecenia sprawdza się osobno.
    fn secured(&self, b: &Binder, command: Option<PolicyCommand>, filter: Option<Bound>) -> Result<Option<Bound>> {
        let Some(rules) = self.rules() else { return Ok(filter) };
        let mut parts = command.map_or(Ok(Vec::new()), |c| rules.using(b, c))?;
        if self.is_read() {
            parts.extend(rules.using(b, PolicyCommand::Select)?);
        }
        Ok(policy::before(parts, filter))
    }

    /// Warunki polityk na zapisywane wiersze.
    fn row_checks(&self, b: &Binder, kind: Kind) -> Result<RowChecks> {
        let mut out = RowChecks::default();
        let Some(rules) = self.rules() else { return Ok(out) };
        let read = self.is_read();
        let new = |command, seen: bool, out: &mut Vec<policy::Check>| {
            rules.checks(b, command, false, out)?;
            // instrukcja, która czyta tabelę, nie może też zapisać wiersza, którego sama by nie zobaczyła
            if seen { rules.checks(b, PolicyCommand::Select, true, out) } else { Ok(()) }
        };
        match kind {
            Kind::Insert { updates, selects } => {
                new(PolicyCommand::Insert, read, &mut out.insert)?;
                if let Some(locks) = selects {
                    rules.checks(b, PolicyCommand::Select, true, &mut out.old_update)?;
                    if locks {
                        rules.checks(b, PolicyCommand::Update, true, &mut out.old_update)?;
                    }
                }
                if updates {
                    rules.checks(b, PolicyCommand::Update, true, &mut out.old_update)?;
                    if read {
                        rules.checks(b, PolicyCommand::Select, true, &mut out.old_update)?;
                    }
                    new(PolicyCommand::Update, read, &mut out.update)?;
                }
            }
            Kind::Update => new(PolicyCommand::Update, read, &mut out.update)?,
            Kind::Merge { inserts, updates, deletes, returning } => {
                if inserts {
                    new(PolicyCommand::Insert, read && returning, &mut out.insert)?;
                }
                if updates {
                    rules.checks(b, PolicyCommand::Update, true, &mut out.old_update)?;
                    new(PolicyCommand::Update, read, &mut out.update)?;
                }
                if deletes {
                    rules.checks(b, PolicyCommand::Delete, true, &mut out.old_delete)?;
                }
            }
        }
        Ok(out)
    }

    /// Czy rola może zapisać (`INSERT` albo `UPDATE`) widoczną kolumnę `c`? Przez widok potrzebne są też prawa jego właściciela.
    fn may_write(&self, c: usize, right: u16) -> Result<()> {
        self.writes().map_or(Ok(()), |w| w.column(c, right))?;
        self.view.as_ref().map_or(Ok(()), |v| v.may_write(c, right))
    }

    /// `DO SELECT FOR UPDATE`: blokada wymaga prawa zmiany choć jednej kolumny.
    fn may_lock(&self) -> Result<()> {
        self.writes().map_or(Ok(()), |w| w.any(privileges::UPDATE))?;
        self.view.as_ref().map_or(Ok(()), |v| v.may(privileges::UPDATE))
    }

    fn may_insert(&self, columns: &[usize]) -> Result<()> {
        if columns.is_empty() {
            self.writes().map_or(Ok(()), |w| w.any(privileges::INSERT))?;
            return self.view.as_ref().map_or(Ok(()), |v| v.may(privileges::INSERT));
        }
        columns.iter().try_for_each(|&c| self.may_write(c, privileges::INSERT))
    }

    fn may_delete(&self) -> Result<()> {
        self.writes().map_or(Ok(()), |w| w.whole(privileges::DELETE))?;
        self.view.as_ref().map_or(Ok(()), |v| v.may(privileges::DELETE))
    }

    /// Zapytanie widoku z wyzwalaczami `INSTEAD OF`. Taki cel nie ma drzewa: wiersze daje zapytanie (z pustym kluczem), a zapis
    /// robi wyzwalacz, więc wszystko, co dotyka [`Target::table`] jak tabeli w pliku, trzeba wtedy pominąć.
    fn instead(&self) -> Option<&plan::NodeKind> {
        self.view.as_ref()?.instead.as_ref()
    }

    /// Wyzwalacze wierszowe, które dostają wiersz przed zapisem albo zamiast niego.
    fn runner(&self, w: &mut WriteView, env: Env, event: Event, columns: &[usize]) -> Result<Option<RowRunner>> {
        let timing = if self.instead().is_some() { TriggerTiming::InsteadOf } else { TriggerTiming::Before };
        RowRunner::prepare(w, env, &self.table, timing, event, columns)
    }

    /// Wiersze celu z kluczami, spełniające warunek.
    fn matching(&self, cx: &Cx, filter: Option<&Bound>) -> Result<Vec<(Vec<u8>, Vec<Value>)>> {
        cx.all(self.scan.get(), || {
            let plan = self.query.get().cloned().or_else(|| self.scan_plan(filter).map(Arc::new));
            let Some(plan) = plan else { return cx.matching(&self.table, filter, &|_| true, usize::MAX) };
            let mut q = Query::new(plan);
            let mut out = Vec::new();
            while let Some(row) = q.next(cx)? {
                out.push((Vec::new(), row));
            }
            Ok(out)
        })
    }

    /// Wiersze celu, które mogą mieć parę w źródle: szukane po kluczach z niego, gdy to tańsze niż [`Target::matching`]. Warunek `on`
    /// trzeba i tak sprawdzić na każdej parze.
    fn paired(&self, cx: &Cx, filter: Option<&Bound>, on: Option<&Bound>, pairs: &Pairs) -> Result<Vec<KeyedRow>> {
        if pairs.equalities.is_empty() || self.instead().is_some() {
            return self.matching(cx, filter);
        }
        let t = &self.table;
        let budget = cx.key_budget(t, filter)?;
        let keys = pairs.lookups(cx, on.into_iter().chain(filter), t.columns.len(), budget)?;
        let mut via = None;
        let found = cx.all_or(self.scan.get(), || {
            let Some(keys) = &keys else { return Ok(None) };
            let Some((index, found)) = cx.matching_keys(t, keys, filter, budget)? else { return Ok(None) };
            via = Some(index.map_or(&*t.pk_name, |i| &t.indexes[i].name));
            Ok(Some(found))
        })?;
        // bez kluczy (puste źródło) nic nie przeczytaliśmy, więc opis zostaje
        if cx.traced && keys.as_ref().is_none_or(|k| !k.is_empty()) && self.scan.get() != 0 {
            explain::found_by(self.scan.get(), t, via, filter, cx)?;
        }
        found.map_or_else(|| self.matching(cx, filter), Ok)
    }

    /// Kolumna wirtualna tabeli pod kolumną `c` celu (także przez widok) i jej wyrażenie.
    fn virtual_column(&self, c: usize) -> Option<(usize, &Bound)> {
        let p = self.view.as_ref().map_or(c, |v| v.slot(c));
        self.table.virtuals.iter().find(|v| v.0 == p).map(|(p, e)| (*p, e))
    }

    /// Kolumny widoczne dla instrukcji (z nimi wiąże się wyrażenia).
    fn shape(&self) -> &Table {
        match &self.access {
            Some(a) => &a.shape,
            None => self.view.as_ref().map_or(&self.table, |v| &v.shape),
        }
    }

    /// Widoczna kolumna → kolumna tabeli.
    fn column(&self, i: usize, op: view::Op) -> Result<usize> {
        self.view.as_ref().map_or(Ok(i), |v| v.base_column(i, op))
    }

    fn remap(&self, e: &mut Bound) {
        if let Some(v) = &self.view {
            v.remap(e);
        }
    }

    /// Długość wiersza rozszerzonego (kolumny tabeli i kolumny liczone widoków).
    fn extended_width(&self) -> usize {
        self.view.as_ref().map_or(self.table.columns.len(), |v| v.extended_width())
    }

    fn extend<'r>(&self, row: &'r [Value], cx: Subqueries) -> Result<Cow<'r, [Value]>> {
        self.view.as_ref().map_or(Ok(Cow::Borrowed(row)), |v| v.extend(row, cx))
    }

    /// Warunek WHERE instrukcji (po wiązaniu z kolumnami widocznymi) razem z warunkami widoków: część do wyboru
    /// wierszy tabeli (może użyć indeksu) i reszta, sprawdzana na wierszu rozszerzonym.
    fn filters(&self, user: Option<Bound>) -> (Option<Bound>, Option<Bound>) {
        match &self.view {
            None => (user, None),
            Some(v) => v.filters(user.map(|mut f| {
                v.remap(&mut f);
                f
            })),
        }
    }
}

/// Co instrukcja zapisuje ([`Target::row_checks`]).
#[derive(Clone, Copy)]
enum Kind {
    /// `updates`: z `ON CONFLICT DO UPDATE`; `selects`: z `DO SELECT`, `true` = z blokadą.
    Insert { updates: bool, selects: Option<bool> },
    Update,
    Merge { inserts: bool, updates: bool, deletes: bool, returning: bool },
}

fn visible(t: &TableRef) -> &str {
    t.alias.as_deref().unwrap_or(&t.name.name.text)
}

/// Tabela zmienianej instrukcją UPDATE, DELETE albo INSERT (RETURNING).
fn scope<'a>(visible: &'a str, table: &'a Table) -> [ScopeTable<'a>; 1] {
    [ScopeTable { schema: Some(&table.schema), visible, table, offset: 0, row: TableRow::Rows }]
}

/// Jak [`Target::remap`], ale kolumny celu (`0..width`) mapuje na układ wiersza rozszerzonego celu,
/// a kolumny źródeł FROM (`width..`) przesuwa za wiersz rozszerzony celu (`extended_width()`).
fn remap_target(target: &Target, e: &mut Bound, width: usize) {
    let ext = target.extended_width();
    if target.view.is_none() && width == ext {
        return;
    }
    e.map_columns(0, &mut |c| {
        if c >= width {
            return Bound::Column(c - width + ext);
        }
        let mut one = Bound::Column(c);
        if let Some(v) = &target.view {
            v.remap(&mut one);
        }
        one
    });
}

/// Jak [`remap_target`], ale dla `ON CONFLICT DO UPDATE`: obie połówki (`0..width` = istniejący wiersz celu,
/// `width..2*width` = `EXCLUDED`) są mapowane przez `target` i ułożone obok siebie (`0..ext` i `ext..2*ext`).
fn remap_conflict(target: &Target, e: &mut Bound, width: usize) {
    let ext = target.extended_width();
    if target.view.is_none() && width == ext {
        return;
    }
    e.map_columns(0, &mut |c| {
        if c >= width {
            let mut one = Bound::Column(c - width);
            if let Some(v) = &target.view {
                v.remap(&mut one);
            }
            one.map_columns(0, &mut |k| Bound::Column(k + ext));
            return one;
        }
        let mut one = Bound::Column(c);
        if let Some(v) = &target.view {
            v.remap(&mut one);
        }
        one
    });
}

/// Źródła `UPDATE ... FROM` / `DELETE ... USING`: plan materializacji i zakres kolumn. Wiersze liczy się
/// dopiero po `session.into_used()` (jak INSERT ... SELECT), ze stanu sprzed instrukcji. Cel łączy z nimi [`Pairs`];
/// pierwszy wiersz spełniający WHERE wygrywa – każdy wiersz celu zmienia się co najwyżej raz
/// (PostgreSQL: przy wielu pasujących wybór jest dowolny).
struct FromSide<'s> {
    leaves: Vec<plan::Leaf<'s>>,
    merged: Vec<Merged>,
    plan: Arc<plan::SelectPlan>,
}

/// `optional`: wiersza źródła może nie być (`WHEN NOT MATCHED BY SOURCE`).
fn from_side<'s>(env: Env, session: &Session, from: &'s From, target: &str, optional: bool) -> Result<FromSide<'s>> {
    // Odwołanie do celu w źródle FROM bez LATERAL: komunikat jak w PostgreSQL (cel jest, ale nie z tego miejsca).
    let refer = |e: Error| match &e {
        Error::Sql(s) if s.code == "42P01" && s.message.contains(&format!("table \"{target}\"")) => {
            sql_err("42P01", format!("invalid reference to FROM-clause entry for table \"{target}\""))
                .with_hint(format!("There is an entry for table \"{target}\", but it cannot be referenced from this part of the query."))
        }
        _ => e,
    };
    let cx = env.context(session);
    let mut leaves = Vec::new();
    cx.leaves(from, &mut leaves).map_err(refer)?;
    if optional {
        leaves.iter_mut().filter(|l| l.row == TableRow::Rows).for_each(plan::Leaf::nullable);
    }
    let mut tables: Vec<ScopeTable> = Vec::with_capacity(leaves.len());
    let mut kinds = Vec::with_capacity(leaves.len());
    let mut width = 0;
    for l in &mut leaves {
        if !l.visible.is_empty() && (l.visible == target || tables.iter().any(|t| t.visible == l.visible)) {
            return Err(sql_err_at("42712", format!("table name \"{}\" specified more than once", l.visible), l.pos));
        }
        tables.push(ScopeTable { schema: l.schema.as_deref(), visible: l.visible, table: &l.table, offset: width, row: l.row });
        kinds.push((std::mem::replace(&mut l.kind, plan::NodeKind::Rows(Arc::default())), l.policy.take()));
        width += l.table.columns.len();
    }
    let (node, merged) = cx.node(from, &tables, &mut kinds, &mut 0).map_err(refer)?;
    let s = Select { items: vec![SelectItem::All { schema: None, table: None, pos: 0 }], ..Select::default() };
    let (mut plan, _) = cx.select(&s, &[], &tables, &merged, Some(node)).map_err(refer)?;
    plan.items = (0..width).map(Bound::Column).collect(); // wszystkie kolumny w kolejności liści; `*` ukrywa kolumny USING
    Ok(FromSide { leaves, merged, plan: Arc::new(plan) })
}

impl FromSide<'_> {
    /// Liczba kolumn wszystkich źródeł.
    fn width(&self) -> usize {
        self.leaves.iter().map(|l| l.table.columns.len()).sum()
    }

    /// Dokłada do zapytania o źródła warunki, które mówią tylko o nich (kolumny liczone od początku źródeł).
    fn restrict(&mut self, parts: Vec<Bound>) {
        if !parts.is_empty()
            && let Some(node) = &mut Arc::make_mut(&mut self.plan).from
        {
            node.restrict(parts);
        }
    }
}

/// Wiersze źródeł FROM – ze stanu sprzed instrukcji (przed jakimkolwiek zapisem).
fn materialize(w: &mut WriteView, read: &mut Option<&mut dyn PageRead>, env: Env, from: &FromSide<'_>) -> Result<Vec<Vec<Value>>> {
    let run = env.cx_rw(read, w);
    let mut q = Query::new(from.plan.clone());
    let mut rows = Vec::new();
    while let Some(row) = q.next(&run)? {
        rows.push(row);
    }
    Ok(rows)
}

/// Źródło odczytu instrukcji: snapshot stanu sprzed instrukcji (CTE modyfikujące, 18c) albo
/// bieżący widok zapisu (zwykła instrukcja). Krótkie pożyczenie na czas pojedynczego odczytu.
fn read_src<'a, 'x>(read: &'x mut Option<&'a mut (dyn PageRead + 'a)>, w: &'x mut WriteView) -> &'x mut (dyn PageRead + 'x)
where
    'a: 'x,
{
    match read {
        Some(r) => &mut **r,
        None => w,
    }
}

/// Czy wyrażenie wywołuje funkcję użytkownika `VOLATILE` (może zmieniać dane lub sekwencje).
fn has_volatile_user(e: &Bound) -> bool {
    e.any(&|b| matches!(b, Bound::User(c) if c.func.volatility == Volatility::Volatile))
}

/// Snapshot dla instrukcji, która liczy podzapytania już w trakcie zapisów (`late`): mają widzieć stan sprzed niej.
/// W WITH taki snapshot już jest (`read`).
fn late_snapshot<'a>(w: &WriteView<'a>, read: &Option<&mut dyn PageRead>, late: bool) -> Result<Option<ReadSnapshot<'a>>> {
    if late && read.is_none() { w.read_snapshot().map(Some) } else { Ok(None) }
}

/// Czy któreś z wyrażeń (albo zapytanie źródłowe, `sources`) może wywołać funkcję, która zmienia dane? Wtedy trzeba czytać ze
/// snapshotu: taka funkcja zmieniałaby drzewo, po którym właśnie chodzimy.
fn calls_writer<'e>(w: &mut WriteView, env: Env, exprs: impl Iterator<Item = &'e Bound>, sources: bool) -> Result<bool> {
    let (mut direct, mut nested) = (false, sources);
    for e in exprs {
        if matches!(e, Bound::Param(_) | Bound::Const(_)) {
            continue;
        }
        direct |= has_volatile_user(e);
        nested |= e.has_subquery();
    }
    Ok(direct || nested && env.shared.objects.has_writing_objects(w, env.private)?)
}

/// Źródło odczytu z [`late_snapshot`]: własny snapshot instrukcji albo ten, który dostała.
fn read_from<'x>(own: &'x mut Option<ReadSnapshot<'_>>, read: &'x mut Option<&mut dyn PageRead>) -> Option<&'x mut dyn PageRead> {
    match (own, read) {
        (Some(s), _) => Some(s),
        (None, Some(r)) => Some(&mut **r),
        (None, None) => None,
    }
}

/// Zakres UPDATE/DELETE ze źródłami FROM: kolumny celu, potem kolumny źródeł (za wierszem rozszerzonym celu).
fn combined<'a>(target: &'a Target, visible: &'a str, from: &'a FromSide<'_>, base: usize) -> (Vec<ScopeTable<'a>>, Vec<Merged>) {
    let mut tables = vec![ScopeTable { schema: Some(&target.table.schema), visible, table: target.shape(), offset: 0, row: TableRow::Rows }];
    let mut offset = base;
    for l in &from.leaves {
        tables.push(ScopeTable { schema: l.schema.as_deref(), visible: l.visible, table: &l.table, offset, row: l.row });
        offset += l.table.columns.len();
    }
    let merged = from.merged.iter().map(|m| {
        let mut expr = m.expr.clone();
        expr.map_columns(0, &mut |c| Bound::Column(c + base));
        Merged {
            name: m.name.clone(),
            expr,
            ty: m.ty,
            derivation: m.derivation.clone(),
            hides: m.hides.iter().map(|h| h + base).collect(),
            before: m.before + base,
        }
    }).collect();
    (tables, merged)
}

/// WHERE przy źródłach FROM: części czytające tylko kolumny tabeli bazowej celu wybierają wiersze (mogą użyć indeksu), części
/// czytające tylko źródła idą do ich zapytania ([`FromSide::restrict`]), a reszta sprawdza się na wierszu połączonym.
fn split_where(target: &Target, user: Option<Bound>, width: usize) -> (Option<Bound>, Option<Bound>, Vec<Bound>) {
    let (mut push, mut rest) = target.filters(None);
    let mut own = Vec::new();
    let (base_cols, ext) = (target.table.columns.len(), target.extended_width());
    for mut part in user.into_iter().flat_map(plan::split) {
        remap_target(target, &mut part, width);
        let mut used = Vec::new();
        part.columns(&mut used);
        if !part.is_volatile() && !used.is_empty() && used.iter().all(|&c| c >= ext) {
            part.map_columns(0, &mut |c| Bound::Column(c - ext));
            own.push(part);
            continue;
        }
        let target_only = !part.is_volatile() && used.iter().all(|&c| c < base_cols);
        plan::add(if target_only { &mut push } else { &mut rest }, part);
    }
    (push, rest, own)
}

/// Skutki SELECT w transakcji piszącej, zapisywane po jego wykonaniu.
#[derive(Default)]
pub(crate) struct Used {
    /// Użyte sekwencje.
    pub sequences: Vec<Arc<Sequence>>,
    /// Nazwy z `pg_create_restore_point` (wypełniane w trakcie liczenia wierszy).
    pub points: Option<Arc<Mutex<Vec<String>>>>,
}

/// `writer`: SELECT działa w transakcji piszącej, więc może używać sekwencji i tworzyć punkty przywracania.
pub(crate) fn select<'a>(mut source: Source<'a>, shared: &'a Shared, env: Env, p: &Parsed, s: &Select, writer: bool) -> Result<(Rows<'a>, Used)> {
    // wiersze żyją dłużej niż `env`, więc kontekst powstaje z samych rzeczy, które je przeżyją
    let cx = |source, params| {
        Cx::with_params(source, params)
            .with_settings(env.settings)
            .with_host(Host::new(shared, env.private, env.now.get().copied(), None))
    };
    if p.reusable && !env.private && env.ctes.is_none() && env.vars.is_none() {
        let known = shared_plan(&mut source, env, p, s)?;
        let running = (cx(source, Cow::Owned(env.params.to_vec())), Query::new(known.plan.clone()));
        return Ok((Rows { columns: known.columns.clone(), state: State::Running(Box::new(running)), zone: env.settings.zone.clone(), acting: roles::acting(), enums: enum_type::current(), domains: domain::current(), path: tsobject::current_path(), seen: seqmem::Reading::current() }, Used::default()));
    }
    let session = Session::new(&mut source, &env.shared.objects, env.private, writer).with_search_path(env.search_path());
    let (session, points) = if writer { let (s, p) = session.with_points(); (s, Some(p)) } else { (session, None) };
    let (plan, columns) = plan::select(env.context(&session), s, &[])?;
    let sequences = session.into_used();
    let running = (cx(source, Cow::Borrowed(&[])), Query::new(Arc::new(plan)));
    note_query(env, &running)?;
    Ok((Rows { columns: columns.into(), state: State::Running(Box::new(running)), zone: env.settings.zone.clone(), acting: roles::acting(), enums: enum_type::current(), domains: domain::current(), path: tsobject::current_path(), seen: seqmem::Reading::current() }, Used { sequences, points }))
}

/// `WITH` ze zmianami danych: na liście (18c), jako główna instrukcja (`body`, 0.7.0) albo tu i tu. Jak w PostgreSQL
/// wszystkie części czytają stan sprzed instrukcji (snapshot), a zapisy widać dopiero po niej. Zmiany z listy wykonują się
/// raz, po kolei; ich wiersze z RETURNING stają się gotowymi tabelami (`NodeKind::Rows`).
fn with_changes(w: &mut WriteView, env: Env, s: &Select, body: Option<&Statement>) -> Result<Outcome> {
    // sama główna zmiana (bez zmian na liście) działa jak zwykła: czyta wszystko przed pierwszym zapisem
    let mut snap = match s.with.iter().any(|c| c.dml.is_some()) {
        true => Some(w.read_snapshot()?),
        false => None,
    };
    let mut read = snap.as_mut().map(|r| r as &mut dyn PageRead);
    let scope = Ctes::new(env.ctes, s)?;
    let changes = Changes::default();
    let env = Env { ctes: Some(&scope), changes: read.is_some().then_some(&changes), ..env };
    let mut sequences = Vec::new();
    let mut points = Vec::new();
    for c in s.with.iter().filter(|c| !c.after) {
        with_item(w, env, &scope, s.recursive, c, &mut read, &mut sequences)?;
    }
    let out = match body {
        Some(body) => data_change(w, env, body, &mut read)?,
        None => {
            let (plan, columns, local_pts) = {
                let mut source = Source::Borrowed(read_src(&mut read, w));
                let (session, names) = Session::new(&mut source, &env.shared.objects, env.private, true).with_search_path(env.search_path()).with_points();
                let (plan, columns) = plan::body(Context { level: 1, ..env.context(&session) }, s, &[])?;
                sequences.extend(session.into_used());
                let local_pts = std::mem::take(&mut *names.lock().unwrap_or_else(|e| e.into_inner()));
                (plan, columns, local_pts)
            };
            let running = (env.cx_rw(&mut read, w), Query::new(Arc::new(plan)));
            note_query(env, &running)?;
            let rows = Rows { columns: columns.into(), state: State::Running(Box::new(running)), zone: env.settings.zone.clone(), acting: roles::acting(), enums: enum_type::current(), domains: domain::current(), path: tsobject::current_path(), seen: seqmem::Reading::current() }.into_ready()?;
            points = local_pts;
            Outcome { rows: Some(rows), ..Outcome::default() }
        }
    };
    for c in s.with.iter().filter(|c| c.after) {
        with_item(w, env, &scope, s.recursive, c, &mut read, &mut sequences)?;
    }
    changes.effects.take().settle(w, env)?;
    sequences.iter().try_for_each(|sq| catalog::save_sequence(w, sq))?;
    for name in &points {
        w.restore_point(name);
    }
    Ok(out)
}

/// Jedna pozycja listy WITH: zapytanie jest tylko planowane (policzy je ten, kto z niego przeczyta), zmiana danych – wykonywana.
fn with_item(
    w: &mut WriteView,
    env: Env,
    scope: &Ctes,
    recursive: bool,
    c: &With,
    read: &mut Option<&mut dyn PageRead>,
    sequences: &mut Vec<Arc<Sequence>>,
) -> Result<()> {
    let Some(dml) = &c.dml else {
        let mut source = Source::Borrowed(read_src(read, w));
        let session = Session::new(&mut source, &env.shared.objects, env.private, true).with_search_path(env.search_path());
        scope.query(env.context(&session), recursive, c)?;
        sequences.extend(session.into_used());
        return Ok(());
    };
    let out = match explain::active() {
        true => explain::section(&c.name.text, || data_change(w, env, dml, read))?,
        false => data_change(w, env, dml, read)?,
    };
    let returned = match out.rows {
        Some(rows) => {
            let columns = rows.columns().to_vec();
            Some((columns, out.derivs, rows.map(|r| r.map(Row::into_values)).collect::<Result<_>>()?))
        }
        None => None,
    };
    scope.rows(c, returned)
}

/// Plan z pamięci albo nowy, gdy zmienił się schemat lub typy parametrów.
fn shared_plan(source: &mut Source, env: Env, p: &Parsed, s: &Select) -> Result<Arc<SharedPlan>> {
    let schema_version = source.header().schema_version;
    let known = p.plan.read().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(k) = known
        && k.key.fits(schema_version, &env.settings.zone, env.search_path(), env.params)
    {
        if k.clock {
            env.now.get_or_init(super::now);
        }
        return Ok(k);
    }
    let session = Session::new(source, &env.shared.objects, false, false).with_search_path(env.search_path());
    let (plan, columns) = plan::select(Context { reusable: true, ..env.context(&session) }, s, &[])?;
    let key = PlanKey::new(schema_version, &env.settings.zone, &env.settings.search_path_key(), env.params);
    let new = Arc::new(SharedPlan { key, plan: Arc::new(plan), columns: columns.into(), clock: env.now.get().is_some() });
    // widok z `now()`, podzapytaniem itp.: plan tylko na to jedno wykonanie
    if !session.volatile() {
        *p.plan.write().unwrap_or_else(|e| e.into_inner()) = Some(new.clone());
    }
    Ok(new)
}

fn explain_column() -> ColumnInfo {
    ColumnInfo { name: "QUERY PLAN".into(), data_type: DataType::Text }
}

/// `EXPLAIN` bez `ANALYZE`: opis planu zamiast wierszy. Podzapytania, które pomagają wybrać klucz, są przy tym wykonywane, ale
/// instrukcja nie: zmianę danych wystarczy związać na widoku do odczytu, więc opis nie czeka na pisarza.
pub(crate) fn explain<'a>(mut source: Source<'_>, env: Env, stmt: &Statement, options: ExplainOptions) -> Result<Rows<'a>> {
    let recording = explain::start(options);
    describe::statement(&mut source, env, stmt)?;
    Ok(explained(recording))
}

/// `EXPLAIN ANALYZE` zapytania, które niczego nie zapisuje.
pub(crate) fn explain_select<'a>(source: Source<'a>, shared: &'a Shared, env: Env, p: &Parsed, s: &Select, options: ExplainOptions) -> Result<Rows<'a>> {
    let recording = explain::start(options);
    let (rows, _) = select(source, shared, env, p, s, false)?;
    for row in rows {
        row?;
    }
    Ok(explained(recording))
}

fn explained<'a>(recording: explain::Recording) -> Rows<'a> {
    Rows::ready([explain_column()].into(), recording.finish().into_iter().map(|l| vec![Value::Text(l)]).collect())
}

/// Dopisuje zapytanie do opisu, jeśli trwa `EXPLAIN` i to ono jest jego treścią (a nie zapytanie z wnętrza funkcji).
fn note_query(env: Env, (cx, q): &(Cx, Query)) -> Result<()> {
    if explain::active() && env.vars.is_none() { explain::query(q.plan(), cx) } else { Ok(()) }
}

// ---------------------------------------------------------------- instrukcje zmieniające

/// Wynik instrukcji: liczba zmienionych wierszy i wiersze z RETURNING (lub SELECT).
#[derive(Default)]
pub(crate) struct Outcome {
    pub count: u64,
    pub rows: Option<Rows<'static>>,
    /// Sortowania kolumn z RETURNING (puste = domyślne).
    derivs: Vec<Derivation>,
    /// `MERGE`: ile wierszy wstawił, zmienił i usunął.
    merged: [u64; 3],
}

/// INSERT, UPDATE, DELETE albo MERGE, samo lub jako część WITH; `read` = stan sprzed instrukcji ([`read_src`]).
fn data_change(w: &mut WriteView, env: Env, stmt: &Statement, read: &mut Option<&mut dyn PageRead>) -> Result<Outcome> {
    if !explain::active() || env.vars.is_some() {
        return change_rows(w, env, stmt, read);
    }
    let before = explain::changes();
    let out = change_rows(w, env, stmt, read)?;
    let tuples = match stmt {
        Statement::Insert(i) if i.on_conflict.is_some() => vec![("inserted or updated", out.count)],
        Statement::Insert(_) => vec![("inserted", out.count)],
        Statement::Update(_) => vec![("updated", out.count)],
        Statement::Delete { .. } => vec![("deleted", out.count)],
        _ => vec![("inserted", out.merged[0]), ("updated", out.merged[1]), ("deleted", out.merged[2])],
    };
    explain::changed(before, out.rows.as_ref().map_or(0, Rows::ready_len), &tuples);
    Ok(out)
}

fn change_rows(w: &mut WriteView, env: Env, stmt: &Statement, read: &mut Option<&mut dyn PageRead>) -> Result<Outcome> {
    let (done, table) = match stmt {
        Statement::Insert(i) => (insert(w, env, i, read), &i.table),
        Statement::Update(u) => (update(w, env, u, read), &u.table),
        Statement::Delete { table, using, filter, returning } => (delete(w, env, table, using.as_ref(), filter.as_ref(), returning, read), table),
        Statement::Merge(m) => (merge(w, env, m, read), &m.table),
        _ => return Err(sql_err("XX000", "not a data-modifying statement")),
    };
    done.map_err(|e| conceal(w, env, &table.name, e))
}

/// Szczegóły błędu ograniczenia pokazują wartości wierszy, więc rola, która nie może czytać całej tabeli, ich nie dostaje.
fn conceal(w: &mut WriteView, env: Env, name: &ObjectName, mut e: Error) -> Error {
    if let Error::Sql(s) = &mut e
        && s.detail.is_some()
        && (s.code.starts_with("23") || s.code == "44000")
        && privileges::reader().is_some()
        && !readable_whole(w, env, name).unwrap_or(false)
    {
        s.detail = None;
    }
    e
}

/// Czy bieżąca rola może czytać całą tabelę, a przy widoku każdą, z której on czyta (błąd pokazuje wiersz tabeli pod widokiem)?
fn readable_whole(w: &mut WriteView, env: Env, name: &ObjectName) -> Result<bool> {
    let mut left = vec![name.clone()];
    while let Some(name) = left.pop() {
        let found = {
            let _guard = privileges::trusted();
            env.relation(w, &name)?
        };
        match found {
            Relation::Table(t) if !env.shared.objects.allows(w, env.private, || Object::table(&t), privileges::SELECT)? || env.limited(w, &t)? => return Ok(false),
            Relation::Table(_) => {}
            Relation::View(v) => {
                let part = |text: &str| Name { text: text.to_string(), pos: 0 };
                left.extend(v.deps.iter().map(|d| ObjectName::qualified(part(&d.schema), part(&d.relation))));
            }
        }
    }
    Ok(true)
}

/// Czy instrukcja czyta jakąś tabelę lub widok, choćby w podzapytaniu?
fn reads_tables(stmt: &Statement) -> bool {
    let mut tables = Vec::new();
    super::parser::collect_calls(stmt, &mut Vec::new(), &mut tables);
    !tables.is_empty()
}

/// Wykonuje zapytanie albo zmianę danych z wnętrza funkcji SQL / PL/pgSQL (z `env.vars`).
pub(super) fn execute_in_fn(w: &mut WriteView, env: Env, p: &Parsed) -> Result<Outcome> {
    match &p.stmt {
        Statement::Insert(_) | Statement::Update(_) | Statement::Delete { .. } | Statement::Merge(_) => {
            data_change(w, env, &p.stmt, &mut None)
        }
        Statement::With { list, body } => with_changes(w, env, list, Some(body)),
        Statement::Call { name, args, variadic } => exec_call(w, env, name, args, *variadic),
        Statement::Do { language, body } => exec_do(w, env, *language, body),
        Statement::Select(s) => {
            if s.with.iter().any(|c| c.dml.is_some()) {
                return with_changes(w, env, s, None);
            }
            if env.shared.stmt_calls_writer(w, env.private, &p.stmt)? {
                let mut snap = if reads_tables(&p.stmt) { Some(w.read_snapshot()?) } else { None };
                let (plan, columns, sequences) = {
                    let src: &mut dyn PageRead = match &mut snap {
                        Some(sn) => sn,
                        None => w,
                    };
                    let session = Session::new(src, &env.shared.objects, env.private, true).with_search_path(env.search_path());
                    let (plan, columns) = plan::select(env.context(&session), s, &[])?;
                    (plan, columns, session.into_used())
                };
                let encrypted = w.is_encrypted();
                let cx = match &mut snap {
                    Some(sn) => env.cx(Source::Borrowed(sn)).with_writer(w),
                    None => env.cx(Source::Borrowed(w)),
                };
                let mut q = Query::new(Arc::new(plan));
                let mut collected = super::spill::SpillList::new(env.settings.work_mem(), encrypted);
                while let Some(row) = q.next(&cx)? {
                    collected.push(row)?;
                }
                drop(cx);
                sequences.iter().try_for_each(|sq| catalog::save_sequence(w, sq))?;
                let rows = Rows::spilled(columns.into(), collected.into_reader()?).in_zone(&env.settings.zone);
                return Ok(Outcome { count: 0, rows: Some(rows), ..Outcome::default() });
            }
            let (rows, used) = select(Source::Borrowed(w), env.shared, env, p, s, true)?;
            let rows = rows.into_ready()?;
            used.sequences.iter().try_for_each(|s| catalog::save_sequence(w, s))?;
            Ok(Outcome { count: 0, rows: Some(rows), ..Outcome::default() })
        }
        Statement::Listen(_) | Statement::Unlisten(_) | Statement::Notify { .. } => {
            crate::notify::with_session("LISTEN/NOTIFY", |n| crate::notify::run(n, &p.stmt))?;
            Ok(Outcome::default())
        }
        _ => Err(sql_err("0A000", "this statement is not supported in a function")),
    }
}

/// Wykonuje dowolną instrukcję w transakcji piszącej.
pub(crate) fn execute(w: &mut WriteView, env: Env, p: &Parsed) -> Result<Outcome> {
    p.ignored.iter().for_each(|m| routine::warn(m.clone()));
    let Statement::Explain(options, stmt) = &p.stmt else { return execute_stmt(w, env, p, &p.stmt) };
    let rows = if options.analyze {
        let recording = explain::start(*options);
        execute_stmt(w, env, p, stmt)?;
        explained(recording)
    } else {
        explain(Source::Borrowed(w), env, stmt, *options)?
    };
    Ok(Outcome { rows: Some(rows), ..Outcome::default() })
}

/// `CREATE TABLE ... AS`: wiersze zapytania są liczone w całości, zanim tabela powstanie, więc widzą stan sprzed instrukcji. Zwraca
/// liczbę wstawionych wierszy.
#[inline(never)]
fn create_table_as(w: &mut WriteView, env: Env, p: &Parsed, c: &CreateTableAs) -> Result<u64> {
    let Statement::Select(s) = &c.query else { return Err(super::prepared::no_session()) };
    let schema = super::temp::relation_schema(w, env, &c.name, c.temporary)?;
    let name = &c.name.name;
    if !ddl::free_name(w, &schema, name, c.if_not_exists)? {
        return Ok(0);
    }
    if c.on_commit.is_some() && !super::temp::is_temp_schema(&schema) {
        return Err(sql_err("42P16", "ON COMMIT can only be used on temporary tables"));
    }
    let env = Env { private: w.schema_changed(), ..env }; // mógł właśnie powstać schemat tymczasowy
    let (columns, derivs) = {
        let session = Session::new(w, &env.shared.objects, env.private, true).with_search_path(env.search_path());
        let (session, _points) = session.with_points();
        let (plan, columns) = plan::select(env.context(&session), s, &[])?;
        (columns, plan.item_derivations)
    };
    let columns = view::view_columns(columns, &c.columns, "too many column names were specified")?;
    if columns.len() > ddl::MAX_COLUMNS {
        return Err(sql_err("54011", format!("tables can have at most {} columns", ddl::MAX_COLUMNS)));
    }
    let rows: Vec<Vec<Value>> = match c.data {
        true => execute_stmt(w, env, p, &c.query)?.rows.map_or(Ok(Vec::new()), |rows| rows.map(|r| r.map(Row::into_values)).collect::<Result<_>>())?,
        false => Vec::new(),
    };
    let env = Env { private: w.schema_changed(), ..env };
    ddl::free_name(w, &schema, name, false)?; // funkcja z zapytania mogła utworzyć tabelę o tej nazwie
    let columns = super::sets::derived_with(&name.text, &[], columns, &derivs, 0)?.columns.clone();
    let mut t = catalog::create(w, &env.shared.objects, &schema, &name.text, columns, Default::default())?;
    t.on_commit = c.on_commit.unwrap_or_default();
    if t.on_commit != OnCommit::PreserveRows {
        super::temp::has_on_commit(env.settings);
    }
    catalog::save_table(w, &t)?;
    let count = rows.len() as u64;
    replace_rows(w, env, &t, rows)?;
    Ok(count)
}

/// `stmt` = instrukcja z `p`: cała albo ta spod `EXPLAIN ANALYZE`.
fn execute_stmt(w: &mut WriteView, env: Env, p: &Parsed, stmt: &Statement) -> Result<Outcome> {
    // najczęstsza droga: przed `perform`, bo ta ma ogromną ramkę stosu (uprawnienia sprawdza tu wiązanie)
    if matches!(stmt, Statement::Insert(_) | Statement::Update(_) | Statement::Delete { .. })
        && env.vars.is_none()
        && env.changes.is_none()
        && !explain::active()
        && let Some(c) = shared_change(w, env, p)?
    {
        return change(w, env, &c);
    }
    let version = w.header().schema_version;
    privileges::ddl::check(w, env, stmt)?;
    let out = perform(w, env, p, stmt);
    operator::forget_path();
    let out = out?;
    if w.header().schema_version != version && privileges::ddl::may_remove(stmt) {
        privileges::tidy(w)?;
    }
    Ok(out)
}

#[inline(never)]
fn perform(w: &mut WriteView, env: Env, p: &Parsed, stmt: &Statement) -> Result<Outcome> {
    match stmt {
        Statement::Empty => {}
        Statement::CreateExtension(c) => extension::create(w, env, c)?,
        Statement::AlterExtension { name, action } => extension::alter(w, env, name, action)?,
        Statement::DropExtension { names, if_exists, cascade } => extension::drop_extensions(w, env, names, *if_exists, *cascade)?,
        Statement::NoEffect { on, if_exists } => {
            if let Some(on) = on {
                super::comment::require(w, env, on, *if_exists)?;
            }
        }
        Statement::CreateRole { name, options } => roles::change::create(w, env, name, options)?,
        Statement::AlterRole { role, change } => roles::change::alter(w, env, role, change)?,
        Statement::DropRole { roles, if_exists } => roles::change::drop(w, env, roles, *if_exists)?,
        Statement::GrantRole { roles, members, options, by } => roles::change::grant(w, env, roles, members, *options, by.as_ref())?,
        Statement::RevokeRole { roles, members, option, by, cascade } => roles::change::revoke(w, env, roles, members, *option, by.as_ref(), *cascade)?,
        Statement::Privileges(p) => privileges::change::run(w, env, p)?,
        Statement::DefaultPrivileges(p) => privileges::defaults::alter(w, env, p)?,
        Statement::ReassignOwned { roles, to } => privileges::owned::reassign(w, env, roles, to)?,
        Statement::DropOwned { roles, cascade } => privileges::owned::drop(w, env, roles, *cascade)?,
        Statement::Owner { on, if_exists, to } => privileges::change::set_owner(w, env, on, *if_exists, to)?,
        Statement::CreateSchema { name, if_not_exists, owner } => ddl::create_schema(w, env, name.as_ref(), *if_not_exists, owner.as_ref())?,
        Statement::DropSchema { names, if_exists, cascade } => ddl::drop_schema(w, env, names, *if_exists, *cascade)?,
        Statement::AlterSchemaRename { name, new_name } => ddl::alter_schema_rename(w, env, name, new_name)?,
        Statement::RenameRoutine { target, kind, to } => ddl::rename_routine(w, env, target, *kind, to)?,
        Statement::AlterRoutine { target, kind, if_exists, options } => routine::alter(w, env, target, *kind, *if_exists, *options)?,
        Statement::SetSchema { kind, name, args, if_exists, schema } => ddl::set_schema(w, env, *kind, name, args.as_deref(), *if_exists, schema)?,
        Statement::Comment { on, text } => super::comment::set(w, env, on, text.as_deref())?,
        Statement::CreateType { name, labels } => ddl::create_type(w, env, name, labels)?,
        Statement::CreateRange(c) => ddl::ranges::create(w, env, c)?,
        Statement::CreateComposite { name, attributes } => ddl::create_composite(w, env, name, attributes)?,
        Statement::AlterType { name, action } => ddl::alter_type(w, env, name, action)?,
        Statement::DropType { names, if_exists, cascade } => ddl::drop_type(w, env, names, *if_exists, *cascade)?,
        Statement::CreateDomain { name, ty, collation, default, not_null, checks } => {
            ddl::create_domain(w, env, name, ty, collation.as_ref(), default.as_ref(), *not_null, checks)?
        }
        Statement::AlterDomain { name, action } => ddl::alter_domain(w, env, name, action)?,
        Statement::DropDomain { names, if_exists, cascade } => ddl::drop_domain(w, env, names, *if_exists, *cascade)?,
        Statement::CreateTable(c) => ddl::create_table(w, env, c)?,
        Statement::CreateTableAs(c) => return Ok(Outcome { count: create_table_as(w, env, p, c)?, ..Outcome::default() }),
        Statement::DropTable { names, if_exists, cascade } => {
            ddl::drop_tables(w, env, names, *if_exists, *cascade)?;
        }
        Statement::AlterTable { name, if_exists, only, actions } => {
            ddl::alter_table(w, env, name, *if_exists, *only, actions)?;
        }
        Statement::CreateView { name, or_replace, temporary, columns, query: _, text, options } => {
            view::create_view(w, env, name, *or_replace, *temporary, columns, text, *options)?;
        }
        Statement::CreateMatView { name, if_not_exists, columns, query: _, text, data } => {
            matview::create(w, env, name, *if_not_exists, columns, text, *data)?;
        }
        Statement::RefreshMatView { name, concurrently, data } => matview::refresh(w, env, name, *concurrently, *data)?,
        Statement::DropView { names, if_exists, cascade, materialized } => view::drop_views(w, env, names, *if_exists, *cascade, *materialized)?,
        Statement::AlterView { name, if_exists, action, materialized } => {
            match action {
                Alter::SetSchema(new_schema) => ddl::set_view_schema(w, env, name, *if_exists, new_schema, *materialized)?,
                Alter::ViewOptions(change) => view::alter_options(w, env, name, *if_exists, *change)?,
                Alter::RenameTable(new) => view::alter_view(w, env, name, *if_exists, (None, new), Some(*materialized))?,
                Alter::RenameColumn(old, new) => view::alter_view(w, env, name, *if_exists, (Some(old), new), Some(*materialized))?,
                Alter::Default { column, default } => view::alter_default(w, env, name, *if_exists, column, default.as_ref())?,
                _ => return Err(sql_err("0A000", "this form of ALTER VIEW is not supported yet")),
            }
        }
        Statement::CreateSequence { name, if_not_exists, temporary, options, owned_by } => {
            let schema = super::temp::relation_schema(w, env, name, *temporary)?;
            if ddl::free_name(w, &schema, &name.name, *if_not_exists)? {
                catalog::create_sequence(w, &env.shared.objects, &schema, &name.name.text, *options, false)?;
                if owned_by.is_some() {
                    let made = ObjectName::qualified(Name { text: schema, pos: name.pos() }, name.name.clone());
                    ddl::own_by(w, env, &made, owned_by)?;
                }
            }
        }
        Statement::AlterSequence { name, if_exists, increment, restart, owned_by } => {
            if ddl::alter_sequence(w, env, name, *if_exists, *increment, *restart)?
                && let Some(owner) = owned_by
            {
                ddl::own_by(w, env, name, owner)?;
            }
        }
        Statement::RenameSequence { name, if_exists, new } => ddl::rename_sequence(w, env, name, *if_exists, new)?,
        Statement::DropSequence { names, if_exists, cascade } => {
            names.iter().try_for_each(|n| ddl::drop_sequence(w, env, n, *if_exists, *cascade))?;
        }
        Statement::CreateIndex { name, if_not_exists, concurrently, unique, table, only, method, parts, options, include, nulls_equal, opclasses, collations, with, predicate } => {
            if *concurrently {
                return Err(sql_err("25001", "CREATE INDEX CONCURRENTLY cannot run inside a transaction block"));
            }
            let def = ddl::IndexDef { unique: *unique, method: *method, parts, options, include, nulls_equal: *nulls_equal, opclasses, collations, with, predicate: predicate.as_ref(), exclude: &[] };
            ddl::create_index(w, env, name.as_ref(), *if_not_exists, table, *only, def)?;
        }
        Statement::AttachIndex { name, partition } => ddl::partitions::attach_index(w, env, name, partition)?,
        Statement::RenameIndex { name, if_exists, new } => ddl::rename_index(w, env, name, *if_exists, new)?,
        Statement::DropIndex { names, if_exists, concurrently } => {
            if *concurrently {
                return Err(sql_err("25001", "DROP INDEX CONCURRENTLY cannot run inside a transaction block"));
            }
            names.iter().try_for_each(|n| ddl::drop_index(w, env, n, *if_exists))?;
        }
        Statement::CreateCollation { name, if_not_exists, from, options } => {
            ddl::create_collation(w, env, name, *if_not_exists, from.as_ref(), options)?;
        }
        Statement::DropCollation { names, if_exists, cascade } => ddl::drop_collation(w, env, names, *if_exists, *cascade)?,
        Statement::Reindex(what) => ddl::reindex(w, env, what)?,
        Statement::Vacuum(what) => ddl::vacuum(w, env, what)?,
        Statement::Analyze(tables) => super::prepared::analyze(w, env, tables)?,
        Statement::LockTable(l) => super::prepared::lock_table(w, env, l)?,
        Statement::Discard(Discard::Temp) => super::prepared::discard_temp(w, env)?,
        Statement::Declare(d) => super::cursor::declare(env, d, w.is_encrypted(), || execute_stmt(w, env, p, &d.query)?.rows.ok_or_else(super::no_rows)?.into_ready())?,
        Statement::Fetch(_) | Statement::CloseCursor(_) => {
            let (count, rows) = super::cursor::with(|c| super::cursor::run(c, stmt, &env.settings.zone))?;
            return Ok(Outcome { count, rows, ..Outcome::default() });
        }
        // wykonuje je sesja; przez executor idą tylko z miejsc, które jej nie mają
        Statement::Prepare(_) | Statement::Execute(_) | Statement::Deallocate(_) | Statement::Discard(_) => return Err(super::prepared::no_session()),
        Statement::CreateFunction(c) => routine::create(w, env, c)?,
        Statement::CreateAggregate(c) => super::aggregate::create(w, env, c)?,
        Statement::CreateOperator(c) => operator::create(w, env, c)?,
        Statement::AlterOperator { target, options } => operator::alter(w, env, target, options)?,
        Statement::DropOperator { list, if_exists, cascade } => operator::drop_operators(w, env, list, *if_exists, *cascade)?,
        Statement::CreateTextConfig { name, copy } => tsobject::create_config(w, env, name, copy.as_ref())?,
        Statement::AlterTextConfig { name, change } => tsobject::alter_config(w, env, name, change)?,
        Statement::CreateTextDictionary { name, template, options } => tsobject::create_dictionary(w, env, name, template, options)?,
        Statement::AlterTextDictionary { name, options } => tsobject::alter_dictionary(w, env, name, options)?,
        Statement::RenameTextObject { what, name, to } => tsobject::rename(w, env, *what, name, to)?,
        Statement::DropTextObject { what, list, if_exists, cascade } => tsobject::drop_objects(w, env, *what, list, *if_exists, *cascade)?,
        Statement::DropFunction { list, if_exists, cascade, kind } => routine::drop_functions(w, env, list, *if_exists, *cascade, *kind)?,
        Statement::Do { language, body } => return exec_do(w, env, *language, body),
        Statement::Call { name, args, variadic } => return exec_call(w, env, name, args, *variadic),
        Statement::CreatePolicy(c) => super::policy::create(w, env, c)?,
        Statement::AlterPolicy(c) => super::policy::alter(w, env, c)?,
        Statement::RenamePolicy { name, table, to } => super::policy::rename(w, env, name, table, to)?,
        Statement::DropPolicy { name, table, if_exists } => super::policy::drop_policy(w, env, name, table, *if_exists)?,
        Statement::CreateTrigger(c) => trigger::create_trigger(w, env, c)?,
        Statement::DropTrigger { name, table, if_exists, .. } => trigger::drop_trigger(w, env, name, table, *if_exists)?,
        Statement::AlterTriggerRename { name, table, new_name } => trigger::alter_trigger_rename(w, env, name, table, new_name)?,
        Statement::Backup(_) => return Err(super::backup_in_transaction()), // wykonuje je `Db`, bez pisarza
        Statement::RunScript { .. } => return Err(sql_err("0A000", "RUNSCRIPT is not supported here")), // wykonuje je `Transaction`
        Statement::Copy(c) if c.from => return Ok(Outcome { count: copy::copy_from(w, env, c)?, ..Outcome::default() }),
        Statement::Copy(c) => return copy::copy_to_ready(w, env, p, c),
        Statement::Insert(_) | Statement::Update(_) | Statement::Delete { .. } | Statement::Merge(_) => {
            return data_change(w, env, stmt, &mut None);
        }
        Statement::With { list, body } => return with_changes(w, env, list, Some(body)),
        Statement::Truncate { names, only, restart, cascade } => {
            ddl::truncate(w, env, names, only, *restart, *cascade)?;
        }
        Statement::Explain(..) => return Err(sql_err("XX000", "nested EXPLAIN")), // parser na to nie pozwala
        Statement::Set { .. } | Statement::Reset { .. } | Statement::Show { .. } | Statement::SetRole { .. } => return Err(super::settings::no_session()),
        Statement::Listen(_) | Statement::Unlisten(_) | Statement::Notify { .. } => crate::notify::with_session("LISTEN/NOTIFY", |n| crate::notify::run(n, stmt))?,
        Statement::SetConstraints { names, deferred } => foreign::set_constraints(w, env, names.as_deref(), *deferred)?,
        Statement::Savepoint(c) => return Err(super::outside_transaction(c)),
        Statement::Select(s) => {
            if s.with.iter().any(|c| c.dml.is_some()) {
                return with_changes(w, env, s, None);
            }
            let (rows, used) = if env.shared.stmt_calls_writer(w, env.private, stmt)? {
                let mut snap = if reads_tables(stmt) { Some(w.read_snapshot()?) } else { None };
                let (plan, columns, sequences, points) = {
                    let src: &mut dyn PageRead = match &mut snap {
                        Some(sn) => sn,
                        None => w,
                    };
                    let session = Session::new(src, &env.shared.objects, env.private, true).with_search_path(env.search_path());
                    let (session, points) = session.with_points();
                    let (plan, columns) = plan::select(env.context(&session), s, &[])?;
                    (plan, columns, session.into_used(), points)
                };
                let encrypted = w.is_encrypted();
                let cx = match &mut snap {
                    Some(sn) => env.cx(Source::Borrowed(sn)).with_writer(w),
                    None => env.cx(Source::Borrowed(w)),
                };
                let mut running = (cx, Query::new(Arc::new(plan)));
                note_query(env, &running)?;
                let mut collected = super::spill::SpillList::new(env.settings.work_mem(), encrypted);
                while let Some(row) = running.1.next(&running.0)? {
                    collected.push(row)?;
                }
                let rows = Rows::spilled(columns.into(), collected.into_reader()?).in_zone(&env.settings.zone);
                (rows, Used { sequences, points: Some(points) })
            } else {
                let (rows, used) = select(Source::Borrowed(w), env.shared, env, p, s, true)?;
                (rows.into_ready()?, used)
            };
            used.sequences.iter().try_for_each(|s| catalog::save_sequence(w, s))?;
            if let Some(points) = used.points {
                let names = std::mem::take(&mut *points.lock().unwrap_or_else(|e| e.into_inner()));
                for name in &names {
                    w.restore_point(name);
                }
            }
            return Ok(Outcome { count: 0, rows: Some(rows), ..Outcome::default() });
        }
    }
    Ok(Outcome { count: 0, rows: None, ..Outcome::default() })
}

fn exec_call(w: &mut WriteView, env: Env, name: &ObjectName, args: &[Expr], variadic: bool) -> Result<Outcome> {
    let (proc_fn, evaled_args, used) = {
        let session = Session::new(w, &env.shared.objects, env.private, true).with_search_path(env.search_path());
        let (f, args) = routine::bind_procedure(&env.binder(&session), name, args, variadic)?;
        (f, args, session.into_used())
    };
    let values = if evaled_args.is_empty() {
        Vec::new()
    } else {
        let cx = env.cx(Source::Borrowed(w));
        evaled_args.iter().map(|e| Ok(eval(e, &[], Some(&cx))?.into_owned())).collect::<Result<Vec<_>>>()?
    };
    used.iter().try_for_each(|s| catalog::save_sequence(w, s))?;
    let host = Host { tx_control: env.tx_control, ..env.host(env.now.get().copied()) };
    let out = host.call_procedure(w, env.settings, &proc_fn, values)?;
    let columns: Arc<[ColumnInfo]> = proc_fn.outs.iter().map(|o| ColumnInfo { name: o.0.clone(), data_type: o.1 }).collect();
    let rows = (!columns.is_empty()).then(|| Rows::ready(columns, vec![out]));
    Ok(Outcome { count: 0, rows, ..Outcome::default() })
}

fn exec_do(w: &mut WriteView, env: Env, language: Language, body: &str) -> Result<Outcome> {
    if language != Language::PlPgSql {
        return Err(sql_err("0A000", "DO LANGUAGE sql is not supported yet"));
    }
    let code = super::parser::plpgsql::parse(body, &routine::inline_block())?;
    let host = Host { tx_control: env.tx_control, ..env.host(env.now.get().copied()) };
    host.call_do(w, env.settings, &code)?;
    Ok(Outcome { count: 0, rows: None, ..Outcome::default() })
}

// ---------------------------------------------------------------- zmiany danych

pub(super) fn set_detail(e: &mut Error, detail: String) {
    if let Error::Sql(e) = e {
        e.detail = Some(detail);
    }
}

/// `Key (a, b)=(1, x)`
/// Wartość klucza w opisie błędu (NULL małymi literami, jak w PostgreSQL).
pub fn shown(v: &Value) -> String {
    if v.is_null() { "null".into() } else { v.to_string() }
}

pub(super) fn key_text(t: &Table, columns: &[usize], row: &[Value]) -> String {
    let vals: Vec<String> = columns.iter().map(|&c| shown(&row[c])).collect();
    format!("Key ({})=({})", join_names(&t.columns, columns, ", "), vals.join(", "))
}

pub(super) fn duplicate(t: &Table, name: &str, columns: &[usize], row: &[Value]) -> Error {
    let mut e = sql_err("23505", format!("duplicate key value violates unique constraint \"{name}\""));
    set_detail(&mut e, format!("{} already exists.", key_text(t, columns, row)));
    e
}

/// Sprawdza NOT NULL (w kolejności kolumn) i CHECK (w kolejności nazw; NULL przechodzi).
/// `Failing row contains (...).` – opis wiersza w błędach ograniczeń, jak w PostgreSQL.
pub(super) fn failing_row(t: &Table, row: &[Value]) -> String {
    let cut = |(i, v): (usize, &Value)| match v {
        _ if t.columns.get(i).is_some_and(|c| c.is_virtual) => "virtual".to_string(),
        Value::Null => "null".to_string(),
        v => {
            let s = v.to_string();
            if s.len() > 64 { format!("{}...", &s[..s.floor_char_boundary(64)]) } else { s }
        }
    };
    format!("Failing row contains ({}).", row.iter().enumerate().map(cut).collect::<Vec<_>>().join(", "))
}

/// Wyrażenia kolumn generowanych `STORED` (wirtualne liczy odczyt). Liczy się je z gotowego wiersza: po wyzwalaczach `BEFORE`, a przed NOT NULL, CHECK i kluczami.
/// **Każda droga zapisu wierszy musi to zrobić**, a do zmienianych kolumn dopisać zależne ([`Table::add_generated`]).
#[derive(Default)]
pub(crate) struct Generated {
    list: Vec<(usize, Bound)>,
    calls: bool,
}

impl Generated {
    /// `touched` = zmieniane kolumny (z zależnymi generowanymi); `None` = policz wszystkie.
    fn compute(&self, row: &mut [Value], touched: Option<&[usize]>, cx: Subqueries) -> Result<()> {
        for (c, e) in &self.list {
            if touched.is_none_or(|t| t.contains(c)) {
                row[*c] = eval(e, row, cx)?.into_owned();
            }
        }
        Ok(())
    }

    /// Jak [`compute`](Self::compute), z własnym dostępem do bazy, gdy wyrażenie woła funkcję użytkownika.
    pub fn fill(&self, w: &mut WriteView, env: Env, row: &mut [Value], touched: Option<&[usize]>) -> Result<()> {
        if self.list.is_empty() {
            return Ok(());
        }
        let cx = self.calls.then(|| env.cx_read_only(Source::Borrowed(w)));
        self.compute(row, touched, cx.as_ref().map(|c| c as _))
    }
}

pub(super) fn bind_generated(w: &mut WriteView, t: &Table, env: Env) -> Result<Generated> {
    if !t.has_generated() {
        return Ok(Generated::default());
    }
    let _guard = privileges::trusted();
    let lookup = Session::new(w, &env.shared.objects, env.private, false).with_search_path(env.search_path()).with_stored_path(&t.schema);
    let columns = (0..t.columns.len()).filter(|&c| t.columns[c].generated && !t.columns[c].is_virtual);
    let list: Vec<(usize, Bound)> = columns.map(|c| Ok((c, catalog::bind_generated(t, c, true, Some(&lookup))?))).collect::<Result<_>>()?;
    let calls = list.iter().any(|(_, e)| routine::is_used(e));
    Ok(Generated { list, calls })
}

/// Do kolumny generowanej i IDENTITY ALWAYS wolno wstawić tylko DEFAULT.
fn check_given(col: &catalog::Column, overriding: bool) -> Result<()> {
    if !col.generated && (col.identity != Some(Identity::Always) || overriding) {
        return Ok(());
    }
    Err(sql_err("428C9", format!("cannot insert a non-DEFAULT value into column \"{}\"", col.name)).with_detail(only_default(col)))
}

fn only_default(col: &catalog::Column) -> String {
    match col.generated {
        true => format!("Column \"{}\" is a generated column.", col.name),
        false => format!("Column \"{}\" is an identity column defined as GENERATED ALWAYS.", col.name),
    }
}

/// To samo dla `SET kolumna = wartość`.
fn check_set(col: &catalog::Column, n: &Name) -> Result<()> {
    if !col.generated && col.identity != Some(Identity::Always) {
        return Ok(());
    }
    Err(sql_err_at("428C9", format!("column \"{}\" can only be updated to DEFAULT", n.text), n.pos).with_detail(only_default(col)))
}

/// Warunki CHECK tabeli gotowe do policzenia, w kolejności `Table::checks`, oraz ograniczenia kolumn domenowych.
#[derive(Default)]
pub(super) struct Checks {
    list: Vec<Bound>,
    domains: Vec<(usize, TypeChecks)>,
    /// Któryś woła funkcję użytkownika.
    calls: bool,
}

impl Checks {
    pub fn new(list: Vec<Bound>) -> Checks {
        let calls = list.iter().any(routine::is_used);
        Checks { list, domains: Vec::new(), calls }
    }

    /// Sprawdza ograniczenia domenowe kolumn wiersza (np. w `ddl::rebuild`).
    pub fn check_domains(&self, w: &mut WriteView, env: Env, row: &[Value]) -> Result<()> {
        if self.domains.is_empty() {
            return Ok(());
        }
        let cx = self.calls.then(|| env.cx_read_only(Source::Borrowed(w)));
        for (c, checks) in &self.domains {
            checks.check(&row[*c], cx.as_ref().map(|c| c as _))?;
        }
        Ok(())
    }

    /// Numer pierwszego warunku, którego wiersz nie spełnia (NULL przechodzi).
    pub fn violated(&self, w: &mut WriteView, env: Env, row: &[Value]) -> Result<Option<usize>> {
        self.violated_among(w, env, row, |_| true)
    }

    /// Jak [`Checks::violated`], ale tylko warunki o numerach, które przyjmuje `wanted`.
    pub fn violated_among(&self, w: &mut WriteView, env: Env, row: &[Value], wanted: impl Fn(usize) -> bool) -> Result<Option<usize>> {
        let cx = self.calls.then(|| env.cx_read_only(Source::Borrowed(w)));
        for (i, e) in self.list.iter().enumerate().filter(|(i, _)| wanted(*i)) {
            if eval_bool(e, row, cx.as_ref().map(|c| c as _))? == Some(false) {
                return Ok(Some(i));
            }
        }
        Ok(None)
    }
}

fn check_row(w: &mut WriteView, env: Env, t: &Table, checks: &Checks, row: &[Value]) -> Result<()> {
    let Checks { list, domains, calls } = checks;
    let failed = |code, msg: String| {
        let mut e = sql_err(code, msg);
        set_detail(&mut e, failing_row(t, row));
        Err(e)
    };
    if let Some(c) = t.null_violation(row)? {
        let msg = format!("null value in column \"{}\" of relation \"{}\" violates not-null constraint", t.columns[c].name, t.name);
        return failed("23502", msg);
    }
    // także gdy wiersz przez NULL w innej kolumnie nie ma wpisu w indeksie
    let periods = || t.indexes.iter().try_for_each(|ix| check_period(t, ix, row));
    if list.is_empty() && domains.is_empty() {
        return periods();
    }
    let cx = calls.then(|| env.cx_read_only(Source::Borrowed(w)));
    for (c, checks) in domains {
        checks.check(&row[*c], cx.as_ref().map(|c| c as _))?;
    }
    for (i, e) in list.iter().enumerate() {
        if eval_bool(e, row, cx.as_ref().map(|c| c as _))? == Some(false) {
            return failed("23514", format!("new row for relation \"{}\" violates check constraint \"{}\"", t.name, t.checks[i].name));
        }
    }
    periods()
}

pub(super) fn bind_checks(w: &mut WriteView, t: &Table, env: Env) -> Result<Checks> {
    let has_domain = t.columns.iter().any(|c| c.ty.has_domain());
    if t.checks.is_empty() && !has_domain {
        return Ok(Checks::default());
    }
    let _guard = privileges::trusted();
    let tables = scope(&t.name, t);
    let lookup = Session::new(w, &env.shared.objects, env.private, false).with_search_path(env.search_path()).with_stored_path(&t.schema);
    let b = Binder { tables: &tables, ..Binder::plain(&[], env.now, Some(&lookup)) };
    let _literals = zone::literals(zone::Literals::Utc);
    let list: Vec<Bound> = t.checks.iter().map(|c| b.boolean(&c.expr, "CHECK")).collect::<Result<_>>()?;
    let mut calls = list.iter().any(routine::is_used);
    let mut domains = Vec::new();
    if has_domain && let Some(dm) = lookup.domain_map()? {
        for (i, col) in t.columns.iter().enumerate() {
            if !col.ty.has_domain() {
                continue;
            }
            let (checks, used) = domain::bind_target(Some(&lookup), &dm, col.ty)?;
            if !checks.is_empty() {
                calls |= used;
                domains.push((i, checks));
            }
        }
    }
    Ok(Checks { list, domains, calls })
}

pub(super) fn checked_key(t: &Table, row: &[Value]) -> Result<Vec<u8>> {
    let key = row_key(t, row);
    if key.len() > MAX_KEY_SIZE {
        let msg = format!("primary key value is {} bytes long, maximum is {MAX_KEY_SIZE}", key.len());
        return Err(sql_err("54000", msg));
    }
    Ok(key)
}

/// [`index_entries`] z dostępem do bazy, gdy indeks woła funkcje użytkownika.
pub(super) fn entries_of(p: &mut dyn PageRead, env: Env, t: &Table, ix: &catalog::Index, row: &[Value], key: &[u8]) -> Result<Entries> {
    if !ix.calls {
        return index_entries(t, ix, row, key, None);
    }
    index_entries(t, ix, row, key, Some(&env.cx_read_only(Source::Borrowed(p))))
}

/// Wybór partycji dla wiersza tabeli `t`: `f` dostaje dostęp do bazy, gdy klucz podziału woła funkcje użytkownika.
pub(super) fn routed<R>(w: &mut WriteView, env: Env, t: &Table, f: impl FnOnce(Subqueries) -> Result<R>) -> Result<R> {
    with_calls(w, env, partition::calls(t), f)
}

pub(super) fn with_calls<R>(w: &mut WriteView, env: Env, calls: bool, f: impl FnOnce(Subqueries) -> Result<R>) -> Result<R> {
    if calls { f(Some(&env.cx_read_only(Source::Borrowed(w)))) } else { f(None) }
}

pub(super) fn checked_entries(p: &mut dyn PageRead, env: Env, t: &Table, ix: &catalog::Index, row: &[Value], key: &[u8]) -> Result<Entries> {
    let entries = entries_of(p, env, t, ix, row, key)?;
    check_sizes(ix, &entries)?;
    Ok(entries)
}

fn check_sizes(ix: &catalog::Index, entries: &Entries) -> Result<()> {
    let compact_gin = !ix.gin.is_empty() && ix.compact;
    if let Some((k, v)) = entries.iter().find(|(k, v)| k.len() + if compact_gin { v.len() } else { 0 } > MAX_KEY_SIZE) {
        let size = k.len() + if compact_gin { v.len() } else { 0 };
        let msg = format!("index row size {size} exceeds maximum {MAX_KEY_SIZE} for index \"{}\"", ix.name);
        return Err(sql_err("54000", msg));
    }
    Ok(())
}

/// Części indeksu tak, jak je widać w komunikatach.
fn index_part_names<'t>(t: &'t Table, ix: &'t catalog::Index) -> Vec<&'t str> {
    let name = |p: &'t catalog::Part| match p {
        catalog::Part::Column(c) => t.columns[*c].name.as_str(),
        catalog::Part::Expr(e) => e.text.as_str(),
    };
    ix.parts.iter().map(name).collect()
}

/// Kiedy sprawdzane jest ograniczenie `EXCLUDE`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Moment {
    /// Wiersz właśnie dostaje wpis w indeksie.
    Write,
    /// Odłożone: wiersz ma już wpis, o ile w międzyczasie nie zniknął.
    Late,
    /// Budowa indeksu na istniejących wierszach (mają już wpisy).
    Build,
}

/// Wiersz, z którym `row` stoi w konflikcie według `EXCLUDE`: jego klucz oraz części obu.
#[allow(clippy::type_complexity)]
fn exclusion_conflict(w: &mut WriteView, env: Env, t: &Table, ix: &catalog::Index, row: &[Value], stored: bool) -> Result<Option<(Vec<u8>, Vec<Value>, Vec<Value>)>> {
    let mine: Vec<Value> = {
        let cx = ix.calls.then(|| env.cx_read_only(Source::Borrowed(w)));
        let cx = cx.as_ref().map(|c| c as _);
        if let Some(p) = &ix.predicate
            && !p.holds(row, cx)?
        {
            return Ok(None);
        }
        part_values(ix, row, cx)?.into_iter().map(std::borrow::Cow::into_owned).collect()
    };
    Ok(gist::conflict(t, ix, &mine, stored, w)?.map(|(key, theirs)| (key, mine, theirs)))
}

/// Klucz z okresem nie przyjmuje pustego okresu: nie zachodziłby na nic, więc mógłby się powtarzać.
fn check_period(t: &Table, ix: &catalog::Index, row: &[Value]) -> Result<()> {
    let Some(catalog::Part::Column(c)) = ix.parts.last().filter(|_| ix.period) else { return Ok(()) };
    match &row[*c] {
        Value::Null => Ok(()),
        v if !super::range::list(v).is_empty() => Ok(()),
        _ => Err(sql_err("23514", format!("empty WITHOUT OVERLAPS value found in column \"{}\" in relation \"{}\"", t.columns[*c].name, t.name))),
    }
}

pub(super) fn check_exclusion(w: &mut WriteView, env: Env, t: &Table, ix: &catalog::Index, row: &[Value], when: Moment) -> Result<()> {
    if when == Moment::Build {
        check_period(t, ix, row)?;
    }
    let Some((_, mine, theirs)) = exclusion_conflict(w, env, t, ix, row, when != Moment::Write)? else { return Ok(()) };
    let names = index_part_names(t, ix).join(", ");
    let text = |v: &[Value]| format!("({names})=({})", v.iter().map(shown).collect::<Vec<_>>().join(", "));
    let (msg, existing) = match when {
        Moment::Build => (format!("could not create exclusion constraint \"{}\"", ix.name), ""),
        _ => (format!("conflicting key value violates exclusion constraint \"{}\"", ix.name), "existing "),
    };
    let mut e = sql_err("23P01", msg);
    set_detail(&mut e, format!("Key {} conflicts with {existing}key {}.", text(&mine), text(&theirs)));
    Err(e)
}

/// `Key (a, lower(b))=(1, x)` dla wiersza – do komunikatów o duplikatach.
pub(super) fn index_key_text(w: &mut WriteView, env: Env, t: &Table, ix: &catalog::Index, row: &[Value]) -> String {
    let names = index_part_names(t, ix);
    let values: Vec<String> = match part_values(ix, row, Some(&env.cx_read_only(Source::Borrowed(w)))) {
        Ok(v) => v.iter().map(|v| shown(v)).collect(),
        Err(_) => vec!["?".into(); names.len()],
    };
    format!("Key ({})=({})", names.join(", "), values.join(", "))
}

/// Zajmuje wartość wiersza w indeksie, który pilnuje powtórzeń, a bez `hold` tylko czeka na tych, którzy ją zajęli ([`rowlock::check_value`]).
#[cold]
#[inline(never)]
fn claim_value(w: &mut WriteView, env: Env, t: &Table, ix: &catalog::Index, key: &[u8], row: &[Value], hold: bool) -> Result<()> {
    if !rowlock::drafting() {
        return Ok(());
    }
    let claim = if hold { rowlock::hold_value } else { rowlock::check_value };
    if ix.unique {
        return entries_of(w, env, t, ix, row, key)?.iter().try_for_each(|(k, _)| claim(t.id, &t.name, ix.root, k));
    }
    if ix.is_unique() {
        // UNIQUE DEFERRABLE: wpis ma na końcu klucz wiersza, a wspólna jest tylko jego początkowa część
        let values: Vec<Value> = ix.columns.iter().map(|&c| row[c].clone()).collect();
        return claim(t.id, &t.name, ix.root, &super::codec::index_prefix(ix, &values));
    }
    if !ix.exclude.is_empty() {
        let values: Vec<Value> = {
            let cx = ix.calls.then(|| env.cx_read_only(Source::Borrowed(w)));
            part_values(ix, row, cx.as_ref().map(|c| c as _))?.into_iter().map(Cow::into_owned).collect()
        };
        return claim(t.id, &t.name, ix.root, &gist::equal_prefix(t, ix, &values));
    }
    Ok(())
}

pub(super) fn add_index_entry(w: &mut WriteView, env: Env, t: &Table, ix: &catalog::Index, key: &[u8], row: &[Value]) -> Result<()> {
    if rowlock::active() {
        claim_value(w, env, t, ix, key, row, false)?;
    }
    if ix.hnsw.is_some() {
        for (k, v) in entries_of(w, env, t, ix, row, key)? {
            super::hnsw::insert(&mut *w, ix, &k, &v)?;
        }
        return Ok(());
    }
    check_period(t, ix, row)?;
    if !ix.exclude.is_empty() && ix.defer == Deferral::Never {
        check_exclusion(w, env, t, ix, row, Moment::Write)?;
    }
    if !ix.gin.is_empty() && ix.compact {
        for (term, rk) in checked_entries(w, env, t, ix, row, key)? {
            super::gin::insert_posting(&mut *w, ix.root, &term, &rk)?;
        }
        return Ok(());
    }
    for (k, v) in checked_entries(w, env, t, ix, row, key)? {
        // wpis kończy się kluczem wiersza, więc powtórzyć się może tylko klucz indeksu UNIQUE
        if !BTree::new(&mut *w, Root::Fixed(ix.root)).insert_new(&k, &v)? {
            let mut e = sql_err("23505", format!("duplicate key value violates unique constraint \"{}\"", ix.name));
            set_detail(&mut e, format!("{} already exists.", index_key_text(w, env, t, ix, row)));
            return Err(e);
        }
    }
    if rowlock::active() {
        claim_value(w, env, t, ix, key, row, true)?;
    }
    Ok(())
}

fn remove_index_entry(w: &mut WriteView, env: Env, t: &Table, ix: &catalog::Index, key: &[u8], row: &[Value]) -> Result<()> {
    if rowlock::active() {
        claim_value(w, env, t, ix, key, row, true)?;
    }
    if ix.hnsw.is_some() {
        if !entries_of(w, env, t, ix, row, key)?.is_empty() {
            super::hnsw::delete(&mut *w, ix, key)?;
        }
        return Ok(());
    }
    if !ix.gin.is_empty() && ix.compact {
        return entries_of(w, env, t, ix, row, key)?.iter().try_for_each(|(term, rk)| delete_gin_entry(w, ix, term, rk));
    }
    entries_of(w, env, t, ix, row, key)?.iter().try_for_each(|(k, _)| delete_entry(w, ix, k))
}

fn delete_gin_entry(w: &mut WriteView, ix: &catalog::Index, term: &[u8], rk: &[u8]) -> Result<()> {
    if super::gin::delete_posting(&mut *w, ix.root, term, rk)? {
        return Ok(());
    }
    if ix.calls {
        return Err(sql_err("55000", format!("index \"{}\" does not match the current results of the functions it uses", ix.name))
            .with_hint(format!("Run REINDEX INDEX {}; functions used in an index must always return the same result.", ix.name)));
    }
    Err(Error::Corruption(format!("index \"{}\" has no entry for an existing row", ix.name)))
}

fn delete_entry(w: &mut WriteView, ix: &catalog::Index, k: &[u8]) -> Result<()> {
    if BTree::new(&mut *w, Root::Fixed(ix.root)).delete(k)? {
        return Ok(());
    }
    if ix.calls {
        // funkcja oznaczona IMMUTABLE dała inny wynik niż przy zapisie wiersza (np. czyta tabelę, która się zmieniła)
        return Err(sql_err("55000", format!("index \"{}\" does not match the current results of the functions it uses", ix.name))
            .with_hint(format!("Run REINDEX INDEX {}; functions used in an index must always return the same result.", ix.name)));
    }
    Err(Error::Corruption(format!("index \"{}\" has no entry for an existing row", ix.name)))
}

/// Czy zmiana wiersza zostawia jego wpisy w indeksie bez zmian. Indeks GIN poprawia od razu, bo nie pilnuje powtórzeń, a wiersz ma w nim wiele
/// wpisów, z których zwykle zmienia się kilka.
fn same_entries(w: &mut WriteView, env: Env, t: &Table, ix: &catalog::Index, key: &[u8], old: &[Value], new: &[Value]) -> Result<bool> {
    let (before, after) = (entries_of(w, env, t, ix, old, key)?, entries_of(w, env, t, ix, new, key)?);
    if before == after || ix.gin.is_empty() {
        return Ok(before == after);
    }
    check_sizes(ix, &after)?;
    let (mut before, mut after): (Vec<_>, Vec<_>) = (before.into_iter().collect(), after.into_iter().collect());
    before.sort_unstable();
    after.sort_unstable();
    if ix.compact {
        before.iter().filter(|e| after.binary_search(e).is_err()).try_for_each(|(term, rk)| delete_gin_entry(w, ix, term, rk))?;
        for (term, rk) in after.iter().filter(|e| before.binary_search(e).is_err()) {
            super::gin::insert_posting(&mut *w, ix.root, term, rk)?;
        }
        return Ok(true);
    }
    before.iter().filter(|e| after.binary_search(e).is_err()).try_for_each(|(k, _)| delete_entry(w, ix, k))?;
    for (k, v) in after.iter().filter(|e| before.binary_search(e).is_err()) {
        BTree::new(&mut *w, Root::Fixed(ix.root)).insert(k, v)?;
    }
    Ok(true)
}

fn insert_row(w: &mut WriteView, env: Env, t: &Table, key: &[u8], row: &[Value]) -> Result<()> {
    check_key(t, key)?;
    if !BTree::new(&mut *w, t.tree()).insert_new(key, &encode_row(t, row))? {
        return Err(duplicate(t, &t.pk_name, &t.primary_key, row));
    }
    hold_key(t, key)?;
    t.indexes.iter().try_for_each(|ix| add_index_entry(w, env, t, ix, key, row))
}

/// Przed wstawieniem wiersza: czeka, gdy ten klucz zajęła inna transakcja ([`rowlock::check_value`]).
#[inline]
pub(super) fn check_key(t: &Table, key: &[u8]) -> Result<()> {
    if rowlock::active() { rowlock::check_value(t.id, &t.name, 0, key) } else { Ok(()) }
}

/// Po wstawieniu: klucz jest zajęty do końca transakcji.
#[inline]
pub(super) fn hold_key(t: &Table, key: &[u8]) -> Result<()> {
    if rowlock::active() { rowlock::hold_value(t.id, &t.name, 0, key) } else { Ok(()) }
}

fn target_column(t: &Table, n: &Name) -> Result<usize> {
    t.column(&n.text).ok_or_else(|| {
        sql_err_at("42703", format!("column \"{}\" of relation \"{}\" does not exist", n.text, t.name), n.pos)
    })
}

/// Kolumny, do których wstawia INSERT (bez listy – wszystkie).
fn insert_targets(shape: &Table, names: Option<&[Name]>, paths: &[Vec<Subscript>]) -> Result<Vec<usize>> {
    let Some(names) = names else { return Ok((0..shape.width()).collect()) };
    let mut out = Vec::with_capacity(names.len());
    for (i, n) in names.iter().enumerate() {
        let c = target_column(shape, n)?;
        if is_repeated(&out, c, paths, i) {
            return Err(sql_err_at("42701", format!("column \"{}\" specified more than once", n.text), n.pos));
        }
        out.push(c);
    }
    Ok(out)
}

/// Która część kolumny jest `i`-tym celem INSERT-a; pusta = cała kolumna.
fn part_of(paths: &[Vec<Subscript>], i: usize) -> &[Subscript] {
    paths.get(i).map_or(&[], Vec::as_slice)
}

/// Czy `i`-ty cel (kolumna `c`) kłóci się z wcześniejszymi? Różne części jednej kolumny można podać osobno, jak w PostgreSQL.
fn is_repeated(earlier: &[usize], c: usize, paths: &[Vec<Subscript>], i: usize) -> bool {
    let whole = part_of(paths, i).is_empty();
    earlier.iter().enumerate().any(|(j, &x)| x == c && (whole || part_of(paths, j).is_empty()))
}

/// Typ części kolumny typu `ty`; gdy takiej części nie ma, typ miejsca, w którym ścieżka się urywa (błąd zgłosi [`assign_path`]).
fn part_type(ty: DataType, path: &[Subscript]) -> DataType {
    let mut ty = ty;
    let mut rest = path;
    while let Some(first) = rest.first() {
        let next = if let Subscript::Field(f) = first {
            rest = &rest[1..];
            match ty.storage_type() {
                DataType::Composite(id) => super::composite::shape(id).fields.iter().find(|x| x.name == f.text).map(|x| x.ty),
                _ => None,
            }
        } else {
            let (subs, after) = rest.split_at(rest.iter().position(|s| matches!(s, Subscript::Field(_))).unwrap_or(rest.len()));
            rest = after;
            if subs.iter().any(|s| matches!(s, Subscript::Slice(..))) { Some(ty) } else { ty.subscript_type() }
        };
        match next {
            Some(t) => ty = t,
            None => return ty,
        }
    }
    ty
}

/// Wartości całych kolumn z wartości podanych w INSERT: części jednej kolumny (`INSERT INTO t (p.x, p.y)`) składają się w jedną
/// wartość, zaczynając od NULL. `value(i, nazwa, typ)` wiąże `i`-tą podaną wartość; wynik ma układ [`distinct`]`(targets)`.
fn whole_columns<'l>(
    b: &Binder,
    t: &Table,
    targets: &[usize],
    paths: &[Vec<Subscript>],
    label: &dyn Fn(usize) -> &'l str,
    value: &mut dyn FnMut(usize, &str, DataType) -> Result<Bound>,
) -> Result<Vec<Bound>> {
    let mut out: Vec<Bound> = Vec::with_capacity(targets.len());
    let mut columns: Vec<usize> = Vec::with_capacity(targets.len());
    for (i, &c) in targets.iter().enumerate() {
        let (ty, path) = (t.columns[c].ty, part_of(paths, i));
        if path.is_empty() {
            out.push(value(i, label(i), ty)?);
            columns.push(c);
            continue;
        }
        let at = columns.iter().position(|&x| x == c);
        let old = at.map_or(Bound::Const(Value::Null), |at| std::mem::replace(&mut out[at], Bound::Const(Value::Null)));
        let column = Name { text: label(i).into(), pos: 0 };
        let mut leaf = |name: &str, ty: DataType| value(i, name, ty);
        let new = assign_path(&mut PathTarget { b, leaf: &mut leaf, remap: &|_| (), column: &column }, old, ty, path, label(i))?;
        match at {
            Some(at) => out[at] = new,
            None => {
                out.push(new);
                columns.push(c);
            }
        }
    }
    Ok(out)
}

/// Kolumny bez powtórzeń, w kolejności pierwszego użycia. Powtarzają się tylko wtedy, gdy podano części kolumn.
fn distinct(targets: &mut Vec<usize>, paths: &[Vec<Subscript>]) {
    if !paths.is_empty() {
        let mut seen = Vec::new();
        targets.retain(|c| !seen.contains(c) && { seen.push(*c); true });
    }
}

/// Wartość domyślna kolumny: z jej sekwencji, z DEFAULT kolumny, z DEFAULT domeny albo NULL.
pub(super) fn default_expr(b: &Binder, t: &Table, c: usize) -> Result<Bound> {
    let col = &t.columns[c];
    let b = Binder::plain(&[], b.now, b.session);
    if col.generated {
        return Ok(Bound::Const(Value::Null)); // policzy ją `Generated`, gdy reszta wiersza będzie gotowa
    }
    // numery `IDENTITY` nie wymagają praw do sekwencji, a `SERIAL` tak, jak w PostgreSQL
    let _guard = if col.identity.is_some() { privileges::trusted() } else { privileges::stored() };
    match (&col.sequence, &col.default) {
        (Some(s), None) => b.next_value(Some(&t.schema), s, col.ty),
        (_, Some((e, _))) => {
            let _literals = zone::literals(zone::Literals::Utc);
            in_schema(b.session, &t.schema, || b.assign(e, &col.name, col.ty))
        }
        _ => {
            if let DataType::Domain(id) = col.ty
                && let Some(dm) = domain::current()
                && let Some((schema, def_sql)) = domain::effective_default(&dm, id)
            {
                let e = super::parser::parse_expr(&def_sql)?;
                let _literals = zone::literals(zone::Literals::Utc);
                return in_schema(b.session, &schema, || b.assign(&e, &col.name, col.ty));
            }
            Ok(Bound::Const(Value::Null))
        }
    }
}

/// Zbiera wiersze RETURNING.
struct Returning {
    items: Vec<Bound>,
    columns: Vec<ColumnInfo>,
    /// Sortowania kolumn – dla zmiany danych w WITH, z której ktoś czyta.
    derivs: Vec<Derivation>,
    rows: super::spill::SpillList,
    late: bool,
    versions: Option<usize>,
    virtuals: Vec<(usize, usize, Bound)>,
}

/// Wiersze `old` i `new` dla RETURNING, z kolumnami od `base`. Zwykłej nazwy nie ma, gdy nosi ją już tabela instrukcji (jak w PostgreSQL).
fn row_versions<'a>(list: &'a super::ast::Returning, tables: &[ScopeTable], shape: &'a Table, base: usize) -> Result<Vec<ScopeTable<'a>>> {
    let mut out: Vec<ScopeTable> = Vec::with_capacity(2);
    for (i, (given, usual)) in [(&list.old, "old"), (&list.new, "new")].into_iter().enumerate() {
        let visible = given.as_ref().map_or(usual, |n| &n.text);
        if tables.iter().chain(&out).any(|t| t.visible == visible) {
            match given {
                Some(n) => return Err(sql_err_at("42712", format!("table name \"{visible}\" specified more than once"), n.pos)),
                None => continue,
            }
        }
        out.push(ScopeTable { schema: None, visible, table: shape, offset: base + i * shape.columns.len(), row: TableRow::Nullable });
    }
    Ok(out)
}

impl Returning {
    /// Wiązanie z kolumnami celu; wiersze podaje się rozszerzone ([`Target::extend`]).
    fn new(b: &Binder, target: &Target, visible: &str, list: &super::ast::Returning) -> Result<Returning> {
        Returning::beside(&Binder { tables: &scope(visible, target.shape()), ..*b }, target, list, 0)
    }

    /// Jak [`new`](Self::new), gdy za wierszem celu stoi jeszcze `side` kolumn (źródła FROM, akcja MERGE); `b` ma już ich tabele.
    fn beside(b: &Binder, target: &Target, list: &super::ast::Returning, side: usize) -> Result<Returning> {
        let (width, ext) = (target.shape().columns.len(), target.extended_width());
        let base = width + side;
        // wiersza `old` albo `new` może nie być, więc jego kolumny wirtualne liczy `add`
        let computing = target.shape().has_virtual().then(|| target.shape().computing());
        let versions = row_versions(list, b.tables, computing.as_ref().unwrap_or(target.shape()), base)?;
        let (mut items, derivs, columns, _) = bind_items_with_derivations(&Binder { versions: &versions, ..*b }, &list.items, &[])?;
        let mut used = Vec::new();
        items.iter().for_each(|e| e.columns(&mut used));
        let mut virtuals: Vec<(usize, usize, Bound)> = Vec::new();
        for e in &mut items {
            e.map_columns(0, &mut |c| {
                let (c, shift) = match c.checked_sub(base) {
                    Some(k) => (k % width, ext + side + k / width * ext),
                    None if c >= width => return Bound::Column(c - width + ext),
                    None => (c, 0),
                };
                if shift > 0
                    && !target.table.computes
                    && let Some((p, e)) = target.virtual_column(c)
                {
                    // miejsca `old` i `new` liczą się od końca wiersza podanego do `add`
                    let start = shift - ext - side;
                    if !virtuals.iter().any(|v| (v.0, v.1) == (start, p)) {
                        virtuals.push((start, p, e.clone()));
                    }
                    return Bound::Column(p + shift);
                }
                let mut one = Bound::Column(c);
                target.remap(&mut one);
                if shift > 0 {
                    one.map_columns(0, &mut |c| Bound::Column(c + shift));
                }
                one
            });
        }
        let versions = used.iter().any(|c| *c >= base).then_some(ext);
        Ok(Returning { versions, virtuals, ..Returning::of(items, columns, derivs)? })
    }

    fn of(items: Vec<Bound>, columns: Vec<ColumnInfo>, derivs: Vec<Derivation>) -> Result<Returning> {
        let late = items.iter().any(routine::is_used);
        if late && items.iter().any(|e| e.any(&|e| matches!(e, Bound::User(c) if c.func.volatility != Volatility::Immutable))) {
            return Err(sql_err("0A000", "only IMMUTABLE user-defined functions are supported in RETURNING yet"));
        }
        Ok(Returning { items, columns, derivs, rows: super::spill::SpillList::new(4 * 1024 * 1024, false), late, versions: None, virtuals: Vec::new() })
    }

    fn with_budget(mut self, work_mem: usize, encrypted: bool) -> Returning {
        if self.rows.is_empty() && !self.rows.is_spilled() {
            self.rows = super::spill::SpillList::new(work_mem, encrypted);
        }
        self
    }

    /// `row` to wiersz widoczny pod nazwą tabeli (ze źródłami FROM), `old` i `new` – wersje wiersza celu przed zmianą i po niej.
    fn add(&mut self, row: &[Value], old: Option<&[Value]>, new: Option<&[Value]>) -> Result<()> {
        let mut all;
        let row = match self.versions {
            None => row,
            Some(width) => {
                all = Vec::with_capacity(row.len() + 2 * width);
                all.extend_from_slice(row);
                for version in [old, new] {
                    match version {
                        Some(v) => all.extend_from_slice(&v[..width]),
                        None => all.resize(all.len() + width, Value::Null),
                    }
                }
                for (start, c, e) in &self.virtuals {
                    if let Some(v) = if *start == 0 { old } else { new } {
                        all[row.len() + start + c] = eval(e, v, None)?.into_owned();
                    }
                }
                &all[..]
            }
        };
        if self.late {
            self.rows.push(row.to_vec())?;
        } else if !self.items.is_empty() {
            self.rows.push(project(&self.items, row, None)?)?;
        }
        Ok(())
    }

    /// Kończy instrukcję: zapisuje stan użytych sekwencji.
    fn finish(self, w: &mut WriteView, env: Env, used: &[Arc<Sequence>], count: u64) -> Result<Outcome> {
        used.iter().try_for_each(|s| catalog::save_sequence(w, s))?;
        let reader = if self.late {
            let encrypted = w.is_encrypted();
            let cx = env.cx(Source::Borrowed(w));
            let mut src = self.rows.into_reader()?;
            let mut out = super::spill::SpillList::new(env.settings.work_mem(), encrypted);
            while let Some(row) = src.next_row()? {
                out.push(project(&self.items, &row, Some(&cx))?)?;
            }
            out.into_reader()?
        } else {
            self.rows.into_reader()?
        };
        let rows = (!self.items.is_empty()).then(|| Rows::spilled(self.columns.into(), reader));
        Ok(Outcome { count, rows, derivs: self.derivs, ..Outcome::default() })
    }
}

#[derive(Clone, Copy)]
enum Arbiter {
    PrimaryKey,
    Index(usize),
}

struct BoundConflict {
    arbiters: Vec<Arbiter>,
    /// `ON CONFLICT` bez wskazania ograniczenia: wszystkie unikalne.
    any: bool,
    action: BoundConflictAction,
}

enum BoundConflictAction {
    Nothing,
    Update {
        set: Vec<(usize, Bound)>,
        filter: Option<Bound>,
        view_base: Option<Bound>,
        view_rest: Option<Bound>,
    },
    Select {
        lock: Option<Mode>,
        filter: Option<Bound>,
        view_base: Option<Bound>,
        view_rest: Option<Bound>,
    },
}

impl BoundConflict {
    /// Czy każdy istniejący wiersz wolno trafić najwyżej raz? `DO SELECT` bez blokady może oddać ten sam wiersz kilka razy.
    fn tracks(&self) -> bool {
        matches!(self.action, BoundConflictAction::Update { .. } | BoundConflictAction::Select { lock: Some(_), .. })
    }

    fn has_subquery(&self) -> bool {
        match &self.action {
            BoundConflictAction::Nothing => false,
            BoundConflictAction::Update { set, filter, .. } => set.iter().map(|s| &s.1).chain(filter).any(Bound::has_subquery),
            BoundConflictAction::Select { filter, .. } => filter.as_ref().is_some_and(Bound::has_subquery),
        }
    }
}

/// Przy UNIQUE DEFERRABLE powtórzenie jest przez chwilę dozwolone, więc nie ma konfliktu, który dałoby się obsłużyć.
fn no_arbiter() -> Error {
    sql_err("55000", "ON CONFLICT does not support deferrable unique constraints/exclusion constraints as arbiters")
}

/// Ograniczenia tabeli dla `ON CONFLICT DO NOTHING` bez wskazania.
fn all_arbiters(t: &Table) -> Result<Vec<Arbiter>> {
    let mut out = Vec::new();
    if !t.primary_key.is_empty() {
        out.push(Arbiter::PrimaryKey);
    }
    for (i, ix) in t.indexes.iter().enumerate() {
        if ix.defer != Deferral::Never {
            return Err(no_arbiter());
        }
        if ix.unique && ix.is_btree() || !ix.exclude.is_empty() {
            out.push(Arbiter::Index(i));
        }
    }
    Ok(out)
}

/// Wiąże klauzulę `ON CONFLICT`: wyznacza pasujące indeksy/ograniczenia (arbitrów) oraz akcję DO NOTHING / DO UPDATE.
fn bind_conflict(b: &Binder, target: &Target, vis: &str, oc: &OnConflict) -> Result<BoundConflict> {
    let t = &target.table;
    let shape = target.shape();
    let width = shape.columns.len();
    let single = scope(vis, shape);
    let tb = Binder { tables: &single, ..*b };
    let arbiters = match &oc.target {
        None => all_arbiters(t)?,
        Some(ConflictTarget::Constraint(name)) => {
            // jak w PostgreSQL wskazanie ograniczenia czyta jego kolumny
            let key = t.indexes.iter().find(|ix| ix.constraint && ix.name == name.text).map_or_else(|| t.primary_key.clone(), catalog::Index::key_columns);
            match &shape.denied {
                Some(d) if target.view.is_some() || key.is_empty() => d.read.mark(),
                _ => key.iter().try_for_each(|&c| shape.may_read(c))?,
            }
            if !t.primary_key.is_empty() && t.pk_name == name.text {
                vec![Arbiter::PrimaryKey]
            } else if let Some(i) = t.indexes.iter().position(|ix| ix.constraint && ix.name == name.text) {
                if t.indexes[i].defer != Deferral::Never {
                    return Err(no_arbiter());
                }
                vec![Arbiter::Index(i)]
            } else {
                return Err(sql_err_at(
                    "42704",
                    format!("constraint \"{}\" for table \"{}\" does not exist", name.text, t.name),
                    name.pos,
                ));
            }
        }
        Some(ConflictTarget::Columns { parts, collations, predicate }) => {
            let mut bound_parts = Vec::with_capacity(parts.len());
            let mut part_colls: Vec<Option<Collation>> = Vec::with_capacity(parts.len());
            for (p, coll) in parts.iter().zip(collations) {
                let mut e = match p {
                    IndexPart::Column(n) => {
                        let shown = target_column(shape, n)?;
                        shape.may_read(shown)?;
                        Bound::Column(shown)
                    }
                    IndexPart::Expr { expr, .. } => tb.output(expr)?.0,
                };
                target.remap(&mut e);
                bound_parts.push(e);
                let resolved = coll
                    .as_ref()
                    .map(|n| tb.collation(n).map(|nc| nc.collation))
                    .transpose()?;
                part_colls.push(resolved);
            }
            let bound_pred = predicate
                .as_ref()
                .map(|p| {
                    let mut e = tb.boolean(p, "WHERE")?;
                    target.remap(&mut e);
                    Ok::<_, Error>(e)
                })
                .transpose()?;
            let mut out = Vec::new();
            if !t.primary_key.is_empty()
                && t.is_complete(&t.pk_name)
                && t.primary_key.iter().all(|&c| {
                    bound_parts
                        .iter()
                        .zip(&part_colls)
                        .any(|(e, coll)| matches!(e, Bound::Column(x) if *x == c) && coll.as_ref().is_none_or(|rc| *rc == t.columns[c].collation))
                })
                && bound_parts.iter().all(|e| matches!(e, Bound::Column(x) if t.primary_key.contains(x)))
            {
                out.push(Arbiter::PrimaryKey);
            }
            for (i, ix) in t.indexes.iter().enumerate() {
                if !ix.is_unique() || !ix.is_btree() || !t.is_complete(&ix.name) {
                    continue;
                }
                if !access::predicate_matches(ix, bound_pred.as_ref()) {
                    continue;
                }
                let matches = |(j, p): (usize, &catalog::Part), e: &Bound, coll: &Option<Collation>| {
                    access::matches_part(p, e) && coll.as_ref().is_none_or(|rc| rc == ix.part_collation(j))
                };
                if ix.parts.iter().enumerate().all(|jp| bound_parts.iter().zip(&part_colls).any(|(e, c)| matches(jp, e, c)))
                    && bound_parts.iter().zip(&part_colls).all(|(e, c)| ix.parts.iter().enumerate().any(|jp| matches(jp, e, c)))
                {
                    if ix.defer != Deferral::Never {
                        return Err(no_arbiter());
                    }
                    out.push(Arbiter::Index(i));
                }
            }
            if out.is_empty() {
                return Err(sql_err_at(
                    "42P10",
                    "there is no unique or exclusion constraint matching the ON CONFLICT specification",
                    oc.pos,
                ));
            }
            out
        }
    };
    let tables = [
        ScopeTable { schema: Some(&target.table.schema), visible: vis, table: shape, offset: 0, row: TableRow::Rows },
        ScopeTable { schema: None, visible: "excluded", table: target.shape(), offset: width, row: TableRow::Rows },
    ];
    let ub = Binder { tables: &tables, ..*b };
    let bind_filter = |raw: &Option<Expr>| {
        let mut e = raw.as_ref().map(|f| ub.boolean(f, "WHERE")).transpose()?;
        e.iter_mut().for_each(|e| remap_conflict(target, e, width));
        Ok::<_, Error>(e)
    };
    let one_row = |what: &str| match arbiters.iter().any(|a| matches!(a, Arbiter::Index(i) if !t.indexes[*i].exclude.is_empty())) {
        true => Err(sql_err_at("42809", format!("ON CONFLICT DO {what} not supported with exclusion constraints"), oc.pos)),
        false => Ok(()),
    };
    let action = match &oc.action {
        ConflictAction::Nothing => BoundConflictAction::Nothing,
        ConflictAction::Update { set, filter } => {
            one_row("UPDATE")?;
            let set = bind_assignments(&ub, b, target, set, &|e| remap_conflict(target, e, width))?;
            let (filter, (view_base, view_rest)) = (bind_filter(filter)?, target.filters(None));
            BoundConflictAction::Update { set, filter, view_base, view_rest }
        }
        ConflictAction::Select { lock, filter } => {
            one_row("SELECT")?;
            if lock.is_some() {
                target.may_lock()?;
            }
            let (filter, (view_base, view_rest)) = (bind_filter(filter)?, target.filters(None));
            BoundConflictAction::Select { lock: lock.map(Mode::of), filter, view_base, view_rest }
        }
    };
    Ok(BoundConflict { arbiters, any: oc.target.is_none(), action })
}

/// Drugi raz ten sam wiersz w `ON CONFLICT`.
fn conflict_twice(action: &str) -> Error {
    sql_err("21000", format!("ON CONFLICT DO {action} command cannot affect row a second time"))
        .with_hint("Ensure that no rows proposed for insertion within the same command have duplicate constrained values.")
}

/// Istniejący wiersz i proponowany (`EXCLUDED`) obok siebie, jeśli istniejący spełnia warunki widoku i `WHERE` z `ON CONFLICT`.
fn conflict_row(
    target: &Target,
    (view_base, view_rest, filter): (&Option<Bound>, &Option<Bound>, &Option<Bound>),
    existing: &[Value],
    proposed: &[Value],
    cx: &Cx,
) -> Result<Option<Vec<Value>>> {
    let holds = |f: &Option<Bound>, row: &[Value]| f.as_ref().map_or(Ok(true), |f| Ok::<_, Error>(eval_bool(f, row, Some(cx))? == Some(true)));
    if !holds(view_base, existing)? {
        return Ok(None);
    }
    let mut both = target.extend(existing, Some(cx))?.into_owned();
    if !holds(view_rest, &both)? {
        return Ok(None);
    }
    both.extend_from_slice(&target.extend(proposed, Some(cx))?);
    Ok(holds(filter, &both)?.then_some(both))
}

/// Szuka istniejącego wiersza kolidującego z jednym z arbitrów `ON CONFLICT`.
fn find_conflict(
    w: &mut WriteView,
    env: Env,
    t: &Table,
    arbiters: &[Arbiter],
    key: &[u8],
    row: &[Value],
) -> Result<Option<(Vec<u8>, Vec<Value>)>> {
    for &arb in arbiters {
        match arb {
            Arbiter::PrimaryKey => {
                check_key(t, key)?;
                if let Some(bytes) = BTree::new(&mut *w, t.tree()).get(key)? {
                    return Ok(Some((key.to_vec(), decode_row(t, key, &bytes)?)));
                }
            }
            Arbiter::Index(i) => {
                let ix = &t.indexes[i];
                if rowlock::active() {
                    claim_value(w, env, t, ix, key, row, false)?;
                }
                if !ix.exclude.is_empty() {
                    let Some((existing_key, ..)) = exclusion_conflict(w, env, t, ix, row, false)? else { continue };
                    let bytes = BTree::new(&mut *w, t.tree())
                        .get(&existing_key)?
                        .ok_or_else(|| Error::Corruption(format!("index \"{}\" points to a missing row", ix.name)))?;
                    let existing = decode_row(t, &existing_key, &bytes)?;
                    return Ok(Some((existing_key, existing)));
                }
                let (entry, has_null) = {
                    let cx = ix.calls.then(|| env.cx_read_only(Source::Borrowed(w)));
                    let cx = cx.as_ref().map(|c| c as _);
                    // klucz indeksu UNIQUE z jakimkolwiek NULL-em zawiera row_key i nigdy nie koliduje (poza NULLS NOT DISTINCT)
                    let has_null = if ix.nulls_equal {
                        false
                    } else if ix.columns.is_empty() {
                        part_values(ix, row, cx)?.iter().any(|v| v.is_null())
                    } else {
                        ix.columns.iter().any(|&c| row[c].is_null())
                    };
                    (index_entry(t, ix, row, key, cx)?, has_null)
                };
                let Some((idx_key, _)) = entry else { continue };
                if has_null {
                    continue;
                }
                if idx_key.len() > MAX_KEY_SIZE {
                    let msg = format!("index row size {} exceeds maximum {MAX_KEY_SIZE} for index \"{}\"", idx_key.len(), ix.name);
                    return Err(sql_err("54000", msg));
                }
                if let Some(val) = BTree::new(&mut *w, Root::Fixed(ix.root)).get(&idx_key)? {
                    let existing_key = index_target(t, ix, &idx_key, &val)?.as_slice().to_vec();
                    let bytes = BTree::new(&mut *w, t.tree())
                        .get(&existing_key)?
                        .ok_or_else(|| Error::Corruption(format!("index \"{}\" points to a missing row", ix.name)))?;
                    return Ok(Some((existing_key.clone(), decode_row(t, &existing_key, &bytes)?)));
                }
            }
        }
    }
    Ok(None)
}

/// Czy wiersz jest nadal taki, jakim go przeczytaliśmy? Zmienić mógł go wyzwalacz `BEFORE` albo funkcja wołana w tej samej instrukcji;
/// zapis starej wersji zgubiłby jej zmianę i rozjechał indeksy. PostgreSQL też zgłasza wtedy 27000.
fn check_unmodified(w: &mut WriteView, env: Env, t: &Table, key: &[u8], old: &[Value], op: &str) -> Result<()> {
    // zmienić go mogła tylko funkcja; gdy żadna nie zapisuje, nie ma czego sprawdzać (w transakcji po DDL lista funkcji nie
    // jest pamiętana, więc tam taniej jest sprawdzić wiersz)
    if !env.private && !w.has_private_schema() && !env.shared.objects.has_writing_objects(w, false)? {
        return Ok(());
    }
    let (leaf, key) = partition::place(t, key)?;
    let now = BTree::new(&mut *w, leaf.tree()).get(key)?;
    if t.leaves.as_ref().is_some_and(|l| l.family().is_some()) {
        // potomek może mieć dodatkowe kolumny: ich zmianę zachowa zapis, bo bierze resztę wiersza prosto z tabeli
        let now = now.map(|bytes| decode_row(leaf, key, &bytes)).transpose()?;
        let same = now.is_some_and(|now| now.iter().zip(&old[..t.width()]).all(|(a, b)| a == b || a.to_string() == b.to_string())); // NaN
        return if same { Ok(()) } else { Err(already_modified(op)) };
    }
    let t = leaf;
    let same = match now {
        Some(bytes) => encode_row(t, &decode_row(t, key, &bytes)?) == encode_row(t, old),
        None => false,
    };
    if same { Ok(()) } else { Err(already_modified(op)) }
}

fn already_modified(op: &str) -> Error {
    sql_err("27000", format!("tuple to be {op} was already modified by an operation triggered by the current command"))
        .with_hint("Consider using an AFTER trigger instead of a BEFORE trigger to propagate changes to other rows.")
}

/// Aktualizuje pojedynczy kolidujący wiersz w `ON CONFLICT DO UPDATE` (wraz z indeksami). Zwraca nowy klucz wiersza.
#[allow(clippy::too_many_arguments)]
pub(super) fn update_one_row(
    w: &mut WriteView,
    env: Env,
    t: &Table,
    checks: &Checks,
    key: &[u8],
    old: &[Value],
    new: &[Value],
) -> Result<Vec<u8>> {
    check_unmodified(w, env, t, key, old, "updated")?;
    routed(w, env, t, |cx| partition::check_place(t, new, cx))?;
    check_row(w, env, t, checks, new)?;
    let new_key = if t.primary_key.is_empty() { key.to_vec() } else { checked_key(t, new)? };
    let key_changed = new_key != key
        || t.primary_key.iter().any(|&c| old[c] != new[c])
        || t.indexes.iter().any(|ix| ix.unique && ix.columns.iter().any(|&c| old[c] != new[c]))
        || t.indexes.iter().any(|ix| ix.period && ix.key_columns().iter().any(|&c| old[c] != new[c]));
    rowlock::write(t.id, &t.name, key, if key_changed { Mode::Update } else { Mode::NoKeyUpdate })?;
    if new_key != key {
        BTree::new(&mut *w, t.tree()).delete(key)?;
        t.indexes.iter().try_for_each(|ix| remove_index_entry(w, env, t, ix, key, old))?;
        insert_row(w, env, t, &new_key, new)?;
        return Ok(new_key);
    }
    BTree::new(&mut *w, t.tree()).insert(key, &encode_row(t, new))?;
    for ix in &t.indexes {
        if !same_entries(w, env, t, ix, key, old, new)? {
            remove_index_entry(w, env, t, ix, key, old)?;
            add_index_entry(w, env, t, ix, key, new)?;
        }
    }
    Ok(new_key)
}

fn insert(w: &mut WriteView, env: Env, ins: &Insert, read: &mut Option<&mut dyn PageRead>) -> Result<Outcome> {
    let encrypted = w.is_encrypted();
    let relation = env.relation(w, &ins.table.name)?;
    let session = Session::new(w, &env.shared.objects, env.private, true).with_search_path(env.search_path());
    let b = env.binder(&session);
    let target = Target::new(relation, &b, view::Op::Insert)?;
    let t = target.table.clone();
    let shape = target.shape();
    let mut targets = insert_targets(shape, ins.columns.as_deref(), &ins.paths)?;
    let query = match &ins.select {
        Some(s) => {
            // literały bez typu dostają typ bazowy domeny, a jej warunki sprawdza niżej dopasowanie kolumn
            let types: Vec<DataType> = targets.iter().enumerate().map(|(i, &c)| part_type(shape.columns[c].ty, part_of(&ins.paths, i)).storage_type()).collect();
            Some(plan::select(env.context(&session), s, &types)?)
        }
        None => None,
    };
    let given = query.as_ref().map_or_else(|| ins.rows[0].len(), |q| q.1.len());
    if given > targets.len() {
        return Err(sql_err("42601", "INSERT has more expressions than target columns"));
    }
    if given < targets.len() && ins.columns.is_some() {
        return Err(sql_err("42601", "INSERT has more target columns than expressions"));
    }
    // od tej chwili kolumny tabeli; nazwy widoczne (widoku) zostają do komunikatów
    targets.truncate(given);
    target.may_insert(&targets)?;
    let shown = target.view.is_some().then(|| targets.clone());
    if shown.is_some() {
        for i in 0..targets.len() {
            let c = target.column(targets[i], view::Op::Insert)?;
            if is_repeated(&targets[..i], c, &ins.paths, i) {
                return Err(sql_err("42601", format!("multiple assignments to same column \"{}\"", t.columns[c].name)));
            }
            targets[i] = c;
        }
    }
    let label = |i: usize| shown.as_ref().map_or(&t.columns[targets[i]].name, |s| &shape.columns[s[i]].name);
    let always = |c: usize| check_given(&t.columns[c], ins.overriding);
    // Najpierw cała analiza, potem wykonanie: błąd typu w ostatnim wierszu wyprzedza duplikat w pierwszym.
    let mut rows = Vec::with_capacity(ins.rows.len());
    for exprs in &ins.rows {
        rows.push(whole_columns(&b, &t, &targets, &ins.paths, &|i| label(i), &mut |i, name, ty| match &exprs[i] {
            Some(e) => {
                always(targets[i])?;
                b.assign(e, name, ty)
            }
            None => target.default(&b, targets[i], ins.overriding),
        })?);
    }
    // INSERT ... SELECT: dopasowanie kolumn zapytania do kolumn tabeli
    let mut casts = Vec::new();
    if let Some((_, columns)) = &query {
        casts = whole_columns(&b, &t, &targets, &ins.paths, &|i| label(i), &mut |i, name, ty| {
            always(targets[i])?;
            let from = &columns[i];
            let value = typed(Bound::Column(i), Ty::Is(from.data_type));
            // domena jest sprawdzana tutaj, zanim wartość zobaczy wyzwalacz `BEFORE`; wartość tego samego typu już ją przeszła
            // (poza literałem bez typu, który przejął typ złożony albo tablicowy z domeną w środku)
            let checked = from.data_type == ty && (matches!(ty, DataType::Domain(_)) || !ty.has_domain());
            if checked { assign(value, name, ty) } else { b.assign_bound(value, name, ty) }
        })?;
    }
    distinct(&mut targets, &ins.paths);
    let omitted = target.omitted(&b, &targets, ins.overriding)?;
    let conflict = ins
        .on_conflict
        .as_ref()
        .map(|oc| bind_conflict(&b, &target, visible(&ins.table), oc))
        .transpose()?;
    let mut returning = Returning::new(&b, &target, visible(&ins.table), &ins.returning)?.with_budget(env.settings.work_mem(), encrypted);
    let updates = conflict.as_ref().is_some_and(|c| matches!(c.action, BoundConflictAction::Update { .. }));
    let selects = match conflict.as_ref().map(|c| &c.action) {
        Some(BoundConflictAction::Select { lock, .. }) => Some(lock.is_some()),
        _ => None,
    };
    let limits = target.row_checks(&b, Kind::Insert { updates, selects })?;
    let used = session.into_used();
    if noting(env) {
        let exprs = rows.iter().flatten().collect();
        let values = query.is_none().then_some(rows.len());
        target.note(&env.cx_rw(read, w), Noted { verb: "Insert", source: query.as_ref().map(|q| &q.0), values, exprs, ..Noted::default() })?;
    }
    let instead = target.instead().is_some();
    let mut upd_cols: Vec<usize> = match &conflict {
        Some(BoundConflict { action: BoundConflictAction::Update { set, .. }, .. }) => set.iter().map(|s| s.0).collect(),
        _ => Vec::new(),
    };
    t.add_generated(&mut upd_cols);
    let track_affected = conflict.as_ref().is_some_and(BoundConflict::tracks);
    let has_triggers = t.triggers.iter().any(|tr| !tr.disabled);
    if has_triggers {
        trigger::fire_before_statement(w, env, &t, Event::Insert, &[])?;
        if updates {
            trigger::fire_before_statement(w, env, &t, Event::Update, &upd_cols)?;
        }
    }
    let mut spots = Spots::new(&t, &upd_cols, instead)?;
    let rows_volatile = calls_writer(w, env, rows.iter().flatten().chain(limits.exprs()), query.is_some() || instead)?;
    let mut own = late_snapshot(w, read, target.has_subquery() || limits.has_subquery() || conflict.as_ref().is_some_and(BoundConflict::has_subquery) || rows_volatile)?;
    let read = &mut read_from(&mut own, read);

    // Podzapytania czytają stan sprzed instrukcji, więc liczymy je, zanim cokolwiek zapiszemy.
    if let Some((plan, _)) = query {
        let cx = env.cx_rw(read, w);
        let mut q = Query::new(Arc::new(plan));
        while let Some(row) = q.next(&cx)? {
            rows.push(project(&casts, &row, Some(&cx))?.into_iter().map(Bound::Const).collect());
        }
    } else if rows.iter().flatten().any(|e| !matches!(e, Bound::Param(_) | Bound::Const(_)) && e.has_subquery()) {
        let cx = env.cx_rw(read, w);
        for e in rows.iter_mut().flatten() {
            *e = Bound::Const(eval(e, &[], Some(&cx))?.into_owned());
        }
    }
    let mut count = 0u64;
    // funkcja z DEFAULT może sama wstawić wiersz do tej tabeli
    let calls_default = omitted.iter().any(|o| routine::is_used(&o.1));
    let mut row = vec![Value::Null; t.columns.len()];
    let mut encoded = Vec::new();
    // do weryfikacji kluczy obcych i wyzwalaczy AFTER po całej instrukcji
    let mut written: Vec<Change> = Vec::new();
    let mut affected: HashSet<Vec<u8>> = HashSet::new();
    let need_fk = updates || spots.has_effects();
    for exprs in rows {
        for (&c, e) in targets.iter().zip(exprs) {
            row[c] = match e {
                Bound::Const(v) => v,
                e => eval(&e, &[], None)?.into_owned(),
            };
        }
        if calls_default {
            let cx = env.cx(Source::Borrowed(w));
            for (c, e) in &omitted {
                row[*c] = eval(e, &[], Some(&cx))?.into_owned();
            }
        } else {
            for (c, e) in &omitted {
                row[*c] = eval(e, &[], None)?.into_owned();
            }
        }
        let at = spots.route(w, env, &row)?;
        if spots.has_triggers(at)? {
            let Some(new_row) = spots.enter(w, env, row.clone())? else { continue };
            row = new_row.1;
        }
        if let (Some(v), true) = (&target.view, instead) {
            let cx = env.cx_rw(read, w);
            let extended = v.extend(&row, Some(&cx))?;
            v.check(&extended, &row, Some(&cx))?;
            returning.add(&extended, None, Some(&extended))?;
            count += 1;
            continue;
        }
        let spot = spots.at(w, env, at)?;
        spot.generated.fill(w, env, &mut row, None)?;
        enforce(w, read, env, &t, &limits.insert, Subject::New, &row)?;
        spot.check(w, env, &row)?;
        let key = spot.new_key(w, &row, calls_default)?;
        let found = match &conflict {
            None => None,
            Some(oc) => {
                let leaf = spot.t.clone();
                let arbiters = spots.arbiters(w, env, at, oc)?;
                find_conflict(w, env, &leaf, arbiters, &key, &row)?.map(|found| (oc, found))
            }
        };
        if let Some((oc, (existing_key, existing_row))) = found {
            match &oc.action {
                BoundConflictAction::Nothing => continue,
                BoundConflictAction::Select { lock, filter, view_base, view_rest } => {
                    if let Some(mode) = lock {
                        let whole = spots.whole_key(at, existing_key.clone());
                        // wiersz dodany przez tę samą instrukcję
                        if affected.contains(&whole) || env.is_touched(&t, &whole) {
                            return Err(conflict_twice("SELECT"));
                        }
                        let leaf = &spots.at(w, env, at)?.t;
                        rowlock::write(leaf.id, &leaf.name, &existing_key, *mode)?;
                    }
                    let cx = env.cx_rw(read, w);
                    policy::enforce(&limits.old_update, Subject::Conflict, &t, &existing_row, Some(&cx))?;
                    let Some(mut both) = conflict_row(&target, (view_base, view_rest, filter), &existing_row, &row, &cx)? else { continue };
                    both.truncate(target.extended_width());
                    returning.add(&both, Some(&both), Some(&both))?;
                    count += 1;
                    continue;
                }
                BoundConflictAction::Update { set, filter, view_base, view_rest } => {
                    let existing_key = spots.whole_key(at, existing_key);
                    if affected.contains(&existing_key) || env.is_touched(&t, &existing_key) {
                        return Err(conflict_twice("UPDATE"));
                    }
                    // warunek widoku (jeśli wstawiamy przez widok z WHERE) + warunek DO UPDATE WHERE
                    let new_row = {
                        let cx = env.cx_rw(read, w);
                        // najpierw polityki: funkcja z warunku nie może zobaczyć wiersza, do którego rola nie ma prawa
                        policy::enforce(&limits.old_update, Subject::Conflict, &t, &existing_row, Some(&cx))?;
                        let Some(both) = conflict_row(&target, (view_base, view_rest, filter), &existing_row, &row, &cx)? else { continue };
                        let mut new = existing_row.clone();
                        for (c, e) in set {
                            new[*c] = eval(e, &both, Some(&cx))?.into_owned();
                        }
                        new
                    };
                    let Some(mut new_row) = spots.fire(w, env, at, Event::Update, Some(&existing_row), Some(new_row))? else { continue };
                    let spot = spots.at(w, env, at)?;
                    spot.generated.fill(w, env, &mut new_row, None)?;
                    enforce(w, read, env, &t, &limits.update, Subject::New, &new_row)?;
                    let place = (spot.t.clone(), partition::place(&t, &existing_key)?.1);
                    if spots.route(w, env, &new_row)? != at {
                        return Err(sql_err("0A000", "invalid ON UPDATE specification")
                            .with_detail("The result tuple would appear in a different partition than the original tuple."));
                    }
                    let spot = spots.at(w, env, at)?;
                    let new_key = update_one_row(w, env, &spot.t, &spot.checks, place.1, &existing_row, &new_row)?;
                    env.touch(&place.0, place.1);
                    env.touch(&place.0, &new_key);
                    let new_key = spots.whole_key(at, new_key);
                    affected.remove(&existing_key);
                    affected.insert(new_key);
                    match &target.view {
                        None => returning.add(&new_row, Some(&existing_row), Some(&new_row))?,
                        Some(v) => {
                            let cx = env.cx_rw(read, w);
                            let extended = v.extend(&new_row, Some(&cx))?;
                            v.check(&extended, &new_row, Some(&cx))?;
                            returning.add(&extended, Some(&v.extend(&existing_row, Some(&cx))?), Some(&extended))?;
                        }
                    }
                    count += 1;
                    if need_fk {
                        written.push(Change::at(at, Some(existing_row), Some(new_row)));
                    }
                    continue;
                }
            }
        }
        spots.at(w, env, at)?.put(w, env, &key, &row, &mut encoded)?;
        if track_affected {
            affected.insert(spots.whole_key(at, key));
        }
        match &target.view {
            None => returning.add(&row, None, Some(&row))?,
            Some(v) => {
                // jak w PostgreSQL: CHECK OPTION po zapisie wiersza (po ograniczeniach tabeli)
                let cx = env.cx_rw(read, w);
                let extended = v.extend(&row, Some(&cx))?;
                v.check(&extended, &row, Some(&cx))?;
                returning.add(&extended, None, Some(&extended))?;
            }
        }
        count += 1;
        if need_fk {
            written.push(Change::at(at, None, Some(row.clone())));
        }
    }
    let mut effects = Effects::default();
    spots.settle(w, env, written, &mut effects)?;
    if has_triggers {
        if updates {
            effects.end_statement(&t, Event::Update, &upd_cols);
        }
        effects.end_statement(&t, Event::Insert, &[]);
    }
    if !effects.is_empty() {
        env.settle(w, effects)?;
    }
    returning.finish(w, env, &used, count)
}

/// Zastępuje wszystkie wiersze tabeli bez klucza głównego nowymi (odświeżenie widoku zmaterializowanego).
pub(super) fn replace_rows(w: &mut WriteView, env: Env, t: &Table, rows: Vec<Vec<Value>>) -> Result<()> {
    for ix in &t.indexes {
        catalog::clear_index_storage(&mut *w, ix)?;
    }
    BTree::new(&mut *w, t.tree()).clear()?;
    for (id, row) in (1u64..).zip(rows) {
        insert_row(w, env, t, &id.to_be_bytes(), &row)?;
    }
    Ok(())
}

/// Ukryty numer dla nowego wiersza: o jeden większy od największego.
fn next_row_id<P: PageRead>(tree: &mut BTree<P>) -> Result<u64> {
    match tree.last_key()? {
        None => Ok(1),
        Some(k) => <[u8; 8]>::try_from(k.as_slice())
            .ok()
            .and_then(|b| u64::from_be_bytes(b).checked_add(1))
            .ok_or_else(|| Error::Corruption("invalid hidden row number".into())),
    }
}

/// Najwyżej `limit` wierszy spełniających oba warunki.
pub(super) fn matching_up_to(
    r: &mut dyn PageRead,
    t: &Table,
    filter: Option<&Bound>,
    hit: &dyn Fn(&[Value]) -> bool,
    limit: usize,
) -> Result<Vec<(Vec<u8>, Vec<Value>)>> {
    Cx::new(Source::Borrowed(r)).matching(t, filter, hit, limit)
}

/// Usuwa pojedynczy wiersz razem z wpisami indeksów (po wyzwalaczach `BEFORE DELETE` i w `MERGE`).
pub(super) fn delete_one_row(w: &mut WriteView, env: Env, t: &Table, key: &[u8], row: &[Value]) -> Result<()> {
    check_unmodified(w, env, t, key, row, "deleted")?;
    rowlock::write(t.id, &t.name, key, Mode::Update)?;
    BTree::new(&mut *w, t.tree()).delete(key)?;
    t.indexes.iter().try_for_each(|ix| remove_index_entry(w, env, t, ix, key, row))?;
    env.touch(t, key);
    Ok(())
}

/// Usuwa wiersze razem z wpisami indeksów; skutki dla kluczy obcych trafiają do `effects`.
pub(super) fn delete_rows(
    w: &mut WriteView,
    env: Env,
    t: &Table,
    rows: Vec<(Vec<u8>, Vec<Value>)>,
    effects: &mut Effects,
) -> Result<()> {
    for (key, row) in &rows {
        rowlock::write(t.id, &t.name, key, Mode::Update)?;
        BTree::new(&mut *w, t.tree()).delete(key)?;
        t.indexes.iter().try_for_each(|ix| remove_index_entry(w, env, t, ix, key, row))?;
        env.touch(t, key);
    }
    effects.removed(w, env, t, rows.iter().map(|(_, row)| (row.as_slice(), None)))
}

/// Zmienia wiersze: (klucz, stary, nowy). Dwa etapy: najpierw znikają wszystkie stare klucze
/// i wpisy indeksów, potem wchodzą nowe. Dzięki temu `SET id = id + 1` nie zderza się samo ze sobą.
/// `set` = zmieniane kolumny; indeksy, które ich nie czytają, zostają nietknięte. Stary wiersz może być pusty,
/// gdy nikt go nie potrzebuje ([`keeps_old`]).
pub(super) fn update_rows(
    w: &mut WriteView,
    env: Env,
    t: &Arc<Table>,
    set: &[usize],
    rows: Vec<(Vec<u8>, Vec<Value>, Vec<Value>)>,
    effects: &mut Effects,
) -> Result<()> {
    let checks = bind_checks(w, t, env)?;
    rewrite_rows(w, env, t, &checks, set, rows.iter())?;
    effects.written(t, rows.iter().map(|(_, old, new)| (Some(old.as_slice()), new.as_slice())));
    effects.removed(w, env, t, rows.iter().map(|(_, old, new)| (old.as_slice(), Some(new.as_slice()))))
}

/// [`update_rows`] bez skutków dla kluczy obcych.
fn rewrite_rows<'r>(
    w: &mut WriteView,
    env: Env,
    t: &Table,
    checks: &Checks,
    set: &[usize],
    rows: impl Iterator<Item = &'r (Vec<u8>, Vec<Value>, Vec<Value>)> + Clone,
) -> Result<()> {
    let affected: Vec<usize> = (0..t.indexes.len()).filter(|&i| t.indexes[i].depends_on(set)).collect();
    // SET nie rusza kolumn klucza głównego: klucz z definicji się nie zmienia, nie ma go po co liczyć na nowo
    let pk_touched = !t.primary_key.is_empty() && set.iter().any(|c| t.primary_key.contains(c));
    if rowlock::active() {
        // zmiana kolumny klucza (głównego albo unikalnego, na który mogą wskazywać klucze obce) to mocniejsza blokada
        let key = |c: &usize| t.primary_key.contains(c) || t.indexes.iter().any(|ix| ix.identifies_by(*c));
        let mode = if set.iter().any(key) { Mode::Update } else { Mode::NoKeyUpdate };
        rows.clone().try_for_each(|(key, _, _)| rowlock::write(t.id, &t.name, key, mode))?;
    }
    let mut moved = Vec::new();
    let mut entries = Vec::new();
    let mut encoded = Vec::new();
    for (key, old, new) in rows {
        routed(w, env, t, |cx| partition::check_place(t, new, cx))?;
        check_row(w, env, t, checks, new)?;
        let new_key = if pk_touched { Some(checked_key(t, new)?) } else { None };
        env.touch(t, key);
        if new_key.as_ref().is_some_and(|nk| nk != key) {
            let new_key = new_key.expect("porównanie dało prawdę");
            env.touch(t, &new_key);
            BTree::new(&mut *w, t.tree()).delete(key)?;
            t.indexes.iter().try_for_each(|ix| remove_index_entry(w, env, t, ix, key, old))?;
            moved.push((new_key, new));
            continue;
        }
        encoded.clear();
        encode_row_into(&mut encoded, t, new);
        BTree::new(&mut *w, t.tree()).insert(key, &encoded)?;
        let mut changed = Vec::new();
        for &i in &affected {
            if !same_entries(w, env, t, &t.indexes[i], key, old, new)? {
                changed.push(i);
            }
        }
        if !changed.is_empty() {
            changed.iter().try_for_each(|&i| remove_index_entry(w, env, t, &t.indexes[i], key, old))?;
            entries.push((key, new, changed));
        }
    }
    for (key, row) in &moved {
        insert_row(w, env, t, key, row)?;
    }
    for (key, row, changed) in &entries {
        changed.iter().try_for_each(|&i| add_index_entry(w, env, t, &t.indexes[i], key, row))?;
    }
    Ok(())
}

/// Lista SET: zmieniane kolumny tabeli i wyrażenia z ich nowymi wartościami. Na końcu kolumn, już bez wyrażeń, stoją zależne kolumny
/// generowane, więc łącz obie listy przez `zip`.
fn bind_set(b: &Binder, target: &Target, u: &Update) -> Result<(Vec<usize>, Vec<Bound>)> {
    let width = target.shape().columns.len();
    let set = bind_assignments(b, b, target, &u.set, &|e| remap_target(target, e, width))?;
    let (mut columns, values): (Vec<usize>, Vec<Bound>) = set.into_iter().unzip();
    target.table.add_generated(&mut columns);
    Ok((columns, values))
}

/// Czy `UPDATE` kolumn `set` potrzebuje starych wartości wiersza po policzeniu nowych: do wpisów indeksów, przeniesienia
/// wiersza pod nowy klucz albo kluczy obcych.
fn keeps_old(w: &mut WriteView, env: Env, t: &Table, set: &[usize]) -> Result<bool> {
    Ok(set.iter().any(|c| t.primary_key.contains(c))
        || t.indexes.iter().any(|ix| ix.depends_on(set))
        || t.checks_writes() // porównuje stary klucz z nowym
        || foreign::is_referenced(w, env, t)?)
}

/// Jak [`add_index_entry`], ale dla zwykłego indeksu B+drzewa bez funkcji i GIN/HNSW używa podanych buforów `idx_key`/`idx_val`
/// (pętla INSERT bez alokacji na wpis).
#[allow(clippy::too_many_arguments)]
fn add_index_entry_into(
    w: &mut WriteView,
    env: Env,
    t: &Table,
    ix: &catalog::Index,
    key: &[u8],
    row: &[Value],
    idx_key: &mut Vec<u8>,
    idx_val: &mut Vec<u8>,
) -> Result<()> {
    if !ix.is_btree() || ix.calls || !ix.unique && ix.is_unique() {
        return add_index_entry(w, env, t, ix, key, row);
    }
    if !index_entry_into(t, ix, row, key, None, idx_key, idx_val)? {
        return Ok(());
    }
    if idx_key.len() > MAX_KEY_SIZE {
        let msg = format!("index row size {} exceeds maximum {MAX_KEY_SIZE} for index \"{}\"", idx_key.len(), ix.name);
        return Err(sql_err("54000", msg));
    }
    if ix.unique && rowlock::active() {
        rowlock::check_value(t.id, &t.name, ix.root, idx_key)?;
    }
    if !BTree::new(&mut *w, Root::Fixed(ix.root)).insert_new(idx_key, idx_val)? {
        let mut e = sql_err("23505", format!("duplicate key value violates unique constraint \"{}\"", ix.name));
        set_detail(&mut e, format!("{} already exists.", index_key_text(w, env, t, ix, row)));
        return Err(e);
    }
    if ix.unique && rowlock::active() {
        rowlock::hold_value(t.id, &t.name, ix.root, idx_key)?;
    }
    Ok(())
}

/// Wyciąga wyrażenia równości dla każdej kolumny klucza głównego (w kolejności `t.primary_key`), jeśli wszystkie są
/// obecne w AND-koniunkcjach `filter`, bez kolumn tabeli, podzapytań i funkcji ulotnych.
fn extract_pk_eq(t: &Table, filter: &Bound) -> Option<Vec<Bound>> {
    if t.primary_key.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    access::conjuncts(filter, &mut parts);
    let mut out = Vec::with_capacity(t.primary_key.len());
    for &pk in &t.primary_key {
        let coll = &t.columns[pk].collation;
        let found = parts.iter().find_map(|p| match p {
            Bound::Compare(BinOp::Eq, c, l, r) if c == coll || (c.is_deterministic() && coll.is_deterministic()) => {
                if matches!(**l, Bound::Column(col) if col == pk) && is_pk_rhs(r) {
                    Some((**r).clone())
                } else if matches!(**r, Bound::Column(col) if col == pk) && is_pk_rhs(l) {
                    Some((**l).clone())
                } else {
                    None
                }
            }
            _ => None,
        })?;
        out.push(found);
    }
    Some(out)
}

fn is_pk_rhs(e: &Bound) -> bool {
    e.is_const()
}

/// Plan prostego INSERT, UPDATE lub DELETE z pamięci albo nowy, gdy zmienił się schemat, strefa lub typy parametrów.
/// `None` = instrukcja idzie zwykłą drogą.
fn shared_change(w: &mut WriteView, env: Env, p: &Parsed) -> Result<Option<Arc<SharedChange>>> {
    if !p.reusable || env.private || env.ctes.is_some() || env.changes.is_some() {
        return Ok(None);
    }
    let schema_version = w.header().schema_version;
    let known = p.change.read().unwrap_or_else(|e| e.into_inner()).clone();
    if known.as_ref().is_some_and(|k| k.key.fits(schema_version, &env.settings.zone, env.search_path(), env.params)) {
        if known.as_ref().is_some_and(|k| k.clock) {
            env.now.get_or_init(super::now);
        }
        return Ok(known);
    }
    let kind = match &p.stmt {
        Statement::Insert(ins) if ins.select.is_none() && ins.on_conflict.is_none() => {
            let Some(k) = shared_insert(w, env, ins)? else { return Ok(None) };
            ChangeKind::Insert(k)
        }
        Statement::Update(u) if u.from.is_none() && u.returning.is_empty() => {
            let Some(k) = shared_modify(w, env, &u.table, Some(u), u.filter.as_ref())? else { return Ok(None) };
            k
        }
        Statement::Delete { table, using: None, filter: Some(f), returning } if returning.is_empty() => {
            let Some(k) = shared_modify(w, env, table, None, Some(f))? else { return Ok(None) };
            k
        }
        _ => return Ok(None),
    };
    let key = PlanKey::new(schema_version, &env.settings.zone, &env.settings.search_path_key(), env.params);
    let new = Arc::new(SharedChange { key, kind, clock: env.now.get().is_some() });
    *p.change.write().unwrap_or_else(|e| e.into_inner()) = Some(new.clone());
    Ok(Some(new))
}

/// Lekki kontekst dla planów bez funkcji użytkownika i podzapytań (zero alokacji, tylko parametry).
struct ParamsOnly<'a>(&'a [Value]);

impl RunSubquery for ParamsOnly<'_> {
    fn run(&self, _q: &Subquery, _left: Option<&Value>, _row: &[Value]) -> Result<Value> {
        unreachable!("ParamsOnly used only for pure expressions")
    }
    fn run_row(&self, _q: &Subquery, _left: &[Value], _row: &[Value]) -> Result<Value> {
        unreachable!("ParamsOnly used only for pure expressions")
    }
    fn param(&self, i: usize) -> &Value {
        &self.0[i]
    }
    fn call(&self, _f: &routine::Function, _args: Vec<Value>) -> Result<Value> {
        unreachable!("ParamsOnly used only for pure expressions")
    }
    fn call_rows(&self, _f: &routine::Function, _args: Vec<Value>) -> Result<Vec<Vec<Value>>> {
        unreachable!("ParamsOnly used only for pure expressions")
    }
    fn query(&self, _sql: &str, _run: bool) -> Result<(super::plpgsql::Shape, Vec<Vec<Value>>)> {
        unreachable!("ParamsOnly used only for pure expressions")
    }
    fn pages(&self, _root: u64) -> Result<u64> {
        unreachable!("ParamsOnly used only for pure expressions")
    }
    fn graph_pages(&self, _ix: &super::catalog::Index) -> Result<u64> {
        unreachable!("ParamsOnly used only for pure expressions")
    }
    fn transaction_number(&self) -> Option<u64> {
        unreachable!("ParamsOnly used only for pure expressions")
    }
}

fn is_pure_expr(e: &Bound) -> bool {
    !e.has_subquery()
}

fn direct_insert_row(t: &Table, targets: &[usize], rows: &[Vec<Bound>], params: &[Value]) -> Option<Vec<Option<u32>>> {
    if rows.len() != 1 || targets.len() != t.columns.len() || t.columns.iter().any(|c| c.ty.has_domain()) {
        return None;
    }
    let mut limits = Vec::with_capacity(t.columns.len());
    for (c, (&target, expr)) in targets.iter().zip(&rows[0]).enumerate() {
        if target != c {
            return None;
        }
        match expr {
            Bound::Param(i) if *i == c => limits.push(None),
            Bound::Cast { expr, to: DataType::Varchar(None), explicit: false }
                if matches!(**expr, Bound::Param(i) if i == c)
                    && matches!(params.get(c), Some(Value::Text(_) | Value::Null)) =>
            {
                limits.push(None);
            }
            Bound::Cast { expr, to: DataType::Varchar(Some(max)), explicit: false }
                if matches!(**expr, Bound::Param(i) if i == c)
                    && matches!(params.get(c), Some(Value::Text(_) | Value::Null)) =>
            {
                limits.push(Some(*max));
            }
            _ => return None,
        }
    }
    Some(limits)
}

/// Związany prosty `INSERT ... VALUES` do tabeli bez wyzwalaczy.
pub struct InsertPlan {
    table: Arc<Table>,
    generated: Generated,
    /// Podane kolumny, a za nimi pominięte, które mają wartość domyślną; `rows` ma wyrażenie dla każdej z nich.
    targets: Vec<usize>,
    rows: Vec<Vec<Bound>>,
    checks: Checks,
    /// Brak funkcji użytkownika i podzapytań – można liczyć przez lekkie `ParamsOnly`.
    pure: bool,
    /// Pojedynczy wiersz z parametrami dokładnie na pozycjach kolumn `0..n` (opcjonalny limit `VARCHAR(max)`):
    /// można użyć `&env.params[..n]` bez kopiowania wartości ani napisów.
    direct_row: Option<Vec<Option<u32>>>,
    /// Sekwencje z `IDENTITY` i `DEFAULT`; po instrukcji trzeba zapisać ich stan.
    used: Vec<Arc<Sequence>>,
    returning: Vec<Bound>,
    returned: Arc<[ColumnInfo]>,
}

fn shared_insert(w: &mut WriteView, env: Env, ins: &Insert) -> Result<Option<InsertPlan>> {
    let Relation::Table(t) = env.relation(w, &ins.table.name)? else { return Ok(None) };
    // plan z pamięci nie pyta o uprawnienia do kolumn ani nie ukrywa szczegółów błędów; nie zna też partycji
    if t.has_leaves() || t.parent.is_some() || t.triggers.iter().any(|tr| !tr.disabled) || env.limited(w, &t)? || !env.shared.objects.allows(w, false, || Object::table(&t), privileges::SELECT | privileges::INSERT)? {
        return Ok(None);
    }
    if ins.rows.is_empty() || !ins.paths.is_empty() {
        return Ok(None);
    }
    let mut targets = insert_targets(&t, ins.columns.as_deref(), &[])?;
    let given = ins.rows[0].len();
    if ins.rows.iter().any(|r| r.len() != given) {
        return Ok(None);
    }
    if given > targets.len() {
        return Err(sql_err("42601", "INSERT has more expressions than target columns"));
    }
    if given < targets.len() && ins.columns.is_some() {
        return Err(sql_err("42601", "INSERT has more target columns than expressions"));
    }
    targets.truncate(given);
    let session = Session::new(w, &env.shared.objects, false, true).with_search_path(env.search_path());
    let b = Binder { reusable: true, ..Binder::plain(env.params, env.now, Some(&session)) };
    // plan nie może zamrozić chwili z DEFAULT ani CHECK (`now()`, `current_date`)
    let probe = OnceCell::new();
    let at_probe = Binder { now: &probe, ..b };
    let omitted: Vec<usize> = (0..t.columns.len()).filter(|c| !targets.contains(c) && !t.columns[*c].generated).collect();
    let omitted = omitted.into_iter().map(|c| Ok((c, default_expr(&at_probe, &t, c)?))).collect::<Result<Vec<_>>>()?;
    let omitted: Vec<_> = omitted.into_iter().filter(|(_, e)| !matches!(e, Bound::Const(Value::Null))).collect();
    let mut rows = Vec::with_capacity(ins.rows.len());
    for exprs in &ins.rows {
        let mut bound = Vec::with_capacity(given + omitted.len());
        for (e, &c) in exprs.iter().zip(&targets) {
            let col = &t.columns[c];
            let x = match e {
                Some(e) => {
                    check_given(col, ins.overriding)?;
                    b.assign(e, &col.name, col.ty)?
                }
                None => default_expr(&at_probe, &t, c)?,
            };
            if x.has_subquery() {
                return Ok(None);
            }
            bound.push(x);
        }
        bound.extend(omitted.iter().map(|o| o.1.clone()));
        rows.push(bound);
    }
    if omitted.iter().any(|o| o.1.has_subquery()) {
        return Ok(None);
    }
    targets.extend(omitted.iter().map(|o| o.0));
    let target = Target::plain(t.clone());
    let Returning { items: returning, columns: returned, versions, .. } = Returning::new(&b, &target, visible(&ins.table), &ins.returning)?;
    if versions.is_some() || returning.iter().any(|e| e.has_subquery() || !is_pure_expr(e)) || session.volatile() {
        return Ok(None);
    }
    let used = session.into_used();
    if calls_writer(w, env, rows.iter().flatten(), false)? {
        return Ok(None);
    }
    let pure = rows.iter().flatten().all(is_pure_expr);
    let direct_row = direct_insert_row(&t, &targets, &rows, env.params);
    let checks = bind_checks(w, &t, Env { now: &probe, ..env })?;
    if probe.get().is_some() {
        return Ok(None);
    }
    let generated = bind_generated(w, &t, env)?;
    Ok(Some(InsertPlan { table: t, generated, targets, rows, checks, pure, direct_row, used, returning, returned: returned.into() }))
}

fn shared_modify(w: &mut WriteView, env: Env, table: &TableRef, update: Option<&Update>, filter: Option<&Expr>) -> Result<Option<ChangeKind>> {
    let Relation::Table(t) = env.named(w, table)? else { return Ok(None) };
    let right = if update.is_some() { privileges::UPDATE } else { privileges::DELETE };
    if t.has_leaves() || t.parent.is_some() || t.triggers.iter().any(|tr| !tr.disabled) || env.limited(w, &t)? || !env.shared.objects.allows(w, false, || Object::table(&t), privileges::SELECT | right)? {
        return Ok(None);
    }
    let target = Target::plain(t.clone());
    let session = Session::new(w, &env.shared.objects, false, true).with_search_path(env.search_path());
    let tables = scope(visible(table), &t);
    let b = Binder { tables: &tables, reusable: true, ..Binder::plain(env.params, env.now, Some(&session)) };
    let set = update.map(|u| bind_set(&b, &target, u)).transpose()?;
    let filter = filter.map(|f| b.boolean(f, "WHERE")).transpose()?;
    // funkcja, która sama zapisuje, wymaga snapshotu i sprawdzenia wierszy – robi to zwykła droga
    if session.volatile() || !session.into_used().is_empty() {
        return Ok(None);
    }
    if calls_writer(w, env, set.iter().flat_map(|(_, exprs)| exprs).chain(&filter), false)? {
        return Ok(None);
    }
    let keeps_old = set.as_ref().map_or(Ok(true), |(columns, _)| keeps_old(w, env, &t, columns))?;
    let patch = match &set {
        // CHECK może czytać każdą kolumnę, a zbiór kolumn mieści ich 64; domeny wymagają sprawdzeń ograniczeń
        Some((columns, exprs)) if !keeps_old && !columns.iter().any(|&c| t.columns[c].generated) && t.checks.is_empty() && t.columns.len() <= 64 && !t.columns.iter().any(|c| c.ty.has_domain()) => {
            let mut needed = vec![false; t.columns.len()];
            mark(&mut needed, exprs.iter().chain(&filter));
            Some(column_set(&needed))
        }
        _ => None,
    };
    let pk_eq = match (&patch, &filter) {
        (Some(_), Some(f)) => extract_pk_eq(&t, f),
        _ => None,
    };
    let pure = set.iter().flat_map(|(_, exprs)| exprs).chain(&filter).all(is_pure_expr);
    let generated = bind_generated(w, &t, env)?;
    Ok(Some(ChangeKind::Modify { table: t, generated, filter, set, keeps_old, patch, pk_eq, pure }))
}

#[derive(Default)]
struct ChangeScratch {
    row: Vec<Value>,
    new: Vec<Value>,
    key: Vec<u8>,
    encoded: Vec<u8>,
    idx_key: Vec<u8>,
    idx_val: Vec<u8>,
}

thread_local! {
    static CHANGE_SCRATCH: RefCell<ChangeScratch> = RefCell::new(ChangeScratch::default());
}

/// Bufor na czas jednego wykonania `insert_cached` / `patch_pk_one`; zawsze czyści `row`/`new`, żeby nie trzymać wartości w TLS.
fn with_scratch<T>(f: impl FnOnce(&mut ChangeScratch) -> Result<T>) -> Result<T> {
    struct Clear<'a>(&'a mut ChangeScratch);
    impl Drop for Clear<'_> {
        fn drop(&mut self) {
            self.0.row.clear();
            self.0.new.clear();
        }
    }
    CHANGE_SCRATCH.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            let c = Clear(&mut guard);
            f(c.0)
        } else {
            let mut local = ChangeScratch::default();
            f(&mut local)
        }
    })
}

/// Szybki jednowierszowy UPDATE po pełnym kluczu głównym w `patch_rows`. `Ok(None)` = zejście do `matching_raw`.
#[allow(clippy::too_many_arguments)]
fn patch_pk_one(
    w: &mut WriteView,
    env: Env,
    t: &Table,
    filter: &Bound,
    pk_eq: &[Bound],
    columns: Columns,
    set: &[usize],
    exprs: &[Bound],
    pure: bool,
) -> Result<Option<u64>> {
    if !pure {
        return Ok(None);
    }
    enum PatchStep {
        Skip,
        Write,
        BadNull(Vec<u8>),
    }
    with_scratch(|sc| {
        let p = ParamsOnly(env.params);
        sc.key.clear();
        for (&pk, e) in t.primary_key.iter().zip(pk_eq) {
            let Some(v) = access::key_value(e, t.columns[pk].ty, Some(&p))? else {
                return Ok(None);
            };
            if v.is_null() {
                return Ok(Some(0));
            }
            push_key_collated(&mut sc.key, &v, &t.columns[pk].collation);
        }
        let step = BTree::new(&mut *w, t.tree()).get_with(&sc.key, |raw| {
            decode_columns_into(&mut sc.row, t, &sc.key, raw, columns)?;
            if eval_bool(filter, &sc.row, Some(&p))? != Some(true) {
                return Ok(PatchStep::Skip);
            }
            sc.new.clear();
            for e in exprs {
                sc.new.push(eval(e, &sc.row, Some(&p))?.into_owned());
            }
            if set.iter().zip(&sc.new).any(|(&c, v)| v.is_null() && t.columns[c].not_null) {
                return Ok(PatchStep::BadNull(raw.to_vec()));
            }
            sc.encoded.clear();
            patch_row_into(&mut sc.encoded, t, raw, set, &sc.new)?;
            Ok(PatchStep::Write)
        })?;
        match step {
            None | Some(PatchStep::Skip) => Ok(Some(0)),
            Some(PatchStep::BadNull(raw)) => {
                if rowlock::active() {
                    rowlock::write(t.id, &t.name, &sc.key, Mode::NoKeyUpdate)?;
                }
                let mut full = decode_row(t, &sc.key, &raw)?;
                set.iter().zip(&sc.new).for_each(|(&c, v)| full[c] = v.clone());
                check_row(w, env, t, &Checks::default(), &full)?;
                unreachable!("NOT NULL violation must error");
            }
            Some(PatchStep::Write) => {
                if rowlock::active() {
                    rowlock::write(t.id, &t.name, &sc.key, Mode::NoKeyUpdate)?;
                }
                env.touch(t, &sc.key);
                // `get_with` zapamiętał liść i pozycję komórki w `recent_leaf` – `insert` trafia prosto w stronę
                BTree::new(&mut *w, t.tree()).insert(&sc.key, &sc.encoded)?;
                Ok(Some(1))
            }
        }
    })
}

/// UPDATE, po którym nikt nie potrzebuje całego wiersza ([`ChangeKind::Modify::patch`]): nowe wartości są wstawiane w zapisaną postać.
/// Kolejność jak w [`update_rows`]: najpierw wszystkie wyrażenia, potem blokady wierszy, na końcu sprawdzenia i zapisy po kolei.
#[allow(clippy::too_many_arguments)]
fn patch_rows(
    w: &mut WriteView,
    env: Env,
    t: &Table,
    filter: Option<&Bound>,
    pk_eq: Option<&[Bound]>,
    columns: Columns,
    set: &[usize],
    exprs: &[Bound],
    pure: bool,
) -> Result<u64> {
    if let (Some(f), Some(pk)) = (filter, pk_eq)
        && let Some(count) = patch_pk_one(w, env, t, f, pk, columns, set, exprs, pure)?
    {
        return Ok(count);
    }
    let cx = env.cx_with(Source::Borrowed(w), Cow::Borrowed(env.params));
    let mut rows = cx.matching_raw(t, filter, columns)?;
    for (_, _, row) in &mut rows {
        let new = exprs.iter().map(|e| Ok(eval(e, row, Some(&cx))?.into_owned())).collect::<Result<_>>()?;
        *row = new; // od teraz wartości kolumn `set`
    }
    drop(cx);
    if rowlock::active() {
        rows.iter().try_for_each(|(key, _, _)| rowlock::write(t.id, &t.name, key, Mode::NoKeyUpdate))?;
    }
    let mut encoded = Vec::new();
    for (key, raw, new) in &rows {
        if set.iter().zip(new).any(|(&c, v)| v.is_null() && t.columns[c].not_null) {
            let mut row = decode_row(t, key, raw)?; // komunikat pokazuje cały wiersz
            set.iter().zip(new).for_each(|(&c, v)| row[c] = v.clone());
            check_row(w, env, t, &Checks::default(), &row)?;
        }
        env.touch(t, key);
        encoded.clear();
        patch_row_into(&mut encoded, t, raw, set, new)?;
        BTree::new(&mut *w, t.tree()).insert(key, &encoded)?;
    }
    Ok(rows.len() as u64)
}

/// Wstawia pojedynczy wiersz z buforów `sc` (wspólna ścieżka `insert_cached` dla `direct_row` i pętli ogólnej).
fn write_cached_row(
    w: &mut WriteView,
    env: Env,
    t: &Arc<Table>,
    checks: &Checks,
    direct: Option<&[Value]>,
    next_id: &mut u64,
    sc: &mut ChangeScratch,
) -> Result<()> {
    let row = direct.unwrap_or(&sc.row);
    if !checks.list.is_empty() || !checks.domains.is_empty() || t.columns.iter().zip(row).any(|(c, v)| c.not_null && v.is_null()) {
        check_row(w, env, t, checks, row)?;
    }
    if t.primary_key.is_empty() {
        *next_id = rowlock::row_id(t.id, *next_id);
        sc.key.clear();
        sc.key.extend_from_slice(&next_id.to_be_bytes());
        *next_id += 1;
    } else {
        row_key_into(&mut sc.key, t, row);
        if sc.key.len() > MAX_KEY_SIZE {
            let msg = format!("primary key value is {} bytes long, maximum is {MAX_KEY_SIZE}", sc.key.len());
            return Err(sql_err("54000", msg));
        }
    }
    sc.encoded.clear();
    encode_row_into(&mut sc.encoded, t, row);
    let locking = rowlock::active();
    if locking {
        check_key(t, &sc.key)?;
    }
    if !BTree::new(&mut *w, t.tree()).insert_new(&sc.key, &sc.encoded)? {
        return Err(duplicate(t, &t.pk_name, &t.primary_key, row));
    }
    if locking {
        hold_key(t, &sc.key)?;
    }
    for ix in &t.indexes {
        add_index_entry_into(w, env, t, ix, &sc.key, row, &mut sc.idx_key, &mut sc.idx_val)?;
    }
    Ok(())
}

/// Czy parametry można użyć bezpośrednio jako wiersz (`VARCHAR(max)` musi zmieścić się w bajtach – wtedy na pewno też w znakach
/// i nie ma obcinanych spacji)?
fn fits_direct(params: &[Value], limits: &[Option<u32>]) -> bool {
    params.len() >= limits.len()
        && params.iter().zip(limits).all(|(v, lim)| match (lim, v) {
            (None, _) | (Some(_), Value::Null) => true,
            // bajty UTF-8 >= liczba znaków: jeśli `s.len() <= max`, tekst na pewno się mieści i nie ma co obcinać
            (Some(max), Value::Text(s)) => s.len() <= *max as usize,
            (Some(_), _) => false,
        })
}

/// Wykonuje zapamiętany prosty `INSERT` – bez wiązania i z buforami TLS współdzielonymi między wierszami i indeksami.
fn insert_cached(w: &mut WriteView, env: Env, plan: &InsertPlan) -> Result<Outcome> {
    let InsertPlan { table: t, targets, rows, checks, pure, .. } = plan;
    let mut returned = Vec::new();
    let mut returning = |row: &[Value]| -> Result<()> {
        if !plan.returning.is_empty() {
            returned.push(project(&plan.returning, row, Some(&ParamsOnly(env.params)))?);
        }
        Ok(())
    };
    let count = with_scratch(|sc| {
        let mut next_id = if t.primary_key.is_empty() { next_row_id(&mut BTree::new(&mut *w, t.tree()))? } else { 0 };
        let checks_fk = t.checks_writes();
        if let Some(limits) = &plan.direct_row
            && fits_direct(env.params, limits)
        {
            let row = &env.params[..limits.len()];
            write_cached_row(w, env, t, checks, Some(row), &mut next_id, sc)?;
            returning(row)?;
            if checks_fk {
                let mut effects = Effects::default();
                effects.written(t, std::iter::once((None, row)));
                if !effects.is_empty() {
                    env.settle(w, effects)?;
                }
            }
            return Ok(1);
        }
        sc.row.clear();
        sc.row.resize(t.columns.len(), Value::Null);
        let mut written: Vec<Vec<Value>> = Vec::new();
        let mut count = 0u64;
        for exprs in rows {
            for (&c, e) in targets.iter().zip(exprs) {
                sc.row[c] = match e {
                    Bound::Const(v) => v.clone(),
                    Bound::Param(i) => env.params[*i].clone(),
                    e if *pure => eval(e, &[], Some(&ParamsOnly(env.params)))?.into_owned(),
                    e => {
                        let cx = env.cx_with(Source::Borrowed(w), Cow::Borrowed(env.params));
                        eval(e, &[], Some(&cx))?.into_owned()
                    }
                };
            }
            plan.generated.fill(w, env, &mut sc.row, None)?;
            write_cached_row(w, env, t, checks, None, &mut next_id, sc)?;
            returning(&sc.row)?;
            count += 1;
            if checks_fk {
                written.push(sc.row.clone());
            }
        }
        if checks_fk && !written.is_empty() {
            let mut effects = Effects::default();
            effects.written(t, written.iter().map(|new| (None, new.as_slice())));
            if !effects.is_empty() {
                env.settle(w, effects)?;
            }
        }
        Ok(count)
    })?;
    plan.used.iter().try_for_each(|s| catalog::save_sequence(w, s))?;
    let rows = (!plan.returning.is_empty()).then(|| Rows::ready(plan.returned.clone(), returned));
    Ok(Outcome { count, rows, ..Outcome::default() })
}

/// Wykonuje zapamiętany INSERT, UPDATE lub DELETE – tak samo jak [`insert`], [`update`] i [`delete`], tylko bez wiązania.
fn change(w: &mut WriteView, env: Env, c: &SharedChange) -> Result<Outcome> {
    let (table, generated, filter, set, keeps_old, patch, pk_eq, pure) = match &c.kind {
        ChangeKind::Insert(plan) => return insert_cached(w, env, plan),
        ChangeKind::Modify { table, generated, filter, set, keeps_old, patch, pk_eq, pure } => {
            (table, generated, filter, set, *keeps_old, *patch, pk_eq.as_deref(), *pure)
        }
    };
    if let (Some(columns), Some((set, exprs))) = (patch, set) {
        let count = patch_rows(w, env, table, filter.as_ref(), pk_eq, columns, set, exprs, pure)?;
        return Ok(Outcome { count, rows: None, ..Outcome::default() });
    }
    let cx = env.cx_with(Source::Borrowed(w), Cow::Borrowed(env.params));
    let found = cx.matching(table, filter.as_ref(), &|_| true, usize::MAX)?;
    let count = found.len() as u64;
    let mut effects = Effects::default();
    match set {
        None => {
            drop(cx);
            delete_rows(w, env, table, found, &mut effects)?;
        }
        Some((columns, exprs)) => {
            let mut rows = Vec::with_capacity(found.len());
            let mut values: Vec<Value> = Vec::with_capacity(exprs.len());
            for (key, mut new) in found {
                // wszystkie wyrażenia czytają stary wiersz (`SET a = b, b = a`)
                values.clear();
                for e in exprs {
                    values.push(eval(e, &new, Some(&cx))?.into_owned());
                }
                let old = if keeps_old { new.clone() } else { Vec::new() };
                for (&c, v) in columns.iter().zip(values.drain(..)) {
                    new[c] = v;
                }
                rows.push((key, old, new));
            }
            drop(cx);
            rows.iter_mut().try_for_each(|(_, _, new)| generated.fill(w, env, new, Some(columns)))?;
            update_rows(w, env, table, columns, rows, &mut effects)?;
        }
    }
    env.settle(w, effects)?;
    Ok(Outcome { count, rows: None, ..Outcome::default() })
}

fn update(w: &mut WriteView, env: Env, u: &Update, read: &mut Option<&mut dyn PageRead>) -> Result<Outcome> {
    let encrypted = w.is_encrypted();
    let relation = env.named(w, &u.table)?;
    let session = Session::new(w, &env.shared.objects, env.private, true).with_search_path(env.search_path());
    let plain = env.binder(&session);
    let target = Target::new(relation, &plain, view::Op::Update)?;
    let t = target.table.clone();
    let shape = target.shape();
    let width = shape.columns.len();
    let mut from = match &u.from {
        Some(f) => Some(from_side(env, &session, f, visible(&u.table), false)?),
        None => None,
    };
    let (tables, merged) = match &from {
        Some(f) => combined(&target, visible(&u.table), f, width),
        None => (scope(visible(&u.table), shape).to_vec(), Vec::new()),
    };
    let b = Binder { tables: &tables, merged: &merged, ..plain };
    let (columns, values) = bind_set(&b, &target, u)?;
    let user = u.filter.as_ref().map(|f| b.boolean(f, "WHERE")).transpose()?;
    let (filter, rest, own) = match &from {
        Some(_) => split_where(&target, user, width),
        None => {
            let (filter, rest) = target.filters(user);
            (filter, rest, Vec::new())
        }
    };
    let mut returning = match &from {
        Some(f) => Returning::beside(&b, &target, &u.returning, f.width())?,
        None => Returning::new(&b, &target, visible(&u.table), &u.returning)?,
    }.with_budget(env.settings.work_mem(), encrypted);
    if let Some(f) = &mut from {
        f.restrict(own);
    }
    let filter = target.secured(&plain, Some(PolicyCommand::Update), filter)?;
    let limits = target.row_checks(&plain, Kind::Update)?;
    let used = session.into_used();
    if noting(env) {
        let exprs = rest.iter().chain(&values).collect();
        let source = from.as_ref().map(|f| &*f.plan);
        let cx = env.cx_rw(read, w);
        let key = joined_index(&target, &cx, filter.as_ref(), rest.as_ref(), from.as_ref())?;
        target.note(&cx, Noted { verb: "Update", reads: true, filter: filter.as_ref(), key, source, exprs, ..Noted::default() })?;
    }
    let generated = bind_generated(w, &t, env)?;
    trigger::fire_before_statement(w, env, &t, Event::Update, &columns)?;
    let after_row = trigger::has_after_row(&t, Event::Update, &columns);
    let after_columns: Arc<[usize]> = Arc::from(columns.as_slice());
    let instead = target.instead().is_some();
    let eval_volatile = calls_writer(w, env, values.iter().chain(&filter).chain(&rest).chain(limits.exprs()), from.is_some() || instead || target.has_subquery())?;
    let mut own_eval = late_snapshot(w, read, eval_volatile)?;
    let pairs = match &from {
        Some(f) => Some(Pairs::new(materialize(w, &mut read_from(&mut own_eval, read), env, f)?, rest.as_ref(), target.extended_width())),
        None => None,
    };
    let mut spots = Spots::new(&t, &columns, instead)?;
    if spots.row_by_row() || !t.has_leaves() && target.runner(w, env, Event::Update, &columns)?.is_some() {
        let mut candidates = Vec::new();
        {
            let read_eval = &mut read_from(&mut own_eval, read);
            let cx = env.cx_rw(read_eval, w);
            match &pairs {
                None => {
                    for (key, old) in target.matching(&cx, filter.as_ref())? {
                        if env.is_touched(&t, &key) {
                            continue;
                        }
                        let extended = target.extend(&old, Some(&cx))?;
                        if let Some(r) = &rest
                            && eval_bool(r, &extended, Some(&cx))? != Some(true)
                        {
                            continue;
                        }
                        let mut new = old.clone();
                        for (c, e) in columns.iter().zip(&values) {
                            new[*c] = eval(e, &extended, Some(&cx))?.into_owned();
                        }
                        candidates.push((key, old, new, Vec::new()));
                    }
                }
                Some(pairs) => {
                    for (key, old) in target.paired(&cx, filter.as_ref(), rest.as_ref(), pairs)? {
                        if env.is_touched(&t, &key) {
                            continue;
                        }
                        let extended = target.extend(&old, Some(&cx))?;
                        pairs.each(&extended, rest.as_ref(), &cx, |joined, side| {
                            let mut new = old.clone();
                            for (c, e) in columns.iter().zip(&values) {
                                new[*c] = eval(e, joined, Some(&cx))?.into_owned();
                            }
                            let side = if returning.items.is_empty() { Vec::new() } else { side.to_vec() };
                            candidates.push((key.clone(), old.clone(), new, side));
                            Ok(instead) // wyzwalacz `INSTEAD OF` dostaje każdą pasującą parę
                        })?;
                    }
                }
            }
        }
        drop(own_eval);
        let mut own = late_snapshot(w, read, target.has_subquery() || limits.has_subquery())?;
        let read = &mut read_from(&mut own, read);
        let mut written: Vec<Change> = Vec::new();
        let mut count = 0u64;
        for (key, old, proposed, side) in candidates {
            let Some(change) = spots.change(w, env, read, &limits.update, &key, &old, proposed)? else { continue };
            let Some(new) = &change.new else {
                written.push(Change { old: Some(old), ..change });
                continue;
            };
            match &target.view {
                Some(v) => {
                    let cx = env.cx_rw(read, w);
                    let extended = v.extend(new, Some(&cx))?;
                    v.check(&extended, new, Some(&cx))?;
                    if !returning.items.is_empty() {
                        let before = v.extend(&old, Some(&cx))?;
                        returning.add(&[&extended[..], &side].concat(), Some(&before), Some(&extended))?;
                    }
                }
                None => {
                    if !returning.items.is_empty() {
                        returning.add(&[&new[..], &side].concat(), Some(&old), Some(new))?;
                    }
                }
            }
            count += 1;
            if !instead {
                written.push(Change { old: Some(old), ..change });
            }
        }
        let mut effects = Effects::default();
        spots.settle(w, env, written, &mut effects)?;
        effects.end_statement(&t, Event::Update, &columns);
        if !effects.is_empty() {
            env.settle(w, effects)?;
        }
        return returning.finish(w, env, &used, count);
    }
    let mut rows = Vec::new();
    // Wszystkie pasujące wiersze naraz – dopiero potem zmieniamy drzewo. Inaczej UPDATE mógłby
    // trafić na wiersz, który sam przed chwilą przesunął, i zmienić go drugi raz.
    {
        let read_eval = &mut read_from(&mut own_eval, read);
        let cx = env.cx_rw(read_eval, w);
        match &pairs {
            None => {
                for (key, old) in target.matching(&cx, filter.as_ref())? {
                    if env.is_touched(&t, &key) {
                        continue;
                    }
                    let extended = target.extend(&old, Some(&cx))?;
                    if let Some(r) = &rest
                        && eval_bool(r, &extended, Some(&cx))? != Some(true)
                    {
                        continue;
                    }
                    let mut new = old.clone();
                    for (c, e) in columns.iter().zip(&values) {
                        new[*c] = eval(e, &extended, Some(&cx))?.into_owned();
                    }
                    generated.compute(&mut new, Some(&columns), Some(&cx))?;
                    policy::enforce(&limits.update, Subject::New, &t, &new, Some(&cx))?;
                    if !returning.items.is_empty() {
                        let after = target.extend(&new, Some(&cx))?;
                        returning.add(&after, Some(&extended), Some(&after))?;
                    }
                    drop(extended);
                    rows.push((key, old, new));
                }
            }
            Some(pairs) => {
                for (key, old) in target.paired(&cx, filter.as_ref(), rest.as_ref(), pairs)? {
                    if env.is_touched(&t, &key) {
                        continue;
                    }
                    let mut new = None;
                    let extended = target.extend(&old, Some(&cx))?;
                    pairs.each(&extended, rest.as_ref(), &cx, |joined, side| {
                        let row = new.insert(old.clone());
                        for (c, e) in columns.iter().zip(&values) {
                            row[*c] = eval(e, joined, Some(&cx))?.into_owned();
                        }
                        generated.compute(row, Some(&columns), Some(&cx))?;
                        policy::enforce(&limits.update, Subject::New, &t, row, Some(&cx))?;
                        if !returning.items.is_empty() {
                            let after = target.extend(row, Some(&cx))?;
                            returning.add(&[&after[..], side].concat(), Some(&extended), Some(&after))?;
                        }
                        Ok(false) // wiersz celu zmienia się co najwyżej raz; PostgreSQL wybiera dowolny pasujący wiersz
                    })?;
                    drop(extended);
                    if let Some(new) = new {
                        rows.push((key, old, new));
                    }
                }
            }
        }
    }
    drop(own_eval);
    let count = rows.len() as u64;
    let checked = match &target.view {
        Some(v) if v.has_checks() => rows.iter().map(|r| r.2.clone()).collect(),
        _ => Vec::new(),
    };
    let mut own = late_snapshot(w, read, !checked.is_empty() && target.has_subquery())?;
    let read = &mut read_from(&mut own, read);
    let mut effects = Effects::default();
    if eval_volatile {
        rows.iter().try_for_each(|(key, old, _)| check_unmodified(w, env, &t, key, old, "updated"))?;
    }
    if t.has_leaves() {
        let changes = spots.update(w, env, rows)?;
        spots.settle(w, env, changes, &mut effects)?;
    } else {
        if after_row {
            for (_, old, new) in &rows {
                effects.push_after_row(t.clone(), Event::Update, &after_columns, Some(old.clone()), Some(new.clone()));
            }
        }
        update_rows(w, env, &t, &columns, rows, &mut effects)?;
    }
    if let Some(v) = &target.view {
        let cx = env.cx_rw(read, w);
        for row in &checked {
            v.check(&v.extend(row, Some(&cx))?, row, Some(&cx))?;
        }
    }
    effects.end_statement(&t, Event::Update, &columns);
    if !effects.is_empty() {
        env.settle(w, effects)?;
    }
    returning.finish(w, env, &used, count)
}

/// Tabela, z której `DELETE` bez warunku, USING i RETURNING usuwa wszystko naraz, bez czytania wierszy.
fn clears<'r, P: PageRead>(p: &mut P, env: Env, relation: &'r Relation) -> Result<Option<&'r Arc<Table>>> {
    if let Relation::Table(t) = relation
        && env.changes.is_none()
        && !t.triggers.iter().any(|tr| !tr.disabled)
        && !env.limited(p, t)?
        && !t.has_leaves()
        && !rowlock::drafting() // wyczyszczenia całego drzewa nie da się odtworzyć z brudnopisu
        && !foreign::is_referenced(p, env, t)?
    {
        return Ok(Some(t));
    }
    Ok(None)
}

fn note_clear(cx: &Cx, t: &Table) -> Result<()> {
    let c = explain::Change { verb: "Delete", table: &t.name, target: explain::Target::Whole, source: None, values: None, exprs: Vec::new() };
    explain::change(c, cx).map(|_| ())
}

fn delete(w: &mut WriteView, env: Env, table: &TableRef, using: Option<&From>, filter: Option<&Expr>, returning: &super::ast::Returning, read: &mut Option<&mut dyn PageRead>) -> Result<Outcome> {
    let relation = env.named(w, table)?;
    if using.is_none()
        && filter.is_none()
        && returning.is_empty()
        && let Some(t) = clears(w, env, &relation)?
        && env.shared.objects.allows(w, env.private, || Object::table(t), privileges::DELETE)?
    {
        rowlock::table(t.id, &t.name)?;
        if noting(env) {
            note_clear(&env.cx_rw(read, w), t)?;
        }
        for ix in &t.indexes {
            catalog::clear_index_storage(&mut *w, ix)?;
        }
        return Ok(Outcome { count: BTree::new(w, t.tree()).clear()?, rows: None, ..Outcome::default() });
    }
    let encrypted = w.is_encrypted();
    let session = Session::new(w, &env.shared.objects, env.private, true).with_search_path(env.search_path());
    let plain = env.binder(&session);
    let target = Target::new(relation, &plain, view::Op::Delete)?;
    target.may_delete()?;
    let t = target.table.clone();
    let width = target.shape().columns.len();
    let mut from = match using {
        Some(f) => Some(from_side(env, &session, f, visible(table), false)?),
        None => None,
    };
    let (tables, merged) = match &from {
        Some(f) => combined(&target, visible(table), f, width),
        None => (scope(visible(table), target.shape()).to_vec(), Vec::new()),
    };
    let b = Binder { tables: &tables, merged: &merged, ..plain };
    let user = filter.map(|f| b.boolean(f, "WHERE")).transpose()?;
    let (filter, rest, own) = match &from {
        Some(_) => split_where(&target, user, width),
        None => {
            let (filter, rest) = target.filters(user);
            (filter, rest, Vec::new())
        }
    };
    let mut returning = match &from {
        Some(f) => Returning::beside(&b, &target, returning, f.width())?,
        None => Returning::new(&b, &target, visible(table), returning)?,
    }.with_budget(env.settings.work_mem(), encrypted);
    if let Some(f) = &mut from {
        f.restrict(own);
    }
    let filter = target.secured(&plain, Some(PolicyCommand::Delete), filter)?;
    let used = session.into_used();
    if noting(env) {
        let source = from.as_ref().map(|f| &*f.plan);
        let cx = env.cx_rw(read, w);
        let key = joined_index(&target, &cx, filter.as_ref(), rest.as_ref(), from.as_ref())?;
        target.note(&cx, Noted { verb: "Delete", reads: true, filter: filter.as_ref(), key, source, exprs: rest.iter().collect(), ..Noted::default() })?;
    }
    trigger::fire_before_statement(w, env, &t, Event::Delete, &[])?;
    let after_row = trigger::has_after_row(&t, Event::Delete, &[]);
    let no_columns = Arc::default();
    let instead = target.instead().is_some();
    if t.has_leaves() || target.runner(w, env, Event::Delete, &[])?.is_some() {
        let mut spots = Spots::new(&t, &[], instead)?;
        let eval_volatile = calls_writer(w, env, filter.iter().chain(&rest), from.is_some() || instead || target.has_subquery())?;
        let mut own_eval = late_snapshot(w, read, eval_volatile)?;
        let candidates: Vec<(Vec<u8>, Vec<Value>, Vec<Value>)> = {
            let read_eval = &mut read_from(&mut own_eval, read);
            match &from {
                Some(f) => {
                    let pairs = Pairs::new(materialize(w, read_eval, env, f)?, rest.as_ref(), target.extended_width());
                    let cx = env.cx_rw(read_eval, w);
                    let mut kept = Vec::new();
                    for (key, row) in target.paired(&cx, filter.as_ref(), rest.as_ref(), &pairs)? {
                        if env.is_touched(&t, &key) {
                            continue;
                        }
                        let extended = target.extend(&row, Some(&cx))?;
                        pairs.each(&extended, rest.as_ref(), &cx, |joined, _| {
                            let ret = if returning.items.is_empty() { Vec::new() } else { joined.to_vec() };
                            kept.push((key.clone(), row.clone(), ret));
                            Ok(instead) // wyzwalacz `INSTEAD OF` dostaje każdą pasującą parę
                        })?;
                    }
                    kept
                }
                None => {
                    let mut rows = target.matching(&env.cx_rw(read_eval, w), filter.as_ref())?;
                    rows.retain(|(key, _)| !env.is_touched(&t, key));
                    if target.view.is_some() {
                        let cx = env.cx_rw(read_eval, w);
                        let mut kept = Vec::with_capacity(rows.len());
                        for (key, row) in rows {
                            let extended = target.extend(&row, Some(&cx))?;
                            if let Some(r) = &rest
                                && eval_bool(r, &extended, Some(&cx))? != Some(true)
                            {
                                continue;
                            }
                            let ret = if !returning.items.is_empty() { extended.into_owned() } else { Vec::new() };
                            kept.push((key, row, ret));
                        }
                        kept
                    } else {
                        rows.into_iter()
                            .map(|(k, r)| {
                                let ret = if !returning.items.is_empty() { r.clone() } else { Vec::new() };
                                (k, r, ret)
                            })
                            .collect()
                    }
                }
            }
        };
        drop(own_eval);
        let mut deleted = Vec::new();
        let mut count = 0u64;
        for (key, row, ret) in candidates {
            let Some(change) = spots.delete(w, env, &key, &row)? else { continue };
            if !returning.items.is_empty() {
                returning.add(&ret, Some(&ret), None)?;
            }
            count += 1;
            if !instead {
                deleted.push(Change { old: Some(row), ..change });
            }
        }
        let mut effects = Effects::default();
        spots.settle(w, env, deleted, &mut effects)?;
        effects.end_statement(&t, Event::Delete, &[]);
        if !effects.is_empty() {
            env.settle(w, effects)?;
        }
        return returning.finish(w, env, &used, count);
    }
    let eval_volatile = calls_writer(w, env, filter.iter().chain(&rest), from.is_some() || target.has_subquery())?;
    let mut own_eval = late_snapshot(w, read, eval_volatile)?;
    let rows = {
        let read_eval = &mut read_from(&mut own_eval, read);
        match &from {
            Some(f) => {
                let pairs = Pairs::new(materialize(w, read_eval, env, f)?, rest.as_ref(), target.extended_width());
                let cx = env.cx_rw(read_eval, w);
                let mut kept = Vec::new();
                for (key, row) in target.paired(&cx, filter.as_ref(), rest.as_ref(), &pairs)? {
                    if env.is_touched(&t, &key) {
                        continue;
                    }
                    let mut found = false;
                    pairs.each(&target.extend(&row, Some(&cx))?, rest.as_ref(), &cx, |joined, _| {
                        found = true;
                        returning.add(joined, Some(joined), None)?;
                        Ok(false) // wiersz celu usuwa się co najwyżej raz
                    })?;
                    if found {
                        kept.push((key, row));
                    }
                }
                kept
            }
            None => {
                let mut rows = target.matching(&env.cx_rw(read_eval, w), filter.as_ref())?;
                rows.retain(|(key, _)| !env.is_touched(&t, key));
                if target.view.is_some() {
                    let cx = env.cx_rw(read_eval, w);
                    let mut kept = Vec::with_capacity(rows.len());
                    for (key, row) in rows {
                        let extended = target.extend(&row, Some(&cx))?;
                        if let Some(r) = &rest
                            && eval_bool(r, &extended, Some(&cx))? != Some(true)
                        {
                            continue;
                        }
                        returning.add(&extended, Some(&extended), None)?;
                        drop(extended);
                        kept.push((key, row));
                    }
                    rows = kept;
                } else {
                    rows.iter().try_for_each(|(_, row)| returning.add(row, Some(row), None))?;
                }
                rows
            }
        }
    };
    drop(own_eval);
    let count = rows.len() as u64;
    let mut effects = Effects::default();
    if after_row {
        for (_, row) in &rows {
            effects.push_after_row(t.clone(), Event::Delete, &no_columns, Some(row.clone()), None);
        }
    }
    if eval_volatile {
        rows.iter().try_for_each(|(key, old)| check_unmodified(w, env, &t, key, old, "deleted"))?;
    }
    delete_rows(w, env, &t, rows, &mut effects)?;
    effects.end_statement(&t, Event::Delete, &[]);
    if !effects.is_empty() {
        env.settle(w, effects)?;
    }
    returning.finish(w, env, &used, count)
}

enum BoundMergeAction {
    DoNothing,
    Delete,
    Update(Vec<(usize, Bound)>),
    Insert {
        targets: Vec<usize>,
        values: Vec<Bound>,
        omitted: Vec<(usize, Bound)>,
    },
}

struct BoundMergeClause {
    kind: MergeWhen,
    condition: Option<Bound>,
    action: BoundMergeAction,
}

impl BoundMergeClause {
    fn exprs(&self) -> Box<dyn Iterator<Item = &Bound> + '_> {
        match &self.action {
            BoundMergeAction::DoNothing | BoundMergeAction::Delete => Box::new(self.condition.iter()),
            BoundMergeAction::Update(set) => Box::new(self.condition.iter().chain(set.iter().map(|s| &s.1))),
            BoundMergeAction::Insert { values, omitted, .. } => Box::new(self.condition.iter().chain(values).chain(omitted.iter().map(|o| &o.1))),
        }
    }

    fn has_subquery(&self) -> bool {
        self.exprs().any(Bound::has_subquery)
    }
}

/// Podzapytanie z `SET (a, b) = (SELECT ...)` w trakcie wiązania kolejnych kolumn.
type SetSource = Option<(plan::SelectPlan, Vec<(DataType, Derivation)>, SharedRow)>;

/// Wartość przypisania; kolumny jednego `(a, b) = (SELECT ...)` dostają ten sam plan i wspólny wiersz.
fn assign_value(b: &Binder, multi: &mut SetSource, e: &Expr, column: &str, ty: DataType) -> Result<Bound> {
    let Expr::SetColumn { select, index, columns, pos } = e else { return b.assign(e, column, ty) };
    if let Some(s) = select {
        let (plan, types) = b.subquery_columns(s).map_err(|e| e.or_at(*pos))?;
        if types.len() != *columns {
            return Err(sql_err_at("42601", "number of columns does not match number of values", *pos));
        }
        *multi = Some((plan, types, SharedRow::default()));
    }
    let Some((plan, types, row)) = multi else { return Err(sql_err_at("XX000", "multiple-column assignment without its subquery", *pos)) };
    let (from, derivation) = types[*index].clone();
    let q = Subquery::new(SubqueryKind::Column { index: *index, row: row.clone() }, plan.clone());
    b.assign_bound((Bound::Subquery(Box::new(q)), Ty::Is(from), derivation), column, ty)
}

/// To, czego [`assign_path`] potrzebuje na każdym poziomie.
struct PathTarget<'a, 'b> {
    b: &'a Binder<'b>,
    /// Przypisywana wartość dopasowana do nazwy i typu miejsca, na które wskazuje ścieżka.
    leaf: &'a mut dyn FnMut(&str, DataType) -> Result<Bound>,
    remap: &'a dyn Fn(&mut Bound),
    column: &'a Name,
}

/// Nowa wartość zmiennej PL/pgSQL po `zmienna.pole[1] := e`.
pub(super) fn assign_part(b: &Binder, old: Bound, ty: DataType, path: &[Subscript], e: &Expr, name: &str) -> Result<Bound> {
    let column = Name { text: name.into(), pos: 0 };
    assign_path(&mut PathTarget { b, leaf: &mut |name, ty| b.assign(e, name, ty), remap: &|_| (), column: &column }, old, ty, path, name)
}

/// Nowa wartość kolumny (albo jej części `old` typu `ty`) po `SET kolumna.pole[1] = e`. Bez ścieżki sama wartość.
fn assign_path(at: &mut PathTarget, old: Bound, ty: DataType, path: &[Subscript], name: &str) -> Result<Bound> {
    let Some(first) = path.first() else { return (at.leaf)(name, ty) };
    if let Subscript::Field(f) = first {
        let refused = |code, why: String| sql_err_at(code, format!("cannot assign to field \"{}\" of column \"{name}\" because {why}", f.text), at.column.pos);
        let DataType::Composite(id) = ty.storage_type() else {
            return Err(refused("42804", format!("its type {} is not a composite type", enum_type::display_type_name(ty))));
        };
        let shape = super::composite::shape(id);
        let Some(index) = shape.fields.iter().position(|x| x.name == f.text) else {
            return Err(refused("42703", format!("there is no such column in data type {}", enum_type::display_type_name(ty))));
        };
        let (old, part) = super::record::take_field(old, &shape, index);
        let value = assign_path(at, part, shape.fields[index].ty, &path[1..], &f.text)?;
        return Ok(Bound::Record(Box::new(RecordOp::Set { expr: old, index, value, shape })));
    }
    let Some(elem) = ty.subscript_type() else {
        let msg = format!("cannot subscript type {} because it does not support subscripting", enum_type::display_type_name(ty));
        return Err(sql_err_at("42804", msg, at.column.pos));
    };
    if ty.storage_type() == DataType::Base(super::base_type::BaseKind::Hstore) {
        if path.len() != 1 {
            return Err(sql_err_at("0A000", "hstore subscript must have only one key", at.column.pos));
        }
        let Subscript::Index(key) = &path[0] else {
            return Err(sql_err_at("0A000", "hstore subscript does not support slices", at.column.pos));
        };
        let (mut key, _, _) = super::expr::coerce(at.b.bind(key)?, DataType::Text)?;
        (at.remap)(&mut key);
        let value = (at.leaf)(name, DataType::Text)?;
        let set = arrayfn::hstore_set(old, key, value, ty).0;
        return if ty.has_domain() { at.b.wrap_domain(set, ty, false) } else { Ok(set) };
    }
    let (subs, rest) = path.split_at(path.iter().position(|s| matches!(s, Subscript::Field(_))).unwrap_or(path.len()));
    let (parts, mut bounds) = at.b.subscripts(subs, true)?;
    bounds.iter_mut().for_each(at.remap);
    let slice = parts.iter().any(|p| matches!(p, Part::Slice { .. }));
    let part = match rest.is_empty() {
        true => Bound::Const(Value::Null), // stara wartość elementu jest niepotrzebna
        false => arrayfn::subscript((old.clone(), Ty::Is(ty), Derivation::for_ty(Ty::Is(ty))), parts.clone(), bounds.clone())?.0,
    };
    let value = assign_path(at, part, if slice { ty } else { elem }, rest, name)?;
    Ok(arrayfn::assign(old, parts, bounds, value, ty)?.0)
}

/// Przypisania z SET (UPDATE, MERGE, ON CONFLICT): kolumna tabeli i wyrażenie po `remap`. `plain` wiąże wartości domyślne.
fn bind_assignments(
    b: &Binder,
    plain: &Binder,
    target: &Target,
    raw_set: &[Assignment],
    remap: &dyn Fn(&mut Bound),
) -> Result<Vec<(usize, Bound)>> {
    let t = &target.table;
    let shape = target.shape();
    // podzapytanie z `(a, b) = (SELECT ...)`: plan, typy kolumn i wspólny wiersz
    let mut multi = None;
    // (kolumna, wyrażenie, czy przypisanie do elementu tablicy)
    let mut set: Vec<(usize, Bound, bool)> = Vec::with_capacity(raw_set.len());
    for (n, subs, e) in raw_set {
        let shown = target_column(shape, n)?;
        let c = target.column(shown, view::Op::Update)?;
        target.may_write(shown, privileges::UPDATE)?;
        let ty = t.columns[c].ty;
        // `SET a[1] = x, a[2] = y` – kolejne przypisania do elementów tej samej kolumny działają po kolei (jak w PostgreSQL)
        let earlier = set.iter().position(|s| s.0 == c);
        if let Some(i) = earlier
            && (subs.is_empty() || !set[i].2)
        {
            return Err(sql_err_at("42601", format!("multiple assignments to same column \"{}\"", t.columns[c].name), n.pos));
        }
        if e.is_some() {
            check_set(&t.columns[c], n)?;
        }
        let e = match e {
            Some(e) => {
                let old = match earlier {
                    Some(i) => set.remove(i).1,
                    None => Bound::Column(c),
                };
                let mut leaf = |name: &str, ty: DataType| {
                    let mut value = assign_value(b, &mut multi, e, name, ty)?;
                    remap(&mut value);
                    Ok(value)
                };
                assign_path(&mut PathTarget { b, leaf: &mut leaf, remap, column: n }, old, ty, subs, &shape.columns[shown].name)?
            }
            None => target.default(plain, c, false)?,
        };
        set.push((c, e, !subs.is_empty()));
    }
    Ok(set.into_iter().map(|(c, e, _)| (c, e)).collect())
}

/// Wyrażenie nad wierszem celu, wyrażenie nad wierszem źródła i sortowanie, w którym mają być równe.
type Equality = (Bound, Bound, Collation);

/// Równości `wyrażenie(cel) = wyrażenie(źródło)` z warunku łączącego cel ze źródłem: po nich szuka się par ([`Pairs`]).
fn pair_equalities(on: &Bound, ext: usize) -> Vec<Equality> {
    let mut out = Vec::new();
    for part in plan::split(on.clone()) {
        let Bound::Compare(BinOp::Eq, coll, l, r) = part else { continue };
        if l.is_volatile() || r.is_volatile() || l.has_subquery() || r.has_subquery() {
            continue;
        }
        let (mut lc, mut rc) = (Vec::new(), Vec::new());
        l.columns(&mut lc);
        r.columns(&mut rc);
        let l_tgt = !lc.is_empty() && lc.iter().all(|&c| c < ext);
        let l_src = !lc.is_empty() && lc.iter().all(|&c| c >= ext);
        let r_tgt = !rc.is_empty() && rc.iter().all(|&c| c < ext);
        let r_src = !rc.is_empty() && rc.iter().all(|&c| c >= ext);
        let (tgt, mut src) = if l_tgt && r_src {
            (*l, *r)
        } else if l_src && r_tgt {
            (*r, *l)
        } else {
            continue;
        };
        src.map_columns(0, &mut |c| Bound::Column(c - ext));
        out.push((tgt, src, coll));
    }
    out
}

/// Wiersze źródła (`UPDATE ... FROM`, `DELETE ... USING`, `MERGE`) i równości, po których łączą się z celem.
struct Pairs {
    rows: Vec<Vec<Value>>,
    equalities: Vec<Equality>,
    /// Wiersze źródła według wartości z równości; powstaje przy pierwszym wierszu celu.
    index: OnceCell<HashMap<Vec<u8>, Vec<usize>>>,
}

/// Wspólny skrót wartości z jednej strony równości; `None`, gdy któraś jest NULL-em (nie równa się niczemu).
fn pair_key<'e>(exprs: impl Iterator<Item = &'e Bound>, collations: &[Collation], row: &[Value], cx: &Cx) -> Result<Option<Vec<u8>>> {
    let values = exprs.map(|e| eval(e, row, Some(cx))).collect::<Result<Vec<_>>>()?;
    Ok((!values.iter().any(|v| v.is_null())).then(|| bucket(values.iter().map(|v| &**v), collations)))
}

impl Pairs {
    /// `on` łączy wiersz celu o długości `ext` z wierszem źródła, który stoi za nim.
    fn new(rows: Vec<Vec<Value>>, on: Option<&Bound>, ext: usize) -> Pairs {
        Pairs { rows, equalities: on.map(|e| pair_equalities(e, ext)).unwrap_or_default(), index: OnceCell::new() }
    }

    fn collations(&self) -> Vec<Collation> {
        self.equalities.iter().map(|e| e.2.clone()).collect()
    }

    /// Wywołuje `hit(połączony wiersz, wiersz źródła)` dla każdej pary, która spełnia `on`, w kolejności źródła, aż `hit` zwróci `false`.
    fn each(&self, left: &[Value], on: Option<&Bound>, cx: &Cx, mut hit: impl FnMut(&[Value], &[Value]) -> Result<bool>) -> Result<()> {
        let found = if self.equalities.is_empty() || self.rows.is_empty() {
            None
        } else {
            let collations = self.collations();
            let index = match self.index.get() {
                Some(index) => index,
                None => {
                    let mut index = HashMap::<_, Vec<usize>>::with_capacity(self.rows.len());
                    for (i, row) in self.rows.iter().enumerate() {
                        interrupt::check()?;
                        if let Some(key) = pair_key(self.equalities.iter().map(|e| &e.1), &collations, row, cx)? {
                            index.entry(key).or_default().push(i);
                        }
                    }
                    self.index.get_or_init(|| index)
                }
            };
            let key = pair_key(self.equalities.iter().map(|e| &e.0), &collations, left, cx)?;
            Some(key.and_then(|k| index.get(&k)).map_or(&[][..], Vec::as_slice))
        };
        let mut joined = left.to_vec();
        for i in 0..found.map_or(self.rows.len(), <[usize]>::len) {
            interrupt::check()?;
            let row = &self.rows[found.map_or(i, |f| f[i])];
            joined.truncate(left.len());
            joined.extend_from_slice(row);
            if let Some(on) = on
                && eval_bool(on, &joined, Some(cx))? != Some(true)
            {
                continue;
            }
            if !hit(&joined, row)? {
                break;
            }
        }
        Ok(())
    }

    /// Warunki, po których można znaleźć wiersze celu bez czytania całej tabeli: na każdy inny klucz ze źródła równości na kolumnach
    /// tabeli o `width` kolumnach i te człony `conditions`, które mówią tylko o celu. `None`, gdy nie ma takich równości albo gdy
    /// kluczy jest co najmniej `budget`.
    fn lookups<'e>(&self, cx: &Cx, conditions: impl Iterator<Item = &'e Bound>, width: usize, budget: f64) -> Result<Option<Vec<Vec<Bound>>>> {
        let in_table = |e: &Bound| {
            let mut columns = Vec::new();
            e.columns(&mut columns);
            !columns.is_empty() && columns.iter().all(|&c| c < width)
        };
        let equalities: Vec<_> = self.equalities.iter().filter(|(target, ..)| in_table(target)).collect();
        if equalities.is_empty() {
            return Ok(None);
        }
        let own: Vec<Bound> = conditions.cloned().flat_map(plan::split).filter(|p| in_table(p) && !p.is_volatile() && !p.has_subquery()).collect();
        let (mut seen, mut out) = (HashSet::new(), Vec::new());
        'rows: for row in &self.rows {
            interrupt::check()?;
            let (mut key, mut parts) = (Vec::new(), Vec::with_capacity(equalities.len() + own.len()));
            for (target, from, coll) in &equalities {
                let v = eval(from, row, Some(cx))?.into_owned();
                if v.is_null() {
                    continue 'rows; // NULL nie jest równy niczemu
                }
                push_key_collated(&mut key, &v, coll);
                parts.push(Bound::Compare(BinOp::Eq, coll.clone(), Box::new(target.clone()), Box::new(Bound::Const(v))));
            }
            if seen.insert(key) {
                parts.extend(own.iter().cloned());
                out.push(parts);
                if out.len() as f64 >= budget {
                    return Ok(None);
                }
            }
        }
        Ok(Some(out))
    }
}

/// Klucz albo indeks, po którym zmiana danych znajdzie wiersze celu – z szacunku, bo klucze ze źródła poznamy dopiero przy wykonaniu.
fn pair_index(cx: &Cx, t: &Table, equalities: &[Equality], filter: Option<&Bound>, source: &plan::SelectPlan) -> Result<Option<String>> {
    let columns: Vec<usize> = equalities.iter().filter_map(|(e, ..)| if let Bound::Column(c) = e { Some(*c).filter(|&c| c < t.columns.len()) } else { None }).collect();
    let Some((name, _)) = access::lookup_path(t, &columns) else { return Ok(None) };
    let rows = source.from.as_ref().map_or(Ok(1.0), |n| Ok::<_, Error>(super::order::size(n, cx)?.1))?;
    Ok((rows < cx.key_budget(t, filter)?).then(|| name.to_string()))
}

/// To samo dla `UPDATE ... FROM` i `DELETE ... USING` z warunkiem `on` łączącym cel ze źródłami.
fn joined_index(target: &Target, cx: &Cx, filter: Option<&Bound>, on: Option<&Bound>, from: Option<&FromSide>) -> Result<Option<String>> {
    match (from, on) {
        (Some(f), Some(on)) if target.instead().is_none() => pair_index(cx, &target.table, &pair_equalities(on, target.extended_width()), filter, &f.plan),
        _ => Ok(None),
    }
}

/// Wiersz zmieniony już przez to MERGE albo inną zmianę danych w tej samej instrukcji.
impl Merge {
    fn writes(&self) -> Kind {
        let any = |f: fn(&MergeAction) -> bool| self.clauses.iter().any(|c| f(&c.action));
        Kind::Merge {
            inserts: any(|a| matches!(a, MergeAction::Insert { .. })),
            updates: any(|a| matches!(a, MergeAction::Update(_))),
            deletes: any(|a| matches!(a, MergeAction::Delete)),
            returning: !self.returning.is_empty(),
        }
    }
}

fn merge_twice() -> Error {
    sql_err("21000", "MERGE command cannot affect row a second time")
        .with_hint("Ensure that not more than one source row matches any one target row.")
}

fn merge(w: &mut WriteView, env: Env, m: &Merge, read: &mut Option<&mut dyn PageRead>) -> Result<Outcome> {
    let encrypted = w.is_encrypted();
    let relation = env.named(w, &m.table)?;
    let session = Session::new(w, &env.shared.objects, env.private, true).with_search_path(env.search_path());
    let plain = env.binder(&session);
    let target = Target::for_merge(relation, &plain, m)?;
    let instead = target.instead().is_some();
    let t = target.table.clone();
    let shape = target.shape();
    let width = shape.columns.len();
    let ext = target.extended_width();
    let vis = visible(&m.table);

    let from = from_side(env, &session, &m.source, vis, m.may_lack_source())?;
    let source_width = from.width();
    let (comb_tables, comb_merged) = combined(&target, vis, &from, width);
    let comb_b = Binder { tables: &comb_tables, merged: &comb_merged, ..plain };

    // zakres tylko źródła (offset od 0) – dla WHEN NOT MATCHED [BY TARGET]
    let mut src_tables = Vec::with_capacity(from.leaves.len());
    let mut src_off = 0;
    for l in &from.leaves {
        src_tables.push(ScopeTable { schema: l.schema.as_deref(), visible: l.visible, table: &l.table, offset: src_off, row: l.row });
        src_off += l.table.columns.len();
    }
    let src_b = Binder { tables: &src_tables, merged: &from.merged, ..plain };
    let refer_target = |e: Error| match &e {
        Error::Sql(s) if s.code == "42P01" && s.message.contains(&format!("table \"{vis}\"")) => {
            sql_err("42P01", format!("invalid reference to FROM-clause entry for table \"{vis}\""))
                .with_hint(format!("There is an entry for table \"{vis}\", but it cannot be referenced from this part of the query."))
        }
        _ => e,
    };

    // zakres tylko celu – dla WHEN NOT MATCHED BY SOURCE
    let tgt_tables = scope(vis, shape);
    let tgt_b = Binder { tables: &tgt_tables, ..plain };

    let mut on = comb_b.boolean(&m.on, "ON")?;
    remap_target(&target, &mut on, width);

    let mut clauses = Vec::with_capacity(m.clauses.len());
    for cl in &m.clauses {
        match cl.kind {
            MergeWhen::Matched => {
                let condition = cl
                    .condition
                    .as_ref()
                    .map(|c| {
                        let mut e = comb_b.boolean(c, "WHEN")?;
                        remap_target(&target, &mut e, width);
                        Ok::<_, Error>(e)
                    })
                    .transpose()?;
                let action = match &cl.action {
                    MergeAction::DoNothing => BoundMergeAction::DoNothing,
                    MergeAction::Delete => {
                        target.may_delete()?;
                        BoundMergeAction::Delete
                    }
                    MergeAction::Update(raw) => {
                        BoundMergeAction::Update(bind_assignments(&comb_b, &plain, &target, raw, &|e| remap_target(&target, e, width))?)
                    }
                    MergeAction::Insert { .. } => unreachable!(),
                };
                clauses.push(BoundMergeClause { kind: MergeWhen::Matched, condition, action });
            }
            MergeWhen::NotMatchedBySource => {
                let condition = cl
                    .condition
                    .as_ref()
                    .map(|c| {
                        let mut e = tgt_b.boolean(c, "WHEN")?;
                        target.remap(&mut e);
                        Ok::<_, Error>(e)
                    })
                    .transpose()?;
                let action = match &cl.action {
                    MergeAction::DoNothing => BoundMergeAction::DoNothing,
                    MergeAction::Delete => {
                        target.may_delete()?;
                        BoundMergeAction::Delete
                    }
                    MergeAction::Update(raw) => {
                        BoundMergeAction::Update(bind_assignments(&tgt_b, &plain, &target, raw, &|e| target.remap(e))?)
                    }
                    MergeAction::Insert { .. } => unreachable!(),
                };
                clauses.push(BoundMergeClause { kind: MergeWhen::NotMatchedBySource, condition, action });
            }
            MergeWhen::NotMatchedByTarget => {
                let condition = cl
                    .condition
                    .as_ref()
                    .map(|c| src_b.boolean(c, "WHEN").map_err(refer_target))
                    .transpose()?;
                let action = match &cl.action {
                    MergeAction::DoNothing => BoundMergeAction::DoNothing,
                    MergeAction::Insert { columns, paths, overriding, values } => {
                        let mut targets = insert_targets(shape, columns.as_deref(), paths)?;
                        let raw_vals = values.as_deref().unwrap_or(&[]);
                        if raw_vals.len() > targets.len() {
                            return Err(sql_err("42601", "INSERT has more expressions than target columns"));
                        }
                        if raw_vals.len() < targets.len() && columns.is_some() {
                            return Err(sql_err("42601", "INSERT has more target columns than expressions"));
                        }
                        targets.truncate(raw_vals.len());
                        target.may_insert(&targets)?;
                        let shown = target.view.is_some().then(|| targets.clone());
                        if shown.is_some() {
                            for i in 0..targets.len() {
                                let c = target.column(targets[i], view::Op::Insert)?;
                                if is_repeated(&targets[..i], c, paths, i) {
                                    return Err(sql_err("42601", format!("multiple assignments to same column \"{}\"", t.columns[c].name)));
                                }
                                targets[i] = c;
                            }
                        }
                        let label = |i: usize| shown.as_ref().map_or(&*t.columns[targets[i]].name, |s| &shape.columns[s[i]].name);
                        let bound_vals = whole_columns(&src_b, &t, &targets, paths, &label, &mut |i, name, ty| match &raw_vals[i] {
                            Some(e) => {
                                check_given(&t.columns[targets[i]], *overriding)?;
                                src_b.assign(e, name, ty).map_err(refer_target)
                            }
                            None => target.default(&plain, targets[i], *overriding),
                        })?;
                        distinct(&mut targets, paths);
                        let omitted = target.omitted(&plain, &targets, *overriding)?;
                        BoundMergeAction::Insert { targets, values: bound_vals, omitted }
                    }
                    MergeAction::Delete | MergeAction::Update(_) => unreachable!(),
                };
                clauses.push(BoundMergeClause { kind: MergeWhen::NotMatchedByTarget, condition, action });
            }
        }
    }

    let action_col = width + source_width;
    // `*` pokazuje najpierw źródło, potem cel – jak w PostgreSQL
    let mut shown = comb_tables.clone();
    shown.rotate_left(1);
    let rb = Binder { tables: &shown, merge_action: Some(action_col), ..comb_b };
    let mut returning = Returning::beside(&rb, &target, &m.returning, source_width + 1)?.with_budget(env.settings.work_mem(), encrypted);
    let (view_base, view_rest) = target.filters(None);
    let view_base = target.secured(&plain, None, view_base)?;
    let limits = target.row_checks(&plain, m.writes())?;
    let used = session.into_used();
    let equalities = pair_equalities(&on, ext);
    let has_not_matched_by_source = clauses.iter().any(|c| c.kind == MergeWhen::NotMatchedBySource);
    let reads_keys = !instead && !has_not_matched_by_source;
    if noting(env) {
        let cx = env.cx_rw(read, w);
        let key = if reads_keys { pair_index(&cx, &t, &equalities, view_base.as_ref(), &from.plan)? } else { None };
        let exprs = view_rest.iter().chain([&on]).chain(clauses.iter().flat_map(BoundMergeClause::exprs)).collect();
        target.note(&cx, Noted { verb: "Merge", reads: true, filter: view_base.as_ref(), key, source: Some(&from.plan), exprs, ..Noted::default() })?;
    }
    let has_ins = clauses.iter().any(|cl| matches!(cl.action, BoundMergeAction::Insert { .. }));
    let has_del = clauses.iter().any(|cl| matches!(cl.action, BoundMergeAction::Delete));
    let mut upd_cols = Vec::new();
    for cl in &clauses {
        if let BoundMergeAction::Update(set) = &cl.action {
            for (c, _) in set {
                if !upd_cols.contains(c) {
                    upd_cols.push(*c);
                }
            }
        }
    }
    t.add_generated(&mut upd_cols);
    let has_upd = clauses.iter().any(|cl| matches!(cl.action, BoundMergeAction::Update(_)));
    if has_ins {
        trigger::fire_before_statement(w, env, &t, Event::Insert, &[])?;
    }
    if has_upd {
        trigger::fire_before_statement(w, env, &t, Event::Update, &upd_cols)?;
    }
    if has_del {
        trigger::fire_before_statement(w, env, &t, Event::Delete, &[])?;
    }
    let late = on.has_subquery() || target.has_subquery() || limits.has_subquery() || clauses.iter().any(BoundMergeClause::has_subquery) || calls_writer(w, env, std::iter::empty(), true)?;
    let mut own = late_snapshot(w, read, late)?;
    let read = &mut read_from(&mut own, read);

    // 1. Materializacja źródła i początkowego stanu celu (sprzed zapisów MERGE)
    let source = Pairs { rows: materialize(w, read, env, &from)?, equalities, index: OnceCell::new() };
    let (target_rows, target_exts) = {
        let cx = env.cx_rw(read, w);
        let mut rows = Vec::new();
        let mut exts = Vec::new();
        // bez WHEN NOT MATCHED BY SOURCE potrzebne są tylko wiersze, które mogą pasować do źródła
        let found = if reads_keys { target.paired(&cx, view_base.as_ref(), Some(&on), &source)? } else { target.matching(&cx, view_base.as_ref())? };
        for (key, row) in found {
            let extended = target.extend(&row, Some(&cx))?.into_owned();
            if let Some(r) = &view_rest
                && eval_bool(r, &extended, Some(&cx))? != Some(true)
            {
                continue;
            }
            rows.push((key, row));
            exts.push(extended);
        }
        (rows, exts)
    };

    // wiersze celu według wartości z równości w `ON`
    let collations = source.collations();
    let by_key = if source.equalities.is_empty() {
        None
    } else {
        let cx = env.cx_rw(read, w);
        let mut map: HashMap<Vec<u8>, Vec<usize>> = HashMap::with_capacity(target_exts.len());
        for (i, row) in target_exts.iter().enumerate() {
            if let Some(key) = pair_key(source.equalities.iter().map(|e| &e.0), &collations, row, &cx)? {
                map.entry(key).or_default().push(i);
            }
        }
        Some(map)
    };

    let mut matched_by_source = vec![false; target_rows.len()];
    let mut affected = vec![false; target_rows.len()];
    let mut written: Vec<Change> = Vec::new();
    let mut count = 0u64;
    let mut merged = [0u64; 3]; // wstawione, zmienione, usunięte
    let mut spots = Spots::new(&t, &upd_cols, instead)?;
    let calls_default = clauses.iter().any(|c| matches!(&c.action, BoundMergeAction::Insert { values, omitted, .. } if values.iter().chain(omitted.iter().map(|o| &o.1)).any(routine::is_used)));

    // 2. Złączenie: dla każdego wiersza źródła dopasowujemy wiersze celu
    for src in &source.rows {
        let candidates: Option<&[usize]> = match &by_key {
            Some(map) => {
                let key = pair_key(source.equalities.iter().map(|e| &e.1), &collations, src, &env.cx_rw(read, w))?;
                Some(key.and_then(|k| map.get(&k)).map_or(&[], Vec::as_slice))
            }
            None => None,
        };
        let n_cand = candidates.map_or(target_rows.len(), <[usize]>::len);
        let mut source_matched = false;
        for ci in 0..n_cand {
            interrupt::check()?;
            let ti = candidates.map_or(ci, |c| c[ci]);
            let mut pair = Vec::with_capacity(ext + source_width);
            pair.extend_from_slice(&target_exts[ti]);
            pair.extend_from_slice(src);
            let is_match = {
                let cx = env.cx_rw(read, w);
                eval_bool(&on, &pair, Some(&cx))? == Some(true)
            };
            if !is_match {
                continue;
            }
            source_matched = true;
            matched_by_source[ti] = true;
            let chosen = {
                let cx = env.cx_rw(read, w);
                let mut hit = None;
                for (idx, cl) in clauses.iter().enumerate() {
                    if cl.kind != MergeWhen::Matched {
                        continue;
                    }
                    let ok = match &cl.condition {
                        Some(f) => eval_bool(f, &pair, Some(&cx))? == Some(true),
                        None => true,
                    };
                    if ok {
                        hit = Some(idx);
                        break;
                    }
                }
                hit
            };
            let Some(idx) = chosen else { continue };
            match &clauses[idx].action {
                BoundMergeAction::DoNothing => {}
                BoundMergeAction::Delete => {
                    enforce(w, read, env, &t, &limits.old_delete, Subject::Target, &target_rows[ti].1)?;
                    if affected[ti] || env.is_touched(&t, &target_rows[ti].0) {
                        return Err(merge_twice());
                    }
                    let (ref key, ref old) = target_rows[ti];
                    let Some(change) = spots.delete(w, env, key, old)? else { continue };
                    affected[ti] = !instead;
                    if !returning.items.is_empty() {
                        let mut ret = Vec::with_capacity(ext + source_width + 1);
                        ret.extend_from_slice(&target_exts[ti]);
                        ret.extend_from_slice(src);
                        ret.push(Value::Text("DELETE".into()));
                        returning.add(&ret, Some(&target_exts[ti]), None)?;
                    }
                    if !instead {
                        written.push(Change { old: Some(old.clone()), ..change });
                    }
                    count += 1;
                    merged[2] += 1;
                }
                BoundMergeAction::Update(set) => {
                    enforce(w, read, env, &t, &limits.old_update, Subject::Target, &target_rows[ti].1)?;
                    if affected[ti] || env.is_touched(&t, &target_rows[ti].0) {
                        return Err(merge_twice());
                    }
                    let (ref key, ref old) = target_rows[ti];
                    let new = {
                        let cx = env.cx_rw(read, w);
                        let mut new = old.clone();
                        for (c, e) in set {
                            new[*c] = eval(e, &pair, Some(&cx))?.into_owned();
                        }
                        new
                    };
                    let Some(change) = spots.change(w, env, read, &limits.update, key, old, new)? else { continue };
                    affected[ti] = !instead;
                    let Some(new) = &change.new else {
                        written.push(Change { old: Some(old.clone()), ..change });
                        continue;
                    };
                    let new_ext = match &target.view {
                        None => Cow::Borrowed(new.as_slice()),
                        Some(v) => {
                            let cx = env.cx_rw(read, w);
                            let extended = v.extend(new, Some(&cx))?;
                            v.check(&extended, new, Some(&cx))?;
                            extended
                        }
                    };
                    if !returning.items.is_empty() {
                        let mut ret = Vec::with_capacity(ext + source_width + 1);
                        ret.extend_from_slice(&new_ext);
                        ret.extend_from_slice(src);
                        ret.push(Value::Text("UPDATE".into()));
                        returning.add(&ret, Some(&target_exts[ti]), Some(&new_ext))?;
                    }
                    if !instead {
                        drop(new_ext);
                        written.push(Change { old: Some(old.clone()), ..change });
                    }
                    count += 1;
                    merged[1] += 1;
                }
                BoundMergeAction::Insert { .. } => unreachable!(),
            }
        }
        if !source_matched {
            let chosen = {
                let cx = env.cx_rw(read, w);
                let mut hit = None;
                for (idx, cl) in clauses.iter().enumerate() {
                    if cl.kind != MergeWhen::NotMatchedByTarget {
                        continue;
                    }
                    let ok = match &cl.condition {
                        Some(f) => eval_bool(f, src, Some(&cx))? == Some(true),
                        None => true,
                    };
                    if ok {
                        hit = Some(idx);
                        break;
                    }
                }
                hit
            };
            let Some(idx) = chosen else { continue };
            if let BoundMergeAction::Insert { targets, values, omitted } = &clauses[idx].action {
                let new = {
                    let cx = env.cx_rw(read, w);
                    let mut row = vec![Value::Null; t.columns.len()];
                    for (&c, e) in targets.iter().zip(values) {
                        row[c] = eval(e, src, Some(&cx))?.into_owned();
                    }
                    for (c, e) in omitted {
                        row[*c] = eval(e, &[], Some(&cx))?.into_owned();
                    }
                    row
                };
                let Some((at, mut new)) = spots.enter(w, env, new)? else { continue };
                let spot = spots.at(w, env, at)?;
                spot.generated.fill(w, env, &mut new, None)?;
                enforce(w, read, env, &t, &limits.insert, Subject::New, &new)?;
                if !instead {
                    spot.insert(w, env, &new, calls_default)?;
                }
                let new_ext = match &target.view {
                    None => Cow::Borrowed(new.as_slice()),
                    Some(v) => {
                        let cx = env.cx_rw(read, w);
                        let extended = v.extend(&new, Some(&cx))?;
                        v.check(&extended, &new, Some(&cx))?;
                        extended
                    }
                };
                if !returning.items.is_empty() {
                    let mut ret = Vec::with_capacity(ext + source_width + 1);
                    ret.extend_from_slice(&new_ext);
                    ret.extend_from_slice(src);
                    ret.push(Value::Text("INSERT".into()));
                    returning.add(&ret, None, Some(&new_ext))?;
                }
                if !instead {
                    written.push(Change::at(at, None, Some(new)));
                }
                count += 1;
                merged[0] += 1;
            }
        }
    }

    // 3. WHEN NOT MATCHED BY SOURCE (PostgreSQL 17+)
    if has_not_matched_by_source {
        let null_src = vec![Value::Null; source_width];
        for (ti, (key, old)) in target_rows.iter().enumerate() {
            if matched_by_source[ti] {
                continue;
            }
            let chosen = {
                let cx = env.cx_rw(read, w);
                let mut hit = None;
                for (idx, cl) in clauses.iter().enumerate() {
                    if cl.kind != MergeWhen::NotMatchedBySource {
                        continue;
                    }
                    let ok = match &cl.condition {
                        Some(f) => eval_bool(f, &target_exts[ti], Some(&cx))? == Some(true),
                        None => true,
                    };
                    if ok {
                        hit = Some(idx);
                        break;
                    }
                }
                hit
            };
            let Some(idx) = chosen else { continue };
            match &clauses[idx].action {
                BoundMergeAction::DoNothing => {}
                _ if env.is_touched(&t, key) => return Err(merge_twice()),
                BoundMergeAction::Delete => {
                    enforce(w, read, env, &t, &limits.old_delete, Subject::Target, old)?;
                    let Some(change) = spots.delete(w, env, key, old)? else { continue };
                    if !returning.items.is_empty() {
                        let mut ret = Vec::with_capacity(ext + source_width + 1);
                        ret.extend_from_slice(&target_exts[ti]);
                        ret.extend_from_slice(&null_src);
                        ret.push(Value::Text("DELETE".into()));
                        returning.add(&ret, Some(&target_exts[ti]), None)?;
                    }
                    if !instead {
                        written.push(Change { old: Some(old.clone()), ..change });
                    }
                    count += 1;
                    merged[2] += 1;
                }
                BoundMergeAction::Update(set) => {
                    enforce(w, read, env, &t, &limits.old_update, Subject::Target, old)?;
                    let new = {
                        let cx = env.cx_rw(read, w);
                        let mut new = old.clone();
                        for (c, e) in set {
                            new[*c] = eval(e, &target_exts[ti], Some(&cx))?.into_owned();
                        }
                        new
                    };
                    let Some(change) = spots.change(w, env, read, &limits.update, key, old, new)? else { continue };
                    let Some(new) = &change.new else {
                        written.push(Change { old: Some(old.clone()), ..change });
                        continue;
                    };
                    let new_ext = match &target.view {
                        None => Cow::Borrowed(new.as_slice()),
                        Some(v) => {
                            let cx = env.cx_rw(read, w);
                            let extended = v.extend(new, Some(&cx))?;
                            v.check(&extended, new, Some(&cx))?;
                            extended
                        }
                    };
                    if !returning.items.is_empty() {
                        let mut ret = Vec::with_capacity(ext + source_width + 1);
                        ret.extend_from_slice(&new_ext);
                        ret.extend_from_slice(&null_src);
                        ret.push(Value::Text("UPDATE".into()));
                        returning.add(&ret, Some(&target_exts[ti]), Some(&new_ext))?;
                    }
                    if !instead {
                        drop(new_ext);
                        written.push(Change { old: Some(old.clone()), ..change });
                    }
                    count += 1;
                    merged[1] += 1;
                }
                BoundMergeAction::Insert { .. } => unreachable!(),
            }
        }
    }

    // 4. Rozliczenie kluczy obcych i wyzwalaczy AFTER dla wszystkich wstawień, zmian i usunięć
    let mut effects = Effects::default();
    spots.settle(w, env, written, &mut effects)?;
    // kolejność jak w PostgreSQL (`fireASTriggers`)
    if has_del {
        effects.end_statement(&t, Event::Delete, &[]);
    }
    if has_upd {
        effects.end_statement(&t, Event::Update, &upd_cols);
    }
    if has_ins {
        effects.end_statement(&t, Event::Insert, &[]);
    }
    if !effects.is_empty() {
        env.settle(w, effects)?;
    }

    Ok(Outcome { merged, ..returning.finish(w, env, &used, count)? })
}
