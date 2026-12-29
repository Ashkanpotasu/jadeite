//! `ALTER DEFAULT PRIVILEGES` (0.13.0, 25a3): uprawnienia, z którymi powstają nowe obiekty roli.
//!
//! Wpis dla całej bazy zastępuje zwykłe uprawnienia domyślne (właściciel wszystko, PUBLIC `EXECUTE` i `USAGE`), a wpis dla schematu tylko do
//! nich dokłada. Istniejących obiektów żaden wpis nie zmienia.
//!
//! ```text
//! klucz [15] rola u32 BE, rodzaj u8 (1 tabele i widoki, 2 sekwencje, 3 funkcje, 4 typy, 5 schematy), schemat (pusty = cała baza)
//!   → [wersja u8 = 1][nadania jak we wpisie obiektu; pusta lista = nikt nic]
//! ```

use super::super::ast::{DefaultPrivileges, FutureKind};
use super::super::exec::Env;
use super::super::roles::change::resolve;
use super::change::{List, existing_schema, merge, right, right_name};
use super::*;
use crate::pager::WriteView;

pub(in crate::sql) const DEFAULTS_TAG: u8 = 15;
const DEFAULTS_VERSION: u8 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct Defaults {
    /// Czyich nowych obiektów to dotyczy.
    pub owner: u32,
    pub kind: Kind,
    /// `None` = cała baza.
    pub schema: Option<String>,
    pub list: Vec<Grant>,
}

const KINDS: [Kind; 5] = [Kind::Table, Kind::Sequence, Kind::Function, Kind::Type, Kind::Schema];

/// Rodzaj, pod którym zapisane są domyślne uprawnienia do takich obiektów.
fn stored_kind(kind: Kind) -> Option<Kind> {
    match kind {
        Kind::Table | Kind::View | Kind::MatView => Some(Kind::Table),
        Kind::Function | Kind::Procedure | Kind::Aggregate => Some(Kind::Function),
        Kind::Type | Kind::Domain => Some(Kind::Type),
        Kind::Sequence | Kind::Schema => Some(kind),
        Kind::Collation | Kind::Operator | Kind::TextConfig | Kind::TextDictionary | Kind::Extension | Kind::Database => None,
    }
}

fn malformed() -> Error {
    Error::Corruption("malformed default privileges in the catalog".into())
}

impl Defaults {
    fn key(&self) -> Vec<u8> {
        key(self.owner, self.kind, self.schema.as_deref())
    }

    /// Uprawnienia bez żadnego wpisu.
    fn plain(&self) -> Vec<Grant> {
        match self.schema {
            Some(_) => Vec::new(),
            None => plain(self.owner, self.kind),
        }
    }

    fn save<P: PageWrite>(&self, w: &mut P) -> Result<()> {
        let mut cat = BTree::new(&mut *w, Root::Catalog);
        if same(&self.list, &self.plain()) {
            cat.delete(&self.key())?;
        } else {
            let mut out = vec![DEFAULTS_VERSION];
            put_grants(&mut out, &self.list);
            cat.insert(&self.key(), &out)?;
        }
        w.header_mut().schema_version += 1;
        Ok(())
    }

    fn remove<P: PageWrite>(&self, w: &mut P) -> Result<()> {
        BTree::new(&mut *w, Root::Catalog).delete(&self.key())?;
        w.header_mut().schema_version += 1;
        Ok(())
    }

    /// Opis jak w PostgreSQL.
    pub fn describe(&self, roles: &Roles) -> Result<String> {
        let what = match self.kind {
            Kind::Table => "relations",
            Kind::Sequence => "sequences",
            Kind::Function => "functions",
            Kind::Type => "types",
            _ => "schemas",
        };
        let place = self.schema.as_ref().map_or(String::new(), |s| format!(" in schema {s}"));
        Ok(format!("default privileges on new {what} belonging to role {}{place}", roles.name_of(self.owner)?))
    }
}

