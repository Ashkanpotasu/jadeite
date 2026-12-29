//! Wiersze tabel `pg_catalog`. Każda tabela podaje tylko kolumny, które mają u nas treść; resztę wypełnia [`Out`]: NOT NULL dostaje zero albo pusty tekst,
//! a pozostałe NULL. Tabele, których nie wymienia [`rows`], są puste, bo nie mamy tego, co opisują.

use super::super::{tsdict::Template, tsobject::What, tsparse::Kind as TokenKind};
use super::super::array::Array;
use super::super::extension::{self, VECTOR_VERSION};
use super::super::ast::{Action, ArgMode, Deferral, Identity, Language, Strategy};
use super::super::catalog::{Column, KeyOpt, Part, PolicyCommand, Trigger};
use super::super::gin::TRIGRAM_OPS;
use super::super::{geofn, gist};
use super::super::operator::Link;
use super::super::partition::Bounds;
use super::super::privileges::{self, Grant, Kind};
use super::super::range::RangeKind;
use super::super::roles::{self, acting};
use super::super::types::can_cast;
use super::super::{policy, settings, tsconfig};
use super::columns::{CATALOGS, columns};
use super::defs::{column_default, method};
use super::*;
use crate::sync::OnceLock;

pub const TABLESPACE: u32 = 1663;
const HEAP: u32 = 2;
/// `default` i `C` w `pg_collation`.
const DEFAULT_COLLATION: u32 = 100;
const C_COLLATION: u32 = 950;
const PARSER: u32 = 3722;

/// Metody dostępu: numer, nazwa, funkcja, rodzaj.
const METHODS: [(u32, &str, &str, &str); 8] = [
    (HEAP, "heap", "heap_tableam_handler", "t"), (403, "btree", "bthandler", "i"), (405, "hash", "hashhandler", "i"), (783, "gist", "gisthandler", "i"),
    (2742, "gin", "ginhandler", "i"), (3580, "brin", "brinhandler", "i"), (4000, "spgist", "spghandler", "i"), (HNSW, "hnsw", "", "i"),
];
/// W PostgreSQL numer nadaje rozszerzenie, więc nie jest stały.
const HNSW: u32 = 16_383;

/// Klasy operatorów: metoda, klasa, rodzina, typ, czy domyślna.
#[rustfmt::skip]
const CLASSES: &[(&str, &str, &str, &str, bool)] = &[
    ("btree", "array_ops", "array_ops", "anyarray", true), ("btree", "bit_ops", "bit_ops", "bit", true), ("btree", "bool_ops", "bool_ops", "bool", true),
    ("btree", "bpchar_ops", "bpchar_ops", "bpchar", true), ("btree", "bpchar_pattern_ops", "bpchar_pattern_ops", "bpchar", false),
    ("btree", "bytea_ops", "bytea_ops", "bytea", true), ("btree", "cidr_ops", "network_ops", "inet", false), ("btree", "date_ops", "datetime_ops", "date", true),
    ("btree", "enum_ops", "enum_ops", "anyenum", true), ("btree", "float4_ops", "float_ops", "float4", true), ("btree", "float8_ops", "float_ops", "float8", true),
    ("btree", "inet_ops", "network_ops", "inet", true), ("btree", "int2_ops", "integer_ops", "int2", true), ("btree", "int4_ops", "integer_ops", "int4", true),
    ("btree", "int8_ops", "integer_ops", "int8", true), ("btree", "interval_ops", "interval_ops", "interval", true), ("btree", "jsonb_ops", "jsonb_ops", "jsonb", true),
    ("btree", "macaddr_ops", "macaddr_ops", "macaddr", true), ("btree", "macaddr8_ops", "macaddr8_ops", "macaddr8", true),
    ("btree", "money_ops", "money_ops", "money", true), ("btree", "multirange_ops", "multirange_ops", "anymultirange", true), ("btree", "numeric_ops", "numeric_ops", "numeric", true),
    ("btree", "oid_ops", "oid_ops", "oid", true), ("btree", "range_ops", "range_ops", "anyrange", true), ("btree", "record_ops", "record_ops", "record", true),
    ("btree", "text_ops", "text_ops", "text", true), ("btree", "text_pattern_ops", "text_pattern_ops", "text", false), ("btree", "time_ops", "time_ops", "time", true),
    ("btree", "timestamp_ops", "datetime_ops", "timestamp", true), ("btree", "timestamptz_ops", "datetime_ops", "timestamptz", true),
    ("btree", "timetz_ops", "timetz_ops", "timetz", true), ("btree", "tsquery_ops", "tsquery_ops", "tsquery", true), ("btree", "tsvector_ops", "tsvector_ops", "tsvector", true),
    ("btree", "uuid_ops", "uuid_ops", "uuid", true), ("btree", "varbit_ops", "varbit_ops", "varbit", true), ("btree", "varchar_ops", "text_ops", "text", false),
    ("btree", "varchar_pattern_ops", "text_pattern_ops", "text", false), ("btree", "vector_ops", "vector_ops", "vector", true),
    ("btree", "halfvec_ops", "halfvec_ops", "halfvec", true), ("btree", "sparsevec_ops", "sparsevec_ops", "sparsevec", true),
    ("gin", "array_ops", "array_ops", "anyarray", true), ("gin", "jsonb_ops", "jsonb_ops", "jsonb", true), ("gin", "jsonb_path_ops", "jsonb_path_ops", "jsonb", false),
    ("gin", "tsvector_ops", "tsvector_ops", "tsvector", true), ("gin", "cidr_ops", "cidr_ops", "cidr", true), ("gin", "varchar_ops", "varchar_ops", "varchar", true),
    ("gist", "range_ops", "range_ops", "anyrange", true), ("gist", "multirange_ops", "multirange_ops", "anymultirange", true), ("gist", "inet_ops", "network_ops", "inet", true),
    ("gist", "point_ops", "point_ops", "point", true), ("gist", "box_ops", "box_ops", "box", true), ("gist", "poly_ops", "poly_ops", "polygon", true),
    ("gist", "circle_ops", "circle_ops", "circle", true),
    ("hnsw", "vector_l2_ops", "vector_l2_ops", "vector", false), ("hnsw", "vector_ip_ops", "vector_ip_ops", "vector", false),
    ("hnsw", "vector_cosine_ops", "vector_cosine_ops", "vector", false), ("hnsw", "vector_l1_ops", "vector_l1_ops", "vector", false),
    ("hnsw", "halfvec_l2_ops", "halfvec_l2_ops", "halfvec", false), ("hnsw", "halfvec_ip_ops", "halfvec_ip_ops", "halfvec", false),
    ("hnsw", "halfvec_cosine_ops", "halfvec_cosine_ops", "halfvec", false), ("hnsw", "halfvec_l1_ops", "halfvec_l1_ops", "halfvec", false),
    ("hnsw", "sparsevec_l2_ops", "sparsevec_l2_ops", "sparsevec", false), ("hnsw", "sparsevec_ip_ops", "sparsevec_ip_ops", "sparsevec", false),
    ("hnsw", "sparsevec_cosine_ops", "sparsevec_cosine_ops", "sparsevec", false), ("hnsw", "sparsevec_l1_ops", "sparsevec_l1_ops", "sparsevec", false),
    ("hnsw", "bit_hamming_ops", "bit_hamming_ops", "bit", false), ("hnsw", "bit_jaccard_ops", "bit_jaccard_ops", "bit", false),
];

/// Zwykłe typy w GIN i `gist` mają klasy z rozszerzeń `btree_gin` i `btree_gist`, u nas wbudowane.
fn plain_classes() -> impl Iterator<Item = (&'static str, &'static str, &'static str, &'static str, bool)> {
    let of = |am: &'static str| {
        let skip = move |c: &str| matches!(c, "array_ops" | "jsonb_ops" | "tsvector_ops" | "range_ops" | "multirange_ops" | "record_ops") || am == "gist" && c == "inet_ops";
        CLASSES.iter().filter(move |c| c.0 == "btree" && c.4 && !skip(c.1) && !c.1.contains("vec")).map(move |c| (am, c.1, c.1, c.3, c.4))
    };
    of("gin").chain(of("gist"))
}

fn classes() -> impl Iterator<Item = (&'static str, &'static str, &'static str, &'static str, bool)> {
    CLASSES.iter().copied().chain(plain_classes())
}

type OpClass = (&'static str, &'static str, &'static str, &'static str, bool);

/// Klasy operatorów z rozszerzeń `pg_trgm`, `hstore` i `ltree` razem ze schematem rozszerzenia.
fn extension_classes(d: &Dump) -> Vec<(&str, OpClass)> {
    let mut out = Vec::new();
    if let Some(s) = d.extensions.iter().find(|e| e.1.name == "citext").map(|e| &*e.1.schema) {
        out.push((s, ("btree", "citext_ops", "citext_ops", "citext", true)));
    }
    if let Some(s) = d.extensions.iter().find(|e| e.1.name == "pg_trgm").map(|e| &*e.1.schema) {
        out.push((s, ("gin", TRIGRAM_OPS, TRIGRAM_OPS, "text", false)));
    }
    if let Some(s) = d.extensions.iter().find(|e| e.1.name == "hstore").map(|e| &*e.1.schema) {
        out.push((s, ("btree", "btree_hstore_ops", "btree_hstore_ops", "hstore", true)));
        out.push((s, ("gin", super::super::gin::HSTORE_OPS, super::super::gin::HSTORE_OPS, "hstore", true)));
        out.push((s, ("gist", "gist_hstore_ops", "gist_hstore_ops", "hstore", true)));
    }
    if let Some(s) = d.extensions.iter().find(|e| e.1.name == "ltree").map(|e| &*e.1.schema) {
        out.push((s, ("btree", "ltree_ops", "ltree_ops", "ltree", true)));
        out.push((s, ("gist", "gist_ltree_ops", "gist_ltree_ops", "ltree", true)));
        out.push((s, ("gist", "gist__ltree_ops", "gist__ltree_ops", "_ltree", true)));
    }
    out
}

/// Numer rzeczy, o którą nikt nie pyta przez nazwę: skrót bez pilnowania kolizji w obrębie wszystkich katalogów.
fn hashed(parts: &[&str]) -> u32 {
    let hash = parts.iter().flat_map(|p| p.bytes().chain([0])).fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    (hash ^ hash >> 32) as u32 % ((1 << 31) - FIRST_OID) + FIRST_OID
}

fn class_oid(am: &str, name: &str) -> u32 {
    hashed(&["opclass", am, name])
}

// ---------------------------------------------------------------- wartości

fn o(n: u32) -> Value {
    Value::Oid(n)
}

fn t(s: impl Into<String>) -> Value {
    Value::Text(s.into())
}

fn c(c: char) -> Value {
    Value::Text(c.into())
}

fn b(b: bool) -> Value {
    Value::Boolean(b)
}

fn i2(n: impl TryInto<i16>) -> Value {
    Value::SmallInt(n.try_into().unwrap_or(i16::MAX))
}

fn i4(n: impl TryInto<i32>) -> Value {
    Value::Integer(n.try_into().unwrap_or(i32::MAX))
}

fn i8(n: i64) -> Value {
    Value::BigInt(n)
}

fn opt(s: Option<impl Into<String>>) -> Value {
    s.map_or(Value::Null, t)
}

fn list(elem: DataType, items: Vec<Value>) -> Value {
    Value::Array(Box::new(Array::new(elem, items)))
}

fn texts(items: Vec<String>) -> Value {
    list(DataType::Text, items.into_iter().map(Value::Text).collect())
}

/// `int2vector` i `oidvector`: tablica liczona od zera.
fn vector(elem: DataType, items: Vec<Value>) -> Value {
    Value::Array(Box::new(Array::spaced(elem, items)))
}

fn shorts(items: impl IntoIterator<Item = usize>) -> Vec<Value> {
    items.into_iter().map(i2).collect()
}

