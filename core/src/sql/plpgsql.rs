//! Język PL/pgSQL (0.9.0, 21d): opis treści funkcji i jej wykonanie. Tekst na ten opis zamienia `parser::plpgsql`.
//!
//! Interpreter idzie po drzewie instrukcji ([`Stmt`]). Każde wyrażenie i zapytanie w treści ([`Snippet`]) to zwykły SQL: planuje je
//! i liczy ten sam kod co zapytania aplikacji. Zmienne są w planie parametrami ([`Bound::Param`]), ale tylko te, których dany
//! fragment używa ([`Ready::refs`]), więc policzenie `i + 1` nie kopiuje pozostałych zmiennych.
//!
//! Jak w PostgreSQL przy tworzeniu funkcji sprawdzana jest składnia, a nazwy tabel i kolumn dopiero przy wykonaniu.

use std::cell::{OnceCell, RefCell};
use std::sync::{Arc, PoisonError, RwLock};

use super::array::{Array, Dimension};
use super::arrayfn::{self, Part};
use super::ast::{Expr, Name, Select, SelectItem, Statement, Subscript};
use super::catalog;
use super::collation::Derivation;
use super::exec::{self, ColumnInfo, Env};
use super::expr::{self, Binder, Bound, Lookup, Session, Ty, Typed, coerce};
use super::format::piece;
use super::parser::{Parsed, PlanKey};
use super::plan::{self, Context, SelectPlan};
use super::routine::{Conflict, Function, Host, Names, check_stack};
use super::run::{Cx, LoopState, Query};
use super::settings::Settings;
use super::types::{DataType, Value, can_cast, cast};
use crate::btree::Source;
use crate::error::{Error, Result, SqlError, sql_err, sql_err_at};
use crate::interrupt;
use crate::pager::PageRead;

pub mod conditions;

// ---------------------------------------------------------------- opis treści

/// Treść funkcji po sparsowaniu.
pub struct Code {
    /// Zmienne całej funkcji, także z bloków wewnętrznych. Pierwsze są argumenty, za nimi `FOUND`.
    pub vars: Vec<Var>,
    pub levels: Vec<Level>,
    pub conflict: Conflict,
    /// Liczba fragmentów SQL ([`Snippet::id`] jest mniejsze).
    pub snippets: usize,
    pub args: usize,
    /// `RETURNS void`.
    pub void: bool,
    pub has_writes: bool,
    pub calls: Vec<String>,
    pub body: Block,
    /// Typy zmiennych ważne dla jednej wersji schematu (`tabela.kolumna%TYPE` zależy od tabeli).
    layout: RwLock<Option<(u64, Arc<Layout>)>>,
}

pub struct Var {
    pub name: String,
    pub kind: Kind,
    pub constant: bool,
    pub not_null: bool,
}

#[derive(Clone)]
pub enum Kind {
    Is(DataType),
    /// `tabela.kolumna%TYPE`
    Column(Name, Name),
    /// `RECORD`: pola ma dopiero po przypisaniu wiersza.
    Record,
    /// `tabela%ROWTYPE`
    Row(Name),
    /// Wartość z `CASE x WHEN ...`: typ wynika z wyrażenia.
    Computed,
}

impl Kind {
    pub fn is_record(&self) -> bool {
        matches!(self, Kind::Record | Kind::Row(_))
    }
}

/// Nazwy z jednego bloku albo pętli.
pub struct Level {
    pub parent: Option<Scope>,
    pub label: Option<String>,
    pub names: Vec<(String, usize)>,
}

/// Nazwy widoczne w danym miejscu: poziom i ile jego nazw było już zadeklarowanych.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scope {
    pub level: usize,
    pub names: usize,
}

/// Zmienna albo pole rekordu.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub var: usize,
    pub field: Option<String>,
}

/// Szuka nazwy od najbliższego bloku na zewnątrz. `table` = to, co stoi przed kropką: rekord albo etykieta bloku.
pub fn lookup(levels: &[Level], vars: &[Var], scope: Scope, table: Option<&str>, name: &str) -> Option<Place> {
    let mut at = Some(scope);
    while let Some(s) = at {
        let level = &levels[s.level];
        let own = |n: &str| level.names[..s.names].iter().rev().find(|v| v.0 == n).map(|v| v.1);
        match table {
            None if let Some(var) = own(name) => return Some(Place { var, field: None }),
            Some(t) => {
                if let Some(var) = own(t).filter(|v| vars[*v].kind.is_record()) {
                    return Some(Place { var, field: Some(name.into()) });
                }
                if level.label.as_deref() == Some(t)
                    && let Some(var) = own(name)
                {
                    return Some(Place { var, field: None });
                }
            }
            None => {}
        }
        at = level.parent;
    }
    None
}

/// Wyrażenie albo zapytanie z treści funkcji.
pub struct Snippet {
    pub id: usize,
    /// Wyrażenie jest zapisane jako `SELECT wyrażenie`, dokładnie jak w PostgreSQL. W `Box`, bo zagnieżdżone instrukcje
    /// powstają na stosie.
    pub parsed: Box<Parsed>,
    pub scope: Scope,
    /// Przypisanie do elementu tablicy: która zmienna i jakie indeksy.
    pub element: Option<Box<(Place, Vec<Subscript>)>>,
    ready: RwLock<Option<Arc<Ready>>>,
}

impl Snippet {
    pub fn new(id: usize, parsed: Parsed, scope: Scope) -> Snippet {
        Snippet { id, parsed: Box::new(parsed), scope, element: None, ready: RwLock::default() }
    }

    pub fn query(&self) -> &Select {
        match &self.parsed.stmt {
            Statement::Select(s) => s,
            _ => unreachable!("checked by the parser"),
        }
    }

    /// Samo wyrażenie, gdy fragment nie czyta tabel.
    pub fn expression(&self) -> Option<&Expr> {
        let s = self.query();
        let plain = s.with.is_empty()
            && s.set.is_none()
            && !s.distinct
            && s.from.is_none()
            && s.filter.is_none()
            && s.group.is_empty()
            && s.having.is_none()
            && s.order.is_empty()
            && s.limit.is_none()
            && s.offset.is_none();
        match s.items.as_slice() {
            [SelectItem::Expr { expr, .. }] if plain => Some(expr),
            _ => None,
        }
    }
}

pub struct Block {
    /// Numer, po którym znajduje blok `EXIT etykieta`.
    pub id: usize,
    pub declared: Vec<(usize, Option<Snippet>)>,
    pub body: Vec<Stmt>,
}

/// Dokąd trafia wiersz z `SELECT INTO` i z pętli po zapytaniu.
pub enum Target {
    Record(usize),
    List(Vec<Place>),
}

