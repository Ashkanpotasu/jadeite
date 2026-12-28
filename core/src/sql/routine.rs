//! Funkcje użytkownika (0.9.0, 21c): `CREATE FUNCTION`, `DROP FUNCTION`, wybór wariantu i wykonanie. Treść w PL/pgSQL wykonuje
//! [`plpgsql`].
//!
//! Treść funkcji jest planowana osobno i liczona przy każdym wywołaniu ([`Host::call`]), a nie wklejana w zapytanie: tylko
//! tak działa rekurencja. Argumenty są w planie treści parametrami ([`Bound::Param`]) o typach z definicji ([`Vars`]).
//! Jak w PostgreSQL treść jest sprawdzana przy tworzeniu, ale zależności z niej nie wynikają: usunięcie tabeli, z której
//! funkcja czyta, jest dozwolone, a błąd daje dopiero następne wywołanie.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use crate::sync::{Arc, Mutex, OnceLock};

use super::aggregate::{self, Definition};
use super::ast::{ArgMode, AstReturnType, CreateFunction, Expr, FunctionRef, Language, Name, ObjectName, ReturnType, RoutineKind, RoutineOptions, Select, SelectItem, Statement, TypeName, Volatility};
use super::enum_type;
use super::catalog::{self, CatalogCollations};
use super::ddl::CASCADE_HINT;
use super::exec::{self, Env, set_detail};
use super::expr::{self, Binder, Bound, RunSubquery, ScopeTable, TableRow, Session, Ty, Typed, coerce, typed};
use super::foreign::Deferred;
use super::operator::{self, Operator};
use super::parser::{self, Parsed, PlanKey, SharedPlan};
use super::privileges;
use super::plan::{self, Context};
use super::plpgsql;
use super::record::{self, Shape};
use super::roles;
use super::extension;
use super::func::{self, Scalar};
use super::run::{Cx, Query};
use super::settings::Settings;
use super::types::{DataType, Value, can_cast, cast};
use super::{Shared, collation::{Collation, Derivation}, view};
use crate::btree::Source;
use crate::error::{Error, Result, no_match, sql_err, sql_err_at};
use crate::interrupt;
use crate::pager::{PageRead, WriteView};

/// Najwięcej argumentów funkcji (jak w PostgreSQL).
pub const MAX_ARGS: usize = 100;

/// Zapas stosu wymagany przy wejściu do kolejnej funkcji, gdy znamy prawdziwe granice stosu wątku (64 KiB dla stref ochronnych HotSpota + do 192 KiB na jedną ramkę i `Drop`, np. `wide_chain`).
const CALL_RESERVE: usize = if cfg!(debug_assertions) { 1536 * 1024 } else { 256 * 1024 };

/// Zapas stosu dla parsera i wiązania wyrażeń (64 KiB dla stref ochronnych HotSpota na macOS ARM + 32 KiB na zwijanie błędów).
const HARD_RESERVE: usize = if cfg!(debug_assertions) { 1024 * 1024 } else { 96 * 1024 };

/// Stałe limity zapasowe, gdy systemu nie da się zapytać o granice stosu ([`crate::stack::bounds`]).
const MAX_STACK: usize = if cfg!(debug_assertions) { 1024 * 1024 } else { 256 * 1024 };

/// Jak [`MAX_STACK`], dalsza granica dla parsera i planowania treści ([`check_depth`]).
const HARD_STACK: usize = if cfg!(debug_assertions) { 6 * 1024 * 1024 } else { 384 * 1024 };

/// Największa głębokość zagnieżdżonych wyzwalaczy (jak w PostgreSQL: 32).
pub const MAX_TRIGGER_DEPTH: usize = 32;

thread_local! {
    /// Adres, poniżej którego nie wolno zejść ze stosem; 0 = poza treścią funkcji, gdzie wystarczają limity zagnieżdżenia.
    static FLOOR: Cell<usize> = const { Cell::new(0) };
    /// Adres stosu na początku instrukcji albo `Rows::next`.
    static ENTRY: Cell<usize> = const { Cell::new(0) };
    /// Bieżąca głębokość zagnieżdżonych wywołań wyzwalaczy.
    static TRIGGER_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Pilnuje limitu zagnieżdżenia wyzwalaczy ([`MAX_TRIGGER_DEPTH`]).
pub struct TriggerGuard;

impl TriggerGuard {
    pub fn enter() -> Result<TriggerGuard> {
        let next = TRIGGER_DEPTH.get() + 1;
        if next > MAX_TRIGGER_DEPTH {
            return Err(sql_err("54001", "stack depth limit exceeded")
                .with_hint("Trigger calls are nested too deeply; check triggers for infinite recursion."));
        }
        TRIGGER_DEPTH.set(next);
        Ok(TriggerGuard)
    }
}

impl Drop for TriggerGuard {
    fn drop(&mut self) {
        TRIGGER_DEPTH.set(TRIGGER_DEPTH.get().saturating_sub(1));
    }
}

/// Zapamiętuje, gdzie na stosie zaczyna się praca silnika. Wywołanie może stać w głębi innego wyrażenia, a ono też zajmuje stos.
#[inline]
pub fn enter() {
    ENTRY.set(stack_address());
}

/// Początek liczenia stosu. Gdy nikt nie wołał [`enter`] na tej drodze (stary wpis leży niżej albo bardzo daleko), liczymy od tego miejsca.
fn stack_base() -> usize {
    let (entry, here) = (ENTRY.get(), stack_address());
    if entry >= here && entry - here < HARD_STACK { entry } else { here }
}

/// Włącza [`check_depth`] do końca życia tej wartości.
struct Guard(bool);

impl Guard {
    fn new() -> Guard {
        let first = FLOOR.get() == 0;
        if first {
            let here = stack_address();
            let floor = match crate::stack::bounds(here) {
                Some(b) => b.low.saturating_add(HARD_RESERVE).max(1),
                None => stack_base().saturating_sub(HARD_STACK).max(1),
            };
            FLOOR.set(floor);
        }
        Guard(first)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.0 {
            FLOOR.set(0);
        }
    }
}

/// Wołane przez rekurencję parsera i wiązania; kosztuje odczyt zmiennej wątku.
#[inline]
pub fn check_depth() -> Result<()> {
    let floor = FLOOR.get();
    if floor != 0 && stack_address() < floor { Err(too_deep()) } else { Ok(()) }
}

/// Czy właśnie działa treść funkcji, procedury albo wyzwalacza?
pub(super) fn inside() -> bool {
    FLOOR.get() != 0
}

/// Parametr funkcji, także wyjściowy.
pub struct Param {
    pub name: String,
    pub ty: DataType,
    pub mode: ArgMode,
    /// Wartość domyślna (zapytanie `SELECT wartość`) i jej tekst.
    pub default: Option<(Box<Parsed>, String)>,
}

impl Param {
    pub fn new(name: String, ty: DataType, mode: ArgMode, default: Option<String>) -> Result<Param> {
        let parse = |text: String| parser::parse(&format!("SELECT {text}")).map(|p| (Box::new(p), text));
        Ok(Param { name, ty, mode, default: default.map(parse).transpose()? })
    }
}

/// Definicja funkcji bez treści.
pub struct Header {
    pub schema: String,
    pub name: String,
    pub params: Vec<Param>,
    pub returns: ReturnType,
    /// Wynik ma dowolną liczbę wierszy (`SETOF`, `TABLE`).
    pub set: bool,
    /// Tabela albo widok, którego wiersz zwraca funkcja (`RETURNS [SETOF] (schemat, tabela)`).
    pub row_of: Option<(String, String)>,
}

impl Header {
    /// Czy wynik jest w parametrach `OUT` albo kolumnach `TABLE`, a nie w `RETURN wartość`?
    pub fn has_outputs(&self) -> bool {
        self.params.iter().any(|p| p.mode.is_output())
    }
}

/// Funkcja zapisana w katalogu. Schemat, nazwa i typy argumentów razem są niepowtarzalne (jak w PostgreSQL).
pub struct Function {
    pub schema: String,
    /// Parametry wejściowe.
    pub vars: Vars,
    /// Wszystkie parametry, w kolejności z definicji.
    pub params: Vec<Param>,
    pub return_type: ReturnType,
    pub returns: DataType,
    pub set: bool,
    pub row_of: Option<(String, String)>,
    /// Kolumny wyniku (jedna, gdy wynikiem jest wartość). Przy `row_of` uzupełnia je katalog: zależą od tabeli.
    pub outs: Arc<plpgsql::Shape>,
    pub volatility: Volatility,
    /// `STRICT`: gdy któryś argument jest NULL-em, wynik to NULL bez wywołania.
    pub strict: bool,
    /// `SECURITY DEFINER`: działa z prawami właściciela, a nie tego, kto ją woła.
    pub definer: bool,
    pub language: Language,
    pub body: String,
    pub comment: catalog::Comment,
    /// Czy treść funkcji zawiera bezpośrednie zmiany danych albo operacje na sekwencjach.
    pub direct_writes: bool,
    /// Nazwy innych funkcji wołanych w treści (wykrywanie pośrednich zapisów).
    pub calls: Vec<String>,
    /// Nazwy tabel/widoków czytanych w treści (wykrywanie pośrednich zapisów przez widoki).
    pub tables: Vec<String>,
    code: Code,
    /// Numer z `pg_catalog` ([`super::catalog::Table::oid`]).
    pub oid: u32,
}

/// Sparsowana treść; tu też leżą jej zapamiętane plany.
enum Code {
    Sql(Box<Parsed>),
    /// Funkcja SQL z wieloma instrukcjami, DML albo sekwencjami.
    SqlMany(Vec<Parsed>),
    PlPgSql(Box<plpgsql::Code>),
    Aggregate(Box<Definition>),
    Native(&'static extension::Def),
}

/// Co znaczy nazwa, która jest i kolumną, i zmienną funkcji.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    /// Kolumnę (język SQL).
    Column,
    Variable,
    /// Nic: to błąd (PL/pgSQL, jeśli treść nie mówi inaczej).
    Error,
}

/// Nazwy z treści funkcji dostępne w jej wyrażeniach i zapytaniach. W planie są parametrami.
pub trait Names {
    /// `$i` (od 0).
    fn param(&self, i: usize) -> Result<Typed>;
    fn find(&self, table: Option<&Name>, name: &Name) -> Result<Option<Typed>>;
    fn conflict(&self) -> Conflict;
}

/// Argumenty funkcji. W planie treści w języku SQL są parametrami o tym samym numerze.
#[derive(Debug, Clone, PartialEq)]
pub struct Vars {
    /// Nazwa funkcji: argument można też napisać jako `funkcja.argument`.
    pub owner: String,
    /// Nazwa (pusta, gdy jej nie podano) i typ.
    pub list: Vec<(String, DataType)>,
}

impl Vars {
    /// `argument.pole`, gdy argument ma typ złożony.
    fn field(&self, arg: &str, field: &str, names: &dyn Names) -> Result<Option<Typed>> {
        let Some(i) = self.list.iter().position(|(n, ty)| n == arg && matches!(ty.storage_type(), DataType::Composite(_))) else { return Ok(None) };
        let DataType::Composite(id) = self.list[i].1.storage_type() else { return Ok(None) };
        let shape = super::composite::shape(id);
        let Some(index) = shape.fields.iter().position(|f| f.name == field) else {
            super::composite::missing_field(&shape, field);
            return Ok(None);
        };
        Ok(Some(record::field_at(names.param(i)?.0, &shape, index)))
    }
}

impl Names for Vars {
    fn param(&self, i: usize) -> Result<Typed> {
        let (_, ty) = self.list.get(i).ok_or_else(|| sql_err("42P02", format!("there is no parameter ${}", i + 1)))?;
        Ok((Bound::Param(i), Ty::Is(*ty), Derivation::for_ty(Ty::Is(*ty))))
    }

    fn find(&self, table: Option<&Name>, name: &Name) -> Result<Option<Typed>> {
        if let Some(t) = table.filter(|t| t.text != self.owner) {
            return self.field(&t.text, &name.text, self);
        }
        self.list.iter().position(|(n, _)| !n.is_empty() && *n == name.text).map(|i| self.param(i)).transpose()
    }

    fn conflict(&self) -> Conflict {
        Conflict::Column
    }
}

/// Argumenty funkcji SQL jako stałe (dla DML w `Code::SqlMany`).
pub struct LiveVars<'a> {
    pub vars: &'a Vars,
    pub values: &'a [Value],
}

impl Names for LiveVars<'_> {
    fn param(&self, i: usize) -> Result<Typed> {
        let (_, ty) = self.vars.list.get(i).ok_or_else(|| sql_err("42P02", format!("there is no parameter ${}", i + 1)))?;
        let val = self.values.get(i).cloned().unwrap_or(Value::Null);
        Ok((Bound::Const(val), Ty::Is(*ty), Derivation::for_ty(Ty::Is(*ty))))
    }

    fn find(&self, table: Option<&Name>, name: &Name) -> Result<Option<Typed>> {
        if let Some(t) = table.filter(|t| t.text != self.vars.owner) {
            return self.vars.field(&t.text, &name.text, self);
        }
        self.vars.list.iter().position(|(n, _)| !n.is_empty() && *n == name.text).map(|i| self.param(i)).transpose()
    }

    fn conflict(&self) -> Conflict {
        Conflict::Column
    }
}

impl std::fmt::Debug for Function {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.signature())
    }
}

impl Function {
    /// Kolumny wyniku z tabeli albo typu złożonego (`id`).
    pub fn set_row(&mut self, columns: Vec<(String, DataType)>, id: Option<u32>) {
        self.outs = Arc::new(columns);
        self.returns = id.map_or(DataType::Record, DataType::Composite);
    }

    /// Wiersz, który funkcja zwraca jako jedną wartość.
    pub fn row_shape(&self) -> Arc<Shape> {
        match self.returns {
            DataType::Composite(id) => super::composite::shape(id),
            _ => Shape::of(&self.outs),
        }
    }

    /// Parsuje treść.
    pub fn new(head: Header, volatility: Volatility, strict: bool, language: Language, body: String) -> Result<Function> {
        let return_type = head.returns;
        if return_type == ReturnType::Trigger && language == Language::Sql {
            return Err(sql_err("42P13", "SQL functions cannot return type trigger"));
        }
        if return_type == ReturnType::Trigger && !head.params.is_empty() {
            return Err(sql_err("42P13", "trigger functions cannot have declared arguments")
                .with_hint("The arguments of the trigger can be accessed through TG_ARGV."));
        }
        let _guard = Guard::new();
        let (code, mut direct_writes, mut calls, mut tables) = match language {
            Language::Sql => parse_sql_body(&body, &head).map_err(|e| {
                let ctx = match &e {
                    Error::Sql(s) => match s.position {
                        Some(pos) => format!("SQL function \"{}\" near line {}", head.name, line_of_byte(&body, pos)),
                        None => format!("SQL function \"{}\"", head.name),
                    },
                    _ => return e,
                };
                e.add_context(ctx)
            })?,
            Language::Internal => return Err(sql_err("XX000", "an aggregate has no body")),
            Language::Native => {
                let def = extension::function(&body).ok_or_else(|| sql_err("XX000", format!("unknown function of an extension: {body}")))?;
                (Code::Native(def), false, Vec::new(), Vec::new())
            }
            Language::PlPgSql => {
                let c = parser::plpgsql::parse(&body, &head)?;
                let (dw, calls, tables) = (c.has_writes, c.calls.clone(), c.tables.clone());
                (Code::PlPgSql(Box::new(c)), dw, calls, tables)
            }
        };
        let returns = match return_type {
            ReturnType::Value(t) => t,
            _ => DataType::Text,
        };
        let Header { schema, name, params, set, row_of, .. } = head;
        for (p, _) in params.iter().filter_map(|p| p.default.as_ref()) {
            direct_writes |= p.sequences;
            parser::collect_calls(&p.stmt, &mut calls, &mut tables);
        }
        let outputs = params.iter().filter(|p| p.mode.is_output());
        let outs = match return_type {
            ReturnType::Value(t) => vec![(outputs.map(|p| &p.name).find(|n| !n.is_empty()).unwrap_or(&name).clone(), t)],
            ReturnType::Record | ReturnType::Procedure => {
                let name = |(i, p): (usize, &Param)| if p.name.is_empty() { format!("column{}", i + 1) } else { p.name.clone() };
                outputs.enumerate().map(|(i, p)| (name((i, p)), p.ty)).collect()
            }
            ReturnType::Void | ReturnType::Trigger => Vec::new(),
        };
        let inputs = params.iter().filter(|p| p.mode.is_input()).map(|p| (p.name.clone(), p.ty)).collect();
        let vars = Vars { owner: name, list: inputs };
        let outs = Arc::new(outs);
        Ok(Function { schema, vars, params, return_type, returns, set, row_of, outs, volatility, strict, definer: false, language, body, comment: None, oid: 0, direct_writes, calls, tables, code })
    }