/// Numery kolumn liczone od 1.
fn numbers(items: &[usize]) -> Value {
    if items.is_empty() { Value::Null } else { list(DataType::SmallInt, shorts(items.iter().map(|c| c + 1))) }
}

/// Zbiera wiersze tabeli o podanych kolumnach.
struct Out {
    blank: Vec<Value>,
    places: Vec<usize>,
    rows: Vec<Vec<Value>>,
}

impl Out {
    fn new(columns: &[Column], names: &str) -> Out {
        let blank = columns.iter().map(|c| if c.not_null { zero(c.ty) } else { Value::Null }).collect();
        let at = |n: &str| columns.iter().position(|c| c.name == n);
        let places: Vec<_> = names.split_whitespace().filter_map(at).collect();
        debug_assert_eq!(places.len(), names.split_whitespace().count(), "{names}");
        Out { blank, places, rows: Vec::new() }
    }

    fn push(&mut self, values: impl IntoIterator<Item = Value>) {
        let mut row = self.blank.clone();
        let mut n = 0;
        for (v, &at) in values.into_iter().zip(&self.places) {
            row[at] = v;
            n += 1;
        }
        debug_assert_eq!(n, self.places.len());
        self.rows.push(row);
    }
}

fn zero(ty: DataType) -> Value {
    match ty {
        DataType::Oid => o(0),
        DataType::SmallInt => Value::SmallInt(0),
        DataType::Integer => Value::Integer(0),
        DataType::BigInt => Value::BigInt(0),
        DataType::Real => Value::Real(0.0),
        DataType::Boolean => b(false),
        DataType::Reg(kind) => Value::Reg(Box::new(Reg { kind, oid: 0, text: "-".into() })),
        ty => match ty.element() {
            Some(e) => vector(e, Vec::new()),
            None => t(""),
        },
    }
}

// ---------------------------------------------------------------- wspólne listy

/// Komentarz: do jakiego katalogu należy obiekt, jego numer i numer kolumny (0 = cały obiekt).
pub struct Comment {
    pub class: u32,
    pub object: u32,
    pub column: i32,
    pub text: String,
}

pub fn comments(d: &Dump) -> Vec<Comment> {
    let mut out = Vec::new();
    let mut add = |class: u32, object: u32, column: usize, text: &catalog::Comment| {
        if let Some(s) = text {
            out.push(Comment { class, object, column: column as i32, text: s.to_string() });
        }
    };
    const RELATION: u32 = 1259;
    for (oid, _, text) in &d.schemas {
        add(2615, *oid, 0, text);
    }
    for r in &d.relations {
        match r.is {
            Rel::Table(i) => {
                add(RELATION, r.oid, 0, &d.tables[i].comment);
                d.tables[i].columns.iter().enumerate().for_each(|(n, c)| add(RELATION, r.oid, n + 1, &c.comment));
            }
            Rel::View(i) => {
                add(RELATION, r.oid, 0, &d.views[i].comment);
                d.views[i].column_comments.iter().enumerate().for_each(|(n, c)| add(RELATION, r.oid, n + 1, c));
            }
            Rel::Key(i) => add(RELATION, r.oid, 0, &d.tables[i].pk_comments[0]),
            Rel::Index(i, j) => add(RELATION, r.oid, 0, &d.tables[i].indexes[j].comment),
            Rel::Sequence(i) => add(RELATION, r.oid, 0, &d.sequences[i].comment),
            Rel::Composite(i) => d.types.composites[i].attributes.iter().enumerate().for_each(|(n, a)| add(RELATION, r.oid, n + 1, &a.comment)),
            Rel::System(_) | Rel::Information(_) => {}
        }
    }
    let types = d.types.enums.iter().map(|e| (&e.schema, &e.name, &e.comment));
    let types = types.chain(d.types.domains.iter().map(|e| (&e.schema, &e.name, &e.comment)));
    let ranges = d.types.ranges.iter().flat_map(|r| [(&r.schema, &r.name, &r.comment), (&r.multi_schema, &r.multi_name, &r.multi_comment)]);
    d.types.bases.iter().for_each(|b| add(1247, d.row_type_oid(&b.schema, b.kind.name()), 0, &b.comment));
    for (schema, name, text) in types.chain(ranges).chain(d.types.composites.iter().map(|e| (&e.schema, &e.name, &e.comment))) {
        add(1247, d.row_type_oid(schema, name), 0, text);
    }
    for k in &d.constraints {
        let text = match k.is {
            Rule::Key(i) => &d.tables[i].pk_comments[1],
            Rule::Index(i, j) => &d.tables[i].indexes[j].constraint_comment,
            Rule::Foreign(i, j) => &d.tables[i].foreign[j].comment,
            Rule::Check(i, j) => &d.tables[i].checks[j].comment,
            Rule::Domain(i, j) => &d.types.domains[i].checks[j].comment,
            Rule::NotNull(..) | Rule::DomainNotNull(_) | Rule::Trigger(_) => continue,
        };
        add(2606, k.oid, 0, text);
    }
    for p in &d.triggers {
        add(2620, p.oid, 0, &trigger(d, p).comment);
    }
    for p in &d.policy_rows {
        add(3256, p.oid, 0, &d.policies[p.at].comment);
    }
    for p in &d.own_procs {
        add(1255, p.oid, 0, p.own.map_or(&None, |i| &d.functions[i].comment));
    }
    for (oid, k) in &d.operators {
        add(2617, *oid, 0, &k.comment);
    }
    for (oid, e) in &d.extensions {
        add(3079, *oid, 0, &e.comment);
    }
    for c in &d.types.texts.configs {
        add(3602, c.oid, 0, &c.comment);
    }
    for x in &d.types.texts.dictionaries {
        add(3600, x.oid, 0, &x.comment);
    }
    for k in &d.collations {
        add(3456, d.collation_oid(Some(&k.schema), &k.name), 0, &k.comment);
    }
    out
}

pub(super) fn trigger<'d>(d: &'d Dump, p: &super::Part) -> &'d Trigger {
    if p.view { &d.views[p.owner].triggers[p.at] } else { &d.tables[p.owner].triggers[p.at] }
}

/// Numer tabeli albo widoku, na którym jest wyzwalacz.
fn trigger_relation(d: &Dump, p: &super::Part) -> u32 {
    let (schema, name) = if p.view { (&d.views[p.owner].schema, &d.views[p.owner].name) } else { (&d.tables[p.owner].schema, &d.tables[p.owner].name) };
    d.relation_oid(schema, name)
}

/// Numer reguły `_RETURN` i miejsce widoku, który ją ma.
pub fn rules(d: &Dump) -> Vec<(u32, usize)> {
    d.views.iter().enumerate().map(|(i, v)| (hashed(&["rule", &v.schema, &v.name]), i)).collect()
}

/// Ilu rodziców tabeli `t` spełnia warunek (np. ma tę samą kolumnę)?
fn parents_with(d: &Dump, t: &Table, has: impl Fn(&Table) -> bool) -> i16 {
    t.parents.iter().filter(|(s, n)| d.tables.iter().any(|p| p.same_as(s, n) && has(p))).count() as i16
}

/// Jedna kolumna tabeli, widoku albo indeksu.
/// Czy część indeksu `n` to kolumna tablicowa?
fn array_part(d: &Dump, r: Rel, n: usize) -> bool {
    let Rel::Index(i, j) = r else { return false };
    matches!(d.tables[i].indexes[j].parts.get(n), Some(Part::Column(c)) if d.tables[i].columns[*c].ty.storage_type().element().is_some())
}

struct Attribute {
    name: String,
    ty: u32,
    modifier: i32,
    not_null: bool,
    collation: u32,
    /// Kolumna tabeli, z której pochodzą DEFAULT, IDENTITY i nadania.
    of: Option<(usize, usize)>,
}

impl Dump {
    fn collation_of(&self, ty: DataType, schema: Option<&str>, name: Option<&str>) -> u32 {
        match name {
            Some(n) => self.collation_oid(schema, n),
            None => self.type_collation(ty),
        }
    }

    /// Sortowanie typu: 0, gdy nie ma żadnego.
    fn type_collation(&self, ty: DataType) -> u32 {
        let base = ty.element().unwrap_or(ty);
        let base = match base {
            DataType::Domain(id) => self.types.domains.iter().find(|x| x.id == id).map_or(base, |x| x.root_type),
            _ => base,
        };
        if base.is_string() { DEFAULT_COLLATION } else { 0 }
    }

    fn attribute(&self, name: &str, ty: DataType) -> Attribute {
        Attribute { name: name.into(), ty: self.type_oid(ty), modifier: typmod(ty), not_null: false, collation: self.type_collation(ty), of: None }
    }

    fn attributes(&self, r: Rel) -> Vec<Attribute> {
        let of_column = |i: usize, n: usize| {
            let (t, c) = (&self.tables[i], &self.tables[i].columns[n]);
            let collation = self.collation_of(c.ty, c.collation_schema.as_deref(), c.collation_name.as_deref());
            Attribute { collation, ..self.attribute(&c.name, c.ty) }.with(c.not_null || t.primary_key.contains(&n), i, n)
        };
        match r {
            Rel::Table(i) => (0..self.tables[i].columns.len()).map(|n| of_column(i, n)).collect(),
            Rel::Key(i) => self.tables[i].primary_key.iter().map(|&n| Attribute { not_null: false, of: None, ..of_column(i, n) }).collect(),
            Rel::Index(i, j) => {
                let ix = &self.tables[i].indexes[j];
                let mut out: Vec<Attribute> = Vec::new();
                let mut expressions = 0;
                for (n, p) in ix.parts.iter().enumerate() {
                    let mut a = match p {
                        Part::Column(c) => Attribute { not_null: false, of: None, ..of_column(i, *c) },
                        // jak w PostgreSQL: nazwa funkcji albo `expr`, `expr1`...
                        Part::Expr(e) => {
                            let name = if let super::super::ast::Expr::Call { name, .. } = &e.expr { name.clone() } else { "expr".into() };
                            let taken = |s: &str| out.iter().any(|x| x.name == s);
                            let mut shown = name.clone();
                            while taken(&shown) {
                                expressions += 1;
                                shown = format!("{name}{expressions}");
                            }
                            self.attribute(&shown, e.ty)
                        }
                    };
                    let ty = match p {
                        Part::Column(c) => self.tables[i].columns[*c].ty,
                        Part::Expr(e) => e.ty,
                    };
                    // GIN trzyma elementy tablicy, nie całe tablice
                    if let (Some(_), Some(element)) = (ix.gin.get(n), ty.storage_type().element()) {
                        a = Attribute { name: a.name, collation: a.collation, ..self.attribute("", element) };
                    }
                    if let Some(Some((s, c))) = ix.collations.get(n) {
                        a.collation = self.collation_oid(Some(s).filter(|s| !s.is_empty()).map(|s| s.as_str()), c);
                    }
                    out.push(a);
                }
                out.extend(ix.include.iter().map(|&c| Attribute { not_null: false, of: None, ..of_column(i, c) }));
                out
            }
            Rel::View(i) => self.views[i].columns.iter().map(|c| self.attribute(&c.name, c.data_type)).collect(),
            Rel::Sequence(_) => [("last_value", DataType::BigInt), ("log_cnt", DataType::BigInt), ("is_called", DataType::Boolean)]
                .map(|(n, ty)| Attribute { not_null: true, ..self.attribute(n, ty) })
                .into(),
            Rel::Composite(i) => {
                let of = |a: &super::super::composite::Attribute| Attribute {
                    collation: self.collation_of(a.ty, a.collation_schema.as_deref(), a.collation_name.as_deref()),
                    ..self.attribute(&a.name, a.ty)
                };
                self.types.composites[i].attributes.iter().map(of).collect()
            }
            Rel::System(i) => CATALOGS[i].specs().map(|s| {
                let (elem, array) = s.ty.strip_suffix("[]").map_or((s.ty, false), |e| (e, true));
                let ty = types::BUILTIN.iter().find(|x| x.2 == elem).map_or(25, |x| if array { x.1 } else { x.0 });
                let collation = if matches!(elem, "name" | "text") { C_COLLATION } else { 0 };
                Attribute { name: s.name.into(), ty, modifier: -1, not_null: s.not_null, collation, of: None }
            }).collect(),
            Rel::Information(i) => {
                let columns = super::super::system::columns(super::super::system::NAMES[i]).unwrap_or_default();
                columns.iter().map(|c| self.attribute(&c.name, c.ty)).collect()
            }
        }
    }