fn key(owner: u32, kind: Kind, schema: Option<&str>) -> Vec<u8> {
    let kind = KINDS.iter().position(|k| *k == kind).map_or(0, |i| i as u8 + 1);
    [&[DEFAULTS_TAG], &owner.to_be_bytes()[..], &[kind], schema.unwrap_or_default().as_bytes()].concat()
}

fn plain(owner: u32, kind: Kind) -> Vec<Grant> {
    Access { owner, ..Access::default() }.grants(&Object { kind, key: Vec::new(), name: String::new() })
}

/// Te same nadania, choćby w innej kolejności?
fn same(a: &[Grant], b: &[Grant]) -> bool {
    a.len() == b.len() && a.iter().all(|g| b.contains(g))
}

pub(in crate::sql) fn decode(k: &[u8], v: &[u8]) -> Result<Defaults> {
    let mut r = Reader(k.strip_prefix(&[DEFAULTS_TAG]).ok_or_else(malformed)?);
    let owner = u32::from_be_bytes(r.array()?);
    let kind = *KINDS.get(usize::from(r.u8()?).wrapping_sub(1)).ok_or_else(malformed)?;
    let schema = std::str::from_utf8(r.0).map_err(|_| malformed())?;
    let schema = (!schema.is_empty()).then(|| schema.to_string());
    let mut r = Reader(v);
    if r.u8()? != DEFAULTS_VERSION || kind == Kind::Schema && schema.is_some() {
        return Err(malformed());
    }
    let list = read_grants(&mut r, kind.all())?;
    r.finish()?;
    let d = Defaults { owner, kind, schema, list };
    // wpis, który niczego nie zmienia, nigdy nie jest zapisywany
    if d.list.iter().any(|g| g.grantor != owner) || same(&d.list, &d.plain()) { Err(malformed()) } else { Ok(d) }
}

