//! Rozszerzenia (0.15.0, 27d): `CREATE`, `ALTER` i `DROP EXTENSION`.
//!
//! Rozszerzenia piszemy sami i są wkompilowane w bibliotekę, ale ich funkcje istnieją w bazie dopiero po `CREATE EXTENSION`: wtedy trafiają do
//! katalogu jak zwykłe funkcje użytkownika (uprawnienia, schematy, zależności widoków i indeksów nie mają więc osobnego kodu), tylko zamiast
//! treści mają nazwę funkcji w Ruście ([`Def::id`]). To, co należy do rozszerzenia, zapisujemy numerami, bo te przeżywają `RENAME`.
//!
//! ```text
//! klucz [22] nazwa → [wersja u8 = 1][schemat][wersja rozszerzenia][liczba varint] × [rodzaj u8: 1 = funkcja][oid u32 LE] [komentarz][oid u32 LE]
//! ```

mod dmetaphone;
mod fuzzy;
mod sound;
mod uuid_ossp;

use std::collections::BTreeSet;
use std::ops::Bound as Limit;

use super::ast::{ArgMode, CreateExtension, ExtensionAction, Language, Name, ReturnType, Volatility};
use super::catalog::{self, Comment, put_str};
use super::codec::{Reader, put_varint};
use super::exec::{Env, set_detail};
use super::names::{self, Moves};
use super::privileges::{self, Object};
use super::roles::ADMIN;
use super::routine::{self, Function, Header, Notice, Param, Target};
use super::types::{DataType, Value};
use super::{ddl, operator, view};
use crate::btree::{BTree, Iter, Root, Source, prefix_end};
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::pager::{PageRead, PageWrite, WriteView};

pub const EXTENSION_TAG: u8 = 22;
const VERSION: u8 = 1;
const FUNCTION: u8 = 1;

/// Funkcja rozszerzenia. Zawsze `STRICT`: `eval` nie dostaje NULL-i.
pub struct Def {
    /// Nazwa jednoznaczna w rozszerzeniu; `rozszerzenie/id` jest treścią funkcji w katalogu, więc nie wolno jej zmienić.
    pub id: &'static str,
    pub name: &'static str,
    /// Nazwa (pusta = bez) i typ.
    pub args: &'static [(&'static str, DataType)],
    pub result: DataType,
    pub volatility: Volatility,
    /// Nazwa funkcji w C, którą PostgreSQL pokazuje w `pg_proc.prosrc`.
    pub symbol: &'static str,
    pub eval: fn(&[Value]) -> Result<Value>,
}

impl Def {
    const fn new(id: &'static str, name: &'static str, args: &'static [(&'static str, DataType)], result: DataType, eval: fn(&[Value]) -> Result<Value>) -> Def {
        Def { id, name, args, result, volatility: Volatility::Immutable, symbol: id, eval }
    }

    /// Czy opis z katalogu zgadza się z tą funkcją? `eval` polega na liczbie i typach argumentów.
    pub fn fits(&self, f: &Function) -> bool {
        f.strict && !f.set && f.return_type == ReturnType::Value(self.result) && f.params.len() == self.args.len() && f.types().eq(self.args.iter().map(|a| a.1))
    }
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
}

/// W kolejności nazw.
pub static AVAILABLE: [Available; 2] = [
    Available { name: "fuzzystrmatch", version: "1.2", comment: "determine similarities and distance between strings", functions: fuzzy::FUNCTIONS },
    Available { name: "uuid-ossp", version: "1.1", comment: "generate universally unique identifiers (UUIDs)", functions: uuid_ossp::FUNCTIONS },
];

/// Wersja pgvector, z którą sprawdzamy zgodność.
pub const VECTOR_VERSION: &str = "0.8.1";

/// Rozszerzenia włączone zawsze (nazwa, wersja): `CREATE EXTENSION` nic wtedy nie robi.
const BUILT_IN: [(&str, &str); 4] = [("vector", VECTOR_VERSION), ("plpgsql", "1.0"), ("btree_gist", "1.8"), ("btree_gin", "1.3")];

pub fn is_built_in(name: &str) -> bool {
    BUILT_IN.iter().any(|b| b.0 == name)
}

