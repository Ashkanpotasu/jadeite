//! Wyrażenia gotowe do policzenia. [`Binder`] zamienia składnię (AST) na [`Bound`]:
//! kolumny na numery, literały na wartości, i sprawdza typy według reguł PostgreSQL.
//! [`eval`] liczy wynik dla konkretnego wiersza, z logiką trójwartościową NULL.

use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
use crate::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use super::aggregate::UserAggregate;
use super::arrayfn::{self, ArrayCall, Part};
use super::ast::{Volatility, AggSpec, BinOp, Expr, Name, ObjectName, Over, Select, Subscript, TypeName};
use super::catalog::{Objects, Sequence, Table, UserType, View};
use super::collation::{self, Collation, Derivation, NamedCollation};
use super::view::Recorder;
use super::mac;
use super::money;
use super::net;
use super::numeric::Numeric;
use super::builtin;
use super::stats::Regression;
use super::plan::{self, Context, SelectPlan, SortKey};
use super::orderedset::{self, OrderedSet};
use super::operator::{self, Operators};
use super::privileges::{self, ask::{Ask, Directory}};
use super::record::{self, RecordOp, eval_record};
use super::sqljson::{self, SqlJson};
use super::rowcmp;
use super::run::Results;
use super::datetime::{self, DAY, words};
use super::composite;
use super::domain::{self, DomainCheckExpr, DomainMap};
use super::enum_type;
use super::seqmem;
use super::zone;
use super::func::{self, Call};
use super::oid::RegKind;
use super::pg::{self, Dump, PgCall};
use super::interval::{self, Interval, IntervalFields};
use super::jsonfn::{self, JsonCall};
use super::tsfn::{self, TsCall, TsFn};
use super::range::RangeKind;
use super::geofn;
use super::rangefn;
use super::vecfn::{self, VecCall};
use super::sets::Ctes;
use super::expand;
use super::srf::FuncScan;
use super::window::Window;
use super::routine::{self, CallArgs, Conflict, Function, Names, UserCall};
use super::types::{DataType, Value, can_cast, cast, float_overflow, int_value, out_of_range, parse_text, real};
use crate::error::{Error, Result, sql_err, sql_err_at, no_match, unknown_type};
use super::roles::{RoleCall, RoleFn, Roles};
use crate::advisory::{Advisory, Key};
use crate::pager::PageRead;

#[derive(Debug, Clone, PartialEq)]
pub enum Bound {
    Const(Value),
    /// Parametr `$n` (od 0) w planie wspólnym dla wielu wykonań.
    Param(usize),
    Column(usize),
    /// Kolumna zapytania zewnętrznego: o ile poziomów wyżej (od 1) i numer.
    Outer(usize, usize),
    And(Vec<Bound>),
    Or(Vec<Bound>),
    Not(Box<Bound>),
    Compare(BinOp, Collation, Box<Bound>, Box<Bound>),
    Distinct { left: Box<Bound>, right: Box<Bound>, not: bool, collation: Collation },
    /// Działanie arytmetyczne z typem wyniku.
    Math(BinOp, DataType, Box<Bound>, Box<Bound>),
    Neg(DataType, Box<Bound>),
    /// Łączenie tekstów albo `BYTEA`.
    Concat(Box<Bound>, Box<Bound>),
    IsNull { expr: Box<Bound>, not: bool },
    IsBool { expr: Box<Bound>, value: bool, not: bool },
    Like(Box<LikeExpr>),
    In(Box<InExpr>),
    Between(Box<BetweenExpr>),
    Cast { expr: Box<Bound>, to: DataType, explicit: bool },
    Coalesce(Vec<Bound>),
    NullIf(Box<Bound>, Box<Bound>, Collation),
    Func(Func, Box<Bound>, Option<Box<Bound>>),
    /// Wynik agregatu o tym numerze (zastępowany przez [`Bound::over_groups`]).
    Agg(usize),
    /// Wynik funkcji okna o tym numerze (zastępowany przez [`Bound::over_windows`]).
    Window(usize),
    /// Wynik funkcji zwracającej wiersze o tym numerze (zastępowany przez [`Bound::over_srfs`]).
    Srf(usize),
    NextVal(SequenceRef),
    /// `setval(sekwencja, wartość, czy_już_wydana)`
    SetVal(SequenceRef, Box<Bound>, bool),
    /// `currval(sekwencja)`; bez sekwencji `lastval()`.
    CurrVal(Option<SequenceRef>),
    /// Losowy UUID w wersji 4 albo (`true`) 7, ułożony według czasu.
    RandomUuid(bool),
    /// `pg_create_restore_point(nazwa)` (8e). W `Box` – rzadkie.
    RestorePoint(Box<RestorePoint>),
    /// `pg_advisory_lock` i odmiany.
    Advisory(Box<AdvisoryCall>),
    /// `current_user`, `pg_has_role` i podobne.
    Role(Box<RoleCall>),
    /// Funkcja katalogu (`pg_get_indexdef`, `obj_description`) albo rzutowanie na `reg*`.
    Pg(Box<PgCall>),
    /// Pary (warunek, wynik) i ELSE. Z `operand` zamiast warunków są wartości do porównania z nim.
    /// W `Box`, żeby nie powiększać każdego węzła wyrażenia.
    Case(Box<Case>),
    Subquery(Box<Subquery>),
    /// Operator lub funkcja JSON.
    Json(Box<JsonCall>),
    /// Funkcja skalarna z `func` (tekst, liczby, daty).
    Call(Box<Call>),
    /// Funkcja lub operator wyszukiwania pełnotekstowego.
    Ts(Box<TsCall>),
    /// Funkcja lub operator wektorów albo ciągów bitów.
    Vec(Box<VecCall>),
    /// `ARRAY[...]`, indeksy i wycinki tablic, `ANY`/`ALL` z tablicą, przypisanie do elementu.
    Array(Box<ArrayCall>),
    /// Funkcja użytkownika.
    User(Box<UserCall>),
    /// Wiersz jako wartość i jego pola.
    Record(Box<RecordOp>),
    SqlJson(Box<SqlJson>),
    /// Sprawdzenie ograniczeń domeny (`CAST`, `INSERT`, `UPDATE`, argument funkcji).
    DomainCheck(Box<DomainCheckExpr>),
}

const _: () = assert!(std::mem::size_of::<Bound>() <= 40);

#[derive(Debug, Clone, PartialEq)]
pub struct LikeExpr {
    pub expr: Bound,
    pub pattern: Bound,
    pub escape: Option<Bound>,
    pub not: bool,
    pub ci: bool,
    pub collation: Collation,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InExpr {
    pub expr: Bound,
    pub list: Vec<Bound>,
    pub not: bool,
    pub collation: Collation,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BetweenExpr {
    pub expr: Bound,
    pub low: Bound,
    pub high: Bound,
    pub not: bool,
    /// `BETWEEN SYMMETRIC`: granice w dowolnej kolejności.
    pub symmetric: bool,
    pub collation: Collation,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Case {
    operand: Option<Bound>,
    whens: Vec<(Bound, Bound)>,
    otherwise: Bound,
    collation: Collation,
}

impl Case {
    /// `CASE WHEN when THEN then ELSE otherwise END`.
    pub fn choice(when: Bound, then: Bound, otherwise: Bound) -> Case {
        Case { operand: None, whens: vec![(when, then)], otherwise, collation: Collation::default() }
    }
}

/// Podzapytanie w wyrażeniu.
#[derive(Debug, Clone)]
pub struct Subquery {
    pub kind: SubqueryKind,
    pub plan: Arc<SelectPlan>,
    /// Użyte kolumny zapytań zewnętrznych: (poziom od 1, numer). Puste = jeden wynik dla
    /// wszystkich wierszy, trzymany w `cache`.
    pub outer: Vec<(usize, usize)>,
    pub cache: Arc<OnceLock<Results>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SubqueryKind {
    Scalar,
    Exists,
    /// `wyrażenie op ANY/ALL (...)`
    Compare { expr: Bound, op: BinOp, all: bool, collation: Collation },
    /// To samo dla operatora innego niż porównanie (`x LIKE ANY (SELECT ...)`).
    Test { expr: Bound, test: Quantifier },
    /// `(a, b) op ANY/ALL (SELECT x, y ...)`; `single`: `(a, b) op (SELECT x, y ...)`, czyli najwyżej jeden wiersz
    CompareRow { exprs: Vec<Bound>, op: BinOp, all: bool, single: bool, collations: Vec<Collation> },
    /// `ARRAY(SELECT ...)` z typem elementów (bez parametrów typu).
    Array(DataType),
    /// Kolumna `index` wiersza z `SET (a, b) = (SELECT ...)`; wiersz jest wspólny dla wszystkich kolumn.
    Column { index: usize, row: SharedRow },
}

/// `x op ANY/ALL` dla operatora innego niż porównanie: warunek na jednej wartości z prawej strony.
#[derive(Debug, Clone, PartialEq)]
pub struct Quantifier {
    /// Kolumna 0 to `x`, kolumna 1 to wartość z prawej strony (nie kolumny zapytania; patrz [`Bound::any_check`]).
    test: Box<Bound>,
    all: bool,
}

impl Quantifier {
    /// Warunek i lewa strona do policzenia. `elem` i `deriv` opisują wartości z prawej strony, a `array` mówi, czy to tablica, czy
    /// podzapytanie (PostgreSQL ma dla nich różne błędy).
    pub fn new(op: &dyn Fn(Typed, Typed) -> Result<Typed>, all: bool, left: Typed, elem: DataType, deriv: Derivation, array: bool) -> Result<(Quantifier, Bound)> {
        // literał bez typu zostaje w warunku, bo typ nadaje mu dopiero operator
        let x = if left.1 == Ty::Unknown { left.0.clone() } else { Bound::Column(0) };
        let (test, ty, _) = op((x, left.1, left.2), (Bound::Column(1), Ty::Is(elem), deriv))?;
        if ty != Ty::Is(DataType::Boolean) {
            return Err(match array {
                true => sql_err("42809", "op ANY/ALL (array) requires operator to yield boolean"),
                false => sql_err("42804", format!("row comparison operator must yield type boolean, not type {}", ty.name())),
            });
        }
        Ok((Quantifier { test: Box::new(test), all }, left.0))
    }

    /// Wynik z logiką trójwartościową, jak [`quantified_with`].
    pub fn eval<'v>(&self, left: Value, values: impl Iterator<Item = &'v Value>, cx: Subqueries) -> Result<Value> {
        let mut row = [left, Value::Null];
        let mut result = Some(self.all);
        for v in values {
            super::super::interrupt::check()?;
            row[1] = v.clone();
            match eval_bool(&self.test, &row, cx)? {
                Some(r) if r != self.all => return Ok(Value::Boolean(!self.all)),
                None => result = None,
                _ => {}
            }
        }
        Ok(result.map_or(Value::Null, Value::Boolean))
    }
}

/// Wiersz podzapytania liczony raz dla wszystkich kolumn z `SET (a, b) = (SELECT ...)`. Każda kolumna zabiera swoją wartość; gdy
/// sięga po nią drugi raz, zaczął się następny wiersz celu i podzapytanie trzeba policzyć od nowa.
#[derive(Debug, Clone, Default)]
pub struct SharedRow(pub Arc<Mutex<Vec<Option<Value>>>>);

impl PartialEq for SharedRow {
    fn eq(&self, o: &SharedRow) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
}

impl PartialEq for Subquery {
    fn eq(&self, o: &Subquery) -> bool {
        Arc::ptr_eq(&self.plan, &o.plan) && self.kind == o.kind
    }
}

#[derive(Debug, Clone)]
pub struct SequenceRef(Arc<Sequence>);

impl PartialEq for SequenceRef {
    fn eq(&self, o: &SequenceRef) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
}

/// Proste funkcje: NULL w argumencie daje NULL.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Func {
    Lower,
    Upper,
    Length,
    Abs,
    Round,
}

/// Agregat: funkcja, argument (brak dla `count(*)`) i czy liczyć tylko różne wartości.
#[derive(Debug, Clone, PartialEq)]
pub struct Aggregate {
    pub kind: AggKind,
    pub arg: Option<Bound>,
    pub arg2: Option<Bound>,
    pub distinct: bool,
    pub filter: Option<Bound>,
    pub order: Vec<SortKey>,
    /// Argumenty w nawiasie agregatu z `WITHIN GROUP`. Liczone raz na grupę, na wierszu z wartościami kluczy (jak HAVING), dlatego nie ma
    /// ich w [`Aggregate::exprs`].
    pub direct: Vec<Bound>,
    pub collation: Collation,
    pub deriv: Derivation,
    /// Tylko przy [`AggKind::User`].
    pub user: Option<Box<UserAggregate>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AggKind {
    Count,
    /// Suma z typem wyniku.
    Sum(DataType),
    Avg(DataType),
    Min,
    Max,
    BoolAnd,
    BoolOr,
    /// `jsonb_agg`: tablica wszystkich wartości (także NULL jako `null`).
    /// `strict` (`*_strict`, `ABSENT ON NULL`) pomija NULL-e.
    JsonbAgg { strict: bool },
    /// `jsonb_object_agg`: pary (klucz, wartość); `unique` = powtórzony klucz jest błędem.
    JsonbObjectAgg { strict: bool, unique: bool },
    /// `json_agg`: tablica `json` (zachowuje oryginalny tekst `json` i kolejność).
    JsonAgg { array: bool, strict: bool },
    /// `xmlagg`: kawałki jeden za drugim, jak `XMLCONCAT`.
    XmlAgg,
    /// `json_object_agg`: obiekt `json` (zachowuje formatowanie i kolejność kluczy).
    JsonObjectAgg { strict: bool, unique: bool },
    /// `variance`, `stddev` i odmiany: dokładnie na `numeric` (`exact`) albo na `double precision`; `sample` = dzielenie przez n − 1,
    /// `root` = pierwiastek z wariancji.
    Variance { exact: bool, sample: bool, root: bool },
    /// `string_agg(text, text)`.
    StringAggText,
    /// `string_agg(bytea, bytea)`.
    StringAggBytes,
    /// `array_agg`: zbiera elementy (także NULL) albo tablice o wymiar mniejsze (`array = true`).
    ArrayAgg { elem: DataType, array: bool, distinct: bool },
    /// `bit_and`, `bit_or`, `bit_xor`.
    Bits(BinOp),
    /// `range_agg`: wszystkie zakresy (albo wielozakresy) złożone w jeden wielozakres.
    RangeAgg(RangeKind),
    /// `range_intersect_agg`: część wspólna.
    RangeIntersect,
    /// `any_value`: pierwsza wartość różna od NULL.
    AnyValue,
    /// `corr`, `covar_*`, `regr_*` na parach `(y, x)`.
    Regression(Regression),
    /// Agregat z `WITHIN GROUP`; sortowane wartości są w `order`.
    OrderedSet(OrderedSet),
    /// `GROUPING(...)`: liczba zależna tylko od zestawu grupowania. Argumenty stoją w `order`, dopóki planer nie zamieni ich na numery kluczy.
    Grouping,
    /// Agregat użytkownika ([`Aggregate::user`]).
    User,
}

const AGGREGATE_NOT_HERE: &str = "aggregate functions are not allowed here (WHERE, GROUP BY, values or inside another aggregate)";

pub fn is_aggregate(name: &str) -> bool {
    matches!(
        name,
        "count"
            | "sum"
            | "avg"
            | "min"
            | "max"
            | "bool_and"
            | "bool_or"
            | "every"
            | "variance"
            | "var_samp"
            | "var_pop"
            | "stddev"
            | "stddev_samp"
            | "stddev_pop"
            | "bit_and"
            | "bit_or"
            | "bit_xor"
            | "any_value"
            | "range_agg"
            | "range_intersect_agg"
            | "corr"
            | "covar_pop"
            | "covar_samp"
            | "regr_avgx"
            | "regr_avgy"
            | "regr_count"
            | "regr_intercept"
            | "regr_r2"
            | "regr_slope"
            | "regr_sxx"
            | "regr_sxy"
            | "regr_syy"
            | "jsonb_agg"
            | "jsonb_agg_strict"
            | "jsonb_object_agg"
            | "jsonb_object_agg_strict"
            | "jsonb_object_agg_unique"
            | "jsonb_object_agg_unique_strict"
            | "json_agg"
            | "json_agg_strict"
            | "json_object_agg"
            | "json_object_agg_strict"
            | "json_object_agg_unique"
            | "json_object_agg_unique_strict"
            | "string_agg"
            | "xmlagg"
            | "array_agg"
    )
}

impl Aggregate {
    /// Agregat, którego wynik zależy od kolejności dodawania wierszy (liczby zmiennoprzecinkowe, wektory, tablice, JSON, string_agg, ORDER BY).
    pub fn order_sensitive(&self) -> bool {
        !self.order.is_empty()
            || matches!(
                self.kind,
                AggKind::Sum(DataType::Double | DataType::Real | DataType::Vector(_) | DataType::HalfVec(_))
                    | AggKind::Avg(DataType::Double | DataType::Vector(_) | DataType::HalfVec(_))
                    | AggKind::Variance { exact: false, .. }
                    | AggKind::Regression(_)
                    | AggKind::AnyValue
                    | AggKind::ArrayAgg { .. }
                    | AggKind::JsonbAgg { .. }
                    | AggKind::JsonbObjectAgg { .. }
                    | AggKind::JsonAgg { .. }
                    | AggKind::XmlAgg
                    | AggKind::JsonObjectAgg { .. }
                    | AggKind::StringAggText
                    | AggKind::StringAggBytes
                    | AggKind::User
            )
    }

    pub fn exprs(&self) -> impl Iterator<Item = &Bound> {
        self.arg
            .iter()
            .chain(self.arg2.iter())
            .chain(self.filter.iter())
            .chain(self.order.iter().map(|s| &s.expr))
    }

    pub fn exprs_mut(&mut self) -> impl Iterator<Item = &mut Bound> {
        self.arg
            .iter_mut()
            .chain(self.arg2.iter_mut())
            .chain(self.filter.iter_mut())
            .chain(self.order.iter_mut().map(|s| &mut s.expr))
    }
}

/// Zapamiętuje agregat (taki sam liczony jest raz) i zwraca odwołanie do jego wyniku.
pub fn keep_aggregate(list: &RefCell<Vec<Aggregate>>, agg: Aggregate, result: DataType) -> Typed {
    let deriv = agg.deriv.clone();
    let mut list = list.borrow_mut();
    let i = list.iter().position(|a| *a == agg).unwrap_or_else(|| {
        list.push(agg);
        list.len() - 1
    });
    (Bound::Agg(i), Ty::Is(result), deriv)
}

/// Funkcja blokad doradczych (opis w `advisory.rs`).
#[derive(Debug, Clone)]
pub struct AdvisoryCall {
    kind: AdvisoryKind,
    /// Numer blokady: jeden `bigint` albo dwa `integer`.
    args: Vec<Bound>,
    locks: Arc<Advisory>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum AdvisoryKind {
    Lock { shared: bool, xact: bool, wait: bool },
    Unlock { shared: bool },
    UnlockAll,
}

impl PartialEq for AdvisoryCall {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind && self.args == other.args
    }
}

impl AdvisoryKind {
    fn of(name: &str) -> Option<AdvisoryKind> {
        let lock = |shared, xact, wait| Some(AdvisoryKind::Lock { shared, xact, wait });
        match name.strip_prefix("pg_")? {
            "advisory_lock" => lock(false, false, true),
            "advisory_lock_shared" => lock(true, false, true),
            "advisory_xact_lock" => lock(false, true, true),
            "advisory_xact_lock_shared" => lock(true, true, true),
            "try_advisory_lock" => lock(false, false, false),
            "try_advisory_lock_shared" => lock(true, false, false),
            "try_advisory_xact_lock" => lock(false, true, false),
            "try_advisory_xact_lock_shared" => lock(true, true, false),
            "advisory_unlock" => Some(AdvisoryKind::Unlock { shared: false }),
            "advisory_unlock_shared" => Some(AdvisoryKind::Unlock { shared: true }),
            "advisory_unlock_all" => Some(AdvisoryKind::UnlockAll),
            _ => None,
        }
    }
}

pub fn is_advisory(name: &str) -> bool {
    AdvisoryKind::of(name).is_some()
}

impl AdvisoryCall {
    fn run(&self, row: &[Value], cx: Subqueries) -> Result<Value> {
        let mut key = [0i64; 2];
        for (k, a) in key.iter_mut().zip(&self.args) {
            match eval(a, row, cx)?.as_i64() {
                Some(n) => *k = n,
                None => return Ok(Value::Null),
            }
        }
        let key = if self.args.len() == 2 { Key::Two(key[0] as i32, key[1] as i32) } else { Key::One(key[0]) };
        let session = super::seqmem::current_session()
            .ok_or_else(|| sql_err("0A000", "advisory locks require a session: execute the statement through Db::session()"))?;
        let holder = &session.advisory;
        let nothing = Value::Text(String::new()); // `void`
        Ok(match self.kind {
            AdvisoryKind::Lock { shared, xact, wait } => {
                let taken = holder.acquire(&self.locks, key, shared, xact, wait)?;
                if wait { nothing } else { Value::Boolean(taken) }
            }
            AdvisoryKind::Unlock { shared } => {
                let released = holder.release(&self.locks, key, shared);
                if !released {
                    let message = format!("you don't own a lock of type {}", if shared { "ShareLock" } else { "ExclusiveLock" });
                    routine::emit_notice(routine::Notice { code: "01000", message, detail: None, hint: None });
                }
                Value::Boolean(released)
            }
            AdvisoryKind::UnlockAll => {
                holder.release_all(&self.locks);
                nothing
            }
        })
    }
}

/// Punkt przywracania: nazwa trafia do `sink`, a po instrukcji do transakcji piszącej (`WriteView::restore_point`).
#[derive(Debug, Clone)]
pub struct RestorePoint {
    pub name: Bound,
    pub sink: Arc<Mutex<Vec<String>>>,
    /// Wynik funkcji: pozycja w postaci `pg_lsn` z PostgreSQL (`X/Y`) – u nas numer transakcji, która zapisze punkt.
    pub position: String,
}

impl PartialEq for RestorePoint {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && Arc::ptr_eq(&self.sink, &other.sink)
    }
}

impl Bound {
    fn children_mut(&mut self) -> Vec<&mut Bound> {
        match self {
            Bound::Const(_) | Bound::Param(_) | Bound::Column(_) | Bound::Outer(..) | Bound::Agg(_) | Bound::Window(_) | Bound::Srf(_) | Bound::NextVal(_) | Bound::CurrVal(_) | Bound::RandomUuid(_) => vec![],
            Bound::And(l) | Bound::Or(l) | Bound::Coalesce(l) => l.iter_mut().collect(),
            Bound::Not(e) | Bound::Neg(_, e) | Bound::SetVal(_, e, _) => vec![e],
            Bound::RestorePoint(r) => vec![&mut r.name],
            Bound::Advisory(c) => c.args.iter_mut().collect(),
            Bound::Role(c) => c.args.iter_mut().collect(),
            Bound::Pg(c) => c.args.iter_mut().collect(),
            Bound::IsNull { expr, .. } | Bound::IsBool { expr, .. } | Bound::Cast { expr, .. } => vec![expr],
            Bound::Func(_, e, arg) => std::iter::once(&mut **e).chain(arg.as_deref_mut()).collect(),
            Bound::Compare(_, _, l, r) | Bound::Math(_, _, l, r) | Bound::Concat(l, r) | Bound::NullIf(l, r, _) => {
                vec![l, r]
            }
            Bound::Distinct { left, right, .. } => vec![left, right],
            Bound::Like(l) => [&mut l.expr, &mut l.pattern].into_iter().chain(l.escape.as_mut()).collect(),
            Bound::In(i) => std::iter::once(&mut i.expr).chain(&mut i.list).collect(),
            Bound::Between(b) => vec![&mut b.expr, &mut b.low, &mut b.high],
            Bound::Case(c) => {
                c.whens.iter_mut().flat_map(|(w, t)| [w, t]).chain([&mut c.otherwise]).chain(&mut c.operand).collect()
            }
            Bound::Subquery(q) => match &mut q.kind {
                SubqueryKind::Compare { expr, .. } | SubqueryKind::Test { expr, .. } => vec![expr],
                SubqueryKind::CompareRow { exprs, .. } => exprs.iter_mut().collect(),
                _ => vec![],
            },
            Bound::Json(c) => c.args.iter_mut().collect(),
            Bound::Call(c) => c.args.iter_mut().collect(),
            Bound::Ts(c) => c.args.iter_mut().collect(),
            Bound::Vec(c) => c.args.iter_mut().collect(),
            Bound::Array(c) => c.args.iter_mut().collect(),
            Bound::User(c) => c.args.iter_mut().collect(),
            Bound::Record(r) => r.children_mut(),
            Bound::SqlJson(c) => c.args.iter_mut().collect(),
            // Uwaga: `d.checks` używa syntetycznej kolumny 0 (`VALUE`), więc chodzimy tylko po `d.expr`!
            Bound::DomainCheck(d) => vec![&mut d.expr],
        }
    }

    /// Czy to wyrażenie lub któraś jego część spełnia warunek? Nie wchodzi do planów podzapytań.
    pub fn any(&self, test: &dyn Fn(&Bound) -> bool) -> bool {
        // proste przypadki bez kopiowania – najczęstsze i na gorącej ścieżce
        match self {
            e if test(e) => true,
            Bound::Const(_) | Bound::Param(_) | Bound::Column(_) | Bound::Outer(..) => false,
            Bound::And(l) | Bound::Or(l) => l.iter().any(|e| e.any(test)),
            Bound::Compare(_, _, l, r) | Bound::Math(_, _, l, r) => l.any(test) || r.any(test),
            e => e.clone().children_mut().iter().any(|c| c.any(test)),
        }
    }

    /// Sprawdzenia domen i warunek [`Quantifier`] ukryte w tym węźle. Ich kolumna 0 to sprawdzana wartość, więc [`any`](Bound::any) do nich nie wchodzi.
    pub fn any_check(&self, test: &dyn Fn(&Bound) -> bool) -> bool {
        match self {
            Bound::SqlJson(c) => c.checks().any(test),
            Bound::Array(c) if let arrayfn::ArrayFn::QuantifiedTest(q) = &c.f => q.test.any(test),
            Bound::Subquery(s) if let SubqueryKind::Test { test: q, .. } = &s.kind => q.test.any(test),
            Bound::Record(r) if let RecordOp::Cast { row, .. } = &**r => row.checks().any(test),
            _ => false,
        }
    }

    /// Wyrażenie bez kolumn, podzapytań i funkcji użytkownika (także tych z `CHECK` domeny) oraz bez efektów ubocznych ma jedną, znaną już
    /// wartość. Wolno je liczyć w trakcie wyboru klucza, gdy źródło stron jest zajęte.
    pub fn is_const(&self) -> bool {
        !self.is_volatile()
            && !self.has_subquery()
            && !self.any(&|e| matches!(e, Bound::Column(_) | Bound::Outer(..) | Bound::Agg(_) | Bound::Window(_) | Bound::Srf(_)))
    }

    /// Wynik zależy tylko od argumentów (IMMUTABLE w PostgreSQL) – warunek użycia w indeksie.
    pub fn is_immutable(&self) -> bool {
        !self.is_volatile()
            && !self.any(&|e| {
                matches!(e, Bound::Role(_) | Bound::Pg(_))
                    || matches!(e, Bound::Call(c) if c.stable)
                    || matches!(e, Bound::Ts(c) if c.stable)
                    || matches!(e, Bound::User(c) if c.func.volatility != Volatility::Immutable)
                    || matches!(e, Bound::DomainCheck(d) if d.checks.any(&|b| !b.is_immutable()))
                    || e.any_check(&|c| !c.is_immutable())
            })
    }

    /// Każde policzenie może dać inny wynik, więc nie wolno zmieniać, ile razy się liczy.
    pub fn is_volatile(&self) -> bool {
        self.any(&|e| match e {
            Bound::NextVal(_) | Bound::SetVal(..) | Bound::CurrVal(_) | Bound::RandomUuid(_) | Bound::RestorePoint(_) | Bound::Advisory(_) => true,
            Bound::Call(c) => func::is_volatile(c),
            Bound::Array(c) => arrayfn::is_volatile(c),
            Bound::Ts(c) => c.f == TsFn::RewriteBy,
            Bound::User(c) => c.func.volatility == Volatility::Volatile,
            Bound::DomainCheck(d) => d.checks.any(&Bound::is_volatile),
            e => e.any_check(&Bound::is_volatile),
        })
    }

    /// Czy policzenie czyta bazę: podzapytanie albo funkcja użytkownika? Takie wyrażenie wymaga [`Subqueries`].
    pub fn has_subquery(&self) -> bool {
        self.any(&|e| matches!(e, Bound::Subquery(_) | Bound::User(_)) || matches!(e, Bound::DomainCheck(d) if d.calls) || matches!(e, Bound::Pg(c) if c.reads_pages()) || matches!(e, Bound::Ts(c) if c.f == TsFn::RewriteBy) || e.asks_transaction() || e.any_check(&Bound::has_subquery))
    }

    /// Czy to samo wywołanie `txid_current()` albo podobnej funkcji?
    pub fn asks_transaction(&self) -> bool {
        matches!(self, Bound::Call(c) if matches!(c.f, func::Scalar::Table(builtin::F::Transaction { .. })))
    }

    /// Podmienia odwołania do kolumn wiersza, także te z wnętrza podzapytań. `level` mówi, gdzie
    /// jest ten wiersz: 0 = bieżące zapytanie, 1 = zapytanie zewnętrzne itd.
    /// `f` zwraca nową kolumnę (`Column`) albo stałą.
    pub fn map_columns(&mut self, level: usize, f: &mut dyn FnMut(usize) -> Bound) {
        match self {
            Bound::Column(c) if level == 0 => *self = f(*c),
            Bound::Outer(l, c) if *l == level => {
                *self = match f(*c) {
                    Bound::Column(c) => Bound::Outer(level, c),
                    e => e,
                }
            }
            _ => self.children_mut().into_iter().for_each(|c| c.map_columns(level, f)),
        }
        if let Bound::Subquery(q) = self {
            q.map_outer(level + 1, f);
        }
    }

    /// Dodaje `by` do poziomu kolumn zewnętrznych od poziomu `from` (wyrażenie trafia do podzapytania leżącego głębiej).
    pub fn shift_outer(&mut self, from: usize, by: usize) {
        match self {
            Bound::Outer(l, _) if *l >= from => *l += by,
            _ => self.children_mut().into_iter().for_each(|c| c.shift_outer(from, by)),
        }
        if let Bound::Subquery(q) = self
            && q.outer.iter().any(|o| o.0 > from)
        {
            let mut plan = (*q.plan).clone();
            plan.each_expr(&mut |e| e.shift_outer(from + 1, by));
            q.outer = plan.outer_columns();
            q.plan = Arc::new(plan);
            q.cache = Arc::default();
        }
    }

    /// Zamienia wyrażenie nad wierszami tabeli na wyrażenie nad wynikiem grupowania:
    /// `keys` to kolumny 0.., agregaty są zaraz za nimi. `Err(c)` = kolumna `c` spoza GROUP BY.
    pub fn over_groups(&mut self, keys: &[Bound]) -> std::result::Result<(), usize> {
        // stała nigdy nie jest kluczem wewnątrz wyrażenia (całe kolumny wyniku sprawdza `plan::select`)
        if matches!(self, Bound::Const(_) | Bound::Param(_)) {
            return Ok(());
        }
        if let Some(i) = keys.iter().position(|k| k == self) {
            *self = Bound::Column(i);
            return Ok(());
        }
        match self {
            Bound::Column(c) => return Err(*c),
            Bound::Agg(i) => {
                *self = Bound::Column(keys.len() + *i);
                return Ok(());
            }
            _ => self.children_mut().into_iter().try_for_each(|c| c.over_groups(keys))?,
        }
        if let Bound::Subquery(q) = self {
            let mut missing = None;
            q.map_outer(1, &mut |c| match keys.iter().position(|k| *k == Bound::Column(c)) {
                Some(i) => Bound::Column(i),
                None => {
                    missing = Some(c);
                    Bound::Column(c)
                }
            });
            return missing.map_or(Ok(()), Err);
        }
        Ok(())
    }

    /// Wyniki funkcji okna są kolumnami za wierszem o szerokości `width`.
    pub fn over_windows(&mut self, width: usize) {
        match self {
            Bound::Window(i) => *self = Bound::Column(width + *i),
            e => e.children_mut().into_iter().for_each(|c| c.over_windows(width)),
        }
    }

    /// Wyniki funkcji zwracających wiersze są kolumnami; `None` = liczona w późniejszym etapie.
    pub fn over_srfs(&mut self, columns: &[Option<usize>]) {
        match self {
            Bound::Srf(i) => {
                if let Some(c) = columns[*i] {
                    *self = Bound::Column(c);
                }
            }
            e => e.children_mut().into_iter().for_each(|c| c.over_srfs(columns)),
        }
    }

    pub fn has_window(&self) -> bool {
        self.any(&|e| matches!(e, Bound::Window(_)))
    }

    pub fn has_aggregate(&self) -> bool {
        self.any(&|e| matches!(e, Bound::Agg(_)))
    }

    /// Numery użytych kolumn bieżącego wiersza (także użytych w podzapytaniach).
    pub fn columns(&self, out: &mut Vec<usize>) {
        match self {
            Bound::Const(_) | Bound::Param(_) => {}
            Bound::Column(c) => out.push(*c),
            // bez kopiowania: liczone przy każdym wykonaniu zapytania (`Query::prune`)
            Bound::Compare(_, _, l, r) | Bound::Math(_, _, l, r) => {
                l.columns(out);
                r.columns(out);
            }
            Bound::And(l) | Bound::Or(l) => l.iter().for_each(|e| e.columns(out)),
            Bound::IsNull { expr, .. } | Bound::Cast { expr, .. } => expr.columns(out),
            Bound::DomainCheck(d) => d.expr.columns(out),
            Bound::Func(_, e, arg) => {
                e.columns(out);
                arg.iter().for_each(|a| a.columns(out));
            }
            Bound::Json(c) => c.args.iter().for_each(|e| e.columns(out)),
            Bound::Call(c) => c.args.iter().for_each(|e| e.columns(out)),
            Bound::Record(r) => r.columns(out),
            Bound::SqlJson(c) => c.args.iter().for_each(|e| e.columns(out)),
            e => {
                if let Bound::Subquery(q) = e {
                    out.extend(q.outer.iter().filter(|o| o.0 == 1).map(|o| o.1));
                }
                e.clone().children_mut().iter().for_each(|c| c.columns(out));
            }
        }
    }

    /// Odwołania do zapytań zewnętrznych: (poziom, kolumna).
    pub fn outer_columns(&mut self, out: &mut Vec<(usize, usize)>) {
        match self {
            Bound::Outer(l, c) => out.push((*l, *c)),
            e => {
                if let Bound::Subquery(q) = e {
                    out.extend(q.outer.iter().filter(|o| o.0 > 1).map(|o| (o.0 - 1, o.1)));
                }
                e.children_mut().into_iter().for_each(|c| c.outer_columns(out));
            }
        }
    }
}

impl SubqueryKind {
    /// Sortowania porównywanych kolumn (puste = domyślne).
    pub fn collations(&self) -> &[Collation] {
        match self {
            SubqueryKind::Compare { collation, .. } => std::slice::from_ref(collation),
            SubqueryKind::CompareRow { collations, .. } => collations,
            _ => &[],
        }
    }
}

impl Subquery {
    pub fn new(kind: SubqueryKind, plan: SelectPlan) -> Subquery {
        let outer = plan.outer_columns();
        Subquery { kind, plan: Arc::new(plan), outer, cache: Arc::default() }
    }

    /// [`Bound::map_columns`] dla planu podzapytania.
    fn map_outer(&mut self, level: usize, f: &mut dyn FnMut(usize) -> Bound) {
        if !self.outer.iter().any(|o| o.0 == level) {
            return;
        }
        let mut plan = (*self.plan).clone();
        plan.each_expr(&mut |e| e.map_columns(level, f));
        self.outer = plan.outer_columns();
        self.plan = Arc::new(plan);
        self.cache = Arc::default();
    }

    /// Plan dla konkretnego wiersza zewnętrznego: jego kolumny stają się stałymi, więc
    /// podzapytanie może użyć ich do szukania po kluczu lub indeksie.
    pub fn plan_for(&self, row: &[Value]) -> Arc<SelectPlan> {
        if self.outer.is_empty() {
            return self.plan.clone();
        }
        let mut plan = (*self.plan).clone();
        plan.each_expr(&mut |e| e.map_columns(1, &mut |c| Bound::Const(row[c].clone())));
        Arc::new(plan)
    }
}

/// Typ w trakcie analizy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ty {
    /// Literał `'...'` lub NULL – przyjmie typ z kontekstu.
    Unknown,
    Is(DataType),
}

impl Ty {
    pub fn name(self) -> Cow<'static, str> {
        match self {
            Ty::Unknown => "unknown".into(),
            Ty::Is(t) => t.shown(),
        }
    }
}

