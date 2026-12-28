//! Wyrażenia, operatory i funkcje na tablicach (0.3.0):
//! - krok 1: `ARRAY[...]`, `a[i]`, `a[l:u]`, `x op ANY/ALL (tablica)`, `SET a[i] = v`;
//! - krok 2a: `||`, `@>`, `<@`, `&&`, `array_append/prepend/cat`, `array_length/lower/upper/ndims/dims`,
//!   `cardinality`, `array_position(s)`, `array_remove/replace`, `array_to_string`, `string_to_array`,
//!   `array_fill`, `trim_array`, `array_reverse`, `array_sort`, `array_shuffle`, `array_sample`.

use super::array::{self, Array};
use super::ast::BinOp;
use super::collation::{Collation, Derivation};
use super::exec::expected_type;
use super::expr::{Bound, Quantifier, Subqueries, Ty, Typed, coerce, common_type, comparable, eval, no_operator, output_with_derivation, quantified_with, typed};
use super::geofn;
use super::types::{DataType, Value, can_cast};
use crate::error::{Error, Result, no_match, sql_err};

/// Część indeksu jednego wymiaru: sam indeks albo wycinek z (ewentualnie pominiętymi) granicami.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Part {
    Index,
    Slice { lower: bool, upper: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ArrayFn {
    /// `ARRAY[...]`: elementy typu `elem`; `nested` = elementy są tablicami (wynik ma o wymiar więcej).
    Build { elem: DataType, nested: bool },
    /// `a[...]`: `args[0]` tablica, potem podane granice po kolei.
    Subscript(Vec<Part>),
    /// `h['k']`: `args` = [hstore, klucz].
    HstoreGet,
    /// `SET h['k'] = v`: `args` = [stare hstore, klucz, wartość].
    HstoreSet,
    /// `x op ANY/ALL (a)`: `args` = [x, a].
    Quantified { op: BinOp, all: bool },
    /// To samo dla operatora innego niż porównanie (`x LIKE ANY (a)`).
    QuantifiedTest(Quantifier),
    /// `SET a[...] = v`: `args` = [stara wartość, granice..., v]; `elem` = typ elementów nowej tablicy (gdy stara to NULL).
    Assign { parts: Vec<Part>, elem: DataType },
    /// `array_append(a, v)` / `a || v`
    Append(DataType),
    /// `array_prepend(v, a)` / `v || a`
    Prepend(DataType),
    /// `array_cat(a, b)` / `a || b`
    Cat,
    /// `a @> b` (`flip = false`) albo `a <@ b` (`flip = true`)
    Contains { flip: bool },
    /// `a && b`
    Overlaps,
    Ndims,
    Dims,
    Lower,
    Upper,
    Length,
    Cardinality,
    Position,
    Positions,
    /// `width_bucket(x, progi)`
    WidthBucket,
    Remove,
    Replace,
    ToString,
    FromString,
    Fill(DataType),
    Trim,
    Reverse,
    Sort,
    Shuffle,
    Sample,
    /// `enum_first(anyenum)`: pierwsza etykieta enuma (`55000` dla pustego).
    EnumFirst(u32),
    /// `enum_last(anyenum)`: ostatnia etykieta enuma (`55000` dla pustego).
    EnumLast(u32),
    /// `enum_range(anyenum)` / `enum_range(a, b)`: zwraca zakres etykiet enuma o tym `type_id`.
    EnumRange(u32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArrayCall {
    pub f: ArrayFn,
    pub args: Vec<Bound>,
    pub collation: Collation,
}

pub fn is_volatile(c: &ArrayCall) -> bool {
    matches!(c.f, ArrayFn::Shuffle | ArrayFn::Sample)
}

pub fn is_function(name: &str) -> bool {
    matches!(
        name,
        "array_append"
            | "array_prepend"
            | "array_cat"
            | "array_ndims"
            | "array_dims"
            | "array_lower"
            | "array_upper"
            | "array_length"
            | "cardinality"
            | "array_position"
            | "array_positions"
            | "width_bucket"
            | "array_remove"
            | "array_replace"
            | "array_to_string"
            | "string_to_array"
            | "array_fill"
            | "trim_array"
            | "array_reverse"
            | "array_sort"
            | "array_shuffle"
            | "array_sample"
    )
}

fn call_with(f: ArrayFn, args: Vec<Bound>, ty: DataType, collation: Collation, deriv: Derivation) -> Typed {
    let deriv = deriv.fit(ty);
    (Bound::Array(Box::new(ArrayCall { f, args, collation })), Ty::Is(ty), deriv)
}

fn call(f: ArrayFn, args: Vec<Bound>, ty: DataType) -> Typed {
    call_with(f, args, ty, Collation::default(), Derivation::for_ty(Ty::Is(ty)))
}

fn is_array(t: Ty) -> bool {
    matches!(t, Ty::Is(t) if t.is_array())
}

fn cast_if(e: Bound, from: DataType, to: DataType) -> Bound {
    if from.general() == to.general() {
        e
    } else {
        Bound::Cast { expr: Box::new(e), to, explicit: false }
    }
}

/// Wspólny typ elementów dla operacji `anycompatible*` (np. `int` + `bigint` → `bigint`).
fn compat_elem(a: DataType, b: DataType) -> Option<DataType> {
    let dummy = |t| typed(Bound::Agg(0), Ty::Is(t));
    common_type(vec![dummy(a.general()), dummy(b.general())], "array").ok().map(|(_, t, _)| t.general())
}

fn poly_unknown() -> Error {
    sql_err("42P18", "could not determine polymorphic type because input has type unknown")
}

/// Czy operator binarny dotyczy tablic (wywoływane przed JSON/FTS w `expr::binary`).
pub fn handles_op(op: BinOp, l: Ty, r: Ty) -> bool {
    matches!(op, BinOp::Concat | BinOp::Contains | BinOp::ContainedBy | BinOp::TsAnd) && (is_array(l) || is_array(r))
}

/// Operatory tablicowe: `||`, `@>`, `<@`, `&&`.
pub fn bind_op(op: BinOp, l: Typed, r: Typed) -> Result<Typed> {
    let types = (l.1, r.1);
    let missing = || no_operator(op.symbol(), types.0, types.1);
    match op {
        BinOp::Contains | BinOp::ContainedBy | BinOp::TsAnd => {
            let (l, r) = match (l.1, r.1) {
                (Ty::Is(a), Ty::Unknown) if a.is_array() => (l, coerce(r, a.general())?),
                (Ty::Unknown, Ty::Is(b)) if b.is_array() => (coerce(l, b.general())?, r),
                _ => (l, r),
            };
            let (Ty::Is(a), Ty::Is(b)) = (l.1, r.1) else { return Err(missing()) };
            let (Some(ea), Some(eb)) = (a.element(), b.element()) else { return Err(missing()) };
            if ea.general() != eb.general() && !(ea.is_string() && eb.is_string() && ea.folds_case() == eb.folds_case()) {
                return Err(missing());
            }
            ea.require(false)?;
            let coll = l.2.combine(&r.2)?.resolve(op.symbol())?;
            let f = match op {
                BinOp::Contains => ArrayFn::Contains { flip: false },
                BinOp::ContainedBy => ArrayFn::Contains { flip: true },
                _ => ArrayFn::Overlaps,
            };
            Ok(call_with(f, vec![l.0, r.0], DataType::Boolean, coll, Derivation::None))
        }
        BinOp::Concat => match (l.1, r.1) {
            // dwie tablice → array_cat (z dopasowaniem typów jak anycompatiblearray)
            (Ty::Is(a), Ty::Is(b)) if a.is_array() && b.is_array() => {
                let (ea, eb) = (a.element().unwrap(), b.element().unwrap());
                let elem = compat_elem(ea, eb).ok_or_else(missing)?;
                let arr_ty = elem.array_of();
                let d = l.2.combine(&r.2)?;
                Ok(call_with(ArrayFn::Cat, vec![cast_if(l.0, a, arr_ty), cast_if(r.0, b, arr_ty)], arr_ty, Collation::default(), d))
            }
            // tablica || unknown: jak w PostgreSQL zawsze `array_cat` (parsuje literał jako tablicę)
            (Ty::Is(a), Ty::Unknown) if a.is_array() => {
                let ea = a.element().unwrap().general();
                let r = coerce(r, a.general())?;
                let d = l.2.combine(&r.2)?;
                Ok(call_with(ArrayFn::Cat, vec![l.0, r.0], ea.array_of(), Collation::default(), d))
            }
            (Ty::Unknown, Ty::Is(b)) if b.is_array() => {
                let eb = b.element().unwrap().general();
                let l = coerce(l, b.general())?;
                let d = l.2.combine(&r.2)?;
                Ok(call_with(ArrayFn::Cat, vec![l.0, r.0], eb.array_of(), Collation::default(), d))
            }
            // tablica || skalar → array_append
            (Ty::Is(a), Ty::Is(b)) if a.is_array() => {
                let ea = a.element().unwrap();
                let elem = compat_elem(ea, b).ok_or_else(missing)?;
                let arr_ty = elem.array_of();
                let d = l.2.combine(&r.2)?;
                Ok(call_with(ArrayFn::Append(elem), vec![cast_if(l.0, a, arr_ty), cast_if(r.0, b, elem)], arr_ty, Collation::default(), d))
            }
            // skalar || tablica → array_prepend
            (Ty::Is(a), Ty::Is(b)) if b.is_array() => {
                let eb = b.element().unwrap();
                let elem = compat_elem(a, eb).ok_or_else(missing)?;
                let arr_ty = elem.array_of();
                let d = l.2.combine(&r.2)?;
                Ok(call_with(ArrayFn::Prepend(elem), vec![cast_if(l.0, a, elem), cast_if(r.0, b, arr_ty)], arr_ty, Collation::default(), d))
            }
            _ => Err(missing()),
        },
        _ => Err(missing()),
    }
}

/// Liczba całkowita `integer` (z niejawnym rzutowaniem mniejszych całkowitych).
fn int_arg(a: Typed) -> Result<Option<Bound>> {
    match coerce(a, DataType::Integer)? {
        (e, Ty::Is(DataType::Integer), _) => Ok(Some(e)),
        (e, Ty::Is(DataType::SmallInt), _) => Ok(Some(Bound::Cast { expr: Box::new(e), to: DataType::Integer, explicit: false })),
        _ => Ok(None),
    }
}

fn text_arg(a: Typed) -> Result<Option<(Bound, Derivation)>> {
    match output_with_derivation(a)? {
        (e, t, d) if t.is_string() => Ok(Some((e, d.into_text()))),
        _ => Ok(None),
    }
}

fn bool_arg(a: Typed) -> Result<Option<Bound>> {
    match coerce(a, DataType::Boolean)? {
        (e, Ty::Is(DataType::Boolean), _) => Ok(Some(e)),
        _ => Ok(None),
    }
}

/// Pierwszy argument musi być tablicą; `Ty::Unknown` → `42P18` (jak w PostgreSQL dla `anyarray`).
fn require_array(a: Typed, missing: &impl Fn() -> Error) -> Result<(Bound, DataType, Derivation)> {
    match a.1 {
        Ty::Is(t) if let Some(elem) = t.element() => Ok((a.0, elem.general(), a.2)),
        Ty::Unknown => Err(poly_unknown()),
        _ => Err(missing()),
    }
}

/// Dopasowanie `(tablica, element)` jak `anycompatiblearray` / `anycompatible`.
fn compat_array_elem(arr: Typed, elem: Typed, missing: &impl Fn() -> Error) -> Result<(Bound, Bound, DataType, Derivation)> {
    match (arr.1, elem.1) {
        (Ty::Unknown, Ty::Unknown) => Err(poly_unknown()),
        (Ty::Is(a), Ty::Unknown) if let Some(ea) = a.element() => {
            let ea = ea.general();
            let elem = coerce(elem, ea)?;
            let d = arr.2.combine(&elem.2)?;
            Ok((arr.0, elem.0, ea, d))
        }
        (Ty::Unknown, Ty::Is(b)) if !b.is_array() => {
            let b = b.general();
            let arr = coerce(arr, b.array_of())?;
            let d = arr.2.combine(&elem.2)?;
            Ok((arr.0, elem.0, b, d))
        }
        (Ty::Is(a), Ty::Is(b)) if let Some(ea) = a.element() && !b.is_array() => {
            let t = compat_elem(ea, b).ok_or_else(missing)?;
            let d = arr.2.combine(&elem.2)?;
            Ok((cast_if(arr.0, a, t.array_of()), cast_if(elem.0, b, t), t, d))
        }
        _ => Err(missing()),
    }
}

/// Wiązanie wywołania funkcji tablicowej.
pub fn bind_call(name: &str, mut args: Vec<Typed>) -> Result<Typed> {
    let types: Vec<_> = args.iter().map(|a| a.1.name()).collect();
    let missing_msg = format!("function {name}({}) does not exist", types.join(", "));
    let missing = || no_match(missing_msg.clone());
    let n = args.len();
    match (name, n) {
        ("array_append", 2) => {
            let (a, v, elem, d) = compat_array_elem(args.remove(0), args.remove(0), &missing)?;
            Ok(call_with(ArrayFn::Append(elem), vec![a, v], elem.array_of(), Collation::default(), d))
        }
        ("array_prepend", 2) => {
            let v = args.remove(0);
            let a = args.remove(0);
            let (a, v, elem, d) = compat_array_elem(a, v, &missing)?;
            Ok(call_with(ArrayFn::Prepend(elem), vec![v, a], elem.array_of(), Collation::default(), d))
        }
        ("array_cat", 2) => {
            let (l, r) = (args.remove(0), args.remove(0));
            let d = l.2.combine(&r.2)?;
            let (l, r, elem) = match (l.1, r.1) {
                (Ty::Unknown, Ty::Unknown) => return Err(poly_unknown()),
                (Ty::Is(a), Ty::Unknown) if let Some(ea) = a.element() => (l.0, coerce(r, a.general())?.0, ea.general()),
                (Ty::Unknown, Ty::Is(b)) if let Some(eb) = b.element() => (coerce(l, b.general())?.0, r.0, eb.general()),
                (Ty::Is(a), Ty::Is(b)) if let (Some(ea), Some(eb)) = (a.element(), b.element()) => {
                    let t = compat_elem(ea, eb).ok_or_else(missing)?;
                    let arr = t.array_of();
                    (cast_if(l.0, a, arr), cast_if(r.0, b, arr), t)
                }
                _ => return Err(missing()),
            };
            Ok(call_with(ArrayFn::Cat, vec![l, r], elem.array_of(), Collation::default(), d))
        }
        ("array_ndims" | "array_dims" | "cardinality", 1) => {
            let (a, _, _) = require_array(args.remove(0), &missing)?;
            let (f, ty) = match name {
                "array_ndims" => (ArrayFn::Ndims, DataType::Integer),
                "array_dims" => (ArrayFn::Dims, DataType::Text),
                _ => (ArrayFn::Cardinality, DataType::Integer),
            };
            Ok(call(f, vec![a], ty))
        }
        ("array_lower" | "array_upper" | "array_length", 2) => {
            let (a, _, _) = require_array(args.remove(0), &missing)?;
            let dim = int_arg(args.remove(0))?.ok_or_else(missing)?;
            let f = match name {
                "array_lower" => ArrayFn::Lower,
                "array_upper" => ArrayFn::Upper,
                _ => ArrayFn::Length,
            };
            Ok(call(f, vec![a, dim], DataType::Integer))
        }
        ("array_position", 2 | 3) => {
            let start = if n == 3 { Some(int_arg(args.pop().unwrap())?.ok_or_else(missing)?) } else { None };
            let (a, v, elem, d) = compat_array_elem(args.remove(0), args.remove(0), &missing)?;
            elem.require(false)?;
            let coll = d.resolve(name)?;
            let mut out = vec![a, v];
            if let Some(s) = start {
                out.push(s);
            }
            Ok(call_with(ArrayFn::Position, out, DataType::Integer, coll, Derivation::None))
        }
        ("array_positions", 2) => {
            let (a, v, elem, d) = compat_array_elem(args.remove(0), args.remove(0), &missing)?;
            elem.require(false)?;
            let coll = d.resolve(name)?;
            Ok(call_with(ArrayFn::Positions, vec![a, v], DataType::Integer.array_of(), coll, Derivation::None))
        }
        ("width_bucket", 2) => {
            let x = args.remove(0);
            let (a, x, elem, d) = compat_array_elem(args.remove(0), x, &missing)?;
            elem.require(true)?;
            let coll = d.resolve(name)?;
            Ok(call_with(ArrayFn::WidthBucket, vec![a, x], DataType::Integer, coll, Derivation::None))
        }
        ("array_remove", 2) => {
            let (a, v, elem, d) = compat_array_elem(args.remove(0), args.remove(0), &missing)?;
            elem.require(false)?;
            let coll = d.resolve(name)?;
            Ok(call_with(ArrayFn::Remove, vec![a, v], elem.array_of(), coll, d))
        }
        ("array_replace", 3) => {
            let arr = args.remove(0);
            let old = args.remove(0);
            let new = args.remove(0);
            let elem_ty = |t: Ty| match t {
                Ty::Is(t) => Some(t.element().unwrap_or(t).general()),
                Ty::Unknown => None,
            };
            if matches!(arr.1, Ty::Is(t) if !t.is_array())
                || matches!(old.1, Ty::Is(t) if t.is_array())
                || matches!(new.1, Ty::Is(t) if t.is_array())
            {
                return Err(missing());
            }
            let known: Vec<DataType> = [arr.1, old.1, new.1].into_iter().filter_map(elem_ty).collect();
            if known.is_empty() {
                return Err(poly_unknown());
            }
            let dummy: Vec<Typed> = known.into_iter().map(|t| typed(Bound::Agg(0), Ty::Is(t))).collect();
            let (_, elem, _) = common_type(dummy, "array_replace").map_err(|_| missing())?;
            let elem = elem.general();
            elem.require(false)?;
            let arr_ty = elem.array_of();
            let a = match arr.1 {
                Ty::Unknown => coerce(arr, arr_ty)?,
                Ty::Is(t) => (cast_if(arr.0, t, arr_ty), Ty::Is(arr_ty), arr.2),
            };
            let o = match old.1 {
                Ty::Unknown => coerce(old, elem)?,
                Ty::Is(t) => (cast_if(old.0, t, elem), Ty::Is(elem), old.2),
            };
            let nw = match new.1 {
                Ty::Unknown => coerce(new, elem)?,
                Ty::Is(t) => (cast_if(new.0, t, elem), Ty::Is(elem), new.2),
            };
            let d = Derivation::combine_all([&a.2, &o.2, &nw.2])?;
            let coll = d.resolve(name)?;
            Ok(call_with(ArrayFn::Replace, vec![a.0, o.0, nw.0], arr_ty, coll, d))
        }
        ("array_to_string", 2 | 3) => {
            // elementy `timestamptz` zapisuje w strefie sesji
            if let Ty::Is(t) = args[0].1 {
                super::zone::depends_on_types(t, DataType::Text);
            }
            let (a, _, _) = require_array(args.remove(0), &missing)?;
            let mut out = vec![a];
            for arg in args {
                out.push(text_arg(arg)?.ok_or_else(missing)?.0);
            }
            Ok(call(ArrayFn::ToString, out, DataType::Text))
        }
        ("string_to_array", 2 | 3) => {
            let mut out = Vec::with_capacity(n);
            let mut d = Derivation::None;
            for arg in args {
                let (b, ad) = text_arg(arg)?.ok_or_else(missing)?;
                d = d.combine(&ad)?;
                out.push(b);
            }
            let coll = d.resolve(name)?;
            Ok(call_with(ArrayFn::FromString, out, DataType::Text.array_of(), coll, d))
        }
        ("array_fill", 2 | 3) => {
            let val = args.remove(0);
            let elem = match val.1 {
                Ty::Is(t) if !t.is_array() => t.general(),
                Ty::Unknown => return Err(poly_unknown()),
                _ => return Err(missing()),
            };
            let int_arr = DataType::Integer.array_of();
            let mut out = vec![val.0];
            for arg in args {
                let coerced = coerce(arg, int_arr)?;
                match coerced.1 {
                    Ty::Is(t) if t.element() == Some(DataType::Integer) => out.push(coerced.0),
                    Ty::Is(t) if t.element() == Some(DataType::SmallInt) => {
                        out.push(Bound::Cast { expr: Box::new(coerced.0), to: int_arr, explicit: false });
                    }
                    _ => return Err(missing()),
                }
            }
            Ok(call_with(ArrayFn::Fill(elem), out, elem.array_of(), Collation::default(), val.2))
        }
        ("trim_array" | "array_sample", 2) => {
            let (a, elem, d) = require_array(args.remove(0), &missing)?;
            let k = int_arg(args.remove(0))?.ok_or_else(missing)?;
            let f = if name == "trim_array" { ArrayFn::Trim } else { ArrayFn::Sample };
            Ok(call_with(f, vec![a, k], elem.array_of(), Collation::default(), d))
        }
        ("array_reverse" | "array_shuffle", 1) => {
            let (a, elem, d) = require_array(args.remove(0), &missing)?;
            let f = if name == "array_reverse" { ArrayFn::Reverse } else { ArrayFn::Shuffle };
            Ok(call_with(f, vec![a], elem.array_of(), Collation::default(), d))
        }
        ("array_sort", 1..=3) => {
            let (a, elem, d) = require_array(args.remove(0), &missing)?;
            elem.require(true)?;
            let coll = d.resolve(name)?;
            let mut out = vec![a];
            for arg in args {
                out.push(bool_arg(arg)?.ok_or_else(missing)?);
            }
            Ok(call_with(ArrayFn::Sort, out, elem.array_of(), coll, d))
        }
        _ => Err(missing()),
    }
}

/// `ARRAY[...]` z elementami już związanymi. `nested` = elementy to tablice (z zagnieżdżonego `[...]` albo typu tablicowego).
pub fn build(items: Vec<Bound>, elem: DataType, nested: bool) -> Typed {
    let elem = elem.element().unwrap_or(elem);
    call(ArrayFn::Build { elem, nested }, items, elem.array_of())
}

/// Indeks tablicy: liczba całkowita (inne liczby przez rzutowanie przy przypisaniu, jak w PostgreSQL).
pub fn subscript_index(e: Typed, assignment: bool) -> Result<Bound> {
    match coerce(e, DataType::Integer)? {
        (e, Ty::Is(DataType::Integer), _) => Ok(e),
        (e, Ty::Is(t), _) if can_cast(t, DataType::Integer, false) => {
            Ok(Bound::Cast { expr: Box::new(e), to: DataType::Integer, explicit: false })
        }
        (_, t, _) => {
            let what = if assignment { "array subscript in assignment" } else { "array subscript" };
            Err(sql_err("42804", format!("{what} must have type integer")).with_hint(format!("found type {}", t.name())))
        }
    }
}

fn not_array(t: Ty) -> Error {
    sql_err("42804", format!("cannot subscript type {} because it does not support subscripting", t.name()))
}

/// `h['k']`.
pub fn hstore_get(h: Bound, key: Bound) -> Typed {
    call_with(ArrayFn::HstoreGet, vec![h, key], DataType::Text, Collation::default(), Derivation::None)
}

/// `SET h['k'] = v`.
pub fn hstore_set(old: Bound, key: Bound, value: Bound, ty: DataType) -> Typed {
    call_with(ArrayFn::HstoreSet, vec![old, key, value], ty, Collation::default(), Derivation::None)
}

/// `a[...]`; `bounds` = podane granice (już jako liczby całkowite) w kolejności `parts`.
pub fn subscript(array: Typed, parts: Vec<Part>, bounds: Vec<Bound>) -> Result<Typed> {
    let Ty::Is(t) = array.1 else { return Err(not_array(array.1)) };
    if let DataType::Geo(k) = t.storage_type() {
        return geofn::subscript(array.0, k, parts, bounds);
    }
    let Some(elem) = t.element() else { return Err(not_array(array.1)) };
    let slice = parts.iter().any(|p| matches!(p, Part::Slice { .. }));
    let ty = if slice { t } else { elem };
    let mut args = vec![array.0];
    args.extend(bounds);
    Ok(call_with(ArrayFn::Subscript(parts), args, ty, Collation::default(), array.2))
}

type Operation<'a> = &'a dyn Fn(Typed, Typed) -> Result<Typed>;

/// `x op ANY/ALL (a)`. `standard` = zwykły operator wbudowany; inny liczy tylko `operate`.
pub fn quantify(standard: Option<BinOp>, operate: Operation, all: bool, left: Typed, right: Typed) -> Result<Typed> {
    let element = if let Ty::Is(t) = right.1 { t.element().map_or(Ty::Unknown, Ty::Is) } else { Ty::Unknown };
    let Some(op) = standard.filter(|op| op.compares() && !geofn::handles_op(*op, left.1, element)) else { return quantify_test(operate, all, left, right) };
    let right = match (left.1, right.1) {
        (Ty::Is(t), Ty::Unknown) => coerce(right, t.general().array_of())?,
        (Ty::Unknown, Ty::Unknown) => coerce(right, DataType::Text.array_of())?,
        _ => right,
    };
    let Ty::Is(t) = right.1 else { unreachable!("coerce gives every literal a type") };
    let Some(elem) = t.element() else {
        return Err(sql_err("42809", "op ANY/ALL (array) requires array on right side"));
    };
    // sama zgodność typów (jak przy podzapytaniu); elementy poznamy przy wykonaniu
    let (l, r_elem) = comparable(op.symbol(), left, (Bound::Agg(0), Ty::Is(elem), right.2.clone()))?;
    let coll = l.2.combine(&r_elem.2)?.resolve(op.symbol())?;
    Ok(call_with(ArrayFn::Quantified { op, all }, vec![l.0, right.0], DataType::Boolean, coll, Derivation::None))
}

/// `x op ANY/ALL (a)` dla operatora innego niż porównanie. Literał bez typu dostaje typ, którego spodziewa się operator.
fn quantify_test(op: Operation, all: bool, left: Typed, right: Typed) -> Result<Typed> {
    let right = match (left.1, right.1) {
        (l, Ty::Unknown) => {
            let known = (Bound::Column(0), l, left.2.clone());
            let elem = if l == Ty::Unknown { None } else { expected_type(|r| op(known, r))? };
            coerce(right, elem.unwrap_or(DataType::Text).general().array_of())?
        }
        _ => right,
    };
    let Some(elem) = (if let Ty::Is(t) = right.1 { t.element() } else { None }) else {
        return Err(sql_err("42809", "op ANY/ALL (array) requires array on right side"));
    };
    let (test, left) = Quantifier::new(op, all, left, elem, right.2, true)?;
    Ok(call_with(ArrayFn::QuantifiedTest(test), vec![left, right.0], DataType::Boolean, Collation::default(), Derivation::None))
}

/// `SET kolumna[...] = wartość` – `value` już dopasowana do typu elementu (indeks) albo tablicy (wycinek).
pub fn assign(old: Bound, parts: Vec<Part>, bounds: Vec<Bound>, value: Bound, ty: DataType) -> Result<Typed> {
    if let DataType::Geo(k) = ty.storage_type() {
        return geofn::assign(old, k, &parts, bounds, value);
    }
    let mut args = vec![old];
    args.extend(bounds);
    args.push(value);
    let elem = ty.element().unwrap_or(ty);
    Ok(call(ArrayFn::Assign { parts, elem }, args, ty))
}

// ---------------------------------------------------------------- wykonanie

fn as_array(v: Value) -> Result<Option<Array>> {
    match v {
        Value::Null => Ok(None),
        Value::Array(a) => Ok(Some(*a)),
        _ => Err(Error::Corruption("array argument expected".into())),
    }
}

fn as_i32(v: &Value) -> Option<i32> {
    v.as_i64().and_then(|n| i32::try_from(n).ok())
}

fn as_str(v: &Value) -> Option<&str> {
    v.as_str()
}

/// Granice wycinka; `None` = któraś podana granica to NULL.
fn slice_bounds(parts: &[Part], values: &mut impl Iterator<Item = Value>) -> Option<Vec<(Option<i64>, Option<i64>)>> {
    let mut out = Vec::with_capacity(parts.len());
    let mut null = false;
    let mut next = |present: bool| -> Option<i64> {
        if !present {
            return None;
        }
        let v = values.next().unwrap_or(Value::Null);
        null |= v.is_null();
        v.as_i64()
    };
    for p in parts {
        out.push(match *p {
            // w wycinku sam indeks `i` znaczy `1:i`
            Part::Index => (Some(1), next(true)),
            Part::Slice { lower, upper } => (next(lower), next(upper)),
        });
    }
    (!null).then_some(out)
}

pub fn eval_array(c: &ArrayCall, row: &[Value], cx: Subqueries) -> Result<Value> {
    let mut a = Vec::with_capacity(c.args.len());
    for e in &c.args {
        a.push(eval(e, row, cx)?.into_owned());
    }
    match &c.f {
        ArrayFn::Build { elem, nested: false } => Ok(Array::new(*elem, a).into()),
        ArrayFn::Build { elem, nested: true } => {
            let parts = a.into_iter().map(as_array).collect::<Result<Vec<_>>>()?;
            Ok(array::stack(*elem, parts, false)?.into())
        }
        ArrayFn::Quantified { op, all } => {
            let mut a = a.into_iter();
            let (left, right) = (a.next().unwrap_or(Value::Null), as_array(a.next().unwrap_or(Value::Null))?);
            Ok(match right {
                None => Value::Null,
                Some(r) => quantified_with(&c.collation, &left, *op, *all, r.elements().iter()),
            })
        }
        ArrayFn::QuantifiedTest(q) => {
            let mut a = a.into_iter();
            let (left, right) = (a.next().unwrap_or(Value::Null), as_array(a.next().unwrap_or(Value::Null))?);
            right.map_or(Ok(Value::Null), |r| q.eval(left, r.elements().iter(), cx))
        }
        ArrayFn::HstoreGet => {
            let mut a = a.into_iter();
            let (h, key) = (a.next().unwrap_or(Value::Null), a.next().unwrap_or(Value::Null));
            let (Value::Hstore(h), Some(key)) = (h, key.as_str()) else { return Ok(Value::Null) };
            Ok(h.get(key).flatten().map_or(Value::Null, |s| Value::Text(s.to_string())))
        }
        ArrayFn::HstoreSet => {
            let mut a = a.into_iter();
            let (old, key, val) = (a.next().unwrap_or(Value::Null), a.next().unwrap_or(Value::Null), a.next().unwrap_or(Value::Null));
            let Some(key) = key.as_str().map(str::to_string) else {
                return Err(sql_err("22004", "hstore subscript in assignment must not be null"));
            };
            let val = if val.is_null() { None } else { Some(val.as_str().unwrap_or_default().to_string()) };
            let h = match old {
                Value::Hstore(h) => h.set_key(key, val)?,
                _ => super::hstore::Hstore::from_single(key, val)?,
            };
            Ok(Value::from(h))
        }
        ArrayFn::Subscript(parts) => {
            let mut a = a.into_iter();
            let Some(array) = as_array(a.next().unwrap_or(Value::Null))? else { return Ok(Value::Null) };
            if parts.iter().all(|p| *p == Part::Index) {
                let mut index = Vec::with_capacity(parts.len());
                for v in a {
                    let Some(i) = v.as_i64() else { return Ok(Value::Null) };
                    index.push(i);
                }
                return Ok(array.get(&index).cloned().unwrap_or(Value::Null));
            }
            Ok(match slice_bounds(parts, &mut a) {
                Some(bounds) => array.slice(&bounds).into(),
                None => Value::Null,
            })
        }
        ArrayFn::Assign { parts, elem } => {
            let value = a.pop().unwrap_or(Value::Null);
            let mut a = a.into_iter();
            let old = as_array(a.next().unwrap_or(Value::Null))?;
            let null = || sql_err("22004", "array subscript in assignment must not be null");
            if parts.iter().all(|p| *p == Part::Index) {
                let mut array = old.unwrap_or_else(|| Array::empty(*elem));
                let mut index = Vec::with_capacity(parts.len());
                for v in a {
                    index.push(v.as_i64().ok_or_else(null)?);
                }
                array.set(&index, value)?;
                return Ok(array.into());
            }
            let bounds = slice_bounds(parts, &mut a).ok_or_else(null)?;
            // NULL w miejsce wycinka nic nie zmienia (także gdy stara wartość to NULL, jak w PostgreSQL)
            let Some(source) = as_array(value)? else {
                return Ok(old.map_or(Value::Null, Value::from));
            };
            let mut array = old.unwrap_or_else(|| Array::empty(*elem));
            array.set_slice(&bounds, &source)?;
            Ok(array.into())
        }
        ArrayFn::Append(elem) => {
            let v = a.pop().unwrap_or(Value::Null);
            let arr = as_array(a.pop().unwrap_or(Value::Null))?.unwrap_or_else(|| Array::empty(*elem));
            Ok(arr.append(v)?.into())
        }
        ArrayFn::Prepend(elem) => {
            let arr = as_array(a.pop().unwrap_or(Value::Null))?.unwrap_or_else(|| Array::empty(*elem));
            let v = a.pop().unwrap_or(Value::Null);
            Ok(arr.prepend(v)?.into())
        }
        ArrayFn::Cat => {
            let right = as_array(a.pop().unwrap_or(Value::Null))?;
            let left = as_array(a.pop().unwrap_or(Value::Null))?;
            Ok(match (left, right) {
                (None, None) => Value::Null,
                (Some(x), None) | (None, Some(x)) => x.into(),
                (Some(l), Some(r)) => l.cat(&r)?.into(),
            })
        }
        ArrayFn::Contains { flip } => {
            let right = as_array(a.pop().unwrap_or(Value::Null))?;
            let left = as_array(a.pop().unwrap_or(Value::Null))?;
            Ok(match (left, right) {
                (Some(l), Some(r)) => Value::Boolean(if *flip { r.contains_with(&l, &c.collation) } else { l.contains_with(&r, &c.collation) }),
                _ => Value::Null,
            })
        }
        ArrayFn::Overlaps => {
            let right = as_array(a.pop().unwrap_or(Value::Null))?;
            let left = as_array(a.pop().unwrap_or(Value::Null))?;
            Ok(match (left, right) {
                (Some(l), Some(r)) => Value::Boolean(l.overlaps_with(&r, &c.collation)),
                _ => Value::Null,
            })
        }
        ArrayFn::Ndims => Ok(match as_array(a.pop().unwrap_or(Value::Null))? {
            Some(arr) => arr.ndims().map_or(Value::Null, Value::Integer),
            None => Value::Null,
        }),
        ArrayFn::Dims => Ok(match as_array(a.pop().unwrap_or(Value::Null))? {
            Some(arr) => arr.dims_text().map_or(Value::Null, Value::Text),
            None => Value::Null,
        }),
        ArrayFn::Cardinality => Ok(match as_array(a.pop().unwrap_or(Value::Null))? {
            Some(arr) => Value::Integer(arr.cardinality()),
            None => Value::Null,
        }),
        ArrayFn::Lower | ArrayFn::Upper | ArrayFn::Length => {
            let dim = as_i32(&a[1]);
            let arr = as_array(a.remove(0))?;
            Ok(match (arr, dim) {
                (Some(arr), Some(d)) => {
                    let r = match c.f {
                        ArrayFn::Lower => arr.lower(d),
                        ArrayFn::Upper => arr.upper(d),
                        _ => arr.length(d),
                    };
                    r.map_or(Value::Null, Value::Integer)
                }
                _ => Value::Null,
            })
        }
        ArrayFn::Position => {
            let Some(arr) = as_array(a.remove(0))? else { return Ok(Value::Null) };
            let needle = a.remove(0);
            let start = if !a.is_empty() {
                let s = as_i32(&a[0]).ok_or_else(|| sql_err("22004", "initial position must not be null"))?;
                Some(s)
            } else {
                None
            };
            Ok(arr.position_with(&needle, start, &c.collation)?.map_or(Value::Null, Value::Integer))
        }
        ArrayFn::Positions => {
            let needle = a.pop().unwrap_or(Value::Null);
            let Some(arr) = as_array(a.pop().unwrap_or(Value::Null))? else { return Ok(Value::Null) };
            Ok(arr.positions_with(&needle, &c.collation)?.into())
        }
        ArrayFn::WidthBucket => {
            let x = a.pop().unwrap_or(Value::Null);
            let Some(arr) = as_array(a.pop().unwrap_or(Value::Null))? else { return Ok(Value::Null) };
            Ok(if x.is_null() { Value::Null } else { Value::Integer(arr.width_bucket_with(&x, &c.collation)?) })
        }
        ArrayFn::Remove => {
            let needle = a.pop().unwrap_or(Value::Null);
            let Some(arr) = as_array(a.pop().unwrap_or(Value::Null))? else { return Ok(Value::Null) };
            Ok(arr.remove_with(&needle, &c.collation)?.into())
        }
        ArrayFn::Replace => {
            let new = a.pop().unwrap_or(Value::Null);
            let old = a.pop().unwrap_or(Value::Null);
            let Some(arr) = as_array(a.pop().unwrap_or(Value::Null))? else { return Ok(Value::Null) };
            Ok(arr.replace_with(&old, &new, &c.collation).into())
        }
        ArrayFn::ToString => {
            let null_str = a.get(2).and_then(as_str).map(str::to_string);
            let Some(delim) = as_str(&a[1]).map(str::to_string) else { return Ok(Value::Null) };
            let Some(arr) = as_array(a.remove(0))? else { return Ok(Value::Null) };
            Ok(Value::Text(arr.to_string_with(&delim, null_str.as_deref())))
        }
        ArrayFn::FromString => {
            let Some(s) = as_str(&a[0]) else { return Ok(Value::Null) };
            let delim = as_str(&a[1]);
            let null_str = a.get(2).and_then(as_str);
            Ok(Array::from_string_with(s, delim, null_str, &c.collation)?.into())
        }
        ArrayFn::Fill(elem) => {
            let null_err = || sql_err("22004", "dimension array or low bound array cannot be null");
            let lowers = if a.len() == 3 {
                Some(as_array(a.pop().unwrap_or(Value::Null))?.ok_or_else(null_err)?)
            } else {
                None
            };
            let dims = as_array(a.pop().unwrap_or(Value::Null))?.ok_or_else(null_err)?;
            let val = a.pop().unwrap_or(Value::Null);
            Ok(Array::fill(*elem, val, &dims, lowers.as_ref())?.into())
        }
        ArrayFn::Trim => {
            let Some(n) = as_i32(&a[1]) else { return Ok(Value::Null) };
            let Some(arr) = as_array(a.remove(0))? else { return Ok(Value::Null) };
            Ok(arr.trim(n)?.into())
        }
        ArrayFn::Reverse => {
            let Some(arr) = as_array(a.pop().unwrap_or(Value::Null))? else { return Ok(Value::Null) };
            Ok(arr.reverse().into())
        }
        ArrayFn::Sort => {
            let desc = a.get(1).and_then(Value::as_bool).unwrap_or(false);
            let nulls_first = a.get(2).and_then(Value::as_bool).unwrap_or(desc);
            let Some(arr) = as_array(a.remove(0))? else { return Ok(Value::Null) };
            Ok(arr.sort_with(desc, nulls_first, &c.collation).into())
        }
        ArrayFn::Shuffle => {
            let Some(arr) = as_array(a.pop().unwrap_or(Value::Null))? else { return Ok(Value::Null) };
            Ok(arr.shuffle()?.into())
        }
        ArrayFn::Sample => {
            let Some(n) = as_i32(&a[1]) else { return Ok(Value::Null) };
            let Some(arr) = as_array(a.remove(0))? else { return Ok(Value::Null) };
            Ok(arr.sample(n)?.into())
        }
        ArrayFn::EnumFirst(id) | ArrayFn::EnumLast(id) => {
            let Some(def) = super::enum_type::get(*id) else {
                return Err(sql_err("42704", format!("type with id {id} does not exist")));
            };
            let label = if matches!(c.f, ArrayFn::EnumFirst(_)) { def.labels.first() } else { def.labels.last() };
            let Some(label) = label else {
                return Err(sql_err("55000", format!("enum {} contains no values", def.display_name())));
            };
            Ok(Value::Enum(std::sync::Arc::clone(label)))
        }
        ArrayFn::EnumRange(id) => {
            let Some(def) = super::enum_type::get(*id) else {
                return Err(sql_err("42704", format!("type with id {id} does not exist")));
            };
            if a.len() == 1 {
                let items: Vec<Value> = def.labels.iter().map(|l| Value::Enum(std::sync::Arc::clone(l))).collect();
                return Ok(Array::new(DataType::Enum(*id), items).into());
            }
            let lo = match &a[0] {
                Value::Null => None,
                Value::Enum(e) => Some(e.sort_order),
                _ => return Err(sql_err("42804", "invalid enum value in enum_range")),
            };
            let hi = match &a[1] {
                Value::Null => None,
                Value::Enum(e) => Some(e.sort_order),
                _ => return Err(sql_err("42804", "invalid enum value in enum_range")),
            };
            let items: Vec<Value> = def
                .labels
                .iter()
                .filter(|l| lo.is_none_or(|x| l.sort_order >= x) && hi.is_none_or(|x| l.sort_order <= x))
                .map(|l| Value::Enum(std::sync::Arc::clone(l)))
                .collect();
            Ok(Array::new(DataType::Enum(*id), items).into())
        }
    }
}