    /// Agregat: jego treścią są zapisane wyrażenia ([`Definition`]).
    pub fn new_aggregate(schema: String, name: String, params: Vec<Param>, returns: DataType, def: Definition) -> Function {
        let (mut calls, mut tables) = (Vec::new(), Vec::new());
        def.steps().for_each(|s| parser::collect_calls(s.statement(), &mut calls, &mut tables));
        let vars = Vars { owner: name.clone(), list: params.iter().map(|p| (p.name.clone(), p.ty)).collect() };
        Function {
            schema,
            vars,
            params,
            return_type: ReturnType::Value(returns),
            returns,
            set: false,
            row_of: None,
            outs: Arc::new(vec![(name, returns)]),
            volatility: Volatility::Volatile, // zależy od funkcji, które woła
            strict: false,
            definer: false,
            language: Language::Internal,
            body: String::new(),
            comment: None,
            oid: 0,
            direct_writes: false,
            calls,
            tables,
            code: Code::Aggregate(Box::new(def)),
        }
    }

    pub fn aggregate(&self) -> Option<&Definition> {
        if let Code::Aggregate(d) = &self.code { Some(d) } else { None }
    }

    /// Funkcja rozszerzenia.
    pub fn native(&self) -> Option<&'static extension::Def> {
        if let Code::Native(d) = self.code { Some(d) } else { None }
    }

    /// Ta sama funkcja z kolumnami wyniku podanymi przez zapytanie ([`extension::Def::needs_columns`]).
    pub fn with_columns(&self, def: &'static extension::Def, columns: Vec<(String, DataType)>) -> Function {
        Function {
            schema: self.schema.clone(),
            vars: self.vars.clone(),
            // wartości domyślnych takie funkcje nie mają
            params: self.params.iter().map(|p| Param { name: p.name.clone(), default: None, ..*p }).collect(),
            row_of: None,
            outs: Arc::new(columns),
            body: self.body.clone(),
            comment: None,
            calls: Vec::new(),
            tables: Vec::new(),
            code: Code::Native(def),
            ..*self
        }
    }

    /// Rozszerzenie, do którego funkcja należy.
    pub fn extension(&self) -> Option<&str> {
        self.native().and_then(|_| self.body.split('/').next())
    }

    /// Treść do pokazania (`pg_proc.prosrc`).
    pub fn source(&self) -> &str {
        match &self.code {
            Code::Aggregate(_) => "aggregate_dummy",
            Code::Native(d) => d.symbol,
            _ => &self.body,
        }
    }

    pub fn is_aggregate(&self) -> bool {
        matches!(self.code, Code::Aggregate(_))
    }

    /// Poprawia zapisane w opisie wyrażenia: wartości domyślne parametrów i kroki agregatu. Mówi, czy coś się zmieniło.
    pub fn rewrite(&mut self, mut new: impl FnMut(&str) -> Result<Option<String>>) -> Result<bool> {
        let mut changed = false;
        for p in &mut self.params {
            if let Some((_, text)) = &p.default
                && let Some(text) = new(text)?
            {
                *p = Param::new(p.name.clone(), p.ty, p.mode, Some(text))?;
                changed = true;
            }
        }
        if let Code::Aggregate(d) = &mut self.code {
            for s in d.steps_mut() {
                if let Some(text) = new(&s.text)? {
                    *s = aggregate::Step::new(text)?;
                    changed = true;
                }
            }
        }
        Ok(changed)
    }

    /// Teksty wyrażeń zapisanych w opisie.
    pub fn texts(&self) -> impl Iterator<Item = &String> {
        let steps = self.aggregate().into_iter().flat_map(|d| d.steps().map(|s| &s.text));
        self.params.iter().filter_map(|p| p.default.as_ref().map(|d| &d.1)).chain(steps)
    }

    /// Czy wynik to wiersze (kilka kolumn albo wiele wierszy), a nie jedna wartość?
    pub fn returns_rows(&self) -> bool {
        self.set || self.return_type == ReturnType::Record
    }

    /// Nazwa jedynej kolumny wyniku nadana przez parametr `OUT` albo `TABLE`.
    pub fn out_name(&self) -> Option<&str> {
        self.params.iter().find(|p| p.mode.is_output() && !p.name.is_empty()).map(|p| p.name.as_str())
    }

    /// Typ wyniku do komunikatów.
    fn declared(&self) -> String {
        declared(self.return_type, self.row_of.as_ref().map(|(_, n)| n.as_str()))
    }

    pub fn is_void(&self) -> bool {
        self.return_type == ReturnType::Void
    }

    pub fn is_trigger(&self) -> bool {
        self.return_type == ReturnType::Trigger
    }

    pub fn is_procedure(&self) -> bool {
        self.return_type == ReturnType::Procedure
    }

    pub fn name(&self) -> &str {
        &self.vars.owner
    }

    pub fn types(&self) -> impl Iterator<Item = DataType> + '_ {
        self.vars.list.iter().map(|v| v.1)
    }

    /// `nazwa(typy)`, jak w komunikatach PostgreSQL.
    pub fn signature(&self) -> String {
        signature(self.name(), self.types())
    }

    /// `schemat.nazwa(typy)` (jednoznaczna identyfikacja między schematami).
    pub fn qualified_signature(&self) -> String {
        format!("{}.{}", parser::quote_ident(&self.schema), signature(self.name(), self.types()))
    }

    /// `nazwa(typy)` w schemacie `public`, inaczej `schemat.nazwa(typy)` (do komunikatów użytkownika).
    pub fn display_signature(&self) -> String {
        if self.schema == catalog::DEFAULT_SCHEMA {
            self.signature()
        } else {
            self.qualified_signature()
        }
    }
}

/// Zapytanie będące treścią funkcji w języku SQL.
fn query(parsed: &Parsed) -> &Select {
    match &parsed.stmt {
        Statement::Select(s) => s,
        _ => unreachable!("checked in sql_body"),
    }
}

fn is_modifying(p: &Parsed) -> bool {
    p.sequences
        || matches!(
            &p.stmt,
            Statement::Insert(_) | Statement::Update(_) | Statement::Delete { .. } | Statement::Merge(_) | Statement::With { .. }
        )
        || matches!(&p.stmt, Statement::Select(s) if s.with.iter().any(|c| c.dml.is_some()))
}

fn returns_rows(stmt: &Statement) -> bool {
    let stmt = match stmt {
        Statement::With { body, .. } => body,
        s => s,
    };
    match stmt {
        Statement::Select(_) => true,
        Statement::Insert(i) => !i.returning.is_empty(),
        Statement::Update(u) => !u.returning.is_empty(),
        Statement::Delete { returning, .. } => !returning.is_empty(),
        Statement::Merge(m) => !m.returning.is_empty(),
        _ => false,
    }
}

fn declared(returns: ReturnType, row_of: Option<&str>) -> String {
    match returns {
        ReturnType::Value(t) => enum_type::display_type_name(t),
        ReturnType::Void => "void".into(),
        ReturnType::Trigger => "trigger".into(),
        ReturnType::Procedure => "record".into(),
        ReturnType::Record => row_of.unwrap_or("record").into(),
    }
}

fn parse_sql_body(body: &str, head: &Header) -> Result<(Code, bool, Vec<String>, Vec<String>)> {
    let args = head.params.iter().filter(|p| p.mode.is_input()).count();
    let mut stmts = parser::parse_many(body)?;
    let is_proc = head.returns == ReturnType::Procedure;
    if stmts.is_empty() && head.returns != ReturnType::Void && (!is_proc || head.has_outputs()) {
        let shown = declared(head.returns, head.row_of.as_ref().map(|(_, n)| n.as_str()));
        let mut e = sql_err("42P13", format!("return type mismatch in function declared to return {shown}"));
        set_detail(&mut e, "Function's final statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING.".into());
        return Err(e);
    }
    let mut direct_writes = false;
    let mut calls = Vec::new();
    let mut tables = Vec::new();
    for p in &stmts {
        match &p.stmt {
            Statement::Select(_)
            | Statement::Insert(_)
            | Statement::Update(_)
            | Statement::Delete { .. }
            | Statement::Merge(_)
            | Statement::With { .. } => {}
            Statement::Call { .. } | Statement::Do { .. } if is_proc => {
                direct_writes = true;
            }
            Statement::Listen(_) | Statement::Unlisten(_) | Statement::Notify { .. } => direct_writes = true,
            _ => return Err(sql_err("0A000", "this statement is not supported in a SQL function")),
        }
        check_query(p, args)?;
        if is_modifying(p) {
            direct_writes = true;
        }
        parser::collect_calls(&p.stmt, &mut calls, &mut tables);
    }
    if !is_proc && stmts.len() == 1 && !direct_writes {
        Ok((Code::Sql(Box::new(stmts.pop().expect("len == 1"))), false, calls, tables))
    } else {
        Ok((Code::SqlMany(stmts), direct_writes, calls, tables))
    }
}

/// Czego nie może zawierać zapytanie w treści funkcji, w każdym języku.
pub fn check_query(parsed: &Parsed, args: usize) -> Result<()> {
    if parsed.lock.is_some() {
        return Err(sql_err("0A000", "a function with FOR UPDATE is not supported yet"));
    }
    if parsed.params > args {
        return Err(sql_err("42P02", format!("there is no parameter ${}", parsed.params)));
    }
    Ok(())
}

fn signature(name: &str, types: impl Iterator<Item = DataType>) -> String {
    format!("{name}({})", types.map(enum_type::display_type_name).collect::<Vec<_>>().join(", "))
}

/// Wywołanie w związanym wyrażeniu.
#[derive(Debug, Clone)]
pub struct UserCall {
    pub func: Arc<Function>,
    pub args: Vec<Bound>,
}

impl PartialEq for UserCall {
    fn eq(&self, o: &UserCall) -> bool {
        // opis wczytany drugi raz (transakcja po zmianie schematu) to nadal ta sama funkcja
        let same = Arc::ptr_eq(&self.func, &o.func) || (self.func.vars == o.func.vars && self.func.body == o.func.body);
        same && self.args == o.args
    }
}

// ---------------------------------------------------------------- wybór wariantu

/// Funkcje rozpoznawane wprost w [`Binder::call_with`](super::expr::Binder), bez własnej listy.
const DIRECT: &[&str] = &[
    "merge_action", "now", "transaction_timestamp", "current_timestamp", "localtimestamp", "localtime", "current_date", "age", "current_schema",
    "current_catalog", "current_database", "gen_random_uuid", "uuidv4", "uuidv7", "pg_create_restore_point", "coalesce", "nullif", "lower", "upper", "length",
    "char_length", "character_length", "abs", "round", "nextval", "setval", "currval", "lastval", "mod", "width_bucket", "bit_length", "octet_length",
    "bit_count", "get_bit", "set_bit", "pg_typeof", "statement_timestamp", "enum_first", "enum_last", "enum_range", "grouping",
    "current_user", "current_role", "user", "session_user", "system_user", "pg_has_role",
    "has_table_privilege", "has_column_privilege", "has_any_column_privilege", "has_schema_privilege", "has_sequence_privilege",
    "has_function_privilege", "has_database_privilege", "has_type_privilege", "row_security_active",
];

pub fn is_builtin(name: &str) -> bool {
    expr::is_aggregate(name)
        || super::window::is_window_function(name)
        || super::srf::is_srf(name)
        || super::func::is_function(name)
        || super::jsonfn::is_function(name)
        || super::sqljson::is_function(name)
        || super::arrayfn::is_function(name)
        || super::tsfn::handles(name, &[])
        || super::vecfn::handles(name, &[])
        || super::pg::handles(name)
        || DIRECT.contains(&name)
}

/// Rzutowanie, które PostgreSQL robi sam przy wywołaniu funkcji (`castcontext = 'i'`): węższe niż przy przypisaniu.
pub fn implicit(from: DataType, to: DataType) -> bool {
    let (from, to) = (from.storage_type(), to.storage_type());
    let rank = |t: DataType| match t {
        DataType::SmallInt => Some(0),
        DataType::Integer => Some(1),
        DataType::BigInt => Some(2),
        DataType::Numeric(_) => Some(3),
        DataType::Real => Some(4),
        DataType::Double => Some(5),
        _ => None,
    };
    let moment = |t: DataType| match t {
        DataType::Date => Some(0),
        DataType::Timestamp(_) => Some(1),
        DataType::Timestamptz(_) => Some(2),
        _ => None,
    };
    let vector = |t: DataType| match t {
        DataType::Vector(_) => Some(0),
        DataType::HalfVec(_) => Some(1),
        DataType::SparseVec(_) => Some(2),
        _ => None,
    };
    let up = |f: &dyn Fn(DataType) -> Option<i32>| matches!((f(from), f(to)), (Some(a), Some(b)) if a < b);
    from.general() == to.general()
        || up(&rank)
        || up(&moment)
        || up(&vector)
        || ((from.is_int() || from.is_oid()) && to.is_oid())
        // `citext` staje się tekstem sam, a tekst `citext` dopiero przy przypisaniu
        || (from.is_string() && to.is_string() && if from.folds_case() { !matches!(to, DataType::Char(_)) } else { !to.folds_case() })
        || (from.is_bits() && to.is_bits())
        || matches!((from, to), (DataType::Time(_), DataType::Interval(..) | DataType::TimeTz(_)) | (DataType::Cidr, DataType::Inet) | (DataType::Record, DataType::Composite(_)) | (DataType::Composite(_), DataType::Record))
        || (from.is_mac() && to.is_mac())
        || matches!((from.element(), to.element()), (Some(a), Some(b)) if implicit(a, b))
}

/// Typ, który w swojej rodzinie wygrywa przy remisie (`typispreferred` w PostgreSQL).
fn is_preferred(t: DataType) -> bool {
    matches!(t, DataType::Text | DataType::Double | DataType::Boolean | DataType::Timestamptz(_) | DataType::Interval(..) | DataType::VarBit(_) | DataType::Inet | DataType::Oid)
}

/// Wybrany wariant i miejsca argumentów wywołania.
pub struct Chosen {
    pub func: Arc<Function>,
    /// Numer parametru ([`Function::params`]) dla każdego argumentu. W `VARIADIC` z wypisanymi elementami powtarza się ostatni.
    pub places: Vec<usize>,
    /// Elementy `VARIADIC` trzeba złożyć w tablicę.
    spread: bool,
    /// Typ, którego oczekuje każdy argument.
    pub types: Vec<DataType>,
    /// Brakujące argumenty mają wartości domyślne.
    defaults: bool,
    /// Jest drugi wariant, którego nie da się odróżnić od tego.
    twin: bool,
}

/// Argumenty wywołania: związane, z nazwami ostatnich z nich.
pub struct CallArgs<'a> {
    pub args: Vec<Typed>,
    pub names: Vec<&'a Name>,
    /// Ostatni argument to `VARIADIC tablica`.
    pub variadic: bool,
}

impl CallArgs<'_> {
    /// Jak w komunikatach PostgreSQL: `f(integer, b => text)`.
    pub fn shown(&self) -> String {
        let positional = self.args.len() - self.names.len();
        let one = |(i, a): (usize, &Typed)| match i.checked_sub(positional) {
            Some(n) => format!("{} => {}", self.names[n].text, a.1.name()),
            None => a.1.name().to_string(),
        };
        self.args.iter().enumerate().map(one).collect::<Vec<_>>().join(", ")
    }
}

/// Rozdziela wyrażenia z wywołania na wartości i nazwy ([`Expr::Named`]).
pub fn split_names(args: &[Expr]) -> (Vec<&Expr>, Vec<&Name>) {
    let mut names = Vec::new();
    let values = args
        .iter()
        .map(|a| match a {
            Expr::Named(n, e) => {
                names.push(n);
                &**e
            }
            e => e,
        })
        .collect();
    (values, names)
}

