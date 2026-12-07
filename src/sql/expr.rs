//! Wyrażenia gotowe do policzenia. [`Binder`] zamienia składnię (AST) na [`Bound`]:
//! kolumny na numery, literały na wartości, i sprawdza typy według reguł PostgreSQL.
//! [`eval`] liczy wynik dla konkretnego wiersza, z logiką trójwartościową NULL.

use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::cmp::Ordering;
use std::sync::Arc;

use super::ast::{BinOp, Expr, Name};
use super::catalog::{Objects, Sequence, Table};
use super::numeric::Numeric;
use super::datetime::{self, DAY};
use super::types::{DataType, Value, can_cast, cast, compare, int_value, out_of_range, parse_text};
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::pager::PageRead;

#[derive(Debug, Clone, PartialEq)]
pub enum Bound {
    Const(Value),
    Column(usize),
    And(Vec<Bound>),
    Or(Vec<Bound>),
    Not(Box<Bound>),
    Compare(BinOp, Box<Bound>, Box<Bound>),
    Distinct { left: Box<Bound>, right: Box<Bound>, not: bool },
    /// Działanie arytmetyczne z typem wyniku.
    Math(BinOp, DataType, Box<Bound>, Box<Bound>),
    Neg(DataType, Box<Bound>),
    /// Łączenie tekstów albo `BYTEA`.
    Concat(Box<Bound>, Box<Bound>),
    IsNull { expr: Box<Bound>, not: bool },
    IsBool { expr: Box<Bound>, value: bool, not: bool },
    Like { expr: Box<Bound>, pattern: Box<Bound>, escape: Option<Box<Bound>>, not: bool, ci: bool },
    In { expr: Box<Bound>, list: Vec<Bound>, not: bool },
    Between { expr: Box<Bound>, low: Box<Bound>, high: Box<Bound>, not: bool },
    Cast { expr: Box<Bound>, to: DataType, explicit: bool },
    Coalesce(Vec<Bound>),
    NullIf(Box<Bound>, Box<Bound>),
    Func(Func, Box<Bound>, Option<Box<Bound>>),
    /// Wynik agregatu o tym numerze (zastępowany przez [`Bound::over_groups`]).
    Agg(usize),
    NextVal(SequenceRef),
    /// `setval(sekwencja, wartość, czy_już_wydana)`
    SetVal(SequenceRef, Box<Bound>, bool),
    RandomUuid,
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
    pub distinct: bool,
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
}

impl Bound {
    fn children_mut(&mut self) -> Vec<&mut Bound> {
        match self {
            Bound::Const(_) | Bound::Column(_) | Bound::Agg(_) | Bound::NextVal(_) | Bound::RandomUuid => vec![],
            Bound::And(l) | Bound::Or(l) | Bound::Coalesce(l) => l.iter_mut().collect(),
            Bound::Not(e) | Bound::Neg(_, e) | Bound::SetVal(_, e, _) => vec![e],
            Bound::IsNull { expr, .. } | Bound::IsBool { expr, .. } | Bound::Cast { expr, .. } => vec![expr],
            Bound::Func(_, e, arg) => std::iter::once(&mut **e).chain(arg.as_deref_mut()).collect(),
            Bound::Compare(_, l, r) | Bound::Math(_, _, l, r) | Bound::Concat(l, r) | Bound::NullIf(l, r) => vec![l, r],
            Bound::Distinct { left, right, .. } => vec![left, right],
            Bound::Like { expr, pattern, escape, .. } => {
                [&mut **expr, &mut **pattern].into_iter().chain(escape.as_deref_mut()).collect()
            }
            Bound::In { expr, list, .. } => std::iter::once(&mut **expr).chain(list).collect(),
            Bound::Between { expr, low, high, .. } => vec![expr, low, high],
        }
    }

    /// Wyrażenie bez kolumn (i bez efektów ubocznych) ma jedną wartość dla wszystkich wierszy.
    pub fn is_const(&self) -> bool {
        match self {
            Bound::Column(_) | Bound::Agg(_) | Bound::NextVal(_) | Bound::SetVal(..) | Bound::RandomUuid => false,
            Bound::Const(_) => true,
            e => e.clone().children_mut().iter().all(|c| c.is_const()),
        }
    }

    /// Zamienia wyrażenie nad wierszami tabeli na wyrażenie nad wynikiem grupowania:
    /// `keys` to kolumny 0.., agregaty są zaraz za nimi. `Err(c)` = kolumna `c` spoza GROUP BY.
    pub fn over_groups(&mut self, keys: &[Bound]) -> std::result::Result<(), usize> {
        if let Some(i) = keys.iter().position(|k| k == self) {
            *self = Bound::Column(i);
            return Ok(());
        }
        match self {
            Bound::Column(c) => Err(*c),
            Bound::Agg(i) => {
                *self = Bound::Column(keys.len() + *i);
                Ok(())
            }
            e => e.children_mut().into_iter().try_for_each(|c| c.over_groups(keys)),
        }
    }

    pub fn has_aggregate(&self) -> bool {
        matches!(self, Bound::Agg(_)) || self.clone().children_mut().iter().any(|c| c.has_aggregate())
    }

