//! SQL/JSON ze standardu (0.11.0, 23f): `JSON_VALUE`, `JSON_QUERY`, `JSON_EXISTS`, `JSON_TABLE`, `IS JSON`, budowanie (`JSON_OBJECT`...)
//! oraz zamiana dokumentu na wiersz: `json(b)_to_record(set)`, `json(b)_populate_record(set)`.
//!
//! Wspólna jest zamiana wartości z dokumentu na typ SQL ([`populate`]) i jej cel ([`Target`]). Błąd takiej zamiany łapie klauzula
//! `ON ERROR`, więc rozróżniamy błędy danych (klasy 22 i 23) od twardych, których nie łapie nic ([`is_soft`]).

use std::sync::Arc;

use super::array::{Array, Dimension};
use super::ast::*;
use super::catalog::Table;
use super::collation::Derivation;
use super::datetime::TimeTz;
use super::enum_type::display_type_name as shown;
use super::exec::ColumnInfo;
use super::expr::{Binder, Bound, Subqueries, TableRow, Ty, Typed, coerce, eval, output};
use super::format::Moment;
use super::json::{self, Json, Jsonb, Kind, Node, PNode, Spanned, Tree};
use super::jsonfn;
use super::jsonpath::{self, Item, Path, Vars};
use super::record::{Field, Record, Shape};
use super::types::{DataType, Value, can_cast, cast};
use super::zone;
use crate::error::{Error, Result, no_match, sql_err, sql_err_at};
use crate::interrupt;

// ---------------------------------------------------------------- cele

/// Typ, do którego trafia wartość, i sprawdzenia jego domeny.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    ty: DataType,
    /// Sprawdzenie domeny; wartość jest jego kolumną 0, więc wyrażenie nie należy do planu zapytania.
    check: Option<Bound>,
}

impl Target {
    pub fn new(b: &Binder, ty: DataType) -> Result<Target> {
        zone::depends_on_types(DataType::Text, ty);
        let check = if ty.has_domain() { Some(b.wrap_domain(Bound::Column(0), ty, false)?) } else { None };
        Ok(Target { ty: ty.storage_type(), check })
    }

    pub fn is_number(&self) -> bool {
        self.ty.is_number()
    }

    /// Wartość z tekstu, jak z funkcji wejścia typu.
    pub fn read(&self, text: String, cx: Subqueries) -> Result<Value> {
        self.finish(cast(Value::Text(text), self.ty, false)?, cx)
    }

    fn plain(ty: DataType) -> Target {
        Target { ty, check: None }
    }

    pub fn finish(&self, v: Value, cx: Subqueries) -> Result<Value> {
        match &self.check {
            None => Ok(v),
            Some(c) => Ok(eval(c, std::slice::from_ref(&v), cx)?.into_owned()),
        }
    }
}

/// Pola wiersza razem z celem każdego z nich.
#[derive(Debug, Clone, PartialEq)]
pub struct RowType {
    pub shape: Arc<Shape>,
    targets: Vec<Target>,
    /// Cały wiersz, gdy jego typ to domena z warunkiem; sprawdzany jak w [`Target`].
    whole: Option<Bound>,
}

impl RowType {
    fn new(b: &Binder, shape: Arc<Shape>) -> Result<Arc<RowType>> {
        let targets = shape.fields.iter().map(|f| Target::new(b, f.ty)).collect::<Result<_>>()?;
        Ok(Arc::new(RowType { shape, targets, whole: None }))
    }

    pub fn checks(&self) -> impl Iterator<Item = &Bound> {
        self.targets.iter().filter_map(|t| t.check.as_ref()).chain(&self.whole)
    }

    /// Wiersz typu `ty`, który może być domeną nad typem złożonym.
    fn of_domain(b: &Binder, shape: Arc<Shape>, ty: Option<DataType>) -> Result<Arc<RowType>> {
        let row = RowType::new(b, shape)?;
        match ty {
            Some(t @ DataType::Domain(_)) => {
                let whole = Some(b.wrap_domain(Bound::Column(0), t, false)?);
                Ok(Arc::new(RowType { whole, ..Arc::unwrap_or_clone(row) }))
            }
            _ => Ok(row),
        }
    }

    /// Gotowy wiersz po sprawdzeniu domeny.
    fn finish(&self, values: Vec<Value>, cx: Subqueries) -> Result<Value> {
        let v = Value::Record(Box::new(Record::new(self.shape.clone(), values)?));
        match &self.whole {
            None => Ok(v),
            Some(c) => Ok(eval(c, std::slice::from_ref(&v), cx)?.into_owned()),
        }
    }

    /// Wiersz rzutowany pole po polu (`ROW(1, 'a')::t`); tekst ma postać `(1,a)`.
    pub fn cast(&self, v: Value, cx: Subqueries) -> Result<Value> {
        let (values, explicit) = match v {
            Value::Null => return Ok(Value::Null),
            Value::Record(r) => (r.into_values(), true),
            v => (parse_record(v.as_str().unwrap_or_default(), self.targets.len())?, false),
        };
        if values.len() != self.targets.len() {
            return Err(sql_err("42804", "row does not have the expected number of columns"));
        }
        let mut out = Vec::with_capacity(values.len());
        for (v, t) in values.into_iter().zip(&self.targets) {
            out.push(t.finish(cast(v, t.ty, explicit)?, cx)?);
        }
        Ok(Value::Record(Box::new(Record::new(self.shape.clone(), out)?)))
    }

    /// Wartości pól z obiektu JSON. Brakujące bierze z `base`.
    fn fill(&self, base: Option<&[Value]>, object: Src, cx: Subqueries) -> Result<Vec<Value>> {
        let mut out = Vec::with_capacity(self.targets.len());
        for (i, (f, t)) in self.shape.fields.iter().zip(&self.targets).enumerate() {
            let v = match (object.field(&f.name), base) {
                (None, Some(base)) => {
                    out.push(base.get(i).cloned().unwrap_or(Value::Null));
                    continue;
                }
                (None, None) => Value::Null,
                (Some(v), base) => populate(v, t.ty, &f.name, base.and_then(|b| b.get(i)))?,
            };
            out.push(t.finish(v, cx)?);
        }
        Ok(out)
    }

    /// Wartości pól z `hstore`. Brakujące bierze z `base`.
    fn fill_hstore(&self, base: Option<&[Value]>, h: &super::hstore::Hstore, cx: Subqueries) -> Result<Vec<Value>> {
        let mut out = Vec::with_capacity(self.targets.len());
        for (i, (f, t)) in self.shape.fields.iter().zip(&self.targets).enumerate() {
            let v = match h.get(&f.name) {
                None => {
                    out.push(base.and_then(|b| b.get(i)).cloned().unwrap_or(Value::Null));
                    continue;
                }
                Some(None) => t.finish(Value::Null, cx)?,
                Some(Some(s)) => t.read(s.into(), cx)?,
            };
            out.push(v);
        }
        Ok(out)
    }
}

/// Wiersz zapisany tekstem, jak `record_in`: `(1,"a b",)`. Puste miejsce to NULL.
pub fn parse_record(s: &str, n: usize) -> Result<Vec<Value>> {
    let bad = |why: &str| sql_err("22P02", format!("malformed record literal: \"{s}\"")).with_detail(why);
    let mut rest = s.trim_start_matches(super::array::is_space).strip_prefix('(').ok_or_else(|| bad("Missing left parenthesis."))?.chars().peekable();
    let mut out = Vec::with_capacity(n);
    loop {
        let mut text = String::new();
        let mut null = true;
        let mut quoted = false;
        loop {
            match rest.peek().copied() {
                None => return Err(bad("Unexpected end of input.")),
                Some(',' | ')') if !quoted => break,
                Some(c) => {
                    rest.next();
                    null = false;
                    match c {
                        '\\' => text.push(rest.next().ok_or_else(|| bad("Unexpected end of input."))?),
                        '"' if quoted && rest.peek() == Some(&'"') => {
                            rest.next();
                            text.push('"');
                        }
                        '"' => quoted = !quoted,
                        c => text.push(c),
                    }
                }
            }
        }
        out.push(if null { Value::Null } else { Value::Text(text) });
        if rest.next() == Some(')') {
            break;
        }
        if out.len() == n {
            return Err(bad("Too many columns."));
        }
    }
    if out.len() < n {
        return Err(bad("Too few columns."));
    }
    if rest.any(|c| !super::array::is_space(c)) {
        return Err(bad("Junk after right parenthesis."));
    }
    Ok(out)
}

// ---------------------------------------------------------------- z JSON-a na typ SQL

