//! Funkcje i operatory wektorów (jak w pgvector) i ciągów bitów (jak w PostgreSQL): wiązanie typów i wykonanie.
//! Wszystkie dają NULL dla argumentu NULL.
//!
//! Wybór wariantu jak w PostgreSQL z pgvector: każda funkcja i operator istnieje osobno dla `vector`, `halfvec`
//! i `sparsevec`, a rzutowania niejawne idą tylko „w górę” (`vector` → `halfvec` → `sparsevec`). Wygrywa wariant
//! z największą liczbą argumentów dokładnie swojego typu; remis (np. dwa literały bez typu) → 42725.

use std::borrow::Cow;

use super::ast::BinOp;
use super::bits::{self, BitString};
use super::collation::Collation;
use super::expr::{Bound, Subqueries, Ty, Typed, coerce, eval, no_operator, typed};
use super::types::{DataType, Value, cast};
use super::vector::{
    self as vecs, HalfVec, Kind, SparseVec, Vector, cosine_distance, dense, f32_to_half, half_is_inf, half_is_zero, half_to_f32,
    sparse,
};
use crate::error::{Error, Result, sql_err, no_match};

/// Wywołanie funkcji lub operatora z tego modułu (w `Bound` w `Box`).
#[derive(Debug, Clone, PartialEq)]
pub struct VecCall {
    pub f: VecFn,
    pub args: Vec<Bound>,
    /// Zapisane operatorem (`v <-> q`), nie funkcją (`l2_distance(v, q)`): tylko operator może iść
    /// przez indeks HNSW, jak w pgvector.
    pub op: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VecFn {
    /// Odległości: `<->`, `<#>` (ujemny iloczyn skalarny), `<=>`, `<+>`, `<~>`, `<%>` i funkcje o tych samych wynikach.
    L2,
    Inner,
    NegInner,
    Cosine,
    L1,
    Hamming,
    Jaccard,
    Dims,
    Norm,
    Normalize,
    Quantize,
    /// `[wektor, początek, liczba]`
    Subvector,
    Add,
    Sub,
    Mul,
    Concat,
    /// Ciągi bitów
    And,
    Or,
    Xor,
    Not,
    /// `[bity, liczba]`; `true` = w lewo
    Shift(bool),
    BitConcat,
    BitLength,
    OctetLength,
    BitCount,
    /// `[bity, numer]`
    GetBit,
    /// `[bity, numer, nowy bit]`
    SetBit,
    /// `~` na liczbie całkowitej (typ wyniku = typ argumentu)
    IntNot,
}

/// Rodzaj wektora typu `t`.
fn kind_of(t: DataType) -> Option<Kind> {
    match t {
        DataType::Vector(_) => Some(Kind::Vector),
        DataType::HalfVec(_) => Some(Kind::HalfVec),
        DataType::SparseVec(_) => Some(Kind::SparseVec),
        _ => None,
    }
}

fn kind_type(k: Kind) -> DataType {
    match k {
        Kind::Vector => DataType::Vector(None),
        Kind::HalfVec => DataType::HalfVec(None),
        Kind::SparseVec => DataType::SparseVec(None),
    }
}

/// Kolejność rzutowań niejawnych: z niższego na wyższy wolno.
fn rank(k: Kind) -> u8 {
    match k {
        Kind::Vector => 0,
        Kind::HalfVec => 1,
        Kind::SparseVec => 2,
    }
}

pub fn is_vector(t: Ty) -> bool {
    matches!(t, Ty::Is(t) if t.is_vector())
}

pub fn is_bits(t: Ty) -> bool {
    matches!(t, Ty::Is(t) if t.is_bits())
}

/// Czy operator dotyczy tego modułu (wektor albo ciąg bitów po którejś stronie; nowe operatory odległości zawsze).
pub fn handles_op(op: BinOp, l: Ty, r: Ty) -> bool {
    let vec = is_vector(l) || is_vector(r);
    let bit = is_bits(l) || is_bits(r);
    match op {
        // `<->` bez wektora to fraza pełnego tekstu; dwa literały bez typu – niejednoznaczne (jak w PostgreSQL z pgvector:
        // pasuje `tsquery` i każdy rodzaj wektora)
        BinOp::Phrase => vec || (l == Ty::Unknown && r == Ty::Unknown),
        BinOp::NegInner | BinOp::Cosine | BinOp::L1Distance | BinOp::Hamming | BinOp::Jaccard => true,
        BinOp::Add | BinOp::Sub | BinOp::Mul => vec,
        BinOp::Concat => vec || bit,
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::ShiftLeft | BinOp::ShiftRight => bit,
        // porównanie wektorów różnych rodzajów: rzutowanie na wyższy (jak w pgvector)
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            matches!((l, r), (Ty::Is(a), Ty::Is(b)) if kind_of(a).zip(kind_of(b)).is_some_and(|(a, b)| a != b))
        }
        _ => false,
    }
}

