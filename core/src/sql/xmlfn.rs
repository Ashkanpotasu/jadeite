//! Funkcje SQL/XML (0.13.0, 25e): budowanie (`XMLELEMENT`, `XMLFOREST`...), `XMLSERIALIZE`, `IS DOCUMENT`, `xpath` i `XMLTABLE`.
//!
//! Nazwy elementów i atrybutów są pierwszym argumentem wywołania (stała tablica tekstów), więc plan zapytania widzi zwykłą funkcję.

use super::array::Array;
use super::ast::*;
use super::builtin::F;
use super::collation::{Collation, Derivation};
use super::enum_type::display_type_name as shown;
use super::exec::ColumnInfo;
use super::expr::{Binder, Bound, Subqueries, Ty, Typed, coerce, eval as eval_bound, output};
use super::func::{Call, Scalar};
use super::json::moment_text;
use super::sqljson::{Source, Target};
use super::types::{DataType, Value, can_cast};
use super::xml::{Decl, Doc, Kind, Mode, Xml, escape, escape_attribute, is_name_char, is_name_start};
use super::xpath::{self, At, XPath, number_text, string_value};
use super::zone;
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::interrupt;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum XmlFn {
    Parse { document: bool },
    Serialize { document: bool, indent: bool },
    /// Argumenty: nazwy (elementu i atrybutów), wartości atrybutów, zawartość.
    Element { attributes: usize },
    Forest,
    Concat,
    Pi,
    Root(Standalone),
    IsDocument,
    Comment,
    Text,
    WellFormed { document: bool },
    /// `xpath`, `xpath_exists` i `xmlexists`.
    Select { exists: bool },
}

/// Nazwa SQL jako nazwa w XML-u, jak `map_sql_identifier_to_xml_name`: znak niedozwolony w nazwie staje się `_xHHHH_`.
/// `full` = nazwa wzięta z kolumny, w której dwukropek i `xml` na początku też nic nie znaczą.
pub fn xml_name(name: &str, full: bool) -> String {
    let mut out = String::with_capacity(name.len());
    let mut rest = name.chars();
    let xml = full && name.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("xml"));
    let mut first = true;
    while let Some(c) = rest.next() {
        let escaped = match c {
            ':' => first || full,
            '_' => rest.as_str().starts_with('x'),
            _ if first && xml => true,
            c if first => !is_name_start(c),
            c => !is_name_char(c),
        };
        if escaped {
            out += &format!("_x{:04X}_", c as u32);
        } else {
            out.push(c);
        }
        first = false;
    }
    out
}

/// Funkcje z PostgreSQL, których jeszcze nie ma.
pub fn is_missing(name: &str) -> bool {
    name == "xmlvalidate"
        || ["table", "query", "cursor", "schema", "database"].iter().any(|p| {
            name.strip_prefix(p).is_some_and(|r| matches!(r, "_to_xml" | "_to_xmlschema" | "_to_xml_and_xmlschema"))
        })
}

fn call(f: XmlFn, args: Vec<Bound>, ty: DataType) -> Typed {
    let call = Call { f: Scalar::Table(F::Xml(f)), args, collation: Collation::default(), stable: false };
    (Bound::Call(Box::new(call)), Ty::Is(ty), Derivation::for_ty(Ty::Is(ty)))
}

/// Argument, który musi dać się przypisać do typu `to`.
fn demand(e: Typed, to: DataType, what: &str) -> Result<Bound> {
    let (b, ty, _) = coerce(e, to)?;
    match ty {
        Ty::Is(t) if t == to => Ok(b),
        Ty::Is(t) if can_cast(t, to, false) => {
            zone::depends_on_types(t, to);
            Ok(Bound::Cast { expr: Box::new(b), to, explicit: false })
        }
        t => Err(sql_err("42804", format!("argument of {what} must be type {}, not type {}", to.base_name(), t.name()))),
    }
}

