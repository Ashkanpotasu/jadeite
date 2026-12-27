//! Operatory i funkcje zakresów (0.12.0, 24c): wiązanie typów jak w PostgreSQL (`anyrange`, `anymultirange`, `anyelement`)
//! i wykonanie. Działania liczy [`super::range`].

use super::array::Array;
use super::ast::BinOp;
use super::collation::{Collation, Derivation};
use super::expr::{Bound, Ty, Typed, coerce, no_operator};
use super::func::{Call, Scalar};
use super::range::{self, Multirange, Range, RangeKind, list};
use super::routine;
use super::types::{DataType, Value};
use super::zone;
use crate::error::{Error, Result, sql_err};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RangeFn {
    /// `int4range(dolny, górny [, '[)'])`; NULL w miejscu końca = bez ograniczenia.
    New(RangeKind),
    /// `int4multirange(zakres, ...)`.
    NewMulti(RangeKind),
    /// `int4multirange(VARIADIC tablica)`.
    NewMultiArray(RangeKind),
    Lower,
    Upper,
    IsEmpty,
    LowerInc,
    UpperInc,
    LowerInf,
    UpperInf,
    /// `unnest(wielozakres)`: jego zakresy jako tablica.
    ToArray,
    /// `range_merge(a, b)`.
    Merge,
    /// `range_merge(wielozakres)`.
    MergeMulti,
    /// `a @> b`; `a <@ b` jest wiązane jako `b @> a`.
    Contains,
    ContainsValue,
    Overlaps,
    /// `a << b`; `a >> b` jest wiązane jako `b << a`.
    Before,
    NotRight,
    NotLeft,
    Adjacent,
    Union,
    Intersect,
    Minus,
}

/// Rodzaj zakresu i czy to wielozakres.
fn kind_of(t: Ty) -> Option<(RangeKind, bool)> {
    match t {
        Ty::Is(t) => t.range_kind(),
        Ty::Unknown => None,
    }
}

/// Czy `name(args)` to funkcja z tego modułu? Nazwy bez zakresu w argumentach zostają dla innych (`lower(text)`, funkcje użytkownika).
pub fn handles(name: &str, args: &[Typed]) -> bool {
    match name {
        "lower" | "upper" | "isempty" | "lower_inc" | "upper_inc" | "lower_inf" | "upper_inf" | "range_merge" | "multirange" => args.iter().any(|a| kind_of(a.1).is_some()),
        _ => name.ends_with("range") && RangeKind::by_name(name).is_some(),
    }
}

/// `isempty('empty')`: nie wiadomo, czy literał jest zakresem, czy wielozakresem (42725, jak w PostgreSQL).
pub fn is_ambiguous(name: &str, args: &[Typed]) -> bool {
    matches!(name, "isempty" | "lower_inc" | "upper_inc" | "lower_inf" | "upper_inf") && matches!(args, [(_, Ty::Unknown, _)])
}

fn call(f: RangeFn, args: Vec<Bound>, t: DataType) -> Typed {
    let call = Call { f: Scalar::Range(f), args, collation: Collation::default(), stable: false };
    (Bound::Call(Box::new(call)), Ty::Is(t), Derivation::for_ty(Ty::Is(t)))
}

/// `None` = nie ma takiego wariantu.
#[inline(never)]
pub fn bind_call(name: &str, mut args: Vec<Typed>) -> Option<Result<Typed>> {
    if let Some((kind, multi)) = RangeKind::by_name(name) {
        // `int4range('[1,5)')`: jeden literał bez typu to rzutowanie, jak przy każdej nazwie typu w PostgreSQL
        if matches!(args[..], [(_, Ty::Unknown, _)]) {
            return Some(coerce(args.remove(0), if multi { DataType::Multirange(kind) } else { DataType::Range(kind) }));
        }
        return construct(kind, multi, false, args);
    }
    let (kind, multi) = args.iter().find_map(|a| kind_of(a.1))?;
    if name == "multirange" {
        return if multi || args.len() != 1 { None } else { new_multi(kind, args) };
    }
    let own = if multi { DataType::Multirange(kind) } else { DataType::Range(kind) };
    if name == "range_merge" && !multi && args.len() == 2 {
        let args = match args.into_iter().map(|a| coerce(a, own)).collect::<Result<Vec<_>>>() {
            Ok(args) if args.iter().all(|a| a.1 == Ty::Is(own)) => args.into_iter().map(|a| a.0).collect(),
            Ok(_) => return None,
            Err(e) => return Some(Err(e)),
        };
        return Some(Ok(call(RangeFn::Merge, args, own)));
    }
    if args.len() != 1 {
        return None;
    }
    let boolean = DataType::Boolean;
    let (f, t) = match name {
        "lower" => (RangeFn::Lower, kind.element()),
        "upper" => (RangeFn::Upper, kind.element()),
        "isempty" => (RangeFn::IsEmpty, boolean),
        "lower_inc" => (RangeFn::LowerInc, boolean),
        "upper_inc" => (RangeFn::UpperInc, boolean),
        "lower_inf" => (RangeFn::LowerInf, boolean),
        "upper_inf" => (RangeFn::UpperInf, boolean),
        _ if multi => (RangeFn::MergeMulti, DataType::Range(kind)),
        _ => return None,
    };
    Some(Ok(call(f, vec![args.remove(0).0], t)))
}

