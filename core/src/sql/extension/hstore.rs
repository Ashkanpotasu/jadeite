//! Rozszerzenie `hstore` (0.15.0, 27e3): mapa par klucz–wartość (`text => text | NULL`), jej funkcje, operatory i wyszukiwanie z indeksu `gin_hstore_ops`.
//!
//! Równość i porządek (`=`, `<>`, `<`, `<=`, `>`, `>=`) są wbudowane w `types.rs`, więc `IN`, `BETWEEN`, `ORDER BY`, `GROUP BY`, `DISTINCT`,
//! złączenia i B+drzewo działają bez osobnych operatorów w katalogu. `populate_record` i `#=` potrzebują kształtu rekordu i ograniczeń domen,
//! dlatego przy wiązaniu przejmuje je `sqljson::populate_hstore`.

use super::super::array::Array;
use super::super::base_type::BaseKind;
use super::super::hstore::Hstore;
use super::super::json::Json;
use super::super::types::{ArrayType, DataType, Value};
use super::{Call, Def, Eval, Output, Rows, Sign};
use crate::error::{Result, sql_err};

pub const NAME: &str = "hstore";
pub const POPULATE_ID: &str = "hstore/populate_record";

const H: DataType = DataType::Base(BaseKind::Hstore);
const T: DataType = DataType::Text;
const B: DataType = DataType::Boolean;
const TA: DataType = DataType::Array(ArrayType::TEXT);
const R: DataType = DataType::Record;

const HH: &[(&str, DataType)] = &[("", H), ("", H)];
const HT: &[(&str, DataType)] = &[("", H), ("", T)];
const HTA: &[(&str, DataType)] = &[("", H), ("", TA)];
const TT: &[(&str, DataType)] = &[("", T), ("", T)];

const fn non_strict(d: Def) -> Def {
    Def { strict: false, ..d }
}

const fn rows(id: &'static str, name: &'static str, args: &'static [(&'static str, DataType)], result: Output, eval: fn(&mut Call, &[Value]) -> Result<Rows>) -> Def {
    Def { id, name, args, result, volatility: super::super::ast::Volatility::Immutable, symbol: id, strict: true, eval: Eval::Rows(eval) }
}

const fn op(name: &'static str, left: Option<DataType>, right: DataType, function: &'static str) -> Sign {
    Sign { name, left, right, function, commutator: None, negator: None, restrict: None, join: None }
}

const fn est_op(name: &'static str, left: DataType, right: DataType, function: &'static str, commutator: Option<&'static str>) -> Sign {
    Sign { name, left: Some(left), right, function, commutator, negator: None, restrict: Some("contsel"), join: Some("contjoinsel") }
}

fn hstore_arg(v: &[Value], i: usize) -> &Hstore {
    if let Value::Hstore(h) = &v[i] { h } else { unreachable!("bound as hstore") }
}

fn array_arg(v: &[Value], i: usize) -> &Array {
    if let Value::Array(a) = &v[i] { a } else { unreachable!("bound as text[]") }
}

fn text_arg(v: &[Value], i: usize) -> &str {
    v[i].as_str().unwrap_or_default()
}

fn pair_hstore(v: &[Value]) -> Result<Value> {
    let key = match &v[0] {
        Value::Null => return Ok(Value::Null),
        x => x.as_str().unwrap_or_default().to_string(),
    };
    let val = match &v[1] {
        Value::Null => None,
        x => Some(x.as_str().unwrap_or_default().to_string()),
    };
    Hstore::from_single(key, val).map(Value::from)
}

fn from_arrays(v: &[Value]) -> Result<Value> {
    let Value::Array(keys) = &v[0] else { return Ok(Value::Null) };
    let vals = match &v[1] {
        Value::Null => None,
        Value::Array(a) => Some(&**a),
        _ => None,
    };
    Hstore::from_arrays(keys, vals).map(Value::from)
}

fn from_record(v: &[Value]) -> Result<Value> {
    let Value::Record(r) = &v[0] else { return Ok(Value::Null) };
    Hstore::from_record(r).map(Value::from)
}

fn to_json(h: &Hstore, loose: bool) -> Result<Value> {
    let mut out = String::new();
    h.write_json(&mut out, loose);
    Ok(Value::Json(Json::from_stored(out)))
}

fn to_jsonb(h: &Hstore, loose: bool) -> Value {
    Value::Jsonb(h.to_json_tree(loose).encode())
}

fn skeys(_: &mut Call, v: &[Value]) -> Result<Rows> {
    Ok(hstore_arg(v, 0).pairs().iter().map(|(k, _)| vec![Value::Text(k.clone())]).collect())
}

fn svals(_: &mut Call, v: &[Value]) -> Result<Rows> {
    Ok(hstore_arg(v, 0).pairs().iter().map(|(_, val)| vec![val.clone().map_or(Value::Null, Value::Text)]).collect())
}

fn each(_: &mut Call, v: &[Value]) -> Result<Rows> {
    Ok(hstore_arg(v, 0).pairs().iter().map(|(k, val)| vec![Value::Text(k.clone()), val.clone().map_or(Value::Null, Value::Text)]).collect())
}

