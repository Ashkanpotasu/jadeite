//! Agregaty z `WITHIN GROUP (ORDER BY ...)` i `GROUPING(...)` (0.11.0, 23c).
//!
//! Zwykły agregat dostaje wartości w dowolnej kolejności. Te tutaj potrzebują wartości posortowanych: mediana to środkowa z nich
//! (`percentile_cont(0.5)`), a `rank(5) WITHIN GROUP (ORDER BY x)` mówi, które miejsce zajęłaby piątka, gdyby ją dołożyć do grupy.

use std::cmp::Ordering;

use super::array::Array;
use super::ast::{AggSpec, Expr, Name};
use super::collation::{Collation, Derivation};
use super::expand;
use super::expr::{self, AggKind, Aggregate, Binder, Bound, Ty, Typed, coerce, common_type};
use super::interval::IntervalFields;
use super::plan::SortKey;
use super::routine;
use super::run::compare_keys;
use super::types::{DataType, Value};
use crate::error::{Error, Result, no_match, sql_err};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OrderedSet {
    /// Percentyl liczony między dwiema sąsiednimi wartościami; `many` = tablica percentyli i tablica wyników.
    PercentileCont { many: bool },
    /// Pierwsza wartość, która obejmuje podaną część grupy. Typ wartości jest potrzebny do pustej tablicy wyników.
    PercentileDisc { many: bool, elem: DataType },
    /// Najczęstsza wartość.
    Mode,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
}

impl OrderedSet {
    /// Miejsce wiersza, którego w grupie nie ma („hipotetycznego”). Tylko tu liczą się też wiersze z NULL.
    pub fn is_hypothetical(self) -> bool {
        matches!(self, OrderedSet::Rank | OrderedSet::DenseRank | OrderedSet::PercentRank | OrderedSet::CumeDist)
    }
}

fn hypothetical(name: &str) -> Option<OrderedSet> {
    Some(match name {
        "rank" => OrderedSet::Rank,
        "dense_rank" => OrderedSet::DenseRank,
        "percent_rank" => OrderedSet::PercentRank,
        "cume_dist" => OrderedSet::CumeDist,
        _ => return None,
    })
}

/// Funkcja okna o tej nazwie nie ma argumentów, więc z argumentami to agregat, któremu brakuje `WITHIN GROUP`.
pub fn needs_within(name: &str, args: usize) -> bool {
    args > 0 && hypothetical(name).is_some()
}

/// Nazwa i liczba argumentów agregatu, gdyby zapisać go jak zwykłą funkcję.
pub fn has_arity(name: &str, args: usize) -> bool {
    matches!((name, args), ("percentile_cont" | "percentile_disc", 2) | ("mode", 1))
}

pub fn within_required(name: &str) -> Error {
    sql_err("42809", format!("WITHIN GROUP is required for ordered-set aggregate {name}"))
}