/// Konstruktor zakresu albo wielozakresu; `None` = nie ma wariantu z takimi argumentami.
pub fn construct(kind: RangeKind, multi: bool, variadic: bool, args: Vec<Typed>) -> Option<Result<Typed>> {
    match (multi, variadic) {
        (true, true) => new_multi_from_array(kind, args),
        (true, false) => new_multi(kind, args),
        (false, false) => new_range(kind, args),
        (false, true) => None,
    }
}

fn new_range(kind: RangeKind, args: Vec<Typed>) -> Option<Result<Typed>> {
    let element = kind.element().storage_type().general();
    let to = [element, element, DataType::Text];
    if !(2..=3).contains(&args.len()) || !routine::fits(&to, &args) {
        return None;
    }
    let mut out = Vec::with_capacity(args.len());
    for (a, to) in args.into_iter().zip(to) {
        out.push(match coerce(a, to) {
            Ok((e, Ty::Is(from), _)) if from.general() != to => {
                zone::depends_on_types(from, to);
                Bound::Cast { expr: Box::new(e), to, explicit: false }
            }
            Ok((e, ..)) => e,
            Err(e) => return Some(Err(e)),
        });
    }
    Some(Ok(call(RangeFn::New(kind), out, DataType::Range(kind))))
}

fn new_multi(kind: RangeKind, args: Vec<Typed>) -> Option<Result<Typed>> {
    let own = DataType::Range(kind);
    let mut out = Vec::with_capacity(args.len());
    for a in args {
        match coerce(a, own) {
            Ok((e, t, _)) if t == Ty::Is(own) => out.push(e),
            Ok(_) => return None,
            Err(e) => return Some(Err(e)),
        }
    }
    Some(Ok(call(RangeFn::NewMulti(kind), out, DataType::Multirange(kind))))
}

/// `int4multirange(VARIADIC tablica)`.
pub fn bind_variadic(name: &str, args: Vec<Typed>) -> Option<Result<Typed>> {
    let (kind, true) = RangeKind::by_name(name)? else { return None };
    new_multi_from_array(kind, args)
}

fn new_multi_from_array(kind: RangeKind, mut args: Vec<Typed>) -> Option<Result<Typed>> {
    if args.len() != 1 {
        return None;
    }
    let array = DataType::Range(kind).array_of();
    match coerce(args.remove(0), array) {
        Ok((e, t, _)) if t == Ty::Is(array) => Some(Ok(call(RangeFn::NewMultiArray(kind), vec![e], DataType::Multirange(kind)))),
        Ok(_) => None,
        Err(e) => Some(Err(e)),
    }
}

/// Czy operator dotyczy zakresów? Zwykłe porównania (`=`, `<`...) idą wspólną drogą.
pub fn handles_op(op: BinOp, l: Ty, r: Ty) -> bool {
    use BinOp::*;
    matches!(op, Overleft | Overright | Adjacent)
        || matches!(op, Contains | ContainedBy | TsAnd | ShiftLeft | ShiftRight | Add | Sub | Mul) && (kind_of(l).is_some() || kind_of(r).is_some())
}

