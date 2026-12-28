//! Funkcje zwracające wiersze: wiązanie i wiersze. Tu użycie w FROM (w liście SELECT – `expand.rs`) (jak w PostgreSQL: `generate_series`, `unnest`,
//! `jsonb_array_elements`, `jsonb_each`, `jsonb_object_keys` i ich odpowiedniki dla `json`).
//! Zwykła funkcja skalarna w FROM (`FROM doc, to_tsquery('cat') q`) daje jeden wiersz z jedną kolumną.
//!
//! Argumenty mogą odwoływać się do tabel stojących wcześniej w FROM (w PostgreSQL funkcja w FROM
//! jest zawsze LATERAL). Taka funkcja jest wtedy prawą stroną JOIN-a i jest liczona od nowa dla
//! każdego lewego wiersza. Wiersze powstają po jednym (`generate_series(1, 1e12) LIMIT 5` jest tanie).

use super::ast::{Expr, FuncRef, ReturnType};
use super::collation::Derivation;
use super::exec::ColumnInfo;
use super::interval::{self, Interval, IntervalFields};
use super::expr::{Binder, Bound, Lookup, Subqueries, Ty, Typed, coerce, eval, output};
use super::json::{self, Json, Jsonb, Kind, PNode, Spanned};
use super::numeric::Numeric;
use super::record::Shape;
use super::routine::{self, Function, UserCall};
use super::sqljson::{self, Source};
use super::tsset::{self, TextSet};
use super::types::{DataType, Value};
use super::zone::{self, Zone};
use crate::error::{Result, sql_err, sql_err_at, no_match};
use std::sync::Arc;

pub fn is_srf(name: &str) -> bool {
    matches!(
        name,
        "generate_series"
            | "generate_subscripts"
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
            | "regexp_matches"
            | "regexp_split_to_table"
            | "string_to_table"
            | "jsonb_path_query"
            | "jsonb_path_query_tz"
            | "pg_listening_channels"
    ) || tsset::named(name).is_some()
        || sqljson::is_set(name)
        || super::pg::is_set(name)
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
    /// `generate_subscripts(tablica, wymiar [, wstecz])`
    Subscripts,
    /// `regexp_matches(tekst, wzorzec [, flagi])` – wiersz na dopasowanie (tablica przechwytów).
    RegexpMatches,
    /// `regexp_split_to_table(tekst, wzorzec [, flagi])` – wiersz na kawałek.
    RegexpSplitTable,
    /// `jsonb_path_query(_tz)(jsonb, jsonpath [, vars [, silent]])` – wiersz na element wyniku; `tz` = wolno użyć strefy sesji.
    JsonpathQuery { tz: bool },
    /// `ts_debug`, `ts_stat`, `unnest(tsvector)` i podobne.
    Text(TextSet),
    /// Zwykła funkcja skalarna w FROM (np. `to_tsquery(...) q`): jeden wiersz z jej wynikiem (`args[0]`).
    Scalar,
    /// Funkcja użytkownika, która zwraca wiersze; `args[0]` to jej wywołanie ([`Bound::User`]).
    User,
    /// `ROWS FROM (f(...), g(...))`: funkcje z [`FuncScan::parts`], wiersz obok wiersza.
    Several,
    /// `JSON_TABLE`, `json(b)_to_record(set)`, `json(b)_populate_record(set)`: wiersze daje [`FuncScan::source`].
    Json,
}

/// Jedna z funkcji `ROWS FROM`: bierze kolejne `args` argumentów, a daje `width` kolumn.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    func: Func,
    name: String,
    args: usize,
    width: usize,
    source: Option<Arc<Source>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FuncScan {
    pub func: Func,
    pub name: String,
    /// Argumenty (w `unnest` – tablice).
    pub args: Vec<Bound>,
    pub ordinality: bool,
    /// Argumenty czytają kolumny lewej strony JOIN-a (numerowane od początku jej wiersza).
    pub lateral: bool,
    pub parts: Vec<Part>,
    /// Poza FROM funkcja z kilkoma kolumnami daje jedną wartość: wiersz o tych polach.
    pub shape: Option<Arc<Shape>>,
    pub source: Option<Arc<Source>>,
}

