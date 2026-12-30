//! Właściciele obiektów i uprawnienia do nich (0.13.0, 25a2). Leżą w katalogu osobno od opisów obiektów, więc baza, w której nikt nie
//! użył `GRANT` ani `OWNER TO`, nie ma ani jednego takiego wpisu. Brak wpisu = właścicielem jest administrator, a uprawnienia są domyślne.
//!
//! ```text
//! klucz [14] klucz obiektu w katalogu ([0] = baza) → [wersja u8 = 1][właściciel u32 LE]
//!   [0 = uprawnienia domyślne albo 1 + lista nadań][liczba kolumn varint] i na każdą, rosnąco: [nazwa][lista nadań]
//! lista nadań: [liczba varint] i na każde [komu u32 LE, 0xFFFFFFFF = PUBLIC][kto nadał u32 LE][uprawnienia u16 LE][z prawem nadawania u16 LE]
//! ```
//!
//! Uprawnienia czyta się tylko z listy nadań (właściciel może odebrać je sam sobie), ale właściciel zawsze może je nadawać, jak w PostgreSQL.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ops::Bound;

use super::tsobject::{self, What};
use super::catalog::{self, put_str};
use super::catalog::Table;
use super::codec::{Reader, put_varint};
use super::expr::Lookup;
use super::roles::{ADMIN, Roles, Via, acting};
use crate::btree::{BTree, Iter, Root, Source, prefix_end};
use crate::error::{Error, Result, sql_err};
use crate::pager::{PageRead, PageWrite};
use crate::sync::Arc;
use crate::sync::atomic::{AtomicBool, Ordering};

pub mod ask;
pub mod change;
pub mod ddl;
pub mod defaults;
pub mod lists;
pub mod owned;

pub(super) const ACCESS_TAG: u8 = 14;
const ACCESS_VERSION: u8 = 1;
/// Klucz bazy na miejscu klucza obiektu.
const DATABASE_KEY: &[u8] = &[0];

/// Każdy, także przyszłe role.
pub const PUBLIC: u32 = u32::MAX;

// uprawnienia
pub const SELECT: u16 = 1;
pub const INSERT: u16 = 1 << 1;
pub const UPDATE: u16 = 1 << 2;
pub const DELETE: u16 = 1 << 3;
pub const TRUNCATE: u16 = 1 << 4;
pub const REFERENCES: u16 = 1 << 5;
pub const TRIGGER: u16 = 1 << 6;
pub const MAINTAIN: u16 = 1 << 7;
pub const USAGE: u16 = 1 << 8;
pub const EXECUTE: u16 = 1 << 9;
pub const CREATE: u16 = 1 << 10;
pub const CONNECT: u16 = 1 << 11;
pub const TEMP: u16 = 1 << 12;

/// Uprawnienia, które można nadać na samych kolumnach.
pub const COLUMN: u16 = SELECT | INSERT | UPDATE | REFERENCES;

pub const NAMES: [(&str, u16); 13] = [
    ("SELECT", SELECT),
    ("INSERT", INSERT),
    ("UPDATE", UPDATE),
    ("DELETE", DELETE),
    ("TRUNCATE", TRUNCATE),
    ("REFERENCES", REFERENCES),
    ("TRIGGER", TRIGGER),
    ("MAINTAIN", MAINTAIN),
    ("USAGE", USAGE),
    ("EXECUTE", EXECUTE),
    ("CREATE", CREATE),
    ("CONNECT", CONNECT),
    ("TEMPORARY", TEMP),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Table,
    View,
    MatView,
    Sequence,
    Function,
    Procedure,
    Aggregate,
    Type,
    Domain,
    Collation,
    Operator,
    TextConfig,
    TextDictionary,
    Extension,
    Schema,
    Database,
}