    fn relation_object(&self, r: &Relation) -> Option<Object> {
        Some(match r.is {
            Rel::Table(i) | Rel::Key(i) | Rel::Index(i, _) => Object::table(&self.tables[i]),
            Rel::View(i) => Object::view(&self.views[i]),
            Rel::Sequence(_) => Object::sequence(&r.schema, &r.name),
            Rel::Composite(_) => Object::type_at(Kind::Type, &r.schema, &r.name),
            Rel::System(_) | Rel::Information(_) => return None,
        })
    }

    fn relation_owner(&self, r: &Relation) -> u32 {
        self.relation_object(r).map_or(ADMIN_OID, |o| self.owner_oid(&o))
    }

    fn role_name(&self, id: u32) -> String {
        self.roles.list.iter().find(|r| r.id == id).map_or_else(|| id.to_string(), |r| r.name.clone())
    }

    fn owner_name(&self, o: &Object) -> Value {
        t(self.role_name(self.access.owner(o)))
    }

    /// `aclitem[]`: `kto=prawa/kto nadał`.
    pub fn acl(&self, list: &[Grant]) -> Value {
        const LETTERS: [(u16, char); 13] = [
            (privileges::INSERT, 'a'), (privileges::SELECT, 'r'), (privileges::UPDATE, 'w'), (privileges::DELETE, 'd'), (privileges::TRUNCATE, 'D'),
            (privileges::REFERENCES, 'x'), (privileges::TRIGGER, 't'), (privileges::EXECUTE, 'X'), (privileges::USAGE, 'U'), (privileges::CREATE, 'C'),
            (privileges::TEMP, 'T'), (privileges::CONNECT, 'c'), (privileges::MAINTAIN, 'm'),
        ];
        let item = |g: &Grant| {
            let who = if g.grantee == privileges::PUBLIC { String::new() } else { quote_ident(&self.role_name(g.grantee)) };
            let mut out = format!("{who}=");
            for (bit, letter) in LETTERS {
                if g.privs & bit != 0 {
                    out.push(letter);
                    out += if g.options & bit != 0 { "*" } else { "" };
                }
            }
            format!("{out}/{}", quote_ident(&self.role_name(g.grantor)))
        };
        texts(list.iter().map(item).collect())
    }

    fn object_acl(&self, o: &Object) -> Value {
        self.access.of(o).acl.map_or(Value::Null, |l| self.acl(&l))
    }

    /// Klasa operatorów części indeksu.
    fn part_class(&self, t: &Table, ix: Option<&Index>, i: usize) -> u32 {
        let ty = match ix.map(|ix| &ix.parts[i]) {
            None => t.columns[t.primary_key[i]].ty,
            Some(Part::Column(c)) => t.columns[*c].ty,
            Some(Part::Expr(e)) => e.ty,
        };
        if let Some(h) = ix.and_then(|ix| ix.hnsw.as_ref()) {
            return class_oid("hnsw", h.ops.name());
        }
        if let Some(g) = ix.and_then(|ix| ix.gin.get(i)) {
            let am = if matches!(g, super::super::gin::Ops::Ltree | super::super::gin::Ops::LtreeArray) { "gist" } else { "gin" };
            return class_oid(am, g.name(self.root_type(ty)));
        }
        self.default_class(ix.map_or("btree", method), ty)
    }

    fn root_type(&self, ty: DataType) -> DataType {
        match ty {
            DataType::Domain(id) => self.types.domains.iter().find(|x| x.id == id).map_or(ty, |x| x.root_type),
            _ => ty,
        }
    }

    /// Domyślna klasa B-drzewa albo `gist` dla typu; 0 = nie ma.
    fn default_class(&self, am: &str, ty: DataType) -> u32 {
        let ty = self.root_type(ty).general();
        let name = match ty {
            _ if ty.element().is_some() => "anyarray",
            DataType::Enum(_) => "anyenum",
            DataType::Range(_) => "anyrange",
            DataType::Multirange(_) => "anymultirange",
            DataType::Composite(_) | DataType::Record => "record",
            DataType::Varchar(_) => "text",
            DataType::Cidr => "inet",
            DataType::Reg(_) => "oid",
            _ => ty.udt_name(),
        };
        let ext = extension_classes(self);
        classes()
            .chain(ext.into_iter().map(|(_, c)| c))
            .find(|c| c.0 == am && c.3 == name && c.4)
            .map_or(0, |c| class_oid(am, c.1))
    }
}

impl Attribute {
    fn with(self, not_null: bool, table: usize, column: usize) -> Attribute {
        Attribute { not_null, of: Some((table, column)), ..self }
    }
}

/// Nazwa kolumny o numerze liczonym od 1.
pub fn column_name(d: &Dump, r: Rel, number: i32) -> Option<String> {
    let n = usize::try_from(number).ok()?.checked_sub(1)?;
    d.attributes(r).into_iter().nth(n).map(|a| a.name)
}

fn action(a: Action) -> Value {
    c(match a {
        Action::Nothing => 'a',
        Action::Restrict => 'r',
        Action::Cascade => 'c',
        Action::SetNull => 'n',
        Action::SetDefault => 'd',
    })
}

/// Opis i wiersze tabeli z `pg_catalog`; `None` = nie ma takiej.
pub fn view(d: &Dump, p: &mut dyn PageRead, name: &str) -> Result<Option<(Table, Vec<Vec<Value>>)>> {
    let Some(at) = columns::spec(name) else { return Ok(None) };
    let columns = columns(&CATALOGS[at]);
    // skróty haseł
    if matches!(name, "pg_authid" | "pg_shadow") && !d.roles.is_superuser(acting().current) {
        let what = if name == "pg_authid" { "table" } else { "view" };
        return Err(sql_err("42501", format!("permission denied for {what} {name}")));
    }
    let rows = rows(d, p, name, &columns)?;
    let table = Table::in_schema(0, 0, PG_CATALOG.into(), name.into(), columns, vec![], String::new(), vec![], vec![]);
    Ok(Some((table, rows)))
}

