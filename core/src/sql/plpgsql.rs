//! Język PL/pgSQL (0.9.0, 21d): opis treści funkcji i jej wykonanie. Tekst na ten opis zamienia `parser::plpgsql`.
//!
//! Interpreter idzie po drzewie instrukcji ([`Stmt`]). Każde wyrażenie i zapytanie w treści ([`Snippet`]) to zwykły SQL: planuje je
//! i liczy ten sam kod co zapytania aplikacji. Zmienne są w planie parametrami ([`Bound::Param`]), ale tylko te, których dany
//! fragment używa ([`Ready::refs`]), więc policzenie `i + 1` nie kopiuje pozostałych zmiennych.
//!
//! Jak w PostgreSQL przy tworzeniu funkcji sprawdzana jest składnia, a nazwy tabel i kolumn dopiero przy wykonaniu.

use std::cell::{Cell, OnceCell, RefCell};
use crate::sync::{Arc, PoisonError, RwLock};

use super::array::{Array, Dimension};
use super::arrayfn::{self, Part};
use super::ast::{Direction, Expr, Name, ObjectName, Select, SelectItem, Statement, Subscript, TypeName};
use super::catalog;
use super::cursor;
use super::collation::Derivation;
use super::exec::{self, ColumnInfo, Env};
use super::expr::{self, Binder, Bound, Lookup, Session, Ty, Typed, coerce, eval};
use super::zone;
use super::foreign;
use super::format::piece;
use super::parser::{self, Parsed, PlanKey};
use super::privileges;
use super::plan::{self, Context, SelectPlan};
use super::routine::{self, CallArgs, Conflict, Function, Host, InUse, Names, Notice, check_depth, check_stack};
use super::record;
use super::run::{Cx, LoopState, Query};
use super::sets::Ctes;
use super::settings::Settings;
use super::types::{DataType, Value, can_cast, cast};
use crate::btree::Source;
use crate::cache::lock;
use crate::error::{Error, Result, SqlError, sql_err, sql_err_at};
use crate::interrupt;
use crate::pager::PageRead;

pub mod conditions;

thread_local! {
    /// Licznik i chwila ostatniego `COMMIT`/`ROLLBACK` w procedurze lub `DO` (żeby wywołujący odświeżył `now()` i zamknął kursory).
    static TX_BOUNDARY: Cell<(u64, i64)> = const { Cell::new((0, 0)) };
}

// ---------------------------------------------------------------- opis treści

/// Treść funkcji po sparsowaniu.
pub struct Code {
    /// Zmienne całej funkcji, także z bloków wewnętrznych. Pierwsze są parametry (także `OUT`), za nimi `FOUND`.
    pub vars: Vec<Var>,
    pub levels: Vec<Level>,
    pub conflict: Conflict,
    /// Liczba fragmentów SQL ([`Snippet::id`] jest mniejsze).
    pub snippets: usize,
    /// Liczba parametrów; z nich wejściowe i wyjściowe.
    pub args: usize,
    pub inputs: Vec<usize>,
    pub outputs: Vec<usize>,
    /// `RETURNS void`.
    pub void: bool,
    pub has_writes: bool,
    /// Treść czyta `TG_RELID`; bez tego nie szukamy numeru tabeli.
    pub relid: bool,
    pub calls: Vec<String>,
    /// Wśród `calls` jest prawdziwa funkcja, a nie same znaki operatorów.
    calls_functions: bool,
    pub tables: Vec<String>,
    pub body: Block,
    /// Typy zmiennych ważne dla jednej wersji schematu i `search_path` (`tabela.kolumna%TYPE` zależy od tabeli).
    layout: RwLock<Option<CachedLayout>>,
}

type CachedLayout = (u64, Arc<[String]>, Arc<Layout>);

pub struct Var {
    pub name: String,
    pub kind: Kind,
    pub constant: bool,
    pub not_null: bool,
}

pub enum Kind {
    Is(DataType),
    /// Nazwa typu z parsera (enum albo nazwa tabeli jako typ wiersza).
    Type(TypeName),
    /// `tabela.kolumna%TYPE`
    Column(ObjectName, Name),
    /// `RECORD`: pola ma dopiero po przypisaniu wiersza.
    Record,
    /// `tabela%ROWTYPE` albo sama nazwa tabeli użyta jako typ (`true`).
    Row(ObjectName, bool),
    /// Wartość z `CASE x WHEN ...`: typ wynika z wyrażenia.
    Computed,
    /// Związany kursor z zapytaniem (i opcjonalnymi parametrami).
    Cursor(Box<CursorDecl>),
}

impl Kind {
    pub fn is_record(&self) -> bool {
        matches!(self, Kind::Record | Kind::Row(..))
    }

    /// Zmienna, która może być rekordem (np. nazwa typu użytkownika przed rozwiązaniem w `layout()`).
    pub fn may_be_record(&self) -> bool {
        self.is_record() || matches!(self, Kind::Type(TypeName::Custom { array: false, .. }) | Kind::Is(DataType::Composite(_)))
    }

    pub fn is_cursor(&self) -> bool {
        matches!(self, Kind::Cursor(_) | Kind::Is(DataType::RefCursor) | Kind::Type(TypeName::Builtin(DataType::RefCursor)))
    }
}