impl Kind {
    /// Nazwa w błędach („permission denied for ...”, „must be owner of ...”).
    pub fn shown(self) -> &'static str {
        match self {
            Kind::Table => "table",
            Kind::View => "view",
            Kind::MatView => "materialized view",
            Kind::Sequence => "sequence",
            Kind::Function => "function",
            Kind::Procedure => "procedure",
            Kind::Aggregate => "aggregate",
            Kind::Type => "type",
            Kind::Domain => "domain",
            Kind::Collation => "collation",
            Kind::Operator => "operator",
            Kind::TextConfig => "text search configuration",
            Kind::TextDictionary => "text search dictionary",
            Kind::Extension => "extension",
            Kind::Schema => "schema",
            Kind::Database => "database",
        }
    }

    pub fn is_relation(self) -> bool {
        matches!(self, Kind::Table | Kind::View | Kind::MatView)
    }

    /// Wszystkie uprawnienia do takiego obiektu.
    pub fn all(self) -> u16 {
        match self {
            Kind::Table | Kind::View | Kind::MatView => SELECT | INSERT | UPDATE | DELETE | TRUNCATE | REFERENCES | TRIGGER | MAINTAIN,
            Kind::Sequence => SELECT | UPDATE | USAGE,
            Kind::Function | Kind::Procedure | Kind::Aggregate => EXECUTE,
            Kind::Type | Kind::Domain => USAGE,
            Kind::Schema => USAGE | CREATE,
            Kind::Database => CREATE | CONNECT | TEMP,
            Kind::Collation | Kind::Operator | Kind::TextConfig | Kind::TextDictionary | Kind::Extension => 0,
        }
    }
}

/// Obiekt, o którego uprawnienia pytamy.
#[derive(Debug, Clone, PartialEq)]
pub struct Object {
    pub kind: Kind,
    /// Klucz w katalogu.
    pub key: Vec<u8>,
    /// Nazwa bez schematu.
    pub name: String,
}

impl Object {
    pub fn table(t: &catalog::Table) -> Object {
        let kind = if t.materialized.is_some() { Kind::MatView } else { Kind::Table };
        Object { kind, key: catalog::table_key(&t.schema, &t.name), name: t.name.clone() }
    }

    /// Zwykła tabela o tej nazwie.
    pub fn table_named(schema: &str, name: &str) -> Object {
        Object { kind: Kind::Table, key: catalog::table_key(schema, name), name: name.into() }
    }

    /// Widok zmaterializowany ma uprawnienia przy swojej tabeli.
    pub fn view(v: &catalog::View) -> Object {
        match v.materialized {
            true => Object { kind: Kind::MatView, key: catalog::table_key(&v.schema, &v.name), name: v.name.clone() },
            false => Object { kind: Kind::View, key: catalog::view_key(&v.schema, &v.name), name: v.name.clone() },
        }
    }

    pub fn sequence(schema: &str, name: &str) -> Object {
        Object { kind: Kind::Sequence, key: catalog::sequence_key(schema, name), name: name.into() }
    }

    pub fn function(f: &super::routine::Function) -> Object {
        let kind = match (f.is_aggregate(), f.is_procedure()) {
            (true, _) => Kind::Aggregate,
            (_, true) => Kind::Procedure,
            _ => Kind::Function,
        };
        Object { kind, key: catalog::function_key(f), name: f.name().into() }
    }

    pub fn user_type(t: &catalog::UserType) -> Object {
        match t {
            catalog::UserType::Domain(d) => Object::type_at(Kind::Domain, &d.schema, &d.name),
            catalog::UserType::Range(r) => Object::range(r, false),
            catalog::UserType::Multirange(r) => Object::range(r, true),
            t => Object::type_at(Kind::Type, t.schema(), t.name()),
        }
    }

    /// Zakres użytkownika albo jego wielozakres, który właściciela i uprawnienia ma zawsze takie jak zakres.
    pub fn range(r: &super::range_type::RangeDef, multi: bool) -> Object {
        Object { kind: Kind::Type, key: catalog::type_key(&r.schema, &r.name), name: r.name_of(multi).into() }
    }

    pub fn type_at(kind: Kind, schema: &str, name: &str) -> Object {
        Object { kind, key: catalog::type_key(schema, name), name: name.into() }
    }

    pub fn collation(schema: &str, name: &str) -> Object {
        Object { kind: Kind::Collation, key: catalog::collation_key(schema, name), name: name.into() }
    }

    pub fn operator(o: &super::operator::Operator) -> Object {
        Object { kind: Kind::Operator, key: o.key(), name: o.name.clone() }
    }

    pub fn text(what: What, schema: &str, name: &str) -> Object {
        let kind = if what == What::Configuration { Kind::TextConfig } else { Kind::TextDictionary };
        Object { kind, key: what.key(schema, name), name: name.into() }
    }

    pub fn schema(name: &str) -> Object {
        Object { kind: Kind::Schema, key: catalog::schema_key(name), name: name.into() }
    }