pub type Typed = (Bound, Ty, Derivation);

pub fn typed(e: Bound, ty: Ty) -> Typed {
    (e, ty, Derivation::None)
}

pub const BOOL: Ty = Ty::Is(DataType::Boolean);

pub fn no_operator(op: &str, l: Ty, r: Ty) -> Error {
    no_match(format!("operator does not exist: {} {op} {}", l.name(), r.name()))
}

/// Zamienia literał bez typu na wartość typu `t`; inne wyrażenia zostawia bez zmian.
pub fn coerce((e, ty, d): Typed, t: DataType) -> Result<Typed> {
    if ty != Ty::Unknown {
        return Ok((e, ty, d));
    }
    let next_d = if d == Derivation::None { Derivation::for_ty(Ty::Is(t)) } else { d };
    match (e, ty) {
        (Bound::Const(Value::Text(s)), Ty::Unknown) => {
            let read = || if zone::reads_session(t) { zone::literal(&s, || parse_text(&s, t)) } else { parse_text(&s, t) };
            let v = if zone::is_storing() && words::mentions_clock(&s) { stored_literal(&s, read)? } else { read()? };
            Ok((Bound::Const(v), Ty::Is(t), next_d))
        }
        (e, Ty::Unknown) => {
            if let Bound::Param(i) = e {
                super::exec::infer(i, t);
            }
            Ok((e, Ty::Is(t), next_d)) // NULL
        }
        (e, ty) => Ok((e, ty, next_d)),
    }
}

/// Literał z tekstu, który trafi do katalogu: `'today'` zostałoby tam na zawsze dzisiejszą datą.
#[inline(never)]
fn stored_literal(s: &str, read: impl FnOnce() -> Result<Value>) -> Result<Value> {
    let (v, asked) = words::watch(read);
    if asked {
        return Err(sql_err("0A000", format!("literal \"{s}\" depends on the current time and cannot be stored"))
            .with_hint("Use current_date, current_timestamp or now() instead."));
    }
    v
}

/// Tekst z tabeli zamieniany na datę albo godzinę: `now` i `today` znaczą początek transakcji.
#[inline(never)]
fn text_to_moment(v: Value, to: DataType, explicit: bool, cx: Subqueries) -> Result<Value> {
    let _at = v.as_str().is_some_and(words::mentions_clock).then(|| cx.and_then(RunSubquery::clock)).flatten().map(words::at);
    cast(v, to, explicit)
}

const INTERVAL: DataType = DataType::Interval(IntervalFields::All, None);

fn is_interval(t: DataType) -> bool {
    matches!(t, DataType::Interval(..))
}

fn is_time(t: DataType) -> bool {
    matches!(t, DataType::Time(_))
}

fn is_timetz(t: DataType) -> bool {
    matches!(t, DataType::TimeTz(_))
}

/// Literał bez typu obok interwału albo czasu, jak przy wyborze operatora w PostgreSQL: `ts + '1 day'` to
/// interwał (nie ma `timestamp + timestamp`), `interval * '2'` – liczba. `ts - '1 day'` zostaje znacznikiem
/// czasu (istnieje `timestamp - timestamp`), więc daje błąd – tak samo jak w PostgreSQL.
fn unify_interval(op: BinOp, l: Typed, r: Typed) -> Result<(Typed, Typed)> {
    let target = |known: Ty| match known {
        Ty::Is(t) if op == BinOp::Add && (matches!(t, DataType::Timestamp(_) | DataType::Timestamptz(_)) || is_time(t) || is_timetz(t)) => {
            Some(INTERVAL)
        }
        Ty::Is(t) if matches!(op, BinOp::Mul | BinOp::Div) && is_interval(t) => Some(DataType::Double),
        _ => None,
    };
    Ok(match (l.1, r.1) {
        (Ty::Unknown, known) if let Some(t) = target(known) => (coerce(l, t)?, r),
        (known, Ty::Unknown) if let Some(t) = target(known) => (l, coerce(r, t)?),
        _ => (l, r),
    })
}

/// Typ wyniku działania z interwałem albo różnicy chwil (`timestamp - timestamp`, `time - time`).
fn interval_result(op: BinOp, a: DataType, b: DataType) -> Option<DataType> {
    use BinOp::{Add, Div, Mul, Sub};
    let moment = |t: DataType| match t {
        DataType::Date => DataType::Timestamp(6),
        t => t.general(),
    };
    Some(match (op, a, b) {
        (Add | Sub, a, b) if is_interval(a) && is_interval(b) => INTERVAL,
        (Add | Sub, a, b) if a.is_moment() && is_interval(b) => moment(a),
        (Add, a, b) if is_interval(a) && b.is_moment() => moment(b),
        (Add | Sub, a, b) if a.is_clock() && is_interval(b) => a.general(),
        (Add, a, b) if is_interval(a) && b.is_clock() => b.general(),
        // data i godzina ze strefą dają chwilę
        (Add, DataType::Date, DataType::TimeTz(_)) | (Add, DataType::TimeTz(_), DataType::Date) => DataType::Timestamptz(6),
        // `time` obok daty albo chwili to po prostu interwał (w PostgreSQL przez niejawne rzutowanie)
        (Add | Sub, a @ DataType::TimeTz(_), b) if is_time(b) => a.general(),
        (Add, a, b @ DataType::TimeTz(_)) if is_time(a) => b.general(),
        (Add | Sub, a, b) if a.is_moment() && is_time(b) => moment(a),
        (Add, a, b) if is_time(a) && b.is_moment() => moment(b),
        (Sub, a, b) if (a.is_moment() && b.is_moment()) || (is_time(a) && is_time(b)) => INTERVAL,
        (Mul, a, b) if (is_interval(a) && b.is_number()) || (a.is_number() && is_interval(b)) => INTERVAL,
        (Div, a, b) if is_interval(a) && b.is_number() => INTERVAL,
        _ => return None,
    })
}

/// Dopasowuje do siebie typy dwóch argumentów (literał przejmuje typ drugiej strony).
pub(super) fn unify(l: Typed, r: Typed) -> Result<(Typed, Typed)> {
    match (l.1, r.1) {
        (Ty::Unknown, Ty::Unknown) => Ok((coerce(l, DataType::Text)?, coerce(r, DataType::Text)?)),
        // porównania `reg*` są w PostgreSQL operatorami typu `oid`, więc literał obok nich to numer, nie nazwa
        (Ty::Unknown, Ty::Is(DataType::Reg(_))) => Ok((coerce(l, DataType::Oid)?, r)),
        (Ty::Is(DataType::Reg(_)), Ty::Unknown) => Ok((l, coerce(r, DataType::Oid)?)),
        // `general`: porównanie z kolumną VARCHAR(5) nie ogranicza długości literału
        (Ty::Unknown, Ty::Is(t)) => Ok((coerce(l, t.storage_type().general())?, r)),
        (Ty::Is(t), Ty::Unknown) => Ok((l, coerce(r, t.storage_type().general())?)),
        _ => Ok((l, r)),
    }
}

/// Dwa argumenty operatora porównania.
pub fn comparable(op: &str, l: Typed, r: Typed) -> Result<(Typed, Typed)> {
    let before = (l.1, r.1);
    let (l, r) = unify(l, r)?;
    match (l.1, r.1) {
        (Ty::Is(a), Ty::Is(b)) if geofn::is_geo(a) || geofn::is_geo(b) => {
            geofn::check_comparable(op, a, b)?;
            Ok((l, r))
        }
        // w PostgreSQL `hstore` nie ma operatorów `<`, `<=`, `>`, `>=` (do B-drzewa służą `#<`, `#<=`, `#>`, `#>=`)
        (Ty::Is(a), Ty::Is(b))
            if matches!(op, "<" | "<=" | ">" | ">=")
                && (a.storage_type() == DataType::Base(super::base_type::BaseKind::Hstore)
                    || b.storage_type() == DataType::Base(super::base_type::BaseKind::Hstore)) =>
        {
            Err(no_operator(op, before.0, before.1))
        }
        // w PostgreSQL porównania tablic wymagają tego samego typu elementów (`anyarray = anyarray`)
        (Ty::Is(a), Ty::Is(b)) if a.is_array() || b.is_array() => {
            let (Some(ea), Some(eb)) = (a.element(), b.element()) else { return Err(no_operator(op, before.0, before.1)) };
            let (ea, eb) = (ea.storage_type(), eb.storage_type());
            let same = ea.general() == eb.general() || (ea.is_string() && eb.is_string() && ea.folds_case() == eb.folds_case());
            if !same || !a.comparable(b) {
                return Err(no_operator(op, before.0, before.1));
            }
            Ok((l, r))
        }
        (Ty::Is(a), Ty::Is(b)) if a.comparable(b) => {
            zone::depends_on_types(a, b);
            zone::depends_on_types(b, a);
            if a.is_row() && b.is_row() {
                record::check_shapes(&l.2, &r.2)?;
            }
            Ok((l, r))
        }
        _ => Err(no_operator(op, before.0, before.1)),
    }
}

/// Przypina błędowi pozycję operatora.
fn at<T>(r: Result<T>, pos: usize) -> Result<T> {
    r.map_err(|e| e.or_at(pos))
}

/// Wspólny typ kilku argumentów (COALESCE): najszersza liczba, tekst albo najdokładniejszy czas.
pub fn common_type(args: Vec<Typed>, what: &str) -> Result<(Vec<Bound>, DataType, Derivation)> {
    let rank = |t: DataType| match t.storage_type().element().unwrap_or_else(|| t.storage_type()) {
        DataType::SmallInt | DataType::Date | DataType::Time(_) | DataType::Cidr | DataType::Reg(_) => 1,
        DataType::Integer | DataType::Timestamp(_) | DataType::TimeTz(_) | DataType::Inet => 2,
        DataType::BigInt | DataType::Timestamptz(_) => 3,
        DataType::Oid | DataType::Numeric(_) => 4,
        // jak w PostgreSQL: real z numeric daje real, z double – double
        DataType::Real => 5,
        DataType::Double => 6,
        // `citext` obok zwykłego tekstu staje się tekstem
        DataType::Text | DataType::Varchar(_) | DataType::Char(_) => 1,
        _ => 0,
    };
    let mut common: Option<DataType> = None;
    let mut deriv = Derivation::None;
    for (_, ty, d) in &args {
        deriv = deriv.combine(d)?;
        let Ty::Is(t) = *ty else { continue };
        common = match common {
            None => Some(t),
            Some(c) if c == t => Some(c),
            Some(c) if !c.comparable(t) || (c.storage_type() == DataType::Record) != (t.storage_type() == DataType::Record) => {
                let msg = format!("{what} types {} and {} cannot be matched", enum_type::display_type_name(c), enum_type::display_type_name(t));
                return Err(sql_err("42804", msg));
            }
            Some(c) => {
                let (cs, ts) = (c.storage_type(), t.storage_type());
                Some(if rank(ts) > rank(cs) {
                    ts.general()
                } else if c != t {
                    cs.general()
                } else {
                    c
                })
            }
        };
    }
    let t = common.unwrap_or(DataType::Text);
    let deriv = deriv.fit(t);
    let mut out = Vec::with_capacity(args.len());
    for a in args {
        let (e, ty, _) = coerce(a, t)?;
        if let Ty::Is(from) = ty {
            zone::depends_on_types(from, t);
        }
        out.push(if ty == Ty::Is(t) { e } else { Bound::Cast { expr: Box::new(e), to: t, explicit: false } });
    }
    Ok((out, t, deriv))
}

/// Ścieżka dla wyrażeń z opisu obiektu leżącego w tym schemacie: ten schemat i `public`, nigdy ścieżka sesji. W pliku jest tylko tekst,
/// więc inaczej ta sama nazwa funkcji znaczyłaby co innego (albo nic) w innej sesji. Nazwy spoza tych schematów mają w tekście
/// dopisany schemat (`names::anchor`).
pub fn stored_path(schema: &str) -> Vec<String> {
    let mut path = vec![schema.to_string()];
    if schema != super::catalog::DEFAULT_SCHEMA {
        path.push(super::catalog::DEFAULT_SCHEMA.to_string());
    }
    path
}

/// Wiąże w `f` wyrażenie zapisane w opisie obiektu ze schematu `schema` ([`stored_path`]).
pub fn in_schema<T>(lookup: Option<&dyn Lookup>, schema: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let Some(lookup) = lookup else { return f() };
    let before = lookup.swap_path(Some(schema));
    let out = f();
    lookup.restore_path(before);
    out
}

/// Numery obiektów zmieniają się razem z nazwą, a opis tabeli wczytuje się bez całego katalogu, więc zapisane wyrażenie (CHECK, DEFAULT, indeks,
/// WHEN...) nie może od nich zależeć.
#[cold]
fn stored_catalog() -> Error {
    sql_err("0A000", "cannot read the system catalogs in a stored expression")
}