/// Czy funkcję da się wywołać z tymi argumentami, pomijając ich typy?
fn arrange(func: &Arc<Function>, call: &CallArgs) -> Option<Chosen> {
    // procedura dostaje w `CALL` także miejsca na parametry `OUT`
    let accepts: Vec<usize> = (0..func.params.len()).filter(|&i| func.params[i].mode.is_input() || func.is_procedure()).collect();
    let (given, positional) = (call.args.len(), call.args.len() - call.names.len());
    let last = accepts.last().copied().filter(|&i| func.params[i].mode == ArgMode::Variadic);
    let mut spread = false;
    let places: Vec<usize> = match last {
        None if call.variadic => return None,
        Some(last) if !call.variadic && given >= accepts.len() => {
            if !call.names.is_empty() {
                return None;
            }
            spread = true;
            (0..given).map(|i| accepts.get(i).copied().unwrap_or(last)).collect()
        }
        _ => {
            if positional > accepts.len() {
                return None;
            }
            let mut places = accepts[..positional].to_vec();
            for n in &call.names {
                let p = accepts[positional..].iter().copied().find(|&i| func.params[i].name == n.text)?;
                places.push(p);
            }
            if !call.variadic && !call.names.is_empty() && last.is_some_and(|l| places.contains(&l)) {
                return None;
            }
            if call.variadic && places.last() != last.as_ref() {
                return None;
            }
            places
        }
    };
    let missing = |i: &&usize| !places.contains(i);
    if accepts.iter().filter(missing).any(|&i| func.params[i].default.is_none()) {
        return None;
    }
    let types = places
        .iter()
        .map(|&i| {
            let ty = func.params[i].ty;
            if spread && Some(i) == last { ty.element().unwrap_or(ty) } else { ty }
        })
        .collect();
    let defaults = accepts.iter().any(|i| !places.contains(i));
    Some(Chosen { func: func.clone(), places, spread, types, defaults, twin: false })
}

/// Wariant pasujący do argumentów, wybierany jak w PostgreSQL: zgodne typy, potem najwięcej dokładnych trafień, potem typy
/// preferowane; literał bez typu pasuje do wszystkiego, a przy remisie woli tekst.
pub fn choose(name: &str, list: &[Arc<Function>], call: &CallArgs) -> Result<Chosen> {
    choose_matching(false, name, list, call)?.map_or_else(
        |e| match choose_matching(true, name, list, call) {
            Ok(Ok(p)) => Err(is_procedure(&p.func)),
            _ => Err(e),
        },
        Ok,
    )
}

pub fn choose_procedure(name: &str, list: &[Arc<Function>], call: &CallArgs) -> Result<Chosen> {
    choose_matching(true, name, list, call)?.map_or_else(
        |e| match choose_matching(false, name, list, call) {
            Ok(Ok(f)) => Err(sql_err("42809", format!("{} is not a procedure", f.func.signature())).with_hint("To call a function, use SELECT.")),
            _ => Err(e),
        },
        Ok,
    )
}

fn is_procedure(f: &Function) -> Error {
    sql_err("42809", format!("{} is a procedure", f.signature())).with_hint("To call a procedure, use CALL.")
}

/// Wewnętrzny `Err` = żaden wariant nie pasuje; zewnętrzny = pasuje kilka.
fn choose_matching(procedures: bool, name: &str, list: &[Arc<Function>], call: &CallArgs) -> Result<std::result::Result<Chosen, Error>> {
    let args = &call.args;
    let mut left: Vec<Chosen> = Vec::new();
    for f in list.iter().filter(|f| f.is_procedure() == procedures) {
        let Some(c) = arrange(f, call) else { continue };
        if !fits(&c.types, args) {
            continue;
        }
        // dwa warianty o tych samych typach: wygrywa ten bez `VARIADIC`, a potem ten bez wartości domyślnych
        match left.iter().position(|o| o.types == c.types) {
            None => left.push(c),
            Some(i) => match (left[i].spread, left[i].defaults).cmp(&(c.spread, c.defaults)) {
                std::cmp::Ordering::Less => {}
                std::cmp::Ordering::Greater => left[i] = c,
                std::cmp::Ordering::Equal => left[i].twin = true,
            },
        }
    }
    narrow(&mut left, |c| &c.types, args);
    let kind = if procedures { "procedure" } else { "function" };
    let shown = || format!("{kind} {name}({})", call.shown());
    if left.len() > 1 || left.first().is_some_and(|c| c.twin) {
        return Err(sql_err("42725", format!("{} is not unique", shown()))
            .with_hint("Could not choose a best candidate function. You might need to add explicit type casts."));
    }
    Ok(left.pop().ok_or_else(|| no_match(format!("{} does not exist", shown()))))
}

/// Czy argumenty dają się podać jako `types` bez jawnego rzutowania?
pub fn fits(types: &[DataType], args: &[Typed]) -> bool {
    types.iter().zip(args).all(|(to, a)| match a.1 {
        Ty::Unknown => true,
        // nazwa kursora podana jako parametr ma u nas zawsze typ `text`
        Ty::Is(DataType::Text) if *to == DataType::RefCursor && matches!(a.0, Bound::Param(_) | Bound::Const(_)) => true,
        Ty::Is(from) => implicit(from, *to),
    })
}

/// Zostawia warianty najlepiej pasujące do argumentów. Każdy musi już przejść przez [`fits`].
pub fn narrow<T>(left: &mut Vec<T>, types: impl Fn(&T) -> &[DataType], args: &[Typed]) {
    if left.len() < 2 {
        return;
    }
    let identical = left.iter().any(|c| types(c).iter().zip(args).all(|(to, a)| a.1 == Ty::Is(*to)));
    let mut keep_best = |score: &dyn Fn(DataType, Ty) -> bool| {
        let points = |c: &T| types(c).iter().zip(args).filter(|(to, a)| score(**to, a.1)).count();
        let best = left.iter().map(points).max().unwrap_or(0);
        left.retain(|c| points(c) == best);
    };
    // jak w PostgreSQL: wariant z dokładnie tą domeną wygrywa, poza tym domena liczy się jak jej typ bazowy
    if identical {
        keep_best(&|to, from| from == Ty::Is(to));
    }
    let exact = |to: DataType, from: Ty| matches!(from, Ty::Is(t) if t.unwrap_domain().general() == to.general());
    keep_best(&exact);
    keep_best(&|to, from| from != Ty::Unknown && (exact(to, from) || is_preferred(to)));
    keep_best(&|to, from| from == Ty::Unknown && to.is_string());
    // literał, który może być tylko adresem, to `inet`, a nie `cidr`
    keep_best(&|to, from| from == Ty::Unknown && to == DataType::Inet);
    // nieznane typy zgadujemy na podstawie znanych, gdy te są jednakowe
    let mut known = args.iter().filter_map(|a| if let Ty::Is(t) = a.1 { Some(t.unwrap_domain().general()) } else { None });
    if let Some(first) = known.next()
        && known.all(|t| t == first)
    {
        keep_best(&|to, from| from == Ty::Unknown && to.general() == first);
        keep_best(&|to, from| from == Ty::Unknown && implicit(first, to));
    }
}

impl Function {
    /// Czy da się ją zawołać z tyloma argumentami (bez patrzenia na typy)?
    pub fn accepts(&self, args: usize) -> bool {
        let inputs = || self.params.iter().filter(|p| p.mode.is_input());
        let variadic = inputs().any(|p| p.mode == ArgMode::Variadic);
        let needed = inputs().filter(|p| p.default.is_none() && p.mode != ArgMode::Variadic).count();
        // procedura może dostać też miejsca na parametry OUT
        args >= needed && (variadic || args <= if self.is_procedure() { self.params.len() } else { inputs().count() })
    }
}

/// Argument zamieniony na typ parametru.
pub fn to_parameter(b: &Binder, a: Typed, to: DataType) -> Result<Bound> {
    let storage = to.storage_type();
    let mut a = coerce(a, storage)?;
    if let DataType::Composite(id) = storage {
        a = super::composite::bind_cast(a, id, false)?;
    }
    let (e, ty, _) = a;
    if to.has_domain() {
        return b.wrap_domain(e, to, false);
    }
    Ok(if ty == Ty::Is(to) { e } else { Bound::Cast { expr: Box::new(e), to, explicit: false } })
}

impl Chosen {
    /// Argumenty w kolejności parametrów wejściowych, zamienione na typy z definicji i uzupełnione wartościami domyślnymi.
    pub fn bind(self, b: &Binder, args: Vec<Typed>) -> Result<(Arc<Function>, Vec<Bound>)> {
        let convert = |a, to| to_parameter(b, a, to);
        let mut given: Vec<Vec<Bound>> = self.func.params.iter().map(|_| Vec::new()).collect();
        for ((a, &place), &to) in args.into_iter().zip(&self.places).zip(&self.types) {
            given[place].push(convert(a, to)?);
        }
        let mut out = Vec::with_capacity(self.func.vars.list.len());
        for (p, mut list) in self.func.params.iter().zip(given).filter(|(p, _)| p.mode.is_input()) {
            out.push(match &p.default {
                _ if self.spread && p.mode == ArgMode::Variadic => {
                    super::arrayfn::build(list, p.ty.element().unwrap_or(p.ty), false).0
                }
                Some((value, _)) if list.is_empty() => {
                    let _guard = privileges::stored();
                    convert(super::expr::in_schema(b.session, &self.func.schema, || default_value(b, value))?, p.ty)?
                }
                _ => list.pop().ok_or_else(|| sql_err("XX000", "missing function argument"))?,
            });
        }
        Ok((self.func, out))
    }
}

/// Wyrażenie z `DEFAULT` parametru: widzi tylko bazę, nie tabele z wywołania.
#[inline(never)]
fn default_value(b: &Binder, value: &Parsed) -> Result<Typed> {
    if let (false, Some(s)) = (value.reusable, b.session) {
        s.not_reusable(); // np. `now()`, w planie jest stałą
    }
    let _literals = super::zone::literals(super::zone::Literals::Utc);
    let [SelectItem::Expr { expr, .. }] = query(value).items.as_slice() else { return Err(sql_err("XX000", "malformed parameter default")) };
    let bind = || Binder::plain(&[], b.now, b.session).bind(expr);
    // miejsca w tym tekście nie są miejscami w zapytaniu widoku
    match b.session.and_then(|s| s.recorder()) {
        Some(r) => r.check(bind),
        None => bind(),
    }
}

/// Wiąże `CALL`: procedura i wartości jej parametrów wejściowych. Argumentów `OUT` nikt nie liczy.
pub fn bind_procedure(b: &Binder, name: &ObjectName, args: &[Expr], variadic: bool) -> Result<(Arc<Function>, Vec<Bound>)> {
    let shown = match &name.schema {
        Some(s) => format!("{}.{}", s.text, name.name.text),
        None => name.name.text.clone(),
    };
    let list = b.session.map_or_else(|| Ok(Arc::default()), |s| s.functions(name.schema_str(), &name.name.text))?;
    let call = b.call_args(args, variadic)?;
    let chosen = choose_procedure(&shown, &list, &call)?;
    b.session.map_or(Ok(()), |s| privileges::check_execute(s, &chosen.func))?;
    chosen.bind(b, call.args)
}

/// Wywołanie `func`, która zwraca jedną wartość.
pub fn value(func: Arc<Function>, args: Vec<Bound>) -> Typed {
    if let Some(def) = func.native().filter(|d| d.is_pure()) {
        // nie potrzebuje bazy ani osobnego kontekstu, więc działa jak funkcja wbudowana
        let f = Scalar::Native { def, volatile: func.volatility == Volatility::Volatile };
        let call = func::Call { f, args, collation: Collation::default(), stable: func.volatility != Volatility::Immutable };
        return typed(Bound::Call(Box::new(call)), Ty::Is(func.returns));
    }
    if func.return_type == ReturnType::Record {
        let shape = func.row_shape();
        return (Bound::User(Box::new(UserCall { func, args })), Ty::Is(shape.data_type()), Derivation::Fields(shape));
    }
    let returns = Ty::Is(func.returns);
    typed(Bound::User(Box::new(UserCall { func, args })), returns)
}

/// Liczy argumenty i wywołuje funkcję.
#[inline(never)]
pub fn eval_call(c: &UserCall, row: &[Value], cx: super::expr::Subqueries) -> Result<Value> {
    let runner: &dyn RunSubquery = cx.ok_or_else(|| sql_err("0A000", format!("cannot use function {} here", c.func.signature())))?;
    let args = c.args.iter().map(|e| Ok(expr::eval(e, row, cx)?.into_owned())).collect::<Result<Vec<_>>>()?;
    if c.func.strict && args.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    if c.func.return_type == ReturnType::Record {
        let row = runner.call_rows(&c.func, args)?.into_iter().next();
        return row.map_or(Ok(Value::Null), |row| record::from_row(&c.func.row_shape(), row));
    }
    runner.call(&c.func, args)
}

/// To samo dla funkcji, która zwraca wiersze ([`Function::returns_rows`]). Zbieramy je od razu wszystkie.
#[inline(never)]
pub fn eval_rows(c: &UserCall, row: &[Value], cx: super::expr::Subqueries) -> Result<Vec<Vec<Value>>> {
    let runner: &dyn RunSubquery = cx.ok_or_else(|| sql_err("0A000", format!("cannot use function {} here", c.func.signature())))?;
    let args = c.args.iter().map(|e| Ok(expr::eval(e, row, cx)?.into_owned())).collect::<Result<Vec<_>>>()?;
    if c.func.strict && args.iter().any(Value::is_null) {
        return Ok(if c.func.set { Vec::new() } else { vec![vec![Value::Null; c.func.outs.len()]] });
    }
    let mut rows = runner.call_rows(&c.func, args)?;
    if !c.func.set && rows.is_empty() {
        rows.push(vec![Value::Null; c.func.outs.len()]);
    }
    Ok(rows)
}

// ---------------------------------------------------------------- wykonanie

thread_local! {
    static SCHEMA_EPOCH: Cell<u64> = const { Cell::new(0) };
}

/// Ile razy instrukcja z wnętrza funkcji zmieniła schemat w tym wątku. Funkcja, która woła inną, poznaje po tym, że jej plany
/// są nieważne, i nie musi przed każdym wyrażeniem czytać nagłówka bazy.
pub fn schema_epoch() -> u64 {
    SCHEMA_EPOCH.get()
}

pub fn schema_changed() {
    SCHEMA_EPOCH.set(SCHEMA_EPOCH.get() + 1);
}

/// Komunikat `RAISE NOTICE` / `INFO` / `WARNING` (w JDBC zwracany jako `SQLWarning`).
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub code: &'static str,
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
}

const MAX_NOTICES: usize = 4096;

thread_local! {
    /// Czy bieżący wątek zbiera komunikaty `RAISE NOTICE` / `INFO` / `WARNING` (`collect_notices`).
    static NOTICES_ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Liczba zebranych komunikatów; pozwala uniknąć pożyczania `RefCell`, gdy nic nie zgłoszono.
    static NOTICES_LEN: Cell<usize> = const { Cell::new(0) };
    /// Bufor komunikatów dla bieżącego wywołania (`collect_notices`); poza nim komunikaty przepadają.
    static NOTICES: RefCell<Vec<Notice>> = const { RefCell::new(Vec::new()) };
}

/// Liczba komunikatów zebranych do tej pory – dla [`forget_notices`].
pub(crate) fn notice_count() -> usize {
    NOTICES_LEN.get()
}

/// Instrukcja zacznie się od nowa, więc jej komunikaty (te po pierwszych `keep`) wyszłyby dwa razy.
pub(crate) fn forget_notices(keep: usize) {
    if NOTICES_LEN.get() > keep {
        NOTICES.with(|c| c.borrow_mut().truncate(keep));
        NOTICES_LEN.set(keep);
    }
}