impl Binder<'_> {
    #[inline(never)]
    pub fn bind_xml(&self, j: &JsonExpr, op: XmlSyntax, args: Vec<Typed>) -> Result<Typed> {
        const XML: DataType = DataType::Xml;
        let mut args = args.into_iter();
        let mut next = |to: DataType, what: &str| demand(args.next().expect("the parser gave an argument"), to, what);
        Ok(match op {
            XmlSyntax::Parse { document } => call(XmlFn::Parse { document }, vec![next(DataType::Text, "XMLPARSE")?], XML),
            XmlSyntax::IsDocument => call(XmlFn::IsDocument, vec![next(XML, "IS DOCUMENT")?], DataType::Boolean),
            XmlSyntax::Serialize { document, indent } => {
                let done = call(XmlFn::Serialize { document, indent }, vec![next(XML, "XMLSERIALIZE")?], DataType::Text);
                let ty = self.resolve_type_name(j.returning.as_ref().expect("XMLSERIALIZE has a type"))?;
                if ty == DataType::Text {
                    return Ok(done);
                }
                if !ty.is_string() {
                    return Err(sql_err("42846", format!("cannot cast XMLSERIALIZE result to {}", shown(ty))));
                }
                let cast = Bound::Cast { expr: Box::new(done.0), to: ty.storage_type(), explicit: false };
                let cast = if ty.has_domain() { self.wrap_domain(cast, ty, false)? } else { cast };
                (cast, Ty::Is(ty), Derivation::for_ty(Ty::Is(ty)))
            }
            XmlSyntax::Root(standalone) => {
                let mut list = vec![next(XML, "XMLROOT")?];
                if j.args.len() > 1 {
                    list.push(next(DataType::Text, "XMLROOT")?);
                }
                call(XmlFn::Root(standalone), list, XML)
            }
            XmlSyntax::Concat => {
                let list = args.map(|a| demand(a, XML, "XMLCONCAT")).collect::<Result<_>>()?;
                call(XmlFn::Concat, list, XML)
            }
            XmlSyntax::Pi => {
                let mut list = vec![names(j)];
                if !j.args.is_empty() {
                    list.push(next(DataType::Text, "XMLPI")?);
                }
                call(XmlFn::Pi, list, XML)
            }
            XmlSyntax::Forest | XmlSyntax::Element { .. } => {
                if let Some(r) = self.session.and_then(|s| s.recorder()) {
                    let skip = usize::from(op != XmlSyntax::Forest);
                    for (name, e) in j.names[skip..].iter().zip(&j.args) {
                        if let Expr::Column { name: column, .. } = e
                            && name.pos > column.pos
                            && name.text == xml_name(&column.text, true)
                        {
                            r.item(column.pos, name.pos);
                        }
                    }
                }
                let mut list = vec![names(j)];
                for a in args {
                    let (b, t) = output(a)?;
                    zone::depends_on_types(t, DataType::Text);
                    list.push(b);
                }
                let f = if let XmlSyntax::Element { attributes } = op { XmlFn::Element { attributes } } else { XmlFn::Forest };
                call(f, list, XML)
            }
            XmlSyntax::Column { .. } => return Err(sql_err_at("XX000", "XMLTABLE column outside of XMLTABLE", j.pos)),
        })
    }

    /// `XMLTABLE(...)`.
    #[inline(never)]
    pub fn xml_table(&self, args: &[Expr], t: &JsonTable) -> Result<super::sqljson::Rows> {
        let what = "XMLTABLE";
        let mut bound = Vec::with_capacity(args.len());
        for (i, a) in args.iter().enumerate() {
            bound.push(demand(self.bind(a)?, if i == 0 { DataType::Xml } else { DataType::Text }, what)?);
        }
        let mut infos: Vec<ColumnInfo> = Vec::new();
        let mut columns = Vec::new();
        for c in &t.root.columns {
            if infos.iter().any(|i| i.name == c.name.text) {
                return Err(sql_err_at("42601", format!("column name \"{}\" is not unique", c.name.text), c.name.pos));
            }
            let mut ty = DataType::Integer;
            columns.push(match &c.value {
                None if columns.contains(&None) => return Err(sql_err_at("42601", "only one FOR ORDINALITY column is allowed", c.name.pos)),
                None => None,
                Some(j) => {
                    let JsonSyntax::Xml(XmlSyntax::Column { path, default, not_null }) = j.op else {
                        return Err(sql_err_at("XX000", "wrong XMLTABLE column", j.pos));
                    };
                    ty = self.resolve_type_name(j.returning.as_ref().expect("every column has a type"))?;
                    let mut list = j.args.iter();
                    let mut column = Column { name: c.name.text.clone(), path: None, default: None, not_null, target: Target::new(self, ty)?, xml: ty.storage_type() == DataType::Xml };
                    if path && let Some(e) = list.next() {
                        column.path = Some(bound.len());
                        bound.push(demand(self.bind(e)?, DataType::Text, what)?);
                    }
                    if default && let Some(e) = list.next() {
                        column.default = Some(bound.len());
                        bound.push(self.assign(e, &c.name.text, ty)?);
                    }
                    Some(column)
                }
            });
            infos.push(ColumnInfo { name: c.name.text.clone(), data_type: ty });
        }
        let derivs = infos.iter().map(|c| Derivation::for_ty(Ty::Is(c.data_type))).collect();
        let source = Source::Xml(XmlTable { spaces: t.names.iter().map(|n| n.text.clone()).collect(), columns });
        Ok((bound, source, infos, derivs))
    }
}

