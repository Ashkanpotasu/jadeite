//! `pg_catalog` (0.13.0, 25c): katalog systemowy PostgreSQL, tylko do odczytu, liczony z naszego. Czytają go narzędzia (psql, DBeaver) i biblioteki
//! pisane dla PostgreSQL.
//!
//! - [`Dump`]: spis wszystkich obiektów bazy z ich numerami (`oid`), ważny dla jednej wersji schematu i ścieżki;
//! - `columns`, `rows`: tabele `pg_class`, `pg_attribute`... i ich wiersze;
//! - `defs`: teksty z `pg_get_indexdef`, `pg_get_constraintdef` i podobnych;
//! - `func`: funkcje i rzutowania, które potrzebują spisu.
//!
//! Numery leżą w opisach obiektów (`Table::oid` i podobne), więc zostają po zmianie nazwy. Tylko to, czego użytkownik nie nazywa albo co jest wbudowane
//! (role, typy wektorów, ograniczenia NOT NULL), ma numer wyliczony ze skrótu.

pub mod columns;
mod defs;
mod func;
pub mod operators;
mod procs;
mod rows;
mod types;

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use super::tsobject::{self, What};
use super::range::RangeKind;
use super::ast::{ObjectName, TypeName, Volatility};
use super::catalog::{self, FIRST_OID, Index, Sequence, Table, Types, View};
use super::collation::CollationDef;
use super::operator::Operator;
use super::extension::Extension;
use super::oid::{Reg, RegKind};
use super::parser::{self, quote_ident_strict as quote_ident};
use super::privileges::{AccessMap, Object};
use super::roles::Roles;
use super::routine::Function;
use super::temp;
use super::types::{DataType, Value};
use super::collation;
use crate::error::{Result, sql_err};
use crate::pager::PageRead;
use crate::sync::{Arc, OnceLock, Weak};

pub use columns::is_catalog;
pub use func::{PgCall, bind, bind_reg, column_of, database_name, handles, in_information_schema, is_set, name_of, set, table_oid};
pub use rows::view;

pub const PG_CATALOG: &str = "pg_catalog";
const INFORMATION: &str = "information_schema";
/// Numery, które PostgreSQL ma na stałe.
const PG_CATALOG_OID: u32 = 11;
/// Administrator (u nas rola 0).
const ADMIN_OID: u32 = 10;
pub const DATABASE_OID: u32 = 5;

/// Sortowania wbudowane pokazywane w katalogu i ich numery (0 = według nazwy).
pub const COLLATIONS: &[(&str, u32)] = &[
    ("default", 100), ("C", 950), ("POSIX", 951), ("C.UTF-8", 0), ("ucs_basic", 962), ("unicode", 963), ("pg_c_utf8", 811), ("pg_unicode_fast", 6411),
    ("und-x-icu", 0), ("en-x-icu", 0), ("pl-x-icu", 0), ("de-x-icu", 0), ("fr-x-icu", 0), ("es-x-icu", 0), ("sv-x-icu", 0),
];

/// Katalog, do którego należy numer. Numery są jednoznaczne w obrębie katalogu, jak w PostgreSQL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Class {
    Namespace,
    Relation,
    Type,
    Proc,
    Constraint,
    Trigger,
    Policy,
    Role,
    Collation,
    Operator,
    TextConfig,
    TextDictionary,
    Extension,
}

/// Co stoi za wierszem `pg_class`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rel {
    /// Tabela albo widok zmaterializowany.
    Table(usize),
    /// Indeks klucza głównego tabeli.
    Key(usize),
    Index(usize, usize),
    View(usize),
    Sequence(usize),
    Composite(usize),
    /// Tabela albo widok z `pg_catalog`.
    System(usize),
    /// Widok z `information_schema`.
    Information(usize),
}

#[derive(Debug, Clone)]
pub struct Relation {
    pub oid: u32,
    pub schema: String,
    pub name: String,
    pub is: Rel,
}

/// Wiersz `pg_type`.
#[derive(Debug, Clone)]
pub struct TypeRow {
    pub oid: u32,
    pub schema: String,
    pub name: String,
    /// Rodzaj: `b` zwykły, `c` wiersz, `d` domena, `e` ENUM, `p` pseudotyp, `r` zakres, `m` wielozakres.
    pub kind: char,
    pub category: char,
    pub preferred: bool,
    pub len: i16,
    pub by_value: bool,
    pub align: char,
    pub storage: char,
    pub element: u32,
    pub array: u32,
    pub relation: u32,
    pub input: String,
    /// Nasz typ; `None` = typ, który istnieje tylko z nazwy (`name`, `internal`) albo wiersz tabeli.
    pub ty: Option<DataType>,
}

/// Ograniczenie z `pg_constraint`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rule {
    Key(usize),
    Index(usize, usize),
    Foreign(usize, usize),
    Check(usize, usize),
    NotNull(usize, usize),
    Domain(usize, usize),
    DomainNotNull(usize),
    /// `CONSTRAINT TRIGGER`: miejsce na liście wyzwalaczy.
    Trigger(usize),
}

#[derive(Debug, Clone)]
pub struct Constraint {
    pub oid: u32,
    pub name: String,
    pub is: Rule,
}

/// Funkcja z `pg_proc`.
#[derive(Debug, Clone)]
pub struct Proc {
    pub oid: u32,
    pub schema: Cow<'static, str>,
    pub name: Cow<'static, str>,
    /// Numery typów argumentów wejściowych i wyniku.
    pub args: Vec<u32>,
    pub result: u32,
    /// `f` funkcja, `p` procedura, `a` agregat, `w` funkcja okna.
    pub kind: char,
    /// `i`, `s` albo `v`.
    pub volatility: char,
    pub strict: bool,
    pub set: bool,
    /// Miejsce w [`Dump::functions`]; `None` = wbudowana.
    pub own: Option<usize>,
}

