//! Wyrażenia na tablicach (0.3.0, krok 1): `ARRAY[...]`, `a[i]`, `a[l:u]`, `x op ANY/ALL (tablica)`
//! i przypisanie do elementu w UPDATE (`SET a[2] = 5`). Semantyka jak w PostgreSQL: indeks poza tablicą
//! albo NULL daje NULL, wycinek poza tablicą – pustą tablicę.

use super::array::{self, Array};
use super::ast::BinOp;
use super::expr::{Bound, Subqueries, Ty, Typed, coerce, comparable, eval, quantified};
use super::types::{DataType, Value, can_cast};
use crate::error::{Error, Result, sql_err};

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
    /// `x op ANY/ALL (a)`: `args` = [x, a].
    Quantified { op: BinOp, all: bool },
    /// `SET a[...] = v`: `args` = [stara wartość, granice..., v]; `elem` = typ elementów nowej tablicy (gdy stara to NULL).
    Assign { parts: Vec<Part>, elem: DataType },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArrayCall {
    pub f: ArrayFn,
    pub args: Vec<Bound>,
}

fn call(f: ArrayFn, args: Vec<Bound>, ty: DataType) -> Typed {
    (Bound::Array(Box::new(ArrayCall { f, args })), Ty::Is(ty))
}

/// `ARRAY[...]` z elementami już związanymi. `nested` = elementy to tablice (z zagnieżdżonego `[...]` albo typu tablicowego).
pub fn build(items: Vec<Bound>, elem: DataType, nested: bool) -> Typed {
    let elem = elem.element().unwrap_or(elem);
    call(ArrayFn::Build { elem, nested }, items, elem.array_of())
}

/// Indeks tablicy: liczba całkowita (inne liczby przez rzutowanie przy przypisaniu, jak w PostgreSQL).
pub fn subscript_index(e: Typed, assignment: bool) -> Result<Bound> {
    match coerce(e, DataType::Integer)? {
        (e, Ty::Is(DataType::Integer)) => Ok(e),
        (e, Ty::Is(t)) if can_cast(t, DataType::Integer, false) => {
            Ok(Bound::Cast { expr: Box::new(e), to: DataType::Integer, explicit: false })
        }
        (_, t) => {
            let what = if assignment { "array subscript in assignment" } else { "array subscript" };
            Err(sql_err("42804", format!("{what} must have type integer")).with_hint(format!("found type {}", t.name())))
        }
    }
}

fn not_array(t: Ty) -> Error {
    sql_err("42804", format!("cannot subscript type {} because it does not support subscripting", t.name()))
}

/// `a[...]`; `bounds` = podane granice (już jako liczby całkowite) w kolejności `parts`.
pub fn subscript(array: Typed, parts: Vec<Part>, bounds: Vec<Bound>) -> Result<Typed> {
    let Ty::Is(t) = array.1 else { return Err(not_array(array.1)) };
    let Some(elem) = t.element() else { return Err(not_array(array.1)) };
    let slice = parts.iter().any(|p| matches!(p, Part::Slice { .. }));
    let ty = if slice { t } else { elem };
    let mut args = vec![array.0];
    args.extend(bounds);
    Ok(call(ArrayFn::Subscript(parts), args, ty))
}

/// `x op ANY/ALL (a)`.
pub fn quantify(op: BinOp, all: bool, left: Typed, right: Typed) -> Result<Typed> {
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
    let (l, _) = comparable(op.symbol(), left, (Bound::Agg(0), Ty::Is(elem)))?;
    Ok(call(ArrayFn::Quantified { op, all }, vec![l.0, right.0], DataType::Boolean))
}

/// `SET kolumna[...] = wartość` – `value` już dopasowana do typu elementu (indeks) albo tablicy (wycinek).
pub fn assign(old: Bound, parts: Vec<Part>, bounds: Vec<Bound>, value: Bound, ty: DataType) -> Typed {
    let mut args = vec![old];
    args.extend(bounds);
    args.push(value);
    let elem = ty.element().unwrap_or(ty);
    call(ArrayFn::Assign { parts, elem }, args, ty)
}

// ---------------------------------------------------------------- wykonanie

fn as_array(v: Value) -> Result<Option<Array>> {
    match v {
        Value::Null => Ok(None),
        Value::Array(a) => Ok(Some(*a)),
        _ => Err(Error::Corruption("array argument expected".into())),
    }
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
                Some(r) => quantified(&left, *op, *all, r.elements().iter()),
            })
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
            let mut array = old.unwrap_or_else(|| Array::empty(*elem));
            let null = || sql_err("22004", "array subscript in assignment must not be null");
            if parts.iter().all(|p| *p == Part::Index) {
                let mut index = Vec::with_capacity(parts.len());
                for v in a {
                    index.push(v.as_i64().ok_or_else(null)?);
                }
                array.set(&index, value)?;
                return Ok(array.into());
            }
            let bounds = slice_bounds(parts, &mut a).ok_or_else(null)?;
            // NULL w miejsce wycinka nic nie zmienia (jak w PostgreSQL)
            if let Some(source) = as_array(value)? {
                array.set_slice(&bounds, &source)?;
            }
            Ok(array.into())
        }
    }
}
