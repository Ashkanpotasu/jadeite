//! Odzyskiwanie katalogu SQL, wierszy tabel oraz odbudowa indeksów (krok `29d`).
//!
//! Dwustopniowe odzyskiwanie katalogu:
//! - Etap 1: odporne przejście drzewa `catalog_root` ze strony 0.
//! - Etap 2 (awaryjny): jeśli strona 0 jest uszkodzona, `catalog_root == 0` albo etap 1 trafił na uszkodzenie,
//!   skanuje wszystkie nielistowe (nie-freelist) strony liści w pliku i przyjmuje tylko te, których **każda**
//!   komórka przechodzi ścisłą walidację wpisu katalogu.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::catalog::{
    self, COLLATION_TAG, FIRST_OID, FUNCTION_TAG, NEXT_ID, NEXT_OID, POLICY_TAG, PUBLIC_OID,
    SCHEMA_MARKER, SEQUENCE_TAG, TABLE_TAG, TYPE_ID_TAG, TYPE_KIND_BASE, TYPE_KIND_COMPOSITE,
    TYPE_KIND_DOMAIN, TYPE_KIND_ENUM, TYPE_KIND_MULTIRANGE, TYPE_KIND_RANGE, TYPE_TAG, VIEW_TAG,
};
use super::codec::{self, Reader};
use super::collation::CollationDef;
use super::domain;
use super::enum_type;
use super::extension::{self, EXTENSION_TAG};
use super::foreign;
use super::operator::{self, OPERATOR_TAG};
use super::partition;
use super::privileges::{self, ACCESS_TAG};
use super::privileges::defaults::{self, DEFAULTS_TAG};
use super::range;
use super::roles::{self, MEMBER_TAG, ROLE_TAG};
use super::routine;
use super::settings::Settings;
use super::trigger;
use super::tsobject::{self, CONFIG_TAG, CONTENT_TAG, DICTIONARY_TAG};
use super::view;
use crate::btree::{self, BTree, Root};
use crate::error::Result;
use crate::page::{OFF_TYPE, PAGE_SIZE, PageId, PageType};
use crate::recover::{Recovered, SourceImage};
use crate::sync::Arc;
use crate::Db;

