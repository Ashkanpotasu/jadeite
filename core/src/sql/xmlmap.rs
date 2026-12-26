//! Tabele, zapytania, schematy i cała baza jako XML i jako opis w XML Schema (0.13.0): `table_to_xml`, `query_to_xmlschema`, `schema_to_xml`...
//! Kształt wyniku, razem z pustymi liniami, jest taki jak w PostgreSQL, bo aplikacje porównują go jako tekst.

use std::fmt::Write;

use super::expr::{RunSubquery, Subqueries};
use super::parser::quote_ident;
use super::pg::{Dump, typmod};
use super::plpgsql::Shape;
use super::types::{DataType, Value};
use super::xml::{Xml, escape_attribute};
use super::xmlfn::{xml_name, xml_value};
use crate::error::{Error, Result, sql_err};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum What {
    Table,
    Query,
    Schema,
    Database,
}

/// Co ma być w wyniku: dane, opis czy jedno i drugie (`..._to_xml_and_xmlschema`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Map {
    pub what: What,
    pub data: bool,
    pub schema: bool,
}

/// Tabela albo widok do wypisania. `None` w [`Relation::name`] = wynik zapytania, który nazwy nie ma.
struct Relation {
    name: Option<(String, String)>,
    query: String,
}

impl Relation {
    fn named(schema: &str, name: &str) -> Relation {
        let query = format!("SELECT * FROM {}.{}", quote_ident(schema), quote_ident(name));
        Relation { name: Some((schema.into(), name.into())), query }
    }
}

struct Writer<'a> {
    d: &'a Dump,
    cx: &'a dyn RunSubquery,
    /// Kolumna z NULL-em ma element z `xsi:nil`; bez tego nie ma jej wcale.
    nulls: bool,
    /// Każdy wiersz jest osobnym elementem, bez wspólnego elementu nad nimi.
    forest: bool,
    space: &'a str,
    out: String,
}

pub fn eval(d: &Dump, map: Map, v: &[Value], cx: Subqueries) -> Result<Value> {
    let cx = cx.ok_or_else(|| sql_err("0A000", "cannot read tables as XML here"))?;
    let own = usize::from(map.what != What::Database);
    let (Some(Value::Boolean(nulls)), Some(Value::Boolean(forest)), Some(space)) = (v.get(own), v.get(own + 1), v.get(own + 2).and_then(Value::as_str)) else {
        return Err(Error::Corruption("xml mapping of other values".into()));
    };
    let mut w = Writer { d, cx, nulls: *nulls, forest: *forest, space, out: String::new() };
    let text = v[0].as_str().unwrap_or_default();
    match map.what {
        What::Query if text.trim().is_empty() => {
            return Err(if map.schema { sql_err("42P11", "cannot open empty query as cursor") } else { sql_err("22000", "invalid query") });
        }
        What::Query => w.relation_document(&Relation { name: None, query: text.into() }, map)?,
        What::Table => {
            let oid = v[0].as_i64().unwrap_or_default() as u32;
            let r = d.relation(oid).ok_or_else(|| sql_err("42P01", format!("relation with OID {oid} does not exist")))?;
            w.relation_document(&Relation::named(&r.schema, &r.name), map)?;
        }
        What::Schema => {
            let oid = d.schema_oid(text);
            if oid == 0 {
                return Err(sql_err("3F000", format!("schema \"{text}\" does not exist")));
            }
            if w.list(&format!("SELECT 'x' WHERE pg_catalog.has_schema_privilege({oid}::oid, 'USAGE')"))?.is_empty() {
                return Err(sql_err("42501", format!("permission denied for schema {text}")));
            }
            let xsd = w.when(map.schema, |w| w.schema_description(text))?;
            if map.data { w.schema(text, xsd.as_deref(), true)? } else { w.out = xsd.unwrap_or_default() }
        }
        What::Database => {
            let xsd = w.when(map.schema, Writer::database_description)?;
            if map.data { w.database(xsd.as_deref())? } else { w.out = xsd.unwrap_or_default() }
        }
    }
    Ok(Value::Xml(Xml::trusted(w.out)))
}