pub const FUNCTIONS: &[Def] = &[
    non_strict(Def::new("hstore_text_text", "hstore", TT, H, pair_hstore)),
    Def::new("hstore_array", "hstore", &[("", TA)], H, |v| Hstore::from_array(array_arg(v, 0)).map(Value::from)),
    non_strict(Def::new("hstore_arrays", "hstore", &[("", TA), ("", TA)], H, from_arrays)),
    Def::new("hstore_record", "hstore", &[("", R)], H, from_record),
    non_strict(Def::new("tconvert", "tconvert", TT, H, pair_hstore)),
    Def::new("fetchval", "fetchval", HT, T, |v| Ok(hstore_arg(v, 0).get(text_arg(v, 1)).flatten().map_or(Value::Null, |s| Value::Text(s.to_string())))),
    Def::new("slice_array", "slice_array", HTA, TA, |v| Ok(Value::from(hstore_arg(v, 0).slice_array(array_arg(v, 1))))),
    Def::new("slice", "slice", HTA, H, |v| Ok(Value::from(hstore_arg(v, 0).slice(array_arg(v, 1))))),
    Def::new("exist", "exist", HT, B, |v| Ok(Value::Boolean(hstore_arg(v, 0).contains_key(text_arg(v, 1))))),
    Def::new("exists_any", "exists_any", HTA, B, |v| Ok(Value::Boolean(hstore_arg(v, 0).exists_any(array_arg(v, 1))))),
    Def::new("exists_all", "exists_all", HTA, B, |v| Ok(Value::Boolean(hstore_arg(v, 0).exists_all(array_arg(v, 1))))),
    Def::new("defined", "defined", HT, B, |v| Ok(Value::Boolean(hstore_arg(v, 0).defined(text_arg(v, 1))))),
    Def::new("isexists", "isexists", HT, B, |v| Ok(Value::Boolean(hstore_arg(v, 0).contains_key(text_arg(v, 1))))),
    Def::new("isdefined", "isdefined", HT, B, |v| Ok(Value::Boolean(hstore_arg(v, 0).defined(text_arg(v, 1))))),
    Def::new("hs_contains", "hs_contains", HH, B, |v| Ok(Value::Boolean(hstore_arg(v, 0).contains(hstore_arg(v, 1))))),
    Def::new("hs_contained", "hs_contained", HH, B, |v| Ok(Value::Boolean(hstore_arg(v, 1).contains(hstore_arg(v, 0))))),
    Def::new("hs_concat", "hs_concat", HH, H, |v| Ok(Value::from(hstore_arg(v, 0).concat(hstore_arg(v, 1))))),
    Def::new("delete_key", "delete", HT, H, |v| Ok(Value::from(hstore_arg(v, 0).delete_key(text_arg(v, 1))))),
    Def::new("delete_array", "delete", HTA, H, |v| Ok(Value::from(hstore_arg(v, 0).delete_keys(array_arg(v, 1))))),
    Def::new("delete_hstore", "delete", HH, H, |v| Ok(Value::from(hstore_arg(v, 0).delete_hstore(hstore_arg(v, 1))))),
    Def::new("akeys", "akeys", &[("", H)], TA, |v| Ok(Value::from(hstore_arg(v, 0).keys_array()))),
    Def::new("avals", "avals", &[("", H)], TA, |v| Ok(Value::from(hstore_arg(v, 0).values_array()))),
    rows("skeys", "skeys", &[("", H)], Output::Set(T), skeys),
    rows("svals", "svals", &[("", H)], Output::Set(T), svals),
    rows("each", "each", &[("", H)], Output::Columns(&[("key", T), ("value", T)]), each),
    Def::new("hstore_to_array", "hstore_to_array", &[("", H)], TA, |v| Ok(Value::from(hstore_arg(v, 0).to_array()))),
    Def::new("hstore_to_matrix", "hstore_to_matrix", &[("", H)], TA, |v| Ok(Value::from(hstore_arg(v, 0).to_matrix()))),
    Def::new("hstore_to_json", "hstore_to_json", &[("", H)], DataType::Json, |v| to_json(hstore_arg(v, 0), false)),
    Def::new("hstore_to_jsonb", "hstore_to_jsonb", &[("", H)], DataType::Jsonb, |v| Ok(to_jsonb(hstore_arg(v, 0), false))),
    Def::new("hstore_to_json_loose", "hstore_to_json_loose", &[("", H)], DataType::Json, |v| to_json(hstore_arg(v, 0), true)),
    Def::new("hstore_to_jsonb_loose", "hstore_to_jsonb_loose", &[("", H)], DataType::Jsonb, |v| Ok(to_jsonb(hstore_arg(v, 0), true))),
    // Przy wiązaniu przejmuje `sqljson::populate_hstore` (zachowuje typ rekordu i sprawdza domeny).
    non_strict(Def::new("populate_record", "populate_record", &[("", R), ("", H)], R, |_| {
        Err(sql_err("XX000", "populate_record must be bound via sqljson::populate_hstore"))
    })),
];

pub const OPERATORS: &[Sign] = &[
    op("->", Some(H), T, "fetchval"),
    op("->", Some(H), TA, "slice_array"),
    op("||", Some(H), H, "hs_concat"),
    est_op("?", H, T, "exist", None),
    est_op("?|", H, TA, "exists_any", None),
    est_op("?&", H, TA, "exists_all", None),
    est_op("@>", H, H, "hs_contains", Some("<@")),
    est_op("<@", H, H, "hs_contained", Some("@>")),
    op("-", Some(H), T, "delete_key"),
    op("-", Some(H), TA, "delete_array"),
    op("-", Some(H), H, "delete_hstore"),
    op("%%", None, H, "hstore_to_array"),
    op("%#", None, H, "hstore_to_matrix"),
    op("#=", Some(R), H, "populate_record"),
];

/// Rodzaj warunku `hstore`, który może przyspieszyć indeks `gin_hstore_ops`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Search {
    Exist,
    ExistsAny,
    ExistsAll,
    Contains,
    Contained,
}

pub fn search(def: &Def) -> Option<Search> {
    Some(match def.id {
        "exist" => Search::Exist,
        "exists_any" => Search::ExistsAny,
        "exists_all" => Search::ExistsAll,
        "hs_contains" => Search::Contains,
        "hs_contained" => Search::Contained,
        _ => return None,
    })
}