    pub fn database() -> Object {
        Object { kind: Kind::Database, key: DATABASE_KEY.into(), name: super::system::CATALOG.into() }
    }

    /// Uprawnienia, które PUBLIC ma, dopóki ktoś ich nie zmieni.
    fn public(&self) -> u16 {
        match self.kind {
            Kind::Function | Kind::Procedure | Kind::Aggregate => EXECUTE,
            Kind::Type | Kind::Domain => USAGE,
            Kind::Schema if self.name == catalog::DEFAULT_SCHEMA => USAGE,
            Kind::Database => CONNECT | TEMP,
            _ => 0,
        }
    }
}

/// Uprawnienia nadane roli `grantee` przez `grantor`; `options` = te, które wolno nadawać dalej.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grant {
    pub grantee: u32,
    pub grantor: u32,
    pub privs: u16,
    pub options: u16,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Access {
    pub owner: u32,
    /// `None` = uprawnienia domyślne.
    pub acl: Option<Vec<Grant>>,
    pub columns: BTreeMap<String, Vec<Grant>>,
}

impl Access {
    /// Nadania do całego obiektu, także domyślne.
    pub fn grants(&self, o: &Object) -> Vec<Grant> {
        if let Some(acl) = &self.acl {
            return acl.clone();
        }
        let own = Grant { grantee: self.owner, grantor: self.owner, privs: o.kind.all(), options: 0 };
        let public = Grant { grantee: PUBLIC, grantor: self.owner, privs: o.public(), options: 0 };
        [own, public].into_iter().filter(|g| g.privs != 0).collect()
    }
}

/// Wpisy wszystkich obiektów, które mają innego właściciela niż administrator albo zmienione uprawnienia.
#[derive(Debug, Default, PartialEq)]
pub struct AccessMap(pub BTreeMap<Vec<u8>, Access>);

/// Uprawnienia jednej roli z list nadań (razem z rolami, do których należy).
fn granted(list: &[Grant], closure: &[u32]) -> u16 {
    list.iter().filter(|g| g.grantee == PUBLIC || closure.contains(&g.grantee)).fold(0, |p, g| p | g.privs)
}

impl AccessMap {
    pub fn of(&self, o: &Object) -> Access {
        self.0.get(&o.key).cloned().unwrap_or_default()
    }

    pub fn owner(&self, o: &Object) -> u32 {
        self.0.get(&o.key).map_or(ADMIN, |a| a.owner)
    }

    /// Czy rola ma prawa właściciela obiektu?
    pub fn owns(&self, roles: &Roles, who: u32, o: &Object) -> bool {
        roles.can(who, self.owner(o), Via::Usage)
    }

    /// Uprawnienia roli do całego obiektu.
    pub fn rights(&self, roles: &Roles, who: u32, o: &Object) -> u16 {
        if who != PUBLIC && roles.is_superuser(who) {
            return o.kind.all();
        }
        granted(&self.of(o).grants(o), &closure(roles, who))
    }

    /// Uprawnienia roli do jednej kolumny, także te z całej tabeli.
    pub fn column_rights(&self, roles: &Roles, who: u32, o: &Object, column: &str) -> u16 {
        let own = self.0.get(&o.key).and_then(|a| a.columns.get(column)).map_or(0, |l| granted(l, &closure(roles, who)));
        (self.rights(roles, who, o) | own) & COLUMN
    }

    /// Uprawnienia, które rola ma do co najmniej jednej kolumny (albo do całej tabeli).
    pub fn any_column(&self, roles: &Roles, who: u32, o: &Object) -> u16 {
        let closure = closure(roles, who);
        let own = self.0.get(&o.key).map_or(0, |a| a.columns.values().fold(0, |p, l| p | granted(l, &closure)));
        self.rights(roles, who, o) | own
    }

    /// Uprawnienia, które rola może nadawać dalej; właściciel zawsze wszystkie.
    pub fn grantable(&self, roles: &Roles, who: u32, o: &Object, column: Option<&str>) -> u16 {
        if who != PUBLIC && self.owns(roles, who, o) {
            return if column.is_some() { COLUMN } else { o.kind.all() };
        }
        let access = self.of(o);
        let closure = closure(roles, who);
        let options = |l: &[Grant]| l.iter().filter(|g| closure.contains(&g.grantee)).fold(0, |p, g| p | g.options);
        let whole = options(&access.grants(o));
        match column {
            Some(c) => (whole | access.columns.get(c).map_or(0, |l| options(l))) & COLUMN,
            None => whole,
        }
    }

