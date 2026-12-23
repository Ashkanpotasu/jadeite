//! Zmiany schematu: CREATE, ALTER i DROP dla tabel, indeksów i sekwencji.
//!
//! ALTER TABLE zmienia sam opis tabeli, gdy się da (nazwy, DEFAULT, nowa kolumna bez wartości,
//! dłuższy VARCHAR). Pozostałe zmiany przepisują tabelę do nowych drzew ([`rebuild`]).

use std::collections::{HashMap, HashSet};
use std::ops::Bound as Range;
use std::sync::Arc;

use super::ast::*;
use super::catalog::{self, CatalogCollations, Check, Column, ForeignKey, Index, IndexExpr, Part, Table, UserType, View};
use super::collation::{self, Collation, CollationDef, Provider};
use super::domain::{self, DomainCheck, DomainDef};
use super::enum_type::{self, EnumDef, EnumLabel};
use super::exec::{Checks, ColumnInfo, Env, add_index_entry, bind_checks, bind_generated, checked_entries, checked_key, default_expr, index_key_text, key_text, set_detail};
use super::plan::output_name;
use super::routine::{self, InUse};
use super::expr::{Binder, Bound, ScopeTable, Session, eval, stored_path};
use super::foreign::{key_of, missing_parent, parent_exists};
use super::trigger::{self, Event, Transitions};
use super::parser::{parse_expr, rename_in_expr};
use super::types::{DataType, Value};
use super::codec::{decode_row, encode_row, index_prefix};
use super::gin::Ops;
use super::hnsw;
use super::temp;
use super::view;
use super::zone::{self, Dependence};
use crate::btree::{self, BTree, Iter, Root, Source};
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::page::{PageId, put_u64};
use crate::pager::{PageRead, PageWrite, WriteView, freelist_pages};
use crate::rowlock;

/// Limit PostgreSQL.
pub(super) const MAX_COLUMNS: usize = 1600;

// ---------------------------------------------------------------- pomocnicze

/// Sprawdza nazwę nowego/docelowego schematu (czy nie jest zastrzeżona).
fn check_user_schema(name: &Name) -> Result<()> {
    if catalog::is_reserved_schema(&name.text) {
        if name.text.starts_with("pg_") {
            return Err(sql_err_at("42939", format!("unacceptable schema name \"{}\"", name.text), name.pos)
                .with_detail("The prefix \"pg_\" is reserved for system schemas."));
        }
        return Err(sql_err_at("42501", format!("permission denied for schema {}", name.text), name.pos));
    }
    Ok(())
}

/// Sprawdza, czy schemat docelowy istnieje i nie jest zastrzeżony.
fn require_existing_schema(w: &mut WriteView, env: Env, name: &Name) -> Result<String> {
    if name.text == temp::ALIAS || temp::is_temp_schema(&name.text) {
        return Err(sql_err_at("0A000", "cannot move objects into or out of temporary schemas", name.pos));
    }
    check_user_schema(name)?;
    if !env.shared.objects.schema_exists(&mut *w, env.private, &name.text)? {
        return Err(sql_err_at("3F000", format!("schema \"{}\" does not exist", name.text), name.pos));
    }
    Ok(name.text.clone())
}

/// Wyznacza schemat docelowy dla nowego obiektu, który nie może być tymczasowy (`CREATE MATVIEW/COLLATION/FUNCTION/TYPE/DOMAIN`);
/// dla tabel, widoków i sekwencji: [`temp::relation_schema`].
pub(super) fn target_schema(w: &mut WriteView, env: Env, name: &ObjectName) -> Result<String> {
    match &name.schema {
        Some(s) if s.text == temp::ALIAS || temp::is_temp_schema(&s.text) => Err(temp::only_relations(s.pos)),
        Some(s) => require_existing_schema(w, env, s),
        None => match env.shared.objects.creation_schema(&mut *w, env.private, env.search_path())? {
            s if s == temp::ALIAS => Err(temp::only_relations(name.pos())),
            s => Ok(s),
        },
    }
}

/// `CREATE SCHEMA [IF NOT EXISTS] name`.
pub fn create_schema(w: &mut WriteView, env: Env, name: &Name, if_not_exists: bool) -> Result<()> {
    if name.text.starts_with("pg_") {
        return Err(sql_err_at("42939", format!("unacceptable schema name \"{}\"", name.text), name.pos)
            .with_detail("The prefix \"pg_\" is reserved for system schemas."));
    }
    if name.text == "information_schema" || env.shared.objects.schema_exists(&mut *w, env.private, &name.text)? {
        if if_not_exists {
            return Ok(());
        }
        return Err(sql_err_at("42P06", format!("schema \"{}\" already exists", name.text), name.pos));
    }
    catalog::create_schema(w, &name.text)
}

/// `DROP SCHEMA [IF EXISTS] name [, ...] [CASCADE | RESTRICT]`.
pub fn drop_schema(w: &mut WriteView, env: Env, names: &[Name], if_exists: bool, cascade: bool) -> Result<()> {
    for name in names {
        if catalog::is_reserved_schema(&name.text) {
            let msg = format!("cannot drop schema {} because it is required by the database system", name.text);
            return Err(sql_err_at("2BP01", msg, name.pos));
        }
        if !catalog::schema_exists(&mut *w, &name.text)? {
            if if_exists {
                continue;
            }
            return Err(sql_err_at("3F000", format!("schema \"{}\" does not exist", name.text), name.pos));
        }
        let s = &name.text;
        let views = catalog::load_views_in(&mut *w, s)?;
        let tables = catalog::load_tables_in(&mut *w, s)?;
        let sequences = catalog::load_sequences_in(&mut *w, s)?;
        let functions = catalog::load_functions_in(&mut *w, s)?;
        let collations = catalog::load_collations_in(&mut *w, s)?;
        let (enums, domains) = catalog::load_types_in(&mut *w, s)?;
        let empty = views.is_empty()
            && tables.is_empty()
            && sequences.is_empty()
            && functions.is_empty()
            && collations.is_empty()
            && enums.is_empty()
            && domains.is_empty();
        if !empty && !cascade {
            let mut details = Vec::new();
            for v in &views {
                let kind = if v.materialized { "materialized view" } else { "view" };
                details.push(format!("{kind} {} depends on schema {s}", catalog::display_object(s, &v.name)));
            }
            for t in tables.iter().filter(|t| t.materialized.is_none()) {
                details.push(format!("table {} depends on schema {s}", catalog::display_object(s, &t.name)));
            }
            for seq in &sequences {
                details.push(format!("sequence {} depends on schema {s}", catalog::display_object(s, &seq.name)));
            }
            for f in &functions {
                details.push(format!("function {} depends on schema {s}", f.display_signature()));
            }
            for c in &collations {
                details.push(format!("collation {} depends on schema {s}", catalog::display_object(s, &c.name)));
            }
            for ty in &enums {
                details.push(format!("type {} depends on schema {s}", catalog::display_object(s, &ty.name)));
            }
            for d in &domains {
                details.push(format!("domain {} depends on schema {s}", catalog::display_object(s, &d.name)));
            }
            let mut e = sql_err_at("2BP01", format!("cannot drop schema {s} because other objects depend on it"), name.pos);
            set_detail(&mut e, details.join("\n"));
            return Err(e.with_hint(CASCADE_HINT));
        }
        if cascade {
            drop_schema_contents(w, env, s, name.pos)?;
        }
        catalog::drop_schema_entry(w, s)?;
    }
    Ok(())
}

/// Usuwa wszystko, co leży w schemacie (`CASCADE`); sam wpis schematu zostaje.
pub(super) fn drop_schema_contents(w: &mut WriteView, env: Env, s: &str, pos: usize) -> Result<()> {
    let views = catalog::load_views_in(&mut *w, s)?;
    let tables = catalog::load_tables_in(&mut *w, s)?;
    let sequences = catalog::load_sequences_in(&mut *w, s)?;
    let functions = catalog::load_functions_in(&mut *w, s)?;
    let collations = catalog::load_collations_in(&mut *w, s)?;
    let (enums, domains) = catalog::load_types_in(&mut *w, s)?;
    // Najpierw widoki (także zmaterializowane)
    for v in views {
        if catalog::load_view(&mut *w, s, &v.name)?.is_some() {
            let obj = ObjectName::qualified(Name { text: s.to_string(), pos }, Name { text: v.name, pos });
            view::drop_views(w, env, &[obj], true, true, v.materialized)?;
        }
    }
    // Potem tabele (z kaskadą na zewnętrzne FK/widoki)
    let table_names: Vec<ObjectName> = tables
        .into_iter()
        .filter(|t| t.materialized.is_none())
        .map(|t| ObjectName::qualified(Name { text: s.to_string(), pos }, Name { text: t.name, pos }))
        .collect();
    if !table_names.is_empty() {
        drop_tables(w, env, &table_names, true, true)?;
    }
    // Funkcje i procedury
    for f in functions {
        let exists = catalog::load_functions(&mut *w, s, f.name())?
            .into_iter()
            .find(|x| x.types().eq(f.types()));
        if let Some(f) = exists {
            routine::drop_dependents(w, env, &f, true)?;
            catalog::drop_function(w, &f)?;
        }
    }
    // Sekwencje
    for seq in sequences {
        let obj = ObjectName::qualified(Name { text: s.to_string(), pos }, Name { text: seq.name, pos });
        drop_sequence(w, env, &obj, true, true)?;
    }
    // Sortowania
    let coll_names: Vec<ObjectName> = collations
        .into_iter()
        .map(|c| ObjectName::qualified(Name { text: s.to_string(), pos }, Name { text: c.name, pos }))
        .collect();
    if !coll_names.is_empty() {
        drop_collation(w, env, &coll_names, true, true)?;
    }
    // Domeny użytkownika (przed enumami, bo mogą od nich zależeć)
    let dom_names: Vec<ObjectName> = domains
        .into_iter()
        .map(|d| ObjectName::qualified(Name { text: s.to_string(), pos }, Name { text: d.name, pos }))
        .collect();
    if !dom_names.is_empty() {
        drop_domain(w, env, &dom_names, true, true)?;
    }
    // Typy użytkownika (ENUM)
    let type_names: Vec<ObjectName> = enums
        .into_iter()
        .map(|ty| ObjectName::qualified(Name { text: s.to_string(), pos }, Name { text: ty.name, pos }))
        .collect();
    if !type_names.is_empty() {
        drop_type(w, env, &type_names, true, true)?;
    }
    Ok(())
}

/// `ALTER SCHEMA old RENAME TO new`.
pub fn alter_schema_rename(w: &mut WriteView, env: Env, old: &Name, new: &Name) -> Result<()> {
    check_user_schema(old)?;
    check_user_schema(new)?;
    if !catalog::schema_exists(&mut *w, &old.text)? {
        return Err(sql_err_at("3F000", format!("schema \"{}\" does not exist", old.text), old.pos));
    }
    if old.text == new.text {
        return Ok(());
    }
    if catalog::schema_exists(&mut *w, &new.text)? {
        return Err(sql_err_at("42P06", format!("schema \"{}\" already exists", new.text), new.pos));
    }
    let old_s = &old.text;
    let new_s = &new.text;
    // Najpierw przepisz teksty i zależności widoków (gdy obiekty wciąż leżą pod starą nazwą schematu)
    view::before_schema_rename(w, env, old_s, new_s)?;
    let comment = catalog::schema_comment(&mut *w, old_s)?;
    catalog::create_schema(w, new_s)?;
    if comment.is_some() {
        catalog::comment_schema(w, new_s, &comment)?;
    }
    // Przenieś sekwencje
    for seq in catalog::load_sequences_in(&mut *w, old_s)? {
        catalog::move_sequence(w, &seq, new_s)?;
    }
    // Przenieś sortowania
    for mut c in catalog::load_collations_in(&mut *w, old_s)? {
        catalog::drop_collation(w, old_s, &c.name)?;
        c.schema = new_s.clone();
        catalog::save_collation(w, &c)?;
    }
    // Przenieś typy użytkownika (ENUM i DOMAIN)
    let (enums, domains) = catalog::load_types_in(&mut *w, old_s)?;
    for ty in enums {
        rename_type_in_tables(w, old_s, &ty.name, new_s, &ty.name)?;
        catalog::move_enum(w, &ty, new_s, &ty.name)?;
    }
    for d in domains {
        rename_type_in_tables(w, old_s, &d.name, new_s, &d.name)?;
        catalog::move_domain(w, &d, new_s, &d.name)?;
    }
    refresh_types(w, env)?;
    // Przenieś funkcje
    for mut f in catalog::load_functions_in(&mut *w, old_s)? {
        catalog::drop_function(w, &f)?;
        f.schema = new_s.clone();
        if let Some((rs, _)) = &mut f.row_of
            && rs == old_s
        {
            *rs = new_s.clone();
        }
        catalog::save_function(w, &f)?;
    }
    // Zaktualizuj `row_of` w funkcjach z innych schematów
    for mut f in catalog::load_all_functions(&mut *w)? {
        if let Some((rs, _)) = &mut f.row_of
            && rs == old_s
        {
            *rs = new_s.clone();
            catalog::save_function(w, &f)?;
        }
    }
    // Przenieś widoki i zaktualizuj schematy funkcji wyzwalaczy
    for mut v in catalog::load_all_views(&mut *w)? {
        let in_old = v.schema == *old_s;
        let mut trig_changed = false;
        for tr in &mut v.triggers {
            if tr.function_schema == *old_s {
                tr.function_schema = new_s.clone();
                trig_changed = true;
            }
        }
        if in_old {
            catalog::drop_view(w, old_s, &v.name)?;
            v.schema = new_s.clone();
            catalog::save_view(w, &v)?;
        } else if trig_changed {
            catalog::save_view(w, &v)?;
        }
    }
    // Przenieś tabele, ich indeksy oraz zaktualizuj FK/wyzwalacze/sortowania we wszystkich tabelach
    for mut t in catalog::load_all_unbound(&mut *w)? {
        let in_old = t.schema == *old_s;
        let mut changed = false;
        for f in &mut t.foreign {
            if f.schema == *old_s {
                f.schema = new_s.clone();
                changed = true;
            }
        }
        for tr in &mut t.triggers {
            if tr.function_schema == *old_s {
                tr.function_schema = new_s.clone();
                changed = true;
            }
        }
        for col in &mut t.columns {
            if col.collation_schema.as_deref() == Some(old_s.as_str()) {
                col.collation_schema = Some(new_s.clone());
                changed = true;
            }
        }
        for ix in &mut t.indexes {
            for c in ix.collations.iter_mut().flatten() {
                if c.0 == *old_s {
                    c.0 = new_s.clone();
                    changed = true;
                }
            }
        }
        if in_old {
            env.check_unused(w, old_s, &t.name, "ALTER SCHEMA RENAME")?;
            rowlock::table(t.id, &t.name)?;
            if !t.primary_key.is_empty() {
                catalog::unregister_index(w, old_s, &t.pk_name)?;
                catalog::register_index(w, new_s, &t.pk_name, &t.name)?;
            }
            for ix in &t.indexes {
                catalog::unregister_index(w, old_s, &ix.name)?;
                catalog::register_index(w, new_s, &ix.name, &t.name)?;
            }
            catalog::delete_table_entry(w, old_s, &t.name)?;
            t.schema = new_s.clone();
            catalog::save_table(w, &t)?;
        } else if changed {
            catalog::save_table(w, &t)?;
        }
    }
    if let Some(d) = env.deferred {
        crate::cache::lock(d).rename_schema(old_s, new_s);
    }
    catalog::drop_schema_entry(w, old_s)
}

/// `SET SCHEMA`: obiekt tymczasowy zostaje w swoim schemacie.
fn not_temporary(schema: &str) -> Result<()> {
    match temp::is_temp_schema(schema) {
        true => Err(sql_err("0A000", "cannot move objects into or out of temporary schemas")),
        false => Ok(()),
    }
}

/// Przenosi tabelę lub widok zmaterializowany do innego schematu.
fn move_table_schema(w: &mut WriteView, env: Env, t: &mut Table, new_schema: &Name) -> Result<()> {
    let target = require_existing_schema(w, env, new_schema)?;
    not_temporary(&t.schema)?;
    if t.schema == target {
        return Ok(());
    }
    let old_schema = t.schema.clone();
    let rel = t.name.clone();
    if catalog::name_taken(&mut *w, &target, &rel)? {
        return Err(sql_err_at("42P07", format!("relation \"{rel}\" already exists in schema \"{target}\""), new_schema.pos));
    }
    if !t.primary_key.is_empty() && catalog::name_taken(&mut *w, &target, &t.pk_name)? {
        return Err(sql_err_at("42P07", format!("relation \"{}\" already exists in schema \"{target}\"", t.pk_name), new_schema.pos));
    }
    for ix in &t.indexes {
        if catalog::name_taken(&mut *w, &target, &ix.name)? {
            return Err(sql_err_at("42P07", format!("relation \"{}\" already exists in schema \"{target}\"", ix.name), new_schema.pos));
        }
    }
    for seq_name in t.columns.iter().filter_map(|c| c.sequence.as_deref()) {
        if catalog::name_taken(&mut *w, &target, seq_name)? {
            return Err(sql_err_at("42P07", format!("relation \"{seq_name}\" already exists in schema \"{target}\""), new_schema.pos));
        }
    }
    view::before_set_schema(w, env, &old_schema, &rel, &target)?;
    // Przenieś własne sekwencje (SERIAL/IDENTITY)
    for seq_name in t.columns.iter().filter_map(|c| c.sequence.clone()).collect::<Vec<_>>() {
        if let Some(seq) = catalog::load_sequence(&mut *w, &old_schema, &seq_name)? {
            catalog::move_sequence(w, &seq, &target)?;
        }
    }
    // Przenieś indeksy
    if !t.primary_key.is_empty() {
        catalog::unregister_index(w, &old_schema, &t.pk_name)?;
        catalog::register_index(w, &target, &t.pk_name, &rel)?;
    }
    for ix in &t.indexes {
        catalog::unregister_index(w, &old_schema, &ix.name)?;
        catalog::register_index(w, &target, &ix.name, &rel)?;
    }
    // Przenieś tabelę i zaktualizuj klucze obce
    for f in t.foreign.iter_mut().filter(|f| f.schema == old_schema && f.table == rel) {
        f.schema = target.clone();
    }
    catalog::delete_table_entry(w, &old_schema, &rel)?;
    t.schema = target.clone();
    catalog::save_table(w, t)?;
    if t.materialized.is_some()
        && let Some(mut v) = catalog::load_view(&mut *w, &old_schema, &rel)?
    {
        catalog::drop_view(w, &old_schema, &rel)?;
        v.schema = target.clone();
        catalog::save_view(w, &v)?;
    }
    if let Some(d) = env.deferred {
        crate::cache::lock(d).move_table(&old_schema, &rel, &target);
    }
    update_referrers(w, &old_schema, &rel, &target, &rel, |f| f.schema = target.clone())
}

/// `ALTER [MATERIALIZED] VIEW name SET SCHEMA new_schema`.
pub fn set_view_schema(w: &mut WriteView, env: Env, name: &ObjectName, if_exists: bool, new_schema: &Name, materialized: bool) -> Result<()> {
    let v = match env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), name) {
        Ok(v) => v,
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(()),
        Err(e) => return Err(e),
    };
    let has_v = v.is_some();
    let Some(v) = v.filter(|v| v.materialized == materialized) else {
        let what = if materialized { "materialized view" } else { "view" };
        if env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), name).ok().flatten().is_some() || has_v {
            return Err(view::not_a(&name.name, what));
        }
        return if if_exists {
            Ok(())
        } else {
            Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", name.name.text), name.pos()))
        };
    };
    env.check_unused(w, &v.schema, &v.name, if materialized { "ALTER MATERIALIZED VIEW" } else { "ALTER VIEW" })?;
    if materialized {
        let mut t = catalog::load(&mut *w, &v.schema, &v.name)?
            .ok_or_else(|| Error::Corruption(format!("materialized view \"{}\" has no table", v.name)))?;
        rowlock::table(t.id, &t.name)?;
        return move_table_schema(w, env, &mut t, new_schema);
    }
    let target = require_existing_schema(w, env, new_schema)?;
    not_temporary(&v.schema)?;
    if v.schema == target {
        return Ok(());
    }
    if catalog::name_taken(&mut *w, &target, &v.name)? {
        return Err(sql_err_at("42P07", format!("relation \"{}\" already exists in schema \"{target}\"", v.name), new_schema.pos));
    }
    view::before_set_schema(w, env, &v.schema, &v.name, &target)?;
    let mut v = catalog::load_view(&mut *w, &v.schema, &v.name)?.ok_or_else(|| sql_err("XX000", "view disappeared"))?;
    let old_schema = v.schema.clone();
    catalog::drop_view(w, &old_schema, &v.name)?;
    v.schema = target;
    catalog::save_view(w, &v)
}

