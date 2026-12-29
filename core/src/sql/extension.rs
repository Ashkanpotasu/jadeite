//! Rozszerzenia (0.15.0, 27d): `CREATE`, `ALTER` i `DROP EXTENSION`.
//!
//! Rozszerzenia piszemy sami i są wkompilowane w bibliotekę, ale ich funkcje istnieją w bazie dopiero po `CREATE EXTENSION`: wtedy trafiają do
//! katalogu jak zwykłe funkcje użytkownika (uprawnienia, schematy, zależności widoków i indeksów nie mają więc osobnego kodu), tylko zamiast
//! treści mają nazwę funkcji w Ruście ([`Def::id`]). To, co należy do rozszerzenia, zapisujemy numerami, bo te przeżywają `RENAME`.
//!
//! ```text
//! klucz [22] nazwa → [wersja u8 = 1][schemat][wersja rozszerzenia][liczba varint] × [rodzaj u8: 1 = funkcja, 2 = typ, 3 = słownik, 4 = operator][oid u32 LE]
//!                    [komentarz][oid u32 LE]
//! ```

mod citext;
mod dmetaphone;
mod fuzzy;
pub mod hstore;
pub mod ltree;
mod pg_trgm;
mod pgcrypto;
mod sound;
mod tablefunc;
pub mod unaccent;
mod uuid_ossp;

use std::collections::BTreeSet;
use std::ops::Bound as Limit;

use super::base_type::{BaseDef, BaseKind};
use super::ast::{ArgMode, CreateExtension, ExtensionAction, Language, Name, ReturnType, Volatility};
use super::catalog::{self, Comment, UserType, put_str};
use super::codec::{Reader, put_varint};
use super::composite::{Attribute, CompositeDef};
use super::exec::{Env, set_detail};
use super::gin::{self, Ops};
use super::names::{self, Moves};
use super::operator::Operator;
use super::privileges::{self, Object};
use super::roles::ADMIN;
use super::plpgsql::Shape;
use super::routine::{self, Dependent, Function, Header, Notice, Param, Target};
use super::tsdict::Template;
use super::tsobject::{self, TextObject};
use super::types::{DataType, Value};
use super::{ddl, operator, view};
use crate::btree::{BTree, Iter, Root, Source, prefix_end};
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::pager::{PageRead, PageWrite, WriteView};

pub const EXTENSION_TAG: u8 = 22;
const VERSION: u8 = 1;

/// Rodzaj obiektu należącego do rozszerzenia; liczba to jego zapis w katalogu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Member {
    Function = 1,
    Type = 2,
    Dictionary = 3,
    Operator = 4,
}

impl Member {
    const LIST: [Member; 4] = [Member::Function, Member::Type, Member::Dictionary, Member::Operator];
}

/// Co funkcja rozszerzenia zwraca.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Output {
    Value(DataType),
    Set(DataType),
    /// `SETOF record`: kolumny podaje zapytanie, które ją woła.
    Records,
    /// `SETOF` typ złożony tego rozszerzenia.
    Rows(&'static str),
    /// `SETOF record` z parametrami `OUT`: nazwa i typ każdej kolumny.
    Columns(&'static [(&'static str, DataType)]),
}

type Rows = Vec<Vec<Value>>;
type RowsFn = fn(&mut Call, &[Value]) -> Result<Rows>;

/// Wnętrze funkcji.
#[derive(Clone, Copy)]
pub enum Eval {
    /// Wynik zależy tylko od argumentów.
    Pure(fn(&[Value]) -> Result<Value>),
    /// Funkcja czyta bazę, zna swój schemat albo zwraca wiersze.
    Rows(RowsFn),
}

/// Wywołanie funkcji [`Eval::Rows`].
pub struct Call<'a> {
    /// Kolumny wyniku są w `outs`.
    pub function: &'a Function,
    /// Wykonuje SELECT podany tekstem, tylko do odczytu.
    pub query: &'a mut dyn FnMut(&str) -> Result<(Shape, Rows)>,
}

/// Funkcja rozszerzenia. `eval` nie dostaje NULL-i, bo każda funkcja z argumentami jest `STRICT`.
pub struct Def {
    /// Nazwa jednoznaczna w rozszerzeniu; `rozszerzenie/id` jest treścią funkcji w katalogu, więc nie wolno jej zmienić.
    pub id: &'static str,
    pub name: &'static str,
    /// Nazwa (pusta = bez) i typ.
    pub args: &'static [(&'static str, DataType)],
    pub result: Output,
    pub volatility: Volatility,
    /// Nazwa funkcji w C, którą PostgreSQL pokazuje w `pg_proc.prosrc`.
    pub symbol: &'static str,
    pub strict: bool,
    pub eval: Eval,
}

