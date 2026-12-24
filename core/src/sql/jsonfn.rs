//! Operatory i funkcje JSON: sprawdzanie typów argumentów (jak w PostgreSQL) i obliczanie.
//! Same dokumenty i operacje na nich są w module `json`.

use super::ast::BinOp;
use super::expr::{Bound, Subqueries, Ty, Typed, coerce, eval, no_operator, output, typed};
use super::json::{self, Json, Node, Step, Tree, err};
use super::types::{DataType, Value};
use crate::error::{Result, sql_err, no_match};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JsonOp {
    Get,
    GetText,
    Path,
    PathText,
    Contains,
    ContainedBy,
    Exists,
    ExistsAny,
    ExistsAll,
    Concat,
    /// `-` z kluczem (tekst) albo numerem elementu (liczba)
    Delete,
    DeletePath,
    ToJsonb,
    ToJson,
    BuildObject { json: bool },
    BuildArray { json: bool },
    BuildObjectVariadic { json: bool },
    BuildArrayVariadic { json: bool },
    Typeof,
    ArrayLength,
    Set,
    Insert,
    /// `jsonb_set_lax`: co zrobić z NULL-em, mówi ostatni argument.
    SetLax,
    /// Drugi argument: usuwaj też `null` z tablic.
    StripNulls,
    /// `json(b)_object(text[] [, text[]])`
    FromPairs { json: bool },
    Pretty,
    ExtractPath { text: bool },
    ExtractPathVariadic { text: bool },
}

/// Wywołanie operatora lub funkcji JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonCall {
    pub op: JsonOp,
    pub args: Vec<Bound>,
}

const JSONB: Ty = Ty::Is(DataType::Jsonb);
const TEXT: Ty = Ty::Is(DataType::Text);

fn call(op: JsonOp, args: Vec<Bound>, ty: Ty) -> Typed {
    typed(Bound::Json(Box::new(JsonCall { op, args })), ty)
}

fn is_text(t: Ty) -> bool {
    matches!(t, Ty::Is(t) if t.is_string())
}

/// Argument `text[]` (literał `'{a,b}'` jest parsowany jako tablica tekstów; inne tablice napisów też pasują).
fn text_array(a: Typed) -> Result<Option<Bound>> {
    let coerced = coerce(a, DataType::Text.array_of())?;
    Ok(match coerced.1 {
        Ty::Is(t) if t.element().is_some_and(DataType::is_string) => Some(coerced.0),
        _ => None,
    })
}

/// `jsonb || jsonb` (literał bez typu po drugiej stronie też jest `jsonb`).
pub fn is_concat(l: Ty, r: Ty) -> bool {
    (l == JSONB && matches!(r, Ty::Unknown | JSONB)) || (r == JSONB && l == Ty::Unknown)
}