/// `ALTER SEQUENCE/FUNCTION/PROCEDURE/ROUTINE/COLLATION ... SET SCHEMA`.
pub fn set_schema(w: &mut WriteView, env: Env, kind: SchemaObjKind, name: &ObjectName, args: Option<&[TypeName]>, if_exists: bool, new_schema: &Name) -> Result<()> {
    let target = require_existing_schema(w, env, new_schema)?;
    match kind {
        SchemaObjKind::Type => {
            let ut = env
                .shared
                .objects
                .resolve_type(&mut *w, env.private, env.search_path(), name)?
                .ok_or_else(|| sql_err_at("42704", format!("type \"{}\" does not exist", name.name.text), name.pos()))?;
            if ut.schema() == target {
                return Ok(());
            }
            if catalog::type_name_taken(&mut *w, &target, ut.name())? {
                return Err(sql_err_at("42710", format!("type \"{}\" already exists in schema \"{target}\"", ut.name()), new_schema.pos));
            }
            view::before_type_set_schema(w, env, ut.schema(), ut.name(), &target)?;
            rename_type_in_tables(w, ut.schema(), ut.name(), &target, ut.name())?;
            match ut {
                UserType::Enum(def) => {
                    catalog::move_enum(w, &def, &target, &def.name)?;
                }
                UserType::Domain(def) => {
                    catalog::move_domain(w, &def, &target, &def.name)?;
                }
            }
            refresh_types(w, env)
        }
        SchemaObjKind::Domain => {
            let ut = env
                .shared
                .objects
                .resolve_type(&mut *w, env.private, env.search_path(), name)?
                .ok_or_else(|| sql_err_at("42704", format!("type \"{}\" does not exist", name.name.text), name.pos()))?;
            let UserType::Domain(def) = ut else {
                return Err(sql_err_at("42809", format!("\"{}\" is not a domain", name.name.text), name.pos()));
            };
            if def.schema == target {
                return Ok(());
            }
            if catalog::type_name_taken(&mut *w, &target, &def.name)? {
                return Err(sql_err_at("42710", format!("type \"{}\" already exists in schema \"{target}\"", def.name), new_schema.pos));
            }
            view::before_type_set_schema(w, env, &def.schema, &def.name, &target)?;
            rename_type_in_tables(w, &def.schema, &def.name, &target, &def.name)?;
            catalog::move_domain(w, &def, &target, &def.name)?;
            refresh_types(w, env)
        }
        SchemaObjKind::Sequence => {
            let found = match env.shared.objects.resolve_sequence(&mut *w, true, env.search_path(), name.schema_str(), &name.name.text) {
                Ok(s) => s,
                Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(()),
                Err(e) => return Err(e),
            };
            let Some(seq) = found else {
                return no_sequence(name, if_exists);
            };
            not_temporary(&seq.schema)?;
            if seq.schema == target {
                return Ok(());
            }
            for t in catalog::load_all(&mut *w)? {
                if t.schema == seq.schema && t.columns.iter().any(|c| c.sequence.as_deref() == Some(&seq.name)) {
                    return Err(sql_err_at("0A000", format!("cannot move sequence \"{}\" because it is owned by table \"{}\"", seq.name, t.name), name.pos()));
                }
            }
            if catalog::name_taken(&mut *w, &target, &seq.name)? {
                return Err(sql_err_at("42P07", format!("relation \"{}\" already exists in schema \"{target}\"", seq.name), new_schema.pos));
            }
            catalog::move_sequence(w, &seq, &target)
        }
        SchemaObjKind::Collation => {
            let coll = env
                .shared
                .objects
                .resolve_collation(&mut *w, true, env.search_path(), name)?
                .ok_or_else(|| collation::unknown(&name.name))?;
            if coll.schema == "pg_catalog" {
                return Err(sql_err_at("0A000", format!("cannot alter built-in collation \"{}\"", name.name.text), name.pos()));
            }
            if coll.schema == target {
                return Ok(());
            }
            if catalog::load_collation(&mut *w, &target, &coll.name)?.is_some() {
                return Err(sql_err_at("42710", format!("collation \"{}\" already exists in schema \"{target}\"", coll.name), new_schema.pos));
            }
            let old_schema = coll.schema.clone();
            let mut def = catalog::load_collation(&mut *w, &old_schema, &coll.name)?
                .ok_or_else(|| collation::unknown(&name.name))?;
            view::before_collation_set_schema(w, env, &old_schema, &coll.name, &target)?;
            catalog::drop_collation(w, &old_schema, &coll.name)?;
            def.schema = target.clone();
            catalog::save_collation(w, &def)?;
            for mut t in catalog::load_all_unbound(&mut *w)? {
                let mut changed = false;
                for c in &mut t.columns {
                    if c.collation_schema.as_deref() == Some(old_schema.as_str()) && c.collation_name.as_deref() == Some(coll.name.as_str()) {
                        c.collation_schema = Some(target.clone());
                        changed = true;
                    }
                }
                for ix in &mut t.indexes {
                    for c in ix.collations.iter_mut().flatten() {
                        if c.0 == old_schema && c.1 == coll.name {
                            c.0 = target.clone();
                            changed = true;
                        }
                    }
                }
                if changed {
                    catalog::save_table(w, &t)?;
                }
            }
            Ok(())
        }
        SchemaObjKind::Function | SchemaObjKind::Procedure | SchemaObjKind::Routine => {
            let rk = match kind {
                SchemaObjKind::Function => RoutineKind::Function,
                SchemaObjKind::Procedure => RoutineKind::Procedure,
                SchemaObjKind::Routine => RoutineKind::Any,
                _ => unreachable!(),
            };
            let fref = FunctionRef { name: name.clone(), args: args.map(|a| a.to_vec()) };
            let mut f = routine::resolve_target(w, env, &fref, rk)?.ok_or_else(|| {
                sql_err_at("42883", format!("could not find a routine named \"{}\"", name.name.text), name.pos())
            })?;
            if f.schema == target {
                return Ok(());
            }
            let existing = catalog::load_functions(&mut *w, &target, f.name())?;
            if existing.iter().any(|x| x.types().eq(f.types())) {
                return Err(sql_err_at("42723", format!("function {} already exists in schema \"{target}\"", f.signature()), new_schema.pos));
            }
            let old_schema = f.schema.clone();
            let fname = f.name().to_string();
            view::before_function_set_schema(w, env, &old_schema, &fname, &target)?;
            catalog::drop_function(w, &f)?;
            f.schema = target.clone();
            catalog::save_function(w, &f)?;
            for mut t in catalog::load_all_unbound(&mut *w)? {
                let mut changed = false;
                for tr in &mut t.triggers {
                    if tr.function_schema == old_schema && tr.function == fname {
                        tr.function_schema = target.clone();
                        changed = true;
                    }
                }
                if changed {
                    catalog::save_table(w, &t)?;
                }
            }
            for mut v in catalog::load_all_views(&mut *w)? {
                let mut changed = false;
                for tr in &mut v.triggers {
                    if tr.function_schema == old_schema && tr.function == fname {
                        tr.function_schema = target.clone();
                        changed = true;
                    }
                }
                if changed {
                    catalog::save_view(w, &v)?;
                }
            }
            Ok(())
        }
    }
}

/// `true`, gdy nazwa jest wolna w `schema`; zajęta to błąd albo (IF NOT EXISTS) `false`.
pub fn free_name(w: &mut WriteView, schema: &str, n: &Name, if_not_exists: bool) -> Result<bool> {
    match catalog::name_taken(&mut *w, schema, &n.text)? {
        false => match catalog::type_exists(&mut *w, schema, &n.text)? {
            false => Ok(true),
            true if if_not_exists => Ok(false),
            true => Err(sql_err_at("42710", format!("type \"{}\" already exists", n.text), n.pos)),
        },
        true if if_not_exists => Ok(false),
        true => Err(sql_err_at("42P07", format!("relation \"{}\" already exists", n.text), n.pos)),
    }
}

/// Nazwa w stylu PostgreSQL: `baza_etykieta`, do 63 bajtów, z numerem, gdy zajęta.
fn numbered(base: &str, label: &str, mut taken: impl FnMut(&str) -> Result<bool>) -> Result<String> {
    for n in 0.. {
        let label = if n == 0 { label.to_string() } else { format!("{label}{n}") };
        let name = format!("{}_{label}", &base[..base.floor_char_boundary(62 - label.len())]);
        if !taken(&name)? {
            return Ok(name);
        }
    }
    unreachable!("some suffix is free")
}

/// Wolna nazwa indeksu lub sekwencji w schemacie `schema`. `table` może jeszcze nie być w katalogu.
fn pick_name(w: &mut WriteView, schema: &str, table: &str, base: &str, label: &str) -> Result<String> {
    numbered(base, label, |n| Ok(n == table || catalog::name_taken(&mut *w, schema, n)?))
}

/// Typ, którego nie zapisujemy w tabeli ani indeksie (`regconfig` – tylko w wyrażeniach).
fn storable(ty: DataType, pos: usize) -> Result<()> {
    if ty == DataType::RegConfig || ty.element() == Some(DataType::RegConfig) {
        return Err(sql_err_at("0A000", "type regconfig is supported only in expressions, not as a stored value", pos));
    }
    Ok(())
}

/// Typ bez kolejności nie może być w kluczu ani indeksie (jak w PostgreSQL).
fn no_btree(ty: DataType, pos: usize) -> Result<()> {
    storable(ty, pos)?;
    if ty.require(true).is_ok() {
        return Ok(());
    }
    Err(sql_err_at("42704", format!("data type {} has no default operator class for access method \"btree\"", ty.base_name()), pos))
}

/// Numery kolumn z listy nazw (klucz główny, UNIQUE, klucz obcy).
fn key_columns(columns: &[Column], names: &[Name], what: &str) -> Result<Vec<usize>> {
    let mut key = Vec::with_capacity(names.len());
    for n in names {
        let Some(i) = columns.iter().position(|x| x.name == n.text) else {
            return Err(sql_err_at("42703", format!("column \"{}\" named in key does not exist", n.text), n.pos));
        };
        if key.contains(&i) {
            return Err(sql_err_at("42701", format!("column \"{}\" appears twice in {what}", n.text), n.pos));
        }
        no_btree(columns[i].ty, n.pos)?;
        key.push(i);
    }
    Ok(key)
}

pub fn join_names(columns: &[Column], key: &[usize], sep: &str) -> String {
    key.iter().map(|&c| columns[c].name.as_str()).collect::<Vec<_>>().join(sep)
}

/// Wiersze tabeli po kolei, czytane porcjami – `f` może w tym czasie zmieniać inne drzewa.
fn scan_rows(w: &mut WriteView, t: &Table, mut f: impl FnMut(&mut WriteView, &[u8], Vec<Value>) -> Result<()>) -> Result<()> {
    let mut after: Option<Vec<u8>> = None;
    loop {
        let start = after.as_deref().map_or(Range::Unbounded, Range::Excluded);
        let batch = Iter::new(Source::Borrowed(&mut *w), t.tree(), start, Range::Unbounded).take(256).collect::<Result<Vec<_>>>()?;
        let Some((last, _)) = batch.last() else { return Ok(()) };
        after = Some(last.clone());
        for (k, v) in &batch {
            let row = decode_row(t, k, v)?;
            f(w, k, row)?;
        }
    }
}

fn is_empty(w: &mut WriteView, t: &Table) -> Result<bool> {
    Ok(BTree::new(w, t.tree()).last_key()?.is_none())
}

fn contains_nulls(t: &Table, c: usize) -> Error {
    sql_err("23502", format!("column \"{}\" of relation \"{}\" contains null values", t.columns[c].name, t.name))
}

fn check_violated(t: &Table, c: &Check) -> Error {
    sql_err("23514", format!("check constraint \"{}\" of relation \"{}\" is violated by some row", c.name, t.name))
}

/// Sprawdza wartość domyślną od razu, a nie dopiero przy pierwszym INSERT.
/// `new` = wyrażenie z tej instrukcji (inaczej: z katalogu).
fn check_default(w: &mut WriteView, env: Env, e: &Expr, column: &str, ty: DataType, new: bool, schema: &str) -> Result<()> {
    let sequences = Session::new(w, &env.shared.objects, true, true).with_search_path(env.search_path()).with_stored_path(schema);
    let _literals = zone::literals(if new { zone::Literals::Stored } else { zone::Literals::Utc });
    Binder::plain(&[], env.now, Some(&sequences)).assign(e, column, ty).map(drop).map_err(|err| match err {
        Error::Sql(s) if s.code == "42703" => {
            sql_err_at("0A000", "cannot use column reference in DEFAULT expression", s.position.unwrap_or(0))
        }
        err => err,
    })
}

/// Sprawdza wyrażenie kolumny generowanej `c` podane w tej instrukcji.
fn check_generated(w: &mut WriteView, env: Env, t: &Table, c: usize) -> Result<()> {
    let lookup = CatalogCollations::with_search_path(w, &stored_path(&t.schema, env.search_path()));
    catalog::bind_generated(t, c, false, Some(&lookup)).map(drop)
}

fn resolve_type_name(w: &mut WriteView, env: Env, ty: &TypeName) -> Result<(DataType, Option<Arc<EnumDef>>)> {
    match ty {
        TypeName::Builtin(d) => Ok((*d, None)),
        TypeName::Custom { name, array } => {
            let ut = env
                .shared
                .objects
                .resolve_type(&mut *w, env.private, env.search_path(), name)?
                .ok_or_else(|| sql_err_at("42704", format!("type \"{}\" does not exist", name.name.text), name.pos()))?;
            match ut {
                UserType::Enum(def) => {
                    let d = DataType::Enum(def.id);
                    Ok((if *array { d.array_of() } else { d }, Some(def)))
                }
                UserType::Domain(def) => {
                    if *array && def.root_type.is_array() {
                        return Err(sql_err_at("0A000", "arrays of domains over array types are not supported", name.pos()));
                    }
                    let d = DataType::Domain(def.id);
                    let full = if *array { d.array_of() } else { d };
                    let storage = full.storage_type();
                    let eid = match storage {
                        DataType::Enum(id) => Some(id),
                        _ => match storage.element() {
                            Some(DataType::Enum(id)) => Some(id),
                            _ => None,
                        },
                    };
                    let enum_def = match eid {
                        Some(id) => catalog::load_enum_by_id(&mut *w, id)?.map(Arc::new),
                        None => None,
                    };
                    Ok((full, enum_def))
                }
            }
        }
    }
}

fn new_column(w: &mut WriteView, env: Env, schema: &str, table: &str, col: &ColumnSpec) -> Result<Column> {
    let name = &col.name.text;
    let (ty, enum_def) = resolve_type_name(w, env, &col.ty)?;
    storable(ty, col.name.pos)?;
    if let Some((e, _)) = col.default.as_ref().filter(|_| !col.generated) {
        check_default(w, env, e, name, ty, true, schema)?;
    }
    let mut sequence = None;
    if let Some((_, options)) = &col.sequence {
        let seq = pick_name(w, schema, table, &format!("{table}_{name}"), "seq")?;
        catalog::create_sequence(w, &env.shared.objects, schema, &seq, *options, true)?;
        sequence = Some(seq);
    }
    let identity = col.sequence.and_then(|s| s.0);
    let (mut collation_schema, mut collation_name, mut collation) = resolve_column_collation(w, env.search_path(), ty, col.collation.as_ref())?;
    if col.collation.is_none()
        && let DataType::Domain(id) = ty
        && ty.is_collatable()
        && let Some(dm) = domain::current()
    {
        let (cs, cn, c) = domain::effective_collation(&dm, id);
        if cn.is_some() {
            collation_schema = cs;
            collation_name = cn;
            collation = c;
        }
    }
    Ok(Column {
        name: name.clone(),
        ty,
        not_null: col.not_null,
        default: col.default.clone(),
        generated: col.generated,
        identity,
        sequence,
        collation_schema,
        collation_name,
        collation,
        enum_def,
        comment: None,
    })
}

fn resolve_column_collation(w: &mut WriteView, search: &[String], ty: DataType, coll: Option<&ObjectName>) -> Result<(Option<String>, Option<String>, Collation)> {
    let Some(n) = coll else {
        return Ok((None, None, Collation::default()));
    };
    if !ty.is_collatable() {
        return Err(sql_err_at("42804", format!("collations are not supported by type {}", ty.base_name()), n.pos()));
    }
    let resolved = catalog::resolve_collation_in(&mut *w, search, n.schema_str(), &n.name.text)?
        .ok_or_else(|| collation::unknown(&n.name))?;
    if resolved.name == "default" && resolved.schema == "pg_catalog" {
        Ok((None, None, resolved.collation))
    } else {
        Ok((Some(resolved.schema), Some(resolved.name), resolved.collation))
    }
}

/// Kolumny i nazwa klucza głównego; kolumny dostają NOT NULL.
fn new_primary_key(w: &mut WriteView, schema: &str, table: &str, columns: &mut [Column], (name, cols, _): &(Option<Name>, Vec<Name>, Deferral)) -> Result<(Vec<usize>, String)> {
    let key = key_columns(columns, cols, "primary key constraint")?;
    key.iter().for_each(|&i| columns[i].not_null = true);
    let name = match name {
        Some(n) if n.text == table => return Err(sql_err_at("42P07", format!("relation \"{table}\" already exists"), n.pos)),
        Some(n) => {
            free_name(w, schema, n, false)?;
            n.text.clone()
        }
        None => pick_name(w, schema, table, table, "pkey")?,
    };
    Ok((key, name))
}

/// Indeks klucza głównego DEFERRABLE ([`Index::primary`]).
fn deferred_key(t: &Table, name: String, columns: Vec<usize>, defer: Deferral) -> Index {
    Index { primary: true, ..constraint_index(t, name, columns, defer) }
}

/// Indeks ograniczenia na samych kolumnach, z ich sortowaniami.
fn constraint_index(t: &Table, name: String, columns: Vec<usize>, defer: Deferral) -> Index {
    let part_collations = columns.iter().map(|&c| t.columns[c].collation.clone()).collect();
    Index { part_collations, ..Index::plain(name, true, true, columns).with_deferral(defer) }
}

/// Czy tabela ma klucz główny (także DEFERRABLE)?
fn has_primary_key(t: &Table) -> bool {
    !t.primary_key.is_empty() || t.indexes.iter().any(|ix| ix.primary)
}

// ---------------------------------------------------------------- tabele

pub fn create_table(w: &mut WriteView, env: Env, c: &CreateTable) -> Result<()> {
    let schema = temp::relation_schema(w, env, &c.name, c.temporary)?;
    let table = &c.name.name.text;
    if !free_name(w, &schema, &c.name.name, c.if_not_exists)? {
        return Ok(());
    }
    if c.on_commit.is_some() && !temp::is_temp_schema(&schema) {
        return Err(sql_err("42P16", "ON COMMIT can only be used on temporary tables"));
    }
    if c.columns.len() > MAX_COLUMNS {
        return Err(sql_err("54011", format!("tables can have at most {MAX_COLUMNS} columns")));
    }
    let mut columns: Vec<Column> = Vec::with_capacity(c.columns.len());
    for col in &c.columns {
        if columns.iter().any(|x| x.name == col.name.text) {
            return Err(sql_err_at("42701", format!("column \"{}\" specified more than once", col.name.text), col.name.pos));
        }
        columns.push(new_column(w, env, &schema, table, col)?);
    }
    let key = match &c.primary_key {
        Some(pk) => new_primary_key(w, &schema, table, &mut columns, pk)?,
        None => Default::default(),
    };
    let defer = c.primary_key.as_ref().map_or(Deferral::Never, |pk| pk.2);
    let (key, late_key) = if defer == Deferral::Never { (key, None) } else { (Default::default(), Some(key)) };
    let mut t = catalog::create(w, &env.shared.objects, &schema, table, columns, key)?;
    if let Some((columns, name)) = late_key {
        let ix = deferred_key(&t, name, columns, defer);
        build_index(w, env, &mut t, ix)?;
    }
    t.on_commit = c.on_commit.unwrap_or_default();
    if t.on_commit != OnCommit::PreserveRows {
        temp::has_on_commit(env.settings);
    }
    (0..t.columns.len()).filter(|&c| t.columns[c].generated).try_for_each(|c| check_generated(w, env, &t, c))?;
    add_constraints(w, env, &mut t, c)
}

/// Czy tabela ma już ograniczenie o tej nazwie?
fn has_constraint(t: &Table, name: &str) -> bool {
    t.pk_name == name
        || t.indexes.iter().any(|ix| ix.constraint && ix.name == name)
        || t.checks.iter().any(|c| c.name == name)
        || t.foreign.iter().any(|f| f.name == name)
}

/// Nazwa dla CHECK lub klucza obcego: podana albo wolna w obrębie tabeli.
/// `reserved` = nazwy podane jawnie w tej samej instrukcji.
fn constraint_name(t: &Table, name: Option<&Name>, reserved: &[&str], base: &str, label: &str) -> Result<String> {
    match name {
        Some(n) if has_constraint(t, &n.text) => {
            let msg = format!("constraint \"{}\" for relation \"{}\" already exists", n.text, t.name);
            Err(sql_err_at("42710", msg, n.pos))
        }
        Some(n) => Ok(n.text.clone()),
        None => numbered(base, label, |n| Ok(has_constraint(t, n) || reserved.contains(&n))),
    }
}

/// Dodaje UNIQUE, CHECK i klucze obce, sprawdzając istniejące wiersze. Zapisuje opis tabeli.
fn add_constraints(w: &mut WriteView, env: Env, t: &mut Table, c: &CreateTable) -> Result<()> {
    // najpierw nazwy podane jawnie, żeby wymyślona nazwa ich nie zajęła
    for (name, cols, defer) in c.unique.iter().filter(|u| u.0.is_some()).chain(c.unique.iter().filter(|u| u.0.is_none())) {
        let columns = key_columns(&t.columns, cols, "unique constraint")?;
        let name = match name {
            Some(n) => {
                free_name(w, &t.schema, n, false)?;
                n.text.clone()
            }
            None => pick_name(w, &t.schema, &t.name, &format!("{}_{}", t.name, join_names(&t.columns, &columns, "_")), "key")?,
        };
        let ix = constraint_index(t, name, columns, *defer);
        build_index(w, env, t, ix)?;
    }
    let names = c.checks.iter().map(|c| &c.0).chain(c.foreign.iter().map(|f| &f.0));
    let reserved: Vec<&str> = names.flatten().map(|n| n.text.as_str()).collect();
    for (name, expr, text) in &c.checks {
        let bound = {
            let lookup = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_stored_path(&t.schema);
            let b = Binder { tables: &[ScopeTable { schema: Some(&t.schema), visible: &t.name, table: t, offset: 0 }], ..Binder::plain(&[], env.now, Some(&lookup)) };
            let _literals = zone::literals(zone::Literals::Stored);
            b.boolean(expr, "CHECK")?
        };
        let mut used = Vec::new();
        bound.columns(&mut used);
        used.dedup();
        let base = match used[..] {
            [c] => format!("{}_{}", t.name, t.columns[c].name),
            _ => t.name.clone(),
        };
        let name = constraint_name(t, name.as_ref(), &reserved, &base, "check")?;
        let check = Check { name, expr: expr.clone(), text: text.clone(), comment: None };
        let one = Checks::new(vec![bound]);
        scan_rows(w, t, |w, _, row| match one.violated(w, env, &row)? {
            Some(_) => Err(check_violated(t, &check)),
            None => Ok(()),
        })?;
        t.checks.push(check);
        t.checks.sort_by(|a, b| a.name.cmp(&b.name)); // PostgreSQL sprawdza warunki alfabetycznie
    }
    for (name, r) in &c.foreign {
        add_foreign_key(w, env, t, name.as_ref(), &reserved, r)?;
    }
    catalog::save_table(w, t)
}