impl FuncScan {
    fn new(func: Func, name: &str, args: Vec<Bound>, ordinality: bool) -> FuncScan {
        FuncScan { func, name: name.into(), args, ordinality, lateral: false, parts: Vec::new(), shape: None, source: None }
    }

    pub fn json(name: &str, args: Vec<Bound>, ordinality: bool, source: Source) -> FuncScan {
        FuncScan { source: Some(Arc::new(source)), ..FuncScan::new(Func::Json, name, args, ordinality) }
    }

    /// Czy nazwa funkcji w FROM znaczy samą wartość, a nie wiersz? Tak jest, gdy wynikiem jest jedna wartość (także `value`
    /// z `jsonb_array_elements`). `columns` = liczba kolumn wyniku.
    pub fn is_value(&self, columns: usize) -> bool {
        let row = matches!(self.args.as_slice(), [Bound::User(c)] if c.func.return_type == ReturnType::Record);
        columns == 1 && !self.ordinality && !row && self.func != Func::Json
    }

    /// Czy wynik ma jedną kolumnę nazwaną jak funkcja (alias zmienia wtedy też nazwę kolumny).
    pub fn is_scalar(&self) -> bool {
        if let (Func::Scalar | Func::User, [Bound::User(c)]) = (self.func, self.args.as_slice()) {
            // nazwa nadana przez parametr `OUT` albo kolumnę tabeli zostaje
            return c.func.out_name().is_none() && c.func.return_type != ReturnType::Record;
        }
        matches!(self.func, Func::Series(_) | Func::Subscripts | Func::Keys { .. } | Func::Scalar | Func::RegexpMatches | Func::RegexpSplitTable | Func::JsonpathQuery { .. })
            || (self.func == Func::Unnest && self.args.len() == 1)
    }
}

/// Opis funkcji z FROM: plan i kolumny wyniku (bez aliasów).
pub fn bind(b: &Binder, f: &FuncRef) -> Result<(FuncScan, Vec<ColumnInfo>, Vec<Derivation>)> {
    if f.others.is_empty() {
        return bind_one(b, f);
    }
    let mut scan = FuncScan::new(Func::Several, "ROWS FROM", Vec::new(), f.ordinality);
    let (mut columns, mut derivs) = (Vec::new(), Vec::new());
    for one in std::iter::once(f).chain(&f.others) {
        let (s, c, mut d) = bind_one(b, one)?;
        // brak listy = domyślne sortowania
        c.iter().skip(d.len()).map(|c| c.data_type).collect::<Vec<_>>().into_iter().for_each(|t| d.push(Derivation::None.fit(t)));
        scan.parts.push(Part { func: s.func, name: s.name, args: s.args.len(), width: c.len(), source: s.source });
        scan.args.extend(s.args);
        columns.extend(c);
        derivs.extend(d);
    }
    Ok((scan, columns, derivs))
}

fn bind_one(b: &Binder, f: &FuncRef) -> Result<(FuncScan, Vec<ColumnInfo>, Vec<Derivation>)> {
    let name = f.name.name.text.as_str();
    let builtin = f.name.schema_str().is_none_or(|s| s == "pg_catalog" || s == "information_schema" && super::pg::is_set(name));
    let from_json = match &f.json_table {
        Some(t) if t.xml => Some(b.xml_table(&f.args, t)?),
        Some(t) => Some(b.json_table(&f.args, t)?),
        None if builtin && !f.variadic && (sqljson::is_set(name) || sqljson::is_function(name) && !name.ends_with("_valid")) => Some(b.record_source(f)?),
        None => None,
    };
    if let Some((args, source, columns, derivs)) = from_json {
        return Ok((FuncScan::json(name, args, f.ordinality, source), columns, derivs));
    }
    if !builtin || !is_srf(name) {
        return scalar(b, f);
    }
    only_for_records(f)?;
    let args = b.bind_all(&f.args)?;
    if let Some(schema) = b.extension_schema(name, &args)? {
        let mut own = f.clone();
        own.name.schema = Some(schema);
        return user(b, &own);
    }
    bind_with(b.session, name, args, f.ordinality)
}