/// Dostęp do katalogu podczas analizy instrukcji.
pub struct Session<'a> {
    pager: RefCell<&'a mut (dyn PageRead + 'a)>,
    objects: &'a Objects,
    private: bool,
    /// Transakcja pisząca – tylko w niej wolno używać sekwencji.
    writer: bool,
    /// Ścieżka wyszukiwania schematów (`search_path`).
    search_path: &'a [String],
    /// Ścieżka dla wyrażenia zapisanego w opisie obiektu ([`in_schema`]).
    stored_path: RefCell<Option<Vec<String>>>,
    /// Ile takich wyrażeń jest właśnie wiązanych (jedno w drugim); nie widzą `pg_catalog`.
    stored: Cell<u32>,
    used: RefCell<Vec<Arc<Sequence>>>,
    /// Punkty przywracania (`pg_create_restore_point`) – tylko w SELECT, który zbiera je po wykonaniu.
    points: Option<Arc<Mutex<Vec<String>>>>,
    /// Zbiera nazwy przy planowaniu zapytania widoku (`CREATE VIEW`).
    recorder: Option<Recorder>,
    /// Użyto widoku, którego planu nie wolno zapamiętać (np. z `now()`).
    volatile: Cell<bool>,
    /// Spis dla `pg_catalog`, wspólny dla całej instrukcji.
    dump: RefCell<Option<Arc<Dump>>>,
    operators: OnceCell<Option<Arc<Operators>>>,
    /// Ile zapisanych zapytań (widoków) jest właśnie wiązanych ([`Lookup::plain_operators`]).
    plain: Cell<i32>,
}

impl<'a> Session<'a> {
    pub fn new(pager: &'a mut (dyn PageRead + 'a), objects: &'a Objects, private: bool, writer: bool) -> Session<'a> {
        let search_path = super::settings::default_search_path().as_ref();
        Session { pager: RefCell::new(pager), objects, private, writer, search_path, stored_path: RefCell::new(None), stored: Cell::new(0), used: RefCell::default(), points: None, recorder: None, volatile: Cell::new(false), dump: RefCell::new(None), operators: OnceCell::new(), plain: Cell::new(0) }
    }

    /// Ustawia aktywną ścieżkę wyszukiwania schematów (`search_path`).
    pub fn with_search_path(mut self, search_path: &'a [String]) -> Session<'a> {
        self.search_path = search_path;
        self
    }

    /// Wiąże wyrażenia zapisane w opisie obiektu z tego schematu, np. CHECK albo WHEN ([`stored_path`]).
    pub fn with_stored_path(self, schema: &str) -> Session<'a> {
        self.swap_path(Some(schema));
        self
    }

    /// Wiąże zapisany tekst widoku: operator bez schematu jest w nim wbudowany.
    pub fn with_plain_operators(self) -> Session<'a> {
        self.plain.set(1);
        self
    }

    /// Ścieżka, według której szukane są funkcje, typy, sortowania i sekwencje.
    fn path(&self) -> Cow<'a, [String]> {
        match &*self.stored_path.borrow() {
            Some(p) => Cow::Owned(p.clone()),
            None => Cow::Borrowed(self.search_path),
        }
    }

    /// Zbiera nazwy i zależności (zapytanie widoku).
    pub fn with_recorder(mut self) -> Session<'a> {
        self.recorder = Some(Recorder::default());
        self
    }

    pub fn into_recorder(self) -> Recorder {
        self.recorder.unwrap_or_default()
    }

    /// Czy plan korzysta z widoku, którego planu nie wolno użyć drugi raz.
    pub fn volatile(&self) -> bool {
        self.volatile.get()
    }

    /// Pozwala na `pg_create_restore_point`; nazwy trafią do zwróconego miejsca.
    pub fn with_points(mut self) -> (Session<'a>, Arc<Mutex<Vec<String>>>) {
        let sink = Arc::new(Mutex::new(Vec::new()));
        self.points = Some(sink.clone());
        (self, sink)
    }

    /// Sekwencje użyte w instrukcji – po jej wykonaniu trzeba zapisać ich stan.
    pub fn into_used(self) -> Vec<Arc<Sequence>> {
        self.used.into_inner()
    }
}

/// Wyszukiwanie obiektów po nazwie. Osobny trait ukrywa przed [`Binder`] czas życia pożyczki
/// pagera – inaczej kompilator uznałby ją za trwającą tak długo, jak samo [`Session`].
pub trait Lookup {
    /// Zmienia ścieżkę na czas [`in_schema`] i oddaje poprzednią.
    fn swap_path(&self, _schema: Option<&str>) -> Option<Vec<String>> {
        None
    }

    fn restore_path(&self, _path: Option<Vec<String>>) {}

    fn sequence(&self, schema: Option<&str>, name: &str) -> Result<SequenceRef>;
    /// Sekwencja, której stanu instrukcja nie zmieni (`currval`), więc wolno także w transakcji tylko do odczytu.
    fn known_sequence(&self, schema: Option<&str>, name: &str) -> Result<SequenceRef> {
        self.sequence(schema, name)
    }
    /// Miejsce na punkty przywracania i pozycja następnego (tylko SELECT w transakcji piszącej).
    fn restore_points(&self) -> Result<(Arc<Mutex<Vec<String>>>, u64)> {
        Err(sql_err("0A000", "pg_create_restore_point() is supported only in the select list of a plain SELECT"))
    }
    /// Blokady doradcze bazy.
    fn advisory(&self) -> Option<Arc<Advisory>> {
        None
    }
    /// Role bazy; bez katalogu jest tylko administrator.
    fn roles(&self) -> Result<Arc<Roles>> {
        Ok(Arc::default())
    }
    /// Role i uprawnienia do sprawdzania; `None` = tu nie ma czego sprawdzać.
    fn access(&self) -> Result<Option<privileges::Known>> {
        Ok(None)
    }
    /// Spis obiektów dla `has_*_privilege`.
    fn directory(&self, _ask: Ask) -> Result<Arc<Directory>> {
        Err(sql_err("0A000", "cannot ask about privileges in a stored expression"))
    }
    /// Spis wszystkich obiektów dla `pg_catalog` i typów `reg*`.
    fn dump(&self) -> Result<Arc<Dump>> {
        Err(stored_catalog())
    }
    /// Właściciel widoku: jego uprawnieniami czyta się tabele z zapytania widoku.
    fn view_owner(&self, _view: &View) -> Result<u32> {
        Ok(super::roles::ADMIN)
    }
    fn table(&self, name: &ObjectName) -> Result<Arc<Table>>;
    /// Tabela z `information_schema` albo `pg_catalog` i jej wiersze.
    fn system(&self, name: &ObjectName) -> Result<(Table, Vec<Vec<Value>>)>;
    /// Widok o tej nazwie.
    fn view(&self, _name: &ObjectName) -> Result<Option<Arc<View>>> {
        Ok(None)
    }
    /// Polityki tabeli według nazw.
    fn policies(&self, _table: &Table) -> Result<Arc<[View]>> {
        Ok(Arc::default())
    }
    /// Zbieranie nazw przy `CREATE VIEW`.
    fn recorder(&self) -> Option<&Recorder> {
        None
    }
    /// Planu tej instrukcji nie wolno użyć drugi raz.
    fn not_reusable(&self) {}
    /// Czy wywołanie funkcji użytkownika ma ustalić `now()` tej instrukcji?
    fn fixes_clock(&self) -> bool {
        true
    }
    /// Warianty funkcji użytkownika o tej nazwie.
    /// Schematy, w których są szukane nazwy, po kolei.
    fn schemas(&self) -> Vec<String> {
        Vec::new()
    }
    fn functions(&self, _schema: Option<&str>, _name: &str) -> Result<Arc<[Arc<Function>]>> {
        Ok(Arc::default())
    }
    /// Operatory użytkownika; `None` = baza nie ma żadnego.
    fn operators(&self) -> Result<Option<Arc<Operators>>> {
        Ok(None)
    }
    /// Zmienia o `delta` liczbę wiązanych zapisanych tekstów i mówi, czy operator bez schematu może być teraz tylko wbudowany.
    fn plain_operators(&self, _delta: i32) -> bool {
        false
    }
    /// Czy wolno używać nazw z tego schematu ze ścieżki?
    fn usable(&self, _schema: &str) -> Result<bool> {
        Ok(true)
    }
    /// Prawdziwa nazwa schematu podanego wprost; błąd, gdy go nie ma albo nie wolno z niego korzystać.
    fn enter(&self, schema: &Name) -> Result<String> {
        Ok(schema.text.clone())
    }
    /// Reguła sortowania z katalogu albo wbudowana.
    fn collation(&self, name: &ObjectName) -> Result<NamedCollation> {
        if name.schema_str().is_some_and(|s| s != "pg_catalog") {
            return Err(collation::unknown(&name.name));
        }
        collation::builtin(&name.name.text)?
            .ok_or_else(|| collation::unknown(&name.name))
    }
    /// Typ użytkownika (`ENUM` albo `DOMAIN`) według nazwy i `search_path`.
    fn resolve_type(&self, _name: &ObjectName) -> Result<Option<super::catalog::UserType>> {
        Ok(None)
    }
    /// Typ `ENUM` według identyfikatora z katalogu.
    fn enum_by_id(&self, _id: u32) -> Result<Option<Arc<super::enum_type::EnumDef>>> {
        Ok(None)
    }
    /// Aktywna mapa domen (dla sprawdzania ograniczeń domen w wyrażeniach).
    fn domain_map(&self) -> Result<Option<Arc<DomainMap>>> {
        Ok(domain::current())
    }
    /// Pierwszy istniejący schemat z `search_path`.
    fn current_schema(&self) -> Result<Option<String>> {
        Ok(Some(super::catalog::DEFAULT_SCHEMA.to_string()))
    }
    /// Istniejące schematy z `search_path` (opcjonalnie z niejawnym `pg_catalog`).
    fn current_schemas(&self, include_implicit: bool) -> Result<Vec<String>> {
        Ok(if include_implicit {
            vec!["pg_catalog".to_string(), super::catalog::DEFAULT_SCHEMA.to_string()]
        } else {
            vec![super::catalog::DEFAULT_SCHEMA.to_string()]
        })
    }
}

impl Lookup for Session<'_> {
    fn advisory(&self) -> Option<Arc<Advisory>> {
        Some(self.objects.advisory.clone())
    }

    fn roles(&self) -> Result<Arc<Roles>> {
        self.objects.roles(&mut **self.pager.borrow_mut(), self.private)
    }

    fn access(&self) -> Result<Option<privileges::Known>> {
        let mut p = self.pager.borrow_mut();
        Ok(Some((self.objects.roles(&mut **p, self.private)?, self.objects.access(&mut **p, self.private)?)))
    }

    fn directory(&self, ask: Ask) -> Result<Arc<Directory>> {
        let mut p = self.pager.borrow_mut();
        let known = (self.objects.roles(&mut **p, self.private)?, self.objects.access(&mut **p, self.private)?);
        Directory::load(&mut **p, ask, known, self.search_path).map(Arc::new)
    }

    fn dump(&self) -> Result<Arc<Dump>> {
        if self.stored.get() > 0 {
            return Err(stored_catalog());
        }
        self.volatile.set(true);
        let mut kept = self.dump.borrow_mut();
        let d = match &*kept {
            Some(d) => d.clone(),
            None => kept.insert(self.objects.dump(&mut **self.pager.borrow_mut(), self.private, self.search_path)?).clone(),
        };
        pg::set_current(&d);
        Ok(d)
    }

    fn policies(&self, t: &Table) -> Result<Arc<[View]>> {
        self.objects.policies(&mut **self.pager.borrow_mut(), self.private, &t.schema, &t.name)
    }

    fn view_owner(&self, view: &View) -> Result<u32> {
        self.objects.owner(&mut **self.pager.borrow_mut(), self.private, || privileges::Object::view(view))
    }

    fn swap_path(&self, schema: Option<&str>) -> Option<Vec<String>> {
        self.stored.set(self.stored.get() + 1);
        // zwykły przypadek (tabela w `public`, domyślna ścieżka) niczego nie kopiuje
        let plain = |s: &str| s == super::catalog::DEFAULT_SCHEMA && self.search_path.iter().filter(|p| *p != "$user").eq([s]);
        self.stored_path.replace(schema.filter(|s| !s.is_empty() && !plain(s)).map(stored_path))
    }

    fn restore_path(&self, path: Option<Vec<String>>) {
        self.stored.set(self.stored.get() - 1);
        self.stored_path.replace(path);
    }

    fn not_reusable(&self) {
        self.volatile.set(true);
    }
    fn schemas(&self) -> Vec<String> {
        self.path().into_owned()
    }
    fn operators(&self) -> Result<Option<Arc<Operators>>> {
        if let Some(o) = self.operators.get() {
            return Ok(o.clone());
        }
        let all = self.objects.operators(&mut **self.pager.borrow_mut(), self.private)?;
        Ok(self.operators.get_or_init(|| all).clone())
    }
    fn plain_operators(&self, delta: i32) -> bool {
        self.plain.set(self.plain.get() + delta);
        self.stored.get() > 0 || self.plain.get() > 0
    }
    fn usable(&self, schema: &str) -> Result<bool> {
        self.objects.usable(&mut **self.pager.borrow_mut(), self.private, schema)
    }
    fn enter(&self, schema: &Name) -> Result<String> {
        self.objects.enter(&mut **self.pager.borrow_mut(), self.private, &self.path(), schema)
    }
    fn functions(&self, schema: Option<&str>, name: &str) -> Result<Arc<[Arc<Function>]>> {
        self.objects.resolve_functions(&mut **self.pager.borrow_mut(), self.private, &self.path(), schema, name)
    }
    fn collation(&self, name: &ObjectName) -> Result<NamedCollation> {
        self.objects
            .resolve_collation(&mut *self.pager.borrow_mut(), self.private, &self.path(), name)?
            .ok_or_else(|| collation::unknown(&name.name))
    }
    fn resolve_type(&self, name: &ObjectName) -> Result<Option<super::catalog::UserType>> {
        self.objects.resolve_type(&mut *self.pager.borrow_mut(), self.private, &self.path(), name)
    }
    fn enum_by_id(&self, id: u32) -> Result<Option<Arc<super::enum_type::EnumDef>>> {
        let mut p = self.pager.borrow_mut();
        super::catalog::load_enum_by_id(&mut **p, id).map(|o| o.map(Arc::new))
    }
    fn domain_map(&self) -> Result<Option<Arc<DomainMap>>> {
        self.objects.domain_map(&mut *self.pager.borrow_mut(), self.private)
    }
    fn view(&self, name: &ObjectName) -> Result<Option<Arc<View>>> {
        let v = self.objects.resolve_view(&mut *self.pager.borrow_mut(), self.private, self.search_path, name)?;
        if v.as_ref().is_some_and(|v| !v.reusable) {
            self.volatile.set(true);
        }
        Ok(v)
    }

    fn recorder(&self) -> Option<&Recorder> {
        self.recorder.as_ref()
    }

    fn table(&self, name: &ObjectName) -> Result<Arc<Table>> {
        let t = self.objects.resolve_table(&mut *self.pager.borrow_mut(), self.private, self.search_path, name)?;
        t.ok_or_else(|| {
            let shown = match &name.schema {
                Some(s) => format!("{}.{}", s.text, name.name.text),
                None => name.name.text.clone(),
            };
            sql_err_at("42P01", format!("relation \"{shown}\" does not exist"), name.pos())
        })
    }

    fn system(&self, name: &ObjectName) -> Result<(Table, Vec<Vec<Value>>)> {
        let table = &name.name.text;
        let found = match name.is_catalog() {
            true => {
                let d = self.dump()?;
                pg::view(&d, &mut **self.pager.borrow_mut(), table)?
            }
            false => super::system::view(&mut **self.pager.borrow_mut(), table, self.search_path)?,
        };
        found.ok_or_else(|| match name.is_catalog() {
            true => sql_err_at("42P01", format!("relation \"pg_catalog.{table}\" does not exist"), name.pos()),
            false => sql_err_at("42P01", format!("relation \"information_schema.{table}\" does not exist or is not supported"), name.pos()),
        })
    }

    fn restore_points(&self) -> Result<(Arc<Mutex<Vec<String>>>, u64)> {
        if !self.writer {
            return Err(sql_err("25006", "cannot execute pg_create_restore_point() in a read-only transaction"));
        }
        let Some(sink) = &self.points else {
            return Err(sql_err("0A000", "pg_create_restore_point() is supported only in the select list of a plain SELECT"));
        };
        Ok((sink.clone(), self.pager.borrow().header().commit + 1))
    }

    fn sequence(&self, schema: Option<&str>, name: &str) -> Result<SequenceRef> {
        if !self.writer {
            return Err(sql_err("25006", "cannot use nextval() or setval() in a read-only transaction"));
        }
        let s = self.known_sequence(schema, name)?;
        let mut used = self.used.borrow_mut();
        if !used.iter().any(|u| Arc::ptr_eq(u, &s.0)) {
            used.push(s.0.clone());
        }
        Ok(s)
    }

    fn known_sequence(&self, schema: Option<&str>, name: &str) -> Result<SequenceRef> {
        let s = self.objects.resolve_sequence(&mut **self.pager.borrow_mut(), self.private, &self.path(), schema, name)?;
        let s = s.ok_or_else(|| {
            let shown = match schema {
                Some(sc) => format!("{sc}.{name}"),
                None => name.to_string(),
            };
            sql_err("42P01", format!("relation \"{shown}\" does not exist"))
        })?;
        Ok(SequenceRef(s))
    }

    fn current_schema(&self) -> Result<Option<String>> {
        self.objects.current_schema(&mut **self.pager.borrow_mut(), self.private, self.search_path)
    }

    fn current_schemas(&self, include_implicit: bool) -> Result<Vec<String>> {
        self.objects.current_schemas(&mut **self.pager.borrow_mut(), self.private, self.search_path, include_implicit)
    }
}

/// Parsuje nazwę relacji z tekstu (`regclass`), np. `'s.Moja_Seq'` → `(Some("s"), "moja_seq")`,
/// `'"My.Schema"."MySeq"'` → `(Some("My.Schema"), "MySeq")`.
pub(crate) fn parse_regclass(s: &str) -> Result<(Option<String>, String)> {
    let mut parts = Vec::new();
    let mut chars = s.trim().chars().peekable();
    if chars.peek().is_none() {
        return Err(sql_err("42602", format!("invalid name syntax: \"{s}\"")));
    }
    loop {
        while chars.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            chars.next();
        }
        let part = if chars.peek() == Some(&'"') {
            chars.next();
            let mut buf = String::new();
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == '"' {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        buf.push('"');
                    } else {
                        closed = true;
                        break;
                    }
                } else {
                    buf.push(c);
                }
            }
            if !closed || buf.is_empty() {
                return Err(sql_err("42602", format!("invalid name syntax: \"{s}\"")));
            }
            buf
        } else {
            let mut buf = String::new();
            while let Some(&c) = chars.peek() {
                if c == '.' || c.is_ascii_whitespace() {
                    break;
                }
                if c == '"' {
                    return Err(sql_err("42602", format!("invalid name syntax: \"{s}\"")));
                }
                buf.push(c.to_ascii_lowercase());
                chars.next();
            }
            if buf.is_empty() {
                return Err(sql_err("42602", format!("invalid name syntax: \"{s}\"")));
            }
            buf
        };
        parts.push(part);
        while chars.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            chars.next();
        }
        match chars.next() {
            None => break,
            Some('.') => {}
            Some(_) => return Err(sql_err("42602", format!("invalid name syntax: \"{s}\""))),
        }
    }
    match parts.len() {
        1 => Ok((None, parts.remove(0))),
        2 => {
            let name = parts.remove(1);
            let schema = parts.remove(0);
            Ok((Some(schema), name))
        }
        _ => Err(sql_err("42602", format!("invalid name syntax: \"{s}\""))),
    }
}

/// Tabela widoczna w zapytaniu.
#[derive(Clone, Copy)]
pub struct ScopeTable<'a> {
    /// Schemat tabeli/widoku bez aliasu (`None` dla aliasów, CTE, podzapytań i funkcji w FROM).
    pub schema: Option<&'a str>,
    /// Alias albo nazwa tabeli; pusta = podzapytanie bez aliasu.
    pub visible: &'a str,
    pub table: &'a Table,
    /// Numer jej pierwszej kolumny w połączonym wierszu.
    pub offset: usize,
    pub row: TableRow,
}

impl ScopeTable<'_> {
    /// Kolumna `i` tej tabeli jako wyrażenie: zwykła to `Column`, a wirtualna – jej wyrażenie. **Kto wiąże kolumnę tabeli, bierze ją stąd**,
    /// bo w wierszu kolumna wirtualna jest zawsze NULL-em.
    #[inline]
    pub fn value(&self, i: usize) -> Result<Bound> {
        self.table.may_read(i)?;
        if self.table.columns[i].is_virtual && !self.table.computes { self.computed(i) } else { Ok(Bound::Column(self.offset + i)) }
    }

    #[cold]
    #[inline(never)]
    fn computed(&self, i: usize) -> Result<Bound> {
        let mut e = self.table.virtual_expr(i)?.clone();
        e.map_columns(0, &mut |c| Bound::Column(self.offset + c));
        Ok(e)
    }
}

/// Co znaczy sama nazwa tabeli w wyrażeniu (`SELECT t FROM t`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TableRow {
    /// Cały wiersz.
    Rows,
    /// To samo po stronie uzupełnianej NULL-ami w złączeniu zewnętrznym: wiersz z samych NULL-i to brak wiersza.
    Nullable,
    /// Funkcja z FROM, która daje jedną wartość: nazwa znaczy tę wartość.
    Scalar,
    /// Wyrażenie zapisane w opisie tabeli (CHECK, indeks): cały wiersz jest niedozwolony, bo jego pola zmieniałby `ALTER TABLE`.
    Stored,
}

/// Kolumna scalona przez `JOIN ... USING (nazwa)`.
#[derive(Clone)]
pub struct Merged {
    pub name: String,
    pub expr: Bound,
    pub ty: DataType,
    pub derivation: Derivation,
    /// Kolumny tabel, które zastępuje w `SELECT *`.
    pub hides: Vec<usize>,
    /// Numer pierwszej kolumny JOIN-a: w `*` stoi przed nią.
    pub before: usize,
}

/// Analizuje wyrażenia w kontekście tabel z FROM, zapytań zewnętrznych i parametrów.
#[derive(Clone, Copy)]
pub struct Binder<'a> {
    pub tables: &'a [ScopeTable<'a>],
    /// `old` i `new` w RETURNING: widoczne tylko z nazwą, nie przez `*` ani samą nazwę kolumny.
    pub versions: &'a [ScopeTable<'a>],
    pub merged: &'a [Merged],
    /// Zapytanie, w którym jest to podzapytanie.
    pub outer: Option<&'a Binder<'a>>,
    pub params: &'a [Value],
    /// Plan ma służyć wielu wykonaniom: parametry zostają w nim jako [`Bound::Param`].
    pub reusable: bool,
    /// Początek transakcji w mikrosekundach – wynik `now()`. Pusty = odczytać zegar przy
    /// pierwszym użyciu (odczyt przy każdym zapytaniu był widoczny w benchmarku).
    pub now: &'a OnceCell<i64>,
    /// `None` tam, gdzie nie wolno używać sekwencji ani podzapytań.
    pub session: Option<&'a (dyn Lookup + 'a)>,
    /// Jak w [`Context`].
    pub ctes: Option<&'a Ctes<'a>>,
    pub level: usize,
    pub deepest: Option<&'a Cell<usize>>,
    /// Tu zbierane są agregaty; `None`, gdy są niedozwolone.
    pub aggregates: Option<&'a RefCell<Vec<Aggregate>>>,
    /// Tu zbierane są funkcje okna; `Err` = kod błędu, gdy są niedozwolone.
    pub windows: std::result::Result<&'a RefCell<Vec<Window>>, &'static str>,
    /// Tu zbierane są funkcje zwracające wiersze; `Err` = powód odmowy z `expand`.
    pub srfs: std::result::Result<&'a RefCell<Vec<FuncScan>>, &'static str>,
    /// Klauzula WINDOW.
    pub named_windows: &'a [(Name, Over)],
    /// Indeks ukrytej kolumny z nazwą akcji `MERGE` dla `merge_action()` w `MERGE ... RETURNING`.
    pub merge_action: Option<usize>,
    /// GROUP BY i ORDER BY: takie samo wywołanie jak w liście SELECT to ta sama funkcja, nawet zmienna (jak w PostgreSQL).
    pub same_srf: bool,
    /// Argumenty i zmienne funkcji, w której treści jest to zapytanie.
    pub vars: Option<&'a (dyn Names + 'a)>,
    /// Zapisane wyrażenie kolumny wirtualnej: funkcji użytkownika nie może wołać, więc nowa funkcja nie przejmie wywołania wbudowanej.
    pub only_builtin: bool,
}

/// W PL/pgSQL nazwa, która jest i kolumną, i zmienną, jest błędem (chyba że treść mówi inaczej przez `#variable_conflict`).
#[inline(never)]
fn ambiguous(vars: &dyn Names, table: Option<&Name>, name: &Name) -> Result<()> {
    if vars.conflict() != Conflict::Error || !matches!(vars.find(table, name), Ok(Some(_))) {
        return Ok(());
    }
    let shown = table.map_or(String::new(), |t| format!("{}.", t.text)) + &name.text;
    let e = sql_err_at("42702", format!("column reference \"{shown}\" is ambiguous"), name.pos);
    Err(e.with_detail("It could refer to either a PL/pgSQL variable or a table column."))
}