fn add_foreign_key(w: &mut WriteView, env: Env, t: &mut Table, name: Option<&Name>, reserved: &[&str], r: &References) -> Result<()> {
    let columns = key_columns(&t.columns, &r.columns, "foreign key constraint")?;
    if columns.iter().any(|&c| t.columns[c].generated) {
        let bad = match (r.on_update, r.on_delete) {
            (Action::Cascade | Action::SetNull | Action::SetDefault, _) => Some("ON UPDATE"),
            (_, Action::SetNull | Action::SetDefault) => Some("ON DELETE"),
            _ => None,
        };
        if let Some(bad) = bad {
            let msg = format!("invalid {bad} action for foreign key constraint containing generated column");
            return Err(sql_err_at("42601", msg, r.table.pos()));
        }
    }
    let parent = if r.table.schema_str().is_none_or(|s| s == t.schema) && r.table.name.text == t.name && r.table.schema.is_some() {
        Some(t.clone())
    } else {
        match env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), &r.table)? {
            Some(p) if p.schema == t.schema && p.name == t.name => Some(t.clone()),
            Some(p) => Some((*p).clone()),
            None => None,
        }
    };
    let parent = parent.filter(|p| p.materialized.is_none());
    let Some(parent) = parent else {
        if env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), &r.table)?.is_some() {
            return Err(sql_err_at("42809", format!("referenced relation \"{}\" is not a table", r.table.name.text), r.table.pos()));
        }
        return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", r.table.name.text), r.table.pos()));
    };
    // jak w PostgreSQL: tabela tymczasowa znika z sesją, więc zwykła nie może na nią liczyć (i odwrotnie)
    let allowed = match (temp::is_temp_schema(&t.schema), temp::is_temp_schema(&parent.schema)) {
        (false, true) => Err("constraints on permanent tables may reference only permanent tables"),
        (true, false) => Err("constraints on temporary tables may reference only temporary tables"),
        (true, true) if parent.schema != t.schema => Err("constraints on temporary tables must involve temporary tables of this session"),
        _ => Ok(()),
    };
    allowed.map_err(|m| sql_err_at("42P16", m, r.table.pos()))?;
    let target = match r.target.is_empty() {
        true if parent.primary_key.is_empty() && has_primary_key(&parent) => {
            let msg = format!("cannot use a deferrable primary key for referenced table \"{}\"", parent.name);
            return Err(sql_err_at("55000", msg, r.table.pos()));
        }
        true if parent.primary_key.is_empty() => {
            return Err(sql_err_at("42704", format!("there is no primary key for referenced table \"{}\"", parent.name), r.table.pos()));
        }
        true => parent.primary_key.clone(),
        false => key_columns(&parent.columns, &r.target, "foreign key constraint")?,
    };
    if target.len() != columns.len() {
        return Err(sql_err_at("42830", "number of referencing and referenced columns for foreign key disagree", r.table.pos()));
    }
    if parent.unique_key(&target).is_none() {
        let same = |ix: &Index| ix.columns.len() == target.len() && target.iter().all(|c| ix.columns.contains(c));
        if parent.indexes.iter().any(|ix| ix.defer != Deferral::Never && same(ix)) {
            let msg = format!("cannot use a deferrable unique constraint for referenced table \"{}\"", parent.name);
            return Err(sql_err_at("55000", msg, r.table.pos()));
        }
        let msg = format!("there is no unique constraint matching given keys for referenced table \"{}\"", parent.name);
        return Err(sql_err_at("42830", msg, r.table.pos()));
    }
    let name = constraint_name(t, name, reserved, &format!("{}_{}", t.name, join_names(&t.columns, &columns, "_")), "fkey")?;
    for (&c, &p) in columns.iter().zip(&target) {
        let (a, b) = (t.columns[c].ty, parent.columns[p].ty);
        // przy sortowaniu niedeterministycznym równość zależy od sortowania, więc obie strony muszą mieć to samo
        let (ca, cb) = (&t.columns[c], &parent.columns[p]);
        if ca.collation != cb.collation && !(ca.collation.is_deterministic() && cb.collation.is_deterministic()) {
            let mut e = sql_err_at("42P21", format!("foreign key constraint \"{name}\" cannot be implemented"), r.table.pos());
            let shown = |c: &Column| c.collation_name.clone().unwrap_or_else(|| "default".into());
            let detail = format!(
                "Key columns \"{}\" of the referencing table and \"{}\" of the referenced table have incompatible collations: \"{}\" and \"{}\".  \
                 If either collation is nondeterministic, then both collations have to be the same.",
                ca.name, cb.name, shown(ca), shown(cb)
            );
            set_detail(&mut e, detail);
            return Err(e);
        }
        if (a.is_int() && b.is_int()) || (a.is_string() && b.is_string()) || a.general() == b.general() {
            continue;
        }
        // różne rodzaje liczb i czasu PostgreSQL porównuje; u nas mają inny zapis w indeksie
        let code = if a.comparable(b) { "0A000" } else { "42804" };
        let mut e = sql_err_at(code, format!("foreign key constraint \"{name}\" cannot be implemented"), r.table.pos());
        let (ca, cb) = (&t.columns[c].name, &parent.columns[p].name);
        set_detail(&mut e, format!("Key columns \"{ca}\" and \"{cb}\" are of incompatible types: {} and {}.", a.base_name(), b.base_name()));
        return Err(e);
    }
    let f = ForeignKey {
        name,
        columns,
        schema: parent.schema.clone(),
        table: parent.name.clone(),
        target: target.iter().map(|&c| parent.columns[c].name.clone()).collect(),
        on_delete: r.on_delete,
        on_update: r.on_update,
        defer: r.defer,
        comment: None,
    };
    scan_rows(w, t, |w, _, row| match key_of(&row, &f.columns) {
        Some(key) if !parent_exists(w, &parent, &f, &key)? => Err(missing_parent(t, &f, &key)),
        _ => Ok(()),
    })?;
    t.foreign.push(f);
    Ok(())
}

/// Podpowiedź PostgreSQL przy 2BP01 („cannot drop ... because other objects depend on it”).
pub(super) const CASCADE_HINT: &str = "Use DROP ... CASCADE to drop the dependent objects too.";

pub fn drop_tables(w: &mut WriteView, env: Env, names: &[ObjectName], if_exists: bool, cascade: bool) -> Result<()> {
    let mut targets: Vec<Table> = Vec::new();
    for n in names {
        let t = match env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n) {
            Ok(Some(t)) => t,
            Ok(None) => {
                if env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), n)?.is_some() {
                    return Err(view::not_a(&n.name, "table").with_hint("Use DROP VIEW to remove a view."));
                }
                if if_exists {
                    continue;
                }
                return Err(sql_err_at("42P01", format!("table \"{}\" does not exist", n.name.text), n.pos()));
            }
            Err(Error::Sql(e)) if e.code == "3F000" && if_exists => continue,
            Err(e) => return Err(e),
        };
        if t.materialized.is_some() {
            return Err(view::not_a(&n.name, "table").with_hint("Use DROP MATERIALIZED VIEW to remove a materialized view."));
        }
        if !targets.iter().any(|x| x.same_as(&t.schema, &t.name)) {
            targets.push((*t).clone());
        }
    }
    let going: Vec<(String, String)> = targets.iter().map(|t| (t.schema.clone(), t.name.clone())).collect();
    for t in &targets {
        env.check_unused(w, &t.schema, &t.name, "DROP TABLE")?;
        rowlock::table(t.id, &t.name)?;
    }
    for t in &targets {
        view::before_drop(w, env, &t.schema, &t.name, None, cascade, &going)?;
        for mut other in catalog::load_all(w)? {
            // tabele usuwane tą samą instrukcją nie przeszkadzają
            let goes = going.iter().any(|(gs, gn)| *gs == other.schema && *gn == other.name);
            if other.same_as(&t.schema, &t.name) || !other.foreign.iter().any(|f| f.schema == t.schema && f.table == t.name) {
                continue;
            }
            if !goes && !cascade {
                let mut e = sql_err("2BP01", format!("cannot drop table {} because other objects depend on it", catalog::display_object(&t.schema, &t.name)));
                set_detail(&mut e, format!("a foreign key on table {} depends on table {}", catalog::display_object(&other.schema, &other.name), catalog::display_object(&t.schema, &t.name)));
                return Err(e.with_hint(CASCADE_HINT));
            }
            env.check_unused(w, &other.schema, &other.name, "DROP TABLE")?;
            rowlock::table(other.id, &other.name)?;
            other.foreign.retain(|f| !(f.schema == t.schema && f.table == t.name));
            catalog::save_table(w, &other)?;
        }
        catalog::drop_table(w, t)?;
    }
    Ok(())
}

/// `TRUNCATE`: opróżnia tabele bez czytania wierszy (jak `DELETE` bez `WHERE`, ale też z kluczami obcymi:
/// tabela wskazywana przez inną tabelę spoza listy to błąd, a z `CASCADE` ta tabela też jest czyszczona).
/// Jak w PostgreSQL nie uruchamia akcji kluczy obcych (`ON DELETE`) i nie zwraca liczby wierszy.
pub fn truncate(w: &mut WriteView, env: Env, names: &[ObjectName], restart: bool, cascade: bool) -> Result<()> {
    let mut tables: Vec<Table> = Vec::new();
    for n in names {
        let Some(t) = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n)? else {
            if env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), n)?.is_some() {
                return Err(view::not_a(&n.name, "table"));
            }
            return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", n.name.text), n.pos()));
        };
        if t.materialized.is_some() {
            return Err(view::not_a(&n.name, "table"));
        }
        if !tables.iter().any(|x| x.same_as(&t.schema, &t.name)) {
            tables.push((*t).clone());
        }
    }
    let all = catalog::load_all(&mut *w)?;
    // dopisuje tabele wskazujące, aż lista przestanie rosnąć (kaskada przez kilka poziomów)
    let mut i = 0;
    while i < tables.len() {
        let (ts, tn) = (tables[i].schema.clone(), tables[i].name.clone());
        for other in &all {
            if tables.iter().any(|x| x.same_as(&other.schema, &other.name)) || !other.foreign.iter().any(|f| f.schema == ts && f.table == tn) {
                continue;
            }
            if !cascade {
                let mut e = sql_err("0A000", "cannot truncate a table referenced in a foreign key constraint");
                set_detail(&mut e, format!("Table \"{}\" references \"{}\".", other.name, tn));
                return Err(e);
            }
            tables.push(other.clone());
        }
        i += 1;
    }
    for t in &tables {
        env.check_unused(w, &t.schema, &t.name, "TRUNCATE")?;
        rowlock::table(t.id, &t.name)?;
    }
    let in_use = InUse::tables(tables.iter().map(|t| (t.schema.clone(), t.name.clone())).collect(), env.in_use);
    let env = Env { in_use: Some(&in_use), ..env };
    for t in &tables {
        trigger::fire_before_statement(w, env, t, Event::Truncate, &[])?;
    }
    for t in &tables {
        for ix in &t.indexes {
            catalog::clear_index_storage(&mut *w, ix)?;
        }
        BTree::new(&mut *w, t.tree()).clear()?;
        if restart {
            for seq in t.columns.iter().filter_map(|c| c.sequence.as_deref()) {
                if let Some(seq) = env.shared.objects.sequence_in(w, true, &t.schema, seq)? {
                    catalog::alter_sequence(w, &env.shared.objects, &seq, seq.options, Some(seq.options.start))?;
                }
            }
        }
    }
    for t in &tables {
        trigger::fire_statement(w, env, t, TriggerTiming::After, Event::Truncate, &[], &Transitions::default())?;
    }
    Ok(())
}

// ---------------------------------------------------------------- ALTER TABLE

pub fn alter_table(w: &mut WriteView, env: Env, name: &ObjectName, if_exists: bool, actions: &[Alter]) -> Result<()> {
    let found = match env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), name) {
        Ok(t) => t,
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(()),
        Err(e) => return Err(e),
    };
    let Some(t_arc) = found else {
        if let [Alter::RenameTable(new)] = actions
            && resolve_index_owner(w, env, name)?.is_some()
        {
            return rename_index(w, env, name, if_exists, new);
        }
        if env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), name)?.is_some() {
            // jak w PostgreSQL ALTER TABLE zmienia też nazwy widoku i jego kolumn (i schemat)
            return match actions {
                [Alter::RenameTable(new)] => view::alter_view(w, env, name, if_exists, (None, new), None),
                [Alter::RenameColumn(old, new)] => view::alter_view(w, env, name, if_exists, (Some(old), new), None),
                [Alter::SetSchema(new_schema)] => set_view_schema(w, env, name, if_exists, new_schema, false),
                _ => Err(view::not_a(&name.name, "table")),
            };
        }
        return match if_exists {
            true => Ok(()),
            false => Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", name.name.text), name.pos())),
        };
    };
    let mut t = (*t_arc).clone();
    env.check_unused(w, &t.schema, &t.name, "ALTER TABLE")?;
    rowlock::table(t.id, &t.name)?;
    if t.materialized.is_some() {
        return match actions {
            [a @ (Alter::RenameTable(_) | Alter::RenameColumn(..) | Alter::SetSchema(_))] => alter_matview(w, env, &mut t, a),
            _ => Err(view::not_a(&name.name, "table")),
        };
    }
    actions.iter().try_for_each(|a| alter(w, env, &mut t, a))
}

/// Zmiana nazwy widoku zmaterializowanego, jego kolumny albo schematu: tabela jak zwykła, potem wpis widoku.
pub(super) fn alter_matview(w: &mut WriteView, env: Env, t: &mut Table, action: &Alter) -> Result<()> {
    if let Alter::SetSchema(new_schema) = action {
        return move_table_schema(w, env, t, new_schema);
    }
    let v = catalog::load_view(&mut *w, &t.schema, &t.name)?.filter(|v| v.materialized);
    let v = v.ok_or_else(|| Error::Corruption(format!("materialized view \"{}\" has no query", t.name)))?;
    alter(w, env, t, action)?;
    // `before_rename` poprawia tylko widoki zależne; zapytanie tego widoku nie czyta jego samego, więc tekst zostaje
    catalog::drop_view(w, &v.schema, &v.name)?;
    let columns = v.columns.iter().zip(&t.columns).map(|(c, n)| ColumnInfo { name: n.name.clone(), data_type: c.data_type }).collect();
    let renamed = View::new(t.schema.clone(), t.name.clone(), v.text, columns, v.deps, None, true)
        .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
    catalog::save_view(w, &renamed)
}

pub(super) fn column(t: &Table, n: &Name) -> Result<usize> {
    t.column(&n.text).ok_or_else(|| {
        sql_err_at("42703", format!("column \"{}\" of relation \"{}\" does not exist", n.text, t.name), n.pos)
    })
}

fn no_constraint(t: &Table, n: &Name) -> Error {
    sql_err_at("42704", format!("constraint \"{}\" of relation \"{}\" does not exist", n.text, t.name), n.pos)
}

/// Wykonuje jedną zmianę i zapisuje opis tabeli.
fn alter(w: &mut WriteView, env: Env, t: &mut Table, action: &Alter) -> Result<()> {
    match action {
        Alter::Add { if_not_exists, element } => {
            if let Some(col) = element.columns.first() {
                if t.column(&col.name.text).is_some() {
                    if *if_not_exists {
                        return Ok(());
                    }
                    let msg = format!("column \"{}\" of relation \"{}\" already exists", col.name.text, t.name);
                    return Err(sql_err_at("42701", msg, col.name.pos));
                }
                add_column(w, env, t, col, element.primary_key.is_some())?;
            }
            if let Some(pk) = &element.primary_key {
                if has_primary_key(t) {
                    return Err(sql_err("42P16", format!("multiple primary keys for table \"{}\" are not allowed", t.name)));
                }
                if pk.2 != Deferral::Never {
                    let (columns, name) = new_primary_key(w, &t.schema, &t.name, &mut t.columns.clone(), pk)?;
                    // powtórzenia przed NULL-ami, jak w PostgreSQL
                    let ix = deferred_key(t, name, columns.clone(), pk.2);
                    build_index(w, env, t, ix)?;
                    scan_rows(w, t, |_, _, row| match columns.iter().find(|&&c| row[c].is_null()) {
                        Some(&c) => Err(contains_nulls(t, c)),
                        None => Ok(()),
                    })?;
                    columns.iter().for_each(|&c| t.columns[c].not_null = true);
                    return add_constraints(w, env, t, element);
                }
                let mut new = t.clone();
                (new.primary_key, new.pk_name) = new_primary_key(w, &t.schema, &t.name, &mut new.columns, pk)?;
                catalog::register_index(w, &t.schema, &new.pk_name, &t.name)?;
                rebuild(w, env, t, new, |_, row| Ok(row.to_vec()))?;
            }
            return add_constraints(w, env, t, element);
        }
        Alter::DropColumn { name, if_exists, cascade } => {
            if t.column(&name.text).is_none() && *if_exists {
                return Ok(());
            }
            let c = column(t, name)?;
            view::before_drop(w, env, &t.schema, &t.name, Some(&name.text), *cascade, &[])?;
            drop_column(w, env, t, c, *cascade)?;
        }
        Alter::DropConstraint { name, if_exists, cascade } => {
            if !has_constraint(t, &name.text) {
                return if *if_exists { Ok(()) } else { Err(no_constraint(t, name)) };
            }
            let mut new = t.clone();
            new.checks.retain(|c| c.name != name.text);
            new.foreign.retain(|f| f.name != name.text);
            new.indexes.retain(|ix| ix.name != name.text);
            if t.pk_name == name.text {
                new.clear_primary_key();
            }
            release_referrers(w, env, &mut new, *cascade, &format!("constraint {}", name.text))?;
            if new.primary_key != t.primary_key {
                catalog::unregister_index(w, &t.schema, &name.text)?;
                rebuild(w, env, t, new, |_, row| Ok(row.to_vec()))?;
            } else {
                if let Some(ix) = t.indexes.iter().find(|ix| ix.name == name.text) {
                    destroy_index(w, &t.schema, ix)?;
                }
                *t = new;
            }
        }
        Alter::Type { column: name, ty, collation, using } => {
            let (ty, enum_def) = resolve_type_name(w, env, ty)?;
            storable(ty, name.pos)?;
            let c = column(t, name)?;
            view::before_type_change(w, &t.schema, &t.name, &name.text)?;
            change_type(w, env, t, c, ty, enum_def, collation.as_ref(), using.as_ref())?;
        }
        Alter::Default { column: name, default } => {
            let c = column(t, name)?;
            if t.columns[c].identity.is_some() {
                return Err(sql_err_at("42601", format!("column \"{}\" of relation \"{}\" is an identity column", name.text, t.name), name.pos));
            }
            if t.columns[c].generated {
                let what = if default.is_some() { "SET" } else { "DROP" };
                return Err(sql_err_at("42601", format!("column \"{}\" of relation \"{}\" is a generated column", name.text, t.name), name.pos)
                    .with_hint(format!("Use ALTER TABLE ... ALTER COLUMN ... {what} EXPRESSION instead.")));
            }
            if t.columns[c].sequence.is_some() {
                return Err(sql_err_at("0A000", "changing the default of a SERIAL column is not supported yet", name.pos));
            }
            if let Some((e, _)) = default {
                check_default(w, env, e, &name.text, t.columns[c].ty, true, &t.schema)?;
            }
            t.columns[c].default = default.clone();
        }
        Alter::Expression { column: name, if_exists, expr } => {
            let c = column(t, name)?;
            if !t.columns[c].generated {
                if *if_exists {
                    return Ok(());
                }
                let msg = format!("column \"{}\" of relation \"{}\" is not a generated column", name.text, t.name);
                return Err(sql_err_at("55000", msg, name.pos));
            }
            match expr {
                // policzone wartości zostają, kolumna staje się zwykła
                None => (t.columns[c].default, t.columns[c].generated) = (None, false),
                Some(_) => {
                    let mut new = t.clone();
                    new.columns[c].default = expr.clone();
                    check_generated(w, env, &new, c)?;
                    recompute(w, env, t, new, c)?;
                }
            }
        }
        Alter::NotNull { column: name, set } => {
            let c = column(t, name)?;
            if *set && !t.columns[c].not_null {
                scan_rows(w, t, |_, _, row| if row[c].is_null() { Err(contains_nulls(t, c)) } else { Ok(()) })?;
            }
            if !set && (t.primary_key.contains(&c) || t.indexes.iter().any(|ix| ix.primary && ix.columns.contains(&c))) {
                return Err(sql_err_at("42P16", format!("column \"{}\" is in a primary key", name.text), name.pos));
            }
            if !set && t.columns[c].identity.is_some() {
                return Err(sql_err_at("42601", format!("column \"{}\" of relation \"{}\" is an identity column", name.text, t.name), name.pos));
            }
            t.columns[c].not_null = *set;
        }
        Alter::Identity { column: name, generated, increment, restart } => {
            let c = column(t, name)?;
            let (Some(_), Some(sequence)) = (t.columns[c].identity, t.columns[c].sequence.clone()) else {
                let msg = format!("column \"{}\" of relation \"{}\" is not an identity column", name.text, t.name);
                return Err(sql_err_at("55000", msg, name.pos));
            };
            if generated.is_some() {
                t.columns[c].identity = *generated;
            }
            if increment.is_some() || restart.is_some() {
                let seq = ObjectName::qualified(Name { text: t.schema.clone(), pos: name.pos }, Name { text: sequence, pos: name.pos });
                alter_sequence(w, env, &seq, false, *increment, *restart)?;
            }
        }
        Alter::AddIdentity { column: name, identity, options } => {
            let c = column(t, name)?;
            let col = &t.columns[c];
            let of = |what: String| sql_err_at("55000", format!("column \"{}\" of relation \"{}\" {what}", name.text, t.name), name.pos);
            if !col.not_null {
                return Err(of("must be declared NOT NULL before identity can be added".into()));
            }
            if col.identity.is_some() {
                return Err(of("is already an identity column".into()));
            }
            if col.default.is_some() || col.sequence.is_some() {
                return Err(of("already has a default value".into()));
            }
            let options = match col.ty {
                DataType::SmallInt => &options[0],
                DataType::Integer => &options[1],
                DataType::BigInt => &options[2],
                _ => return Err(sql_err_at("22023", "identity column type must be smallint, integer, or bigint", name.pos)),
            };
            let options = options.clone().map_err(|e| sql_err_at("22023", e, name.pos))?;
            let seq = pick_name(w, &t.schema, &t.name, &format!("{}_{}", t.name, name.text), "seq")?;
            catalog::create_sequence(w, &env.shared.objects, &t.schema, &seq, options, true)?;
            (t.columns[c].identity, t.columns[c].sequence) = (Some(*identity), Some(seq));
        }
        Alter::DropIdentity { column: name, if_exists } => {
            let c = column(t, name)?;
            if t.columns[c].identity.take().is_none() {
                if *if_exists {
                    return Ok(());
                }
                let msg = format!("column \"{}\" of relation \"{}\" is not an identity column", name.text, t.name);
                return Err(sql_err_at("55000", msg, name.pos));
            }
            drop_owned_sequence(w, env, &t.schema, &mut t.columns[c])?;
        }
        Alter::SetSchema(new_schema) => {
            return move_table_schema(w, env, t, new_schema);
        }
        Alter::RenameTable(new) => {
            free_name(w, &t.schema, new, false)?;
            view::before_rename(w, env, &t.schema, &t.name, None, &new.text)?;
            let schema = t.schema.clone();
            let old = t.name.clone();
            rename_in_checks(w, t, &old, &new.text, true)?;
            for f in t.foreign.iter_mut().filter(|f| f.schema == schema && f.table == old) {
                f.table = new.text.clone();
            }
            catalog::rename_table(w, t, &new.text)?;
            if let Some(d) = env.deferred {
                crate::cache::lock(d).rename_table(&schema, &old, &new.text);
            }
            return update_referrers(w, &schema, &old, &schema, &new.text, |f| f.table = new.text.clone());
        }
        Alter::RenameColumn(old, new) => {
            let c = column(t, old)?;
            if t.column(&new.text).is_some() {
                let msg = format!("column \"{}\" of relation \"{}\" already exists", new.text, t.name);
                return Err(sql_err_at("42701", msg, new.pos));
            }
            view::before_rename(w, env, &t.schema, &t.name, Some(&old.text), &new.text)?;
            t.columns[c].name = new.text.clone();
            rename_in_checks(w, t, &old.text, &new.text, false)?;
            let rename = |f: &mut ForeignKey| {
                f.target.iter_mut().filter(|n| **n == old.text).for_each(|n| *n = new.text.clone());
            };
            let schema = t.schema.clone();
            let name = t.name.clone();
            t.foreign.iter_mut().filter(|f| f.schema == schema && f.table == name).for_each(rename);
            update_referrers(w, &schema, &name, &schema, &name, rename)?;
        }
        Alter::Constraint { name, defer } => {
            if !has_constraint(t, &name.text) {
                return Err(no_constraint(t, name));
            }
            let Some(f) = t.foreign.iter_mut().find(|f| f.name == name.text) else {
                let msg = format!("constraint \"{}\" of relation \"{}\" is not a foreign key constraint", name.text, t.name);
                return Err(sql_err_at("42809", msg, name.pos));
            };
            f.defer = *defer;
        }
        Alter::RenameConstraint(old, new) => {
            if !has_constraint(t, &old.text) {
                return Err(no_constraint(t, old));
            }
            constraint_name(t, Some(new), &[], "", "")?;
            let index = t.indexes.iter_mut().map(|ix| &mut ix.name).chain(Some(&mut t.pk_name)).find(|n| **n == old.text);
            if let Some(n) = index {
                free_name(w, &t.schema, new, false)?;
                catalog::unregister_index(w, &t.schema, n)?;
                catalog::register_index(w, &t.schema, &new.text, &t.name)?;
                *n = new.text.clone();
            }
            let names = t.checks.iter_mut().map(|c| &mut c.name).chain(t.foreign.iter_mut().map(|f| &mut f.name));
            names.filter(|n| **n == old.text).for_each(|n| *n = new.text.clone());
            t.checks.sort_by(|a, b| a.name.cmp(&b.name));
            if let Some(d) = env.deferred {
                crate::cache::lock(d).rename_constraint(&t.schema, &t.name, &old.text, &new.text);
            }
        }
        Alter::Trigger { target, enable } => {
            env.check_unused(w, &t.schema, &t.name, "alter table")?;
            match target {
                TriggerTarget::Name(n) => {
                    let Some(tr) = t.triggers.iter_mut().find(|tr| tr.name == n.text) else {
                        return Err(sql_err_at("42704", format!("trigger \"{}\" for table \"{}\" does not exist", n.text, t.name), n.pos));
                    };
                    tr.disabled = !*enable;
                }
                TriggerTarget::All | TriggerTarget::User => {
                    for tr in &mut t.triggers {
                        tr.disabled = !*enable;
                    }
                }
            }
        }
    }
    catalog::save_table(w, t)
}