impl Def {
    const fn new(id: &'static str, name: &'static str, args: &'static [(&'static str, DataType)], result: DataType, eval: fn(&[Value]) -> Result<Value>) -> Def {
        Def { id, name, args, result: Output::Value(result), volatility: Volatility::Immutable, symbol: id, strict: true, eval: Eval::Pure(eval) }
    }

    /// Czy opis z katalogu zgadza się z tą funkcją? `eval` polega na liczbie i typach argumentów.
    pub fn fits(&self, f: &Function) -> bool {
        // nazwy typu wiersza nie sprawdzamy, bo `ALTER TYPE ... RENAME` ją zmienia
        let returned = match self.result {
            Output::Value(ty) => !f.set && f.return_type == ReturnType::Value(ty),
            Output::Set(ty) => f.set && f.return_type == ReturnType::Value(ty),
            Output::Records => f.set && f.return_type == ReturnType::Record && f.row_of.is_none(),
            Output::Rows(_) => f.set && f.return_type == ReturnType::Record && f.row_of.is_some(),
            Output::Columns(list) => f.set && f.return_type == ReturnType::Record && f.row_of.is_none() && f.outs.iter().map(|c| c.1).eq(list.iter().map(|c| c.1)),
        };
        f.strict == self.is_strict() && returned && f.params.len() == self.args.len() + self.columns().len() && f.types().eq(self.args.iter().map(|a| a.1))
    }

    fn is_strict(&self) -> bool {
        self.strict
    }

    /// Parametry `OUT`.
    fn columns(&self) -> &'static [(&'static str, DataType)] {
        if let Output::Columns(list) = self.result { list } else { &[] }
    }

    /// Kolumny wyniku podaje dopiero zapytanie (`FROM crosstab(...) AS t(a text, b int)`).
    pub fn needs_columns(&self) -> bool {
        self.result == Output::Records
    }

    /// Czy funkcję można liczyć jak wbudowaną, bez dostępu do bazy?
    pub fn is_pure(&self) -> bool {
        matches!(self.eval, Eval::Pure(_))
    }

    /// Wynik funkcji [`Def::is_pure`].
    pub fn value(&self, args: &[Value]) -> Result<Value> {
        match self.eval {
            Eval::Pure(f) => f(args),
            Eval::Rows(_) => Err(sql_err("XX000", format!("function {} needs a database", self.name))),
        }
    }

    pub fn call(&self, call: &mut Call, args: &[Value]) -> Result<Rows> {
        match self.eval {
            Eval::Pure(f) => Ok(vec![vec![f(args)?]]),
            Eval::Rows(f) => f(call, args),
        }
    }
}

/// Operator rozszerzenia.
pub struct Sign {
    pub name: &'static str,
    pub left: Option<DataType>,
    pub right: DataType,
    /// [`Def::id`] w tym samym rozszerzeniu.
    pub function: &'static str,
    pub commutator: Option<&'static str>,
    pub negator: Option<&'static str>,
    pub restrict: Option<&'static str>,
    pub join: Option<&'static str>,
}

/// Każda funkcja jest tylko raz, w [`AVAILABLE`].
impl PartialEq for Def {
    fn eq(&self, other: &Def) -> bool {
        std::ptr::eq(self, other)
    }
}

impl std::fmt::Debug for Def {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id)
    }
}

/// Rozszerzenie, które można włączyć.
pub struct Available {
    pub name: &'static str,
    pub version: &'static str,
    pub comment: &'static str,
    functions: &'static [Def],
    /// Typy złożone: nazwa i atrybuty.
    types: &'static [(&'static str, &'static [(&'static str, DataType)])],
    /// Typy podstawowe.
    bases: &'static [BaseKind],
    operators: &'static [Sign],
}

/// W kolejności nazw.
pub static AVAILABLE: [Available; 9] = [
    Available { name: "citext", version: "1.8", comment: "data type for case-insensitive character strings", functions: citext::FUNCTIONS, types: &[], bases: &[BaseKind::Citext], operators: &[] },
    Available { name: "fuzzystrmatch", version: "1.2", comment: "determine similarities and distance between strings", functions: fuzzy::FUNCTIONS, types: &[], bases: &[], operators: &[] },
    Available {
        name: hstore::NAME, version: "1.8", comment: "data type for storing sets of (key, value) pairs",
        functions: hstore::FUNCTIONS, types: &[], bases: &[BaseKind::Hstore], operators: hstore::OPERATORS,
    },
    Available {
        name: ltree::NAME, version: "1.3", comment: "data type for hierarchical tree-like structures",
        functions: ltree::FUNCTIONS, types: &[], bases: &[BaseKind::Ltree, BaseKind::Lquery, BaseKind::Ltxtquery], operators: ltree::OPERATORS,
    },
    Available {
        name: pg_trgm::NAME, version: "1.6", comment: "text similarity measurement and index searching based on trigrams",
        functions: pg_trgm::FUNCTIONS, types: &[], bases: &[], operators: pg_trgm::OPERATORS,
    },
    Available { name: "pgcrypto", version: "1.4", comment: "cryptographic functions", functions: pgcrypto::FUNCTIONS, types: &[], bases: &[], operators: &[] },
    Available { name: "tablefunc", version: "1.0", comment: "functions that manipulate whole tables, including crosstab", functions: tablefunc::FUNCTIONS, types: tablefunc::TYPES, bases: &[], operators: &[] },
    Available { name: unaccent::NAME, version: "1.1", comment: "text search dictionary that removes accents", functions: unaccent::FUNCTIONS, types: &[], bases: &[], operators: &[] },
    Available { name: "uuid-ossp", version: "1.1", comment: "generate universally unique identifiers (UUIDs)", functions: uuid_ossp::FUNCTIONS, types: &[], bases: &[], operators: &[] },
];

/// Wersja pgvector, z którą sprawdzamy zgodność.
pub const VECTOR_VERSION: &str = "0.8.1";

/// Rozszerzenia włączone zawsze (nazwa, wersja): `CREATE EXTENSION` nic wtedy nie robi.
const BUILT_IN: [(&str, &str); 4] = [("vector", VECTOR_VERSION), ("plpgsql", "1.0"), ("btree_gist", "1.8"), ("btree_gin", "1.3")];

pub fn is_built_in(name: &str) -> bool {
    BUILT_IN.iter().any(|b| b.0 == name)
}

pub(super) fn available(name: &str) -> Option<&'static Available> {
    AVAILABLE.iter().find(|a| a.name == name)
}

pub(super) fn expected_member_counts(name: &str) -> Option<(usize, usize, usize)> {
    let a = available(name)?;
    Some((a.types.len() + a.bases.len(), a.operators.len(), usize::from(name == unaccent::NAME)))
}