impl<'a> Binder<'a> {
    /// Analiza bez tabeli (wartości INSERT, DEFAULT, LIMIT).
    pub fn plain(params: &'a [Value], now: &'a OnceCell<i64>, session: Option<&'a (dyn Lookup + 'a)>) -> Binder<'a> {
        Binder { tables: &[], versions: &[], merged: &[], outer: None, params, reusable: false, now, session, ctes: None, level: 0, deepest: None, aggregates: None, windows: Err("42P20"), srfs: Err(expand::NOT_HERE), named_windows: &[], merge_action: None, same_srf: false, vars: None, only_builtin: false }
    }

    fn sequence(&self, schema: Option<&str>, name: &str, func: &str) -> Result<SequenceRef> {
        let session = self.session.ok_or_else(|| sql_err("0A000", format!("cannot use {func}() here")))?;
        let s = session.sequence(schema, name)?;
        privileges::check_sequence(session, &s.0, if func == "setval" { privileges::UPDATE } else { privileges::USAGE | privileges::UPDATE })?;
        Ok(s)
    }

    pub fn collation(&self, name: &ObjectName) -> Result<NamedCollation> {
        match self.session {
            Some(s) => s.collation(name),
            None => {
                if name.schema_str().is_some_and(|s| s != "pg_catalog") {
                    return Err(collation::unknown(&name.name));
                }
                collation::builtin(&name.name.text)?
                    .ok_or_else(|| collation::unknown(&name.name))
            }
        }
    }

    /// Następna wartość sekwencji należącej do kolumny.
    pub fn next_value(&self, schema: Option<&str>, sequence: &str, ty: DataType) -> Result<Bound> {
        let next = Box::new(Bound::NextVal(self.sequence(schema, sequence, "nextval")?));
        Ok(Bound::Cast { expr: next, to: ty, explicit: false })
    }

    /// CASE i podzapytania. Osobno, żeby zmienne tych gałęzi nie powiększały ramki stosu
    /// rekurencyjnego [`Binder::bind`].
    fn bind_nested(&self, e: &Expr) -> Result<Typed> {
        Ok(match e {
            Expr::Case { operand, whens, otherwise, pos } => {
                // literał bez typu jest tekstem, jak w PostgreSQL
                let operand = match operand {
                    Some(o) => Some(match self.bind(o)? {
                        (e, Ty::Unknown, _) => coerce(typed(e, Ty::Unknown), DataType::Text)?,
                        e => e,
                    }),
                    None => None,
                };
                let mut when_deriv = operand.as_ref().map_or(Derivation::None, |o| o.2.clone());
                let mut conditions = Vec::with_capacity(whens.len());
                let mut results = Vec::with_capacity(whens.len() + 1);
                for (when, then) in whens {
                    conditions.push(match &operand {
                        // `Agg(0)` zastępuje operand: tu liczy się tylko jego typ
                        Some(o) => {
                            let w = self.bind(when)?;
                            let (_, w) = at(self.comparable("=", (Bound::Agg(0), o.1, o.2.clone()), w), *pos)?;
                            when_deriv = when_deriv.combine(&w.2)?;
                            w.0
                        }
                        None => self.boolean(when, "CASE/WHEN")?,
                    });
                    results.push(self.bind(then)?);
                }
                let collation = at(when_deriv.resolve("CASE"), *pos)?;
                results.push(otherwise.as_ref().map_or(Ok(typed(Bound::Const(Value::Null), Ty::Unknown)), |e| self.bind(e))?);
                let (mut results, ty, deriv) = at(common_type(results, "CASE"), *pos)?;
                let otherwise = results.pop().unwrap_or(Bound::Const(Value::Null));
                let whens = conditions.into_iter().zip(results).collect();
                let case = Bound::Case(Box::new(Case { operand: operand.map(|o| o.0), whens, otherwise, collation }));
                at(self.no_srf(&case, "CASE"), *pos)?;
                (case, Ty::Is(ty), deriv)
            }
            Expr::Scalar(s, pos) => {
                let (plan, ty, deriv) = at(self.subquery(s, true), *pos)?;
                (Bound::Subquery(Box::new(Subquery::new(SubqueryKind::Scalar, plan))), Ty::Is(ty), deriv)
            }
            Expr::Exists(s) => {
                let (plan, _, _) = self.subquery(s, false)?;
                typed(Bound::Subquery(Box::new(Subquery::new(SubqueryKind::Exists, plan))), BOOL)
            }
            Expr::Quantified { expr, op, named, all, select, pos } => {
                let (plan, ty, right_deriv) = at(self.subquery(select, true), *pos)?;
                let e = self.bind(expr)?;
                let right = (Bound::Agg(0), Ty::Is(ty), right_deriv);
                let sign = named.as_deref();
                let standard = at(self.standard_operator(*op, sign, &e, &right), *pos)?;
                let Some(op) = standard.filter(|op| op.compares() && !geofn::handles_op(*op, e.1, right.1)) else {
                    let (test, expr) = at(Quantifier::new(&self.operation(standard, sign, *op, *pos), *all, e, ty, right.2, false), *pos)?;
                    return Ok(typed(Bound::Subquery(Box::new(Subquery::new(SubqueryKind::Test { expr, test }, plan))), BOOL));
                };
                // sama zgodność typów; wartości podzapytania poznamy przy wykonaniu
                let (e, right) = at(comparable(op.symbol(), e, right), *pos)?;
                let collation = at(e.2.combine(&right.2)?.resolve(op.symbol()), *pos)?;
                let kind = SubqueryKind::Compare { expr: e.0, op, all: *all, collation };
                typed(Bound::Subquery(Box::new(Subquery::new(kind, plan))), BOOL)
            }
            Expr::Window { call, over, pos } => at(self.window(call, over, *pos), *pos)?,
            _ => unreachable!("called only for CASE, subqueries and windows"),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn call(&self, schema: Option<&Name>, name: &str, args: &[Expr], star: bool, distinct: bool, variadic: bool, agg: Option<&AggSpec>, pos: usize) -> Result<Typed> {
        let user_only = schema.is_some_and(|s| s.text != "pg_catalog" && !(s.text == "information_schema" && pg::in_information_schema(name)));
        if schema.is_none() && name == "grouping" {
            return self.grouping(args);
        }
        // te operatory przedrostkowe parser zapisuje jako wywołania
        if let ([arg], None) = (args, schema)
            && let Some(sign) = operator::prefix_sign(name)
            && self.overloaded(sign)?
        {
            return self.operate(None, sign, vec![self.bind(arg)?], pos);
        }
        if let Some(s) = agg.filter(|s| s.within) {
            return self.ordered_set(schema.filter(|_| user_only), name, args, s);
        }
        if schema.is_none() && super::xmlfn::is_missing(name) {
            return Err(sql_err_at("0A000", format!("{name}() is not supported yet"), pos));
        }
        if !user_only && is_aggregate(name) && !variadic {
            return self.aggregate(name, args, star, distinct, agg);
        }
        if !user_only && orderedset::needs_within(name, args.len()) {
            return Err(orderedset::within_required(name));
        }
        if !user_only && super::window::is_window_function(name) {
            return Err(sql_err("42809", format!("window function {name} requires an OVER clause")));
        }
        if user_only || !routine::is_builtin(name) {
            let inner = Binder { aggregates: None, windows: Err("42803"), srfs: Err(expand::IN_AGGREGATE), ..*self };
            if let Some((agg, result)) = inner.user_aggregate(schema, name, args, star, distinct, variadic, agg, pos)? {
                let list = self.aggregates.ok_or_else(|| sql_err("42803", AGGREGATE_NOT_HERE))?;
                return Ok(keep_aggregate(list, agg, result));
            }
        }
        if (star || distinct) && self.knows(schema, name, user_only)? {
            return Err(sql_err("42809", format!("{name} is not an aggregate function")));
        }
        if agg.is_some_and(|s| s.filter.is_some()) {
            return Err(sql_err("42809", format!("FILTER specified, but {name} is not an aggregate function")));
        }
        if agg.is_some_and(|s| !s.order.is_empty()) {
            return Err(sql_err("42809", format!("ORDER BY specified, but {name} is not an aggregate function")));
        }
        if !user_only && super::srf::is_srf(name) {
            return self.set_returning(name, args, variadic, pos);
        }
        if matches!(args.last(), Some(Expr::Named(..))) {
            return self.named_call(schema, name, args, variadic, pos);
        }
        self.call_with(schema, name, self.bind_all(args)?, variadic, pos)
    }

    /// Czy jest jakakolwiek funkcja o tej nazwie (gdy nie, zwykłe wywołanie zgłosi 42883).
    #[inline(never)]
    fn knows(&self, schema: Option<&Name>, name: &str, user_only: bool) -> Result<bool> {
        let user = |s: &dyn Lookup| Ok::<_, Error>(!s.functions(schema.map(|s| s.text.as_str()), name)?.is_empty());
        Ok((!user_only && routine::is_builtin(name)) || self.session.map_or(Ok(false), user)?)
    }

    /// Wywołanie funkcji użytkownika z nazwami argumentów.
    #[inline(never)]
    fn named_call(&self, schema: Option<&Name>, name: &str, args: &[Expr], variadic: bool, pos: usize) -> Result<Typed> {
        self.user_call(schema, name, self.call_args(args, variadic)?, pos)
    }

    /// Związane argumenty razem z nazwami ([`Expr::Named`]).
    pub fn call_args<'e>(&self, args: &'e [Expr], variadic: bool) -> Result<CallArgs<'e>> {
        let (values, names) = routine::split_names(args);
        let mut bound = Vec::with_capacity(values.len());
        for a in values {
            bound.push(self.bind(a)?);
        }
        Ok(CallArgs { args: bound, names, variadic })
    }

    /// Argumenty wywołania, po kolei.
    pub fn bind_all(&self, args: &[Expr]) -> Result<Vec<Typed>> {
        let mut out = Vec::with_capacity(args.len());
        for a in args {
            out.push(self.bind(a)?);
        }
        Ok(out)
    }

    /// Wywołanie ze związanymi już argumentami. Osobno od [`Binder::call`], bo duża ramka stosu nie może leżeć na nim
    /// w trakcie wiązania argumentów, czyli na każdym poziomie zagnieżdżenia (na Windows x64 ramki są największe).
    #[inline(never)]
    pub fn call_with(&self, schema: Option<&Name>, name: &str, mut bound: Vec<Typed>, variadic: bool, pos: usize) -> Result<Typed> {
        let standard = schema.is_some_and(|s| s.text == "information_schema") && pg::in_information_schema(name);
        let user_only = schema.is_some_and(|s| s.text != "pg_catalog") && !standard;
        if user_only {
            return self.user_call(schema, name, CallArgs { args: bound, names: Vec::new(), variadic }, pos);
        }
        if !variadic && (standard || pg::handles(name)) {
            let session = self.session.ok_or_else(|| sql_err("0A000", format!("cannot use {name}() here")))?;
            return pg::bind(session, name, bound);
        }
        let decay_args = |args: Vec<Typed>| -> Vec<Typed> {
            args.into_iter()
                .map(|(e, t, d)| match t {
                    Ty::Is(dt) if dt.has_domain() => (e, Ty::Is(dt.storage_type()), d),
                    t => (e, t, d),
                })
                .collect()
        };
        if variadic {
            let types: Vec<_> = bound.iter().map(|a| a.1.name()).collect();
            let missing = || no_match(format!("function {name}(VARIADIC {}) does not exist or is not supported", types.join(", ")));
            if let Some(r) = func::bind_variadic(name, decay_args(bound.clone())).or_else(|| builtin::bind_variadic(name, decay_args(bound.clone()))).or_else(|| rangefn::bind_variadic(name, decay_args(bound.clone()))) {
                return r;
            }
            if jsonfn::is_function(name) {
                return jsonfn::bind_variadic(name, decay_args(bound));
            }
            if routine::is_builtin(name) || schema.is_some() {
                return Err(missing());
            }
            return self.user_call(schema, name, CallArgs { args: bound, names: Vec::new(), variadic }, pos);
        }
        if let Some(own) = schema.is_none().then(|| self.extension_schema(name, &bound)).transpose()?.flatten() {
            return self.user_call(Some(&own), name, CallArgs { args: bound, names: Vec::new(), variadic }, pos);
        }
        if builtin::handles_bytes(name, &bound) || name == "random" && bound.len() == 2 {
            return self.table_call(schema, name, decay_args(bound), pos);
        }
        if tsfn::handles(name, &bound) {
            return tsfn::bind_call(name, decay_args(bound));
        }
        if vecfn::handles(name, &bound) {
            return vecfn::bind_call(name, decay_args(bound));
        }
        if rangefn::handles(name, &bound) {
            let types: Vec<_> = bound.iter().map(|a| a.1.name()).collect();
            let missing = format!("function {name}({}) does not exist or is not supported", types.join(", "));
            return rangefn::bind_call(name, decay_args(bound)).unwrap_or_else(|| Err(no_match(missing)));
        }
        let types: Vec<_> = bound.iter().map(|a| a.1.name()).collect();
        let missing = format!("function {name}({}) does not exist or is not supported", types.join(", "));
        let missing = || no_match(missing.clone());
        let started = || *self.now.get_or_init(super::now);
        let constant = |v: Value, t| Ok(typed(Bound::Const(v), Ty::Is(t)));
        match (name, bound.len()) {
            ("merge_action", 0) => match self.merge_action {
                Some(col) => Ok(typed(Bound::Column(col), Ty::Is(DataType::Text))),
                None => Err(sql_err("42601", "MERGE_ACTION() can only be used in the RETURNING list of a MERGE command")),
            },
            ("now" | "transaction_timestamp" | "current_timestamp", 0) => {
                constant(Value::Timestamptz(started()), DataType::Timestamptz(6))
            }
            ("statement_timestamp", 0) => {
                started(); // znak, że wynik zależy od chwili wykonania (indeksy, zapamiętane plany)
                constant(Value::Timestamptz(super::seqmem::statement_start()), DataType::Timestamptz(6))
            }
            ("pg_typeof", 1) => builtin::type_of(bound[0].1, self.session),
            ("localtimestamp", 0) => constant(Value::Timestamp(zone::to_local(started())), DataType::Timestamp(6)),
            ("current_time", 0) => constant(Value::TimeTz(datetime::TimeTz::at(started())), DataType::TimeTz(6)),
            ("localtime", 0) => constant(Value::Time(zone::to_local(started()).rem_euclid(DAY)), DataType::Time(6)),
            ("current_date", 0) => constant(Value::Date(zone::to_local(started()).div_euclid(DAY) as i32), DataType::Date),
            ("enum_first" | "enum_last", 1) => {
                let (arg, ty, _) = bound.remove(0);
                match ty {
                    Ty::Is(DataType::Enum(id)) => {
                        let f = if name == "enum_first" { arrayfn::ArrayFn::EnumFirst(id) } else { arrayfn::ArrayFn::EnumLast(id) };
                        let call = arrayfn::ArrayCall { f, args: vec![arg], collation: Collation::default() };
                        Ok(typed(Bound::Array(Box::new(call)), Ty::Is(DataType::Enum(id))))
                    }
                    _ => Err(sql_err("42883", format!("function {name}({}) does not exist", ty.name()))),
                }
            }
            ("enum_range", 1) => {
                let (arg, ty, _) = bound.remove(0);
                match ty {
                    Ty::Is(DataType::Enum(id)) => {
                        let elem = DataType::Enum(id);
                        let call = arrayfn::ArrayCall { f: arrayfn::ArrayFn::EnumRange(id), args: vec![arg], collation: Collation::default() };
                        Ok(typed(Bound::Array(Box::new(call)), Ty::Is(elem.array_of())))
                    }
                    _ => Err(sql_err("42883", format!("function enum_range({}) does not exist", ty.name()))),
                }
            }
            ("enum_range", 2) => {
                let r = bound.remove(1);
                let l = bound.remove(0);
                if matches!((l.1, r.1), (Ty::Unknown, Ty::Unknown)) {
                    return Err(sql_err("42883", "function enum_range(unknown, unknown) does not exist"));
                }
                let (l, r) = unify(l, r)?;
                match (l.1, r.1) {
                    (Ty::Is(DataType::Enum(id1)), Ty::Is(DataType::Enum(id2))) if id1 == id2 => {
                        let elem = DataType::Enum(id1);
                        let call = arrayfn::ArrayCall { f: arrayfn::ArrayFn::EnumRange(id1), args: vec![l.0, r.0], collation: Collation::default() };
                        Ok(typed(Bound::Array(Box::new(call)), Ty::Is(elem.array_of())))
                    }
                    (a, b) => {
                        let name_of = |t: Ty| match t {
                            Ty::Is(d) => enum_type::display_type_name(d),
                            Ty::Unknown => "unknown".into(),
                        };
                        Err(sql_err("42883", format!("function enum_range({}, {}) does not exist", name_of(a), name_of(b))))
                    }
                }
            }
            // age(x) = age(dzisiaj o północy, x); zależy od daty, więc STABLE (nie do indeksu)
            ("age", 1) => {
                let today = zone::to_local(started()).div_euclid(DAY) * DAY;
                let mut args = decay_args(bound);
                args.insert(0, typed(Bound::Const(Value::Timestamp(today)), Ty::Is(DataType::Timestamp(6))));
                let mut r = func::bind(name, args).unwrap_or_else(|| Err(missing()));
                if let Ok((Bound::Call(c), _, _)) = &mut r {
                    c.stable = true;
                }
                r
            }
            ("current_schema", 0) => match self.session {
                Some(s) => match s.current_schema()? {
                    Some(sc) => constant(Value::Text(sc), DataType::Text),
                    None => constant(Value::Null, DataType::Text),
                },
                None => constant(Value::Text(super::catalog::DEFAULT_SCHEMA.into()), DataType::Text),
            },
            ("current_user" | "current_role" | "user", 0) => self.role_call(RoleFn::CurrentUser, Vec::new()),
            ("session_user", 0) => self.role_call(RoleFn::SessionUser, Vec::new()),
            ("system_user", 0) => self.role_call(RoleFn::SystemUser, Vec::new()),
            (n, count) if n == "pg_has_role" && matches!(count, 2 | 3) || Ask::named(n).is_some_and(|a| a.takes(count)) => {
                let args = self.named_objects(n, decay_args(bound))?;
                if !routine::fits(&[DataType::Text; 4][..args.len()], &args) {
                    return Err(missing());
                }
                let args = args.into_iter().map(|a| Ok(coerce(a, DataType::Text)?.0)).collect::<Result<_>>()?;
                self.role_call(Ask::named(n).map_or(RoleFn::HasRole, RoleFn::HasPrivilege), args)
            }
            ("current_schemas", 1) => {
                let (e, _, _) = coerce(bound.remove(0), DataType::Boolean)?;
                let include_implicit = match e {
                    Bound::Const(Value::Null) => return constant(Value::Null, DataType::Text.array_of()),
                    Bound::Const(Value::Boolean(b)) => b,
                    _ => return Err(sql_err("0A000", "current_schemas() supports only a constant boolean argument")),
                };
                let list = match self.session {
                    Some(s) => s.current_schemas(include_implicit)?,
                    None if include_implicit => vec!["pg_catalog".into(), super::catalog::DEFAULT_SCHEMA.into()],
                    None => vec![super::catalog::DEFAULT_SCHEMA.into()],
                };
                let vals = list.into_iter().map(Value::Text).collect();
                let arr = super::array::Array::new(DataType::Text, vals);
                constant(Value::Array(Box::new(arr)), DataType::Text.array_of())
            }
            ("current_catalog" | "current_database", 0) => constant(Value::Text(super::system::CATALOG.into()), DataType::Text),
            ("gen_random_uuid" | "uuidv4" | "uuidv7", 0) => Ok(typed(Bound::RandomUuid(name == "uuidv7"), Ty::Is(DataType::Uuid))),
            ("pg_create_restore_point", 1) => {
                let lookup = self.session.ok_or_else(|| sql_err("0A000", "cannot use pg_create_restore_point() here"))?;
                privileges::check_superuser(lookup, name)?;
                let (sink, n) = lookup.restore_points()?;
                let (name, _, _) = coerce(bound.remove(0), DataType::Text)?;
                let position = format!("{:X}/{:X}", n >> 32, n & 0xFFFF_FFFF);
                Ok(typed(Bound::RestorePoint(Box::new(RestorePoint { name, sink, position })), Ty::Is(DataType::Text)))
            }
            ("coalesce", 1..) => {
                let (list, t, d) = common_type(bound, "COALESCE")?;
                list.iter().try_for_each(|e| self.no_srf(e, "COALESCE"))?;
                Ok((Bound::Coalesce(list), Ty::Is(t), d))
            }
            ("nullif", 2) => {
                let r = bound.remove(1);
                let (l, r) = self.comparable("=", bound.remove(0), r)?;
                let d = l.2.combine(&r.2)?;
                let coll = d.resolve("=")?;
                Ok((Bound::NullIf(Box::new(l.0), Box::new(r.0), coll), l.1, d))
            }
            ("length", 1) if matches!(bound[0].1, Ty::Is(ty) if geofn::is_geo(ty)) => self.table_call(schema, name, bound, pos),
            ("lower" | "upper" | "length" | "char_length" | "character_length", 1) => {
                let (e, t, d) = output_with_derivation(bound.remove(0))?;
                if !t.is_string() {
                    return Err(missing());
                }
                let d = d.into_text();
                let (f, t, d) = match name {
                    "lower" => (Func::Lower, DataType::Text, d),
                    "upper" => (Func::Upper, DataType::Text, d),
                    _ => (Func::Length, DataType::Integer, Derivation::None),
                };
                Ok((Bound::Func(f, Box::new(e), None), Ty::Is(t), d))
            }
            ("abs", 1) => match bound.remove(0) {
                (e, Ty::Is(t), _) if t.is_number() => Ok(typed(Bound::Func(Func::Abs, Box::new(e), None), Ty::Is(t.general()))),
                _ => Err(missing()),
            },
            ("round", 1 | 2) => {
                let digits = if bound.len() == 2 { Some(coerce(bound.remove(1), DataType::Integer)?) } else { None };
                let (e, t) = match bound.remove(0) {
                    (e, Ty::Is(t), _) if t.is_number() => (e, t),
                    _ => return Err(missing()),
                };
                let numeric = DataType::Numeric(None);
                let cast = |to| Box::new(Bound::Cast { expr: Box::new(e.clone()), to, explicit: false });
                match digits {
                    None if t.general() == numeric => Ok(typed(Bound::Func(Func::Round, Box::new(e), None), Ty::Is(numeric))),
                    None => Ok(typed(Bound::Func(Func::Round, cast(DataType::Double), None), Ty::Is(DataType::Double))),
                    // jak w PostgreSQL: round(x, n) tylko dla NUMERIC i liczb całkowitych
                    Some((d, Ty::Is(DataType::Integer | DataType::SmallInt), _)) if !t.is_float() => {
                        Ok(typed(Bound::Func(Func::Round, cast(numeric), Some(Box::new(d))), Ty::Is(numeric)))
                    }
                    _ => Err(missing()),
                }
            }
            ("nextval" | "setval", n) if n == 1 && name == "nextval" || (n == 2 || n == 3) && name == "setval" => {
                let seq = match &bound[0].0 {
                    Bound::Const(Value::Text(s)) => s,
                    Bound::Const(Value::Reg(r)) => &*r.text,
                    _ => return Err(sql_err("0A000", format!("{name}() supports only a constant sequence name"))),
                };
                let (seq_schema, seq_name) = parse_regclass(seq)?;
                let seq = self.sequence(seq_schema.as_deref(), &seq_name, name)?;
                let big = Ty::Is(DataType::BigInt);
                if n == 1 {
                    return Ok(typed(Bound::NextVal(seq), big));
                }
                let called = match bound.get(2) {
                    None | Some((Bound::Const(Value::Boolean(true)), _, _)) => true,
                    Some((Bound::Const(Value::Boolean(false)), _, _)) => false,
                    _ => return Err(sql_err("0A000", "setval() supports only a constant is_called argument")),
                };
                match coerce(bound.remove(1), DataType::BigInt)? {
                    (e, Ty::Is(t), _) if t.is_int() => Ok(typed(Bound::SetVal(seq, Box::new(e), called), big)),
                    _ => Err(missing()),
                }
            }
            ("currval", 1) | ("lastval", 0) => {
                let session = self.session.ok_or_else(|| sql_err("0A000", format!("cannot use {name}() here")))?;
                if session.recorder().is_some() {
                    return Err(sql_err("0A000", format!("a view with {name}() is not supported yet")));
                }
                let seq = match bound.first() {
                    None => None,
                    Some((Bound::Const(v @ (Value::Text(_) | Value::Reg(_))), _, _)) => {
                        let (schema, seq) = parse_regclass(&v.to_string())?;
                        let s = session.known_sequence(schema.as_deref(), &seq)?;
                        privileges::check_sequence(session, &s.0, privileges::USAGE | privileges::SELECT)?;
                        Some(s)
                    }
                    Some(_) => return Err(sql_err("0A000", "currval() supports only a constant sequence name")),
                };
                Ok(typed(Bound::CurrVal(seq), Ty::Is(DataType::BigInt)))
            }
            ("mod", 2) => {
                let r = bound.remove(1);
                binary(BinOp::Mod, bound.remove(0), r).map_err(|_| missing())
            }
            ("width_bucket", 2) => arrayfn::bind_call(name, decay_args(bound)), // wersja z tablicą progów
            ("trunc", 1) if matches!(bound[0].1, Ty::Is(ty) if ty.is_mac()) => self.table_call(schema, name, decay_args(bound), pos),
            _ if func::is_function(name) => func::bind(name, decay_args(bound)).unwrap_or_else(|| Err(missing())),
            _ if sqljson::is_function(name) => self.record_call(name, bound),
            _ if jsonfn::is_function(name) => jsonfn::bind_call(name, decay_args(bound)),
            _ if arrayfn::is_function(name) => arrayfn::bind_call(name, decay_args(bound)),
            // `point('(1,2)')`, `box(prostokąt)`: jak w PostgreSQL to rzutowanie, zanim zacznie się wybór wariantu
            _ if geofn::is_cast(name, &bound) => match builtin::cast_target(name) {
                Some(to) => self.explicit_cast(bound.remove(0), to),
                None => Err(missing()),
            },
            _ if builtin::is_function(name) => self.table_call(schema, name, decay_args(bound), pos),
            _ if is_advisory(name) => self.advisory(name, decay_args(bound)).map_err(|e| e.unwrap_or_else(missing)),
            _ if schema.is_some() => Err(missing()),
            _ => match builtin::cast_target(name) {
                Some(to) if bound.len() == 1 && !self.has_function(name)? => {
                    self.explicit_cast(bound.remove(0), to)
                }
                // literał może być zakresem albo wielozakresem
                None if rangefn::is_ambiguous(name, &bound) && !self.has_function(name)? => {
                    Err(sql_err("42725", format!("function {name}(unknown) is not unique"))
                        .with_hint("Could not choose a best candidate function. You might need to add explicit type casts."))
                }
                _ => self.user_call(schema, name, CallArgs { args: bound, names: Vec::new(), variadic }, pos),
            },
        }
    }

    /// Schemat, w którym rozszerzenie ma własny wariant tej funkcji wbudowanej, pasujący do argumentów (`replace(citext, ...)`). Nie zależy od
    /// `search_path`, żeby to samo wyrażenie w zapytaniu i w opisie tabeli znaczyło to samo.
    pub fn extension_schema(&self, name: &str, args: &[Typed]) -> Result<Option<Name>> {
        let special = |a: &Typed| matches!(a.1, Ty::Is(t) if super::base_type::kind_of(t.storage_type()).is_some());
        if !args.iter().any(special) || !super::extension::is_overload(name) {
            return Ok(None);
        }
        let (Some(session), Some(types)) = (self.session, domain::current()) else { return Ok(None) };
        for def in &types.bases {
            let list = session.functions(Some(&def.schema), name)?;
            if list.iter().any(|f| f.native().is_some() && f.accepts(args.len()) && routine::fits(&f.types().collect::<Vec<_>>(), args)) {
                return Ok(Some(Name { text: def.schema.clone(), pos: 0 }));
            }
        }
        Ok(None)
    }

    fn has_function(&self, name: &str) -> Result<bool> {
        Ok(match self.session {
            Some(s) if !self.only_builtin => !s.functions(None, name)?.is_empty(),
            _ => false,
        })
    }

    /// Funkcja z tabeli w `builtin.rs`, chyba że lepiej pasuje funkcja użytkownika o tej samej nazwie.
    #[inline(never)]
    fn table_call(&self, schema: Option<&Name>, name: &str, args: Vec<Typed>, pos: usize) -> Result<Typed> {
        if schema.is_none() && self.has_function(name)? {
            let list = self.session.map_or_else(|| Ok(Arc::default()), |s| s.functions(None, name))?;
            let call = CallArgs { args, names: Vec::new(), variadic: false };
            if routine::choose(name, &list, &call).is_ok_and(|c| builtin::yields_to(name, &call.args, &c.types)) {
                return self.user_call(None, name, call, pos);
            }
            return self.table_call(Some(&Name { text: "pg_catalog".into(), pos }), name, call.args, pos);
        }
        let types: Vec<_> = args.iter().map(|a| a.1.name()).collect();
        let missing = format!("function {name}({}) does not exist or is not supported", types.join(", "));
        builtin::bind(name, args)?.ok_or_else(|| no_match(missing))
    }

    /// Obiekty i role podane w `has_*_privilege` numerem (`oid`, `regclass`) zamienia na nazwy.
    #[inline(never)]
    fn named_objects(&self, function: &str, args: Vec<Typed>) -> Result<Vec<Typed>> {
        let numeric = |a: &Typed| matches!(a.1, Ty::Is(t) if t.is_oid() || t.is_int());
        if !args.iter().any(numeric) {
            return Ok(args);
        }
        let session = self.session.ok_or_else(|| sql_err("0A000", format!("cannot use {function}() here")))?;
        let ask = Ask::named(function);
        let own = ask.map_or(2, Ask::arguments);
        let first = args.len() - own;
        let mut out: Vec<Typed> = Vec::with_capacity(args.len());
        for (i, a) in args.into_iter().enumerate() {
            if !numeric(&a) {
                out.push(a);
                continue;
            }
            let text = |e| typed(e, Ty::Is(DataType::Text));
            out.push(match (ask, i.checked_sub(first)) {
                (_, None) | (None, Some(0)) => text(pg::name_of(session, RegKind::Role, a.0)?),
                (Some(Ask::Database), Some(0)) => text(pg::database_name(session, a.0)?),
                (Some(Ask::Column), Some(1)) => text(pg::column_of(session, out[first].0.clone(), a.0)?),
                (Some(ask), Some(0)) => {
                    let kind = match ask {
                        Ask::Schema => RegKind::Namespace,
                        Ask::Function => RegKind::Procedure,
                        Ask::Type => RegKind::Type,
                        _ => RegKind::Class,
                    };
                    text(pg::name_of(session, kind, a.0)?)
                }
                _ => a,
            });
        }
        Ok(out)
    }

    #[inline(never)]
    fn role_call(&self, f: RoleFn, args: Vec<Bound>) -> Result<Typed> {
        let roles = self.session.map_or_else(|| Ok(Arc::default()), |s| s.roles())?;
        let directory = match (f, self.session) {
            (RoleFn::HasPrivilege(ask), Some(s)) => Some(s.directory(ask)?),
            (RoleFn::HasPrivilege(_), None) => return Err(sql_err("0A000", "cannot ask about privileges here")),
            _ => None,
        };
        let t = if matches!(f, RoleFn::HasRole | RoleFn::HasPrivilege(_)) { DataType::Boolean } else { DataType::Text };
        Ok(typed(Bound::Role(Box::new(RoleCall { f, args, roles, directory })), Ty::Is(t)))
    }

    /// `Err(None)` = nie ma takiego wariantu.
    #[inline(never)]
    fn advisory(&self, name: &str, args: Vec<Typed>) -> std::result::Result<Typed, Option<Error>> {
        let kind = AdvisoryKind::of(name).ok_or(None)?;
        let count = args.len();
        let to = if count == 2 { DataType::Integer } else { DataType::BigInt };
        if (kind == AdvisoryKind::UnlockAll) != (count == 0) || !routine::fits(&[to, to][..count.min(2)], &args) || count > 2 {
            return Err(None);
        }
        let args = args.into_iter().map(|a| coerce(a, to).map(|(e, ..)| e)).collect::<Result<_>>()?;
        let locks = self.session.and_then(|s| s.advisory()).ok_or_else(|| sql_err("0A000", format!("cannot use {name}() here")))?;
        let t = match kind {
            AdvisoryKind::Lock { wait: false, .. } | AdvisoryKind::Unlock { .. } => DataType::Boolean,
            _ => DataType::Text,
        };
        Ok(typed(Bound::Advisory(Box::new(AdvisoryCall { kind, args, locks })), Ty::Is(t)))
    }

    /// Funkcja użytkownika (nazwy wbudowane mają pierwszeństwo).
    #[inline(never)]
    fn user_call(&self, schema: Option<&Name>, name: &str, call: CallArgs, pos: usize) -> Result<Typed> {
        if let Some((kind, multi)) = self.range_constructor(schema, name, &call, pos)? {
            return self.new_range(kind, multi, name, call);
        }
        if let ([_], [], false) = (&call.args[..], &call.names[..], call.variadic)
            && let Some(ty) = self.base_type(schema, name, pos)?
        {
            let mut call = call;
            return self.explicit_cast(call.args.remove(0), ty);
        }
        let base_saved = (name == "populate_record" && call.args.len() == 2 && call.names.is_empty()).then(|| call.args[0].clone());
        let (func, args) = self.choose(schema, name, call, pos)?;
        if func.body == super::extension::hstore::POPULATE_ID
            && let Some(base) = base_saved
        {
            let h = (args[1].clone(), Ty::Is(DataType::Base(super::base_type::BaseKind::Hstore)), Derivation::None);
            return self.populate_hstore(vec![base, h], "populate_record");
        }
        if !func.set {
            return Ok(routine::value(func, args));
        }
        self.user_rows(func, args)
    }

    /// `citext('Ab')`: nazwa typu z rozszerzenia użyta jak funkcja to rzutowanie, jak przy typach wbudowanych.
    /// `hstore(...)` ma własne funkcje w katalogu, więc nie przechwytujemy go tutaj.
    fn base_type(&self, schema: Option<&Name>, name: &str, pos: usize) -> Result<Option<DataType>> {
        let Some(session) = self.session.filter(|_| !self.only_builtin && domain::active(|m| m.bases.iter().find(|b| b.kind == super::base_type::BaseKind::Citext && b.kind.name() == name).map(drop)).is_some()) else {
            return Ok(None);
        };
        let full = ObjectName { schema: schema.cloned(), name: Name { text: name.to_string(), pos } };
        let Some(found) = session.resolve_type(&full)? else { return Ok(None) };
        if !matches!(&found, UserType::Base(b) if b.kind == super::base_type::BaseKind::Citext) {
            return Ok(None);
        }
        if let Some(rec) = session.recorder() {
            rec.user_type(found.schema(), found.name(), &full);
        }
        Ok(Some(found.data_type()))
    }

    /// Zakres użytkownika, którego konstruktorem jest to wywołanie. W jednym schemacie funkcja i zakres nie mogą mieć tej samej nazwy, więc
    /// o wyborze decyduje kolejność schematów na ścieżce; tak samo szuka [`super::names`].
    pub fn range_constructor(&self, schema: Option<&Name>, name: &str, call: &CallArgs, pos: usize) -> Result<Option<(RangeKind, bool)>> {
        let Some(session) = self.session.filter(|_| !self.only_builtin) else { return Ok(None) };
        let path = session.schemas();
        let list = session.functions(schema.map(|s| s.text.as_str()), name)?;
        let place = |s: &str| path.iter().position(|x| x == s);
        let first = list.iter().filter(|f| f.accepts(call.args.len())).map(|f| place(&f.schema)).min();
        let full = ObjectName { schema: schema.cloned(), name: Name { text: name.to_string(), pos } };
        let Some(found) = session.resolve_type(&full)? else { return Ok(None) };
        let (UserType::Range(r) | UserType::Multirange(r)) = &found else { return Ok(None) };
        if first.is_some_and(|f| f < place(found.schema())) {
            return Ok(None);
        }
        if let Some(rec) = session.recorder() {
            rec.user_type(found.schema(), found.name(), &full);
        }
        Ok(Some((r.kind(), matches!(found, UserType::Multirange(_)))))
    }

    #[inline(never)]
    pub fn new_range(&self, kind: RangeKind, multi: bool, name: &str, mut call: CallArgs) -> Result<Typed> {
        let to = if multi { DataType::Multirange(kind) } else { DataType::Range(kind) };
        // jeden literał bez typu to rzutowanie, jak przy każdej nazwie typu w PostgreSQL
        if !call.variadic && matches!(call.args[..], [(_, Ty::Unknown, _)]) {
            return self.explicit_cast(call.args.remove(0), to);
        }
        let shown = call.shown();
        let args = call.args.into_iter().map(|(e, t, d)| match t {
            Ty::Is(t) if t.has_domain() => (e, Ty::Is(t.storage_type()), d),
            t => (e, t, d),
        });
        let made = if !call.names.is_empty() { None } else { rangefn::construct(kind, multi, call.variadic, args.collect()) };
        let (e, ..) = made.unwrap_or_else(|| Err(no_match(format!("function {name}({shown}) does not exist or is not supported"))))?;
        Ok(typed(self.wrap_domain(e, to, false)?, Ty::Is(to)))
    }

    /// Wybiera wariant funkcji użytkownika i dopasowuje do niego argumenty.
    pub fn choose(&self, schema: Option<&Name>, name: &str, call: CallArgs, pos: usize) -> Result<(Arc<Function>, Vec<Bound>)> {
        let chosen = self.variant(schema, name, &call)?;
        if chosen.func.is_aggregate() {
            return Err(sql_err("42803", AGGREGATE_NOT_HERE));
        }
        self.uses(&chosen.func, pos);
        chosen.bind(self, call.args)
    }

    /// Wariant funkcji albo agregatu użytkownika pasujący do argumentów.
    pub fn variant(&self, schema: Option<&Name>, name: &str, call: &CallArgs) -> Result<routine::Chosen> {
        let shown = match schema {
            Some(s) => format!("{}.{name}", s.text),
            None => name.to_string(),
        };
        let missing = |call: &CallArgs| no_match(format!("function {shown}({}) does not exist or is not supported", call.shown()));
        let Some(session) = self.session else { return Err(missing(call)) };
        let list = session.functions(schema.map(|s| s.text.as_str()), name)?;
        if list.is_empty() {
            if orderedset::has_arity(name, call.args.len()) && schema.is_none_or(|s| s.text == "pg_catalog") {
                return Err(orderedset::within_required(name));
            }
            return Err(missing(call));
        }
        let chosen = routine::choose(&shown, &list, call)?;
        if chosen.func.is_trigger() {
            return Err(sql_err("0A000", "trigger functions can only be called as triggers"));
        }
        privileges::check_execute(session, &chosen.func)?;
        Ok(chosen)
    }

    /// Zapamiętuje, że instrukcja woła tę funkcję.
    pub fn uses(&self, func: &Function, pos: usize) {
        let Some(session) = self.session else { return };
        if let Some(r) = session.recorder() {
            r.function(func, pos);
        }
        if session.fixes_clock() {
            self.now.get_or_init(super::now); // `now()` w funkcji ma być tą samą chwilą co w całej instrukcji
        }
    }

    fn aggregate(&self, name: &str, args: &[Expr], star: bool, distinct: bool, spec: Option<&AggSpec>) -> Result<Typed> {
        let list = self.aggregates.ok_or_else(|| sql_err("42803", AGGREGATE_NOT_HERE))?;
        let inner = Binder { aggregates: None, windows: Err("42803"), srfs: Err(expand::IN_AGGREGATE), ..*self };
        let (agg, result) = inner.aggregate_of(name, args, star, distinct, spec)?;
        Ok(keep_aggregate(list, agg, result))
    }

    /// Agregat (zwykły albo w oknie) i typ jego wyniku.
    pub fn aggregate_of(&self, name: &str, args: &[Expr], star: bool, distinct: bool, spec: Option<&AggSpec>) -> Result<(Aggregate, DataType)> {
        let (arg, arg2, ty, ty2, in_deriv) = match args {
            [] if star && name == "count" => (None, None, DataType::BigInt, None, Derivation::None),
            [k, v] if name.starts_with("jsonb_object_agg") || name.starts_with("json_object_agg") => {
                let (k, kt, _) = self.output_with_derivation(k)?;
                let (v, vt, _) = self.output_with_derivation(v)?;
                super::zone::depends_on_types(kt, DataType::Text);
                super::zone::depends_on_types(vt, DataType::Text);
                (Some(k), Some(v), kt, Some(vt), Derivation::None)
            }
            [y, x] if Regression::of(name).is_some() => {
                let (y, x) = (self.bind(y)?, self.bind(x)?);
                let double = DataType::Double;
                if !routine::fits(&[double, double], &[y.clone(), x.clone()]) {
                    return Err(no_match(format!("function {name}({}, {}) does not exist", y.1.name(), x.1.name())));
                }
                let cast = |a: Typed| -> Result<Bound> {
                    let (e, t, _) = coerce(a, double)?;
                    Ok(if t == Ty::Is(double) { e } else { Bound::Cast { expr: Box::new(e), to: double, explicit: false } })
                };
                (Some(cast(y)?), Some(cast(x)?), double, Some(double), Derivation::None)
            }
            [val, delim] if name == "string_agg" => {
                let b1 = self.bind(val)?;
                let b2 = self.bind(delim)?;
                let t1n = b1.1.name();
                let t2n = b2.1.name();
                if matches!(b1.1, Ty::Is(DataType::Bytea)) || matches!(b2.1, Ty::Is(DataType::Bytea)) {
                    let c1 = coerce(b1, DataType::Bytea)?;
                    let c2 = coerce(b2, DataType::Bytea)?;
                    if c1.1 != Ty::Is(DataType::Bytea) || c2.1 != Ty::Is(DataType::Bytea) {
                        return Err(no_match(format!("function string_agg({t1n}, {t2n}) does not exist")));
                    }
                    (Some(c1.0), Some(c2.0), DataType::Bytea, Some(DataType::Bytea), Derivation::None)
                } else {
                    let c1 = coerce(b1, DataType::Text)?;
                    let c2 = coerce(b2, DataType::Text)?;
                    if !matches!(c1.1, Ty::Is(t) if t.is_string()) || !matches!(c2.1, Ty::Is(t) if t.is_string()) {
                        return Err(no_match(format!("function string_agg({t1n}, {t2n}) does not exist")));
                    }
                    let (e1, _, d1) = output_with_derivation(c1)?;
                    let (e2, _, d2) = output_with_derivation(c2)?;
                    (Some(e1), Some(e2), DataType::Text, Some(DataType::Text), d1.into_text().combine(&d2.into_text())?)
                }
            }
            [a] => {
                let (e, t, d) = self.output_with_derivation(a)?;
                if name.starts_with("json_agg") || name.starts_with("jsonb_agg") {
                    super::zone::depends_on_types(t, DataType::Text);
                }
                match t {
                    // jak w PostgreSQL: `regclass`, `regconfig` itd. mają min i max tylko jako `oid`
                    DataType::Reg(_) if matches!(name, "min" | "max") => {
                        (Some(Bound::Cast { expr: Box::new(e), to: DataType::Oid, explicit: false }), None, DataType::Oid, None, Derivation::None)
                    }
                    _ => (Some(e), None, t, None, d),
                }
            }
            _ => return Err(no_match(format!("function {name} with these arguments does not exist"))),
        };
        let filter = self.aggregate_filter(spec)?;
        let mut order = spec.map_or_else(|| Ok(Vec::new()), |s| self.aggregate_order(s))?;
        if name == "string_agg" {
            for o in order.iter_mut().filter(|o| arg.as_ref() == Some(&o.expr) || arg2.as_ref() == Some(&o.expr)) {
                o.as_text_argument();
            }
        }
        self.check_level(arg.iter().chain(arg2.iter()).chain(filter.iter()).chain(order.iter().map(|s| &s.expr)))?;
        let mut collation = Collation::default();
        if distinct {
            ty.require(false)?;
            if let Some(t2) = ty2 {
                t2.require(false)?;
            }
            if ty.is_collatable() || ty.folds_case() {
                collation = in_deriv.resolve(name)?;
            }
            if order.iter().any(|o| arg.as_ref() != Some(&o.expr) && arg2.as_ref() != Some(&o.expr)) {
                return Err(sql_err("42P10", "in an aggregate with DISTINCT, ORDER BY expressions must appear in argument list"));
            }
        }
        let missing = || no_match(format!("function {name}({}) does not exist", ty.shown()));
        let exact = DataType::Numeric(None);
        let (strict, unique) = (name.ends_with("_strict"), name.contains("_unique"));
        let (kind, result, deriv) = match name {
            "count" => (AggKind::Count, DataType::BigInt, Derivation::None),
            // jak w pgvector: sum i avg dla vector i halfvec (wynik tego samego typu, bez wymiaru)
            "sum" | "avg" if matches!(ty, DataType::Vector(_) | DataType::HalfVec(_)) => {
                let t = ty.general();
                (if name == "sum" { AggKind::Sum(t) } else { AggKind::Avg(t) }, t, Derivation::None)
            }
            "sum" | "avg" if is_interval(ty) => {
                (if name == "sum" { AggKind::Sum(INTERVAL) } else { AggKind::Avg(INTERVAL) }, INTERVAL, Derivation::None)
            }
            "sum" if ty == DataType::Money => (AggKind::Sum(ty), ty, Derivation::None),
            "sum" | "avg" if ty.is_number() => {
                // jak w PostgreSQL: sum(real) liczy w real, avg(real) w double precision
                let t = match ty {
                    DataType::Double => DataType::Double,
                    DataType::Real if name == "sum" => DataType::Real,
                    DataType::Real => DataType::Double,
                    DataType::SmallInt | DataType::Integer if name == "sum" => DataType::BigInt,
                    _ => exact,
                };
                (if name == "sum" { AggKind::Sum(t) } else { AggKind::Avg(t) }, t, Derivation::None)
            }
            "variance" | "var_samp" | "var_pop" | "stddev" | "stddev_samp" | "stddev_pop" if ty.is_number() => {
                let kind = AggKind::Variance { exact: !ty.is_float(), sample: !name.ends_with("_pop"), root: name.starts_with("stddev") };
                (kind, if ty.is_float() { DataType::Double } else { exact }, Derivation::None)
            }
            // BOOLEAN/JSON/JSONPATH/itd. nie mają min/max (jak w PostgreSQL – wymagany porządek)
            "min" | "max"
                if !matches!(ty, DataType::Boolean | DataType::Uuid | DataType::MacAddr | DataType::MacAddr8 | DataType::Json | DataType::Jsonb | DataType::Xml | DataType::Range(_) | DataType::Multirange(_))
                    && ty.require(true).is_ok() =>
            {
                if ty.is_collatable() || ty.folds_case() {
                    collation = in_deriv.resolve(name)?;
                }
                let t = match ty {
                    t if t.folds_case() => t.general(),
                    DataType::Char(_) => DataType::Char(None),
                    t if t.is_string() => DataType::Text,
                    t => t,
                };
                (if name == "min" { AggKind::Min } else { AggKind::Max }, t, in_deriv)
            }
            "bit_and" | "bit_or" | "bit_xor" if ty.is_int() || matches!(ty, DataType::Bit(_) | DataType::VarBit(_)) => {
                let op = match name {
                    "bit_and" => BinOp::BitAnd,
                    "bit_or" => BinOp::BitOr,
                    _ => BinOp::BitXor,
                };
                (AggKind::Bits(op), if ty.is_int() { ty } else { DataType::Bit(None) }, Derivation::None)
            }
            "range_agg" if let Some((k, _)) = ty.range_kind() => (AggKind::RangeAgg(k), DataType::Multirange(k), Derivation::None),
            "range_intersect_agg" if ty.range_kind().is_some() => (AggKind::RangeIntersect, ty.storage_type(), Derivation::None),
            "any_value" => (AggKind::AnyValue, ty.general(), in_deriv),
            _ if let (Some(r), 2) = (Regression::of(name), args.len()) => {
                (AggKind::Regression(r), if r == Regression::Count { DataType::BigInt } else { DataType::Double }, Derivation::None)
            }
            "bool_and" | "every" if ty == DataType::Boolean => (AggKind::BoolAnd, ty, Derivation::None),
            "bool_or" if ty == DataType::Boolean => (AggKind::BoolOr, ty, Derivation::None),
            "jsonb_agg" | "jsonb_agg_strict" => (AggKind::JsonbAgg { strict }, DataType::Jsonb, Derivation::None),
            _ if name.starts_with("jsonb_object_agg") && args.len() == 2 => (AggKind::JsonbObjectAgg { strict, unique }, DataType::Jsonb, Derivation::None),
            "json_agg" | "json_agg_strict" => {
                (AggKind::JsonAgg { array: ty.element().is_some() || ty.is_row(), strict }, DataType::Json, Derivation::None)
            }
            _ if name.starts_with("json_object_agg") && args.len() == 2 => (AggKind::JsonObjectAgg { strict, unique }, DataType::Json, Derivation::None),
            "string_agg" if args.len() == 2 && ty == DataType::Text => (AggKind::StringAggText, DataType::Text, in_deriv),
            "string_agg" if args.len() == 2 && ty == DataType::Bytea => (AggKind::StringAggBytes, DataType::Bytea, Derivation::None),
            "xmlagg" if ty == DataType::Xml => (AggKind::XmlAgg, ty, Derivation::None),
            "array_agg" => {
                let (elem, array, res) = match ty.element() {
                    Some(e) => (e.general(), true, ty.general()),
                    None => (ty.general(), false, ty.general().array_of()),
                };
                (AggKind::ArrayAgg { elem, array, distinct }, res, in_deriv)
            }
            _ => return Err(missing()),
        };
        // jak w PostgreSQL: różne wartości przychodzą posortowane, więc sklejony tekst ma ustaloną kolejność
        let mut order = order;
        if distinct && order.is_empty() && matches!(kind, AggKind::StringAggText | AggKind::StringAggBytes | AggKind::JsonAgg { .. } | AggKind::JsonbAgg { .. }) {
            let sorted = [(&arg, Some(ty)), (&arg2, ty2)].into_iter().filter_map(|(e, t)| Some((e.clone()?, t?)));
            for (expr, _) in sorted.filter(|(_, t)| t.require(true).is_ok()) {
                order.push(SortKey { expr, desc: false, nulls_first: false, collation: collation.clone() });
            }
        }
        Ok((Aggregate { kind, arg, arg2, distinct, filter, order, direct: Vec::new(), collation, deriv, user: None }, result))
    }

    /// `ORDER BY` w nawiasie agregatu.
    pub fn aggregate_order(&self, spec: &AggSpec) -> Result<Vec<SortKey>> {
        let mut order = Vec::with_capacity(spec.order.len());
        for o in &spec.order {
            let (expr, ty, d) = self.output_with_derivation(&o.expr)?;
            ty.require(true)?;
            let collation = d.resolve("ORDER BY")?;
            order.push(SortKey { expr, desc: o.desc, nulls_first: o.nulls_first, collation });
        }
        Ok(order)
    }

    pub fn aggregate_filter(&self, spec: Option<&AggSpec>) -> Result<Option<Bound>> {
        let b = Binder { windows: Err("42P20"), ..*self };
        spec.and_then(|s| s.filter.as_ref()).map(|f| b.boolean(f, "FILTER")).transpose()
    }

    /// Agregat, który czyta tylko kolumny zapytania zewnętrznego, należy do tamtego zapytania. Tego nie umiemy.
    pub fn check_level<'b>(&self, exprs: impl Iterator<Item = &'b Bound> + Clone) -> Result<()> {
        if self.windows.err() == Some("42803")
            && exprs.clone().any(|e| e.any(&|e| matches!(e, Bound::Outer(..))))
            && !exprs.clone().any(|e| e.any(&|e| matches!(e, Bound::Column(_))))
        {
            return Err(sql_err("0A000", "an aggregate over columns of the outer query is not supported yet"));
        }
        Ok(())
    }

    /// Tabela o tej nazwie lub aliasie w FROM tego zapytania.
    pub fn qualified(&self, schema: Option<&Name>, q: &Name) -> Option<&'a ScopeTable<'a>> {
        self.tables.iter().chain(self.versions).find(|t| match schema {
            Some(s) => t.schema == Some(s.text.as_str()) && t.visible == q.text,
            None => t.visible == q.text,
        })
    }

    pub fn no_table(&self, schema: Option<&Name>, q: &Name) -> Error {
        let shown = match schema {
            Some(s) => format!("{}.{}", s.text, q.text),
            None => q.text.clone(),
        };
        let hidden = self.tables.iter().any(|t| t.table.name == q.text);
        let what = if hidden { "invalid reference to" } else { "missing" };
        let pos = schema.unwrap_or(q).pos;
        sql_err_at("42P01", format!("{what} FROM-clause entry for table \"{shown}\""), pos)
    }

    pub fn has_column(&self, name: &str) -> bool {
        self.tables.iter().any(|t| t.table.column(name).is_some())
    }

    /// Kolumna z tego zapytania (bez zewnętrznych). `level` = ile zapytań wyżej jest to zapytanie (dla [`Recorder`]).
    fn own_column(&self, schema: Option<&Name>, table: Option<&Name>, name: &Name, inner: &Binder, level: usize) -> Result<Option<(Bound, DataType, Derivation)>> {
        let note = |t: &ScopeTable, i: usize| {
            if let Some(r) = self.session.and_then(|s| s.recorder()) {
                // nazwę tabeli wolno dopisać, gdy żadne zapytanie po drodze nie ma tabeli o tej samej nazwie
                let mut below = std::iter::successors(Some(inner), |b| b.outer).take(level);
                r.column(t, i, name, table, below.all(|b| b.qualified(None, &Name { text: t.visible.into(), pos: 0 }).is_none()));
            }
        };
        let col_deriv = |t: &ScopeTable, i: usize| t.table.columns[i].derivation();
        let ambiguous = || sql_err_at("42702", format!("column reference \"{}\" is ambiguous", name.text), name.pos);
        // podzapytanie i funkcja mogą mieć dwie kolumny o tej samej nazwie
        let twice = |t: &ScopeTable, i: usize| t.table.columns[i + 1..].iter().any(|c| c.name == name.text);
        if let Some(q) = table {
            let Some(t) = self.qualified(schema, q) else { return Ok(None) };
            let shown = match schema {
                Some(s) => format!("{}.{}", s.text, q.text),
                None => q.text.clone(),
            };
            let missing = || sql_err_at("42703", format!("column {shown}.{} does not exist", name.text), name.pos);
            let Some(i) = t.table.column(&name.text) else {
                return match self.table_oid(t, name)? {
                    Some(found) => Ok(Some(found)),
                    None => Err(missing()),
                };
            };
            if twice(t, i) {
                return Err(ambiguous());
            }
            note(t, i);
            return Ok(Some((t.value(i)?, t.table.columns[i].ty, col_deriv(t, i))));
        }
        // ostatnie USING obejmuje wcześniejsze o tej samej nazwie
        let merged = self.merged.iter().rev().find(|m| m.name == name.text);
        let hidden = |c: usize| merged.is_some_and(|m| m.hides.contains(&c));
        let mut found = self.tables.iter().filter_map(|t| t.table.column(&name.text).map(|i| (t, i))).filter(|(t, i)| !hidden(t.offset + i));
        let mut repeated = false;
        let first = match merged {
            Some(m) => Some((m.expr.clone(), m.ty, m.derivation.clone())),
            None => match found.next() {
                Some((t, i)) => {
                    note(t, i);
                    repeated = twice(t, i);
                    Some((t.value(i)?, t.table.columns[i].ty, col_deriv(t, i)))
                }
                None => None,
            },
        };
        if repeated || found.next().is_some() {
            return Err(ambiguous());
        }
        if first.is_none() && name.text == "tableoid" {
            let mut found = None;
            for t in self.tables {
                if let Some(one) = self.table_oid(t, name)? && found.replace(one).is_some() {
                    return Err(ambiguous());
                }
            }
            return Ok(found);
        }
        Ok(first)
    }

    /// Kolumna systemowa `tableoid` tabeli; widok, podzapytanie i funkcja jej nie mają.
    #[cold]
    #[inline(never)]
    fn table_oid(&self, t: &ScopeTable, name: &Name) -> Result<Option<(Bound, DataType, Derivation)>> {
        let (Some(s), "tableoid", false) = (self.session, name.text.as_str(), t.table.schema.is_empty()) else { return Ok(None) };
        if t.table.oid_column {
            return Ok(Some((Bound::Column(t.offset + t.table.width()), DataType::Oid, Derivation::None)));
        }
        if t.table.leaves.as_ref().is_some_and(|l| l.family().is_some()) {
            return Err(sql_err_at("0A000", "tableoid is not supported here for a table with inheritance children", name.pos));
        }
        // opis z FROM bywa złożony z kolumn podzapytania albo widoku; prawdziwa tabela ma korzeń albo definicję partycji
        if t.table.root == 0 && t.table.scheme.is_none() && t.table.schema != "pg_catalog" {
            return Ok(None);
        }
        let columns = (0..t.table.columns.len()).map(|i| Bound::Column(t.offset + i)).collect();
        let (e, _, d) = pg::table_oid(s, t.table, columns, matches!(t.row, TableRow::Nullable))?;
        Ok(Some((e, DataType::Oid, d)))
    }

    pub fn column(&self, schema: Option<&Name>, table: Option<&Name>, name: &Name) -> Result<Typed> {
        if schema.is_none()
            && let Some(v) = self.vars.filter(|v| v.conflict() == Conflict::Variable)
            && let Some(found) = v.find(table, name)?
        {
            return Ok(found);
        }
        let mut scope = Some(self);
        let mut level = 0;
        while let Some(b) = scope {
            if let Some((mut e, ty, deriv)) = b.own_column(schema, table, name, self, level)? {
                if level > 0 {
                    // kolumna scalona przez FULL JOIN USING i kolumna wirtualna to całe wyrażenia
                    e.map_columns(0, &mut |c| Bound::Outer(level, c));
                }
                if schema.is_none()
                    && let Some(v) = self.vars
                {
                    ambiguous(v, table, name)?;
                }
                return Ok((e, Ty::Is(ty), deriv));
            }
            scope = b.outer;
            level += 1;
        }
        if schema.is_none()
            && table.is_none()
            && let Some(found) = self.table_row(None, name)?
        {
            if let Some(v) = self.vars {
                ambiguous(v, None, name)?;
            }
            return Ok(found);
        }
        if schema.is_none()
            && let Some(v) = self.vars
            && let Some(found) = v.find(table, name)?
        {
            return Ok(found);
        }
        Err(match table {
            Some(q) => self.no_table(schema, q),
            None => sql_err_at("42703", format!("column \"{}\" does not exist", name.text), name.pos),
        })
    }

    /// Plan podzapytania i typy jego kolumn. `single` = musi mieć jedną kolumnę.
    fn subquery(&self, s: &Select, single: bool) -> Result<(SelectPlan, DataType, Derivation)> {
        let (plan, types) = self.subquery_columns(s)?;
        if single && types.len() != 1 {
            return Err(sql_err("42601", "subquery must return only one column"));
        }
        let (ty, d) = types.first().cloned().unwrap_or((DataType::Integer, Derivation::None));
        Ok((plan, ty, d))
    }

    /// Plan podzapytania i typy wszystkich jego kolumn.
    pub fn subquery_columns(&self, s: &Select) -> Result<(SelectPlan, Vec<(DataType, Derivation)>)> {
        let session = self.session.ok_or_else(|| sql_err("0A000", "cannot use subquery here"))?;
        let cx = Context {
            session,
            params: self.params,
            reusable: false,
            now: self.now,
            outer: Some(self),
            ctes: self.ctes,
            level: self.level + 1,
            deepest: self.deepest,
            vars: self.vars,
        };
        let (plan, columns) = plan::select(cx, s, &[])?;
        let cols = columns
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let d = plan.item_derivations.get(i).cloned().unwrap_or_else(|| Derivation::for_ty(Ty::Is(c.data_type))).into_implicit();
                (c.data_type, d)
            })
            .collect();
        Ok((plan, cols))
    }

    pub fn bind(&self, e: &Expr) -> Result<Typed> {
        routine::check_depth()?;
        if rowcmp::involved(e) {
            return self.bind_rows(e);
        }
        Ok(match e {
            Expr::Row(items, _) => self.row_constructor(items)?,
            Expr::Field { .. } | Expr::FieldAt { .. } => self.bind_field(e)?,
            Expr::WholeRow { schema, table } => self.whole_row(schema.as_ref(), table)?,
            Expr::Expand(e) => self.bind(e)?,
            Expr::RowKeys => self.row_keys(),
            Expr::CurrentOf(name) => self.current_of(name)?,
            Expr::Named(n, _) => return Err(sql_err_at("42601", "a named argument is allowed only in a function call", n.pos)),
            Expr::Array(list, pos) => at(self.array(list, None), *pos)?,
            Expr::Subscript { .. } | Expr::QuantifiedArray { .. } | Expr::ArraySelect(..) => self.bind_array(e)?,
            Expr::Null => typed(Bound::Const(Value::Null), Ty::Unknown),
            Expr::String(s) => typed(Bound::Const(Value::Text(s.clone())), Ty::Unknown),
            Expr::Boolean(b) => typed(Bound::Const(Value::Boolean(*b)), BOOL),
            Expr::Number(n) => match n.parse::<i64>() {
                Ok(n) => match i32::try_from(n) {
                    Ok(n) => typed(Bound::Const(Value::Integer(n)), Ty::Is(DataType::Integer)),
                    Err(_) => typed(Bound::Const(Value::BigInt(n)), Ty::Is(DataType::BigInt)),
                },
                Err(_) => {
                    let t = DataType::Numeric(None);
                    typed(Bound::Const(parse_text(n, t)?), Ty::Is(t))
                }
            },
            Expr::Param(i) if let Some(v) = self.vars => v.param(*i)?,
            Expr::Param(i) => {
                let v = self.params.get(*i).ok_or_else(|| sql_err("42P02", format!("there is no parameter ${}", i + 1)))?;
                match v.data_type() {
                    Some(t) if self.reusable => (Bound::Param(*i), Ty::Is(t), Derivation::for_ty(Ty::Is(t))),
                    Some(t) => (Bound::Const(v.clone()), Ty::Is(t), Derivation::for_ty(Ty::Is(t))),
                    None => super::exec::unset(*i),
                }
            }
            Expr::Column { schema, table, name } => self.column(schema.as_ref(), table.as_ref(), name)?,
            Expr::And(list) => typed(Bound::And(self.booleans(list, "AND")?), BOOL),
            Expr::Or(list) => typed(Bound::Or(self.booleans(list, "OR")?), BOOL),
            Expr::Not(e) => typed(Bound::Not(Box::new(self.boolean(e, "NOT")?)), BOOL),
            Expr::Neg(e, pos) if self.overloaded("-")? => at(self.operate(None, "-", vec![self.bind(e)?], *pos), *pos)?,
            Expr::Plus(e, pos) if self.overloaded("+")? => at(self.operate(None, "+", vec![self.bind(e)?], *pos), *pos)?,
            Expr::Operator { name, left, right, pos } => self.named_operator(name, left.as_deref(), right, *pos)?,
            Expr::Neg(e, pos) => {
                let (e, ty) = self.sign(e, "-", *pos)?;
                typed(Bound::Neg(ty, Box::new(e)), Ty::Is(ty))
            }
            Expr::Plus(e, pos) => {
                let (e, ty) = self.sign(e, "+", *pos)?;
                typed(e, Ty::Is(ty))
            }
            Expr::Binary { op, left, right, builtin, pos } => {
                let (l, r) = (self.bind(left)?, self.bind(right)?);
                match *builtin || !self.overloaded(op.symbol())? {
                    true => at(binary(*op, l, r), *pos)?,
                    false => at(self.operate(None, op.symbol(), vec![l, r], *pos), *pos)?,
                }
            }
            Expr::IsNull { expr, not } => match self.bind(expr)? {
                (e, Ty::Is(t), _) if matches!(t.storage_type(), DataType::Composite(_)) => {
                    typed(Bound::Record(Box::new(RecordOp::IsNull { expr: e, not: *not })), BOOL)
                }
                (e, ..) => typed(Bound::IsNull { expr: Box::new(e), not: *not }, BOOL),
            },
            Expr::IsBool { expr, value, not } => {
                let what = if *value { "IS TRUE" } else { "IS FALSE" };
                typed(Bound::IsBool { expr: Box::new(self.boolean(expr, what)?), value: *value, not: *not }, BOOL)
            }
            Expr::IsUnknown { expr, not } => {
                typed(Bound::IsNull { expr: Box::new(self.boolean(expr, "IS UNKNOWN")?), not: *not }, BOOL)
            }
            Expr::SetColumn { pos, .. } => return Err(sql_err_at("0A000", "a multiple-column assignment is not supported here", *pos)),
            Expr::Case { .. } | Expr::Window { .. } | Expr::Scalar(..) | Expr::Exists(_) | Expr::Quantified { .. } => self.bind_nested(e)?,
            Expr::Distinct { .. } | Expr::Like { .. } | Expr::SimilarTo { .. } | Expr::In { .. } | Expr::Between { .. } => self.bind_test(e)?,
            Expr::Collate { expr, collation, pos } => self.collate(expr, collation, *pos)?,
            Expr::Call { schema, name, args, star, distinct, variadic, agg, pos } => {
                at(self.call(schema.as_ref(), name, args, *star, *distinct, *variadic, agg.as_deref(), *pos), *pos)?
            }
            Expr::Cast { expr, to, pos } => at(self.cast(expr, to), *pos)?,
            Expr::Json(j) => self.bind_json(j)?,
        })
    }

    /// Warunki z kilkoma operandami. Osobno od [`Binder::bind`], bo ich zmienne powiększałyby ramkę stosu każdego poziomu.
    #[inline(never)]
    fn bind_test(&self, e: &Expr) -> Result<Typed> {
        Ok(match e {
            Expr::Distinct { left, right, not, pos } => {
                let (l, r) = at(self.comparable("=", self.bind(left)?, self.bind(right)?), *pos)?;
                let collation = at(l.2.combine(&r.2)?.resolve("IS DISTINCT FROM"), *pos)?;
                typed(Bound::Distinct { left: Box::new(l.0), right: Box::new(r.0), not: *not, collation }, BOOL)
            }
            Expr::Like { expr, pattern, escape, not, ci, pos } => {
                let (l, r) = (self.bind(expr)?, self.bind(pattern)?);
                let escape = escape.as_ref().map(|e| self.bind(e)).transpose()?;
                let sign = match (*not, *ci) {
                    (false, false) => "~~",
                    (true, false) => "!~~",
                    (false, true) => "~~*",
                    (true, true) => "!~~*",
                };
                at(self.only_standard(sign, &l, &r), *pos)?;
                at(bind_like(l, r, escape, *not, *ci), *pos)?
            }
            Expr::SimilarTo { expr, pattern, escape, not, pos } => {
                let (l, r) = (self.bind(expr)?, self.bind(pattern)?);
                let fold = folds_case(l.1, r.1);
                let text = |e: Typed| match e.1 {
                    Ty::Unknown => {
                        let c = coerce(e, DataType::Text)?;
                        Ok((c.0, c.2))
                    }
                    Ty::Is(t) if t.is_string() => Ok((e.0, e.2.into_text())),
                    _ => Err(no_operator("similar to", e.1, Ty::Is(DataType::Text)).or_at(*pos)),
                };
                let (lb, ld) = text(l)?;
                let (rb, rd) = text(r)?;
                let mut deriv = ld.combine(&rd)?;
                let mut args = vec![lb, rb];
                if let Some(esc) = escape {
                    let (eb, ed) = text(self.bind(esc)?)?;
                    deriv = deriv.combine(&ed)?;
                    args.push(eb);
                }
                let collation = at(deriv.resolve("regular expression"), *pos)?;
                if !collation.is_deterministic() {
                    return Err(sql_err_at("0A000", "nondeterministic collations are not supported for regular expressions", *pos));
                }
                let call = func::Call { f: func::Scalar::SimilarTo { neg: *not, ic: fold }, args, collation: Collation::default(), stable: false };
                typed(Bound::Call(Box::new(call)), BOOL)
            }
            Expr::In { expr, list, not, pos } => {
                let op = if *not { "<>" } else { "=" };
                let mut e = self.bind(expr)?;
                let mut deriv = e.2.clone();
                let mut items = Vec::with_capacity(list.len());
                for item in list {
                    let (l, r) = at(self.comparable(op, e, self.bind(item)?), *pos)?;
                    deriv = at(deriv.combine(&l.2)?.combine(&r.2), *pos)?;
                    e = l;
                    items.push(r.0);
                }
                let collation = at(deriv.resolve("IN"), *pos)?;
                typed(Bound::In(Box::new(InExpr { expr: e.0, list: items, not: *not, collation })), BOOL)
            }
            Expr::Between { expr, low, high, not, symmetric, pos } => {
                let (e, low) = at(self.comparable(">=", self.bind(expr)?, self.bind(low)?), *pos)?;
                let (e, high) = at(self.comparable("<=", e, self.bind(high)?), *pos)?;
                let collation = at(e.2.combine(&low.2)?.combine(&high.2)?.resolve("BETWEEN"), *pos)?;
                typed(Bound::Between(Box::new(BetweenExpr { expr: e.0, low: low.0, high: high.0, not: *not, symmetric: *symmetric, collation })), BOOL)
            }
            _ => unreachable!("called only for conditions"),
        })
    }

    /// `wyrażenie COLLATE nazwa`.
    #[inline(never)]
    fn collate(&self, expr: &Expr, collation: &ObjectName, pos: usize) -> Result<Typed> {
        let (b, ty, own) = self.bind(expr)?;
        let (b, t) = match ty {
            Ty::Unknown => (coerce(typed(b, ty), DataType::Text)?.0, DataType::Text),
            Ty::Is(t) => (b, t),
        };
        let named = self.collation(collation)?;
        if let Some(r) = self.session.and_then(|s| s.recorder()) {
            r.collation(&named, collation);
        }
        if !t.is_collatable() {
            super::collation::without_collation(t, &named.collation, pos)?;
            return Ok((b, ty, own));
        }
        Ok((b, Ty::Is(t), Derivation::Explicit(Arc::new(named))))
    }

    /// Rozwiązuje [`TypeName`] z AST na [`DataType`] (rejestruje zależność typu w [`Recorder`] widoku).
    pub(super) fn resolve_type_name(&self, ty: &TypeName) -> Result<DataType> {
        match ty {
            TypeName::Builtin(d) => Ok(*d),
            TypeName::Custom { name, array } => {
                let Some(session) = self.session else {
                    let unknown = || sql_err_at("42704", format!("type \"{}\" does not exist", name.name.text), name.pos());
                    return TypeName::geometric(name, *array).ok_or_else(unknown);
                };
                let Some(ut) = session.resolve_type(name)? else {
                    return TypeName::geometric(name, *array).ok_or_else(|| unknown_type(name));
                };
                if let Some(r) = session.recorder() {
                    r.user_type(ut.schema(), ut.name(), name);
                }
                if *array && let super::catalog::UserType::Domain(d) = &ut && d.root_type.is_array() {
                    return Err(sql_err_at("0A000", "arrays of domains over array types are not supported", name.pos()));
                }
                let d = ut.data_type();
                Ok(if *array { d.array_of() } else { d })
            }
        }
    }

    /// Opakowuje wyrażenie w sprawdzenie ograniczeń domeny (gdy `to.has_domain()`).
    pub(super) fn wrap_domain(&self, e: Bound, to: DataType, explicit: bool) -> Result<Bound> {
        if !to.has_domain() {
            return Ok(e);
        }
        let map = match self.session {
            Some(s) => s.domain_map()?,
            None => domain::current(),
        };
        let Some(map) = map else {
            return Ok(Bound::Cast { expr: Box::new(e), to: to.storage_type(), explicit });
        };
        let storage_type = domain::storage_type_in(Some(&map), to);
        let (checks, calls) = operator::untraced(|| domain::bind_target(self.session, &map, to))?;
        if checks.is_empty() {
            return Ok(Bound::Cast { expr: Box::new(e), to: storage_type, explicit });
        }
        Ok(Bound::DomainCheck(Box::new(DomainCheckExpr {
            expr: e,
            to,
            explicit,
            storage_type,
            checks,
            calls,
        })))
    }

    /// `x::typ`, `CAST(x AS typ)`. `ARRAY[...]::typ[]` przekazuje typ elementów do literałów w środku (jak w PostgreSQL).
    #[inline(never)]
    fn cast(&self, expr: &Expr, to: &TypeName) -> Result<Typed> {
        let to = match (self.resolve_type_name(to), to) {
            (Err(e), TypeName::Custom { name, array: false }) if e.sqlstate() == "42704" => match self.row_type(name)? {
                Some(row) => return self.cast_row(expr, row, name),
                None => return Err(e),
            },
            (to, _) => to?,
        };
        let e = match expr {
            Expr::Array(list, pos) if to.element().is_some() => at(self.array(list, to.element().map(|e| e.storage_type().general())), *pos)?,
            e => self.bind(e)?,
        };
        self.explicit_cast(e, to)
    }

    pub(super) fn explicit_cast(&self, e: Typed, to: DataType) -> Result<Typed> {
        let text_object = |t: DataType| matches!(t.element().unwrap_or(t), DataType::Reg(k) if k.is_storable());
        if text_object(to) && matches!(e.1, Ty::Is(t) if t.element().unwrap_or(t).is_string()) {
            return super::tsfn::to_reg(e, to);
        }
        if matches!(e.1, Ty::Is(t) if text_object(t)) {
            zone::depends(zone::Dependence::Session); // nazwa ze schematem albo bez, zależnie od ścieżki
        }
        if let DataType::Reg(k) = to.element().unwrap_or(to)
            && !k.is_storable()
        {
            let session = self.session.ok_or_else(|| sql_err("0A000", format!("cannot cast to {} here", to.shown())))?;
            return pg::bind_reg(session, e, to);
        }
        let storage_to = to.storage_type();
        let string = |t: DataType| t.is_string() || t.is_bits();
        let (e, ty, d) = match e.1 {
            // VARCHAR(n) i BIT(n) w jawnym rzutowaniu obcinają (bit także dopełnia), więc literał musi przejść przez `cast`
            Ty::Unknown if storage_to.is_string() => coerce(e, DataType::Text)?,
            Ty::Unknown if storage_to.is_bits() || storage_to.element().is_some_and(string) => coerce(e, storage_to.general())?,
            _ => coerce(e, storage_to)?,
        };
        match ty {
            Ty::Is(from) if can_cast(from, to, true) => {
                let (e, d) = match storage_to {
                    DataType::Composite(id) => {
                        let (e, _, d) = composite::bind_cast((e, ty, d), id, true)?;
                        (e, d)
                    }
                    _ => (e, d),
                };
                zone::depends_on_types(from, to);
                let d = if to.is_collatable() {
                    if let DataType::Domain(id) = to
                        && !matches!(d, Derivation::Explicit(_))
                        && let Some(map) = domain::current()
                    {
                        let (cs, cn, coll) = domain::effective_collation(&map, id);
                        if cn.is_some() {
                            Derivation::from_column(cs.as_deref(), cn.as_deref(), &coll)
                        } else if d == Derivation::None {
                            Derivation::Default
                        } else {
                            d
                        }
                    } else if d == Derivation::None {
                        Derivation::Default
                    } else {
                        d
                    }
                } else {
                    d.fit(to)
                };
                let b = if to.has_domain() {
                    self.wrap_domain(e, to, true)?
                } else {
                    Bound::Cast { expr: Box::new(e), to, explicit: true }
                };
                Ok((b, Ty::Is(to), d))
            }
            Ty::Is(from) => {
                let (fn_, tn) = (enum_type::display_type_name(from), enum_type::display_type_name(to));
                Err(sql_err("42846", format!("cannot cast type {fn_} to {tn}")))
            }
            Ty::Unknown => unreachable!("coerce gives every literal a type"),
        }
    }

    /// `ARRAY[...]`; `hint` = typ elementów z rzutowania wokół (`ARRAY[]::int[]`, `ARRAY['1']::int[]`).
    fn array(&self, list: &[Expr], hint: Option<DataType>) -> Result<Typed> {
        if list.is_empty() {
            return match hint {
                Some(t) => Ok(arrayfn::build(Vec::new(), t, false)),
                None => Err(sql_err("42P18", "cannot determine type of empty array")
                    .with_hint("Explicitly cast to the desired type, for example ARRAY[]::integer[].")),
            };
        }
        let inner = list.iter().any(|e| matches!(e, Expr::Array(..)));
        let mut items = Vec::with_capacity(list.len());
        for e in list {
            let b = match e {
                Expr::Array(l, pos) => at(self.array(l, hint), *pos)?,
                e => self.bind(e)?,
            };
            items.push(b);
        }
        let nested = inner || items.iter().any(|(_, t, _)| matches!(t, Ty::Is(t) if t.element().is_some()));
        if let Some(t) = hint {
            let target = if nested { t.array_of() } else { t };
            for item in &mut items {
                if matches!(item.1, Ty::Unknown) {
                    let prev = std::mem::replace(item, typed(Bound::Const(Value::Null), Ty::Unknown));
                    *item = coerce(prev, target)?;
                }
            }
        }
        let (items, t, deriv) = common_type(items, "ARRAY")?;
        if nested && t.element().is_none() {
            return Err(sql_err("42804", format!("ARRAY types {} and {} cannot be matched", t.shown(), t.array_of().shown())));
        }
        let (b, ty, _) = arrayfn::build(items, t, nested);
        Ok((b, ty, deriv))
    }

    /// Indeksy, wycinki, `ANY`/`ALL` z tablicą i `ARRAY(SELECT ...)`.
    #[inline(never)]
    fn bind_array(&self, e: &Expr) -> Result<Typed> {
        Ok(match e {
            Expr::Subscript { expr, subs, pos } => {
                let array = self.bind(expr)?;
                if matches!(array.1, Ty::Is(t) if t.storage_type() == DataType::Base(super::base_type::BaseKind::Hstore)) {
                    if subs.len() != 1 {
                        return Err(sql_err_at("0A000", "hstore subscript must have only one key", *pos));
                    }
                    let Subscript::Index(key) = &subs[0] else {
                        return Err(sql_err_at("0A000", "hstore subscript does not support slices", *pos));
                    };
                    let (key, _, _) = coerce(self.bind(key)?, DataType::Text)?;
                    return Ok(arrayfn::hstore_get(array.0, key));
                }
                let (parts, bounds) = at(self.subscripts(subs, false), *pos)?;
                at(arrayfn::subscript(array, parts, bounds), *pos)?
            }
            Expr::QuantifiedArray { expr, op, named, all, array, pos } => {
                let (left, right) = (self.bind(expr)?, self.bind(array)?);
                at(self.quantified_array((*op, named.as_deref()), *all, left, right, *pos), *pos)?
            }
            Expr::ArraySelect(s, pos) => {
                let (plan, ty, deriv) = at(self.subquery(s, true), *pos)?;
                let elem = ty.element().unwrap_or(ty).general();
                let d = deriv.fit(elem.array_of());
                (Bound::Subquery(Box::new(Subquery::new(SubqueryKind::Array(ty.general()), plan))), Ty::Is(elem.array_of()), d)
            }
            _ => unreachable!("called only for array expressions"),
        })
    }

    /// Indeksy tablicy: rodzaje części i podane granice (liczby całkowite).
    pub fn subscripts(&self, subs: &[Subscript], assignment: bool) -> Result<(Vec<Part>, Vec<Bound>)> {
        let mut parts = Vec::with_capacity(subs.len());
        let mut bounds = Vec::new();
        for s in subs {
            match s {
                Subscript::Index(e) => {
                    parts.push(Part::Index);
                    bounds.push(arrayfn::subscript_index(self.bind(e)?, assignment)?);
                }
                Subscript::Field(_) => return Err(sql_err("XX000", "field path inside an array subscript")),
                Subscript::Slice(l, u) => {
                    parts.push(Part::Slice { lower: l.is_some(), upper: u.is_some() });
                    for e in l.iter().chain(u) {
                        bounds.push(arrayfn::subscript_index(self.bind(e)?, assignment)?);
                    }
                }
            }
        }
        Ok((parts, bounds))
    }

    /// Argument jednoargumentowego `+` lub `-`.
    fn sign(&self, e: &Expr, op: &str, pos: usize) -> Result<(Bound, DataType)> {
        sign_of(self.bind(e)?, op, pos)
    }

    fn booleans(&self, list: &[Expr], what: &str) -> Result<Vec<Bound>> {
        list.iter().map(|e| self.boolean(e, what)).collect()
    }

    /// Wyrażenie, które musi być logiczne (WHERE, AND, NOT...).
    pub fn boolean(&self, e: &Expr, what: &str) -> Result<Bound> {
        match coerce(self.bind(e)?, DataType::Boolean)? {
            (e, Ty::Is(t), _) if t.storage_type() == DataType::Boolean => Ok(e),
            (_, t, _) => Err(sql_err("42804", format!("argument of {what} must be type boolean, not type {}", t.name()))),
        }
    }

    /// Wyrażenie wyniku: literał bez kontekstu jest tekstem.
    pub fn output(&self, e: &Expr) -> Result<(Bound, DataType)> {
        output(self.bind(e)?)
    }

    pub fn output_with_derivation(&self, e: &Expr) -> Result<(Bound, DataType, Derivation)> {
        output_with_derivation(self.bind(e)?)
    }

    /// Wyrażenie przypisywane do kolumny (INSERT, UPDATE, DEFAULT).
    pub fn assign(&self, e: &Expr, column: &str, ty: DataType) -> Result<Bound> {
        self.assign_bound(self.bind(e)?, column, ty)
    }

    pub fn assign_bound(&self, bound: Typed, column: &str, ty: DataType) -> Result<Bound> {
        if ty.has_domain() {
            let b = assign(bound, column, ty)?;
            return match b {
                // tylko rzutowanie dodane przez `assign`; zapisane przez użytkownika (`x::domena` bez warunków) ma typ bazowy i zostaje
                Bound::Cast { expr, to, explicit } if to == ty => self.wrap_domain(*expr, to, explicit),
                other => self.wrap_domain(other, ty, false),
            };
        }
        assign(bound, column, ty)
    }
}