/// Przepisuje wiersze tabeli `t` do nowych drzew według opisu `new`, pilnując NOT NULL, CHECK
/// i unikalności. `map` zamienia stary wiersz na nowy. Stare drzewa znikają, `t` = `new`.
fn rebuild(w: &mut WriteView, env: Env, t: &mut Table, mut new: Table, mut map: impl FnMut(&mut WriteView, &[Value]) -> Result<Vec<Value>>) -> Result<()> {
    new.layout();
    new.bind_indexes(Some(&CatalogCollations::with_schema(w, &new.schema)))?; // kolumny mogły zmienić numery, typy albo sortowania
    // po zmianie typu wyrażenie mogło zacząć zależeć od strefy sesji (`ts::date`, gdy `ts` staje się `timestamptz`)
    let zoned = |t: &mut Table| t.indexes.iter_mut().flat_map(|ix| ix.exprs_mut()).filter(|e| e.zone == Dependence::Session).count();
    if zoned(&mut new) > zoned(&mut t.clone()) {
        return Err(sql_err("42P17", "functions in index expression must be marked IMMUTABLE"));
    }
    new.root = BTree::create(w)?;
    for ix in &mut new.indexes {
        ix.root = catalog::create_index_storage(w, ix)?;
        ix.compact = ix.is_btree(); // budujemy od nowa, więc od razu w krótkim zapisie
    }
    let checks = bind_checks(w, &new, env)?;
    let keep_numbers = t.primary_key.is_empty() && new.primary_key.is_empty();
    let mut number = 0u64;
    scan_rows(w, t, |w, key, row| {
        let row = map(w, &row)?;
        if let Some(c) = (0..row.len()).find(|&c| new.columns[c].not_null && row[c].is_null()) {
            return Err(contains_nulls(&new, c));
        }
        checks.check_domains(w, env, &row)?;
        if let Some(i) = checks.violated(w, env, &row)? {
            return Err(check_violated(&new, &new.checks[i]));
        }
        number += 1;
        let key = match new.primary_key.is_empty() {
            false => checked_key(&new, &row)?,
            true if keep_numbers => key.to_vec(),
            true => number.to_be_bytes().to_vec(),
        };
        if !BTree::new(&mut *w, new.tree()).insert_new(&key, &encode_row(&new, &row))? {
            return Err(duplicated(&new, &new.pk_name, &new.primary_key, &row));
        }
        new.indexes.iter().try_for_each(|ix| add_index_entry(w, env, &new, ix, &key, &row))
    })?;
    new.indexes.iter().try_for_each(|ix| check_duplicates(w, &new, ix))?;
    for ix in &t.indexes {
        catalog::destroy_index_storage(&mut *w, ix)?;
    }
    BTree::new(&mut *w, Root::Fixed(t.root)).destroy()?;
    *t = new;
    Ok(())
}

/// Przepisuje tabelę, licząc od nowa kolumnę generowaną `c` (może jej jeszcze nie być w starych wierszach).
fn recompute(w: &mut WriteView, env: Env, t: &mut Table, new: Table, c: usize) -> Result<()> {
    let generated = bind_generated(w, &new, env)?;
    let width = new.columns.len();
    rebuild(w, env, t, new, |w, row| {
        let mut row = row.to_vec();
        row.resize(width, Value::Null);
        row[c] = Value::Null;
        generated.fill(w, env, &mut row, Some(&[c]))?;
        Ok(row)
    })
}

fn add_column(w: &mut WriteView, env: Env, t: &mut Table, col: &ColumnSpec, primary: bool) -> Result<()> {
    if t.columns.len() >= MAX_COLUMNS {
        return Err(sql_err("54011", format!("tables can have at most {MAX_COLUMNS} columns")));
    }
    let table = t.name.clone();
    let mut new = t.clone();
    new.columns.push(new_column(w, env, &t.schema, &t.name, col)?);
    let c = t.columns.len();
    if col.generated {
        check_generated(w, env, &new, c)?;
        return recompute(w, env, t, new, c);
    }
    let sequences = Session::new(w, &env.shared.objects, true, true).with_search_path(env.search_path());
    let default = default_expr(&Binder::plain(&[], env.now, Some(&sequences)), &new, c)?;
    let used = sequences.into_used();
    if default == Bound::Const(Value::Null) && !new.columns[c].ty.has_domain() {
        // bez przepisywania: w starych wierszach brakującą ostatnią kolumnę czytamy jako NULL
        if (col.not_null || primary) && !is_empty(w, t)? {
            return Err(contains_nulls(&new, c));
        }
        new.layout();
        *t = new;
        return Ok(());
    }
    // Funkcja z DEFAULT może zmieniać dane, więc jej wyniki liczymy przed przepisywaniem tabeli, po jednym na wiersz.
    let mut ready = if routine::is_used(&default) { Some(computed_defaults(w, env, t, &default)?.into_iter()) } else { None };
    rebuild(w, env, t, new, |_, row| {
        let mut row = row.to_vec();
        row.push(match &mut ready {
            Some(values) => values.next().ok_or_else(|| {
                sql_err("55006", format!("cannot ALTER TABLE \"{table}\" because the function in DEFAULT adds rows to it"))
            })?,
            None => eval(&default, &[], None)?.into_owned(),
        });
        Ok(row)
    })?;
    used.iter().try_for_each(|s| catalog::save_sequence(w, s))
}

/// Wartość domyślna dla każdego wiersza tabeli.
fn computed_defaults(w: &mut WriteView, env: Env, t: &Table, default: &Bound) -> Result<Vec<Value>> {
    let mut rows = 0usize;
    scan_rows(w, t, |_, _, _| {
        rows += 1;
        Ok(())
    })?;
    let in_use = InUse::table(&t.schema, &t.name, env.in_use);
    let env = Env { in_use: Some(&in_use), ..env };
    let cx = env.cx(Source::Borrowed(w));
    (0..rows).map(|_| Ok(eval(default, &[], Some(&cx))?.into_owned())).collect()
}

/// Razem z kolumną znikają jej indeksy, ograniczenia i własna sekwencja (jak w PostgreSQL).
/// Kolumny generowane, które od niej zależą, wymagają CASCADE i znikają pierwsze.
pub(super) fn drop_column(w: &mut WriteView, env: Env, t: &mut Table, mut c: usize, cascade: bool) -> Result<()> {
    for g in t.generated_from(c).into_iter().rev() {
        let (name, other) = (&t.columns[c].name, t.columns[g].name.clone());
        if !cascade {
            return Err(sql_err("2BP01", format!("cannot drop column {name} of table {} because other objects depend on it", t.name))
                .with_detail(format!("column {other} of table {0} depends on column {name} of table {0}", t.name))
                .with_hint(CASCADE_HINT));
        }
        view::before_drop(w, env, &t.schema, &t.name, Some(&other), true, &[])?;
        drop_column(w, env, t, g, true)?;
        c -= usize::from(g < c);
    }
    let mut new = t.clone();
    let mut gone = new.columns.remove(c);
    drop_owned_sequence(w, env, &t.schema, &mut gone)?;
    new.foreign.retain(|f| !f.columns.contains(&c));
    new.checks.retain(|check| {
        let mut uses = false;
        check.expr.visit_columns(&mut |_, n| uses |= n.text == gone.name);
        !uses
    });
    for ix in t.indexes.iter().filter(|ix| ix.uses_column(t, c)) {
        catalog::unregister_index(w, &t.schema, &ix.name)?;
    }
    new.indexes.retain(|ix| !ix.uses_column(t, c));
    new.indexes.iter_mut().for_each(|ix| ix.renumber(|x| if x > c { x - 1 } else { x }));
    if new.primary_key.contains(&c) {
        catalog::unregister_index(w, &t.schema, &new.pk_name)?;
        new.clear_primary_key();
    }
    let dep_triggers: Vec<String> = new
        .triggers
        .iter()
        .filter(|tr| {
            tr.columns.contains(&c)
                || tr.when.as_ref().is_some_and(|(e, _)| {
                    let mut uses = false;
                    e.visit_columns(&mut |_, n| uses |= n.text == gone.name);
                    uses
                })
        })
        .map(|tr| tr.name.clone())
        .collect();
    if !dep_triggers.is_empty() && !cascade {
        let mut e = sql_err("2BP01", format!("cannot drop column {} of table {} because other objects depend on it", gone.name, t.name));
        let lines: Vec<String> = dep_triggers
            .iter()
            .map(|tr| format!("trigger {tr} on table {} depends on column {} of table {}", t.name, gone.name, t.name))
            .collect();
        set_detail(&mut e, lines.join("\n"));
        return Err(e.with_hint(CASCADE_HINT));
    }
    new.triggers.retain(|tr| !dep_triggers.contains(&tr.name));
    for tr in &mut new.triggers {
        tr.columns.iter_mut().filter(|x| **x > c).for_each(|x| *x -= 1);
    }
    for list in new.foreign.iter_mut().map(|f| &mut f.columns).chain(Some(&mut new.primary_key)) {
        list.iter_mut().filter(|x| **x > c).for_each(|x| *x -= 1);
    }
    release_referrers(w, env, &mut new, cascade, &format!("column {} of table {}", gone.name, t.name))?;
    rebuild(w, env, t, new, |_, row| {
        let mut row = row.to_vec();
        row.remove(c);
        Ok(row)
    })
}

/// Czy każda wartość typu `from` jest bez zmian poprawną wartością tekstową typu `to`?
fn wider_text(from: DataType, to: DataType) -> bool {
    let length = |t| match t {
        DataType::Varchar(n) => n.unwrap_or(u32::MAX),
        _ => u32::MAX,
    };
    // char(n) zmienia wartość (dopełnienie spacjami albo ich usunięcie przy rzutowaniu), więc wymaga przepisania
    let char = |t| matches!(t, DataType::Char(_));
    if char(from) || char(to) {
        return from == to;
    }
    from.is_string() && to.is_string() && length(to) >= length(from)
}

#[allow(clippy::too_many_arguments)]
fn change_type(w: &mut WriteView, env: Env, t: &mut Table, c: usize, ty: DataType, enum_def: Option<Arc<EnumDef>>, collation: Option<&ObjectName>, using: Option<&Expr>) -> Result<()> {
    let old = t.columns[c].clone();
    if old.generated && using.is_some() {
        return Err(sql_err("42611", "cannot specify USING when altering type of generated column")
            .with_detail(format!("Column \"{}\" is a generated column.", old.name)));
    }
    if let Some(&g) = t.generated_from(c).first() {
        return Err(sql_err("0A000", "cannot alter type of a column used by a generated column")
            .with_detail(format!("Column \"{}\" is used by generated column \"{}\".", old.name, t.columns[g].name)));
    }
    let (new_coll_schema, new_coll_name, new_coll) = resolve_column_collation(w, env.search_path(), ty, collation)?;
    let same_collation = new_coll_schema == old.collation_schema && new_coll_name == old.collation_name;
    if t.primary_key.contains(&c) {
        no_btree(ty, 0)?;
    }
    if old.sequence.is_some() && !ty.is_int() {
        return Err(sql_err("22023", "identity column type must be smallint, integer, or bigint"));
    }
    if t.triggers.iter().any(|tr| {
        tr.when.as_ref().is_some_and(|(e, _)| {
            let mut uses = false;
            e.visit_columns(&mut |_, n| uses |= n.text == old.name);
            uses
        })
    }) {
        return Err(sql_err("0A000", "cannot alter type of a column used in a trigger definition"));
    }
    let same_values = !old.generated && same_collation && using.is_none() && (wider_text(old.ty, ty) || (old.ty.is_int() && ty.is_int()));
    if !same_values {
        let (schema, name) = (&t.schema, &t.name);
        let points_here = |x: &Table| x.foreign.iter().any(|f| f.schema == *schema && f.table == *name && f.target.contains(&old.name));
        if t.foreign.iter().any(|f| f.columns.contains(&c)) || catalog::load_all(w)?.iter().any(points_here) {
            return Err(sql_err("0A000", format!("changing the type of column \"{}\" used in a foreign key is not supported yet", old.name)));
        }
    }
    if let Some((e, _)) = old.default.as_ref().filter(|_| !old.generated) {
        check_default(w, env, e, &old.name, ty, false, &t.schema)?;
    }
    let mut new = t.clone();
    new.columns[c].ty = ty;
    new.columns[c].enum_def = enum_def;
    new.columns[c].collation_schema = new_coll_schema;
    new.columns[c].collation_name = new_coll_name;
    new.columns[c].collation = new_coll;
    if old.generated {
        check_generated(w, env, &new, c)?;
        return recompute(w, env, t, new, c);
    }
    if same_collation && using.is_none() && !ty.has_domain() && wider_text(old.ty, ty) {
        *t = new;
        return Ok(());
    }
    let this = Expr::Column { schema: None, table: None, name: Name { text: old.name.clone(), pos: 0 } };
    let value = {
        let lookup = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path());
        let b = Binder { tables: &[ScopeTable { schema: Some(&t.schema), visible: &t.name, table: t, offset: 0 }], ..Binder::plain(&[], env.now, Some(&lookup)) };
        b.assign(using.unwrap_or(&this), &old.name, ty).map_err(|e| match e {
            Error::Sql(s) if s.code == "42804" && using.is_none() => {
                let mut e = sql_err("42804", format!("column \"{}\" cannot be cast automatically to type {}", old.name, enum_type::display_type_name(ty)));
                set_detail(&mut e, "Add a USING clause with the conversion.".into());
                e
            }
            e => e,
        })?
    };
    if let Some(s) = &old.sequence
        && let Some(s) = env.shared.objects.sequence_in(w, true, &t.schema, s)?
    {
        // numeracja INT → BIGINT (i odwrotnie) przejmuje zakres nowego typu
        let limit = |t| match t {
            DataType::SmallInt => i16::MAX.into(),
            DataType::Integer => i32::MAX.into(),
            _ => i64::MAX,
        };
        if s.options.max == limit(old.ty) {
            catalog::alter_sequence(w, &env.shared.objects, &s, SequenceOptions { max: limit(ty), ..s.options }, None)?;
        }
    }
    let calls = routine::is_used(&value);
    rebuild(w, env, t, new, |w, row| {
        let mut new = row.to_vec();
        new[c] = match calls {
            true => eval(&value, row, Some(&env.cx_read_only(Source::Borrowed(w))))?.into_owned(),
            false => eval(&value, row, None)?.into_owned(),
        };
        Ok(new)
    })
}

fn drop_owned_sequence(w: &mut WriteView, env: Env, schema: &str, c: &mut Column) -> Result<()> {
    if let Some(name) = c.sequence.take()
        && let Some(s) = env.shared.objects.sequence_in(w, true, schema, &name)?
    {
        catalog::drop_sequence(w, &s)?;
    }
    Ok(())
}

/// Zmienia nazwę w tekstach CHECK i wyrażeń indeksów.
fn rename_in_checks(w: &mut WriteView, t: &mut Table, old: &str, new: &str, table: bool) -> Result<()> {
    for c in &mut t.checks {
        c.text = rename_in_expr(&c.text, old, new, table)?;
        c.expr = parse_expr(&c.text)?;
    }
    for c in t.columns.iter_mut().filter(|c| c.generated) {
        if let Some((expr, text)) = &mut c.default {
            *text = rename_in_expr(text, old, new, table)?;
            *expr = parse_expr(text)?;
        }
    }
    for e in t.indexes.iter_mut().flat_map(Index::exprs_mut) {
        e.text = rename_in_expr(&e.text, old, new, table)?;
        e.expr = parse_expr(&e.text)?;
    }
    if !table {
        for tr in &mut t.triggers {
            if let Some((expr, text)) = &mut tr.when {
                *text = rename_in_expr(text, old, new, false)?;
                *expr = parse_expr(text)?;
            }
        }
    }
    t.bind_indexes(Some(&CatalogCollations::with_schema(w, &t.schema)))
}

/// Poprawia klucze obce wskazujące na tabelę `(schema, name)` we wszystkich tabelach oprócz `(skip_schema, skip)`.
fn update_referrers(
    w: &mut WriteView,
    schema: &str,
    name: &str,
    skip_schema: &str,
    skip: &str,
    change: impl Fn(&mut ForeignKey),
) -> Result<()> {
    for mut other in catalog::load_all(w)? {
        if !(other.schema == skip_schema && other.name == skip)
            && other.foreign.iter().any(|f| f.schema == schema && f.table == name)
        {
            other.foreign.iter_mut().filter(|f| f.schema == schema && f.table == name).for_each(&change);
            catalog::save_table(w, &other)?;
        }
    }
    Ok(())
}