fn names(j: &JsonExpr) -> Bound {
    let list = j.names.iter().map(|n| Value::Text(n.text.clone())).collect();
    Bound::Const(Value::from(Array::new(DataType::Text, list)))
}

// ---------------------------------------------------------------- obliczanie

/// Wartość SQL w środku elementu, jak `map_sql_value_to_xml_value`; `raw` = bez zamiany znaków specjalnych (atrybut zrobi to sam).
fn xml_value(v: &Value, raw: bool) -> Result<String> {
    let text = match v {
        Value::Xml(_) => return Ok(v.to_string()),
        Value::Boolean(b) => return Ok(b.to_string()),
        Value::Date(_) | Value::Timestamp(_) | Value::Timestamptz(_) => return Ok(moment_text(v)),
        Value::Bytea(b) => {
            let text = super::encode::encode(b, "base64")?.replace('\n', "");
            let lines: Vec<_> = text.as_bytes().chunks(72).map(|l| std::str::from_utf8(l).unwrap_or_default()).collect();
            return Ok(lines.join("\r\n"));
        }
        Value::Array(a) => {
            let mut out = String::new();
            for v in a.elements().iter().filter(|v| !v.is_null()) {
                out += &format!("<element>{}</element>", xml_value(v, false)?);
            }
            return Ok(out);
        }
        v => v.to_string(),
    };
    Ok(if raw { text } else { escape(&text) })
}

fn name_at(v: &Value, i: usize) -> &str {
    if let Value::Array(a) = v { a.elements().get(i).and_then(Value::as_str).unwrap_or_default() } else { "" }
}

fn xml(s: String) -> Value {
    Value::Xml(Xml::trusted(s))
}

/// Łączy kawałki i ich deklaracje, jak `xmlconcat`: wersja zostaje, gdy jest wszędzie ta sama, a `standalone`, gdy mają je wszystkie.
pub fn concat<'x>(parts: impl Iterator<Item = &'x str>) -> String {
    let (mut version, mut same) = (None::<String>, true);
    let mut standalone = Some(true);
    let mut out = String::new();
    for p in parts {
        let (decl, rest) = Decl::split(p).unwrap_or((Decl::default(), p));
        standalone = match (standalone, decl.standalone) {
            (Some(a), Some(b)) => Some(a && b),
            _ => None,
        };
        same &= decl.version.is_some() && version.as_ref().is_none_or(|v| Some(v) == decl.version.as_ref());
        version = version.or(decl.version);
        out += rest;
    }
    let decl = Decl { version: version.filter(|_| same), standalone };
    format!("{decl}{out}")
}