/// Operatory JSON (`->` itd.) oraz `||` i `-` na `jsonb`.
pub fn bind_op(op: BinOp, l: Typed, r: Typed) -> Result<Typed> {
    let types = (l.1, r.1);
    let missing = || no_operator(op.symbol(), types.0, types.1);
    if op == BinOp::Concat {
        let (l, r) = (coerce(l, DataType::Jsonb)?, coerce(r, DataType::Jsonb)?);
        return Ok(call(JsonOp::Concat, vec![l.0, r.0], JSONB));
    }
    // literał bez typu obok jsonb w operatorze (jsonb, jsonb) przyjmuje typ jsonb
    let l = match (op, l.1, r.1) {
        (BinOp::Contains | BinOp::ContainedBy, Ty::Unknown, JSONB) => coerce(l, DataType::Jsonb)?,
        _ => l,
    };
    let left = match l.1 {
        Ty::Is(t @ (DataType::Json | DataType::Jsonb)) => t,
        Ty::Unknown => {
            let msg = format!("operator is not unique: unknown {} {}", op.symbol(), r.1.name());
            return Err(sql_err("42725", msg));
        }
        _ => return Err(missing()),
    };
    let jsonb_only = |op: JsonOp, args: Vec<Bound>, ty| {
        if left == DataType::Jsonb { Ok(call(op, args, ty)) } else { Err(missing()) }
    };
    let bool_ty = Ty::Is(DataType::Boolean);
    match op {
        BinOp::Get | BinOp::GetText | BinOp::Sub => {
            let r = match r.1 {
                Ty::Unknown => coerce(r, DataType::Text)?,
                Ty::Is(DataType::Integer | DataType::SmallInt) => r,
                t if is_text(t) => r,
                Ty::Is(t) if op == BinOp::Sub && t.element().is_some_and(DataType::is_string) => r,
                _ => return Err(missing()),
            };
            match op {
                BinOp::Get => Ok(call(JsonOp::Get, vec![l.0, r.0], Ty::Is(left))),
                BinOp::GetText => Ok(call(JsonOp::GetText, vec![l.0, r.0], TEXT)),
                _ => jsonb_only(JsonOp::Delete, vec![l.0, r.0], JSONB),
            }
        }
        BinOp::Path | BinOp::PathText | BinOp::ExistsAny | BinOp::ExistsAll | BinOp::DeletePath => {
            let Some(path) = text_array(r)? else { return Err(missing()) };
            let (json_op, ty) = match op {
                BinOp::Path => (JsonOp::Path, Ty::Is(left)),
                BinOp::PathText => (JsonOp::PathText, TEXT),
                BinOp::ExistsAny => (JsonOp::ExistsAny, bool_ty),
                BinOp::ExistsAll => (JsonOp::ExistsAll, bool_ty),
                _ => (JsonOp::DeletePath, JSONB),
            };
            match json_op {
                JsonOp::Path | JsonOp::PathText => Ok(call(json_op, vec![l.0, path], ty)),
                _ => jsonb_only(json_op, vec![l.0, path], ty),
            }
        }
        BinOp::Contains | BinOp::ContainedBy => {
            let r = coerce(r, DataType::Jsonb)?;
            if r.1 != JSONB {
                return Err(missing());
            }
            let op = if op == BinOp::Contains { JsonOp::Contains } else { JsonOp::ContainedBy };
            jsonb_only(op, vec![l.0, r.0], bool_ty)
        }
        BinOp::Exists => {
            let r = coerce(r, DataType::Text)?;
            if !is_text(r.1) {
                return Err(missing());
            }
            jsonb_only(JsonOp::Exists, vec![l.0, r.0], bool_ty)
        }
        _ => Err(missing()),
    }
}

pub fn is_function(name: &str) -> bool {
    matches!(
        name,
        "to_jsonb"
            | "to_json"
            | "row_to_json"
            | "array_to_json"
            | "jsonb_build_object"
            | "jsonb_build_array"
            | "json_build_object"
            | "json_build_array"
            | "jsonb_typeof"
            | "json_typeof"
            | "jsonb_array_length"
            | "json_array_length"
            | "jsonb_set"
            | "jsonb_insert"
            | "jsonb_set_lax"
            | "jsonb_strip_nulls"
            | "json_strip_nulls"
            | "json_object"
            | "jsonb_object"
            | "jsonb_pretty"
            | "jsonb_extract_path"
            | "jsonb_extract_path_text"
            | "json_extract_path"
            | "json_extract_path_text"
    )
}