/// Po usunięciu kolumny lub unikalności: klucze obce, które straciły oparcie w tabeli `t`,
/// znikają (CASCADE) albo blokują zmianę.
fn release_referrers(w: &mut WriteView, env: Env, t: &mut Table, cascade: bool, what: &str) -> Result<()> {
    let base = t.clone();
    let broken = |f: &ForeignKey| {
        f.schema == base.schema && f.table == base.name && base.positions(&f.target).map_or(true, |cols| base.unique_key(&cols).is_none())
    };
    let others: Vec<Table> = catalog::load_all(w)?.into_iter().filter(|o| !o.same_as(&base.schema, &base.name)).collect();
    if !cascade && let Some(o) = others.iter().chain([&base]).find(|o| o.foreign.iter().any(broken)) {
        let mut e = sql_err("2BP01", format!("cannot drop {what} because other objects depend on it"));
        set_detail(&mut e, format!("a foreign key on table {} depends on it", catalog::display_object(&o.schema, &o.name)));
        return Err(e.with_hint(CASCADE_HINT));
    }
    t.foreign.retain(|f| !broken(f));
    for mut o in others.into_iter().filter(|o| o.foreign.iter().any(broken)) {
        env.check_unused(w, &o.schema, &o.name, "ALTER TABLE")?;
        rowlock::table(o.id, &o.name)?;
        o.foreign.retain(|f| !broken(f));
        catalog::save_table(w, &o)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- indeksy i sekwencje

fn duplicated(t: &Table, index: &str, columns: &[usize], row: &[Value]) -> Error {
    let mut e = sql_err("23505", format!("could not create unique index \"{index}\""));
    set_detail(&mut e, format!("{} is duplicated.", key_text(t, columns, row)));
    e
}

/// Buduje indeks z istniejących wierszy i dopisuje go do opisu tabeli (bez zapisu opisu).
fn build_index(w: &mut WriteView, env: Env, t: &mut Table, mut ix: Index) -> Result<()> {
    catalog::register_index(w, &t.schema, &ix.name, &t.name)?;
    fill_index(w, env, t, &mut ix)?;
    t.indexes.push(ix);
    Ok(())
}

/// Znajduje właściciela indeksu `(schema, table)` według `ObjectName` i `search_path`.
pub(super) fn resolve_index_owner(w: &mut WriteView, env: Env, name: &ObjectName) -> Result<Option<(String, String)>> {
    match temp::real(name.schema_str(), env.search_path()) {
        Some("pg_catalog") | Some("information_schema") => Ok(None),
        Some(s) => {
            if !env.shared.objects.schema_exists(&mut *w, env.private, s)? {
                return Err(sql_err_at("3F000", format!("schema \"{s}\" does not exist"), name.pos()));
            }
            Ok(catalog::index_owner(&mut *w, s, &name.name.text)?.map(|t| (s.to_string(), t)))
        }
        None => {
            for s in env.search_path() {
                if temp::skipped(s) {
                    continue;
                }
                if let Some(t) = catalog::index_owner(&mut *w, s, &name.name.text)? {
                    return Ok(Some((s.clone(), t)));
                }
            }
            Ok(None)
        }
    }
}

/// `REINDEX`: buduje indeksy od nowa z wierszy tabeli, więc stare dostają przy tym krótki zapis (format 22). Klucz główny
/// to sama tabela – nie ma osobnego drzewa do przebudowania.
pub fn reindex(w: &mut WriteView, env: Env, what: &Reindex) -> Result<()> {
    let missing = |n: &ObjectName| sql_err_at("42P01", format!("relation \"{}\" does not exist", n.name.text), n.pos());
    let tables = match what {
        Reindex::Index(n) => {
            let Some((s, owner)) = resolve_index_owner(w, env, n)? else {
                let other = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n)?.is_some()
                    || env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), n)?.is_some();
                return Err(if other { view::not_a(&n.name, "index") } else { missing(n) });
            };
            vec![catalog::load(&mut *w, &s, &owner)?.ok_or_else(|| Error::Corruption(format!("index without table \"{s}.{owner}\"")))?]
        }
        Reindex::Table(n) => match env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n)? {
            Some(t) => vec![(*t).clone()],
            None => {
                let other = env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), n)?.is_some()
                    || resolve_index_owner(w, env, n)?.is_some();
                return Err(if other { view::not_a(&n.name, "table or materialized view") } else { missing(n) });
            }
        },
        Reindex::Schema(s) => {
            if !catalog::schema_exists(&mut *w, &s.text)? {
                return Err(sql_err_at("3F000", format!("schema \"{}\" does not exist", s.text), s.pos));
            }
            catalog::load_tables_in(&mut *w, &s.text)?
        }
        Reindex::Everything { system: true } => Vec::new(),
        Reindex::Everything { system: false } => catalog::load_all(w)?,
    };
    for mut t in tables {
        env.check_idle(w, &t.schema, &t.name, "REINDEX")?;
        let mut changed = false;
        for i in 0..t.indexes.len() {
            if matches!(what, Reindex::Index(n) if n.name.text != t.indexes[i].name) {
                continue;
            }
            rebuild_index(w, env, &mut t, i)?;
            changed = true;
        }
        if changed {
            catalog::save_table(w, &t)?;
        }
    }
    Ok(())
}

/// Buduje indeks numer `i` od nowa (bez zapisu opisu tabeli).
pub(super) fn rebuild_index(w: &mut WriteView, env: Env, t: &mut Table, i: usize) -> Result<()> {
    let mut ix = t.indexes[i].clone();
    // najpierw usuwamy stare drzewo: nowe zajmie jego strony
    catalog::destroy_index_storage(&mut *w, &ix)?;
    ix.compact = ix.is_btree();
    fill_index(w, env, t, &mut ix)?;
    t.indexes[i] = ix;
    Ok(())
}

/// Nowe drzewo indeksu z istniejących wierszy tabeli.
fn fill_index(w: &mut WriteView, env: Env, t: &Table, ix: &mut Index) -> Result<()> {
    ix.root = catalog::create_index_storage(w, ix)?;
    let ix = &*ix;
    if ix.hnsw.is_some() {
        // graf powstaje przez kolejne wstawienia (jak przy INSERT)
        return scan_rows(w, t, |w, key, row| add_index_entry(w, env, t, ix, key, &row));
    }
    let mut entries = Vec::new();
    scan_rows(w, t, |w, key, row| {
        let list = checked_entries(w, env, t, ix, &row, key)?;
        // przy duplikacie komunikat potrzebuje wiersza; trzymamy go tylko dla indeksu UNIQUE
        if ix.unique && !list.is_empty() {
            entries.extend(list.into_iter().map(|e| (e, row.clone())));
        } else {
            entries.extend(list.into_iter().map(|e| (e, Vec::new())));
        }
        Ok(())
    })?;
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0)); // po kolei = pełne strony
    let mut tree = BTree::new(&mut *w, Root::Fixed(ix.root));
    for ((k, v), row) in &entries {
        if !tree.insert_new(k, v)? {
            let mut e = sql_err("23505", format!("could not create unique index \"{}\"", ix.name));
            set_detail(&mut e, format!("{} is duplicated.", index_key_text(w, env, t, ix, row)));
            return Err(e);
        }
    }
    check_duplicates(w, t, ix)
}

/// UNIQUE DEFERRABLE: drzewo przyjmuje powtórzenia, więc istniejące wiersze sprawdzamy osobno (zawsze od razu, jak w PostgreSQL).
fn check_duplicates(w: &mut WriteView, t: &Table, ix: &Index) -> Result<()> {
    if ix.defer == Deferral::Never {
        return Ok(());
    }
    let mut seen = std::collections::HashSet::new();
    scan_rows(w, t, |_, _, row| match key_of(&row, &ix.columns) {
        Some(key) if !seen.insert(index_prefix(ix, &key)) => Err(duplicated(t, &ix.name, &ix.columns, &row)),
        _ => Ok(()),
    })
}

pub(super) fn destroy_index(w: &mut WriteView, schema: &str, ix: &Index) -> Result<()> {
    catalog::destroy_index_storage(&mut *w, ix)?;
    catalog::unregister_index(w, schema, &ix.name)
}

/// Treść `CREATE INDEX` poza nazwą i tabelą.
pub struct IndexDef<'a> {
    pub unique: bool,
    pub method: AccessMethod,
    pub parts: &'a [IndexPart],
    /// `(DESC, NULLS FIRST)` każdej części (jak w PostgreSQL: ASC → NULLS LAST, DESC → NULLS FIRST).
    pub options: &'a [(bool, bool)],
    /// Kolumny INCLUDE (tylko B+drzewo).
    pub include: &'a [Name],
    pub opclasses: &'a [Option<Name>],
    pub collations: &'a [Option<ObjectName>],
    pub with: &'a [(Name, Option<String>)],
    pub predicate: Option<&'a (Expr, String)>,
}

/// Klasa operatorów części indeksu HNSW: zawsze podana (typy wektorowe nie mają domyślnej, jak w pgvector).
fn hnsw_ops(ty: DataType, opclass: Option<&Name>, pos: usize) -> Result<hnsw::Ops> {
    let Some(n) = opclass else {
        let msg = format!("data type {} has no default operator class for access method \"hnsw\"", ty.base_name());
        return Err(sql_err_at("42704", msg, pos));
    };
    match hnsw::Ops::by_name(&n.text) {
        None => Err(sql_err_at("42704", format!("operator class \"{}\" does not exist for access method \"hnsw\"", n.text), n.pos)),
        Some(ops) if !ops.accepts(ty) => {
            Err(sql_err_at("42804", format!("operator class \"{}\" does not accept data type {}", n.text, ty.base_name()), n.pos))
        }
        Some(ops) => Ok(ops),
    }
}

/// Klasa operatorów części indeksu: dla B+drzewa żadna (typ musi mieć kolejność), dla GIN podana albo domyślna.
fn index_ops(gin: bool, ty: DataType, opclass: Option<&Name>, pos: usize) -> Result<Option<Ops>> {
    if !gin {
        if let Some(n) = opclass {
            return Err(sql_err_at("0A000", "operator classes for btree indexes are not supported yet", n.pos));
        }
        no_btree(ty, pos)?;
        return Ok(None);
    }
    storable(ty, pos)?;
    let Some(n) = opclass else {
        return match Ops::default_for(ty) {
            Some(ops) => Ok(Some(ops)),
            None => {
                let msg = format!("data type {ty} has no default operator class for access method \"gin\"");
                Err(sql_err_at("42704", msg, pos))
            }
        };
    };
    match Ops::by_name(&n.text) {
        None => {
            let msg = format!("operator class \"{}\" does not exist for access method \"gin\"", n.text);
            Err(sql_err_at("42704", msg, n.pos))
        }
        Some(ops) if !ops.accepts(ty) => {
            Err(sql_err_at("42804", format!("operator class \"{}\" does not accept data type {ty}", n.text), n.pos))
        }
        Some(ops) => Ok(Some(ops)),
    }
}

fn resolve_index_collation(w: &mut WriteView, search: &[String], non_btree: bool, ty: DataType, coll: Option<&ObjectName>) -> Result<Option<(String, String)>> {
    let Some(n) = coll else {
        return Ok(None);
    };
    if non_btree {
        return Err(sql_err_at("0A000", "collations are not supported by non-btree index methods", n.pos()));
    }
    if !ty.is_collatable() {
        return Err(sql_err_at("42804", format!("collations are not supported by type {}", ty.base_name()), n.pos()));
    }
    let resolved = catalog::resolve_collation_in(w, search, n.schema_str(), &n.name.text)?
        .ok_or_else(|| collation::unknown(&n.name))?;
    Ok(Some((resolved.schema, resolved.name)))
}

pub fn create_index(w: &mut WriteView, env: Env, name: Option<&Name>, if_not_exists: bool, table: &ObjectName, def: IndexDef) -> Result<()> {
    let IndexDef { unique, method, parts, options, include, opclasses, collations, with, predicate } = def;
    let (gin, is_hnsw) = (method == AccessMethod::Gin, method == AccessMethod::Hnsw);
    let Some(t_arc) = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), table)? else {
        if env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), table)?.is_some() {
            let mut e = sql_err_at("42809", format!("cannot create index on relation \"{}\"", table.name.text), table.pos());
            set_detail(&mut e, "This operation is not supported for views.".into());
            return Err(e);
        }
        return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", table.name.text), table.pos()));
    };
    let mut t = (*t_arc).clone();
    if let Some(n) = name
        && !free_name(w, &t.schema, n, if_not_exists)?
    {
        return Ok(());
    }
    env.check_idle(w, &t.schema, &t.name, "CREATE INDEX")?;
    let table_pos = table.pos();
    if gin && unique {
        return Err(sql_err_at("0A000", "access method \"gin\" does not support unique indexes", table_pos));
    }
    if gin && parts.len() > 1 {
        return Err(sql_err_at("0A000", "multicolumn GIN indexes are not supported yet", table_pos));
    }
    if is_hnsw && unique {
        return Err(sql_err_at("0A000", "access method \"hnsw\" does not support unique indexes", table_pos));
    }
    if is_hnsw && parts.len() > 1 {
        return Err(sql_err_at("0A000", "access method \"hnsw\" does not support multicolumn indexes", table_pos));
    }
    if (gin || is_hnsw) && options.iter().any(|&(desc, nulls_first)| desc || nulls_first) {
        let m = if gin { "gin" } else { "hnsw" };
        let msg = format!("access method \"{m}\" does not support ASC/DESC or NULLS FIRST/LAST options");
        return Err(sql_err_at("0A000", msg, table_pos));
    }
    if (gin || is_hnsw) && !include.is_empty() {
        return Err(sql_err_at("0A000", "INCLUDE is supported only for btree indexes", table_pos));
    }
    let mut include_cols = Vec::new();
    for n in include {
        let c = t.column(&n.text).ok_or_else(|| sql_err_at("42703", format!("column \"{}\" does not exist", n.text), n.pos))?;
        if include_cols.contains(&c) {
            let msg = format!("column \"{}\" specified twice in INCLUDE clause", n.text);
            return Err(sql_err_at("42701", msg, n.pos));
        }
        include_cols.push(c);
    }
    let mut list = Vec::new();
    let mut opts = Vec::new();
    let mut colls = Vec::new();
    let mut names = Vec::new(); // do nazwy wymyślanej jak w PostgreSQL
    let mut ops = None;
    let mut vector_ops = None;
    for (i, ((p, opclass), coll_name)) in parts.iter().zip(opclasses).zip(collations).enumerate() {
        let opt = catalog::KeyOpt { desc: options[i].0, nulls_first: options[i].1 };
        match p {
            IndexPart::Column(n) => {
                let c = t.column(&n.text).ok_or_else(|| sql_err_at("42703", format!("column \"{}\" does not exist", n.text), n.pos))?;
                match is_hnsw {
                    true => vector_ops = Some(hnsw_ops(t.columns[c].ty, opclass.as_ref(), n.pos)?),
                    false => ops = index_ops(gin, t.columns[c].ty, opclass.as_ref(), n.pos)?,
                }
                let coll = resolve_index_collation(w, env.search_path(), gin || is_hnsw, t.columns[c].ty, coll_name.as_ref())?;
                // powtórzona kolumna w indeksie nic nie wnosi
                if !list.iter().any(|p| matches!(p, Part::Column(x) if *x == c)) {
                    list.push(Part::Column(c));
                    opts.push(opt);
                    colls.push(coll);
                    names.push(n.text.clone());
                }
            }
            IndexPart::Expr { expr, text, pos } => {
                let (_, ty, deriv, _) = {
                    let lookup = CatalogCollations::with_search_path(w, env.search_path());
                    catalog::bind_index_expr(&t, expr, false, false, Some(&lookup)).map_err(|e| e.or_at(*pos))?
                };
                match is_hnsw {
                    true => vector_ops = Some(hnsw_ops(ty, opclass.as_ref(), *pos)?),
                    false => ops = index_ops(gin, ty, opclass.as_ref(), *pos)?,
                }
                let coll = resolve_index_collation(w, env.search_path(), gin || is_hnsw, ty, coll_name.as_ref())?;
                if coll.is_none() && ty.is_collatable() {
                    deriv.resolve("index expression")?;
                }
                list.push(Part::Expr(IndexExpr::new(text.clone(), expr.clone())));
                opts.push(opt);
                colls.push(coll);
                names.push(match output_name(expr) {
                    n if n == "?column?" => "expr".into(),
                    n => n,
                });
            }
        }
    }
    let predicate = match predicate {
        Some((e, text)) => {
            let lookup = CatalogCollations::with_search_path(w, env.search_path());
            catalog::bind_index_expr(&t, e, true, false, Some(&lookup))?;
            Some(IndexExpr::new(text.clone(), e.clone()))
        }
        None => None,
    };
    let name = match name {
        Some(n) => n.text.clone(),
        None => pick_name(w, &t.schema, &t.name, &format!("{}_{}", t.name, names.join("_")), "idx")?,
    };
    let mut ix = Index::new(name, unique, false, list, predicate).with_options(opts).with_collations(colls);
    ix.include = include_cols;
    if let Some(ops) = ops {
        ix = ix.with_gin(ops);
    }
    if let Some(ops) = vector_ops {
        ix = ix.with_hnsw(hnsw::options(ops, with)?);
    }
    let mut with = t.clone();
    with.indexes.push(ix.clone());
    with.bind_indexes(Some(&CatalogCollations::with_search_path(w, env.search_path())))?;
    ix = with.indexes.pop().expect("just pushed");
    build_index(w, env, &mut t, ix)?;
    catalog::save_table(w, &t)
}

pub fn drop_index(w: &mut WriteView, env: Env, n: &ObjectName, if_exists: bool) -> Result<()> {
    let found = match resolve_index_owner(w, env, n) {
        Ok(f) => f,
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(()),
        Err(e) => return Err(e),
    };
    let Some((s, owner)) = found else {
        return match if_exists {
            true => Ok(()),
            false => Err(sql_err_at("42704", format!("index \"{}\" does not exist", n.name.text), n.pos())),
        };
    };
    let mut t = catalog::load(&mut *w, &s, &owner)?.ok_or_else(|| Error::Corruption(format!("index without table \"{s}.{owner}\"")))?;
    let Some(i) = t.indexes.iter().position(|ix| ix.name == n.name.text && !ix.constraint) else {
        let msg = format!("cannot drop index {0} because constraint {0} on table {owner} requires it", n.name.text);
        let hint = format!("You can drop constraint {} on table {owner} instead.", n.name.text);
        return Err(sql_err_at("2BP01", msg, n.pos()).with_hint(hint));
    };
    env.check_idle(w, &s, &owner, "DROP INDEX")?;
    let ix = t.indexes.remove(i);
    release_referrers(w, env, &mut t, false, &format!("index {}", n.name.text))?;
    destroy_index(w, &s, &ix)?;
    catalog::save_table(w, &t)
}

/// `ALTER INDEX ... RENAME TO`. Nazwa indeksu klucza głównego i UNIQUE to nazwa ograniczenia, więc zmienia się razem z nią.
pub fn rename_index(w: &mut WriteView, env: Env, n: &ObjectName, if_exists: bool, new: &Name) -> Result<()> {
    let found = match resolve_index_owner(w, env, n) {
        Ok(f) => f,
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(()),
        Err(e) => return Err(e),
    };
    let Some((s, owner)) = found else {
        if env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n).ok().flatten().is_some()
            || env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), n).ok().flatten().is_some()
        {
            return Err(view::not_a(&n.name, "index"));
        }
        return match if_exists {
            true => Ok(()),
            false => Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", n.name.text), n.pos())),
        };
    };
    let mut t = catalog::load(&mut *w, &s, &owner)?.ok_or_else(|| Error::Corruption(format!("index without table \"{s}.{owner}\"")))?;
    let Some(ix) = t.indexes.iter_mut().find(|ix| ix.name == n.name.text && !ix.constraint) else {
        return alter(w, env, &mut t, &Alter::RenameConstraint(n.name.clone(), new.clone()));
    };
    free_name(w, &s, new, false)?;
    catalog::unregister_index(w, &s, &n.name.text)?;
    catalog::register_index(w, &s, &new.text, &t.name)?;
    ix.name = new.text.clone();
    catalog::save_table(w, &t)
}

/// `cascade` usuwa też wartości domyślne, które biorą numery z sekwencji (także SERIAL). Kolumna IDENTITY nie może
/// istnieć bez swojej sekwencji, więc blokuje usunięcie zawsze, jak w PostgreSQL.
pub fn drop_sequence(w: &mut WriteView, env: Env, n: &ObjectName, if_exists: bool, cascade: bool) -> Result<()> {
    let found = match env.shared.objects.resolve_sequence(w, true, env.search_path(), n.schema_str(), &n.name.text) {
        Ok(s) => s,
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(()),
        Err(e) => return Err(e),
    };
    let Some(seq) = found else {
        return no_sequence(n, if_exists);
    };
    let seq_name = &seq.name;
    let quoted = [
        format!("'{seq_name}'"),
        format!("'\"{seq_name}\"'"),
        format!("'{}.{seq_name}'", seq.schema),
        format!("'\"{}\".\"{seq_name}\"'", seq.schema),
    ];
    let uses = |c: &Column| !c.generated && c.default.as_ref().is_some_and(|(_, text)| quoted.iter().any(|q| text.to_lowercase().contains(&q.to_lowercase())));
    for mut t in catalog::load_all(w)? {
        if temp::is_temp_schema(&seq.schema) && t.schema != seq.schema {
            continue; // sekwencji tymczasowej używa tylko jej sesja; `nextval('s')` gdzie indziej to inna sekwencja o tej nazwie
        }
        let mut changed = false;
        let table = t.name.clone();
        for c in t.columns.iter_mut() {
            let owner = t.schema == seq.schema && c.sequence.as_ref() == Some(&seq.name);
            if owner && c.identity.is_some() {
                let msg = format!("cannot drop sequence {} because column {} of table {table} requires it", seq.name, c.name);
                let hint = format!("You can drop column {} of table {table} instead.", c.name);
                return Err(sql_err_at("2BP01", msg, n.pos()).with_hint(hint));
            }
            if !owner && !uses(c) {
                continue;
            }
            if !cascade {
                let msg = format!("cannot drop sequence {} because other objects depend on it", seq.name);
                return Err(sql_err_at("2BP01", msg, n.pos()).with_hint(CASCADE_HINT));
            }
            c.default = None;
            if owner {
                c.sequence = None;
            }
            changed = true;
        }
        if changed {
            catalog::save_table(w, &t)?;
        }
    }
    catalog::drop_sequence(w, &seq)
}

fn no_sequence(n: &ObjectName, if_exists: bool) -> Result<()> {
    match if_exists {
        true => Ok(()),
        false => Err(sql_err_at("42P01", format!("sequence \"{}\" does not exist", n.name.text), n.pos())),
    }
}

/// `restart`: `Some(None)` = od wartości START.
pub fn alter_sequence(w: &mut WriteView, env: Env, n: &ObjectName, if_exists: bool, increment: Option<i64>, restart: Option<Option<i64>>) -> Result<()> {
    let found = match env.shared.objects.resolve_sequence(w, true, env.search_path(), n.schema_str(), &n.name.text) {
        Ok(s) => s,
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(()),
        Err(e) => return Err(e),
    };
    let Some(seq) = found else {
        return no_sequence(n, if_exists);
    };
    let options = SequenceOptions { increment: increment.unwrap_or(seq.options.increment), ..seq.options };
    let restart = restart.map(|r| r.unwrap_or(options.start));
    catalog::alter_sequence(w, &env.shared.objects, &seq, options, restart)
}