/// Funkcje, dla których NULL w argumencie nie znaczy od razu NULL-a w wyniku.
pub fn takes_nulls(f: XmlFn) -> bool {
    matches!(f, XmlFn::Element { .. } | XmlFn::Forest | XmlFn::Concat | XmlFn::Pi | XmlFn::Root(_))
}

pub fn eval(f: XmlFn, v: &[Value]) -> Result<Value> {
    let bad = || Error::Corruption("xml function on other values".into());
    let text = |i: usize| v.get(i).and_then(Value::as_str).unwrap_or_default();
    let doc = |i: usize| if let Some(Value::Xml(x)) = v.get(i) { Ok(x.as_str()) } else { Err(bad()) };
    Ok(match f {
        XmlFn::Parse { document } => {
            Doc::parse(text(0), if document { Mode::Document } else { Mode::Content })?;
            xml(text(0).into())
        }
        XmlFn::IsDocument => Value::Boolean(is_valid(doc(0)?, Mode::Document)?),
        XmlFn::WellFormed { document } => Value::Boolean(is_valid(text(0), if document { Mode::Document } else { Mode::Content })?),
        XmlFn::Text => xml(escape(text(0)).replace('"', "&quot;").replace("&#x0d;", "&#13;")),
        XmlFn::Comment => {
            let s = text(0);
            if s.contains("--") || s.ends_with('-') {
                return Err(sql_err("2200S", "invalid XML comment"));
            }
            xml(format!("<!--{s}-->"))
        }
        XmlFn::Serialize { document, indent } => Value::Text(serialize(doc(0)?, document, indent)?),
        XmlFn::Element { attributes } => {
            let name = name_at(&v[0], 0);
            let (values, content) = v[1..].split_at_checked(attributes).ok_or_else(bad)?;
            let mut out = format!("<{name}");
            for (i, a) in values.iter().enumerate().filter(|a| !a.1.is_null()) {
                out += &format!(" {}=\"", name_at(&v[0], i + 1));
                escape_attribute(&xml_value(a, true)?, &mut out);
                out.push('"');
            }
            if content.iter().all(Value::is_null) {
                return Ok(xml(out + "/>"));
            }
            out.push('>');
            for c in content.iter().filter(|c| !c.is_null()) {
                out += &xml_value(c, false)?;
            }
            xml(out + &format!("</{name}>"))
        }
        XmlFn::Forest => {
            if v[1..].iter().all(Value::is_null) {
                return Ok(Value::Null);
            }
            let mut out = String::new();
            for (i, x) in v[1..].iter().enumerate().filter(|x| !x.1.is_null()) {
                let name = name_at(&v[0], i);
                out += &format!("<{name}>{}</{name}>", xml_value(x, false)?);
            }
            xml(out)
        }
        XmlFn::Concat => {
            if v.iter().all(Value::is_null) {
                return Ok(Value::Null);
            }
            xml(concat(v.iter().filter_map(|v| if let Value::Xml(x) = v { Some(x.as_str()) } else { None })))
        }
        XmlFn::Pi => {
            let refused = |why: String| sql_err("2200T", "invalid XML processing instruction").with_detail(why);
            let target = name_at(&v[0], 0);
            if target.eq_ignore_ascii_case("xml") {
                return Err(refused(format!("XML processing instruction target name cannot be \"{target}\".")));
            }
            match v.get(1) {
                None => xml(format!("<?{target}?>")),
                Some(Value::Null) => Value::Null,
                Some(_) if text(1).contains("?>") => return Err(refused("XML processing instruction cannot contain \"?>\".".into())),
                Some(_) => xml(format!("<?{target} {}?>", text(1).trim_start_matches(' '))),
            }
        }
        XmlFn::Root(standalone) => {
            if v[0].is_null() {
                return Ok(Value::Null);
            }
            let s = doc(0)?;
            let (mut decl, rest) = Decl::split(s).unwrap_or((Decl::default(), s));
            decl.version = v.get(1).and_then(Value::as_str).map(String::from);
            match standalone {
                Standalone::Kept => {}
                Standalone::Yes => decl.standalone = Some(true),
                Standalone::No => decl.standalone = Some(false),
                Standalone::None => decl.standalone = None,
            }
            xml(format!("{decl}{rest}"))
        }
        XmlFn::Select { exists } => {
            let spaces = v.get(2).map_or_else(|| Ok(Vec::new()), namespaces)?;
            let tree = whole(doc(1)?)?;
            let found = XPath::parse(text(0), &spaces)?.eval(&tree, 0, 1)?;
            let items = match &found {
                xpath::Value::Nodes(n) => n.iter().map(|n| node_text(&tree, n)).collect(),
                // sam wynik liczbowy ma zapis `double precision`, a nie ten z XPath (15 cyfr)
                xpath::Value::Number(n) => vec![Value::Double(*n).to_string()],
                v => vec![scalar_text(v)],
            };
            if exists {
                Value::Boolean(!items.is_empty())
            } else {
                Value::from(Array::new(DataType::Xml, items.into_iter().map(xml).collect()))
            }
        }
    })
}

