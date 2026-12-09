//! Funkcje zwracające wiersze, użyte w FROM (jak w PostgreSQL: `generate_series`, `unnest`,
//! `jsonb_array_elements`, `jsonb_each`, `jsonb_object_keys` i ich odpowiedniki dla `json`).
//! Zwykła funkcja skalarna w FROM (`FROM doc, to_tsquery('cat') q`) daje jeden wiersz z jedną kolumną.
//!
//! Argumenty mogą odwoływać się do tabel stojących wcześniej w FROM (w PostgreSQL funkcja w FROM
//! jest zawsze LATERAL). Taka funkcja jest wtedy prawą stroną JOIN-a i jest liczona od nowa dla
//! każdego lewego wiersza. Wiersze powstają po jednym (`generate_series(1, 1e12) LIMIT 5` jest tanie).

use super::ast::{Expr, FuncRef};
use super::exec::ColumnInfo;
use super::interval::{self, Interval, IntervalFields};
use super::expr::{Binder, Bound, Subqueries, Ty, Typed, coerce, common_type, eval, output};
use super::json::{self, Json, Jsonb, Kind, PNode, Spanned};
use super::numeric::Numeric;
use super::types::{DataType, Value, parse_text};
use crate::error::{Result, sql_err, sql_err_at};

pub fn is_srf(name: &str) -> bool {
    matches!(
        name,
        "generate_series"
            | "unnest"
            | "jsonb_array_elements"
            | "jsonb_array_elements_text"
            | "json_array_elements"
            | "json_array_elements_text"
            | "jsonb_each"
            | "jsonb_each_text"
            | "json_each"
            | "json_each_text"
            | "jsonb_object_keys"
            | "json_object_keys"
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Func {
    /// Typ wyniku: `integer`, `bigint`, `numeric`, `timestamp` albo `timestamptz` (krok to wtedy `interval`).
    Series(DataType),
    /// `json(b)_array_elements(_text)`; `json` = dokument typu `json`, `text` = wynik jako tekst.
    Elements { json: bool, text: bool },
    Each { json: bool, text: bool },
    Keys { json: bool },
    Unnest,
    /// Zwykła funkcja skalarna w FROM (np. `to_tsquery(...) q`): jeden wiersz z jej wynikiem (`args[0]`).
    Scalar,
}

#[derive(Debug, Clone)]
pub struct FuncScan {
    pub func: Func,
    pub name: String,
    /// Argumenty; w `unnest` elementy wszystkich tablic po kolei.
    pub args: Vec<Bound>,
    /// `unnest`: liczba elementów każdej tablicy (`None` = tablica NULL).
    pub arrays: Vec<Option<usize>>,
    pub ordinality: bool,
    /// Argumenty czytają kolumny lewej strony JOIN-a (numerowane od początku jej wiersza).
    pub lateral: bool,
}

impl FuncScan {
    /// Czy wynik ma jedną kolumnę nazwaną jak funkcja (alias zmienia wtedy też nazwę kolumny).
    pub fn is_scalar(&self) -> bool {
        matches!(self.func, Func::Series(_) | Func::Keys { .. } | Func::Scalar) || (self.func == Func::Unnest && self.arrays.len() == 1)
    }
}

/// Opis funkcji z FROM: plan i kolumny wyniku (bez aliasów).
pub fn bind(b: &Binder, f: &FuncRef) -> Result<(FuncScan, Vec<ColumnInfo>)> {
    let name = f.name.text.as_str();
    if !is_srf(name) {
        return scalar(b, f);
    }
    let (func, args, arrays, columns) = match name {
        "generate_series" => {
            let (args, ty) = series(b, name, &f.args)?;
            (Func::Series(ty), args, Vec::new(), vec![column(name, ty)])
        }
        "unnest" => {
            let (args, arrays, types) = unnest(b, &f.args)?;
            (Func::Unnest, args, arrays, types.into_iter().map(|t| column("unnest", t)).collect())
        }
        _ => {
            let json = name.starts_with("json_");
            let doc = if json { DataType::Json } else { DataType::Jsonb };
            let rest = name.trim_start_matches("jsonb_").trim_start_matches("json_");
            let text = rest.ends_with("_text");
            let value = if text { DataType::Text } else { doc };
            let (func, columns) = match rest {
                "array_elements" | "array_elements_text" => (Func::Elements { json, text }, vec![column("value", value)]),
                "each" | "each_text" => (Func::Each { json, text }, vec![column("key", DataType::Text), column("value", value)]),
                _ => (Func::Keys { json }, vec![column(name, DataType::Text)]),
            };
            let bound = bind_all(b, &f.args)?;
            let wrong = || missing(name, &bound);
            let [arg] = <[Typed; 1]>::try_from(bound.clone()).map_err(|_| wrong())?;
            let (e, t) = coerce(arg, doc)?;
            if t != Ty::Is(doc) {
                return Err(wrong());
            }
            (func, vec![e], Vec::new(), columns)
        }
    };
    let scan = FuncScan { func, name: name.into(), args, arrays, ordinality: f.ordinality, lateral: false };
    Ok((scan, columns))
}

/// Funkcja skalarna w FROM daje jeden wiersz z jedną kolumną nazwaną jak funkcja (jak w PostgreSQL).
fn scalar(b: &Binder, f: &FuncRef) -> Result<(FuncScan, Vec<ColumnInfo>)> {
    let name = f.name.text.as_str();
    if super::expr::is_aggregate(name) {
        return Err(sql_err_at("42803", "aggregate functions are not allowed in functions in FROM", f.name.pos));
    }
    let call = Expr::Call { name: name.into(), args: f.args.clone(), star: false, distinct: false, pos: f.name.pos };
    let (e, ty) = b.output(&call)?;
    let scan = FuncScan { func: Func::Scalar, name: name.into(), args: vec![e], arrays: Vec::new(), ordinality: f.ordinality, lateral: false };
    Ok((scan, vec![column(name, ty)]))
}

fn column(name: &str, data_type: DataType) -> ColumnInfo {
    ColumnInfo { name: name.into(), data_type }
}

fn bind_all(b: &Binder, args: &[Expr]) -> Result<Vec<Typed>> {
    args.iter().map(|a| b.bind(a)).collect()
}

fn missing(name: &str, args: &[Typed]) -> crate::error::Error {
    let types: Vec<&str> = args.iter().map(|a| a.1.name()).collect();
    sql_err("42883", format!("function {name}({}) does not exist", types.join(", ")))
}

/// `generate_series(start, stop [, step])` dla liczb całkowitych i `numeric`.
fn series(b: &Binder, name: &str, args: &[Expr]) -> Result<(Vec<Bound>, DataType)> {
    let bound = bind_all(b, args)?;
    if !(2..=3).contains(&bound.len()) {
        return Err(missing(name, &bound));
    }
    let known: Vec<DataType> = bound.iter().filter_map(|a| if let Ty::Is(t) = a.1 { Some(t) } else { None }).collect();
    if known.is_empty() {
        let types = vec!["unknown"; bound.len()].join(", ");
        return Err(sql_err("42725", format!("function {name}({types}) is not unique")));
    }
    let ty = if known.iter().all(|t| matches!(t, DataType::SmallInt | DataType::Integer)) {
        DataType::Integer
    } else if known.iter().all(|t| matches!(t, DataType::SmallInt | DataType::Integer | DataType::BigInt)) {
        DataType::BigInt
    } else if known.iter().all(|t| t.is_number() && !t.is_float()) {
        DataType::Numeric(None)
    } else if bound.len() == 3 && (known.iter().any(|t| t.is_moment()) || matches!(bound[2].1, Ty::Is(DataType::Interval(..)))) {
        // jak w PostgreSQL: timestamptz (typ preferowany), chyba że obie chwile to timestamp
        let ty = match known.iter().filter(|t| t.is_moment()).all(|t| matches!(t, DataType::Timestamp(_))) {
            true if known.iter().any(|t| t.is_moment()) => DataType::Timestamp(6),
            _ => DataType::Timestamptz(6),
        };
        let mut bound = bound;
        let step = bound.pop().ok_or_else(|| missing(name, &[]))?;
        let mut out = Vec::with_capacity(3);
        for a in bound {
            let (e, t) = output(coerce(a, ty)?)?;
            if !t.is_moment() {
                return Err(sql_err("42883", format!("function {name}({}, ...) does not exist", t.base_name())));
            }
            out.push(if t == ty { e } else { Bound::Cast { expr: Box::new(e), to: ty, explicit: false } });
        }
        match output(coerce(step, DataType::Interval(IntervalFields::All, None))?)? {
            (e, DataType::Interval(..)) => out.push(e),
            (_, t) => return Err(sql_err("42883", format!("function {name}(timestamp, timestamp, {}) does not exist", t.base_name()))),
        }
        return Ok((out, ty));
    } else {
        return Err(missing(name, &bound));
    };
    let mut out = Vec::with_capacity(bound.len());
    for a in bound {
        let (e, t) = output(coerce(a, ty)?)?;
        out.push(if t == ty { e } else { Bound::Cast { expr: Box::new(e), to: ty, explicit: false } });
    }
    Ok((out, ty))
}

/// Elementy wszystkich tablic po kolei, ich liczby (`None` = NULL) i typy elementów.
type Arrays = (Vec<Bound>, Vec<Option<usize>>, Vec<DataType>);

/// `unnest(tablica, ...)`. Tablic jeszcze nie ma jako typu, więc argument to `ARRAY[...]`
/// albo literał `'{...}'::typ[]` – elementy stają się zwykłymi wyrażeniami.
fn unnest(b: &Binder, args: &[Expr]) -> Result<Arrays> {
    if args.is_empty() {
        return Err(sql_err("42883", "function unnest() does not exist"));
    }
    let (mut elements, mut arrays, mut types) = (Vec::new(), Vec::new(), Vec::new());
    let unsupported = || sql_err("0A000", "arrays are not supported yet: unnest accepts only ARRAY[...] or a literal '{...}'::type[]");
    for a in args {
        let (items, ty): (Option<Vec<Bound>>, DataType) = match a {
            Expr::Array(list, pos) => {
                if list.is_empty() {
                    return Err(sql_err_at("42P18", "cannot determine type of empty array", *pos));
                }
                let (items, t) = common_type(bind_all(b, list)?, "ARRAY")?;
                (Some(items), t)
            }
            Expr::ArrayCast { expr, to, pos } => match &**expr {
                Expr::Array(list, _) => {
                    let cast = |e: &Expr| b.output(&Expr::Cast { expr: Box::new(e.clone()), to: *to, pos: *pos }).map(|o| o.0);
                    (Some(list.iter().map(cast).collect::<Result<_>>()?), *to)
                }
                Expr::String(s) => {
                    let parse = |v: Option<String>| -> Result<Bound> {
                        Ok(Bound::Const(match v {
                            None => Value::Null,
                            Some(v) => parse_text(&v, *to)?,
                        }))
                    };
                    (Some(json::parse_text_array(s)?.into_iter().map(parse).collect::<Result<_>>()?), *to)
                }
                Expr::Null => (None, *to),
                _ => return Err(unsupported()),
            },
            Expr::String(_) | Expr::Null => return Err(sql_err("42725", "function unnest(unknown) is not unique")),
            _ => return Err(unsupported()),
        };
        arrays.push(items.as_ref().map(Vec::len));
        elements.extend(items.into_iter().flatten());
        types.push(ty);
    }
    Ok((elements, arrays, types))
}

// ---------------------------------------------------------------- wykonanie

/// Odczyt wierszy jednej funkcji dla jednego zestawu argumentów.
pub struct Scan {
    rows: Rows,
    /// Numer ostatniego wiersza (WITH ORDINALITY).
    n: i64,
}

enum Rows {
    Done,
    Ints { cur: i64, stop: i64, step: i64, big: bool },
    Numeric { cur: Numeric, stop: Numeric, step: Numeric },
    /// Kolejne chwile co interwał (następna liczona od razu, jak w PostgreSQL – poza zakresem dat to błąd).
    Moments { cur: i64, stop: i64, step: Interval, tz: bool },
    Jsonb { doc: Jsonb, i: usize },
    Json { text: Json, items: Vec<(Option<String>, Spanned)>, i: usize },
    Unnest { arrays: Vec<Vec<Value>>, i: usize, len: usize },
    One(Option<Value>),
}

fn invalid(msg: String) -> crate::error::Error {
    sql_err("22023", msg)
}

impl Scan {
    /// Liczy argumenty na wierszu `row` (lewa strona JOIN-a albo pusty).
    pub fn start(f: &FuncScan, row: &[Value], cx: Subqueries) -> Result<Scan> {
        let mut args = Vec::with_capacity(f.args.len());
        for a in &f.args {
            args.push(eval(a, row, cx)?.into_owned());
        }
        let rows = match f.func {
            Func::Unnest => {
                let mut values = args.into_iter();
                let arrays: Vec<Vec<Value>> = f.arrays.iter().map(|n| values.by_ref().take(n.unwrap_or(0)).collect()).collect();
                let len = arrays.iter().map(Vec::len).max().unwrap_or(0);
                Rows::Unnest { arrays, i: 0, len }
            }
            // jeden wiersz, także z NULL-em (jak w PostgreSQL)
            Func::Scalar => Rows::One(args.pop()),
            _ if args.iter().any(Value::is_null) => Rows::Done,
            Func::Series(ty) => {
                let zero = || invalid("step size cannot equal zero".into());
                match ty {
                    DataType::Timestamp(_) | DataType::Timestamptz(_) => {
                        let m = |i: usize| args[i].as_moment().unwrap_or_default();
                        let Value::Interval(step) = args[2] else { return Ok(Scan { rows: Rows::Done, n: 0 }) };
                        if step.span() == 0 {
                            return Err(zero());
                        }
                        Rows::Moments { cur: m(0), stop: m(1), step, tz: matches!(ty, DataType::Timestamptz(_)) }
                    }
                    DataType::Numeric(_) => {
                        let mut n = args.into_iter().map(|v| match v {
                            Value::Numeric(n) => n,
                            _ => Numeric::default(),
                        });
                        let (cur, stop) = (n.next().unwrap_or_default(), n.next().unwrap_or_default());
                        let step = n.next().unwrap_or_else(|| Numeric::from_f64(1.0).unwrap_or_default());
                        if step.is_zero() {
                            return Err(zero());
                        }
                        Rows::Numeric { cur, stop, step }
                    }
                    _ => {
                        let int = |v: &Value| match v {
                            Value::SmallInt(n) => *n as i64,
                            Value::Integer(n) => *n as i64,
                            Value::BigInt(n) => *n,
                            _ => 0,
                        };
                        let step = args.get(2).map_or(1, int);
                        if step == 0 {
                            return Err(zero());
                        }
                        Rows::Ints { cur: int(&args[0]), stop: int(&args[1]), step, big: ty == DataType::BigInt }
                    }
                }
            }
            Func::Elements { json: false, .. } | Func::Each { json: false, .. } | Func::Keys { json: false } => {
                let Some(Value::Jsonb(doc)) = args.pop() else { return Ok(Scan { rows: Rows::Done, n: 0 }) };
                let wrong = match (f.func, doc.root().kind()) {
                    (Func::Elements { .. }, Kind::Array(_)) | (Func::Each { .. } | Func::Keys { .. }, Kind::Object(_)) => None,
                    (Func::Elements { .. }, Kind::Object(_)) => Some("cannot extract elements from an object".to_string()),
                    (Func::Elements { .. }, _) => Some("cannot extract elements from a scalar".to_string()),
                    (Func::Each { .. }, _) => Some(format!("cannot call {} on a non-object", f.name)),
                    (_, Kind::Array(_)) => Some("cannot call jsonb_object_keys on an array".to_string()),
                    _ => Some("cannot call jsonb_object_keys on a scalar".to_string()),
                };
                if let Some(msg) = wrong {
                    return Err(invalid(msg));
                }
                Rows::Jsonb { doc, i: 0 }
            }
            _ => {
                let Some(Value::Json(text)) = args.pop() else { return Ok(Scan { rows: Rows::Done, n: 0 }) };
                let parsed = json::parse(text.as_str())?;
                let items = match (f.func, parsed.node) {
                    (Func::Elements { .. }, PNode::Array(items)) => items.into_iter().map(|s| (None, s)).collect(),
                    (Func::Elements { .. }, PNode::Object(_)) => return Err(invalid("cannot extract elements from an object".into())),
                    (Func::Elements { .. }, _) => return Err(invalid("cannot extract elements from a scalar".into())),
                    (_, PNode::Object(pairs)) => pairs.into_iter().map(|(k, s)| (Some(k), s)).collect(),
                    (Func::Each { .. }, PNode::Array(_)) => return Err(invalid("cannot deconstruct an array as an object".into())),
                    (Func::Each { .. }, _) => return Err(invalid("cannot deconstruct a scalar".into())),
                    (_, PNode::Array(_)) => return Err(invalid("cannot call json_object_keys on an array".into())),
                    _ => return Err(invalid("cannot call json_object_keys on a scalar".into())),
                };
                Rows::Json { text, items, i: 0 }
            }
        };
        Ok(Scan { rows, n: 0 })
    }

    /// Następny wiersz (z numerem, gdy WITH ORDINALITY).
    pub fn next(&mut self, f: &FuncScan) -> Result<Option<Vec<Value>>> {
        let Some(mut row) = self.rows.next(f.func)? else { return Ok(None) };
        self.n += 1;
        if f.ordinality {
            row.push(Value::BigInt(self.n));
        }
        Ok(Some(row))
    }
}

impl Rows {
    fn next(&mut self, func: Func) -> Result<Option<Vec<Value>>> {
        let row = match self {
            Rows::Done => return Ok(None),
            Rows::One(v) => match v.take() {
                Some(v) => vec![v],
                None => return Ok(None),
            },
            Rows::Ints { cur, stop, step, big } => {
                if (*step > 0 && *cur > *stop) || (*step < 0 && *cur < *stop) {
                    return Ok(None);
                }
                let (v, big) = (*cur, *big);
                // przekroczenie zakresu kończy serię (jak w PostgreSQL); dla integer liczymy w i64,
                // a stop mieści się w i32, więc następna wartość i tak kończy serię
                match v.checked_add(*step) {
                    Some(n) => *cur = n,
                    None => *self = Rows::Done,
                }
                vec![if big { Value::BigInt(v) } else { Value::Integer(v as i32) }]
            }
            Rows::Numeric { cur, stop, step } => {
                let done = if step.is_negative() { *cur < *stop } else { *cur > *stop };
                if done {
                    return Ok(None);
                }
                let next = cur.add(step)?;
                vec![Value::Numeric(std::mem::replace(cur, next))]
            }
            Rows::Moments { cur, stop, step, tz } => {
                let t = *cur;
                if (step.span() > 0 && t > *stop) || (step.span() < 0 && t < *stop) {
                    return Ok(None);
                }
                *cur = interval::add_to_timestamp(t, step)?;
                vec![if *tz { Value::Timestamptz(t) } else { Value::Timestamp(t) }]
            }
            Rows::Jsonb { doc, i } => {
                let root = doc.root();
                let row = match (root.kind(), func) {
                    (Kind::Array(a), Func::Elements { text, .. }) if *i < a.n => vec![node_value(a.get(*i), text)],
                    (Kind::Object(o), Func::Each { text, .. }) if *i < o.n => {
                        vec![Value::Text(o.key(*i).into()), node_value(o.value(*i), text)]
                    }
                    (Kind::Object(o), Func::Keys { .. }) if *i < o.n => vec![Value::Text(o.key(*i).into())],
                    _ => return Ok(None),
                };
                *i += 1;
                row
            }
            Rows::Json { text, items, i } => {
                let Some((key, s)) = items.get(*i) else { return Ok(None) };
                *i += 1;
                let value = || -> Result<Value> {
                    Ok(match func {
                        Func::Elements { text: true, .. } | Func::Each { text: true, .. } => {
                            json::json_text(text.as_str(), s)?.map_or(Value::Null, Value::Text)
                        }
                        _ => Value::Json(Json::from_stored(text.as_str()[s.start..s.end].to_string())),
                    })
                };
                match (func, key) {
                    (Func::Keys { .. }, Some(k)) => vec![Value::Text(k.clone())],
                    (Func::Each { .. }, Some(k)) => vec![Value::Text(k.clone()), value()?],
                    _ => vec![value()?],
                }
            }
            Rows::Unnest { arrays, i, len } => {
                if *i == *len {
                    return Ok(None);
                }
                *i += 1;
                arrays.iter_mut().map(|a| a.get_mut(*i - 1).map_or(Value::Null, |v| std::mem::replace(v, Value::Null))).collect()
            }
        };
        Ok(Some(row))
    }
}

/// Element `jsonb` jako `jsonb` albo tekst (`->>`; `null` daje NULL).
fn node_value(n: json::Node, text: bool) -> Value {
    match text {
        true => n.as_text().map_or(Value::Null, Value::Text),
        false => Value::Jsonb(n.to_jsonb()),
    }
}