/// Funkcje wbudowane, w kolejności nazw.
fn builtins() -> &'static [Proc] {
    static LIST: OnceLock<Vec<Proc>> = OnceLock::new();
    LIST.get_or_init(|| {
        let mut types = HashMap::new();
        for t in types::BUILTIN {
            types.insert(t.2.to_string(), t.0);
            types.insert(format!("_{}", t.2), t.1);
        }
        let ty = |n: &str| types.get(n).copied().unwrap_or(0);
        let read = |line: &'static str| {
            let mut w = line.split(' ');
            let (oid, name, result, args, flags) = (w.next()?.parse().ok()?, w.next()?, w.next()?, w.next()?, w.next()?);
            let flag = |i: usize| flags.chars().nth(i).unwrap_or('f');
            let args = args.split(',').filter(|a| *a != "-").map(ty).collect();
            Some(Proc {
                oid, schema: Cow::Borrowed(PG_CATALOG), name: Cow::Borrowed(name), args, result: ty(result),
                kind: flag(0), volatility: flag(1), strict: flag(2) == 't', set: flag(3) == 't', own: None,
            })
        };
        procs::PROCS.lines().filter_map(read).collect()
    })
}

/// Wyzwalacz albo polityka: numer, miejsce tabeli (albo widoku) i miejsce na jej liście.
#[derive(Debug, Clone, Copy)]
pub struct Part {
    pub oid: u32,
    /// Prawda, gdy `owner` to miejsce w [`Dump::views`].
    pub view: bool,
    pub owner: usize,
    pub at: usize,
}

/// Obiekty bazy ponumerowane jak w PostgreSQL.
#[derive(Debug, Default)]
pub struct Dump {
    /// Istniejące schematy ze ścieżki, razem z `pg_catalog` i tymczasowym.
    pub path: Vec<String>,
    pub roles: Arc<Roles>,
    pub access: Arc<AccessMap>,
    pub schemas: Vec<(u32, String, catalog::Comment)>,
    pub tables: Vec<Table>,
    pub views: Vec<View>,
    pub policies: Vec<View>,
    pub sequences: Vec<Sequence>,
    pub functions: Vec<Function>,
    /// Operatory użytkownika z numerami.
    pub operators: Vec<(u32, Operator)>,
    /// Włączone rozszerzenia z numerami.
    pub extensions: Vec<(u32, Extension)>,
    pub types: Types,
    pub collations: Vec<CollationDef>,
    pub relations: Vec<Relation>,
    pub type_rows: Vec<TypeRow>,
    pub constraints: Vec<Constraint>,
    pub triggers: Vec<Part>,
    pub policy_rows: Vec<Part>,
    own_procs: Vec<Proc>,
    numbers: HashMap<(Class, String), u32>,
    relation_at: HashMap<u32, usize>,
    type_at: HashMap<u32, usize>,
}

/// Zbiera numery i nadaje te, których nie ma w pliku: skrót nazwy, a gdy zajęty, następny wolny.
#[derive(Default)]
struct Numbers {
    given: HashMap<(Class, String), u32>,
    taken: HashSet<(Class, u32)>,
}

impl Numbers {
    fn give(&mut self, class: Class, key: String) -> u32 {
        // `information_schema` ma w PostgreSQL numery poniżej 16384, a po tym narzędzia odróżniają obiekty użytkownika
        let own = matches!(class, Class::Namespace | Class::Relation | Class::Type) && key.split('\0').next() == Some(INFORMATION);
        let oid = catalog::oid_of_name(&[&key]);
        self.own(class, key, if own { 13_000 + oid % 3_000 } else { oid })
    }

    /// Numer obiektu z pliku. W starszych plikach pochodzi z nazwy, więc może się (bardzo rzadko) powtórzyć: wtedy następny wolny.
    fn own(&mut self, class: Class, key: String, mut oid: u32) -> u32 {
        while !self.taken.insert((class, oid)) {
            oid += 1;
        }
        // typ i indeks mogą mieć u nas tę samą nazwę: znajduje ją pierwszy
        self.given.entry((class, key)).or_insert(oid);
        oid
    }

    fn fixed(&mut self, class: Class, key: String, oid: u32) -> u32 {
        self.given.insert((class, key), oid);
        oid
    }
}

/// Klucz obiektu ze schematu (`\0` nie może wystąpić w nazwie).
fn key(schema: &str, name: &str) -> String {
    format!("{schema}\0{name}")
}

impl Dump {
    pub fn load(p: &mut dyn PageRead, path: Vec<String>, search_path: &[String], known: super::privileges::Known) -> Result<Dump> {
        let mut n = Numbers::default();
        let mut d = Dump { path, roles: known.0, access: known.1, ..Dump::default() };
        let seen = |s: &str| temp::visible(s, search_path);
        n.fixed(Class::Namespace, PG_CATALOG.into(), PG_CATALOG_OID);
        d.schemas.push((PG_CATALOG_OID, PG_CATALOG.into(), Some("system catalog schema".into())));
        d.schemas.push((n.give(Class::Namespace, INFORMATION.into()), INFORMATION.into(), None));
        for s in catalog::load_schemas(&mut *p)?.into_iter().filter(|s| seen(s)) {
            let (oid, comment) = catalog::schema_info(&mut *p, &s)?;
            let oid = n.own(Class::Namespace, s.clone(), oid);
            d.schemas.push((oid, s, comment));
        }
        d.tables = catalog::load_all(&mut *p)?;
        d.tables.retain(|t| seen(&t.schema));
        d.views = catalog::load_all_views(&mut *p)?;
        d.views.retain(|v| seen(&v.schema));
        d.sequences = catalog::load_sequences(&mut *p)?;
        d.sequences.retain(|s| seen(&s.schema));
        d.policies = catalog::load_all_policies(&mut *p)?;
        d.functions = catalog::load_all_functions(&mut *p)?;
        d.types = catalog::load_all_types(&mut *p)?;
        d.collations = catalog::load_all_collations(&mut *p)?;
        for r in &d.roles.list {
            if r.id == super::roles::ADMIN { n.fixed(Class::Role, r.id.to_string(), ADMIN_OID) } else { n.give(Class::Role, r.id.to_string()) };
        }
        for (name, oid) in COLLATIONS {
            let key = key(PG_CATALOG, name);
            if *oid == 0 { n.give(Class::Collation, key) } else { n.fixed(Class::Collation, key, *oid) };
        }
        for c in &d.collations {
            n.own(Class::Collation, key(&c.schema, &c.name), c.oid);
        }
        for o in super::operator::load(&mut *p)? {
            d.operators.push((n.own(Class::Operator, key(&o.schema, &o.signature()), o.oid), o));
        }
        for e in super::extension::load(&mut *p)? {
            d.extensions.push((n.own(Class::Extension, e.name.clone(), e.oid), e));
        }
        for (class, what) in [(Class::TextConfig, What::Configuration), (Class::TextDictionary, What::Dictionary)] {
            for (s, name, oid) in d.types.texts.list(what) {
                n.own(class, key(s, name), oid);
            }
        }
        d.number_relations(&mut n);
        d.number_types(&mut n);
        d.number_rules(&mut n);
        d.number_procs(&mut n);
        d.numbers = n.given;
        d.relation_at = d.relations.iter().enumerate().map(|(i, r)| (r.oid, i)).collect();
        d.type_at = d.type_rows.iter().enumerate().map(|(i, r)| (r.oid, i)).collect();
        d.type_procs();
        Ok(d)
    }