/// Czy tekst da się przeczytać? Błędy, które nie mówią o składni (np. przerwanie), przechodzą dalej.
fn is_valid(s: &str, mode: Mode) -> Result<bool> {
    match Doc::parse(s, mode) {
        Ok(_) => Ok(true),
        Err(e) if matches!(e.sqlstate(), "2200M" | "2200N") => Ok(false),
        Err(e) => Err(e),
    }
}

/// Dokument do czytania ścieżką: tu liczą się też błędy przestrzeni nazw.
fn whole(s: &str) -> Result<Doc> {
    let doc = Doc::parse(s, Mode::Document)?;
    match doc.misnamed {
        Some(why) => Err(sql_err("2200M", "could not parse XML document").with_detail(why)),
        None => Ok(doc),
    }
}

fn serialize(s: &str, document: bool, indent: bool) -> Result<String> {
    if !document && !indent {
        return Ok(s.into());
    }
    let mode = if document { Mode::Document } else { Mode::Content };
    let mut doc = Doc::parse(s, mode).map_err(|e| if e.sqlstate() == "2200M" { sql_err("2200L", "not an XML document") } else { e })?;
    if !indent {
        return Ok(s.into());
    }
    doc.drop_blanks();
    let decl = match Decl::split(s) {
        Ok((d, _)) if d.version.is_some() => {
            let standalone = d.standalone.map_or(String::new(), |yes| format!(" standalone=\"{}\"", if yes { "yes" } else { "no" }));
            format!("<?xml version=\"{}\" encoding=\"UTF-8\"{standalone}?>\n", d.version.unwrap_or_default())
        }
        _ => String::new(),
    };
    Ok(decl + &doc.indented())
}

/// Tablica par (przedrostek, adres).
fn namespaces(v: &Value) -> Result<Vec<(String, String)>> {
    let Value::Array(a) = v else { return Ok(Vec::new()) };
    let items = a.elements();
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if a.dims().len() != 2 || a.dims()[1].len != 2 {
        let e = sql_err("22000", "invalid array for XML namespace mapping");
        return Err(e.with_detail("The array must be two-dimensional with length of the second axis equal to 2."));
    }
    items
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[name, uri]| match (name.as_str(), uri.as_str()) {
            (Some(n), Some(u)) => Ok((n.to_string(), u.to_string())),
            _ => Err(sql_err("22004", "neither namespace name nor URI may be null")),
        })
        .collect()
}

/// Węzeł jako osobny fragment XML; z atrybutu i tekstu zostaje sama treść.
fn node_text(doc: &Doc, at: &At) -> String {
    match at {
        At::Node(n) if !matches!(doc.nodes[*n].kind, Kind::Text(_)) => doc.text_of(*n),
        at => escape(&string_value(doc, at)),
    }
}

fn scalar_text(v: &xpath::Value) -> String {
    match v {
        xpath::Value::Boolean(b) => b.to_string(),
        xpath::Value::Number(n) => number_text(*n),
        xpath::Value::Text(s) => escape(s),
        xpath::Value::Nodes(_) => String::new(),
    }
}

// ---------------------------------------------------------------- XMLTABLE