fn available(name: &str) -> Option<&'static Available> {
    AVAILABLE.iter().find(|a| a.name == name)
}

/// Funkcja zapisana w katalogu jako `rozszerzenie/id`.
pub fn function(body: &str) -> Option<&'static Def> {
    let (extension, id) = body.split_once('/')?;
    available(extension)?.functions.iter().find(|d| d.id == id)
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
    /// Numery funkcji, rosnąco.
    pub functions: BTreeSet<u32>,
    pub comment: Comment,
    pub oid: u32,
}

pub fn key(name: &str) -> Vec<u8> {
    [&[EXTENSION_TAG], name.as_bytes()].concat()
}

fn decode(k: &[u8], data: &[u8]) -> Result<Extension> {
    let corrupt = || Error::Corruption("malformed catalog entry of an extension".into());
    let name = k.strip_prefix(&[EXTENSION_TAG]).and_then(|n| std::str::from_utf8(n).ok()).filter(|n| !n.is_empty()).ok_or_else(corrupt)?;
    let mut r = Reader(data);
    if r.u8()? != VERSION {
        return Err(corrupt());
    }
    let (schema, version) = (r.string()?, r.string()?);
    let mut functions = BTreeSet::new();
    for _ in 0..r.len()? {
        if r.u8()? != FUNCTION || !functions.insert(catalog::read_oid(&mut r, &corrupt)?) {
            return Err(corrupt());
        }
    }
    let comment = catalog::read_comment(&mut r)?;
    let oid = catalog::read_oid(&mut r, &corrupt)?;
    if schema.is_empty() || !r.0.is_empty() {
        return Err(corrupt());
    }
    Ok(Extension { name: name.into(), schema, version, functions, comment, oid })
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
    put_varint(&mut out, e.functions.len() as u64);
    for f in &e.functions {
        out.push(FUNCTION);
        out.extend_from_slice(&f.to_le_bytes());
    }
    catalog::put_comment(&mut out, &e.comment);
    out.extend_from_slice(&oid.to_le_bytes());
    BTree::new(&mut *p, Root::Catalog).insert(&key(&e.name), &out)?;
    p.header_mut().schema_version += 1;
    Ok(())
}

fn members(p: &mut dyn PageRead, e: &Extension) -> Result<Vec<Function>> {
    Ok(catalog::load_all_functions(p)?.into_iter().filter(|f| e.functions.contains(&f.oid)).collect())
}

