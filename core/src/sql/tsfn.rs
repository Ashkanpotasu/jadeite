//! Funkcje i operatory wyszukiwania pełnotekstowego w SQL: wiązanie typów (wybór wariantu jak w PostgreSQL)
//! i wykonanie. Wszystkie dają NULL dla argumentu NULL.

use super::array::Array;
use super::expr::{Bound, Subqueries, Ty, Typed, coerce, eval, no_operator, typed};
use super::ast::BinOp;
use super::oid::RegKind;
use super::tsconfig::Config;
use super::json::{self, Json, Jsonb, PNode, Spanned};
use super::tsobject;
use super::tsset;
use super::tsearch::{Lexeme, MAX_DISTANCE, Node, Op, Position, TsQuery, TsVector};
use super::tsmatch::{self, WEIGHTS};
use super::types::{DataType, Value, cast};
use super::zone;
use crate::error::{Error, Result, sql_err, no_match};
use crate::sync::Arc;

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
    /// `get_current_ts_config()`
    CurrentConfig,
    /// `[konfiguracja, json(b)]` albo z filtrem `jsonb` na końcu
    JsonToTsvector,
    /// `[konfiguracja, json(b), tsquery]` albo z opcjami na końcu
    JsonHeadline,
    /// `[regdictionary, tekst]`
    Lexize,
    /// `[tsquery, co, na co]`
    Rewrite,
    /// `[tsquery, zapytanie SQL]`
    RewriteBy,
    /// Tekst liczony w trakcie wykonania zamieniany na `regconfig` albo `regdictionary` (także tablice). Nazwy bez schematu są szukane na ścieżce z chwili
    /// wiązania; w zapisanym wyrażeniu jest pusta, czyli znajdą się tylko nazwy wbudowane.
    ToReg { to: DataType, path: Arc<[String]> },
}

const TSVECTOR: Ty = Ty::Is(DataType::TsVector);
const TSQUERY: Ty = Ty::Is(DataType::TsQuery);
const CONFIG: DataType = DataType::Reg(RegKind::Config);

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
                | "ts_lexize"
                | "ts_rewrite"
                | "get_current_ts_config"
                | "json_to_tsvector"
                | "jsonb_to_tsvector"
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