/// Czy `name(args)` to funkcja z tego modułu.
pub fn handles(name: &str, args: &[Typed]) -> bool {
    let first_bits = args.first().is_some_and(|a| is_bits(a.1));
    match name {
        "length" | "bit_length" | "octet_length" | "bit_count" | "get_bit" | "set_bit" => first_bits,
        _ => matches!(
            name,
            "l2_distance"
                | "inner_product"
                | "cosine_distance"
                | "l1_distance"
                | "vector_dims"
                | "vector_norm"
                | "l2_norm"
                | "l2_normalize"
                | "binary_quantize"
                | "subvector"
                | "hamming_distance"
                | "jaccard_distance"
                | "~"
        ),
    }
}

fn call(f: VecFn, args: Vec<Bound>, t: DataType) -> Typed {
    typed(Bound::Vec(Box::new(VecCall { f, args, op: false })), Ty::Is(t))
}

/// Wybór wariantu z `candidates` (każdy: wszystkie argumenty wektorowe tego rodzaju).
/// `Ok(None)` = brak wariantu; `Err` = niejednoznaczne.
fn resolve(types: &[Ty], candidates: &[Kind], ambiguous: impl Fn() -> Error) -> Result<Option<Kind>> {
    let mut best: Option<(Kind, usize)> = None;
    let mut tie = false;
    for &k in candidates {
        let mut exact = 0;
        let fits = types.iter().all(|t| match t {
            Ty::Unknown => true,
            Ty::Is(t) => match kind_of(*t) {
                Some(a) if a == k => {
                    exact += 1;
                    true
                }
                Some(a) => rank(a) < rank(k),
                None => false,
            },
        });
        if !fits {
            continue;
        }
        match best {
            Some((_, e)) if e > exact => {}
            Some((_, e)) if e == exact => tie = true,
            _ => {
                best = Some((k, exact));
                tie = false;
            }
        }
    }
    if tie {
        return Err(ambiguous());
    }
    Ok(best.map(|b| b.0))
}

const ALL: &[Kind] = &[Kind::Vector, Kind::HalfVec, Kind::SparseVec];
const DENSE: &[Kind] = &[Kind::Vector, Kind::HalfVec];

/// Argument jako wektor rodzaju `k` (literał parsowany, inny rodzaj rzutowany niejawnie).
fn to_kind(a: Typed, k: Kind) -> Result<Bound> {
    let t = kind_type(k);
    Ok(match coerce(a, t)? {
        (e, Ty::Is(x), _) if x.general() == t => e,
        (e, _, _) => Bound::Cast { expr: Box::new(e), to: t, explicit: false },
    })
}

/// Liczba całkowita (`smallint` i `integer`; literał jako `integer`).
fn int(a: Typed) -> Result<Option<Bound>> {
    Ok(match coerce(a, DataType::Integer)? {
        (e, Ty::Is(DataType::Integer), _) => Some(e),
        (e, Ty::Is(DataType::SmallInt), _) => Some(Bound::Cast { expr: Box::new(e), to: DataType::Integer, explicit: false }),
        _ => None,
    })
}