/// Lista kolumn z typami ma sens tylko przy funkcji, która sama ich nie zna.
fn only_for_records(f: &FuncRef) -> Result<()> {
    match f.fields.first() {
        Some(d) => Err(sql_err_at("42601", "a column definition list is only allowed for functions returning \"record\"", d.name.pos)),
        None => Ok(()),
    }
}

/// Funkcja zwracająca wiersze ze związanymi już argumentami (wiązanie w środku kładłoby dużą ramkę stosu na każdym poziomie zagnieżdżenia).
pub fn bind_with(session: Option<&dyn Lookup>, name: &str, bound: Vec<Typed>, ordinality: bool) -> Result<(FuncScan, Vec<ColumnInfo>, Vec<Derivation>)> {
    // sortowania kolumn wyniku; puste = domyślne
    let mut derivs = Vec::new();
    let (func, args, columns) = match name {
        "generate_series" => {
            let (args, ty) = series(name, bound)?;
            (Func::Series(ty), args, vec![column(name, ty)])
        }
        "generate_subscripts" => {
            let args = subscripts(bound)?;
            (Func::Subscripts, args, vec![column(name, DataType::Integer)])
        }
        _ if let Some(set) = tsset::named(name).or((name == "unnest" && tsset::vector_type(&bound)).then_some(TextSet::Unnest)) => {
            let (args, columns) = tsset::bind(set, name, bound)?;
            (Func::Text(set), args, columns.into_iter().map(|(n, t)| column(n, t)).collect())
        }
        "unnest" => {
            let (args, types, d) = unnest(bound)?;
            derivs = d;
            (Func::Unnest, args, types.into_iter().map(|t| column("unnest", t)).collect())
        }
        "string_to_table" => {
            let shown = missing(name, &bound);
            let (e, _, d) = super::arrayfn::bind_call("string_to_array", bound).map_err(|e| if e.sqlstate() == "42883" { shown } else { e })?;
            derivs = vec![d];
            (Func::Unnest, vec![e], vec![column(name, DataType::Text)])
        }
        "pg_listening_channels" => {
            let shown = missing(name, &bound);
            let (e, ..) = super::builtin::bind(name, bound)?.ok_or(shown)?;
            (Func::Unnest, vec![e], vec![column(name, DataType::Text)])
        }
        _ if super::pg::is_set(name) => {
            let session = session.ok_or_else(|| sql_err("0A000", format!("cannot use {name}() here")))?;
            let (args, columns) = super::pg::set(session, name, bound)?;
            (Func::Unnest, args, columns.into_iter().map(|(n, t)| column(n, t)).collect())
        }
        "regexp_matches" | "regexp_split_to_table" => {
            if !(2..=3).contains(&bound.len()) || bound.iter().any(|a| super::func::text(a.clone()).is_none()) {
                return Err(missing(name, &bound));
            }
            let args: Vec<Bound> = bound.into_iter().map(|a| super::func::text(a).unwrap()).collect();
            let (func, ty) = match name {
                "regexp_matches" => (Func::RegexpMatches, DataType::Text.array_of()),
                _ => (Func::RegexpSplitTable, DataType::Text),
            };
            (func, args, vec![column(name, ty)])
        }
        "jsonb_path_query" | "jsonb_path_query_tz" => {
            let args = super::func::path_args_checked(bound.clone())?.ok_or_else(|| missing(name, &bound))?;
            (Func::JsonpathQuery { tz: name.ends_with("_tz") }, args, vec![column(name, DataType::Jsonb)])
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
            let wrong = || missing(name, &bound);
            let [arg] = <[Typed; 1]>::try_from(bound.clone()).map_err(|_| wrong())?;
            let (e, t, _) = coerce(arg, doc)?;
            if t != Ty::Is(doc) {
                return Err(wrong());
            }
            (func, vec![e], columns)
        }
    };
    let scan = FuncScan::new(func, name, args, ordinality);
    Ok((scan, columns, derivs))
}