/// Dopasowuje wyrażenie do typu kolumny, do której trafi.
pub fn assign(e: Typed, column: &str, ty: DataType) -> Result<Bound> {
    let storage = ty.storage_type();
    match coerce(e, storage)? {
        (e, Ty::Is(from), d) if can_cast(from, ty, false) => {
            let (e, from) = match (storage, from.storage_type()) {
                (DataType::Composite(id), DataType::Record) => match composite::bind_cast((e, Ty::Is(from), d), id, false)? {
                    (e, Ty::Is(t), _) => (e, t),
                    (e, _, _) => (e, from),
                },
                _ => (e, from),
            };
            Ok(if from == ty { e } else { Bound::Cast { expr: Box::new(e), to: ty, explicit: false } })
        }
        (_, Ty::Is(from), _) => Err(sql_err(
            "42804",
            format!("column \"{column}\" is of type {} but expression is of type {}", enum_type::display_type_name(ty), enum_type::display_type_name(from)),
        )),
        (_, Ty::Unknown, _) => unreachable!("coerce gives every literal a type"),
    }
}

pub fn output_with_derivation(e: Typed) -> Result<(Bound, DataType, Derivation)> {
    match e.1 {
        Ty::Is(t) => Ok((e.0, t, e.2)),
        // opis parametrów: typ może jeszcze nadać UNION albo VALUES (`sets::retype`), więc tekstu nie zapisujemy
        Ty::Unknown if matches!(e.0, Bound::Param(_)) => Ok((e.0, DataType::Text, Derivation::Default)),
        Ty::Unknown => {
            let (b, _, d) = coerce(e, DataType::Text)?;
            Ok((b, DataType::Text, d))
        }
    }
}