    /// Numery użytych kolumn.
    pub fn columns(&self, out: &mut Vec<usize>) {
        if let Bound::Column(c) = self {
            out.push(*c);
        }
        self.clone().children_mut().iter().for_each(|c| c.columns(out));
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
    fn name(self) -> &'static str {
        match self {
            Ty::Unknown => "unknown",
            Ty::Is(t) => t.base_name(),
        }
    }
}

pub type Typed = (Bound, Ty);

fn no_operator(op: &str, l: Ty, r: Ty) -> Error {
    sql_err("42883", format!("operator does not exist: {} {op} {}", l.name(), r.name()))
}

/// Zamienia literał bez typu na wartość typu `t`; inne wyrażenia zostawia bez zmian.
fn coerce((e, ty): Typed, t: DataType) -> Result<Typed> {
    match (e, ty) {
        (Bound::Const(Value::Text(s)), Ty::Unknown) => Ok((Bound::Const(parse_text(&s, t)?), Ty::Is(t))),
        (e, Ty::Unknown) => Ok((e, Ty::Is(t))), // NULL
        other => Ok(other),
    }
}

/// Dopasowuje do siebie typy dwóch argumentów (literał przejmuje typ drugiej strony).
fn unify(l: Typed, r: Typed) -> Result<(Typed, Typed)> {
    match (l.1, r.1) {
        (Ty::Unknown, Ty::Unknown) => Ok((coerce(l, DataType::Text)?, coerce(r, DataType::Text)?)),
        // `general`: porównanie z kolumną VARCHAR(5) nie ogranicza długości literału
        (Ty::Unknown, Ty::Is(t)) => Ok((coerce(l, t.general())?, r)),
        (Ty::Is(t), Ty::Unknown) => Ok((l, coerce(r, t.general())?)),
        _ => Ok((l, r)),
    }
}

/// Dwa argumenty operatora porównania.
fn comparable(op: &str, l: Typed, r: Typed) -> Result<(Typed, Typed)> {
    let before = (l.1, r.1);
    let (l, r) = unify(l, r)?;
    match (l.1, r.1) {
        (Ty::Is(a), Ty::Is(b)) if a.comparable(b) => Ok((l, r)),
        _ => Err(no_operator(op, before.0, before.1)),
    }
}

/// Przypina błędowi pozycję operatora.
fn at<T>(r: Result<T>, pos: usize) -> Result<T> {
    r.map_err(|e| e.or_at(pos))
}

/// Wspólny typ kilku argumentów (COALESCE): najszersza liczba, tekst albo najdokładniejszy czas.
fn common_type(args: Vec<Typed>, what: &str) -> Result<(Vec<Bound>, DataType)> {
    let rank = |t: DataType| match t {
        DataType::SmallInt | DataType::Date => 1,
        DataType::Integer | DataType::Timestamp(_) => 2,
        DataType::BigInt | DataType::Timestamptz(_) => 3,
        DataType::Numeric(_) => 4,
        DataType::Double => 5,
        _ => 0,
    };
    let mut common: Option<DataType> = None;
    for (_, ty) in &args {
        let Ty::Is(t) = *ty else { continue };
        common = match common {
            None => Some(t),
            Some(c) if c == t => Some(c),
            Some(c) if !c.comparable(t) => {
                let msg = format!("{what} types {} and {} cannot be matched", c.base_name(), t.base_name());
                return Err(sql_err("42804", msg));
            }
            Some(c) => Some(if rank(t) > rank(c) { t.general() } else { c.general() }),
        };
    }
    let t = common.unwrap_or(DataType::Text);
    let mut out = Vec::with_capacity(args.len());
    for a in args {
        let (e, ty) = coerce(a, t)?;
        out.push(if ty == Ty::Is(t) { e } else { Bound::Cast { expr: Box::new(e), to: t, explicit: false } });
    }
    Ok((out, t))
}

/// Dostęp do sekwencji podczas analizy instrukcji w transakcji piszącej.
pub struct Sequences<'a> {
    pager: RefCell<&'a mut (dyn PageRead + 'a)>,
    objects: &'a Objects,
    private: bool,
    used: RefCell<Vec<Arc<Sequence>>>,
}

impl<'a> Sequences<'a> {
    pub fn new(pager: &'a mut (dyn PageRead + 'a), objects: &'a Objects, private: bool) -> Sequences<'a> {
        Sequences { pager: RefCell::new(pager), objects, private, used: RefCell::default() }
    }

    /// Sekwencje użyte w instrukcji – po jej wykonaniu trzeba zapisać ich stan.
    pub fn into_used(self) -> Vec<Arc<Sequence>> {
        self.used.into_inner()
    }
}

/// Wyszukiwanie sekwencji po nazwie. Osobny trait ukrywa przed [`Binder`] czas życia pożyczki
/// pagera – inaczej kompilator uznałby ją za trwającą tak długo, jak samo [`Sequences`].
pub trait FindSequence {
    fn find(&self, name: &str) -> Result<SequenceRef>;
}

impl FindSequence for Sequences<'_> {
    fn find(&self, name: &str) -> Result<SequenceRef> {
        let s = self.objects.sequence(&mut **self.pager.borrow_mut(), self.private, name)?;
        let s = s.ok_or_else(|| sql_err("42P01", format!("relation \"{name}\" does not exist")))?;
        let mut used = self.used.borrow_mut();
        if !used.iter().any(|u| Arc::ptr_eq(u, &s)) {
            used.push(s.clone());
        }
        Ok(SequenceRef(s))
    }
}