/// Funkcje JSON (nazwa sprawdzona przez [`is_function`]).
pub fn bind_call(name: &str, mut args: Vec<Typed>) -> Result<Typed> {
    let types: Vec<&str> = args.iter().map(|a| a.1.name()).collect();
    let missing = || no_match(format!("function {name}({}) does not exist", types.join(", ")));
    // argument konkretnego typu JSON (literał bez typu przyjmuje ten typ)
    let of_type = |a: Typed, t: DataType| -> Result<Option<Bound>> {
        Ok(match coerce(a, t)? {
            (e, Ty::Is(x), _) if x == t => Some(e),
            _ => None,
        })
    };
    let doc_type = if name.starts_with("jsonb") { DataType::Jsonb } else { DataType::Json };
    zoned_text(&args);
    let any = |args: Vec<Typed>| args.into_iter().map(|a| output(a).map(|e| e.0)).collect::<Result<Vec<_>>>();
    match name {
        "to_jsonb" | "to_json" => {
            let [a] = <[Typed; 1]>::try_from(args).map_err(|_| missing())?;
            if a.1 == Ty::Unknown {
                return Err(sql_err("42804", "could not determine polymorphic type because input has type unknown"));
            }
            Ok(if name == "to_jsonb" { call(JsonOp::ToJsonb, vec![a.0], JSONB) } else {
                call(JsonOp::ToJson, vec![a.0], Ty::Is(DataType::Json))
            })
        }
        "row_to_json" | "array_to_json" => {
            if name == "row_to_json" && matches!(args.first(), Some((_, Ty::Unknown, _))) {
                args[0] = coerce(args[0].clone(), DataType::Record)?;
            }
            let fits = matches!(args.first(), Some((_, Ty::Is(t), _)) if if name == "row_to_json" { *t == DataType::Record } else { t.is_array() });
            if !fits || args.len() > 2 {
                return Err(missing());
            }
            if args.len() == 2 {
                let (e, t, d) = coerce(args.remove(1), DataType::Boolean)?;
                if t != Ty::Is(DataType::Boolean) {
                    return Err(missing());
                }
                args.push((e, t, d));
            }
            Ok(call(JsonOp::ToJson, args.into_iter().map(|a| a.0).collect(), Ty::Is(DataType::Json)))
        }
        "jsonb_build_object" | "json_build_object" => {
            if args.len() % 2 == 1 {
                return Err(err("22023", "argument list must have even number of elements", None));
            }
            for (i, a) in args.iter().enumerate().step_by(2) {
                if matches!(a.1, Ty::Is(t) if matches!(t, DataType::Json | DataType::Jsonb | DataType::Record) || t.is_array()) {
                    let msg = format!("argument {}: key must be scalar, not array, composite, or json", i + 1);
                    return Err(err("22023", msg, None));
                }
            }
            let json = name == "json_build_object";
            Ok(call(JsonOp::BuildObject { json }, any(args)?, if json { Ty::Is(DataType::Json) } else { JSONB }))
        }
        "jsonb_build_array" | "json_build_array" => {
            let json = name == "json_build_array";
            Ok(call(JsonOp::BuildArray { json }, any(args)?, if json { Ty::Is(DataType::Json) } else { JSONB }))
        }
        "jsonb_typeof" | "json_typeof" | "jsonb_array_length" | "json_array_length" | "jsonb_pretty" => {
            let [a] = <[Typed; 1]>::try_from(args).map_err(|_| missing())?;
            let e = of_type(a, doc_type)?.ok_or_else(missing)?;
            let (op, ty) = match name {
                "jsonb_typeof" | "json_typeof" => (JsonOp::Typeof, TEXT),
                "jsonb_array_length" | "json_array_length" => (JsonOp::ArrayLength, Ty::Is(DataType::Integer)),
                _ => (JsonOp::Pretty, TEXT),
            };
            Ok(call(op, vec![e], ty))
        }
        "jsonb_strip_nulls" | "json_strip_nulls" => {
            let mut args = args.into_iter();
            let (Some(doc), arrays, None) = (args.next(), args.next(), args.next()) else { return Err(missing()) };
            let mut out = vec![of_type(doc, doc_type)?.ok_or_else(missing)?];
            if let Some(a) = arrays {
                out.push(of_type(a, DataType::Boolean)?.ok_or_else(missing)?);
            }
            Ok(call(JsonOp::StripNulls, out, Ty::Is(doc_type)))
        }
        // `json_object(text[] [, text[]])`; składnia ze standardu idzie przez `sqljson.rs`
        "json_object" | "jsonb_object" => {
            if !(1..=2).contains(&args.len()) {
                return Err(missing());
            }
            let args = args.into_iter().map(|a| text_array(a)?.ok_or_else(missing)).collect::<Result<_>>()?;
            Ok(call(JsonOp::FromPairs { json: name == "json_object" }, args, Ty::Is(doc_type)))
        }
        "jsonb_set_lax" => {
            if !(3..=5).contains(&args.len()) {
                return Err(missing());
            }
            let mut rest = args.split_off(3).into_iter();
            let new = of_type(args.remove(2), DataType::Jsonb)?.ok_or_else(missing)?;
            let path = text_array(args.remove(1))?.ok_or_else(missing)?;
            let target = of_type(args.remove(0), DataType::Jsonb)?.ok_or_else(missing)?;
            let create = match rest.next() {
                Some(a) => of_type(a, DataType::Boolean)?.ok_or_else(missing)?,
                None => Bound::Const(Value::Boolean(true)),
            };
            let on_null = match rest.next().map(|a| coerce(a, DataType::Text)).transpose()? {
                Some((e, t, _)) if is_text(t) => e,
                Some(_) => return Err(missing()),
                None => Bound::Const(Value::Text("use_json_null".into())),
            };
            Ok(call(JsonOp::SetLax, vec![target, path, new, create, on_null], JSONB))
        }
        "jsonb_set" | "jsonb_insert" => {
            if !(3..=4).contains(&args.len()) {
                return Err(missing());
            }
            let flag = if args.len() == 4 { Some(coerce(args.remove(3), DataType::Boolean)?) } else { None };
            let new = of_type(args.remove(2), DataType::Jsonb)?.ok_or_else(missing)?;
            let path = text_array(args.remove(1))?.ok_or_else(missing)?;
            let target = of_type(args.remove(0), DataType::Jsonb)?.ok_or_else(missing)?;
            let mut list = vec![target, path, new];
            match flag {
                Some((e, Ty::Is(DataType::Boolean), _)) => list.push(e),
                Some(_) => return Err(missing()),
                None => list.push(Bound::Const(Value::Boolean(name == "jsonb_set"))),
            }
            let op = if name == "jsonb_set" { JsonOp::Set } else { JsonOp::Insert };
            Ok(call(op, list, JSONB))
        }
        _ => {
            // json(b)_extract_path(_text)(dokument, VARIADIC tekst)
            if args.is_empty() {
                return Err(missing());
            }
            let doc = of_type(args.remove(0), doc_type)?.ok_or(missing())?;
            let mut list = vec![doc];
            for a in args {
                match coerce(a, DataType::Text)? {
                    (e, t, _) if is_text(t) => list.push(e),
                    _ => return Err(missing()),
                }
            }
            let text = name.ends_with("_text");
            let ty = if text { TEXT } else { Ty::Is(doc_type) };
            Ok(call(JsonOp::ExtractPath { text }, list, ty))
        }
    }
}