fn rows(d: &Dump, p: &mut dyn PageRead, name: &str, columns: &[Column]) -> Result<Vec<Vec<Value>>> {
    let start = |names: &str| Out::new(columns, names);
    let schema = |s: &str| o(d.schema_oid(s));
    let flags = |r: &roles::Role, bit: u8| b(r.flags & bit != 0);
    let tables = || d.relations.iter().filter_map(|r| if let Rel::Table(i) = r.is { Some((r, &d.tables[i])) } else { None });
    let user_tables = || tables().filter(|(_, t)| t.scheme.is_none());
    let indexes = || d.relations.iter().filter_map(|r| d.index(r.is).map(|(t, ix)| (r, t, ix)));
    // nazwa funkcji wbudowanej, której numeru możemy nie znać
    let proc = |name: &str| {
        let oid = builtins().iter().find(|p| p.name == name).map_or(0, |p| p.oid);
        Value::Reg(Box::new(Reg { kind: RegKind::Proc, oid, text: if name.is_empty() { "-".into() } else { name.into() } }))
    };
    let mut out;
    match name {
        "pg_am" => {
            out = start("oid amname amhandler amtype");
            METHODS.iter().for_each(|m| out.push([o(m.0), t(m.1), proc(m.2), t(m.3)]));
        }
        "pg_namespace" => {
            out = start("oid nspname nspowner nspacl");
            for (oid, name, _) in &d.schemas {
                let object = Object::schema(name);
                out.push([o(*oid), t(name), o(d.owner_oid(&object)), d.object_acl(&object)]);
            }
        }
        "pg_database" => {
            out = start("oid datname datdba encoding datlocprovider datallowconn datconnlimit dattablespace datcollate datctype datacl");
            let object = Object::database();
            out.push([
                o(DATABASE_OID), t(super::super::system::CATALOG), o(d.owner_oid(&object)), i4(6), c('c'), b(true), i4(-1), o(TABLESPACE), t("C.UTF-8"), t("C.UTF-8"),
                d.object_acl(&object),
            ]);
        }
        "pg_tablespace" => {
            out = start("oid spcname spcowner");
            out.push([o(TABLESPACE), t("pg_default"), o(ADMIN_OID)]);
            out.push([o(1664), t("pg_global"), o(ADMIN_OID)]);
        }
        "pg_language" => {
            out = start("oid lanname lanowner lanispl lanpltrusted");
            for (oid, name, pl, trusted) in [(12, "internal", false, false), (13, "c", false, false), (14, "sql", false, true), (PLPGSQL, "plpgsql", true, true)] {
                out.push([o(oid), t(name), o(ADMIN_OID), b(pl), b(trusted)]);
            }
        }
        "pg_extension" => {
            out = start("oid extname extowner extnamespace extrelocatable extversion");
            out.push([o(13_670), t("plpgsql"), o(ADMIN_OID), o(PG_CATALOG_OID), b(false), t("1.0")]);
            out.push([o(hashed(&["extension", "vector"])), t("vector"), o(ADMIN_OID), schema(d.vector_schema()), b(true), t(VECTOR_VERSION)]);
            for (oid, e) in &d.extensions {
                out.push([o(*oid), t(&e.name), o(d.owner_oid(&extension::object(&e.name))), schema(&e.schema), b(true), t(&e.version)]);
            }
        }
        "pg_available_extensions" => {
            out = start("name default_version installed_version comment");
            out.push([t("plpgsql"), t("1.0"), t("1.0"), t("PL/pgSQL procedural language")]);
            out.push([t("vector"), t(VECTOR_VERSION), t(VECTOR_VERSION), t("vector data type and hnsw access method")]);
            for a in &extension::AVAILABLE {
                let installed = d.extensions.iter().find(|e| e.1.name == a.name).map(|e| e.1.version.clone());
                out.push([t(a.name), t(a.version), opt(installed), t(a.comment)]);
            }
        }
        "pg_available_extension_versions" => {
            out = start("name version installed superuser trusted relocatable");
            out.push([t("plpgsql"), t("1.0"), b(true), b(true), b(true), b(false)]);
            out.push([t("vector"), t(VECTOR_VERSION), b(true), b(true), b(true), b(true)]);
            for a in &extension::AVAILABLE {
                let installed = d.extensions.iter().any(|e| e.1.name == a.name && e.1.version == a.version);
                out.push([t(a.name), t(a.version), b(installed), b(true), b(true), b(true)]);
            }
        }
        "pg_class" => {
            out = start(
                "oid relname relnamespace reltype relowner relam relfilenode relpages reltuples relhasindex relpersistence relkind relnatts relchecks relhasrules \
                 relhastriggers relhassubclass relrowsecurity relforcerowsecurity relispopulated relreplident relispartition relacl reloptions relpartbound",
            );
            let targets: HashSet<_> = d.tables.iter().flat_map(|t| t.foreign.iter().map(|f| (&f.schema, &f.table))).collect();
            for r in &d.relations {
                let table = if let Rel::Table(i) = r.is { Some(&d.tables[i]) } else { None };
                let index = d.index(r.is).map(|(t, ix)| (t, ix.map_or("btree", method)));
                let matview = table.is_some_and(|t| t.materialized.is_some());
                let split = |t: &Table| t.scheme.is_some();
                let kind = match r.is {
                    Rel::Table(_) if matview => 'm',
                    Rel::Table(i) if split(&d.tables[i]) => 'p',
                    Rel::System(i) if CATALOGS[i].view => 'v',
                    Rel::Table(_) | Rel::System(_) => 'r',
                    Rel::Key(i) | Rel::Index(i, _) if split(&d.tables[i]) => 'I',
                    Rel::Key(_) | Rel::Index(..) => 'i',
                    Rel::View(_) | Rel::Information(_) => 'v',
                    Rel::Sequence(_) => 'S',
                    Rel::Composite(_) => 'c',
                };
                let stored = matches!(kind, 'r' | 'm' | 'i' | 'S');
                let am = match index {
                    Some((_, m)) => METHODS.iter().find(|x| x.1 == m).map_or(0, |x| x.0),
                    None if matches!(kind, 'r' | 'm') => HEAP,
                    None => 0,
                };
                let view = if let Rel::View(i) = r.is { Some(&d.views[i]) } else { None };
                let triggers = table.map(|t| &t.triggers).or(view.map(|v| &v.triggers)).is_some_and(|l| !l.is_empty());
                let mut options = Vec::new();
                if let Some(v) = view {
                    options.extend(v.options.check.map(|c| format!("check_option={}", if c == super::super::ast::CheckOption::Local { "local" } else { "cascaded" })));
                    options.extend(v.options.invoker.then(|| "security_invoker=true".to_string()));
                }
                if let Some(h) = d.index(r.is).and_then(|(_, ix)| ix?.hnsw.as_ref()) {
                    options.extend([format!("m={}", h.m), format!("ef_construction={}", h.ef_construction)]);
                }
                let part = d.index(r.is).map_or_else(|| table.is_some_and(|t| t.parent.is_some()), |(t, ix)| ix.map_or(&t.pk_parent, |ix| &ix.parent).is_some());
                let acl = match index {
                    Some(_) => Value::Null,
                    None => d.relation_object(r).filter(|_| kind != 'c').map_or(Value::Null, |x| d.object_acl(&x)),
                };
                out.push([
                    o(r.oid),
                    t(&r.name),
                    schema(&r.schema),
                    o(if matches!(kind, 'i' | 'I' | 'S') { 0 } else { d.row_type_oid(&r.schema, &r.name) }),
                    o(d.relation_owner(r)),
                    o(am),
                    o(if stored { r.oid } else { 0 }),
                    // jak w PostgreSQL: pusty indeks GIN ma od razu dwie strony
                    i4(i32::from(matches!(kind, 'i' | 'S')) + i32::from(kind == 'i' && am == 2742)),
                    Value::Real(match kind {
                        'i' => 0.0,
                        'S' => 1.0,
                        _ => -1.0,
                    }),
                    b(table.is_some_and(|t| !t.primary_key.is_empty() || !t.indexes.is_empty())),
                    c(if temp::is_temp_schema(&r.schema) { 't' } else { 'p' }),
                    c(kind),
                    i2(d.attributes(r.is).len()),
                    i2(table.map_or(0, |t| t.checks.len())),
                    b(matches!(kind, 'v' | 'm')),
                    b(triggers || table.is_some_and(|t| !t.foreign.is_empty() || targets.contains(&(&t.schema, &t.name)))),
                    b(table.is_some_and(|t| !t.children.is_empty() || t.scheme.as_ref().is_some_and(|s| !s.children.is_empty()))),
                    b(table.is_some_and(|t| t.row_security)),
                    b(table.is_some_and(|t| t.force_security)),
                    b(table.is_none_or(|t| t.materialized != Some(false))),
                    c(if table.is_some() { 'd' } else { 'n' }),
                    b(part),
                    acl,
                    if options.is_empty() { Value::Null } else { texts(options) },
                    opt(table.and_then(|t| d.partition_bound(t))),
                ]);
            }
        }
        "pg_attribute" => {
            out = start(
                "attrelid attname atttypid attlen attnum atttypmod attndims attbyval attalign attstorage attnotnull atthasdef attidentity attgenerated \
                 attislocal attinhcount attcollation attacl",
            );
            for r in &d.relations {
                for (n, a) in d.attributes(r.is).into_iter().enumerate() {
                    let ty = d.type_row(a.ty);
                    let of = a.of.map(|(i, n)| (&d.tables[i], &d.tables[i].columns[n]));
                    let part = of.is_some_and(|(t, _)| t.parent.is_some());
                    let parents = of.map_or(0, |(t, c)| parents_with(d, t, |p| p.column(&c.name).is_some()));
                    let identity = match of.and_then(|(_, c)| c.identity.as_ref()) {
                        Some(Identity::Always) => t("a"),
                        Some(Identity::ByDefault) => t("d"),
                        None => t(""),
                    };
                    let generated = match of.filter(|(_, c)| c.generated) {
                        Some((_, c)) => if c.is_virtual { "v" } else { "s" },
                        None => "",
                    };
                    let acl = of.and_then(|(t, c)| d.access.of(&Object::table(t)).columns.get(&c.name).map(|l| d.acl(l)));
                    out.push([
                        o(r.oid),
                        t(a.name),
                        o(a.ty),
                        i2(ty.map_or(-1, |t| t.len)),
                        i2(n + 1),
                        i4(a.modifier),
                        // w indeksie liczba wymiarów pochodzi z kolumny tabeli, także gdy GIN trzyma same elementy
                        i2(i16::from(ty.is_some_and(|t| t.category == 'A') || array_part(d, r.is, n))),
                        b(ty.is_some_and(|t| t.by_value)),
                        c(ty.map_or('i', |t| t.align)),
                        c(ty.map_or('x', |t| t.storage)),
                        b(a.not_null),
                        b(of.is_some_and(|(t, c)| column_default(t, c).is_some()) || view_default(d, r.is, n).is_some()),
                        identity,
                        t(generated),
                        b(!part && !of.is_some_and(|(_, c)| c.inherited)),
                        i2(parents.max(i16::from(part))),
                        o(a.collation),
                        acl.unwrap_or(Value::Null),
                    ]);
                }
            }
        }
        "pg_attrdef" => {
            out = start("oid adrelid adnum adbin");
            for (r, table) in tables() {
                for (n, c) in table.columns.iter().enumerate() {
                    if let Some(s) = column_default(table, c) {
                        out.push([o(default_oid(r, n)), o(r.oid), i2(n + 1), t(s)]);
                    }
                }
            }
            for r in d.relations.iter().filter(|r| matches!(r.is, Rel::View(_))) {
                for n in 0..d.attributes(r.is).len() {
                    if let Some(s) = view_default(d, r.is, n) {
                        out.push([o(default_oid(r, n)), o(r.oid), i2(n + 1), t(s)]);
                    }
                }
            }
        }
        "pg_type" => {
            out = start(
                "oid typname typnamespace typowner typlen typbyval typtype typcategory typispreferred typisdefined typdelim typrelid typsubscript typelem typarray \
                 typinput typoutput typreceive typsend typmodin typmodout typanalyze typalign typstorage typnotnull typbasetype typtypmod typndims typcollation \
                 typdefaultbin typdefault typacl",
            );
            for ty in &d.type_rows {
                let domain = match ty.ty {
                    Some(DataType::Domain(id)) => d.types.domains.iter().find(|x| x.id == id),
                    _ => None,
                };
                let range = ty.ty.and_then(|t| t.element().unwrap_or(t).range_kind());
                let range = range.and_then(|(k, multi)| d.types.ranges.iter().find(|r| r.kind() == k).map(|r| (r, multi)));
                let object = match ty.kind {
                    _ if let Some((r, multi)) = range => Object::range(r, multi),
                    'd' => Object::type_at(Kind::Domain, &ty.schema, &ty.name),
                    'e' => Object::type_at(Kind::Type, &ty.schema, &ty.name),
                    'c' => d.relation(ty.relation).and_then(|r| d.relation_object(r)).unwrap_or_else(|| Object::type_at(Kind::Type, &ty.schema, &ty.name)),
                    _ => Object::type_at(Kind::Type, &ty.schema, ty.name.trim_start_matches('_')),
                };
                let stem = ty.input.strip_suffix("in").unwrap_or(&ty.input);
                let other = |end: &str| proc(&format!("{stem}{end}"));
                let collation = match (domain, ty.ty) {
                    (Some(x), _) => d.collation_of(x.root_type, x.collation_schema.as_deref(), x.collation_name.as_deref()),
                    (None, Some(x)) => d.type_collation(x),
                    (None, None) => if ty.name.trim_start_matches('_') == "name" { C_COLLATION } else { 0 },
                };
                let default = domain.and_then(|x| x.default.clone());
                out.push([
                    o(ty.oid),
                    t(&ty.name),
                    schema(&ty.schema),
                    o(if ty.schema == PG_CATALOG { ADMIN_OID } else { d.owner_oid(&object) }),
                    i2(ty.len),
                    b(ty.by_value),
                    c(ty.kind),
                    c(ty.category),
                    b(ty.preferred),
                    b(true),
                    c(if ty.name.trim_start_matches('_') == "box" && ty.schema == PG_CATALOG { ';' } else { ',' }),
                    o(ty.relation),
                    proc(match ty.category {
                        'A' if ty.element != 0 => "array_subscript_handler",
                        'G' if ty.element != 0 => "raw_array_subscript_handler",
                        _ => "",
                    }),
                    o(ty.element),
                    o(ty.array),
                    proc(&ty.input),
                    other("out"),
                    other("recv"),
                    other("send"),
                    proc(""),
                    proc(""),
                    proc(""),
                    c(ty.align),
                    c(ty.storage),
                    b(domain.is_some_and(|x| x.not_null)),
                    o(domain.map_or(0, |x| d.type_oid(x.base_type))),
                    i4(domain.map_or(-1, |x| typmod(x.base_type))),
                    i4(i32::from(domain.is_some_and(|x| x.root_type.is_array()))),
                    o(collation),
                    opt(default.clone()),
                    opt(default),
                    if ty.schema == PG_CATALOG || ty.kind == 'c' && !matches!(ty.ty, Some(DataType::Composite(_))) { Value::Null } else { d.object_acl(&object) },
                ]);
            }
        }
        "pg_enum" => {
            out = start("oid enumtypid enumsortorder enumlabel");
            for e in &d.types.enums {
                for l in &e.labels {
                    out.push([o(hashed(&["enum", &e.schema, &e.name, &l.label])), o(d.row_type_oid(&e.schema, &e.name)), Value::Real(l.sort_order), t(l.label.to_string())]);
                }
            }
        }
        "pg_range" => {
            out = start("rngtypid rngsubtype rngmultitypid rngcollation rngsubopc rngconstruct2 rngconstruct3 rngmltconstruct0 rngmltconstruct1 rngmltconstruct2 rngcanonical rngsubdiff");
            for kind in RangeKind::ALL {
                let item = kind.element();
                let [range, many] = [DataType::Range(kind), DataType::Multirange(kind)];
                let [r, m] = [proc(range.udt_name()), proc(many.udt_name())];
                out.push([
                    o(d.type_oid(range)), o(d.type_oid(item)), o(d.type_oid(many)), o(0), o(d.default_class("btree", item)), r.clone(), r, m.clone(), m.clone(), m, proc(""), proc(""),
                ]);
            }
            // konstruktorów zakresów użytkownika nie ma w `pg_proc`
            for r in &d.types.ranges {
                let collation = d.collation_of(r.subtype, r.collation_schema.as_deref(), r.collation_name.as_deref());
                let mut row = vec![o(r.oid), o(d.type_oid(r.subtype)), o(r.multi_oid), o(collation), o(d.default_class("btree", r.subtype))];
                row.extend((0..7).map(|_| proc("")));
                out.push(row);
            }
        }
        "pg_collation" => {
            out = start("oid collname collnamespace collowner collprovider collisdeterministic collencoding collcollate collctype colllocale");
            for (name, _) in COLLATIONS {
                let (provider, encoding, libc, locale) = match *name {
                    "default" => ('d', -1, None, None),
                    "C" | "POSIX" => ('c', -1, Some(*name), None),
                    "C.UTF-8" | "pg_c_utf8" => ('b', 6, None, Some("C.UTF-8")),
                    "ucs_basic" => ('b', 6, None, Some("C")),
                    "pg_unicode_fast" => ('b', 6, None, Some("PG_UNICODE_FAST")),
                    "unicode" => ('i', -1, None, Some("und")),
                    n => ('i', -1, None, n.strip_suffix("-x-icu")),
                };
                out.push([
                    o(d.collation_oid(Some(PG_CATALOG), name)), t(*name), o(PG_CATALOG_OID), o(ADMIN_OID), c(provider), b(true), i4(encoding), opt(libc), opt(libc), opt(locale),
                ]);
            }
            for k in &d.collations {
                let provider = if k.provider == collation::Provider::Icu { 'i' } else { 'b' };
                let owner = d.owner_oid(&Object::collation(&k.schema, &k.name));
                let oid = d.collation_oid(Some(&k.schema), &k.name);
                out.push([o(oid), t(&k.name), schema(&k.schema), o(owner), c(provider), b(k.deterministic), i4(-1), Value::Null, Value::Null, t(&k.locale)]);
            }
        }
        "pg_proc" => {
            out = start(
                "oid proname pronamespace proowner prolang procost prorows provariadic prosupport prokind prosecdef proisstrict proretset provolatile proparallel \
                 pronargs pronargdefaults prorettype proargtypes proallargtypes proargmodes proargnames proargdefaults prosrc proacl",
            );
            for p in d.procs() {
                let f = p.own.map(|i| &d.functions[i]);
                let owner = f.map_or(ADMIN_OID, |f| d.owner_oid(&Object::function(f)));
                let language = match f.map(|f| f.language) {
                    None | Some(Language::Internal) => 12,
                    Some(Language::Sql) => 14,
                    Some(Language::PlPgSql) => PLPGSQL,
                    Some(Language::Native) => 13,
                };
                let params = f.map_or(&[][..], |f| &f.params);
                let modes = params.iter().any(|p| p.mode != ArgMode::In);
                let named = params.iter().any(|p| !p.name.is_empty());
                let mode = |p: &super::super::routine::Param| {
                    t(match p.mode {
                        ArgMode::In => "i",
                        ArgMode::Out => "o",
                        ArgMode::InOut => "b",
                        ArgMode::Variadic => "v",
                        ArgMode::Table => "t",
                    })
                };
                let variadic = params.iter().find(|p| p.mode == ArgMode::Variadic).and_then(|p| p.ty.element()).map_or(0, |e| d.type_oid(e));
                let defaults: Vec<_> = params.iter().filter_map(|p| p.default.as_ref().map(|x| x.1.clone())).collect();
                let source = match f {
                    None => p.name.to_string(),
                    Some(f) => f.source().to_string(),
                };
                let own = f.is_some_and(|f| !f.is_aggregate());
                out.push([
                    o(p.oid),
                    t(p.name.to_string()),
                    schema(&p.schema),
                    o(owner),
                    o(language),
                    Value::Real(if own { 100.0 } else { 1.0 }),
                    Value::Real(if p.set { 1000.0 } else { 0.0 }),
                    o(variadic),
                    proc(""),
                    c(p.kind),
                    b(f.is_some_and(|f| f.definer)),
                    b(p.strict),
                    b(p.set),
                    c(p.volatility),
                    c(if f.is_some() { 'u' } else { 's' }),
                    i2(p.args.len()),
                    i2(defaults.len()),
                    o(p.result),
                    vector(DataType::Oid, p.args.iter().map(|x| o(*x)).collect()),
                    if modes { list(DataType::Oid, params.iter().map(|p| o(d.type_oid(p.ty))).collect()) } else { Value::Null },
                    if modes { list(DataType::Varchar(None), params.iter().map(mode).collect()) } else { Value::Null },
                    if named { texts(params.iter().map(|p| p.name.clone()).collect()) } else { Value::Null },
                    if defaults.is_empty() { Value::Null } else { t(defaults.join(", ")) },
                    t(source),
                    f.map_or(Value::Null, |f| d.object_acl(&Object::function(f))),
                ]);
            }
        }
        "pg_aggregate" => {
            out = start("aggfnoid aggkind aggnumdirectargs aggtransfn aggfinalfn aggfinalmodify aggmfinalmodify aggtranstype agginitval");
            for p in d.procs().filter(|p| p.kind == 'a') {
                let f = p.own.and_then(|i| d.functions[i].aggregate());
                let kind = if matches!(&*p.name, "percentile_cont" | "percentile_disc" | "mode") { 'o' } else { 'n' };
                let direct = i16::from(p.name.starts_with("percentile"));
                let state = f.map_or(p.result, |f| d.type_oid(f.state));
                out.push([d.reg(RegKind::Proc, p.oid), c(kind), i2(direct), proc(""), proc(""), c('r'), c('r'), o(state), opt(f.and_then(|f| f.init.clone()))]);
            }
        }
        "pg_index" => {
            out = start(
                "indexrelid indrelid indnatts indnkeyatts indisunique indnullsnotdistinct indisprimary indisexclusion indimmediate indisvalid indisready indislive \
                 indkey indcollation indclass indoption indexprs indpred",
            );
            for (r, table, ix) in indexes() {
                let keys = ix.map_or(table.primary_key.len(), |ix| ix.parts.len());
                let include = ix.map_or(&[][..], |ix| &ix.include);
                let numbers: Vec<usize> = match ix {
                    None => table.primary_key.iter().map(|c| c + 1).collect(),
                    Some(ix) => ix.parts.iter().map(|p| if let Part::Column(c) = p { c + 1 } else { 0 }).chain(include.iter().map(|c| c + 1)).collect(),
                };
                let option = |i: usize| {
                    let x = ix.map_or(KeyOpt::ASC, |ix| ix.opt(i));
                    usize::from(x.desc) | usize::from(x.nulls_first) << 1
                };
                let expressions = ix.map_or_else(Vec::new, |ix| ix.parts.iter().filter_map(|p| if let Part::Expr(e) = p { Some(e.text.clone()) } else { None }).collect());
                out.push([
                    o(r.oid),
                    o(d.relation_oid(&table.schema, &table.name)),
                    i2(keys + include.len()),
                    i2(keys),
                    b(ix.is_none_or(|ix| ix.is_unique() || ix.period)),
                    b(ix.is_some_and(|ix| ix.nulls_equal)),
                    b(ix.is_none_or(|ix| ix.primary)),
                    b(ix.is_some_and(|ix| !ix.exclude.is_empty())),
                    b(ix.is_none_or(|ix| ix.defer == Deferral::Never)),
                    b(true),
                    b(true),
                    b(true),
                    vector(DataType::SmallInt, shorts(numbers)),
                    vector(DataType::Oid, d.attributes(r.is).iter().take(keys).map(|a| o(a.collation)).collect()),
                    vector(DataType::Oid, (0..keys).map(|i| o(d.part_class(table, ix, i))).collect()),
                    vector(DataType::SmallInt, shorts((0..keys).map(option))),
                    if expressions.is_empty() { Value::Null } else { t(expressions.join(", ")) },
                    opt(ix.and_then(|ix| ix.predicate.as_ref()).map(|p| p.text.clone())),
                ]);
            }
        }
        "pg_constraint" => {
            out = start(
                "oid conname connamespace contype condeferrable condeferred conenforced convalidated conrelid contypid conindid conparentid confrelid confupdtype \
                 confdeltype confmatchtype conislocal coninhcount connoinherit conperiod conkey confkey conexclop conbin",
            );
            for k in &d.constraints {
                let table = match k.is {
                    Rule::Key(i) | Rule::Index(i, _) | Rule::Foreign(i, _) | Rule::Check(i, _) | Rule::NotNull(i, _) => Some(&d.tables[i]),
                    Rule::Trigger(i) => Some(&d.tables[d.triggers[i].owner]),
                    Rule::Domain(..) | Rule::DomainNotNull(_) => None,
                };
                let domain = match k.is {
                    Rule::Domain(i, _) | Rule::DomainNotNull(i) => Some(&d.types.domains[i]),
                    _ => None,
                };
                let space = table.map(|t| &t.schema).or(domain.map(|x| &x.schema)).map_or("", |s| s);
                let (mut kind, mut defer, mut valid, mut inherited, mut period) = ('c', Deferral::Never, true, false, false);
                let (mut index, mut target, mut target_columns, mut operators, mut text) = (0, 0, Value::Null, Value::Null, Value::Null);
                let mut keys: Vec<usize> = Vec::new();
                let mut actions = [c(' '), c(' '), c(' ')];
                let (mut parents, mut local, mut passed) = (0, true, true);
                match (k.is, table) {
                    (Rule::Key(_), Some(t)) => {
                        (kind, keys, inherited) = ('p', t.primary_key.clone(), t.pk_parent.is_some());
                        index = d.relation_oid(&t.schema, &t.pk_name);
                    }
                    (Rule::Index(_, j), Some(t)) => {
                        let ix = &t.indexes[j];
                        kind = if ix.primary { 'p' } else if ix.exclude.is_empty() || ix.period { 'u' } else { 'x' };
                        period = ix.period;
                        keys = ix.parts.iter().filter_map(|p| if let Part::Column(c) = p { Some(*c) } else { None }).collect();
                        (defer, inherited) = (ix.defer, ix.parent.is_some());
                        index = d.relation_oid(&t.schema, &ix.name);
                        if !ix.exclude.is_empty() {
                            // operatory figur mają osobny numer dla każdego typu
                            let own = |i: usize, x: &gist::Op| {
                                let ty = ix.part_type(t, i).storage_type();
                                operators::list().iter().find(|y| y.symbol == x.text() && y.types.as_deref() == Some(&[ty, ty][..])).map_or(0, |y| y.oid)
                            };
                            let operator = |(i, x): (usize, &gist::Op)| o(match x {
                                _ if geofn::is_geo(ix.part_type(t, i)) => own(i, x),
                                gist::Op::Same => 0,
                                gist::Op::Equal => 96,
                                gist::Op::NotEqual => 518,
                                gist::Op::Overlaps => 3888,
                                gist::Op::Adjacent => 3897,
                            });
                            operators = list(DataType::Oid, ix.exclude.iter().enumerate().map(operator).collect());
                        }
                    }
                    (Rule::Foreign(_, j), Some(t)) => {
                        let f = &t.foreign[j];
                        (kind, keys, defer, valid, inherited) = ('f', f.columns.clone(), f.defer, !f.not_valid, f.inherited);
                        target = d.relation_oid(&f.schema, &f.table);
                        period = f.period;
                        actions = [action(f.on_update), action(f.on_delete), c('s')];
                        if let Some(x) = d.tables.iter().find(|x| x.same_as(&f.schema, &f.table)) {
                            let places: Vec<_> = f.target.iter().filter_map(|c| x.column(c)).collect();
                            // ograniczenie, na którym opiera się klucz
                            let name = x.referenced_key(&places, f.period);
                            index = name.map_or(0, |n| d.relation_oid(&x.schema, n));
                            target_columns = self::numbers(&places);
                        }
                    }
                    (Rule::Check(_, j), Some(table)) => {
                        let x = &table.checks[j];
                        x.expr.visit_columns(&mut |_, n| keys.extend(table.column(&n.text)));
                        keys.sort_unstable();
                        keys.dedup();
                        (valid, inherited, text) = (!x.not_valid, x.origin != catalog::Origin::Own, t(&x.text));
                        if !table.parents.is_empty() {
                            (parents, local) = (parents_with(d, table, |p| p.checks.iter().any(|y| y.name == x.name && !y.no_inherit)), x.origin != catalog::Origin::Parent);
                            inherited = false;
                        }
                        passed = !x.no_inherit;
                    }
                    (Rule::NotNull(_, j), Some(t)) => {
                        (kind, keys, inherited) = ('n', vec![j], t.parent.is_some());
                        let c = &t.columns[j];
                        if !t.parents.is_empty() {
                            let passes = |p: &Table| p.column(&c.name).is_some_and(|i| p.columns[i].not_null && !p.columns[i].null_no_inherit);
                            (parents, local) = (parents_with(d, t, passes), !c.null_inherited);
                        }
                        passed = !c.null_no_inherit;
                    }
                    (Rule::Domain(i, j), _) => {
                        let x = &d.types.domains[i].checks[j];
                        (valid, text) = (x.validated, t(&x.expr));
                    }
                    (Rule::Trigger(i), _) => (kind, defer) = ('t', trigger(d, &d.triggers[i]).defer),
                    _ => kind = 'n',
                }
                let [update, delete, matching] = actions;
                out.push([
                    o(k.oid),
                    t(&k.name),
                    schema(space),
                    c(kind),
                    b(defer != Deferral::Never),
                    b(defer == Deferral::Deferred),
                    b(true),
                    b(valid),
                    o(table.map_or(0, |t| d.relation_oid(&t.schema, &t.name))),
                    o(domain.map_or(0, |x| d.row_type_oid(&x.schema, &x.name))),
                    o(index),
                    o(0),
                    o(target),
                    update,
                    delete,
                    matching,
                    b(local && !inherited),
                    i2(parents.max(i16::from(inherited))),
                    b(!matches!(kind, 'c' | 'n') || !passed),
                    b(period),
                    self::numbers(&keys),
                    target_columns,
                    operators,
                    text,
                ]);
            }
        }
        "pg_trigger" => {
            out = start("oid tgrelid tgname tgfoid tgtype tgenabled tgconstraint tgdeferrable tginitdeferred tgnargs tgattr tgargs tgqual tgoldtable tgnewtable");
            for (i, x) in d.triggers.iter().enumerate() {
                let tr = trigger(d, x);
                let rule = d.constraints.iter().find(|k| k.is == Rule::Trigger(i));
                let args = tr.args.iter().flat_map(|a| a.bytes().chain([0])).collect();
                out.push([
                    o(x.oid),
                    o(trigger_relation(d, x)),
                    t(&tr.name),
                    o(d.proc_of(&tr.function_schema, &tr.function)),
                    i2(Dump::trigger_bits(tr)),
                    c(if tr.disabled { 'D' } else { 'O' }),
                    o(rule.map_or(0, |k| k.oid)),
                    b(tr.defer != Deferral::Never),
                    b(tr.defer == Deferral::Deferred),
                    i2(tr.args.len()),
                    vector(DataType::SmallInt, shorts(tr.columns.iter().map(|c| c + 1))),
                    Value::Bytea(args),
                    opt(tr.when.as_ref().map(|w| w.1.clone())),
                    opt(tr.old_table.clone()),
                    opt(tr.new_table.clone()),
                ]);
            }
        }
        "pg_policy" | "pg_policies" => {
            let raw = name == "pg_policy";
            out = start(match raw {
                true => "oid polname polrelid polcmd polpermissive polroles polqual polwithcheck",
                false => "schemaname tablename policyname permissive roles cmd qual with_check",
            });
            for x in &d.policy_rows {
                let (table, v) = (&d.tables[x.owner], &d.policies[x.at]);
                let (Some(p), Some(name)) = (&v.policy, v.policy_name()) else { continue };
                let [using, check] = policy::expressions(v)?;
                let shown = |e: Option<String>| opt(e.map(|e| format!("({e})")));
                let using = shown(using.filter(|_| p.using));
                let check = shown(check.filter(|_| p.check));
                let (letter, word) = match p.command {
                    PolicyCommand::All => ("*", "ALL"),
                    PolicyCommand::Select => ("r", "SELECT"),
                    PolicyCommand::Insert => ("a", "INSERT"),
                    PolicyCommand::Update => ("w", "UPDATE"),
                    PolicyCommand::Delete => ("d", "DELETE"),
                };
                if raw {
                    let ids = if p.roles.is_empty() { vec![o(0)] } else { p.roles.iter().map(|r| o(d.role_oid(*r))).collect() };
                    let relation = o(d.relation_oid(&table.schema, &table.name));
                    out.push([o(x.oid), t(name.policy), relation, t(letter), b(p.permissive), list(DataType::Oid, ids), using, check]);
                } else {
                    let names = if p.roles.is_empty() { vec!["public".to_string()] } else { p.roles.iter().map(|r| d.role_name(*r)).collect() };
                    let mode = if p.permissive { "PERMISSIVE" } else { "RESTRICTIVE" };
                    out.push([t(&table.schema), t(&table.name), t(name.policy), t(mode), texts(names), t(word), using, check]);
                }
            }
        }
        "pg_sequence" | "pg_sequences" => {
            let raw = name == "pg_sequence";
            out = start(match raw {
                true => "seqrelid seqtypid seqstart seqincrement seqmax seqmin seqcache seqcycle",
                false => "schemaname sequencename sequenceowner data_type start_value min_value max_value increment_by cycle cache_size last_value",
            });
            for s in &d.sequences {
                let q = &s.options;
                let ty = sequence_type(s);
                if raw {
                    let relation = o(d.relation_oid(&s.schema, &s.name));
                    out.push([relation, o(ty), i8(q.start), i8(q.increment), i8(q.max), i8(q.min), i8(1), b(q.cycle)]);
                } else {
                    let object = Object::sequence(&s.schema, &s.name);
                    let may = d.access.rights(&d.roles, acting().current, &object) & (privileges::SELECT | privileges::USAGE) != 0;
                    let last = s.last_value().filter(|_| may).map_or(Value::Null, i8);
                    out.push([
                        t(&s.schema), t(&s.name), d.owner_name(&object), d.reg(RegKind::Type, ty), i8(q.start), i8(q.min), i8(q.max), i8(q.increment), b(q.cycle), i8(1), last,
                    ]);
                }
            }
        }
        "pg_tables" => {
            out = start("schemaname tablename tableowner hasindexes hasrules hastriggers rowsecurity");
            for (r, x) in tables().filter(|(_, t)| t.materialized.is_none()) {
                let target = d.tables.iter().any(|y| y.foreign.iter().any(|f| x.same_as(&f.schema, &f.table)));
                let triggers = !x.triggers.is_empty() || !x.foreign.is_empty() || target;
                let owner = d.owner_name(&Object::table(x));
                out.push([t(&r.schema), t(&r.name), owner, b(!x.primary_key.is_empty() || !x.indexes.is_empty()), b(false), b(triggers), b(x.row_security)]);
            }
            for k in CATALOGS.iter().filter(|k| !k.view) {
                out.push([t(PG_CATALOG), t(k.name), t(d.role_name(roles::ADMIN)), b(false), b(false), b(false), b(false)]);
            }
        }
        "pg_views" | "pg_matviews" => {
            let plain = name == "pg_views";
            out = start(match plain {
                true => "schemaname viewname viewowner definition",
                false => "schemaname matviewname matviewowner hasindexes ispopulated definition",
            });
            for v in d.views.iter().filter(|v| v.materialized != plain) {
                let table = d.tables.iter().find(|x| x.same_as(&v.schema, &v.name));
                let [head, definition] = [[t(&v.schema), t(&v.name), d.owner_name(&Object::view(v))], [t(format!(" {};", v.text)), Value::Null, Value::Null]];
                let [definition, ..] = definition;
                let extra = if plain { Vec::new() } else { vec![b(table.is_some_and(|x| !x.indexes.is_empty())), b(table.is_some_and(|x| x.materialized == Some(true)))] };
                out.push(head.into_iter().chain(extra).chain([definition]));
            }
        }
        "pg_indexes" => {
            out = start("schemaname tablename indexname indexdef");
            for (r, table, _) in indexes() {
                out.push([t(&table.schema), t(&table.name), t(&r.name), opt(d.index_def(r.is, false))]);
            }
        }
        "pg_description" => {
            out = start("objoid classoid objsubid description");
            comments(d).into_iter().for_each(|x| out.push([o(x.object), o(x.class), i4(x.column), t(x.text)]));
        }
        "pg_shdescription" => {
            out = start("objoid classoid description");
            for r in &d.roles.list {
                if let Some(s) = &r.comment {
                    out.push([o(d.role_oid(r.id)), o(1260), t(s.to_string())]);
                }
            }
        }
        "pg_authid" | "pg_roles" => {
            let raw = name == "pg_authid";
            out = start(match raw {
                true => "oid rolname rolsuper rolinherit rolcreaterole rolcreatedb rolcanlogin rolreplication rolbypassrls rolconnlimit rolpassword rolvaliduntil",
                false => "oid rolname rolsuper rolinherit rolcreaterole rolcreatedb rolcanlogin rolreplication rolbypassrls rolconnlimit rolpassword rolvaliduntil rolconfig",
            });
            for r in &d.roles.list {
                // skrótu nie pokazujemy nawet administratorowi: PostgreSQL ma tu inny zapis
                let password = if raw { r.password.as_ref().map_or(Value::Null, |_| t("********")) } else { t("********") };
                let mut row = vec![
                    o(d.role_oid(r.id)),
                    t(&r.name),
                    flags(r, roles::SUPERUSER),
                    flags(r, roles::INHERIT),
                    flags(r, roles::CREATEROLE),
                    flags(r, roles::CREATEDB),
                    flags(r, roles::LOGIN),
                    flags(r, roles::REPLICATION),
                    flags(r, roles::BYPASSRLS),
                    i4(r.connections.map_or(-1, i64::from)),
                    password,
                    r.valid_until.map_or(Value::Null, Value::Timestamptz),
                ];
                if !raw {
                    row.push(role_settings(r));
                }
                out.push(row);
            }
        }
        "pg_user" | "pg_shadow" => {
            out = start("usename usesysid usecreatedb usesuper userepl usebypassrls passwd valuntil useconfig");
            for r in d.roles.list.iter().filter(|r| r.flags & roles::LOGIN != 0) {
                out.push([
                    t(&r.name), o(d.role_oid(r.id)), flags(r, roles::CREATEDB), flags(r, roles::SUPERUSER), flags(r, roles::REPLICATION), flags(r, roles::BYPASSRLS),
                    t("********"), r.valid_until.map_or(Value::Null, Value::Timestamptz), role_settings(r),
                ]);
            }
        }
        "pg_group" => {
            out = start("groname grosysid grolist");
            for r in d.roles.list.iter().filter(|r| r.flags & roles::LOGIN == 0) {
                let members = d.roles.memberships.iter().filter(|m| m.role == r.id).map(|m| o(d.role_oid(m.member))).collect();
                out.push([t(&r.name), o(d.role_oid(r.id)), list(DataType::Oid, members)]);
            }
        }
        "pg_auth_members" => {
            out = start("oid roleid member grantor admin_option inherit_option set_option");
            for m in &d.roles.memberships {
                let [role, member, grantor] = [m.role, m.member, m.grantor].map(|r| d.role_oid(r));
                let oid = hashed(&["member", &role.to_string(), &member.to_string(), &grantor.to_string()]);
                out.push([o(oid), o(role), o(member), o(grantor), b(m.admin), b(m.inherit), b(m.set)]);
            }
        }
        "pg_db_role_setting" => {
            out = start("setdatabase setrole setconfig");
            for r in d.roles.list.iter().filter(|r| !r.settings.is_empty()) {
                out.push([o(0), o(d.role_oid(r.id)), role_settings(r)]);
            }
        }
        "pg_default_acl" => {
            out = start("oid defaclrole defaclnamespace defaclobjtype defaclacl");
            for x in privileges::defaults::load(p)? {
                let kind = match x.kind {
                    Kind::Sequence => 'S',
                    Kind::Function => 'f',
                    Kind::Type => 'T',
                    Kind::Schema => 'n',
                    _ => 'r',
                };
                let space = x.schema.as_deref().unwrap_or_default();
                let oid = hashed(&["defaults", &x.owner.to_string(), &kind.to_string(), space]);
                out.push([o(oid), o(d.role_oid(x.owner)), schema(space), c(kind), d.acl(&x.list)]);
            }
        }
        "pg_inherits" => {
            out = start("inhrelid inhparent inhseqno inhdetachpending");
            for r in &d.relations {
                let parent = Some(d.parent_of(r)).filter(|n| *n != 0);
                if let Some(n) = parent {
                    out.push([o(r.oid), o(n), i4(1), b(false)]);
                }
                if let Rel::Table(i) = r.is {
                    for (n, (schema, name)) in d.tables[i].parents.iter().enumerate() {
                        out.push([o(r.oid), o(d.relation_oid(schema, name)), i4(n as i32 + 1), b(false)]);
                    }
                }
            }
        }
        "pg_partitioned_table" => {
            out = start("partrelid partstrat partnatts partdefid partattrs partclass partcollation partexprs");
            for (r, table) in tables() {
                let Some(s) = &table.scheme else { continue };
                let strategy = match s.strategy {
                    Strategy::Range => 'r',
                    Strategy::List => 'l',
                    Strategy::Hash => 'h',
                };
                let default = s.children.iter().find(|x| matches!(x.bounds, Bounds::Default)).map_or(0, |x| d.relation_oid(&x.schema, &x.name));
                let column = |k: &super::super::partition::Key| if let Part::Column(c) = k.part { c + 1 } else { 0 };
                let sorting = |k: &super::super::partition::Key| {
                    let of_column = |c: &Column| d.collation_of(c.ty, c.collation_schema.as_deref(), c.collation_name.as_deref());
                    o(match (&k.collation, &k.part) {
                        (Some((s, n)), _) => d.collation_oid(Some(s).filter(|s| !s.is_empty()).map(|s| s.as_str()), n),
                        (None, Part::Column(c)) => of_column(&table.columns[*c]),
                        (None, Part::Expr(e)) => d.type_collation(e.ty),
                    })
                };
                let expressions: Vec<_> = s.keys.iter().filter_map(|k| if let Part::Expr(e) = &k.part { Some(e.text.clone()) } else { None }).collect();
                out.push([
                    o(r.oid),
                    c(strategy),
                    i2(s.keys.len()),
                    o(default),
                    vector(DataType::SmallInt, shorts(s.keys.iter().map(column))),
                    vector(DataType::Oid, s.keys.iter().map(|k| o(d.default_class("btree", k.ty))).collect()),
                    vector(DataType::Oid, s.keys.iter().map(sorting).collect()),
                    if expressions.is_empty() { Value::Null } else { t(expressions.join(", ")) },
                ]);
            }
        }
        "pg_rewrite" => {
            out = start("oid rulename ev_class ev_type ev_enabled is_instead ev_qual ev_action");
            for (oid, i) in rules(d) {
                let v = &d.views[i];
                out.push([o(oid), t("_RETURN"), o(d.relation_oid(&v.schema, &v.name)), c('1'), c('O'), b(true), t("<>"), t(&v.text)]);
            }
        }
        "pg_depend" => {
            out = start("classid objid objsubid refclassid refobjid refobjsubid deptype");
            const RELATION: u32 = 1259;
            const CONSTRAINT: u32 = 2606;
            let mut add = |class: u32, object: u32, on: u32, target: u32, column: usize, kind: char| {
                out.push([o(class), o(object), i4(0), o(on), o(target), i4(column), c(kind)]);
            };
            for (r, table) in tables() {
                for (n, x) in table.columns.iter().enumerate() {
                    if let Some(s) = &x.sequence {
                        add(RELATION, d.relation_oid(&table.schema, s), RELATION, r.oid, n + 1, if x.identity.is_some() { 'i' } else { 'a' });
                    }
                    if column_default(table, x).is_some() {
                        add(2604, default_oid(r, n), RELATION, r.oid, n + 1, 'a');
                    }
                }
                add(1247, d.row_type_oid(&table.schema, &table.name), RELATION, r.oid, 0, 'i');
            }
            for r in d.relations.iter().filter(|r| matches!(r.is, Rel::View(_))) {
                for n in (0..d.attributes(r.is).len()).filter(|&n| view_default(d, r.is, n).is_some()) {
                    add(2604, default_oid(r, n), RELATION, r.oid, n + 1, 'a');
                }
            }
            for (r, table, ix) in indexes() {
                // indeks ograniczenia należy do niego, a zwykły do kolumn
                let rule = d.constraints.iter().find(|k| match (k.is, r.is) {
                    (Rule::Key(a), Rel::Key(x)) => a == x,
                    (Rule::Index(a, i), Rel::Index(x, y)) => (a, i) == (x, y),
                    _ => false,
                });
                match (rule, ix) {
                    (Some(k), _) => add(RELATION, r.oid, CONSTRAINT, k.oid, 0, 'i'),
                    (None, Some(ix)) => {
                        let table = d.relation_oid(&table.schema, &table.name);
                        ix.parts.iter().for_each(|p| if let Part::Column(c) = p { add(RELATION, r.oid, RELATION, table, c + 1, 'a') });
                    }
                    _ => {}
                }
            }
            for k in &d.constraints {
                if let Rule::Trigger(i) = k.is {
                    add(CONSTRAINT, k.oid, RELATION, trigger_relation(d, &d.triggers[i]), 0, 'a');
                    add(2620, d.triggers[i].oid, CONSTRAINT, k.oid, 0, 'i');
                    continue;
                }
                let (Rule::Key(i) | Rule::Index(i, _) | Rule::Foreign(i, _) | Rule::Check(i, _) | Rule::NotNull(i, _)) = k.is else { continue };
                let table = &d.tables[i];
                add(CONSTRAINT, k.oid, RELATION, d.relation_oid(&table.schema, &table.name), 0, 'a');
                if let Rule::Foreign(_, j) = k.is {
                    add(CONSTRAINT, k.oid, RELATION, d.relation_oid(&table.foreign[j].schema, &table.foreign[j].table), 0, 'n');
                }
            }
            for (oid, e) in &d.extensions {
                add(3079, *oid, 2615, d.schema_oid(&e.schema), 0, 'n');
                let list = d.own_procs.iter().filter(|p| p.own.is_some_and(|i| e.owns(extension::Member::Function, d.functions[i].oid)));
                list.for_each(|p| add(1255, p.oid, 3079, *oid, 0, 'e'));
                let types = d.types.composites.iter().map(|t| t.oid).chain(d.types.bases.iter().map(|b| b.oid));
                for t in types.filter(|t| e.owns(extension::Member::Type, *t)) {
                    add(1247, t, 3079, *oid, 0, 'e');
                }
                for x in d.types.texts.dictionaries.iter().filter(|x| e.owns(extension::Member::Dictionary, x.oid)) {
                    add(3600, x.oid, 3079, *oid, 0, 'e');
                }
                for (n, _) in d.operators.iter().filter(|x| e.owns(extension::Member::Operator, x.1.oid)) {
                    add(2617, *n, 3079, *oid, 0, 'e');
                }
                for x in Template::ALL.iter().filter(|x| x.extension() == Some(&e.name)) {
                    add(3764, x.oid(), 3079, *oid, 0, 'e');
                }
            }
            for x in &d.triggers {
                add(2620, x.oid, RELATION, trigger_relation(d, x), 0, 'a');
                let tr = trigger(d, x);
                add(2620, x.oid, 1255, d.proc_of(&tr.function_schema, &tr.function), 0, 'n');
            }
            for (oid, i) in rules(d) {
                let v = &d.views[i];
                add(2618, oid, RELATION, d.relation_oid(&v.schema, &v.name), 0, 'i');
                for x in &v.deps {
                    let relation = d.relation_oid(&x.schema, &x.relation);
                    let columns = d.relation(relation).map_or_else(Vec::new, |r| d.attributes(r.is));
                    let places: Vec<_> = x.columns.iter().filter_map(|n| columns.iter().position(|a| a.name == *n)).collect();
                    if places.is_empty() {
                        add(2618, oid, RELATION, relation, 0, 'n');
                    }
                    places.iter().for_each(|n| add(2618, oid, RELATION, relation, n + 1, 'n'));
                }
            }
        }
        "pg_cast" => {
            out = start("oid castsource casttarget castcontext castmethod");
            for (n, (from, to, context)) in casts().iter().enumerate() {
                out.push([o(10_000 + n as u32), o(d.type_oid(*from)), o(d.type_oid(*to)), c(*context), c('f')]);
            }
        }
        "pg_opclass" => {
            out = start("oid opcmethod opcname opcnamespace opcowner opcfamily opcintype opcdefault");
            let own = extension_classes(d);
            for (am, name, family, ty, default, own_schema) in classes().map(|c| (c.0, c.1, c.2, c.3, c.4, None)).chain(own.iter().map(|&(s, c)| (c.0, c.1, c.2, c.3, c.4, Some(s)))) {
                let input = d.type_rows.iter().find(|x| x.name == ty).map_or(0, |x| x.oid);
                let method = METHODS.iter().find(|m| m.1 == am).map_or(0, |m| m.0);
                let space = if let Some(s) = own_schema { schema(s) } else if am == "hnsw" || ty.ends_with("vec") || ty == "vector" { schema(d.vector_schema()) } else { o(PG_CATALOG_OID) };
                out.push([o(class_oid(am, name)), o(method), t(name), space, o(ADMIN_OID), o(hashed(&["opfamily", am, family])), o(input), b(default)]);
            }
        }
        "pg_operator" => {
            out = start("oid oprname oprnamespace oprowner oprkind oprcanmerge oprcanhash oprleft oprright oprresult oprcom oprnegate oprcode oprrest oprjoin");
            let mut types: HashMap<&str, u32> = HashMap::new();
            for r in d.type_rows.iter().filter(|r| r.schema == PG_CATALOG) {
                types.insert(&r.name, r.oid);
            }
            let ty = |n: &str| types.get(n).copied().unwrap_or(0);
            let mut functions: HashMap<&str, Vec<&super::Proc>> = HashMap::new();
            builtins().iter().for_each(|p| functions.entry(&p.name).or_default().push(p));
            let code = |name: &str, args: &[u32]| {
                let list = functions.get(name).map_or(&[][..], |l| l);
                let oid = list.iter().find(|p| p.args == args).or(list.first()).map_or(0, |p| p.oid);
                Value::Reg(Box::new(Reg { kind: RegKind::Proc, oid, text: name.into() }))
            };
            for x in operators::list() {
                let (left, right) = (x.left.map(ty), ty(x.right));
                let args: Vec<u32> = left.into_iter().chain([right]).collect();
                out.push([
                    o(x.oid), t(x.symbol), o(PG_CATALOG_OID), o(ADMIN_OID), c(if left.is_some() { 'b' } else { 'l' }), b(x.flags.contains('m')), b(x.flags.contains('h')),
                    o(left.unwrap_or(0)), o(right), o(ty(x.result)), o(x.commutator), o(x.negator), code(x.function, &args), code(x.restrict, &[]), code(x.join, &[]),
                ]);
            }
            for (oid, x) in &d.operators {
                let link = |l: Link| {
                    let target = x.target(l);
                    let own = target.as_ref().and_then(|(n, types)| d.operators.iter().find(|y| y.1.schema == n.0 && y.1.name == n.1 && y.1.types() == *types));
                    let builtin = || {
                        let (n, types) = target.as_ref().filter(|(n, _)| n.0 == PG_CATALOG)?;
                        operators::list().iter().find(|y| y.symbol == n.1 && y.types.as_ref() == Some(types)).map(|y| y.oid)
                    };
                    o(own.map(|y| y.0).or_else(builtin).unwrap_or(0))
                };
                let args: Vec<u32> = x.types().iter().map(|a| d.type_oid(*a)).collect();
                let function = if x.function.0 == PG_CATALOG {
                    code(&x.function.1, &args)
                } else {
                    d.reg(RegKind::Proc, d.procs().find(|p| p.schema == x.function.0 && p.name == x.function.1 && p.args == args).map_or(0, |p| p.oid))
                };
                let estimate = |n: &Option<String>| code(n.as_deref().unwrap_or("-"), &[]);
                out.push([
                    o(*oid), t(&x.name), schema(&x.schema), o(d.owner_oid(&Object::operator(x))), c(if x.left.is_some() { 'b' } else { 'l' }), b(x.merges), b(x.hashes),
                    o(x.left.map_or(0, |a| d.type_oid(a))), o(d.type_oid(x.right)), o(d.type_oid(x.returns)), link(Link::Commutator), link(Link::Negator),
                    function, estimate(&x.restrict), estimate(&x.join),
                ]);
            }
        }
        "pg_opfamily" => {
            out = start("oid opfmethod opfname opfnamespace opfowner");
            let mut seen = HashSet::new();
            let own = extension_classes(d);
            for (am, _, family, .., own_schema) in classes().map(|c| (c.0, c.1, c.2, c.3, c.4, None)).chain(own.iter().map(|&(s, c)| (c.0, c.1, c.2, c.3, c.4, Some(s)))).filter(|x| seen.insert((x.0, x.2))) {
                let method = METHODS.iter().find(|m| m.1 == am).map_or(0, |m| m.0);
                out.push([o(hashed(&["opfamily", am, family])), o(method), t(family), own_schema.map_or_else(|| o(PG_CATALOG_OID), schema), o(ADMIN_OID)]);
            }
        }
        "pg_ts_config" => {
            out = start("oid cfgname cfgnamespace cfgowner cfgparser");
            for (name, oid) in tsconfig::configurations() {
                out.push([o(oid), t(name), o(PG_CATALOG_OID), o(ADMIN_OID), o(PARSER)]);
            }
            for c in &d.types.texts.configs {
                out.push([o(c.oid), t(&c.name), schema(&c.schema), o(d.owner_oid(&Object::text(What::Configuration, &c.schema, &c.name))), o(PARSER)]);
            }
        }
        "pg_ts_config_map" => {
            out = start("mapcfg maptokentype mapseqno mapdict");
            let mut add = |config: u32, kind: usize, list: &[u32]| {
                for (n, dictionary) in (1..).zip(list) {
                    out.push([o(config), i4(kind as i64 + 1), i4(n), o(*dictionary)]);
                }
            };
            for (_, oid) in tsconfig::configurations() {
                let Some(b) = tsconfig::Builtin::by_oid(oid) else { continue };
                TokenKind::ALL.iter().for_each(|k| add(oid, k.index(), b.dictionary_for(*k).as_slice()));
            }
            for c in &d.types.texts.configs {
                c.map.iter().enumerate().for_each(|(k, list)| add(c.oid, k, list));
            }
        }
        "pg_ts_dict" => {
            out = start("oid dictname dictnamespace dictowner dicttemplate dictinitoption");
            for (name, oid, language) in tsconfig::dictionaries() {
                let (template, option) = match language.map(tsconfig::language_name) {
                    None => (Template::Simple, None),
                    Some((l, true)) => (Template::Snowball, Some(format!("language = '{l}', stopwords = '{l}'"))),
                    Some((l, false)) => (Template::Snowball, Some(format!("language = '{l}'"))),
                };
                out.push([o(oid), t(name), o(PG_CATALOG_OID), o(ADMIN_OID), o(template.oid()), opt(option)]);
            }
            for x in &d.types.texts.dictionaries {
                let options: Vec<_> = x.options.iter().map(|(n, v)| format!("{} = '{}'", quote_ident(n), v.replace('\'', "''"))).collect();
                let option = (!options.is_empty()).then(|| options.join(", "));
                let owner = d.owner_oid(&Object::text(What::Dictionary, &x.schema, &x.name));
                out.push([o(x.oid), t(&x.name), schema(&x.schema), o(owner), o(x.template.oid()), opt(option)]);
            }
        }
        "pg_ts_template" => {
            out = start("oid tmplname tmplnamespace tmplinit tmpllexize");
            for x in Template::ALL {
                let place = match x.extension() {
                    None => o(PG_CATALOG_OID),
                    Some(name) => match d.extensions.iter().find(|e| e.1.name == name) {
                        Some((_, e)) => schema(&e.schema),
                        None => continue,
                    },
                };
                out.push([o(x.oid()), t(x.name()), place, proc(""), proc("")]);
            }
        }
        "pg_ts_parser" => {
            out = start("oid prsname prsnamespace prsstart prstoken prsend prsheadline prslextype");
            let [a, b, c, d, e] = ["prsd_start", "prsd_nexttoken", "prsd_end", "prsd_headline", "prsd_lextype"].map(proc);
            out.push([o(PARSER), t("default"), o(PG_CATALOG_OID), a, b, c, d, e]);
        }
        "pg_settings" => {
            out = start("name setting category short_desc context vartype source enumvals boot_val reset_val pending_restart");
            for (name, value, changeable) in settings::listed()? {
                let kind = match value.as_str() {
                    "on" | "off" => "bool",
                    v if v.parse::<i64>().is_ok() => "integer",
                    _ => "string",
                };
                let context = if changeable { "user" } else { "internal" };
                out.push([
                    t(name), t(&value), t("Jadeite"), t(""), t(context), t(kind), t("default"), Value::Null, t(&value), t(&value), b(false),
                ]);
            }
        }
        "pg_prepared_statements" => {
            out = start("name statement prepare_time parameter_types result_types from_sql generic_plans custom_plans");
            let types = |list: &[DataType]| Value::Array(Box::new(Array::new(DataType::Reg(RegKind::Type), list.iter().map(|ty| d.reg(RegKind::Type, d.type_oid(*ty))).collect())));
            for (name, s) in super::super::seqmem::current_session().iter().flat_map(|t| crate::cache::lock(&t.prepared).clone()) {
                let uses = s.uses.load(crate::sync::atomic::Ordering::Relaxed) as i64;
                out.push([t(name), t(&s.source), Value::Timestamptz(s.since), types(&s.types), s.results.as_deref().map_or(Value::Null, types), b(true), i8(0), i8(uses)]);
            }
        }
        "pg_cursors" => {
            out = start("name statement is_holdable is_binary is_scrollable creation_time");
            for (name, c) in super::super::cursor::with(|c| Ok(c.all())).unwrap_or_default() {
                out.push([t(name), t(&c.source), b(c.hold), b(c.binary), b(c.scroll != Some(false)), Value::Timestamptz(c.since)]);
            }
        }
        "pg_stat_activity" => {
            out = start("datid datname pid leader_pid usesysid usename application_name backend_start xact_start query_start state_change state query backend_type");
            let who = acting().session;
            let now = Value::Timestamptz(super::super::now());
            let application = settings::current_setting("application_name", true).ok().flatten().unwrap_or_default();
            out.push([
                o(DATABASE_OID), t(super::super::system::CATALOG), i4(std::process::id()), Value::Null, o(d.role_oid(who)), t(d.role_name(who)), t(application), now.clone(),
                now.clone(), now.clone(), now, t("active"), t(""), t("client backend"),
            ]);
        }
        "pg_stat_database" => {
            out = start("datid datname numbackends");
            out.push([o(DATABASE_OID), t(super::super::system::CATALOG), i4(1)]);
            blank_counters(&mut out, columns);
        }
        // liczników nie prowadzimy: zera zamiast braku wierszy, żeby złączenia z `pg_class` nie gubiły tabel
        "pg_stat_all_tables" | "pg_stat_user_tables" | "pg_stat_xact_all_tables" | "pg_stat_xact_user_tables" | "pg_statio_all_tables" | "pg_statio_user_tables" => {
            out = start("relid schemaname relname");
            user_tables().for_each(|(r, _)| out.push([o(r.oid), t(&r.schema), t(&r.name)]));
            blank_counters(&mut out, columns);
        }
        "pg_stat_all_indexes" | "pg_stat_user_indexes" | "pg_statio_all_indexes" | "pg_statio_user_indexes" => {
            out = start("relid indexrelid schemaname relname indexrelname");
            for (r, table, _) in indexes().filter(|(_, t, _)| t.scheme.is_none()) {
                out.push([o(d.relation_oid(&table.schema, &table.name)), o(r.oid), t(&table.schema), t(&table.name), t(&r.name)]);
            }
            blank_counters(&mut out, columns);
        }
        "pg_statio_all_sequences" | "pg_statio_user_sequences" => {
            out = start("relid schemaname relname");
            d.sequences.iter().for_each(|s| out.push([o(d.relation_oid(&s.schema, &s.name)), t(&s.schema), t(&s.name)]));
            blank_counters(&mut out, columns);
        }
        "pg_timezone_names" => {
            out = start("name abbrev utc_offset is_dst");
            for (name, abbreviation, offset, summer) in super::super::zone::listed(super::super::now()) {
                out.push([t(name), t(abbreviation), Value::Interval(super::super::interval::Interval::new(0, 0, offset * 1_000_000)), b(summer)]);
            }
        }
        _ => out = start(""),
    }
    Ok(out.rows)
}