impl Binder<'_> {
    /// `f(argumenty) WITHIN GROUP (ORDER BY ...)`; `schema` tylko, gdy nie jest to schemat wbudowany.
    #[inline(never)]
    pub fn ordered_set(&self, schema: Option<&Name>, name: &str, args: &[Expr], spec: &AggSpec) -> Result<Typed> {
        let known = schema.is_none() && (hypothetical(name).is_some() || matches!(name, "percentile_cont" | "percentile_disc" | "mode"));
        if !known {
            // jak w PostgreSQL: wariant jest szukany z wszystkimi argumentami, także tymi z ORDER BY
            let all: Vec<Expr> = args.iter().cloned().chain(spec.order.iter().map(|o| o.expr.clone())).collect();
            let plain = Expr::Call { schema: schema.cloned(), name: name.to_string(), args: all, star: false, distinct: false, variadic: false, agg: None, pos: 0 };
            if let Some(e) = self.bind(&plain).err().filter(|e| e.sqlstate() == "42883") {
                return Err(e);
            }
            let msg = match schema.is_none() && expr::is_aggregate(name) {
                true => format!("{name} is not an ordered-set aggregate, so it cannot have WITHIN GROUP"),
                false => format!("WITHIN GROUP specified, but {name} is not an aggregate function"),
            };
            return Err(sql_err("42809", msg));
        }
        let list = self.aggregates.ok_or_else(|| sql_err("42803", "aggregate functions are not allowed here"))?;
        let inner = Binder { aggregates: None, windows: Err("42803"), srfs: Err(expand::IN_AGGREGATE), ..*self };
        let direct = inner.bind_all(args)?;
        let mut sorted = Vec::with_capacity(spec.order.len());
        for o in &spec.order {
            let (e, t, d) = inner.output_with_derivation(&o.expr)?;
            sorted.push((e, Ty::Is(t), d));
        }
        let filter = inner.aggregate_filter(Some(spec))?;
        inner.check_level(sorted.iter().map(|s| &s.0).chain(&filter))?;
        let shown: Vec<&str> = direct.iter().chain(&sorted).map(|a| a.1.name()).collect();
        let missing = || no_match(format!("function {name}({}) does not exist", shown.join(", ")));

        let (kind, direct, sorted, result, deriv) = match hypothetical(name) {
            Some(_) if direct.len() != sorted.len() => {
                let hint = format!(
                    "To use the hypothetical-set aggregate {name}, the number of hypothetical direct arguments (here {}) must match the number of ordering columns (here {}).",
                    direct.len(),
                    sorted.len()
                );
                return Err(sql_err("42883", format!("function {name}({}) does not exist", shown.join(", "))).with_hint(hint));
            }
            Some(kind) => {
                let (mut own, mut keys) = (Vec::new(), Vec::new());
                for (d, s) in direct.into_iter().zip(sorted) {
                    let (mut pair, t, deriv) = common_type(vec![d, s], "WITHIN GROUP")?;
                    keys.push((pair.remove(1), t, deriv));
                    own.push(pair.remove(0));
                }
                let result = if matches!(kind, OrderedSet::Rank | OrderedSet::DenseRank) { DataType::BigInt } else { DataType::Double };
                (kind, own, keys, result, Derivation::None)
            }
            None => {
                let mut sorted = sorted;
                let (Some((value, Ty::Is(ty), deriv)), true) = (sorted.pop(), sorted.is_empty()) else { return Err(missing()) };
                if name == "mode" {
                    if !direct.is_empty() {
                        return Err(missing());
                    }
                    (OrderedSet::Mode, Vec::new(), vec![(value, ty, deriv.clone())], ty.general(), deriv)
                } else {
                    let mut direct = direct;
                    let (Some(fraction), true) = (direct.pop(), direct.is_empty()) else { return Err(missing()) };
                    let many = matches!(fraction.1, Ty::Is(t) if t.storage_type().element().is_some());
                    let wanted = if many { DataType::Double.array_of() } else { DataType::Double };
                    if !routine::fits(&[wanted], std::slice::from_ref(&fraction)) {
                        return Err(missing());
                    }
                    let fraction = cast_to(fraction, wanted)?;
                    let (kind, value, ty, result, deriv) = if name == "percentile_disc" {
                        (OrderedSet::PercentileDisc { many, elem: ty.general() }, value, ty, ty.general(), deriv)
                    } else {
                        let interval = DataType::Interval(IntervalFields::All, None);
                        let value = (value, Ty::Is(ty), Derivation::None);
                        let to = [DataType::Double, interval].into_iter().find(|t| routine::fits(&[*t], std::slice::from_ref(&value)));
                        let Some(to) = to else { return Err(missing()) };
                        (OrderedSet::PercentileCont { many }, cast_to(value, to)?, to, to, Derivation::None)
                    };
                    let result = if many { result.array_of() } else { result };
                    (kind, vec![fraction], vec![(value, ty, deriv.clone())], result, deriv)
                }
            }
        };
        let mut order = Vec::with_capacity(sorted.len());
        for ((expr, ty, d), o) in sorted.into_iter().zip(&spec.order) {
            ty.require(true)?;
            order.push(SortKey { expr, desc: o.desc, nulls_first: o.nulls_first, collation: d.resolve("ORDER BY")? });
        }
        let kind = AggKind::OrderedSet(kind);
        let agg = Aggregate { kind, arg: None, arg2: None, distinct: false, filter, order, direct, collation: Collation::default(), deriv, user: None };
        Ok(expr::keep_aggregate(list, agg, result))
    }

    /// `GROUPING(a, b)`: bit na argument, 1 = wyrażenie nie należy do zestawu, z którego powstał wiersz.
    #[inline(never)]
    pub fn grouping(&self, args: &[Expr]) -> Result<Typed> {
        let list = self.aggregates.ok_or_else(|| sql_err("42803", "grouping operations are not allowed here"))?;
        if args.is_empty() {
            return Err(sql_err("42601", "GROUPING requires at least one argument"));
        }
        if args.len() > 31 {
            return Err(sql_err("54023", "GROUPING must have fewer than 32 arguments"));
        }
        let inner = Binder { aggregates: None, windows: Err("42803"), srfs: Err(expand::IN_AGGREGATE), ..*self };
        let mut order = Vec::with_capacity(args.len());
        for (expr, ..) in inner.bind_all(args)? {
            order.push(SortKey { expr, desc: false, nulls_first: false, collation: Collation::default() });
        }
        let agg = Aggregate {
            kind: AggKind::Grouping,
            arg: None,
            arg2: None,
            distinct: false,
            filter: None,
            order,
            direct: Vec::new(),
            collation: Collation::default(),
            deriv: Derivation::None,
            user: None,
        };
        Ok(expr::keep_aggregate(list, agg, DataType::Integer))
    }
}