/// Nazwa sekwencji z tekstu: `'Moja_Seq'` → `moja_seq`, `'"Moja_Seq"'` bez zmian, opcjonalne `public.`.
fn sequence_name(s: &str) -> String {
    let s = s.trim();
    let s = s.strip_prefix("public.").unwrap_or(s);
    match s.strip_prefix('"').and_then(|q| q.strip_suffix('"')) {
        Some(q) => q.replace("\"\"", "\""),
        None => s.to_ascii_lowercase(),
    }
}

/// Analizuje wyrażenia w kontekście jednej tabeli (albo żadnej) i parametrów zapytania.
pub struct Binder<'a> {
    pub table: Option<&'a Table>,
    /// Nazwa, pod którą tabela jest widoczna (alias albo jej nazwa).
    pub visible: &'a str,
    pub params: &'a [Value],
    /// Początek transakcji w mikrosekundach – wynik `now()`. Pusty = odczytać zegar przy
    /// pierwszym użyciu (odczyt przy każdym zapytaniu był widoczny w benchmarku).
    pub now: &'a OnceCell<i64>,
    /// `None` poza transakcją piszącą.
    pub sequences: Option<&'a (dyn FindSequence + 'a)>,
    /// Tu zbierane są agregaty; `None`, gdy są niedozwolone.
    pub aggregates: Option<&'a RefCell<Vec<Aggregate>>>,
}

