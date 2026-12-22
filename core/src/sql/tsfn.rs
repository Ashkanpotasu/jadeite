//! Funkcje i operatory wyszukiwania pełnotekstowego w SQL: wiązanie typów (wybór wariantu jak w PostgreSQL)
//! i wykonanie. Wszystkie dają NULL dla argumentu NULL.

use super::array::Array;
use super::expr::{Bound, Subqueries, Ty, Typed, coerce, eval, no_operator, typed};
use super::ast::BinOp;
use super::tsconfig::{self, Config};
use super::tsearch::{Lexeme, MAX_DISTANCE, Node, Op, Position, TsQuery, TsVector};
use super::tsmatch::{self, WEIGHTS};
use super::types::{DataType, Value};
use crate::error::{Error, Result, sql_err, no_match};

/// Wywołanie funkcji pełnotekstowej (w `Bound` w `Box`).
#[derive(Debug, Clone, PartialEq)]
pub struct TsCall {
    pub f: TsFn,
    pub args: Vec<Bound>,
    /// Używa konfiguracji domyślnej (w PostgreSQL zależy od ustawień sesji: STABLE) – nie wolno jej użyć w indeksie.
    pub stable: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TsFn {
    /// `[konfiguracja, tekst]`
    ToTsvector,
    ToTsquery,
    PlaintoTsquery,
    PhrasetoTsquery,
    WebsearchToTsquery,
    /// `[tsvector, tsquery]`
    Match,
    VectorConcat,
    QueryAnd,
    QueryOr,
    QueryNot,
    /// `[a, b]` albo `[a, b, odległość]`
    QueryPhrase,
    /// `[tsvector, waga]` albo `[tsvector, waga, text[]]`
    SetWeight,
    Strip,
    Length,
    TsvectorToArray,
    NumNode,
    QueryTree,
    /// `[tsvector, leksem | text[]]`
    Delete,
    /// `[tsvector, char[]]`
    Filter,
    /// `[text[]]`
    ArrayToTsvector,
    /// `[tsvector, tsquery [, norm]]` albo `[real[], tsvector, tsquery [, norm]]` (`has_weights = true`)
    Rank { cd: bool, has_weights: bool },
    /// `[konfiguracja, tekst, tsquery]` albo z opcjami na końcu
    Headline,
}

const TSVECTOR: Ty = Ty::Is(DataType::TsVector);
const TSQUERY: Ty = Ty::Is(DataType::TsQuery);

/// Czy `name(args)` to funkcja z tego modułu (`length` – tylko dla `tsvector`).
pub fn handles(name: &str, args: &[Typed]) -> bool {
    match name {
        "length" => args.len() == 1 && matches!(args[0].1, Ty::Is(t) if t.storage_type() == DataType::TsVector),
        _ => matches!(
            name,
            "to_tsvector"
                | "to_tsquery"
                | "plainto_tsquery"
                | "phraseto_tsquery"
                | "websearch_to_tsquery"
                | "setweight"
                | "strip"
                | "numnode"
                | "querytree"
                | "ts_delete"
                | "ts_filter"
                | "array_to_tsvector"
                | "tsvector_to_array"
                | "ts_rank"
                | "ts_rank_cd"
                | "ts_headline"
                | "tsquery_phrase"
                | "tsquery_not"
        ),
    }
}

/// `tsvector || tsvector`, `tsquery || tsquery` (literał bez typu przyjmuje typ drugiej strony).
pub fn is_concat(l: Ty, r: Ty) -> bool {
    [TSVECTOR, TSQUERY].iter().any(|&t| (l == t && matches!(r, Ty::Unknown) || r == t && matches!(l, Ty::Unknown)) || (l == t && r == t))
}

fn call(f: TsFn, args: Vec<Bound>, t: DataType) -> Typed {
    typed(Bound::Ts(Box::new(TsCall { f, args, stable: false })), Ty::Is(t))
}

/// Argument typu `t` (literał bez typu jest parsowany jako `t`); `None` = inny typ.
fn of(a: Typed, t: DataType) -> Result<Option<Bound>> {
    Ok(match coerce(a, t)? {
        (e, Ty::Is(x), _) if x == t => Some(e),
        _ => None,
    })
}

/// Argument tekstowy (`text`, `varchar`, `char` albo literał).
fn text(a: Typed) -> Result<Option<Bound>> {
    Ok(match coerce(a, DataType::Text)? {
        (e, Ty::Is(x), _) if x.is_string() => Some(e),
        _ => None,
    })
}

/// Argument `text[]` (literał `'{a,b}'` lub dowolne wyrażenie tablicowe o elementach napisowych).
fn text_array(a: Typed) -> Result<Option<Bound>> {
    let coerced = coerce(a, DataType::Text.array_of())?;
    Ok(match coerced.1 {
        Ty::Is(t) if t.element().is_some_and(DataType::is_string) => Some(coerced.0),
        _ => None,
    })
}

/// Argument `real[]` dla wag `ts_rank` (przyjmuje też inne tablice liczb przez niejawne rzutowanie).
fn real_array(a: Typed) -> Result<Option<Bound>> {
    let real_arr = DataType::Real.array_of();
    let coerced = coerce(a, real_arr)?;
    Ok(match coerced.1 {
        Ty::Is(t) if t.element() == Some(DataType::Real) => Some(coerced.0),
        Ty::Is(t) if t.element().is_some_and(DataType::is_number) => {
            Some(Bound::Cast { expr: Box::new(coerced.0), to: real_arr, explicit: false })
        }
        _ => None,
    })
}

fn weight_code(c: char) -> Result<u8> {
    match c {
        'A' | 'a' => Ok(3),
        'B' | 'b' => Ok(2),
        'C' | 'c' => Ok(1),
        'D' | 'd' => Ok(0),
        c => Err(sql_err("22023", format!("unrecognized weight: \"{c}\""))),
    }
}

fn rank_weights(arr: &Array) -> Result<[f32; 4]> {
    if arr.dims().len() > 1 {
        return Err(sql_err("2202E", "array of weight must be one-dimensional"));
    }
    if arr.elements().len() < 4 {
        return Err(sql_err("2202E", "array of weight is too short"));
    }
    if arr.elements().iter().any(Value::is_null) {
        return Err(sql_err("22004", "array of weight must not contain nulls"));
    }
    let mut w = WEIGHTS;
    for (i, x) in arr.elements().iter().take(4).enumerate() {
        let v = match x {
            Value::Real(r) => *r,
            _ => return Err(Error::Corruption("real weight expected".into())),
        };
        if v >= 0.0 {
            w[i] = v;
        }
        if v.is_nan() || w[i] > 1.0 {
            return Err(sql_err("22023", "weight out of range"));
        }
    }
    Ok(w)
}

fn require_1d(arr: &Array) -> Result<()> {
    if arr.dims().len() > 1 {
        return Err(sql_err("2202E", "wrong number of array subscripts"));
    }
    Ok(())
}

/// Funkcja z tego modułu (wywołać, gdy [`handles`] zwraca `true`).
pub fn bind_call(name: &str, mut args: Vec<Typed>) -> Result<Typed> {
    let types: Vec<&str> = args.iter().map(|a| a.1.name()).collect();
    let missing = || no_match(format!("function {name}({}) does not exist or is not supported", types.join(", ")));
    let n = args.len();
    match name {
        "to_tsvector" | "to_tsquery" | "plainto_tsquery" | "phraseto_tsquery" | "websearch_to_tsquery" if (1..=2).contains(&n) => {
            let (f, t) = match name {
                "to_tsvector" => (TsFn::ToTsvector, DataType::TsVector),
                "to_tsquery" => (TsFn::ToTsquery, DataType::TsQuery),
                "plainto_tsquery" => (TsFn::PlaintoTsquery, DataType::TsQuery),
                "phraseto_tsquery" => (TsFn::PhrasetoTsquery, DataType::TsQuery),
                _ => (TsFn::WebsearchToTsquery, DataType::TsQuery),
            };
            let body = text(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let (config, stable) = match args.pop() {
                Some(c) => (of(c, DataType::RegConfig)?.ok_or_else(missing)?, false),
                None => (Bound::Const(Value::Text(tsconfig::DEFAULT.into())), true),
            };
            let (mut e, t, d) = call(f, vec![config, body], t);
            if let Bound::Ts(c) = &mut e {
                c.stable = stable;
            }
            Ok((e, t, d))
        }
        "setweight" if n == 2 || n == 3 => {
            let list = match n {
                3 => Some(text_array(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?),
                _ => None,
            };
            let w = text(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let v = of(args.pop().ok_or_else(missing)?, DataType::TsVector)?.ok_or_else(missing)?;
            Ok(call(TsFn::SetWeight, [v, w].into_iter().chain(list).collect(), DataType::TsVector))
        }
        "strip" | "length" | "tsvector_to_array" if n == 1 => {
            let v = of(args.remove(0), DataType::TsVector)?.ok_or_else(missing)?;
            match name {
                "strip" => Ok(call(TsFn::Strip, vec![v], DataType::TsVector)),
                "length" => Ok(call(TsFn::Length, vec![v], DataType::Integer)),
                _ => Ok(call(TsFn::TsvectorToArray, vec![v], DataType::Text.array_of())),
            }
        }
        "numnode" | "querytree" | "tsquery_not" if n == 1 => {
            let q = of(args.remove(0), DataType::TsQuery)?.ok_or_else(missing)?;
            Ok(match name {
                "numnode" => call(TsFn::NumNode, vec![q], DataType::Integer),
                "querytree" => call(TsFn::QueryTree, vec![q], DataType::Text),
                _ => call(TsFn::QueryNot, vec![q], DataType::TsQuery),
            })
        }
        "tsquery_phrase" if n == 2 || n == 3 => {
            let d = match n {
                3 => Some(of(args.pop().ok_or_else(missing)?, DataType::Integer)?.ok_or_else(missing)?),
                _ => None,
            };
            let b = of(args.pop().ok_or_else(missing)?, DataType::TsQuery)?.ok_or_else(missing)?;
            let a = of(args.pop().ok_or_else(missing)?, DataType::TsQuery)?.ok_or_else(missing)?;
            Ok(call(TsFn::QueryPhrase, [a, b].into_iter().chain(d).collect(), DataType::TsQuery))
        }
        "ts_delete" if n == 2 => {
            let arg = args.pop().ok_or_else(missing)?;
            let what = match arg.1 {
                Ty::Is(t) if t.element().is_some_and(DataType::is_string) => arg.0,
                _ => text(arg)?.ok_or_else(missing)?,
            };
            let v = of(args.pop().ok_or_else(missing)?, DataType::TsVector)?.ok_or_else(missing)?;
            Ok(call(TsFn::Delete, vec![v, what], DataType::TsVector))
        }
        "ts_filter" if n == 2 => {
            let list = text_array(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let v = of(args.pop().ok_or_else(missing)?, DataType::TsVector)?.ok_or_else(missing)?;
            Ok(call(TsFn::Filter, vec![v, list], DataType::TsVector))
        }
        "array_to_tsvector" if n == 1 => {
            let list = text_array(args.remove(0))?.ok_or_else(missing)?;
            Ok(call(TsFn::ArrayToTsvector, vec![list], DataType::TsVector))
        }
        "ts_rank" | "ts_rank_cd" if (2..=4).contains(&n) => {
            // ([wagi,] dokument, zapytanie [, normalizacja])
            let weights_first = n == 4 || (n == 3 && (args[1].1 == TSVECTOR || matches!(args[0].1, Ty::Is(t) if t.is_array())));
            let weights = if weights_first {
                Some(real_array(args.remove(0))?.ok_or_else(missing)?)
            } else {
                None
            };
            let norm = match args.len() {
                3 => Some(of(args.pop().ok_or_else(missing)?, DataType::Integer)?.ok_or_else(missing)?),
                _ => None,
            };
            let q = of(args.pop().ok_or_else(missing)?, DataType::TsQuery)?.ok_or_else(missing)?;
            let v = of(args.pop().ok_or_else(missing)?, DataType::TsVector)?.ok_or_else(missing)?;
            let f = TsFn::Rank { cd: name == "ts_rank_cd", has_weights: weights.is_some() };
            let out: Vec<Bound> = weights.into_iter().chain([v, q]).chain(norm).collect();
            Ok(call(f, out, DataType::Real))
        }
        "ts_headline" if (2..=4).contains(&n) => {
            // ([konfiguracja,] dokument, zapytanie [, opcje])
            let with_config = n == 4 || (n == 3 && args[1].1 != TSQUERY);
            let (config, stable) = if with_config {
                (of(args.remove(0), DataType::RegConfig)?.ok_or_else(missing)?, false)
            } else {
                (Bound::Const(Value::Text(tsconfig::DEFAULT.into())), true)
            };
            let options = match args.len() {
                3 => Some(text(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?),
                _ => None,
            };
            let q = of(args.pop().ok_or_else(missing)?, DataType::TsQuery)?.ok_or_else(missing)?;
            let body = text(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let (mut e, t, d) = call(TsFn::Headline, [config, body, q].into_iter().chain(options).collect(), DataType::Text);
            if let Bound::Ts(c) = &mut e {
                c.stable = stable;
            }
            Ok((e, t, d))
        }
        _ => Err(missing()),
    }
}

/// Operatory `@@`, `&&`, `<->` i `||` na typach pełnotekstowych.
pub fn bind_op(op: BinOp, l: Typed, r: Typed) -> Result<Typed> {
    let types = (l.1, r.1);
    let missing = || no_operator(op.symbol(), types.0, types.1);
    let is_text = |t: Ty| matches!(t, Ty::Is(x) if x.is_string());
    match op {
        BinOp::Match => {
            // literał bez typu: obok tsvector – tsquery, obok tsquery – tekst (jak w PostgreSQL)
            let (l, r) = match types {
                (TSQUERY, _) => (r, l),
                _ => (l, r),
            };
            let (lt, rt) = (l.1, r.1);
            if lt == TSVECTOR {
                let v = of(l, DataType::TsVector)?.ok_or_else(missing)?;
                let q = of(r, DataType::TsQuery)?.ok_or_else(missing)?;
                return Ok(call(TsFn::Match, vec![v, q], DataType::Boolean));
            }
            if !(is_text(lt) || lt == Ty::Unknown) {
                return Err(missing());
            }
            // tekst @@ zapytanie = to_tsvector(tekst) @@ zapytanie; tekst @@ tekst – zapytanie przez plainto_tsquery
            let body = text(l)?.ok_or_else(missing)?;
            let to_vector = call(TsFn::ToTsvector, vec![default_config(), body], DataType::TsVector).0;
            let q = if rt == TSQUERY {
                of(r, DataType::TsQuery)?.ok_or_else(missing)?
            } else {
                let t = text(r)?.ok_or_else(missing)?;
                stable(call(TsFn::PlaintoTsquery, vec![default_config(), t], DataType::TsQuery).0)
            };
            Ok(call(TsFn::Match, vec![stable(to_vector), q], DataType::Boolean))
        }
        BinOp::Concat => {
            let t = if types.0 == TSVECTOR || types.1 == TSVECTOR { DataType::TsVector } else { DataType::TsQuery };
            let a = of(l, t)?.ok_or_else(missing)?;
            let b = of(r, t)?.ok_or_else(missing)?;
            Ok(match t {
                DataType::TsVector => call(TsFn::VectorConcat, vec![a, b], t),
                _ => call(TsFn::QueryOr, vec![a, b], t),
            })
        }
        BinOp::TsAnd | BinOp::Phrase => {
            let a = of(l, DataType::TsQuery)?.ok_or_else(missing)?;
            let b = of(r, DataType::TsQuery)?.ok_or_else(missing)?;
            let f = if op == BinOp::TsAnd { TsFn::QueryAnd } else { TsFn::QueryPhrase };
            Ok(call(f, vec![a, b], DataType::TsQuery))
        }
        _ => Err(missing()),
    }
}

fn default_config() -> Bound {
    Bound::Const(Value::Text(tsconfig::DEFAULT.into()))
}

fn stable(mut e: Bound) -> Bound {
    if let Bound::Ts(c) = &mut e {
        c.stable = true;
    }
    e
}

fn vector(v: &Value) -> Result<&TsVector> {
    match v {
        Value::TsVector(v) => Ok(v),
        _ => Err(Error::Corruption("tsvector argument expected".into())),
    }
}

fn query(v: &Value) -> Result<&TsQuery> {
    match v {
        Value::TsQuery(q) => Ok(q),
        _ => Err(Error::Corruption("tsquery argument expected".into())),
    }
}

fn string(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(|| Error::Corruption("text argument expected".into()))
}

fn int(v: &Value) -> Result<i64> {
    v.as_i64().ok_or_else(|| Error::Corruption("integer argument expected".into()))
}

pub fn eval_ts(c: &TsCall, row: &[Value], cx: Subqueries) -> Result<Value> {
    let mut a = Vec::with_capacity(c.args.len());
    for e in &c.args {
        a.push(eval(e, row, cx)?.into_owned());
    }
    if a.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let config = || Config::lookup(string(&a[0])?);
    Ok(match &c.f {
        TsFn::ToTsvector => Value::TsVector(config()?.to_tsvector(string(&a[1])?)?),
        TsFn::ToTsquery => Value::TsQuery(config()?.to_tsquery(string(&a[1])?)?),
        TsFn::PlaintoTsquery => Value::TsQuery(config()?.plainto_tsquery(string(&a[1])?)?),
        TsFn::PhrasetoTsquery => Value::TsQuery(config()?.phraseto_tsquery(string(&a[1])?)?),
        TsFn::WebsearchToTsquery => Value::TsQuery(config()?.websearch_to_tsquery(string(&a[1])?)?),
        TsFn::Match => Value::Boolean(tsmatch::matches(vector(&a[0])?, query(&a[1])?)),
        TsFn::VectorConcat => Value::TsVector(concat(vector(&a[0])?, vector(&a[1])?)?),
        TsFn::QueryAnd => Value::TsQuery(join(Op::And, query(&a[0])?, query(&a[1])?)?),
        TsFn::QueryOr => Value::TsQuery(join(Op::Or, query(&a[0])?, query(&a[1])?)?),
        TsFn::QueryPhrase => {
            let d = match a.get(2) {
                Some(d) => int(d)?,
                None => 1,
            };
            if !(0..=i64::from(MAX_DISTANCE)).contains(&d) {
                return Err(sql_err(
                    "22023",
                    format!("distance in phrase operator must be an integer value between zero and {MAX_DISTANCE} inclusive"),
                ));
            }
            Value::TsQuery(join(Op::Phrase(d as u16), query(&a[0])?, query(&a[1])?)?)
        }
        TsFn::QueryNot => {
            let q = query(&a[0])?;
            Value::TsQuery(TsQuery::new(q.root().map(|n| Node::Not(Box::new(n.clone()))))?)
        }
        TsFn::SetWeight => {
            let w = string(&a[1])?;
            let code = weight_code(w.chars().next().unwrap_or('\0'))?;
            let list: Option<Vec<&str>> = match a.get(2) {
                Some(Value::Array(arr)) => {
                    require_1d(arr)?;
                    Some(arr.elements().iter().filter_map(Value::as_str).collect())
                }
                Some(_) => return Err(Error::Corruption("text[] argument expected".into())),
                None => None,
            };
            let listed = |word: &str| list.as_ref().is_none_or(|l| l.contains(&word));
            map_lexemes(vector(&a[0])?, |l| {
                if !listed(&l.word) {
                    return Some(l.clone());
                }
                Some(Lexeme { word: l.word.clone(), positions: l.positions.iter().map(|p| p.with_weight(code)).collect() })
            })?
        }
        TsFn::Strip => map_lexemes(vector(&a[0])?, |l| Some(Lexeme { word: l.word.clone(), positions: Box::new([]) }))?,
        TsFn::Length => Value::Integer(vector(&a[0])?.lexemes().len() as i32),
        TsFn::TsvectorToArray => {
            let items = vector(&a[0])?.lexemes().iter().map(|l| Value::Text(l.word.to_string())).collect();
            Array::new(DataType::Text, items).into()
        }
        TsFn::NumNode => Value::Integer(query(&a[0])?.root().map_or(0, Node::count) as i32),
        TsFn::QueryTree => Value::Text(match query(&a[0])?.root() {
            None => String::new(),
            Some(n) => match without_not(n) {
                Some(n) => TsQuery::new(Some(n))?.to_string(),
                None => "T".into(),
            },
        }),
        TsFn::Delete => match &a[1] {
            Value::Array(arr) => {
                require_1d(arr)?;
                let drop: Vec<&str> = arr.elements().iter().filter_map(Value::as_str).collect();
                map_lexemes(vector(&a[0])?, |l| (!drop.contains(&l.word.as_ref())).then(|| l.clone()))?
            }
            other => {
                let word = string(other)?;
                map_lexemes(vector(&a[0])?, |l| (&*l.word != word).then(|| l.clone()))?
            }
        },
        TsFn::Filter => {
            let Value::Array(arr) = &a[1] else { return Err(Error::Corruption("text[] argument expected".into())) };
            require_1d(arr)?;
            let mut mask = 0u8;
            for item in arr.elements() {
                let w = match item {
                    Value::Null => return Err(sql_err("22004", "weight array may not contain nulls")),
                    v => string(v)?,
                };
                let mut chars = w.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => mask |= 1 << weight_code(c)?,
                    _ => return Err(sql_err("22023", format!("unrecognized weight: \"{w}\""))),
                }
            }
            map_lexemes(vector(&a[0])?, |l| {
                let positions: Box<[Position]> = l.positions.iter().copied().filter(|p| mask & (1 << p.weight()) != 0).collect();
                (!positions.is_empty()).then(|| Lexeme { word: l.word.clone(), positions })
            })?
        }
        TsFn::ArrayToTsvector => {
            let Value::Array(arr) = &a[0] else { return Err(Error::Corruption("text[] argument expected".into())) };
            require_1d(arr)?;
            let mut lexemes = Vec::with_capacity(arr.elements().len());
            for item in arr.elements() {
                let w = match item {
                    Value::Null => return Err(sql_err("22004", "lexeme array may not contain nulls")),
                    v => string(v)?,
                };
                if w.is_empty() {
                    return Err(sql_err("2200F", "lexeme array may not contain empty strings"));
                }
                lexemes.push(Lexeme { word: w.into(), positions: Box::new([]) });
            }
            Value::TsVector(TsVector::build(lexemes)?)
        }
        TsFn::Rank { cd, has_weights } => {
            let (weights, off) = if *has_weights {
                let Value::Array(arr) = &a[0] else { return Err(Error::Corruption("real[] argument expected".into())) };
                (rank_weights(arr)?, 1)
            } else {
                (WEIGHTS, 0)
            };
            let norm = match a.get(off + 2) {
                Some(n) => int(n)? as i32,
                None => 0,
            };
            let (v, q) = (vector(&a[off])?, query(&a[off + 1])?);
            Value::Real(if *cd { tsmatch::rank_cd(&weights, v, q, norm) } else { tsmatch::rank(&weights, v, q, norm) })
        }
        TsFn::Headline => {
            let options = match a.get(3) {
                Some(o) => string(o)?,
                None => "",
            };
            Value::Text(super::tsheadline::headline(&config()?, string(&a[1])?, query(&a[2])?, options)?)
        }
    })
}

fn map_lexemes(v: &TsVector, f: impl Fn(&Lexeme) -> Option<Lexeme>) -> Result<Value> {
    Ok(Value::TsVector(TsVector::build(v.lexemes().iter().filter_map(f).collect())?))
}

/// `a || b`: pozycje `b` przesunięte za ostatnią pozycję `a`.
fn concat(a: &TsVector, b: &TsVector) -> Result<TsVector> {
    let shift = a.lexemes().iter().flat_map(|l| l.positions.iter()).map(|p| p.pos()).max().unwrap_or(0);
    let moved = b.lexemes().iter().map(|l| Lexeme {
        word: l.word.clone(),
        positions: l.positions.iter().map(|p| Position::new(p.pos().saturating_add(shift), p.weight())).collect(),
    });
    TsVector::build(a.lexemes().iter().cloned().chain(moved).collect())
}

/// Złączenie dwóch zapytań operatorem; puste zapytanie po jednej stronie daje drugie.
fn join(op: Op, a: &TsQuery, b: &TsQuery) -> Result<TsQuery> {
    match (a.root(), b.root()) {
        (None, _) => Ok(b.clone()),
        (_, None) => Ok(a.clone()),
        (Some(x), Some(y)) => TsQuery::new(Some(Node::binary(op, x.clone(), y.clone()))),
    }
}

/// `querytree`: zapytanie bez części z NOT (tej nie da się szukać w indeksie). OR z taką częścią znika cały.
fn without_not(n: &Node) -> Option<Node> {
    match n {
        Node::Word(_) => Some(n.clone()),
        Node::Not(_) => None,
        Node::Or(cs) => {
            let kept: Option<Vec<Node>> = cs.iter().map(without_not).collect();
            kept.map(|k| rebuild(Op::Or, k))
        }
        Node::And(cs) => {
            let kept: Vec<Node> = cs.iter().filter_map(without_not).collect();
            (!kept.is_empty()).then(|| rebuild(Op::And, kept))
        }
        Node::Phrase(cs, ds) => {
            // jak w PostgreSQL: brakująca strona znika razem z operatorem, odległość zostaje
            let mut acc: Option<Node> = None;
            for (i, c) in cs.iter().enumerate() {
                if let Some(c) = without_not(c) {
                    acc = Some(match acc {
                        None => c,
                        Some(a) => Node::binary(Op::Phrase(ds[i - 1]), a, c),
                    });
                }
            }
            acc
        }
    }
}

fn rebuild(op: Op, mut nodes: Vec<Node>) -> Node {
    let first = nodes.remove(0);
    nodes.into_iter().fold(first, |a, b| Node::binary(op, a, b))
}