/// Wykonuje `f`, zbierając wszystkie komunikaty `RAISE NOTICE` / `INFO` / `WARNING` zgłoszone w tym wątku.
#[doc(hidden)]
pub fn collect_notices<T>(f: impl FnOnce() -> T) -> (T, Vec<Notice>) {
    if NOTICES_ACTIVE.get() {
        return collect_notices_nested(f);
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            NOTICES_ACTIVE.set(false);
            if NOTICES_LEN.get() != 0 {
                NOTICES_LEN.set(0);
                NOTICES.with(|c| c.borrow_mut().clear());
            }
        }
    }
    NOTICES_ACTIVE.set(true);
    let guard = Reset;
    let out = f();
    if NOTICES_LEN.get() == 0 {
        NOTICES_ACTIVE.set(false);
        std::mem::forget(guard);
        return (out, Vec::new());
    }
    NOTICES_LEN.set(0);
    let collected = NOTICES.with(|c| std::mem::take(&mut *c.borrow_mut()));
    NOTICES_ACTIVE.set(false);
    std::mem::forget(guard);
    (out, collected)
}

#[cold]
#[inline(never)]
fn collect_notices_nested<T>(f: impl FnOnce() -> T) -> (T, Vec<Notice>) {
    struct Restore(Option<Vec<Notice>>, usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(prev) = self.0.take() {
                NOTICES.with(|c| *c.borrow_mut() = prev);
                NOTICES_LEN.set(self.1);
            }
        }
    }
    let prev_len = NOTICES_LEN.replace(0);
    let prev = NOTICES.with(|c| std::mem::take(&mut *c.borrow_mut()));
    let mut restore = Restore(Some(prev), prev_len);
    let out = f();
    let collected = if NOTICES_LEN.get() == 0 {
        Vec::new()
    } else {
        NOTICES.with(|c| std::mem::take(&mut *c.borrow_mut()))
    };
    if let Some(prev) = restore.0.take() {
        NOTICES.with(|c| *c.borrow_mut() = prev);
        NOTICES_LEN.set(restore.1);
    }
    (out, collected)
}

/// Ostrzeżenie, że część instrukcji nic nie robi.
pub(crate) fn warn(message: String) {
    emit_notice(Notice { code: "01000", message, detail: None, hint: None });
}

pub(crate) fn emit_notice(n: Notice) {
    if !NOTICES_ACTIVE.get() {
        return;
    }
    let len = NOTICES_LEN.get();
    if len < MAX_NOTICES {
        NOTICES.with(|c| c.borrow_mut().push(n));
        NOTICES_LEN.set(len + 1);
    }
}

/// Numer linii (od 1) dla pozycji w bajtach w tekście `text`.
pub(crate) fn line_of_byte(text: &str, byte_pos: usize) -> u32 {
    let clamped = byte_pos.min(text.len());
    text.as_bytes()[..clamped].iter().filter(|&&b| b == b'\n').count() as u32 + 1
}

/// Definicja bloku `DO`: bez parametrów.
pub fn inline_block() -> Header {
    Header { schema: catalog::DEFAULT_SCHEMA.into(), name: "inline_code_block".into(), params: Vec::new(), returns: ReturnType::Procedure, set: false, row_of: None }
}

/// Co jest właśnie w trakcie pracy, od najnowszego: instrukcja woła funkcję, ta wykonuje kolejną instrukcję, ta uruchamia wyzwalacz...
/// Lista powstaje bez kosztu, a czyta ją dopiero DDL ([`Env::check_unused`]).
pub struct InUse<'a> {
    what: Reading<'a>,
    outer: Option<&'a InUse<'a>>,
}

enum Reading<'a> {
    Statement(&'a Statement),
    Table(&'a str, &'a str),
    Tables(Arc<[(String, String)]>),
    Unqualified(Arc<[String]>),
}

impl<'a> InUse<'a> {
    pub fn statement(s: &'a Statement, outer: Option<&'a InUse<'a>>) -> InUse<'a> {
        InUse { what: Reading::Statement(s), outer }
    }

    pub fn table(schema: &'a str, name: &'a str, outer: Option<&'a InUse<'a>>) -> InUse<'a> {
        InUse { what: Reading::Table(schema, name), outer }
    }

    pub fn tables(names: Arc<[(String, String)]>, outer: Option<&'a InUse<'a>>) -> InUse<'a> {
        InUse { what: Reading::Tables(names), outer }
    }

    /// Czy któraś z tych instrukcji używa tabeli `(schema, table)`: wprost, przez widok albo przez kaskadę klucza obcego?
    pub fn contains(&self, w: &mut WriteView, schema: &str, table: &str) -> Result<bool> {
        // tabele, od których kaskada dochodzi do `(schema, table)`
        let mut parents = vec![(schema.to_string(), table.to_string())];
        let mut i = 0;
        while i < parents.len() {
            let (ps, pt) = (parents[i].0.clone(), parents[i].1.clone());
            if let Some(t) = catalog::load(&mut *w, &ps, &pt)? {
                for f in &t.foreign {
                    let key = (f.schema.clone(), f.table.clone());
                    if !parents.contains(&key) {
                        parents.push(key);
                    }
                }
            }
            i += 1;
        }
        let target = (schema.to_string(), table.to_string());
        let mut next = Some(self);
        while let Some(u) = next {
            let (mut refs, mut cascades) = (Vec::<(Option<String>, String)>::new(), false);
            match &u.what {
                Reading::Table(s, t) => refs.push((Some((*s).to_string()), (*t).to_string())),
                Reading::Tables(list) => refs.extend(list.iter().map(|(s, t)| (Some(s.clone()), t.clone()))),
                Reading::Unqualified(list) => refs.extend(list.iter().map(|t| (None, t.clone()))),
                Reading::Statement(s) => {
                    let mut names = Vec::new();
                    parser::collect_calls(s, &mut Vec::new(), &mut names);
                    refs.extend(names.into_iter().map(|n| (None, n)));
                    cascades = match s {
                        Statement::Update(_) | Statement::Delete { .. } | Statement::Merge(_) | Statement::With { .. } => true,
                        Statement::Insert(ins) => ins.on_conflict.is_some(),
                        _ => false,
                    };
                }
            }
            let mut i = 0;
            while i < refs.len() {
                let (cur_schema, cur_name) = (refs[i].0.clone(), refs[i].1.clone());
                let matches_target = cur_schema.as_deref().is_none_or(|s| s == target.0) && cur_name == target.1;
                let matches_parent = cascades && parents.iter().any(|(ps, pt)| cur_schema.as_deref().is_none_or(|s| s == ps) && cur_name == *pt);
                if matches_target || matches_parent {
                    return Ok(true);
                }
                if let Some(s) = cur_schema {
                    if let Some(v) = catalog::load_view(&mut *w, &s, &cur_name)? {
                        for d in v.deps {
                            let dep = (Some(d.schema), d.relation);
                            if !refs.contains(&dep) {
                                refs.push(dep);
                            }
                        }
                    }
                } else {
                    for v in catalog::load_all_views(&mut *w)?.into_iter().filter(|v| v.name == cur_name) {
                        for d in v.deps {
                            let dep = (Some(d.schema), d.relation);
                            if !refs.contains(&dep) {
                                refs.push(dep);
                            }
                        }
                    }
                }
                i += 1;
            }
            next = u.outer;
        }
        Ok(false)
    }
}

/// Ustawienia i rola funkcji `SECURITY DEFINER`.
struct Definer {
    settings: Settings,
    _role: roles::Entered,
    _texts: Option<super::tsobject::InPath>,
}

/// To, czego treść funkcji potrzebuje od instrukcji, w której ją wywołano.
pub struct Host<'a> {
    pub shared: &'a Shared,
    /// Transakcja zmieniła schemat (jak w [`Env`]).
    pub private: bool,
    /// `now()`: chwila rozpoczęcia transakcji.
    pub now: OnceLock<i64>,
    /// Początek liczenia stosu ([`stack_base`]), ten sam dla wywołań jednego w drugim.
    pub base: Option<usize>,
    /// Sprawdzenia odkładane do końca transakcji (dziedziczone przez zapisy wewnątrz funkcji/wyzwalacza).
    pub deferred: Option<&'a Mutex<Deferred>>,
    /// W funkcji `STABLE`/`IMMUTABLE` (lub wołanej z niej) zapisy i `nextval` są zabronione (`0A000`).
    pub read_only_fn: bool,
    /// Czy dozwolone jest `COMMIT`/`ROLLBACK` (tylko w najwyższym `CALL`/`DO` z autocommit).
    pub tx_control: bool,
    /// Jak w [`Env`].
    pub in_use: Option<&'a InUse<'a>>,
    /// Tabele czytane przez bieżące zapytanie PL/pgSQL.
    pub reading: Option<Arc<[String]>>,
}