/// Wartość w dokumencie `jsonb` albo `json` (tam z dokładnym tekstem wejścia).
#[derive(Clone, Copy)]
enum Src<'a> {
    Node(Node<'a>),
    Text(&'a str, &'a Spanned),
}

impl<'a> Src<'a> {
    fn is_null(self) -> bool {
        match self {
            Src::Node(n) => matches!(n.kind(), Kind::Null),
            Src::Text(_, s) => matches!(s.node, PNode::Null),
        }
    }

    fn string(self) -> Option<&'a str> {
        match self {
            Src::Node(n) => if let Kind::String(s) = n.kind() { Some(s) } else { None },
            Src::Text(_, s) => if let PNode::String(s) = &s.node { Some(s) } else { None },
        }
    }

    fn text(self) -> String {
        match self {
            Src::Node(n) => n.text(),
            Src::Text(t, s) => t[s.start..s.end].to_string(),
        }
    }

    fn elements(self) -> Option<Vec<Src<'a>>> {
        match self {
            Src::Node(n) => if let Kind::Array(a) = n.kind() { Some(a.iter().map(Src::Node).collect()) } else { None },
            Src::Text(t, s) => if let PNode::Array(a) = &s.node { Some(a.iter().map(|s| Src::Text(t, s)).collect()) } else { None },
        }
    }

    fn is_object(self) -> bool {
        match self {
            Src::Node(n) => matches!(n.kind(), Kind::Object(_)),
            Src::Text(_, s) => matches!(s.node, PNode::Object(_)),
        }
    }

    fn field(self, name: &str) -> Option<Src<'a>> {
        match self {
            Src::Node(n) => n.field(name).map(Src::Node),
            Src::Text(t, s) => json::json_find(s, &[json::Step::Key(name)]).map(|s| Src::Text(t, s)),
        }
    }
}

/// Jak `populate_record_field` w PostgreSQL: napis JSON wchodzi bez cudzysłowów, reszta jako tekst JSON, a tablica element po elemencie.
fn populate(v: Src, ty: DataType, key: &str, base: Option<&Value>) -> Result<Value> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    match (ty, v.string()) {
        (DataType::Json, _) => Ok(Value::Json(Json::from_stored(v.text()))),
        (DataType::Jsonb, _) => match v {
            Src::Node(n) => Ok(Value::Jsonb(n.to_jsonb())),
            v => Ok(Value::Jsonb(Jsonb::parse(&v.text())?)),
        },
        (_, Some(s)) => cast(Value::Text(s.to_string()), ty, false),
        (DataType::Array(a), None) => populate_array(v, a.element(), key),
        (DataType::Composite(id), None) => populate_composite(v, &super::composite::shape(id), base),
        _ => cast(Value::Text(v.text()), ty, false),
    }
}

/// Atrybuty, których nie ma w dokumencie, bierze z `base`, jak w PostgreSQL.
fn populate_composite(v: Src, shape: &Arc<Shape>, base: Option<&Value>) -> Result<Value> {
    if !v.is_object() {
        return Err(not_object(v));
    }
    let base = |i: usize| if let Some(Value::Record(r)) = base { r.values().get(i) } else { None };
    let fields = shape.fields.iter().enumerate().map(|(i, f)| match v.field(&f.name) {
        Some(x) => populate(x, f.ty.storage_type(), &f.name, base(i)),
        None => Ok(base(i).cloned().unwrap_or(Value::Null)),
    });
    let values = fields.collect::<Result<_>>()?;
    Ok(Value::Record(Box::new(Record::new(shape.clone(), values)?)))
}

fn populate_array(v: Src, elem: DataType, key: &str) -> Result<Value> {
    let hinted = |e: Error| if key.is_empty() { e } else { e.with_hint(format!("See the value of key \"{key}\".")) };
    // liczbę wymiarów wyznacza pierwszy element na każdym poziomie
    let mut dims = Vec::new();
    let mut first = v.elements().ok_or_else(|| hinted(sql_err("22P02", "expected JSON array")))?;
    loop {
        dims.push(Dimension { len: u32::try_from(first.len()).unwrap_or(u32::MAX), lower: 1 });
        match first.first().and_then(|f| f.elements()) {
            Some(inner) if dims.len() <= 6 => first = inner,
            _ => break,
        }
    }
    fn walk(v: Src, dims: &[Dimension], elem: DataType, key: &str, out: &mut Vec<Value>) -> Result<()> {
        interrupt::check()?;
        let Some((d, rest)) = dims.split_first() else {
            out.push(populate(v, elem, key, None)?);
            return Ok(());
        };
        let wrong = || sql_err("22P02", "malformed JSON array").with_detail("Multidimensional arrays must have sub-arrays with matching dimensions.");
        let items = v.elements().ok_or_else(|| sql_err("22P02", "expected JSON array"))?;
        if items.len() != d.len as usize {
            return Err(wrong());
        }
        items.into_iter().try_for_each(|i| walk(i, rest, elem, key, out))
    }
    let mut out = Vec::new();
    walk(v, &dims, elem, key, &mut out).map_err(|e| if e.sqlstate() == "22P02" && e.to_string().contains("expected JSON array") { hinted(e) } else { e })?;
    Ok(Value::from(Array::with_dims(elem, dims, out)?))
}

/// Błąd danych, który wolno zastąpić klauzulą `ON ERROR`.
pub(super) fn is_soft(e: &Error) -> bool {
    matches!(e, Error::Sql(_)) && matches!(e.sqlstate().get(..2), Some("22" | "23"))
}

// ---------------------------------------------------------------- wyrażenia

#[derive(Debug, Clone, PartialEq)]
enum Op {
    Is { what: JsonWhat, unique: bool },
    Exists,
    Value,
    Query { wrapper: Wrapper, omit_quotes: bool },
    Object { absent: bool, unique: bool, binary: bool },
    Array { absent: bool, binary: bool },
    ArrayOf { binary: bool },
    ParseUnique,
    Scalar,
    /// Sam wynik typu `json(b)` zamieniony na typ z `RETURNING`.
    Convert,
    /// `json(b)_populate_record(wiersz, dokument)`; `valid` = tylko pytanie, czy się uda.
    Record { row: Arc<RowType>, valid: bool },
    /// `populate_record(wiersz, hstore)` i `wiersz #= hstore`.
    PopulateHstore { row: Arc<RowType> },
}