pub enum Stmt {
    Block(Block),
    Assign(Place, Snippet),
    /// `rekord := inny_rekord` (`None` = NULL)
    CopyRecord(usize, Option<usize>),
    /// Warunki z instrukcjami i ELSE.
    If(Vec<(Snippet, Vec<Stmt>)>, Vec<Stmt>),
    /// Z `operand` jego wartość trafia do ukrytej zmiennej, a warunki mają postać `zmienna IN (...)`.
    Case { operand: Option<(usize, Snippet)>, whens: Vec<(Snippet, Vec<Stmt>)>, otherwise: Option<Vec<Stmt>> },
    Loop(Box<Loop>),
    /// Wyjście z bloku lub pętli o tym numerze.
    Exit { id: usize, when: Option<Snippet> },
    Continue { id: usize, when: Option<Snippet> },
    /// `None` tylko w funkcji `RETURNS void`.
    Return(Option<Snippet>),
    /// `RETURN NEW` / `RETURN OLD` / `RETURN rekord` / `RETURN NULL` w funkcji wyzwalacza.
    ReturnRecord(Option<usize>),
    Raise(Box<Raise>),
    Assert(Snippet, Option<Snippet>),
    Perform(Snippet),
    Select { query: Snippet, into: Target, strict: bool },
    /// `INSERT`/`UPDATE`/`DELETE`/`MERGE` (albo `WITH` z nimi) z opcjonalnym `RETURNING ... INTO [STRICT]`.
    Dml { query: Snippet, into: Option<(Target, bool)> },
    /// SELECT bez INTO – błąd dopiero przy wykonaniu, jak w PostgreSQL.
    NoDestination,
    RowCount(Vec<Place>),
    Null,
}

pub struct Loop {
    pub id: usize,
    pub kind: LoopKind,
    pub body: Vec<Stmt>,
}

pub enum LoopKind {
    Forever,
    While(Snippet),
    Numbers { var: usize, from: Snippet, to: Snippet, by: Option<Snippet>, reverse: bool },
    Query(Target, Snippet),
    Array { target: Place, slice: usize, array: Snippet },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RaiseOption {
    Message,
    Detail,
    Hint,
    Code,
    /// `COLUMN`, `TABLE` i podobne: nasz błąd nie ma na nie miejsca.
    Other,
}

pub struct Raise {
    /// Poziom EXCEPTION przerywa funkcję; niższe na razie nigdzie nie trafiają.
    pub is_error: bool,
    /// Kod podany wprost: `RAISE division_by_zero`, `RAISE SQLSTATE '22012'`.
    pub condition: Option<(String, &'static str)>,
    /// Tekst pocięty w miejscach znaków `%`.
    pub format: Option<Vec<String>>,
    pub args: Vec<Snippet>,
    pub options: Vec<(RaiseOption, &'static str, Snippet)>,
}

// ---------------------------------------------------------------- zmienne w czasie wykonania

pub type Shape = Vec<(String, DataType)>;
type DmlRows = (Arc<Shape>, Vec<Vec<Value>>);

/// Metadane wyzwalacza przekazywane do `TG_*`.
pub struct TriggerMeta<'a> {
    pub name: &'a str,
    pub when: &'a str,
    pub level: &'a str,
    pub op: &'a str,
    pub table_id: u32,
    pub table_name: &'a str,
    pub args: &'a [String],
}

/// Typy zmiennych.
struct Layout(Vec<SlotType>);

#[derive(Clone)]
enum SlotType {
    Is(DataType),
    Row(Arc<Shape>),
    /// Typ zna dopiero przypisana wartość.
    Free,
}

impl Code {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        vars: Vec<Var>,
        levels: Vec<Level>,
        conflict: Conflict,
        snippets: usize,
        args: usize,
        void: bool,
        has_writes: bool,
        calls: Vec<String>,
        body: Block,
    ) -> Code {
        Code { vars, levels, conflict, snippets, args, void, has_writes, calls, body, layout: RwLock::default() }
    }

    /// Wyznacza typy zmiennych; błąd, gdy tabeli z `%TYPE` nie ma.
    fn layout(&self, session: &dyn Lookup) -> Result<Layout> {
        self.vars
            .iter()
            .map(|v| {
                Ok(match &v.kind {
                    Kind::Is(t) => SlotType::Is(*t),
                    Kind::Record | Kind::Computed => SlotType::Free,
                    Kind::Row(table) => SlotType::Row(Arc::new(columns_of(session, table)?)),
                    Kind::Column(table, column) => {
                        let found = columns_of(session, table)?.into_iter().find(|c| c.0 == column.text);
                        let msg = || format!("column \"{}\" of relation \"{}\" does not exist", column.text, table.text);
                        SlotType::Is(found.ok_or_else(|| sql_err_at("42703", msg(), column.pos))?.1)
                    }
                })
            })
            .collect::<Result<_>>()
            .map(Layout)
    }

    /// Sprawdza deklaracje przy tworzeniu funkcji.
    pub fn check(&self, session: &dyn Lookup) -> Result<()> {
        self.layout(session).map(drop)
    }
}

/// Kolumny tabeli albo widoku.
fn columns_of(session: &dyn Lookup, name: &Name) -> Result<Shape> {
    match session.table(name) {
        Ok(t) => Ok(t.columns.iter().map(|c| (c.name.clone(), c.ty)).collect()),
        Err(e) => match session.view(name)? {
            Some(v) => Ok(v.columns.iter().map(|c| (c.name.clone(), c.data_type)).collect()),
            None => Err(e),
        },
    }
}

enum Slot {
    Value(Value),
    /// Pola i wartości; `None` = RECORD, do którego nic jeszcze nie przypisano.
    Row(Option<Arc<Shape>>, Vec<Value>),
    Computed(DataType, Value),
}

/// Zmienna, której używa plan: numer i pole rekordu.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Ref(usize, Option<usize>);

/// Zaplanowany fragment.
struct Ready {
    key: PlanKey,
    /// Typ, do którego dopasowano literał bez typu.
    want: Option<DataType>,
    /// `$n` w planie → zmienna.
    refs: Vec<Ref>,
    /// Rekordy i wartości z `CASE` użyte w planie. Ich typ może się zmienić, a wtedy plan jest nieważny.
    shapes: Vec<(usize, Arc<Shape>)>,
    computed: Vec<(usize, DataType)>,
    /// Sekwencje użyte w planie – zapisujemy je dopiero po policzeniu fragmentu (`nextval`/`setval`).
    sequences: Vec<Arc<catalog::Sequence>>,
    plan: ReadyPlan,
}

enum ReadyPlan {
    Expression(Bound, DataType),
    Query(Arc<SelectPlan>, Arc<Shape>),
}

/// Nazwy widoczne w jednym fragmencie, gdy wiążemy go z typami.
struct Visible<'a> {
    run: &'a Frame<'a>,
    scope: Scope,
    refs: RefCell<Vec<Ref>>,
    shapes: RefCell<Vec<(usize, Arc<Shape>)>>,
    computed: RefCell<Vec<(usize, DataType)>>,
}