    fn number_relations(&mut self, n: &mut Numbers) {
        let mut out = Vec::new();
        let mut add = |schema: &str, name: &str, is: Rel, oid: u32| {
            let key = key(schema, name);
            let oid = if oid == 0 { n.give(Class::Relation, key) } else { n.own(Class::Relation, key, oid) };
            out.push(Relation { oid, schema: schema.into(), name: name.into(), is });
        };
        for (i, c) in columns::CATALOGS.iter().enumerate() {
            add(PG_CATALOG, c.name, Rel::System(i), c.oid);
        }
        for (i, name) in super::system::NAMES.iter().enumerate() {
            add(INFORMATION, name, Rel::Information(i), 0);
        }
        for (i, t) in self.tables.iter().enumerate() {
            add(&t.schema, &t.name, Rel::Table(i), t.oid);
            if !t.primary_key.is_empty() {
                add(&t.schema, &t.pk_name, Rel::Key(i), t.pk_oids[0]);
            }
            for (j, ix) in t.indexes.iter().enumerate() {
                add(&t.schema, &ix.name, Rel::Index(i, j), ix.oid);
            }
        }
        // widok zmaterializowany jest już na liście jako tabela
        for (i, v) in self.views.iter().enumerate().filter(|(_, v)| !v.materialized) {
            add(&v.schema, &v.name, Rel::View(i), v.oid);
        }
        for (i, s) in self.sequences.iter().enumerate() {
            add(&s.schema, &s.name, Rel::Sequence(i), s.oid);
        }
        for (i, c) in self.types.composites.iter().enumerate() {
            add(&c.schema, &c.name, Rel::Composite(i), c.oid);
        }
        self.relations = out;
    }

    fn number_types(&mut self, n: &mut Numbers) {
        let mut out: Vec<TypeRow> = Vec::new();
        let by_name: HashMap<&str, u32> = types::BUILTIN.iter().map(|t| (t.2, t.0)).collect();
        for &(oid, array, name, len, by_value, kind, category, preferred, align, storage, element, input) in types::BUILTIN {
            n.fixed(Class::Type, key(PG_CATALOG, name), oid);
            let ty = builtin_type(name);
            let row = TypeRow {
                oid, schema: PG_CATALOG.into(), name: name.into(), kind, category, preferred, len, by_value, align, storage,
                element: by_name.get(element).copied().unwrap_or(0), array, relation: 0, input: input.into(), ty,
            };
            if array != 0 {
                n.fixed(Class::Type, key(PG_CATALOG, &format!("_{name}")), array);
                out.push(row.array_row());
            }
            out.push(row);
        }
        let vectors = self.vector_schema();
        for name in types::VECTORS {
            let ty = match name {
                "vector" => DataType::Vector(None),
                "halfvec" => DataType::HalfVec(None),
                _ => DataType::SparseVec(None),
            };
            // bez schematu w skrócie: po `DROP SCHEMA public` te typy są gdzie indziej, ale to nadal te same
            out.extend(TypeRow::new(n, vectors, name, ('b', 'U'), Some(ty), catalog::oid_of_name(&[name])).pair());
        }
        for e in &self.types.enums {
            let row = TypeRow::new(n, &e.schema, &e.name, ('e', 'E'), Some(DataType::Enum(e.id)), e.oid);
            out.extend(TypeRow { len: 4, by_value: true, align: 'i', storage: 'p', input: "enum_in".into(), ..row }.pair());
        }
        for r in &self.relations {
            let Rel::Composite(i) = r.is else { continue };
            let row = TypeRow::new(n, &r.schema, &r.name, ('c', 'C'), Some(DataType::Composite(self.types.composites[i].id)), r.oid);
            out.extend(TypeRow { relation: r.oid, align: 'd', input: "record_in".into(), ..row }.pair());
        }
        for r in &self.types.ranges {
            for (multi, kind, oid) in [(false, 'r', r.oid), (true, 'm', r.multi_oid)] {
                let row = TypeRow::new(n, r.schema_of(multi), r.name_of(multi), (kind, 'R'), Some(r.data_type(multi)), oid);
                let base = out.iter().find(|t| t.ty == Some(r.subtype)).map_or('i', |t| if t.align == 'd' { 'd' } else { 'i' });
                let input = if multi { "multirange_in" } else { "range_in" };
                out.extend(TypeRow { input: input.into(), align: base, ..row }.pair());
            }
        }
        for b in &self.types.bases {
            let row = TypeRow::new(n, &b.schema, b.kind.name(), ('b', b.kind.category()), Some(DataType::Base(b.kind)), b.oid);
            out.extend(TypeRow { input: b.kind.input().into(), ..row }.pair());
        }
        // domena bierze cechy typu, na którym stoi
        for d in &self.types.domains {
            let base = out.iter().find(|t| t.ty.is_some_and(|t| t == d.root_type.general())).cloned();
            let row = TypeRow::new(n, &d.schema, &d.name, ('d', base.as_ref().map_or('U', |b| b.category)), Some(DataType::Domain(d.id)), d.oid);
            let row = match base {
                Some(b) => TypeRow { len: b.len, by_value: b.by_value, align: b.align, storage: b.storage, ..row },
                None => row,
            };
            out.extend(TypeRow { input: "domain_in".into(), ..row }.pair());
        }
        // typy wierszy na końcu, żeby nie zasłoniły typu o tej samej nazwie
        for r in self.relations.iter().filter(|r| matches!(r.is, Rel::Table(_) | Rel::View(_))) {
            let row = TypeRow::new(n, &r.schema, &r.name, ('c', 'C'), None, r.oid);
            out.extend(TypeRow { relation: r.oid, align: 'd', input: "record_in".into(), ..row }.pair());
        }
        self.type_rows = out;
    }