/// Co wstawić zamiast wyniku.
#[derive(Debug, Clone, PartialEq)]
enum Behavior {
    Error,
    /// Stała i jej nazwa w komunikacie o błędzie.
    Const(Value, &'static str),
    /// Argument o tym numerze, już właściwego typu.
    Arg(usize),
    /// Argument typu `jsonb` albo `boolean`, zamieniany na typ wyniku dopiero w razie potrzeby.
    Loose(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SqlJson {
    op: Op,
    pub args: Vec<Bound>,
    names: Arc<[String]>,
    target: Target,
    on_empty: Behavior,
    on_error: Behavior,
    /// Nazwa kolumny `JSON_TABLE` (do komunikatów).
    column: Option<String>,
}

const NULL: Behavior = Behavior::Const(Value::Null, "NULL");

impl SqlJson {
    fn new(op: Op, args: Vec<Bound>, target: Target) -> SqlJson {
        SqlJson { op, args, names: Arc::default(), target, on_empty: NULL, on_error: NULL, column: None }
    }

    /// Sprawdzenia domen, które nie są częścią planu zapytania.
    pub fn checks(&self) -> impl Iterator<Item = &Bound> {
        let row = match &self.op {
            Op::Record { row, .. } | Op::PopulateHstore { row } => Some(row.checks()),
            _ => None,
        };
        self.target.check.iter().chain(row.into_iter().flatten())
    }

    fn is_query(&self) -> bool {
        matches!(self.op, Op::Exists | Op::Value | Op::Query { .. })
    }

    /// Wynik ścieżki: wartość, brak albo błąd do zastąpienia; `Err` na zewnątrz jest twardy.
    fn find(&self, doc: &Jsonb, path: &Path, vars: Vars) -> Result<std::result::Result<Option<Value>, Error>> {
        if self.op == Op::Exists {
            return Ok(jsonpath::try_exists(path, doc.clone(), vars)?.and_then(|b| self.exists_value(b).map(Some)));
        }
        let mut items = match jsonpath::try_eval(path, doc.clone(), vars)? {
            Ok(items) => items,
            Err(e) => return Ok(Err(e)),
        };
        if items.is_empty() {
            return Ok(Ok(None));
        }
        let single = |f: &str| match &self.column {
            Some(c) => format!("JSON path expression for column \"{c}\" must return single"),
            None => format!("JSON path expression in {f} must return single"),
        };
        Ok(match self.op {
            Op::Query { wrapper, omit_quotes } => {
                let many = items.len() > 1;
                let doc = if wrapper == Wrapper::Unconditional || wrapper == Wrapper::Conditional && many {
                    Tree::Array(items.into_iter().map(|i| jsonpath::item_jsonb(i).root().to_tree()).collect()).encode()
                } else if many {
                    let e = sql_err("22034", format!("{} item when no wrapper is requested", single("JSON_QUERY")));
                    return Ok(Err(e.with_hint("Use the WITH WRAPPER clause to wrap SQL/JSON items into an array.")));
                } else {
                    jsonpath::item_jsonb(items.swap_remove(0))
                };
                convert(doc, self.target.ty, omit_quotes).map(Some)
            }
            _ if items.len() > 1 => Err(sql_err("22034", format!("{} scalar item", single("JSON_VALUE")))),
            _ => match items.swap_remove(0) {
                Item::Jsonb(j) if !j.root().is_scalar() => Err(sql_err("2203F", format!("{} scalar item", single("JSON_VALUE")))),
                Item::Jsonb(j) if matches!(j.root().kind(), Kind::Null) => Ok(Some(Value::Null)),
                item => match self.target.ty {
                    DataType::Jsonb => Ok(Some(Value::Jsonb(jsonpath::item_jsonb(item)))),
                    DataType::Json => Ok(Some(Value::Json(Json::from_stored(jsonpath::item_jsonb(item).to_string())))),
                    ty => cast(Value::Text(item_text(item)), ty, false).map(Some),
                },
            },
        })
    }

    /// Wynik `JSON_EXISTS` w typie kolumny (`JSON_TABLE` pozwala na inny niż `boolean`).
    fn exists_value(&self, b: bool) -> Result<Value> {
        match self.target.ty {
            DataType::Boolean => Ok(Value::Boolean(b)),
            DataType::Integer => Ok(Value::Integer(b.into())),
            ty => convert(Tree::Bool(b).encode(), ty, false),
        }
    }

    /// `arg` daje wartość argumentu o podanym numerze (tylko dla `DEFAULT`).
    fn query(&self, doc: &Jsonb, path: &Path, vars: Vars, arg: &dyn Fn(usize) -> Result<Value>, cx: Subqueries) -> Result<Value> {
        let found = self.find(doc, path, vars)?.and_then(|v| v.map(|v| self.target.finish(v, cx)).transpose());
        let (behavior, clause) = match found {
            Ok(Some(v)) => return Ok(v),
            Ok(None) if self.on_empty == Behavior::Error => {
                let of = self.column.as_ref().map_or(String::new(), |c| format!(" of column \"{c}\""));
                return Err(sql_err("22035", format!("no SQL/JSON item found for specified path{of}")));
            }
            Ok(None) => (&self.on_empty, "ON EMPTY"),
            Err(e) if self.on_error == Behavior::Error || !is_soft(&e) => return Err(e),
            Err(_) => (&self.on_error, "ON ERROR"),
        };
        let loose = |v: Value| match v {
            Value::Boolean(b) => self.exists_value(b),
            Value::Jsonb(j) => convert(j, self.target.ty, false),
            v => Ok(v),
        };
        let (value, shown) = match behavior {
            Behavior::Arg(i) => return arg(*i),
            Behavior::Loose(i) => (loose(arg(*i)?), "DEFAULT"),
            Behavior::Const(v, shown) => (loose(v.clone()), *shown),
            Behavior::Error => unreachable!("handled above"),
        };
        value.and_then(|v| self.target.finish(v, cx)).map_err(|e| match e {
            Error::Sql(s) if is_soft(&Error::Sql(s.clone())) => {
                sql_err("42804", format!("could not coerce {clause} expression ({shown}) to the RETURNING type")).with_detail(s.message.clone())
            }
            e => e,
        })
    }
}

/// Dokument jako wartość typu z `RETURNING` (jak `json_populate_type`): napis zachowuje cudzysłowy, chyba że podano `OMIT QUOTES`.
fn convert(doc: Jsonb, ty: DataType, omit_quotes: bool) -> Result<Value> {
    let root = doc.root();
    if omit_quotes {
        let text = if let Kind::String(s) = root.kind() { s.to_string() } else { root.text() };
        return cast(Value::Text(text), ty, false);
    }
    match ty {
        DataType::Jsonb => Ok(Value::Jsonb(doc)),
        DataType::Json => Ok(Value::Json(Json::from_stored(root.text()))),
        DataType::Array(a) => populate_array(Src::Node(root), a.element(), ""),
        _ => cast(Value::Text(root.text()), ty, false),
    }
}

/// Tekst skalara jak z funkcji wyjścia jego typu SQL (data bez `T`, `t` zamiast `true`).
fn item_text(i: Item) -> String {
    match i {
        Item::Moment(m) => match m {
            Moment::Date(d) => Value::Date(d).to_string(),
            Moment::Time(t) => Value::Time(t).to_string(),
            Moment::TimeTz(time, offset) => TimeTz { time, offset: offset as i32 }.to_string(),
            Moment::Timestamp(us) => Value::Timestamp(us).to_string(),
            Moment::TimestampTz(us, _) => Value::Timestamptz(us).to_string(),
        },
        i => {
            let j = jsonpath::item_jsonb(i);
            match j.root().kind() {
                Kind::String(s) => s.to_string(),
                Kind::Bool(b) => if b { "t" } else { "f" }.to_string(),
                _ => j.root().text(),
            }
        }
    }
}

/// Wartość `PASSING`: daty zachowują typ, reszta jak `to_jsonb`.
fn variable(v: &Value) -> Result<Item> {
    Ok(match v {
        Value::Date(d) => Item::Moment(Moment::Date(*d)),
        Value::Time(t) => Item::Moment(Moment::Time(*t)),
        Value::TimeTz(t) => Item::Moment(Moment::TimeTz(t.time, t.offset.into())),
        Value::Timestamp(us) => Item::Moment(Moment::Timestamp(*us)),
        Value::Timestamptz(us) => Item::Moment(Moment::TimestampTz(*us, (zone::to_local(*us) - us) / 1_000_000)),
        v => Item::Jsonb(json::from_value(v)?.encode()),
    })
}

pub fn duplicate(key: Option<&str>) -> Error {
    let mut msg = String::from("duplicate JSON object key value");
    if let Some(k) = key {
        msg.push_str(": ");
        json::escape(k, &mut msg);
    }
    sql_err("22030", msg)
}

/// Błąd, gdy klucz się powtarza.
fn check_unique<'k>(keys: impl Iterator<Item = &'k str>, binary: bool) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for k in keys {
        if !seen.insert(k) {
            return Err(duplicate((!binary).then_some(k)));
        }
    }
    Ok(())
}

/// Czy w tekście któryś obiekt ma dwa razy ten sam klucz?
fn has_duplicates(root: &Spanned) -> bool {
    let mut open = vec![root];
    while let Some(n) = open.pop() {
        match &n.node {
            PNode::Array(items) => open.extend(items),
            PNode::Object(pairs) => {
                if check_unique(pairs.iter().map(|p| p.0.as_str()), true).is_err() {
                    return true;
                }
                open.extend(pairs.iter().map(|p| &p.1));
            }
            _ => {}
        }
    }
    false
}

fn is_json(v: &Value, what: JsonWhat, unique: bool) -> Result<bool> {
    let fits = |array: bool, object: bool| match what {
        JsonWhat::Any => true,
        JsonWhat::Scalar => !array && !object,
        JsonWhat::Array => array,
        JsonWhat::Object => object,
    };
    let bytes;
    let text = match v {
        Value::Jsonb(j) => return Ok(fits(matches!(j.root().kind(), Kind::Array(_)), matches!(j.root().kind(), Kind::Object(_)))),
        Value::Json(j) => j.as_str(),
        Value::Bytea(b) => {
            let Ok(s) = std::str::from_utf8(b) else { return Ok(false) };
            bytes = s;
            bytes
        }
        v => v.as_str().unwrap_or_default(),
    };
    match json::parse(text) {
        Ok(n) => Ok(fits(matches!(n.node, PNode::Array(_)), matches!(n.node, PNode::Object(_))) && !(unique && has_duplicates(&n))),
        Err(e) if e.sqlstate() == "54001" => Err(e),
        Err(_) => Ok(false),
    }
}

#[inline(never)]
pub fn eval_sqljson<'a>(c: &'a SqlJson, row: &'a [Value], cx: Subqueries<'a>) -> Result<Value> {
    if c.is_query() {
        let doc = eval(&c.args[0], row, cx)?;
        let path = eval(&c.args[1], row, cx)?;
        let (Value::Jsonb(doc), Value::Jsonpath(path)) = (&*doc, &*path) else { return Ok(Value::Null) };
        let path = jsonpath::parse_cached(path)?;
        let mut vars = Vec::with_capacity(c.names.len());
        for (n, e) in c.names.iter().zip(&c.args[2..]) {
            vars.push((n.clone(), variable(&*eval(e, row, cx)?)?));
        }
        return c.query(doc, &path, Vars::Named(&vars), &|i| Ok(eval(&c.args[i], row, cx)?.into_owned()), cx);
    }
    let mut args = Vec::with_capacity(c.args.len());
    for a in &c.args {
        args.push(eval(a, row, cx)?.into_owned());
    }
    let out = match &c.op {
        Op::Is { what, unique } => match &args[0] {
            Value::Null => Value::Null,
            v => Value::Boolean(is_json(v, *what, *unique)?),
        },
        Op::Object { absent, unique, binary } => build_object(args, *absent, *unique, *binary)?,
        Op::Array { absent, binary } => build_array(args, *absent, *binary)?,
        Op::ArrayOf { binary } => match args.pop() {
            Some(Value::Array(a)) => build_array(a.into_elements(), true, *binary)?,
            _ => return Ok(Value::Null),
        },
        Op::ParseUnique => match args.pop() {
            Some(v) if !v.is_null() => {
                let text = v.as_str().unwrap_or_default();
                if has_duplicates(&json::parse(text)?) {
                    return Err(duplicate(None));
                }
                Value::Json(Json::from_stored(text.to_string()))
            }
            _ => return Ok(Value::Null),
        },
        Op::Scalar => match args.pop() {
            Some(v) if !v.is_null() => {
                let mut s = String::new();
                json::write_value(&v, &mut s)?;
                Value::Json(Json::from_stored(s))
            }
            _ => return Ok(Value::Null),
        },
        Op::Convert => args.pop().unwrap_or(Value::Null),
        Op::Record { row, valid } => {
            let r = populate_record(row, args, cx);
            return match r {
                Err(e) if *valid && is_soft(&e) => Ok(Value::Boolean(false)),
                Err(e) => Err(e),
                Ok(_) if *valid => Ok(Value::Boolean(true)),
                Ok(v) => Ok(v),
            };
        }
        Op::PopulateHstore { row } => return populate_hstore(row, args, cx),
        Op::Exists | Op::Value | Op::Query { .. } => unreachable!("handled above"),
    };
    let out = match (c.target.ty, out) {
        (t, v @ (Value::Json(_) | Value::Jsonb(_))) if t.is_string() => cast(Value::Text(v.to_string()), t, false)?,
        (DataType::Bytea, v @ (Value::Json(_) | Value::Jsonb(_))) => Value::Bytea(v.to_string().into_bytes()),
        (DataType::Jsonb, Value::Json(j)) => Value::Jsonb(Jsonb::parse(j.as_str())?),
        (_, v) => v,
    };
    c.target.finish(out, cx)
}