/// To, co o zmiennych wie wiązanie.
#[derive(Clone, Copy)]
struct Frame<'a> {
    code: &'a Code,
    layout: &'a Layout,
    slots: &'a [Slot],
}

impl Frame<'_> {
    fn scalar(&self, var: usize) -> DataType {
        match (&self.slots[var], &self.layout.0[var]) {
            (Slot::Computed(t, _), _) => *t,
            (_, SlotType::Is(t)) => *t,
            _ => DataType::Text,
        }
    }
}

impl Visible<'_> {
    fn bind(&self, p: &Place) -> Result<Typed> {
        let (slot, ty) = match (&self.run.slots[p.var], &p.field) {
            (Slot::Row(shape, _), Some(f)) => {
                let (shape, i) = field(&self.run.code.vars[p.var].name, shape.as_ref(), f)?;
                self.shapes.borrow_mut().push((p.var, shape.clone()));
                (Ref(p.var, Some(i)), shape[i].1)
            }
            (Slot::Row(..), None) => {
                let name = &self.run.code.vars[p.var].name;
                return Err(sql_err("0A000", format!("using the whole row of record \"{name}\" in an expression is not supported yet")));
            }
            (Slot::Computed(t, _), _) => {
                self.computed.borrow_mut().push((p.var, *t));
                (Ref(p.var, None), *t)
            }
            (Slot::Value(_), _) => (Ref(p.var, None), self.run.scalar(p.var)),
        };
        let mut refs = self.refs.borrow_mut();
        let i = refs.iter().position(|r| *r == slot).unwrap_or_else(|| {
            refs.push(slot);
            refs.len() - 1
        });
        Ok((Bound::Param(i), Ty::Is(ty), Derivation::for_ty(Ty::Is(ty))))
    }
}

fn field<'s>(name: &str, shape: Option<&'s Arc<Shape>>, field: &str) -> Result<(&'s Arc<Shape>, usize)> {
    let shape = shape.ok_or_else(|| {
        sql_err("55000", format!("record \"{name}\" is not assigned yet")).with_detail("The tuple structure of a not-yet-assigned record is indeterminate.")
    })?;
    let i = shape.iter().position(|c| c.0 == field).ok_or_else(|| sql_err("42703", format!("record \"{name}\" has no field \"{field}\"")))?;
    Ok((shape, i))
}

impl Names for Visible<'_> {
    fn param(&self, i: usize) -> Result<Typed> {
        if i >= self.run.code.args {
            return Err(sql_err("42P02", format!("there is no parameter ${}", i + 1)));
        }
        self.bind(&Place { var: i, field: None })
    }

    fn find(&self, table: Option<&Name>, name: &Name) -> Result<Option<Typed>> {
        let code = self.run.code;
        lookup(&code.levels, &code.vars, self.scope, table.map(|t| t.text.as_str()), &name.text).map(|p| self.bind(&p)).transpose()
    }

    fn conflict(&self) -> Conflict {
        self.run.code.conflict
    }
}

/// Nazwy PL/pgSQL jako stałe wartości (dla instrukcji DML wykonywanych przez `exec::execute_in_fn`).
struct LivePlNames<'a> {
    run: Frame<'a>,
    scope: Scope,
}

impl LivePlNames<'_> {
    fn value_of(&self, p: &Place) -> Result<Typed> {
        let (val, ty) = match (&self.run.slots[p.var], &p.field) {
            (Slot::Row(shape, values), Some(f)) => {
                let (shape, i) = field(&self.run.code.vars[p.var].name, shape.as_ref(), f)?;
                (values.get(i).cloned().unwrap_or(Value::Null), shape[i].1)
            }
            (Slot::Row(..), None) => {
                let name = &self.run.code.vars[p.var].name;
                return Err(sql_err("0A000", format!("using the whole row of record \"{name}\" in an expression is not supported yet")));
            }
            (Slot::Computed(t, v), _) => (v.clone(), *t),
            (Slot::Value(v), _) => (v.clone(), self.run.scalar(p.var)),
        };
        Ok((Bound::Const(val), Ty::Is(ty), Derivation::for_ty(Ty::Is(ty))))
    }
}

impl Names for LivePlNames<'_> {
    fn param(&self, i: usize) -> Result<Typed> {
        if i >= self.run.code.args {
            return Err(sql_err("42P02", format!("there is no parameter ${}", i + 1)));
        }
        self.value_of(&Place { var: i, field: None })
    }

    fn find(&self, table: Option<&Name>, name: &Name) -> Result<Option<Typed>> {
        let code = self.run.code;
        lookup(&code.levels, &code.vars, self.scope, table.map(|t| t.text.as_str()), &name.text)
            .map(|p| self.value_of(&p))
            .transpose()
    }

    fn conflict(&self) -> Conflict {
        self.run.code.conflict
    }
}

// ---------------------------------------------------------------- wykonanie

/// Co dalej po instrukcji.
enum Flow {
    Next,
    Exit(usize),
    Continue(usize),
    Return(Value),
    ReturnRow(Option<Vec<Value>>),
}

struct Run<'a> {
    f: &'a Function,
    code: &'a Code,
    host: &'a Host<'a>,
    layout: Arc<Layout>,
    slots: Vec<Slot>,
    cx: Cx<'a>,
    now: OnceCell<i64>,
    base: usize,
    version: u64,
    /// Plany użyte już w tym wywołaniu: pętla nie sięga przy każdym obrocie do pamięci wspólnej dla wątków.
    ready: Vec<Option<Arc<Ready>>>,
    row_count: u64,
    /// Kształt wiersza tabeli wyzwalacza (do weryfikacji `RETURN`).
    target_shape: Option<&'a Arc<Shape>>,
}

/// Wykonuje funkcję; `base` jak w [`Host::base`].
#[allow(clippy::too_many_arguments)]
pub fn call(host: &Host, source: &mut dyn PageRead, settings: &Settings, f: &Function, code: &Code, args: Vec<Value>, now: i64, base: usize) -> Result<Value> {
    let version = source.header().schema_version;
    let layout = layout(host, source, code, version)?;
    let mut slots: Vec<Slot> = args.into_iter().map(Slot::Value).collect();
    slots.push(Slot::Value(Value::Boolean(false))); // FOUND
    slots.extend(layout.0[slots.len()..].iter().map(|_| Slot::Value(Value::Null)));
    let cx = Cx::new(Source::Borrowed(source)).with_settings(settings).with_host(host.nested(now, base, false));
    let ready = std::iter::repeat_with(|| None).take(code.snippets).collect();
    let mut run = Run { f, code, host, layout, slots, cx, now: OnceCell::from(now), base, version, ready, row_count: 0, target_shape: None };
    match run.block(&code.body)? {
        Flow::Return(v) => Ok(v),
        _ if code.void => Ok(Value::Text(String::new())),
        _ => Err(sql_err("2F005", "control reached end of function without RETURN")),
    }
}