/// Tekst `timestamptz` w JSON-ie ma przesunięcie strefy sesji, więc wynik od niej zależy (indeks → 42P17).
fn zoned_text(args: &[Typed]) {
    for a in args {
        if let Ty::Is(t) = a.1 {
            super::zone::depends_on_types(t, DataType::Text);
        }
    }
}

/// Wywołanie funkcji JSON z `VARIADIC` (`json(b)_build_array`, `json(b)_build_object`, `json(b)_extract_path(_text)`).
pub fn bind_variadic(name: &str, mut args: Vec<Typed>) -> Result<Typed> {
    zoned_text(&args);
    let types: Vec<&str> = args.iter().map(|a| a.1.name()).collect();
    let missing = || no_match(format!("function {name}({}) does not exist", types.join(", ")));
    let doc_type = if name.starts_with("jsonb") { DataType::Jsonb } else { DataType::Json };
    match (name, args.len()) {
        ("jsonb_build_array" | "json_build_array", 1) => {
            if !matches!(args[0].1, Ty::Is(t) if t.is_array()) {
                return Err(sql_err("42804", "VARIADIC argument must be an array"));
            }
            let json = name == "json_build_array";
            let ty = if json { Ty::Is(DataType::Json) } else { JSONB };
            Ok(call(JsonOp::BuildArrayVariadic { json }, vec![args.remove(0).0], ty))
        }
        ("jsonb_build_object" | "json_build_object", 1) => {
            let Ty::Is(t) = args[0].1 else { return Err(sql_err("42804", "VARIADIC argument must be an array")) };
            let Some(elem) = t.element() else { return Err(sql_err("42804", "VARIADIC argument must be an array")) };
            if matches!(elem, DataType::Json | DataType::Jsonb) {
                return Err(err("22023", "argument 1: key must be scalar, not array, composite, or json", None));
            }
            let json = name == "json_build_object";
            let ty = if json { Ty::Is(DataType::Json) } else { JSONB };
            Ok(call(JsonOp::BuildObjectVariadic { json }, vec![args.remove(0).0], ty))
        }
        ("jsonb_extract_path" | "jsonb_extract_path_text" | "json_extract_path" | "json_extract_path_text", 2) => {
            let doc = match coerce(args.remove(0), doc_type)? {
                (e, Ty::Is(x), _) if x == doc_type => e,
                _ => return Err(missing()),
            };
            let Some(arr) = text_array(args.remove(0))? else { return Err(missing()) };
            let text = name.ends_with("_text");
            let ty = if text { TEXT } else { Ty::Is(doc_type) };
            Ok(call(JsonOp::ExtractPathVariadic { text }, vec![doc, arr], ty))
        }
        _ => Err(missing()),
    }
}