    /// To samo dla co najmniej jednej kolumny.
    fn grantable_any(&self, roles: &Roles, who: u32, o: &Object) -> u16 {
        let columns = self.0.get(&o.key).into_iter().flat_map(|a| a.columns.keys());
        columns.fold(self.grantable(roles, who, o, None), |p, c| p | self.grantable(roles, who, o, Some(c)))
    }

    /// Zgodność z rolami i obiektami w pliku.
    pub fn check(&self, p: &mut dyn PageRead, roles: &Roles) -> Result<()> {
        for (key, a) in &self.0 {
            let bad = |what: &str| Error::Corruption(format!("privileges in the catalog {what} (object key {key:?})"));
            let known = |id: u32| id == PUBLIC || roles.by_id(id).is_some();
            let lists = a.acl.iter().chain(a.columns.values());
            if roles.by_id(a.owner).is_none() || lists.flatten().any(|g| !known(g.grantee) || g.grantor == PUBLIC || !known(g.grantor)) {
                return Err(bad("reference a missing role"));
            }
            match columns_of(&mut *p, key)? {
                None => return Err(bad("belong to a missing object")),
                Some(columns) if a.columns.keys().any(|c| !columns.contains(c)) => return Err(bad("reference a missing column")),
                Some(_) => {}
            }
        }
        for v in catalog::load_all_policies(p)? {
            if v.policy.iter().flat_map(|p| &p.roles).any(|&id| roles.by_id(id).is_none()) {
                return Err(Error::Corruption(format!("policy {:?} references a missing role", v.name)));
            }
        }
        Ok(())
    }
}

/// Role, z których uprawnień korzysta `who`; PUBLIC tylko ze swoich.
fn closure(roles: &Roles, who: u32) -> Vec<u32> {
    if who == PUBLIC { Vec::new() } else { roles.closure(who, Via::Usage) }
}

// ---------------------------------------------------------------- zapis w katalogu

fn malformed() -> Error {
    Error::Corruption("malformed privileges in the catalog".into())
}

fn entry_key(object: &[u8]) -> Vec<u8> {
    [&[ACCESS_TAG], object].concat()
}

fn put_grants(out: &mut Vec<u8>, list: &[Grant]) {
    put_varint(out, list.len() as u64);
    for g in list {
        out.extend(g.grantee.to_le_bytes());
        out.extend(g.grantor.to_le_bytes());
        out.extend(g.privs.to_le_bytes());
        out.extend(g.options.to_le_bytes());
    }
}

/// `allowed` = uprawnienia, które mają sens w tym miejscu.
fn read_grants(r: &mut Reader, allowed: u16) -> Result<Vec<Grant>> {
    let mut out: Vec<Grant> = Vec::new();
    for _ in 0..r.len()? {
        let (grantee, grantor) = (u32::from_le_bytes(r.array()?), u32::from_le_bytes(r.array()?));
        let (privs, options) = (u16::from_le_bytes(r.array()?), u16::from_le_bytes(r.array()?));
        let repeated = out.iter().any(|g| (g.grantee, g.grantor) == (grantee, grantor));
        if privs == 0 || privs & !allowed != 0 || options & !privs != 0 || grantee == PUBLIC && options != 0 || repeated {
            return Err(malformed());
        }
        out.push(Grant { grantee, grantor, privs, options });
    }
    Ok(out)
}

fn encode(a: &Access) -> Vec<u8> {
    let mut out = vec![ACCESS_VERSION];
    out.extend(a.owner.to_le_bytes());
    match &a.acl {
        Some(list) => {
            out.push(1);
            put_grants(&mut out, list);
        }
        None => out.push(0),
    }
    put_varint(&mut out, a.columns.len() as u64);
    for (name, list) in &a.columns {
        put_str(&mut out, name);
        put_grants(&mut out, list);
    }
    out
}

