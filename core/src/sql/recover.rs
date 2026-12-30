//! Odzyskiwanie katalogu SQL, wierszy tabel oraz odbudowa indeksów (kroki `29d`, `29e`).
//!
//! Dwustopniowe odzyskiwanie katalogu:
//! - Etap 1: odporne przejście drzewa `catalog_root` ze strony 0.
//! - Etap 2 (awaryjny): jeśli strona 0 jest uszkodzona, `catalog_root == 0` albo etap 1 trafił na uszkodzenie,
//!   skanuje wszystkie nielistowe (nie-freelist) strony liści w pliku; najpierw bez odczytu overflow sprawdza
//!   surowe klucze (`btree::leaf_keys_match`), a dopiero potem przyjmuje te liście, których **każda** komórka
//!   przechodzi ścisłą walidację wpisu katalogu.

mod orphans;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::catalog::{
    self, COLLATION_TAG, FIRST_OID, FUNCTION_TAG, NEXT_ID, NEXT_OID, Origin, POLICY_TAG,
    PUBLIC_OID, RANGE_VERSION, SCHEMA_MARKER, SEQUENCE_TAG, TABLE_TAG, TABLE_VERSION,
    TYPE_ID_TAG, TYPE_KIND_BASE, TYPE_KIND_COMPOSITE, TYPE_KIND_DOMAIN, TYPE_KIND_ENUM,
    TYPE_KIND_MULTIRANGE, TYPE_KIND_RANGE, TYPE_TAG, VIEW_TAG,
};
use super::codec::{self, Reader};
use super::collation::CollationDef;
use super::domain;
use super::enum_type;
use super::extension::{self, EXTENSION_TAG, Member};
use super::foreign;
use super::gin::Ops;
use super::inherit;
use super::operator::{self, LINKS, OPERATOR_TAG};
use super::partition;
use super::privileges::defaults::{self, DEFAULTS_TAG};
use super::privileges::{self, ACCESS_TAG};
use super::range;
use super::roles::{self, MEMBER_TAG, ROLE_TAG};
use super::routine::Host;
use super::run;
use super::settings::Settings;
use super::trigger;
use super::tsobject::{self, CONFIG_TAG, CONTENT_TAG, DICTIONARY_TAG};
use super::exec::ColumnInfo;
use super::types::Value;
use super::zone;
use crate::Db;
use crate::btree::{self, BTree, Root, Source};
use crate::error::Result;
use crate::page::{OFF_TYPE, PAGE_SIZE, PageId, PageType};
use crate::recover::{KvTree, Recovered, SourceImage};
use crate::sync::Arc;

const ROW_BATCH: usize = 2000;
const BATCH_BYTES: usize = 16 * 1024 * 1024;
const NAMED_OIDS: u32 = 1 << 30;
const MAX_COLUMNS: usize = 1600;

/// Szybki filtr surowych kluczy katalogu dla etapu 2 (bez czytania łańcuchów overflow).
fn is_valid_catalog_key(k: &[u8]) -> bool {
    let Some(&tag) = k.first() else { return false };
    match tag {
        1 => k == NEXT_ID,
        TABLE_TAG | SEQUENCE_TAG | 4 | VIEW_TAG | COLLATION_TAG | CONFIG_TAG | DICTIONARY_TAG => {
            catalog::entry_pair(k, tag).is_ok_and(|(s, n)| !s.is_empty() && !n.is_empty())
        }
        5 | TYPE_ID_TAG | CONTENT_TAG => k.len() == 5,
        FUNCTION_TAG | OPERATOR_TAG => catalog::parts_of_key(k).is_ok_and(|(s, rest)| !s.is_empty() && !rest.is_empty()),
        9 => k == SCHEMA_MARKER || std::str::from_utf8(&k[1..]).is_ok_and(|s| !s.is_empty()),
        TYPE_TAG => catalog::entry_pair(k, TYPE_TAG).is_ok_and(|(s, n)| !s.is_empty() && !n.is_empty()),
        ROLE_TAG | POLICY_TAG | EXTENSION_TAG => std::str::from_utf8(&k[1..]).is_ok_and(|s| !s.is_empty()),
        MEMBER_TAG => k.len() == 13,
        ACCESS_TAG => k.len() >= 2,
        DEFAULTS_TAG => k.len() >= 6,
        17 => k == NEXT_OID,
        _ => false,
    }
}

/// Strukturalna kontrola wpisu tabeli, gdy `decode_table_in(..., None)` nie powiodło się przez odwołanie
/// do ENUM-a, własnego sortowania lub domeny (w etapie 2 katalog nie jest jeszcze załadowany).
fn is_structurally_valid_table_blob(v: &[u8]) -> bool {
    let mut r = Reader(v);
    let Ok(ver) = r.u8() else { return false };
    if !(1..=TABLE_VERSION).contains(&ver) {
        return false;
    }
    let Ok(id_bytes) = r.array::<4>() else { return false };
    if u32::from_le_bytes(id_bytes) == 0 {
        return false;
    }
    if r.array::<8>().is_err() {
        return false;
    }
    let Ok(ncols) = r.len() else { return false };
    if ncols > MAX_COLUMNS {
        return false;
    }
    for _ in 0..ncols {
        let Ok(cname) = r.string() else { return false };
        if cname.is_empty() {
            return false;
        }
        if catalog::read_type(&mut r).is_none() {
            return false;
        }
        let Ok(flags) = r.u8() else { return false };
        if flags & catalog::HAS_DEFAULT != 0 && r.string().is_err() {
            return false;
        }
        if flags & catalog::HAS_SEQUENCE != 0 && r.string().is_err() {
            return false;
        }
        if flags & catalog::HAS_COLLATION != 0 && r.string().is_err() {
            return false;
        }
    }
    if r.string().is_err() {
        return false;
    }
    let Ok(pk_len) = r.len() else { return false };
    if pk_len > ncols {
        return false;
    }
    for _ in 0..pk_len {
        let Ok(c) = r.len() else { return false };
        if c >= ncols {
            return false;
        }
    }
    true
}

/// Ścisła walidacja pojedynczej pary `(k, v)` jako wpisu katalogu SQL (dla skanu awaryjnego etapu 2).
fn is_valid_catalog_entry(k: &[u8], v: &[u8]) -> bool {
    let Some(&tag) = k.first() else { return false };
    match tag {
        1 => k == NEXT_ID && v.len() == 4,
        TABLE_TAG => {
            let Ok((schema, name)) = catalog::entry_pair(k, TABLE_TAG) else { return false };
            if schema.is_empty() || name.is_empty() {
                return false;
            }
            catalog::decode_table_in(schema, name, v, None).is_ok() || is_structurally_valid_table_blob(v)
        }
        SEQUENCE_TAG => {
            let Ok((schema, name)) = catalog::entry_pair(k, SEQUENCE_TAG) else { return false };
            if schema.is_empty() || name.is_empty() {
                return false;
            }
            let mut r = Reader(v);
            let Ok(ver) = r.u8() else { return false };
            if !(1..=3).contains(&ver) {
                return false;
            }
            r.array::<4>().is_ok()
                && r.array::<8>().is_ok()
                && r.array::<8>().is_ok()
                && r.array::<8>().is_ok()
                && r.array::<8>().is_ok()
                && r.u8().is_ok()
        }
        4 => {
            let Ok((schema, name)) = catalog::entry_pair(k, 4) else { return false };
            !schema.is_empty() && !name.is_empty() && std::str::from_utf8(v).is_ok() && !v.is_empty()
        }
        5 => k.len() == 5 && v.len() == 9 && v[8] <= 1,
        VIEW_TAG => {
            let Ok((schema, name)) = catalog::entry_pair(k, VIEW_TAG) else { return false };
            !schema.is_empty() && !name.is_empty() && catalog::decode_view(schema, name, v).is_ok()
        }
        COLLATION_TAG => {
            let Ok((schema, name)) = catalog::entry_pair(k, COLLATION_TAG) else { return false };
            !schema.is_empty() && !name.is_empty() && CollationDef::decode(schema, name, v).is_ok()
        }
        FUNCTION_TAG => catalog::decode_function(k, v).is_ok(),
        9 => {
            if k == SCHEMA_MARKER {
                return v == [1];
            }
            let Ok(name) = std::str::from_utf8(&k[1..]) else { return false };
            !name.is_empty() && catalog::schema_entry(name, v).is_ok()
        }
        TYPE_TAG => {
            let Ok((schema, name)) = catalog::entry_pair(k, TYPE_TAG) else { return false };
            if schema.is_empty() || name.is_empty() {
                return false;
            }
            match v.get(1) {
                Some(&TYPE_KIND_ENUM) => catalog::decode_enum(schema, name, v).is_ok(),
                Some(&TYPE_KIND_DOMAIN) => catalog::decode_domain_raw(schema, name, v).is_ok(),
                Some(&TYPE_KIND_COMPOSITE) => catalog::decode_composite(schema, name, v).is_ok(),
                Some(&TYPE_KIND_RANGE) => v.first() == Some(&RANGE_VERSION) && v.len() >= 10,
                Some(&TYPE_KIND_MULTIRANGE) => v.first() == Some(&RANGE_VERSION) && v.len() == 6,
                Some(&TYPE_KIND_BASE) => catalog::decode_base(schema, name, v).is_ok(),
                _ => false,
            }
        }
        TYPE_ID_TAG => {
            if k.len() != 5 {
                return false;
            }
            v.iter().position(|&b| b == 0).is_some_and(|sep| {
                sep > 0
                    && sep + 1 < v.len()
                    && std::str::from_utf8(&v[..sep]).is_ok()
                    && std::str::from_utf8(&v[sep + 1..]).is_ok()
            })
        }
        ROLE_TAG => {
            let Ok(name) = std::str::from_utf8(&k[1..]) else { return false };
            !name.is_empty() && roles::decode(name, v).is_ok()
        }
        MEMBER_TAG => k.len() == 13 && v.len() == 1 && v[0] <= 7,
        ACCESS_TAG => privileges::decode(k, v).is_ok(),
        DEFAULTS_TAG => defaults::decode(k, v).is_ok(),
        POLICY_TAG => {
            let Ok(name) = std::str::from_utf8(&k[1..]) else { return false };
            !name.is_empty() && catalog::decode_policy(name, v).is_ok()
        }
        17 => k == NEXT_OID && v.len() == 4,
        OPERATOR_TAG => operator::decode(k, v).is_ok(),
        CONFIG_TAG => {
            let Ok((schema, name)) = catalog::entry_pair(k, CONFIG_TAG) else { return false };
            !schema.is_empty() && !name.is_empty() && tsobject::decode_config(schema, name, v).is_ok()
        }
        DICTIONARY_TAG => {
            let Ok((schema, name)) = catalog::entry_pair(k, DICTIONARY_TAG) else { return false };
            !schema.is_empty() && !name.is_empty() && tsobject::decode_dictionary(schema, name, v).is_ok()
        }
        CONTENT_TAG => k.len() == 5 && !v.is_empty(),
        EXTENSION_TAG => extension::decode(k, v).is_ok(),
        _ => false,
    }
}