pub fn load(p: &mut dyn PageRead) -> Result<Vec<Defaults>> {
    let prefix = &[DEFAULTS_TAG];
    let mut it = Iter::new(Source::Borrowed(p), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(prefix_end(prefix));
    it.map(|entry| entry.and_then(|(k, v)| decode(&k, &v))).collect()
}

fn read<P: PageRead>(p: P, owner: u32, kind: Kind, schema: Option<&str>) -> Result<Option<Vec<Grant>>> {
    let k = key(owner, kind, schema);
    BTree::new(p, Root::Catalog).get(&k)?.map(|v| decode(&k, &v).map(|d| d.list)).transpose()
}

/// Uprawnienia nowego obiektu, który będzie należał do `owner`; `None` = zwykłe.
pub fn initial<P: PageRead>(p: &mut P, object: &[u8], owner: u32) -> Result<Option<Vec<Grant>>> {
    let Some(kind) = catalog::kind_of_key(object).and_then(stored_kind) else { return Ok(None) };
    let whole = read(&mut *p, owner, kind, None)?;
    let here = match catalog::schema_of_key(object) {
        Some(s) => read(&mut *p, owner, kind, Some(s))?,
        None => None,
    };
    if whole.is_none() && here.is_none() {
        return Ok(None);
    }
    let list = merge(whole.unwrap_or_else(|| plain(owner, kind)).into_iter().chain(here.into_iter().flatten()));
    Ok(Some(list).filter(|l| !same(l, &plain(owner, kind))))
}

pub fn alter(w: &mut WriteView, env: Env, s: &DefaultPrivileges) -> Result<()> {
    let roles = env.shared.objects.roles(&mut *w, env.private)?;
    let mut grantees = Vec::new();
    for r in &s.roles {
        grantees.push(r.as_ref().map_or(Ok(PUBLIC), |r| resolve(&roles, r).map(|r| r.id))?);
    }
    let (kind, what) = match s.on {
        FutureKind::Tables => (Kind::Table, "relation"),
        FutureKind::Sequences => (Kind::Sequence, "sequence"),
        FutureKind::Functions => (Kind::Function, "function"),
        FutureKind::Types => (Kind::Type, "type"),
        FutureKind::Schemas => (Kind::Schema, "schema"),
    };
    let mut privs = 0;
    for (name, columns) in &s.list {
        if !columns.is_empty() {
            return Err(sql_err("0LP01", "default privileges cannot be set for columns"));
        }
        let given = name.as_ref().map_or(Ok(kind.all()), right)?;
        if given & !kind.all() != 0 {
            return Err(sql_err("0LP01", format!("invalid privilege type {} for {what}", right_name(given & !kind.all()))));
        }
        privs |= given;
    }
    let me = acting().current;
    let owners = match s.owners.is_empty() {
        true => vec![me],
        false => s.owners.iter().map(|r| resolve(&roles, r).map(|r| r.id)).collect::<Result<_>>()?,
    };
    for owner in owners {
        if !roles.can(me, owner, Via::Usage) {
            return Err(sql_err("42501", "permission denied to change default privileges"));
        }
        let places = if s.schemas.is_empty() { vec![None] } else { s.schemas.iter().map(Some).collect() };
        for place in places {
            if let Some(n) = place {
                existing_schema(w, n)?;
                if kind == Kind::Schema {
                    return Err(sql_err("0LP01", "cannot use IN SCHEMA clause when using GRANT/REVOKE ON SCHEMAS"));
                }
            }
            if s.grant && s.option && grantees.contains(&PUBLIC) {
                return Err(sql_err("0LP01", "grant options can only be granted to roles"));
            }
            let mut d = Defaults { owner, kind, schema: place.map(|n| n.text.clone()), list: Vec::new() };
            let old = read(&mut *w, owner, kind, d.schema.as_deref())?.unwrap_or_else(|| d.plain());
            let mut list = List { roles: &roles, owner, list: old.clone() };
            for &grantee in &grantees {
                let options = if s.option || !s.grant { privs } else { 0 };
                if s.grant {
                    list.add(Grant { grantee, grantor: owner, privs, options })?;
                } else {
                    list.remove(&Grant { grantee, grantor: owner, privs: if s.option { 0 } else { privs }, options }, s.cascade)?;
                }
            }
            d.list = list.list;
            if !same(&old, &d.list) {
                d.save(w)?;
            }
        }
    }
    Ok(())
}

/// `DROP OWNED`: znikają wpisy tych ról i prawa, które im w cudzych wpisach nadano.
pub fn forget(w: &mut WriteView, roles: &Roles, ids: &[u32]) -> Result<()> {
    for mut d in load(&mut *w)? {
        if ids.contains(&d.owner) {
            d.remove(w)?;
        } else if d.list.iter().any(|g| ids.contains(&g.grantee)) {
            let mut list = List { roles, owner: d.owner, list: std::mem::take(&mut d.list) };
            list.forget(ids)?;
            d.list = list.list;
            d.save(w)?;
        }
    }
    Ok(())
}

/// Wpisy usuniętych schematów znikają razem z nimi.
pub fn tidy<P: PageWrite>(w: &mut P) -> Result<()> {
    for d in load(&mut *w)? {
        if let Some(s) = &d.schema
            && !catalog::schema_exists(&mut *w, s)?
        {
            d.remove(w)?;
        }
    }
    Ok(())
}

pub fn schema_renamed<P: PageWrite>(w: &mut P, old: &str, new: &str) -> Result<()> {
    for mut d in load(&mut *w)?.into_iter().filter(|d| d.schema.as_deref() == Some(old)) {
        d.remove(w)?;
        d.schema = Some(new.into());
        d.save(w)?;
    }
    Ok(())
}

/// Zgodność z rolami i schematami w pliku.
pub fn check(p: &mut dyn PageRead, roles: &Roles) -> Result<()> {
    for d in load(&mut *p)? {
        let known = |id: u32| id == PUBLIC || roles.by_id(id).is_some();
        if roles.by_id(d.owner).is_none() || d.list.iter().any(|g| !known(g.grantee)) {
            return Err(Error::Corruption("default privileges in the catalog reference a missing role".into()));
        }
        if let Some(s) = &d.schema
            && !catalog::schema_exists(&mut *p, s)?
        {
            return Err(Error::Corruption(format!("default privileges in the catalog belong to a missing schema \"{s}\"")));
        }
    }
    Ok(())
}