    fn number_rules(&mut self, n: &mut Numbers) {
        let mut out = Vec::new();
        let mut add = |oid: u32, name: &str, is: Rule| {
            out.push(Constraint { oid: n.own(Class::Constraint, format!("{oid}"), oid), name: name.into(), is });
        };
        // NOT NULL nie ma u nas nazwy ani wpisu w opisie
        let unnamed = |owner: u32, column: &str| catalog::oid_of_name(&[&owner.to_string(), column]);
        for (i, t) in self.tables.iter().enumerate().filter(|(_, t)| t.materialized.is_none()) {
            if !t.primary_key.is_empty() {
                add(t.pk_oids[1], &t.pk_name, Rule::Key(i));
            }
            for (j, ix) in t.indexes.iter().enumerate().filter(|(_, ix)| ix.constraint) {
                add(ix.constraint_oid, &ix.name, Rule::Index(i, j));
            }
            for (j, f) in t.foreign.iter().enumerate() {
                add(f.oid, &f.name, Rule::Foreign(i, j));
            }
            for (j, c) in t.checks.iter().enumerate() {
                add(c.oid, &c.name, Rule::Check(i, j));
            }
            for (j, c) in t.columns.iter().enumerate().filter(|(j, c)| c.not_null || t.primary_key.contains(j)) {
                add(unnamed(t.oid, &c.name), &format!("{}_{}_not_null", t.name, c.name), Rule::NotNull(i, j));
            }
        }
        for (i, d) in self.types.domains.iter().enumerate() {
            for (j, c) in d.checks.iter().enumerate() {
                add(c.oid, &c.name, Rule::Domain(i, j));
            }
            if d.not_null {
                add(unnamed(d.oid, ""), &format!("{}_not_null", d.name), Rule::DomainNotNull(i));
            }
        }
        self.constraints = out;
        let tables = self.tables.iter().enumerate().map(|(i, t)| (false, i, &t.schema, &t.name, &t.triggers));
        let views = self.views.iter().enumerate().map(|(i, v)| (true, i, &v.schema, &v.name, &v.triggers));
        for (view, owner, schema, name, list) in tables.chain(views) {
            for (at, tr) in list.iter().enumerate() {
                if tr.constraint {
                    let oid = n.own(Class::Constraint, format!("{}", tr.constraint_oid), tr.constraint_oid);
                    self.constraints.push(Constraint { oid, name: tr.name.clone(), is: Rule::Trigger(self.triggers.len()) });
                }
                self.triggers.push(Part { oid: n.own(Class::Trigger, format!("{schema}\0{name}\0{}", tr.name), tr.oid), view, owner, at });
            }
        }
        for (at, p) in self.policies.iter().enumerate() {
            let Some(name) = catalog::PolicyName::of(&p.schema, &p.name) else { continue };
            let Some(owner) = self.tables.iter().position(|t| t.same_as(name.schema, name.table)) else { continue };
            self.policy_rows.push(Part { oid: n.own(Class::Policy, p.name.clone(), p.oid), view: false, owner, at });
        }
    }

    fn number_procs(&mut self, n: &mut Numbers) {
        n.taken.extend(builtins().iter().map(|p| (Class::Proc, p.oid)));
        let mut out = Vec::new();
        for (i, f) in self.functions.iter().enumerate() {
            let kind = if f.is_procedure() { 'p' } else if f.is_aggregate() { 'a' } else { 'f' };
            let volatility = match f.volatility {
                _ if kind == 'a' => 'i',
                Volatility::Immutable => 'i',
                Volatility::Stable => 's',
                Volatility::Volatile => 'v',
            };
            out.push(Proc {
                oid: n.own(Class::Proc, key(&f.schema, &f.signature()), f.oid), schema: f.schema.clone().into(), name: f.name().to_string().into(),
                args: Vec::new(), result: 0, kind, volatility, strict: f.strict, set: f.set, own: Some(i),
            });
        }
        self.own_procs = out;
    }

    /// Typy funkcji użytkownika: dopiero, gdy wszystkie numery są znane.
    fn type_procs(&mut self) {
        let mut list = std::mem::take(&mut self.own_procs);
        for p in &mut list {
            let Some(f) = p.own.map(|i| &self.functions[i]) else { continue };
            p.args = f.types().map(|t| self.type_oid(t)).collect();
            p.result = self.result_oid(f);
        }
        self.own_procs = list;
    }

    pub fn procs(&self) -> impl Iterator<Item = &Proc> {
        builtins().iter().chain(&self.own_procs)
    }

    // ------------------------------------------------------------ szukanie

    /// Numer według klucza; 0 = nie ma takiego obiektu.
    fn number(&self, class: Class, key: String) -> u32 {
        self.numbers.get(&(class, key)).copied().unwrap_or(0)
    }