impl Writer<'_> {
    /// Tekst, który powstałby z `f`, bez dopisywania go do wyniku.
    fn when(&mut self, wanted: bool, f: impl FnOnce(&mut Self) -> Result<()>) -> Result<Option<String>> {
        if !wanted {
            return Ok(None);
        }
        let before = std::mem::take(&mut self.out);
        f(self)?;
        Ok(Some(std::mem::replace(&mut self.out, before)))
    }

    fn put(&mut self, s: std::fmt::Arguments<'_>) {
        let _ = self.out.write_fmt(s);
    }

    fn list(&self, sql: &str) -> Result<Vec<String>> {
        let rows = self.cx.query(sql, true)?.1;
        Ok(rows.into_iter().filter_map(|r| r.into_iter().next()).map(|v| v.to_string()).collect())
    }

    /// Tabele i widoki schematu, które rola może czytać. Tabel partycjonowanych PostgreSQL nie wypisuje, tylko ich partycje.
    fn relations(&self, schema: &str) -> Result<Vec<Relation>> {
        let names = self.list(&format!(
            "SELECT relname FROM pg_catalog.pg_class WHERE relnamespace = {}::oid AND relkind IN ('r', 'm', 'v') \
             AND pg_catalog.has_table_privilege(oid, 'SELECT') ORDER BY relname",
            self.d.schema_oid(schema)
        ))?;
        Ok(names.iter().map(|n| Relation::named(schema, n)).collect())
    }

    fn schemas(&self) -> Result<Vec<String>> {
        self.list(
            "SELECT nspname FROM pg_catalog.pg_namespace WHERE pg_catalog.has_schema_privilege(oid, 'USAGE') \
             AND NOT (nspname ~ '^pg_' OR nspname = 'information_schema') ORDER BY nspname",
        )
    }

    // ------------------------------------------------------------ dane

    fn open(&mut self, name: &str, described: bool, top: bool) {
        self.put(format_args!("<{name}"));
        let mut space = String::new();
        escape_attribute(self.space, &mut space);
        if top {
            self.out += " xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"";
            if !space.is_empty() {
                self.put(format_args!(" xmlns=\"{space}\""));
            }
        }
        if described {
            if space.is_empty() {
                self.out += " xsi:noNamespaceSchemaLocation=\"#\"";
            } else {
                self.put(format_args!(" xsi:schemaLocation=\"{space} #\""));
            }
        }
        self.out += ">\n";
    }

    fn relation_document(&mut self, r: &Relation, map: Map) -> Result<()> {
        let xsd = self.when(map.schema, |w| {
            let shape = w.cx.query(&r.query, false)?.0;
            w.relation_description(r, &shape)
        })?;
        if map.data {
            return self.relation(r, xsd.as_deref(), true);
        }
        self.out = xsd.unwrap_or_default();
        Ok(())
    }

    fn relation(&mut self, r: &Relation, xsd: Option<&str>, top: bool) -> Result<()> {
        let (shape, rows) = self.cx.query(&r.query, true)?;
        let name = r.name.as_ref().map(|n| xml_name(&n.1, true));
        let columns: Vec<_> = shape.iter().map(|c| xml_name(&c.0, true)).collect();
        let whole = name.as_deref().unwrap_or("table");
        if !self.forest {
            self.open(whole, xsd.is_some(), top);
            self.out.push('\n');
        }
        if let Some(x) = xsd {
            self.put(format_args!("{x}\n\n"));
        }
        let row = name.as_deref().unwrap_or("row");
        for values in rows {
            crate::interrupt::check()?;
            if self.forest {
                self.open(row, false, top);
            } else {
                self.out += "<row>\n";
            }
            for (c, v) in columns.iter().zip(&values) {
                if !v.is_null() {
                    self.put(format_args!("  <{c}>{}</{c}>\n", xml_value(v, false)?));
                } else if self.nulls {
                    self.put(format_args!("  <{c} xsi:nil=\"true\"/>\n"));
                }
            }
            if self.forest {
                self.put(format_args!("</{row}>\n\n"));
            } else {
                self.out += "</row>\n\n";
            }
            if self.out.len() > crate::MAX_VALUE_SIZE {
                return Err(Error::ValueTooLarge { len: self.out.len(), max: crate::MAX_VALUE_SIZE });
            }
        }
        if !self.forest {
            self.put(format_args!("</{whole}>\n"));
        }
        Ok(())
    }

    fn schema(&mut self, schema: &str, xsd: Option<&str>, top: bool) -> Result<()> {
        let name = xml_name(schema, true);
        self.open(&name, xsd.is_some(), top);
        self.out.push('\n');
        if let Some(x) = xsd {
            self.put(format_args!("{x}\n\n"));
        }
        for r in self.relations(schema)? {
            self.relation(&r, None, false)?;
            self.out.push('\n');
        }
        self.put(format_args!("</{name}>\n"));
        Ok(())
    }

    fn database(&mut self, xsd: Option<&str>) -> Result<()> {
        let name = xml_name(super::system::CATALOG, true);
        self.open(&name, xsd.is_some(), true);
        self.out.push('\n');
        if let Some(x) = xsd {
            self.put(format_args!("{x}\n\n"));
        }
        for s in self.schemas()? {
            self.schema(&s, None, false)?;
            self.out.push('\n');
        }
        self.put(format_args!("</{name}>\n"));
        Ok(())
    }

    // ------------------------------------------------------------ opis

    fn open_description(&mut self) {
        self.out += "<xsd:schema\n    xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\"";
        if !self.space.is_empty() {
            self.out += "\n    targetNamespace=\"";
            escape_attribute(self.space, &mut self.out);
            self.out += "\"\n    elementFormDefault=\"qualified\"";
        }
        self.out += ">\n\n";
    }

    fn relation_description(&mut self, r: &Relation, shape: &Shape) -> Result<()> {
        let of = |kind: &str| r.name.as_ref().map_or_else(|| kind.to_string(), |(s, n)| joined(kind, &[s, n]));
        let (table, row) = (of("TableType"), of("RowType"));
        let element = r.name.as_ref().map_or_else(|| if self.forest { "row" } else { "table" }.to_string(), |n| xml_name(&n.1, true));
        self.open_description();
        self.types(shape.iter().map(|c| c.1));
        self.put(format_args!("<xsd:complexType name=\"{row}\">\n  <xsd:sequence>\n"));
        let optional = if self.nulls { "nillable=\"true\"" } else { "minOccurs=\"0\"" };
        for (name, ty) in shape.iter() {
            let (name, ty) = (xml_name(name, true), self.type_name(*ty));
            self.put(format_args!("    <xsd:element name=\"{name}\" type=\"{ty}\" {optional}></xsd:element>\n"));
        }
        self.out += "  </xsd:sequence>\n</xsd:complexType>\n\n";
        if self.forest {
            self.put(format_args!("<xsd:element name=\"{element}\" type=\"{row}\"/>\n\n"));
        } else {
            self.put(format_args!(
                "<xsd:complexType name=\"{table}\">\n  <xsd:sequence>\n    <xsd:element name=\"row\" type=\"{row}\" minOccurs=\"0\" \
                 maxOccurs=\"unbounded\"/>\n  </xsd:sequence>\n</xsd:complexType>\n\n<xsd:element name=\"{element}\" type=\"{table}\"/>\n\n"
            ));
        }
        self.out += "</xsd:schema>";
        Ok(())
    }

    /// Typy wszystkich kolumn podanych tabel, każdy raz.
    fn types_of(&mut self, relations: &[Relation]) -> Result<()> {
        let mut all = Vec::new();
        for r in relations {
            all.extend(self.cx.query(&r.query, false)?.0.iter().map(|c| c.1));
        }
        self.types(all.into_iter());
        Ok(())
    }

    fn schema_description(&mut self, schema: &str) -> Result<()> {
        let relations = self.relations(schema)?;
        self.open_description();
        self.types_of(&relations)?;
        let (name, whole) = (xml_name(schema, true), joined("SchemaType", &[schema]));
        let (group, part) = if self.forest { ("sequence", "RowType") } else { ("all", "TableType") };
        let many = if self.forest { " minOccurs=\"0\" maxOccurs=\"unbounded\"" } else { "" };
        self.put(format_args!("<xsd:complexType name=\"{whole}\">\n  <xsd:{group}>\n"));
        for (s, n) in relations.iter().filter_map(|r| r.name.as_ref()) {
            self.put(format_args!("    <xsd:element name=\"{}\" type=\"{}\"{many}/>\n", xml_name(n, true), joined(part, &[s, n])));
        }
        self.put(format_args!("  </xsd:{group}>\n</xsd:complexType>\n\n<xsd:element name=\"{name}\" type=\"{whole}\"/>\n\n</xsd:schema>"));
        Ok(())
    }

    fn database_description(&mut self) -> Result<()> {
        let schemas = self.schemas()?;
        let mut relations = Vec::new();
        for s in &schemas {
            relations.extend(self.relations(s)?);
        }
        self.open_description();
        self.types_of(&relations)?;
        let (name, whole) = (xml_name(super::system::CATALOG, true), joined("CatalogType", &[]));
        self.put(format_args!("<xsd:complexType name=\"{whole}\">\n  <xsd:all>\n"));
        for s in &schemas {
            self.put(format_args!("    <xsd:element name=\"{}\" type=\"{}\"/>\n", xml_name(s, true), joined("SchemaType", &[s])));
        }
        self.put(format_args!("  </xsd:all>\n</xsd:complexType>\n\n<xsd:element name=\"{name}\" type=\"{whole}\"/>\n\n</xsd:schema>"));
        Ok(())
    }

    /// Opisy typów w kolejności użycia, a po nich typy bazowe domen. Parametrów typów kolumn (`varchar(10)`) PostgreSQL tu nie podaje.
    fn types(&mut self, all: impl Iterator<Item = DataType>) {
        let mut list: Vec<DataType> = Vec::new();
        for t in all.map(DataType::general) {
            if !list.contains(&t) {
                list.push(t);
            }
        }
        let domains: Vec<_> = list.iter().filter(|t| matches!(t, DataType::Domain(_))).map(|t| base(*t).general()).collect();
        for t in domains {
            if !list.contains(&t) {
                list.push(t);
            }
        }
        for t in list {
            self.type_description(t);
        }
    }

    fn type_name(&self, ty: DataType) -> String {
        let plain = match ty.general() {
            DataType::Char(_) => "CHAR",
            DataType::Varchar(_) => "VARCHAR",
            DataType::Numeric(_) => "NUMERIC",
            DataType::Integer => "INTEGER",
            DataType::SmallInt => "SMALLINT",
            DataType::BigInt => "BIGINT",
            DataType::Real => "REAL",
            DataType::Double => "DOUBLE",
            DataType::Boolean => "BOOLEAN",
            DataType::Time(_) => "TIME",
            DataType::TimeTz(_) => "TIME_WTZ",
            DataType::Timestamp(_) => "TIMESTAMP",
            DataType::Timestamptz(_) => "TIMESTAMP_WTZ",
            DataType::Date => "DATE",
            DataType::Xml => "XML",
            t => {
                let kind = if matches!(t, DataType::Domain(_)) { "Domain" } else { "UDT" };
                let row = self.d.type_row(self.d.type_oid(t));
                return row.map_or_else(|| kind.to_string(), |r| joined(kind, &[&r.schema, &r.name]));
            }
        };
        plain.into()
    }

    /// Nazwa typu bazowego domeny, już z parametrem: `VARCHAR_10`, `NUMERIC_8_2`.
    fn base_name(&self, ty: DataType) -> String {
        let name = self.type_name(ty);
        match (ty, typmod(ty)) {
            (_, -1) => name,
            (DataType::Numeric(Some((p, s))), _) => format!("{name}_{p}_{s}"),
            (DataType::Char(_) | DataType::Varchar(_), m) => format!("{name}_{}", m - 4),
            (DataType::Time(_) | DataType::TimeTz(_) | DataType::Timestamp(_) | DataType::Timestamptz(_), m) => format!("{name}_{m}"),
            _ => name,
        }
    }

    fn type_description(&mut self, ty: DataType) {
        if ty == DataType::Xml {
            self.out += "<xsd:complexType mixed=\"true\">\n  <xsd:sequence>\n    <xsd:any name=\"element\" minOccurs=\"0\" maxOccurs=\"unbounded\" \
                         processContents=\"skip\"/>\n  </xsd:sequence>\n</xsd:complexType>\n\n";
            return;
        }
        let name = self.type_name(ty);
        self.put(format_args!("<xsd:simpleType name=\"{name}\">\n"));
        let range = |kind: &str, min: i64, max: i64| {
            format!("  <xsd:restriction base=\"xsd:{kind}\">\n    <xsd:maxInclusive value=\"{max}\"/>\n    <xsd:minInclusive value=\"{min}\"/>\n  </xsd:restriction>\n")
        };
        let pattern = |kind: &str, p: &str| format!("  <xsd:restriction base=\"xsd:{kind}\">\n    <xsd:pattern value=\"{p}\"/>\n  </xsd:restriction>\n");
        const DAY: &str = r"\p{Nd}{4}-\p{Nd}{2}-\p{Nd}{2}";
        const TIME: &str = r"\p{Nd}{2}:\p{Nd}{2}:\p{Nd}{2}(.\p{Nd}+)?";
        const ZONE: &str = r"(\+|-)\p{Nd}{2}:\p{Nd}{2}";
        let rule = match ty {
            DataType::Char(_) | DataType::Varchar(_) | DataType::Text => "  <xsd:restriction base=\"xsd:string\">\n  </xsd:restriction>\n".into(),
            DataType::Bytea => "  <xsd:restriction base=\"xsd:base64Binary\">\n  </xsd:restriction>\n".into(),
            DataType::SmallInt => range("short", i16::MIN.into(), i16::MAX.into()),
            DataType::Integer => range("int", i32::MIN.into(), i32::MAX.into()),
            DataType::BigInt => range("long", i64::MIN, i64::MAX),
            DataType::Real => "  <xsd:restriction base=\"xsd:float\"></xsd:restriction>\n".into(),
            DataType::Double => "  <xsd:restriction base=\"xsd:double\"></xsd:restriction>\n".into(),
            DataType::Boolean => "  <xsd:restriction base=\"xsd:boolean\"></xsd:restriction>\n".into(),
            DataType::Date => pattern("date", DAY),
            DataType::Time(_) => pattern("time", TIME),
            DataType::TimeTz(_) => pattern("time", &format!("{TIME}{ZONE}")),
            DataType::Timestamp(_) => pattern("dateTime", &format!("{DAY}T{TIME}")),
            DataType::Timestamptz(_) => pattern("dateTime", &format!("{DAY}T{TIME}{ZONE}")),
            DataType::Domain(_) => format!("  <xsd:restriction base=\"{}\"/>\n", self.base_name(base(ty))),
            // także `numeric` bez dokładności: PostgreSQL nic o nich nie mówi
            _ => String::new(),
        };
        self.put(format_args!("{rule}</xsd:simpleType>\n\n"));
    }
}

fn base(ty: DataType) -> DataType {
    if let DataType::Domain(id) = ty { super::domain::root_type(id) } else { ty }
}

/// Nazwa typu z kilku części: `RowType.jadeite.public.t`; kropka w środku części jest zapisana kodem.
fn joined(kind: &str, parts: &[&str]) -> String {
    let mut out = kind.to_string();
    for p in std::iter::once(&super::system::CATALOG).chain(parts) {
        out.push('.');
        out += &xml_name(p, true).replace('.', "_x002E_");
    }
    out
}