impl<'a> Host<'a> {
    pub fn new(shared: &'a Shared, private: bool, now: Option<i64>, deferred: Option<&'a Mutex<Deferred>>) -> Host<'a> {
        Host {
            shared,
            private,
            now: now.map_or_else(OnceLock::new, OnceLock::from),
            base: None,
            deferred,
            read_only_fn: false,
            tx_control: false,
            in_use: None,
            reading: None,
        }
    }

    /// To samo dla treści funkcji: ta sama chwila `now()` i początek stosu.
    pub fn nested(&self, now: i64, base: usize, read_only_fn: bool) -> Host<'a> {
        Host {
            shared: self.shared,
            private: self.private,
            now: OnceLock::from(now),
            base: Some(base),
            deferred: self.deferred,
            read_only_fn: self.read_only_fn || read_only_fn,
            tx_control: false,
            in_use: self.in_use,
            reading: None,
        }
    }

    /// Ogniwo listy [`InUse`] dla zapytania, które właśnie woła funkcję.
    fn link(&self) -> Option<InUse<'_>> {
        self.reading.as_ref().map(|t| InUse { what: Reading::Unqualified(t.clone()), outer: self.in_use })
    }

    /// Funkcja `SECURITY DEFINER` działa jako jej właściciel, dopóki żyje wynik. Zwykła niczego nie zmienia.
    fn definer(&self, source: &mut dyn PageRead, settings: &Settings, f: &Function) -> Result<Option<Box<Definer>>> {
        if !f.definer {
            return Ok(None);
        }
        let objects = &self.shared.objects;
        let owner = objects.owner(&mut *source, self.private, || privileges::Object::function(f))?;
        let roles = objects.roles(&mut *source, self.private)?;
        let settings = settings.for_definer(owner, roles.name_of(owner)?);
        let _texts = super::tsobject::in_path(settings.search_path());
        Ok(Some(Box::new(Definer { settings, _texts, _role: roles::enter(roles::Identity { current: owner, ..roles::acting() }) })))
    }

    /// Wykonuje procedurę (`CALL`).
    #[inline(never)]
    /// Wynik to wartości parametrów `OUT`.
    pub fn call_procedure(&self, source: &mut dyn PageRead, settings: &Settings, f: &Function, args: Vec<Value>) -> Result<Vec<Value>> {
        interrupt::check()?;
        let base = self.base.unwrap_or_else(stack_base);
        check_stack(base)?;
        let _guard = Guard::new();
        let definer = self.definer(source, settings, f)?;
        let settings = definer.as_ref().map_or(settings, |d| &d.settings);
        let _acting = privileges::guard(privileges::Guard::Acting);
        let now = *self.now.get_or_init(super::now);
        let _clock = super::datetime::words::at(now);
        let link = self.link();
        // po COMMIT-cie transakcja należałaby do wołającego, więc PostgreSQL też tego zabrania
        let host = Host { tx_control: self.tx_control && definer.is_none(), in_use: link.as_ref().or(self.in_use), ..self.nested(now, base, false) };
        match &f.code {
            Code::PlPgSql(code) => plpgsql::call_procedure(&host, source, settings, &f.signature(), code, args, now, base),
            Code::SqlMany(stmts) => {
                let rows = host.run_many(source, settings, f, stmts, args, now, base, false);
                rows.map(|r| r.into_iter().next().unwrap_or_else(|| vec![Value::Null; f.outs.len()]))
            }
            Code::Sql(_) | Code::Aggregate(_) | Code::Native(_) => unreachable!("procedures are kept as a list of statements"),
        }
        .map_err(without_position)
    }

    /// Wykonuje blok `DO`.
    #[inline(never)]
    pub fn call_do(&self, source: &mut dyn PageRead, settings: &Settings, code: &plpgsql::Code) -> Result<()> {
        interrupt::check()?;
        let base = self.base.unwrap_or_else(stack_base);
        check_stack(base)?;
        let _guard = Guard::new();
        let _acting = privileges::guard(privileges::Guard::Acting);
        let now = *self.now.get_or_init(super::now);
        let _clock = super::datetime::words::at(now);
        let link = self.link();
        let host = Host { tx_control: self.tx_control, in_use: link.as_ref().or(self.in_use), ..self.nested(now, base, false) };
        plpgsql::call_procedure(&host, source, settings, "inline_code_block", code, Vec::new(), now, base).map(drop).map_err(without_position)
    }

    /// Wykonuje treść funkcji; wynik to pierwsza kolumna pierwszego wiersza albo NULL.
    #[inline(never)]
    pub fn call(&self, source: &mut dyn PageRead, settings: &Settings, f: &Function, args: Vec<Value>) -> Result<Value> {
        interrupt::check()?;
        let base = self.base.unwrap_or_else(stack_base);
        check_stack(base)?;
        let _guard = Guard::new();
        let definer = self.definer(source, settings, f)?;
        let settings = definer.as_ref().map_or(settings, |d| &d.settings);
        let _acting = privileges::guard(privileges::Guard::Acting);
        let now = *self.now.get_or_init(super::now);
        let _clock = super::datetime::words::at(now);
        let ro = self.read_only_fn || f.volatility != Volatility::Volatile;
        let link = self.link();
        let host = Host { in_use: link.as_ref().or(self.in_use), ..self.nested(now, base, ro) };
        match &f.code {
            Code::Sql(parsed) => host.run(source, settings, f, parsed, args, now, base, ro),
            Code::SqlMany(stmts) => {
                let rows = host.run_many(source, settings, f, stmts, args, now, base, ro);
                rows.map(|r| r.into_iter().next().and_then(|row| row.into_iter().next()).unwrap_or(Value::Null))
            }
            Code::PlPgSql(code) => plpgsql::call(&host, source, settings, f, code, args, now, base),
            Code::Native(def) => {
                let rows = host.run_native(source, settings, f, def, &args, now, base)?;
                Ok(rows.into_iter().next().and_then(|row| row.into_iter().next()).unwrap_or(Value::Null))
            }
            Code::Aggregate(_) => Err(not_a_call(f)),
        }
        .map_err(without_position)
    }

    /// Jak [`Host::call`] dla funkcji, która zwraca wiersze. Bez `SETOF` wiersz jest najwyżej jeden (brak = NULL).
    #[inline(never)]
    pub fn call_rows(&self, source: &mut dyn PageRead, settings: &Settings, f: &Function, args: Vec<Value>) -> Result<Vec<Vec<Value>>> {
        interrupt::check()?;
        let base = self.base.unwrap_or_else(stack_base);
        check_stack(base)?;
        let _guard = Guard::new();
        let definer = self.definer(source, settings, f)?;
        let settings = definer.as_ref().map_or(settings, |d| &d.settings);
        let _acting = privileges::guard(privileges::Guard::Acting);
        let now = *self.now.get_or_init(super::now);
        let _clock = super::datetime::words::at(now);
        let ro = self.read_only_fn || f.volatility != Volatility::Volatile;
        let link = self.link();
        let host = Host { in_use: link.as_ref().or(self.in_use), ..self.nested(now, base, ro) };
        match &f.code {
            Code::Sql(parsed) => host.run_rows(source, settings, f, parsed, args, now, base, ro),
            Code::SqlMany(stmts) => host.run_many(source, settings, f, stmts, args, now, base, ro),
            Code::PlPgSql(code) => plpgsql::call_rows(&host, source, settings, f, code, args, now, base),
            Code::Native(def) => host.run_native(source, settings, f, def, &args, now, base),
            Code::Aggregate(_) => Err(not_a_call(f)),
        }
        .map_err(without_position)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn run_native(&self, source: &mut dyn PageRead, settings: &Settings, f: &Function, def: &extension::Def, args: &[Value], now: i64, base: usize) -> Result<Vec<Vec<Value>>> {
        let mut query = |sql: &str| self.read_text(source, settings, sql, true, now, base);
        def.call(&mut extension::Call { function: f, query: &mut query }, args)
    }

    /// Zapytanie podane jako tekst (`query_to_xml`): tylko SELECT i tylko odczyt. `run` = `false` daje same kolumny.
    #[inline(never)]
    pub fn query(&self, source: &mut dyn PageRead, settings: &Settings, sql: &str, run: bool) -> Result<(plpgsql::Shape, Vec<Vec<Value>>)> {
        interrupt::check()?;
        let base = self.base.unwrap_or_else(stack_base);
        check_stack(base)?;
        let _guard = Guard::new();
        let _acting = privileges::guard(privileges::Guard::Acting);
        let now = *self.now.get_or_init(super::now);
        let _clock = super::datetime::words::at(now);
        self.read_text(source, settings, sql, run, now, base).map_err(without_position)
    }

    fn read_text(&self, source: &mut dyn PageRead, settings: &Settings, sql: &str, run: bool, now: i64, base: usize) -> Result<(plpgsql::Shape, Vec<Vec<Value>>)> {
        let parsed = parser::parse(sql)?;
        let Statement::Select(s) = &parsed.stmt else {
            return Err(sql_err("0A000", "only a SELECT statement is allowed in a non-volatile function"));
        };
        if is_modifying(&parsed) || parsed.lock.is_some() {
            return Err(sql_err("0A000", "data-modifying statements, sequence functions and row locks are not allowed in a non-volatile function"));
        }
        let link = self.link();
        let outer = link.as_ref().or(self.in_use);
        let clock = OnceCell::from(now);
        let env = Env { shared: self.shared, params: &[], now: &clock, private: self.private, settings, ctes: None, changes: None, deferred: self.deferred, vars: None, tx_control: false, read_only_fn: true, in_use: outer };
        let session = Session::new(&mut *source, &self.shared.objects, self.private, false).with_search_path(settings.search_path());
        let (plan, columns) = plan::select(env.context(&session), s, &[])?;
        drop(session);
        let shape = columns.into_iter().map(|c| (c.name, c.data_type)).collect();
        let mut rows = Vec::new();
        if run {
            let in_use = InUse::statement(&parsed.stmt, outer);
            let host = Host { in_use: Some(&in_use), ..self.nested(now, base, true) };
            let cx = Cx::with_params(Source::Borrowed(source), Vec::new().into()).with_settings(settings).with_host(host);
            let mut query = Query::new(Arc::new(plan));
            while let Some(row) = query.next(&cx)? {
                rows.push(row);
            }
        }
        Ok((shape, rows))
    }

    /// Wykonuje funkcję wyzwalacza; `Ok(None)` = `RETURN NULL` (pomiń wiersz).
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub fn call_trigger(
        &self,
        source: &mut dyn PageRead,
        settings: &Settings,
        f: &Function,
        table_shape: &Arc<plpgsql::Shape>,
        meta: plpgsql::TriggerMeta<'_>,
        old: Option<&[Value]>,
        new: Option<&[Value]>,
    ) -> Result<Option<Vec<Value>>> {
        let _depth = TriggerGuard::enter()?;
        interrupt::check()?;
        let base = self.base.unwrap_or_else(stack_base);
        check_stack(base)?;
        let _guard = Guard::new();
        let definer = self.definer(source, settings, f)?;
        let settings = definer.as_ref().map_or(settings, |d| &d.settings);
        let _acting = privileges::guard(privileges::Guard::Acting);
        let now = *self.now.get_or_init(super::now);
        let _clock = super::datetime::words::at(now);
        let ro = self.read_only_fn || f.volatility != Volatility::Volatile;
        let Code::PlPgSql(code) = &f.code else {
            return Err(sql_err("42P17", format!("function {} must return type trigger", f.signature())));
        };
        plpgsql::call_trigger(&self.nested(now, base, ro), source, settings, f, code, table_shape, meta, old, new, now, base)
            .map_err(without_position)
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        source: &mut dyn PageRead,
        settings: &Settings,
        f: &Function,
        parsed: &Parsed,
        args: Vec<Value>,
        now: i64,
        base: usize,
        ro: bool,
    ) -> Result<Value> {
        let plan = self.plan(source, settings, f, parsed, now).map_err(|e| e.add_context(format!("SQL function \"{}\"", f.name())))?;
        let in_use = InUse::statement(&parsed.stmt, self.in_use);
        let host = Host { in_use: Some(&in_use), ..self.nested(now, base, ro) };
        let cx = Cx::with_params(Source::Borrowed(source), args.into()).with_settings(settings).with_host(host);
        let first = Query::new(plan).next(&cx).map_err(|e| e.add_context(format!("SQL function \"{}\"", f.name())))?;
        if f.is_void() {
            return Ok(Value::Null);
        }
        let value = first.and_then(|row| row.into_iter().next()).unwrap_or(Value::Null);
        let value = cast(value, f.returns, false).map_err(|e| e.add_context(format!("SQL function \"{}\"", f.name())))?;
        if f.returns.has_domain() {
            super::domain::check_value_for_type(None, &value, f.returns, None)
                .map_err(|e| e.add_context(format!("SQL function \"{}\"", f.name())))?;
        }
        Ok(value)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_rows(
        &self,
        source: &mut dyn PageRead,
        settings: &Settings,
        f: &Function,
        parsed: &Parsed,
        args: Vec<Value>,
        now: i64,
        base: usize,
        ro: bool,
    ) -> Result<Vec<Vec<Value>>> {
        let plan = self.plan(source, settings, f, parsed, now).map_err(|e| e.add_context(format!("SQL function \"{}\"", f.name())))?;
        let in_use = InUse::statement(&parsed.stmt, self.in_use);
        let host = Host { in_use: Some(&in_use), ..self.nested(now, base, ro) };
        let cx = Cx::with_params(Source::Borrowed(source), args.into()).with_settings(settings).with_host(host);
        collect(f, &mut Query::new(plan), &cx).map_err(|e| e.add_context(format!("SQL function \"{}\"", f.name())))
    }

    /// Wykonuje instrukcje po kolei; wynikiem są wiersze ostatniej (bez `SETOF` najwyżej jeden).
    #[allow(clippy::too_many_arguments)]
    fn run_many(
        &self,
        source: &mut dyn PageRead,
        settings: &Settings,
        f: &Function,
        stmts: &[Parsed],
        args: Vec<Value>,
        now: i64,
        base: usize,
        ro: bool,
    ) -> Result<Vec<Vec<Value>>> {
        let live = LiveVars { vars: &f.vars, values: &args };
        let clock = OnceCell::from(now);
        let mut last = Vec::new();
        let wanted = !f.outs.is_empty();
        for (i, parsed) in stmts.iter().enumerate() {
            let ctx = || format!("SQL function \"{}\" statement {}", f.name(), i + 1);
            let is_last = i + 1 == stmts.len();
            let in_use = InUse::statement(&parsed.stmt, self.in_use);
            let modifying = is_modifying(parsed);
            if modifying && ro {
                return Err(sql_err("0A000", "data-modifying statements and sequence functions are not allowed in a non-volatile function").add_context(ctx()));
            }
            if source.is_writable() {
                let mut result = Ok(Vec::new());
                source
                    .write_with(&mut |w| {
                        let env = Env {
                            shared: self.shared,
                            params: &[],
                            now: &clock,
                            private: w.schema_changed(),
                            settings,
                            ctes: None,
                            changes: None,
                            deferred: self.deferred,
                            vars: Some(&live),
                            tx_control: self.tx_control && f.is_procedure(),
                            read_only_fn: ro,
                            in_use: Some(&in_use),
                        };
                        match exec::execute_in_fn(w, env, parsed) {
                            Ok(out) => {
                                if is_last && wanted {
                                    result = match out.rows {
                                        Some(rows) => {
                                            check_result(f, rows.columns())?;
                                            let rows = rows.map(|r| convert_row(f, r?.into_values()));
                                            rows.take(if f.set { usize::MAX } else { 1 }).collect()
                                        }
                                        None => Err(sql_err("42P13", format!("return type mismatch in function declared to return {}", f.declared()))),
                                    };
                                }
                                Ok(())
                            }
                            Err(e) => Err(e),
                        }
                    })
                    .map_err(|e| e.add_context(ctx()))?;
                let val = result.map_err(|e| e.add_context(ctx()))?;
                if is_last {
                    last = val;
                }
            } else {
                if modifying {
                    return Err(sql_err("25006", "cannot change data in a read-only transaction").add_context(ctx()));
                }
                let Statement::Select(s) = &parsed.stmt else {
                    return Err(sql_err("25006", "cannot change data in a read-only transaction").add_context(ctx()));
                };
                let env = Env {
                    shared: self.shared,
                    params: &[],
                    now: &clock,
                    private: self.private,
                    settings,
                    ctes: None,
                    changes: None,
                    deferred: self.deferred,
                    vars: Some(&live),
                    tx_control: false,
                    read_only_fn: ro,
                    in_use: Some(&in_use),
                };
                let session = Session::new(&mut *source, &self.shared.objects, self.private, false).with_search_path(settings.search_path());
                let (plan, columns) = plan::select(Context { vars: Some(&live), ..env.context(&session) }, s, &[]).map_err(|e| e.add_context(ctx()))?;
                if is_last && wanted {
                    check_result(f, &columns).map_err(|e| e.add_context(ctx()))?;
                }
                drop(session);
                let cx = Cx::new(Source::Borrowed(&mut *source)).with_settings(settings).with_host(self.nested(now, base, ro));
                let mut query = Query::new(Arc::new(plan));
                if is_last && wanted {
                    last = collect(f, &mut query, &cx).map_err(|e| e.add_context(ctx()))?;
                } else {
                    while query.next(&cx).map_err(|e| e.add_context(ctx()))?.is_some() {}
                }
            }
        }
        Ok(last)
    }

    /// Plan treści: zapamiętany w opisie funkcji albo nowy.
    #[inline(never)]
    fn plan(&self, source: &mut dyn PageRead, settings: &Settings, f: &Function, parsed: &Parsed, now: i64) -> Result<Arc<plan::SelectPlan>> {
        let version = source.header().schema_version;
        let cached = parsed.reusable && !self.private && !source.has_private_schema();
        if cached
            && let Some(k) = &*parsed.plan.read().unwrap_or_else(|e| e.into_inner())
            && k.key.fits(version, &settings.zone, settings.search_path(), &[])
        {
            return Ok(k.plan.clone());
        }
        let clock = OnceCell::from(now);
        let env = Env { shared: self.shared, params: &[], now: &clock, private: self.private, settings, ctes: None, changes: None, deferred: self.deferred, vars: None, tx_control: false, read_only_fn: self.read_only_fn, in_use: self.in_use };
        let writer = source.is_writable() && !self.read_only_fn;
        let session = Session::new(source, &self.shared.objects, self.private, writer).with_search_path(settings.search_path());
        let (plan, columns) = plan::select(Context { vars: Some(&f.vars), ..env.context(&session) }, query(parsed), &[])?;
        // tabela zmieniona od utworzenia funkcji mogła zmienić typ wyniku
        check_result(f, &columns)?;
        let volatile = session.volatile();
        let seqs = session.into_used();
        if !seqs.is_empty() {
            source.write_with(&mut |w| seqs.iter().try_for_each(|sq| catalog::save_sequence(w, sq)))?;
        }
        let plan = Arc::new(plan);
        if cached && !volatile && seqs.is_empty() {
            let key = PlanKey::new(version, &settings.zone, &settings.search_path_key(), &[]);
            *parsed.plan.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(SharedPlan { key, plan: plan.clone(), columns: columns.into(), clock: false }));
        }
        Ok(plan)
    }
}

#[inline(never)]
fn stack_address() -> usize {
    let marker = 0u8;
    std::ptr::from_ref(&marker).addr()
}

/// Pilnuje zapasu stosu ([`CALL_RESERVE`] albo zapasowego [`MAX_STACK`]); `base` = adres z [`stack_base`].
#[inline(never)]
pub fn check_stack(base: usize) -> Result<()> {
    let here = stack_address();
    let exceeded = match crate::stack::bounds(here) {
        Some(b) => here < b.low.saturating_add(CALL_RESERVE),
        None => base.abs_diff(here) > MAX_STACK,
    };
    if exceeded { Err(too_deep()) } else { Ok(()) }
}

#[cold]
fn too_deep() -> Error {
    sql_err("54001", "stack depth limit exceeded")
        .with_hint("Function calls are nested too deeply; check the recursive function for a missing end condition.")
}

/// Miejsce błędu odnosi się do treści funkcji, a nie do instrukcji, którą wysłała aplikacja.
pub fn without_position(mut e: Error) -> Error {
    if let Error::Sql(s) = &mut e {
        s.position = None;
    }
    e
}

/// Wiersze zapytania w typach wyniku funkcji.
fn collect(f: &Function, query: &mut Query, cx: &Cx) -> Result<Vec<Vec<Value>>> {
    let mut out = Vec::new();
    while let Some(row) = query.next(cx)? {
        out.push(convert_row(f, row)?);
        if !f.set {
            break;
        }
    }
    Ok(out)
}

fn convert_row(f: &Function, mut row: Vec<Value>) -> Result<Vec<Value>> {
    // `SELECT t FROM t`: jedna kolumna z całym wierszem
    if f.return_type == ReturnType::Record && let [Value::Record(_)] = row.as_slice() {
        let Some(Value::Record(r)) = row.pop() else { unreachable!("just checked") };
        let given = r.values().len();
        if given != f.outs.len() {
            let mut e = sql_err("42804", "returned record type does not match expected record type");
            set_detail(&mut e, format!("Number of returned columns ({given}) does not match expected column count ({}).", f.outs.len()));
            return Err(e);
        }
        row = r.into_values();
    } else if f.return_type == ReturnType::Record && row.len() == 1 && f.outs.len() > 1 {
        row = vec![Value::Null; f.outs.len()];
    }
    row.into_iter()
        .zip(f.outs.iter())
        .map(|(v, c)| {
            let v = cast(v, c.1, false)?;
            if c.1.has_domain() {
                super::domain::check_value_for_type(None, &v, c.1, None)?;
            }
            Ok(v)
        })
        .collect()
}

/// Czy kolumny ostatniego zapytania pasują do wyniku funkcji?
fn check_result(f: &Function, columns: &[super::exec::ColumnInfo]) -> Result<()> {
    if f.outs.is_empty() || f.return_type == ReturnType::Record && matches!(columns, [c] if c.data_type.is_row()) {
        return Ok(());
    }
    let wrong = columns.iter().zip(f.outs.iter()).position(|(c, o)| !can_cast(c.data_type, o.1, false));
    let detail = match (columns.len().cmp(&f.outs.len()), wrong) {
        (std::cmp::Ordering::Equal, None) => return Ok(()),
        (std::cmp::Ordering::Equal, Some(0)) if f.outs.len() == 1 => format!("Actual return type is {}.", columns[0].data_type.shown()),
        (std::cmp::Ordering::Equal, Some(i)) => {
            format!("Final statement returns {} instead of {} at column {}.", columns[i].data_type.shown(), f.outs[i].1.shown(), i + 1)
        }
        _ if f.outs.len() == 1 && f.return_type != ReturnType::Record => "Final statement must return exactly one column.".into(),
        (std::cmp::Ordering::Less, _) => "Final statement returns too few columns.".into(),
        (std::cmp::Ordering::Greater, _) => "Final statement returns too many columns.".into(),
    };
    let mut e = sql_err("42P13", format!("return type mismatch in function declared to return {}", f.declared()));
    set_detail(&mut e, detail);
    Err(e)
}

// ---------------------------------------------------------------- CREATE i DROP

pub fn resolve_type_name_in(w: &mut WriteView, env: Env, ty: &TypeName) -> Result<DataType> {
    match ty {
        TypeName::Builtin(d) => Ok(*d),
        TypeName::Custom { name, array } => {
            let Some(ut) = env.shared.objects.resolve_type(&mut *w, env.private, env.search_path(), name)? else {
                return TypeName::geometric(name, *array).ok_or_else(|| crate::error::unknown_type(name));
            };
            if *array && let catalog::UserType::Domain(d) = &ut && d.root_type.is_array() {
                return Err(sql_err_at("0A000", "arrays of domains over array types are not supported", name.pos()));
            }
            let d = ut.data_type();
            Ok(if *array { d.array_of() } else { d })
        }
    }
}