pub(crate) fn key_text(v: &Value) -> String {
    match v {
        Value::Text(s) => s.clone(),
        Value::Timestamp(_) | Value::Timestamptz(_) => json::moment_text(v),
        v => v.to_string(),
    }
}

/// Wynik `json_agg` z gotowych fragmentów tekstu JSON.
pub fn agg_json_array(items: Vec<String>, array: bool) -> Value {
    let sep = if array { ", \n " } else { ", " };
    Value::Json(Json::from_stored(format!("[{}]", items.join(sep))))
}

/// Wynik `json_object_agg` z zebranych par `(klucz, tekst wartości JSON)` (zgodny z `json_object_agg_out` w PostgreSQL).
pub fn agg_json_object(pairs: Vec<(String, String)>) -> Value {
    let mut s = String::from("{ ");
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        json::escape(k, &mut s);
        s.push_str(" : ");
        s.push_str(v);
    }
    s.push_str(" }");
    Value::Json(Json::from_stored(s))
}

// ---------------------------------------------------------------- obliczanie

fn jsonb(t: Tree) -> Value {
    Value::Jsonb(t.encode())
}

fn node_value(n: Option<Node>) -> Value {
    n.map_or(Value::Null, |n| Value::Jsonb(n.to_jsonb()))
}

fn text_value(s: Option<String>) -> Value {
    s.map_or(Value::Null, Value::Text)
}

/// Fragment dokumentu `json` pod ścieżką; `text` = jak `->>`.
fn json_at(j: &Json, steps: &[Step], text: bool) -> Result<Value> {
    let parsed = json::parse(j.as_str())?;
    let Some(n) = json::json_find(&parsed, steps) else { return Ok(Value::Null) };
    Ok(if text {
        text_value(json::json_text(j.as_str(), n)?)
    } else {
        Value::Json(Json::from_stored(j.as_str()[n.start..n.end].to_string()))
    })
}

fn array_path(arr: &super::array::Array) -> Vec<Option<String>> {
    arr.elements().iter().map(|v| v.as_str().map(str::to_string)).collect()
}

/// Obiekt z tablicy `{klucz, wartość, ...}` (albo `{{klucz, wartość}, ...}`) lub z dwóch tablic: kluczy i wartości.
fn from_pairs(a: &super::array::Array, values: Option<&super::array::Array>, json: bool) -> Result<Value> {
    let wrong = |msg: &str| Err(err("2202E", msg, None));
    let (na, nb) = (a.dims().len(), values.map_or(0, |b| b.dims().len()));
    let all = a.elements();
    let pairs: Vec<(&Value, &Value)> = match values {
        Some(_) if na > 1 || na != nb => return wrong("wrong number of array subscripts"),
        Some(b) if b.elements().len() != all.len() => return wrong("mismatched array dimensions"),
        Some(b) => all.iter().zip(b.elements()).collect(),
        None if na > 2 => return wrong("wrong number of array subscripts"),
        None if na == 2 && a.dims()[1].len != 2 => return wrong("array must have two columns"),
        None if all.len() % 2 == 1 => return wrong("array must have even number of elements"),
        None => all.as_chunks().0.iter().map(|[k, v]| (k, v)).collect(),
    };
    if pairs.iter().any(|p| p.0.is_null()) {
        return Err(null_key(true, 0));
    }
    if !json {
        let tree = |v: &Value| v.as_str().map_or(Tree::Null, |s| Tree::String(s.into()));
        return Ok(jsonb(Tree::object(pairs.into_iter().map(|(k, v)| (key_text(k), tree(v))).collect())));
    }
    let mut s = String::from("{");
    for (k, v) in pairs {
        if s.len() > 1 {
            s.push_str(", ");
        }
        json::escape(&key_text(k), &mut s);
        s.push_str(" : ");
        json::write_value(v, &mut s)?;
    }
    s.push('}');
    Ok(Value::Json(Json::from_stored(s)))
}