/// Wykonuje funkcję wyzwalacza; `Ok(None)` = `RETURN NULL` (pomiń wiersz).
#[allow(clippy::too_many_arguments)]
pub fn call_trigger(
    host: &Host,
    source: &mut dyn PageRead,
    settings: &Settings,
    f: &Function,
    code: &Code,
    table_shape: &Arc<Shape>,
    meta: TriggerMeta<'_>,
    old: Option<&[Value]>,
    new: Option<&[Value]>,
    now: i64,
    base: usize,
) -> Result<Option<Vec<Value>>> {
    let version = source.header().schema_version;
    let layout = layout(host, source, code, version)?;
    let mut slots: Vec<Slot> = Vec::with_capacity(layout.0.len());
    slots.push(Slot::Value(Value::Boolean(false))); // FOUND
    // kolejność zgodna z `parser::plpgsql::parse`
    slots.push(match new {
        Some(r) => Slot::Row(Some(table_shape.clone()), r.to_vec()),
        None => Slot::Row(None, Vec::new()),
    });
    slots.push(match old {
        Some(r) => Slot::Row(Some(table_shape.clone()), r.to_vec()),
        None => Slot::Row(None, Vec::new()),
    });
    slots.push(Slot::Value(Value::Text(meta.name.to_string())));
    slots.push(Slot::Value(Value::Text(meta.when.to_string())));
    slots.push(Slot::Value(Value::Text(meta.level.to_string())));
    slots.push(Slot::Value(Value::Text(meta.op.to_string())));
    slots.push(Slot::Value(Value::Integer(meta.table_id as i32)));
    slots.push(Slot::Value(Value::Text(meta.table_name.to_string())));
    slots.push(Slot::Value(Value::Text(meta.table_name.to_string())));
    slots.push(Slot::Value(Value::Text("public".to_string())));
    slots.push(Slot::Value(Value::Integer(meta.args.len() as i32)));
    let argv = if meta.args.is_empty() {
        Value::Null
    } else {
        let items = meta.args.iter().cloned().map(Value::Text).collect();
        let len = u32::try_from(meta.args.len()).map_err(|_| sql_err("54000", "too many trigger arguments"))?;
        Value::Array(Box::new(Array::with_dims(DataType::Text, vec![Dimension { len, lower: 0 }], items)?))
    };
    slots.push(Slot::Value(argv));
    slots.extend(layout.0[slots.len()..].iter().map(|_| Slot::Value(Value::Null)));
    let cx = Cx::new(Source::Borrowed(source)).with_settings(settings).with_host(host.nested(now, base, false));
    let ready = std::iter::repeat_with(|| None).take(code.snippets).collect();
    let mut run = Run { f, code, host, layout, slots, cx, now: OnceCell::from(now), base, version, ready, row_count: 0, target_shape: Some(table_shape) };
    match run.block(&code.body)? {
        Flow::ReturnRow(row) => Ok(row),
        _ => Err(sql_err("2F005", "control reached end of trigger procedure without RETURN")),
    }
}

#[inline(never)]
fn layout(host: &Host, source: &mut dyn PageRead, code: &Code, version: u64) -> Result<Arc<Layout>> {
    if !host.private
        && let Some((v, l)) = &*code.layout.read().unwrap_or_else(PoisonError::into_inner)
        && *v == version
    {
        return Ok(l.clone());
    }
    let layout = Arc::new(code.layout(&Session::new(source, &host.shared.objects, host.private, false))?);
    if !host.private {
        *code.layout.write().unwrap_or_else(PoisonError::into_inner) = Some((version, layout.clone()));
    }
    Ok(layout)
}

/// Wartość w typie zmiennej: rzutowanie jak przy INSERT, a gdy go nie ma, przez tekst (`'5'::text` do `integer`), jak w PostgreSQL.
fn convert(v: Value, to: DataType) -> Result<Value> {
    match v.data_type() {
        None => Ok(v),
        Some(from) if from == to => Ok(v),
        Some(from) if can_cast(from, to, false) => cast(v, to, false),
        Some(_) => cast(Value::Text(piece(&v)), to, true),
    }
}