/// `types` to typy sprzed zamiany domen na ich typy bazowe.
#[inline(never)]
pub fn bind_op(op: BinOp, l: Typed, r: Typed, types: (Ty, Ty)) -> Result<Typed> {
    let missing = || no_operator(op.symbol(), types.0, types.1);
    // literał bez typu ma typ drugiej strony, jak przy każdym operatorze w PostgreSQL
    let (l, r) = match (l.1, r.1) {
        (Ty::Is(t), Ty::Unknown) => (l, coerce(r, t)?),
        (Ty::Unknown, Ty::Is(t)) => (coerce(l, t)?, r),
        _ => (l, r),
    };
    let boolean = DataType::Boolean;
    let (a, b) = (kind_of(l.1), kind_of(r.1));
    // element po jednej stronie: typ musi być dokładnie ten, co w zakresie (`int8range @> 1` nie istnieje także w PostgreSQL). Element bywa sam
    // zakresem. Gdy końcem jest domena, liczba nie wystarczy, trzeba rzutowania: `posrange @> 7::pos`
    let element = |t: Ty, k: RangeKind| match (t, k.element()) {
        (Ty::Is(t), e @ DataType::Domain(_)) => t == e,
        (Ty::Is(t), e) => t.storage_type().general() == e.storage_type().general(),
        _ => false,
    };
    match (op, a, b) {
        (BinOp::Contains, Some((k, _)), _) if element(types.1, k) => return Ok(call(RangeFn::ContainsValue, vec![l.0, r.0], boolean)),
        (BinOp::ContainedBy, _, Some((k, _))) if element(types.0, k) => return Ok(call(RangeFn::ContainsValue, vec![r.0, l.0], boolean)),
        _ => {}
    }
    let (Some((ka, ma)), Some((kb, mb))) = (a, b) else { return Err(missing()) };
    if ka != kb {
        return Err(missing());
    }
    let (f, swap) = match op {
        BinOp::Contains => (RangeFn::Contains, false),
        BinOp::ContainedBy => (RangeFn::Contains, true),
        BinOp::TsAnd => (RangeFn::Overlaps, false),
        BinOp::ShiftLeft => (RangeFn::Before, false),
        BinOp::ShiftRight => (RangeFn::Before, true),
        BinOp::Overleft => (RangeFn::NotRight, false),
        BinOp::Overright => (RangeFn::NotLeft, false),
        BinOp::Adjacent => (RangeFn::Adjacent, false),
        _ if ma != mb => return Err(missing()),
        op => {
            let f = match op {
                BinOp::Add => RangeFn::Union,
                BinOp::Sub => RangeFn::Minus,
                _ => RangeFn::Intersect,
            };
            let t = if ma { DataType::Multirange(ka) } else { DataType::Range(ka) };
            return Ok(call(f, vec![l.0, r.0], t));
        }
    };
    let args = if swap { vec![r.0, l.0] } else { vec![l.0, r.0] };
    Ok(call(f, args, boolean))
}

/// Zakresy z wielozakresu jako tablica (dla `unnest`).
pub fn to_array(e: Bound, kind: RangeKind) -> Bound {
    call(RangeFn::ToArray, vec![e], DataType::Range(kind).array_of()).0
}

/// Czy końce należą do zakresu: `[]`, `[)`, `(]`, `()`.
fn flags(s: &str) -> Result<(bool, bool)> {
    let bad = || sql_err("42601", "invalid range bound flags").with_hint("Valid values are \"[]\", \"[)\", \"(]\", and \"()\".");
    match s {
        "[]" => Ok((true, true)),
        "[)" => Ok((true, false)),
        "(]" => Ok((false, true)),
        "()" => Ok((false, false)),
        _ => Err(bad()),
    }
}

fn new_value(kind: RangeKind, v: &mut [Value]) -> Result<Value> {
    let (lower_inc, upper_inc) = match v.get(2) {
        None => (true, false),
        Some(Value::Null) => return Err(sql_err("22000", "range constructor flags argument must not be null")),
        Some(f) => flags(f.as_str().unwrap_or_default())?,
    };
    let mut take = |i: usize| Some(std::mem::replace(&mut v[i], Value::Null)).filter(|v| !v.is_null());
    let (lower, upper) = (take(0), take(1));
    Range::new(kind, lower, upper, lower_inc, upper_inc).map(Value::from)
}

