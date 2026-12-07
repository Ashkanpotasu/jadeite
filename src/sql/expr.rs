//! Wyrażenia gotowe do policzenia. [`Binder`] zamienia składnię (AST) na [`Bound`]:
//! kolumny na numery, literały na wartości, i sprawdza typy według reguł PostgreSQL.
//! [`eval`] liczy wynik dla konkretnego wiersza, z logiką trójwartościową NULL.

use std::borrow::Cow;
use std::cmp::Ordering;

use super::ast::{BinOp, Expr, Name};
use super::catalog::Table;
use super::types::{DataType, Value, can_cast, cast, compare, int_value, out_of_range, parse_text};
use crate::error::{Error, Result, sql_err, sql_err_at};

#[derive(Debug, Clone)]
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
}

impl Bound {
    /// Wyrażenie bez kolumn ma jedną wartość dla wszystkich wierszy.
    pub fn is_const(&self) -> bool {
        match self {
            Bound::Const(_) => true,
            Bound::Column(_) => false,
            Bound::And(l) | Bound::Or(l) => l.iter().all(Bound::is_const),
            Bound::Not(e) | Bound::Neg(_, e) => e.is_const(),
            Bound::IsNull { expr, .. } | Bound::IsBool { expr, .. } | Bound::Cast { expr, .. } => expr.is_const(),
            Bound::Compare(_, l, r) | Bound::Math(_, _, l, r) | Bound::Concat(l, r) => l.is_const() && r.is_const(),
            Bound::Distinct { left, right, .. } => left.is_const() && right.is_const(),
            Bound::Like { expr, pattern, escape, .. } => {
                expr.is_const() && pattern.is_const() && escape.as_ref().is_none_or(|e| e.is_const())
            }
            Bound::In { expr, list, .. } => expr.is_const() && list.iter().all(Bound::is_const),
            Bound::Between { expr, low, high, .. } => expr.is_const() && low.is_const() && high.is_const(),
        }
    }
}

/// Typ w trakcie analizy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ty {
    /// Literał `'...'` lub NULL – przyjmie typ z kontekstu.
    Unknown,
    /// Literał ułamkowy lub większy niż BIGINT. W PostgreSQL to `numeric`; dopóki go nie
    /// mamy, taki literał działa tylko tam, gdzie i tak zostałby zamieniony na DOUBLE.
    Numeric,
    Is(DataType),
}

impl Ty {
    fn name(self) -> &'static str {
        match self {
            Ty::Unknown => "unknown",
            Ty::Numeric => "numeric",
            Ty::Is(t) => t.base_name(),
        }
    }
}

pub type Typed = (Bound, Ty);

fn no_numeric() -> Error {
    sql_err("0A000", "type \"numeric\" is not supported yet; cast the literal to double precision")
}

fn no_operator(op: &str, l: Ty, r: Ty) -> Error {
    sql_err("42883", format!("operator does not exist: {} {op} {}", l.name(), r.name()))
}

/// Zamienia literał bez typu na wartość typu `t`; inne wyrażenia zostawia bez zmian.
fn coerce((e, ty): Typed, t: DataType) -> Result<Typed> {
    match (e, ty) {
        (Bound::Const(Value::Text(s)), Ty::Unknown) => Ok((Bound::Const(parse_text(&s, t)?), Ty::Is(t))),
        (e, Ty::Unknown) => Ok((e, Ty::Is(t))), // NULL
        (Bound::Const(Value::Text(s)), Ty::Numeric) if t == DataType::Double => {
            Ok((Bound::Const(parse_text(&s, t)?), Ty::Is(t)))
        }
        other => Ok(other),
    }
}

/// Dopasowuje do siebie typy dwóch argumentów (literał przejmuje typ drugiej strony).
fn unify(l: Typed, r: Typed) -> Result<(Typed, Typed)> {
    match (l.1, r.1) {
        (Ty::Unknown, Ty::Unknown) => Ok((coerce(l, DataType::Text)?, coerce(r, DataType::Text)?)),
        (Ty::Unknown | Ty::Numeric, Ty::Is(t)) => Ok((coerce(l, t)?, r)),
        (Ty::Is(t), Ty::Unknown | Ty::Numeric) => Ok((l, coerce(r, t)?)),
        _ => Ok((l, r)),
    }
}

/// Dwa argumenty operatora porównania.
fn comparable(op: &str, l: Typed, r: Typed) -> Result<(Typed, Typed)> {
    let before = (l.1, r.1);
    let (l, r) = unify(l, r)?;
    match (l.1, r.1) {
        (Ty::Is(a), Ty::Is(b)) if a.comparable(b) => Ok((l, r)),
        (Ty::Numeric, Ty::Is(t)) | (Ty::Is(t), Ty::Numeric) if !t.is_number() => Err(no_operator(op, before.0, before.1)),
        (Ty::Numeric, _) | (_, Ty::Numeric) => Err(no_numeric()),
        _ => Err(no_operator(op, before.0, before.1)),
    }
}

/// Przypina błędowi pozycję operatora.
fn at<T>(r: Result<T>, pos: usize) -> Result<T> {
    r.map_err(|e| e.or_at(pos))
}

/// Analizuje wyrażenia w kontekście jednej tabeli (albo żadnej) i parametrów zapytania.
pub struct Binder<'a> {
    pub table: Option<&'a Table>,
    /// Nazwa, pod którą tabela jest widoczna (alias albo jej nazwa).
    pub visible: &'a str,
    pub params: &'a [Value],
}

impl Binder<'_> {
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
                Err(_) => (Bound::Const(Value::Text(n.clone())), Ty::Numeric),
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
                    _ => return Err(no_numeric().or_at(*pos)),
                }
            }
        })
    }

    /// Argument jednoargumentowego `+` lub `-`.
    fn sign(&self, e: &Expr, op: &str, pos: usize) -> Result<(Bound, DataType)> {
        match self.bind(e)? {
            (e, Ty::Is(t)) if t.is_number() => Ok((e, t)),
            (_, Ty::Unknown) => Err(sql_err_at("42725", format!("operator is not unique: {op} unknown"), pos)),
            (_, Ty::Numeric) => Err(no_numeric().or_at(pos)),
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
            _ => Err(no_numeric()),
        }
    }
}

pub fn output(e: Typed) -> Result<(Bound, DataType)> {
    match e.1 {
        Ty::Is(t) => Ok((e.0, t)),
        Ty::Unknown => Ok((coerce(e, DataType::Text)?.0, DataType::Text)),
        Ty::Numeric => Err(no_numeric()),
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
            let (a, b) = match (l.1, r.1) {
                (Ty::Is(a), Ty::Is(b)) if a.is_number() && b.is_number() => (a, b),
                (Ty::Numeric, t) | (t, Ty::Numeric) if !matches!(t, Ty::Is(t) if !t.is_number()) => {
                    return Err(no_numeric());
                }
                _ => return Err(missing()),
            };
            let t = match (a, b) {
                (DataType::Double, _) | (_, DataType::Double) if op == BinOp::Mod => return Err(missing()),
                (DataType::Double, _) | (_, DataType::Double) => DataType::Double,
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
                _ => float_math(*op, l.as_f64().unwrap_or(f64::NAN), r.as_f64().unwrap_or(f64::NAN))?,
            })
        }
    })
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
    let fold = |c: char| {
        let mut low = c.to_lowercase();
        match (ci, low.next(), low.next()) {
            (true, Some(l), None) => l,
            _ => c,
        }
    };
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