/// Zgodność rozszerzeń z funkcjami w pliku (dla `check_integrity`).
pub fn check(p: &mut dyn PageRead) -> Result<()> {
    let functions = catalog::load_all_functions(p)?;
    let list = load(p)?;
    for e in &list {
        let bad = |what: &str| Err(Error::Corruption(format!("extension {:?} {what}", e.name)));
        if available(&e.name).is_none() {
            return bad("is not known");
        }
        if !catalog::schema_exists(&mut *p, &e.schema)? {
            return bad("is in a missing schema");
        }
        let own: BTreeSet<u32> = functions.iter().filter(|f| f.extension() == Some(&e.name)).map(|f| f.oid).collect();
        if own != e.functions {
            return bad("does not match its functions");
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
    let functions = install(w, env, &c.name, found, &schema)?;
    save(w, &Extension { name: name.into(), schema, version: found.version.into(), functions, comment: Some(found.comment.into()), oid: 0 })?;
    privileges::created(w, &key(name))
}

/// Zapisuje funkcje rozszerzenia w katalogu i oddaje ich numery.
fn install(w: &mut WriteView, env: Env, name: &Name, found: &Available, schema: &str) -> Result<BTreeSet<u32>> {
    let _guard = privileges::trusted();
    let mut oids = BTreeSet::new();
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
        let params = d.args.iter().map(|(n, ty)| Param::new((*n).into(), *ty, ArgMode::In, None)).collect::<Result<Vec<_>>>()?;
        let head = Header { schema: schema.into(), name: d.name.into(), params, returns: ReturnType::Value(d.result), set: false, row_of: None };
        let mut f = Function::new(head, d.volatility, true, Language::Native, format!("{}/{}", found.name, d.id))?;
        f.oid = catalog::assigned(w, 0)?;
        catalog::save_function(w, &f)?;
        // jak w PostgreSQL należą do administratora, więc rola, która włączyła rozszerzenie, nie może ich zmieniać
        privileges::created_for(w, &catalog::function_key(&f), ADMIN)?;
        oids.insert(f.oid);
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
    Ok(oids)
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
    let functions = members(w, e)?;
    let mut lines = Vec::new();
    for f in &functions {
        let list = routine::dependents(w, env, Target::Function(f))?;
        match cascade {
            true => routine::drop_list(w, env, &list)?,
            false => lines.extend(list.iter().map(|d| format!("{d} depends on function {}", f.display_signature()))),
        }
    }
    if !lines.is_empty() {
        let mut err = sql_err("2BP01", format!("cannot drop extension {} because other objects depend on it", e.name));
        set_detail(&mut err, lines.join("\n"));
        return Err(err.with_hint(ddl::CASCADE_HINT));
    }
    for f in &functions {
        catalog::drop_function(w, f)?;
    }
    BTree::new(&mut *w, Root::Catalog).delete(&key(&e.name))?;
    w.header_mut().schema_version += 1;
    Ok(())
}

/// To samo dla rozszerzenia o tym kluczu w katalogu, jeśli jeszcze jest (`DROP OWNED`).
pub fn remove_key(w: &mut WriteView, env: Env, k: &[u8]) -> Result<()> {
    match BTree::new(&mut *w, Root::Catalog).get(k)? {
        Some(data) => remove(w, env, &decode(k, &data)?, true),
        None => Ok(()),
    }
}

/// Rozszerzenia, których nie można oddzielić od schematu: leżą w nim albo mają w nim funkcję.
pub fn in_schema(p: &mut dyn PageRead, schema: &str) -> Result<Vec<Extension>> {
    let mut list = load(&mut *p)?;
    if list.is_empty() {
        return Ok(list);
    }
    let inside: BTreeSet<u32> = catalog::load_functions_in(p, schema)?.iter().map(|f| f.oid).collect();
    list.retain(|e| e.schema == schema || !e.functions.is_disjoint(&inside));
    Ok(list)
}

pub fn drop_in_schema(w: &mut WriteView, env: Env, schema: &str) -> Result<()> {
    in_schema(w, schema)?.iter().try_for_each(|e| remove(w, env, e, true))
}

/// Funkcji rozszerzenia nie można usunąć ani podmienić osobno.
pub fn check_drop(f: &Function) -> Result<()> {
    let Some(name) = f.extension() else { return Ok(()) };
    let e = sql_err("2BP01", format!("cannot drop function {} because extension {name} requires it", f.display_signature()));
    Err(e.with_hint(format!("You can drop extension {name} instead.")))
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
    let functions = members(w, &e)?;
    // przed resztą, jak w PostgreSQL
    for f in functions.iter().filter(|f| f.schema != to) {
        if catalog::load_functions(&mut *w, &to, f.name())?.iter().any(|x| x.types().eq(f.types())) {
            return Err(sql_err_at("42723", format!("function {} already exists in schema \"{to}\"", f.signature()), schema.pos));
        }
    }
    if let Some(f) = functions.iter().find(|f| f.schema != e.schema) {
        let err = sql_err("0A000", format!("extension \"{}\" does not support SET SCHEMA", e.name));
        return Err(err.with_detail(format!("function {} is not in the extension's schema \"{}\".", f.display_signature(), e.schema)));
    }
    let mut moves = Moves::default();
    for name in functions.iter().map(|f| f.name()).collect::<BTreeSet<_>>() {
        ddl::ranges::no_constructor(w, &to, &Name { text: name.into(), pos: schema.pos })?;
        let own: Vec<&Function> = functions.iter().filter(|f| f.name() == name).collect();
        let there = catalog::load_functions(&mut *w, &to, name)?;
        let mut others = catalog::load_functions(&mut *w, &e.schema, name)?;
        others.retain(|f| !e.functions.contains(&f.oid));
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
        view::before_function_move(w, env, [&e.schema, name], [&to, name])?;
        moves.objects.push((names::Kind::Function, [e.schema.clone(), name.into()], [to.clone(), name.into()]));
    }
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