/// `VACUUM`: pakuje pofragmentowane strony B+drzew i grafów HNSW, a przy `truncate = true`
/// przenosi żywe strony z końca pliku w wolne miejsca poniżej nowej granicy i skraca plik.
pub fn vacuum(w: &mut WriteView, env: Env, what: &Vacuum) -> Result<()> {
    let whole_db = what.tables.is_empty();
    let mut tables = Vec::new();
    if whole_db {
        tables = catalog::load_all(w)?;
    } else {
        let mut seen = HashSet::new();
        for n in &what.tables {
            match env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n)? {
                Some(t) => {
                    if seen.insert((t.schema.clone(), t.name.clone())) {
                        tables.push((*t).clone());
                    }
                }
                None => {
                    let other = env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), n)?.is_some()
                        || resolve_index_owner(w, env, n)?.is_some();
                    return Err(if other {
                        view::not_a(&n.name, "table or materialized view")
                    } else {
                        sql_err_at("42P01", format!("relation \"{}\" does not exist", n.name.text), n.pos())
                    });
                }
            }
        }
    }

    let mut any_changed = false;
    // Faza 1: logiczne pakowanie liści B+drzew i przebudowa grafów HNSW z pustymi miejscami.
    for mut t in tables {
        if BTree::new(&mut *w, t.tree()).compact()? {
            any_changed = true;
        }
        let mut t_changed = false;
        for i in 0..t.indexes.len() {
            if t.indexes[i].hnsw.is_some() {
                if hnsw::has_waste(&mut *w, &t.indexes[i])? {
                    let mut ix = t.indexes[i].clone();
                    catalog::destroy_index_storage(&mut *w, &ix)?;
                    fill_index(w, env, &t, &mut ix)?;
                    t.indexes[i] = ix;
                    t_changed = true;
                    any_changed = true;
                } else {
                    let map = hnsw::map_root(&mut *w, &t.indexes[i])?;
                    if BTree::new(&mut *w, Root::Fixed(map)).compact()? {
                        any_changed = true;
                    }
                }
            } else if BTree::new(&mut *w, Root::Fixed(t.indexes[i].root)).compact()? {
                any_changed = true;
            }
        }
        if t_changed {
            catalog::save_table(w, &t)?;
        }
    }
    if whole_db {
        if BTree::new(&mut *w, Root::Kv).compact()? {
            any_changed = true;
        }
        if BTree::new(&mut *w, Root::Catalog).compact()? {
            any_changed = true;
        }
    }

    if what.truncate {
        // Faza 2a: stałe korzenie tabel i indeksów z końca pliku przenosimy na wolne strony poniżej `live_count`,
        // zanim zrobimy zbiorcze przemapowanie wskaźników.
        loop {
            let free = freelist_pages(&mut *w)?;
            if free.is_empty() {
                break;
            }
            let live_count = w.header().page_count - free.len() as u64;
            let mut links: HashMap<PageId, (PageId, PageId)> = HashMap::with_capacity(free.len());
            for (i, &id) in free.iter().enumerate() {
                let prev = if i == 0 { 0 } else { free[i - 1] };
                let next = free.get(i + 1).copied().unwrap_or(0);
                links.insert(id, (prev, next));
            }
            let mut low_free: Vec<PageId> = free.into_iter().filter(|&id| id < live_count).collect();
            low_free.sort_unstable();
            let mut low_idx = 0usize;

            let all_tables = catalog::load_all(w)?;
            let mut dirty_tables = Vec::new();
            for mut t in all_tables {
                let mut t_dirty = false;
                if t.root >= live_count {
                    let dst = low_free[low_idx];
                    low_idx += 1;
                    move_root_page(w, &mut links, t.root, dst)?;
                    t.root = dst;
                    t_dirty = true;
                }
                for ix in &mut t.indexes {
                    if ix.root >= live_count {
                        let dst = low_free[low_idx];
                        low_idx += 1;
                        move_root_page(w, &mut links, ix.root, dst)?;
                        ix.root = dst;
                        t_dirty = true;
                    }
                }
                if t_dirty {
                    dirty_tables.push(t);
                }
            }
            if dirty_tables.is_empty() {
                break;
            }
            any_changed = true;
            // Zapis do katalogu dopiero po przeniesieniu wszystkich korzeni z tej pętli.
            for t in dirty_tables {
                catalog::save_table(w, &t)?;
            }
        }

        // Faza 2b: wszystkie pozostałe żywe strony `>= live_count` kopiujemy na wolne strony `< live_count`.
        let free = freelist_pages(&mut *w)?;
        if !free.is_empty() {
            let page_count = w.header().page_count;
            let live_count = page_count - free.len() as u64;
            let free_set: HashSet<PageId> = free.iter().copied().collect();
            let mut low_free: Vec<PageId> = free.into_iter().filter(|&id| id < live_count).collect();
            low_free.sort_unstable();
            let high_live: Vec<PageId> = (live_count..page_count).filter(|id| !free_set.contains(id)).collect();
            debug_assert_eq!(low_free.len(), high_live.len());
            let remap: HashMap<PageId, PageId> = high_live.into_iter().zip(low_free).collect();

            if !remap.is_empty() {
                for (&old_id, &new_id) in &remap {
                    crate::interrupt::check()?;
                    let raw = Box::new(*w.read(old_id)?);
                    *w.overwrite(new_id)? = *raw;
                }
                let (kv_root, cat_root) = {
                    let h = w.header();
                    (
                        if h.root == 0 { 0 } else { remap.get(&h.root).copied().unwrap_or(h.root) },
                        if h.catalog_root == 0 { 0 } else { remap.get(&h.catalog_root).copied().unwrap_or(h.catalog_root) },
                    )
                };
                if kv_root != w.header().root || cat_root != w.header().catalog_root {
                    let h = w.header_mut();
                    h.root = kv_root;
                    h.catalog_root = cat_root;
                }
                btree::remap_pages(&mut *w, kv_root, &remap, false)?;
                btree::remap_pages(&mut *w, cat_root, &remap, false)?;
                let all_tables = catalog::load_all(w)?;
                for t in &all_tables {
                    btree::remap_pages(&mut *w, t.root, &remap, false)?;
                    for ix in &t.indexes {
                        if ix.hnsw.is_some() {
                            hnsw::remap_pages(&mut *w, ix, &remap)?;
                        } else {
                            btree::remap_pages(&mut *w, ix.root, &remap, false)?;
                        }
                    }
                }
            }
            w.truncate_pages(live_count);
            any_changed = true;
        }
    }

    if any_changed {
        w.header_mut().schema_version += 1;
    }
    Ok(())
}

/// Wypina wolną stronę `dst` z listy wolnych, kopiuje na nią `old` i oddaje `old` na listę wolnych.
fn move_root_page(w: &mut WriteView, links: &mut HashMap<PageId, (PageId, PageId)>, old: PageId, dst: PageId) -> Result<()> {
    let (prev, next) = links.remove(&dst).ok_or_else(|| Error::Corruption(format!("page {dst} missing from freelist")))?;
    if prev == 0 {
        w.header_mut().freelist_head = next;
    } else {
        put_u64(w.write(prev)?, 8, next);
        if let Some(p) = links.get_mut(&prev) {
            p.1 = next;
        }
    }
    if next != 0
        && let Some(n) = links.get_mut(&next)
    {
        n.0 = prev;
    }
    let raw = Box::new(*w.read(old)?);
    *w.overwrite(dst)? = *raw;
    let old_head = w.header().freelist_head;
    w.free(old)?;
    links.insert(old, (0, old_head));
    if old_head != 0
        && let Some(h) = links.get_mut(&old_head)
    {
        h.0 = old;
    }
    Ok(())
}

// ---------------------------------------------------------------- sortowania (CREATE / DROP COLLATION)

pub fn create_collation(w: &mut WriteView, env: Env, name: &ObjectName, if_not_exists: bool, from: Option<&ObjectName>, options: &[(Name, String)]) -> Result<()> {
    let schema = target_schema(w, env, name)?;
    let coll_name = &name.name.text;
    if (name.schema.is_none() && collation::is_builtin(coll_name)) || catalog::load_collation(&mut *w, &schema, coll_name)?.is_some() {
        if if_not_exists {
            return Ok(());
        }
        return Err(sql_err_at("42710", format!("collation \"{coll_name}\" already exists"), name.pos()));
    }
    let def = if let Some(src) = from {
        let resolved = catalog::resolve_collation_in(&mut *w, env.search_path(), src.schema_str(), &src.name.text)?
            .ok_or_else(|| collation::unknown(&src.name))?;
        if resolved.schema != "pg_catalog"
            && let Some(existing) = catalog::load_collation(&mut *w, &resolved.schema, &resolved.name)?
        {
            CollationDef { schema: schema.clone(), name: coll_name.clone(), comment: None, ..existing }
        } else if resolved.name == "unicode" {
            CollationDef { schema: schema.clone(), name: coll_name.clone(), provider: Provider::Icu, locale: "und".into(), deterministic: true, comment: None }
        } else if collation::is_builtin_bytewise(&resolved.name) {
            let locale = if resolved.name == "default" { "C.UTF-8".into() } else { resolved.name.clone() };
            CollationDef { schema: schema.clone(), name: coll_name.clone(), provider: Provider::Builtin, locale, deterministic: true, comment: None }
        } else if let Some(tag) = resolved.name.strip_suffix("-x-icu") {
            CollationDef { schema: schema.clone(), name: coll_name.clone(), provider: Provider::Icu, locale: tag.into(), deterministic: true, comment: None }
        } else {
            return Err(collation::unknown(&src.name));
        }
    } else {
        let mut provider: Option<Provider> = None;
        let mut locale: Option<String> = None;
        let mut lc_collate: Option<String> = None;
        let mut lc_ctype: Option<String> = None;
        let mut deterministic: Option<bool> = None;
        let mut rules: Option<String> = None;
        let mut version: Option<String> = None;
        let dup = |p: usize| sql_err_at("42601", "conflicting or redundant options", p);
        for (k, v) in options {
            match k.text.as_str() {
                "provider" => {
                    if provider.is_some() {
                        return Err(dup(k.pos));
                    }
                    provider = Some(match v.to_ascii_lowercase().as_str() {
                        "icu" => Provider::Icu,
                        "builtin" => Provider::Builtin,
                        "libc" => return Err(sql_err_at("0A000", "provider \"libc\" is not supported; use \"icu\" or \"builtin\"", k.pos)),
                        _ => return Err(sql_err_at("42P17", format!("unrecognized collation provider: {v}"), k.pos)),
                    });
                }
                "locale" => {
                    if locale.replace(v.clone()).is_some() {
                        return Err(dup(k.pos));
                    }
                }
                "lc_collate" => {
                    if lc_collate.replace(v.clone()).is_some() {
                        return Err(dup(k.pos));
                    }
                }
                "lc_ctype" => {
                    if lc_ctype.replace(v.clone()).is_some() {
                        return Err(dup(k.pos));
                    }
                }
                "deterministic" => {
                    if deterministic.is_some() {
                        return Err(dup(k.pos));
                    }
                    deterministic = Some(match v.to_ascii_lowercase().as_str() {
                        "true" | "1" | "on" => true,
                        "false" | "0" | "off" => false,
                        _ => return Err(sql_err_at("42601", "deterministic requires a Boolean value", k.pos)),
                    });
                }
                "rules" => {
                    if rules.replace(v.clone()).is_some() {
                        return Err(dup(k.pos));
                    }
                }
                "version" => {
                    if version.replace(v.clone()).is_some() {
                        return Err(dup(k.pos));
                    }
                }
                other => {
                    return Err(sql_err_at("42601", format!("collation attribute \"{other}\" not recognized"), k.pos));
                }
            }
        }
        if rules.as_deref().is_some_and(|r| !r.is_empty()) {
            return Err(sql_err_at("0A000", "ICU collation customization rules are not supported yet", name.pos()));
        }
        if locale.is_some() && (lc_collate.is_some() || lc_ctype.is_some()) {
            return Err(dup(name.pos()));
        }
        let loc = match (locale, lc_collate, lc_ctype) {
            (Some(l), None, None) => l,
            (None, Some(a), Some(b)) if a == b => a,
            (None, Some(_), Some(_)) => {
                return Err(sql_err_at("0A000", "lc_collate and lc_ctype must be equal", name.pos()));
            }
            _ => return Err(sql_err_at("42P17", "parameter \"locale\" must be specified", name.pos())),
        };
        let deterministic = deterministic.unwrap_or(true);
        let is_builtin_loc = matches!(
            loc.as_str(),
            "C" | "POSIX" | "C.UTF-8" | "C.utf8" | "PG_C_UTF8" | "pg_c_utf8" | "UCS_BASIC" | "ucs_basic"
        );
        let provider = provider.unwrap_or(if deterministic && is_builtin_loc { Provider::Builtin } else { Provider::Icu });
        if provider == Provider::Builtin {
            if !deterministic {
                return Err(sql_err_at("0A000", "nondeterministic collations not supported with this provider", name.pos()));
            }
            if !is_builtin_loc {
                return Err(sql_err_at("22023", format!("invalid locale name \"{loc}\" for builtin collation"), name.pos()));
            }
        }
        CollationDef { schema, name: coll_name.clone(), provider, locale: loc, deterministic, comment: None }
    };
    def.compile()?;
    catalog::save_collation(w, &def)
}

pub fn drop_collation(w: &mut WriteView, env: Env, names: &[ObjectName], if_exists: bool, cascade: bool) -> Result<()> {
    for n in names {
        let resolved = match catalog::resolve_collation_in(&mut *w, env.search_path(), n.schema_str(), &n.name.text) {
            Ok(r) => r,
            Err(Error::Sql(e)) if e.code == "3F000" && if_exists => continue,
            Err(e) => return Err(e),
        };
        let Some(coll) = resolved else {
            if if_exists {
                continue;
            }
            return Err(collation::unknown(&n.name));
        };
        if coll.schema == "pg_catalog" {
            return Err(sql_err_at(
                "2BP01",
                format!("cannot drop collation \"{}\" because it is required by the database system", n.name.text),
                n.pos(),
            ));
        }
        let target_schema = coll.schema.as_str();
        let target = coll.name.as_str();
        let matches_col = |c: &Column| c.collation_name.as_deref() == Some(target) && c.collation_schema.as_deref().unwrap_or("public") == target_schema;
        let matches_ix = |c: &Option<(String, String)>| c.as_ref().is_some_and(|(s, nm)| s == target_schema && nm == target);
        let dep_views: Vec<_> = catalog::load_all_views(&mut *w)?
            .into_iter()
            .filter(|v| select_uses_collation(&v.query, target_schema, target))
            .collect();
        let tables = catalog::load_all(w)?;
        let uses = |t: &Table| t.columns.iter().any(matches_col);
        let table_depends = tables.iter().any(|t| {
            t.columns.iter().any(|c| matches_col(c) || c.default.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target_schema, target)))
                || t.checks.iter().any(|c| expr_uses_collation(&c.expr, target_schema, target))
                || t.triggers.iter().any(|tr| tr.when.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target_schema, target)))
                || t.indexes.iter().any(|ix| ix.collations.iter().any(matches_ix) || ix.exprs().any(|e| expr_uses_collation(&e.expr, target_schema, target)))
        });
        let when_uses = |tr: &catalog::Trigger| tr.when.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target_schema, target));
        let view_triggers = catalog::load_all_views(&mut *w)?.iter().any(|v| v.triggers.iter().any(when_uses));
        if (!dep_views.is_empty() || table_depends || view_triggers) && !cascade {
            let msg = format!("cannot drop collation \"{}\" because other objects depend on it", n.name.text);
            return Err(sql_err_at("2BP01", msg, n.pos()).with_hint(CASCADE_HINT));
        }
        for v in dep_views {
            if catalog::load_view(&mut *w, &v.schema, &v.name)?.is_some() {
                let obj = ObjectName::qualified(Name { text: v.schema, pos: n.pos() }, Name { text: v.name, pos: n.pos() });
                view::drop_views(w, env, &[obj], true, true, v.materialized)?;
            }
        }
        // widok zmaterializowany nie może stracić samej kolumny, więc znika cały
        for m in tables.iter().filter(|t| t.materialized.is_some() && uses(t)) {
            if catalog::load_view(&mut *w, &m.schema, &m.name)?.is_some() {
                let obj = ObjectName::qualified(Name { text: m.schema.clone(), pos: n.pos() }, Name { text: m.name.clone(), pos: n.pos() });
                view::drop_views(w, env, &[obj], true, true, true)?;
            }
        }
        for (ts, tname) in tables.into_iter().map(|t| (t.schema, t.name)) {
            // kaskada poprzedniej tabeli mogła zmienić albo usunąć tę, więc opis trzeba wczytać od nowa
            let Some(mut t) = catalog::load(&mut *w, &ts, &tname)? else { continue };
            let touches = t.columns.iter().any(|c| matches_col(c) || c.default.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target_schema, target)))
                || t.indexes.iter().any(|ix| ix.collations.iter().any(matches_ix) || ix.exprs().any(|e| expr_uses_collation(&e.expr, target_schema, target)))
                || t.checks.iter().any(|c| expr_uses_collation(&c.expr, target_schema, target))
                || t.triggers.iter().any(|tr| tr.when.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target_schema, target)));
            if !touches {
                continue;
            }
            env.check_unused(w, &t.schema, &t.name, "DROP COLLATION")?;
            rowlock::table(t.id, &t.name)?;
            let mut changed = false;
            for c in (0..t.columns.len()).rev() {
                let Some(col) = t.columns.get(c) else { continue }; // zniknęła razem z kolumną, z której była liczona
                let in_expr = col.default.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target_schema, target));
                if matches_col(col) || (col.generated && in_expr) {
                    let col_name = t.columns[c].name.clone();
                    view::before_drop(w, env, &t.schema, &t.name, Some(&col_name), true, &[])?;
                    drop_column(w, env, &mut t, c, true)?;
                    changed = true;
                } else if in_expr {
                    t.columns[c].default = None;
                    changed = true;
                }
            }
            let drop_ix: Vec<usize> = t
                .indexes
                .iter()
                .enumerate()
                .filter(|(_, ix)| {
                    ix.collations.iter().any(matches_ix)
                        || ix.exprs().any(|e| expr_uses_collation(&e.expr, target_schema, target))
                })
                .map(|(i, _)| i)
                .collect();
            for i in drop_ix.into_iter().rev() {
                let ix = t.indexes.remove(i);
                destroy_index(w, &t.schema, &ix)?;
                changed = true;
            }
            let checks_before = t.checks.len();
            t.checks.retain(|c| !expr_uses_collation(&c.expr, target_schema, target));
            if t.checks.len() != checks_before {
                changed = true;
            }
            let triggers_before = t.triggers.len();
            t.triggers.retain(|tr| !tr.when.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target_schema, target)));
            if t.triggers.len() != triggers_before {
                changed = true;
            }
            if changed {
                catalog::save_table(w, &t)?;
            }
        }
        for mut v in catalog::load_all_views(&mut *w)? {
            let before = v.triggers.len();
            if v.triggers.iter().any(when_uses) {
                env.check_unused(w, &v.schema, &v.name, "DROP COLLATION")?;
                v.triggers.retain(|tr| !when_uses(tr));
                if v.triggers.len() != before {
                    catalog::save_view(w, &v)?;
                }
            }
        }
        catalog::drop_collation(w, target_schema, target)?;
    }
    Ok(())
}

fn expr_uses_collation(e: &Expr, schema: &str, name: &str) -> bool {
    match e {
        Expr::Collate { expr, collation, .. } => {
            (collation.name.text == name && collation.schema_str().is_none_or(|s| s == schema))
                || expr_uses_collation(expr, schema, name)
        }
        Expr::String(_) | Expr::Number(_) | Expr::Boolean(_) | Expr::Null | Expr::Param(_) | Expr::Column { .. } => false,
        Expr::And(l) | Expr::Or(l) | Expr::Array(l, _) | Expr::Row(l, _) => l.iter().any(|x| expr_uses_collation(x, schema, name)),
        Expr::Not(x)
        | Expr::Neg(x, _)
        | Expr::Plus(x, _)
        | Expr::IsNull { expr: x, .. }
        | Expr::IsBool { expr: x, .. }
        | Expr::IsUnknown { expr: x, .. }
        | Expr::Named(_, x)
        | Expr::Cast { expr: x, .. } => expr_uses_collation(x, schema, name),
        Expr::Binary { left, right, .. } | Expr::Distinct { left, right, .. } => {
            expr_uses_collation(left, schema, name) || expr_uses_collation(right, schema, name)
        }
        Expr::SimilarTo { expr, pattern, escape, .. } | Expr::Like { expr, pattern, escape, .. } => {
            expr_uses_collation(expr, schema, name)
                || expr_uses_collation(pattern, schema, name)
                || escape.as_ref().is_some_and(|x| expr_uses_collation(x, schema, name))
        }
        Expr::In { expr, list, .. } => expr_uses_collation(expr, schema, name) || list.iter().any(|x| expr_uses_collation(x, schema, name)),
        Expr::Between { expr, low, high, .. } => {
            expr_uses_collation(expr, schema, name) || expr_uses_collation(low, schema, name) || expr_uses_collation(high, schema, name)
        }
        Expr::Subscript { expr, subs, .. } => {
            expr_uses_collation(expr, schema, name)
                || subs.iter().any(|s| match s {
                    Subscript::Index(x) => expr_uses_collation(x, schema, name),
                    Subscript::Slice(l, u) => l.iter().chain(u).any(|x| expr_uses_collation(x, schema, name)),
                })
        }
        Expr::Case { operand, whens, otherwise, .. } => {
            operand.iter().chain(otherwise).any(|x| expr_uses_collation(x, schema, name))
                || whens.iter().any(|(w, t)| expr_uses_collation(w, schema, name) || expr_uses_collation(t, schema, name))
        }
        Expr::Scalar(s, _) | Expr::ArraySelect(s, _) | Expr::Exists(s) => select_uses_collation(s, schema, name),
        Expr::Quantified { expr, select, .. } => expr_uses_collation(expr, schema, name) || select_uses_collation(select, schema, name),
        Expr::QuantifiedArray { expr, array, .. } => expr_uses_collation(expr, schema, name) || expr_uses_collation(array, schema, name),
        Expr::Window { call, over, .. } => {
            expr_uses_collation(call, schema, name)
                || over.partition.iter().chain(over.order.iter().map(|o| &o.expr)).any(|x| expr_uses_collation(x, schema, name))
        }
        Expr::Call { args, agg, .. } => {
            args.iter().any(|x| expr_uses_collation(x, schema, name))
                || agg.as_ref().is_some_and(|a| {
                    a.order.iter().any(|o| expr_uses_collation(&o.expr, schema, name))
                        || a.filter.as_ref().is_some_and(|x| expr_uses_collation(x, schema, name))
                })
        }
    }
}