const ROW_BATCH: usize = 2000;
const NAMED_OIDS: u32 = 1 << 30;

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
            catalog::decode_table_in(schema, name, v, None).is_ok()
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
        5 => {
            if k.len() != 5 || v.len() != 9 {
                return false;
            }
            v[8] <= 1
        }
        VIEW_TAG => {
            let Ok((schema, name)) = catalog::entry_pair(k, VIEW_TAG) else { return false };
            if schema.is_empty() || name.is_empty() {
                return false;
            }
            catalog::decode_view(schema, name, v).is_ok()
        }
        COLLATION_TAG => {
            let Ok((schema, name)) = catalog::entry_pair(k, COLLATION_TAG) else { return false };
            if schema.is_empty() || name.is_empty() {
                return false;
            }
            CollationDef::decode(schema, name, v).is_ok()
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
                Some(&TYPE_KIND_RANGE) => v.len() >= 10,
                Some(&TYPE_KIND_MULTIRANGE) => v.len() == 6,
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

pub(crate) fn recover_sql(source: &mut SourceImage, target: &Db, stats: &mut Recovered) -> Result<()> {
    let mut raw_catalog: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut visited = HashSet::new();
    let mut need_fallback = source.header.is_none();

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
            entries.clear();
            let mut skipped = 0u64;
            if btree::extract_leaf_entries(&buf, id, &mut |oid, dst| source.read_page(oid, dst), &mut entries, &mut skipped).is_err() {
                continue;
            }
            if entries.is_empty() || skipped > 0 {
                continue;
            }
            if entries.iter().all(|(k, v)| is_valid_catalog_entry(k, v)) {
                for (k, v) in entries.drain(..) {
                    if let std::collections::btree_map::Entry::Vacant(slot) = raw_catalog.entry(k) {
                        slot.insert(v);
                        salvaged += 1;
                    }
                }
            }
        }
        if salvaged > 0 || source.header.is_none() {
            stats.warn(format!("fallback catalog scan salvaged {salvaged} catalog entr{}", if salvaged == 1 { "y" } else { "ies" }));
        }
    }

    if raw_catalog.is_empty() {
        return Ok(());
    }

    // ---------------------------------------------------------------- ładowanie i czyszczenie katalogu
    let mut source_roots: HashMap<(String, String), PageId> = HashMap::new();
    let mut pending_indexes: HashMap<(String, String), Vec<catalog::Index>> = HashMap::new();
    let settings = Settings::default();

    // Krok 2a: metadane (schematy, role, rozszerzenia, sortowania, typy, tsobject, operatory, funkcje, sekwencje, tabele, widoki, uprawnienia).
    {
        let mut w = target.pager.begin()?;
        let mut schema_set: HashSet<String> = HashSet::new();
        schema_set.insert(catalog::DEFAULT_SCHEMA.into());

        // Wstępnie zbierz nazwy schematów z tagu 9 oraz z kluczy wszystkich pozostałych obiektów.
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
                Some(tag @ (TABLE_TAG | SEQUENCE_TAG | VIEW_TAG | COLLATION_TAG | FUNCTION_TAG | TYPE_TAG | OPERATOR_TAG | CONFIG_TAG | DICTIONARY_TAG)) => {
                    if let Ok((s, _)) = catalog::parts_of_key(k)
                        && !s.is_empty()
                    {
                        let _ = tag;
                        schema_set.insert(s.to_string());
                    }
                }
                _ => {}
            }
        }

        // Zapisz schematy (wraz z markerem).
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            cat.insert(SCHEMA_MARKER, &[1])?;
        }
        let mut max_oid = FIRST_OID;
        for name in &schema_set {
            let (oid, comment) = match raw_schemas.get(name) {
                Some(v) => catalog::schema_entry(name, v)?,
                None if name == catalog::DEFAULT_SCHEMA => (PUBLIC_OID, None),
                None => {
                    stats.warn(format!("recreated missing schema \"{name}\" referenced by recovered objects"));
                    (0, None)
                }
            };
            if oid != 0 && oid < NAMED_OIDS {
                max_oid = max_oid.max(oid);
            }
            if oid == 0 {
                // przydzielimy na końcu przez assign_oids
                catalog::create_schema(&mut w, name)?;
            } else {
                catalog::save_schema(&mut w, name, oid, &comment)?;
            }
        }

        // Wstępnie podnieś NEXT_OID ponad wszystkie znane OID-y z odzyskanego katalogu.
        let mut max_id = 1u32;
        if let Some(b) = raw_catalog.get(NEXT_ID)
            && b.len() == 4
        {
            max_id = max_id.max(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        }
        if let Some(b) = raw_catalog.get(NEXT_OID)
            && b.len() == 4
        {
            let n = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            if n < NAMED_OIDS {
                max_oid = max_oid.max(n);
            }
        }
        let safe_next_oid = next_even_oid(max_oid);
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            cat.insert(NEXT_OID, &safe_next_oid.to_le_bytes())?;
            cat.insert(NEXT_ID, &max_id.to_le_bytes())?;
        }

        // Role i członkostwa (tag 12, 13).
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() == Some(&ROLE_TAG)
                    && let Ok(name) = std::str::from_utf8(&k[1..])
                    && roles::decode(name, v).is_ok()
                {
                    cat.insert(k, v)?;
                }
            }
        }
        let mut surviving_roles = roles::load(&mut w).unwrap_or_default();
        if surviving_roles.check().is_err() {
            // Usuń zduplikowane numery ról (zostaw pierwszą).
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
        // Jeśli pojawił się cykl w członkostwach, wyczyść członkostwa (role zostają).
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

        // Rozszerzenia (tag 22).
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() == Some(&EXTENSION_TAG)
                    && let Ok(ext) = extension::decode(k, v)
                    && schema_set.contains(&ext.schema)
                {
                    track_oid(&mut max_oid, ext.oid);
                    cat.insert(k, v)?;
                }
            }
        }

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
        let mut type_entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut numbered_ids: Vec<(u32, String, String)> = Vec::new();
        let mut multi_entries: Vec<(Vec<u8>, Vec<u8>, u32)> = Vec::new();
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
                    Ok(def) => {
                        track_oid(&mut max_oid, def.oid);
                        numbered_ids.push((def.id, schema.to_string(), name.to_string()));
                        type_entries.push((k.clone(), v.clone()));
                    }
                    Err(_) => stats.warn(format!("dropped corrupted enum type \"{schema}.{name}\"")),
                },
                Some(&TYPE_KIND_DOMAIN) => match catalog::decode_domain_raw(schema, name, v) {
                    Ok(def) => {
                        track_oid(&mut max_oid, def.oid);
                        numbered_ids.push((def.id, schema.to_string(), name.to_string()));
                        type_entries.push((k.clone(), v.clone()));
                    }
                    Err(_) => stats.warn(format!("dropped corrupted domain \"{schema}.{name}\"")),
                },
                Some(&TYPE_KIND_COMPOSITE) => match catalog::decode_composite(schema, name, v) {
                    Ok(def) => {
                        track_oid(&mut max_oid, def.oid);
                        numbered_ids.push((def.id, schema.to_string(), name.to_string()));
                        type_entries.push((k.clone(), v.clone()));
                    }
                    Err(_) => stats.warn(format!("dropped corrupted composite type \"{schema}.{name}\"")),
                },
                Some(&TYPE_KIND_RANGE) => match catalog::decode_range(&mut w, schema, name, v) {
                    Ok(def) if schema_set.contains(&def.multi_schema) => {
                        track_oid(&mut max_oid, def.oid);
                        track_oid(&mut max_oid, def.multi_oid);
                        numbered_ids.push((def.id, schema.to_string(), name.to_string()));
                        type_entries.push((k.clone(), v.clone()));
                    }
                    _ => stats.warn(format!("dropped corrupted range type \"{schema}.{name}\"")),
                },
                Some(&TYPE_KIND_MULTIRANGE) => {
                    if v.len() == 6 {
                        let id = u32::from_le_bytes([v[2], v[3], v[4], v[5]]);
                        multi_entries.push((k.clone(), v.clone(), id));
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
        // Zapisz typy i odbuduj tag 11 (TYPE_ID_TAG) oraz zweryfikuj spójność odwołań między typami.
        let valid_ids: HashSet<u32> = numbered_ids.iter().map(|(id, _, _)| *id).collect();
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &type_entries {
                cat.insert(k, v)?;
            }
            for (k, v, id) in &multi_entries {
                if valid_ids.contains(id) {
                    cat.insert(k, v)?;
                }
            }
            for (id, schema, name) in &numbered_ids {
                let val = [schema.as_bytes(), &[0], name.as_bytes()].concat();
                cat.insert(&catalog::type_id_key(*id), &val)?;
            }
        }

        // Iteracyjnie usuń typy, które odwołują się do brakujących typów/słowników/zakresów.
        loop {
            let Ok(types) = catalog::load_all_types(&mut w) else {
                // Jeśli nie udało się wczytać typów (np. urwana domena/multirange), usuń problematyczny typ i spróbuj ponownie.
                break;
            };
            let mut drop_keys: Vec<(Vec<u8>, Option<u32>, String)> = Vec::new();
            for d in &types.domains {
                if types.check_reference(d.base_type, &|what| what.to_string()).is_err() {
                    drop_keys.push((catalog::obj_key(TYPE_TAG, &d.schema, &d.name), Some(d.id), format!("domain \"{}.{}\"", d.schema, d.name)));
                }
            }
            for c in &types.composites {
                if c.attributes.iter().any(|a| types.check_reference(a.ty, &|what| what.to_string()).is_err()) {
                    drop_keys.push((catalog::obj_key(TYPE_TAG, &c.schema, &c.name), Some(c.id), format!("composite type \"{}.{}\"", c.schema, c.name)));
                }
            }
            for r in &types.ranges {
                if types.check_reference(r.subtype, &|what| what.to_string()).is_err() {
                    drop_keys.push((catalog::obj_key(TYPE_TAG, &r.schema, &r.name), Some(r.id), format!("range type \"{}.{}\"", r.schema, r.name)));
                }
            }
            if drop_keys.is_empty() {
                break;
            }
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, id, label) in drop_keys {
                cat.delete(&k)?;
                if let Some(id) = id {
                    cat.delete(&catalog::type_id_key(id))?;
                }
                stats.warn(format!("dropped {label} referencing a missing type"));
            }
        }
        // Upewnij się, że `check_ranges` przechodzi (dla każdego zakresu istnieje wpis multirange).
        if let Ok(types) = catalog::load_all_types(&mut w) {
            for r in &types.ranges {
                if catalog::check_ranges(&mut w, std::slice::from_ref(r)).is_err() {
                    let mut cat = BTree::new(&mut w, Root::Catalog);
                    cat.delete(&catalog::obj_key(TYPE_TAG, &r.schema, &r.name))?;
                    cat.delete(&catalog::obj_key(TYPE_TAG, &r.multi_schema, &r.multi_name))?;
                    cat.delete(&catalog::type_id_key(r.id))?;
                    stats.warn(format!("dropped range type \"{}.{}\" with missing multirange entry", r.schema, r.name));
                }
            }
        }

        // Obiekty pełnego tekstu (tagi 19, 20, 21).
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
        if tsobject::check(&mut w, &|s| schema_set.contains(s)).is_err() {
            // W razie uszkodzonych list słownika albo brakujących referencji usuń konfiguracje i słowniki.
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for k in raw_catalog.keys() {
                if matches!(k.first().copied(), Some(CONFIG_TAG | DICTIONARY_TAG | CONTENT_TAG)) {
                    cat.delete(k)?;
                }
            }
            stats.warn("dropped corrupted text search configurations/dictionaries");
        }

        // Operatory (tag 18) i funkcje/agregaty (tag 8).
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() == Some(&OPERATOR_TAG)
                    && let Ok(op) = operator::decode(k, v)
                    && schema_set.contains(&op.schema)
                {
                    track_oid(&mut max_oid, op.oid);
                    cat.insert(k, v)?;
                }
            }
        }
        if operator::check(&mut w).is_err() {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for k in raw_catalog.keys() {
                if k.first() == Some(&OPERATOR_TAG) {
                    cat.delete(k)?;
                }
            }
            stats.warn("dropped corrupted operator entries");
        }
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() == Some(&FUNCTION_TAG)
                    && let Ok(f) = catalog::decode_function(k, v)
                    && schema_set.contains(&f.schema)
                {
                    track_oid(&mut max_oid, f.oid);
                    cat.insert(k, v)?;
                }
            }
        }
        if routine::check(&mut w).is_err() {
            stats.warn("some function entries failed validation and were dropped");
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for k in raw_catalog.keys() {
                if k.first() == Some(&FUNCTION_TAG) {
                    cat.delete(k)?;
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

        // Przekaż kontekst typów użytkownika dla dekodowania tabel (wartości granic partycji itd.).
        let loaded_types = catalog::load_all_types(&mut w).unwrap_or_default();
        let enum_map = (!loaded_types.enums.is_empty()).then(|| {
            Arc::new(loaded_types.enums.iter().cloned().map(|d| (d.id, Arc::new(d))).collect::<enum_type::EnumMap>())
        });
        let domain_map = loaded_types.clone().domain_map().ok().flatten();
        let _enums = enum_type::enter(enum_map);
        let _domains = domain::enter(domain_map);

        // Zdekoduj wszystkie tabele (tag 2).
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
                    if t.columns.iter().any(|c| loaded_types.check_reference(c.ty, &|what| what.to_string()).is_err()) {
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

        // Napraw relacje między tabelami (partycje, dziedziczenie, klucze obce).
        let live_tables: HashSet<(String, String)> = tables.iter().map(|t| (t.schema.clone(), t.name.clone())).collect();
        for t in &mut tables {
            if let Some(ref p) = t.parent
                && !live_tables.contains(p.as_ref())
            {
                stats.warn(format!("table \"{}.{}\" promoted to standalone because parent partition \"{}.{}\" was lost", t.schema, t.name, p.0, p.1));
                t.parent = None;
            }
            if let Some(ref mut scheme) = t.scheme {
                let s = Arc::make_mut(scheme);
                let before = s.children.len();
                s.children.retain(|c| live_tables.contains(&(c.schema.clone(), c.name.clone())));
                if s.children.len() < before {
                    stats.warn(format!("removed {} lost partition(s) from \"{}.{}\"", before - s.children.len(), t.schema, t.name));
                }
            }
            if !t.parents.is_empty() {
                let before = t.parents.len();
                t.parents.retain(|p| live_tables.contains(p));
                if t.parents.len() < before {
                    stats.warn(format!("removed {} lost parent table(s) from INHERITS of \"{}.{}\"", before - t.parents.len(), t.schema, t.name));
                }
            }
            let fk_before = t.foreign.len();
            t.foreign.retain(|f| live_tables.contains(&(f.schema.clone(), f.table.clone())));
            if t.foreign.len() < fk_before {
                stats.warn(format!("dropped {} foreign key(s) on \"{}.{}\" pointing to lost tables", fk_before - t.foreign.len(), t.schema, t.name));
            }
        }

        // Zapisz tabele z pustymi drzewami; indeksy wtórne tabel niepartycjonowanych trzymamy w `pending_indexes`,
        // bo `decode_table_in` odrzuca `ix.root == 0`.
        let mut used_indexes: HashSet<(String, String)> = HashSet::new();
        for t in &mut tables {
            let old_root = t.root;
            source_roots.insert((t.schema.clone(), t.name.clone()), old_root);
            if t.is_partitioned() {
                t.root = 0;
            } else {
                t.root = BTree::create(&mut w)?;
            }
            if !t.primary_key.is_empty() && !t.pk_name.is_empty()
                && used_indexes.insert((t.schema.clone(), t.pk_name.clone()))
            {
                catalog::register_index(&mut w, &t.schema, &t.pk_name, &t.name)?;
            }
            let mut kept_indexes = Vec::with_capacity(t.indexes.len());
            for mut ix in std::mem::take(&mut t.indexes) {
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
            if t.is_partitioned() {
                t.indexes = kept_indexes;
            } else if !kept_indexes.is_empty() {
                pending_indexes.insert((t.schema.clone(), t.name.clone()), kept_indexes);
                t.indexes = Vec::new();
            }
            catalog::save_table_raw(&mut w, t)?;
        }

        // Widoki (tag 6).
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() == Some(&VIEW_TAG)
                    && let Ok((schema, name)) = catalog::entry_pair(k, VIEW_TAG)
                    && schema_set.contains(schema)
                    && let Ok(view) = catalog::decode_view(schema, name, v)
                {
                    if view.columns.iter().all(|c| loaded_types.check_reference(c.data_type, &|w| w.to_string()).is_ok()) {
                        let mut v_mut = view;
                        for o in v_mut.oids() {
                            track_oid(&mut max_oid, *o);
                        }
                        cat.insert(k, v_mut_bytes(v))?;
                    } else {
                        stats.warn(format!("dropped view \"{schema}.{name}\" referencing a missing user type"));
                    }
                }
            }
        }
        if view::check(&mut w).is_err() {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for k in raw_catalog.keys() {
                if k.first() == Some(&VIEW_TAG) {
                    cat.delete(k)?;
                }
            }
            stats.warn("dropped views that failed integrity check after losing dependencies");
        }

        // Polityki RLS (tag 16).
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() == Some(&POLICY_TAG)
                    && let Ok(full_name) = std::str::from_utf8(&k[1..])
                    && let Ok(pol) = catalog::decode_policy(full_name, v)
                    && pol.policy.iter().flat_map(|p| &p.roles).all(|&id| all_roles.by_id(id).is_some())
                {
                    let mut parts = full_name.splitn(3, '\0');
                    if let (Some(s), Some(tbl), Some(_)) = (parts.next(), parts.next(), parts.next())
                        && live_tables.contains(&(s.to_string(), tbl.to_string()))
                    {
                        cat.insert(k, v)?;
                    }
                }
            }
        }

        // Uprawnienia (tag 14) i domyślne uprawnienia (tag 15).
        {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for (k, v) in &raw_catalog {
                if k.first() == Some(&ACCESS_TAG) && privileges::decode(k, v).is_ok() {
                    cat.insert(k, v)?;
                }
                if k.first() == Some(&DEFAULTS_TAG) && defaults::decode(k, v).is_ok() {
                    cat.insert(k, v)?;
                }
            }
        }
        if privileges::load(&mut w).and_then(|m| m.check(&mut w, &all_roles)).is_err() {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for k in raw_catalog.keys() {
                if k.first() == Some(&ACCESS_TAG) {
                    cat.delete(k)?;
                }
            }
            stats.warn("dropped privilege entries referencing missing objects or roles");
        }
        if defaults::check(&mut w, &all_roles).is_err() {
            let mut cat = BTree::new(&mut w, Root::Catalog);
            for k in raw_catalog.keys() {
                if k.first() == Some(&DEFAULTS_TAG) {
                    cat.delete(k)?;
                }
            }
            stats.warn("dropped default privilege entries referencing missing schemas or roles");
        }

        // Sprawdź wyzwalacze; jeśli jakaś tabela wskazuje na utraconą funkcję, usuń ten wyzwalacz.
        if let Ok(mut check_tables) = catalog::load_all(&mut w)
            && trigger::check(&mut w, &check_tables).is_err()
        {
            for t in &mut check_tables {
                if !t.triggers.is_empty() && trigger::check(&mut w, std::slice::from_ref(t)).is_err() {
                    stats.warn(format!("dropped broken trigger(s) on table \"{}.{}\"", t.schema, t.name));
                    t.triggers.clear();
                    catalog::save_table_raw(&mut w, t)?;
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

    // Krok 2b: wstawienie ocalałych wierszy tabel + odbudowa indeksów + sprawdzenie kluczy obcych.
    let loaded_types = {
        let snap = target.pager.snapshot();
        catalog::load_all_types(&mut snap.view()).unwrap_or_default()
    };
    let enum_map = (!loaded_types.enums.is_empty()).then(|| {
        Arc::new(loaded_types.enums.iter().cloned().map(|d| (d.id, Arc::new(d))).collect::<enum_type::EnumMap>())
    });
    let domain_map = loaded_types.domain_map().ok().flatten();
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
                if !t.above.is_empty() && !partition::fits(t, &row, None).unwrap_or(false) {
                    skipped_here += 1;
                    return;
                }
                batch.push((k, v));
                if batch.len() >= ROW_BATCH {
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

    // Odbuduj wszystkie indeksy wtórne od zera (B-tree, UNIQUE, GIN w formacie 32, GiST, HNSW).
    for t in &mut all_tables {
        if t.is_partitioned() {
            continue;
        }
        let Some(original) = pending_indexes.remove(&(t.schema.clone(), t.name.clone())) else {
            continue;
        };
        let mut w = target.pager.begin()?;
        let mut rebuilt = Vec::with_capacity(original.len());
        for ix in original {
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
                }
                Err(e) => {
                    if ix.root != 0 {
                        let _ = catalog::destroy_index_storage(&mut w, &ix);
                    }
                    stats.warn(format!(
                        "dropped index \"{}\" on table \"{}.{}\" during rebuild: {e}",
                        ix.name, t.schema, t.name
                    ));
                }
            }
        }
        t.indexes = rebuilt;
        catalog::save_table_raw(&mut w, t)?;
        w.commit()?;
    }

    // Sprawdź klucze obce: jeśli przez utratę wierszy rodzica jakiś FK jest zerwany, oznacz jako NOT VALID.
    let by_name: HashMap<(String, String), catalog::Table> = all_tables.iter().map(|t| ((t.schema.clone(), t.name.clone()), t.clone())).collect();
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
                    let row = codec::decode_row(t, &k, &v)?;
                    let Some(key) = foreign::key_of(&row, &fk.columns) else { continue };
                    if fk.period && key.last().is_some_and(|val| range::list(val).is_empty()) {
                        continue;
                    }
                    if !foreign::parent_exists(&mut w, parent, &fk, &key)? {
                        broken = true;
                        break;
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

fn v_mut_bytes(v: &[u8]) -> &[u8] {
    v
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