pub fn output(e: Typed) -> Result<(Bound, DataType)> {
    let (b, ty, _) = output_with_derivation(e)?;
    Ok((b, ty))
}

/// `&`, `|`, `#`, `<<`, `>>` na liczbach całkowitych. Osobna funkcja, żeby nie powiększać `binary` (wiązane przy każdym INSERT/UPDATE).
#[inline(never)]
fn bitwise(op: BinOp, l: Typed, r: Typed) -> Result<Typed> {
    let types = (l.1, r.1);
    let missing = || no_operator(op.symbol(), types.0, types.1);
    // jak w PostgreSQL: typ szerszego argumentu, przy przesunięciu – typ lewego (prawy to int4)
    let shift = matches!(op, BinOp::ShiftLeft | BinOp::ShiftRight);
    let (l, r) = if shift { (coerce(l, DataType::Integer)?, coerce(r, DataType::Integer)?) } else { unify(l, r)? };
    let (Ty::Is(a), Ty::Is(b)) = (l.1, r.1) else { return Err(missing()) };
    if !a.is_int() || !b.is_int() || (shift && b == DataType::BigInt) {
        return Err(missing());
    }
    let t = match (a, b) {
        _ if shift => a,
        (DataType::BigInt, _) | (_, DataType::BigInt) => DataType::BigInt,
        (DataType::Integer, _) | (_, DataType::Integer) => DataType::Integer,
        _ => DataType::SmallInt,
    };
    Ok(typed(Bound::Math(op, t, Box::new(l.0), Box::new(r.0)), Ty::Is(t)))
}