pub struct CursorDecl {
    pub scroll: Option<bool>,
    pub param_vars: Vec<usize>,
    pub query: Snippet,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    Others,
    Code(&'static str),
}

pub struct Handler {
    pub conditions: Vec<Condition>,
    pub body: Vec<Line>,
    pub sqlstate_var: usize,
    pub sqlerrm_var: usize,
}

pub enum Dir {
    Next,
    Prior,
    First,
    Last,
    Absolute(Snippet),
    Relative(Snippet),
    Forward(Option<Snippet>),
    ForwardAll,
    Backward(Option<Snippet>),
    BackwardAll,
}

pub enum OpenCursor {
    Bound { var: usize, args: Vec<Snippet> },
    Query { var: usize, scroll: Option<bool>, query: Snippet, text: String },
    Dynamic { var: usize, scroll: Option<bool>, query: Snippet, using: Vec<Snippet> },
}

pub struct FetchCursor {
    pub var: usize,
    pub dir: Dir,
    pub target: Target,
}

pub struct MoveCursor {
    pub var: usize,
    pub dir: Dir,
}

pub struct ExecuteStmt {
    pub query: Snippet,
    pub into: Option<(Target, bool)>,
    pub using: Vec<Snippet>,
}

pub struct CallStmt {
    pub name: ObjectName,
    /// Argument i zmienna, którą on jest (gdy parametr jest wyjściowy, trafi do niej wynik).
    pub args: Vec<(Snippet, Option<Place>)>,
    /// Nazwy ostatnich argumentów.
    pub names: Vec<Name>,
    pub variadic: bool,
}

/// Wiersz dopisywany przez `RETURN NEXT`.
pub enum NextRow {
    /// Parametry `OUT` albo kolumny `TABLE`.
    Outputs,
    Value(Snippet),
    Record(Option<usize>),
    /// Wyrażenie, którego wartością jest wiersz.
    Row(Snippet),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackedItem {
    ReturnedSqlstate,
    MessageText,
    PgExceptionDetail,
    PgExceptionHint,
    PgExceptionContext,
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
                if let Some(var) = own(t).filter(|v| vars[*v].kind.may_be_record()) {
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
    /// Tabele i widoki czytane przez ten fragment.
    pub tables: Option<Arc<[String]>>,
    /// Przypisanie do części wartości (`a[1] := ...`, `r.adres.ulica := ...`): która zmienna i droga do tej części.
    pub element: Option<Box<(Place, Vec<Subscript>)>>,
    ready: RwLock<Option<Arc<Ready>>>,
}

impl Snippet {
    pub fn new(id: usize, parsed: Parsed, scope: Scope) -> Snippet {
        let mut tables = Vec::new();
        parser::collect_calls(&parsed.stmt, &mut Vec::new(), &mut tables);
        let tables = (!tables.is_empty()).then(|| tables.into());
        Snippet { id, parsed: Box::new(parsed), scope, tables, element: None, ready: RwLock::default() }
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
            && !s.is_grouped()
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

/// Instrukcja wraz z numerem linii w treści funkcji (od 1).
pub struct Line {
    pub line: u32,
    pub stmt: Stmt,
}

pub struct Block {
    /// Numer, po którym znajduje blok `EXIT etykieta`.
    pub id: usize,
    pub declared: Vec<(usize, Option<Snippet>, u32)>,
    pub body: Vec<Line>,
    pub handlers: Vec<Handler>,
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
    /// Warunki (linia, warunek, ciało) i ELSE.
    If(Vec<(u32, Snippet, Vec<Line>)>, Vec<Line>),
    /// Z `operand` jego wartość trafia do ukrytej zmiennej, a warunki mają postać `zmienna IN (...)`.
    Case { operand: Option<(usize, Snippet)>, whens: Vec<(u32, Snippet, Vec<Line>)>, otherwise: Option<Vec<Line>> },
    Loop(Box<Loop>),
    /// Wyjście z bloku lub pętli o tym numerze.
    Exit { id: usize, when: Option<Snippet> },
    Continue { id: usize, when: Option<Snippet> },
    /// `None`, gdy wyniku nie ma (`void`) albo jest gdzie indziej (parametry `OUT`, wiersze z `RETURN NEXT`).
    Return(Option<Snippet>),
    ReturnNext(NextRow),
    ReturnQuery(Snippet),
    ReturnExecute(Box<(Snippet, Vec<Snippet>)>),
    /// `RETURN NEW` / `RETURN OLD` / `RETURN rekord` / `RETURN NULL` w funkcji wyzwalacza albo zwracającej wiersz tabeli.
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
    StackedDiagnostics(Vec<(Place, StackedItem)>),
    Execute(Box<ExecuteStmt>),
    Open(Box<OpenCursor>),
    Fetch(Box<FetchCursor>),
    Move(Box<MoveCursor>),
    Close(usize),
    Call(Box<CallStmt>),
    /// Treść bloku czytamy dopiero przy wykonaniu, jak w PostgreSQL.
    Do(String),
    /// Zmiana schematu (`CREATE`, `ALTER`, `DROP`, `TRUNCATE`...): tekst wykonywany jak w `EXECUTE`.
    Command(String),
    Commit,
    Rollback,
    Reraise,
    Null,
}

pub struct Loop {
    pub id: usize,
    pub kind: LoopKind,
    pub body: Vec<Line>,
}

pub enum LoopKind {
    Forever,
    While(Snippet),
    Numbers { var: usize, from: Snippet, to: Snippet, by: Option<Snippet>, reverse: bool },
    Query(Target, Snippet),
    Execute { target: Target, query: Snippet, using: Vec<Snippet> },
    Cursor { target: Target, cursor: usize, args: Vec<Snippet> },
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaiseLevel {
    Exception,
    Warning,
    Notice,
    Info,
    Log,
    Debug,
}

pub struct Raise {
    pub level: RaiseLevel,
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
    pub table_schema: &'a str,
    pub table_name: &'a str,
    pub args: &'a [String],
    /// Tabele przejściowe (`REFERENCING`).
    pub tables: Option<&'a Ctes<'a>>,
}

/// Typy zmiennych.
struct Layout(Vec<SlotType>);

#[derive(Clone)]
enum SlotType {
    Is(DataType),
    /// Wiersz tabeli albo wartość typu złożonego (wtedy z jego numerem).
    Row(Arc<Shape>, Option<u32>),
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
        tables: Vec<String>,
        body: Block,
    ) -> Code {
        let (inputs, outputs) = (Vec::new(), Vec::new());
        let calls_functions = calls.iter().any(|c| !super::lexer::is_operator(c));
        Code { calls_functions, vars, levels, conflict, snippets, args, inputs, outputs, void, has_writes, calls, tables, body, relid: false, layout: RwLock::default() }
    }

    /// Parametry i `FOUND` na początku wywołania; wyjściowe zaczynają od NULL-a.
    fn slots(&self, args: Vec<Value>) -> Vec<Slot> {
        let mut slots: Vec<Slot> = Vec::with_capacity(self.vars.len());
        slots.resize_with(self.args, || Slot::Value(Value::Null));
        for (&i, v) in self.inputs.iter().zip(args) {
            slots[i] = Slot::Value(v);
        }
        slots.push(Slot::Value(Value::Boolean(false))); // FOUND
        slots
    }

    /// Wyznacza typy zmiennych; błąd, gdy tabeli z `%TYPE` nie ma.
    fn layout(&self, session: &dyn Lookup) -> Result<Layout> {
        self.vars
            .iter()
            .map(|v| {
                Ok(match &v.kind {
                    Kind::Is(DataType::Composite(id)) => {
                        let columns = record::fields_of(&super::composite::shape(*id));
                        SlotType::Row(Arc::new(columns), Some(*id))
                    }
                    Kind::Is(t) => SlotType::Is(*t),
                    Kind::Type(ty) => match ty {
                        TypeName::Builtin(t) => SlotType::Is(*t),
                        TypeName::Custom { name, array } => match session.resolve_type(name) {
                            Ok(Some(catalog::UserType::Composite(c))) if !*array => SlotType::Row(Arc::new(c.columns()), Some(c.id)),
                            Ok(Some(ut)) => {
                                if *array && let catalog::UserType::Domain(d) = &ut && d.root_type.is_array() {
                                    return Err(sql_err_at("0A000", "arrays of domains over array types are not supported", name.pos()));
                                }
                                let d = ut.data_type();
                                SlotType::Is(if *array { d.array_of() } else { d })
                            }
                            Ok(None) if let Some(d) = TypeName::geometric(name, *array) => SlotType::Is(d),
                            Ok(None) | Err(_) if *array => match columns_of(session, name) {
                                Ok(_) => return Err(sql_err_at("0A000", "an array of rows is not supported yet", name.pos())),
                                Err(_) => return Err(crate::error::unknown_type(name)),
                            },
                            Ok(None) | Err(_) => SlotType::Row(Arc::new(columns_of(session, name).map_err(|e| match e.sqlstate() {
                                "42P01" => crate::error::unknown_type(name),
                                _ => e,
                            })?), None),
                        },
                    },
                    Kind::Record | Kind::Computed => SlotType::Free,
                    // zmienna kursora to jego nazwa
                    Kind::Cursor(_) => SlotType::Is(DataType::RefCursor),
                    Kind::Row(table, as_type) => SlotType::Row(Arc::new(columns_of(session, table).map_err(|e| match e.sqlstate() {
                        "42P01" if *as_type => sql_err_at("42704", format!("type \"{}\" does not exist", table.name.text), table.pos()),
                        _ => e,
                    })?), None),
                    Kind::Column(table, column) => {
                        let found = columns_of(session, table)?.into_iter().find(|c| c.0 == column.text);
                        let msg = || format!("column \"{}\" of relation \"{}\" does not exist", column.text, table.name.text);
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
fn columns_of(session: &dyn Lookup, name: &ObjectName) -> Result<Shape> {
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
    Computed(Option<DataType>, Value),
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
    shapes: Vec<(usize, Option<Arc<Shape>>)>,
    computed: Vec<(usize, Option<DataType>)>,
    /// Czy plan można zachować w pamięci wywołania (brak podzapytań w widokach, sekwencji itp.).
    reusable: bool,
    /// Zapytanie woła funkcję, która zmienia dane.
    writes: bool,
    /// Sekwencje użyte w planie – zapisujemy je dopiero po policzeniu fragmentu (`nextval`/`setval`).
    sequences: Vec<Arc<catalog::Sequence>>,
    plan: ReadyPlan,
}

enum ReadyPlan {
    Expression(Bound, DataType),
    Query(Arc<SelectPlan>, Arc<Shape>),
    /// `IF [NOT] EXISTS (SELECT ...)`: zaplanowane podzapytanie i flaga zanegowania (21i).
    Exists(Arc<SelectPlan>, bool),
}

fn exists_subquery(s: &Snippet) -> Option<(&Select, bool)> {
    if !s.parsed.reusable_exists {
        return None;
    }
    match s.expression()? {
        Expr::Exists(sub) => Some((sub, false)),
        Expr::Not(inner) => match inner.as_ref() {
            Expr::Exists(sub) => Some((sub, true)),
            _ => None,
        },
        _ => None,
    }
}

/// Nazwy widoczne w jednym fragmencie, gdy wiążemy go z typami.
struct Visible<'a> {
    run: &'a Frame<'a>,
    scope: Scope,
    refs: RefCell<Vec<Ref>>,
    shapes: RefCell<Vec<(usize, Option<Arc<Shape>>)>>,
    computed: RefCell<Vec<(usize, Option<DataType>)>>,
}

/// To, co o zmiennych wie wiązanie.
#[derive(Clone, Copy)]
struct Frame<'a> {
    code: &'a Code,
    layout: &'a Layout,
    slots: &'a [Slot],
}

impl Frame<'_> {
    /// Czy pole istnieje? Nazwa typu użytkownika przy czytaniu treści funkcji jeszcze nic nie mówi: zmienna może być `ENUM`-em,
    /// a wtedy `e.pole` znaczy kolumnę tabeli `e`.
    fn has(&self, p: &Place) -> bool {
        p.field.is_none() || matches!(self.slots[p.var], Slot::Row(..))
    }

    /// Pola zmiennej, która jest wierszem, razem z jej typem złożonym.
    fn whole(&self, var: usize, shape: Option<&Arc<Shape>>) -> Arc<record::Shape> {
        whole(&self.layout.0[var], shape)
    }

    fn scalar(&self, var: usize) -> DataType {
        match (&self.slots[var], &self.layout.0[var]) {
            (Slot::Computed(t, _), _) => t.unwrap_or(DataType::Text),
            (_, SlotType::Is(t)) => *t,
            _ => DataType::Text,
        }
    }
}

impl Visible<'_> {
    fn bind(&self, p: &Place) -> Result<Typed> {
        let mut fields = None;
        let (slot, ty) = match (&self.run.slots[p.var], &p.field) {
            (Slot::Row(shape, _), Some(f)) => {
                let (shape, i) = field(&self.run.code.vars[p.var].name, shape.as_ref(), f)?;
                self.shapes.borrow_mut().push((p.var, Some(shape.clone())));
                (Ref(p.var, Some(i)), shape[i].1)
            }
            (Slot::Row(shape, _), None) => {
                self.shapes.borrow_mut().push((p.var, shape.clone()));
                let whole = self.run.whole(p.var, shape.as_ref());
                let ty = whole.data_type();
                fields = Some(Derivation::Fields(whole));
                (Ref(p.var, None), ty)
            }
            (Slot::Computed(t, _), _) => {
                self.computed.borrow_mut().push((p.var, *t));
                let Some(ty) = t else {
                    return Ok((Bound::Const(Value::Null), Ty::Unknown, Derivation::Default));
                };
                (Ref(p.var, None), *ty)
            }
            (Slot::Value(_), _) => (Ref(p.var, None), self.run.scalar(p.var)),
        };
        let mut refs = self.refs.borrow_mut();
        let i = refs.iter().position(|r| *r == slot).unwrap_or_else(|| {
            refs.push(slot);
            refs.len() - 1
        });
        Ok((Bound::Param(i), Ty::Is(ty), fields.unwrap_or_else(|| Derivation::for_ty(Ty::Is(ty)))))
    }
}

fn field<'s>(name: &str, shape: Option<&'s Arc<Shape>>, field: &str) -> Result<(&'s Arc<Shape>, usize)> {
    let shape = shape.ok_or_else(|| {
        sql_err("55000", format!("record \"{name}\" is not assigned yet")).with_detail("The tuple structure of a not-yet-assigned record is indeterminate.")
    })?;
    let i = shape.iter().position(|c| c.0 == field).ok_or_else(|| sql_err("42703", format!("record \"{name}\" has no field \"{field}\"")))?;
    Ok((shape, i))
}

/// Pola rekordu jako całej wartości.
fn whole(ty: &SlotType, shape: Option<&Arc<Shape>>) -> Arc<record::Shape> {
    match (ty, shape) {
        (SlotType::Row(_, Some(id)), _) => super::composite::shape(*id),
        (_, Some(s)) => record::Shape::of(s),
        (_, None) => record::Shape::unknown(),
    }
}

/// Rekord jako jedna wartość; bez przypisanego wiersza (`OLD` w INSERT) to NULL.
fn row_value(ty: &SlotType, shape: Option<&Arc<Shape>>, values: &[Value]) -> Result<Value> {
    match shape {
        Some(s) if values.len() == s.len() => record::from_row(&whole(ty, shape), values.to_vec()),
        _ => Ok(Value::Null),
    }
}

/// Rozkłada wartość wyrażenia przypisywanego do rekordu na pola; `None` = NULL.
fn composite(v: Value, message: &str) -> Result<Option<(Arc<Shape>, Vec<Value>)>> {
    match v {
        Value::Null => Ok(None),
        Value::Record(r) => {
            Ok(Some((Arc::new(record::fields_of(r.shape())), r.into_values())))
        }
        _ => Err(sql_err("42804", message)),
    }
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
        lookup(&code.levels, &code.vars, self.scope, table.map(|t| t.text.as_str()), &name.text).filter(|p| self.run.has(p)).map(|p| self.bind(&p)).transpose()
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
            (Slot::Row(shape, values), None) => {
                let whole = self.run.whole(p.var, shape.as_ref());
                let value = row_value(&self.run.layout.0[p.var], shape.as_ref(), values)?;
                return Ok((Bound::Const(value), Ty::Is(whole.data_type()), Derivation::Fields(whole)));
            }
            (Slot::Computed(None, _), _) => return Ok((Bound::Const(Value::Null), Ty::Unknown, Derivation::Default)),
            (Slot::Computed(Some(t), v), _) => (v.clone(), *t),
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
        lookup(&code.levels, &code.vars, self.scope, table.map(|t| t.text.as_str()), &name.text).filter(|p| self.run.has(p))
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
    returns: Option<DataType>,
    /// Kolumny wyniku funkcji, która zwraca wiersze, i wiersze zebrane przez `RETURN NEXT` i `RETURN QUERY`.
    outs: Option<Arc<Shape>>,
    emitted: Vec<Vec<Value>>,
    code: &'a Code,
    host: &'a Host<'a>,
    layout: Arc<Layout>,
    /// Kursory funkcji bez sesji żyją do końca najbardziej zewnętrznego wywołania.
    _cursors: cursor::Inside,
    slots: Vec<Slot>,
    cx: Cx<'a>,
    now: OnceCell<i64>,
    base: usize,
    version: u64,
    /// Numer ostatniej zmiany schematu, o której wiemy ([`routine::schema_epoch`]).
    epoch: u64,
    /// Czy bieżąca transakcja zmieniła schemat (np. przez `EXECUTE 'CREATE TABLE ...'`).
    private: bool,
    /// Plany użyte już w tym wywołaniu: pętla nie sięga przy każdym obrocie do pamięci wspólnej dla wątków.
    ready: Vec<Option<Arc<Ready>>>,
    row_count: u64,
    /// Kształt wiersza tabeli wyzwalacza (do weryfikacji `RETURN`).
    target_shape: Option<&'a Arc<Shape>>,
    /// Tabele przejściowe wyzwalacza. Plan ma w sobie ich wiersze, więc nie trafia do pamięci wspólnej dla wywołań.
    tables: Option<&'a Ctes<'a>>,
    /// Stos aktywnych błędów w zagnieżdżonych blokach `EXCEPTION`.
    active_errors: Vec<SqlError>,
    /// Głębokość bloków `EXCEPTION` (w podtransakcji nie wolno `COMMIT`/`ROLLBACK`).
    subtx_depth: usize,
    /// Czy wolno wykonać `COMMIT`/`ROLLBACK`.
    tx_control: bool,
    /// Nazwa i sygnatura funkcji/procedury albo `"inline_code_block"` (dla `CONTEXT` błędów).
    owner: Box<str>,
    /// Bieżący numer linii w treści funkcji (od 1).
    line: u32,
    /// Czy bieżący błąd pochodzi z `RAISE;` (nie dopisujemy ponownie linii tej samej funkcji).
    reraised: bool,
}

#[cold]
#[inline(never)]
fn finish_context(run: &Run<'_>, flow: Result<Flow>) -> Result<Flow> {
    match flow {
        Err(e) if !run.reraised => Err(e.add_context(format!("PL/pgSQL function {} line {}", run.owner, run.line))),
        other => other,
    }
}

#[cold]
#[inline(never)]
fn push_line_context(err: &mut SqlError, owner: &str, line: u32) {
    let line_ctx = format!("PL/pgSQL function {owner} line {line}");
    match &mut err.context {
        Some(existing) => {
            existing.push('\n');
            existing.push_str(&line_ctx);
        }
        None => err.context = Some(line_ctx),
    }
}

/// Wykonuje funkcję; `base` jak w [`Host::base`].
#[allow(clippy::too_many_arguments)]
pub fn call(host: &Host, source: &mut dyn PageRead, settings: &Settings, f: &Function, code: &Code, args: Vec<Value>, now: i64, base: usize) -> Result<Value> {
    let mut run = Run::new(host, source, settings, code, code.slots(args), now, base, f.signature().into_boxed_str())?;
    run.returns = (!code.void).then_some(f.returns);
    let flow = run.block(&code.body);
    let flow = finish_context(&run, flow)?;
    if let Some(&out) = code.outputs.first() {
        return run.get(&Ref(out, None));
    }
    match flow {
        Flow::Return(v) => Ok(v),
        _ if code.void => Ok(Value::Text(String::new())),
        _ => Err(sql_err("2F005", "control reached end of function without RETURN").add_context(format!("PL/pgSQL function {}", run.owner))),
    }
}

/// Jak [`call`] dla funkcji, która zwraca wiersze.
#[allow(clippy::too_many_arguments)]
pub fn call_rows(
    host: &Host,
    source: &mut dyn PageRead,
    settings: &Settings,
    f: &Function,
    code: &Code,
    args: Vec<Value>,
    now: i64,
    base: usize,
) -> Result<Vec<Vec<Value>>> {
    let mut run = Run::new(host, source, settings, code, code.slots(args), now, base, f.signature().into_boxed_str())?;
    run.returns = Some(f.returns);
    run.outs = Some(f.outs.clone());
    let flow = run.block(&code.body);
    let flow = finish_context(&run, flow)?;
    match flow {
        _ if f.set => Ok(run.emitted),
        _ if !code.outputs.is_empty() => Ok(vec![run.outputs()?]),
        Flow::ReturnRow(row) => Ok(row.into_iter().collect()),
        _ => Err(sql_err("2F005", "control reached end of function without RETURN").add_context(format!("PL/pgSQL function {}", run.owner))),
    }
}

/// Wykonuje procedurę (`CALL`) albo blok `DO` (bez argumentów); tylko w nich wolno `COMMIT` i `ROLLBACK`.
/// Zwraca wartości parametrów `OUT`.
#[allow(clippy::too_many_arguments)]
pub fn call_procedure(host: &Host, source: &mut dyn PageRead, settings: &Settings, owner: &str, code: &Code, args: Vec<Value>, now: i64, base: usize) -> Result<Vec<Value>> {
    let mut run = Run::new(host, source, settings, code, code.slots(args), now, base, owner.into())?;
    run.tx_control = host.tx_control;
    let flow = run.block(&code.body);
    finish_context(&run, flow)?;
    run.outputs()
}

/// Wiersz zwrócony przez funkcję wyzwalacza, w typach tabeli.
fn trigger_row(values: Vec<Value>, target: &Shape) -> Result<Vec<Value>> {
    if values.len() != target.len() {
        return Err(sql_err("42804", "returned row structure does not match the structure of the triggering table"));
    }
    values.into_iter().zip(target).map(|(v, c)| convert(v, c.1)).collect()
}

/// Wykonuje funkcję wyzwalacza; `Ok(None)` = `RETURN NULL` (pomiń wiersz).
#[allow(clippy::too_many_arguments)]
pub fn call_trigger(
    host: &Host,
    source: &mut dyn PageRead,
    settings: &Settings,
    _f: &Function,
    code: &Code,
    table_shape: &Arc<Shape>,
    meta: TriggerMeta<'_>,
    old: Option<&[Value]>,
    new: Option<&[Value]>,
    now: i64,
    base: usize,
) -> Result<Option<Vec<Value>>> {
    let mut slots: Vec<Slot> = Vec::with_capacity(code.vars.len());
    slots.push(Slot::Value(Value::Boolean(false))); // FOUND
    // kolejność zgodna z `parser::plpgsql::parse`
    // brakujący wiersz (OLD w INSERT, NEW w DELETE, oba w STATEMENT) ma znane kolumny, które czytają się jako NULL, ale zwrócony znaczy NULL
    for row in [new, old] {
        slots.push(Slot::Row(Some(table_shape.clone()), row.map_or_else(Vec::new, <[Value]>::to_vec)));
    }
    slots.push(Slot::Value(Value::Text(meta.name.to_string())));
    slots.push(Slot::Value(Value::Text(meta.when.to_string())));
    slots.push(Slot::Value(Value::Text(meta.level.to_string())));
    slots.push(Slot::Value(Value::Text(meta.op.to_string())));
    slots.push(Slot::Value(match code.relid {
        true => Value::Oid(host.shared.objects.dump(&mut *source, host.private, settings.search_path())?.relation_oid(meta.table_schema, meta.table_name)),
        false => Value::Null,
    }));
    slots.push(Slot::Value(Value::Text(meta.table_name.to_string())));
    slots.push(Slot::Value(Value::Text(meta.table_name.to_string())));
    slots.push(Slot::Value(Value::Text(meta.table_schema.to_string())));
    slots.push(Slot::Value(Value::Integer(meta.args.len() as i32)));
    let argv = if meta.args.is_empty() {
        Value::Null
    } else {
        let items = meta.args.iter().cloned().map(Value::Text).collect();
        let len = u32::try_from(meta.args.len()).map_err(|_| sql_err("54000", "too many trigger arguments"))?;
        Value::Array(Box::new(Array::with_dims(DataType::Text, vec![Dimension { len, lower: 0 }], items)?))
    };
    slots.push(Slot::Value(argv));
    let mut run = Run::new(host, source, settings, code, slots, now, base, _f.signature().into_boxed_str())?;
    run.target_shape = Some(table_shape);
    run.tables = meta.tables;
    let flow = run.block(&code.body);
    match finish_context(&run, flow)? {
        Flow::ReturnRow(row) => Ok(row),
        _ => Err(sql_err("2F005", "control reached end of trigger procedure without RETURN").add_context(format!("PL/pgSQL function {}", run.owner))),
    }
}

#[inline(never)]
fn layout(host: &Host, source: &mut dyn PageRead, code: &Code, version: u64, search_path: &[String]) -> Result<Arc<Layout>> {
    let private = host.private || source.has_private_schema();
    if !private
        && let Some((v, sp, l)) = &*code.layout.read().unwrap_or_else(PoisonError::into_inner)
        && *v == version
        && sp.as_ref() == search_path
    {
        return Ok(l.clone());
    }
    let session = Session::new(source, &host.shared.objects, private, false).with_search_path(search_path);
    let layout = Arc::new(code.layout(&session)?);
    if !private {
        *code.layout.write().unwrap_or_else(PoisonError::into_inner) = Some((version, Arc::from(search_path), layout.clone()));
    }
    Ok(layout)
}

/// Wartość w typie zmiennej: rzutowanie jak przy INSERT, a gdy go nie ma, przez tekst (`'5'::text` do `integer`), jak w PostgreSQL.
fn convert(v: Value, to: DataType) -> Result<Value> {
    let storage = to.storage_type();
    let v = match v.data_type() {
        None => v,
        Some(from) if from == storage => v,
        Some(from) if can_cast(from, storage, false) => cast(v, storage, false)?,
        Some(_) => cast(Value::Text(piece(&v)), storage, true)?,
    };
    if to.has_domain() {
        super::domain::check_value_for_type(None, &v, to, None)?;
    }
    Ok(v)
}

impl<'a> Run<'a> {
    /// `slots` = argumenty i zmienne nadawane przez silnik; reszta dostaje wartości początkowe.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn new(host: &'a Host<'a>, source: &'a mut dyn PageRead, settings: &Settings, code: &'a Code, mut slots: Vec<Slot>, now: i64, base: usize, owner: Box<str>) -> Result<Run<'a>> {
        let version = source.header().schema_version;
        let layout = layout(host, source, code, version, settings.search_path())?;
        for (slot, ty) in slots.iter_mut().zip(&layout.0) {
            if let (Slot::Value(v), SlotType::Row(shape, _)) = (&mut *slot, ty) {
                let values = if let Value::Record(r) = std::mem::replace(v, Value::Null) { r.into_values() } else { Vec::new() };
                *slot = Slot::Row(Some(shape.clone()), values);
            }
        }
        slots.resize_with(layout.0.len(), || Slot::Value(Value::Null));
        let private = host.private || source.has_private_schema();
        Ok(Run {
            returns: None,
            outs: None,
            emitted: Vec::new(),
            code,
            host,
            layout,
            _cursors: cursor::Inside::enter(),
            slots,
            cx: Cx::new(Source::Borrowed(source)).with_settings(settings).with_host(host.nested(now, base, false)),
            now: OnceCell::from(now),
            base,
            version,
            epoch: routine::schema_epoch(),
            private,
            ready: std::iter::repeat_with(|| None).take(code.snippets).collect(),
            row_count: 0,
            target_shape: None,
            tables: None,
            active_errors: Vec::new(),
            subtx_depth: 0,
            tx_control: false,
            owner,
            line: 0,
            reraised: false,
        })
    }
}

impl Run<'_> {
    // ------------------------------------------------------------ zmienne

    fn get(&self, r: &Ref) -> Result<Value> {
        Ok(match (&self.slots[r.0], r.1) {
            (Slot::Value(v) | Slot::Computed(_, v), _) => v.clone(),
            (Slot::Row(_, values), Some(i)) => values.get(i).cloned().unwrap_or(Value::Null),
            (Slot::Row(shape, values), None) => row_value(&self.layout.0[r.0], shape.as_ref(), values)?,
        })
    }

    /// Typ miejsca, do którego przypisujemy.
    fn type_of(&self, p: &Place) -> Result<DataType> {
        match (&self.slots[p.var], &p.field) {
            (Slot::Row(shape, _), Some(f)) => field(&self.code.vars[p.var].name, shape.as_ref(), f).map(|(s, i)| s[i].1),
            // typ użytkownika okazał się nie być złożony (np. `ENUM`)
            (_, Some(f)) => Err(sql_err("42601", format!("\"{}.{f}\" is not a known variable", self.code.vars[p.var].name))),
            _ => Ok(self.frame().scalar(p.var)),
        }
    }

    fn set(&mut self, p: &Place, v: Value) -> Result<()> {
        if p.field.is_none() && matches!(self.slots[p.var], Slot::Row(..)) {
            return self.set_record(p.var, v);
        }
        let v = convert(v, self.type_of(p)?)?;
        let var = &self.code.vars[p.var];
        if var.not_null && v.is_null() {
            return Err(sql_err("22004", format!("null value cannot be assigned to variable \"{}\" declared NOT NULL", var.name)));
        }
        match (&mut self.slots[p.var], &p.field) {
            (Slot::Row(shape, values), Some(f)) => {
                let i = field(&var.name, shape.as_ref(), f)?.1;
                if values.len() <= i {
                    values.resize(shape.as_ref().map_or(i + 1, |s| s.len()), Value::Null);
                }
                values[i] = v;
            }
            (slot, _) => *slot = Slot::Value(v),
        }
        Ok(())
    }

    /// Wartość wyrażenia do zmiennej, która jest rekordem.
    #[inline(never)]
    fn set_record(&mut self, var: usize, v: Value) -> Result<()> {
        let v = match self.layout.0[var] {
            SlotType::Row(_, Some(id)) if !matches!(v, Value::Record(_)) => convert(v, DataType::Composite(id))?,
            _ => v,
        };
        if !matches!(v, Value::Null | Value::Record(_)) {
            return Err(sql_err("0A000", "input of anonymous composite types is not implemented"));
        }
        match composite(v, "cannot assign non-composite value to a record variable")? {
            Some((shape, row)) => self.set_row(var, &shape, Some(row)),
            None => self.declare(var, None),
        }
    }

    /// Wiersz do rekordu; `None` albo rekord bez wartości = NULL (pola czytają się wtedy jako NULL).
    fn set_row(&mut self, var: usize, shape: &Arc<Shape>, row: Option<Vec<Value>>) -> Result<()> {
        let own = if let SlotType::Row(own, _) = &self.layout.0[var] { Some(own.clone()) } else { None };
        let Some(mut row) = row.filter(|r| !r.is_empty() || shape.is_empty()) else {
            self.slots[var] = Slot::Row(Some(own.unwrap_or_else(|| shape.clone())), Vec::new());
            return Ok(());
        };
        if let Some(own) = own {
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
                let has_row = |p: &Place| p.field.is_none() && matches!(self.slots[p.var], Slot::Row(..));
                if list.len() == 1 && has_row(&list[0]) {
                    return self.set_row(list[0].var, shape, row);
                }
                if list.iter().any(has_row) {
                    return Err(sql_err("42601", "record variable cannot be part of multiple-item INTO list"));
                }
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
            && r.shapes.iter().all(|(var, s)| match (&self.slots[*var], s) {
                (Slot::Row(Some(own), _), Some(s)) => Arc::ptr_eq(own, s) || own == s,
                (Slot::Row(None, _), None) => true,
                _ => false,
            })
            && r.computed.iter().all(|(var, t)| matches!(&self.slots[*var], Slot::Computed(own, _) if own == t))
    }

    /// Plan fragmentu; po użyciu oddaj go przez [`Run::keep`].
    fn prepare(&mut self, s: &Snippet, want: Option<DataType>, rows: bool) -> Result<Arc<Ready>> {
        if self.epoch != routine::schema_epoch() {
            self.refresh_version(); // schemat zmieniła funkcja wywołana stąd
        }
        if let Some(r) = self.ready[s.id].take()
            && self.fits(&r, want)
        {
            return Ok(r);
        }
        self.prepare_shared(s, want, rows)
    }

    #[inline(never)]
    fn prepare_shared(&mut self, s: &Snippet, want: Option<DataType>, rows: bool) -> Result<Arc<Ready>> {
        let can_cache = s.parsed.reusable || s.parsed.reusable_exists;
        let shared = can_cache && !self.private && self.tables.is_none();
        if shared
            && let Some(r) = &*s.ready.read().unwrap_or_else(PoisonError::into_inner)
            && r.key.fits(self.version, &self.cx.settings.zone, self.cx.settings.search_path(), &[])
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
        if r.reusable && (s.parsed.reusable || s.parsed.reusable_exists) {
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
        let writes = s.tables.is_some() && self.host.shared.stmt_calls_writer(&mut *source, self.private, &s.parsed.stmt)?;
        let writer = source.is_writable() && !self.host.read_only_fn;
        let session = Session::new(&mut *source, &self.host.shared.objects, self.private, writer).with_search_path(self.cx.settings.search_path());
        let env = Env {
            shared: self.host.shared,
            params: &[],
            now: &self.now,
            private: self.private,
            settings: &self.cx.settings,
            ctes: self.tables,
            changes: None,
            deferred: self.host.deferred,
            vars: None,
            tx_control: false,
            read_only_fn: self.host.read_only_fn,
            in_use: None,
        };
        let plan = if !rows && s.element.is_none() && let Some((sub, negated)) = exists_subquery(s) {
            let (plan, _) = plan::select(Context { vars: Some(&names), ..env.context(&session) }, sub, &[])?;
            ReadyPlan::Exists(Arc::new(plan), negated)
        } else {
            let expression = if rows { None } else { s.expression().and_then(|e| self.bind(s, e, want, &names, &session).transpose()) };
            match expression {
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
            }
        };
        let session_volatile = session.volatile();
        let sequences = session.into_used();
        let volatile = session_volatile || has_seq || !sequences.is_empty();
        let reusable = !volatile && (s.parsed.reusable || s.parsed.reusable_exists);
        let key = PlanKey::new(self.version, &self.cx.settings.zone, &self.cx.settings.search_path_key(), &[]);
        let ready = Ready { key, want, refs: names.refs.into_inner(), shapes: names.shapes.into_inner(), computed: names.computed.into_inner(), reusable, writes, sequences, plan };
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
        let b = Binder { vars: Some(names), ctes: self.tables, ..Binder::plain(&[], &self.now, Some(session)) };
        if let Some((place, subs)) = s.element.as_deref() {
            let ty = self.type_of(place)?;
            if subs.iter().any(|s| matches!(s, Subscript::Field(_))) || ty.storage_type() == DataType::Base(super::base_type::BaseKind::Hstore) {
                let name = place.field.as_ref().unwrap_or(&self.code.vars[place.var].name);
                return Ok(Some((super::exec::assign_part(&b, names.bind(place)?.0, ty, subs, e, name)?, ty)));
            }
            let Some(elem) = ty.subscript_type() else {
                return Err(sql_err("42804", format!("cannot subscript type {} because it does not support subscripting", ty.shown())));
            };
            let (parts, bounds) = b.subscripts(subs, true)?;
            let to = if parts.iter().any(|p| matches!(p, Part::Slice { .. })) { ty } else { elem };
            let (value, from, _) = coerce(b.bind(e)?, to)?;
            if let Ty::Is(from) = from
                && !can_cast(from, to, false)
            {
                return Err(sql_err("42804", format!("subscripted assignment to \"{}\" requires type {} but expression is of type {}", self.code.vars[place.var].name, to.shown(), from.shown())));
            }
            let value = Bound::Cast { expr: Box::new(value), to, explicit: false };
            return Ok(Some((arrayfn::assign(names.bind(place)?.0, parts, bounds, value, ty)?.0, ty)));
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
        if r.writes && self.can_write() {
            self.keep(s, r);
            return self.eval_writing(s);
        }
        let params: Vec<Value> = r.refs.iter().map(|x| self.get(x)).collect::<Result<_>>()?;
        self.cx.start(params);
        self.cx.set_reading(s.tables.clone());
        let out = match &r.plan {
            ReadyPlan::Expression(e, t) => (expr::eval(e, &[], Some(&self.cx))?.into_owned(), *t),
            ReadyPlan::Query(plan, shape) => self.single(plan, shape)?,
            ReadyPlan::Exists(plan, negated) => {
                let found = Query::new(plan.clone()).next(&self.cx)?.is_some();
                (Value::Boolean(found ^ *negated), DataType::Boolean)
            }
        };
        self.save_seqs(&r.sequences)?;
        self.keep(s, r);
        Ok(out)
    }

    fn can_write(&self) -> bool {
        !self.host.read_only_fn && self.cx.source.borrow().is_writable()
    }

    /// Czy fragment zmienia dane, wprost albo w wołanej funkcji? Taki idzie drogą instrukcji ([`Run::exec_dml`]), która czyta ze
    /// snapshotu: zapis do drzewa, po którym właśnie chodzi zapytanie, dałby przypadkowe wiersze.
    fn writes(&mut self, s: &Snippet) -> Result<bool> {
        if is_dml_snippet(s) {
            return Ok(true);
        }
        if s.tables.is_none() || !self.can_write() {
            return Ok(false);
        }
        let r = self.prepare(s, None, true)?;
        let writes = r.writes;
        self.keep(s, r);
        Ok(writes)
    }

    /// Wyrażenie z podzapytaniem, które woła funkcję zmieniającą dane.
    #[inline(never)]
    fn eval_writing(&mut self, s: &Snippet) -> Result<(Value, DataType)> {
        if s.element.is_some() {
            return Err(sql_err("0A000", "assigning to an array element from a query that changes data is not supported yet"));
        }
        let Some((shape, rows)) = self.exec_dml(s)?.1 else { return Err(sql_err("42601", "query does not return rows")) };
        let [(_, ty)] = shape.as_slice() else {
            return Err(sql_err("42601", format!("query returned {} columns", shape.len())));
        };
        if rows.len() > 1 {
            return Err(sql_err("21000", "query returned more than one row"));
        }
        Ok((rows.into_iter().next().and_then(|r| r.into_iter().next()).unwrap_or(Value::Null), *ty))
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
        let params = r.refs.iter().map(|x| self.get(x)).collect::<Result<_>>()?;
        let seqs = if r.sequences.is_empty() { Vec::new() } else { r.sequences.clone() };
        let ReadyPlan::Query(plan, shape) = &r.plan else { unreachable!("prepared as a query") };
        let out = (Query::new(plan.clone()), shape.clone(), seqs);
        self.cx.start(params);
        self.cx.set_reading(s.tables.clone());
        self.keep(s, r);
        Ok(out)
    }

    // ------------------------------------------------------------ instrukcje

    /// Po zmianie schematu w tej transakcji (albo jej cofnięciu) plany zrobione wcześniej są nieważne.
    #[inline(never)]
    fn refresh_version(&mut self) {
        let source = self.cx.source.borrow();
        self.version = source.header().schema_version;
        if source.is_writable() {
            self.private = source.has_private_schema();
        }
        self.ready.iter_mut().for_each(|r| *r = None);
        self.epoch = routine::schema_epoch();
    }

    /// Po instrukcji, która mogła zmienić schemat: zawiadamia też funkcje, z których nas wywołano.
    fn schema_may_change(&mut self) {
        let source = self.cx.source.borrow();
        let changed = source.header().schema_version != self.version || source.is_writable() && source.has_private_schema() != self.private;
        drop(source);
        if changed {
            routine::schema_changed();
            self.refresh_version();
        }
    }

    fn block(&mut self, b: &Block) -> Result<Flow> {
        for (var, default, line) in &b.declared {
            self.line = *line;
            self.declare(*var, default.as_ref())?;
        }
        let flow = if b.handlers.is_empty() {
            self.list(&b.body)?
        } else {
            self.block_with_handlers(b)?
        };
        Ok(match flow {
            Flow::Exit(id) if id == b.id => Flow::Next,
            flow => flow,
        })
    }

    /// Czy treść woła jakąś funkcję, wprost albo operatorem użytkownika?
    fn calls_functions(&self) -> Result<bool> {
        Ok(self.code.calls_functions
            || !self.code.calls.is_empty() && self.host.shared.objects.operators(&mut *self.cx.source.borrow_mut(), self.host.private)?.is_some())
    }

    /// Blok z `EXCEPTION`: błąd cofa jego zapisy do savepointu z początku bloku, a zmienne zostają, jak w PostgreSQL.
    #[inline(never)]
    fn block_with_handlers(&mut self, b: &Block) -> Result<Flow> {
        let mut mark = None;
        // funkcja, która tylko liczy (typowe „spróbuj zamienić tekst na liczbę”), nie ma czego cofać;
        // widok lub podindeks tablicy może wołać funkcję zapisującą
        if self.code.has_writes || !self.code.tables.is_empty() || self.calls_functions()? {
            self.cx.source.borrow_mut().write_with(&mut |w| {
                mark = Some(w.savepoint()?);
                Ok(())
            })?;
        }
        let saved_deferred = mark.as_ref().and(self.host.deferred).map(|d| lock(d).clone());
        let session = super::seqmem::current_session();
        let held = session.as_ref().map(|s| s.mark());
        let cursors = cursor::with(|c| Ok(c.mark()))?;
        self.subtx_depth += 1;
        let result = self.list(&b.body);
        self.subtx_depth -= 1;
        let err = match result {
            Err(e) if !crate::rowlock::retry_pending() => e,
            done => return done, // także błąd, po którym cała instrukcja zacznie się od nowa
        };
        let mut caught = match &err {
            Error::Sql(e) => (**e).clone(),
            Error::KeyTooLarge { .. } | Error::ValueTooLarge { .. } => SqlError::new(err.sqlstate(), err.to_string()),
            _ => return Err(err), // błąd dysku i uszkodzony plik kończą transakcję
        };
        let Some(handler) = b.handlers.iter().find(|h| h.conditions.iter().any(|c| cond_matches(c, caught.code))) else {
            return Err(err);
        };
        if let Some(m) = &mark {
            self.cx.source.borrow_mut().write_with(&mut |w| {
                w.rollback_to(m);
                catalog::keep_sequences(w)
            })?;
            self.schema_may_change();
        }
        if let (Some(d), Some(saved)) = (self.host.deferred, saved_deferred) {
            *lock(d) = saved;
        }
        if let (Some(s), Some(m)) = (&session, &held) {
            s.restore(m);
        }
        cursor::with(|c| {
            c.restore(&cursors);
            Ok(())
        })?;
        if !self.reraised {
            push_line_context(&mut caught, &self.owner, self.line);
        }
        self.reraised = false;
        self.slots[handler.sqlstate_var] = Slot::Value(Value::Text(caught.code.to_string()));
        self.slots[handler.sqlerrm_var] = Slot::Value(Value::Text(caught.message.clone()));
        self.active_errors.push(caught);
        let handled = self.list(&handler.body);
        self.active_errors.pop();
        handled
    }

    /// Wartość początkowa zmiennej, nadawana przy każdym wejściu do bloku.
    #[inline(never)]
    fn declare(&mut self, var: usize, default: Option<&Snippet>) -> Result<()> {
        self.slots[var] = match &self.layout.0[var] {
            SlotType::Row(shape, _) => Slot::Row(Some(shape.clone()), Vec::new()),
            SlotType::Free => Slot::Row(None, Vec::new()),
            SlotType::Is(_) => Slot::Value(Value::Null),
        };
        match default {
            Some(s) => {
                self.assign(&Place { var, field: None }, s)
            }
            None => {
                if let SlotType::Is(ty) = self.layout.0[var]
                    && ty.has_domain()
                {
                    if let DataType::Domain(id) = ty
                        && let Some(dm) = super::domain::current()
                        && let Some((schema, def_sql)) = super::domain::effective_default(&dm, id)
                    {
                        let expr = super::parser::parse_expr(&def_sql)?;
                        let _literals = zone::literals(zone::Literals::Utc);
                        let bound = {
                            let _guard = privileges::stored();
                            let mut source = self.cx.source.borrow_mut();
                            let session = Session::new(&mut *source, &self.host.shared.objects, self.private, false)
                                .with_search_path(self.cx.settings.search_path())
                                .with_stored_path(&schema);
                            Binder::plain(&[], &self.now, Some(&session)).assign(&expr, "", ty)?
                        };
                        let v = eval(&bound, &[], Some(&self.cx))?.into_owned();
                        let v = convert(v, ty)?;
                        self.slots[var] = Slot::Value(v);
                        return Ok(());
                    }
                    super::domain::check_value_for_type(None, &Value::Null, ty, None)?;
                }
                Ok(())
            }
        }
    }

    #[inline(never)]
    fn assign(&mut self, p: &Place, s: &Snippet) -> Result<()> {
        if p.field.is_none() && matches!(self.slots[p.var], Slot::Row(..)) {
            if s.expression() == Some(&Expr::Null) {
                return self.declare(p.var, None);
            }
            // literał bez typu jest w PostgreSQL tekstem, więc `r := '(1,2)'` nie działa także dla typu złożonego
            if matches!(s.expression(), Some(Expr::String(_))) {
                return Err(sql_err("42804", "cannot assign non-composite value to a record variable"));
            }
            let want = if let SlotType::Row(_, Some(id)) = self.layout.0[p.var] { Some(DataType::Composite(id)) } else { None };
            let (v, _) = self.eval(s, want)?;
            return self.set_record(p.var, v);
        }
        let want = self.type_of(p)?;
        let (v, _) = self.eval(s, Some(want))?;
        self.set(p, v)
    }

    fn list(&mut self, list: &[Line]) -> Result<Flow> {
        check_stack(self.base)?;
        for item in list {
            interrupt::check()?;
            self.line = item.line;
            let flow = match &item.stmt {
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

    fn branch(&mut self, branches: &[(u32, Snippet, Vec<Line>)], otherwise: &[Line]) -> Result<Flow> {
        for (line, when, then) in branches {
            self.line = *line;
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
        if self.outs.is_some() || self.target_shape.is_some() {
            return self.return_row(s);
        }
        let to = self.returns.unwrap_or(DataType::Text);
        let (v, _) = self.eval(s, Some(to))?;
        convert(v, to).map(Flow::Return)
    }

    /// `RETURN` z wyrażeniem, którego wartością jest cały wiersz.
    #[inline(never)]
    fn return_row(&mut self, s: &Snippet) -> Result<Flow> {
        let v = self.eval(s, None)?.0;
        if let Some(target) = self.target_shape {
            let target = target.clone();
            let row = composite(v, "RETURN in a trigger function must return a record variable or NULL")?;
            return row.map(|(_, row)| trigger_row(row, &target)).transpose().map(Flow::ReturnRow);
        }
        let row = composite(v, "cannot return non-composite value from function returning composite type")?;
        let row = row.map(|(shape, row)| self.to_result(&shape, std::iter::once(row), "returned record type does not match expected record type"));
        Ok(Flow::ReturnRow(row.transpose()?.and_then(|mut r| r.pop())))
    }

    fn return_record(&mut self, var: Option<usize>) -> Result<Flow> {
        let Some(var) = var else { return Ok(Flow::ReturnRow(None)) };
        let Some(target) = self.target_shape else { return self.row_of(var, "returned record type does not match expected record type").map(Flow::ReturnRow) };
        match &self.slots[var] {
            Slot::Row(None, _) => Ok(Flow::ReturnRow(None)),
            Slot::Row(Some(shape), values) if values.is_empty() && !shape.is_empty() => Ok(Flow::ReturnRow(None)),
            Slot::Row(Some(shape), values) => {
                if Arc::ptr_eq(shape, target) {
                    return Ok(Flow::ReturnRow(Some(values.clone())));
                }
                trigger_row(values.clone(), target).map(|row| Flow::ReturnRow(Some(row)))
            }
            _ => Err(sql_err("42804", "RETURN in a trigger function must return a record variable or NULL")),
        }
    }

    /// Wartości parametrów `OUT`.
    fn outputs(&self) -> Result<Vec<Value>> {
        self.code.outputs.iter().map(|&i| self.get(&Ref(i, None))).collect()
    }

    /// Zawartość rekordu jako wiersz wyniku funkcji; `message` = początek komunikatu, gdy nie pasuje.
    fn row_of(&self, var: usize, message: &str) -> Result<Option<Vec<Value>>> {
        let Slot::Row(shape, values) = &self.slots[var] else { return Err(sql_err("42804", message)) };
        let Some(shape) = shape.as_ref().filter(|s| values.len() == s.len()) else { return Ok(None) };
        self.to_result(shape, std::iter::once(values.clone()), message).map(|mut r| r.pop())
    }

    /// Wiersze w typach wyniku funkcji. Jak w PostgreSQL typy muszą być te same, nie tylko podobne.
    fn to_result(&self, shape: &Shape, rows: impl IntoIterator<Item = Vec<Value>>, message: &str) -> Result<Vec<Vec<Value>>> {
        let outs = self.outs.as_deref().ok_or_else(|| sql_err("XX000", "this function does not return rows"))?;
        let detail = if shape.len() != outs.len() {
            format!("Number of returned columns ({}) does not match expected column count ({}).", shape.len(), outs.len())
        } else if let Some(i) = (0..outs.len()).find(|&i| shape[i].1.general() != outs[i].1.general()) {
            format!("Returned type {} does not match expected type {} in column {}.", shape[i].1.shown(), outs[i].1.shown(), i + 1)
        } else {
            let row = |r: Vec<Value>| r.into_iter().zip(outs).map(|(v, c)| convert(v, c.1)).collect();
            return rows.into_iter().map(row).collect();
        };
        Err(sql_err("42804", message).with_detail(detail))
    }

    #[inline(never)]
    fn return_next(&mut self, next: &NextRow) -> Result<()> {
        let row = match next {
            NextRow::Outputs => self.outputs()?,
            NextRow::Record(var) => {
                let columns = self.outs.as_ref().map_or(0, |o| o.len());
                match var {
                    Some(v) => self.row_of(*v, "wrong record type supplied in RETURN NEXT")?.unwrap_or_else(|| vec![Value::Null; columns]),
                    None => vec![Value::Null; columns],
                }
            }
            NextRow::Row(s) => match composite(self.eval(s, None)?.0, "cannot return non-composite value from function returning composite type")? {
                Some((shape, row)) => self.to_result(&shape, std::iter::once(row), "wrong record type supplied in RETURN NEXT")?.remove(0),
                None => vec![Value::Null; self.outs.as_ref().map_or(0, |o| o.len())],
            },
            NextRow::Value(s) => {
                let to = self.returns.unwrap_or(DataType::Text);
                vec![convert(self.eval(s, Some(to))?.0, to)?]
            }
        };
        self.emitted.push(row);
        Ok(())
    }

    fn return_rows(&mut self, (shape, rows): DmlRows) -> Result<()> {
        let rows = self.to_result(&shape, rows, "structure of query does not match function result type")?;
        self.row_count = rows.len() as u64;
        self.set_found(!rows.is_empty());
        self.emitted.extend(rows);
        Ok(())
    }

    /// Rzadsze instrukcje, osobno, żeby nie powiększały ramki stosu [`Run::list`].
    #[inline(never)]
    fn other(&mut self, s: &Stmt) -> Result<Flow> {
        match s {
            Stmt::Case { operand, whens, otherwise } => {
                if let Some((var, s)) = operand {
                    if matches!(s.expression(), Some(Expr::Null)) {
                        self.slots[*var] = Slot::Computed(None, Value::Null);
                    } else {
                        let (v, ty) = self.eval(s, None)?;
                        self.slots[*var] = Slot::Computed(Some(ty), v);
                    }
                }
                for (line, when, then) in whens {
                    self.line = *line;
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
            Stmt::ReturnNext(next) => self.return_next(next)?,
            Stmt::ReturnQuery(s) => {
                let rows = self.materialize_snippet(s)?;
                self.return_rows(rows)?;
            }
            Stmt::ReturnExecute(e) => {
                let rows = self.run_dynamic(&e.0, &e.1)?.1.ok_or_else(|| sql_err("42601", "query does not return rows"))?;
                self.return_rows(rows)?;
            }
            Stmt::Raise(r) => self.raise(r)?,
            Stmt::Assert(condition, message) => self.assert(condition, message.as_ref())?,
            Stmt::Perform(s) => {
                if self.writes(s)? {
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
            Stmt::StackedDiagnostics(items) => self.stacked_diagnostics(items)?,
            Stmt::Reraise => {
                let err = self
                    .active_errors
                    .last()
                    .cloned()
                    .ok_or_else(|| sql_err("0Z002", "RAISE without parameters cannot be used outside an exception handler"))?;
                self.reraised = true;
                return Err(Error::Sql(Box::new(err)));
            }
            Stmt::Execute(e) => self.execute_stmt(e)?,
            Stmt::Open(o) => self.open_cursor(o)?,
            Stmt::Fetch(f) => self.fetch_cursor(f)?,
            Stmt::Move(m) => self.walk(m.var, &m.dir, true).map(drop)?,
            Stmt::Close(var) => self.close_cursor(*var)?,
            Stmt::Call(c) => self.call_stmt(c)?,
            Stmt::Do(body) => self.do_stmt(body)?,
            Stmt::Command(text) => self.row_count = self.run_text(text, Vec::new())?.0,
            Stmt::Commit => self.tx_end(true)?,
            Stmt::Rollback => self.tx_end(false)?,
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
            Statement::Select(s) if s.with.is_empty() => "SELECT",
            _ => "WITH",
        };
        if self.host.read_only_fn {
            return Err(sql_err("0A000", format!("{verb} is not allowed in a non-volatile function")));
        }
        let live = LivePlNames { run: self.frame(), scope: s.scope };
        let in_use = InUse::statement(&s.parsed.stmt, self.host.in_use);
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
                ctes: self.tables,
                changes: None,
                deferred: self.host.deferred,
                vars: Some(&live),
                tx_control: false,
                read_only_fn: self.host.read_only_fn,
                in_use: Some(&in_use),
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
                // przy zmianie danych bez względu na STRICT, jak w PostgreSQL
                if list.len() > 1 {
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
        if self.writes(s)? {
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
                    code = Some(match conditions::is_code(&v.to_ascii_uppercase()) {
                        true => conditions::intern(&v.to_ascii_uppercase()),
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
        match r.level {
            RaiseLevel::Log | RaiseLevel::Debug => return Ok(()),
            RaiseLevel::Notice | RaiseLevel::Info | RaiseLevel::Warning => {
                let default_code = if r.level == RaiseLevel::Warning { "01000" } else { "00000" };
                let code = code.unwrap_or(default_code);
                let message = message.or(shown).unwrap_or_default();
                routine::emit_notice(Notice { code, message, detail, hint });
                return Ok(());
            }
            RaiseLevel::Exception => {}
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
                let head = self.line;
                while self.test(condition)? {
                    interrupt::check()?;
                    if let Some(flow) = self.turn(l)? {
                        return Ok(flow);
                    }
                    self.line = head;
                }
                Ok(Flow::Next)
            }
            LoopKind::Numbers { var, from, to, by, reverse } => self.numbers(l, *var, [Some(from), Some(to), by.as_ref()], *reverse),
            LoopKind::Query(target, s) => self.rows(l, target, s),
            LoopKind::Execute { target, query, using } => self.execute_loop(l, target, query, using),
            LoopKind::Cursor { target, cursor, args } => self.cursor_loop(l, target, *cursor, args),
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
        // treść pętli albo funkcja, którą woła, może zmienić czytaną tabelę
        let buffered = if is_dml_snippet(s) || self.cx.source.borrow().is_writable() && (self.code.has_writes || self.calls_functions()?) {
            Some(self.materialize_snippet(s)?)
        } else {
            None
        };
        if let Some(rows) = buffered {
            return self.over_rows(l, target, rows);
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

    /// Pętla po wierszach zebranych wcześniej.
    fn over_rows(&mut self, l: &Loop, target: &Target, (shape, list): DmlRows) -> Result<Flow> {
        let found = !list.is_empty();
        if !found {
            self.store(target, &shape, None)?;
        }
        let mut out = Flow::Next;
        for row in list {
            interrupt::check()?;
            self.store(target, &shape, Some(row))?;
            if let Some(flow) = self.turn(l)? {
                out = flow;
                break;
            }
        }
        self.set_found(found);
        Ok(out)
    }

    #[inline(never)]
    fn array(&mut self, l: &Loop, target: &Place, slice: usize, s: &Snippet) -> Result<Flow> {
        let (v, ty) = self.eval(s, None)?;
        if v.is_null() {
            return Err(sql_err("22004", "FOREACH expression must not be null"));
        }
        let Value::Array(a) = v else {
            return Err(sql_err("42804", format!("FOREACH expression must yield an array, not type {}", ty.shown())));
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

    // ------------------------------------------------------------ 21g: EXCEPTION, EXECUTE, kursory, CALL, DO, COMMIT/ROLLBACK

    #[inline(never)]
    fn stacked_diagnostics(&mut self, items: &[(Place, StackedItem)]) -> Result<()> {
        let err = self
            .active_errors
            .last()
            .cloned()
            .ok_or_else(|| sql_err("0Z002", "GET STACKED DIAGNOSTICS cannot be used outside an exception handler"))?;
        for (place, item) in items {
            let text = match item {
                StackedItem::ReturnedSqlstate => err.code.to_string(),
                StackedItem::MessageText => err.message.clone(),
                StackedItem::PgExceptionDetail => err.detail.clone().unwrap_or_default(),
                StackedItem::PgExceptionHint => err.hint.clone().unwrap_or_default(),
                StackedItem::PgExceptionContext => err.context.clone().unwrap_or_default(),
            };
            self.set(place, Value::Text(text))?;
        }
        Ok(())
    }

    #[inline(never)]
    fn run_dynamic(&mut self, query: &Snippet, using: &[Snippet]) -> Result<(u64, Option<DmlRows>, bool)> {
        let sql = self.dynamic_text(query)?;
        self.run_with(&sql, using)
    }

    fn dynamic_text(&mut self, query: &Snippet) -> Result<String> {
        match self.eval(query, Some(DataType::Text))?.0 {
            Value::Null => Err(sql_err("22004", "query string argument of EXECUTE is null")),
            v => Ok(piece(&v)),
        }
    }

    fn run_with(&mut self, sql: &str, using: &[Snippet]) -> Result<(u64, Option<DmlRows>, bool)> {
        let mut params = Vec::with_capacity(using.len());
        for u in using {
            params.push(self.eval(u, None)?);
        }
        self.run_text(sql, params)
    }

    /// Instrukcja, której tekst nie widzi zmiennych funkcji: treść `EXECUTE` albo zmiana schematu.
    #[inline(never)]
    fn run_text(&mut self, sql: &str, params: Vec<(Value, DataType)>) -> Result<(u64, Option<DmlRows>, bool)> {
        struct UsingParams<'a>(&'a [(Value, DataType)]);
        impl routine::Names for UsingParams<'_> {
            fn param(&self, i: usize) -> Result<Typed> {
                let (v, ty) = self.0.get(i).ok_or_else(|| sql_err("42P02", format!("there is no parameter ${}", i + 1)))?;
                Ok((Bound::Const(v.clone()), Ty::Is(*ty), Derivation::for_ty(Ty::Is(*ty))))
            }
            fn find(&self, _table: Option<&Name>, _name: &Name) -> Result<Option<Typed>> {
                Ok(None)
            }
            fn conflict(&self) -> Conflict {
                Conflict::Column
            }
        }
        check_depth()?;
        let parsed = parser::parse(sql)?;
        match &parsed.stmt {
            Statement::Savepoint(_) | Statement::Vacuum(_) | Statement::Backup(_) | Statement::Copy(_) | Statement::RunScript { .. } | Statement::Set { .. } | Statement::Reset { .. } | Statement::Show { .. } => {
                return Err(sql_err("0A000", "this statement is not supported in EXECUTE"));
            }
            _ => {}
        }
        let read_only_select = match &parsed.stmt {
            Statement::Select(s) => {
                !s.with.iter().any(|c| c.dml.is_some())
                    && !parsed.sequences
                    && parsed.lock.is_none()
                    && !self.host.shared.stmt_calls_writer(&mut *self.cx.source.borrow_mut(), self.private, &parsed.stmt)?
            }
            _ => false,
        };
        if read_only_select {
            let Statement::Select(s) = &parsed.stmt else { unreachable!() };
            let using_params = UsingParams(&params);
            let (plan, shape) = {
                let mut source = self.cx.source.borrow_mut();
                let session = Session::new(&mut *source, &self.host.shared.objects, self.private, false).with_search_path(self.cx.settings.search_path());
                let env = Env {
                    shared: self.host.shared,
                    params: &[],
                    now: &self.now,
                    private: self.private,
                    settings: &self.cx.settings,
                    ctes: self.tables,
                    changes: None,
                    deferred: self.host.deferred,
                    vars: Some(&using_params),
                    tx_control: false,
                    read_only_fn: self.host.read_only_fn,
                    in_use: None,
                };
                let (plan, columns) = plan::select(env.context(&session), s, &[])?;
                let shape: Shape = columns.into_iter().map(|c: ColumnInfo| (c.name, c.data_type)).collect();
                (Arc::new(plan), Arc::new(shape))
            };
            // możemy być w pętli po innym zapytaniu, więc jego stan odkładamy na bok
            let mut state = LoopState::default();
            self.cx.swap(&mut state);
            self.cx.start(Vec::new());
            let (mut q, mut list) = (Query::new(plan), Vec::new());
            let done = loop {
                match q.next(&self.cx) {
                    Ok(Some(row)) => list.push(row),
                    Ok(None) => break Ok(()),
                    Err(e) => break Err(e),
                }
            };
            self.cx.swap(&mut state);
            done?;
            return Ok((list.len() as u64, Some((shape, list)), true));
        }
        if self.host.read_only_fn {
            return Err(sql_err("0A000", "EXECUTE of a data-modifying statement is not allowed in a non-volatile function"));
        }
        let mut count = 0u64;
        let mut returned = None;
        let using_params = UsingParams(&params);
        let in_use = InUse::statement(&parsed.stmt, self.host.in_use);
        let mut source = self.cx.source.borrow_mut();
        let wrote = source.write_with(&mut |w| {
            let env = Env {
                shared: self.host.shared,
                params: &[],
                now: &self.now,
                private: w.schema_changed(),
                settings: &self.cx.settings,
                ctes: self.tables,
                changes: None,
                deferred: self.host.deferred,
                vars: Some(&using_params),
                tx_control: false,
                read_only_fn: self.host.read_only_fn,
                in_use: Some(&in_use),
            };
            let out = exec::execute(w, env, &parsed)?;
            count = out.count;
            if let Some(rows) = out.rows {
                let shape: Arc<Shape> = Arc::new(rows.columns().iter().map(|c| (c.name.clone(), c.data_type)).collect());
                let list: Vec<Vec<Value>> = rows.map(|r| r.map(|row| row.into_values())).collect::<Result<_>>()?;
                returned = Some((shape, list));
            }
            Ok(())
        })?;
        drop(source);
        if !wrote {
            return Err(sql_err("25006", "cannot execute statement in a read-only transaction"));
        }
        self.schema_may_change();
        let is_select = matches!(parsed.stmt, Statement::Select(_));
        Ok((count, returned, is_select))
    }

    /// `EXECUTE` nie zmienia `FOUND`, tylko `ROW_COUNT` (jak w PostgreSQL).
    #[inline(never)]
    fn execute_stmt(&mut self, e: &ExecuteStmt) -> Result<()> {
        let (count, returned, is_select) = self.run_dynamic(&e.query, &e.using)?;
        let Some((target, strict)) = &e.into else {
            self.row_count = returned.as_ref().map_or(count, |(_, list)| list.len() as u64);
            return Ok(());
        };
        let Some((shape, list)) = returned else {
            return Err(sql_err("42601", "INTO used with a command that cannot return data"));
        };
        if *strict && list.is_empty() {
            return Err(sql_err("P0002", "query returned no rows"));
        }
        if *strict && list.len() > 1 {
            return Err(sql_err("P0003", "query returned more than one row").with_hint("Make sure the query returns a single row, or use LIMIT 1."));
        }
        let n = if is_select { u64::from(!list.is_empty()) } else { list.len() as u64 };
        self.store(target, &shape, list.into_iter().next())?;
        self.row_count = n;
        Ok(())
    }

    #[inline(never)]
    fn execute_loop(&mut self, l: &Loop, target: &Target, query: &Snippet, using: &[Snippet]) -> Result<Flow> {
        let (_, returned, _) = self.run_dynamic(query, using)?;
        let rows = returned.ok_or_else(|| sql_err("42601", "EXECUTE query does not return rows"))?;
        self.over_rows(l, target, rows)
    }

    fn materialize_snippet(&mut self, s: &Snippet) -> Result<DmlRows> {
        if self.writes(s)? {
            let (_, returned) = self.exec_dml(s)?;
            returned.ok_or_else(|| sql_err("42601", "query does not return rows"))
        } else {
            let (mut query, shape, seqs) = self.open(s)?;
            let mut list = Vec::new();
            while let Some(row) = query.next(&self.cx)? {
                list.push(row);
            }
            self.save_seqs(&seqs)?;
            Ok((shape, list))
        }
    }

    /// Nazwa otwartego kursora ze zmiennej.
    fn cursor_name(&self, var: usize) -> Result<String> {
        match &self.slots[var] {
            Slot::Value(Value::Text(name)) => Ok(name.clone()),
            _ => Err(cursor::null_variable(&self.code.vars[var].name)),
        }
    }

    /// Nazwa dla `OPEN`; `None`, gdy kursor dostanie ją od nas.
    fn free_name(&self, var: usize) -> Result<Option<String>> {
        match self.cursor_name(var) {
            Ok(name) if cursor::with(|c| Ok(c.contains(&name)))? => Err(sql_err("42P03", format!("cursor \"{name}\" already in use"))),
            Ok(name) => Ok(Some(name)),
            Err(_) if self.code.vars[var].constant => Err(sql_err("22005", format!("variable \"{}\" is declared CONSTANT", self.code.vars[var].name))),
            Err(_) => Ok(None),
        }
    }

    fn register(&mut self, var: usize, name: Option<String>, (shape, rows): DmlRows, scroll: Option<bool>, source: &str) -> Result<String> {
        let columns = shape.iter().map(|(name, ty)| ColumnInfo { name: name.clone(), data_type: *ty }).collect();
        let content = cursor::Content { scroll, ..cursor::Content::new(columns, rows, source.to_string()) };
        let name = cursor::with(|c| c.open(name, content))?;
        self.slots[var] = Slot::Value(Value::Text(name.clone()));
        Ok(name)
    }

    #[inline(never)]
    fn open_bound(&mut self, var: usize, args: &[Snippet]) -> Result<String> {
        let name = self.free_name(var)?;
        let Kind::Cursor(decl) = &self.code.vars[var].kind else {
            return Err(sql_err("42804", "cursor variable is not a bound cursor"));
        };
        for (&pvar, a) in decl.param_vars.iter().zip(args) {
            let want = self.type_of(&Place { var: pvar, field: None })?;
            let (v, _) = self.eval(a, Some(want))?;
            self.set(&Place { var: pvar, field: None }, v)?;
        }
        let rows = self.materialize_snippet(&decl.query)?;
        self.register(var, name, rows, decl.scroll, &decl.text)
    }

    #[inline(never)]
    fn open_cursor(&mut self, o: &OpenCursor) -> Result<()> {
        match o {
            OpenCursor::Bound { var, args } => self.open_bound(*var, args),
            OpenCursor::Query { var, scroll, query, text } => {
                let name = self.free_name(*var)?;
                let rows = self.materialize_snippet(query)?;
                self.register(*var, name, rows, *scroll, text)
            }
            OpenCursor::Dynamic { var, scroll, query, using } => {
                let name = self.free_name(*var)?;
                let sql = self.dynamic_text(query)?;
                let rows = self.run_with(&sql, using)?.1.ok_or_else(|| sql_err("42601", "cursor query does not return rows"))?;
                self.register(*var, name, rows, *scroll, &sql)
            }
        }
        .map(drop)
    }

    /// Przesuwa kursor i ustawia `ROW_COUNT` i `FOUND`.
    fn walk(&mut self, var: usize, dir: &Dir, moving: bool) -> Result<cursor::Moved> {
        let (dir, count) = match dir {
            Dir::Next | Dir::Forward(None) => (Direction::Forward, None),
            Dir::Prior | Dir::Backward(None) => (Direction::Backward, None),
            Dir::First => (Direction::Absolute, None),
            Dir::Last => (Direction::Absolute, Some(Err(-1))),
            Dir::ForwardAll => (Direction::Forward, Some(Err(i64::MAX))),
            Dir::BackwardAll => (Direction::Backward, Some(Err(i64::MAX))),
            Dir::Absolute(s) => (Direction::Absolute, Some(Ok(s))),
            Dir::Relative(s) => (Direction::Relative, Some(Ok(s))),
            Dir::Forward(Some(s)) => (Direction::Forward, Some(Ok(s))),
            Dir::Backward(Some(s)) => (Direction::Backward, Some(Ok(s))),
        };
        let count = match count {
            None => 1,
            Some(Err(n)) => n,
            Some(Ok(s)) => {
                let v = self.eval(s, Some(DataType::Integer))?.0;
                let Value::Integer(n) = convert(v, DataType::Integer)? else {
                    return Err(sql_err("22004", "relative or absolute cursor position is null"));
                };
                n.into()
            }
        };
        let name = self.cursor_name(var)?;
        let moved = cursor::with(|c| c.walk(&name, dir, count, moving))?;
        self.row_count = moved.count;
        self.set_found(moved.count > 0);
        Ok(moved)
    }

    #[inline(never)]
    fn fetch_cursor(&mut self, f: &FetchCursor) -> Result<()> {
        let moved = self.walk(f.var, &f.dir, false)?;
        let row = moved.rows.last().map(|&i| moved.content.row(i)).transpose()?;
        self.store(&f.target, &moved.content.shape, row)
    }

    #[inline(never)]
    fn close_cursor(&mut self, var: usize) -> Result<()> {
        let name = self.cursor_name(var)?;
        cursor::with(|c| c.close(&name))
    }

    /// `FOR r IN kursor`: kursor jest otwarty tylko na czas pętli i stoi na bieżącym wierszu (`WHERE CURRENT OF`).
    #[inline(never)]
    fn cursor_loop(&mut self, l: &Loop, target: &Target, var: usize, args: &[Snippet]) -> Result<Flow> {
        let unnamed = self.cursor_name(var).is_err();
        let name = self.open_bound(var, args)?;
        let content = cursor::with(|c| c.content(&name))?;
        let found = !content.rows.is_empty();
        if !found {
            self.store(target, &content.shape, None)?;
        }
        let mut out = Flow::Next;
        for i in 0..content.rows.len() {
            interrupt::check()?;
            // po COMMIT w pętli kursora już nie ma, ale pętla idzie dalej
            let _ = cursor::with(|c| c.walk(&name, Direction::Forward, 1, true));
            self.store(target, &content.shape, Some(content.row(i)?))?;
            if let Some(flow) = self.turn(l)? {
                out = flow;
                break;
            }
        }
        let _ = cursor::with(|c| c.close(&name));
        if unnamed {
            self.slots[var] = Slot::Value(Value::Null);
        }
        self.set_found(found);
        Ok(out)
    }

    #[inline(never)]
    fn call_stmt(&mut self, c: &CallStmt) -> Result<()> {
        if self.host.read_only_fn {
            return Err(sql_err("0A000", "CALL is not allowed in a non-volatile function"));
        }
        let mut args = Vec::with_capacity(c.args.len());
        for (a, _) in &c.args {
            let (v, ty) = self.eval(a, None)?;
            let ty = if matches!(a.expression(), Some(Expr::String(_) | Expr::Null)) { Ty::Unknown } else { Ty::Is(ty) };
            args.push((Bound::Const(v), ty, Derivation::for_ty(ty)));
        }
        let call = CallArgs { args, names: c.names.iter().collect(), variadic: c.variadic };
        let list = self.host.shared.objects.resolve_functions(
            &mut *self.cx.source.borrow_mut(),
            self.private,
            self.cx.settings.search_path(),
            c.name.schema_str(),
            &c.name.name.text,
        )?;
        let chosen = routine::choose_procedure(&c.name.name.text, &list, &call)?;
        // które zmienne dostaną wyniki
        let mut targets = Vec::new();
        for (&param, (_, place)) in chosen.places.iter().zip(&c.args) {
            let p = &chosen.func.params[param];
            if p.mode.is_output() {
                let msg = || format!("procedure parameter \"{}\" is an output parameter but corresponding argument is not writable", p.name);
                targets.push((param, place.clone().ok_or_else(|| sql_err("42601", msg()))?));
            }
        }
        let (f, bound) = {
            let mut source = self.cx.source.borrow_mut();
            let session = Session::new(&mut *source, &self.host.shared.objects, self.private, false).with_search_path(self.cx.settings.search_path());
            let now = OnceCell::from(*self.now.get_or_init(super::now));
            privileges::check_execute(&session, &chosen.func)?;
            chosen.bind(&Binder::plain(&[], &now, Some(&session)), call.args)?
        };
        self.cx.start(Vec::new());
        let values = bound.iter().map(|e| Ok(expr::eval(e, &[], Some(&self.cx))?.into_owned())).collect::<Result<_>>()?;
        let host = self.procedure_host();
        let tx_before = TX_BOUNDARY.get().0;
        let out = host.call_procedure(&mut *self.cx.source.borrow_mut(), &self.cx.settings, &f, values)?;
        let tx_after = TX_BOUNDARY.get();
        if tx_after.0 != tx_before {
            self.start_transaction(tx_after.1);
        }
        self.schema_may_change();
        let outputs = (0..f.params.len()).filter(|&i| f.params[i].mode.is_output());
        for (param, value) in outputs.zip(out) {
            if let Some((_, place)) = targets.iter().find(|t| t.0 == param) {
                self.set(place, value)?;
            }
        }
        Ok(())
    }

    /// Wywołana procedura może zatwierdzać transakcję, jeśli my możemy.
    fn procedure_host(&self) -> Host<'_> {
        let now = *self.now.get_or_init(super::now);
        Host { tx_control: self.tx_control && self.subtx_depth == 0, ..self.host.nested(now, self.base, false) }
    }

    #[inline(never)]
    fn do_stmt(&mut self, body: &str) -> Result<()> {
        if self.host.read_only_fn {
            return Err(sql_err("0A000", "DO is not allowed in a non-volatile function"));
        }
        check_depth()?;
        let code = parser::plpgsql::parse(body, &routine::inline_block())?;
        let host = self.procedure_host();
        let tx_before = TX_BOUNDARY.get().0;
        host.call_do(&mut *self.cx.source.borrow_mut(), &self.cx.settings, &code)?;
        let tx_after = TX_BOUNDARY.get();
        if tx_after.0 != tx_before {
            self.start_transaction(tx_after.1);
        }
        self.schema_may_change();
        Ok(())
    }

    /// Po `COMMIT` i `ROLLBACK`: nowa chwila `now()`.
    fn start_transaction(&mut self, now: i64) {
        self.now = OnceCell::from(now);
        self.cx.set_now(now);
        super::datetime::words::move_to(now);
        routine::schema_changed(); // wycofanie mogło cofnąć także schemat
    }

    #[inline(never)]
    fn tx_end(&mut self, commit: bool) -> Result<()> {
        if !self.tx_control {
            return Err(sql_err("2D000", "invalid transaction termination"));
        }
        if self.subtx_depth > 0 {
            let verb = if commit { "commit" } else { "roll back" };
            return Err(sql_err("2D000", format!("cannot {verb} while a subtransaction is active")));
        }
        let session = super::seqmem::current_session();
        let settings = self.cx.settings.clone();
        let now = OnceCell::from(*self.now.get_or_init(super::now));
        let mut source = self.cx.source.borrow_mut();
        let wrote = source.write_with(&mut |w| {
            if commit {
                let env = Env {
                    shared: self.host.shared,
                    params: &[],
                    now: &now,
                    private: w.schema_changed(),
                    settings: &settings,
                    ctes: None,
                    changes: None,
                    deferred: self.host.deferred,
                    vars: None,
                    tx_control: false,
                    read_only_fn: false,
                    in_use: None,
                };
                if let Some(d) = self.host.deferred
                    && !lock(d).is_empty()
                {
                    foreign::check_deferred(w, env, d, true)?;
                }
                super::temp::finish(w, Env { private: w.schema_changed(), ..env })?;
                if let Some(d) = self.host.deferred {
                    *lock(d) = foreign::Deferred::default(); // tryby z SET CONSTRAINTS kończą się z transakcją
                }
                let turn = session.as_ref().and_then(|s| s.notifier.turn());
                w.commit_and_continue(settings.waits_for_disk(w.sync_mode()))?;
                if let Some(t) = turn {
                    t.publish();
                }
            } else {
                if let Some(d) = self.host.deferred {
                    *lock(d) = foreign::Deferred::default();
                }
                w.rollback_and_continue();
            }
            Ok(())
        })?;
        cursor::with(|c| {
            c.finish(commit);
            Ok(())
        })?;
        if let Some(s) = &session {
            s.end_statement(false); // powiadomienia zatwierdzonej transakcji już poszły; tu kończy się transakcja, choć instrukcja trwa dalej
        }
        drop(source);
        if !wrote {
            return Err(sql_err("2D000", "invalid transaction termination"));
        }
        let new_now = super::now();
        TX_BOUNDARY.set((TX_BOUNDARY.get().0.wrapping_add(1), new_now));
        self.start_transaction(new_now);
        Ok(())
    }
}

fn cond_matches(c: &Condition, code: &str) -> bool {
    match c {
        Condition::Others => code != "57014" && code != "P0004",
        Condition::Code(want) => {
            if want.ends_with("000") {
                code.starts_with(&want[..2])
            } else {
                code == *want
            }
        }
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