pub(super) fn decode(key: &[u8], data: &[u8]) -> Result<Access> {
    let kind = catalog::kind_of_key(key).or((key == DATABASE_KEY).then_some(Kind::Database)).ok_or_else(malformed)?;
    let mut r = Reader(data);
    if r.u8()? != ACCESS_VERSION {
        return Err(malformed());
    }
    let owner = u32::from_le_bytes(r.array()?);
    let acl = if r.bool()? { Some(read_grants(&mut r, kind.all())?) } else { None };
    let mut columns = BTreeMap::new();
    for _ in 0..r.len()? {
        let name = r.string()?;
        let list = read_grants(&mut r, COLUMN)?;
        let last = columns.last_key_value().map(|(k, _): (&String, _)| k);
        if !kind.is_relation() || list.is_empty() || last.is_some_and(|k| *k >= name) {
            return Err(malformed());
        }
        columns.insert(name, list);
    }
    r.finish()?;
    Ok(Access { owner, acl, columns })
}

/// Wpis z uszkodzonego pliku (`key` z rodzajem na początku) bez odwołań do ról, których już nie ma, i czy został cały. Obiekt po
/// zaginionym właścicielu przejmuje administrator, ale nikt nie zyskuje przez to praw, które wcześniej wynikały tylko z domyślnych.
pub(super) fn rescue(key: &[u8], data: &[u8], roles: &Roles) -> Option<(Vec<u8>, bool)> {
    let old = decode(key.strip_prefix(&[ACCESS_TAG])?, data).ok()?;
    let known = |id: u32| roles.by_id(id).is_some();
    let mut a = old.clone();
    if !known(a.owner) {
        a.owner = super::roles::ADMIN;
        a.acl.get_or_insert_default();
    }
    for list in a.acl.iter_mut().chain(a.columns.values_mut()) {
        list.retain(|g| (g.grantee == PUBLIC || known(g.grantee)) && known(g.grantor));
    }
    a.columns.retain(|_, list| !list.is_empty());
    Some((encode(&a), a == old))
}