fn build_object(args: Vec<Value>, absent: bool, unique: bool, binary: bool) -> Result<Value> {
    let mut keys = Vec::new();
    let mut pairs = Vec::new();
    let mut text = String::from("{");
    for (i, pair) in args.as_chunks::<2>().0.iter().enumerate() {
        let skip = absent && pair[1].is_null();
        if skip && !unique {
            continue;
        }
        if pair[0].is_null() {
            return Err(jsonfn::null_key(!binary, 2 * i + 1));
        }
        let key = jsonfn::key_text(&pair[0]);
        if unique {
            keys.push(key.clone());
        }
        if skip {
            continue;
        }
        if binary {
            pairs.push((key, json::from_value(&pair[1])?));
            continue;
        }
        if text.len() > 1 {
            text.push_str(", ");
        }
        json::escape(&key, &mut text);
        text.push_str(" : ");
        json::write_value(&pair[1], &mut text)?;
    }
    check_unique(keys.iter().map(String::as_str), binary)?;
    if binary {
        return Ok(Value::Jsonb(Tree::object(pairs).encode()));
    }
    text.push('}');
    Ok(Value::Json(Json::from_stored(text)))
}

fn build_array(items: Vec<Value>, absent: bool, binary: bool) -> Result<Value> {
    let items = items.iter().filter(|v| !absent || !v.is_null());
    if binary {
        return Ok(Value::Jsonb(Tree::Array(items.map(json::from_value).collect::<Result<_>>()?).encode()));
    }
    let mut text = String::from("[");
    for v in items {
        if text.len() > 1 {
            text.push_str(", ");
        }
        json::write_value(v, &mut text)?;
    }
    text.push(']');
    Ok(Value::Json(Json::from_stored(text)))
}

// ---------------------------------------------------------------- dokument jako wiersz

/// Rozbiera argument `json(b)` i podaje go do `f`.
fn with_document<T>(doc: &Value, f: impl FnOnce(Src) -> Result<T>) -> Result<T> {
    match doc {
        Value::Jsonb(j) => f(Src::Node(j.root())),
        v => {
            let text = if let Value::Json(j) = v { j.as_str() } else { v.as_str().unwrap_or_default() };
            f(Src::Text(text, &json::parse(text)?))
        }
    }
}

fn not_object(v: Src) -> Error {
    let what = if v.elements().is_some() { "an array" } else { "a scalar" };
    sql_err("22023", format!("cannot call populate_composite on {what}"))
}

/// `args` = [wiersz bazowy, dokument].
fn populate_record(row: &RowType, args: Vec<Value>, cx: Subqueries) -> Result<Value> {
    if args[1].is_null() {
        return Ok(args.into_iter().next().unwrap_or(Value::Null));
    }
    let base = if let Value::Record(r) = &args[0] { Some(r.values()) } else { None };
    let values = with_document(&args[1], |v| if v.is_object() { row.fill(base, v, cx) } else { Err(not_object(v)) })?;
    row.finish(values, cx)
}

/// `args` = [wiersz bazowy, hstore].
fn populate_hstore(row: &RowType, args: Vec<Value>, cx: Subqueries) -> Result<Value> {
    let Value::Hstore(h) = &args[1] else {
        return Ok(args.into_iter().next().unwrap_or(Value::Null));
    };
    let base = if let Value::Record(r) = &args[0] { Some(r.values()) } else { None };
    let values = row.fill_hstore(base, h, cx)?;
    row.finish(values, cx)
}

/// Wiersz bazowy i dokument, pola wyniku, o ile są znane, i typ wiersza bazowego.
type RecordArgs = ([Bound; 2], Option<Arc<Shape>>, Option<DataType>);

/// Funkcje poza FROM, które dają jeden wiersz.
pub fn is_function(name: &str) -> bool {
    matches!(name, "json_populate_record" | "jsonb_populate_record" | "jsonb_populate_record_valid" | "json_to_record" | "jsonb_to_record")
}

/// Funkcje, które dają wiele wierszy.
pub fn is_set(name: &str) -> bool {
    matches!(name, "json_populate_recordset" | "jsonb_populate_recordset" | "json_to_recordset" | "jsonb_to_recordset")
}

/// Skąd funkcja w FROM bierze wiersze.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// Argumenty: [wiersz bazowy, dokument]; `set` = dokument jest tablicą obiektów.
    Records { row: Arc<RowType>, set: bool, name: String },
    /// Argumenty: [wiersz bazowy, hstore].
    HstoreRecord { row: Arc<RowType> },
    /// Argumenty: [dokument, wartości `PASSING`, wartości `DEFAULT` kolumn].
    Table { names: Vec<String>, root: Level, strict: bool, width: usize },
    /// `XMLTABLE`.
    Xml(super::xmlfn::XmlTable),
}

/// Funkcja w FROM: argumenty, źródło wierszy oraz kolumny i ich sortowania.
pub type Rows = (Vec<Bound>, Source, Vec<ColumnInfo>, Vec<Derivation>);