/// Funkcja zapisana w katalogu jako `rozszerzenie/id`.
pub fn function(body: &str) -> Option<&'static Def> {
    let (extension, id) = body.split_once('/')?;
    available(extension)?.functions.iter().find(|d| d.id == id)
}

/// Warunek `pg_trgm`, w którym może pomóc indeks trójek (patrz [`pg_trgm::search`]).
pub fn trigram_search(def: &Def) -> Option<(&'static [(usize, usize)], f64)> {
    pg_trgm::search(def)
}

/// Warunek `hstore`, w którym może pomóc indeks `gin_hstore_ops` (patrz [`hstore::search`]).
pub fn hstore_search(def: &Def) -> Option<hstore::Search> {
    hstore::search(def)
}

/// Warunek `ltree`, w którym może pomóc indeks `gist_ltree_ops` albo `gist__ltree_ops` (patrz [`ltree::search`]).
pub fn ltree_search(def: &Def) -> Option<ltree::Search> {
    ltree::search(def)
}

/// Czy baza ma `pg_trgm`, a więc i klasę indeksu `gin_trgm_ops`?
pub fn has_trigrams(p: &mut dyn PageRead) -> Result<bool> {
    Ok(find(p, pg_trgm::NAME)?.is_some())
}

/// Indeksy z podaną klasą GIN rozszerzenia: schemat, tabela i nazwa.
fn extension_indexes(p: &mut dyn PageRead, ops: Ops) -> Result<Vec<Dependent>> {
    let mut out = Vec::new();
    for t in catalog::load_all_unbound(p)? {
        let list = t.indexes.iter().filter(|ix| ix.gin.contains(&ops));
        out.extend(list.map(|ix| Dependent::Index { schema: t.schema.clone(), table: t.name.clone(), name: ix.name.clone() }));
    }
    Ok(out)
}

/// Czy rozszerzenie dodaje własny wariant tej funkcji wbudowanej?
pub fn is_overload(name: &str) -> bool {
    citext::OVERLOADS.contains(&name)
}

/// Argument tekstowy.
fn text(v: &[Value], i: usize) -> &str {
    v[i].as_str().unwrap_or_default()
}

fn int(v: &[Value], i: usize) -> i32 {
    if let Value::Integer(n) = v[i] { n } else { 0 }
}

// ---------------------------------------------------------------- katalog

/// Włączone rozszerzenie.
#[derive(Debug, Clone, PartialEq)]
pub struct Extension {
    pub name: String,
    pub schema: String,
    pub version: String,
    /// Co do niego należy.
    pub members: BTreeSet<(Member, u32)>,
    pub comment: Comment,
    pub oid: u32,
}

pub fn key(name: &str) -> Vec<u8> {
    [&[EXTENSION_TAG], name.as_bytes()].concat()
}

impl Extension {
    pub fn owns(&self, kind: Member, oid: u32) -> bool {
        self.members.contains(&(kind, oid))
    }

    fn oids(&self, kind: Member) -> BTreeSet<u32> {
        self.members.iter().filter(|m| m.0 == kind).map(|m| m.1).collect()
    }
}

pub(super) fn decode(k: &[u8], data: &[u8]) -> Result<Extension> {
    let corrupt = || Error::Corruption("malformed catalog entry of an extension".into());
    let name = k.strip_prefix(&[EXTENSION_TAG]).and_then(|n| std::str::from_utf8(n).ok()).filter(|n| !n.is_empty()).ok_or_else(corrupt)?;
    let mut r = Reader(data);
    if r.u8()? != VERSION {
        return Err(corrupt());
    }
    let (schema, version) = (r.string()?, r.string()?);
    let mut members = BTreeSet::new();
    for _ in 0..r.len()? {
        let code = r.u8()?;
        let kind = Member::LIST.into_iter().find(|m| *m as u8 == code).ok_or_else(corrupt)?;
        if !members.insert((kind, catalog::read_oid(&mut r, &corrupt)?)) {
            return Err(corrupt());
        }
    }
    let comment = catalog::read_comment(&mut r)?;
    let oid = catalog::read_oid(&mut r, &corrupt)?;
    if schema.is_empty() || !r.0.is_empty() {
        return Err(corrupt());
    }
    Ok(Extension { name: name.into(), schema, version, members, comment, oid })
}

pub fn load(p: &mut dyn PageRead) -> Result<Vec<Extension>> {
    let prefix = &[EXTENSION_TAG];
    let mut it = Iter::new(Source::Borrowed(p), Root::Catalog, Limit::Included(prefix), Limit::Unbounded);
    it.set_end(prefix_end(prefix));
    it.map(|entry| entry.and_then(|(k, v)| decode(&k, &v))).collect()
}

fn find(p: &mut dyn PageRead, name: &str) -> Result<Option<Extension>> {
    let k = key(name);
    BTree::new(p, Root::Catalog).get(&k)?.map(|v| decode(&k, &v)).transpose()
}

fn save<P: PageWrite>(p: &mut P, e: &Extension) -> Result<()> {
    let oid = catalog::assigned(p, e.oid)?;
    let mut out = vec![VERSION];
    put_str(&mut out, &e.schema);
    put_str(&mut out, &e.version);
    put_varint(&mut out, e.members.len() as u64);
    for (kind, oid) in &e.members {
        out.push(*kind as u8);
        out.extend_from_slice(&oid.to_le_bytes());
    }
    catalog::put_comment(&mut out, &e.comment);
    out.extend_from_slice(&oid.to_le_bytes());
    BTree::new(&mut *p, Root::Catalog).insert(&key(&e.name), &out)?;
    p.header_mut().schema_version += 1;
    Ok(())
}