fn from_uses_collation(f: &From, schema: &str, name: &str) -> bool {
    match f {
        From::Table(_) => false,
        From::Select { select, .. } => select_uses_collation(select, schema, name),
        From::Join { left, right, on, .. } => {
            from_uses_collation(left, schema, name)
                || from_uses_collation(right, schema, name)
                || matches!(on, JoinOn::On(e) if expr_uses_collation(e, schema, name))
        }
        From::Function(f) => f.args.iter().any(|e| expr_uses_collation(e, schema, name)),
    }
}

fn select_uses_collation(s: &Select, schema: &str, name: &str) -> bool {
    s.with.iter().any(|w| select_uses_collation(&w.select, schema, name))
        || s.set.as_ref().is_some_and(|op| op.inputs.iter().any(|i| select_uses_collation(i, schema, name)))
        || s.items.iter().any(|it| matches!(it, SelectItem::Expr { expr, .. } if expr_uses_collation(expr, schema, name)))
        || s.from.as_ref().is_some_and(|f| from_uses_collation(f, schema, name))
        || s.filter.as_ref().is_some_and(|e| expr_uses_collation(e, schema, name))
        || s.group.iter().chain(&s.order).chain(&s.distinct_on).any(|o| expr_uses_collation(&o.expr, schema, name))
        || s.having.as_ref().is_some_and(|e| expr_uses_collation(e, schema, name))
        || s.windows.iter().any(|(_, o)| o.partition.iter().chain(o.order.iter().map(|x| &x.expr)).any(|e| expr_uses_collation(e, schema, name)))
}

// ---------------------------------------------------------------- typy ENUM (0.10.0, 22b1)

const MAX_ENUM_LABEL_BYTES: usize = 63;

pub(super) fn refresh_types(w: &mut WriteView, env: Env) -> Result<()> {
    let emap = env.shared.objects.enum_map(&mut *w, true)?;
    let dmap = env.shared.objects.domain_map(&mut *w, true)?;
    enum_type::replace(emap);
    domain::replace(dmap);
    Ok(())
}

fn refresh_enums(w: &mut WriteView, env: Env) -> Result<()> {
    refresh_types(w, env)
}

fn check_enum_label_len(label: &str, pos: usize) -> Result<()> {
    if label.len() > MAX_ENUM_LABEL_BYTES {
        let msg = format!("enum label \"{label}\" is too long");
        return Err(sql_err_at("22023", msg, pos).with_detail(format!("Enum labels must be at most {MAX_ENUM_LABEL_BYTES} bytes.")));
    }
    Ok(())
}

fn raw_user_type_id_of(ty: DataType) -> Option<u32> {
    match ty {
        DataType::Enum(id) | DataType::Domain(id) => Some(id),
        DataType::Array(a) => match a.element() {
            DataType::Enum(id) | DataType::Domain(id) => Some(id),
            _ => None,
        },
        _ => None,
    }
}

fn enum_id_of(ty: DataType) -> Option<u32> {
    match ty {
        DataType::Enum(id) => Some(id),
        _ => match ty.element() {
            Some(DataType::Enum(id)) => Some(id),
            _ => None,
        },
    }
}

pub fn create_type(w: &mut WriteView, env: Env, name: &ObjectName, labels: &[String]) -> Result<()> {
    let schema = target_schema(w, env, name)?;
    if catalog::type_name_taken(&mut *w, &schema, &name.name.text)? {
        return Err(sql_err_at("42710", format!("type \"{}\" already exists", name.name.text), name.name.pos));
    }
    let mut seen = HashSet::new();
    for l in labels {
        check_enum_label_len(l, name.name.pos)?;
        if !seen.insert(l.as_str()) {
            return Err(sql_err_at("42710", format!("enum label \"{l}\" specified more than once"), name.name.pos));
        }
    }
    let id = catalog::alloc_type_id(w, &env.shared.objects)?;
    let mut next_label_id = 1u32;
    let built: Vec<Arc<EnumLabel>> = labels
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let label_id = next_label_id;
            next_label_id += 1;
            Arc::new(EnumLabel { type_id: id, label_id, sort_order: (i + 1) as f32, label: l.clone() })
        })
        .collect();
    let def = EnumDef { id, schema, name: name.name.text.clone(), next_label_id, labels: built, comment: None };
    catalog::save_enum(w, &def)?;
    refresh_enums(w, env)
}

pub fn alter_type(w: &mut WriteView, env: Env, name: &ObjectName, action: &AlterTypeAction) -> Result<()> {
    let ut = env
        .shared
        .objects
        .resolve_type(&mut *w, env.private, env.search_path(), name)?
        .ok_or_else(|| sql_err_at("42704", format!("type \"{}\" does not exist", name.name.text), name.pos()))?;
    if let AlterTypeAction::RenameTo(new_name) = action && let UserType::Domain(def) = ut {
        return rename_domain(w, env, &def, new_name);
    }
    let UserType::Enum(enum_arc) = ut else {
        return Err(sql_err_at("42809", format!("\"{}\" is not an enum", name.name.text), name.pos()));
    };
    let mut def = (*enum_arc).clone();
    match action {
        AlterTypeAction::AddValue { label, if_not_exists, position } => {
            check_enum_label_len(label, name.pos())?;
            if def.by_label(label).is_some() {
                if *if_not_exists {
                    return Ok(());
                }
                return Err(sql_err_at("42710", format!("enum label \"{label}\" already exists"), name.pos()));
            }
            let insert_at = match position {
                None => def.labels.len(),
                Some((before, neighbor)) => {
                    let Some(idx) = def.labels.iter().position(|l| l.label == *neighbor) else {
                        return Err(sql_err_at("22023", format!("enum label \"{neighbor}\" does not exist"), name.pos()));
                    };
                    if *before { idx } else { idx + 1 }
                }
            };
            let new_label_id = def.next_label_id;
            def.next_label_id = def
                .next_label_id
                .checked_add(1)
                .ok_or_else(|| sql_err("54000", "enum label id limit exceeded"))?;
            let (sort_order, need_renumber) = if def.labels.is_empty() {
                (1.0f32, false)
            } else if insert_at == 0 {
                let first = def.labels[0].sort_order;
                let s = first - 1.0;
                (s, !s.is_finite() || s >= first)
            } else if insert_at == def.labels.len() {
                let last = def.labels[def.labels.len() - 1].sort_order;
                let s = last + 1.0;
                (s, !s.is_finite() || s <= last)
            } else {
                let lo = def.labels[insert_at - 1].sort_order;
                let hi = def.labels[insert_at].sort_order;
                let mid = (lo + hi) * 0.5;
                (mid, !mid.is_finite() || mid <= lo || mid >= hi)
            };
            def.labels.insert(insert_at, Arc::new(EnumLabel { type_id: def.id, label_id: new_label_id, sort_order, label: label.clone() }));
            if need_renumber {
                for (i, slot) in def.labels.iter_mut().enumerate() {
                    let mut l = (**slot).clone();
                    l.sort_order = (i + 1) as f32;
                    *slot = Arc::new(l);
                }
                catalog::save_enum(w, &def)?;
                refresh_enums(w, env)?;
                rebuild_enum_indexes(w, env, def.id)?;
                return Ok(());
            }
            catalog::save_enum(w, &def)?;
            refresh_enums(w, env)
        }
        AlterTypeAction::RenameValue { old, new } => {
            check_enum_label_len(new, name.pos())?;
            let Some(idx) = def.labels.iter().position(|l| l.label == *old) else {
                return Err(sql_err_at("22023", format!("enum label \"{old}\" does not exist"), name.pos()));
            };
            if old == new {
                return Ok(());
            }
            if def.by_label(new).is_some() {
                return Err(sql_err_at("42710", format!("enum label \"{new}\" already exists"), name.pos()));
            }
            let mut l = (*def.labels[idx]).clone();
            l.label = new.clone();
            def.labels[idx] = Arc::new(l);
            catalog::save_enum(w, &def)?;
            refresh_enums(w, env)
        }
        AlterTypeAction::RenameTo(new_name) => {
            if def.name == new_name.text {
                return Ok(());
            }
            if catalog::type_name_taken(&mut *w, &def.schema, &new_name.text)? {
                return Err(sql_err_at("42710", format!("type \"{}\" already exists", new_name.text), new_name.pos));
            }
            view::before_type_rename(w, env, &def.schema, &def.name, &new_name.text)?;
            rename_type_in_tables(w, &def.schema, &def.name, &def.schema, &new_name.text)?;
            catalog::move_enum(w, &def, &def.schema, &new_name.text)?;
            refresh_enums(w, env)
        }
    }
}