/// Argument `regconfig`.
pub fn config_argument(a: Typed) -> Result<Option<Bound>> {
    of(a, CONFIG)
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
    let types: Vec<_> = args.iter().map(|a| a.1.name()).collect();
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
            let doc = args.pop().ok_or_else(missing)?;
            let (f, body) = match is_json(doc.1) {
                true if name == "to_tsvector" => (TsFn::JsonToTsvector, doc.0),
                _ => (f, text(doc)?.ok_or_else(missing)?),
            };
            let (config, stable) = match args.pop() {
                Some(c) => (of(c, CONFIG)?.ok_or_else(missing)?, false),
                None => (default_config(), true),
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
            // z samych literałów PostgreSQL wybiera wariant z konfiguracją, chyba że pierwszy argument jest już dokumentem
            let document = is_json(args[0].1) || matches!(args[0].1, Ty::Is(t) if t.is_string());
            let with_config = n == 4 || (n == 3 && args[1].1 != TSQUERY && !document);
            let (config, stable) = if with_config {
                (of(args.remove(0), CONFIG)?.ok_or_else(missing)?, false)
            } else {
                (default_config(), true)
            };
            let options = match args.len() {
                3 => Some(text(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?),
                _ => None,
            };
            let q = of(args.pop().ok_or_else(missing)?, DataType::TsQuery)?.ok_or_else(missing)?;
            let doc = args.pop().ok_or_else(missing)?;
            let (f, body, t) = match doc.1 {
                Ty::Is(t) if is_json(doc.1) => (TsFn::JsonHeadline, doc.0, t.storage_type()),
                _ => (TsFn::Headline, text(doc)?.ok_or_else(missing)?, DataType::Text),
            };
            let (mut e, t, d) = call(f, [config, body, q].into_iter().chain(options).collect(), t);
            if let Bound::Ts(c) = &mut e {
                c.stable = stable;
            }
            Ok((e, t, d))
        }
        "json_to_tsvector" | "jsonb_to_tsvector" if n == 2 || n == 3 => {
            let ty = if name == "json_to_tsvector" { DataType::Json } else { DataType::Jsonb };
            let filter = of(args.pop().ok_or_else(missing)?, DataType::Jsonb)?.ok_or_else(missing)?;
            let body = of(args.pop().ok_or_else(missing)?, ty)?.ok_or_else(missing)?;
            let config = args.pop().map(|c| of(c, CONFIG)?.ok_or_else(missing)).transpose()?;
            let by_default = config.is_none();
            let mut b = call(TsFn::JsonToTsvector, vec![config.unwrap_or_else(default_config), body, filter], DataType::TsVector);
            if by_default {
                b.0 = stable(b.0);
            }
            Ok(b)
        }
        "ts_lexize" if n == 2 => {
            let word = text(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let dictionary = of(args.pop().ok_or_else(missing)?, DataType::Reg(RegKind::Dictionary))?.ok_or_else(missing)?;
            Ok(call(TsFn::Lexize, vec![dictionary, word], DataType::Text.array_of()))
        }
        "ts_rewrite" if n == 3 => {
            let mut out = Vec::with_capacity(3);
            for a in args {
                out.push(of(a, DataType::TsQuery)?.ok_or_else(missing)?);
            }
            Ok(call(TsFn::Rewrite, out, DataType::TsQuery))
        }
        "ts_rewrite" if n == 2 => {
            let sql = text(args.pop().ok_or_else(missing)?)?.ok_or_else(missing)?;
            let q = of(args.pop().ok_or_else(missing)?, DataType::TsQuery)?.ok_or_else(missing)?;
            let mut b = call(TsFn::RewriteBy, vec![q, sql], DataType::TsQuery);
            b.0 = stable(b.0);
            Ok(b)
        }
        "get_current_ts_config" if n == 0 => Ok(typed(default_config(), Ty::Is(CONFIG))),
        _ => Err(missing()),
    }
}

fn is_json(t: Ty) -> bool {
    matches!(t, Ty::Is(t) if matches!(t.storage_type(), DataType::Json | DataType::Jsonb))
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

/// Konfiguracja domyślna sesji, liczona przy każdym wykonaniu, bo plan zapytania jest wspólny dla sesji.
pub fn default_config() -> Bound {
    Bound::Ts(Box::new(TsCall { f: TsFn::CurrentConfig, args: Vec::new(), stable: true }))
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

/// Rzutowanie tekstu, który nie jest literałem, na `regconfig` albo `regdictionary`.
pub fn to_reg(e: Typed, to: DataType) -> Result<Typed> {
    let path = if zone::uses_session_path() { tsobject::current_path() } else { None };
    let mut b = call(TsFn::ToReg { to, path: path.unwrap_or_else(|| [].into()) }, vec![e.0], to);
    b.0 = stable(b.0);
    Ok(b)
}

pub(crate) fn configuration(v: &Value) -> Result<Config> {
    match v {
        Value::Reg(r) if r.kind == RegKind::Config => Config::by_oid(r.oid),
        _ => Err(Error::Corruption("regconfig argument expected".into())),
    }
}

pub fn eval_ts(c: &TsCall, row: &[Value], cx: Subqueries) -> Result<Value> {
    let mut a = Vec::with_capacity(c.args.len());
    for e in &c.args {
        a.push(eval(e, row, cx)?.into_owned());
    }
    if a.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let config = || configuration(&a[0]);
    if let TsFn::ToReg { to, path } = &c.f {
        let _path = tsobject::in_path(path);
        return cast(a.swap_remove(0), *to, true);
    }
    Ok(match &c.f {
        TsFn::ToReg { .. } => unreachable!("handled above"),
        TsFn::CurrentConfig => tsobject::current_config()?,
        TsFn::ToTsvector => Value::TsVector(config()?.to_tsvector(string(&a[1])?)?),
        TsFn::JsonToTsvector => json_to_tsvector(&config()?, &a[1], a.get(2))?,
        TsFn::JsonHeadline => {
            let (config, q) = (config()?, query(&a[2])?);
            let options = a.get(3).map(string).transpose()?.unwrap_or_default();
            json_headline(&a[1], &|text| super::tsheadline::headline(&config, text, q, options))?
        }
        TsFn::Lexize => {
            let Value::Reg(r) = &a[0] else { return Err(Error::Corruption("regdictionary argument expected".into())) };
            match tsobject::engine(r.oid)?.answer(string(&a[1])?) {
                Some(l) => Array::new(DataType::Text, l.into_iter().map(|l| Value::Text(l.word)).collect()).into(),
                None => Value::Null,
            }
        }
        TsFn::Rewrite => Value::TsQuery(tsset::rewrite(query(&a[0])?, [(query(&a[1])?, query(&a[2])?)].into_iter())?),
        TsFn::RewriteBy => Value::TsQuery(tsset::rewrite_by_query(query(&a[0])?, string(&a[1])?, cx)?),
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

/// Kawałek dokumentu JSON, w kolejności zapisu.
enum Piece<'a> {
    Key(&'a str),
    Text(&'a str),
    Number(&'a str),
    Boolean(bool),
    /// `null` i znaki budowy: nawiasy, przecinki.
    Other(&'static str),
}

/// Oddaje kawałki dokumentu po kolei, bez rekurencji (dokument ma do 1000 poziomów).
fn walk(text: &str, root: &Spanned, each: &mut dyn FnMut(Piece<'_>) -> Result<()>) -> Result<()> {
    enum Step<'a> {
        Node(&'a Spanned),
        Piece(Piece<'a>),
    }
    let mut stack = vec![Step::Node(root)];
    while let Some(step) = stack.pop() {
        let node = match step {
            Step::Piece(p) => {
                each(p)?;
                continue;
            }
            Step::Node(n) => n,
        };
        let sign = |s| Step::Piece(Piece::Other(s));
        match &node.node {
            PNode::Null => each(Piece::Other("null"))?,
            PNode::Bool(b) => each(Piece::Boolean(*b))?,
            PNode::Number => each(Piece::Number(&text[node.start..node.end]))?,
            PNode::String(s) => each(Piece::Text(s))?,
            PNode::Array(items) => {
                stack.push(sign("]"));
                for (i, item) in items.iter().enumerate().rev() {
                    stack.push(Step::Node(item));
                    stack.extend((i > 0).then(|| sign(",")));
                }
                stack.push(sign("["));
            }
            PNode::Object(pairs) => {
                stack.push(sign("}"));
                for (i, (key, value)) in pairs.iter().enumerate().rev() {
                    stack.push(Step::Node(value));
                    stack.push(sign(":"));
                    stack.push(Step::Piece(Piece::Key(key)));
                    stack.extend((i > 0).then(|| sign(",")));
                }
                stack.push(sign("{"));
            }
        }
    }
    Ok(())
}

fn json_text(v: &Value) -> Result<String> {
    match v {
        Value::Json(j) => Ok(j.as_str().to_string()),
        Value::Jsonb(j) => Ok(j.to_string()),
        _ => Err(Error::Corruption("json argument expected".into())),
    }
}

/// Które kawałki dokumentu brać: klucze, napisy, liczby, wartości logiczne.
type Wanted = [bool; 4];

/// Filtr `jsonb` z `jsonb_to_tsvector`: napis albo tablica napisów.
fn wanted(filter: &Value) -> Result<Wanted> {
    const HINT: &str = "Possible values are: \"string\", \"numeric\", \"boolean\", \"key\", and \"all\".";
    let Value::Jsonb(filter) = filter else { return Err(Error::Corruption("jsonb argument expected".into())) };
    let mut out = [false; 4];
    let mut add = |flag: json::Node| -> Result<()> {
        let json::Kind::String(s) = flag.kind() else {
            return Err(sql_err("22023", "flag array element is not a string").with_hint(HINT));
        };
        match s.to_ascii_lowercase().as_str() {
            "all" => out = [true; 4],
            "key" => out[0] = true,
            "string" => out[1] = true,
            "numeric" => out[2] = true,
            "boolean" => out[3] = true,
            _ => return Err(sql_err("22023", format!("wrong flag in flag array: \"{s}\"")).with_hint(HINT)),
        }
        Ok(())
    };
    match filter.root().kind() {
        json::Kind::Object(_) => return Err(sql_err("22023", "wrong flag type, only arrays and scalars are allowed")),
        json::Kind::Array(a) => a.iter().try_for_each(&mut add)?,
        _ => add(filter.root())?,
    }
    Ok(out)
}

fn json_to_tsvector(config: &Config, doc: &Value, filter: Option<&Value>) -> Result<Value> {
    let want = filter.map_or(Ok([false, true, false, false]), wanted)?;
    let text = json_text(doc)?;
    let mut parts: Vec<String> = Vec::new();
    walk(&text, &json::parse(&text)?, &mut |p| {
        parts.extend(match p {
            Piece::Key(s) if want[0] => Some(s.to_string()),
            Piece::Text(s) if want[1] => Some(s.to_string()),
            Piece::Number(s) if want[2] => Some(s.to_string()),
            Piece::Boolean(b) if want[3] => Some(b.to_string()),
            _ => None,
        });
        Ok(())
    })?;
    Ok(Value::TsVector(config.separate(parts.iter().map(String::as_str))?))
}

/// Ten sam dokument z zaznaczonymi słowami w napisach (nie w kluczach).
fn json_headline(doc: &Value, mark: &dyn Fn(&str) -> Result<String>) -> Result<Value> {
    let text = json_text(doc)?;
    let mut out = String::with_capacity(text.len());
    walk(&text, &json::parse(&text)?, &mut |p| {
        match p {
            Piece::Key(s) => json::escape(s, &mut out),
            Piece::Text(s) => json::escape(&mark(s)?, &mut out),
            Piece::Number(s) | Piece::Other(s) => out += s,
            Piece::Boolean(b) => out += if b { "true" } else { "false" },
        }
        Ok(())
    })?;
    Ok(match doc {
        Value::Jsonb(_) => Value::Jsonb(Jsonb::parse(&out)?),
        _ => Value::Json(Json::from_stored(out)),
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