fn functions(p: &mut dyn PageRead, e: &Extension) -> Result<Vec<Function>> {
    Ok(catalog::load_all_functions(p)?.into_iter().filter(|f| e.owns(Member::Function, f.oid)).collect())
}

/// Typy złożone i podstawowe razem z numerami obiektów.
fn all_types(types: catalog::Types) -> impl Iterator<Item = (u32, UserType)> {
    let bases = types.bases.into_iter().map(|b| (b.oid, UserType::Base(b.into())));
    types.composites.into_iter().map(|c| (c.oid, UserType::Composite(c.into()))).chain(bases)
}

fn types(p: &mut dyn PageRead, e: &Extension) -> Result<Vec<UserType>> {
    Ok(all_types(catalog::load_all_types(p)?).filter(|(oid, _)| e.owns(Member::Type, *oid)).map(|(_, t)| t).collect())
}

fn dictionaries(p: &mut dyn PageRead, e: &Extension) -> Result<Vec<TextObject>> {
    let list = tsobject::load(p)?.dictionaries;
    Ok(list.iter().filter(|d| e.owns(Member::Dictionary, d.oid)).map(|d| TextObject::Dictionary((**d).clone())).collect())
}

fn operators(p: &mut dyn PageRead, e: &Extension) -> Result<Vec<Operator>> {
    Ok(operator::load(p)?.into_iter().filter(|o| e.owns(Member::Operator, o.oid)).collect())
}

/// Schemat, w którym jest wzorzec słownika z rozszerzenia; `None` = rozszerzenie nie jest włączone.
pub fn template_schema(p: &mut dyn PageRead, template: Template) -> Result<Option<String>> {
    let Some(name) = template.extension() else { return Ok(None) };
    Ok(find(p, name)?.map(|e| e.schema))
}

/// Klucze w katalogu wszystkiego, co należy do rozszerzenia.
pub fn member_keys(p: &mut dyn PageRead, e: &Extension) -> Result<Vec<Vec<u8>>> {
    let mut keys: Vec<_> = functions(&mut *p, e)?.iter().map(catalog::function_key).collect();
    keys.extend(types(&mut *p, e)?.iter().map(|t| catalog::type_key(t.schema(), t.name())));
    keys.extend(dictionaries(&mut *p, e)?.iter().map(TextObject::key));
    keys.extend(operators(p, e)?.iter().map(Operator::key));
    Ok(keys)
}