    /// Typy wektorów są tam, gdzie zakłada je pgvector, ale schemat `public` można usunąć.
    fn vector_schema(&self) -> &'static str {
        if self.schemas.iter().any(|s| s.1 == catalog::DEFAULT_SCHEMA) { catalog::DEFAULT_SCHEMA } else { PG_CATALOG }
    }

    pub fn schema_oid(&self, name: &str) -> u32 {
        self.number(Class::Namespace, name.into())
    }

    pub fn relation_oid(&self, schema: &str, name: &str) -> u32 {
        self.number(Class::Relation, key(schema, name))
    }

    pub fn role_oid(&self, id: u32) -> u32 {
        self.number(Class::Role, id.to_string())
    }

    pub fn owner_oid(&self, o: &Object) -> u32 {
        self.role_oid(self.access.owner(o))
    }

    pub fn collation_oid(&self, schema: Option<&str>, name: &str) -> u32 {
        let schema = schema.unwrap_or(if collation::is_builtin(name) { PG_CATALOG } else { catalog::DEFAULT_SCHEMA });
        self.number(Class::Collation, key(schema, name))
    }

    pub fn relation(&self, oid: u32) -> Option<&Relation> {
        self.relation_at.get(&oid).map(|i| &self.relations[*i])
    }

    pub fn type_row(&self, oid: u32) -> Option<&TypeRow> {
        self.type_at.get(&oid).map(|i| &self.type_rows[*i])
    }

    pub fn proc(&self, oid: u32) -> Option<&Proc> {
        self.procs().find(|p| p.oid == oid)
    }

    pub fn proc_of(&self, schema: &str, name: &str) -> u32 {
        self.procs().find(|p| p.schema == schema && p.name == name).map_or(0, |p| p.oid)
    }

    /// Numer typu; parametry (`varchar(10)`) są osobno, w [`typmod`].
    pub fn type_oid(&self, ty: DataType) -> u32 {
        let array = ty.element().is_some();
        let own = |schema: &str, name: &str| self.number(Class::Type, key(schema, &if array { format!("_{name}") } else { name.to_string() }));
        let t = &self.types;
        match ty.element().unwrap_or(ty) {
            DataType::Enum(id) => t.enums.iter().find(|e| e.id == id).map_or(0, |e| own(&e.schema, &e.name)),
            DataType::Domain(id) => t.domains.iter().find(|e| e.id == id).map_or(0, |e| own(&e.schema, &e.name)),
            DataType::Composite(id) => t.composites.iter().find(|e| e.id == id).map_or(0, |e| own(&e.schema, &e.name)),
            DataType::Range(RangeKind::User(id)) | DataType::Multirange(RangeKind::User(id)) => {
                let multi = matches!(ty.element().unwrap_or(ty), DataType::Multirange(_));
                t.ranges.iter().find(|r| r.id == id).map_or(0, |r| own(r.schema_of(multi), r.name_of(multi)))
            }
            DataType::Base(k) => t.bases.iter().find(|b| b.kind == k).map_or(0, |b| own(&b.schema, k.name())),
            e => own(if e.is_vector() { self.vector_schema() } else { PG_CATALOG }, e.udt_name()),
        }
    }

    /// Typ wiersza tabeli albo widoku.
    pub fn row_type_oid(&self, schema: &str, name: &str) -> u32 {
        self.number(Class::Type, key(schema, name))
    }

    /// Czy nazwa bez schematu znajdzie ten obiekt? `name` = czy w schemacie jest coś, co mogłoby go zasłonić.
    fn is_first(&self, schema: &str, named: impl Fn(&str) -> bool) -> bool {
        self.path.iter().find(|s| *s == schema || named(s)).is_some_and(|s| s == schema)
    }

    pub fn relation_visible(&self, r: &Relation) -> bool {
        self.is_first(&r.schema, |s| self.relation_oid(s, &r.name) != 0)
    }

    pub fn type_visible(&self, t: &TypeRow) -> bool {
        self.is_first(&t.schema, |s| self.number(Class::Type, key(s, &t.name)) != 0)
    }

    pub fn proc_visible(&self, p: &Proc) -> bool {
        self.is_first(&p.schema, |s| self.procs().any(|q| q.schema == *s && q.name == p.name && q.args == p.args))
    }

    /// Szuka nazwy na ścieżce albo w podanym schemacie.
    fn find(&self, name: &ObjectName, get: impl Fn(&str) -> u32) -> Result<u32> {
        match temp::real(name.schema_str(), &self.path) {
            Some(s) if self.schema_oid(s) == 0 => Err(sql_err("3F000", format!("schema \"{s}\" does not exist"))),
            Some(s) => Ok(get(s)),
            None => Ok(self.path.iter().map(|s| get(s)).find(|n| *n != 0).unwrap_or(0)),
        }
    }

    // ------------------------------------------------------------ `reg*`

    /// Numer obiektu o tej nazwie; brak obiektu to błąd jak w PostgreSQL.
    pub fn parse(&self, kind: RegKind, text: &str) -> Result<u32> {
        let text = text.trim();
        if text == "-" {
            return Ok(0);
        }
        if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
            return text.parse().map_err(|_| sql_err("22003", format!("value \"{text}\" is out of range for type oid")));
        }
        let missing = |what: &str, code: &'static str| Err(sql_err(code, format!("{what} \"{text}\" does not exist")));
        // rola, schemat: sama nazwa, bez schematu
        let single = || {
            let n = parser::parse_name(text)?;
            if n.schema.is_some() { Err(sql_err("42602", "invalid name syntax")) } else { Ok(n.name.text) }
        };
        let oid = match kind {
            // zwykle nie trafiają tutaj: nie potrzebują spisu
            RegKind::Config | RegKind::Dictionary => return Err(sql_err("XX000", "text search objects are not in the catalog dump")),
            RegKind::Namespace => match self.schema_oid(&single()?) {
                0 => return missing("schema", "3F000"),
                n => n,
            },
            RegKind::Role => match self.roles.by_name(&single()?) {
                None => return missing("role", "42704"),
                Some(r) => self.role_oid(r.id),
            },
            RegKind::Class => {
                let n = parser::parse_name(text)?;
                match self.find(&n, |s| self.relation_oid(s, &n.name.text))? {
                    0 => return missing("relation", "42P01"),
                    n => n,
                }
            }
            RegKind::Collation => {
                let n = parser::parse_name(text)?;
                match self.find(&n, |s| self.number(Class::Collation, key(s, &n.name.text)))? {
                    0 => return Err(sql_err("42704", format!("collation \"{text}\" for encoding \"UTF8\" does not exist"))),
                    n => n,
                }
            }
            RegKind::Type => self.parse_type(text)?.0,
            RegKind::Proc => {
                let n = parser::parse_name(text)?;
                let found = self.overloads(&n)?;
                match found[..] {
                    [] => return missing("function", "42883"),
                    [one] => one,
                    _ => return Err(sql_err("42725", format!("more than one function named \"{text}\""))),
                }
            }
            RegKind::Procedure => {
                let f = parser::parse_signature(text)?;
                let Some(args) = &f.args else { return Err(sql_err("22P02", "expected a left parenthesis")) };
                let args = args.iter().map(|a| self.named_type(a).map(|(oid, _)| oid)).collect::<Result<Vec<_>>>()?;
                let same = |p: &&u32| self.proc(**p).is_some_and(|p| p.args == args);
                match self.overloads(&f.name)?.iter().find(same) {
                    Some(n) => *n,
                    None => return missing("function", "42883"),
                }
            }
        };
        Ok(oid)
    }

    /// Funkcje o tej nazwie w pierwszym schemacie, który ją ma, i w dalszych, jeśli mają inne argumenty.
    fn overloads(&self, name: &ObjectName) -> Result<Vec<u32>> {
        let mut out: Vec<&Proc> = Vec::new();
        // nieznany schemat to błąd, a nie brak funkcji
        self.find(name, |_| 0)?;
        let schemas = match temp::real(name.schema_str(), &self.path) {
            Some(s) => vec![s.to_string()],
            None => self.path.clone(),
        };
        for s in &schemas {
            for p in self.procs().filter(|p| p.schema == *s && p.name == name.name.text.as_str()) {
                if !out.iter().any(|q| q.args == p.args) {
                    out.push(p);
                }
            }
        }
        Ok(out.iter().map(|p| p.oid).collect())
    }

    /// Typ zapisany tekstem: numer i parametr.
    pub fn parse_type(&self, text: &str) -> Result<(u32, i32)> {
        // `int4`, `name`, `_text`: nazwa z `pg_type`
        if let Ok(n) = parser::parse_name(text)
            && let oid = self.find(&n, |s| self.number(Class::Type, key(s, &n.name.text)))?
            && oid != 0
        {
            return Ok((oid, -1));
        }
        match parser::parse_type(text) {
            Ok(t) => self.named_type(&t),
            // tablica typu, który znamy tylko z nazwy (`xid8[]`)
            Err(e) => {
                let base = text.trim_end().trim_end_matches("[]");
                let found = parser::parse_name(base).ok().filter(|_| base.len() < text.trim_end().len()).map(|n| self.find(&n, |s| self.number(Class::Type, key(s, &n.name.text))));
                match found.transpose()?.and_then(|oid| self.type_row(oid)).map(|t| t.array) {
                    Some(array) if array != 0 => Ok((array, -1)),
                    _ => Err(e),
                }
            }
        }
    }

    fn named_type(&self, t: &TypeName) -> Result<(u32, i32)> {
        match t {
            TypeName::Builtin(t) => Ok((self.type_oid(*t), typmod(*t))),
            TypeName::Custom { name, array } => {
                let text = if *array { format!("_{}", name.name.text) } else { name.name.text.clone() };
                match self.find(name, |s| self.number(Class::Type, key(s, &text)))? {
                    0 => TypeName::geometric(name, *array).map(|t| (self.type_oid(t), -1)).ok_or_else(|| crate::error::unknown_type(name)),
                    n => Ok((n, -1)),
                }
            }
        }
    }

    /// Nazwa ze schematem, gdy bez niego znalazłoby się co innego.
    pub fn qualified(&self, visible: bool, schema: &str, name: &str) -> String {
        if visible { quote_ident(name) } else { format!("{}.{}", quote_ident(schema), quote_ident(name)) }
    }

    /// Jak PostgreSQL pokazuje wartość `reg*`: nazwa obiektu albo sam numer, gdy go nie ma.
    pub fn shown(&self, kind: RegKind, oid: u32) -> String {
        if oid == 0 {
            return "-".into();
        }
        let found = match kind {
            RegKind::Config | RegKind::Dictionary => None,
            RegKind::Class => self.relation(oid).map(|r| self.qualified(self.relation_visible(r), &r.schema, &r.name)),
            RegKind::Type => self.type_row(oid).map(|_| self.format_type(oid, None)),
            RegKind::Proc => self.proc(oid).map(|p| {
                let name = parser::parse_name(&quote_ident(&p.name)).and_then(|n| self.overloads(&n)).unwrap_or_default();
                self.qualified(name == [oid], &p.schema, &p.name)
            }),
            RegKind::Procedure => self.proc(oid).map(|p| {
                let args: Vec<_> = p.args.iter().map(|t| self.format_type(*t, None)).collect();
                format!("{}({})", self.qualified(self.proc_visible(p), &p.schema, &p.name), args.join(","))
            }),
            RegKind::Namespace => self.schemas.iter().find(|s| s.0 == oid).map(|s| quote_ident(&s.1)),
            RegKind::Role => self.roles.list.iter().find(|r| self.role_oid(r.id) == oid).map(|r| quote_ident(&r.name)),
            RegKind::Collation => self.collation_name(oid).map(|(s, n)| {
                let visible = self.is_first(&s, |x| self.number(Class::Collation, key(x, &n)) != 0);
                self.qualified(visible, &s, &n)
            }),
        };
        found.unwrap_or_else(|| oid.to_string())
    }

    /// Schemat i nazwa sortowania.
    pub fn collation_name(&self, oid: u32) -> Option<(String, String)> {
        let ours = self.collations.iter().map(|c| (c.schema.as_str(), c.name.as_str()));
        let all = COLLATIONS.iter().map(|c| (PG_CATALOG, c.0)).chain(ours);
        all.into_iter().find(|(s, n)| self.number(Class::Collation, key(s, n)) == oid).map(|(s, n)| (s.into(), n.into()))
    }

    pub fn reg(&self, kind: RegKind, oid: u32) -> Value {
        Value::Reg(Box::new(Reg { kind, oid, text: self.shown(kind, oid).into() }))
    }

    /// `format_type`: nazwa typu ze standardu SQL i jego parametr. `None` = bez parametru (`character` to wtedy `character`).
    pub fn format_type(&self, oid: u32, modifier: Option<i32>) -> String {
        let Some(t) = self.type_row(oid) else { return if oid == 0 { "-".into() } else { "???".into() } };
        if t.element != 0 && t.category == 'A' && t.name.starts_with('_') {
            return format!("{}[]", self.format_type(t.element, modifier));
        }
        let m = modifier.unwrap_or(-1);
        let precision = |m: i32| if m >= 0 { format!("({m})") } else { String::new() };
        let length = if m > 4 { format!("({})", m - 4) } else { String::new() };
        if t.schema == PG_CATALOG {
            match t.name.as_str() {
                "bpchar" if modifier.is_some() && m < 0 => return "bpchar".into(),
                "bpchar" => return format!("character{length}"),
                "varchar" => return format!("character varying{length}"),
                "numeric" if m >= 4 => return format!("numeric({},{})", (m - 4) >> 16 & 0xFFFF, (m - 4) & 0x7FF),
                "time" => return format!("time{} without time zone", precision(m)),
                "timetz" => return format!("time{} with time zone", precision(m)),
                "timestamp" => return format!("timestamp{} without time zone", precision(m)),
                "timestamptz" => return format!("timestamp{} with time zone", precision(m)),
                "interval" if m >= 0 => {
                    let fields = interval_fields(m >> 16 & 0x7FFF);
                    let p = m & 0xFFFF;
                    return format!("interval{fields}{}", if p == 0xFFFF { String::new() } else { format!("({p})") });
                }
                // `bit` bez długości to w SQL `bit(1)`, więc pokazujemy nazwę wewnętrzną w cudzysłowie
                "bit" if modifier.is_some() && m < 0 => return "\"bit\"".into(),
                "bit" => return format!("bit{}", if m > 0 { precision(m) } else { String::new() }),
                "varbit" => return format!("bit varying{}", if m > 0 { precision(m) } else { String::new() }),
                "char" => return "\"char\"".into(),
                "bool" => return "boolean".into(),
                "int2" => return "smallint".into(),
                "int4" => return "integer".into(),
                "int8" => return "bigint".into(),
                "float4" => return "real".into(),
                "float8" => return "double precision".into(),
                // słowa kluczowe, ale typ stoi bez cudzysłowu
                "numeric" | "interval" | "json" => return t.name.clone(),
                _ => {}
            }
        }
        let name = self.qualified(self.type_visible(t), &t.schema, &t.name);
        if types::VECTORS.contains(&t.name.as_str()) && m > 0 { format!("{name}({m})") } else { name }
    }

    /// Opis indeksu z tabelą.
    pub fn index(&self, r: Rel) -> Option<(&Table, Option<&Index>)> {
        match r {
            Rel::Key(t) => Some((&self.tables[t], None)),
            Rel::Index(t, i) => Some((&self.tables[t], Some(&self.tables[t].indexes[i]))),
            _ => None,
        }
    }
}