/// Agregatu nie woła się jak funkcji; pilnuje tego już wiązanie.
fn not_a_call(f: &Function) -> Error {
    sql_err("XX000", format!("aggregate {} called as a function", f.signature()))
}

/// `CREATE OR REPLACE` nie zmienia funkcji w procedurę ani agregat.
pub fn changed_kind(old: &Function, name: &ObjectName) -> Error {
    let kind = match (old.is_aggregate(), old.is_procedure()) {
        (true, _) => "an aggregate function",
        (_, true) => "a procedure",
        _ => "a function",
    };
    let e = sql_err_at("42809", format!("cannot change routine kind of \"{}\"", name.name.text), name.pos());
    e.with_detail(format!("\"{}\" is {kind}.", name.name.text))
}

pub fn create(w: &mut WriteView, env: Env, c: &CreateFunction) -> Result<()> {
    let name = &c.name;
    let schema = super::ddl::target_schema(w, env, name)?;
    if is_builtin(&name.name.text) && name.schema.is_none() {
        let msg = format!("cannot create function \"{}\": built-in functions cannot be overloaded yet", name.name.text);
        return Err(sql_err_at("0A000", msg, name.pos()));
    }
    if c.args.iter().filter(|a| a.mode.is_input()).count() > MAX_ARGS {
        return Err(sql_err_at("54023", format!("functions cannot have more than {MAX_ARGS} arguments"), name.pos()));
    }
    let mut arg_types = Vec::with_capacity(c.args.len());
    for a in &c.args {
        arg_types.push(resolve_type_name_in(w, env, &a.ty)?);
    }
    // typ `record` nie ma zapisu w pliku, więc nie może być w opisie funkcji
    let returned = if let Some(AstReturnType::Value(TypeName::Builtin(d))) = &c.returns { Some(*d) } else { None };
    if arg_types.iter().copied().chain(returned).any(|t| t == DataType::Record || t.element() == Some(DataType::Record)) {
        return Err(sql_err_at("0A000", "parameters and results of type record are not supported yet", name.pos()));
    }
    let mut resolved_row_of = c.row_of.clone();
    let resolved_returns = match &c.returns {
        None => None,
        Some(AstReturnType::Void) => Some(ReturnType::Void),
        Some(AstReturnType::Trigger) => Some(ReturnType::Trigger),
        Some(AstReturnType::Procedure) => Some(ReturnType::Procedure),
        Some(AstReturnType::Record) => Some(ReturnType::Record),
        Some(AstReturnType::Value(TypeName::Builtin(d))) => Some(ReturnType::Value(*d)),
        Some(AstReturnType::Value(TypeName::Custom { name: tname, array })) => {
            if let Some(ut) = env.shared.objects.resolve_type(&mut *w, env.private, env.search_path(), tname)? {
                if let (catalog::UserType::Composite(_), false) = (&ut, *array) {
                    resolved_row_of = Some(tname.clone());
                }
                if *array && let catalog::UserType::Domain(d) = &ut && d.root_type.is_array() {
                    return Err(sql_err_at("0A000", "arrays of domains over array types are not supported", tname.pos()));
                }
                let d = ut.data_type();
                Some(if resolved_row_of.is_some() { ReturnType::Record } else { ReturnType::Value(if *array { d.array_of() } else { d }) })
            } else if let Some(d) = TypeName::geometric(tname, *array) {
                Some(ReturnType::Value(d))
            } else {
                let is_rel = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), tname)?.is_some()
                    || env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), tname)?.is_some();
                if is_rel {
                    if *array {
                        return Err(sql_err_at("0A000", "an array of rows as a function result is not supported yet", tname.pos()));
                    }
                    resolved_row_of = Some(tname.clone());
                    Some(ReturnType::Record)
                } else {
                    return Err(crate::error::unknown_type(tname));
                }
            }
        }
    };
    let row_of = match &resolved_row_of {
        Some(relation) => {
            if let Some(catalog::UserType::Composite(c)) = env.shared.objects.resolve_type(&mut *w, env.private, env.search_path(), relation)? {
                Some(((c.schema.clone(), c.name.clone()), c.columns(), Some(c.id)))
            } else if let Some(t) = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), relation)? {
                Some(((t.schema.clone(), t.name.clone()), t.columns.iter().map(|c| (c.name.clone(), c.ty)).collect::<Vec<_>>(), None))
            } else if let Some(v) = env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), relation)? {
                Some(((v.schema.clone(), v.name.clone()), v.columns.iter().map(|c| (c.name.clone(), c.data_type)).collect::<Vec<_>>(), None))
            } else {
                return Err(sql_err_at("42704", format!("type \"{}\" does not exist", relation.name.text), relation.pos()));
            }
        }
        None => None,
    };
    let (row_of_key, row_shape) = match row_of {
        Some((k, s, id)) => (Some(k), Some((s, id))),
        None => (None, None),
    };
    let mut new = Function::new(header(c, &arg_types, resolved_returns, schema.clone(), row_of_key)?, c.volatility, c.strict, c.language, c.body.clone()).map_err(without_position)?;
    if let Some((shape, id)) = row_shape {
        new.set_row(shape, id);
    }
    for p in &mut new.params {
        if let Some((_, text)) = &p.default
            && let Some(text) = super::names::anchor(w, env, &schema, text)?
        {
            *p = Param::new(p.name.clone(), p.ty, p.mode, Some(text))?;
        }
    }
    super::ddl::ranges::no_constructor(w, &schema, &name.name)?;
    let mut variants = catalog::load_functions(&mut *w, &schema, &name.name.text)?;
    let old = variants.iter().position(|f| f.types().eq(new.types())).map(|i| variants.swap_remove(i));
    if let Some(old) = &old {
        if let Some(e) = old.extension() {
            return Err(sql_err_at("0A000", format!("cannot replace function {} because it belongs to extension {e}", old.display_signature()), name.pos()));
        }
        if !c.or_replace {
            let kind = if new.is_procedure() { "procedure" } else { "function" };
            return Err(sql_err_at("42723", format!("{kind} \"{}\" already exists with same argument types", name.name.text), name.pos()));
        }
        if old.is_procedure() != new.is_procedure() || old.is_aggregate() {
            return Err(changed_kind(old, name));
        }
        let hint = format!("Use DROP {} {} first.", if old.is_procedure() { "PROCEDURE" } else { "FUNCTION" }, old.signature());
        if (old.return_type, old.set, &old.row_of) != (new.return_type, new.set, &new.row_of) {
            return Err(sql_err("42P13", "cannot change return type of existing function").with_hint(hint));
        }
        if old.outs != new.outs {
            let e = sql_err("42P13", "cannot change return type of existing function").with_hint(hint);
            return Err(e.with_detail("Row type defined by OUT parameters is different."));
        }
        let renamed = old.vars.list.iter().zip(&new.vars.list).find(|(o, n)| !o.0.is_empty() && o.0 != n.0);
        if let Some((o, _)) = renamed {
            return Err(sql_err("42P13", format!("cannot change name of input parameter \"{}\"", o.0)).with_hint(hint));
        }
        let inputs = |f: &Function| f.params.iter().filter(|p| p.mode.is_input()).map(|p| p.default.is_some()).collect::<Vec<_>>();
        if inputs(old).iter().zip(inputs(&new)).any(|(o, n)| *o && !n) {
            return Err(sql_err("42P13", "cannot remove parameter defaults from existing function").with_hint(hint));
        }
        let variadics = |f: &Function| f.params.iter().filter(|p| p.mode.is_input()).map(|p| p.mode == ArgMode::Variadic).collect::<Vec<_>>();
        if variadics(old) != variadics(&new) {
            return Err(sql_err("42P13", "cannot change whether a parameter is VARIADIC").with_hint(hint));
        }
    }
    let defaults = |f: &Function| f.params.iter().map(|p| p.default.as_ref().map(|d| d.1.clone())).collect::<Vec<_>>();
    let same_defaults = old.as_ref().is_some_and(|o| defaults(o) == defaults(&new));
    // nowa wartość domyślna parametru też może sprawić, że do zapisanego wywołania zacznie pasować ten wariant
    // (w plikach sprzed 0.11.0 nazwa z `public` bywa zapisana bez schematu, więc liczą się i tamte warianty)
    let shadows = schema != catalog::DEFAULT_SCHEMA && !catalog::load_functions(&mut *w, catalog::DEFAULT_SCHEMA, &name.name.text)?.is_empty();
    let captures = (!variants.is_empty() || shadows) && !same_defaults;
    let before = match &old {
        Some(old) if captures => dependents(w, env, Target::Function(old))?,
        _ => Vec::new(),
    };
    new.comment = old.as_ref().and_then(|o| o.comment.clone());
    new.oid = old.as_ref().map_or(0, |o| o.oid);
    new.definer = c.definer;
    let checked = c.inline || !env.settings.unchecked_bodies;
    // treść może wołać tę samą funkcję, więc najpierw zapis, potem sprawdzenie; błąd i tak cofa całą instrukcję
    catalog::save_function(w, &new)?;
    if old.is_none() {
        privileges::created(w, &catalog::function_key(&new))?;
    }
    let _guard = Guard::new();
    let _names = privileges::names();
    let session = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path());
    let env = Env { params: &[], ctes: None, ..env };
    check_defaults(&new, env, &session)?;
    match &new.code {
        // jak w PostgreSQL: błąd w treści wyjdzie dopiero przy wywołaniu
        _ if !checked => {}
        Code::Aggregate(_) | Code::Native(_) => {}
        Code::Sql(parsed) => {
            let (_, columns) = plan::select(Context { vars: Some(&new.vars), ..env.context(&session) }, query(parsed), &[]).map_err(without_position)?;
            check_result(&new, &columns)?;
        }
        Code::SqlMany(stmts) => {
            if !new.outs.is_empty()
                && let Some(last) = stmts.last()
                && !returns_rows(&last.stmt)
            {
                let mut e = sql_err("42P13", format!("return type mismatch in function declared to return {}", new.declared()));
                set_detail(&mut e, "Function's final statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING.".into());
                return Err(e);
            }
        }
        // jak w PostgreSQL: zapytania w treści wiążemy dopiero przy wykonaniu, więc tabele mogą powstać później
        Code::PlPgSql(code) => code.check(&session).map_err(without_position)?,
    }
    drop(session);
    if captures {
        // nowy wariant może uczynić wywołanie w indeksie niejednoznacznym; widok czytający taką tabelę zgłosiłby to jako uszkodzenie pliku
        for mut t in catalog::load_all_unbound(w)? {
            t.bind_indexes(Some(&CatalogCollations::with_schema(w, &t.schema)))?;
        }
    }
    // Widoki i tabele zapamiętują funkcję tekstem, więc lepiej pasujący wariant po cichu zmieniłby ich znaczenie.
    if captures && let Some(d) = dependents(w, env, Target::Function(&new))?.into_iter().find(|d| !before.contains(d)) {
        let msg = format!("cannot create function {}: {d} would start to use it", new.display_signature());
        return Err(sql_err_at("0A000", msg, name.pos()));
    }
    if let Some(old) = &old
        && !(same_defaults && old.body == new.body && old.language == new.language && old.volatility == new.volatility && old.strict == new.strict)
    {
        rebuild_indexes(w, env, &schema, &name.name.text)?;
    }
    Ok(())
}

/// `ALTER FUNCTION ... SECURITY DEFINER`, `STRICT`, `IMMUTABLE` i podobne.
pub fn alter(w: &mut WriteView, env: Env, target: &FunctionRef, kind: RoutineKind, if_exists: bool, options: RoutineOptions) -> Result<()> {
    let mut f = match resolve_target(w, env, target, kind) {
        Ok(Some(f)) => f,
        Ok(None) if if_exists => return Ok(()),
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(()),
        Ok(None) => return Err(missing(target, kind)),
        Err(e) => return Err(e),
    };
    if f.is_aggregate() {
        return Err(sql_err_at("42809", format!("\"{}\" is an aggregate function", f.name()), target.name.pos()));
    }
    if f.is_procedure() && (options.volatility.is_some() || options.strict.is_some() || options.rows) {
        return Err(sql_err("42P13", "invalid attribute in procedure definition"));
    }
    if options.rows && !f.set {
        return Err(sql_err("22023", "ROWS is not applicable when function does not return a set"));
    }
    if f.native().is_some() && options.strict == Some(!f.strict) {
        let must = if f.strict { "must be" } else { "cannot be" };
        return Err(sql_err_at("0A000", format!("function {} of an extension {must} strict", f.display_signature()), target.name.pos()));
    }
    let before = (f.volatility, f.strict);
    f.volatility = options.volatility.unwrap_or(f.volatility);
    f.strict = options.strict.unwrap_or(f.strict);
    f.definer = options.definer.unwrap_or(f.definer);
    catalog::save_function(w, &f)?;
    if before != (f.volatility, f.strict) {
        rebuild_indexes(w, env, &f.schema, f.name())?;
    }
    Ok(())
}

/// Definicja z `CREATE FUNCTION` po sprawdzeniu reguł PostgreSQL. Parametry typów (`varchar(10)`) są w niej pomijane.
fn header(c: &CreateFunction, arg_types: &[DataType], c_returns: Option<ReturnType>, schema: String, row_of: Option<(String, String)>) -> Result<Header> {
    let bad = |msg: String, pos: usize| Err(sql_err_at("42P13", msg, pos));
    let name = &c.name;
    let mut params: Vec<Param> = Vec::with_capacity(c.args.len());
    for (a, &aty) in c.args.iter().zip(arg_types) {
        let (text, pos) = a.name.as_ref().map_or(("", name.pos()), |n| (n.text.as_str(), n.pos));
        // ta sama nazwa może się powtórzyć tylko jako wejście i kolumna wyniku funkcji w języku, który ich nie miesza; u nas nigdy
        if !text.is_empty() && params.iter().any(|p| p.name == text) {
            return bad(format!("parameter name \"{text}\" used more than once"), pos);
        }
        let previous = params.iter().rev().find(|p| p.mode.is_input() || (c_returns == Some(ReturnType::Procedure) && p.mode == ArgMode::Out));
        if params.iter().any(|p| p.mode == ArgMode::Variadic) && (a.mode.is_input() || c_returns == Some(ReturnType::Procedure)) {
            return bad("VARIADIC parameter must be the last input parameter".into(), pos);
        }
        if a.mode == ArgMode::Variadic && !aty.is_array() {
            return bad("VARIADIC parameter must be an array".into(), pos);
        }
        if a.default.is_some() && !a.mode.is_input() {
            return bad("only input parameters can have default values".into(), pos);
        }
        if a.default.is_none() && a.mode.is_input() && previous.is_some_and(|p| p.default.is_some()) {
            return bad("input parameters after one with a default value must also have defaults".into(), pos);
        }
        if a.default.is_none() && a.mode == ArgMode::Out && c_returns == Some(ReturnType::Procedure) && previous.is_some_and(|p| p.default.is_some()) {
            return bad("procedure OUT parameters cannot appear after one with a default value".into(), pos);
        }
        params.push(Param::new(text.into(), aty.general(), a.mode, a.default.clone())?);
    }
    let outputs: Vec<DataType> = params.iter().filter(|p| p.mode.is_output()).map(|p| p.ty).collect();
    let implied = match outputs.as_slice() {
        [] => None,
        [one] => Some(ReturnType::Value(*one)),
        _ => Some(ReturnType::Record),
    };
    let declared_type = c_returns.map(|r| if let ReturnType::Value(t) = r { ReturnType::Value(t.general()) } else { r });
    let returns = match (declared_type, implied) {
        (Some(ReturnType::Procedure), _) => ReturnType::Procedure,
        (Some(r), Some(i)) if r != i || row_of.is_some() => {
            return bad(format!("function result type must be {} because of OUT parameters", declared(i, None)), name.pos());
        }
        (Some(ReturnType::Record), None) if row_of.is_none() => {
            let e = sql_err_at("0A000", "a function returning record must have OUT parameters (or use RETURNS TABLE)", name.pos());
            return Err(e.with_hint("A column definition list in the query is not supported yet."));
        }
        (Some(ReturnType::Void | ReturnType::Trigger), _) if c.set => {
            return Err(sql_err_at("0A000", "SETOF void and SETOF trigger are not supported", name.pos()));
        }
        (Some(r), _) | (None, Some(r)) => r,
        (None, None) => return bad("function result type must be specified".into(), name.pos()),
    };
    Ok(Header { schema, name: name.name.text.clone(), params, returns, set: c.set, row_of })
}