impl<'a> Binder<'a> {
    /// Analiza bez tabeli (wartości INSERT, DEFAULT, LIMIT).
    pub fn plain(params: &'a [Value], now: &'a OnceCell<i64>, sequences: Option<&'a (dyn FindSequence + 'a)>) -> Binder<'a> {
        Binder { table: None, visible: "", params, now, sequences, aggregates: None }
    }

    fn sequence(&self, name: &str, func: &str) -> Result<SequenceRef> {
        let s = self.sequences.ok_or_else(|| {
            sql_err("25006", format!("cannot execute {func}() in a read-only transaction"))
        })?;
        s.find(name)
    }

    /// Następna wartość sekwencji należącej do kolumny.
    pub fn next_value(&self, sequence: &str, ty: DataType) -> Result<Bound> {
        let next = Box::new(Bound::NextVal(self.sequence(sequence, "nextval")?));
        Ok(Bound::Cast { expr: next, to: ty, explicit: false })
    }

    fn call(&self, name: &str, args: &[Expr], star: bool, distinct: bool) -> Result<Typed> {
        if let "count" | "sum" | "avg" | "min" | "max" | "bool_and" | "bool_or" | "every" = name {
            return self.aggregate(name, args, star, distinct);
        }
        if star || distinct {
            return Err(sql_err("42809", format!("{name} is not an aggregate function")));
        }
        let mut bound = args.iter().map(|a| self.bind(a)).collect::<Result<Vec<_>>>()?;
        let types: Vec<&str> = bound.iter().map(|a| a.1.name()).collect();
        let missing = format!("function {name}({}) does not exist or is not supported", types.join(", "));
        let missing = || sql_err("42883", missing.clone());
        let started = || *self.now.get_or_init(super::now);
        let constant = |v: Value, t| Ok((Bound::Const(v), Ty::Is(t)));
        match (name, bound.len()) {
            ("now" | "transaction_timestamp" | "current_timestamp", 0) => {
                constant(Value::Timestamptz(started()), DataType::Timestamptz(6))
            }
            ("localtimestamp", 0) => constant(Value::Timestamp(started()), DataType::Timestamp(6)),
            ("current_date", 0) => constant(Value::Date(started().div_euclid(DAY) as i32), DataType::Date),
            ("current_schema", 0) => constant(Value::Text("public".into()), DataType::Text),
            ("current_catalog" | "current_database", 0) => constant(Value::Text(super::system::CATALOG.into()), DataType::Text),
            ("gen_random_uuid", 0) => Ok((Bound::RandomUuid, Ty::Is(DataType::Uuid))),
            ("coalesce", 1..) => {
                let (list, t) = common_type(bound, "COALESCE")?;
                Ok((Bound::Coalesce(list), Ty::Is(t)))
            }
            ("nullif", 2) => {
                let r = bound.remove(1);
                let (l, r) = comparable("=", bound.remove(0), r)?;
                Ok((Bound::NullIf(Box::new(l.0), Box::new(r.0)), l.1))
            }
            ("lower" | "upper" | "length" | "char_length" | "character_length", 1) => {
                let (e, t) = output(bound.remove(0))?;
                if !t.is_string() {
                    return Err(missing());
                }
                let (f, t) = match name {
                    "lower" => (Func::Lower, DataType::Text),
                    "upper" => (Func::Upper, DataType::Text),
                    _ => (Func::Length, DataType::Integer),
                };
                Ok((Bound::Func(f, Box::new(e), None), Ty::Is(t)))
            }
            ("abs", 1) => match bound.remove(0) {
                (e, Ty::Is(t)) if t.is_number() => Ok((Bound::Func(Func::Abs, Box::new(e), None), Ty::Is(t.general()))),
                _ => Err(missing()),
            },
            ("round", 1 | 2) => {
                let digits = if bound.len() == 2 { Some(coerce(bound.remove(1), DataType::Integer)?) } else { None };
                let (e, t) = match bound.remove(0) {
                    (e, Ty::Is(t)) if t.is_number() => (e, t),
                    _ => return Err(missing()),
                };
                let numeric = DataType::Numeric(None);
                let cast = |to| Box::new(Bound::Cast { expr: Box::new(e.clone()), to, explicit: false });
                match digits {
                    None if t.general() == numeric => Ok((Bound::Func(Func::Round, Box::new(e), None), Ty::Is(numeric))),
                    None => Ok((Bound::Func(Func::Round, cast(DataType::Double), None), Ty::Is(DataType::Double))),
                    // jak w PostgreSQL: round(x, n) tylko dla NUMERIC i liczb całkowitych
                    Some((d, Ty::Is(DataType::Integer | DataType::SmallInt))) if t != DataType::Double => {
                        Ok((Bound::Func(Func::Round, cast(numeric), Some(Box::new(d))), Ty::Is(numeric)))
                    }
                    _ => Err(missing()),
                }
            }
            ("nextval" | "setval", n) if n == 1 && name == "nextval" || (n == 2 || n == 3) && name == "setval" => {
                let Bound::Const(Value::Text(seq)) = &bound[0].0 else {
                    return Err(sql_err("0A000", format!("{name}() supports only a constant sequence name")));
                };
                let seq = self.sequence(&sequence_name(seq), name)?;
                let big = Ty::Is(DataType::BigInt);
                if n == 1 {
                    return Ok((Bound::NextVal(seq), big));
                }
                let called = match bound.get(2) {
                    None | Some((Bound::Const(Value::Boolean(true)), _)) => true,
                    Some((Bound::Const(Value::Boolean(false)), _)) => false,
                    _ => return Err(sql_err("0A000", "setval() supports only a constant is_called argument")),
                };
                match coerce(bound.remove(1), DataType::BigInt)? {
                    (e, Ty::Is(t)) if t.is_int() => Ok((Bound::SetVal(seq, Box::new(e), called), big)),
                    _ => Err(missing()),
                }
            }
            _ => Err(missing()),
        }
    }

    fn aggregate(&self, name: &str, args: &[Expr], star: bool, distinct: bool) -> Result<Typed> {
        let list = self.aggregates.ok_or_else(|| {
            sql_err("42803", "aggregate functions are not allowed here (WHERE, GROUP BY, values or inside another aggregate)")
        })?;
        let inner = Binder { aggregates: None, ..*self };
        let (arg, ty) = match args {
            [] if star && name == "count" => (None, DataType::BigInt),
            [a] => {
                let (e, t) = inner.output(a)?;
                (Some(e), t)
            }
            _ => return Err(sql_err("42883", format!("function {name} with these arguments does not exist"))),
        };
        let missing = || sql_err("42883", format!("function {name}({}) does not exist", ty.base_name()));
        let exact = DataType::Numeric(None);
        let (kind, result) = match name {
            "count" => (AggKind::Count, DataType::BigInt),
            "sum" | "avg" if ty.is_number() => {
                let t = match ty {
                    DataType::Double => DataType::Double,
                    DataType::SmallInt | DataType::Integer if name == "sum" => DataType::BigInt,
                    _ => exact,
                };
                (if name == "sum" { AggKind::Sum(t) } else { AggKind::Avg(t) }, t)
            }
            // BOOLEAN nie ma min/max także w PostgreSQL (są bool_and i bool_or)
            "min" | "max" if !matches!(ty, DataType::Boolean | DataType::Uuid | DataType::Bytea) => {
                let t = if ty.is_string() { DataType::Text } else { ty };
                (if name == "min" { AggKind::Min } else { AggKind::Max }, t)
            }
            "bool_and" | "every" if ty == DataType::Boolean => (AggKind::BoolAnd, ty),
            "bool_or" if ty == DataType::Boolean => (AggKind::BoolOr, ty),
            _ => return Err(missing()),
        };
        let agg = Aggregate { kind, arg, distinct };
        let mut list = list.borrow_mut();
        let i = list.iter().position(|a| *a == agg).unwrap_or_else(|| {
            list.push(agg);
            list.len() - 1
        });
        Ok((Bound::Agg(i), Ty::Is(result)))
    }

    pub fn check_qualifier(&self, q: &Name) -> Result<()> {
        if self.table.is_some() && self.visible == q.text {
            return Ok(());
        }
        Err(match self.table {
            Some(t) if t.name == q.text => {
                sql_err_at("42P01", format!("invalid reference to FROM-clause entry for table \"{}\"", q.text), q.pos)
            }
            _ => sql_err_at("42P01", format!("missing FROM-clause entry for table \"{}\"", q.text), q.pos),
        })
    }

    fn column(&self, table: Option<&Name>, name: &Name) -> Result<Typed> {
        if let Some(q) = table {
            self.check_qualifier(q)?;
        }
        match self.table.and_then(|t| t.column(&name.text).map(|i| (i, t.columns[i].ty))) {
            Some((i, ty)) => Ok((Bound::Column(i), Ty::Is(ty))),
            None => Err(match table {
                Some(q) => sql_err_at("42703", format!("column {}.{} does not exist", q.text, name.text), q.pos),
                None => sql_err_at("42703", format!("column \"{}\" does not exist", name.text), name.pos),
            }),
        }
    }

    pub fn bind(&self, e: &Expr) -> Result<Typed> {
        const BOOL: Ty = Ty::Is(DataType::Boolean);
        Ok(match e {
            Expr::Null => (Bound::Const(Value::Null), Ty::Unknown),
            Expr::String(s) => (Bound::Const(Value::Text(s.clone())), Ty::Unknown),
            Expr::Boolean(b) => (Bound::Const(Value::Boolean(*b)), BOOL),
            Expr::Number(n) => match n.parse::<i64>() {
                Ok(n) => match i32::try_from(n) {
                    Ok(n) => (Bound::Const(Value::Integer(n)), Ty::Is(DataType::Integer)),
                    Err(_) => (Bound::Const(Value::BigInt(n)), Ty::Is(DataType::BigInt)),
                },
                Err(_) => {
                    let t = DataType::Numeric(None);
                    (Bound::Const(parse_text(n, t)?), Ty::Is(t))
                }
            },
            Expr::Param(i) => {
                let v = self.params.get(*i).ok_or_else(|| sql_err("42P02", format!("there is no parameter ${}", i + 1)))?;
                (Bound::Const(v.clone()), v.data_type().map_or(Ty::Unknown, Ty::Is))
            }
            Expr::Column { table, name } => self.column(table.as_ref(), name)?,
            Expr::And(list) => (Bound::And(self.booleans(list, "AND")?), BOOL),
            Expr::Or(list) => (Bound::Or(self.booleans(list, "OR")?), BOOL),
            Expr::Not(e) => (Bound::Not(Box::new(self.boolean(e, "NOT")?)), BOOL),
            Expr::Neg(e, pos) => {
                let (e, ty) = self.sign(e, "-", *pos)?;
                (Bound::Neg(ty, Box::new(e)), Ty::Is(ty))
            }
            Expr::Plus(e, pos) => {
                let (e, ty) = self.sign(e, "+", *pos)?;
                (e, Ty::Is(ty))
            }
            Expr::Binary { op, left, right, pos } => {
                let (l, r) = (self.bind(left)?, self.bind(right)?);
                at(binary(*op, l, r), *pos)?
            }
            Expr::Distinct { left, right, not, pos } => {
                let (l, r) = at(comparable("=", self.bind(left)?, self.bind(right)?), *pos)?;
                (Bound::Distinct { left: Box::new(l.0), right: Box::new(r.0), not: *not }, BOOL)
            }
            Expr::IsNull { expr, not } => (Bound::IsNull { expr: Box::new(self.bind(expr)?.0), not: *not }, BOOL),
            Expr::IsBool { expr, value, not } => {
                let what = if *value { "IS TRUE" } else { "IS FALSE" };
                (Bound::IsBool { expr: Box::new(self.boolean(expr, what)?), value: *value, not: *not }, BOOL)
            }
            Expr::IsUnknown { expr, not } => {
                (Bound::IsNull { expr: Box::new(self.boolean(expr, "IS UNKNOWN")?), not: *not }, BOOL)
            }
            Expr::Like { expr, pattern, escape, not, ci, pos } => {
                let op = match (ci, not) {
                    (false, false) => "~~",
                    (false, true) => "!~~",
                    (true, false) => "~~*",
                    (true, true) => "!~~*",
                };
                let (l, r) = (self.bind(expr)?, self.bind(pattern)?);
                let types = (l.1, r.1);
                let text = |e: Typed| match e.1 {
                    Ty::Unknown => Ok(coerce(e, DataType::Text)?.0),
                    Ty::Is(t) if t.is_string() => Ok(e.0),
                    _ => Err(no_operator(op, types.0, types.1).or_at(*pos)),
                };
                let (l, r) = (text(l)?, text(r)?);
                let escape = escape.as_ref().map(|e| text(self.bind(e)?)).transpose()?.map(Box::new);
                (Bound::Like { expr: Box::new(l), pattern: Box::new(r), escape, not: *not, ci: *ci }, BOOL)
            }
            Expr::In { expr, list, not, pos } => {
                let op = if *not { "<>" } else { "=" };
                let mut e = self.bind(expr)?;
                let mut items = Vec::with_capacity(list.len());
                for item in list {
                    let (l, r) = at(comparable(op, e, self.bind(item)?), *pos)?;
                    e = l;
                    items.push(r.0);
                }
                (Bound::In { expr: Box::new(e.0), list: items, not: *not }, BOOL)
            }
            Expr::Between { expr, low, high, not, pos } => {
                let (e, low) = at(comparable(">=", self.bind(expr)?, self.bind(low)?), *pos)?;
                let (e, high) = at(comparable("<=", e, self.bind(high)?), *pos)?;
                let (low, high) = (Box::new(low.0), Box::new(high.0));
                (Bound::Between { expr: Box::new(e.0), low, high, not: *not }, BOOL)
            }
            Expr::Call { name, args, star, distinct, pos } => at(self.call(name, args, *star, *distinct), *pos)?,
            Expr::Cast { expr, to, pos } => {
                let e = self.bind(expr)?;
                let (e, ty) = match e.1 {
                    // VARCHAR(n) w jawnym rzutowaniu obcina, więc literał musi przejść przez `cast`
                    Ty::Unknown if to.is_string() => at(coerce(e, DataType::Text), *pos)?,
                    _ => at(coerce(e, *to), *pos)?,
                };
                match ty {
                    Ty::Is(from) if can_cast(from, *to, true) => {
                        (Bound::Cast { expr: Box::new(e), to: *to, explicit: true }, Ty::Is(*to))
                    }
                    Ty::Is(from) => {
                        let msg = format!("cannot cast type {} to {}", from.base_name(), to.base_name());
                        return Err(sql_err_at("42846", msg, *pos));
                    }
                    Ty::Unknown => unreachable!("coerce gives every literal a type"),
                }
            }
        })
    }

    /// Argument jednoargumentowego `+` lub `-`.
    fn sign(&self, e: &Expr, op: &str, pos: usize) -> Result<(Bound, DataType)> {
        match self.bind(e)? {
            (e, Ty::Is(t)) if t.is_number() => Ok((e, t.general())),
            (_, Ty::Unknown) => Err(sql_err_at("42725", format!("operator is not unique: {op} unknown"), pos)),
            (_, t) => Err(sql_err_at("42883", format!("operator does not exist: {op} {}", t.name()), pos)),
        }
    }

    fn booleans(&self, list: &[Expr], what: &str) -> Result<Vec<Bound>> {
        list.iter().map(|e| self.boolean(e, what)).collect()
    }

    /// Wyrażenie, które musi być logiczne (WHERE, AND, NOT...).
    pub fn boolean(&self, e: &Expr, what: &str) -> Result<Bound> {
        match coerce(self.bind(e)?, DataType::Boolean)? {
            (e, Ty::Is(DataType::Boolean)) => Ok(e),
            (_, t) => Err(sql_err("42804", format!("argument of {what} must be type boolean, not type {}", t.name()))),
        }
    }

    /// Wyrażenie wyniku: literał bez kontekstu jest tekstem.
    pub fn output(&self, e: &Expr) -> Result<(Bound, DataType)> {
        output(self.bind(e)?)
    }

    /// Wyrażenie przypisywane do kolumny (INSERT, UPDATE, DEFAULT).
    pub fn assign(&self, e: &Expr, column: &str, ty: DataType) -> Result<Bound> {
        match coerce(self.bind(e)?, ty)? {
            (e, Ty::Is(from)) if can_cast(from, ty, false) => {
                Ok(if from == ty { e } else { Bound::Cast { expr: Box::new(e), to: ty, explicit: false } })
            }
            (_, Ty::Is(from)) => Err(sql_err(
                "42804",
                format!("column \"{column}\" is of type {} but expression is of type {}", ty.base_name(), from.base_name()),
            )),
            (_, Ty::Unknown) => unreachable!("coerce gives every literal a type"),
        }
    }
}