/// Typ wbudowany podany tekstem.
fn written_builtin(text: &str) -> Option<DataType> {
    match parser::parse_type(text).ok()? {
        TypeName::Builtin(t) => Some(t),
        TypeName::Custom { name, array } => TypeName::geometric(&name, array),
    }
}

/// Nasz typ o tej nazwie z `pg_type`; `None` = znamy tylko nazwę.
pub(super) fn builtin_type(name: &str) -> Option<DataType> {
    match name {
        "name" | "char" | "unknown" => None,
        "bit" => Some(DataType::Bit(None)),
        _ => written_builtin(name).map(DataType::general),
    }
}

impl TypeRow {
    /// Typ tablicy ma następny numer.
    fn new(n: &mut Numbers, schema: &str, name: &str, (kind, category): (char, char), ty: Option<DataType>, oid: u32) -> TypeRow {
        let oid = n.own(Class::Type, key(schema, name), oid);
        // jak w PostgreSQL: tabela `_x` obok typu `x` ma pierwszeństwo, a tablica dostaje kolejne `_`
        let mut array = format!("_{name}");
        while n.given.contains_key(&(Class::Type, key(schema, &array))) {
            array.insert(0, '_');
        }
        let array = n.own(Class::Type, key(schema, &array), oid + 1);
        TypeRow {
            oid, schema: schema.into(), name: name.into(), kind, category, preferred: false, len: -1, by_value: false, align: 'i', storage: 'x', element: 0,
            array, relation: 0, input: format!("{name}_in"), ty,
        }
    }