/// Wiąże wartości domyślne parametrów, żeby błąd wyszedł przy tworzeniu funkcji.
fn check_defaults(f: &Function, env: Env, session: &Session) -> Result<()> {
    for p in &f.params {
        let Some((value, _)) = &p.default else { continue };
        let _literals = super::zone::literals(super::zone::Literals::Stored);
        let [SelectItem::Expr { expr, .. }] = query(value).items.as_slice() else {
            return Err(sql_err("42601", "malformed default value of a parameter"));
        };
        let bound = super::expr::in_schema(Some(session), &f.schema, || Binder::plain(&[], env.now, Some(session)).bind(expr)).and_then(|e| coerce(e, p.ty)).map_err(|e| match e.sqlstate() {
            "42703" | "42P01" => sql_err("42P10", "cannot use column references in parameter default value"),
            _ => without_position(e),
        })?;
        if let Ty::Is(from) = bound.1
            && !can_cast(from, p.ty, false)
        {
            let msg = format!("argument of DEFAULT must be type {}, not type {}", enum_type::display_type_name(p.ty), enum_type::display_type_name(from));
            return Err(sql_err("42804", msg));
        }
    }
    Ok(())
}

/// Przed usunięciem tabeli albo widoku: funkcje, które zwracają jej wiersz, znikają razem z nią (`CASCADE`) albo nie pozwalają jej usunąć.
pub fn before_relation_drop(w: &mut WriteView, env: Env, schema: &str, relation: &str, kind: &str, cascade: bool) -> Result<()> {
    let want = (schema.to_string(), relation.to_string());
    for f in catalog::load_all_functions(&mut *w)?.into_iter().filter(|f| f.row_of.as_ref() == Some(&want)) {
        if !cascade {
            let shown = catalog::display_object(schema, relation);
            let e = sql_err("2BP01", format!("cannot drop {kind} {shown} because other objects depend on it"));
            return Err(e.with_detail(format!("function {} depends on type {shown}", f.display_signature())).with_hint(CASCADE_HINT));
        }
        drop_dependents(w, env, &f, true)?;
        catalog::drop_function(w, &f)?;
    }
    Ok(())
}

/// Zmiana nazwy tabeli albo widoku, którego wiersz zwraca funkcja.
pub fn before_relation_rename(w: &mut WriteView, schema: &str, relation: &str, new: &str) -> Result<()> {
    let want = (schema.to_string(), relation.to_string());
    for mut f in catalog::load_all_functions(&mut *w)?.into_iter().filter(|f| f.row_of.as_ref() == Some(&want)) {
        f.row_of = Some((schema.to_string(), new.into()));
        catalog::save_function(w, &f)?;
    }
    Ok(())
}

/// Przeniesienie tabeli albo widoku do innego schematu.
pub fn before_relation_set_schema(w: &mut WriteView, old_schema: &str, relation: &str, new_schema: &str) -> Result<()> {
    let want = (old_schema.to_string(), relation.to_string());
    for mut f in catalog::load_all_functions(&mut *w)?.into_iter().filter(|f| f.row_of.as_ref() == Some(&want)) {
        f.row_of = Some((new_schema.to_string(), relation.into()));
        catalog::save_function(w, &f)?;
    }
    Ok(())
}

/// Znajduje funkcję/procedurę do `DROP` lub `ALTER ... SET SCHEMA`.
pub fn resolve_target(w: &mut WriteView, env: Env, target: &FunctionRef, kind: RoutineKind) -> Result<Option<Function>> {
    let matches_kind = |f: &Function| match kind {
        RoutineKind::Function => !f.is_procedure(),
        RoutineKind::Procedure => f.is_procedure(),
        RoutineKind::Aggregate => f.is_aggregate(),
        RoutineKind::Any => true,
    };
    let kind_name = match kind {
        RoutineKind::Function => "function",
        RoutineKind::Procedure => "procedure",
        RoutineKind::Aggregate => "aggregate",
        RoutineKind::Any => "routine",
    };
    let name = &target.name;
    let found_arc = env.shared.objects.resolve_functions(&mut *w, env.private, env.search_path(), name.schema_str(), &name.name.text)?;
    let all: Vec<Function> = found_arc.iter().map(|f| catalog::load_functions(&mut *w, &f.schema, f.name()).map(|l| l.into_iter().find(|x| x.types().eq(f.types())))).collect::<Result<Vec<_>>>()?.into_iter().flatten().collect();
    let matching_args = |w: &mut WriteView, list: Vec<Function>| -> Result<Option<Function>> {
        match &target.args {
            Some(args) => {
                let mut want = Vec::with_capacity(args.len());
                for a in args {
                    want.push(resolve_type_name_in(w, env, a)?.general());
                }
                Ok(list.into_iter().find(|f| {
                    f.types().eq(want.iter().copied())
                        || (f.is_procedure() && f.params.iter().map(|p| p.ty).eq(want.iter().copied()))
                }))
            }
            None if list.len() > 1 => Err(sql_err_at("42725", format!("{kind_name} name \"{}\" is not unique", name.name.text), name.pos())
                .with_hint("Specify the argument list to select the routine unambiguously.")),
            None => Ok(list.into_iter().next()),
        }
    };
    let (good, other): (Vec<Function>, Vec<Function>) = all.into_iter().partition(matches_kind);
    let f = matching_args(w, good)?;
    if f.is_none()
        && let Ok(Some(wrong)) = matching_args(w, other)
    {
        let msg = match kind {
            RoutineKind::Procedure => format!("{} is not a procedure", wrong.signature()),
            RoutineKind::Aggregate => format!("function {} is not an aggregate", wrong.signature()),
            _ => format!("{} is a procedure", wrong.signature()),
        };
        return Err(sql_err_at("42809", msg, name.pos()));
    }
    Ok(f)
}

/// Nie ma takiej funkcji albo procedury.
pub fn missing(target: &FunctionRef, kind: RoutineKind) -> Error {
    let kind_name = match kind {
        RoutineKind::Function => "function",
        RoutineKind::Procedure => "procedure",
        RoutineKind::Aggregate => "aggregate",
        RoutineKind::Any => "routine",
    };
    let name = &target.name;
    let msg = match &target.args {
        Some(args) => {
            let shown: Vec<String> = args
                .iter()
                .map(|t| match t {
                    TypeName::Builtin(d) => enum_type::display_type_name(d.general()),
                    TypeName::Custom { name, array } if let Some(d) = TypeName::geometric(name, *array) => enum_type::display_type_name(d),
                    TypeName::Custom { name, array } => {
                        let base = catalog::display_object(name.schema_str().unwrap_or(catalog::DEFAULT_SCHEMA), &name.name.text);
                        if *array { format!("{base}[]") } else { base }
                    }
                })
                .collect();
            format!("{kind_name} {}({}) does not exist", name.name.text, shown.join(", "))
        }
        None => format!("could not find {} {kind_name} named \"{}\"", if kind == RoutineKind::Aggregate { "an" } else { "a" }, name.name.text),
    };
    sql_err_at("42883", msg, name.pos())
}

pub fn drop_functions(w: &mut WriteView, env: Env, list: &[FunctionRef], if_exists: bool, cascade: bool, kind: RoutineKind) -> Result<()> {
    for target in list {
        let f = match resolve_target(w, env, target, kind) {
            Ok(Some(f)) => f,
            Ok(None) if if_exists => continue,
            Err(Error::Sql(e)) if e.code == "3F000" && if_exists => continue,
            Ok(None) => return Err(missing(target, kind)),
            Err(e) => return Err(e),
        };
        if f.is_aggregate() && kind == RoutineKind::Function {
            let e = sql_err_at("42809", format!("{} is an aggregate function", f.signature()), target.name.pos());
            return Err(e.with_hint("Use DROP AGGREGATE to drop aggregate functions."));
        }
        extension::check_drop(&f)?;
        drop_dependents(w, env, &f, cascade)?;
        catalog::drop_function(w, &f)?;
    }
    Ok(())
}

/// To, co woła funkcję. Zależności od funkcji nie zapisujemy w pliku: wynikają z ponownego związania zapisanych wyrażeń.
#[derive(Debug, PartialEq)]
pub(super) enum Dependent {
    /// Kolumna generowana, której wyrażenie woła funkcję.
    Generated { schema: String, table: String, column: String },
    /// Tabela partycjonowana, której klucz podziału tego używa; jak w PostgreSQL znika cała.
    Table { schema: String, table: String },
    /// Widok albo (przy pustym schemacie) polityka dostępu do wierszy.
    View { schema: String, name: String, materialized: bool },
    Default { schema: String, table: String, column: String },
    Check { schema: String, table: String, name: String },
    Index { schema: String, table: String, name: String },
    Trigger { schema: String, table: String, name: String },
    ViewTrigger { schema: String, view: String, name: String },
    ViewDefault { schema: String, view: String, column: String },
    /// Domena, której wartość domyślna tego używa; jak w PostgreSQL znika cała, razem z kolumnami tego typu.
    Domain { schema: String, domain: String },
    DomainCheck { schema: String, domain: String, name: String },
    /// Funkcja z wartością domyślną parametru, która tego używa; `signature` = `qualified_signature()`.
    Function { shown: String, signature: String },
    /// Operator tej funkcji.
    Operator { shown: String, key: Vec<u8> },
}

impl std::fmt::Display for Dependent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Dependent::View { schema, name, .. } if schema.is_empty() => write!(f, "policy {}", catalog::display_object(schema, name)),
            Dependent::View { schema, name, materialized: false } => write!(f, "view {}", catalog::display_object(schema, name)),
            Dependent::View { schema, name, materialized: true } => write!(f, "materialized view {}", catalog::display_object(schema, name)),
            Dependent::Table { schema, table } => write!(f, "table {}", catalog::display_object(schema, table)),
            Dependent::Generated { schema, table, column } => write!(f, "column {column} of table {}", catalog::display_object(schema, table)),
            Dependent::Default { schema, table, column } => write!(f, "default value for column {column} of table {}", catalog::display_object(schema, table)),
            Dependent::Check { schema, table, name } => write!(f, "constraint {name} on table {}", catalog::display_object(schema, table)),
            Dependent::Domain { schema, domain } => write!(f, "type {}", catalog::display_object(schema, domain)),
            Dependent::DomainCheck { schema, domain, name } => write!(f, "constraint {name} on domain {}", catalog::display_object(schema, domain)),
            Dependent::Function { shown, .. } => write!(f, "function {shown}"),
            Dependent::Operator { shown, .. } => write!(f, "operator {shown}"),
            Dependent::Index { name, .. } => write!(f, "index {name}"),
            Dependent::Trigger { schema, table, name } => write!(f, "trigger {name} on table {}", catalog::display_object(schema, table)),
            Dependent::ViewDefault { schema, view, column } => write!(f, "default value for column {column} of view {}", catalog::display_object(schema, view)),
            Dependent::ViewTrigger { schema, view, name } => write!(f, "trigger {name} on view {}", catalog::display_object(schema, view)),
        }
    }
}

impl Dependent {
    fn table(&self) -> Option<(&str, &str)> {
        match self {
            Dependent::Table { .. }
            | Dependent::View { .. }
            | Dependent::ViewTrigger { .. }
            | Dependent::ViewDefault { .. }
            | Dependent::Domain { .. }
            | Dependent::DomainCheck { .. }
            | Dependent::Function { .. }
            | Dependent::Operator { .. } => None,
            Dependent::Default { schema, table, .. }
            | Dependent::Generated { schema, table, .. }
            | Dependent::Check { schema, table, .. }
            | Dependent::Index { schema, table, .. }
            | Dependent::Trigger { schema, table, .. } => Some((schema, table)),
        }
    }
}

/// Czy wyrażenie woła tę funkcję (także przez wartość domyślną parametru innej)?
fn calls_function(e: &Bound, f: &Function, signature: &str) -> bool {
    e.any(&|e| {
        matches!(e, Bound::User(c) if c.func.qualified_signature() == signature)
            || matches!(e, Bound::Call(c) if matches!(c.f, Scalar::Native { def, .. } if f.native() == Some(def)))
            || matches!(e, Bound::DomainCheck(d) if d.checks.any(&|b| calls_function(b, f, signature)))
            || e.any_check(&|b| calls_function(b, f, signature))
    })
}