pub fn load(p: &mut dyn PageRead) -> Result<AccessMap> {
    let prefix = &[ACCESS_TAG];
    let mut it = Iter::new(Source::Borrowed(p), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(prefix_end(prefix));
    let mut out = AccessMap::default();
    for entry in it {
        let (k, v) = entry?;
        // w uszkodzonym drzewie klucz może nie należeć do zakresu
        let key = k.strip_prefix(prefix).ok_or_else(malformed)?;
        out.0.insert(key.to_vec(), decode(key, &v)?);
    }
    Ok(out)
}

fn read<P: PageRead>(p: P, key: &[u8]) -> Result<Option<Access>> {
    BTree::new(p, Root::Catalog).get(&entry_key(key))?.map(|v| decode(key, &v)).transpose()
}

/// Zapisuje wpis obiektu; taki, który nie mówi nic nowego, znika z katalogu.
pub fn save<P: PageWrite>(p: &mut P, key: &[u8], a: &Access) -> Result<()> {
    let mut cat = BTree::new(&mut *p, Root::Catalog);
    if *a == Access::default() {
        cat.delete(&entry_key(key))?;
    } else {
        cat.insert(&entry_key(key), &encode(a))?;
    }
    p.header_mut().schema_version += 1; // uprawnienia siedzą w pamięci schematu
    Ok(())
}

fn remove<P: PageWrite>(p: &mut P, key: &[u8]) -> Result<()> {
    BTree::new(&mut *p, Root::Catalog).delete(&entry_key(key))?;
    p.header_mut().schema_version += 1;
    Ok(())
}

// ---------------------------------------------------------------- życie obiektów

/// Kolumny obiektu o tym kluczu (puste, gdy nie jest relacją); `None` = nie ma takiego obiektu.
pub(super) fn columns_of(p: &mut dyn PageRead, key: &[u8]) -> Result<Option<Vec<String>>> {
    match catalog::kind_of_key(key) {
        None => Ok((key == DATABASE_KEY).then(Vec::new)),
        Some(_) => catalog::columns_at(p, key),
    }
}

/// Po instrukcji, która mogła coś usunąć: wpisy nieistniejących obiektów i kolumn znikają. Dzięki temu żadna droga `DROP` i `CASCADE` nie
/// musi o nich pamiętać, a `CREATE OR REPLACE` niczego nie gubi.
pub fn tidy<P: PageWrite>(w: &mut P) -> Result<()> {
    for (key, mut a) in load(&mut *w)?.0 {
        match columns_of(&mut *w, &key)? {
            None => remove(w, &key)?,
            Some(columns) => {
                let before = a.columns.len();
                a.columns.retain(|c, _| columns.contains(c));
                if a.columns.len() != before {
                    save(w, &key, &a)?;
                }
            }
        }
    }
    defaults::tidy(w)
}

/// Obiekt zmienia klucz (nazwę albo schemat).
pub fn moved<P: PageWrite>(w: &mut P, from: &[u8], to: &[u8]) -> Result<()> {
    if from != to
        && let Some(a) = read(&mut *w, from)?
    {
        remove(w, from)?;
        save(w, to, &a)?;
    }
    Ok(())
}

/// `ALTER SCHEMA ... RENAME`: przenosi wpisy schematu i wszystkiego, co w nim jest.
pub fn schema_renamed<P: PageWrite>(w: &mut P, old: &str, new: &str) -> Result<()> {
    for key in load(&mut *w)?.0.into_keys() {
        if let Some(to) = catalog::key_in_schema(&key, old, new) {
            moved(w, &key, &to)?;
        }
    }
    defaults::schema_renamed(w, old, new)?;
    moved(w, &catalog::schema_key(old), &catalog::schema_key(new))
}

pub fn column_renamed<P: PageWrite>(w: &mut P, key: &[u8], old: &str, new: &str) -> Result<()> {
    if let Some(mut a) = read(&mut *w, key)?
        && let Some(list) = a.columns.remove(old)
    {
        a.columns.insert(new.into(), list);
        save(w, key, &a)?;
    }
    Ok(())
}

/// Nowy obiekt należy do roli, która go tworzy. Miejsce, które o tym zapomni, zostawia obiekt administratorowi.
pub fn created<P: PageWrite>(w: &mut P, key: &[u8]) -> Result<()> {
    created_for(w, key, acting().current)
}

pub fn created_for<P: PageWrite>(w: &mut P, key: &[u8], owner: u32) -> Result<()> {
    let acl = defaults::initial(w, key, owner)?;
    if owner == ADMIN && acl.is_none() { Ok(()) } else { save(w, key, &Access { owner, acl, ..Access::default() }) }
}

/// Sekwencja kolumny należy do właściciela tabeli, także gdy kolumnę dodaje ktoś inny (administrator).
pub fn follow<P: PageWrite>(w: &mut P, sequence: &[u8], table: &[u8]) -> Result<()> {
    if !catalog::has_key(&mut *w, table)? {
        return Ok(()); // tabela dopiero powstaje, w imieniu tej samej roli
    }
    let owner = read(&mut *w, table)?.map_or(ADMIN, |a| a.owner);
    let old = read(&mut *w, sequence)?.unwrap_or_default();
    if old.owner == owner {
        return Ok(());
    }
    let acl = defaults::initial(w, sequence, owner)?;
    save(w, sequence, &Access { owner, acl, ..Access::default() })
}

// ---------------------------------------------------------------- w czyim imieniu sprawdzamy

/// Czyje uprawnienia liczą się przy wiązaniu nazw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Guard {
    /// Bieżącej roli.
    Acting,
    /// Zapytanie widoku: tabele czyta jego właściciel, a funkcje woła bieżąca rola.
    Owner(u32),
    /// Zapytanie widoku z `security_invoker`: tabele też czyta bieżąca rola, ale o schematy nie pytamy, bo nazwy wybrał twórca widoku.
    Invoker,
    /// Tylko schematy: `CREATE VIEW` i sprawdzanie treści funkcji. Uprawnienia do tabel liczą się dopiero przy użyciu.
    Names,
    /// Zapisane wyrażenie (DEFAULT, CHECK domeny) liczone dla bieżącej roli: tylko funkcje i sekwencje, bo nazwy wybrał ten, kto je zapisał.
    Stored,
    /// Nic: silnik sam wiąże zapisane wyrażenia i cudze widoki.
    Trusted,
}

thread_local! {
    static GUARD: Cell<Guard> = const { Cell::new(Guard::Acting) };
}

/// Przywraca poprzedniego strażnika wątku.
pub struct Guarded(Guard);

impl Drop for Guarded {
    fn drop(&mut self) {
        GUARD.set(self.0);
    }
}

pub fn current() -> Guard {
    GUARD.get()
}

#[must_use]
pub fn guard(g: Guard) -> Guarded {
    Guarded(GUARD.replace(g))
}