pub fn output(e: Typed) -> Result<(Bound, DataType)> {
    match e.1 {
        Ty::Is(t) => Ok((e.0, t)),
        Ty::Unknown => Ok((coerce(e, DataType::Text)?.0, DataType::Text)),
    }
}

fn binary(op: BinOp, l: Typed, r: Typed) -> Result<Typed> {
    let types = (l.1, r.1);
    let missing = || no_operator(op.symbol(), types.0, types.1);
    match op {
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let (l, r) = comparable(op.symbol(), l, r)?;
            Ok((Bound::Compare(op, Box::new(l.0), Box::new(r.0)), Ty::Is(DataType::Boolean)))
        }
        BinOp::Concat => {
            let is_text = |t: Ty| t == Ty::Unknown || matches!(t, Ty::Is(t) if t.is_string());
            let bytes = Ty::Is(DataType::Bytea);
            if (l.1 == bytes && matches!(r.1, Ty::Unknown)) || (r.1 == bytes && l.1 == Ty::Unknown) || types == (bytes, bytes)
            {
                let (l, r) = unify(l, r)?;
                return Ok((Bound::Concat(Box::new(l.0), Box::new(r.0)), bytes));
            }
            if !is_text(l.1) && !is_text(r.1) {
                return Err(missing());
            }
            let text = |e: Typed| match output(e)? {
                (e, t) if t.is_string() => Ok::<_, Error>(Box::new(e)),
                (e, _) => Ok(Box::new(Bound::Cast { expr: Box::new(e), to: DataType::Text, explicit: true })),
            };
            Ok((Bound::Concat(text(l)?, text(r)?), Ty::Is(DataType::Text)))
        }
        _ => {
            if types == (Ty::Unknown, Ty::Unknown) {
                let msg = format!("operator is not unique: unknown {} unknown", op.symbol());
                return Err(sql_err("42725", msg));
            }
            let (l, r) = unify(l, r)?;
            let (Ty::Is(a), Ty::Is(b)) = (l.1, r.1) else { return Err(missing()) };
            let t = match (a, b) {
                (DataType::Date, DataType::Date) if op == BinOp::Sub => DataType::Integer,
                (DataType::Date, DataType::Integer | DataType::SmallInt) if matches!(op, BinOp::Add | BinOp::Sub) => {
                    DataType::Date
                }
                (DataType::Integer | DataType::SmallInt, DataType::Date) if op == BinOp::Add => DataType::Date,
                (a, b) if a.is_moment() && b.is_moment() && op == BinOp::Sub => {
                    return Err(sql_err("0A000", "type \"interval\" is not supported yet"));
                }
                (a, b) if !a.is_number() || !b.is_number() => return Err(missing()),
                (DataType::Double, _) | (_, DataType::Double) if op == BinOp::Mod => return Err(missing()),
                (DataType::Double, _) | (_, DataType::Double) => DataType::Double,
                (DataType::Numeric(_), _) | (_, DataType::Numeric(_)) => DataType::Numeric(None),
                (DataType::BigInt, _) | (_, DataType::BigInt) => DataType::BigInt,
                (DataType::Integer, _) | (_, DataType::Integer) => DataType::Integer,
                _ => DataType::SmallInt,
            };
            Ok((Bound::Math(op, t, Box::new(l.0), Box::new(r.0)), Ty::Is(t)))
        }
    }
}