const PLPGSQL: u32 = 13_674;
/// Liczniki statystyk (`bigint`, `double precision`) mają zero zamiast NULL.
fn blank_counters(out: &mut Out, columns: &[Column]) {
    for row in &mut out.rows {
        for (v, c) in row.iter_mut().zip(columns).filter(|(v, _)| v.is_null()) {
            match c.ty {
                DataType::BigInt => *v = i8(0),
                DataType::Double => *v = Value::Double(0.0),
                _ => {}
            }
        }
    }
}

/// Wartość domyślna kolumny widoku.
fn view_default(d: &Dump, r: Rel, n: usize) -> Option<&str> {
    let Rel::View(i) = r else { return None };
    d.views[i].defaults.get(n)?.as_ref().map(|(_, text)| text.as_str())
}

fn default_oid(r: &Relation, column: usize) -> u32 {
    hashed(&["default", &r.schema, &r.name, &column.to_string()])
}

/// Typ sekwencji wynika z jej granic (`AS integer` nie jest zapisane osobno).
pub fn sequence_type(s: &Sequence) -> u32 {
    let within = |n: i64| s.options.max <= n && s.options.min >= -n - 1;
    match () {
        _ if within(i16::MAX.into()) && (s.options.max == i16::MAX.into() || s.options.min == i16::MIN.into()) => 21,
        _ if within(i32::MAX.into()) && (s.options.max == i32::MAX.into() || s.options.min == i32::MIN.into()) => 23,
        _ => 20,
    }
}