/// Silnik działa we własnym imieniu.
#[must_use]
pub fn trusted() -> Guarded {
    guard(Guard::Trusted)
}

/// `CREATE VIEW` i `CREATE FUNCTION`.
#[must_use]
pub fn names() -> Guarded {
    guard(if GUARD.get() == Guard::Trusted { Guard::Trusted } else { Guard::Names })
}

/// Wiązanie zapisanego DEFAULT-a; praca silnika zostaje pracą silnika.
#[must_use]
pub fn stored() -> Guarded {
    guard(if GUARD.get() == Guard::Trusted { Guard::Trusted } else { Guard::Stored })
}

/// Zapytanie widoku `v`: jego tabele czyta właściciel albo (`security_invoker`) bieżąca rola, także pod innym widokiem.
pub fn as_owner(session: &dyn Lookup, v: &catalog::View) -> Result<Guarded> {
    let now = GUARD.get();
    Ok(guard(match now {
        Guard::Names | Guard::Stored | Guard::Trusted => now,
        Guard::Acting | Guard::Owner(_) | Guard::Invoker if v.options.invoker => Guard::Invoker,
        Guard::Acting | Guard::Owner(_) | Guard::Invoker => Guard::Owner(session.view_owner(v)?),
    }))
}

/// Kto musi mieć uprawnienie do tabeli; `None` = nikt (administrator albo praca silnika).
pub fn reader() -> Option<u32> {
    let who = match GUARD.get() {
        Guard::Acting | Guard::Invoker => acting().current,
        Guard::Owner(id) => id,
        Guard::Names | Guard::Stored | Guard::Trusted => return None,
    };
    (who != ADMIN).then_some(who)
}

/// Kto musi mieć `EXECUTE` i prawa do sekwencji: w widoku także ten, kto go czyta.
pub fn caller() -> Option<u32> {
    let who = acting().current;
    (who != ADMIN && matches!(GUARD.get(), Guard::Acting | Guard::Owner(_) | Guard::Invoker | Guard::Stored)).then_some(who)
}

/// Kto musi mieć `USAGE` do schematu nazwy podanej w instrukcji.
pub fn namer() -> Option<u32> {
    let who = acting().current;
    (who != ADMIN && matches!(GUARD.get(), Guard::Acting | Guard::Names)).then_some(who)
}

pub fn denied(o: &Object) -> Error {
    sql_err("42501", format!("permission denied for {} {}", o.kind.shown(), o.name))
}

pub fn not_owner(o: &Object) -> Error {
    sql_err("42501", format!("must be owner of {} {}", o.kind.shown(), o.name))
}

// ---------------------------------------------------------------- sprawdzanie przy wiązaniu

/// Role i uprawnienia, według których wiąże się instrukcję.
pub type Known = (Arc<Roles>, Arc<AccessMap>);

/// Kolumny, których bieżąca rola nie może czytać ([`catalog::Table::denied`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Denied {
    pub object: Object,
    pub columns: Vec<bool>,
    /// Czy instrukcja przeczytała jakąś kolumnę? Od tego zależy, które polityki sprawdzają zmieniane wiersze.
    pub read: Read,
}

/// Znacznik, który nie należy do opisu tabeli, więc każdy jest równy każdemu.
#[derive(Debug, Default)]
pub struct Read(AtomicBool);