// ---------------------------------------------------------------- obliczanie

type Val<'a> = Cow<'a, Value>;

fn boolean<'a>(b: Option<bool>) -> Val<'a> {
    Cow::Owned(b.map_or(Value::Null, Value::Boolean))
}

/// Wartość logiczna; `None` = NULL („nie wiadomo”).
pub fn eval_bool(e: &Bound, row: &[Value]) -> Result<Option<bool>> {
    Ok(eval(e, row)?.as_bool())
}

fn test(op: BinOp, o: Ordering) -> bool {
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
fn cmp(a: &Value, b: &Value) -> Option<Ordering> {
    if a.is_null() || b.is_null() { None } else { Some(compare(a, b)) }
}

/// AND trójwartościowy: fałsz wygrywa z NULL.
fn and(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

/// Liczy wartość wyrażenia dla wiersza. Kolumny i stałe zwraca bez kopiowania.
pub fn eval<'a>(e: &'a Bound, row: &'a [Value]) -> Result<Val<'a>> {
    Ok(match e {
        Bound::Const(v) => Cow::Borrowed(v),
        Bound::Column(i) => Cow::Borrowed(&row[*i]),
        Bound::And(list) => {
            let mut acc = Some(true);
            for e in list {
                acc = and(acc, eval_bool(e, row)?);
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
                acc = and(acc.map(|b| !b), eval_bool(e, row)?.map(|b| !b)).map(|b| !b);
                if acc == Some(true) {
                    break;
                }
            }
            boolean(acc)
        }
        Bound::Not(e) => boolean(eval_bool(e, row)?.map(|b| !b)),
        Bound::Compare(op, l, r) => boolean(cmp(&*eval(l, row)?, &*eval(r, row)?).map(|o| test(*op, o))),
        Bound::Distinct { left, right, not } => {
            let (l, r) = (eval(left, row)?, eval(right, row)?);
            let same = cmp(&l, &r).map_or(l.is_null() && r.is_null(), Ordering::is_eq);
            boolean(Some(same == *not))
        }
        Bound::IsNull { expr, not } => boolean(Some(eval(expr, row)?.is_null() != *not)),
        Bound::IsBool { expr, value, not } => boolean(Some((eval_bool(expr, row)? == Some(*value)) != *not)),
        Bound::In { expr, list, not } => {
            let v = eval(expr, row)?;
            let mut found = Some(false);
            for item in list {
                match cmp(&v, &*eval(item, row)?) {
                    Some(Ordering::Equal) => {
                        found = Some(true);
                        break;
                    }
                    None => found = None,
                    _ => {}
                }
            }
            boolean(found.map(|f| f != *not))
        }
        Bound::Between { expr, low, high, not } => {
            let v = eval(expr, row)?;
            let above = cmp(&v, &*eval(low, row)?).map(Ordering::is_ge);
            let below = cmp(&v, &*eval(high, row)?).map(Ordering::is_le);
            boolean(and(above, below).map(|b| b != *not))
        }
        Bound::Like { expr, pattern, escape, not, ci } => {
            let (s, p) = (eval(expr, row)?, eval(pattern, row)?);
            let esc = match escape {
                None => Some(Cow::Owned(Value::Text("\\".into()))),
                Some(e) => Some(eval(e, row)?).filter(|v| !v.is_null()),
            };
            let (Some(s), Some(p), Some(esc)) = (s.as_str(), p.as_str(), esc.as_ref().and_then(|e| e.as_str())) else {
                return Ok(boolean(None));
            };
            let mut chars = esc.chars();
            let c = chars.next();
            if chars.next().is_some() {
                return Err(sql_err("22019", "invalid escape string"));
            }
            boolean(Some(like(s, p, c, *ci)? != *not))
        }
        Bound::Concat(l, r) => match (&*eval(l, row)?, &*eval(r, row)?) {
            (Value::Text(a), Value::Text(b)) => Cow::Owned(Value::Text([a.as_str(), b].concat())),
            (Value::Bytea(a), Value::Bytea(b)) => Cow::Owned(Value::Bytea([a.as_slice(), b].concat())),
            _ => Cow::Owned(Value::Null),
        },
        Bound::Cast { expr, to, explicit } => Cow::Owned(cast(eval(expr, row)?.into_owned(), *to, *explicit)?),
        Bound::Neg(t, e) => {
            let v = eval(e, row)?;
            Cow::Owned(match (&*v, v.as_i64()) {
                (Value::Double(d), _) => Value::Double(-d),
                (Value::Numeric(n), _) => Value::Numeric(n.clone().neg()),
                (_, Some(n)) => int_value(n.checked_neg().ok_or_else(|| out_of_range(*t))?, *t)?,
                _ => Value::Null,
            })
        }
        Bound::Math(op, t, l, r) => {
            let (l, r) = (eval(l, row)?, eval(r, row)?);
            if l.is_null() || r.is_null() {
                return Ok(Cow::Owned(Value::Null));
            }
            Cow::Owned(match (l.as_i64(), r.as_i64()) {
                (Some(a), Some(b)) if t.is_int() => int_math(*op, *t, a, b)?,
                _ if *t == DataType::Double => {
                    float_math(*op, l.as_f64().unwrap_or(f64::NAN), r.as_f64().unwrap_or(f64::NAN))?
                }
                _ => exact_math(*op, &l, &r)?,
            })
        }
        e => eval_rare(e, row)?,
    })
}

/// Rzadsze wyrażenia. Osobno, żeby nie powiększać ramki stosu rekurencyjnego `eval`.
#[inline(never)]
fn eval_rare<'a>(e: &'a Bound, row: &'a [Value]) -> Result<Val<'a>> {
    Ok(match e {
        Bound::Coalesce(list) => {
            for e in list {
                let v = eval(e, row)?;
                if !v.is_null() {
                    return Ok(v);
                }
            }
            Cow::Owned(Value::Null)
        }
        Bound::NullIf(l, r) => {
            let l = eval(l, row)?;
            if cmp(&l, &*eval(r, row)?) == Some(Ordering::Equal) { Cow::Owned(Value::Null) } else { l }
        }
        Bound::Func(f, e, arg) => {
            let arg = arg.as_ref().map(|a| eval(a, row)).transpose()?;
            Cow::Owned(func(*f, &*eval(e, row)?, arg.as_deref())?)
        }
        Bound::Agg(_) => unreachable!("aggregates are replaced before evaluation"),
        Bound::NextVal(s) => Cow::Owned(Value::BigInt(s.0.next()?)),
        Bound::SetVal(s, e, called) => Cow::Owned(match eval(e, row)?.as_i64() {
            Some(n) => Value::BigInt(s.0.set(n, *called)?),
            None => Value::Null,
        }),
        Bound::RandomUuid => Cow::Owned(Value::Uuid(random_uuid()?)),
        _ => unreachable!("handled in eval"),
    })
}

/// Losowy UUID w wersji 4.
fn random_uuid() -> Result<[u8; 16]> {
    let mut u = [0; 16];
    getrandom::fill(&mut u).map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
    u[6] = u[6] & 0x0F | 0x40;
    u[8] = u[8] & 0x3F | 0x80;
    Ok(u)
}

fn func(f: Func, v: &Value, arg: Option<&Value>) -> Result<Value> {
    Ok(match (f, v) {
        (_, Value::Null) => Value::Null,
        (Func::Lower, Value::Text(s)) => Value::Text(s.chars().map(lower).collect()),
        (Func::Upper, Value::Text(s)) => Value::Text(s.chars().map(|c| single(c, c.to_uppercase())).collect()),
        (Func::Length, Value::Text(s)) => Value::Integer(s.chars().count() as i32),
        (Func::Abs, Value::Double(d)) => Value::Double(d.abs()),
        (Func::Abs, Value::Numeric(n)) => Value::Numeric(n.clone().abs()),
        (Func::Abs, v) => {
            let t = v.data_type().unwrap_or(DataType::BigInt);
            int_value(v.as_i64().unwrap_or_default().checked_abs().ok_or_else(|| out_of_range(t))?, t)?
        }
        (Func::Round, Value::Double(d)) => Value::Double(d.round_ties_even()),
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
fn exact_math(op: BinOp, l: &Value, r: &Value) -> Result<Value> {
    if let (Value::Date(a), Value::Date(b)) = (l, r) {
        return Ok(Value::Integer(a - b));
    }
    if let (Value::Date(d), n) | (n, Value::Date(d)) = (l, r) {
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

fn int_math(op: BinOp, t: DataType, a: i64, b: i64) -> Result<Value> {
    if b == 0 && matches!(op, BinOp::Div | BinOp::Mod) {
        return Err(sql_err("22012", "division by zero"));
    }
    let r = match op {
        BinOp::Add => a.checked_add(b),
        BinOp::Sub => a.checked_sub(b),
        BinOp::Mul => a.checked_mul(b),
        BinOp::Div => a.checked_div(b),
        _ => Some(a.wrapping_rem(b)), // MIN % -1 = 0
    };
    int_value(r.ok_or_else(|| out_of_range(t))?, t)
}

fn float_math(op: BinOp, a: f64, b: f64) -> Result<Value> {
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
    Ok(Value::Double(r))
}

/// Dopasowanie LIKE: `%` = dowolny ciąg, `_` = jeden znak. Zapamiętuje ostatni `%`
/// i w razie niepowodzenia próbuje od niego dalej – bez rekurencji.
fn like(s: &str, pattern: &str, escape: Option<char>, ci: bool) -> Result<bool> {
    enum P {
        Any,
        One,
        Char(char),
    }
    let fold = |c: char| if ci { lower(c) } else { c };
    let mut pat = Vec::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        pat.push(if Some(c) == escape {
            let next = chars.next();
            P::Char(fold(next.ok_or_else(|| sql_err("22025", "LIKE pattern must not end with escape character"))?))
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
        assert!(like("abc", "a\\", Some('\\'), false).is_err());
        // wrogi wzorzec nie może zawiesić bazy
        assert!(!like(&"a".repeat(3000), &("%a".repeat(50) + "b"), None, false).unwrap());
    }
}