    /// Typ tablicy tego typu.
    fn array_row(&self) -> TypeRow {
        TypeRow {
            oid: self.array,
            name: format!("_{}", self.name),
            kind: 'b',
            category: 'A',
            preferred: false,
            len: -1,
            by_value: false,
            align: if self.align == 'd' { 'd' } else { 'i' },
            storage: 'x',
            element: self.oid,
            array: 0,
            relation: 0,
            input: "array_in".into(),
            ty: self.ty.map(DataType::array_of),
            schema: self.schema.clone(),
        }
    }

    fn pair(self) -> [TypeRow; 2] {
        [self.array_row(), self]
    }
}

/// Bity pól `interval` w parametrze typu.
const MONTH: i32 = 1 << 1;
const YEAR: i32 = 1 << 2;
const DAY: i32 = 1 << 3;
const HOUR: i32 = 1 << 10;
const MINUTE: i32 = 1 << 11;
const SECOND: i32 = 1 << 12;
const ALL_FIELDS: i32 = 0x7FFF;

const FIELDS: [(i32, &str); 13] = [
    (YEAR, " year"),
    (MONTH, " month"),
    (DAY, " day"),
    (HOUR, " hour"),
    (MINUTE, " minute"),
    (SECOND, " second"),
    (YEAR | MONTH, " year to month"),
    (DAY | HOUR, " day to hour"),
    (DAY | HOUR | MINUTE, " day to minute"),
    (DAY | HOUR | MINUTE | SECOND, " day to second"),
    (HOUR | MINUTE, " hour to minute"),
    (HOUR | MINUTE | SECOND, " hour to second"),
    (MINUTE | SECOND, " minute to second"),
];