fn role_settings(r: &roles::Role) -> Value {
    if r.settings.is_empty() {
        return Value::Null;
    }
    texts(r.settings.iter().map(|(n, v)| format!("{n}={}", v.join(", "))).collect())
}

/// Rzutowania między typami wbudowanymi: `i` niejawne, `a` przy przypisaniu, `e` tylko jawne.
fn casts() -> &'static [(DataType, DataType, char)] {
    static LIST: OnceLock<Vec<(DataType, DataType, char)>> = OnceLock::new();
    LIST.get_or_init(|| {
        let all: Vec<DataType> = types::BUILTIN.iter().filter(|x| x.5 == 'b').filter_map(|x| builtin_type(x.2)).collect();
        let mut out = Vec::new();
        for &from in &all {
            for &to in all.iter().filter(|t| **t != from) {
                // zamianę na tekst i z tekstu PostgreSQL robi bez wpisu w `pg_cast`
                let text = (from.is_string() || to.is_string()) && !(from.is_string() && to.is_string());
                if text || !can_cast(from, to, true) {
                    continue;
                }
                let context = match () {
                    _ if super::super::routine::implicit(from, to) => 'i',
                    _ if can_cast(from, to, false) => 'a',
                    _ => 'e',
                };
                out.push((from, to, context));
            }
        }
        out
    })
}