/// Czy dopasowanie do wzorca idzie operatorem typu `citext`, czyli bez wielkości liter? Zwykły tekst po lewej wybiera operator tekstowy.
fn folds_case(l: Ty, r: Ty) -> bool {
    let citext = |t: Ty| matches!(t, Ty::Is(t) if !t.is_array() && t.folds_case());
    citext(l) || l == Ty::Unknown && citext(r)
}

/// `LIKE`, `ILIKE` i ich zaprzeczenia.
#[inline(never)]
fn bind_like(l: Typed, r: Typed, escape: Option<Typed>, not: bool, ci: bool) -> Result<Typed> {
    let op = match (ci, not) {
        (false, false) => BinOp::Like,
        (false, true) => BinOp::NotLike,
        (true, false) => BinOp::ILike,
        (true, true) => BinOp::NotILike,
    };
    let types = (l.1, r.1);
    let ci = ci || folds_case(l.1, r.1);
    let text = |e: Typed| match e.1 {
        Ty::Unknown => {
            let c = coerce(e, DataType::Text)?;
            Ok((c.0, c.2))
        }
        Ty::Is(t) if t.is_string() => Ok((e.0, e.2.into_text())),
        _ => Err(no_operator(op.symbol(), types.0, types.1)),
    };
    let (expr, ld) = text(l)?;
    let (pattern, rd) = text(r)?;
    let mut deriv = ld.combine(&rd)?;
    let escape = match escape {
        Some(e) => {
            let (e, ed) = text(e)?;
            deriv = deriv.combine(&ed)?;
            Some(e)
        }
        None => None,
    };
    let collation = deriv.resolve(if ci { "ILIKE" } else { "LIKE" })?;
    if ci && !collation.is_deterministic() {
        return Err(sql_err("0A000", "nondeterministic collations are not supported for ILIKE"));
    }
    Ok(typed(Bound::Like(Box::new(LikeExpr { expr, pattern, escape, not, ci, collation })), BOOL))
}

/// Argument jednoargumentowego `+` albo `-`.
pub fn sign_of(e: Typed, op: &str, pos: usize) -> Result<(Bound, DataType)> {
    match e {
        (e, Ty::Is(t), _) if t.is_number() || is_interval(t.storage_type()) => Ok((e, t.storage_type().general())),
        (_, Ty::Unknown, _) => Err(sql_err_at("42725", format!("operator is not unique: {op} unknown"), pos)),
        (_, t, _) => Err(no_match(format!("operator does not exist: {op} {}", t.name())).or_at(pos)),
    }
}

pub fn binary(op: BinOp, l: Typed, r: Typed) -> Result<Typed> {
    if matches!(op, BinOp::Like | BinOp::NotLike | BinOp::ILike | BinOp::NotILike) {
        return bind_like(l, r, None, matches!(op, BinOp::NotLike | BinOp::NotILike), matches!(op, BinOp::ILike | BinOp::NotILike));
    }
    let types = (l.1, r.1);
    let missing = || no_operator(op.symbol(), types.0, types.1);
    let decay = |t: Ty| match t {
        Ty::Is(d) if d.has_domain() => Ty::Is(d.storage_type()),
        t => t,
    };
    let l = (l.0, decay(l.1), l.2);
    let r = (r.0, decay(r.1), r.2);
    let jsonb = Ty::Is(DataType::Jsonb);
    if geofn::handles_op(op, l.1, r.1) {
        return geofn::bind(op.symbol(), vec![l, r]);
    }
    if rangefn::handles_op(op, l.1, r.1) {
        return rangefn::bind_op(op, l, r, types);
    }
    if net::handles_op(op, l.1, r.1) {
        return net::bind_op(op, l, r);
    }
    if mac::handles_op(op, l.1, r.1) {
        return mac::bind_op(op, l, r);
    }
    if money::handles_op(op, l.1, r.1) {
        return money::bind_op(op, l, r);
    }
    if vecfn::handles_op(op, l.1, r.1) {
        return vecfn::bind_op(op, l, r);
    }
    if arrayfn::handles_op(op, l.1, r.1) {
        return arrayfn::bind_op(op, l, r);
    }
    match op {
        BinOp::Get
        | BinOp::GetText
        | BinOp::Path
        | BinOp::PathText
        | BinOp::Contains
        | BinOp::ContainedBy
        | BinOp::Exists
        | BinOp::ExistsAny
        | BinOp::ExistsAll
        | BinOp::DeletePath => jsonfn::bind_op(op, l, r),
        BinOp::Concat if jsonfn::is_concat(l.1, r.1) => jsonfn::bind_op(op, l, r),
        BinOp::JsonpathExists | BinOp::Match if matches!((l.1, r.1), (Ty::Is(DataType::Jsonb) | Ty::Unknown, Ty::Is(DataType::Jsonpath) | Ty::Unknown)) && (op == BinOp::JsonpathExists || l.1 != Ty::Unknown || r.1 != Ty::Unknown) => {
            let (lj, _, _) = coerce(l, DataType::Jsonb)?;
            let (rj, _, _) = coerce(r, DataType::Jsonpath)?;
            super::jsonpath::watch_zone(&rj);
            let f = if op == BinOp::Match { func::Scalar::JsonpathMatchOp } else { func::Scalar::JsonpathExistsOp };
            let call = func::Call { f, args: vec![lj, rj], collation: Collation::default(), stable: false };
            Ok(typed(Bound::Call(Box::new(call)), Ty::Is(DataType::Boolean)))
        }
        BinOp::JsonpathExists => Err(missing()),
        BinOp::Match | BinOp::TsAnd | BinOp::Phrase => tsfn::bind_op(op, l, r),
        BinOp::Regex | BinOp::RegexIc | BinOp::NotRegex | BinOp::NotRegexIc => {
            let is_text = |t: Ty| t == Ty::Unknown || matches!(t, Ty::Is(t) if t.is_string());
            if !is_text(l.1) || !is_text(r.1) {
                return Err(missing());
            }
            let text = |e: Typed| match output_with_derivation(e)? {
                (e, t, d) if t.is_string() => Ok::<_, Error>((e, d.into_text())),
                (e, _, _) => Ok((Bound::Cast { expr: Box::new(e), to: DataType::Text, explicit: true }, Derivation::Default)),
            };
            let (lb, ld) = text(l)?;
            let (rb, rd) = text(r)?;
            let coll = ld.combine(&rd)?.resolve("regular expression")?;
            if !coll.is_deterministic() {
                return Err(sql_err("0A000", "nondeterministic collations are not supported for regular expressions"));
            }
            let call = func::Call {
                f: func::Scalar::Regex {
                    ic: matches!(op, BinOp::RegexIc | BinOp::NotRegexIc) || folds_case(types.0, types.1),
                    neg: matches!(op, BinOp::NotRegex | BinOp::NotRegexIc),
                },
                args: vec![lb, rb],
                collation: Collation::default(),
                stable: false,
            };
            Ok(typed(Bound::Call(Box::new(call)), Ty::Is(DataType::Boolean)))
        }
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::ShiftLeft | BinOp::ShiftRight => bitwise(op, l, r),
        BinOp::StartsWith => func::bind("starts_with", vec![l, r]).unwrap_or_else(|| Err(missing())),
        BinOp::Pow => func::bind("power", vec![l, r]).unwrap_or_else(|| Err(missing())),
        BinOp::Concat if tsfn::is_concat(l.1, r.1) => tsfn::bind_op(op, l, r),
        BinOp::Sub if l.1 == jsonb => jsonfn::bind_op(op, l, r),
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let (l, r) = comparable(op.symbol(), l, r)?;
            let coll = l.2.combine(&r.2)?.resolve(op.symbol())?;
            Ok(typed(Bound::Compare(op, coll, Box::new(l.0), Box::new(r.0)), Ty::Is(DataType::Boolean)))
        }
        BinOp::Concat => {
            let is_text = |t: Ty| t == Ty::Unknown || matches!(t, Ty::Is(t) if t.is_string());
            let bytes = Ty::Is(DataType::Bytea);
            if (l.1 == bytes && matches!(r.1, Ty::Unknown)) || (r.1 == bytes && l.1 == Ty::Unknown) || types == (bytes, bytes)
            {
                let (l, r) = unify(l, r)?;
                return Ok(typed(Bound::Concat(Box::new(l.0), Box::new(r.0)), bytes));
            }
            if !is_text(l.1) && !is_text(r.1) {
                return Err(missing());
            }
            let text = |e: Typed| match output_with_derivation(e)? {
                (e, t, d) if t.is_string() => Ok::<_, Error>((Box::new(e), d.into_text())),
                (e, t, _) => {
                    zone::depends_on_types(t, DataType::Text);
                    Ok((Box::new(Bound::Cast { expr: Box::new(e), to: DataType::Text, explicit: true }), Derivation::Default))
                }
            };
            let (lb, ld) = text(l)?;
            let (rb, rd) = text(r)?;
            let deriv = ld.combine(&rd)?;
            Ok((Bound::Concat(lb, rb), Ty::Is(DataType::Text), deriv))
        }
        // tylko działania na liczbach, datach i interwałach; każdy inny operator musi mieć gałąź wyżej, bo `int_math` wziąłby go za `%`
        _ => {
            if types == (Ty::Unknown, Ty::Unknown) {
                let msg = format!("operator is not unique: unknown {} unknown", op.symbol());
                return Err(sql_err("42725", msg));
            }
            let (l, r) = unify_interval(op, l, r)?;
            let (l, r) = unify(l, r)?;
            let (Ty::Is(a), Ty::Is(b)) = (l.1, r.1) else { return Err(missing()) };
            // `timestamptz ± interval` liczy dni i miesiące na zegarze sesji, a `timestamp - timestamptz` zamienia lewą stronę
            zone::depends_on_types(a, b);
            let t = match (a, b) {
                (DataType::Date, DataType::Date) if op == BinOp::Sub => DataType::Integer,
                (DataType::Date, DataType::Integer | DataType::SmallInt) if matches!(op, BinOp::Add | BinOp::Sub) => {
                    DataType::Date
                }
                (DataType::Integer | DataType::SmallInt, DataType::Date) if op == BinOp::Add => DataType::Date,
                (a, b) if is_interval(a) || is_interval(b) || a.is_clock() || b.is_clock() || (op == BinOp::Sub && a.is_moment()) => {
                    if op == BinOp::Add && is_time(a) && is_time(b) {
                        // time → interval pasuje z każdej strony, więc PostgreSQL nie wie, który operator wybrać
                        return Err(sql_err("42725", format!("operator is not unique: {} + {}", a.shown(), b.shown())));
                    }
                    interval_result(op, a, b).ok_or_else(missing)?
                }
                (a, b) if !a.is_number() || !b.is_number() => return Err(missing()),
                (a, b) if (a.is_float() || b.is_float()) && op == BinOp::Mod => return Err(missing()),
                // jak w PostgreSQL: real op real = real; real z każdą inną liczbą liczy się jako double
                (DataType::Real, DataType::Real) => DataType::Real,
                (a, b) if a.is_float() || b.is_float() => DataType::Double,
                (DataType::Numeric(_), _) | (_, DataType::Numeric(_)) => DataType::Numeric(None),
                (DataType::BigInt, _) | (_, DataType::BigInt) => DataType::BigInt,
                (DataType::Integer, _) | (_, DataType::Integer) => DataType::Integer,
                _ => DataType::SmallInt,
            };
            Ok(typed(Bound::Math(op, t, Box::new(l.0), Box::new(r.0)), Ty::Is(t)))
        }
    }
}

// ---------------------------------------------------------------- obliczanie

type Val<'a> = Cow<'a, Value>;

fn boolean<'a>(b: Option<bool>) -> Val<'a> {
    Cow::Owned(b.map_or(Value::Null, Value::Boolean))
}

/// Wartość logiczna; `None` = NULL („nie wiadomo”).
pub fn eval_bool(e: &Bound, row: &[Value], cx: Subqueries) -> Result<Option<bool>> {
    Ok(eval(e, row, cx)?.as_bool())
}

pub fn test(op: BinOp, o: Ordering) -> bool {
    match op {
        BinOp::Eq => o.is_eq(),
        BinOp::Ne => o.is_ne(),
        BinOp::Lt => o.is_lt(),
        BinOp::Le => o.is_le(),
        BinOp::Gt => o.is_gt(),
        _ => o.is_ge(),
    }
}

/// `None`, gdy któraś strona jest NULL.
pub fn cmp_with(coll: &Collation, a: &Value, b: &Value) -> Option<Ordering> {
    if a.is_null() || b.is_null() { None } else { Some(coll.compare_value(a, b)) }
}

/// AND trójwartościowy: fałsz wygrywa z NULL.
fn and(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

/// Dostęp do podzapytań i parametrów; `None` tam, gdzie ich nie ma.
pub type Subqueries<'c> = Option<&'c (dyn RunSubquery + 'c)>;

pub trait RunSubquery {
    /// Wartość podzapytania. `left` = lewa strona IN/ANY/ALL, `row` = wiersz zewnętrzny.
    fn run(&self, q: &Subquery, left: Option<&Value>, row: &[Value]) -> Result<Value>;
    /// To samo dla [`SubqueryKind::CompareRow`]: `left` = policzona krotka.
    fn run_row(&self, q: &Subquery, left: &[Value], row: &[Value]) -> Result<Value>;
    fn param(&self, i: usize) -> &Value;
    /// Wykonuje funkcję użytkownika.
    fn call(&self, f: &Function, args: Vec<Value>) -> Result<Value>;
    /// To samo dla funkcji, która zwraca wiersze.
    fn call_rows(&self, f: &Function, args: Vec<Value>) -> Result<Vec<Vec<Value>>>;
    /// Kolumny i wiersze zapytania podanego jako tekst; `run` = `false` daje same kolumny.
    fn query(&self, sql: &str, run: bool) -> Result<(super::plpgsql::Shape, Vec<Vec<Value>>)>;
    /// Liczba stron drzewa; 0 = całego pliku.
    fn pages(&self, root: u64) -> Result<u64>;
    /// To samo dla indeksu HNSW.
    fn graph_pages(&self, ix: &super::catalog::Index) -> Result<u64>;
    /// Początek transakcji, o ile jest już ustalony.
    fn clock(&self) -> Option<i64> {
        None
    }
    /// Numer trwającej transakcji piszącej.
    fn transaction_number(&self) -> Option<u64>;
}

/// Wynik porównania `left op ANY/ALL (values)` z logiką trójwartościową.
pub fn quantified_with<'v>(coll: &Collation, left: &Value, op: BinOp, all: bool, values: impl Iterator<Item = &'v Value>) -> Value {
    let mut result = Some(all);
    for v in values {
        match cmp_with(coll, left, v).map(|o| test(op, o)) {
            Some(r) if r != all => return Value::Boolean(!all),
            None => result = None,
            _ => {}
        }
    }
    result.map_or(Value::Null, Value::Boolean)
}

/// CASE i podzapytania – poza [`eval`] z tego samego powodu, co [`Binder::bind_nested`].
fn eval_nested<'a>(e: &'a Bound, row: &'a [Value], cx: Subqueries<'a>) -> Result<Val<'a>> {
    Ok(match e {
        Bound::Case(c) => {
            let Case { operand, whens, otherwise, collation } = &**c;
            let operand = operand.as_ref().map(|o| eval(o, row, cx)).transpose()?;
            for (when, then) in whens {
                let hit = match &operand {
                    Some(o) => cmp_with(collation, o, &*eval(when, row, cx)?) == Some(Ordering::Equal),
                    None => eval_bool(when, row, cx)? == Some(true),
                };
                if hit {
                    return eval(then, row, cx);
                }
            }
            eval(otherwise, row, cx)?
        }
        Bound::Subquery(q) => {
            let runner = cx.ok_or_else(|| sql_err("0A000", "cannot use subquery here"))?;
            if let SubqueryKind::CompareRow { exprs, .. } = &q.kind {
                let left = exprs.iter().map(|e| Ok(eval(e, row, cx)?.into_owned())).collect::<Result<Vec<_>>>()?;
                return Ok(Cow::Owned(runner.run_row(q, &left, row)?));
            }
            let left = match &q.kind {
                SubqueryKind::Compare { expr, .. } | SubqueryKind::Test { expr, .. } => Some(eval(expr, row, cx)?),
                _ => None,
            };
            Cow::Owned(runner.run(q, left.as_deref(), row)?)
        }
        _ => unreachable!("called only for CASE and subqueries"),
    })
}