impl Source {
    /// Wszystkie wiersze dla argumentów `exprs` policzonych na wierszu `input`.
    pub fn rows(&self, exprs: &[Bound], input: &[Value], cx: Subqueries) -> Result<Vec<Vec<Value>>> {
        if let Source::Xml(t) = self {
            return t.rows(exprs, input, cx);
        }
        // wartości `DEFAULT` liczą się dopiero, gdy są potrzebne
        let known = if let Source::Table { names, .. } = self { 1 + names.len() } else { exprs.len() };
        let args = exprs[..known].iter().map(|a| Ok(eval(a, input, cx)?.into_owned())).collect::<Result<Vec<_>>>()?;
        match self {
            Source::Records { row, set, name } => {
                let nulls = || vec![Value::Null; row.targets.len()];
                if !set {
                    return Ok(vec![match populate_record(row, args, cx)? {
                        Value::Record(r) => r.into_values(),
                        _ => nulls(),
                    }]);
                }
                if args[1].is_null() {
                    return Ok(Vec::new());
                }
                let base = if let Value::Record(r) = &args[0] { Some(r.values()) } else { None };
                with_document(&args[1], |v| {
                    let binary = matches!(v, Src::Node(_));
                    let refused = |what: &str| sql_err("22023", format!("cannot call {name} on {what}"));
                    let items = v.elements().ok_or_else(|| match (binary, v.is_object()) {
                        (true, _) => refused("a non-array"),
                        (false, true) => refused("an object"),
                        _ => refused("a scalar"),
                    })?;
                    let mut out = Vec::with_capacity(items.len());
                    for i in items {
                        interrupt::check()?;
                        if !i.is_object() {
                            return Err(sql_err("22023", format!("argument of {name} must be an array of objects")));
                        }
                        let values = row.fill(base, i, cx)?;
                        if row.whole.is_some() {
                            row.finish(values.clone(), cx)?;
                        }
                        out.push(values);
                    }
                    Ok(out)
                })
            }
            Source::HstoreRecord { row } => {
                let nulls = || vec![Value::Null; row.targets.len()];
                Ok(vec![match populate_hstore(row, args, cx)? {
                    Value::Record(r) => r.into_values(),
                    _ => nulls(),
                }])
            }
            Source::Xml(_) => unreachable!("handled above"),
            Source::Table { names, root, strict, width } => {
                let Value::Jsonb(doc) = &args[0] else { return Ok(Vec::new()) };
                let vars = names.iter().zip(&args[1..]).map(|(n, v)| Ok((n.clone(), variable(v)?))).collect::<Result<Vec<_>>>()?;
                let root = root.compile()?;
                let mut t = Filling { vars: &vars, default: &|i| Ok(eval(&exprs[i], input, cx)?.into_owned()), strict: *strict, cx, row: vec![Value::Null; *width], out: Vec::new() };
                t.level(&root, doc)?;
                Ok(t.out)
            }
        }
    }
}

// ---------------------------------------------------------------- JSON_TABLE

/// Ścieżka z kolumnami: (miejsce w wierszu, wartość; `None` = numer porządkowy, ścieżka kolumny).
#[derive(Debug, Clone, PartialEq)]
pub struct Level {
    path: String,
    columns: Vec<(usize, Option<SqlJson>, String)>,
    nested: Vec<Level>,
}

/// To samo ze sparsowanymi ścieżkami.
struct Compiled<'t> {
    path: Path,
    columns: Vec<(usize, Option<(&'t SqlJson, Path)>)>,
    nested: Vec<Compiled<'t>>,
}

impl Level {
    fn compile(&self) -> Result<Compiled<'_>> {
        let mut columns = Vec::with_capacity(self.columns.len());
        for (at, value, path) in &self.columns {
            columns.push((*at, match value {
                Some(v) => Some((v, jsonpath::parse(path)?)),
                None => None,
            }));
        }
        Ok(Compiled { path: jsonpath::parse(&self.path)?, columns, nested: self.nested.iter().map(Level::compile).collect::<Result<_>>()? })
    }
}

struct Filling<'t> {
    vars: &'t [(String, Item)],
    /// Wartość `DEFAULT` spod tego numeru argumentu.
    default: &'t dyn Fn(usize) -> Result<Value>,
    /// `ERROR ON ERROR` całej tabeli: błąd ścieżki wierszy nie jest pustym wynikiem.
    strict: bool,
    cx: Subqueries<'t>,
    row: Vec<Value>,
    out: Vec<Vec<Value>>,
}

impl Filling<'_> {
    /// Dopisuje wiersze jednego poziomu. Zagnieżdżone ścieżki działają jak LEFT JOIN, a kilka obok siebie jak UNION.
    fn level(&mut self, l: &Compiled, doc: &Jsonb) -> Result<()> {
        let items = match jsonpath::try_eval(&l.path, doc.clone(), Vars::Named(self.vars))? {
            Ok(items) => items,
            Err(e) if self.strict => return Err(e),
            Err(_) => Vec::new(),
        };
        for (n, item) in items.into_iter().enumerate() {
            interrupt::check()?;
            let doc = jsonpath::item_jsonb(item);
            for (at, value) in &l.columns {
                self.row[*at] = match value {
                    None => Value::Integer(i32::try_from(n + 1).unwrap_or(i32::MAX)),
                    Some((v, path)) => v.query(&doc, path, Vars::Named(self.vars), self.default, self.cx)?,
                };
            }
            let before = self.out.len();
            for inner in &l.nested {
                self.level(inner, &doc)?;
            }
            if self.out.len() == before {
                self.out.push(self.row.clone());
            }
        }
        self.clear(l);
        Ok(())
    }

    fn clear(&mut self, l: &Compiled) {
        l.columns.iter().for_each(|c| self.row[c.0] = Value::Null);
    }
}

// ---------------------------------------------------------------- wiązanie

fn deriv(ty: DataType) -> Derivation {
    Derivation::for_ty(Ty::Is(ty))
}

/// Czy ten warunek pasuje do funkcji? Inaczej błąd jak w PostgreSQL.
fn check_behavior(b: Option<&OnJson>, op: JsonSyntax, clause: &str, column: Option<&Name>, pos: usize) -> Result<()> {
    let Some(b) = b else { return Ok(()) };
    let (fits, allowed, kind, function) = match op {
        JsonSyntax::Exists => {
            (matches!(b, OnJson::Error | OnJson::True | OnJson::False | OnJson::Unknown), "ERROR, TRUE, FALSE, or UNKNOWN", "EXISTS", "JSON_EXISTS()")
        }
        JsonSyntax::Value => (matches!(b, OnJson::Error | OnJson::Null | OnJson::Default(_)), "ERROR, NULL, or DEFAULT expression", "scalar", "JSON_VALUE()"),
        _ => (
            !matches!(b, OnJson::True | OnJson::False | OnJson::Unknown),
            "ERROR, NULL, EMPTY ARRAY, EMPTY OBJECT, or DEFAULT expression",
            "formatted",
            "JSON_QUERY()",
        ),
    };
    if fits {
        return Ok(());
    }
    let (of, place) = match column {
        Some(c) => (format!(" for column \"{}\"", c.text), format!("{kind} columns")),
        None => (String::new(), function.to_string()),
    };
    let e = sql_err_at("42601", format!("invalid {clause} behavior{of}"), pos);
    Err(e.with_detail(format!("Only {allowed} is allowed in {clause} for {place}.")))
}