/// Argument bitowy (literał to `bit`); `None` = inny typ.
fn bit_arg(a: Typed) -> Result<Option<(Bound, DataType)>> {
    Ok(match coerce(a, DataType::Bit(None))? {
        (e, Ty::Is(t), _) if t.is_bits() => Some((e, t.general())),
        _ => None,
    })
}

/// Typ wyniku działania na dwóch ciągach: `bit` tylko z dwóch `bit` (`bit varying` to typ preferowany).
fn bits_result(a: DataType, b: DataType) -> DataType {
    if a == DataType::Bit(None) && b == DataType::Bit(None) { a } else { DataType::VarBit(None) }
}

pub fn bind_call(name: &str, mut args: Vec<Typed>) -> Result<Typed> {
    let types: Vec<Ty> = args.iter().map(|a| a.1).collect();
    let list = types.iter().map(|t| t.name()).collect::<Vec<_>>().join(", ");
    let missing = || no_match(format!("function {name}({list}) does not exist or is not supported"));
    let ambiguous = || sql_err("42725", format!("function {name}({list}) is not unique"));
    let n = args.len();
    let distance = |f, args: Vec<Typed>| -> Result<Typed> {
        let k = resolve(&types, ALL, ambiguous)?.ok_or_else(missing)?;
        let mut it = args.into_iter();
        let (a, b) = (it.next().ok_or_else(missing)?, it.next().ok_or_else(missing)?);
        Ok(call(f, vec![to_kind(a, k)?, to_kind(b, k)?], DataType::Double))
    };
    match (name, n) {
        ("l2_distance", 2) => distance(VecFn::L2, args),
        ("inner_product", 2) => distance(VecFn::Inner, args),
        ("cosine_distance", 2) => distance(VecFn::Cosine, args),
        ("l1_distance", 2) => distance(VecFn::L1, args),
        ("vector_dims" | "vector_norm" | "l2_norm" | "l2_normalize" | "binary_quantize", 1) => {
            let cands: &[Kind] = match name {
                "vector_norm" => &[Kind::Vector],
                "l2_norm" => &[Kind::HalfVec, Kind::SparseVec],
                "l2_normalize" => ALL,
                _ => DENSE,
            };
            let k = resolve(&types, cands, ambiguous)?.ok_or_else(missing)?;
            let a = to_kind(args.remove(0), k)?;
            Ok(match name {
                "vector_dims" => call(VecFn::Dims, vec![a], DataType::Integer),
                "vector_norm" | "l2_norm" => call(VecFn::Norm, vec![a], DataType::Double),
                "l2_normalize" => call(VecFn::Normalize, vec![a], kind_type(k)),
                _ => call(VecFn::Quantize, vec![a], DataType::Bit(None)),
            })
        }
        ("subvector", 3) => {
            let k = resolve(&types[..1], DENSE, ambiguous)?.ok_or_else(missing)?;
            let count = int(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let start = int(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let a = to_kind(args.pop().ok_or_else(missing)?, k)?;
            Ok(call(VecFn::Subvector, vec![a, start, count], kind_type(k)))
        }
        ("hamming_distance" | "jaccard_distance", 2) => {
            let b = bit_arg(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let a = bit_arg(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let f = if name == "hamming_distance" { VecFn::Hamming } else { VecFn::Jaccard };
            Ok(call(f, vec![a.0, b.0], DataType::Double))
        }
        ("length" | "bit_length" | "octet_length" | "bit_count", 1) => {
            let a = bit_arg(args.remove(0))?.ok_or_else(missing)?.0;
            Ok(match name {
                "octet_length" => call(VecFn::OctetLength, vec![a], DataType::Integer),
                "bit_count" => call(VecFn::BitCount, vec![a], DataType::BigInt),
                _ => call(VecFn::BitLength, vec![a], DataType::Integer),
            })
        }
        ("get_bit", 2) => {
            let i = int(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let a = bit_arg(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?.0;
            Ok(call(VecFn::GetBit, vec![a, i], DataType::Integer))
        }
        ("set_bit", 3) => {
            let v = int(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let i = int(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let (a, t) = bit_arg(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            Ok(call(VecFn::SetBit, vec![a, i, v], t))
        }
        ("~", 1) => {
            let a = args.remove(0);
            match a.1 {
                Ty::Unknown => Err(sql_err("42725", "operator is not unique: ~ unknown")),
                Ty::Is(t) if t.is_int() => Ok(call(VecFn::IntNot, vec![a.0], t)),
                Ty::Is(t) if t.is_bits() => Ok(call(VecFn::Not, vec![a.0], t.general())),
                Ty::Is(t) if t.is_net() => Ok(super::net::bind_not(a.0)),
                Ty::Is(t) if t.is_mac() => Ok(super::mac::bind_not(a.0, t.storage_type())),
                Ty::Is(t) => Err(no_match(format!("operator does not exist: ~ {}", t.base_name()))),
            }
        }
        _ => Err(missing()),
    }
}

/// Operatory (wywołać, gdy [`handles_op`] zwraca `true`).
pub fn bind_op(op: BinOp, l: Typed, r: Typed) -> Result<Typed> {
    let mut out = bind_operator(op, l, r)?;
    if let Bound::Vec(c) = &mut out.0 {
        c.op = true;
    }
    Ok(out)
}

fn bind_operator(op: BinOp, l: Typed, r: Typed) -> Result<Typed> {
    let types = [l.1, r.1];
    let missing = || no_operator(op.symbol(), types[0], types[1]);
    let ambiguous = || sql_err("42725", format!("operator is not unique: {} {} {}", types[0].name(), op.symbol(), types[1].name()));
    let pair = |l: Typed, r: Typed, cands: &[Kind]| -> Result<(Bound, Bound, Kind)> {
        let k = resolve(&types, cands, ambiguous)?.ok_or_else(missing)?;
        Ok((to_kind(l, k)?, to_kind(r, k)?, k))
    };
    let distance = |f, l, r| -> Result<Typed> {
        let (a, b, _) = pair(l, r, ALL)?;
        Ok(call(f, vec![a, b], DataType::Double))
    };
    match op {
        BinOp::Phrase => distance(VecFn::L2, l, r),
        BinOp::NegInner => distance(VecFn::NegInner, l, r),
        BinOp::Cosine => distance(VecFn::Cosine, l, r),
        BinOp::L1Distance => distance(VecFn::L1, l, r),
        BinOp::Hamming | BinOp::Jaccard => {
            let a = bit_arg(l)?.ok_or_else(missing)?.0;
            let b = bit_arg(r)?.ok_or_else(missing)?.0;
            Ok(call(if op == BinOp::Hamming { VecFn::Hamming } else { VecFn::Jaccard }, vec![a, b], DataType::Double))
        }
        BinOp::Concat if is_vector(types[0]) || is_vector(types[1]) => {
            let (a, b, k) = pair(l, r, DENSE)?;
            Ok(call(VecFn::Concat, vec![a, b], kind_type(k)))
        }
        BinOp::Add | BinOp::Sub | BinOp::Mul => {
            let (a, b, k) = pair(l, r, DENSE)?;
            let f = match op {
                BinOp::Add => VecFn::Add,
                BinOp::Sub => VecFn::Sub,
                _ => VecFn::Mul,
            };
            Ok(call(f, vec![a, b], kind_type(k)))
        }
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let (a, b, _) = pair(l, r, ALL)?;
            Ok(typed(Bound::Compare(op, Collation::default(), Box::new(a), Box::new(b)), Ty::Is(DataType::Boolean)))
        }
        BinOp::ShiftLeft | BinOp::ShiftRight => {
            let (a, t) = bit_arg(l)?.ok_or_else(missing)?;
            let n = int(r)?.ok_or_else(missing)?;
            Ok(call(VecFn::Shift(op == BinOp::ShiftLeft), vec![a, n], t))
        }
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Concat => {
            let (a, ta) = bit_arg(l)?.ok_or_else(missing)?;
            let (b, tb) = bit_arg(r)?.ok_or_else(missing)?;
            let (f, t) = match op {
                BinOp::BitAnd => (VecFn::And, bits_result(ta, tb)),
                BinOp::BitOr => (VecFn::Or, bits_result(ta, tb)),
                BinOp::BitXor => (VecFn::Xor, bits_result(ta, tb)),
                _ => (VecFn::BitConcat, DataType::VarBit(None)),
            };
            Ok(call(f, vec![a, b], t))
        }
        _ => Err(missing()),
    }
}

/// Jednowymiarowa tablica liczb bez NULL-i → `vector` / `halfvec` / `sparsevec` (dla `ARRAY[...]::vector` i przypisań z kolumny).
pub(crate) fn array_to_vector(array: super::array::Array, target: DataType) -> Result<Value> {
    if array.dims().len() > 1 {
        return Err(sql_err("22000", "array must be 1-D"));
    }
    let mut out = Vec::with_capacity(array.elements().len());
    for v in array.into_elements() {
        match cast(v, DataType::Real, true)? {
            Value::Real(r) => out.push(r),
            Value::Null => return Err(sql_err("22004", "array must not contain nulls")),
            _ => return Err(corrupt("number")),
        }
    }
    match target {
        DataType::Vector(n) => {
            let v = Vector::new(out)?;
            super::vector::check_expected(n, v.dim())?;
            Ok(Value::Vector(v))
        }
        DataType::HalfVec(n) => {
            let v = HalfVec::from_f32(&out)?;
            super::vector::check_expected(n, v.dim())?;
            Ok(Value::HalfVec(v))
        }
        DataType::SparseVec(n) => {
            let v = SparseVec::from_dense(&out)?;
            super::vector::check_expected(n, v.dim())?;
            Ok(Value::SparseVec(v))
        }
        _ => Err(corrupt("vector")),
    }
}

// ---------------------------------------------------------------- wykonanie

fn corrupt(what: &str) -> Error {
    Error::Corruption(format!("{what} argument expected"))
}

/// Liczby gęstego wektora jako `f32` (`halfvec` zamieniany).
fn dense_values(v: &Value) -> Result<Cow<'_, [f32]>> {
    match v {
        Value::Vector(v) => Ok(Cow::Borrowed(v.values())),
        Value::HalfVec(v) => Ok(Cow::Owned(v.to_f32())),
        _ => Err(corrupt("vector")),
    }
}

fn bits_of(v: &Value) -> Result<&BitString> {
    match v {
        Value::Bit(b) => Ok(b),
        _ => Err(corrupt("bit")),
    }
}

fn int_of(v: &Value) -> Result<i64> {
    v.as_i64().ok_or_else(|| corrupt("integer"))
}

fn kind_of_value(v: &Value) -> Result<Kind> {
    match v {
        Value::Vector(_) => Ok(Kind::Vector),
        Value::HalfVec(_) => Ok(Kind::HalfVec),
        Value::SparseVec(_) => Ok(Kind::SparseVec),
        _ => Err(corrupt("vector")),
    }
}

fn dim_of(v: &Value) -> Result<usize> {
    match v {
        Value::Vector(v) => Ok(v.dim()),
        Value::HalfVec(v) => Ok(v.dim()),
        Value::SparseVec(v) => Ok(v.dim()),
        _ => Err(corrupt("vector")),
    }
}

/// Odległość dwóch wektorów tego samego rodzaju (wymiary sprawdzane).
pub fn distance(f: VecFn, a: &Value, b: &Value) -> Result<f64> {
    let kind = kind_of_value(a)?;
    vecs::check_same(kind, dim_of(a)?, dim_of(b)?)?;
    if let (Value::SparseVec(a), Value::SparseVec(b)) = (a, b) {
        return Ok(match f {
            VecFn::L2 => f64::from(sparse::l2_squared(a, b)).sqrt(),
            VecFn::Inner => f64::from(sparse::inner(a, b)),
            VecFn::NegInner => f64::from(-sparse::inner(a, b)),
            VecFn::Cosine => cosine_distance(sparse::cosine_similarity(a, b)),
            _ => f64::from(sparse::l1(a, b)),
        });
    }
    let (x, y) = (dense_values(a)?, dense_values(b)?);
    Ok(match f {
        VecFn::L2 => f64::from(dense::l2_squared(&x, &y)).sqrt(),
        VecFn::Inner => f64::from(dense::inner(&x, &y)),
        VecFn::NegInner => f64::from(-dense::inner(&x, &y)),
        VecFn::Cosine => cosine_distance(dense::cosine_similarity(&x, &y)),
        _ => f64::from(dense::l1(&x, &y)),
    })
}

pub fn eval_vec(c: &VecCall, row: &[Value], cx: Subqueries) -> Result<Value> {
    let mut a = Vec::with_capacity(c.args.len());
    for e in &c.args {
        a.push(eval(e, row, cx)?.into_owned());
    }
    if a.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    Ok(match c.f {
        VecFn::L2 | VecFn::Inner | VecFn::NegInner | VecFn::Cosine | VecFn::L1 => Value::Double(distance(c.f, &a[0], &a[1])?),
        VecFn::Hamming => Value::Double(bits::hamming(bits_of(&a[0])?, bits_of(&a[1])?)?),
        VecFn::Jaccard => Value::Double(bits::jaccard(bits_of(&a[0])?, bits_of(&a[1])?)?),
        VecFn::Dims => Value::Integer(dim_of(&a[0])? as i32),
        VecFn::Norm => Value::Double(match &a[0] {
            Value::SparseVec(v) => sparse::norm(v),
            v => dense::norm(&dense_values(v)?),
        }),
        VecFn::Normalize => normalize(&a[0])?,
        VecFn::Quantize => {
            let x = dense_values(&a[0])?;
            let mut bytes = vec![0u8; x.len().div_ceil(8)];
            for (i, v) in x.iter().enumerate() {
                if *v > 0.0 {
                    bytes[i / 8] |= 0x80 >> (i % 8);
                }
            }
            Value::Bit(BitString::from_bytes(x.len(), bytes))
        }
        VecFn::Subvector => subvector(&a[0], int_of(&a[1])?, int_of(&a[2])?)?,
        VecFn::Add | VecFn::Sub | VecFn::Mul => arithmetic(c.f, &a[0], &a[1])?,
        VecFn::Concat => {
            let kind = kind_of_value(&a[0])?;
            vecs::check_dim(kind, dim_of(&a[0])? + dim_of(&a[1])?)?;
            match (&a[0], &a[1]) {
                (Value::HalfVec(x), Value::HalfVec(y)) => {
                    Value::HalfVec(HalfVec::from_halves(x.halves().iter().chain(y.halves()).copied().collect()))
                }
                (x, y) => Value::Vector(Vector::new(dense_values(x)?.iter().chain(dense_values(y)?.iter()).copied().collect())?),
            }
        }
        VecFn::And => Value::Bit(bits_of(&a[0])?.and(bits_of(&a[1])?)?),
        VecFn::Or => Value::Bit(bits_of(&a[0])?.or(bits_of(&a[1])?)?),
        VecFn::Xor => Value::Bit(bits_of(&a[0])?.xor(bits_of(&a[1])?)?),
        VecFn::Not => Value::Bit(bits_of(&a[0])?.not()),
        VecFn::Shift(left) => {
            let n = int_of(&a[1])?;
            Value::Bit(bits_of(&a[0])?.shift_left(if left { n } else { -n }))
        }
        VecFn::BitConcat => Value::Bit(bits_of(&a[0])?.concat(bits_of(&a[1])?)?),
        VecFn::BitLength => Value::Integer(bits_of(&a[0])?.len() as i32),
        VecFn::OctetLength => Value::Integer(bits_of(&a[0])?.len().div_ceil(8) as i32),
        VecFn::BitCount => Value::BigInt(bits_of(&a[0])?.count_ones() as i64),
        VecFn::GetBit | VecFn::SetBit => {
            let b = bits_of(&a[0])?;
            let i = int_of(&a[1])?;
            if i < 0 || i >= b.len() as i64 {
                let msg = format!("bit index {i} out of valid range (0..{})", b.len() as i64 - 1);
                return Err(sql_err("2202E", msg));
            }
            if c.f == VecFn::GetBit {
                Value::Integer(i32::from(b.get(i as usize)))
            } else {
                let new = int_of(&a[2])?;
                if new != 0 && new != 1 {
                    return Err(sql_err("22023", "new bit must be 0 or 1"));
                }
                let mut bytes = b.bytes().to_vec();
                let mask = 0x80u8 >> (i % 8);
                if new == 1 {
                    bytes[i as usize / 8] |= mask;
                } else {
                    bytes[i as usize / 8] &= !mask;
                }
                Value::Bit(BitString::from_bytes(b.len(), bytes))
            }
        }
        VecFn::IntNot => match &a[0] {
            Value::SmallInt(v) => Value::SmallInt(!v),
            Value::Integer(v) => Value::Integer(!v),
            v => Value::BigInt(!int_of(v)?),
        },
    })
}

/// `l2_normalize`: każdy element podzielony (w `f64`) przez normę; wektor zerowy bez zmian.
fn normalize(v: &Value) -> Result<Value> {
    let norm = match v {
        Value::SparseVec(s) => sparse::norm(s),
        v => dense::norm(&dense_values(v)?),
    };
    let scale = |x: f32| -> Result<f32> {
        let r = (f64::from(x) / norm) as f32;
        if r.is_infinite() {
            return Err(vecs::overflow());
        }
        Ok(r)
    };
    Ok(match v {
        _ if norm <= 0.0 => v.clone(),
        Value::Vector(x) => Value::Vector(Vector::new(x.values().iter().map(|x| scale(*x)).collect::<Result<_>>()?)?),
        Value::HalfVec(x) => {
            let mut out = Vec::with_capacity(x.dim());
            for h in x.halves() {
                let r = f32_to_half(scale(half_to_f32(*h))?);
                if half_is_inf(r) {
                    return Err(vecs::overflow());
                }
                out.push(r);
            }
            Value::HalfVec(HalfVec::from_halves(out))
        }
        Value::SparseVec(s) => {
            // wartości, które po dzieleniu stały się zerem, znikają (jak w pgvector)
            let (mut indices, mut values) = (Vec::with_capacity(s.values().len()), Vec::with_capacity(s.values().len()));
            for (i, x) in s.indices().iter().zip(s.values()) {
                let r = scale(*x)?;
                if r != 0.0 {
                    indices.push(*i);
                    values.push(r);
                }
            }
            Value::SparseVec(SparseVec::from_parts(s.dim() as u32, indices, values))
        }
        _ => return Err(corrupt("vector")),
    })
}

/// `subvector(v, początek od 1, liczba)` jak w pgvector.
fn subvector(v: &Value, start: i64, count: i64) -> Result<Value> {
    let kind = kind_of_value(v)?;
    let dim = dim_of(v)? as i64;
    if count < 1 || start > dim {
        vecs::check_dim(kind, 0)?;
    }
    let end = if start > dim - count { dim + 1 } else { start + count };
    let start = start.max(1);
    vecs::check_dim(kind, (end - start).max(0) as usize)?;
    let range = (start - 1) as usize..(end - 1) as usize;
    Ok(match v {
        Value::HalfVec(h) => Value::HalfVec(HalfVec::from_halves(h.halves()[range].to_vec())),
        v => Value::Vector(Vector::new(dense_values(v)?[range].to_vec())?),
    })
}

/// `+`, `-`, `*` po elementach (w `f32`); nieskończoność → błąd przepełnienia, zero z niezerowych przy `*` → niedomiar.
fn arithmetic(f: VecFn, a: &Value, b: &Value) -> Result<Value> {
    let kind = kind_of_value(a)?;
    vecs::check_same(kind, dim_of(a)?, dim_of(b)?)?;
    let op = |x: f32, y: f32| match f {
        VecFn::Add => x + y,
        VecFn::Sub => x - y,
        _ => x * y,
    };
    if let (Value::HalfVec(x), Value::HalfVec(y)) = (a, b) {
        let mut out = Vec::with_capacity(x.dim());
        for (p, q) in x.halves().iter().zip(y.halves()) {
            let r = f32_to_half(op(half_to_f32(*p), half_to_f32(*q)));
            if half_is_inf(r) {
                return Err(vecs::overflow());
            }
            if f == VecFn::Mul && half_is_zero(r) && !(half_is_zero(*p) || half_is_zero(*q)) {
                return Err(vecs::underflow());
            }
            out.push(r);
        }
        return Ok(Value::HalfVec(HalfVec::from_halves(out)));
    }
    let (x, y) = (dense_values(a)?, dense_values(b)?);
    let mut out = Vec::with_capacity(x.len());
    for (p, q) in x.iter().zip(y.iter()) {
        let r = op(*p, *q);
        if r.is_infinite() {
            return Err(vecs::overflow());
        }
        if f == VecFn::Mul && r == 0.0 && !(*p == 0.0 || *q == 0.0) {
            return Err(vecs::underflow());
        }
        out.push(r);
    }
    Ok(Value::Vector(Vector::new(out)?))
}

// ---------------------------------------------------------------- agregaty

/// `sum(wektor)`: suma po elementach jak `+` (stan to sam wektor).
pub fn agg_sum(state: &mut Value, v: &Value) -> Result<()> {
    *state = match &*state {
        Value::Null => v.clone(),
        s => arithmetic(VecFn::Add, s, v)?,
    };
    Ok(())
}

/// `avg(wektor)`: suma po elementach w `f64`, trzymana w `Value::Bytea` jako `f64` LE (stan wewnętrzny
/// agregatu – osobne pole powiększyłoby `Accumulator` i spowolniło każde GROUP BY).
pub fn agg_avg_add(state: &mut Value, v: &Value) -> Result<()> {
    let x = dense_values(v)?;
    match state {
        Value::Bytea(sum) => {
            let dim = sum.len() / 8;
            if dim != x.len() {
                return Err(sql_err("22000", format!("expected {dim} dimensions, not {}", x.len())));
            }
            for (chunk, x) in sum.as_chunks_mut::<8>().0.iter_mut().zip(x.iter()) {
                *chunk = (f64::from_le_bytes(*chunk) + f64::from(*x)).to_le_bytes();
            }
        }
        _ => *state = Value::Bytea(x.iter().flat_map(|x| f64::from(*x).to_le_bytes()).collect()),
    }
    Ok(())
}

/// Wynik `avg`: średnia każdego elementu zaokrąglona do typu wektora.
pub fn agg_avg_finish(state: &Value, count: i64, t: DataType) -> Result<Value> {
    let Value::Bytea(sum) = state else { return Ok(Value::Null) };
    let avg: Vec<f32> =
        sum.as_chunks::<8>().0.iter().map(|c| (f64::from_le_bytes(*c) / count as f64) as f32).collect();
    Ok(match t {
        DataType::HalfVec(_) => Value::HalfVec(HalfVec::from_f32(&avg)?),
        _ => {
            avg.iter().try_for_each(|x| vecs::check_element(Kind::Vector, *x))?;
            Value::Vector(Vector::new(avg)?)
        }
    })
}