fn collect(kind: RangeKind, values: &[Value]) -> Result<Value> {
    let mut out = Vec::with_capacity(values.len());
    for v in values {
        match v {
            Value::Range(r) => out.push((**r).clone()),
            _ => return Err(sql_err("22004", "multirange values cannot contain null members")),
        }
    }
    Multirange::new(kind, out).map(Value::from)
}

fn first_or_empty(ranges: &[Range], kind: RangeKind) -> Range {
    match (ranges.first(), ranges.last()) {
        (Some(a), Some(b)) => a.merge(b),
        _ => Range::empty(kind),
    }
}

/// `a && b`
pub fn overlaps(a: Bound, b: Bound) -> Bound {
    call(RangeFn::Overlaps, vec![a, b], DataType::Boolean).0
}

pub fn eval(f: RangeFn, mut v: Vec<Value>) -> Result<Value> {
    match f {
        RangeFn::New(kind) => return new_value(kind, &mut v),
        RangeFn::NewMulti(kind) if v.len() != 1 => return collect(kind, &v),
        _ => {}
    }
    if v.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let a = list(&v[0]);
    let b = v.get(1).map_or(&[][..], list);
    let ends = |first: bool| if first { a.first() } else { a.last() };
    Ok(match f {
        RangeFn::New(_) => unreachable!("handled above"),
        RangeFn::NewMulti(kind) => collect(kind, &v)?,
        RangeFn::NewMultiArray(kind) => {
            let Value::Array(items) = &v[0] else { return Ok(Value::Null) };
            if items.dims().len() > 1 {
                return Err(sql_err("21000", "multiranges cannot be constructed from multidimensional arrays"));
            }
            collect(kind, items.elements())?
        }
        RangeFn::Lower => ends(true).and_then(Range::lower).cloned().unwrap_or(Value::Null),
        RangeFn::Upper => ends(false).and_then(Range::upper).cloned().unwrap_or(Value::Null),
        RangeFn::IsEmpty => Value::Boolean(a.is_empty()),
        RangeFn::LowerInc => Value::Boolean(ends(true).is_some_and(Range::lower_inclusive)),
        RangeFn::UpperInc => Value::Boolean(ends(false).is_some_and(Range::upper_inclusive)),
        RangeFn::LowerInf => Value::Boolean(ends(true).is_some_and(|r| r.lower().is_none())),
        RangeFn::UpperInf => Value::Boolean(ends(false).is_some_and(|r| r.upper().is_none())),
        RangeFn::ToArray => match &v[0] {
            Value::Multirange(m) => Array::new(DataType::Range(m.kind()), a.iter().cloned().map(Value::from).collect()).into(),
            _ => Value::Null,
        },
        RangeFn::MergeMulti => match &v[0] {
            Value::Multirange(m) => first_or_empty(a, m.kind()).into(),
            _ => Value::Null,
        },
        RangeFn::Contains => Value::Boolean(range::contains(a, b)),
        RangeFn::ContainsValue => Value::Boolean(range::contains_value(a, &v[1])),
        RangeFn::Overlaps => Value::Boolean(range::overlaps(a, b)),
        RangeFn::Before => Value::Boolean(range::before(a, b)),
        RangeFn::NotRight => Value::Boolean(range::not_right(a, b)),
        RangeFn::NotLeft => Value::Boolean(range::not_left(a, b)),
        RangeFn::Adjacent => Value::Boolean(range::adjacent(a, b)),
        RangeFn::Merge | RangeFn::Union | RangeFn::Intersect | RangeFn::Minus => combine(f, &v[0], &v[1])?,
    })
}

/// Działanie na dwóch zakresach albo dwóch wielozakresach (także agregat `range_intersect_agg`).
pub fn combine(f: RangeFn, a: &Value, b: &Value) -> Result<Value> {
    Ok(match (a, b) {
        (Value::Range(a), Value::Range(b)) => match f {
            RangeFn::Merge => a.merge(b),
            RangeFn::Union => a.union(b)?,
            RangeFn::Minus => a.minus(b)?,
            _ => a.intersect(b),
        }
        .into(),
        (Value::Multirange(a), Value::Multirange(b)) => match f {
            RangeFn::Union => a.union(b)?,
            RangeFn::Minus => a.minus(b)?,
            _ => a.intersect(b)?,
        }
        .into(),
        _ => return Err(Error::Corruption("range operation on other values".into())),
    })
}