/// Funkcja skalarna w FROM daje jeden wiersz z jedną kolumną nazwaną jak funkcja (jak w PostgreSQL).
fn scalar(b: &Binder, f: &FuncRef) -> Result<(FuncScan, Vec<ColumnInfo>, Vec<Derivation>)> {
    let name = f.name.name.text.as_str();
    if f.name.schema_str().is_some_and(|s| s != "pg_catalog") {
        return user(b, f);
    }
    if super::expr::is_aggregate(name) {
        return Err(sql_err_at("42803", "aggregate functions are not allowed in functions in FROM", f.name.pos()));
    }
    if !routine::is_builtin(name) && f.name.schema.is_none() {
        return user(b, f);
    }
    only_for_records(f)?;
    let call = Expr::Call {
        schema: f.name.schema.clone(),
        name: name.into(),
        args: f.args.clone(),
        star: false,
        distinct: false,
        variadic: f.variadic,
        agg: None,
        pos: f.name.pos(),
    };
    let (e, ty, d) = b.output_with_derivation(&call)?;
    let scan = FuncScan::new(Func::Scalar, name, vec![e], f.ordinality);
    Ok((scan, vec![column(name, ty)], vec![d]))
}

/// Funkcja użytkownika w FROM.
#[inline(never)]
fn user(b: &Binder, f: &FuncRef) -> Result<(FuncScan, Vec<ColumnInfo>, Vec<Derivation>)> {
    let name = f.name.name.text.as_str();
    let call = b.call_args(&f.args, f.variadic)?;
    // konstruktor zakresu użytkownika
    let missing_list = || sql_err_at("42601", "a column definition list is required for functions returning \"record\"", f.name.pos());
    let call = match b.range_constructor(f.name.schema.as_ref(), name, &call, f.name.pos())? {
        Some((kind, multi)) => {
            let (e, _, d) = b.new_range(kind, multi, name, call)?;
            let ty = if multi { DataType::Multirange(kind) } else { DataType::Range(kind) };
            return Ok((FuncScan::new(Func::Scalar, name, vec![e], f.ordinality), vec![column(name, ty)], vec![d]));
        }
        None => call,
    };
    let base_saved = (name == "populate_record" && f.args.len() == 2 && call.args.len() == 2 && call.names.is_empty()).then(|| call.args[0].clone());
    let (mut func, args) = b.choose(f.name.schema.as_ref(), name, call, f.name.pos())?;
    if func.body == super::extension::hstore::POPULATE_ID
        && let Some(base) = base_saved
    {
        let h = (args[1].clone(), Ty::Is(DataType::Base(super::base_type::BaseKind::Hstore)), Derivation::None);
        let (bound, source, columns, derivs) = b.hstore_record_source(f, vec![base, h])?;
        return Ok((FuncScan::json(name, bound, f.ordinality, source), columns, derivs));
    }
    match func.native().filter(|d| d.needs_columns()) {
        Some(_) if f.fields.is_empty() => return Err(missing_list()),
        Some(def) => func = Arc::new(func.with_columns(def, b.defined_columns(&f.fields)?)),
        None => only_for_records(f)?,
    }
    let scan = user_scan(func, args, f.ordinality);
    let Bound::User(c) = &scan.args[0] else { unreachable!("just built") };
    let columns = match c.func.outs.is_empty() {
        true => vec![column(c.func.name(), DataType::Text)], // `void`
        false => c.func.outs.iter().map(|o| column(&o.0, o.1)).collect(),
    };
    Ok((scan, columns, Vec::new()))
}

pub fn user_scan(func: Arc<Function>, args: Vec<Bound>, ordinality: bool) -> FuncScan {
    let kind = if func.returns_rows() { Func::User } else { Func::Scalar };
    let name = func.name().to_string();
    FuncScan::new(kind, &name, vec![Bound::User(Box::new(UserCall { func, args }))], ordinality)
}

fn column(name: &str, data_type: DataType) -> ColumnInfo {
    ColumnInfo { name: name.into(), data_type }
}

fn missing(name: &str, args: &[Typed]) -> crate::error::Error {
    let types: Vec<_> = args.iter().map(|a| a.1.name()).collect();
    no_match(format!("function {name}({}) does not exist", types.join(", ")))
}