/// Liczy wartość wyrażenia dla wiersza. Kolumny i stałe zwraca bez kopiowania.
pub fn eval<'a>(e: &'a Bound, row: &'a [Value], cx: Subqueries<'a>) -> Result<Val<'a>> {
    Ok(match e {
        Bound::Const(v) => Cow::Borrowed(v),
        Bound::Column(i) => Cow::Borrowed(&row[*i]),
        Bound::Param(i) => Cow::Borrowed(cx.map_or(&Value::Null, |c| c.param(*i))),
        Bound::And(list) => {
            let mut acc = Some(true);
            for e in list {
                acc = and(acc, eval_bool(e, row, cx)?);
                if acc == Some(false) {
                    break;
                }
            }
            boolean(acc)
        }
        Bound::Or(list) => {
            let mut acc = Some(false);
            for e in list {
                // a OR b = NOT (NOT a AND NOT b)
                acc = and(acc.map(|b| !b), eval_bool(e, row, cx)?.map(|b| !b)).map(|b| !b);
                if acc == Some(true) {
                    break;
                }
            }
            boolean(acc)
        }
        Bound::Not(e) => boolean(eval_bool(e, row, cx)?.map(|b| !b)),
        Bound::Compare(op, coll, l, r) => boolean(cmp_with(coll, &*eval(l, row, cx)?, &*eval(r, row, cx)?).map(|o| test(*op, o))),
        Bound::Distinct { left, right, not, collation } => {
            let (l, r) = (eval(left, row, cx)?, eval(right, row, cx)?);
            let same = cmp_with(collation, &l, &r).map_or(l.is_null() && r.is_null(), Ordering::is_eq);
            boolean(Some(same == *not))
        }
        Bound::IsNull { expr, not } => boolean(Some(match &*eval(expr, row, cx)? {
            Value::Record(r) => r.is_null_test(*not),
            v => v.is_null() != *not,
        })),
        Bound::IsBool { expr, value, not } => boolean(Some((eval_bool(expr, row, cx)? == Some(*value)) != *not)),
        Bound::In(i) => {
            let v = eval(&i.expr, row, cx)?;
            let mut found = Some(false);
            for item in &i.list {
                match cmp_with(&i.collation, &v, &*eval(item, row, cx)?) {
                    Some(Ordering::Equal) => {
                        found = Some(true);
                        break;
                    }
                    None => found = None,
                    _ => {}
                }
            }
            boolean(found.map(|f| f != i.not))
        }
        Bound::Between(b) => {
            let v = eval(&b.expr, row, cx)?;
            let low = cmp_with(&b.collation, &v, &*eval(&b.low, row, cx)?);
            let high = cmp_with(&b.collation, &v, &*eval(&b.high, row, cx)?);
            let mut hit = and(low.map(Ordering::is_ge), high.map(Ordering::is_le));
            if b.symmetric && hit != Some(true) {
                let swapped = and(high.map(Ordering::is_ge), low.map(Ordering::is_le));
                hit = if swapped == Some(true) { swapped } else { hit.and(swapped) };
            }
            boolean(hit.map(|hit| hit != b.not))
        }
        Bound::Like(l) => {
            let (s, p) = (eval(&l.expr, row, cx)?, eval(&l.pattern, row, cx)?);
            let esc = match &l.escape {
                None => Some(Cow::Owned(Value::Text("\\".into()))),
                Some(e) => Some(eval(e, row, cx)?).filter(|v| !v.is_null()),
            };
            let (Some(s), Some(p), Some(esc)) = (s.as_str(), p.as_str(), esc.as_ref().and_then(|e| e.as_str())) else {
                return Ok(boolean(None));
            };
            let mut chars = esc.chars();
            let c = chars.next();
            if chars.next().is_some() {
                return Err(sql_err("22019", "invalid escape string"));
            }
            let hit = if !l.collation.is_deterministic() {
                l.collation.like(s, p, c)?
            } else {
                like(s, p, c, l.ci)?
            };
            boolean(Some(hit != l.not))
        }
        Bound::Concat(l, r) => match (&*eval(l, row, cx)?, &*eval(r, row, cx)?) {
            (Value::Bytea(a), Value::Bytea(b)) => Cow::Owned(Value::Bytea([a.as_slice(), b].concat())),
            // char(n) traci spacje na końcu, jak przy rzutowaniu na text
            (a, b) => Cow::Owned(match (a.as_str(), b.as_str()) {
                (Some(a), Some(b)) => Value::Text([a, b].concat()),
                _ => Value::Null,
            }),
        },
        Bound::Cast { expr, to, explicit } => {
            let v = eval(expr, row, cx)?.into_owned();
            let clocked = matches!(v, Value::Text(_)) && (to.is_moment() || to.is_clock());
            Cow::Owned(if clocked { text_to_moment(v, *to, *explicit, cx)? } else { cast(v, *to, *explicit)? })
        }
        Bound::Neg(t, e) => {
            let v = eval(e, row, cx)?;
            Cow::Owned(match (&*v, v.as_i64()) {
                (Value::Double(d), _) => Value::Double(-d),
                (Value::Real(r), _) => Value::Real(-r),
                (Value::Numeric(n), _) => Value::Numeric(n.clone().neg()),
                (Value::Interval(i), _) => Value::Interval(i.neg()?),
                (_, Some(n)) => int_value(n.checked_neg().ok_or_else(|| out_of_range(*t))?, *t)?,
                _ => Value::Null,
            })
        }
        Bound::Math(op, t, l, r) => {
            let (l, r) = (eval(l, row, cx)?, eval(r, row, cx)?);
            if l.is_null() || r.is_null() {
                return Ok(Cow::Owned(Value::Null));
            }
            Cow::Owned(match (l.as_i64(), r.as_i64()) {
                (Some(a), Some(b)) if t.is_int() => int_math(*op, *t, a, b)?,
                _ if *t == DataType::Double => {
                    Value::Double(float_math(*op, l.as_f64().unwrap_or(f64::NAN), r.as_f64().unwrap_or(f64::NAN))?)
                }
                // real op real: wynik dokładnie jak działanie na f32 (f64 ma dość bitów, by zaokrąglić raz)
                _ if *t == DataType::Real => {
                    let d = float_math(*op, l.as_f64().unwrap_or(f64::NAN), r.as_f64().unwrap_or(f64::NAN))?;
                    real(d, || float_overflow(d))?
                }
                _ => exact_math(*op, *t, &l, &r)?,
            })
        }
        e => eval_rare(e, row, cx)?,
    })
}

/// Rzadsze wyrażenia. Osobno, żeby nie powiększać ramki stosu rekurencyjnego `eval`.
#[inline(never)]
fn eval_rare<'a>(e: &'a Bound, row: &'a [Value], cx: Subqueries<'a>) -> Result<Val<'a>> {
    Ok(match e {
        Bound::Coalesce(list) => {
            for e in list {
                let v = eval(e, row, cx)?;
                if !v.is_null() {
                    return Ok(v);
                }
            }
            Cow::Owned(Value::Null)
        }
        Bound::NullIf(l, r, coll) => {
            let l = eval(l, row, cx)?;
            if cmp_with(coll, &l, &*eval(r, row, cx)?) == Some(Ordering::Equal) { Cow::Owned(Value::Null) } else { l }
        }
        Bound::Func(f, e, arg) => {
            let arg = arg.as_ref().map(|a| eval(a, row, cx)).transpose()?;
            Cow::Owned(func(*f, &*eval(e, row, cx)?, arg.as_deref())?)
        }
        Bound::Agg(_) | Bound::Window(_) | Bound::Srf(_) => unreachable!("aggregates are replaced before evaluation"),
        Bound::NextVal(s) => Cow::Owned(Value::BigInt(seqmem::next(&s.0)?)),
        Bound::SetVal(s, e, called) => Cow::Owned(match eval(e, row, cx)?.as_i64() {
            Some(n) => Value::BigInt(seqmem::set(&s.0, n, *called)?),
            None => Value::Null,
        }),
        Bound::CurrVal(s) => Cow::Owned(Value::BigInt(seqmem::current(s.as_ref().map(|s| &*s.0))?)),
        Bound::Case(_) | Bound::Subquery(_) => return eval_nested(e, row, cx),
        Bound::Outer(..) => unreachable!("outer columns are replaced before evaluation"),
        Bound::RandomUuid(by_time) => Cow::Owned(Value::Uuid(if *by_time { uuid_by_time()? } else { random_uuid()? })),
        Bound::RestorePoint(r) => Cow::Owned(restore_point(r, row, cx)?),
        Bound::Advisory(c) => Cow::Owned(c.run(row, cx)?),
        Bound::Role(c) => Cow::Owned(c.run(row, cx)?),
        Bound::Pg(c) => Cow::Owned(c.run(row, cx)?),
        Bound::Json(c) => Cow::Owned(jsonfn::eval_json(c, row, cx)?),
        Bound::Call(c) => Cow::Owned(func::eval_call(c, row, cx)?),
        Bound::Ts(c) => Cow::Owned(tsfn::eval_ts(c, row, cx)?),
        Bound::Vec(c) => Cow::Owned(vecfn::eval_vec(c, row, cx)?),
        Bound::Array(c) => Cow::Owned(arrayfn::eval_array(c, row, cx)?),
        Bound::User(c) => Cow::Owned(routine::eval_call(c, row, cx)?),
        Bound::Record(r) => Cow::Owned(eval_record(r, row, cx)?),
        Bound::SqlJson(c) => Cow::Owned(sqljson::eval_sqljson(c, row, cx)?),
        Bound::DomainCheck(d) => {
            let v = cast(eval(&d.expr, row, cx)?.into_owned(), d.storage_type, d.explicit)?;
            d.checks.check(&v, cx)?;
            Cow::Owned(v)
        }
        _ => unreachable!("handled in eval"),
    })
}

#[inline(never)]
fn restore_point<'a>(r: &'a RestorePoint, row: &'a [Value], cx: Subqueries<'a>) -> Result<Value> {
    let name = match &*eval(&r.name, row, cx)? {
        Value::Null => return Ok(Value::Null), // funkcja STRICT
        v => v.as_str().unwrap_or_default().to_string(),
    };
    // jak w PostgreSQL: nazwa mieści się w MAXFNAMELEN (64 bajty z końcowym zerem)
    if name.len() >= 64 {
        return Err(sql_err("22023", "value too long for restore point (maximum 63 characters)"));
    }
    r.sink.lock().unwrap_or_else(|e| e.into_inner()).push(name);
    Ok(Value::Text(r.position.clone()))
}

/// Losowy UUID w wersji 4.
pub fn random_uuid() -> Result<[u8; 16]> {
    let mut u = [0; 16];
    getrandom::fill(&mut u).map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
    u[6] = u[6] & 0x0F | 0x40;
    u[8] = u[8] & 0x3F | 0x80;
    Ok(u)
}

/// UUID w wersji 7, bity jak w PostgreSQL: milisekundy od 1970, ich ułamek w 12 bitach, reszta losowa. Kolejne w tym samym wątku
/// zawsze rosną, więc wiersze trafiają na koniec klucza głównego.
fn uuid_by_time() -> Result<[u8; 16]> {
    /// Najmniejsza różnica widoczna w 12 bitach ułamka milisekundy.
    const STEP: i64 = 1_000_000 / 4096 + 1;
    thread_local!(static LAST: Cell<i64> = const { Cell::new(0) });
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64);
    let ns = LAST.with(|last| {
        last.set(now.max(last.get() + STEP));
        last.get()
    });
    let mut u = random_uuid()?;
    u[..6].copy_from_slice(&(ns / 1_000_000).to_be_bytes()[2..]);
    let part = ((ns % 1_000_000) * 4096 / 1_000_000) as u16;
    u[6..8].copy_from_slice(&(0x7000 | part).to_be_bytes());
    Ok(u)
}

fn func(f: Func, v: &Value, arg: Option<&Value>) -> Result<Value> {
    Ok(match (f, v) {
        (_, Value::Null) => Value::Null,
        // char(n) jak text: bez spacji na końcu (length('ab'::char(5)) = 2)
        (Func::Lower, v) if v.as_str().is_some() => Value::Text(v.as_str().unwrap_or_default().chars().map(lower).collect()),
        (Func::Upper, v) if v.as_str().is_some() => {
            Value::Text(v.as_str().unwrap_or_default().chars().map(|c| single(c, c.to_uppercase())).collect())
        }
        (Func::Length, v) if v.as_str().is_some() => Value::Integer(v.as_str().unwrap_or_default().chars().count() as i32),
        (Func::Abs, Value::Double(d)) => Value::Double(d.abs()),
        (Func::Abs, Value::Real(r)) => Value::Real(r.abs()),
        (Func::Abs, Value::Numeric(n)) => Value::Numeric(n.clone().abs()),
        (Func::Abs, v) => {
            let t = v.data_type().unwrap_or(DataType::BigInt);
            int_value(v.as_i64().unwrap_or_default().checked_abs().ok_or_else(|| out_of_range(t))?, t)?
        }
        (Func::Round, Value::Double(d)) => Value::Double(d.round_ties_even()),
        (Func::Round, Value::Numeric(n)) if n.is_special() => match arg {
            Some(Value::Null) => Value::Null,
            _ => Value::Numeric(n.clone()),
        },
        (Func::Round, Value::Numeric(n)) => match arg.map(|a| a.as_i64()) {
            Some(None) => Value::Null,
            None => Value::Numeric(n.round(0)?),
            Some(Some(d)) if d >= 0 => Value::Numeric(n.round(d.min(1000) as usize)?),
            // round(1234, -2) = 1200
            Some(Some(d)) => {
                if d < -131_000 {
                    return Ok(Value::Numeric(Numeric::default())); // więcej cyfr niż mieści NUMERIC
                }
                let unit: Numeric = format!("1e{}", -d).parse()?;
                let rest = n.rem(&unit).unwrap_or_else(|| Ok(Numeric::default()))?;
                let down = n.sub(&rest)?;
                let half_up = rest.clone().abs().mul(&2i64.into())? >= unit;
                Value::Numeric(match (half_up, n.is_negative()) {
                    (false, _) => down,
                    (true, false) => down.add(&unit)?,
                    (true, true) => down.sub(&unit)?,
                }.round(0)?)
            }
        },
        _ => Value::Null,
    })
}

/// Zamiana wielkości liter znak po znaku (jak `C.UTF-8`): `ß` zostaje, nie staje się `SS`.
fn single(c: char, mut mapped: impl Iterator<Item = char>) -> char {
    match (mapped.next(), mapped.next()) {
        (Some(m), None) => m,
        _ => c,
    }
}

fn lower(c: char) -> char {
    single(c, c.to_lowercase())
}

/// Działania na datach i NUMERIC.
#[inline(never)]
pub(crate) fn exact_math(op: BinOp, t: DataType, l: &Value, r: &Value) -> Result<Value> {
    if is_interval(t) || matches!(l, Value::Interval(_)) || matches!(r, Value::Interval(_)) {
        return interval_math(op, t, l, r);
    }
    if let (Value::Date(a), Value::Date(b)) = (l, r) {
        if !datetime::is_finite_date(*a) || !datetime::is_finite_date(*b) {
            return Err(sql_err("22008", "cannot subtract infinite dates"));
        }
        return Ok(Value::Integer(a - b));
    }
    match (l, r) {
        (Value::Date(d), Value::TimeTz(_)) | (Value::TimeTz(_), Value::Date(d)) if !datetime::is_finite_date(*d) => {
            return Ok(Value::Timestamptz(datetime::midnight(*d)));
        }
        (Value::Date(d), Value::TimeTz(t)) | (Value::TimeTz(t), Value::Date(d)) => {
            return Ok(Value::Timestamptz(datetime::check_timestamp(i64::from(*d) * DAY + t.utc())?));
        }
        (Value::Date(_) | Value::Timestamp(_) | Value::Timestamptz(_) | Value::TimeTz(_), Value::Time(us)) => {
            return interval_math(op, t, l, &Value::Interval(Interval::new(0, 0, *us)));
        }
        (Value::Time(us), Value::Date(_) | Value::Timestamp(_) | Value::Timestamptz(_) | Value::TimeTz(_)) => {
            return interval_math(op, t, &Value::Interval(Interval::new(0, 0, *us)), r);
        }
        _ => {}
    }
    if let (Value::Date(d), n) | (n, Value::Date(d)) = (l, r) {
        if !datetime::is_finite_date(*d) {
            return Ok(Value::Date(*d));
        }
        let n = n.as_i64().unwrap_or_default();
        let days = i64::from(*d) + if op == BinOp::Sub { -n } else { n };
        return Ok(Value::Date(datetime::check_date(days)?));
    }
    let (a, b) = (l.as_numeric().unwrap_or_default(), r.as_numeric().unwrap_or_default());
    let zero = || sql_err("22012", "division by zero");
    Ok(Value::Numeric(match op {
        BinOp::Add => a.add(&b)?,
        BinOp::Sub => a.sub(&b)?,
        BinOp::Mul => a.mul(&b)?,
        BinOp::Div => a.div(&b).ok_or_else(zero)??,
        _ => a.rem(&b).ok_or_else(zero)??,
    }))
}

/// Działania z interwałem (typy sprawdził `interval_result`).
fn interval_math(op: BinOp, t: DataType, l: &Value, r: &Value) -> Result<Value> {
    let moment = |us: i64| match t {
        DataType::Timestamptz(_) => Value::Timestamptz(us),
        _ => Value::Timestamp(us),
    };
    Ok(match (l, r) {
        (Value::Interval(a), Value::Interval(b)) if op == BinOp::Add => Value::Interval(a.add(b)?),
        (Value::Interval(a), Value::Interval(b)) => Value::Interval(a.sub(b)?),
        (Value::Time(t), Value::Interval(i)) | (Value::Interval(i), Value::Time(t)) => {
            let i = if op == BinOp::Sub { i.neg()? } else { *i };
            Value::Time(interval::add_to_time(*t, &i, op == BinOp::Sub)?)
        }
        (Value::TimeTz(t), Value::Interval(i)) | (Value::Interval(i), Value::TimeTz(t)) => {
            let i = if op == BinOp::Sub { i.neg()? } else { *i };
            Value::TimeTz(datetime::TimeTz { time: interval::add_to_time(t.time, &i, op == BinOp::Sub)?, ..*t })
        }
        (Value::Time(a), Value::Time(b)) => Value::Interval(Interval::new(0, 0, a - b)),
        (Value::Interval(i), n) | (n, Value::Interval(i)) if op == BinOp::Mul => {
            Value::Interval(i.mul(n.as_f64().unwrap_or(f64::NAN))?)
        }
        (Value::Interval(i), n) if op == BinOp::Div => Value::Interval(i.div(n.as_f64().unwrap_or(f64::NAN))?),
        (m, Value::Interval(i)) | (Value::Interval(i), m) => {
            let i = if op == BinOp::Sub { i.neg()? } else { *i };
            let us = m.as_moment().unwrap_or_default();
            moment(match zone::session().filter(|_| matches!(t, DataType::Timestamptz(_))) {
                Some(z) => interval::add_in_zone(us, &i, &z)?,
                None => interval::add_to_timestamp(us, &i)?,
            })
        }
        (a, b) => {
            let (a, b) = zone::aligned(a, b);
            Value::Interval(interval::between(a, b)?)
        }
    })
}

fn int_math(op: BinOp, t: DataType, a: i64, b: i64) -> Result<Value> {
    if b == 0 && matches!(op, BinOp::Div | BinOp::Mod) {
        return Err(sql_err("22012", "division by zero"));
    }
    // przesunięcie w szerokości typu, z ilością branej modulo liczba bitów (jak `<<` w C na x86)
    let shift = |left: bool| -> i64 {
        let n = b as u32;
        match t {
            DataType::SmallInt if left => i64::from((a as i16).wrapping_shl(n)),
            DataType::SmallInt => i64::from((a as i16).wrapping_shr(n)),
            DataType::Integer if left => i64::from((a as i32).wrapping_shl(n)),
            DataType::Integer => i64::from((a as i32).wrapping_shr(n)),
            _ if left => a.wrapping_shl(n),
            _ => a.wrapping_shr(n),
        }
    };
    let r = match op {
        BinOp::Add => a.checked_add(b),
        BinOp::Sub => a.checked_sub(b),
        BinOp::Mul => a.checked_mul(b),
        BinOp::Div => a.checked_div(b),
        BinOp::BitAnd => Some(a & b),
        BinOp::BitOr => Some(a | b),
        BinOp::BitXor => Some(a ^ b),
        BinOp::ShiftLeft => Some(shift(true)),
        BinOp::ShiftRight => Some(shift(false)),
        _ => Some(a.wrapping_rem(b)), // MIN % -1 = 0
    };
    int_value(r.ok_or_else(|| out_of_range(t))?, t)
}

fn float_math(op: BinOp, a: f64, b: f64) -> Result<f64> {
    if op == BinOp::Div && b == 0.0 && !a.is_nan() {
        return Err(sql_err("22012", "division by zero"));
    }
    let r = match op {
        BinOp::Add => a + b,
        BinOp::Sub => a - b,
        BinOp::Mul => a * b,
        _ => a / b,
    };
    if r.is_infinite() && a.is_finite() && b.is_finite() {
        return Err(sql_err("22003", "value out of range: overflow"));
    }
    let product = op == BinOp::Mul && b != 0.0;
    let quotient = op == BinOp::Div && b.is_finite();
    if r == 0.0 && a != 0.0 && (product || quotient) {
        return Err(sql_err("22003", "value out of range: underflow"));
    }
    Ok(r)
}

/// Dopasowanie LIKE: `%` = dowolny ciąg, `_` = jeden znak. Zapamiętuje ostatni `%`
/// i w razie niepowodzenia próbuje od niego dalej – bez rekurencji.
fn like(s: &str, pattern: &str, escape: Option<char>, ci: bool) -> Result<bool> {
    enum P {
        Any,
        One,
        Char(char),
        /// Znak ucieczki na końcu wzorca: błąd dopiero wtedy, gdy dopasowanie do niego dojdzie i zostanie jeszcze tekst (jak w PostgreSQL).
        Broken,
    }
    let fold = |c: char| if ci { lower(c) } else { c };
    let mut pat = Vec::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        pat.push(if Some(c) == escape {
            chars.next().map_or(P::Broken, |next| P::Char(fold(next)))
        } else {
            match c {
                '%' => P::Any,
                '_' => P::One,
                c => P::Char(fold(c)),
            }
        });
    }
    let mut rest = s.chars();
    let mut p = 0;
    let mut retry: Option<(usize, std::str::Chars)> = None;
    loop {
        if let Some(P::Any) = pat.get(p) {
            p += 1;
            retry = Some((p, rest.clone()));
            continue;
        }
        let hit = match (rest.next(), pat.get(p)) {
            (None, None) => return Ok(true),
            (None, Some(_)) => return Ok(false), // tekst się skończył, a wzorzec chce więcej
            (Some(c), Some(P::Char(want))) => fold(c) == *want,
            (Some(_), Some(P::One)) => true,
            (Some(_), Some(P::Broken)) => return Err(sql_err("22025", "LIKE pattern must not end with escape character")),
            _ => false,
        };
        if hit {
            p += 1;
            continue;
        }
        match &mut retry {
            None => return Ok(false),
            Some((at, from)) => {
                from.next();
                (p, rest) = (*at, from.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::like;

    #[test]
    fn like_patterns() {
        for (s, p, want) in [
            ("", "", true), ("", "%", true), ("", "_", false), ("abc", "abc", true), ("abc", "a%", true),
            ("abc", "%c", true), ("abc", "%b%", true), ("abc", "a_c", true), ("abc", "a_", false),
            ("aXbXc", "a%X_", true), ("aaab", "%ab", true), ("żółw", "_ół_", true), ("a%c", "a\\%c", true),
            ("abc", "a\\%c", false), ("abc", "%%%", true), ("abc", "%d%", false), ("mississippi", "%iss%ip%", true),
        ] {
            assert_eq!(like(s, p, Some('\\'), false).unwrap(), want, "{s} LIKE {p}");
        }
        assert!(like("ŻÓŁW", "ż%w", None, true).unwrap());
        for (s, p, want) in [("abc", "a\\", None), ("abc", "%\\", None), ("abc", "abc\\", Some(false)), ("abc", "x\\", Some(false)), ("", "%\\", Some(false))] {
            assert_eq!(like(s, p, Some('\\'), false).ok(), want, "{s} LIKE {p}");
        }
        // wrogi wzorzec nie może zawiesić bazy
        assert!(!like(&"a".repeat(3000), &("%a".repeat(50) + "b"), None, false).unwrap());
    }
}