fn cast_to(a: Typed, to: DataType) -> Result<Bound> {
    let (e, t, _) = coerce(a, to)?;
    Ok(if t == Ty::Is(to) { e } else { Bound::Cast { expr: Box::new(e), to, explicit: false } })
}

/// Wynik dla grupy: `rows` = wartości z ORDER BY, `direct` = argumenty z nawiasu.
pub fn finish(kind: OrderedSet, order: &[SortKey], mut rows: Vec<Vec<Value>>, direct: &[Value]) -> Result<Value> {
    if kind.is_hypothetical() {
        return Ok(place(kind, order, rows, direct));
    }
    // jak w PostgreSQL: jeden percentyl jest sprawdzany także dla pustej grupy, tablica dopiero przy liczeniu
    if let Some(p) = direct.first()
        && !matches!(p, Value::Array(_))
    {
        match fraction(p)? {
            None => return Ok(Value::Null),
            Some(_) if rows.is_empty() => return Ok(Value::Null),
            Some(_) => {}
        }
    }
    if rows.is_empty() {
        return Ok(Value::Null);
    }
    rows.sort_by(|a, b| compare_keys(order, a, b));
    if kind == OrderedSet::Mode {
        return Ok(most_frequent(order, rows));
    }
    let one = |p: &Value| -> Result<Value> {
        let Some(p) = fraction(p)? else { return Ok(Value::Null) };
        match kind {
            OrderedSet::PercentileDisc { .. } => {
                let n = (p * rows.len() as f64).ceil() as usize;
                Ok(rows[n.saturating_sub(1).min(rows.len() - 1)][0].clone())
            }
            _ => {
                let at = p * (rows.len() - 1) as f64;
                between(&rows[at.floor() as usize][0], &rows[at.ceil() as usize][0], at - at.floor())
            }
        }
    };
    match direct.first() {
        Some(Value::Array(ps)) => {
            let elem = match kind {
                OrderedSet::PercentileDisc { elem, .. } => elem,
                _ if matches!(rows[0][0], Value::Interval(_)) => DataType::Interval(IntervalFields::All, None),
                _ => DataType::Double,
            };
            let items = ps.elements().iter().map(one).collect::<Result<_>>()?;
            Ok(Value::Array(Box::new(Array::with_dims(elem, ps.dims().to_vec(), items)?)))
        }
        Some(p) => one(p),
        None => Ok(Value::Null),
    }
}

/// Percentyl od 0 do 1; NULL = `None`.
fn fraction(v: &Value) -> Result<Option<f64>> {
    match v.as_f64() {
        Some(p) if !(0.0..=1.0).contains(&p) => Err(sql_err("22003", format!("percentile value {v} is not between 0 and 1"))),
        p => Ok(p),
    }
}

/// Punkt leżący w `part` drogi od `low` do `high`.
fn between(low: &Value, high: &Value, part: f64) -> Result<Value> {
    if part == 0.0 {
        return Ok(low.clone());
    }
    Ok(match (low, high) {
        (Value::Interval(a), Value::Interval(b)) => Value::Interval(b.sub(a)?.mul(part)?.add(a)?),
        _ => {
            let (a, b) = (low.as_f64().unwrap_or(f64::NAN), high.as_f64().unwrap_or(f64::NAN));
            Value::Double(a + part * (b - a))
        }
    })
}

/// Najczęstsza wartość posortowanych wierszy; przy remisie pierwsza z nich.
fn most_frequent(order: &[SortKey], rows: Vec<Vec<Value>>) -> Value {
    let (mut best, mut most, mut start) = (0, 0, 0);
    for i in 1..=rows.len() {
        if i == rows.len() || compare_keys(order, &rows[start], &rows[i]) != Ordering::Equal {
            if i - start > most {
                (best, most) = (start, i - start);
            }
            start = i;
        }
    }
    rows.into_iter().nth(best).and_then(|mut r| r.pop()).unwrap_or(Value::Null)
}

/// Miejsce wiersza `own` wśród `rows`.
fn place(kind: OrderedSet, order: &[SortKey], mut rows: Vec<Vec<Value>>, own: &[Value]) -> Value {
    let total = rows.len();
    let equal = rows.iter().filter(|r| compare_keys(order, r, own) == Ordering::Equal).count();
    rows.retain(|r| compare_keys(order, r, own) == Ordering::Less);
    let before = rows.len();
    match kind {
        OrderedSet::Rank => Value::BigInt(before as i64 + 1),
        OrderedSet::PercentRank => Value::Double(if total == 0 { 0.0 } else { before as f64 / total as f64 }),
        OrderedSet::CumeDist => Value::Double((before + equal + 1) as f64 / (total + 1) as f64),
        _ => {
            rows.sort_by(|a, b| compare_keys(order, a, b));
            rows.dedup_by(|a, b| compare_keys(order, a, b) == Ordering::Equal);
            Value::BigInt(rows.len() as i64 + 1)
        }
    }
}