/// Przebudowuje klucze główne i indeksy B+drzewa odwołujące się do enuma po przeindeksowaniu `sort_order`.
/// Indeksy GIN `array_ops` haszują `label_id`, więc nie wymagają przebudowy.
fn rebuild_enum_indexes(w: &mut WriteView, env: Env, type_id: u32) -> Result<()> {
    let tables = catalog::load_all(w)?;
    for mut t in tables {
        let pk_uses = t.primary_key.iter().any(|&c| enum_id_of(t.columns[c].ty) == Some(type_id));
        if pk_uses {
            env.check_unused(w, &t.schema, &t.name, "ALTER TYPE")?;
            let new = t.clone();
            rebuild(w, env, &mut t, new, |_, row| Ok(row.to_vec()))?;
            catalog::save_table(w, &t)?;
            continue;
        }
        let mut changed = false;
        for i in 0..t.indexes.len() {
            let ix = &t.indexes[i];
            if !ix.is_btree() {
                continue;
            }
            let col_uses = ix.columns.iter().any(|&c| enum_id_of(t.columns[c].ty) == Some(type_id));
            let expr_uses = !ix.exprs().next().is_none() || ix.predicate.is_some();
            if col_uses || expr_uses {
                env.check_unused(w, &t.schema, &t.name, "ALTER TYPE")?;
                rebuild_index(w, env, &mut t, i)?;
                changed = true;
            }
        }
        if changed {
            catalog::save_table(w, &t)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn create_domain(
    w: &mut WriteView,
    env: Env,
    name: &ObjectName,
    ty: &TypeName,
    collation: Option<&ObjectName>,
    default: Option<&(Expr, String)>,
    not_null: bool,
    checks: &[(Option<Name>, Expr, String)],
) -> Result<()> {
    let schema = target_schema(w, env, name)?;
    if catalog::type_name_taken(&mut *w, &schema, &name.name.text)? {
        return Err(sql_err_at("42710", format!("type \"{}\" already exists", name.name.text), name.name.pos));
    }
    let (base_type, _) = resolve_type_name(w, env, ty)?;
    storable(base_type, name.name.pos)?;
    let root_type = base_type.unwrap_domain();
    let (collation_schema, collation_name, coll) = resolve_column_collation(w, env.search_path(), base_type, collation)?;
    if let Some((e, _)) = default {
        check_default(w, env, e, &name.name.text, root_type, true, &schema)?;
    }
    let id = catalog::alloc_type_id(w, &env.shared.objects)?;
    let mut def = DomainDef {
        id,
        schema,
        name: name.name.text.clone(),
        base_type,
        root_type,
        collation_schema,
        collation_name,
        collation: coll,
        not_null,
        default: default.map(|(_, s)| s.clone()),
        checks: Vec::new(),
        comment: None,
    };
    let eff_coll = if def.collation_name.is_some() {
        def.collation.clone()
    } else if let DataType::Domain(pid) = def.base_type
        && let Some(dm) = domain::current()
    {
        domain::effective_collation(&dm, pid).2
    } else {
        Collation::default()
    };
    let mut used_names = HashSet::new();
    let lookup = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path());
    for (cname, _, expr_sql) in checks {
        let cname = match cname {
            Some(n) => {
                if !used_names.insert(n.text.clone()) {
                    return Err(sql_err_at("42710", format!("constraint \"{}\" for domain \"{}\" already exists", n.text, def.name), n.pos));
                }
                n.text.clone()
            }
            None => {
                let base = format!("{}_check", def.name);
                let mut picked = base.clone();
                let mut n = 1usize;
                while !used_names.insert(picked.clone()) {
                    picked = format!("{base}{n}");
                    n += 1;
                }
                picked
            }
        };
        domain::bind_check_expr(Some(&lookup), &def, eff_coll.clone(), expr_sql, zone::Literals::Stored)?;
        def.checks.push(DomainCheck { name: cname, expr: expr_sql.clone(), validated: true, comment: None });
    }
    catalog::save_domain(w, &def)?;
    refresh_types(w, env)
}

fn rename_domain(w: &mut WriteView, env: Env, def: &DomainDef, new_name: &Name) -> Result<()> {
    if catalog::type_name_taken(&mut *w, &def.schema, &new_name.text)? {
        return Err(sql_err_at("42710", format!("type \"{}\" already exists", new_name.text), new_name.pos));
    }
    if def.name == new_name.text {
        return Ok(());
    }
    view::before_type_rename(w, env, &def.schema, &def.name, &new_name.text)?;
    rename_type_in_tables(w, &def.schema, &def.name, &def.schema, &new_name.text)?;
    catalog::move_domain(w, def, &def.schema, &new_name.text)?;
    refresh_types(w, env)
}

fn validate_domain_in_tables(
    w: &mut WriteView,
    env: Env,
    def: &DomainDef,
    check_not_null: bool,
    check_constraint: Option<&DomainCheck>,
) -> Result<()> {
    let Some(dm) = domain::current() else { return Ok(()) };
    let matches_ty = |ty: DataType| match ty {
        DataType::Domain(id) => domain::is_or_descends_from(&dm, id, def.id),
        DataType::Array(a) => match a.element() {
            DataType::Domain(id) => domain::is_or_descends_from(&dm, id, def.id),
            _ => false,
        },
        _ => false,
    };
    let tables = catalog::load_all(w)?;
    for t in tables {
        let cols: Vec<usize> = t.columns.iter().enumerate().filter(|(_, c)| matches_ty(c.ty)).map(|(i, _)| i).collect();
        if cols.is_empty() {
            continue;
        }
        env.check_unused(w, &t.schema, &t.name, "ALTER DOMAIN")?;
        let eff_coll = domain::effective_collation(&dm, def.id).2;
        let bound = match check_constraint {
            Some(chk) => {
                let lookup = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path());
                Some(domain::bind_check_expr(Some(&lookup), def, eff_coll, &chk.expr, zone::Literals::Utc)?)
            }
            None => None,
        };
        let calls = bound.as_ref().is_some_and(routine::is_used);
        let check_one = |val: &Value, col_name: &str, w: &mut WriteView| -> Result<()> {
            if check_not_null && val.is_null() {
                return Err(sql_err("23502", format!("column \"{col_name}\" of table \"{}\" contains null values", t.name)));
            }
            if let Some(b) = &bound {
                let cx = calls.then(|| env.cx_read_only(Source::Borrowed(w)));
                if matches!(eval(b, std::slice::from_ref(val), cx.as_ref().map(|c| c as _))?.as_ref(), Value::Boolean(false)) {
                    let cname = check_constraint.map_or("", |c| c.name.as_str());
                    return Err(sql_err(
                        "23514",
                        format!("column \"{col_name}\" of table \"{}\" contains values that violate constraint \"{cname}\"", t.name),
                    ));
                }
            }
            Ok(())
        };
        scan_rows(w, &t, |w, _, row| {
            for &c in &cols {
                let col = &t.columns[c];
                if matches!(col.ty, DataType::Array(_)) {
                    if let Value::Array(arr) = &row[c] {
                        for item in arr.elements() {
                            check_one(item, &col.name, w)?;
                        }
                    }
                } else {
                    check_one(&row[c], &col.name, w)?;
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

pub fn alter_domain(w: &mut WriteView, env: Env, name: &ObjectName, action: &AlterDomainAction) -> Result<()> {
    let ut = env
        .shared
        .objects
        .resolve_type(&mut *w, env.private, env.search_path(), name)?
        .ok_or_else(|| sql_err_at("42704", format!("type \"{}\" does not exist", name.name.text), name.pos()))?;
    let UserType::Domain(dom_arc) = ut else {
        return Err(sql_err_at("42809", format!("\"{}\" is not a domain", name.name.text), name.pos()));
    };
    let mut def = (*dom_arc).clone();
    match action {
        AlterDomainAction::SetDefault(e, txt) => {
            check_default(w, env, e, &def.name, def.root_type, true, &def.schema)?;
            def.default = Some(txt.clone());
            catalog::save_domain(w, &def)?;
            refresh_types(w, env)
        }
        AlterDomainAction::DropDefault => {
            def.default = None;
            catalog::save_domain(w, &def)?;
            refresh_types(w, env)
        }
        AlterDomainAction::SetNotNull => {
            if !def.not_null {
                validate_domain_in_tables(w, env, &def, true, None)?;
                def.not_null = true;
                catalog::save_domain(w, &def)?;
                refresh_types(w, env)?;
            }
            Ok(())
        }
        AlterDomainAction::DropNotNull => {
            def.not_null = false;
            catalog::save_domain(w, &def)?;
            refresh_types(w, env)
        }
        AlterDomainAction::RenameTo(new_name) => rename_domain(w, env, &def, new_name),
        AlterDomainAction::RenameConstraint { old, new } => {
            let Some(pos) = def.checks.iter().position(|c| c.name == old.text) else {
                return Err(sql_err_at("42704", format!("constraint \"{}\" of domain \"{}\" does not exist", old.text, def.name), old.pos));
            };
            if def.checks.iter().any(|c| c.name == new.text) {
                return Err(sql_err_at("42710", format!("constraint \"{}\" for domain \"{}\" already exists", new.text, def.name), new.pos));
            }
            def.checks[pos].name = new.text.clone();
            catalog::save_domain(w, &def)?;
            refresh_types(w, env)
        }
        AlterDomainAction::DropConstraint { name: cname, if_exists, .. } => {
            let Some(pos) = def.checks.iter().position(|c| c.name == cname.text) else {
                if *if_exists {
                    return Ok(());
                }
                return Err(sql_err_at("42704", format!("constraint \"{}\" of domain \"{}\" does not exist", cname.text, def.name), cname.pos));
            };
            def.checks.remove(pos);
            catalog::save_domain(w, &def)?;
            refresh_types(w, env)
        }
        AlterDomainAction::ValidateConstraint(cname) => {
            let Some(pos) = def.checks.iter().position(|c| c.name == cname.text) else {
                return Err(sql_err_at("42704", format!("constraint \"{}\" of domain \"{}\" does not exist", cname.text, def.name), cname.pos));
            };
            if !def.checks[pos].validated {
                let chk = def.checks[pos].clone();
                validate_domain_in_tables(w, env, &def, false, Some(&chk))?;
                def.checks[pos].validated = true;
                catalog::save_domain(w, &def)?;
                refresh_types(w, env)?;
            }
            Ok(())
        }
        AlterDomainAction::AddConstraint { constraint, not_valid } => match &constraint.kind {
            DomainConstraintKind::Null => Ok(()),
            DomainConstraintKind::NotNull => {
                if *not_valid {
                    return Err(sql_err("0A000", "NOT VALID is not supported for domain NOT NULL constraints"));
                }
                if !def.not_null {
                    validate_domain_in_tables(w, env, &def, true, None)?;
                    def.not_null = true;
                    catalog::save_domain(w, &def)?;
                    refresh_types(w, env)?;
                }
                Ok(())
            }
            DomainConstraintKind::Check(_, expr_sql) => {
                let cname = match &constraint.name {
                    Some(n) => {
                        if def.checks.iter().any(|c| c.name == n.text) {
                            return Err(sql_err_at("42710", format!("constraint \"{}\" for domain \"{}\" already exists", n.text, def.name), n.pos));
                        }
                        n.text.clone()
                    }
                    None => {
                        let base = format!("{}_check", def.name);
                        let mut picked = base.clone();
                        let mut n = 1usize;
                        while def.checks.iter().any(|c| c.name == picked) {
                            picked = format!("{base}{n}");
                            n += 1;
                        }
                        picked
                    }
                };
                let eff_coll = domain::current()
                    .as_deref()
                    .map_or(Collation::default(), |dm| domain::effective_collation(dm, def.id).2);
                let lookup = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path());
                domain::bind_check_expr(Some(&lookup), &def, eff_coll, expr_sql, zone::Literals::Stored)?;
                let chk = DomainCheck { name: cname, expr: expr_sql.clone(), validated: !not_valid, comment: None };
                if !not_valid {
                    validate_domain_in_tables(w, env, &def, false, Some(&chk))?;
                }
                def.checks.push(chk);
                catalog::save_domain(w, &def)?;
                refresh_types(w, env)
            }
        },
    }
}

pub fn drop_domain(w: &mut WriteView, env: Env, names: &[ObjectName], if_exists: bool, cascade: bool) -> Result<()> {
    for n in names {
        let resolved = match env.shared.objects.resolve_type(&mut *w, env.private, env.search_path(), n) {
            Ok(r) => r,
            Err(Error::Sql(e)) if e.code == "3F000" && if_exists => continue,
            Err(e) => return Err(e),
        };
        let Some(ut) = resolved else {
            if if_exists {
                continue;
            }
            return Err(sql_err_at("42704", format!("type \"{}\" does not exist", n.name.text), n.pos()));
        };
        let UserType::Domain(_) = ut else {
            return Err(sql_err_at("42809", format!("\"{}\" is not a domain", n.name.text), n.pos()));
        };
        drop_user_type(w, env, ut, n.pos(), cascade, "DROP DOMAIN")?;
    }
    Ok(())
}

pub fn drop_type(w: &mut WriteView, env: Env, names: &[ObjectName], if_exists: bool, cascade: bool) -> Result<()> {
    for n in names {
        let resolved = match env.shared.objects.resolve_type(&mut *w, env.private, env.search_path(), n) {
            Ok(r) => r,
            Err(Error::Sql(e)) if e.code == "3F000" && if_exists => continue,
            Err(e) => return Err(e),
        };
        let Some(ut) = resolved else {
            if if_exists {
                continue;
            }
            return Err(sql_err_at("42704", format!("type \"{}\" does not exist", n.name.text), n.pos()));
        };
        drop_user_type(w, env, ut, n.pos(), cascade, "DROP TYPE")?;
    }
    Ok(())
}

fn drop_user_type(w: &mut WriteView, env: Env, ut: UserType, pos: usize, cascade: bool, cmd: &str) -> Result<()> {
    let id = ut.id();
    let t_schema = ut.schema().to_string();
    let t_name = ut.name().to_string();
    let matches_col = |c: &Column| raw_user_type_id_of(c.ty) == Some(id);
    let uses_expr = |e: &Expr| expr_uses_type(e, &t_schema, &t_name);
    let (_, all_domains) = catalog::load_all_types(&mut *w)?;
    let dep_domains: Vec<DomainDef> = all_domains
        .into_iter()
        .filter(|d| {
            d.id != id
                && (raw_user_type_id_of(d.base_type) == Some(id)
                    || d.default.as_deref().is_some_and(|s| parse_expr(s).is_ok_and(|e| uses_expr(&e)))
                    || d.checks.iter().any(|c| parse_expr(&c.expr).is_ok_and(|e| uses_expr(&e))))
        })
        .collect();
    let dep_views: Vec<_> = catalog::load_all_views(&mut *w)?
        .into_iter()
        .filter(|v| {
            v.columns.iter().any(|c| raw_user_type_id_of(c.data_type) == Some(id))
                || select_uses_type(&v.query, &t_schema, &t_name)
        })
        .collect();
    let tables = catalog::load_all(w)?;
    let table_depends = tables.iter().any(|t| {
        t.columns.iter().any(|c| matches_col(c) || c.default.as_ref().is_some_and(|(e, _)| uses_expr(e)))
            || t.checks.iter().any(|c| uses_expr(&c.expr))
            || t.triggers.iter().any(|tr| tr.when.as_ref().is_some_and(|(e, _)| uses_expr(e)))
            || t.indexes.iter().any(|ix| ix.exprs().any(|e| uses_expr(&e.expr)))
    });
    let when_uses = |tr: &catalog::Trigger| tr.when.as_ref().is_some_and(|(e, _)| uses_expr(e));
    let view_triggers = catalog::load_all_views(&mut *w)?.iter().any(|v| v.triggers.iter().any(when_uses));
    let dep_funcs: Vec<_> = catalog::load_all_functions(&mut *w)?
        .into_iter()
        .filter(|f| {
            f.params.iter().any(|p| raw_user_type_id_of(p.ty) == Some(id))
                || matches!(f.return_type, ReturnType::Value(ty) if raw_user_type_id_of(ty) == Some(id))
                || f.outs.iter().any(|(_, ty)| raw_user_type_id_of(*ty) == Some(id))
        })
        .collect();
    if (!dep_domains.is_empty() || !dep_views.is_empty() || table_depends || view_triggers || !dep_funcs.is_empty()) && !cascade {
        let what = match ut {
            UserType::Enum(_) => "type",
            UserType::Domain(_) => "domain",
        };
        let msg = format!("cannot drop {what} {} because other objects depend on it", ut.display_name());
        return Err(sql_err_at("2BP01", msg, pos).with_hint(CASCADE_HINT));
    }
    for d in dep_domains {
        if let Some(still) = catalog::load_type(&mut *w, &d.schema, &d.name)? {
            drop_user_type(w, env, still, pos, true, cmd)?;
        }
    }
    for f in dep_funcs {
        let exists = catalog::load_functions(&mut *w, &f.schema, f.name())?
            .into_iter()
            .find(|x| x.types().eq(f.types()));
        if let Some(f) = exists {
            routine::drop_dependents(w, env, &f, true)?;
            catalog::drop_function(w, &f)?;
        }
    }
    for v in dep_views {
        if catalog::load_view(&mut *w, &v.schema, &v.name)?.is_some() {
            let obj = ObjectName::qualified(Name { text: v.schema, pos }, Name { text: v.name, pos });
            view::drop_views(w, env, &[obj], true, true, v.materialized)?;
        }
    }
    for m in tables.iter().filter(|t| t.materialized.is_some() && t.columns.iter().any(matches_col)) {
        if catalog::load_view(&mut *w, &m.schema, &m.name)?.is_some() {
            let obj = ObjectName::qualified(Name { text: m.schema.clone(), pos }, Name { text: m.name.clone(), pos });
            view::drop_views(w, env, &[obj], true, true, true)?;
        }
    }
    for (ts, tname) in tables.into_iter().map(|t| (t.schema, t.name)) {
        let Some(mut t) = catalog::load(&mut *w, &ts, &tname)? else { continue };
        let touches = t.columns.iter().any(|c| matches_col(c) || c.default.as_ref().is_some_and(|(e, _)| uses_expr(e)))
            || t.indexes.iter().any(|ix| ix.exprs().any(|e| uses_expr(&e.expr)))
            || t.checks.iter().any(|c| uses_expr(&c.expr))
            || t.triggers.iter().any(|tr| tr.when.as_ref().is_some_and(|(e, _)| uses_expr(e)));
        if !touches {
            continue;
        }
        env.check_unused(w, &t.schema, &t.name, cmd)?;
        rowlock::table(t.id, &t.name)?;
        let mut changed = false;
        for c in (0..t.columns.len()).rev() {
            let Some(col) = t.columns.get(c) else { continue };
            let in_expr = col.default.as_ref().is_some_and(|(e, _)| uses_expr(e));
            if matches_col(col) || (col.generated && in_expr) {
                let col_name = t.columns[c].name.clone();
                view::before_drop(w, env, &t.schema, &t.name, Some(&col_name), true, &[])?;
                drop_column(w, env, &mut t, c, true)?;
                changed = true;
            } else if in_expr {
                t.columns[c].default = None;
                changed = true;
            }
        }
        let drop_ix: Vec<usize> = t
            .indexes
            .iter()
            .enumerate()
            .filter(|(_, ix)| ix.exprs().any(|e| uses_expr(&e.expr)))
            .map(|(i, _)| i)
            .collect();
        for i in drop_ix.into_iter().rev() {
            let ix = t.indexes.remove(i);
            destroy_index(w, &t.schema, &ix)?;
            changed = true;
        }
        let checks_before = t.checks.len();
        t.checks.retain(|c| !uses_expr(&c.expr));
        if t.checks.len() != checks_before {
            changed = true;
        }
        let triggers_before = t.triggers.len();
        t.triggers.retain(|tr| !tr.when.as_ref().is_some_and(|(e, _)| uses_expr(e)));
        if t.triggers.len() != triggers_before {
            changed = true;
        }
        if changed {
            catalog::save_table(w, &t)?;
        }
    }
    for mut v in catalog::load_all_views(&mut *w)? {
        let before = v.triggers.len();
        if v.triggers.iter().any(when_uses) {
            env.check_unused(w, &v.schema, &v.name, cmd)?;
            v.triggers.retain(|tr| !when_uses(tr));
            if v.triggers.len() != before {
                catalog::save_view(w, &v)?;
            }
        }
    }
    match ut {
        UserType::Enum(def) => catalog::drop_enum(w, &def)?,
        UserType::Domain(def) => catalog::drop_domain(w, &def)?,
    }
    refresh_types(w, env)
}

fn type_name_matches(ty: &TypeName, schema: &str, name: &str) -> bool {
    matches!(ty, TypeName::Custom { name: n, .. } if n.name.text == name && n.schema_str().is_none_or(|s| s == schema))
}

fn rewrite_type_in_sql(text: &str, e: &Expr, old_schema: &str, old_name: &str, new_schema: &str, new_name: &str) -> Result<Option<(Expr, String)>> {
    if !expr_uses_type(e, old_schema, old_name) {
        return Ok(None);
    }
    let tokens = super::lexer::tokenize(text)?;
    let mut spans = Vec::new();
    collect_type_spans(e, old_schema, old_name, &mut spans);
    if spans.is_empty() {
        return Ok(None);
    }
    spans.sort_unstable();
    spans.dedup();
    let replacement = format!("{}.{}", super::parser::quote_ident(new_schema), super::parser::quote_ident(new_name));
    let mut out = text.to_string();
    let mut changed = false;
    for pos in spans.into_iter().rev() {
        let Some(i) = tokens.iter().position(|t| t.pos == pos) else { continue };
        let end = match (tokens.get(i + 1), tokens.get(i + 2)) {
            (Some(dot), Some(second))
                if matches!(dot.tok, super::lexer::Tok::Op("."))
                    && matches!(second.tok, super::lexer::Tok::Word(_) | super::lexer::Tok::Quoted(_)) =>
            {
                second.end
            }
            _ => tokens[i].end,
        };
        if end <= out.len() && pos <= end {
            out.replace_range(pos..end, &replacement);
            changed = true;
        }
    }
    if !changed {
        return Ok(None);
    }
    Ok(Some((parse_expr(&out)?, out)))
}

fn rename_type_in_tables(w: &mut WriteView, old_schema: &str, old_name: &str, new_schema: &str, new_name: &str) -> Result<()> {
    for mut t in catalog::load_all_unbound(w)? {
        let mut changed = false;
        for c in &mut t.columns {
            if let Some((e, txt)) = &c.default
                && let Some(new_def) = rewrite_type_in_sql(txt, e, old_schema, old_name, new_schema, new_name)?
            {
                c.default = Some(new_def);
                changed = true;
            }
        }
        for c in &mut t.checks {
            if let Some((ne, nt)) = rewrite_type_in_sql(&c.text, &c.expr, old_schema, old_name, new_schema, new_name)? {
                c.expr = ne;
                c.text = nt;
                changed = true;
            }
        }
        for tr in &mut t.triggers {
            if let Some((e, txt)) = &tr.when
                && let Some(new_when) = rewrite_type_in_sql(txt, e, old_schema, old_name, new_schema, new_name)?
            {
                tr.when = Some(new_when);
                changed = true;
            }
        }
        for ix in &mut t.indexes {
            for p in &mut ix.parts {
                if let Part::Expr(ie) = p
                    && let Some((ne, nt)) = rewrite_type_in_sql(&ie.text, &ie.expr, old_schema, old_name, new_schema, new_name)?
                {
                    ie.expr = ne;
                    ie.text = nt;
                    changed = true;
                }
            }
            if let Some(ie) = &mut ix.predicate
                && let Some((ne, nt)) = rewrite_type_in_sql(&ie.text, &ie.expr, old_schema, old_name, new_schema, new_name)?
            {
                ie.expr = ne;
                ie.text = nt;
                changed = true;
            }
        }
        if changed {
            catalog::save_table(w, &t)?;
        }
    }
    for mut v in catalog::load_all_views(&mut *w)? {
        let mut changed = false;
        for tr in &mut v.triggers {
            if let Some((e, txt)) = &tr.when
                && let Some(new_when) = rewrite_type_in_sql(txt, e, old_schema, old_name, new_schema, new_name)?
            {
                tr.when = Some(new_when);
                changed = true;
            }
        }
        if changed {
            catalog::save_view(w, &v)?;
        }
    }
    let (_, all_domains) = catalog::load_all_types(&mut *w)?;
    for mut d in all_domains {
        let mut changed = false;
        if let Some(txt) = &d.default
            && let Ok(e) = parse_expr(txt)
            && let Some((_, nt)) = rewrite_type_in_sql(txt, &e, old_schema, old_name, new_schema, new_name)?
        {
            d.default = Some(nt);
            changed = true;
        }
        for chk in &mut d.checks {
            if let Ok(e) = parse_expr(&chk.expr)
                && let Some((_, nt)) = rewrite_type_in_sql(&chk.expr, &e, old_schema, old_name, new_schema, new_name)?
            {
                chk.expr = nt;
                changed = true;
            }
        }
        if changed {
            catalog::save_domain(w, &d)?;
        }
    }
    Ok(())
}

fn collect_type_spans(e: &Expr, schema: &str, name: &str, out: &mut Vec<usize>) {
    match e {
        Expr::Cast { expr, to, .. } => {
            if let TypeName::Custom { name: n, .. } = to
                && n.name.text == name
                && n.schema_str().is_none_or(|s| s == schema)
            {
                out.push(n.pos());
            }
            collect_type_spans(expr, schema, name, out);
        }
        Expr::String(_) | Expr::Number(_) | Expr::Boolean(_) | Expr::Null | Expr::Param(_) | Expr::Column { .. } => {}
        Expr::And(l) | Expr::Or(l) | Expr::Array(l, _) | Expr::Row(l, _) => l.iter().for_each(|x| collect_type_spans(x, schema, name, out)),
        Expr::Not(x)
        | Expr::Neg(x, _)
        | Expr::Plus(x, _)
        | Expr::IsNull { expr: x, .. }
        | Expr::IsBool { expr: x, .. }
        | Expr::IsUnknown { expr: x, .. }
        | Expr::Named(_, x)
        | Expr::Collate { expr: x, .. } => collect_type_spans(x, schema, name, out),
        Expr::Binary { left, right, .. } | Expr::Distinct { left, right, .. } => {
            collect_type_spans(left, schema, name, out);
            collect_type_spans(right, schema, name, out);
        }
        Expr::SimilarTo { expr, pattern, escape, .. } | Expr::Like { expr, pattern, escape, .. } => {
            collect_type_spans(expr, schema, name, out);
            collect_type_spans(pattern, schema, name, out);
            if let Some(x) = escape {
                collect_type_spans(x, schema, name, out);
            }
        }
        Expr::In { expr, list, .. } => {
            collect_type_spans(expr, schema, name, out);
            list.iter().for_each(|x| collect_type_spans(x, schema, name, out));
        }
        Expr::Between { expr, low, high, .. } => {
            collect_type_spans(expr, schema, name, out);
            collect_type_spans(low, schema, name, out);
            collect_type_spans(high, schema, name, out);
        }
        Expr::Subscript { expr, subs, .. } => {
            collect_type_spans(expr, schema, name, out);
            for s in subs {
                match s {
                    Subscript::Index(x) => collect_type_spans(x, schema, name, out),
                    Subscript::Slice(l, u) => l.iter().chain(u).for_each(|x| collect_type_spans(x, schema, name, out)),
                }
            }
        }
        Expr::Case { operand, whens, otherwise, .. } => {
            operand.iter().chain(otherwise).for_each(|x| collect_type_spans(x, schema, name, out));
            whens.iter().for_each(|(w, t)| {
                collect_type_spans(w, schema, name, out);
                collect_type_spans(t, schema, name, out);
            });
        }
        Expr::Scalar(s, _) | Expr::ArraySelect(s, _) | Expr::Exists(s) => collect_type_spans_select(s, schema, name, out),
        Expr::Quantified { expr, select, .. } => {
            collect_type_spans(expr, schema, name, out);
            collect_type_spans_select(select, schema, name, out);
        }
        Expr::QuantifiedArray { expr, array, .. } => {
            collect_type_spans(expr, schema, name, out);
            collect_type_spans(array, schema, name, out);
        }
        Expr::Window { call, over, .. } => {
            collect_type_spans(call, schema, name, out);
            over.partition.iter().chain(over.order.iter().map(|o| &o.expr)).for_each(|x| collect_type_spans(x, schema, name, out));
        }
        Expr::Call { args, agg, .. } => {
            args.iter().for_each(|x| collect_type_spans(x, schema, name, out));
            if let Some(a) = agg {
                a.order.iter().for_each(|o| collect_type_spans(&o.expr, schema, name, out));
                if let Some(x) = &a.filter {
                    collect_type_spans(x, schema, name, out);
                }
            }
        }
    }
}

fn collect_type_spans_select(s: &Select, schema: &str, name: &str, out: &mut Vec<usize>) {
    s.with.iter().for_each(|w| collect_type_spans_select(&w.select, schema, name, out));
    if let Some(op) = &s.set {
        op.inputs.iter().for_each(|i| collect_type_spans_select(i, schema, name, out));
    }
    for it in &s.items {
        if let SelectItem::Expr { expr, .. } = it {
            collect_type_spans(expr, schema, name, out);
        }
    }
    if let Some(f) = &s.from {
        collect_type_spans_from(f, schema, name, out);
    }
    if let Some(e) = &s.filter {
        collect_type_spans(e, schema, name, out);
    }
    s.group.iter().chain(&s.order).chain(&s.distinct_on).for_each(|o| collect_type_spans(&o.expr, schema, name, out));
    if let Some(e) = &s.having {
        collect_type_spans(e, schema, name, out);
    }
    s.windows.iter().for_each(|(_, o)| o.partition.iter().chain(o.order.iter().map(|x| &x.expr)).for_each(|e| collect_type_spans(e, schema, name, out)));
}

fn collect_type_spans_from(f: &From, schema: &str, name: &str, out: &mut Vec<usize>) {
    match f {
        From::Table(_) => {}
        From::Select { select, .. } => collect_type_spans_select(select, schema, name, out),
        From::Join { left, right, on, .. } => {
            collect_type_spans_from(left, schema, name, out);
            collect_type_spans_from(right, schema, name, out);
            if let JoinOn::On(e) = on {
                collect_type_spans(e, schema, name, out);
            }
        }
        From::Function(f) => f.args.iter().for_each(|e| collect_type_spans(e, schema, name, out)),
    }
}

fn expr_uses_type(e: &Expr, schema: &str, name: &str) -> bool {
    match e {
        Expr::Cast { expr, to, .. } => type_name_matches(to, schema, name) || expr_uses_type(expr, schema, name),
        Expr::String(_) | Expr::Number(_) | Expr::Boolean(_) | Expr::Null | Expr::Param(_) | Expr::Column { .. } => false,
        Expr::And(l) | Expr::Or(l) | Expr::Array(l, _) | Expr::Row(l, _) => l.iter().any(|x| expr_uses_type(x, schema, name)),
        Expr::Not(x)
        | Expr::Neg(x, _)
        | Expr::Plus(x, _)
        | Expr::IsNull { expr: x, .. }
        | Expr::IsBool { expr: x, .. }
        | Expr::IsUnknown { expr: x, .. }
        | Expr::Named(_, x)
        | Expr::Collate { expr: x, .. } => expr_uses_type(x, schema, name),
        Expr::Binary { left, right, .. } | Expr::Distinct { left, right, .. } => {
            expr_uses_type(left, schema, name) || expr_uses_type(right, schema, name)
        }
        Expr::SimilarTo { expr, pattern, escape, .. } | Expr::Like { expr, pattern, escape, .. } => {
            expr_uses_type(expr, schema, name)
                || expr_uses_type(pattern, schema, name)
                || escape.as_ref().is_some_and(|x| expr_uses_type(x, schema, name))
        }
        Expr::In { expr, list, .. } => expr_uses_type(expr, schema, name) || list.iter().any(|x| expr_uses_type(x, schema, name)),
        Expr::Between { expr, low, high, .. } => {
            expr_uses_type(expr, schema, name) || expr_uses_type(low, schema, name) || expr_uses_type(high, schema, name)
        }
        Expr::Subscript { expr, subs, .. } => {
            expr_uses_type(expr, schema, name)
                || subs.iter().any(|s| match s {
                    Subscript::Index(x) => expr_uses_type(x, schema, name),
                    Subscript::Slice(l, u) => l.iter().chain(u).any(|x| expr_uses_type(x, schema, name)),
                })
        }
        Expr::Case { operand, whens, otherwise, .. } => {
            operand.iter().chain(otherwise).any(|x| expr_uses_type(x, schema, name))
                || whens.iter().any(|(w, t)| expr_uses_type(w, schema, name) || expr_uses_type(t, schema, name))
        }
        Expr::Scalar(s, _) | Expr::ArraySelect(s, _) | Expr::Exists(s) => select_uses_type(s, schema, name),
        Expr::Quantified { expr, select, .. } => expr_uses_type(expr, schema, name) || select_uses_type(select, schema, name),
        Expr::QuantifiedArray { expr, array, .. } => expr_uses_type(expr, schema, name) || expr_uses_type(array, schema, name),
        Expr::Window { call, over, .. } => {
            expr_uses_type(call, schema, name)
                || over.partition.iter().chain(over.order.iter().map(|o| &o.expr)).any(|x| expr_uses_type(x, schema, name))
        }
        Expr::Call { args, agg, .. } => {
            args.iter().any(|x| expr_uses_type(x, schema, name))
                || agg.as_ref().is_some_and(|a| {
                    a.order.iter().any(|o| expr_uses_type(&o.expr, schema, name))
                        || a.filter.as_ref().is_some_and(|x| expr_uses_type(x, schema, name))
                })
        }
    }
}

fn from_uses_type(f: &From, schema: &str, name: &str) -> bool {
    match f {
        From::Table(_) => false,
        From::Select { select, .. } => select_uses_type(select, schema, name),
        From::Join { left, right, on, .. } => {
            from_uses_type(left, schema, name)
                || from_uses_type(right, schema, name)
                || matches!(on, JoinOn::On(e) if expr_uses_type(e, schema, name))
        }
        From::Function(f) => f.args.iter().any(|e| expr_uses_type(e, schema, name)),
    }
}

fn select_uses_type(s: &Select, schema: &str, name: &str) -> bool {
    s.with.iter().any(|w| select_uses_type(&w.select, schema, name))
        || s.set.as_ref().is_some_and(|op| op.inputs.iter().any(|i| select_uses_type(i, schema, name)))
        || s.items.iter().any(|it| matches!(it, SelectItem::Expr { expr, .. } if expr_uses_type(expr, schema, name)))
        || s.from.as_ref().is_some_and(|f| from_uses_type(f, schema, name))
        || s.filter.as_ref().is_some_and(|e| expr_uses_type(e, schema, name))
        || s.group.iter().chain(&s.order).chain(&s.distinct_on).any(|o| expr_uses_type(&o.expr, schema, name))
        || s.having.as_ref().is_some_and(|e| expr_uses_type(e, schema, name))
        || s.windows.iter().any(|(_, o)| o.partition.iter().chain(o.order.iter().map(|x| &x.expr)).any(|e| expr_uses_type(e, schema, name)))
}