/// Błąd klucza NULL; `json_build_object` i `jsonb_build_object` mają w PostgreSQL różne kody.
pub(super) fn null_key(json: bool, argument: usize) -> crate::Error {
    if json {
        err("22004", "null value not allowed for object key", None)
    } else {
        err("22023", format!("argument {argument}: key must not be null"), None)
    }
}

/// `jsonb_set_lax(cel, ścieżka, wartość, dopisuj, co z NULL-em)`.
#[inline(never)]
fn set_lax(v: &[Value]) -> Result<Value> {
    let bad = || err("22023", "null_value_treatment must be \"delete_key\", \"return_target\", \"use_json_null\", or \"raise_exception\"", None);
    let (Value::Jsonb(target), Value::Array(path), Value::Boolean(create)) = (&v[0], &v[1], &v[3]) else { return Ok(Value::Null) };
    let on_null = v[4].as_str().ok_or_else(bad)?;
    let new = match (&v[2], on_null) {
        (Value::Jsonb(new), _) => new.root().to_tree(),
        (_, "use_json_null") => Tree::Null,
        (_, "delete_key") => return Ok(Value::Jsonb(json::delete_path(target.root(), &array_path(path))?)),
        (_, "return_target") => return Ok(v[0].clone()),
        (_, "raise_exception") => {
            return Err(err("22004", "JSON value must not be null", None)
                .with_detail("Exception was raised because null_value_treatment is \"raise_exception\".")
                .with_hint("To avoid, either change the null_value_treatment argument or ensure that an SQL NULL is not passed."));
        }
        _ => return Err(bad()),
    };
    Ok(Value::Jsonb(json::set(target.root(), &array_path(path), new, *create, None)?))
}