/// Kolumna; `path` i `default` to numery argumentów.
#[derive(Debug, Clone, PartialEq)]
struct Column {
    name: String,
    path: Option<usize>,
    default: Option<usize>,
    not_null: bool,
    target: Target,
    xml: bool,
}

/// Argumenty: dokument, ścieżka wierszy, adresy przestrzeni nazw, potem ścieżki i wartości domyślne kolumn.
#[derive(Debug, Clone, PartialEq)]
pub struct XmlTable {
    /// Przedrostki przestrzeni nazw.
    spaces: Vec<String>,
    /// `None` = `FOR ORDINALITY`.
    columns: Vec<Option<Column>>,
}

impl XmlTable {
    pub fn rows(&self, exprs: &[Bound], input: &[Value], cx: Subqueries) -> Result<Vec<Vec<Value>>> {
        let arg = |i: usize| -> Result<Value> { Ok(eval_bound(&exprs[i], input, cx)?.into_owned()) };
        let path = |i: usize, what: &str, spaces: &[(String, String)]| match arg(i)?.as_str() {
            None => Err(sql_err("22004", format!("{what} expression must not be null"))),
            Some("") => Err(sql_err("10608", format!("{what} must not be empty string").replace("filter must", "path filter must"))),
            Some(s) => XPath::parse(s, spaces),
        };
        let Value::Xml(doc) = arg(0)? else { return Ok(Vec::new()) };
        let mut spaces = Vec::with_capacity(self.spaces.len());
        for (i, name) in self.spaces.iter().enumerate() {
            let uri = arg(2 + i)?;
            let uri = uri.as_str().ok_or_else(|| sql_err("22004", "namespace URI must not be null"))?;
            spaces.push((name.clone(), uri.to_string()));
        }
        let doc = whole(doc.as_str())?;
        let root = path(1, "row filter", &spaces)?;
        let mut paths = Vec::with_capacity(self.columns.len());
        for c in &self.columns {
            paths.push(match c {
                None => None,
                Some(c) => Some(match c.path {
                    Some(i) => path(i, "column filter", &spaces)?,
                    None => XPath::parse(&c.name, &spaces)?,
                }),
            });
        }
        let xpath::Value::Nodes(nodes) = root.eval(&doc, 0, 1)? else { return Ok(Vec::new()) };
        let mut out = Vec::with_capacity(nodes.len());
        for (n, at) in nodes.iter().enumerate() {
            interrupt::check()?;
            let mut row = Vec::with_capacity(self.columns.len());
            for (c, path) in self.columns.iter().zip(&paths) {
                let (Some(c), Some(path)) = (c, path) else {
                    row.push(Value::Integer(i32::try_from(n + 1).unwrap_or(i32::MAX)));
                    continue;
                };
                let v = match (c.read(&doc, path.eval_at(&doc, at)?)?, c.default) {
                    (Some(s), _) => c.target.read(s, cx)?,
                    (None, Some(i)) => arg(i)?,
                    (None, None) => c.target.finish(Value::Null, cx)?,
                };
                if v.is_null() && c.not_null {
                    return Err(sql_err("22004", format!("null is not allowed in column \"{}\"", c.name)));
                }
                row.push(v);
            }
            out.push(row);
        }
        Ok(out)
    }
}

impl Column {
    /// Tekst, z którego powstaje wartość kolumny; `None` = ścieżka nic nie znalazła.
    fn read(&self, doc: &Doc, found: xpath::Value) -> Result<Option<String>> {
        Ok(Some(match found {
            xpath::Value::Nodes(n) if n.is_empty() => return Ok(None),
            xpath::Value::Nodes(n) if self.xml => n.iter().map(|n| node_text(doc, n)).collect(),
            xpath::Value::Nodes(n) if n.len() > 1 => return Err(sql_err("21000", "more than one value returned by column XPath expression")),
            xpath::Value::Nodes(n) => string_value(doc, &n[0]),
            v if self.xml => scalar_text(&v),
            xpath::Value::Boolean(b) if self.target.is_number() => u8::from(b).to_string(),
            v => v.text(doc),
        }))
    }
}