impl Run<'_> {
    // ------------------------------------------------------------ zmienne

    fn get(&self, r: &Ref) -> Value {
        match (&self.slots[r.0], r.1) {
            (Slot::Value(v) | Slot::Computed(_, v), _) => v.clone(),
            (Slot::Row(_, values), Some(i)) => values.get(i).cloned().unwrap_or(Value::Null),
            (Slot::Row(..), None) => Value::Null,
        }
    }

    /// Typ miejsca, do którego przypisujemy.
    fn type_of(&self, p: &Place) -> Result<DataType> {
        match (&self.slots[p.var], &p.field) {
            (Slot::Row(shape, _), Some(f)) => field(&self.code.vars[p.var].name, shape.as_ref(), f).map(|(s, i)| s[i].1),
            _ => Ok(self.frame().scalar(p.var)),
        }
    }

    fn set(&mut self, p: &Place, v: Value) -> Result<()> {
        let v = convert(v, self.type_of(p)?)?;
        let var = &self.code.vars[p.var];
        if var.not_null && v.is_null() {
            return Err(sql_err("22004", format!("null value cannot be assigned to variable \"{}\" declared NOT NULL", var.name)));
        }
        match (&mut self.slots[p.var], &p.field) {
            (Slot::Row(shape, values), Some(f)) => {
                let i = field(&var.name, shape.as_ref(), f)?.1;
                values[i] = v;
            }
            (slot, _) => *slot = Slot::Value(v),
        }
        Ok(())
    }

    /// Wiersz do rekordu; `None` = same NULL-e.
    fn set_row(&mut self, var: usize, shape: &Arc<Shape>, row: Option<Vec<Value>>) -> Result<()> {
        let mut row = row.unwrap_or_default();
        if let SlotType::Row(own) = &self.layout.0[var] {
            let own = own.clone();
            row.resize(own.len(), Value::Null);
            let row = row.into_iter().zip(own.iter()).map(|(v, c)| convert(v, c.1)).collect::<Result<_>>()?;
            self.slots[var] = Slot::Row(Some(own), row);
        } else {
            row.resize(shape.len(), Value::Null);
            self.slots[var] = Slot::Row(Some(shape.clone()), row);
        }
        Ok(())
    }

    /// Wiersz wyniku do zmiennych; jak w PostgreSQL nadmiar kolumn jest pomijany, a brakujące to NULL.
    fn store(&mut self, target: &Target, shape: &Arc<Shape>, row: Option<Vec<Value>>) -> Result<()> {
        match target {
            Target::Record(var) => self.set_row(*var, shape, row),
            Target::List(list) => {
                let mut row = row.unwrap_or_default().into_iter();
                list.iter().try_for_each(|p| self.set(p, row.next().unwrap_or(Value::Null)))
            }
        }
    }

    fn set_found(&mut self, found: bool) {
        self.slots[self.code.args] = Slot::Value(Value::Boolean(found));
    }

    fn frame(&self) -> Frame<'_> {
        Frame { code: self.code, layout: &self.layout, slots: &self.slots }
    }

    // ------------------------------------------------------------ plany

    /// Czy plan pasuje do obecnych typów zmiennych?
    fn fits(&self, r: &Ready, want: Option<DataType>) -> bool {
        r.want == want
            && r.shapes.iter().all(|(var, s)| matches!(&self.slots[*var], Slot::Row(Some(own), _) if Arc::ptr_eq(own, s) || own == s))
            && r.computed.iter().all(|(var, t)| matches!(&self.slots[*var], Slot::Computed(own, _) if own == t))
    }

    /// Plan fragmentu; po użyciu oddaj go przez [`Run::keep`].
    fn prepare(&mut self, s: &Snippet, want: Option<DataType>, rows: bool) -> Result<Arc<Ready>> {
        if let Some(r) = self.ready[s.id].take()
            && self.fits(&r, want)
        {
            return Ok(r);
        }
        self.prepare_shared(s, want, rows)
    }

    #[inline(never)]
    fn prepare_shared(&mut self, s: &Snippet, want: Option<DataType>, rows: bool) -> Result<Arc<Ready>> {
        let shared = s.parsed.reusable && !self.host.private;
        if shared
            && let Some(r) = &*s.ready.read().unwrap_or_else(PoisonError::into_inner)
            && r.key.fits(self.version, &self.cx.settings.zone, &[])
            && self.fits(r, want)
        {
            return Ok(r.clone());
        }
        let (ready, volatile) = self.plan(s, want, rows)?;
        let ready = Arc::new(ready);
        if shared && !volatile {
            *s.ready.write().unwrap_or_else(PoisonError::into_inner) = Some(ready.clone());
        }
        Ok(ready)
    }

    fn keep(&mut self, s: &Snippet, r: Arc<Ready>) {
        if s.parsed.reusable {
            self.ready[s.id] = Some(r);
        }
    }

    #[inline(never)]
    fn plan(&self, s: &Snippet, want: Option<DataType>, rows: bool) -> Result<(Ready, bool)> {
        let frame = self.frame();
        let names = Visible { run: &frame, scope: s.scope, refs: RefCell::default(), shapes: RefCell::default(), computed: RefCell::default() };
        let mut source = self.cx.source.borrow_mut();
        let has_seq = s.parsed.sequences;
        if has_seq {
            if self.host.read_only_fn {
                return Err(sql_err("0A000", "sequence functions are not allowed in a non-volatile function"));
            }
            if !source.is_writable() {
                return Err(sql_err("25006", "cannot execute nextval() in a read-only transaction"));
            }
        }
        let session = Session::new(&mut *source, &self.host.shared.objects, self.host.private, has_seq);
        let env = Env {
            shared: self.host.shared,
            params: &[],
            now: &self.now,
            private: self.host.private,
            settings: &self.cx.settings,
            ctes: None,
            changes: None,
            deferred: self.host.deferred,
            vars: None,
        };
        let expression = if rows { None } else { s.expression().and_then(|e| self.bind(s, e, want, &names, &session).transpose()) };
        let plan = match expression {
            Some(Ok((e, t))) => ReadyPlan::Expression(e, t),
            // agregat i podobne rzeczy umie tylko pełne zapytanie; jeśli i ono nie, błąd jest dokładniejszy
            Some(Err(_)) | None if s.element.is_none() => {
                names.refs.take();
                names.shapes.take();
                names.computed.take();
                let (plan, columns) = plan::select(Context { vars: Some(&names), ..env.context(&session) }, s.query(), &[])?;
                let shape = columns.into_iter().map(|c: ColumnInfo| (c.name, c.data_type)).collect();
                ReadyPlan::Query(Arc::new(plan), Arc::new(shape))
            }
            Some(Err(e)) => return Err(e),
            None => return Err(sql_err("0A000", "assigning the result of a query to an array element is not supported yet; put the query in parentheses")),
        };
        let volatile = session.volatile() || has_seq;
        let sequences = if has_seq { session.into_used() } else { Vec::new() };
        let key = PlanKey::new(self.version, &self.cx.settings.zone, &[]);
        let ready = Ready { key, want, refs: names.refs.into_inner(), shapes: names.shapes.into_inner(), computed: names.computed.into_inner(), sequences, plan };
        Ok((ready, volatile))
    }

    fn save_seqs(&self, seqs: &[Arc<catalog::Sequence>]) -> Result<()> {
        if seqs.is_empty() {
            return Ok(());
        }
        self.cx.source.borrow_mut().write_with(&mut |w| seqs.iter().try_for_each(|sq| catalog::save_sequence(w, sq)))?;
        Ok(())
    }

    /// Wiąże samo wyrażenie, bez planu zapytania.
    fn bind(&self, s: &Snippet, e: &Expr, want: Option<DataType>, names: &Visible, session: &Session) -> Result<Option<(Bound, DataType)>> {
        let b = Binder { vars: Some(names), ..Binder::plain(&[], &self.now, Some(session)) };
        if let Some((place, subs)) = s.element.as_deref() {
            let ty = self.type_of(place)?;
            let Some(elem) = ty.element() else {
                return Err(sql_err("42804", format!("cannot subscript type {} because it does not support subscripting", ty.base_name())));
            };
            let (parts, bounds) = b.subscripts(subs, true)?;
            let to = if parts.iter().any(|p| matches!(p, Part::Slice { .. })) { ty } else { elem };
            let (value, from, _) = coerce(b.bind(e)?, to)?;
            if let Ty::Is(from) = from
                && !can_cast(from, to, false)
            {
                return Err(sql_err("42804", format!("subscripted assignment to \"{}\" requires type {} but expression is of type {}", self.code.vars[place.var].name, to.base_name(), from.base_name())));
            }
            let value = Bound::Cast { expr: Box::new(value), to, explicit: false };
            return Ok(Some((arrayfn::assign(names.bind(place)?.0, parts, bounds, value, ty).0, ty)));
        }
        let bound = b.bind(e)?;
        let bound = match want {
            Some(t) => coerce(bound, t)?,
            None => bound,
        };
        expr::output(bound).map(Some)
    }

    // ------------------------------------------------------------ wyrażenia i zapytania

    /// Wartość wyrażenia i jej typ.
    fn eval(&mut self, s: &Snippet, want: Option<DataType>) -> Result<(Value, DataType)> {
        let r = self.prepare(s, want, false)?;
        let params: Vec<Value> = r.refs.iter().map(|x| self.get(x)).collect();
        self.cx.start(params);
        let out = match &r.plan {
            ReadyPlan::Expression(e, t) => (expr::eval(e, &[], Some(&self.cx))?.into_owned(), *t),
            ReadyPlan::Query(plan, shape) => self.single(plan, shape)?,
        };
        self.save_seqs(&r.sequences)?;
        self.keep(s, r);
        Ok(out)
    }

    /// Wyrażenie, które trzeba było policzyć jak zapytanie.
    #[inline(never)]
    fn single(&self, plan: &Arc<SelectPlan>, shape: &Arc<Shape>) -> Result<(Value, DataType)> {
        let [(_, ty)] = shape.as_slice() else {
            return Err(sql_err("42601", format!("query returned {} columns", shape.len())));
        };
        let mut query = Query::new(plan.clone());
        let Some(row) = query.next(&self.cx)? else { return Ok((Value::Null, *ty)) };
        if query.next(&self.cx)?.is_some() {
            return Err(sql_err("21000", "query returned more than one row"));
        }
        Ok((row.into_iter().next().unwrap_or(Value::Null), *ty))
    }

    /// Warunek; NULL to fałsz.
    fn test(&mut self, s: &Snippet) -> Result<bool> {
        let (v, _) = self.eval(s, Some(DataType::Boolean))?;
        Ok(convert(v, DataType::Boolean)? == Value::Boolean(true))
    }

    /// Zaczyna zapytanie; wiersze daje [`Query::next`] z `self.cx`. Zwraca też użyte sekwencje do zapisania po wykonaniu.
    fn open(&mut self, s: &Snippet) -> Result<(Query, Arc<Shape>, Vec<Arc<catalog::Sequence>>)> {
        let r = self.prepare(s, None, true)?;
        let params = r.refs.iter().map(|x| self.get(x)).collect();
        let seqs = if r.sequences.is_empty() { Vec::new() } else { r.sequences.clone() };
        let ReadyPlan::Query(plan, shape) = &r.plan else { unreachable!("prepared as a query") };
        let out = (Query::new(plan.clone()), shape.clone(), seqs);
        self.cx.start(params);
        self.keep(s, r);
        Ok(out)
    }

    // ------------------------------------------------------------ instrukcje

    fn block(&mut self, b: &Block) -> Result<Flow> {
        for (var, default) in &b.declared {
            self.declare(*var, default.as_ref())?;
        }
        Ok(match self.list(&b.body)? {
            Flow::Exit(id) if id == b.id => Flow::Next,
            flow => flow,
        })
    }

    /// Wartość początkowa zmiennej, nadawana przy każdym wejściu do bloku.
    #[inline(never)]
    fn declare(&mut self, var: usize, default: Option<&Snippet>) -> Result<()> {
        self.slots[var] = match &self.layout.0[var] {
            SlotType::Row(shape) => Slot::Row(Some(shape.clone()), vec![Value::Null; shape.len()]),
            SlotType::Free => Slot::Row(None, Vec::new()),
            SlotType::Is(_) => Slot::Value(Value::Null),
        };
        match default {
            Some(s) => self.assign(&Place { var, field: None }, s),
            None => Ok(()),
        }
    }

    #[inline(never)]
    fn assign(&mut self, p: &Place, s: &Snippet) -> Result<()> {
        let want = self.type_of(p)?;
        let (v, _) = self.eval(s, Some(want))?;
        self.set(p, v)
    }

    fn list(&mut self, list: &[Stmt]) -> Result<Flow> {
        check_stack(self.base)?;
        for s in list {
            interrupt::check()?;
            let flow = match s {
                Stmt::Assign(p, value) => self.assign(p, value).map(|()| Flow::Next),
                Stmt::If(branches, otherwise) => self.branch(branches, otherwise),
                Stmt::Loop(l) => self.repeat(l),
                Stmt::Block(b) => self.block(b),
                Stmt::Exit { id, when } => self.jump(when.as_ref(), Flow::Exit(*id)),
                Stmt::Continue { id, when } => self.jump(when.as_ref(), Flow::Continue(*id)),
                Stmt::Return(value) => self.result(value.as_ref()),
                Stmt::ReturnRecord(var) => self.return_record(*var),
                s => self.other(s),
            }?;
            if !matches!(flow, Flow::Next) {
                return Ok(flow);
            }
        }
        Ok(Flow::Next)
    }

    fn branch(&mut self, branches: &[(Snippet, Vec<Stmt>)], otherwise: &[Stmt]) -> Result<Flow> {
        for (when, then) in branches {
            if self.test(when)? {
                return self.list(then);
            }
        }
        self.list(otherwise)
    }

    fn jump(&mut self, when: Option<&Snippet>, flow: Flow) -> Result<Flow> {
        Ok(if when.map_or(Ok(true), |w| self.test(w))? { flow } else { Flow::Next })
    }

    fn result(&mut self, value: Option<&Snippet>) -> Result<Flow> {
        let Some(s) = value else { return Ok(Flow::Return(Value::Text(String::new()))) };
        let (v, _) = self.eval(s, Some(self.f.returns))?;
        convert(v, self.f.returns).map(Flow::Return)
    }

    fn return_record(&mut self, var: Option<usize>) -> Result<Flow> {
        let Some(var) = var else { return Ok(Flow::ReturnRow(None)) };
        let Some(target) = self.target_shape else {
            return Err(sql_err("42804", "RETURN record is only supported in trigger functions"));
        };
        match &self.slots[var] {
            Slot::Row(None, _) => Ok(Flow::ReturnRow(None)),
            Slot::Row(Some(shape), values) => {
                if Arc::ptr_eq(shape, target) {
                    return Ok(Flow::ReturnRow(Some(values.clone())));
                }
                if values.len() != target.len() {
                    return Err(sql_err("42804", "returned row structure does not match the structure of the triggering table"));
                }
                let converted = values.iter().zip(target.iter()).map(|(v, c)| convert(v.clone(), c.1)).collect::<Result<Vec<_>>>()?;
                Ok(Flow::ReturnRow(Some(converted)))
            }
            _ => Err(sql_err("42804", "RETURN in a trigger function must return a record variable or NULL")),
        }
    }

    /// Rzadsze instrukcje, osobno, żeby nie powiększały ramki stosu [`Run::list`].
    #[inline(never)]
    fn other(&mut self, s: &Stmt) -> Result<Flow> {
        match s {
            Stmt::Case { operand, whens, otherwise } => {
                if let Some((var, s)) = operand {
                    let (v, ty) = self.eval(s, None)?;
                    self.slots[*var] = Slot::Computed(ty, v);
                }
                for (when, then) in whens {
                    if self.test(when)? {
                        return self.list(then);
                    }
                }
                return match otherwise {
                    Some(list) => self.list(list),
                    None => Err(sql_err("20000", "case not found").with_hint("CASE statement is missing ELSE part.")),
                };
            }
            Stmt::CopyRecord(to, from) => match from.map(|f| &self.slots[f]) {
                Some(Slot::Row(Some(shape), row)) => {
                    let (shape, row) = (shape.clone(), row.clone());
                    self.set_row(*to, &shape, Some(row))?;
                }
                _ => self.declare(*to, None)?,
            },
            Stmt::Raise(r) => self.raise(r)?,
            Stmt::Assert(condition, message) => self.assert(condition, message.as_ref())?,
            Stmt::Perform(s) => {
                if is_dml_snippet(s) {
                    let (count, rows) = self.exec_dml(s)?;
                    let n = rows.map_or(count, |(_, r)| r.len() as u64);
                    self.row_count = n;
                    self.set_found(n > 0);
                } else {
                    let (mut query, _, seqs) = self.open(s)?;
                    let mut rows = 0;
                    while query.next(&self.cx)?.is_some() {
                        rows += 1;
                    }
                    self.save_seqs(&seqs)?;
                    self.row_count = rows;
                    self.set_found(rows > 0);
                }
            }
            Stmt::Select { query, into, strict } => self.select(query, into, *strict)?,
            Stmt::Dml { query, into } => self.dml(query, into.as_ref())?,
            Stmt::NoDestination => {
                return Err(sql_err("42601", "query has no destination for result data")
                    .with_hint("If you want to discard the results of a SELECT, use PERFORM instead."));
            }
            Stmt::RowCount(places) => {
                let n = i64::try_from(self.row_count).unwrap_or(i64::MAX);
                places.iter().try_for_each(|p| self.set(p, Value::BigInt(n)))?;
            }
            _ => {} // NULL; resztę obsługuje `list`
        }
        Ok(Flow::Next)
    }

    fn exec_dml(&mut self, s: &Snippet) -> Result<(u64, Option<DmlRows>)> {
        let verb = match &s.parsed.stmt {
            Statement::Insert(_) => "INSERT",
            Statement::Update(_) => "UPDATE",
            Statement::Delete { .. } => "DELETE",
            Statement::Merge(_) => "MERGE",
            _ => "WITH",
        };
        if self.host.read_only_fn {
            return Err(sql_err("0A000", format!("{verb} is not allowed in a non-volatile function")));
        }
        let live = LivePlNames { run: self.frame(), scope: s.scope };
        let mut count = 0u64;
        let mut returned = None;
        let mut source = self.cx.source.borrow_mut();
        let wrote = source.write_with(&mut |w| {
            let env = Env {
                shared: self.host.shared,
                params: &[],
                now: &self.now,
                private: w.schema_changed(),
                settings: &self.cx.settings,
                ctes: None,
                changes: None,
                deferred: self.host.deferred,
                vars: Some(&live),
            };
            let out = exec::execute_in_fn(w, env, &s.parsed)?;
            count = out.count;
            if let Some(rows) = out.rows {
                let shape: Arc<Shape> = Arc::new(rows.columns().iter().map(|c| (c.name.clone(), c.data_type)).collect());
                let list: Vec<Vec<Value>> = rows.map(|r| r.map(|row| row.into_values())).collect::<Result<_>>()?;
                returned = Some((shape, list));
            }
            Ok(())
        })?;
        if !wrote {
            return Err(sql_err("25006", format!("cannot execute {verb} in a read-only transaction")));
        }
        Ok((count, returned))
    }

    fn dml(&mut self, s: &Snippet, into: Option<&(Target, bool)>) -> Result<()> {
        let (count, returned) = self.exec_dml(s)?;
        match (into, returned) {
            (Some((target, strict)), Some((shape, list))) => {
                if *strict && list.is_empty() {
                    return Err(sql_err("P0002", "query returned no rows"));
                }
                if *strict && list.len() > 1 {
                    return Err(sql_err("P0003", "query returned more than one row").with_hint("Make sure the query returns a single row, or use LIMIT 1."));
                }
                self.row_count = count;
                self.set_found(!list.is_empty());
                self.store(target, &shape, list.into_iter().next())
            }
            (Some(_), None) | (None, Some(_)) => Err(sql_err("42601", "query has no destination for result data")),
            (None, None) => {
                self.row_count = count;
                self.set_found(count > 0);
                Ok(())
            }
        }
    }

    fn select(&mut self, s: &Snippet, into: &Target, strict: bool) -> Result<()> {
        if is_dml_snippet(s) {
            let (_, returned) = self.exec_dml(s)?;
            let Some((shape, list)) = returned else {
                return Err(sql_err("42601", "query has no destination for result data"));
            };
            if strict && list.is_empty() {
                return Err(sql_err("P0002", "query returned no rows"));
            }
            if strict && list.len() > 1 {
                return Err(sql_err("P0003", "query returned more than one row").with_hint("Make sure the query returns a single row, or use LIMIT 1."));
            }
            self.row_count = u64::from(!list.is_empty());
            self.set_found(!list.is_empty());
            return self.store(into, &shape, list.into_iter().next());
        }
        let (mut query, shape, seqs) = self.open(s)?;
        let row = query.next(&self.cx)?;
        if strict && row.is_none() {
            self.save_seqs(&seqs)?;
            return Err(sql_err("P0002", "query returned no rows"));
        }
        if strict && query.next(&self.cx)?.is_some() {
            self.save_seqs(&seqs)?;
            return Err(sql_err("P0003", "query returned more than one row").with_hint("Make sure the query returns a single row, or use LIMIT 1."));
        }
        self.save_seqs(&seqs)?;
        self.row_count = u64::from(row.is_some());
        self.set_found(row.is_some());
        self.store(into, &shape, row)
    }

    #[inline(never)]
    fn assert(&mut self, condition: &Snippet, message: Option<&Snippet>) -> Result<()> {
        if self.test(condition)? {
            return Ok(());
        }
        let text = match message {
            Some(m) => self.eval(m, Some(DataType::Text))?.0,
            None => Value::Null,
        };
        Err(sql_err("P0004", if text.is_null() { "assertion failed".into() } else { piece(&text) }))
    }

    #[inline(never)]
    fn raise(&mut self, r: &Raise) -> Result<()> {
        let mut code = r.condition.as_ref().map(|c| c.1);
        let mut shown = r.condition.as_ref().map(|c| c.0.clone());
        let (mut message, mut detail, mut hint) = (None, None, None);
        if let Some(parts) = &r.format {
            let mut text = parts[0].clone();
            for (arg, part) in r.args.iter().zip(&parts[1..]) {
                let v = self.eval(arg, None)?.0;
                text.push_str(&if v.is_null() { "<NULL>".into() } else { piece(&v) });
                text.push_str(part);
            }
            message = Some(text);
        }
        for (option, name, value) in &r.options {
            let v = self.eval(value, Some(DataType::Text))?.0;
            if v.is_null() {
                return Err(sql_err("22004", "RAISE statement option cannot be null"));
            }
            let v = piece(&v);
            let place = match option {
                RaiseOption::Message => &mut message,
                RaiseOption::Detail => &mut detail,
                RaiseOption::Hint => &mut hint,
                RaiseOption::Code => {
                    if code.is_some() {
                        return Err(given_twice(name));
                    }
                    code = Some(match conditions::is_code(&v) {
                        true => conditions::intern(&v),
                        false => conditions::code_of(&v).ok_or_else(|| sql_err("42704", format!("unrecognized exception condition \"{v}\"")))?,
                    });
                    shown = Some(v);
                    continue;
                }
                RaiseOption::Other => continue,
            };
            if place.replace(v).is_some() {
                return Err(given_twice(name));
            }
        }
        if !r.is_error {
            return Ok(());
        }
        let code = code.unwrap_or(conditions::RAISE_EXCEPTION);
        let mut e = SqlError::new(code, message.or(shown).unwrap_or_else(|| code.into()));
        (e.detail, e.hint) = (detail, hint);
        Err(Error::Sql(Box::new(e)))
    }

    // ------------------------------------------------------------ pętle

    /// Treść pętli; `None` = następny obrót.
    fn turn(&mut self, l: &Loop) -> Result<Option<Flow>> {
        Ok(match self.list(&l.body)? {
            Flow::Next => None,
            Flow::Continue(id) if id == l.id => None,
            Flow::Exit(id) if id == l.id => Some(Flow::Next),
            flow => Some(flow),
        })
    }

    fn repeat(&mut self, l: &Loop) -> Result<Flow> {
        match &l.kind {
            LoopKind::Forever => loop {
                interrupt::check()?; // treść może być pusta
                if let Some(flow) = self.turn(l)? {
                    return Ok(flow);
                }
            },
            LoopKind::While(condition) => {
                while self.test(condition)? {
                    interrupt::check()?;
                    if let Some(flow) = self.turn(l)? {
                        return Ok(flow);
                    }
                }
                Ok(Flow::Next)
            }
            LoopKind::Numbers { var, from, to, by, reverse } => self.numbers(l, *var, [Some(from), Some(to), by.as_ref()], *reverse),
            LoopKind::Query(target, s) => self.rows(l, target, s),
            LoopKind::Array { target, slice, array } => self.array(l, target, *slice, array),
        }
    }

    #[inline(never)]
    fn numbers(&mut self, l: &Loop, var: usize, bounds: [Option<&Snippet>; 3], reverse: bool) -> Result<Flow> {
        let mut values = [0, 0, 1];
        for ((s, value), what) in bounds.into_iter().zip(&mut values).zip(["lower bound", "upper bound", "BY value"]) {
            let Some(s) = s else { continue };
            let v = self.eval(s, Some(DataType::Integer))?.0;
            let Value::Integer(n) = convert(v, DataType::Integer)? else {
                return Err(sql_err("22004", format!("{what} of FOR loop cannot be null")));
            };
            *value = n;
        }
        let [from, to, by] = values;
        if by <= 0 {
            return Err(sql_err("22023", "BY value of FOR loop must be greater than zero"));
        }
        let (mut i, mut found) = (from, false);
        let mut out = Flow::Next;
        while if reverse { i >= to } else { i <= to } {
            interrupt::check()?;
            found = true;
            self.slots[var] = Slot::Value(Value::Integer(i));
            if let Some(flow) = self.turn(l)? {
                out = flow;
                break;
            }
            let Some(next) = (if reverse { i.checked_sub(by) } else { i.checked_add(by) }) else { break };
            i = next;
        }
        self.set_found(found);
        Ok(out)
    }

    #[inline(never)]
    fn rows(&mut self, l: &Loop, target: &Target, s: &Snippet) -> Result<Flow> {
        let buffered: Option<(Arc<Shape>, Vec<Vec<Value>>)> = if is_dml_snippet(s) {
            let (_, returned) = self.exec_dml(s)?;
            Some(returned.ok_or_else(|| sql_err("42601", "query does not return rows"))?)
        } else if self.code.has_writes && self.cx.source.borrow().is_writable() {
            let (mut query, shape, seqs) = self.open(s)?;
            let mut list = Vec::new();
            while let Some(row) = query.next(&self.cx)? {
                list.push(row);
            }
            self.save_seqs(&seqs)?;
            Some((shape, list))
        } else {
            None
        };
        if let Some((shape, list)) = buffered {
            let (mut rows, mut out) = (0u64, Flow::Next);
            if list.is_empty() {
                self.store(target, &shape, None)?;
            } else {
                for row in list {
                    interrupt::check()?;
                    rows += 1;
                    self.store(target, &shape, Some(row))?;
                    if let Some(flow) = self.turn(l)? {
                        out = flow;
                        break;
                    }
                }
            }
            self.set_found(rows > 0);
            return Ok(out);
        }
        let (mut query, shape, seqs) = self.open(s)?;
        // treść pętli liczy własne zapytania w tym samym kontekście, więc stan tego odkładamy na bok
        let mut state = LoopState::default();
        let (mut rows, mut out) = (0u64, Flow::Next);
        loop {
            let next = query.next(&self.cx)?;
            self.save_seqs(&seqs)?;
            let Some(row) = next else {
                if rows == 0 {
                    self.store(target, &shape, None)?;
                }
                break;
            };
            rows += 1;
            self.store(target, &shape, Some(row))?;
            self.cx.swap(&mut state);
            if let Some(flow) = self.turn(l)? {
                out = flow;
                break;
            }
            self.cx.swap(&mut state);
        }
        self.set_found(rows > 0);
        Ok(out)
    }

    #[inline(never)]
    fn array(&mut self, l: &Loop, target: &Place, slice: usize, s: &Snippet) -> Result<Flow> {
        let (v, ty) = self.eval(s, None)?;
        if v.is_null() {
            return Err(sql_err("22004", "FOREACH expression must not be null"));
        }
        let Value::Array(a) = v else {
            return Err(sql_err("42804", format!("FOREACH expression must yield an array, not type {}", ty.base_name())));
        };
        if slice > a.dims().len() {
            return Err(sql_err("2202E", format!("slice dimension ({slice}) is out of the valid range 0..{}", a.dims().len())));
        }
        let takes_array = self.type_of(target)?.element().is_some();
        if slice > 0 && !takes_array {
            return Err(sql_err("42804", "FOREACH ... SLICE loop variable must be of an array type"));
        }
        if slice == 0 && takes_array {
            return Err(sql_err("42804", "FOREACH loop variable must not be of an array type"));
        }
        let parts = a.slices(slice)?;
        let (mut found, mut out) = (false, Flow::Next);
        for part in parts {
            interrupt::check()?;
            found = true;
            self.set(target, part)?;
            if let Some(flow) = self.turn(l)? {
                out = flow;
                break;
            }
        }
        self.set_found(found);
        Ok(out)
    }
}

fn is_dml_snippet(s: &Snippet) -> bool {
    match &s.parsed.stmt {
        Statement::Insert(_) | Statement::Update(_) | Statement::Delete { .. } | Statement::Merge(_) | Statement::With { .. } => true,
        Statement::Select(sel) => sel.with.iter().any(|c| c.dml.is_some()),
        _ => false,
    }
}

fn given_twice(option: &str) -> Error {
    sql_err("42601", format!("RAISE option already specified: {option}"))
}