/// Wstępnie zbiera najwyższe OID-y i numery obiektów ze wszystkich surowych wpisów katalogu,
/// zanim `create_schema` zacznie przydzielać nowe OID-y (naprawa #4 i #11).
fn scan_max_counters(raw: &BTreeMap<Vec<u8>, Vec<u8>>) -> (u32, u32) {
    let mut max_oid = FIRST_OID;
    let mut max_id = 1u32;
    if let Some(b) = raw.get(NEXT_ID)
        && b.len() == 4
    {
        max_id = max_id.max(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    }
    if let Some(b) = raw.get(NEXT_OID)
        && b.len() == 4
    {
        track_oid(&mut max_oid, u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    }
    for (k, v) in raw {
        match k.first().copied() {
            Some(9) if k != SCHEMA_MARKER => {
                if let Ok(name) = std::str::from_utf8(&k[1..])
                    && let Ok((oid, _)) = catalog::schema_entry(name, v)
                {
                    track_oid(&mut max_oid, oid);
                }
            }
            Some(ROLE_TAG) => {
                if let Ok(name) = std::str::from_utf8(&k[1..])
                    && let Ok(r) = roles::decode(name, v)
                {
                    max_id = max_id.max(r.id.saturating_add(1));
                }
            }
            Some(EXTENSION_TAG) => {
                if let Ok(e) = extension::decode(k, v) {
                    track_oid(&mut max_oid, e.oid);
                }
            }
            Some(COLLATION_TAG) => {
                if let Ok((s, n)) = catalog::entry_pair(k, COLLATION_TAG)
                    && let Ok(c) = CollationDef::decode(s, n, v)
                {
                    track_oid(&mut max_oid, c.oid);
                }
            }
            Some(TYPE_TAG) => {
                if let Ok((s, n)) = catalog::entry_pair(k, TYPE_TAG) {
                    match v.get(1) {
                        Some(&TYPE_KIND_ENUM) => {
                            if let Ok(d) = catalog::decode_enum(s, n, v) {
                                track_oid(&mut max_oid, d.oid);
                                max_id = max_id.max(d.id.saturating_add(1));
                            }
                        }
                        Some(&TYPE_KIND_DOMAIN) => {
                            if let Ok(mut d) = catalog::decode_domain_raw(s, n, v) {
                                max_id = max_id.max(d.id.saturating_add(1));
                                for o in d.oids() {
                                    track_oid(&mut max_oid, *o);
                                }
                            }
                        }
                        Some(&TYPE_KIND_COMPOSITE) => {
                            if let Ok(d) = catalog::decode_composite(s, n, v) {
                                track_oid(&mut max_oid, d.oid);
                                max_id = max_id.max(d.id.saturating_add(1));
                            }
                        }
                        Some(&TYPE_KIND_BASE) => {
                            if let Ok(d) = catalog::decode_base(s, n, v) {
                                track_oid(&mut max_oid, d.oid);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some(CONFIG_TAG) => {
                if let Ok((s, n)) = catalog::entry_pair(k, CONFIG_TAG)
                    && let Ok(cfg) = tsobject::decode_config(s, n, v)
                {
                    track_oid(&mut max_oid, cfg.oid);
                }
            }
            Some(DICTIONARY_TAG) => {
                if let Ok((s, n)) = catalog::entry_pair(k, DICTIONARY_TAG)
                    && let Ok(d) = tsobject::decode_dictionary(s, n, v)
                {
                    track_oid(&mut max_oid, d.oid);
                }
            }
            Some(FUNCTION_TAG) => {
                if let Ok(f) = catalog::decode_function(k, v) {
                    track_oid(&mut max_oid, f.oid);
                }
            }
            Some(OPERATOR_TAG) => {
                if let Ok(op) = operator::decode(k, v) {
                    track_oid(&mut max_oid, op.oid);
                }
            }
            Some(VIEW_TAG) => {
                if let Ok((s, n)) = catalog::entry_pair(k, VIEW_TAG)
                    && let Ok(mut view) = catalog::decode_view(s, n, v)
                {
                    for o in view.oids() {
                        track_oid(&mut max_oid, *o);
                    }
                }
            }
            Some(POLICY_TAG) => {
                if let Ok(name) = std::str::from_utf8(&k[1..])
                    && let Ok(mut pol) = catalog::decode_policy(name, v)
                {
                    for o in pol.oids() {
                        track_oid(&mut max_oid, *o);
                    }
                }
            }
            _ => {}
        }
    }
    (max_id, max_oid)
}

/// Usuwa z tabeli niespójne odwołania dziedziczenia (`parents`, `children`, `c.inherited`, `Origin::Parent`),
/// tak aby `inherit::check` przechodziło po utracie rodzica lub dziecka (naprawa #9).
fn sanitize_inheritance(tables: &mut [catalog::Table], stats: &mut Recovered) {
    let mut by_name: HashMap<(String, String), usize> =
        tables.iter().enumerate().map(|(i, t)| ((t.schema.clone(), t.name.clone()), i)).collect();

    loop {
        let mut changed = false;
        // 1. Jednostronne relacje rodzic <-> dziecko.
        let snapshot_parents: HashMap<(String, String), HashSet<(String, String)>> = tables
            .iter()
            .map(|t| ((t.schema.clone(), t.name.clone()), t.parents.iter().cloned().collect()))
            .collect();
        let snapshot_children: HashMap<(String, String), HashSet<(String, String)>> = tables
            .iter()
            .map(|t| ((t.schema.clone(), t.name.clone()), t.children.iter().cloned().collect()))
            .collect();

        for t in tables.iter_mut() {
            let me = (t.schema.clone(), t.name.clone());
            let before_p = t.parents.len();
            t.parents.retain(|p| snapshot_children.get(p).is_some_and(|cs| cs.contains(&me)));
            if t.parents.len() < before_p {
                stats.warn(format!(
                    "removed {} lost parent table(s) from INHERITS of \"{}.{}\"",
                    before_p - t.parents.len(),
                    t.schema,
                    t.name
                ));
                changed = true;
            }
            let before_c = t.children.len();
            t.children.retain(|c| snapshot_parents.get(c).is_some_and(|ps| ps.contains(&me)));
            if t.children.len() < before_c {
                stats.warn(format!(
                    "removed {} inconsistent child table(s) from \"{}.{}\"",
                    before_c - t.children.len(),
                    t.schema,
                    t.name
                ));
                changed = true;
            }
        }

        // 2. Zgodność kolumn i ograniczeń CHECK z każdym rodzicem.
        let mut detach: Vec<(usize, (String, String))> = Vec::new();
        for (idx, t) in tables.iter().enumerate() {
            for p in &t.parents {
                let Some(&pi) = by_name.get(p) else {
                    detach.push((idx, p.clone()));
                    continue;
                };
                let up = &tables[pi];
                let cols_ok = up.columns.iter().all(|c| {
                    t.column(&c.name).map(|i| &t.columns[i]).is_some_and(|own| {
                        own.ty == c.ty
                            && own.generated == c.generated
                            && own.is_virtual == c.is_virtual
                            && (own.not_null || !c.not_null || c.null_no_inherit)
                    })
                });
                let checks_ok = up.checks.iter().all(|k| {
                    k.no_inherit || t.checks.iter().any(|x| x.name == k.name && x.origin != Origin::Own)
                });
                if !cols_ok || !checks_ok {
                    detach.push((idx, p.clone()));
                }
            }
        }
        if !detach.is_empty() {
            for (ci, p) in detach {
                let child_key = (tables[ci].schema.clone(), tables[ci].name.clone());
                let before = tables[ci].parents.len();
                tables[ci].parents.retain(|x| x != &p);
                if tables[ci].parents.len() < before {
                    stats.warn(format!(
                        "detached table \"{}.{}\" from incompatible parent \"{}.{}\"",
                        child_key.0, child_key.1, p.0, p.1
                    ));
                    changed = true;
                }
                if let Some(&pi) = by_name.get(&p) {
                    tables[pi].children.retain(|c| c != &child_key);
                }
            }
        }

        // 3. Wyczyść `c.inherited` oraz `Origin::Parent` na kolumnach/CHECK-ach bez żywego rodzica.
        let parent_cols: HashMap<(String, String), HashSet<String>> = tables
            .iter()
            .map(|t| {
                (
                    (t.schema.clone(), t.name.clone()),
                    t.columns.iter().map(|c| c.name.clone()).collect(),
                )
            })
            .collect();
        let parent_checks: HashMap<(String, String), HashSet<String>> = tables
            .iter()
            .map(|t| {
                (
                    (t.schema.clone(), t.name.clone()),
                    t.checks.iter().filter(|k| !k.no_inherit).map(|k| k.name.clone()).collect(),
                )
            })
            .collect();

        for t in tables.iter_mut() {
            for c in &mut t.columns {
                if c.inherited
                    && !t.parents.iter().any(|p| parent_cols.get(p).is_some_and(|cs| cs.contains(&c.name)))
                {
                    c.inherited = false;
                }
            }
            for k in &mut t.checks {
                if k.origin == Origin::Parent
                    && !t.parents.iter().any(|p| parent_checks.get(p).is_some_and(|ks| ks.contains(&k.name)))
                {
                    k.origin = Origin::Own;
                }
            }
        }

        if !changed {
            // Ostatnia weryfikacja przez `inherit::check`.
            let snapshot: Vec<catalog::Table> = tables.to_vec();
            let map: HashMap<(&str, &str), &catalog::Table> =
                snapshot.iter().map(|t| ((t.schema.as_str(), t.name.as_str()), t)).collect();
            let mut bad = Vec::new();
            for (i, t) in snapshot.iter().enumerate() {
                if inherit::check(t, &|s, n| map.get(&(s, n)).copied()).is_err() {
                    bad.push(i);
                }
            }
            if bad.is_empty() {
                break;
            }
            for i in bad {
                let me = (tables[i].schema.clone(), tables[i].name.clone());
                for p in std::mem::take(&mut tables[i].parents) {
                    if let Some(&pi) = by_name.get(&p) {
                        tables[pi].children.retain(|c| c != &me);
                    }
                }
                for c in std::mem::take(&mut tables[i].children) {
                    if let Some(&ci) = by_name.get(&c) {
                        tables[ci].parents.retain(|p| p != &me);
                    }
                }
                for col in &mut tables[i].columns {
                    col.inherited = false;
                }
                for ck in &mut tables[i].checks {
                    if ck.origin != Origin::Own {
                        ck.origin = Origin::Own;
                    }
                }
                stats.warn(format!("cleared broken inheritance links on table \"{}.{}\"", me.0, me.1));
            }
        }
        by_name = tables.iter().enumerate().map(|(i, t)| ((t.schema.clone(), t.name.clone()), i)).collect();
    }
}

/// Sprawdza, czy klasa operatorów indeksu nie wymaga brakującego rozszerzenia.
fn index_extension_present(ix: &catalog::Index, exts: &HashSet<String>) -> bool {
    for op in &ix.gin {
        let needed = match op {
            Ops::Trigram => Some("pg_trgm"),
            Ops::Hstore => Some("hstore"),
            Ops::Ltree | Ops::LtreeArray => Some("ltree"),
            _ => None,
        };
        if let Some(ext) = needed
            && !exts.contains(ext)
        {
            return false;
        }
    }
    true
}

/// Sprawdza pojedynczą politykę lub widok przeciwko żywym tabelom i widokom.
fn view_or_policy_ok(
    v: &catalog::View,
    tables: &[catalog::Table],
    views: &[catalog::View],
) -> bool {
    if let Some(p) = v.policy_name()
        && !tables.iter().any(|t| t.schema == p.schema && t.name == p.table && t.materialized.is_none())
    {
        return false;
    }
    if v.materialized {
        let Some(t) = tables.iter().find(|t| t.schema == v.schema && t.name == v.name && t.materialized.is_some()) else {
            return false;
        };
        let same = |(c, x): (&catalog::Column, &ColumnInfo)| {
            c.name == x.name && c.ty == x.data_type && !c.not_null
        };
        if t.columns.len() != v.columns.len()
            || !t.columns.iter().zip(&v.columns).all(same)
            || !t.primary_key.is_empty()
        {
            return false;
        }
    } else if v.policy_name().is_none()
        && tables.iter().any(|t| t.schema == v.schema && t.name == v.name)
    {
        return false;
    }
    for d in &v.deps {
        let columns: Vec<&str> = match (
            tables.iter().find(|t| t.schema == d.schema && t.name == d.relation),
            views.iter().find(|x| x.schema == d.schema && x.name == d.relation),
        ) {
            (Some(t), None) => t.columns.iter().map(|c| c.name.as_str()).collect(),
            (Some(t), Some(x)) if x.materialized => t.columns.iter().map(|c| c.name.as_str()).collect(),
            (None, Some(x)) => x.columns.iter().map(|c| c.name.as_str()).collect(),
            _ => return false,
        };
        if d.columns.iter().any(|c| !columns.contains(&c.as_str())) {
            return false;
        }
    }
    true
}

/// Usuwa z listy domen uszkodzone/cykliczne/odwołujące się do brakujących typów domeny (naprawa #11).
fn sanitize_domains(
    w: &mut crate::pager::WriteView,
    raw_domains: &mut Vec<(Vec<u8>, Vec<u8>, domain::DomainDef)>,
    valid_type_ids: &HashSet<u32>,
    stats: &mut Recovered,
) -> Result<()> {
    loop {
        let loaded = match catalog::load_all_types(&mut *w) {
            Ok(t) => t,
            Err(_) => {
                // Jeśli nie da się wczytać typów, spróbuj po kolei wykluczać domeny powodujące cykl/błąd parsowania.
                let dom_map: HashMap<u32, (usize, super::types::DataType)> = raw_domains
                    .iter()
                    .enumerate()
                    .map(|(i, (_, _, d))| (d.id, (i, d.base_type)))
                    .collect();
                let mut drop_idx = None;
                for (i, (_, _, d)) in raw_domains.iter().enumerate() {
                    let mut cur = d.base_type;
                    let mut seen = HashSet::from([d.id]);
                    let mut bad = false;
                    loop {
                        match cur {
                            super::types::DataType::Domain(pid) => {
                                if !seen.insert(pid) {
                                    bad = true;
                                    break;
                                }
                                if let Some(&(_, next_ty)) = dom_map.get(&pid) {
                                    cur = next_ty;
                                } else if !valid_type_ids.contains(&pid) {
                                    bad = true;
                                    break;
                                } else {
                                    break;
                                }
                            }
                            super::types::DataType::Array(inner) => cur = inner.element(),
                            _ => break,
                        }
                    }
                    if !bad && let Some(ref expr_text) = d.default && super::parser::parse_expr(expr_text).is_err() {
                        bad = true;
                    }
                    if !bad && d.checks.iter().any(|c| super::parser::parse_expr(&c.expr).is_err()) {
                        bad = true;
                    }
                    if bad {
                        drop_idx = Some(i);
                        break;
                    }
                }
                if let Some(i) = drop_idx {
                    let (k, _, d) = raw_domains.remove(i);
                    let mut cat = BTree::new(&mut *w, Root::Catalog);
                    cat.delete(&k)?;
                    cat.delete(&catalog::type_id_key(d.id))?;
                    stats.warn(format!("dropped invalid domain \"{}.{}\"", d.schema, d.name));
                    continue;
                }
                // Ostateczność: usuń ostatnią domenę i spróbuj ponownie.
                if let Some((k, _, d)) = raw_domains.pop() {
                    let mut cat = BTree::new(&mut *w, Root::Catalog);
                    cat.delete(&k)?;
                    cat.delete(&catalog::type_id_key(d.id))?;
                    stats.warn(format!("dropped domain \"{}.{}\" during type graph recovery", d.schema, d.name));
                    continue;
                }
                break;
            }
        };
        let mut drop_keys = Vec::new();
        for d in &loaded.domains {
            if loaded.check_reference(d.base_type, &|what| what.to_string()).is_err()
                || d.default.as_deref().is_some_and(|t| super::parser::parse_expr(t).is_err())
                || d.checks.iter().any(|c| super::parser::parse_expr(&c.expr).is_err())
            {
                drop_keys.push((d.schema.clone(), d.name.clone(), d.id));
            }
        }
        if drop_keys.is_empty() {
            break;
        }
        let mut cat = BTree::new(&mut *w, Root::Catalog);
        for (s, n, id) in drop_keys {
            cat.delete(&catalog::obj_key(TYPE_TAG, &s, &n))?;
            cat.delete(&catalog::type_id_key(id))?;
            raw_domains.retain(|(_, _, d)| !(d.schema == s && d.name == n));
            stats.warn(format!("dropped domain \"{s}.{n}\" with invalid definition or missing base type"));
        }
    }
    Ok(())
}

pub(crate) fn recover_sql(source: &mut SourceImage, target: &Db, kv: &KvTree, stats: &mut Recovered) -> Result<()> {
    let mut raw_catalog: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut visited = HashSet::new();
    let mut need_fallback = source.header.is_none();
    // katalog mógł stracić liść, a z nim opis jakiejś tabeli
    let mut lost_leaves = false;

    // Etap 1: odporne przejście drzewa `catalog_root` ze strony 0.
    if let Some(cat_root) = source.header.map(|h| h.catalog_root) {
        if cat_root == 0 {
            if source.has_data_pages() {
                need_fallback = true;
            }
        } else {
            let walk = btree::walk_tolerant(
                cat_root,
                &mut |id, dst| source.read_page(id, dst),
                &mut |k, v| {
                    raw_catalog.insert(k, v);
                },
                &mut visited,
            );
            if walk.damaged_pages > 0 || walk.skipped_entries > 0 {
                need_fallback = true;
                lost_leaves = !walk.lost_subtree || walk.skipped_entries > 0;
                stats.warn(format!(
                    "catalog tree had {} damaged page(s) and {} skipped entr{}",
                    walk.damaged_pages,
                    walk.skipped_entries,
                    if walk.skipped_entries == 1 { "y" } else { "ies" }
                ));
            }
        }
    }

    // Etap 2: awaryjny skan wszystkich zdrowych stron liści niebędących na liście wolnych.
    if need_fallback {
        let freelist = source.freelist_pages();
        let mut salvaged = 0u64;
        let mut buf = Box::new([0u8; PAGE_SIZE]);
        let mut entries = Vec::new();
        for id in source.scan_page_ids() {
            if visited.contains(&id) || freelist.contains(&id) {
                continue;
            }
            if source.try_read_for_scan(id, &mut buf).is_err() {
                continue;
            }
            if buf[OFF_TYPE] != PageType::Leaf as u8 {
                continue;
            }
            // Najpierw sprawdź same surowe klucze, bez czytania łańcuchów overflow (naprawa #14).
            if !btree::leaf_keys_match(&buf, id, is_valid_catalog_key) {
                continue;
            }
            entries.clear();
            let mut skipped = 0u64;
            if btree::extract_leaf_entries(
                &buf,
                id,
                &mut |oid, dst| source.read_page(oid, dst),
                &mut entries,
                &mut skipped,
            )
            .is_err()
            {
                continue;
            }
            if entries.is_empty() || skipped > 0 {
                continue;
            }
            if entries.iter().all(|(k, v)| is_valid_catalog_entry(k, v)) {
                visited.insert(id);
                for (k, v) in entries.drain(..) {
                    if let std::collections::btree_map::Entry::Vacant(slot) = raw_catalog.entry(k) {
                        slot.insert(v);
                        salvaged += 1;
                    }
                }
            }
        }
        // jedna zepsuta strona, a katalog nadal ma liście: był to węzeł, więc niczego z niego nie brakuje
        lost_leaves |= source.damaged_count() > 1 || (salvaged == 0 && source.header.is_some());
        if salvaged > 0 || source.header.is_none() {
            stats.warn(format!(
                "fallback catalog scan salvaged {salvaged} catalog entr{}",
                if salvaged == 1 { "y" } else { "ies" }
            ));
        }
    }

    let mut trees = orphans::Trees { owned: visited, unknown_tables: lost_leaves, ..Default::default() };
    if raw_catalog.is_empty() {
        return orphans::salvage(source, target, &[], &trees, kv, &|_, _| false, stats);
    }

    let mut source_roots: HashMap<(String, String), PageId> = HashMap::new();
    let mut pending_indexes: HashMap<(String, String), Vec<catalog::Index>> = HashMap::new();
    let settings = Settings::default();
    let mut surviving_extensions: HashSet<String> = HashSet::new();

    // Krok 2a: metadane w ścisłej kolejności zależności.
    {
        let mut w = target.pager.begin()?;
        let (mut max_id, mut max_oid) = scan_max_counters(&raw_catalog);

        // Zapisz bezpieczne NEXT_OID / NEXT_ID zanim create_schema zacznie przydzielać OID-y (naprawa #4).
        let safe_next_oid = next_even_oid(max_oid);
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            cat.insert(NEXT_OID, &safe_next_oid.to_le_bytes())?;
            cat.insert(NEXT_ID, &max_id.to_le_bytes())?;
            cat.insert(SCHEMA_MARKER, &[1])?;
        }

        // Schematy (tag 9 + schematy użyte w kluczach obiektów).
        let mut schema_set: BTreeSet<String> = BTreeSet::new();
        schema_set.insert(catalog::DEFAULT_SCHEMA.into());
        let mut raw_schemas: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for (k, v) in &raw_catalog {
            match k.first().copied() {
                Some(9) if k != SCHEMA_MARKER => {
                    if let Ok(name) = std::str::from_utf8(&k[1..])
                        && !name.is_empty()
                        && catalog::schema_entry(name, v).is_ok()
                    {
                        schema_set.insert(name.to_string());
                        raw_schemas.insert(name.to_string(), v.clone());
                    }
                }
                Some(
                    TABLE_TAG | SEQUENCE_TAG | VIEW_TAG | COLLATION_TAG | FUNCTION_TAG | TYPE_TAG
                    | OPERATOR_TAG | CONFIG_TAG | DICTIONARY_TAG,
                ) => {
                    if let Ok((s, _)) = catalog::parts_of_key(k)
                        && !s.is_empty()
                    {
                        schema_set.insert(s.to_string());
                    }
                }
                _ => {}
            }
        }
        for name in &schema_set {
            let (oid, comment) = match raw_schemas.get(name) {
                Some(v) => catalog::schema_entry(name, v)?,
                None if name == catalog::DEFAULT_SCHEMA => (PUBLIC_OID, None),
                None => {
                    stats.warn(format!("recreated missing schema \"{name}\" referenced by recovered objects"));
                    (0, None)
                }
            };
            if oid == 0 {
                catalog::create_schema(&mut w, name)?;
            } else {
                track_oid(&mut max_oid, oid);
                catalog::save_schema(&mut w, name, oid, &comment)?;
            }
        }

        // Role i członkostwa (tagi 12, 13).
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() == Some(&ROLE_TAG)
                    && let Ok(name) = std::str::from_utf8(&k[1..])
                    && let Ok(r) = roles::decode(name, v)
                {
                    max_id = max_id.max(r.id.saturating_add(1));
                    cat.insert(k, v)?;
                }
            }
        }
        let mut surviving_roles = roles::load(&mut w).unwrap_or_default();
        if surviving_roles.check().is_err() {
            let mut seen_ids = HashSet::new();
            let mut dropped = Vec::new();
            for r in &surviving_roles.list {
                if !seen_ids.insert(r.id) {
                    dropped.push(r.name.clone());
                }
            }
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for name in dropped {
                cat.delete(&[&[ROLE_TAG], name.as_bytes()].concat())?;
                stats.warn(format!("dropped role \"{name}\" with duplicate id"));
            }
            surviving_roles = roles::load(&mut w).unwrap_or_default();
        }
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() == Some(&MEMBER_TAG) && k.len() == 13 && v.len() == 1 && v[0] <= 7 {
                    let role = u32::from_be_bytes([k[1], k[2], k[3], k[4]]);
                    let member = u32::from_be_bytes([k[5], k[6], k[7], k[8]]);
                    let grantor = u32::from_be_bytes([k[9], k[10], k[11], k[12]]);
                    if surviving_roles.by_id(role).is_some()
                        && surviving_roles.by_id(member).is_some()
                        && surviving_roles.by_id(grantor).is_some()
                        && role != member
                    {
                        cat.insert(k, v)?;
                    } else {
                        stats.warn("dropped broken role membership");
                    }
                }
            }
        }
        if let Ok(r) = roles::load(&mut w)
            && r.check().is_err()
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for k in raw_catalog.keys() {
                if k.first() == Some(&MEMBER_TAG) {
                    cat.delete(k)?;
                }
            }
            stats.warn("dropped role memberships due to a cycle");
        }
        let all_roles = roles::load(&mut w).unwrap_or_default();

        // Sortowania (tag 7).
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() == Some(&COLLATION_TAG)
                    && let Ok((schema, name)) = catalog::entry_pair(k, COLLATION_TAG)
                    && schema_set.contains(schema)
                    && let Ok(def) = CollationDef::decode(schema, name, v)
                {
                    track_oid(&mut max_oid, def.oid);
                    cat.insert(k, v)?;
                }
            }
        }

        // Typy użytkownika (tag 10) + odbudowany indeks odwrotny (tag 11).
        // Deduplikujemy `id` typów, żeby dwie uszkodzone definicje nie kolidowały w tagu 11 (naprawa #11).
        let mut type_entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut raw_domains: Vec<(Vec<u8>, Vec<u8>, domain::DomainDef)> = Vec::new();
        let mut numbered_ids: Vec<(u32, String, String)> = Vec::new();
        let mut used_type_ids: HashSet<u32> = HashSet::new();
        type MultiEntry = (Vec<u8>, Vec<u8>, u32, String, String);
        let mut multi_entries: Vec<MultiEntry> = Vec::new();
        for (k, v) in &raw_catalog {
            if k.first() != Some(&TYPE_TAG) {
                continue;
            }
            let Ok((schema, name)) = catalog::entry_pair(k, TYPE_TAG) else { continue };
            if !schema_set.contains(schema) {
                continue;
            }
            match v.get(1) {
                Some(&TYPE_KIND_ENUM) => match catalog::decode_enum(schema, name, v) {
                    Ok(def) if used_type_ids.insert(def.id) => {
                        track_oid(&mut max_oid, def.oid);
                        max_id = max_id.max(def.id.saturating_add(1));
                        numbered_ids.push((def.id, schema.to_string(), name.to_string()));
                        type_entries.push((k.clone(), v.clone()));
                    }
                    Ok(_) => stats.warn(format!("dropped enum type \"{schema}.{name}\" with duplicate id")),
                    Err(_) => stats.warn(format!("dropped corrupted enum type \"{schema}.{name}\"")),
                },
                Some(&TYPE_KIND_DOMAIN) => match catalog::decode_domain_raw(schema, name, v) {
                    Ok(mut def) if used_type_ids.insert(def.id) => {
                        max_id = max_id.max(def.id.saturating_add(1));
                        for o in def.oids() {
                            track_oid(&mut max_oid, *o);
                        }
                        numbered_ids.push((def.id, schema.to_string(), name.to_string()));
                        type_entries.push((k.clone(), v.clone()));
                        raw_domains.push((k.clone(), v.clone(), def));
                    }
                    Ok(_) => stats.warn(format!("dropped domain \"{schema}.{name}\" with duplicate id")),
                    Err(_) => stats.warn(format!("dropped corrupted domain \"{schema}.{name}\"")),
                },
                Some(&TYPE_KIND_COMPOSITE) => match catalog::decode_composite(schema, name, v) {
                    Ok(def) if used_type_ids.insert(def.id) => {
                        track_oid(&mut max_oid, def.oid);
                        max_id = max_id.max(def.id.saturating_add(1));
                        numbered_ids.push((def.id, schema.to_string(), name.to_string()));
                        type_entries.push((k.clone(), v.clone()));
                    }
                    Ok(_) => stats.warn(format!("dropped composite type \"{schema}.{name}\" with duplicate id")),
                    Err(_) => stats.warn(format!("dropped corrupted composite type \"{schema}.{name}\"")),
                },
                Some(&TYPE_KIND_RANGE) => match catalog::decode_range(&mut w, schema, name, v) {
                    Ok(def) if schema_set.contains(&def.multi_schema) && used_type_ids.insert(def.id) => {
                        track_oid(&mut max_oid, def.oid);
                        track_oid(&mut max_oid, def.multi_oid);
                        max_id = max_id.max(def.id.saturating_add(1));
                        numbered_ids.push((def.id, schema.to_string(), name.to_string()));
                        type_entries.push((k.clone(), v.clone()));
                    }
                    _ => stats.warn(format!("dropped corrupted range type \"{schema}.{name}\"")),
                },
                Some(&TYPE_KIND_MULTIRANGE) => {
                    if v.len() == 6 && v[0] == RANGE_VERSION {
                        let id = u32::from_le_bytes([v[2], v[3], v[4], v[5]]);
                        multi_entries.push((k.clone(), v.clone(), id, schema.to_string(), name.to_string()));
                    }
                }
                Some(&TYPE_KIND_BASE) => match catalog::decode_base(schema, name, v) {
                    Ok(def) => {
                        track_oid(&mut max_oid, def.oid);
                        type_entries.push((k.clone(), v.clone()));
                    }
                    Err(_) => stats.warn(format!("dropped corrupted base type \"{schema}.{name}\"")),
                },
                _ => stats.warn(format!("dropped malformed type \"{schema}.{name}\"")),
            }
        }
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &type_entries {
                cat.insert(k, v)?;
            }
            for (k, v, id, _, _) in &multi_entries {
                if used_type_ids.contains(id) {
                    cat.insert(k, v)?;
                }
            }
            for (id, schema, name) in &numbered_ids {
                let val = [schema.as_bytes(), &[0], name.as_bytes()].concat();
                cat.insert(&catalog::type_id_key(*id), &val)?;
            }
        }

        // Wyczyść błędne/cykliczne domeny (naprawa #11).
        sanitize_domains(&mut w, &mut raw_domains, &used_type_ids, stats)?;

        // Iteracyjnie usuń typy złożone i zakresy odwołujące się do brakujących typów.
        loop {
            let Ok(types) = catalog::load_all_types(&mut w) else { break };
            type DropType = (Vec<u8>, Option<Vec<u8>>, Option<u32>, String);
            let mut drop_keys: Vec<DropType> = Vec::new();
            for d in &types.domains {
                if types.check_reference(d.base_type, &|what| what.to_string()).is_err() {
                    drop_keys.push((
                        catalog::obj_key(TYPE_TAG, &d.schema, &d.name),
                        None,
                        Some(d.id),
                        format!("domain \"{}.{}\"", d.schema, d.name),
                    ));
                }
            }
            for c in &types.composites {
                if c.attributes.iter().any(|a| types.check_reference(a.ty, &|what| what.to_string()).is_err()) {
                    drop_keys.push((
                        catalog::obj_key(TYPE_TAG, &c.schema, &c.name),
                        None,
                        Some(c.id),
                        format!("composite type \"{}.{}\"", c.schema, c.name),
                    ));
                }
            }
            for r in &types.ranges {
                if types.check_reference(r.subtype, &|what| what.to_string()).is_err() {
                    drop_keys.push((
                        catalog::obj_key(TYPE_TAG, &r.schema, &r.name),
                        Some(catalog::obj_key(TYPE_TAG, &r.multi_schema, &r.multi_name)),
                        Some(r.id),
                        format!("range type \"{}.{}\"", r.schema, r.name),
                    ));
                }
            }
            if drop_keys.is_empty() {
                break;
            }
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, multi_k, id, label) in drop_keys {
                cat.delete(&k)?;
                if let Some(mk) = multi_k {
                    cat.delete(&mk)?;
                }
                if let Some(id) = id {
                    cat.delete(&catalog::type_id_key(id))?;
                }
                stats.warn(format!("dropped {label} referencing a missing type"));
            }
        }

        // Indywidualna weryfikacja par zakres <-> wielozakres i usunięcie sierocych wielozakresów (naprawa #2).
        if let Ok(types) = catalog::load_all_types(&mut w) {
            let mut live_ranges: HashSet<(String, String, u32)> = HashSet::new();
            let mut dropped_ranges = Vec::new();
            for r in &types.ranges {
                let mk = catalog::obj_key(TYPE_TAG, &r.multi_schema, &r.multi_name);
                let ok = BTree::new(&mut w, Root::Catalog).get(&mk)?.is_some_and(|v| {
                    v.len() == 6
                        && v[0] == RANGE_VERSION
                        && v[1] == TYPE_KIND_MULTIRANGE
                        && v[2..6] == r.id.to_le_bytes()
                });
                if ok {
                    live_ranges.insert((r.multi_schema.clone(), r.multi_name.clone(), r.id));
                } else {
                    dropped_ranges.push(r.clone());
                }
            }
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for r in dropped_ranges {
                cat.delete(&catalog::obj_key(TYPE_TAG, &r.schema, &r.name))?;
                cat.delete(&catalog::obj_key(TYPE_TAG, &r.multi_schema, &r.multi_name))?;
                cat.delete(&catalog::type_id_key(r.id))?;
                stats.warn(format!(
                    "dropped range type \"{}.{}\" with missing or mismatched multirange entry",
                    r.schema, r.name
                ));
            }
            for (k, _, id, s, n) in &multi_entries {
                if !live_ranges.contains(&(s.clone(), n.clone(), *id)) {
                    cat.delete(k)?;
                }
            }
        }

        // Obiekty pełnego tekstu (tagi 19, 20, 21) — indywidualna walidacja (naprawa #15).
        let mut dict_oids_kept: HashSet<u32> = HashSet::new();
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                match k.first().copied() {
                    Some(CONTENT_TAG) if k.len() == 5 => {
                        cat.insert(k, v)?;
                    }
                    Some(CONFIG_TAG) => {
                        if let Ok((s, n)) = catalog::entry_pair(k, CONFIG_TAG)
                            && schema_set.contains(s)
                            && let Ok(cfg) = tsobject::decode_config(s, n, v)
                        {
                            track_oid(&mut max_oid, cfg.oid);
                            cat.insert(k, v)?;
                        }
                    }
                    Some(DICTIONARY_TAG) => {
                        if let Ok((s, n)) = catalog::entry_pair(k, DICTIONARY_TAG)
                            && schema_set.contains(s)
                            && let Ok(dict) = tsobject::decode_dictionary(s, n, v)
                        {
                            track_oid(&mut max_oid, dict.oid);
                            cat.insert(k, v)?;
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Ok(all_ts) = tsobject::load(&mut w) {
            let mut bad_dicts = Vec::new();
            for d in &all_ts.dictionaries {
                if d.engine.is_err() || tsobject::content(&mut w, d).is_err() {
                    bad_dicts.push((d.schema.clone(), d.name.clone(), d.oid));
                } else {
                    dict_oids_kept.insert(d.oid);
                }
            }
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (s, n, oid) in bad_dicts {
                cat.delete(&catalog::obj_key(DICTIONARY_TAG, &s, &n))?;
                cat.delete(&tsobject::content_key(oid))?;
                stats.warn(format!("dropped damaged text search dictionary \"{s}.{n}\""));
            }
            for k in raw_catalog.keys() {
                if k.first() == Some(&CONTENT_TAG) && k.len() == 5 {
                    let oid = u32::from_be_bytes([k[1], k[2], k[3], k[4]]);
                    if !dict_oids_kept.contains(&oid) {
                        cat.delete(k)?;
                    }
                }
            }
        }

        // Funkcje i agregaty (tag 8) — ładowane i walidowane PRZED operatorami (naprawa #1 i #15).
        let current_types = catalog::load_all_types(&mut w).unwrap_or_default();
        let mut kept_functions = Vec::new();
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() != Some(&FUNCTION_TAG) {
                    continue;
                }
                let Ok(f) = catalog::decode_function(k, v) else {
                    stats.warn("dropped corrupted function entry");
                    continue;
                };
                if !schema_set.contains(&f.schema) {
                    continue;
                }
                let types_ok = f.params.iter().all(|p| current_types.check_reference(p.ty, &|w| w.to_string()).is_ok())
                    && match f.return_type {
                        super::ast::ReturnType::Value(t) => current_types.check_reference(t, &|w| w.to_string()).is_ok(),
                        _ => true,
                    }
                    && f.outs.iter().all(|(_, t)| current_types.check_reference(*t, &|w| w.to_string()).is_ok())
                    && f.aggregate().is_none_or(|d| current_types.check_reference(d.state, &|w| w.to_string()).is_ok());
                if !types_ok {
                    stats.warn(format!("dropped function {} referencing a missing type", f.qualified_signature()));
                    continue;
                }
                track_oid(&mut max_oid, f.oid);
                cat.insert(k, v)?;
                kept_functions.push(f);
            }
        }

        // Operatory (tag 18) — indywidualna walidacja przeciwko żywym funkcjom i typom (naprawa #1 i #15).
        let mut kept_ops = Vec::new();
        {
            for (k, v) in &raw_catalog {
                if k.first() != Some(&OPERATOR_TAG) {
                    continue;
                }
                let Ok(op) = operator::decode(k, v) else {
                    stats.warn("dropped corrupted operator entry");
                    continue;
                };
                if !schema_set.contains(&op.schema) {
                    continue;
                }
                let types_ok = op
                    .types()
                    .into_iter()
                    .chain([op.returns])
                    .all(|t| current_types.check_reference(t, &|w| w.to_string()).is_ok());
                let fn_ok = op.function.0 == super::pg::PG_CATALOG
                    || kept_functions
                        .iter()
                        .find(|f| op.calls(f))
                        .is_some_and(|f| operator::returned(f) == Some(op.returns));
                if !types_ok || !fn_ok {
                    stats.warn(format!("dropped operator {} referencing a missing function or type", op.signature()));
                    continue;
                }
                track_oid(&mut max_oid, op.oid);
                kept_ops.push((k.clone(), v.clone(), op));
            }
        }
        // Wyklucz operatory z jednostronnymi łączami komutatora/zaprzeczenia (iteracyjnie).
        loop {
            let mut bad_idx = None;
            for i in 0..kept_ops.len() {
                let o = &kept_ops[i].2;
                let broken = LINKS.iter().any(|&link| {
                    kept_ops
                        .iter()
                        .any(|(_, _, x)| o.points_at(link, x) && !x.points_at(link, o))
                });
                if broken {
                    bad_idx = Some(i);
                    break;
                }
            }
            if let Some(i) = bad_idx {
                let (_, _, o) = kept_ops.remove(i);
                stats.warn(format!("dropped operator {} with broken commutator/negator link", o.signature()));
            } else {
                break;
            }
        }
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v, _) in &kept_ops {
                cat.insert(k, v)?;
            }
        }

        // Rozszerzenia (tag 22) — pełna walidacja spójności z funkcjami, typami, słownikami i operatorami (naprawa #8).
        let current_types = catalog::load_all_types(&mut w).unwrap_or_default();
        let live_type_oids: BTreeSet<u32> = current_types
            .composites
            .iter()
            .map(|c| c.oid)
            .chain(current_types.bases.iter().map(|b| b.oid))
            .collect();
        let live_op_oids: BTreeSet<u32> = kept_ops.iter().map(|(_, _, o)| o.oid).collect();
        let live_dict_oids: BTreeSet<u32> = dict_oids_kept.iter().copied().collect();

        let mut kept_exts = Vec::new();
        for (k, v) in &raw_catalog {
            if k.first() != Some(&EXTENSION_TAG) {
                continue;
            }
            let Ok(ext) = extension::decode(k, v) else {
                stats.warn("dropped corrupted extension entry");
                continue;
            };
            let Some((want_types, want_ops, want_dicts)) = extension::expected_member_counts(&ext.name) else {
                stats.warn(format!("dropped unknown extension \"{}\"", ext.name));
                continue;
            };
            if !schema_set.contains(&ext.schema) {
                stats.warn(format!("dropped extension \"{}\" in missing schema \"{}\"", ext.name, ext.schema));
                continue;
            }
            let own_fns: BTreeSet<u32> = kept_functions
                .iter()
                .filter(|f| f.extension() == Some(&ext.name))
                .map(|f| f.oid)
                .collect();
            let ext_fn_oids: BTreeSet<u32> =
                ext.members.iter().filter(|m| m.0 == Member::Function).map(|m| m.1).collect();
            let ext_type_oids: BTreeSet<u32> =
                ext.members.iter().filter(|m| m.0 == Member::Type).map(|m| m.1).collect();
            let ext_op_oids: BTreeSet<u32> =
                ext.members.iter().filter(|m| m.0 == Member::Operator).map(|m| m.1).collect();
            let ext_dict_oids: BTreeSet<u32> =
                ext.members.iter().filter(|m| m.0 == Member::Dictionary).map(|m| m.1).collect();

            let ok = own_fns == ext_fn_oids
                && ext_type_oids.len() == want_types
                && ext_op_oids.len() == want_ops
                && ext_dict_oids.len() == want_dicts
                && ext_type_oids.iter().all(|o| live_type_oids.contains(o))
                && ext_op_oids.iter().all(|o| live_op_oids.contains(o))
                && ext_dict_oids.iter().all(|o| live_dict_oids.contains(o));
            if ok {
                track_oid(&mut max_oid, ext.oid);
                surviving_extensions.insert(ext.name.clone());
                kept_exts.push((k.clone(), v.clone()));
            } else {
                stats.warn(format!("dropped inconsistent extension \"{}\"", ext.name));
            }
        }
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in kept_exts {
                cat.insert(&k, &v)?;
            }
            // Usuń osierocone funkcje i słowniki należące do odrzuconych rozszerzeń.
            for f in &kept_functions {
                if f.extension().is_some_and(|name| !surviving_extensions.contains(name)) {
                    cat.delete(&catalog::function_key(f))?;
                    stats.warn(format!("dropped function {} of missing extension", f.qualified_signature()));
                }
            }
        }
        if let Ok(all_ts) = tsobject::load(&mut w) {
            let mut orphan_dicts = Vec::new();
            for d in &all_ts.dictionaries {
                if d.template.extension().is_some_and(|name| !surviving_extensions.contains(name)) {
                    orphan_dicts.push((d.schema.clone(), d.name.clone(), d.oid));
                }
            }
            if !orphan_dicts.is_empty() {
                let mut cat = BTree::new(&mut w, Root::Catalog);
                for (s, n, oid) in orphan_dicts {
                    cat.delete(&catalog::obj_key(DICTIONARY_TAG, &s, &n))?;
                    cat.delete(&tsobject::content_key(oid))?;
                    stats.warn(format!("dropped text search dictionary \"{s}.{n}\" of missing extension"));
                }
            }
        }

        // Sekwencje (tag 3) i ich stany (tag 5).
        let mut seq_ids: HashMap<u32, (i64, i64)> = HashMap::new();
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() == Some(&SEQUENCE_TAG)
                    && let Ok((schema, _name)) = catalog::entry_pair(k, SEQUENCE_TAG)
                    && schema_set.contains(schema)
                {
                    cat.insert(k, v)?;
                }
            }
        }
        let mut bad_seqs = Vec::new();
        for k in raw_catalog.keys() {
            if k.first() == Some(&SEQUENCE_TAG)
                && let Ok((schema, name)) = catalog::entry_pair(k, SEQUENCE_TAG)
                && schema_set.contains(schema)
            {
                match catalog::load_sequence(&mut w, schema, name) {
                    Ok(Some(s)) => {
                        max_id = max_id.max(s.id.saturating_add(1));
                        track_oid(&mut max_oid, s.oid);
                        seq_ids.insert(s.id, (s.options.min, s.options.max));
                    }
                    _ => {
                        bad_seqs.push(k.clone());
                        stats.warn(format!("dropped corrupted sequence \"{schema}.{name}\""));
                    }
                }
            }
        }
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for k in bad_seqs {
                cat.delete(&k)?;
            }
            for (k, v) in &raw_catalog {
                if k.first() == Some(&5) && k.len() == 5 && v.len() == 9 && v[8] <= 1 {
                    let id = u32::from_be_bytes([k[1], k[2], k[3], k[4]]);
                    let last = i64::from_le_bytes([v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7]]);
                    if let Some(&(min, max)) = seq_ids.get(&id)
                        && (min..=max).contains(&last)
                    {
                        cat.insert(k, v)?;
                    }
                }
            }
        }

        // Kontekst typów użytkownika dla dekodowania tabel (granice partycji ENUM itd.).
        let loaded_types = catalog::load_all_types(&mut w).unwrap_or_default();
        let enum_map = (!loaded_types.enums.is_empty()).then(|| {
            Arc::new(
                loaded_types
                    .enums
                    .iter()
                    .cloned()
                    .map(|d| (d.id, Arc::new(d)))
                    .collect::<enum_type::EnumMap>(),
            )
        });
        let domain_map = target.sql.objects.domain_map(&mut w, true).ok().flatten();
        let _enums = enum_type::enter(enum_map);
        let _domains = domain::enter(domain_map);

        // Dekodowanie tabel (tag 2).
        let mut tables: Vec<catalog::Table> = Vec::new();
        for (k, v) in &raw_catalog {
            if k.first() != Some(&TABLE_TAG) {
                continue;
            }
            let Ok((schema, name)) = catalog::entry_pair(k, TABLE_TAG) else { continue };
            if !schema_set.contains(schema) {
                continue;
            }
            match catalog::decode_table_with_collations(schema, name, v, &mut w) {
                Ok(mut t) => {
                    if t.columns
                        .iter()
                        .any(|c| loaded_types.check_reference(c.ty, &|what| what.to_string()).is_err())
                    {
                        stats.warn(format!("dropped table \"{schema}.{name}\" referencing a missing user type"));
                        continue;
                    }
                    max_id = max_id.max(t.id.saturating_add(1));
                    for o in t.oids() {
                        track_oid(&mut max_oid, *o);
                    }
                    tables.push(t);
                }
                Err(_) => {
                    stats.warn(format!("dropped corrupted catalog entry for table \"{schema}.{name}\""));
                }
            }
        }

        trees.unknown_tables |= tables.len() < raw_catalog.keys().filter(|k| k.first() == Some(&TABLE_TAG)).count();

        // Napraw relacje partycji, dziedziczenia i kluczy obcych.
        let live_tables: HashSet<(String, String)> =
            tables.iter().map(|t| (t.schema.clone(), t.name.clone())).collect();
        for t in &mut tables {
            if let Some(ref p) = t.parent
                && !live_tables.contains(p.as_ref())
            {
                stats.warn(format!(
                    "table \"{}.{}\" promoted to standalone because parent partition \"{}.{}\" was lost",
                    t.schema, t.name, p.0, p.1
                ));
                t.parent = None;
            }
            if let Some(ref mut scheme) = t.scheme {
                let s = Arc::make_mut(scheme);
                let before = s.children.len();
                s.children.retain(|c| live_tables.contains(&(c.schema.clone(), c.name.clone())));
                if s.children.len() < before {
                    stats.warn(format!(
                        "removed {} lost partition(s) from \"{}.{}\"",
                        before - s.children.len(),
                        t.schema,
                        t.name
                    ));
                }
            }
            let fk_before = t.foreign.len();
            t.foreign.retain(|f| live_tables.contains(&(f.schema.clone(), f.table.clone())));
            if t.foreign.len() < fk_before {
                stats.warn(format!(
                    "dropped {} foreign key(s) on \"{}.{}\" pointing to lost tables",
                    fk_before - t.foreign.len(),
                    t.schema,
                    t.name
                ));
            }
        }
        sanitize_inheritance(&mut tables, stats);

        // Usuń linki `ix.parent` wskazujące na utracone indeksy tabel nadrzędnych (naprawa #12).
        let live_parent_indexes: HashSet<(String, String, String)> = tables
            .iter()
            .filter(|t| t.is_partitioned())
            .flat_map(|t| {
                t.indexes
                    .iter()
                    .map(|ix| (t.schema.clone(), t.name.clone(), ix.name.clone()))
                    .chain(
                        (!t.pk_name.is_empty())
                            .then(|| (t.schema.clone(), t.name.clone(), t.pk_name.clone())),
                    )
            })
            .collect();

        // Zapisz tabele z pustymi drzewami; indeksy wtórne niepartycjonowanych tabel trafiają do `pending_indexes`.
        let mut used_indexes: HashSet<(String, String)> = HashSet::new();
        for t in &mut tables {
            let old_root = t.root;
            source_roots.insert((t.schema.clone(), t.name.clone()), old_root);
            if t.is_partitioned() {
                t.root = 0;
            } else {
                t.root = BTree::create(&mut w)?;
            }
            if !t.primary_key.is_empty()
                && !t.pk_name.is_empty()
                && used_indexes.insert((t.schema.clone(), t.pk_name.clone()))
            {
                catalog::register_index(&mut w, &t.schema, &t.pk_name, &t.name)?;
            }
            let mut kept_indexes = Vec::with_capacity(t.indexes.len());
            let described = t.indexes.len();
            for mut ix in std::mem::take(&mut t.indexes) {
                if !index_extension_present(&ix, &surviving_extensions) {
                    stats.warn(format!(
                        "dropped index \"{}\" on table \"{}.{}\" because its extension was lost",
                        ix.name, t.schema, t.name
                    ));
                    continue;
                }
                if let Some(ref parent_ix_name) = ix.parent {
                    let ok = t.parent.as_ref().is_some_and(|p| {
                        live_parent_indexes.contains(&(p.0.clone(), p.1.clone(), parent_ix_name.clone()))
                    });
                    if !ok {
                        ix.parent = None;
                    }
                }
                if used_indexes.insert((t.schema.clone(), ix.name.clone())) {
                    if t.is_partitioned() {
                        ix.root = 0;
                        catalog::register_index(&mut w, &t.schema, &ix.name, &t.name)?;
                    }
                    kept_indexes.push(ix);
                } else {
                    stats.warn(format!("dropped duplicate index name \"{}.{}\"", t.schema, ix.name));
                }
            }
            trees.open_index |= kept_indexes.len() < described; // stron porzuconego indeksu nikt już nie rozpozna
            if t.is_partitioned() {
                t.indexes = kept_indexes;
            } else if !kept_indexes.is_empty() {
                pending_indexes.insert((t.schema.clone(), t.name.clone()), kept_indexes);
                t.indexes = Vec::new();
            }
            catalog::save_table_raw(&mut w, t)?;
        }

        // Widoki (tag 6) i widoki zmaterializowane — indywidualna walidacja (naprawa #10 i #15).
        let mut kept_views: Vec<(Vec<u8>, Vec<u8>, catalog::View)> = Vec::new();
        for (k, v) in &raw_catalog {
            if k.first() != Some(&VIEW_TAG) {
                continue;
            }
            let Ok((schema, name)) = catalog::entry_pair(k, VIEW_TAG) else { continue };
            if !schema_set.contains(schema) {
                continue;
            }
            let Ok(mut vw) = catalog::decode_view(schema, name, v) else {
                stats.warn(format!("dropped corrupted view \"{schema}.{name}\""));
                continue;
            };
            if vw
                .columns
                .iter()
                .all(|c| loaded_types.check_reference(c.data_type, &|w| w.to_string()).is_ok())
            {
                for o in vw.oids() {
                    track_oid(&mut max_oid, *o);
                }
                kept_views.push((k.clone(), v.clone(), vw));
            } else {
                stats.warn(format!("dropped view \"{schema}.{name}\" referencing a missing user type"));
            }
        }
        loop {
            let views_only: Vec<catalog::View> = kept_views.iter().map(|(_, _, x)| x.clone()).collect();
            let mut bad_idx = None;
            for (i, (_, _, vw)) in kept_views.iter().enumerate() {
                if !view_or_policy_ok(vw, &tables, &views_only) {
                    bad_idx = Some(i);
                    break;
                }
            }
            if let Some(i) = bad_idx {
                let (_, _, vw) = kept_views.remove(i);
                stats.warn(format!("dropped view \"{}.{}\" with missing dependencies", vw.schema, vw.name));
            } else {
                break;
            }
        }
        // Jeśli widok zmaterializowany stracił zapytanie, zdegraduj tabelę do zwykłej (ratując dane, naprawa #10).
        for t in &mut tables {
            if t.materialized.is_some()
                && !kept_views
                    .iter()
                    .any(|(_, _, vw)| vw.materialized && vw.schema == t.schema && vw.name == t.name)
            {
                t.materialized = None;
                catalog::save_table_raw(&mut w, t)?;
                stats.warn(format!(
                    "materialized view \"{}.{}\" converted to regular table because its query was lost",
                    t.schema, t.name
                ));
            }
        }
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v, _) in &kept_views {
                cat.insert(k, v)?;
            }
        }

        // Polityki RLS (tag 16) — pełna walidacja ról, tabeli i zależności (naprawa #10).
        let views_only: Vec<catalog::View> = kept_views.iter().map(|(_, _, x)| x.clone()).collect();
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() != Some(&POLICY_TAG) {
                    continue;
                }
                let Ok(full_name) = std::str::from_utf8(&k[1..]) else { continue };
                let Ok(mut pol) = catalog::decode_policy(full_name, v) else {
                    stats.warn("dropped corrupted RLS policy entry");
                    continue;
                };
                let roles_ok = pol.policy.iter().flat_map(|p| &p.roles).all(|&id| all_roles.by_id(id).is_some());
                if roles_ok && view_or_policy_ok(&pol, &tables, &views_only) {
                    for o in pol.oids() {
                        track_oid(&mut max_oid, *o);
                    }
                    cat.insert(k, v)?;
                } else {
                    stats.warn(format!("dropped RLS policy \"{full_name}\" with missing table, role, or dependency"));
                }
            }
        }

        // Uprawnienia (tag 14) i domyślne uprawnienia (tag 15) — indywidualna walidacja (naprawa #15).
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() == Some(&ACCESS_TAG)
                    && let Ok(a) = privileges::decode(k, v)
                {
                    let known = |id: u32| id == privileges::PUBLIC || all_roles.by_id(id).is_some();
                    let lists = a.acl.iter().chain(a.columns.values());
                    let roles_ok = all_roles.by_id(a.owner).is_some()
                        && lists.flatten().all(|g| known(g.grantee) && g.grantor != privileges::PUBLIC && known(g.grantor));
                    if roles_ok {
                        cat.insert(k, v)?;
                    }
                }
                if k.first() == Some(&DEFAULTS_TAG)
                    && let Ok(d) = defaults::decode(k, v)
                {
                    let known = |id: u32| id == privileges::PUBLIC || all_roles.by_id(id).is_some();
                    let roles_ok = all_roles.by_id(d.owner).is_some() && d.list.iter().all(|g| known(g.grantee));
                    let schema_ok = d.schema.as_deref().is_none_or(|s| schema_set.contains(s));
                    if roles_ok && schema_ok {
                        cat.insert(k, v)?;
                    }
                }
            }
        }
        // Usuń uprawnienia odnoszące się do nieistniejących obiektów albo kolumn (pojedynczo).
        if let Ok(acc) = privileges::load(&mut w) {
            let mut bad_keys = Vec::new();
            for (k, a) in &acc.0 {
                let ok = match privileges::columns_of(&mut w, k) {
                    Ok(Some(cols)) => a.columns.keys().all(|c| cols.contains(c)),
                    _ => false,
                };
                if !ok {
                    bad_keys.push(k.clone());
                }
            }
            if !bad_keys.is_empty() {
                let mut cat = BTree::new(&mut w, Root::Catalog);
                for k in &bad_keys {
                    cat.delete(k)?;
                }
                stats.warn(format!("dropped {} privilege entr{} referencing missing objects or columns", bad_keys.len(), if bad_keys.len() == 1 { "y" } else { "ies" }));
            }
        }

        // Walidacja wyzwalaczy osobno dla tabel i osobno dla widoków (naprawa #10).
        if let Ok(mut check_tables) = catalog::load_all(&mut w) {
            for t in &mut check_tables {
                if !t.triggers.is_empty() && trigger::check_list(&mut w, t, &t.triggers, false).is_err() {
                    let before = t.triggers.len();
                    let mut kept = Vec::with_capacity(before);
                    for tr in std::mem::take(&mut t.triggers) {
                        if trigger::check_list(&mut w, t, std::slice::from_ref(&tr), false).is_ok() {
                            kept.push(tr);
                        } else {
                            stats.warn(format!("dropped broken trigger \"{}\" on table \"{}.{}\"", tr.name, t.schema, t.name));
                        }
                    }
                    t.triggers = kept;
                    catalog::save_table_raw(&mut w, t)?;
                }
            }
        }
        if let Ok(check_views) = catalog::load_all_views(&mut w) {
            for mut vw in check_views {
                if vw.triggers.is_empty() {
                    continue;
                }
                let ok = trigger::view_shape(&vw)
                    .and_then(|shape| trigger::check_list(&mut w, &shape, &vw.triggers, true))
                    .is_ok();
                if !ok {
                    let kept = match trigger::view_shape(&vw) {
                        Ok(shape) => vw
                            .triggers
                            .into_iter()
                            .filter(|tr| {
                                let ok = trigger::check_list(&mut w, &shape, std::slice::from_ref(tr), true).is_ok();
                                if !ok {
                                    stats.warn(format!("dropped broken trigger \"{}\" on view \"{}.{}\"", tr.name, vw.schema, vw.name));
                                }
                                ok
                            })
                            .collect(),
                        Err(_) => {
                            stats.warn(format!("dropped trigger(s) on view \"{}.{}\"", vw.schema, vw.name));
                            Vec::new()
                        }
                    };
                    vw.triggers = kept;
                    catalog::save_view(&mut w, &vw)?;
                }
            }
        }

        // Dopasuj końcowe liczniki NEXT_ID i NEXT_OID.
        let final_next_oid = next_even_oid(max_oid);
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            cat.insert(NEXT_ID, &max_id.to_le_bytes())?;
            cat.insert(NEXT_OID, &final_next_oid.to_le_bytes())?;
        }
        w.commit()?;
    }

    // Krok 2b: wstawienie ocalałych wierszy tabel.
    let loaded_types = {
        let snap = target.pager.snapshot();
        catalog::load_all_types(&mut snap.view()).unwrap_or_default()
    };
    let enum_map = (!loaded_types.enums.is_empty()).then(|| {
        Arc::new(
            loaded_types
                .enums
                .iter()
                .cloned()
                .map(|d| (d.id, Arc::new(d)))
                .collect::<enum_type::EnumMap>(),
        )
    });
    let domain_map = {
        let snap = target.pager.snapshot();
        target.sql.objects.domain_map(&mut snap.view(), false).ok().flatten()
    };
    let _enums = enum_type::enter(enum_map);
    let _domains = domain::enter(domain_map);

    let mut all_tables = {
        let snap = target.pager.snapshot();
        let mut v = snap.view();
        let mut list = catalog::load_all(&mut v)?;
        for t in list.iter_mut().filter(|t| t.is_partitioned() || t.parent.is_some()) {
            let _ = catalog::join_family(&mut v, t);
        }
        list
    };

    // Gdy klucz podziału wywołuje funkcję użytkownika, budujemy read-only `run::Cx` (naprawa #6).
    let fits = |t: &catalog::Table, row: &[Value]| {
        if !partition::calls(t) {
            return partition::fits(t, row, None).unwrap_or(false);
        }
        let snap = target.pager.snapshot();
        let mut view = snap.view();
        let res = target.sql.with_env_read(&mut view, "", &[], &settings, |p, env| {
            let host = Host::new(env.shared, env.private, env.now.get().copied(), None);
            let cx = run::Cx::new(Source::Borrowed(p)).with_host(host);
            let _utc = zone::enter(&None);
            partition::fits(t, row, Some(&cx))
        });
        res.unwrap_or(false)
    };

    for t in &all_tables {
        if t.is_partitioned() {
            stats.tables += 1;
            continue;
        }
        let Some(&old_root) = source_roots.get(&(t.schema.clone(), t.name.clone())) else { continue };
        stats.tables += 1;
        if old_root == 0 {
            continue;
        }
        let mut visited_tbl = HashSet::new();
        let mut batch: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(ROW_BATCH);
        let mut batch_bytes = 0usize;
        let mut skipped_here = 0u64;
        let mut inserted_here = 0u64;
        let mut flush_err: Option<crate::Error> = None;

        let walk = btree::walk_tolerant(
            old_root,
            &mut |id, dst| source.read_page(id, dst),
            &mut |k, v| {
                if flush_err.is_some() {
                    return;
                }
                let Ok(row) = codec::decode_row(t, &k, &v) else {
                    skipped_here += 1;
                    return;
                };
                if t.columns.iter().zip(&row).any(|(c, val)| c.is_virtual && !val.is_null()) {
                    skipped_here += 1;
                    return;
                }
                if !t.above.is_empty() && !fits(t, &row) {
                    skipped_here += 1;
                    return;
                }
                batch_bytes = batch_bytes.saturating_add(k.len()).saturating_add(v.len());
                batch.push((k, v));
                if batch.len() >= ROW_BATCH || batch_bytes >= BATCH_BYTES {
                    let r = (|| {
                        let mut w = target.pager.begin()?;
                        let mut tree = BTree::new(&mut w, t.tree());
                        for (rk, rv) in batch.drain(..) {
                            if tree.insert_new(&rk, &rv)? {
                                inserted_here += 1;
                            } else {
                                skipped_here += 1;
                            }
                        }
                        w.commit()
                    })();
                    batch_bytes = 0;
                    if let Err(e) = r {
                        flush_err = Some(e);
                    }
                }
            },
            &mut visited_tbl,
        );
        if let Some(e) = flush_err {
            return Err(e);
        }
        if !batch.is_empty() {
            let mut w = target.pager.begin()?;
            let mut tree = BTree::new(&mut w, t.tree());
            for (rk, rv) in batch.drain(..) {
                if tree.insert_new(&rk, &rv)? {
                    inserted_here += 1;
                } else {
                    skipped_here += 1;
                }
            }
            w.commit()?;
        }
        trees.owned.extend(visited_tbl);
        if walk.lost_subtree {
            trees.open.insert((t.schema.clone(), t.name.clone()));
        }
        skipped_here += walk.skipped_entries;
        stats.rows += inserted_here;
        stats.rows_skipped += skipped_here;
        if walk.damaged_pages > 0 || skipped_here > 0 {
            stats.warn(format!(
                "table \"{}.{}\": recovered {} row(s), skipped {} row(s) ({} damaged page(s))",
                t.schema, t.name, inserted_here, skipped_here, walk.damaged_pages
            ));
        }
    }

    // Zdrowe strony pod uszkodzonymi węzłami; strony indeksów trzeba najpierw rozpoznać, żeby nie wziąć ich za wiersze.
    if kv.open || !trees.open.is_empty() {
        for ix in pending_indexes.values().flatten() {
            trees.index(source, ix);
        }
        orphans::salvage(source, target, &all_tables, &trees, kv, &fits, stats)?;
    }

    // Odbuduj wszystkie indeksy wtórne od zera — osobna transakcja na każdy indeks, żeby błąd nie zostawiał sierocych stron (naprawa #12).
    for t in &mut all_tables {
        if t.is_partitioned() {
            continue;
        }
        let Some(original) = pending_indexes.remove(&(t.schema.clone(), t.name.clone())) else {
            continue;
        };
        let mut rebuilt = Vec::with_capacity(original.len());
        for ix in original {
            let mut w = target.pager.begin()?;
            t.indexes = vec![ix];
            let bind_res = {
                let lookup = catalog::CatalogCollations::with_schema(&mut w, &t.schema);
                t.bind_indexes(Some(&lookup))
            };
            let mut ix = t.indexes.pop().expect("pushed index");
            if let Err(e) = bind_res {
                stats.warn(format!(
                    "dropped index \"{}\" on table \"{}.{}\" during bind: {e}",
                    ix.name, t.schema, t.name
                ));
                continue;
            }
            ix.compact = ix.is_btree() || !ix.gin.is_empty();
            let build_res = target.sql.with_env_write(&mut w, "", &[], &settings, |w, env| {
                super::ddl::fill_index(w, env, t, &mut ix)
            });
            match build_res {
                Ok(()) => {
                    catalog::register_index(&mut w, &t.schema, &ix.name, &t.name)?;
                    rebuilt.push(ix);
                    let mut saved = t.clone();
                    saved.indexes = rebuilt.clone();
                    catalog::save_table_raw(&mut w, &mut saved)?;
                    w.commit()?;
                }
                Err(e) => {
                    // Porzucenie transakcji `w` cofa wszystkie zaalokowane strony nieudanego indeksu.
                    drop(w);
                    stats.warn(format!(
                        "dropped index \"{}\" on table \"{}.{}\" during rebuild: {e}",
                        ix.name, t.schema, t.name
                    ));
                }
            }
        }
        t.indexes = rebuilt;
    }

    // Przeładuj wszystkie tabele (w tym `parent.indexes` i `parent.leaves`!) przed weryfikacją FK (naprawa #3).
    let mut all_tables = {
        let snap = target.pager.snapshot();
        let mut v = snap.view();
        let mut list = catalog::load_all(&mut v)?;
        for t in list.iter_mut().filter(|t| t.is_partitioned() || t.parent.is_some()) {
            let _ = catalog::join_family(&mut v, t);
        }
        list
    };
    let by_name: HashMap<(String, String), catalog::Table> = all_tables
        .iter()
        .map(|t| ((t.schema.clone(), t.name.clone()), t.clone()))
        .collect();
    for t in &mut all_tables {
        if t.is_partitioned() || t.foreign.is_empty() {
            continue;
        }
        let mut changed = false;
        let mut w = target.pager.begin()?;
        for fk_idx in 0..t.foreign.len() {
            if t.foreign[fk_idx].not_valid {
                continue;
            }
            let fk = t.foreign[fk_idx].clone();
            let Some(parent) = by_name.get(&(fk.schema.clone(), fk.table.clone())) else {
                t.foreign[fk_idx].not_valid = true;
                changed = true;
                continue;
            };
            let mut after = None;
            let mut broken = false;
            while !broken {
                let Some(batch) = super::next_rows(&mut w, t, &mut after)? else { break };
                for (k, v) in batch {
                    let Ok(row) = codec::decode_row(t, &k, &v) else {
                        broken = true;
                        break;
                    };
                    let Some(key) = foreign::key_of(&row, &fk.columns) else { continue };
                    if fk.period && key.last().is_some_and(|val| range::list(val).is_empty()) {
                        continue;
                    }
                    match foreign::parent_exists(&mut w, parent, &fk, &key) {
                        Ok(true) => {}
                        Ok(false) | Err(_) => {
                            broken = true;
                            break;
                        }
                    }
                }
            }
            if broken {
                t.foreign[fk_idx].not_valid = true;
                changed = true;
                stats.warn(format!(
                    "foreign key \"{}\" on table \"{}.{}\" marked NOT VALID because referenced parent rows were lost",
                    fk.name, t.schema, t.name
                ));
            }
        }
        if changed {
            catalog::save_table_raw(&mut w, t)?;
        }
        w.commit()?;
    }

    Ok(())
}

fn track_oid(max_oid: &mut u32, oid: u32) {
    if oid < NAMED_OIDS && oid > *max_oid {
        *max_oid = oid;
    }
}

fn next_even_oid(max_oid: u32) -> u32 {
    let base = max_oid.max(FIRST_OID).saturating_add(2);
    if base % 2 == 0 { base } else { base.saturating_add(1) }
}