impl Read {
    pub fn mark(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn get(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl Clone for Read {
    fn clone(&self) -> Read {
        Read(AtomicBool::new(self.get()))
    }
}

impl PartialEq for Read {
    fn eq(&self, _: &Read) -> bool {
        true
    }
}

/// Opis celu zmiany danych, w którym widać, czy instrukcja czyta jego kolumny ([`Denied::read`]).
pub fn watched(t: Arc<Table>, object: Object) -> Arc<Table> {
    if t.denied.is_some() {
        return t;
    }
    let columns = vec![false; t.columns.len()];
    Arc::new(Table { denied: Some(Arc::new(Denied { object, columns, read: Read::default() })), ..(*t).clone() })
}

/// Opis relacji, w którym zaznaczone są kolumny bez prawa `SELECT`; użycie takiej kolumny to 42501. `strict`: relacja z FROM, więc trzeba
/// móc czytać choć jedną kolumnę, nawet gdy zapytanie żadnej nie używa (`count(*)`).
pub fn readable(session: &dyn Lookup, o: impl FnOnce() -> Object, t: Arc<Table>, strict: bool) -> Result<Arc<Table>> {
    let Some(who) = reader() else { return Ok(t) };
    let Some((roles, access)) = session.access()? else { return Ok(t) };
    let object = o();
    if access.rights(&roles, who, &object) & SELECT != 0 {
        return Ok(t);
    }
    if strict && access.any_column(&roles, who, &object) & SELECT == 0 {
        return Err(denied(&object));
    }
    let columns = t.columns.iter().map(|c| access.column_rights(&roles, who, &object, &c.name) & SELECT == 0).collect();
    Ok(Arc::new(Table { denied: Some(Arc::new(Denied { object, columns, read: Read::default() })), ..(*t).clone() }))
}

/// Czytający widoku musi mieć `right` do całej relacji albo choć jednej kolumny (`FOR UPDATE`).
pub fn check_any(session: &dyn Lookup, o: &Object, right: u16) -> Result<()> {
    let Some(who) = reader() else { return Ok(()) };
    match session.access()? {
        Some((roles, access)) if access.any_column(&roles, who, o) & right == 0 => Err(denied(o)),
        _ => Ok(()),
    }
}

/// `EXECUTE` do funkcji użytkownika.
pub fn check_execute(session: &dyn Lookup, f: &super::routine::Function) -> Result<()> {
    let Some(who) = caller() else { return Ok(()) };
    let Some((roles, access)) = session.access()? else { return Ok(()) };
    let o = Object::function(f);
    if access.rights(&roles, who, &o) & EXECUTE == 0 { Err(denied(&o)) } else { Ok(()) }
}

/// Funkcja wbudowana tylko dla administratorów.
pub fn check_superuser(session: &dyn Lookup, function: &str) -> Result<()> {
    let Some(who) = caller() else { return Ok(()) };
    match session.access()? {
        Some((roles, _)) if !roles.is_superuser(who) => Err(sql_err("42501", format!("permission denied for function {function}"))),
        _ => Ok(()),
    }
}

/// Sekwencja użyta przez `nextval` (`USAGE | UPDATE`), `currval` (`USAGE | SELECT`) albo `setval` (`UPDATE`): wystarczy jedno z praw.
pub fn check_sequence(session: &dyn Lookup, s: &catalog::Sequence, any: u16) -> Result<()> {
    let Some(who) = caller() else { return Ok(()) };
    let Some((roles, access)) = session.access()? else { return Ok(()) };
    let o = Object::sequence(&s.schema, &s.name);
    if access.rights(&roles, who, &o) & any == 0 { Err(denied(&o)) } else { Ok(()) }
}

/// Zapisy przez jedną relację w imieniu jednej roli: celu instrukcji (bieżąca rola) albo relacji pod widokiem (właściciel widoku).
#[derive(Debug)]
pub struct Writes {
    object: Object,
    whole: u16,
    /// Prawa do kolejnych kolumn relacji.
    columns: Vec<u16>,
}

impl Writes {
    /// `None` = nie ma czego sprawdzać.
    pub fn of(session: &dyn Lookup, o: impl FnOnce() -> Object, t: &Table) -> Result<Option<Writes>> {
        let Some(who) = reader() else { return Ok(None) };
        let Some((roles, access)) = session.access()? else { return Ok(None) };
        let object = o();
        let whole = access.rights(&roles, who, &object);
        let columns = t.columns.iter().map(|c| access.column_rights(&roles, who, &object, &c.name)).collect();
        Ok(Some(Writes { object, whole, columns }))
    }

    /// Prawo do całej relacji (`DELETE`).
    pub fn whole(&self, right: u16) -> Result<()> {
        if self.whole & right == 0 { Err(denied(&self.object)) } else { Ok(()) }
    }

    /// Prawo do kolumny.
    pub fn column(&self, c: usize, right: u16) -> Result<()> {
        if self.columns[c] & right == 0 { Err(denied(&self.object)) } else { Ok(()) }
    }

    /// Prawo do choć jednej kolumny (`INSERT ... DEFAULT VALUES`).
    pub fn any(&self, right: u16) -> Result<()> {
        if (self.columns.iter().fold(self.whole, |a, c| a | c)) & right == 0 { Err(denied(&self.object)) } else { Ok(()) }
    }
}