/// Zgodność rozszerzeń z funkcjami w pliku (dla `check_integrity`).
pub fn check(p: &mut dyn PageRead) -> Result<()> {
    let functions = catalog::load_all_functions(p)?;
    let types: BTreeSet<u32> = all_types(catalog::load_all_types(&mut *p)?).map(|t| t.0).collect();
    let texts = tsobject::load(&mut *p)?;
    let signs = operator::load(&mut *p)?;
    let list = load(&mut *p)?;
    if list.iter().all(|e| e.name != pg_trgm::NAME)
        && let Some(ix) = extension_indexes(&mut *p, Ops::Trigram)?.first()
    {
        return Err(Error::Corruption(format!("{ix} uses an operator class of a missing extension")));
    }
    if list.iter().all(|e| e.name != hstore::NAME)
        && let Some(ix) = extension_indexes(&mut *p, Ops::Hstore)?.first()
    {
        return Err(Error::Corruption(format!("{ix} uses an operator class of a missing extension")));
    }
    if list.iter().all(|e| e.name != ltree::NAME)
        && let Some(ix) = extension_indexes(&mut *p, Ops::Ltree)?.into_iter().chain(extension_indexes(&mut *p, Ops::LtreeArray)?).next()
    {
        return Err(Error::Corruption(format!("{ix} uses an operator class of a missing extension")));
    }
    for d in &texts.dictionaries {
        if d.template.extension().is_some_and(|x| list.iter().all(|e| e.name != x)) {
            return Err(Error::Corruption(format!("text search dictionary \"{}\" uses a template of a missing extension", d.name)));
        }
    }
    for e in &list {
        let bad = |what: &str| Err(Error::Corruption(format!("extension {:?} {what}", e.name)));
        if available(&e.name).is_none() {
            return bad("is not known");
        }
        if !catalog::schema_exists(&mut *p, &e.schema)? {
            return bad("is in a missing schema");
        }
        let own: BTreeSet<u32> = functions.iter().filter(|f| f.extension() == Some(&e.name)).map(|f| f.oid).collect();
        if own != e.oids(Member::Function) {
            return bad("does not match its functions");
        }
        let there = e.members.iter().all(|(kind, oid)| match kind {
            Member::Function => true,
            Member::Type => types.contains(oid),
            Member::Dictionary => texts.dictionaries.iter().any(|d| d.oid == *oid),
            Member::Operator => signs.iter().any(|o| o.oid == *oid),
        });
        if e.oids(Member::Operator).len() != available(&e.name).map_or(0, |a| a.operators.len()) {
            return bad("does not match its operators");
        }
        if !there || e.oids(Member::Type).len() != available(&e.name).map_or(0, |a| a.types.len() + a.bases.len()) || e.oids(Member::Dictionary).len() != usize::from(e.name == unaccent::NAME) {
            return bad("does not match its types or dictionaries");
        }
    }
    match functions.iter().find(|f| f.extension().is_some_and(|x| list.iter().all(|e| e.name != x))) {
        Some(f) => Err(Error::Corruption(format!("function {} belongs to a missing extension", f.qualified_signature()))),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------- CREATE

fn missing(name: &Name) -> Error {
    sql_err_at("42704", format!("extension \"{}\" does not exist", name.text), name.pos)
}

pub fn required(w: &mut WriteView, name: &Name) -> Result<Extension> {
    find(&mut *w, &name.text)?.ok_or_else(|| missing(name))
}

fn notice(code: &'static str, message: String) {
    routine::emit_notice(Notice { code, message, detail: None, hint: None });
}

fn no_version(name: &str, version: &Name) -> Error {
    sql_err_at("22023", format!("extension \"{name}\" has no installation script nor update path for version \"{}\"", version.text), version.pos)
}

pub fn create(w: &mut WriteView, env: Env, c: &CreateExtension) -> Result<()> {
    let name = c.name.text.as_str();
    if is_built_in(name) {
        // typy wektorowe są wszędzie, więc nie da się ich schować w osobnym schemacie
        return match c.schema.as_ref().filter(|s| s.text != catalog::DEFAULT_SCHEMA && s.text != "pg_catalog") {
            Some(s) => Err(sql_err_at("0A000", "the types of a built-in extension cannot be placed in another schema", s.pos)),
            None => Ok(()),
        };
    }
    if find(&mut *w, name)?.is_some() {
        if c.if_not_exists {
            notice("42710", format!("extension \"{name}\" already exists, skipping"));
            return Ok(());
        }
        return Err(sql_err_at("42710", format!("extension \"{name}\" already exists"), c.name.pos));
    }
    let Some(found) = available(name) else {
        let list: Vec<_> = AVAILABLE.iter().map(|a| a.name).collect();
        let e = sql_err_at("0A000", format!("extension \"{name}\" is not available"), c.name.pos);
        return Err(e.with_detail(format!("Available extensions: {}. Always enabled: vector, plpgsql, btree_gist, btree_gin.", list.join(", "))));
    };
    if let Some(v) = c.version.as_ref().filter(|v| v.text != found.version) {
        return Err(no_version(name, v));
    }
    // jak w PostgreSQL: prawa tworzenia w tym schemacie nie sprawdzamy, wystarcza prawo do bazy (`privileges::ddl`)
    let schema = match &c.schema {
        Some(s) if !catalog::is_reserved_schema(&s.text) && catalog::schema_exists(&mut *w, &s.text)? => s.text.clone(),
        Some(s) if catalog::is_reserved_schema(&s.text) => {
            return Err(sql_err_at("0A000", format!("an extension cannot be placed in schema \"{}\"", s.text), s.pos));
        }
        Some(s) => return Err(sql_err_at("3F000", format!("schema \"{}\" does not exist", s.text), s.pos)),
        None => env.shared.objects.current_schema(&mut *w, env.private, env.search_path())?.ok_or_else(|| sql_err("3F000", "no schema has been selected to create in"))?,
    };
    let mut members = install_types(w, env, &c.name, found, &schema)?;
    members.extend(install(w, env, &c.name, found, &schema)?);
    members.extend(install_operators(w, &c.name, found, &schema)?);
    if name == unaccent::NAME {
        members.insert((Member::Dictionary, tsobject::create_unaccent(w, env, &schema, c.name.pos)?));
    }
    save(w, &Extension { name: name.into(), schema, version: found.version.into(), members, comment: Some(found.comment.into()), oid: 0 })?;
    privileges::created(w, &key(name))
}

/// Tworzy typy rozszerzenia.
fn install_types(w: &mut WriteView, env: Env, name: &Name, found: &Available, schema: &str) -> Result<BTreeSet<(Member, u32)>> {
    let mut members = BTreeSet::new();
    for (type_name, fields) in found.types {
        let own = Name { text: (*type_name).into(), pos: name.pos };
        ddl::free_type_name(w, schema, &own)?;
        let attributes = (1u32..).zip(*fields).map(|(number, (n, ty))| Attribute::plain(number, n, *ty)).collect();
        let (id, oid) = (catalog::alloc_type_id(w, &env.shared.objects)?, catalog::assigned(w, 0)?);
        let def = CompositeDef { id, schema: schema.into(), name: own.text, attributes, next_number: fields.len() as u32 + 1, comment: None, oid };
        catalog::save_composite(w, &def)?;
        privileges::created_for(w, &catalog::type_key(schema, type_name), ADMIN)?;
        members.insert((Member::Type, oid));
    }
    for &kind in found.bases {
        ddl::free_type_name(w, schema, &Name { text: kind.name().into(), pos: name.pos })?;
        let oid = catalog::assigned(w, 0)?;
        catalog::save_base(w, &BaseDef { kind, schema: schema.into(), comment: None, oid })?;
        privileges::created_for(w, &catalog::type_key(schema, kind.name()), ADMIN)?;
        members.insert((Member::Type, oid));
    }
    if !members.is_empty() {
        ddl::refresh_types(w, env)?;
    }
    Ok(members)
}

/// Zapisuje funkcje rozszerzenia w katalogu i oddaje ich numery.
fn install(w: &mut WriteView, env: Env, name: &Name, found: &Available, schema: &str) -> Result<BTreeSet<(Member, u32)>> {
    let _guard = privileges::trusted();
    let mut members = BTreeSet::new();
    let mut overloads = Vec::new();
    // najpierw szukanie: własne warianty rozszerzenia nikomu nie przeszkadzają
    for d in found.functions {
        ddl::ranges::no_constructor(w, schema, &Name { text: d.name.into(), pos: name.pos })?;
        let mut others = catalog::load_functions(&mut *w, schema, d.name)?;
        if others.iter().any(|f| f.types().eq(d.args.iter().map(|a| a.1))) {
            return Err(sql_err_at("42723", format!("function \"{}\" already exists with same argument types", d.name), name.pos));
        }
        if schema != catalog::DEFAULT_SCHEMA {
            others.extend(catalog::load_functions(&mut *w, catalog::DEFAULT_SCHEMA, d.name)?);
        }
        if !others.is_empty() {
            overloads.push(d.id);
        }
    }
    let mut suspects = Vec::new();
    for d in found.functions {
        let all = d.args.iter().map(|a| (a, ArgMode::In)).chain(d.columns().iter().map(|c| (c, ArgMode::Out)));
        let params = all.map(|((n, ty), mode)| Param::new((*n).into(), *ty, mode, None)).collect::<Result<Vec<_>>>()?;
        let (returns, set, row_of) = match d.result {
            Output::Value(ty) => (ReturnType::Value(ty), false, None),
            Output::Set(ty) => (ReturnType::Value(ty), true, None),
            Output::Records | Output::Columns(_) => (ReturnType::Record, true, None),
            Output::Rows(of) => (ReturnType::Record, true, Some((schema.to_string(), of.to_string()))),
        };
        let head = Header { schema: schema.into(), name: d.name.into(), params, returns, set, row_of };
        let mut f = Function::new(head, d.volatility, d.is_strict(), Language::Native, format!("{}/{}", found.name, d.id))?;
        f.oid = catalog::assigned(w, 0)?;
        catalog::save_function(w, &f)?;
        // jak w PostgreSQL należą do administratora, więc rola, która włączyła rozszerzenie, nie może ich zmieniać
        privileges::created_for(w, &catalog::function_key(&f), ADMIN)?;
        members.insert((Member::Function, f.oid));
        if overloads.contains(&d.id) {
            suspects.push(f);
        }
    }
    // w zapisanych wyrażeniach jest sama nazwa, więc obok funkcji użytkownika nowy wariant mógłby przejąć jej wywołanie
    for f in &suspects {
        if let Some(d) = routine::first_dependent(w, env, f)? {
            let msg = format!("cannot create extension \"{}\": {d} would start to use function {}", name.text, f.display_signature());
            return Err(sql_err_at("0A000", msg, name.pos));
        }
    }
    Ok(members)
}

/// Zapisuje operatory rozszerzenia; ich funkcje już są w tym samym schemacie.
fn install_operators(w: &mut WriteView, name: &Name, found: &Available, schema: &str) -> Result<BTreeSet<(Member, u32)>> {
    let there = if found.operators.is_empty() { Vec::new() } else { operator::load(&mut *w)? };
    let mut members = BTreeSet::new();
    for s in found.operators {
        let link = |sign: Option<&str>| sign.map(|x| (schema.to_string(), x.to_string()));
        let Some(def) = found.functions.iter().find(|d| d.id == s.function) else {
            return Err(sql_err("XX000", format!("operator {} has no function", s.name)));
        };
        let Output::Value(returns) = def.result else {
            return Err(sql_err("XX000", format!("operator {} has no scalar function", s.name)));
        };
        let o = Operator {
            schema: schema.into(), name: s.name.into(), left: s.left, right: s.right, returns,
            function: (schema.into(), def.name.into()), commutator: link(s.commutator), negator: link(s.negator),
            restrict: s.restrict.map(Into::into), join: s.join.map(Into::into),
            hashes: false, merges: false, comment: None, oid: catalog::assigned(w, 0)?,
        };
        if there.iter().any(|x| x.key() == o.key()) {
            return Err(sql_err_at("42723", format!("operator {} already exists", o.name), name.pos));
        }
        if let Some(x) = there.iter().find(|x| x.awaits(&o)) {
            return Err(sql_err_at("42723", format!("operator {} is already linked with operator {}", o.name, x.signature()), name.pos));
        }
        operator::save(w, &o)?;
        privileges::created_for(w, &o.key(), ADMIN)?;
        members.insert((Member::Operator, o.oid));
    }
    Ok(members)
}

// ---------------------------------------------------------------- DROP

pub fn drop_extensions(w: &mut WriteView, env: Env, names: &[Name], if_exists: bool, cascade: bool) -> Result<()> {
    for n in names {
        if is_built_in(&n.text) {
            return Err(sql_err_at("0A000", format!("cannot drop extension \"{}\" because it is always enabled", n.text), n.pos));
        }
        match find(&mut *w, &n.text)? {
            Some(e) => remove(w, env, &e, cascade)?,
            None if if_exists => notice("00000", format!("extension \"{}\" does not exist, skipping", n.text)),
            None => return Err(missing(n)),
        }
    }
    Ok(())
}

fn remove(w: &mut WriteView, env: Env, e: &Extension, cascade: bool) -> Result<()> {
    let _guard = privileges::trusted();
    let refused = |detail: String| {
        let mut err = sql_err("2BP01", format!("cannot drop extension {} because other objects depend on it", e.name));
        set_detail(&mut err, detail);
        Err(err.with_hint(ddl::CASCADE_HINT))
    };
    let own = functions(w, e)?;
    let signs = operators(w, e)?;
    let mut lines = Vec::new();
    if e.name == pg_trgm::NAME {
        let list = extension_indexes(w, Ops::Trigram)?;
        match cascade {
            true => routine::drop_list(w, env, &list)?,
            false => lines.extend(list.iter().map(|d| format!("{d} depends on operator class {}", gin::TRIGRAM_OPS))),
        }
    }
    if e.name == hstore::NAME {
        let list = extension_indexes(w, Ops::Hstore)?;
        match cascade {
            true => routine::drop_list(w, env, &list)?,
            false => lines.extend(list.iter().map(|d| format!("{d} depends on operator class {}", gin::HSTORE_OPS))),
        }
    }
    if e.name == ltree::NAME {
        for (ops, class) in [(Ops::Ltree, gin::LTREE_OPS), (Ops::LtreeArray, gin::LTREE_ARRAY_OPS)] {
            let list = extension_indexes(w, ops)?;
            match cascade {
                true => routine::drop_list(w, env, &list)?,
                false => lines.extend(list.iter().map(|d| format!("{d} depends on operator class {class}"))),
            }
        }
    }
    for f in &own {
        let mut list = routine::dependents(w, env, Target::Function(f))?;
        // operator rozszerzenia zniknie i tak, a kto go używa, używa też jego funkcji
        list.retain(|d| !matches!(d, Dependent::Operator { key, .. } if signs.iter().any(|o| o.key() == *key)));
        match cascade {
            true => routine::drop_list(w, env, &list)?,
            false => lines.extend(list.iter().map(|d| format!("{d} depends on function {}", f.display_signature()))),
        }
    }
    let mut texts = dictionaries(w, e)?;
    // słowniki użytkownika zbudowane na wzorcu z tego rozszerzenia
    let users: Vec<_> = tsobject::load(&mut *w)?.dictionaries.iter().filter(|d| d.template.extension() == Some(&e.name) && !e.owns(Member::Dictionary, d.oid)).cloned().collect();
    for d in &users {
        let d = TextObject::Dictionary((**d).clone());
        lines.push(format!("{} depends on text search template {}", d.shown(), e.name));
        texts.push(d);
    }
    if !cascade && !lines.is_empty() {
        return refused(lines.join("\n"));
    }
    for o in &signs {
        operator::remove(w, o)?;
    }
    for f in &own {
        catalog::drop_function(w, f)?;
    }
    BTree::new(&mut *w, Root::Catalog).delete(&key(&e.name))?;
    w.header_mut().schema_version += 1;
    // dopiero teraz, bo typów używają funkcje, a dopóki jest wpis rozszerzenia, nie wolno ich usunąć osobno
    for d in texts {
        if tsobject::at_key(w, &d.key())?.is_none() {
            continue; // zabrał go poprzedni
        }
        match tsobject::drop_with_dependents(w, env, &d, cascade) {
            Err(Error::Sql(x)) if x.code == "2BP01" && !cascade => return refused(x.detail.unwrap_or(x.message)),
            r => r?,
        }
    }
    for t in types(w, e)? {
        let shown = catalog::display_object(t.schema(), t.name());
        match ddl::drop_user_type(w, env, t, 0, cascade, "DROP EXTENSION") {
            Err(Error::Sql(x)) if x.code == "2BP01" && !cascade => return refused(format!("other objects depend on type {shown}")),
            r => r?,
        }
    }
    Ok(())
}

/// To samo dla rozszerzenia o tym kluczu w katalogu, jeśli jeszcze jest (`DROP OWNED`).
pub fn remove_key(w: &mut WriteView, env: Env, k: &[u8]) -> Result<()> {
    match BTree::new(&mut *w, Root::Catalog).get(k)? {
        Some(data) => remove(w, env, &decode(k, &data)?, true),
        None => Ok(()),
    }
}

/// Rozszerzenia, których nie można oddzielić od schematu: leżą w nim albo mają w nim część.
pub fn in_schema(p: &mut dyn PageRead, schema: &str) -> Result<Vec<Extension>> {
    let mut list = load(&mut *p)?;
    if list.is_empty() {
        return Ok(list);
    }
    let mut inside: BTreeSet<_> = catalog::load_functions_in(&mut *p, schema)?.iter().map(|f| (Member::Function, f.oid)).collect();
    inside.extend(all_types(catalog::load_types_in(&mut *p, schema)?).map(|t| (Member::Type, t.0)));
    inside.extend(operator::load(&mut *p)?.iter().filter(|o| o.schema == schema).map(|o| (Member::Operator, o.oid)));
    inside.extend(tsobject::load(p)?.dictionaries.iter().filter(|d| d.schema == schema).map(|d| (Member::Dictionary, d.oid)));
    list.retain(|e| e.schema == schema || !e.members.is_disjoint(&inside));
    Ok(list)
}

pub fn drop_in_schema(w: &mut WriteView, env: Env, schema: &str) -> Result<()> {
    in_schema(w, schema)?.iter().try_for_each(|e| remove(w, env, e, true))
}

fn is_required(what: &str, by: &str) -> Error {
    let e = sql_err("2BP01", format!("cannot drop {what} because extension {by} requires it"));
    e.with_hint(format!("You can drop extension {by} instead."))
}

/// Funkcji rozszerzenia nie można usunąć ani podmienić osobno.
pub fn check_drop(f: &Function) -> Result<()> {
    match f.extension() {
        Some(name) => Err(is_required(&format!("function {}", f.display_signature()), name)),
        None => Ok(()),
    }
}

/// To samo dla typu, słownika albo operatora.
pub fn check_drop_member(p: &mut dyn PageRead, kind: Member, oid: u32, shown: impl Fn() -> String) -> Result<()> {
    match load(p)?.iter().find(|e| e.owns(kind, oid)) {
        Some(e) => Err(is_required(&shown(), &e.name)),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------- ALTER i COMMENT

pub fn alter(w: &mut WriteView, env: Env, name: &Name, action: &ExtensionAction) -> Result<()> {
    if let Some((_, version)) = BUILT_IN.iter().find(|b| b.0 == name.text) {
        return match action {
            ExtensionAction::Update(to) => update(&name.text, version, version, to.as_ref()),
            _ => Err(sql_err_at("0A000", format!("extension \"{}\" is built in and cannot be changed", name.text), name.pos)),
        };
    }
    let e = required(w, name)?;
    match action {
        ExtensionAction::Update(to) => {
            let newest = available(&e.name).map_or(e.version.as_str(), |a| a.version);
            update(&e.name, &e.version, newest, to.as_ref())
        }
        ExtensionAction::SetSchema(schema) => set_schema(w, env, e, schema),
        ExtensionAction::Member => Err(sql_err_at("0A000", "adding objects to an extension and removing them from it is not supported", name.pos)),
    }
}

/// Każde rozszerzenie ma na razie jedną wersję.
fn update(name: &str, installed: &str, newest: &str, to: Option<&Name>) -> Result<()> {
    let to = to.map_or(newest, |t| &t.text);
    if to != installed {
        return Err(sql_err("22023", format!("extension \"{name}\" has no update path from version \"{installed}\" to version \"{to}\"")));
    }
    notice("00000", format!("version \"{to}\" of extension \"{name}\" is already installed"));
    Ok(())
}

fn set_schema(w: &mut WriteView, env: Env, mut e: Extension, schema: &Name) -> Result<()> {
    let to = ddl::require_existing_schema(w, env, schema)?;
    if e.schema == to {
        return Ok(());
    }
    let _guard = privileges::trusted();
    let own = functions(w, &e)?;
    // przed resztą, jak w PostgreSQL
    for f in own.iter().filter(|f| f.schema != to) {
        if catalog::load_functions(&mut *w, &to, f.name())?.iter().any(|x| x.types().eq(f.types())) {
            return Err(sql_err_at("42723", format!("function {} already exists in schema \"{to}\"", f.signature()), schema.pos));
        }
    }
    let (records, texts, signs) = (types(w, &e)?, dictionaries(w, &e)?, operators(w, &e)?);
    for o in &signs {
        if o.schema != to && catalog::has_key(&mut *w, &operator::key(&to, &o.name, &o.types()))? {
            return Err(sql_err_at("42723", format!("operator {} already exists in schema \"{to}\"", o.signature()), schema.pos));
        }
    }
    let elsewhere = own.iter().find(|f| f.schema != e.schema).map(|f| format!("function {}", f.display_signature()));
    let elsewhere = elsewhere.or_else(|| records.iter().find(|t| t.schema() != e.schema).map(|t| format!("type {}", catalog::display_object(t.schema(), t.name()))));
    let elsewhere = elsewhere.or_else(|| signs.iter().find(|o| o.schema != e.schema).map(|o| format!("operator {}", o.signature())));
    if let Some(what) = elsewhere.or_else(|| texts.iter().find(|d| d.schema() != e.schema).map(TextObject::shown)) {
        let err = sql_err("0A000", format!("extension \"{}\" does not support SET SCHEMA", e.name));
        return Err(err.with_detail(format!("{what} is not in the extension's schema \"{}\".", e.schema)));
    }
    for t in records {
        ddl::move_type_to(w, env, &t, &to, schema.pos)?;
    }
    for d in &texts {
        tsobject::relocate(w, env, d, &to, d.name())?;
    }
    operator::set_schema_batch(w, env, &signs, &to)?;
    // jeszcze raz, bo zmienił się typ ich wierszy
    let functions = functions(w, &e)?;
    let mut moves = Moves::default();
    let mut in_views = Vec::new();
    for name in functions.iter().map(|f| f.name()).collect::<BTreeSet<_>>() {
        ddl::ranges::no_constructor(w, &to, &Name { text: name.into(), pos: schema.pos })?;
        let own: Vec<&Function> = functions.iter().filter(|f| f.name() == name).collect();
        let there = catalog::load_functions(&mut *w, &to, name)?;
        let mut others = catalog::load_functions(&mut *w, &e.schema, name)?;
        others.retain(|f| !e.owns(Member::Function, f.oid));
        // w tekstach jest sama nazwa, więc obok cudzych wariantów nie wiadomo, które wywołania poprawić
        if !there.is_empty() || !others.is_empty() {
            for f in own.into_iter().chain(&there).chain(&others) {
                if let Some(d) = routine::first_dependent(w, env, f)? {
                    let msg = format!("cannot move extension \"{}\" because other functions are named \"{name}\" and {d} uses one of them", e.name);
                    return Err(sql_err_at("0A000", msg, schema.pos));
                }
            }
            continue;
        }
        in_views.push(name);
        moves.objects.push((names::Kind::Function, [e.schema.clone(), name.into()], [to.clone(), name.into()]));
    }
    // wszystkie naraz: widok z dwiema funkcjami, z których jedna już zmieniła schemat, nie dałby się związać
    view::before_function_move(w, env, &in_views.iter().map(|n| ([&*e.schema, *n], [&*to, *n])).collect::<Vec<_>>())?;
    names::moved(w, &moves)?;
    for mut f in functions {
        catalog::drop_function(w, &f)?;
        operator::function_moved(w, &f, [&to, f.name()])?;
        let old = catalog::function_key(&f);
        f.schema.clone_from(&to);
        catalog::save_function(w, &f)?;
        privileges::moved(w, &old, &catalog::function_key(&f))?;
    }
    e.schema = to;
    save(w, &e)
}

/// `ALTER SCHEMA ... RENAME`; funkcje przenosi `ddl`.
pub fn schema_renamed(w: &mut WriteView, old: &str, new: &str) -> Result<()> {
    for mut e in load(&mut *w)?.into_iter().filter(|e| e.schema == old) {
        e.schema = new.into();
        save(w, &e)?;
    }
    Ok(())
}

pub fn comment(w: &mut WriteView, name: &Name, text: Comment) -> Result<()> {
    let mut e = required(w, name)?;
    e.comment = text;
    save(w, &e)
}

pub fn object(name: &str) -> Object {
    Object { kind: privileges::Kind::Extension, key: key(name), name: name.into() }
}