/// `generate_series(start, stop [, step [, strefa]])` dla liczb całkowitych, `numeric` i chwil.
fn series(name: &str, bound: Vec<Typed>) -> Result<(Vec<Bound>, DataType)> {
    // czwarty argument (strefa) jest tylko w wariancie `timestamptz`
    if bound.len() == 4 {
        return series_in_zone(name, bound);
    }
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
                return Err(no_match(format!("function {name}({}, ...) does not exist", t.shown())));
            }
            out.push(if t == ty { e } else { Bound::Cast { expr: Box::new(e), to: ty, explicit: false } });
        }
        match output(coerce(step, DataType::Interval(IntervalFields::All, None))?)? {
            (e, DataType::Interval(..)) => out.push(e),
            (_, t) => return Err(no_match(format!("function {name}(timestamp, timestamp, {}) does not exist", t.shown()))),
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

/// `generate_series(timestamptz, timestamptz, interval, strefa)`.
fn series_in_zone(name: &str, bound: Vec<Typed>) -> Result<(Vec<Bound>, DataType)> {
    let ty = DataType::Timestamptz(6);
    let no_match = missing(name, &bound);
    let mut out = Vec::with_capacity(4);
    for (a, to) in bound.into_iter().zip([ty, ty, DataType::Interval(IntervalFields::All, None), DataType::Text]) {
        let (e, t) = output(coerce(a, to)?)?;
        let fits = if to == ty { t.is_moment() } else if to == DataType::Text { t.is_string() } else { matches!(t, DataType::Interval(..)) };
        if !fits {
            return Err(no_match);
        }
        out.push(if to == ty && t != ty { Bound::Cast { expr: Box::new(e), to: ty, explicit: false } } else { e });
    }
    Ok((out, ty))
}

/// `unnest(tablica, ...)`: argumenty (tablice) i typy ich elementów.
fn unnest(bound: Vec<Typed>) -> Result<(Vec<Bound>, Vec<DataType>, Vec<Derivation>)> {
    if bound.is_empty() {
        return Err(no_match("function unnest() does not exist"));
    }
    let (mut out, mut types, mut derivs) = (Vec::with_capacity(bound.len()), Vec::with_capacity(bound.len()), Vec::with_capacity(bound.len()));
    for (e, ty, d) in bound.iter().cloned() {
        match ty {
            Ty::Is(t) if let Some(elem) = t.element() => {
                out.push(e);
                types.push(elem);
                derivs.push(d);
            }
            Ty::Is(t) if bound.len() == 1 && let Some((kind, true)) = t.range_kind() => {
                out.push(super::rangefn::to_array(e, kind));
                types.push(DataType::Range(kind));
                derivs.push(Derivation::None);
            }
            Ty::Unknown if bound.len() == 1 => return Err(sql_err("42725", "function unnest(unknown) is not unique")),
            _ => return Err(missing("unnest", &bound)),
        }
    }
    Ok((out, types, derivs))
}

/// `generate_subscripts(tablica, wymiar [, reverse])`.
fn subscripts(bound: Vec<Typed>) -> Result<Vec<Bound>> {
    if !(2..=3).contains(&bound.len()) {
        return Err(missing("generate_subscripts", &bound));
    }
    let arr = match bound[0].1 {
        Ty::Is(t) if t.is_array() => bound[0].0.clone(),
        Ty::Unknown => return Err(sql_err("42P18", "could not determine polymorphic type because input has type unknown")),
        _ => return Err(missing("generate_subscripts", &bound)),
    };
    let dim = match coerce(bound[1].clone(), DataType::Integer)? {
        (e, Ty::Is(DataType::Integer), _) => e,
        (e, Ty::Is(DataType::SmallInt), _) => Bound::Cast { expr: Box::new(e), to: DataType::Integer, explicit: false },
        _ => return Err(missing("generate_subscripts", &bound)),
    };
    let mut out = vec![arr, dim];
    if let Some(rev) = bound.get(2) {
        match coerce(rev.clone(), DataType::Boolean)? {
            (e, Ty::Is(DataType::Boolean), _) => out.push(e),
            _ => return Err(missing("generate_subscripts", &bound)),
        }
    }
    Ok(out)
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
    Moments { cur: i64, stop: i64, step: Interval, tz: bool, zone: Option<Zone> },
    Jsonb { doc: Jsonb, i: usize },
    Json { text: Json, items: Vec<(Option<String>, Spanned)>, i: usize },
    Unnest { arrays: Vec<Vec<Value>>, i: usize, len: usize },
    Buffered { rows: Vec<Vec<Value>>, i: usize },
    /// Funkcje `ROWS FROM`: opis, wiersze (`None` = skończone) i liczba kolumn.
    Several(Vec<(FuncScan, Option<Scan>, usize)>),
    One(Option<Value>),
}

fn invalid(msg: String) -> crate::error::Error {
    sql_err("22023", msg)
}

impl Scan {
    /// Liczy argumenty na wierszu `row` (lewa strona JOIN-a albo pusty).
    pub fn start(f: &FuncScan, row: &[Value], cx: Subqueries) -> Result<Scan> {
        if let (Func::User, [Bound::User(c)]) = (f.func, f.args.as_slice()) {
            return Ok(Scan { rows: Rows::Buffered { rows: routine::eval_rows(c, row, cx)?, i: 0 }, n: 0 });
        }
        if f.func == Func::Several {
            return Scan::several(f, row, cx);
        }
        if let Some(source) = &f.source {
            return Ok(Scan { rows: Rows::Buffered { rows: source.rows(&f.args, row, cx)?, i: 0 }, n: 0 });
        }
        let mut args = Vec::with_capacity(f.args.len());
        for a in &f.args {
            args.push(eval(a, row, cx)?.into_owned());
        }
        let rows = match f.func {
            Func::Unnest => {
                // tablica wielowymiarowa daje elementy po kolei; NULL – żadnego
                let arrays: Vec<Vec<Value>> = args
                    .into_iter()
                    .map(|v| match v {
                        Value::Array(a) => a.into_elements(),
                        _ => Vec::new(),
                    })
                    .collect();
                let len = arrays.iter().map(Vec::len).max().unwrap_or(0);
                Rows::Unnest { arrays, i: 0, len }
            }
            // jeden wiersz, także z NULL-em (jak w PostgreSQL)
            Func::Scalar | Func::User | Func::Several => Rows::One(args.pop()),
            _ if args.iter().any(Value::is_null) => Rows::Done,
            Func::Text(set) => Rows::Buffered { rows: tsset::rows(set, &args, cx)?, i: 0 },
            Func::RegexpMatches | Func::RegexpSplitTable => {
                let source = args[0].as_str().unwrap_or_default();
                let pattern = args[1].as_str().unwrap_or_default();
                let flags = args.get(2).and_then(Value::as_str).unwrap_or("");
                let rows = if f.func == Func::RegexpMatches {
                    let (fl, g) = super::regex::parse_flags(flags)?;
                    let re = super::regex::compile_with(pattern, fl)?;
                    let ms = if g { re.find_all_from(source, 0)? } else { re.find_from(source, 0)?.into_iter().collect() };
                    ms.iter()
                        .map(|m| {
                            let caps = m.captures(source, re.ncap()).into_iter().map(|o| o.map(Value::Text).unwrap_or(Value::Null)).collect();
                            vec![Value::Array(Box::new(super::array::Array::new(DataType::Text, caps)))]
                        })
                        .collect()
                } else {
                    super::regex::split(source, pattern, flags)?.into_iter().map(|p| vec![Value::Text(p)]).collect()
                };
                Rows::Buffered { rows, i: 0 }
            }
            Func::JsonpathQuery { tz } => {
                let Value::Jsonb(doc) = &args[0] else { unreachable!("jsonb argument") };
                let text = match &args[1] {
                    Value::Jsonpath(p) => p.as_str(),
                    other => other.as_str().unwrap_or_default(),
                };
                let path = super::jsonpath::parse(text)?;
                let vars = match args.get(2) {
                    Some(Value::Jsonb(j)) => Some(j.clone()),
                    _ => None,
                };
                super::jsonpath::check_vars(vars.as_ref())?;
                let silent = args.get(3).and_then(Value::as_bool).unwrap_or(false);
                let rows = super::jsonpath::eval(&path, doc.clone(), vars.as_ref(), silent, tz)?
                    .into_iter()
                    .map(|v| vec![Value::Jsonb(super::jsonpath::item_jsonb(v))])
                    .collect();
                Rows::Buffered { rows, i: 0 }
            }
            Func::Subscripts => {
                let Value::Array(arr) = &args[0] else { return Ok(Scan { rows: Rows::Done, n: 0 }) };
                let dim = args[1].as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or(0);
                let rev = args.get(2).and_then(Value::as_bool).unwrap_or(false);
                match (arr.lower(dim), arr.upper(dim)) {
                    (Some(lo), Some(hi)) if rev => Rows::Ints { cur: hi.into(), stop: lo.into(), step: -1, big: false },
                    (Some(lo), Some(hi)) => Rows::Ints { cur: lo.into(), stop: hi.into(), step: 1, big: false },
                    _ => Rows::Done,
                }
            }
            Func::Series(ty) => {
                let zero = || invalid("step size cannot equal zero".into());
                match ty {
                    DataType::Timestamp(_) | DataType::Timestamptz(_) => {
                        let m = |i: usize| args[i].as_moment().unwrap_or_default();
                        let Value::Interval(step) = args[2] else { return Ok(Scan { rows: Rows::Done, n: 0 }) };
                        if step.span() == 0 {
                            return Err(zero());
                        }
                        if !step.is_finite() {
                            return Err(invalid("step size cannot be infinite".into()));
                        }
                        let zone = args.get(3).and_then(Value::as_str).map(Zone::find_rules).transpose()?;
                        let tz = matches!(ty, DataType::Timestamptz(_));
                        let zone = zone.or_else(|| zone::session().filter(|_| tz));
                        Rows::Moments { cur: m(0), stop: m(1), step, tz, zone }
                    }
                    DataType::Numeric(_) => {
                        let mut n = args.into_iter().map(|v| match v {
                            Value::Numeric(n) => n,
                            _ => Numeric::default(),
                        }).collect::<Vec<_>>().into_iter();
                        for (n, what) in n.as_slice().iter().zip(["start value", "stop value", "step size"]) {
                            if n.is_special() {
                                return Err(invalid(format!("{what} cannot be {}", if n.is_nan() { "NaN" } else { "infinity" })));
                            }
                        }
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

    #[inline(never)]
    fn several(f: &FuncScan, row: &[Value], cx: Subqueries) -> Result<Scan> {
        let mut args = f.args.iter();
        let mut out = Vec::with_capacity(f.parts.len());
        for p in &f.parts {
            let mut one = FuncScan::new(p.func, &p.name, args.by_ref().take(p.args).cloned().collect(), false);
            one.source = p.source.clone();
            let scan = Scan::start(&one, row, cx)?;
            out.push((one, Some(scan), p.width));
        }
        Ok(Scan { rows: Rows::Several(out), n: 0 })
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
            Rows::Moments { cur, stop, step, tz, zone } => {
                let t = *cur;
                if (step.span() > 0 && t > *stop) || (step.span() < 0 && t < *stop) {
                    return Ok(None);
                }
                // nieskończony początek nie rusza się z miejsca: jeden wiersz na każde pobranie, jak w PostgreSQL
                *cur = match zone {
                    Some(zone) => interval::add_in_zone(t, step, zone)?,
                    None => interval::add_to_timestamp(t, step)?,
                };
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
            Rows::Buffered { rows, i } => {
                let Some(row) = rows.get(*i) else { return Ok(None) };
                *i += 1;
                row.clone()
            }
            Rows::Several(list) => {
                let mut row = Vec::new();
                let mut any = false;
                for (f, scan, width) in list {
                    let part = match scan {
                        Some(s) => s.next(f)?,
                        None => None,
                    };
                    match part {
                        Some(v) => {
                            any = true;
                            row.extend(v);
                        }
                        // krótsza funkcja jest dopełniana NULL-ami
                        None => {
                            *scan = None;
                            row.extend(std::iter::repeat_n(Value::Null, *width));
                        }
                    }
                }
                if !any {
                    return Ok(None);
                }
                row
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