impl Binder<'_> {
    /// Dokument, który trzeba odpytać: tekst jest rzutowany na `jsonb`.
    fn json_document(&self, e: &Expr) -> Result<Bound> {
        let bound = self.bind(e)?;
        Ok(match bound.1 {
            Ty::Is(DataType::Jsonb) => bound.0,
            _ => self.explicit_cast(bound, DataType::Jsonb)?.0,
        })
    }

    fn json_path(&self, e: &Expr) -> Result<Bound> {
        let bound = self.bind(e)?;
        let b = match bound.1 {
            Ty::Is(DataType::Jsonpath) => bound.0,
            Ty::Is(t) if !t.storage_type().is_string() => {
                return Err(sql_err("42804", format!("JSON path expression must be of type jsonpath, not of type {}", shown(t))));
            }
            _ => self.explicit_cast(bound, DataType::Jsonpath)?.0,
        };
        jsonpath::watch_zone(&b);
        Ok(b)
    }

    fn passing(&self, list: &[Expr]) -> Result<Vec<Bound>> {
        let mut out = Vec::with_capacity(list.len());
        for e in list {
            let (b, t) = output(self.bind(e)?)?;
            zone::depends_on_types(t, DataType::Text);
            out.push(b);
        }
        Ok(out)
    }

    fn behavior(&self, b: Option<&OnJson>, default: Behavior, ty: DataType, args: &mut Vec<Bound>) -> Result<Behavior> {
        Ok(match b {
            None => default,
            Some(OnJson::Error) => Behavior::Error,
            Some(OnJson::Null) => NULL,
            Some(OnJson::Unknown) => Behavior::Const(Value::Null, "UNKNOWN"),
            Some(OnJson::True) => Behavior::Const(Value::Boolean(true), "TRUE"),
            Some(OnJson::False) => Behavior::Const(Value::Boolean(false), "FALSE"),
            Some(OnJson::EmptyArray) => Behavior::Const(Value::Jsonb(Tree::Array(Vec::new()).encode()), "EMPTY ARRAY"),
            Some(OnJson::EmptyObject) => Behavior::Const(Value::Jsonb(Tree::Object(Vec::new()).encode()), "EMPTY OBJECT"),
            Some(OnJson::Default(e)) => self.default_behavior(e, ty, args)?,
        })
    }

    #[inline(never)]
    fn default_behavior(&self, e: &Expr, ty: DataType, args: &mut Vec<Bound>) -> Result<Behavior> {
        let bound = self.bind(e)?;
        let column = |b: &Bound| matches!(b, Bound::Column(_) | Bound::Outer(..));
        if column(&bound.0) || bound.0.any(&|b| matches!(b, Bound::Subquery(_) | Bound::Agg(_) | Bound::Window(_))) {
            return Err(sql_err("42804", "can only specify a constant, non-aggregate function, or operator expression for DEFAULT"));
        }
        if bound.0.any(&column) {
            return Err(sql_err("42804", "DEFAULT expression must not contain column references"));
        }
        if bound.0.any(&|b| matches!(b, Bound::Srf(_))) {
            return Err(sql_err("42804", "DEFAULT expression must not return a set"));
        }
        let at = args.len();
        let storage = ty.storage_type();
        let (b, loose) = match bound.1 {
            _ if matches!(bound.0, Bound::Const(Value::Null)) => return Ok(NULL),
            Ty::Is(t) if t == ty => (bound.0, false),
            Ty::Is(DataType::Jsonb) => (bound.0, true),
            Ty::Is(DataType::Boolean) if storage != DataType::Integer => (bound.0, true),
            Ty::Is(t) if !can_cast(t, ty, true) => {
                let e = sql_err("42846", format!("cannot cast behavior expression of type {} to {}", shown(t), shown(ty)));
                return Err(e.with_hint(format!("You will need to explicitly cast the expression to type {}.", shown(ty))));
            }
            // za długi tekst ma być błędem, nie zostać po cichu obcięty
            Ty::Is(t) if (storage.is_string() || storage.is_bits()) && !ty.has_domain() => {
                zone::depends_on_types(t, ty);
                (Bound::Cast { expr: Box::new(bound.0), to: ty, explicit: false }, false)
            }
            Ty::Unknown if !ty.has_domain() => (output(coerce(bound, storage)?)?.0, false),
            _ => (self.explicit_cast(bound, ty)?.0, false),
        };
        args.push(b);
        Ok(if loose { Behavior::Loose(at) } else { Behavior::Arg(at) })
    }

    #[inline(never)]
    pub fn bind_json(&self, j: &JsonExpr) -> Result<Typed> {
        let done = match j.op {
            JsonSyntax::Exists | JsonSyntax::Value | JsonSyntax::Query { .. } => self.json_ask(j),
            JsonSyntax::Xml(op) => self.json_args(j).and_then(|args| self.bind_xml(j, op, args)),
            _ => self.json_args(j).and_then(|args| self.json_node(j, args)),
        };
        done.map_err(|e| e.or_at(j.pos))
    }

    fn json_type(&self, j: &JsonExpr, default: DataType) -> Result<DataType> {
        j.returning.as_ref().map_or(Ok(default), |t| self.resolve_type_name(t))
    }

    #[inline(never)]
    fn json_ask(&self, j: &JsonExpr) -> Result<Typed> {
        let mut args = vec![self.json_document(&j.args[0])?, self.json_path(&j.args[1])?];
        args.extend(self.passing(&j.args[2..])?);
        let ty = self.json_type(j, match j.op {
            JsonSyntax::Exists => DataType::Boolean,
            JsonSyntax::Value => DataType::Text,
            _ => DataType::Jsonb,
        })?;
        let mut c = self.json_query(j, ty, None, &mut args)?;
        c.names = j.names.iter().map(|n| n.text.clone()).collect();
        c.args = args;
        Ok((Bound::SqlJson(Box::new(c)), Ty::Is(ty), deriv(ty)))
    }

    /// Osobno od `json_node`, żeby na stosie nie leżała jego ramka, gdy argumentem jest następna funkcja.
    #[inline(never)]
    fn json_args(&self, j: &JsonExpr) -> Result<Vec<Typed>> {
        let mut args = Vec::with_capacity(j.args.len());
        for a in &j.args {
            args.push(self.bind(a)?);
        }
        Ok(args)
    }

    #[inline(never)]
    fn json_node(&self, j: &JsonExpr, args: Vec<Typed>) -> Result<Typed> {
        let returning = |default: DataType| self.json_type(j, default);
        for a in &args {
            if let Ty::Is(t) = a.1 {
                zone::depends_on_types(t, DataType::Text);
            }
        }
        let ty = match j.op {
            JsonSyntax::Is { .. } => DataType::Boolean,
            JsonSyntax::Serialize => returning(DataType::Text)?,
            JsonSyntax::Aggregate(_) => match args[0].1 {
                Ty::Is(t) => returning(t)?,
                Ty::Unknown => DataType::Json,
            },
            _ => returning(DataType::Json)?,
        };
        let storage = ty.storage_type();
        let binary = storage == DataType::Jsonb;
        let first = |args: Vec<Typed>| args.into_iter().next().expect("one argument");
        let values = |args: Vec<Typed>| args.into_iter().map(|a| output(a).map(|e| e.0)).collect::<Result<Vec<_>>>();
        let (op, args) = match j.op {
            JsonSyntax::Is { what, unique } => {
                let (b, t) = output(first(args))?;
                if !t.storage_type().is_string() && !matches!(t.storage_type(), DataType::Json | DataType::Jsonb | DataType::Bytea) {
                    return Err(sql_err("42804", format!("cannot use type {} in IS JSON predicate", shown(t))));
                }
                (Op::Is { what, unique }, vec![b])
            }
            JsonSyntax::Object { absent, unique } => {
                for a in args.iter().step_by(2) {
                    if matches!(a.1, Ty::Is(t) if matches!(t, DataType::Json | DataType::Jsonb) || t.is_row() || t.is_array()) {
                        return Err(sql_err("22023", "key value must be scalar, not array, composite, or json"));
                    }
                }
                (Op::Object { absent, unique, binary }, values(args)?)
            }
            JsonSyntax::Array { absent } => (Op::Array { absent, binary }, values(args)?),
            JsonSyntax::ArrayOf => (Op::ArrayOf { binary }, values(args)?),
            JsonSyntax::Scalar => (Op::Scalar, values(args)?),
            JsonSyntax::Parse { unique: false } => (Op::Convert, vec![self.explicit_cast(first(args), DataType::Json)?.0]),
            JsonSyntax::Parse { .. } => {
                let (b, t) = output(first(args))?;
                if !t.is_string() {
                    return Err(sql_err("42804", "cannot use non-string types with WITH UNIQUE KEYS clause"));
                }
                (Op::ParseUnique, vec![b])
            }
            JsonSyntax::Serialize => {
                if !storage.is_string() && storage != DataType::Bytea {
                    let e = sql_err("42804", format!("cannot use type {} in RETURNING clause of JSON_SERIALIZE()", shown(ty)));
                    return Err(e.with_hint("Try returning a string type or bytea."));
                }
                let a = first(args);
                let doc = match a.1 {
                    Ty::Is(DataType::Json | DataType::Jsonb) => a.0,
                    Ty::Is(t) if !t.is_string() => {
                        return Err(sql_err("42804", "cannot use non-string types with implicit FORMAT JSON clause"));
                    }
                    _ => self.explicit_cast(a, DataType::Json)?.0,
                };
                (Op::Convert, vec![doc])
            }
            _ => {
                let a = first(args);
                if j.returning.is_none() {
                    return Ok(a);
                }
                (Op::Convert, vec![a.0])
            }
        };
        if !matches!(j.op, JsonSyntax::Is { .. }) && !storage.is_string() && !matches!(storage, DataType::Json | DataType::Jsonb | DataType::Bytea) {
            return Err(sql_err("42846", format!("cannot cast type json to {}", shown(ty))));
        }
        let c = SqlJson::new(op, args, Target::new(self, ty)?);
        Ok((Bound::SqlJson(Box::new(c)), Ty::Is(ty), deriv(ty)))
    }

    /// Funkcja odpytująca; wartości `DEFAULT` trafiają na koniec `args`.
    fn json_query(&self, j: &JsonExpr, ty: DataType, column: Option<&Name>, args: &mut Vec<Bound>) -> Result<SqlJson> {
        check_behavior(j.on_empty.as_ref(), j.op, "ON EMPTY", column, j.pos)?;
        check_behavior(j.on_error.as_ref(), j.op, "ON ERROR", column, j.pos)?;
        let op = match j.op {
            JsonSyntax::Exists => Op::Exists,
            JsonSyntax::Value => Op::Value,
            JsonSyntax::Query { wrapper, omit_quotes } => Op::Query { wrapper, omit_quotes },
            _ => unreachable!("not a query function"),
        };
        let failed = if op == Op::Exists { Behavior::Const(Value::Boolean(false), "FALSE") } else { NULL };
        let mut c = SqlJson::new(op, Vec::new(), Target::new(self, ty)?);
        c.on_empty = self.behavior(j.on_empty.as_ref(), NULL, ty, args)?;
        c.on_error = self.behavior(j.on_error.as_ref(), failed, ty, args)?;
        c.column = column.map(|n| n.text.clone());
        Ok(c)
    }

    // ------------------------------------------------------------ wiersze

    /// Tabela albo widok jako typ wiersza (`NULL::tabela`).
    pub fn row_type(&self, name: &ObjectName) -> Result<Option<Arc<RowType>>> {
        let Some(session) = self.session else { return Ok(None) };
        let found = |r: Result<Arc<Table>>| match r {
            Ok(t) => Ok(Some(t)),
            Err(e) if matches!(e.sqlstate(), "42P01" | "3F000") => Ok(None),
            Err(e) => Err(e),
        };
        let table = found(session.table(name))?;
        let shape = if let Some(t) = &table {
            let fields = t.columns.iter().map(|c| Field { name: c.name.clone(), ty: c.ty, deriv: c.derivation() }).collect();
            Shape::new(fields)
        } else if let Some(v) = session.view(name)? {
            let columns: Vec<_> = v.columns.iter().map(|c| (c.name.clone(), c.data_type)).collect();
            Shape::of(&columns)
        } else {
            return Ok(None);
        };
        // zapisane wyrażenie nie wie, że ktoś zmienił kolumny tabeli
        let stored = self.tables.iter().any(|t| t.row == TableRow::Stored) || zone::is_storing() && session.recorder().is_none();
        if stored {
            return Err(sql_err_at("0A000", "a table's row type is not supported in this expression", name.pos()));
        }
        if let Some(r) = session.recorder() {
            let Some(t) = &table else {
                return Err(sql_err_at("0A000", "a view's row type is not supported in a view", name.pos()));
            };
            r.row_type(t, name.pos());
        }
        RowType::new(self, shape).map(Some)
    }

    /// `x::tabela`.
    #[inline(never)]
    pub fn cast_row(&self, expr: &Expr, row: Arc<RowType>, name: &ObjectName) -> Result<Typed> {
        let refused = |t: &str| sql_err("42846", format!("cannot cast type {t} to {}", name.name.text));
        let (e, ty, d) = self.bind(expr)?;
        let fields = Derivation::Fields(row.shape.clone());
        if matches!(e, Bound::Const(Value::Null)) {
            return Ok((e, Ty::Is(DataType::Record), fields));
        }
        let e = match (ty, d) {
            // liczba kolumn tabeli może się zmienić, a widok ma działać dalej
            (Ty::Is(DataType::Record), _) if self.session.is_some_and(|s| s.recorder().is_some()) => {
                return Err(sql_err_at("0A000", "casting a row to a table's row type is not supported in a view", name.pos()));
            }
            (Ty::Is(DataType::Record), Derivation::Fields(s)) if s.known => {
                let wrong = |why: String| refused("record").with_detail(why);
                if s.fields.len() != row.shape.fields.len() {
                    let few = s.fields.len() < row.shape.fields.len();
                    return Err(wrong(format!("Input has too {} columns.", if few { "few" } else { "many" })));
                }
                for (i, (from, to)) in s.fields.iter().zip(&row.shape.fields).enumerate() {
                    if !can_cast(from.ty, to.ty, true) && from.ty != to.ty {
                        return Err(wrong(format!("Cannot cast type {} to {} in column {}.", shown(from.ty), shown(to.ty), i + 1)));
                    }
                    zone::depends_on_types(from.ty, to.ty);
                }
                e
            }
            (Ty::Is(DataType::Record), _) => e,
            (Ty::Is(t), _) if !t.is_string() => return Err(refused(&shown(t))),
            (t, d) => output(coerce((e, t, d), DataType::Text)?)?.0,
        };
        Ok((Bound::Record(Box::new(super::record::RecordOp::Cast { expr: e, row })), Ty::Is(DataType::Record), fields))
    }

    /// Argumenty funkcji `json(b)_populate_*` i `json(b)_to_*`: [wiersz bazowy, dokument], pola wyniku, o ile je zna, i typ wiersza.
    fn record_args(&self, name: &str, mut args: Vec<Typed>) -> Result<RecordArgs> {
        let types: Vec<_> = args.iter().map(|a| a.1.name()).collect();
        let missing = || no_match(format!("function {name}({}) does not exist", types.join(", ")));
        let doc_type = if name.starts_with("jsonb") { DataType::Jsonb } else { DataType::Json };
        let with_base = name.contains("_populate_");
        // `use_json_as_text` niczego dziś nie zmienia (w PostgreSQL też)
        if with_base && args.len() == 3 && doc_type == DataType::Json {
            coerce(args.remove(2), DataType::Boolean)?;
        }
        if args.len() != 1 + usize::from(with_base) {
            return Err(missing());
        }
        let doc = match coerce(args.remove(args.len() - 1), doc_type)? {
            (e, Ty::Is(t), _) if t == doc_type => e,
            _ => return Err(missing()),
        };
        let Some((base, ty, d)) = args.pop() else { return Ok(([Bound::Const(Value::Null), doc], None, None)) };
        match (ty, d) {
            (Ty::Is(t), Derivation::Fields(s)) if t.is_row() => Ok(([base, doc], s.known.then_some(s), Some(t))),
            (Ty::Unknown, _) => Err(sql_err("42804", "could not determine polymorphic type because input has type unknown")),
            _ => Err(sql_err("42804", format!("first argument of {name} must be a row type"))),
        }
    }

    /// Wywołanie poza FROM. `json(b)_to_record` ma sens tylko z listą kolumn, a ta jest tylko w FROM.
    #[inline(never)]
    pub fn record_call(&self, name: &str, args: Vec<Typed>) -> Result<Typed> {
        let valid = name.ends_with("_valid");
        let (args, shape, ty) = self.record_args(name, args)?;
        let shape = shape.ok_or_else(|| self.no_shape(name))?;
        let op = Op::Record { row: RowType::of_domain(self, shape.clone(), ty)?, valid };
        let ty = shape.data_type();
        let e = Bound::SqlJson(Box::new(SqlJson::new(op, args.into(), Target::plain(ty))));
        Ok(if valid { (e, Ty::Is(DataType::Boolean), Derivation::None) } else { (e, Ty::Is(ty), Derivation::Fields(shape)) })
    }

    fn no_shape(&self, name: &str) -> Error {
        if name.contains("_to_") {
            return sql_err("0A000", "function returning record called in context that cannot accept type record")
                .with_hint("Call the function in the FROM clause using a column definition list.");
        }
        sql_err("0A000", format!("could not determine row type for result of {name}")).with_hint(
            "Provide a non-null record argument, or call the function in the FROM clause using a column definition list.",
        )
    }

    /// Zbiór wierszy w liście SELECT (`SELECT jsonb_populate_recordset(NULL::t, j)`).
    pub fn record_set(&self, name: &str, args: Vec<Typed>) -> Result<(Vec<Bound>, Source, Arc<Shape>)> {
        let (args, shape, ty) = self.record_args(name, args)?;
        let shape = shape.ok_or_else(|| self.no_shape(name))?;
        Ok((args.into(), Source::Records { row: RowType::of_domain(self, shape.clone(), ty)?, set: true, name: name.into() }, shape))
    }

    /// Te same funkcje w FROM.
    #[inline(never)]
    pub fn record_source(&self, f: &FuncRef) -> Result<Rows> {
        let name = f.name.name.text.as_str();
        let (args, shape, ty) = self.record_args(name, self.bind_all(&f.args)?)?;
        let shape = match (f.fields.is_empty(), shape) {
            (true, Some(s)) => s,
            (true, None) => {
                return Err(sql_err_at("42601", "a column definition list is required for functions returning \"record\"", f.name.pos()));
            }
            (false, Some(_)) => {
                let msg = "a column definition list is redundant for a function returning a named composite type";
                return Err(sql_err_at("42601", msg, f.fields[0].name.pos));
            }
            (false, None) => self.defined_shape(&f.fields)?,
        };
        let columns = shape.fields.iter().map(|x| ColumnInfo { name: x.name.clone(), data_type: x.ty }).collect();
        let derivs = shape.fields.iter().map(|x| x.deriv.clone()).collect();
        let source = Source::Records { row: RowType::of_domain(self, shape, ty)?, set: is_set(name), name: name.into() };
        Ok((args.into(), source, columns, derivs))
    }

    /// `populate_record(wiersz, hstore)` i `wiersz #= hstore` poza FROM.
    #[inline(never)]
    pub fn populate_hstore(&self, mut args: Vec<Typed>, name: &str) -> Result<Typed> {
        let h_arg = args.remove(1);
        let (h, _, _) = coerce(h_arg, DataType::Base(super::base_type::BaseKind::Hstore))?;
        let (base, ty, d) = args.remove(0);
        let shape = match (ty, d) {
            (Ty::Is(t), Derivation::Fields(s)) if t.is_row() && s.known => s,
            (Ty::Is(t), _) if t.is_row() => return Err(self.no_shape(name)),
            (Ty::Unknown, _) => return Err(sql_err("42804", "could not determine polymorphic type because input has type unknown")),
            _ => return Err(sql_err("42804", format!("first argument of {name} must be a row type"))),
        };
        let ty = shape.data_type();
        let op = Op::PopulateHstore { row: RowType::new(self, shape.clone())? };
        let e = Bound::SqlJson(Box::new(SqlJson::new(op, vec![base, h], Target::plain(ty))));
        Ok((e, Ty::Is(ty), Derivation::Fields(shape)))
    }

    /// `populate_record(wiersz, hstore)` w FROM.
    #[inline(never)]
    pub fn hstore_record_source(&self, f: &FuncRef, mut args: Vec<Typed>) -> Result<Rows> {
        let h_arg = args.remove(1);
        let (h, _, _) = coerce(h_arg, DataType::Base(super::base_type::BaseKind::Hstore))?;
        let (base, ty, d) = args.remove(0);
        let shape = match (ty, d) {
            (Ty::Is(t), Derivation::Fields(s)) if t.is_row() => s.known.then_some(s),
            (Ty::Unknown, _) => return Err(sql_err("42804", "could not determine polymorphic type because input has type unknown")),
            _ => return Err(sql_err("42804", "first argument of populate_record must be a row type")),
        };
        let shape = match (f.fields.is_empty(), shape) {
            (true, Some(s)) => s,
            (true, None) => return Err(sql_err_at("42601", "a column definition list is required for functions returning \"record\"", f.name.pos())),
            (false, Some(_)) => return Err(sql_err_at("42601", "a column definition list is redundant for a function returning a named composite type", f.fields[0].name.pos)),
            (false, None) => self.defined_shape(&f.fields)?,
        };
        let columns = shape.fields.iter().map(|x| ColumnInfo { name: x.name.clone(), data_type: x.ty }).collect();
        let derivs = shape.fields.iter().map(|x| x.deriv.clone()).collect();
        let source = Source::HstoreRecord { row: RowType::new(self, shape)? };
        Ok((vec![base, h], source, columns, derivs))
    }

    /// Nazwy i typy z listy kolumn.
    pub fn defined_columns(&self, defs: &[FieldDef]) -> Result<Vec<(String, DataType)>> {
        Ok(self.defined_shape(defs)?.fields.iter().map(|f| (f.name.clone(), f.ty)).collect())
    }

    fn defined_shape(&self, defs: &[FieldDef]) -> Result<Arc<Shape>> {
        let mut fields: Vec<Field> = Vec::with_capacity(defs.len());
        for d in defs {
            let ty = self.resolve_type_name(&d.ty)?;
            if fields.iter().any(|f| f.name == d.name.text) {
                return Err(sql_err_at("42701", format!("column \"{}\" specified more than once", d.name.text), d.name.pos));
            }
            if ty.element().unwrap_or(ty) == DataType::Record {
                return Err(sql_err_at("42P16", format!("column \"{}\" has pseudo-type {}", d.name.text, shown(ty)), d.name.pos));
            }
            let mut derivation = deriv(ty);
            if let Some(c) = &d.collation {
                let named = self.collation(c)?;
                if !ty.is_collatable() {
                    super::collation::without_collation(ty, &named.collation, c.pos())?;
                    fields.push(Field { name: d.name.text.clone(), ty, deriv: derivation });
                    continue;
                }
                if let Some(r) = self.session.and_then(|s| s.recorder()) {
                    r.collation(&named, c);
                }
                derivation = Derivation::Explicit(Arc::new(named)).into_implicit();
            }
            fields.push(Field { name: d.name.text.clone(), ty, deriv: derivation });
        }
        Ok(Shape::new(fields))
    }

    /// `JSON_TABLE(...)`.
    #[inline(never)]
    pub fn json_table(&self, args: &[Expr], t: &JsonTable) -> Result<Rows> {
        if let Some(b) = &t.on_error
            && !matches!(b, OnJson::Error | OnJson::EmptyArray)
        {
            let e = sql_err_at("42601", "invalid ON ERROR behavior", t.pos);
            return Err(e.with_detail("Only EMPTY [ ARRAY ] or ERROR is allowed in the top-level ON ERROR clause."));
        }
        let mut bound = vec![self.json_document(&args[0])?];
        bound.extend(self.passing(&args[1..])?);
        let mut columns = Vec::new();
        let mut names = std::collections::HashSet::new();
        let root = self.json_level(&t.root, &mut bound, &mut columns, &mut names)?;
        let derivs = columns.iter().map(|c| deriv(c.data_type)).collect();
        let names = t.names.iter().map(|n| n.text.clone()).collect();
        let source = Source::Table { names, root, strict: matches!(t.on_error, Some(OnJson::Error)), width: columns.len() };
        Ok((bound, source, columns, derivs))
    }

    fn json_level<'t>(
        &self,
        l: &'t JsonLevel,
        args: &mut Vec<Bound>,
        columns: &mut Vec<ColumnInfo>,
        names: &mut std::collections::HashSet<&'t str>,
    ) -> Result<Level> {
        let mut unique = |n: &'t Name| match names.insert(&n.text) {
            true => Ok(()),
            false => Err(sql_err_at("42712", format!("duplicate JSON_TABLE column or path name: {}", n.text), n.pos)),
        };
        l.name.as_ref().map_or(Ok(()), &mut unique)?;
        let mut out = Vec::with_capacity(l.columns.len());
        let mut numbered = false;
        for c in &l.columns {
            unique(&c.name)?;
            let path = c.path.clone().unwrap_or_else(|| format!("$.{}", jsonpath::quote(&c.name.text)));
            let mut ty = DataType::Integer;
            let value = match &c.value {
                None if numbered => return Err(sql_err_at("42601", "only one FOR ORDINALITY column is allowed", c.name.pos)),
                None => {
                    numbered = true;
                    None
                }
                Some(j) => {
                    ty = self.resolve_type_name(j.returning.as_ref().expect("every column has a type"))?;
                    let mut j = j.clone();
                    // dokumentu i tablicy nie da się oddać jako skalara
                    if j.op == JsonSyntax::Value && (ty.is_array() || matches!(ty, DataType::Json | DataType::Jsonb)) {
                        j.op = JsonSyntax::Query { wrapper: Wrapper::Without, omit_quotes: false };
                    }
                    Some(self.json_query(&j, ty, Some(&c.name), args)?)
                }
            };
            self.table_path(&path, c.name.pos)?;
            out.push((columns.len(), value, path));
            columns.push(ColumnInfo { name: c.name.text.clone(), data_type: ty });
        }
        self.table_path(&l.path, 0)?;
        let nested = l.nested.iter().map(|n| self.json_level(n, args, columns, names)).collect::<Result<_>>()?;
        Ok(Level { path: l.path.clone(), columns: out, nested })
    }

    /// Sprawdza ścieżkę od razu, żeby literówka była błędem także dla pustego dokumentu.
    fn table_path(&self, path: &str, pos: usize) -> Result<()> {
        jsonpath::parse(path).map_err(|e| if pos > 0 { e.or_at(pos) } else { e })?;
        jsonpath::watch_zone(&Bound::Const(Value::Jsonpath(path.into())));
        Ok(())
    }
}