fn interval_fields(mask: i32) -> &'static str {
    FIELDS.iter().find(|f| f.0 == mask).map_or("", |f| f.1)
}

/// `atttypmod`: parametr typu zapisany jak w PostgreSQL.
pub fn typmod(ty: DataType) -> i32 {
    // 6 cyfr to największa dokładność, więc to samo co jej brak
    let precision = |p: u8| if p == 6 { -1 } else { i32::from(p) };
    match ty.element().unwrap_or(ty) {
        DataType::Varchar(Some(n)) | DataType::Char(Some(n)) => n as i32 + 4,
        DataType::Numeric(Some((p, s))) => (i32::from(p) << 16 | i32::from(s)) + 4,
        DataType::Time(p) | DataType::TimeTz(p) | DataType::Timestamp(p) | DataType::Timestamptz(p) => precision(p),
        DataType::Bit(Some(n)) | DataType::VarBit(Some(n)) | DataType::Vector(Some(n)) | DataType::HalfVec(Some(n)) | DataType::SparseVec(Some(n)) => n as i32,
        DataType::Interval(f, p) => {
            let shown = format!(" {}", f.to_string().trim());
            let mask = FIELDS.iter().find(|x| x.1 == shown).map(|x| x.0);
            match (mask, p) {
                (None, None) => -1,
                (mask, p) => mask.unwrap_or(ALL_FIELDS) << 16 | p.map_or(0xFFFF, i32::from),
            }
        }
        _ => -1,
    }
}

thread_local! {
    /// Spis z ostatniego wiązania w tym wątku. Trzyma go [`super::expr::Session`], więc po instrukcji znika.
    static CURRENT: RefCell<Weak<Dump>> = const { RefCell::new(Weak::new()) };
}

/// Spis, z którego skorzystają literały `reg*` w tym wątku.
pub fn set_current(d: &Arc<Dump>) {
    CURRENT.set(Arc::downgrade(d));
}

fn current() -> Option<Arc<Dump>> {
    CURRENT.with_borrow(Weak::upgrade)
}

/// Typ wbudowany jako `regtype`, bez spisu.
/// Funkcje `subtype_diff` wbudowanych zakresów: nazwa i typ argumentów. Nie da się ich zawołać, ale `CREATE TYPE ... AS RANGE` może je wskazać.
pub fn subtype_diffs() -> impl Iterator<Item = (&'static str, &'static str)> {
    [("int4range_subdiff", "int4"), ("int8range_subdiff", "int8"), ("numrange_subdiff", "numeric"), ("daterange_subdiff", "date"), ("tsrange_subdiff", "timestamp"), ("tstzrange_subdiff", "timestamptz")].into_iter()
}

/// Typ wyniku wbudowanej funkcji o tych typach argumentów i czy jest niezmienna.
pub fn builtin_function(name: &str, args: &[&str]) -> Option<(&'static str, bool)> {
    procs::PROCS.lines().find_map(|l| {
        let mut words = l.split(' ').skip(1);
        let (n, returns, types, letters) = (words.next()?, words.next()?, words.next()?, words.next()?);
        (n == name && types.split(',').eq(args.iter().copied()) && letters.starts_with('f')).then(|| (returns, letters[1..].starts_with('i')))
    })
}

pub fn builtin_reg(t: DataType) -> Value {
    let t = t.general();
    let name = t.element().unwrap_or(t).udt_name();
    let oid = types::BUILTIN.iter().find(|b| b.2 == name).map_or(0, |b| if t.is_array() { b.1 } else { b.0 });
    Value::Reg(Box::new(Reg { kind: RegKind::Type, oid, text: super::enum_type::display_type_name(t).into() }))
}

/// `pg_typeof` dla typu użytkownika bez spisu.
pub fn own_reg(t: DataType) -> Value {
    let oid = match t.element().unwrap_or(t) {
        DataType::Enum(id) => super::enum_type::get(id).map(|d| d.oid),
        DataType::Domain(id) => super::domain::get(id).map(|d| d.oid),
        DataType::Composite(id) => super::composite::get(id).map(|c| c.def.oid),
        DataType::Range(RangeKind::User(id)) => super::range_type::with(id, |r| r.def.oid),
        DataType::Multirange(RangeKind::User(id)) => super::range_type::with(id, |r| r.def.multi_oid),
        DataType::Base(k) => super::domain::active(|m| m.bases.iter().find(|b| b.kind == k).map(|b| b.oid)),
        _ => None,
    };
    let oid = oid.map_or(0, |o| o + u32::from(t.is_array()));
    Value::Reg(Box::new(Reg { kind: RegKind::Type, oid, text: super::enum_type::display_type_name(t).into() }))
}

/// Literał `reg*` ([`super::types::parse_text`]).
pub fn parse_reg(kind: RegKind, text: &str) -> Result<Value> {
    if let Some(what) = tsobject::What::of(kind) {
        return tsobject::parse(what, text);
    }
    let Some(d) = current() else {
        // `pg_typeof(x) = 'integer'` nie potrzebuje spisu
        if kind == RegKind::Type && let Some(t) = written_builtin(text) {
            return Ok(builtin_reg(t));
        }
        return Err(sql_err("0A000", format!("a value of type {} cannot be read from text here", kind.name())));
    };
    Ok(d.reg(kind, d.parse(kind, text)?))
}

/// Rzutowanie numeru na `reg*` poza [`bind_reg`]: bez spisu widać sam numer.
pub fn shown_reg(kind: RegKind, oid: i64) -> Result<Value> {
    let oid = u32::try_from(oid).or_else(|_| i32::try_from(oid).map(|n| n as u32)).map_err(|_| sql_err("22003", "OID out of range"))?;
    if let Some(what) = tsobject::What::of(kind) {
        return Ok(tsobject::value(what, oid));
    }
    let text = || if oid == 0 { "-".to_string() } else { oid.to_string() };
    Ok(current().map_or_else(|| Value::Reg(Box::new(Reg { kind, oid, text: text().into() })), |d| d.reg(kind, oid)))
}