/// Obiekt, którego użycia szuka [`dependents`].
#[derive(Clone, Copy)]
pub(super) enum Target<'a> {
    Function(&'a Function),
    Operator(&'a Operator),
    /// Konfiguracja albo słownik pełnego tekstu: klucz w katalogu.
    Text(&'a [u8]),
    /// Klucz główny tabeli (podany kluczem tabeli w katalogu): zapytanie z `GROUP BY` po nim czyta pozostałe kolumny.
    PrimaryKey(&'a [u8]),
}

impl Target<'_> {
    /// Czy wyrażenie, które wiąże `bind`, używa tego obiektu?
    fn is_in(&self, bind: impl FnOnce() -> Result<Bound>) -> Result<bool> {
        self.is_in_any(|| bind().map(|b| vec![b]))
    }

    fn is_in_any(&self, bind: impl FnOnce() -> Result<Vec<Bound>>) -> Result<bool> {
        let (bound, operators) = operator::traced(bind);
        let bound = bound?;
        Ok(match self {
            Target::Function(f) => {
                let signature = f.qualified_signature();
                bound.iter().any(|e| calls_function(e, f, &signature))
            }
            Target::Operator(o) => operators.contains(&o.key()),
            Target::Text(key) | Target::PrimaryKey(key) => operators.contains(*key),
        })
    }
}

/// Widoki, operatory i części tabel, które wołają funkcję albo używają operatora.
pub(super) fn dependents(w: &mut WriteView, env: Env, target: Target) -> Result<Vec<Dependent>> {
    let _guard = privileges::trusted();
    let env = Env { private: true, ctes: None, params: &[], ..env };
    let handles = |schema: &str, name: &str| matches!(target, Target::Function(f) if f.vars.list.is_empty() && schema == f.schema && name == f.name());
    let mut out = Vec::new();
    if let Target::Function(f) = target {
        let list = operator::load(&mut *w)?.into_iter().filter(|o| o.calls(f));
        out.extend(list.map(|o| Dependent::Operator { shown: o.signature(), key: o.key() }));
    }
    for v in catalog::load_queries(&mut *w)? {
        let (planned, operators) = operator::traced(|| view::plan_recorded(w, env, &v.query, true));
        let functions = planned?.2.functions();
        let used = match target {
            Target::Function(f) => functions.contains(&f.qualified_signature()),
            Target::Operator(o) => operators.contains(&o.key()),
            Target::Text(key) | Target::PrimaryKey(key) => operators.contains(key),
        };
        if used {
            out.push(Dependent::View { schema: v.schema, name: v.name, materialized: v.materialized });
            continue; // wyzwalacze znikną razem z widokiem
        }
        if v.triggers.is_empty() && v.defaults.iter().all(Option::is_none) {
            continue;
        }
        let shape = super::trigger::view_shape(&v)?;
        let session = Session::new(&mut *w, &env.shared.objects, true, true).with_stored_path(&v.schema);
        for (c, d) in v.columns.iter().zip(&v.defaults) {
            let _literals = super::zone::literals(super::zone::Literals::Utc);
            if let Some((e, _)) = d
                && target.is_in(|| Binder::plain(&[], env.now, Some(&session)).assign(e, &c.name, c.data_type))?
            {
                out.push(Dependent::ViewDefault { schema: v.schema.clone(), view: v.name.clone(), column: c.name.clone() });
            }
        }
        for tr in &v.triggers {
            let in_when = match &tr.when {
                Some((e, _)) => target.is_in(|| super::trigger::bind_when(&shape, tr.level, tr.events, e, env.now, &session))?,
                None => false,
            };
            if in_when || handles(&tr.function_schema, &tr.function) {
                out.push(Dependent::ViewTrigger { schema: v.schema.clone(), view: v.name.clone(), name: tr.name.clone() });
            }
        }
    }
    for t in catalog::load_all_unbound(w)? {
        let schema = t.schema.clone();
        let table = t.name.clone();
        {
            let session = Session::new(&mut *w, &env.shared.objects, true, true).with_stored_path(&schema);
            let _literals = super::zone::literals(super::zone::Literals::Utc);
            let plain = Binder::plain(&[], env.now, Some(&session));
            for (i, c) in t.columns.iter().enumerate().filter(|(_, c)| c.generated) {
                if target.is_in(|| catalog::bind_generated(&t, i, true, Some(&session)))? {
                    out.push(Dependent::Generated { schema: schema.clone(), table: table.clone(), column: c.name.clone() });
                }
            }
            for c in t.columns.iter().filter(|c| !c.generated) {
                if let Some((e, _)) = &c.default
                    && target.is_in(|| plain.assign(e, &c.name, c.ty))?
                {
                    out.push(Dependent::Default { schema: schema.clone(), table: table.clone(), column: c.name.clone() });
                }
            }
            let scope = [ScopeTable { schema: Some(&schema), visible: &table, table: &t, offset: 0, row: TableRow::Stored }];
            let b = Binder { tables: &scope, ..plain };
            for c in &t.checks {
                if target.is_in(|| b.boolean(&c.expr, "CHECK"))? {
                    out.push(Dependent::Check { schema: schema.clone(), table: table.clone(), name: c.name.clone() });
                }
            }
            for tr in &t.triggers {
                let in_when = match &tr.when {
                    Some((e, _)) => target.is_in(|| super::trigger::bind_when(&t, tr.level, tr.events, e, env.now, &session))?,
                    None => false,
                };
                if in_when || handles(&tr.function_schema, &tr.function) {
                    out.push(Dependent::Trigger { schema: schema.clone(), table: table.clone(), name: tr.name.clone() });
                }
            }
        }
        let used: Vec<bool> = {
            let lookup = CatalogCollations::with_schema(&mut *w, &t.schema);
            let mut bound = t.clone();
            bound.bind_indexes(Some(&lookup))?;
            let has = |e: &catalog::IndexExpr, predicate| target.is_in(|| catalog::bind_index_expr(&bound, &e.expr, predicate, true, Some(&lookup)).map(|b| b.0));
            let keys = t.scheme.iter().flat_map(|s| &s.keys).filter_map(|k| if let catalog::Part::Expr(e) = &k.part { Some(e) } else { None });
            let mut in_key = false;
            for e in keys {
                in_key |= has(e, false)?;
            }
            let mut used = vec![in_key];
            for ix in &t.indexes {
                let mut found = false;
                for p in &ix.parts {
                    if let catalog::Part::Expr(e) = p {
                        found |= has(e, false)?;
                    }
                }
                if let Some(e) = &ix.predicate {
                    found |= has(e, true)?;
                }
                used.push(found);
            }
            used
        };
        if used[0] {
            out.push(Dependent::Table { schema: schema.clone(), table: table.clone() });
        }
        let list = t.indexes.iter().zip(&used[1..]).filter(|(_, used)| **used);
        out.extend(list.map(|(ix, _)| Dependent::Index { schema: schema.clone(), table: table.clone(), name: ix.name.clone() }));
    }
    let all_domains = catalog::load_all_types(&mut *w)?.domains;
    for d in &all_domains {
        let session = Session::new(&mut *w, &env.shared.objects, true, true).with_stored_path(&d.schema);
        let _literals = super::zone::literals(super::zone::Literals::Utc);
        let plain = Binder::plain(&[], env.now, Some(&session));
        if let Some(def_sql) = &d.default
            && let Ok(e) = super::parser::parse_expr(def_sql)
            && target.is_in(|| plain.assign(&e, &d.name, d.root_type))?
        {
            out.push(Dependent::Domain { schema: d.schema.clone(), domain: d.name.clone() });
        }
        for chk in &d.checks {
            if target.is_in(|| super::domain::bind_check_expr(Some(&session), d, &chk.expr, super::zone::Literals::Utc)).unwrap_or(false) {
                out.push(Dependent::DomainCheck { schema: d.schema.clone(), domain: d.name.clone(), name: chk.name.clone() });
            }
        }
    }
    let itself = if let Target::Function(f) = target { f.qualified_signature() } else { String::new() };
    for g in catalog::load_all_functions(&mut *w)?.into_iter().filter(|g| g.qualified_signature() != itself) {
        let session = Session::new(&mut *w, &env.shared.objects, true, true).with_stored_path(&g.schema);
        let _literals = super::zone::literals(super::zone::Literals::Utc);
        let plain = Binder::plain(&[], env.now, Some(&session));
        for p in &g.params {
            if let Some((_, text)) = &p.default
                && target.is_in(|| plain.assign(&parser::parse_expr(text)?, &p.name, p.ty))?
            {
                out.push(Dependent::Function { shown: g.display_signature(), signature: g.qualified_signature() });
                break;
            }
        }
        if g.is_aggregate() {
            let (shown, own) = (g.display_signature(), g.qualified_signature());
            if target.is_in_any(|| aggregate::parts(&plain, g))? {
                out.push(Dependent::Function { shown, signature: own });
            }
        }
    }
    Ok(out)
}

/// Opis pierwszego obiektu, który używa tej funkcji.
pub fn first_dependent(w: &mut WriteView, env: Env, f: &Function) -> Result<Option<String>> {
    Ok(dependents(w, env, Target::Function(f))?.first().map(|d| d.to_string()))
}

pub(crate) fn drop_dependents(w: &mut WriteView, env: Env, f: &Function, cascade: bool) -> Result<()> {
    let list = dependents(w, env, Target::Function(f))?;
    if !list.is_empty() && !cascade {
        let kind = if f.is_procedure() { "procedure" } else { "function" };
        let mut e = sql_err("2BP01", format!("cannot drop {kind} {} because other objects depend on it", f.display_signature()));
        let lines: Vec<String> = list.iter().map(|d| format!("{d} depends on function {}", f.display_signature())).collect();
        set_detail(&mut e, lines.join("\n"));
        return Err(e.with_hint(CASCADE_HINT));
    }
    drop_list(w, env, &list)
}

/// Usuwa wymienione części opisów (`CASCADE`). Lista może wskazywać coś, co zniknęło przed chwilą razem z innym obiektem.
pub(super) fn drop_list(w: &mut WriteView, env: Env, list: &[Dependent]) -> Result<()> {
    for d in list {
        if let Dependent::Function { signature, .. } = d
            && let Some(f) = catalog::load_all_functions(&mut *w)?.into_iter().find(|f| f.qualified_signature() == *signature)
        {
            drop_dependents(w, env, &f, true)?;
            catalog::drop_function(w, &f)?;
        }
        if let Dependent::Operator { key, .. } = d
            && let Some(o) = operator::load(&mut *w)?.into_iter().find(|o| o.key() == *key)
        {
            operator::drop_with_dependents(w, env, &o, true)?;
        }
        if let Dependent::Table { schema, table } = d {
            super::ddl::drop_whole_table(w, env, schema, table)?;
        }
        // poprzedni widok z listy mógł już pociągnąć ten za sobą
        if let Dependent::View { schema, name, materialized } = d
            && catalog::load_view(&mut *w, schema, name)?.is_some()
        {
            if schema.is_empty() {
                catalog::drop_view(w, schema, name)?; // polityka
                continue;
            }
            let target = ObjectName::qualified(Name { text: schema.clone(), pos: 0 }, Name { text: name.clone(), pos: 0 });
            view::drop_views(w, env, &[target], true, true, *materialized)?;
        }
        if let Dependent::ViewTrigger { schema, view, name } = d
            && let Some(mut v) = catalog::load_view(&mut *w, schema, view)?
        {
            env.check_unused(w, schema, view, "ALTER VIEW")?;
            v.triggers.retain(|tr| tr.name != *name);
            catalog::save_view(w, &v)?;
        }
        if let Dependent::ViewDefault { schema, view, column } = d
            && let Some(mut v) = catalog::load_view(&mut *w, schema, view)?
        {
            env.check_unused(w, schema, view, "ALTER VIEW")?;
            v.defaults.iter_mut().zip(&v.columns).filter(|(_, c)| c.name == *column).for_each(|(d, _)| *d = None);
            catalog::save_view(w, &v)?;
        }
        if let Dependent::Domain { schema, domain: dname } = d
            && let Some(dom) = catalog::load_type(&mut *w, schema, dname)?
        {
            super::ddl::drop_user_type(w, env, dom, 0, true, "DROP DOMAIN")?;
        }
        if let Dependent::DomainCheck { schema, domain: dname, name } = d
            && let Some(catalog::UserType::Domain(dom)) = catalog::load_type(&mut *w, schema, dname)?
        {
            let mut dom = (*dom).clone();
            dom.checks.retain(|c| c.name != *name);
            catalog::save_domain(w, &dom)?;
        }
    }
    if list.iter().any(|d| matches!(d, Dependent::DomainCheck { .. })) {
        let emap = env.shared.objects.enum_map(&mut *w, true)?;
        let dmap = env.shared.objects.domain_map(&mut *w, true)?;
        super::enum_type::replace(emap);
        super::domain::replace(dmap);
    }
    if list.iter().all(|d| d.table().is_none()) {
        return Ok(());
    }
    for mut t in catalog::load_all_unbound(w)? {
        let parts: Vec<&Dependent> = list.iter().filter(|d| d.table() == Some((&t.schema, &t.name))).collect();
        if parts.is_empty() {
            continue;
        }
        let family = t.has_family();
        if family {
            // poprzednia tabela z listy mogła zmienić całą rodzinę
            match catalog::load(&mut *w, &t.schema, &t.name)? {
                Some(now) => t = now,
                None => continue,
            }
        }
        env.check_unused(w, &t.schema, &t.name, "ALTER TABLE")?;
        let mut gone = Vec::new();
        for d in parts {
            match d {
                Dependent::Table { .. }
                | Dependent::View { .. }
                | Dependent::ViewTrigger { .. }
                | Dependent::ViewDefault { .. }
                | Dependent::Domain { .. }
                | Dependent::DomainCheck { .. }
                | Dependent::Function { .. }
                | Dependent::Operator { .. } => {}
                Dependent::Generated { column, .. } => gone.push(column),
                Dependent::Default { column, .. } => t.columns.iter_mut().filter(|c| c.name == *column).for_each(|c| c.default = None),
                Dependent::Check { name, .. } => t.checks.retain(|c| c.name != *name),
                Dependent::Trigger { name, .. } => t.triggers.retain(|tr| tr.name != *name),
                Dependent::Index { name, .. } => {
                    if let Some(i) = t.indexes.iter().position(|ix| ix.name == *name) {
                        let ix = t.indexes.remove(i);
                        super::ddl::destroy_index(w, &t, &ix)?;
                    }
                }
            }
        }
        if !gone.is_empty() {
            crate::rowlock::table(t.id, &t.name)?;
            t.bind_indexes(Some(&CatalogCollations::with_schema(w, &t.schema)))?;
        }
        for name in gone {
            if family {
                super::ddl::partitions::cascade_column(w, env, &mut t, name)?;
            } else if let Some(c) = t.column(name) {
                view::before_drop(w, env, &t.schema, &t.name, Some(name), true, &[])?;
                super::ddl::drop_column(w, env, &mut t, c, true)?;
            }
        }
        catalog::save_table(w, &t)?;
    }
    Ok(())
}

/// Po zmianie treści funkcji `(schema, name)`: indeksy, które ją wołają, także przez inne funkcje, powstają od nowa.
fn rebuild_indexes(w: &mut WriteView, env: Env, schema: &str, name: &str) -> Result<()> {
    let all = catalog::load_all_functions(&mut *w)?;
    let mut changed = HashSet::from([name.to_string()]);
    let _ = schema;
    while let Some(f) = all.iter().find(|f| !changed.contains(f.name()) && f.calls.iter().any(|c| changed.contains(c))) {
        changed.insert(f.name().to_string());
    }
    let operators = operator::load(&mut *w)?;
    // znak operatora stoi na liście wywołań tak jak nazwa funkcji
    let mut known = 0;
    while known != changed.len() {
        known = changed.len();
        let signs: Vec<_> = operators.iter().filter(|o| changed.contains(&o.function.1)).map(|o| o.name.clone()).collect();
        changed.extend(signs);
        changed.extend(all.iter().filter(|f| f.calls.iter().any(|c| changed.contains(c))).map(|f| f.name().to_string()).collect::<Vec<_>>());
    }
    rebuild_indexes_with(w, env, &|e| calls_any(e, &changed))
}

/// Czy wyrażenie woła funkcję o jednej z tych nazw, wprost albo w `CHECK` domeny?
fn calls_any(e: &Bound, names: &HashSet<String>) -> bool {
    e.any(&|e| match e {
        Bound::User(c) => names.contains(c.func.name()),
        Bound::DomainCheck(d) => d.checks.any(&|b| calls_any(b, names)),
        e => e.any_check(&|c| calls_any(c, names)),
    })
}

/// Po zmianie warunków domeny (także złagodzeniu, bo `JSON_VALUE(... NULL ON ERROR)` zamienia ich błąd na NULL): indeksy, których wyrażenie na nią rzutuje (może też robić to wołana funkcja), powstają od nowa. Wiersz, dla
/// którego wyrażenia nie da się już policzyć, daje błąd od razu – inaczej nie dałoby się go później ani zmienić, ani usunąć.
pub fn rebuild_domain_indexes(w: &mut WriteView, env: Env) -> Result<()> {
    rebuild_indexes_with(w, env, &|e| e.any(&|e| matches!(e, Bound::User(_) | Bound::DomainCheck(_)) || e.any_check(&|_| true)))
}

/// Po zmianie etykiet `ENUM`: ich zapis jako tekst i z tekstu jest inny niż w chwili budowy indeksu. Zwykłe kolumny trzymają numer etykiety.
pub fn rebuild_label_indexes(w: &mut WriteView, env: Env) -> Result<()> {
    rebuild_indexes_with(w, env, &|e| !matches!(e, Bound::Column(_)))
}

/// Po zmianie konfiguracji albo słownika pełnego tekstu.
pub fn rebuild_text_indexes(w: &mut WriteView, env: Env) -> Result<()> {
    rebuild_indexes_with(w, env, &super::tsobject::reads_text)
}

/// Buduje od nowa indeksy, w których któreś wyrażenie spełnia `uses`.
fn rebuild_indexes_with(w: &mut WriteView, env: Env, uses: &dyn Fn(&Bound) -> bool) -> Result<()> {
    super::ddl::partitions::recheck(w, env, uses)?;
    for mut t in catalog::load_all_unbound(w)? {
        // przy okazji błąd, gdy funkcja z indeksu przestała być IMMUTABLE
        t.bind_indexes(Some(&CatalogCollations::with_schema(w, &t.schema)))?;
        let list: Vec<usize> = (0..t.indexes.len()).filter(|&i| t.indexes[i].exprs().any(|e| uses(&e.bound))).collect();
        if list.is_empty() {
            continue;
        }
        env.check_idle(w, &t.schema, &t.name, "REINDEX")?;
        for i in list {
            super::ddl::rebuild_index(w, env, &mut t, i)?;
        }
        catalog::save_table(w, &t)?;
    }
    Ok(())
}

/// Czy wyrażenie woła funkcję użytkownika albo pyta o numer transakcji? Takie trzeba liczyć z kontekstem wykonania.
pub fn is_used(e: &Bound) -> bool {
    e.any(&|e| matches!(e, Bound::User(_)) || e.asks_transaction() || matches!(e, Bound::DomainCheck(d) if d.calls) || e.any_check(&Bound::has_subquery))
}

/// Sprawdza opisy funkcji w katalogu (dla `check_integrity`); typy `ENUM` i `DOMAIN` muszą istnieć.
pub fn check(p: &mut dyn PageRead) -> Result<()> {
    let types = catalog::load_all_types(p)?;
    let check_ty = |t: DataType, who: &str| types.check_reference(t, &|what| format!("function {who} references {what}"));
    for f in catalog::load_all_functions(p)? {
        let who = f.qualified_signature();
        for p in &f.params {
            check_ty(p.ty, &who)?;
        }
        if let ReturnType::Value(t) = f.return_type {
            check_ty(t, &who)?;
        }
        for (_, t) in f.outs.iter() {
            check_ty(*t, &who)?;
        }
        if let Some(d) = f.aggregate() {
            check_ty(d.state, &who)?;
        }
    }
    Ok(())
}