pub fn eval_json(c: &JsonCall, row: &[Value], cx: Subqueries) -> Result<Value> {
    let mut v = Vec::with_capacity(c.args.len());
    for a in &c.args {
        v.push(eval(a, row, cx)?.into_owned());
    }
    if c.op == JsonOp::SetLax {
        return set_lax(&v);
    }
    let strict = !matches!(c.op, JsonOp::BuildObject { .. } | JsonOp::BuildArray { .. });
    if strict && v.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    Ok(match (c.op, v.as_slice()) {
        (JsonOp::Get | JsonOp::GetText, [Value::Jsonb(j), key]) => {
            let n = match key.as_i64() {
                Some(i) => j.root().element(i),
                None => j.root().field(key.as_str().unwrap_or_default()),
            };
            if c.op == JsonOp::Get { node_value(n) } else { text_value(n.and_then(Node::as_text)) }
        }
        (JsonOp::Get | JsonOp::GetText, [Value::Json(j), key]) => {
            let step = match key.as_i64() {
                Some(i) => Step::Index(i),
                None => Step::Key(key.as_str().unwrap_or_default()),
            };
            json_at(j, &[step], c.op == JsonOp::GetText)?
        }
        (JsonOp::Path, [Value::Jsonb(j), Value::Array(arr)]) => node_value(j.root().path(&array_path(arr))),
        (JsonOp::PathText, [Value::Jsonb(j), Value::Array(arr)]) => {
            text_value(j.root().path(&array_path(arr)).and_then(Node::as_text))
        }
        (JsonOp::Path | JsonOp::PathText, [Value::Json(j), Value::Array(arr)]) => {
            let path = array_path(arr);
            match path.iter().map(|p| p.as_deref().map(Step::Path)).collect::<Option<Vec<_>>>() {
                Some(steps) => json_at(j, &steps, c.op == JsonOp::PathText)?,
                None => Value::Null,
            }
        }
        (JsonOp::ExtractPath { text }, [doc, keys @ ..]) => {
            let path: Vec<Option<String>> = keys.iter().map(|k| k.as_str().map(str::to_string)).collect();
            match doc {
                Value::Jsonb(j) => {
                    let n = j.root().path(&path);
                    if text { text_value(n.and_then(Node::as_text)) } else { node_value(n) }
                }
                Value::Json(j) => {
                    let steps: Vec<Step> = path.iter().flatten().map(|p| Step::Path(p)).collect();
                    json_at(j, &steps, text)?
                }
                _ => Value::Null,
            }
        }
        (JsonOp::Contains, [Value::Jsonb(a), Value::Jsonb(b)]) => Value::Boolean(json::contains(a.root(), b.root())),
        (JsonOp::ContainedBy, [Value::Jsonb(a), Value::Jsonb(b)]) => Value::Boolean(json::contains(b.root(), a.root())),
        (JsonOp::Exists, [Value::Jsonb(a), key]) => Value::Boolean(json::exists(a.root(), key.as_str().unwrap_or_default())),
        (JsonOp::ExistsAny, [Value::Jsonb(a), Value::Array(arr)]) => {
            Value::Boolean(arr.elements().iter().filter_map(Value::as_str).any(|k| json::exists(a.root(), k)))
        }
        (JsonOp::ExistsAll, [Value::Jsonb(a), Value::Array(arr)]) => {
            Value::Boolean(arr.elements().iter().all(|v| v.as_str().is_some_and(|k| json::exists(a.root(), k))))
        }
        (JsonOp::Concat, [Value::Jsonb(a), Value::Jsonb(b)]) => Value::Jsonb(json::concat(a.root(), b.root())),
        (JsonOp::Delete, [Value::Jsonb(a), Value::Array(arr)]) => {
            let keys: Vec<&str> = arr.elements().iter().filter_map(Value::as_str).collect();
            Value::Jsonb(json::delete_keys(a.root(), &keys)?)
        }
        (JsonOp::Delete, [Value::Jsonb(a), key]) => Value::Jsonb(match key.as_i64() {
            Some(i) => json::delete_index(a.root(), i)?,
            None => json::delete_keys(a.root(), &[key.as_str().unwrap_or_default()])?,
        }),
        (JsonOp::DeletePath, [Value::Jsonb(a), Value::Array(arr)]) => {
            Value::Jsonb(json::delete_path(a.root(), &array_path(arr))?)
        }
        (JsonOp::ToJsonb, [v]) => jsonb(json::from_value(v)?),
        (JsonOp::ToJson, [v, pretty @ ..]) => {
            let mut s = String::new();
            match pretty {
                [Value::Boolean(true)] => json::write_lines(v, &mut s)?,
                _ => json::write_value(v, &mut s)?,
            }
            Value::Json(Json::from_stored(s))
        }
        (JsonOp::BuildObject { json }, args) => {
            let mut pairs = Vec::with_capacity(args.len() / 2);
            for (i, kv) in args.chunks(2).enumerate() {
                if kv[0].is_null() {
                    return Err(null_key(json, 2 * i + 1));
                }
                pairs.push((key_text(&kv[0]), &kv[1]));
            }
            if json {
                let mut s = String::from("{");
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        s.push_str(", ");
                    }
                    json::escape(k, &mut s);
                    s.push_str(" : ");
                    json::write_value(v, &mut s)?;
                }
                s.push('}');
                Value::Json(Json::from_stored(s))
            } else {
                let pairs = pairs.into_iter().map(|(k, v)| Ok((k, json::from_value(v)?))).collect::<Result<_>>()?;
                jsonb(Tree::object(pairs))
            }
        }
        (JsonOp::BuildArray { json }, args) => {
            if json {
                let mut s = String::from("[");
                for (i, v) in args.iter().enumerate() {
                    if i > 0 {
                        s.push_str(", ");
                    }
                    json::write_value(v, &mut s)?;
                }
                s.push(']');
                Value::Json(Json::from_stored(s))
            } else {
                jsonb(Tree::Array(args.iter().map(json::from_value).collect::<Result<_>>()?))
            }
        }
        (JsonOp::ExtractPathVariadic { text }, [doc, Value::Array(arr)]) => {
            let mut path = Vec::with_capacity(arr.elements().len());
            for k in arr.elements() {
                let Some(s) = k.as_str() else { return Ok(Value::Null) };
                path.push(Some(s.to_string()));
            }
            match doc {
                Value::Jsonb(j) => {
                    let n = j.root().path(&path);
                    if text { text_value(n.and_then(Node::as_text)) } else { node_value(n) }
                }
                Value::Json(j) => {
                    let steps: Vec<Step> = path.iter().filter_map(|p| p.as_deref().map(Step::Path)).collect();
                    json_at(j, &steps, text)?
                }
                _ => Value::Null,
            }
        }
        (JsonOp::BuildObjectVariadic { json }, [arg]) => {
            let items: &[Value] = match arg {
                Value::Array(a) => a.elements(),
                _ => &[],
            };
            if items.len() % 2 == 1 {
                return Err(err("22023", "argument list must have even number of elements", None));
            }
            let mut pairs = Vec::with_capacity(items.len() / 2);
            for (i, kv) in items.chunks(2).enumerate() {
                if kv[0].is_null() {
                    return Err(null_key(json, 2 * i + 1));
                }
                pairs.push((key_text(&kv[0]), &kv[1]));
            }
            if json {
                let mut s = String::from("{");
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        s.push_str(", ");
                    }
                    json::escape(k, &mut s);
                    s.push_str(" : ");
                    json::write_value(v, &mut s)?;
                }
                s.push('}');
                Value::Json(Json::from_stored(s))
            } else {
                let pairs = pairs.into_iter().map(|(k, v)| Ok((k, json::from_value(v)?))).collect::<Result<_>>()?;
                jsonb(Tree::object(pairs))
            }
        }
        (JsonOp::BuildArrayVariadic { json }, [arg]) => {
            let items: &[Value] = match arg {
                Value::Array(a) => a.elements(),
                _ => &[],
            };
            if json {
                let mut s = String::from("[");
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        s.push_str(", ");
                    }
                    json::write_value(v, &mut s)?;
                }
                s.push(']');
                Value::Json(Json::from_stored(s))
            } else {
                jsonb(Tree::Array(items.iter().map(json::from_value).collect::<Result<_>>()?))
            }
        }
        (JsonOp::Typeof, [Value::Jsonb(j)]) => Value::Text(j.root().type_name().into()),
        (JsonOp::Typeof, [Value::Json(j)]) => Value::Text(json::json_type_name(&json::parse(j.as_str())?).into()),
        (JsonOp::ArrayLength, [Value::Jsonb(j)]) => Value::Integer(json::array_length(j.root())?),
        (JsonOp::ArrayLength, [Value::Json(j)]) => {
            let parsed = json::parse(j.as_str())?;
            match &parsed.node {
                json::PNode::Array(items) => Value::Integer(items.len() as i32),
                json::PNode::Object(_) => return Err(err("22023", "cannot get array length of a non-array", None)),
                _ => return Err(err("22023", "cannot get array length of a scalar", None)),
            }
        }
        (JsonOp::Set | JsonOp::Insert, [Value::Jsonb(target), Value::Array(arr), Value::Jsonb(new), Value::Boolean(flag)]) => {
            let path = array_path(arr);
            let new = new.root().to_tree();
            Value::Jsonb(if c.op == JsonOp::Set {
                json::set(target.root(), &path, new, *flag, None)?
            } else {
                json::set(target.root(), &path, new, true, Some(*flag))?
            })
        }
        (JsonOp::StripNulls, [doc, rest @ ..]) => {
            let arrays = matches!(rest, [Value::Boolean(true)]);
            match doc {
                Value::Jsonb(j) => jsonb(json::strip_nulls(j.root().to_tree(), arrays)),
                v => {
                    let text = v.to_string();
                    let mut out = String::new();
                    json::write_without_nulls(&text, &json::parse(&text)?, arrays, &mut out);
                    Value::Json(Json::from_stored(out))
                }
            }
        }
        (JsonOp::FromPairs { json }, [Value::Array(a)]) => from_pairs(a, None, json)?,
        (JsonOp::FromPairs { json }, [Value::Array(a), Value::Array(b)]) => from_pairs(a, Some(b), json)?,
        (JsonOp::Pretty, [Value::Jsonb(j)]) => {
            let mut s = String::new();
            j.root().pretty(&mut s, 0);
            Value::Text(s)
        }
        _ => Value::Null,
    })
}

/// Wynik `jsonb_agg` z zebranych wartości.
pub fn agg_array(items: Vec<Tree>) -> Value {
    jsonb(Tree::Array(items))
}

/// Wynik `jsonb_object_agg` z zebranych par.
pub fn agg_object(pairs: Vec<(String, Tree)>) -> Value {
    jsonb(Tree::object(pairs))
}
