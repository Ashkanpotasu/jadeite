//! Zmiany schematu: CREATE, ALTER i DROP dla tabel, indeksów i sekwencji.
//!
//! ALTER TABLE zmienia sam opis tabeli, gdy się da (nazwy, DEFAULT, nowa kolumna bez wartości,
//! dłuższy VARCHAR). Pozostałe zmiany przepisują tabelę do nowych drzew ([`rebuild`]).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::base_type::{self, BaseKind};
use super::tsobject;
use super::ast::*;
use super::catalog::{self, CatalogCollations, Check, Column, ForeignKey, Index, IndexExpr, Part, Table, UserType, View};
use super::collation::{self, Collation, CollationDef, Provider};
use super::composite::{self, Attribute, CompositeDef};
use super::domain::{self, DomainCheck, DomainDef};
use super::enum_type::{self, EnumDef, EnumLabel};
use super::extension;
use super::geo::GeoKind;
use super::geofn;
use super::exec::{self, Checks, Moment, ColumnInfo, Env, add_index_entry, bind_checks, bind_generated, checked_entries, checked_key, default_expr, index_key_text, key_text, set_detail};
use super::plan::output_name;
use super::range::RangeKind;
use super::range_type::RangeDef;
use super::routine::{self, Dependent, InUse};
use super::expr::{Binder, Bound, ScopeTable, TableRow, Session, eval};
use super::names::{self, Kind, Moves};
use super::privileges::{self, Object};
use super::roles;
use super::foreign::{key_of, unique_key_of, missing_parent, parent_exists};
use super::trigger::{self, Event, Transitions};
use super::parser::{parse_expr, rename_in_expr};
use super::types::{DataType, Value};
use super::codec::{decode_row, encode_row, index_prefix};
use super::gin::{self, Ops};
use super::gist;
use super::hnsw;
use super::inherit;
use super::like;
use super::operator;
use super::temp;
use super::view;
use super::zone::{self, Dependence};
use crate::btree::{self, BTree, Root, Source};
use crate::error::{Error, Result, sql_err, sql_err_at, unknown_type};
use crate::page::{PageId, put_u64};
use crate::pager::{PageRead, PageWrite, WriteView, freelist_pages};
use crate::rowlock;

pub(crate) mod concurrent;
mod inheritance;
pub mod partitions;
pub mod ranges;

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

/// Sprawdza, czy schemat docelowy istnieje, nie jest zastrzeżony i czy rola może w nim tworzyć.
pub(super) fn require_existing_schema(w: &mut WriteView, env: Env, name: &Name) -> Result<String> {
    if name.text == temp::ALIAS || temp::is_temp_schema(&name.text) {
        return Err(sql_err_at("0A000", "cannot move objects into or out of temporary schemas", name.pos));
    }
    if name.text == "pg_catalog" {
        return Err(sql_err_at("42501", "permission denied to create objects in schema \"pg_catalog\"", name.pos).with_detail("System catalog modifications are currently disallowed."));
    }
    check_user_schema(name)?;
    if !env.shared.objects.schema_exists(&mut *w, env.private, &name.text)? {
        return Err(sql_err_at("3F000", format!("schema \"{}\" does not exist", name.text), name.pos));
    }
    env.shared.objects.may_create(&mut *w, env.private, &name.text)?;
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

/// `CREATE SCHEMA [IF NOT EXISTS] [nazwa] [AUTHORIZATION rola]`.
pub fn create_schema(w: &mut WriteView, env: Env, name: Option<&Name>, if_not_exists: bool, owner: Option<&RoleSpec>) -> Result<()> {
    let roles = env.shared.objects.roles(w, env.private)?;
    let me = roles::acting().current;
    let owner = match owner {
        Some(o) => privileges::change::new_owner(w, env, "AUTHORIZATION", o)?.ok_or(o),
        None => Ok(me),
    };
    let name = match (name, &owner) {
        (Some(n), _) => n.clone(),
        (None, Ok(id)) => Name { text: roles.name_of(*id)?.to_string(), pos: 0 },
        (None, Err(RoleSpec::Name(n))) => n.clone(),
        (None, Err(_)) => return Err(sql_err("42601", "CREATE SCHEMA requires a name")),
    };
    let owner = owner.unwrap_or(me);
    if owner != me {
        privileges::change::check_set_role(&roles, owner)?;
    }
    if name.text != "information_schema" {
        check_user_schema(&name)?;
    }
    if name.text == "information_schema" || env.shared.objects.schema_exists(&mut *w, env.private, &name.text)? {
        if if_not_exists {
            return Ok(());
        }
        return Err(sql_err_at("42P06", format!("schema \"{}\" already exists", name.text), name.pos));
    }
    catalog::create_schema(w, &name.text)?;
    privileges::created_for(w, &catalog::schema_key(&name.text), owner)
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
        let operators: Vec<_> = operator::load(&mut *w)?.into_iter().filter(|o| o.schema == *s).collect();
        let texts = tsobject::load(&mut *w)?.in_schema(s);
        let mut types = catalog::load_types_in(&mut *w, s)?;
        // wielozakres może leżeć w innym schemacie niż jego zakres
        let apart = |r: &RangeDef| r.schema != *s && r.multi_schema == *s;
        types.ranges.extend(catalog::load_all_types(&mut *w)?.ranges.into_iter().filter(apart));
        let extensions = extension::in_schema(&mut *w, s)?;
        let empty = views.is_empty()
            && extensions.is_empty()
            && tables.is_empty()
            && sequences.is_empty()
            && functions.is_empty()
            && collations.is_empty()
            && operators.is_empty()
            && texts.is_empty()
            && types.len() == 0;
        if !empty && !cascade {
            let mut details: Vec<_> = extensions.iter().map(|e| format!("extension {} depends on schema {s}", e.name)).collect();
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
            for f in functions.iter().filter(|f| f.extension().is_none()) {
                details.push(format!("function {} depends on schema {s}", f.display_signature()));
            }
            for c in &collations {
                details.push(format!("collation {} depends on schema {s}", catalog::display_object(s, &c.name)));
            }
            let part = |kind, oid| extensions.iter().any(|e| e.owns(kind, oid));
            for o in operators.iter().filter(|o| !part(extension::Member::Operator, o.oid)) {
                details.push(format!("operator {} depends on schema {s}", o.signature()));
            }
            details.extend(texts.iter().filter(|o| !part(extension::Member::Dictionary, o.oid())).map(|o| format!("{} depends on schema {s}", o.shown())));
            let composites = types.composites.iter().filter(|c| !part(extension::Member::Type, c.oid)).map(|c| &c.name);
            for name in types.enums.iter().map(|e| &e.name).chain(composites) {
                details.push(format!("type {} depends on schema {s}", catalog::display_object(s, name)));
            }
            for r in types.ranges.iter() {
                details.push(format!("type {} depends on schema {s}", r.display_name(r.schema != *s)));
            }
            for d in &types.domains {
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
    extension::drop_in_schema(w, env, s)?;
    let views = catalog::load_views_in(&mut *w, s)?;
    let tables = catalog::load_tables_in(&mut *w, s)?;
    let sequences = catalog::load_sequences_in(&mut *w, s)?;
    let functions = catalog::load_functions_in(&mut *w, s)?;
    let collations = catalog::load_collations_in(&mut *w, s)?;
    let catalog::Types { enums, domains, composites, mut ranges, .. } = catalog::load_types_in(&mut *w, s)?;
    ranges.extend(catalog::load_all_types(&mut *w)?.ranges.into_iter().filter(|r| r.schema != s && r.multi_schema == s));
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
    let keys: Vec<_> = operator::load(&mut *w)?.into_iter().filter(|o| o.schema == s).map(|o| o.key()).collect();
    for k in keys {
        // poprzedni mógł pociągnąć ten za sobą
        if let Some(o) = operator::load(&mut *w)?.into_iter().find(|o| o.key() == k) {
            operator::drop_with_dependents(w, env, &o, true)?;
        }
    }
    for o in tsobject::load(&mut *w)?.in_schema(s) {
        if catalog::has_key(&mut *w, &o.key())? {
            tsobject::drop_with_dependents(w, env, &o, true)?;
        }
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
    let domains = domains.into_iter().map(|d| UserType::Domain(Arc::new(d)));
    let ranges = ranges.into_iter().map(|r| UserType::Range(Arc::new(r)));
    let types = domains.chain(ranges).chain(composites.into_iter().map(|c| UserType::Composite(Arc::new(c)))).chain(enums.into_iter().map(|e| UserType::Enum(Arc::new(e))));
    let type_names = users_first(w, types.collect())?
        .into_iter()
        .map(|t| ObjectName::qualified(Name { text: t.schema().to_string(), pos }, Name { text: t.name().to_string(), pos }))
        .collect::<Vec<_>>();
    if !type_names.is_empty() {
        drop_type(w, env, &type_names, true, true)?;
    }
    Ok(())
}

/// Kolejność usuwania typów: najpierw te, które używają innych. Odwrotnie typ złożony traciłby po kolei atrybuty, a na to może nie pozwolić
/// zapisane wyrażenie, choć i tak zaraz znika.
pub(super) fn users_first(w: &mut WriteView, mut list: Vec<UserType>) -> Result<Vec<UserType>> {
    let all = catalog::load_all_types(&mut *w)?;
    let mut uses: HashMap<u32, Vec<u32>> = HashMap::new();
    for d in &all.domains {
        uses.insert(d.id, raw_user_type_id_of(d.base_type).into_iter().collect());
    }
    for c in &all.composites {
        uses.insert(c.id, c.attributes.iter().filter_map(|a| raw_user_type_id_of(a.ty)).collect());
    }
    for r in &all.ranges {
        uses.insert(r.id, raw_user_type_id_of(r.subtype).into_iter().collect());
    }
    // zagnieżdżenie typów ma limit, więc rekurencja jest płytka
    fn depth(uses: &HashMap<u32, Vec<u32>>, id: u32) -> usize {
        uses.get(&id).map_or(0, |l| l.iter().map(|&u| depth(uses, u) + 1).max().unwrap_or(0))
    }
    list.sort_by_cached_key(|t| std::cmp::Reverse(depth(&uses, t.id())));
    Ok(list)
}

/// Nazwy typów geometrycznych bez schematu znaczą typ użytkownika tylko w bazach sprzed 0.15.0, które już taki typ mają (`TypeName::geometric`).
/// Nowy zmieniłby znaczenie nazwy we wszystkim, co zapisano wcześniej (CHECK, DEFAULT, treści funkcji).
pub(super) fn may_name_type(name: &str, pos: usize) -> Result<()> {
    if GeoKind::from_name(name).is_none() {
        return Ok(());
    }
    let msg = format!("a user-defined type named \"{name}\" is not supported");
    Err(sql_err_at("0A000", msg, pos).with_detail("This is the name of a built-in geometric type."))
}

/// Przenosi albo przemianowuje typ użytkownika razem z jego nazwą w zapisanych wyrażeniach.
fn move_type(w: &mut WriteView, ut: &UserType, schema: &str, name: &str) -> Result<()> {
    may_name_type(name, 0)?;
    names::moved(w, &Moves::one(Kind::Type, [ut.schema(), ut.name()], [schema, name]))?;
    // czytany jeszcze raz, bo `moved` mogło poprawić wyrażenia samej domeny
    match catalog::load_type(&mut *w, ut.schema(), ut.name())? {
        Some(UserType::Enum(def)) => catalog::move_enum(w, &def, schema, name).map(drop),
        Some(UserType::Domain(def)) => catalog::move_domain(w, &def, schema, name).map(drop),
        Some(UserType::Composite(def)) => {
            let mut functions = catalog::load_all_functions(&mut *w)?;
            catalog::move_composite(w, &def, schema, name)?;
            for f in &mut functions {
                if f.row_of.as_ref().is_some_and(|(s, n)| *s == def.schema && *n == def.name) {
                    f.row_of = Some((schema.to_string(), name.to_string()));
                    catalog::save_function(w, f)?;
                }
            }
            Ok(())
        }
        Some(UserType::Base(def)) if name == def.kind.name() => catalog::move_base(w, &def, schema),
        Some(UserType::Range(_) | UserType::Multirange(_) | UserType::Base(_)) | None => Err(sql_err("XX000", "type disappeared")),
    }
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
    // sprawdzenie czyta tabelę razem z funkcjami z jej indeksów, więc musi być przed przeniesieniem czegokolwiek
    for t in catalog::load_all_unbound(&mut *w)?.iter().filter(|t| t.schema == *old_s) {
        env.check_unused(w, old_s, &t.name, "ALTER SCHEMA RENAME")?;
        rowlock::table(t.id, &t.name)?;
    }
    // Najpierw przepisz teksty i zależności widoków (gdy obiekty wciąż leżą pod starą nazwą schematu)
    view::before_schema_rename(w, env, old_s, new_s)?;
    view::references_renamed(w, old_s, new_s)?;
    names::moved(w, &Moves { schema: Some((old_s.clone(), new_s.clone())), objects: Vec::new() })?;
    catalog::copy_schema(w, old_s, new_s)?;
    // Opisy wskazują na siebie nawzajem (sortowania, typy, wiersze tabel), więc wszystkie trzeba przeczytać, zanim ruszy się pierwszy
    let catalog::Types { enums, domains, composites, ranges, bases, .. } = catalog::load_all_types(&mut *w)?;
    let functions = catalog::load_all_functions(&mut *w)?;
    let views = catalog::load_all_views(&mut *w)?;
    let tables = catalog::load_all_unbound(&mut *w)?;
    // Przenieś sekwencje
    for seq in catalog::load_sequences_in(&mut *w, old_s)? {
        catalog::move_sequence(w, &seq, new_s, &seq.name)?;
    }
    // Przenieś sortowania
    let to_new = |schema: &str, _: &str| (schema == old_s).then(|| new_s.clone());
    for mut c in catalog::load_collations_in(&mut *w, old_s)? {
        catalog::drop_collation(w, old_s, &c.name)?;
        c.schema = new_s.clone();
        catalog::save_collation(w, &c)?;
    }
    // Przenieś typy użytkownika (ENUM i DOMAIN)
    for ty in enums.iter().filter(|e| e.schema == *old_s) {
        catalog::move_enum(w, ty, new_s, &ty.name)?;
    }
    for mut d in domains {
        let moved = move_collation(&mut d.collation_schema, d.collation_name.as_deref(), &to_new);
        if d.schema == *old_s {
            catalog::move_domain(w, &d, new_s, &d.name)?;
        } else if moved {
            catalog::save_domain(w, &d)?;
        }
    }
    for mut c in composites {
        let moved = move_attribute_collations(&mut c, &to_new);
        if c.schema == *old_s {
            catalog::move_composite(w, &c, new_s, &c.name)?;
        } else if moved {
            catalog::save_composite(w, &c)?;
        }
    }
    for r in ranges {
        let mut new = r.clone();
        move_collation(&mut new.collation_schema, new.collation_name.as_deref(), &to_new);
        for schema in [&mut new.schema, &mut new.multi_schema] {
            if schema == old_s {
                *schema = new_s.clone();
            }
        }
        if (&new.schema, &new.multi_schema, &new.collation_schema) != (&r.schema, &r.multi_schema, &r.collation_schema) {
            catalog::drop_range(w, &r)?;
            catalog::save_range(w, &new)?;
        }
    }
    for b in bases.iter().filter(|b| b.schema == *old_s) {
        catalog::move_base(w, b, new_s)?;
    }
    refresh_types(w, env)?;
    // Przenieś funkcje i popraw te, które zwracają wiersz przenoszonej tabeli
    for mut f in functions {
        let in_old = f.schema == *old_s;
        let row_of = f.row_of.as_mut().filter(|(schema, _)| schema == old_s);
        if !in_old && row_of.is_none() {
            continue;
        }
        if let Some((schema, _)) = row_of {
            *schema = new_s.clone();
        }
        if in_old {
            catalog::drop_function(w, &f)?;
            f.schema = new_s.clone();
        }
        catalog::save_function(w, &f)?;
    }
    operator::schema_renamed(w, old_s, new_s)?;
    tsobject::schema_renamed(w, old_s, new_s)?;
    extension::schema_renamed(w, old_s, new_s)?;
    // Przenieś widoki i zaktualizuj schematy funkcji wyzwalaczy
    for mut v in views {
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
    for mut t in tables {
        let in_old = t.schema == *old_s;
        let mut changed = move_collations(&mut t, &to_new);
        changed |= partitions::schema_renamed(&mut t, old_s, new_s);
        changed |= inheritance::schema_renamed(&mut t, old_s, new_s);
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
        if in_old {
            if !t.primary_key.is_empty() {
                catalog::unregister_index(w, old_s, &t.pk_name)?;
                catalog::register_index(w, new_s, &t.pk_name, &t.name)?;
            }
            for ix in &t.indexes {
                catalog::unregister_index(w, old_s, &ix.name)?;
                catalog::register_index(w, new_s, &ix.name, &t.name)?;
            }
            catalog::delete_table_entry(w, old_s, &t.name)?;
            catalog::move_policies(w, [old_s, &t.name], [new_s, &t.name])?;
            t.schema = new_s.clone();
            catalog::save_table(w, &t)?;
        } else if changed {
            catalog::save_table(w, &t)?;
        }
    }
    if let Some(d) = env.deferred {
        crate::cache::lock(d).rename_schema(old_s, new_s);
    }
    privileges::schema_renamed(w, old_s, new_s)?;
    catalog::drop_schema_entry(w, old_s)
}

/// Nowy schemat sortowania o podanym schemacie i nazwie; `None` = zostaje na miejscu.
type NewHome<'a> = &'a dyn Fn(&str, &str) -> Option<String>;

fn move_collation(schema: &mut Option<String>, name: Option<&str>, to: NewHome) -> bool {
    let new = schema.as_deref().zip(name).and_then(|(s, n)| to(s, n));
    let moved = new.is_some();
    if moved {
        *schema = new;
    }
    moved
}

/// Poprawia schematy sortowań w opisie tabeli (kolumny i części indeksów). Czy coś się zmieniło?
fn move_collations(t: &mut Table, to: NewHome) -> bool {
    let mut changed = false;
    for c in &mut t.columns {
        changed |= move_collation(&mut c.collation_schema, c.collation_name.as_deref(), to);
    }
    for (schema, name) in t.indexes.iter_mut().flat_map(|ix| ix.collations.iter_mut().flatten()) {
        if let Some(new) = to(schema, name) {
            *schema = new;
            changed = true;
        }
    }
    if let Some(s) = &mut t.scheme {
        for (schema, name) in Arc::make_mut(s).keys.iter_mut().filter_map(|k| k.collation.as_mut()) {
            if let Some(new) = to(schema, name) {
                *schema = new;
                changed = true;
            }
        }
    }
    changed
}

/// `SET SCHEMA`: obiekt tymczasowy zostaje w swoim schemacie.
fn not_temporary(schema: &str) -> Result<()> {
    match temp::is_temp_schema(schema) {
        true => Err(sql_err("0A000", "cannot move objects into or out of temporary schemas")),
        false => Ok(()),
    }
}

/// Tabela i widok mają też typ wiersza o swojej nazwie, więc w nowym schemacie nie może być typu, który tak się nazywa.
fn no_such_type(w: &mut WriteView, target: &str, name: &str, at: &Name) -> Result<()> {
    match catalog::type_exists(&mut *w, target, name)? {
        true => Err(sql_err_at("42710", format!("type \"{name}\" already exists in schema \"{target}\""), at.pos)),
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
    no_such_type(w, &target, &rel, new_schema)?;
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
    let mut moves = Moves::one(Kind::Relation, [&old_schema, &rel], [&target, &rel]);
    for seq in t.columns.iter().filter_map(|c| c.sequence.as_ref()) {
        moves.objects.push((Kind::Sequence, [old_schema.clone(), seq.clone()], [target.clone(), seq.clone()]));
    }
    names::moved(w, &moves)?;
    view::before_set_schema(w, env, &old_schema, &rel, &target)?;
    *t = catalog::load(&mut *w, &old_schema, &rel)?.ok_or_else(|| sql_err("XX000", "table disappeared"))?;
    // Przenieś własne sekwencje (SERIAL/IDENTITY)
    for seq_name in t.columns.iter().filter_map(|c| c.sequence.clone()).collect::<Vec<_>>() {
        if let Some(seq) = catalog::load_sequence(&mut *w, &old_schema, &seq_name)? {
            catalog::move_sequence(w, &seq, &target, &seq.name)?;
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
    catalog::move_policies(w, [&old_schema, &rel], [&target, &rel])?;
    privileges::moved(w, &catalog::table_key(&old_schema, &rel), &catalog::table_key(&target, &rel))?;
    t.schema = target.clone();
    catalog::save_table(w, t)?;
    partitions::relinked(w, (&old_schema, &rel), t)?;
    inheritance::relinked(w, (&old_schema, &rel), t)?;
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
    no_such_type(w, &target, &v.name, new_schema)?;
    names::moved(w, &Moves::one(Kind::Relation, [&v.schema, &v.name], [&target, &v.name]))?;
    view::before_set_schema(w, env, &v.schema, &v.name, &target)?;
    let mut v = catalog::load_view(&mut *w, &v.schema, &v.name)?.ok_or_else(|| sql_err("XX000", "view disappeared"))?;
    let old_schema = v.schema.clone();
    catalog::drop_view(w, &old_schema, &v.name)?;
    privileges::moved(w, &catalog::view_key(&old_schema, &v.name), &catalog::view_key(&target, &v.name))?;
    v.schema = target;
    catalog::save_view(w, &v)
}

/// Typ użytkownika (nie domena) do schematu `target`.
pub(super) fn move_type_to(w: &mut WriteView, env: Env, ut: &UserType, target: &str, pos: usize) -> Result<()> {
    if ut.schema() == target {
        return Ok(());
    }
    if catalog::type_name_taken(&mut *w, target, ut.name())? {
        return Err(sql_err_at("42710", format!("type \"{}\" already exists in schema \"{target}\"", ut.name()), pos));
    }
    if let UserType::Range(_) | UserType::Multirange(_) = ut {
        return ranges::relocate(w, env, ut, target, &Name { text: ut.name().to_string(), pos });
    }
    view::before_type_set_schema(w, env, ut.schema(), ut.name(), target)?;
    move_type(w, ut, target, ut.name())?;
    refresh_types(w, env)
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
            move_type_to(w, env, &ut, &target, new_schema.pos)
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
            move_type(w, &UserType::Domain(def.clone()), &target, &def.name)?;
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
            names::moved(w, &Moves::one(Kind::Sequence, [&seq.schema, &seq.name], [&target, &seq.name]))?;
            catalog::move_sequence(w, &seq, &target, &seq.name)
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
            names::moved(w, &Moves::one(Kind::Collation, [&old_schema, &coll.name], [&target, &coll.name]))?;
            // przed przeniesieniem: potem tabel i domen z tym sortowaniem nie dałoby się przeczytać
            let tables = catalog::load_all_unbound(&mut *w)?;
            let catalog::Types { domains, composites, ranges, .. } = catalog::load_all_types(&mut *w)?;
            catalog::drop_collation(w, &old_schema, &coll.name)?;
            privileges::moved(w, &catalog::collation_key(&old_schema, &coll.name), &catalog::collation_key(&target, &coll.name))?;
            def.schema = target.clone();
            catalog::save_collation(w, &def)?;
            let to = |schema: &str, name: &str| (schema == old_schema && name == coll.name).then(|| target.clone());
            for mut t in tables {
                if move_collations(&mut t, &to) {
                    catalog::save_table(w, &t)?;
                }
            }
            for mut d in domains {
                if move_collation(&mut d.collation_schema, d.collation_name.as_deref(), &to) {
                    catalog::save_domain(w, &d)?;
                }
            }
            for mut c in composites {
                if move_attribute_collations(&mut c, &to) {
                    catalog::save_composite(w, &c)?;
                }
            }
            for mut r in ranges {
                if move_collation(&mut r.collation_schema, r.collation_name.as_deref(), &to) {
                    catalog::save_range(w, &r)?;
                }
            }
            refresh_types(w, env)?;
            Ok(())
        }
        SchemaObjKind::Operator => {
            let o = operator::required(w, env, &FunctionRef { name: name.clone(), args: args.map(|a| a.to_vec()) })?;
            operator::set_schema(w, env, &o, &target)
        }
        SchemaObjKind::Text(what) => tsobject::set_schema(w, env, what, name, &target),
        SchemaObjKind::Function | SchemaObjKind::Procedure | SchemaObjKind::Aggregate | SchemaObjKind::Routine => {
            let rk = match kind {
                SchemaObjKind::Function => RoutineKind::Function,
                SchemaObjKind::Procedure => RoutineKind::Procedure,
                SchemaObjKind::Aggregate => RoutineKind::Aggregate,
                SchemaObjKind::Routine => RoutineKind::Any,
                _ => unreachable!(),
            };
            let fref = FunctionRef { name: name.clone(), args: args.map(|a| a.to_vec()) };
            let f = find_routine(w, env, &fref, rk)?;
            if f.schema == target {
                return Ok(());
            }
            let new_name = f.name().to_string();
            move_routine(w, env, f, &target, &new_name, new_schema.pos)
        }
    }
}

fn find_routine(w: &mut WriteView, env: Env, target: &FunctionRef, kind: RoutineKind) -> Result<routine::Function> {
    let name = &target.name;
    routine::resolve_target(w, env, target, kind)?
        .ok_or_else(|| sql_err_at("42883", format!("could not find a routine named \"{}\"", name.name.text), name.pos()))
}

/// `ALTER FUNCTION | PROCEDURE | ROUTINE | AGGREGATE f RENAME TO g`.
pub fn rename_routine(w: &mut WriteView, env: Env, target: &FunctionRef, kind: RoutineKind, to: &Name) -> Result<()> {
    let f = find_routine(w, env, target, kind)?;
    if routine::is_builtin(&to.text) && f.schema == catalog::DEFAULT_SCHEMA {
        let msg = format!("cannot rename function {} to \"{}\": built-in functions cannot be overloaded yet", f.display_signature(), to.text);
        return Err(sql_err_at("0A000", msg, to.pos));
    }
    let schema = f.schema.clone();
    move_routine(w, env, f, &schema, &to.text, to.pos)
}

/// Przenosi funkcję do schematu `target` pod nazwę `new_name` i poprawia wszystkie zapisane teksty, które ją wołają.
fn move_routine(w: &mut WriteView, env: Env, mut f: routine::Function, target: &str, new_name: &str, pos: usize) -> Result<()> {
    let what = format!("cannot {} function {}", if f.name() == new_name { "move" } else { "rename" }, f.display_signature());
    let refused = |why: String| sql_err_at("0A000", format!("{what} because {why}"), pos);
    ranges::no_constructor(w, target, &Name { text: new_name.to_string(), pos })?;
    let mut existing = catalog::load_functions(&mut *w, target, new_name)?;
    if existing.iter().any(|x| x.types().eq(f.types())) {
        f.vars.owner = new_name.to_string();
        return Err(sql_err_at("42723", format!("function {} already exists in schema \"{target}\"", f.signature()), pos));
    }
    let old_schema = f.schema.clone();
    let fname = f.name().to_string();
    // w plikach sprzed 0.11.0 wywołanie funkcji z `public` bywa zapisane bez schematu, więc mogłaby je przejąć
    if ![target, &old_schema].contains(&catalog::DEFAULT_SCHEMA) {
        existing.extend(catalog::load_functions(&mut *w, catalog::DEFAULT_SCHEMA, new_name)?);
    }
    // kto woła którą z funkcji, które za chwilę będą wariantami tej samej nazwy
    let mut users = Vec::new();
    for g in existing.iter().chain((!existing.is_empty()).then_some(&f)) {
        users.push(routine::dependents(w, env, routine::Target::Function(g))?);
    }
    if catalog::load_functions(&mut *w, &old_schema, &fname)?.len() == 1 {
        view::before_function_move(w, env, &[([&old_schema, &fname], [target, new_name])])?;
        names::moved(w, &Moves::one(Kind::Function, [&old_schema, &fname], [target, new_name]))?;
        f = catalog::load_functions(&mut *w, &old_schema, &fname)?.remove(0);
    } else if let Some(d) = routine::first_dependent(w, env, &f)? {
        // w tekście jest sama nazwa, więc nie widać, który z wariantów trzeba by poprawić
        return Err(refused(format!("other functions have the same name and {d} depends on it")));
    } else {
        // jej własne wyrażenia były szukane w starym schemacie
        let none = Moves::default();
        f.rewrite(|text| none.text(w, &old_schema, target, text))?;
    }
    catalog::drop_function(w, &f)?;
    operator::function_moved(w, &f, [target, new_name])?;
    let old_key = catalog::function_key(&f);
    f.schema = target.to_string();
    f.vars.owner = new_name.to_string();
    catalog::save_function(w, &f)?;
    privileges::moved(w, &old_key, &catalog::function_key(&f))?;
    // wyzwalacz woła zawsze wariant bez parametrów
    if f.vars.list.is_empty() {
        for mut t in catalog::load_all_unbound(&mut *w)? {
            let mut changed = false;
            for tr in &mut t.triggers {
                if tr.function_schema == old_schema && tr.function == fname {
                    tr.function_schema = target.to_string();
                    tr.function = new_name.to_string();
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
                    tr.function_schema = target.to_string();
                    tr.function = new_name.to_string();
                    changed = true;
                }
            }
            if changed {
                catalog::save_view(w, &v)?;
            }
        }
    }
    // w tekstach jest sama nazwa, więc obok innego wariantu zapisane wywołanie mogłoby zmienić znaczenie albo stać się niejednoznaczne
    for (g, before) in existing.iter().chain(std::iter::once(&f)).zip(users) {
        let same = match routine::dependents(w, env, routine::Target::Function(g)) {
            Ok(after) => after == before,
            Err(Error::Sql(e)) if e.code == "42725" => false,
            Err(e) => return Err(e),
        };
        if !same {
            let why = format!("schema \"{target}\" has another function named \"{new_name}\" and existing objects use one of them");
            return Err(refused(why));
        }
    }
    Ok(())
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

/// Typ, którego nie zapisujemy w tabeli ani indeksie.
fn storable(ty: DataType, pos: usize) -> Result<()> {
    if ty.element().unwrap_or(ty) == DataType::RefCursor {
        return Err(sql_err_at("0A000", "type refcursor is supported only in expressions and functions, not as a stored value", pos).with_hint("Use a column of type text."));
    }
    if let DataType::Reg(k) = ty.element().unwrap_or(ty)
        && !k.is_storable()
    {
        // PostgreSQL trzyma sam numer, a nasz nie przeżywa zmiany nazwy obiektu
        return Err(sql_err_at("0A000", format!("type {} is supported only in expressions, not as a stored value", k.name()), pos).with_hint("Use a column of type oid or text."));
    }
    if ty == DataType::Record || ty.element() == Some(DataType::Record) {
        return Err(sql_err_at("42P16", format!("a column cannot have pseudo-type {}", ty.shown()), pos));
    }
    Ok(())
}

/// Typ bez kolejności nie może być w kluczu ani indeksie (jak w PostgreSQL).
fn no_btree(ty: DataType, pos: usize) -> Result<()> {
    storable(ty, pos)?;
    if ty.require(true).is_ok() {
        return Ok(());
    }
    Err(sql_err_at("42704", format!("data type {} has no default operator class for access method \"btree\"", ty.shown()), pos))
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
        if columns[i].is_virtual {
            return Err(sql_err_at("0A000", format!("{} on virtual generated columns are not supported", if what.starts_with("primary") { "primary keys".into() } else { format!("{what}s") }), n.pos));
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
    if t.is_partitioned() {
        return Ok(()); // wiersze są w partycjach, a te przechodzą tę samą zmianę osobno
    }
    let mut after = None;
    while let Some(batch) = super::next_rows(w, t, &mut after)? {
        for (k, v) in &batch {
            let row = decode_row(t, k, v)?;
            f(w, k, row)?;
        }
    }
    Ok(())
}

fn is_empty(w: &mut WriteView, t: &Table) -> Result<bool> {
    Ok(t.is_partitioned() || BTree::new(w, t.tree()).last_key()?.is_none())
}

fn contains_nulls(t: &Table, c: usize) -> Error {
    sql_err("23502", format!("column \"{}\" of relation \"{}\" contains null values", t.columns[c].name, t.name))
}

fn check_violated(t: &Table, c: &Check) -> Error {
    sql_err("23514", format!("check constraint \"{}\" of relation \"{}\" is violated by some row", c.name, t.name))
}

/// Sprawdza wartość domyślną od razu, a nie dopiero przy pierwszym INSERT.
/// `new` = wyrażenie z tej instrukcji (inaczej: z katalogu).
pub(super) fn check_default(w: &mut WriteView, env: Env, e: &Expr, column: &str, ty: DataType, new: bool, schema: &str) -> Result<()> {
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
fn check_generated(w: &mut WriteView, t: &Table, c: usize) -> Result<()> {
    let lookup = CatalogCollations::with_schema(w, &t.schema);
    catalog::bind_generated(t, c, false, Some(&lookup)).map(drop)
}

fn resolve_type_name(w: &mut WriteView, env: Env, ty: &TypeName) -> Result<(DataType, Option<Arc<EnumDef>>)> {
    match ty {
        TypeName::Builtin(d) => Ok((*d, None)),
        TypeName::Custom { name, array } => {
            let Some(ut) = env.shared.objects.resolve_type(&mut *w, env.private, env.search_path(), name)? else {
                return TypeName::geometric(name, *array).map(|d| (d, None)).ok_or_else(|| unknown_type(name));
            };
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
                UserType::Composite(_) | UserType::Range(_) | UserType::Multirange(_) | UserType::Base(_) => {
                    let d = ut.data_type();
                    Ok((if *array { d.array_of() } else { d }, None))
                }
            }
        }
    }
}

/// Nowa sekwencja należąca do kolumny (IDENTITY, SERIAL).
pub(super) fn own_sequence(w: &mut WriteView, env: Env, schema: &str, table: &str, column: &str, options: SequenceOptions) -> Result<String> {
    let seq = pick_name(w, schema, table, &format!("{table}_{column}"), "seq")?;
    catalog::create_sequence(w, &env.shared.objects, schema, &seq, options, true)?;
    privileges::follow(w, &catalog::sequence_key(schema, &seq), &catalog::table_key(schema, table))?;
    Ok(seq)
}

fn new_column(w: &mut WriteView, env: Env, schema: &str, table: &str, col: &ColumnSpec) -> Result<Column> {
    check_column_name(&col.name.text, col.name.pos)?;
    let name = &col.name.text;
    let (ty, enum_def) = resolve_type_name(w, env, &col.ty)?;
    storable(ty, col.name.pos)?;
    let default = col.default.as_ref().map(|e| names::anchored_default(w, env, schema, e, ty)).transpose()?;
    if let Some((e, _)) = default.as_ref().filter(|_| !col.generated) {
        check_default(w, env, e, name, ty, true, schema)?;
    }
    let mut sequence = None;
    if let Some((_, options)) = &col.sequence {
        sequence = Some(own_sequence(w, env, schema, table, name, *options)?);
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
        default,
        generated: col.generated,
        is_virtual: col.is_virtual,
        identity,
        sequence,
        collation_schema,
        collation_name,
        collation,
        enum_def,
        shape: None,
        comment: None,
        inherited: false,
        null_inherited: false,
        null_no_inherit: false,
    })
}

fn resolve_column_collation(w: &mut WriteView, search: &[String], ty: DataType, coll: Option<&ObjectName>) -> Result<(Option<String>, Option<String>, Collation)> {
    let Some(n) = coll else {
        return Ok((None, None, Collation::of_type(ty)));
    };
    let resolved = catalog::resolve_collation_in(&mut *w, search, n.schema_str(), &n.name.text)?
        .ok_or_else(|| collation::unknown(&n.name))?;
    if !ty.is_collatable() {
        collation::without_collation(ty, &resolved.collation, n.pos())?;
        return Ok((None, None, Collation::of_type(ty)));
    }
    if resolved.name == "default" && resolved.schema == "pg_catalog" {
        Ok((None, None, resolved.collation))
    } else {
        Ok((Some(resolved.schema), Some(resolved.name), resolved.collation))
    }
}

/// Kolumny i nazwa klucza głównego; kolumny dostają NOT NULL.
fn new_primary_key(w: &mut WriteView, schema: &str, table: &str, columns: &mut [Column], pk: &PrimaryKey) -> Result<(Vec<usize>, String)> {
    let key = key_columns(columns, &pk.columns, "primary key constraint")?;
    if pk.period {
        check_period_key(columns, &key, &pk.columns)?;
    }
    key.iter().for_each(|&i| columns[i].not_null = true);
    let name = match &pk.name {
        Some(n) if n.text == table => return Err(sql_err_at("42P07", format!("relation \"{table}\" already exists"), n.pos)),
        Some(n) => {
            free_name(w, schema, n, false)?;
            n.text.clone()
        }
        None => pick_name(w, schema, table, table, "pkey")?,
    };
    Ok((key, name))
}

/// Klucz z okresem (`WITHOUT OVERLAPS`): co najmniej dwie kolumny, ostatnia jest zakresem, a indeks zakresów zna wszystkie typy.
fn check_period_key(columns: &[Column], key: &[usize], names: &[Name]) -> Result<()> {
    if key.len() < 2 {
        return Err(sql_err("42601", "constraint using WITHOUT OVERLAPS needs at least two columns"));
    }
    for (i, (&c, name)) in key.iter().zip(names).enumerate() {
        let ty = columns[c].ty;
        if i + 1 == key.len() {
            if ty.range_kind().is_none() {
                return Err(sql_err_at("42804", format!("column \"{}\" in WITHOUT OVERLAPS is not a range or multirange type", name.text), name.pos));
            }
        } else {
            gist_class(ty, None, name.pos)?;
            exclusion_op(AccessMethod::Gist, ty, (gist::Op::Equal, name.pos))?;
        }
    }
    Ok(())
}

/// Czy klucz główny musi być osobnym indeksem ([`Index::primary`]), a nie układem wierszy tabeli?
fn separate_key(pk: &PrimaryKey) -> bool {
    pk.period || pk.defer != Deferral::Never
}

/// Indeks klucza głównego, który nie układa wierszy tabeli ([`separate_key`]).
fn key_index(t: &Table, name: String, columns: Vec<usize>, pk: &PrimaryKey) -> Index {
    let ix = Index { primary: true, ..constraint_index(t, name, columns, pk.defer) };
    if pk.period { ix.with_period() } else { ix }
}

/// Kolumny z `INCLUDE (...)`.
fn included(t: &Table, names: &[Name]) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    for n in names {
        let c = t.column(&n.text).ok_or_else(|| sql_err_at("42703", format!("column \"{}\" does not exist", n.text), n.pos))?;
        if out.contains(&c) {
            return Err(sql_err_at("42701", format!("column \"{}\" specified twice in INCLUDE clause", n.text), n.pos));
        }
        if t.columns[c].is_virtual {
            return Err(sql_err_at("0A000", "indexes on virtual generated columns are not supported", n.pos));
        }
        out.push(c);
    }
    Ok(out)
}

/// Kolumny ukryte PostgreSQL: tabela nie może mieć własnej o takiej nazwie.
pub fn check_column_name(name: &str, pos: usize) -> Result<()> {
    if matches!(name, "tableoid" | "ctid" | "xmin" | "cmin" | "xmax" | "cmax") {
        let e = sql_err("42701", format!("column name \"{name}\" conflicts with a system column name"));
        return Err(if pos > 0 { e.or_at(pos) } else { e });
    }
    Ok(())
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
    if let Some(f) = &c.from_index {
        return Err(sql_err_at("0A000", "cannot use an existing index in CREATE TABLE", f.index.pos));
    }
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
    let slot = c.partition_of.as_ref().map(|of| partitions::place_for(w, env, &schema, &c.name.name, of)).transpose()?;
    let mut columns: Vec<Column> = Vec::with_capacity(c.columns.len());
    let twice = |columns: &[Column], name: &str, pos: usize| match columns.iter().any(|x| x.name == name) {
        true => Err(sql_err_at("42701", format!("column \"{name}\" specified more than once"), pos)),
        false => Ok(()),
    };
    let mut primary_key = c.primary_key.clone();
    let (mut checks, mut indexes, mut key_comments) = (Vec::new(), Vec::new(), [None, None]);
    if let Some(slot) = &slot {
        columns = partitions::columns(w, env, &slot.parent, (&schema, table), &c.columns)?;
    }
    for i in 0..=if slot.is_some() { 0 } else { c.columns.len() } {
        for l in c.like.iter().filter(|l| l.at == i) {
            let pos = l.source.pos();
            let copied = like::copy(w, env, l, &schema, table, columns.len())?;
            for col in copied.columns {
                twice(&columns, &col.name, pos)?;
                columns.push(col);
            }
            checks.extend(copied.checks.into_iter().map(|check| (check, pos)));
            indexes.extend(copied.indexes);
            if let Some(k) = copied.key {
                let columns = k.columns.into_iter().map(|text| Name { text, pos }).collect();
                if primary_key.replace(PrimaryKey { name: None, columns, period: k.period, defer: k.defer }).is_some() {
                    return Err(sql_err_at("42P16", format!("multiple primary keys for table \"{table}\" are not allowed"), pos));
                }
                key_comments = k.comments;
            }
        }
        if let Some(col) = c.columns.get(i).filter(|_| slot.is_none()) {
            twice(&columns, &col.name.text, col.name.pos)?;
            columns.push(new_column(w, env, &schema, table, col)?);
        }
    }
    let parents = inheritance::parents(w, env, &schema, c)?;
    if !parents.is_empty() {
        columns = inheritance::columns(w, &parents, (&schema, table), columns)?;
    }
    if columns.len() > MAX_COLUMNS {
        return Err(sql_err("54011", format!("tables can have at most {MAX_COLUMNS} columns")));
    }
    let key = match &primary_key {
        Some(pk) => new_primary_key(w, &schema, table, &mut columns, pk)?,
        None => Default::default(),
    };
    key.0.iter().for_each(|&c| columns[c].null_inherited = false);
    let separate = primary_key.as_ref().filter(|pk| separate_key(pk));
    let (key, late_key) = match separate {
        None => (key, None),
        Some(pk) => (Default::default(), Some((key, pk))),
    };
    let mut t = catalog::create(w, &env.shared.objects, &schema, table, columns, key)?;
    if let Some(((columns, name), pk)) = late_key {
        let mut ix = key_index(&t, name, columns, pk);
        [ix.comment, ix.constraint_comment] = std::mem::take(&mut key_comments);
        build_index(w, env, &mut t, ix)?;
    }
    t.pk_comments = key_comments;
    t.on_commit = c.on_commit.unwrap_or_default();
    if t.on_commit != OnCommit::PreserveRows {
        temp::has_on_commit(env.settings);
    }
    (0..t.columns.len()).filter(|&c| t.columns[c].generated).try_for_each(|c| check_generated(w, &t, c))?;
    t.bind_virtuals(Some(&CatalogCollations::with_schema(w, &schema)))?;
    if let Some(by) = &c.partition_by {
        partitions::split(w, env, &mut t, by)?;
    }
    if !parents.is_empty() {
        inheritance::link(w, env, &mut t, &parents)?;
    }
    for (check, pos) in checks {
        let name = Name { text: check.name.clone(), pos };
        if !inheritance::merged_check(&mut t, &name, &check.text, check.no_inherit)? {
            add_check(w, env, &mut t, Some(&name), &[], (check.expr, check.text), zone::Literals::Utc, true, check.no_inherit)?;
        }
        t.checks.iter_mut().filter(|c| c.name == check.name).for_each(|c| c.comment = check.comment.clone());
    }
    add_constraints(w, env, &mut t, c, true)?;
    if let Some(slot) = slot {
        return partitions::finish(w, env, &mut t, slot);
    }
    if indexes.is_empty() {
        return Ok(());
    }
    for mut ix in indexes {
        ix.name = pick_name(w, &t.schema, &t.name, &format!("{}_{}", t.name, like::labels(&t, &ix)), ix.name_label())?;
        let ix = bound_index(w, &t, ix)?;
        build_index(w, env, &mut t, ix)?;
    }
    catalog::save_table(w, &t)
}

/// Indeks ze związanymi wyrażeniami.
fn bound_index(w: &mut WriteView, t: &Table, ix: Index) -> Result<Index> {
    let mut with = t.clone();
    with.indexes.push(ix);
    with.bind_indexes(Some(&CatalogCollations::with_schema(w, &t.schema)))?;
    Ok(with.indexes.pop().expect("just pushed"))
}

/// Dodaje CHECK (tekst ma już schematy przy nazwach), sprawdzając istniejące wiersze.
#[allow(clippy::too_many_arguments)]
fn add_check(
    w: &mut WriteView,
    env: Env,
    t: &mut Table,
    name: Option<&Name>,
    reserved: &[&str],
    (expr, text): (Expr, String),
    literals: zone::Literals,
    validate: bool,
    no_inherit: bool,
) -> Result<()> {
    if no_inherit && t.is_partitioned() {
        return Err(sql_err("42P16", format!("cannot add NO INHERIT constraint to partitioned table \"{}\"", t.name)));
    }
    let bound = bind_check(w, env, t, &expr, literals)?;
    let mut used = Vec::new();
    expr.visit_columns(&mut |_, n| used.extend(t.column(&n.text)));
    used.sort_unstable();
    used.dedup();
    let base = match used[..] {
        [c] => format!("{}_{}", t.name, t.columns[c].name),
        _ => t.name.clone(),
    };
    let name = constraint_name(t, name, reserved, &base, "check")?;
    let check = Check { name, expr, text, not_valid: !validate, comment: None, oid: 0, origin: catalog::Origin::Own, no_inherit };
    if validate {
        check_rows(w, env, t, &check, bound)?;
    }
    t.checks.push(check);
    t.checks.sort_by(|a, b| a.name.cmp(&b.name)); // PostgreSQL sprawdza warunki alfabetycznie
    Ok(())
}

fn bind_check(w: &mut WriteView, env: Env, t: &Table, expr: &Expr, literals: zone::Literals) -> Result<Bound> {
    let lookup = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_stored_path(&t.schema);
    let b = Binder { tables: &[ScopeTable { schema: Some(&t.schema), visible: &t.name, table: t, offset: 0, row: TableRow::Stored }], ..Binder::plain(&[], env.now, Some(&lookup)) };
    let _literals = zone::literals(literals);
    b.boolean(expr, "CHECK")
}

/// Czy wszystkie wiersze tabeli spełniają warunek?
fn check_rows(w: &mut WriteView, env: Env, t: &Table, check: &Check, bound: Bound) -> Result<()> {
    let one = Checks::new(vec![bound]);
    scan_rows(w, t, |w, _, row| match one.violated(w, env, &row)? {
        Some(_) => Err(check_violated(t, check)),
        None => Ok(()),
    })
}

/// Czy każdy wiersz tabeli ma swój wiersz w `parent`?
fn check_references(w: &mut WriteView, t: &Table, parent: &Table, f: &ForeignKey) -> Result<()> {
    scan_rows(w, t, |w, _, row| match key_of(&row, &f.columns) {
        Some(key) if !parent_exists(w, parent, f, &key)? => Err(missing_parent(t, f, &key)),
        _ => Ok(()),
    })
}

/// `VALIDATE CONSTRAINT`: sprawdza wiersze sprzed ograniczenia dodanego z `NOT VALID`. Dla sprawdzonego nic nie robi.
fn validate_constraint(w: &mut WriteView, env: Env, t: &mut Table, name: &Name) -> Result<()> {
    if let Some(i) = t.checks.iter().position(|c| c.name == name.text) {
        if t.checks[i].not_valid {
            let bound = bind_check(w, env, t, &t.checks[i].expr, zone::Literals::Utc)?;
            check_rows(w, env, t, &t.checks[i], bound)?;
            t.checks[i].not_valid = false;
            catalog::save_table(w, t)?;
        }
        return Ok(());
    }
    if let Some(i) = t.foreign.iter().position(|f| f.name == name.text) {
        let f = &t.foreign[i];
        if f.not_valid {
            let parent = match t.same_as(&f.schema, &f.table) {
                true => t.clone(),
                false => catalog::load(&mut *w, &f.schema, &f.table)?.ok_or_else(|| Error::Corruption(format!("foreign key to missing table \"{}\"", f.table)))?,
            };
            check_references(w, t, &parent, f)?;
            t.foreign[i].not_valid = false;
            catalog::save_table(w, t)?;
        }
        return Ok(());
    }
    if !has_constraint(t, &name.text) {
        return Err(no_constraint(t, name));
    }
    let msg = format!("cannot validate constraint \"{}\" of relation \"{}\"", name.text, t.name);
    Err(sql_err_at("42809", msg, name.pos).with_detail("This operation is not supported for this type of constraint."))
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
/// `validate`: czy sprawdzić wiersze, które już są w tabeli (`NOT VALID` = nie).
fn add_constraints(w: &mut WriteView, env: Env, t: &mut Table, c: &CreateTable, validate: bool) -> Result<()> {
    // najpierw nazwy podane jawnie, żeby wymyślona nazwa ich nie zajęła
    for u in c.unique.iter().filter(|u| u.name.is_some()).chain(c.unique.iter().filter(|u| u.name.is_none())) {
        let columns = key_columns(&t.columns, &u.columns, "unique constraint")?;
        if u.period {
            check_period_key(&t.columns, &columns, &u.columns)?;
            // PostgreSQL przyjmuje, ale przy takim kluczu nic to nie zmienia: NULL i tak nie pasuje do niczego
            if u.nulls_equal {
                return Err(sql_err_at("0A000", "NULLS NOT DISTINCT is not supported together with WITHOUT OVERLAPS", c.name.pos()));
            }
            if let Some(n) = u.include.first() {
                return Err(sql_err_at("0A000", "INCLUDE is supported only for btree indexes", n.pos));
            }
        }
        let include = included(t, &u.include)?;
        let name = match &u.name {
            Some(n) => {
                free_name(w, &t.schema, n, false)?;
                n.text.clone()
            }
            None => {
                let all: Vec<_> = columns.iter().chain(&include).copied().collect();
                pick_name(w, &t.schema, &t.name, &format!("{}_{}", t.name, join_names(&t.columns, &all, "_")), "key")?
            }
        };
        let mut ix = constraint_index(t, name, columns, u.defer).with_nulls_equal(u.nulls_equal);
        ix.include = include;
        if u.period {
            ix = ix.with_period();
        }
        build_index(w, env, t, ix)?;
    }
    for x in c.exclude.iter().filter(|x| x.name.is_some()).chain(c.exclude.iter().filter(|x| x.name.is_none())) {
        let IndexKeys { parts, options, opclasses, collations } = &x.keys;
        let def = IndexDef {
            unique: false,
            method: x.method,
            parts,
            options,
            include: &[],
            nulls_equal: false,
            opclasses,
            collations,
            with: &[],
            predicate: x.predicate.as_ref(),
            exclude: &x.operators,
        };
        let (mut ix, labels) = described_index(w, env, t, def, c.name.pos())?;
        ix.name = match &x.name {
            Some(n) => {
                free_name(w, &t.schema, n, false)?;
                n.text.clone()
            }
            None => pick_name(w, &t.schema, &t.name, &format!("{}_{}", t.name, labels.join("_")), "excl")?,
        };
        ix.constraint = true;
        build_index(w, env, t, ix.with_deferral(x.defer))?;
    }
    let names = c.checks.iter().map(|c| &c.name).chain(c.foreign.iter().map(|f| &f.0));
    let reserved: Vec<&str> = names.flatten().map(|n| n.text.as_str()).collect();
    for CheckSpec { name, expr, text, no_inherit } in &c.checks {
        let e = names::anchored(w, env, &t.schema, &(expr.clone(), text.clone()))?;
        if let Some(n) = name.as_ref().filter(|_| !c.inherits.is_empty())
            && inheritance::merged_check(t, n, &e.1, *no_inherit)?
        {
            continue;
        }
        add_check(w, env, t, name.as_ref(), &reserved, e, zone::Literals::Stored, validate, *no_inherit)?;
    }
    for (name, r) in &c.foreign {
        add_foreign_key(w, env, t, name.as_ref(), &reserved, r, validate)?;
    }
    catalog::save_table(w, t)
}

/// `ADD {PRIMARY KEY | UNIQUE} USING INDEX`: indeks unikalny staje się ograniczeniem i bierze jego nazwę. Klucz główny układa u nas wiersze tabeli, więc
/// zamiast indeksu powstaje zwykły klucz główny, a tabela jest przepisywana.
fn constraint_from_index(w: &mut WriteView, env: Env, t: &mut Table, f: &FromIndex) -> Result<()> {
    if t.is_partitioned() {
        return Err(sql_err("0A000", "ALTER TABLE / ADD CONSTRAINT USING INDEX is not supported on partitioned tables"));
    }
    let (index, pos) = (&f.index.text, f.index.pos);
    let taken = || Err(sql_err_at("55000", format!("index \"{index}\" is already associated with a constraint"), pos));
    let Some(i) = t.indexes.iter().position(|ix| ix.name == *index) else {
        if !t.primary_key.is_empty() && t.pk_name == *index {
            return taken();
        }
        let n = ObjectName::qualified(Name { text: t.schema.clone(), pos }, f.index.clone());
        return Err(match resolve_index_owner(w, env, &n)? {
            Some(_) => sql_err_at("55000", format!("index \"{index}\" does not belong to table \"{}\"", t.name), pos),
            None => sql_err_at("42704", format!("index \"{index}\" does not exist"), pos),
        });
    };
    let mut ix = t.indexes[i].clone();
    if ix.constraint {
        return taken();
    }
    let unfit = |msg: String| Err(sql_err_at("42809", msg, pos).with_detail("Cannot create a primary key or unique constraint using such an index."));
    if !ix.unique {
        return unfit(format!("\"{index}\" is not a unique index"));
    }
    if ix.parts.iter().any(|p| !matches!(p, Part::Column(_))) {
        return unfit(format!("index \"{index}\" contains expressions"));
    }
    if ix.predicate.is_some() {
        return unfit(format!("\"{index}\" is a partial index"));
    }
    let columns = ix.columns.clone();
    let usual = |k: usize| ix.options[k] == crate::KeyOpt::default() && ix.part_collations[k] == t.columns[columns[k]].collation;
    if let Some(k) = (0..columns.len()).find(|&k| !usual(k)) {
        return unfit(format!("index \"{index}\" column number {} does not have default sorting behavior", k + 1));
    }
    if ix.parent.is_some() {
        return Err(sql_err_at("0A000", "USING INDEX is not supported for an index that belongs to an index of a partitioned table", pos));
    }
    if f.primary && ix.nulls_equal {
        return Err(sql_err_at("42P16", "primary keys cannot use NULLS NOT DISTINCT indexes", pos));
    }
    if f.primary && has_primary_key(t) {
        return Err(sql_err("42P16", format!("multiple primary keys for table \"{}\" are not allowed", t.name)));
    }
    let name = f.name.as_ref().unwrap_or(&f.index);
    if name.text != *index {
        free_name(w, &t.schema, name, false)?;
        let message = format!("ALTER TABLE / ADD CONSTRAINT USING INDEX will rename index \"{index}\" to \"{}\"", name.text);
        routine::emit_notice(routine::Notice { code: "00000", message, detail: None, hint: None });
    }
    if f.primary {
        destroy_index(w, t, &ix)?;
        t.indexes.remove(i);
        let names = columns.iter().map(|&c| Name { text: t.columns[c].name.clone(), pos }).collect();
        let mut element = CreateTable::new(ObjectName::unqualified(f.index.clone()));
        element.primary_key = Some(PrimaryKey { name: Some(name.clone()), columns: names, period: false, defer: f.defer });
        catalog::save_table(w, t)?;
        alter(w, env, t, &Alter::Add { if_not_exists: false, element: Box::new(element), not_valid: false })?;
        // komentarz należy dalej do indeksu
        match t.indexes.iter_mut().find(|x| x.primary) {
            Some(x) => x.comment = ix.comment,
            None => t.pk_comments[0] = ix.comment,
        }
        return catalog::save_table(w, t);
    }
    if name.text != *index {
        catalog::unregister_index(w, &t.schema, index)?;
        catalog::register_index(w, &t.schema, &name.text, &t.name)?;
    }
    ix.name = name.text.clone();
    ix.constraint = true;
    if f.defer == Deferral::Never {
        t.indexes[i] = ix;
        return catalog::save_table(w, t);
    }
    // wpisy ograniczenia DEFERRABLE wyglądają inaczej, więc indeks powstaje od nowa
    destroy_index(w, t, &ix)?;
    t.indexes.remove(i);
    build_index(w, env, t, ix.with_deferral(f.defer))?;
    catalog::save_table(w, t)
}

/// Kolumny, na które wskazuje klucz obcy: podane albo z klucza głównego. Muszą być kluczem tabeli `parent`; sprawdza też `PERIOD` po obu stronach.
fn referenced_columns(parent: &Table, r: &References) -> Result<Vec<usize>> {
    let pos = r.table.pos();
    let bad = |msg: &str| Err(sql_err_at("42830", msg, pos));
    let lacks_own = "foreign key uses PERIOD on the referenced table but not the referencing table";
    let (own, theirs) = r.period;
    if theirs && !own {
        return bad(lacks_own);
    }
    if r.target.is_empty() {
        if !parent.primary_key.is_empty() {
            return match !own && parent.is_complete(&parent.pk_name) {
                true => Ok(parent.primary_key.clone()),
                false => bad(&no_key(parent)),
            };
        }
        return match parent.indexes.iter().find(|ix| ix.primary) {
            Some(ix) if ix.defer != Deferral::Never => {
                Err(sql_err_at("55000", format!("cannot use a deferrable primary key for referenced table \"{}\"", parent.name), pos))
            }
            Some(ix) if ix.period && !own => bad(lacks_own),
            Some(ix) if ix.period && parent.is_complete(&ix.name) => Ok(ix.key_columns()),
            Some(_) => bad(&no_key(parent)),
            None => Err(sql_err_at("42704", format!("there is no primary key for referenced table \"{}\"", parent.name), pos)),
        };
    }
    if own && !theirs {
        return bad("foreign key uses PERIOD on the referencing table but not the referenced table");
    }
    let target = key_columns(&parent.columns, &r.target, "foreign key constraint")?;
    if target.len() != r.columns.len() && r.period == (false, false) {
        return Ok(target); // liczbę kolumn sprawdza wołający, przed szukaniem klucza
    }
    if parent.referenced_key(&target, own).is_some_and(|name| parent.is_complete(name)) {
        return Ok(target);
    }
    let same = |ix: &Index| {
        let key = ix.key_columns();
        key.len() == target.len() && target.iter().all(|c| key.contains(c))
    };
    if parent.indexes.iter().any(|ix| ix.defer != Deferral::Never && if own { ix.has_period_key(&target) } else { same(ix) }) {
        return Err(sql_err_at("55000", format!("cannot use a deferrable unique constraint for referenced table \"{}\"", parent.name), pos));
    }
    if !own && parent.indexes.iter().any(|ix| ix.period && same(ix)) {
        return bad("foreign key must use PERIOD when referencing a primary key using WITHOUT OVERLAPS");
    }
    bad(&no_key(parent))
}

fn no_key(parent: &Table) -> String {
    format!("there is no unique constraint matching given keys for referenced table \"{}\"", parent.name)
}

fn add_foreign_key(w: &mut WriteView, env: Env, t: &mut Table, name: Option<&Name>, reserved: &[&str], r: &References, validate: bool) -> Result<()> {
    if r.period.0 == r.period.1 && (1..r.target.len()).any(|i| r.target[..i].iter().any(|n| n.text == r.target[i].text)) {
        return Err(sql_err_at("42830", "foreign key referenced-columns list must not contain duplicates", r.table.pos()));
    }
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
    let target = referenced_columns(&parent, r)?;
    if target.len() != columns.len() {
        return Err(sql_err_at("42830", "number of referencing and referenced columns for foreign key disagree", r.table.pos()));
    }
    if r.period.0 {
        for (action, what) in [(r.on_update, "UPDATE"), (r.on_delete, "DELETE")] {
            if action != Action::Nothing {
                return Err(sql_err_at("0A000", format!("unsupported ON {what} action for foreign key constraint using PERIOD"), r.table.pos()));
            }
        }
    }
    let name = constraint_name(t, name, reserved, &format!("{}_{}", t.name, join_names(&t.columns, &columns, "_")), "fkey")?;
    for (&c, &p) in columns.iter().zip(&target) {
        let (a, b) = (t.columns[c].ty, parent.columns[p].ty);
        // przy sortowaniu niedeterministycznym równość zależy od sortowania, więc obie strony muszą mieć to samo
        let (ca, cb) = (&t.columns[c], &parent.columns[p]);
        let folded = (a.folds_case(), b.folds_case());
        if folded.0 == folded.1 && ca.collation != cb.collation && !(ca.collation.is_deterministic() && cb.collation.is_deterministic()) {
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
        let base = a.storage_type().general();
        // jak w PostgreSQL: domena nad ENUM-em nie łączy się z samym ENUM-em, choć przy zakresach i tablicach może
        let same = base == b.storage_type().general() && (a == b || !matches!(base, DataType::Enum(_)));
        if (a.is_int() && b.is_int()) || (a.is_string() && b.is_string() && folded.0 == folded.1) || same {
            continue;
        }
        // różne rodzaje liczb i czasu PostgreSQL porównuje; u nas mają inny zapis w indeksie
        let code = if a.comparable(b) && !folded.1 && !matches!(base, DataType::Enum(_)) { "0A000" } else { "42804" };
        let mut e = sql_err_at(code, format!("foreign key constraint \"{name}\" cannot be implemented"), r.table.pos());
        let (ca, cb) = (&t.columns[c].name, &parent.columns[p].name);
        set_detail(&mut e, format!("Key columns \"{ca}\" of the referencing table and \"{cb}\" of the referenced table are of incompatible types: {} and {}.", a.shown(), b.shown()));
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
        period: r.period.0,
        not_valid: !validate,
        comment: None,
        oid: 0,
        inherited: false,
    };
    if validate {
        check_references(w, t, &parent, &f)?;
    }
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
        // partycje znikają razem z tabelą, bez CASCADE
        for t in std::iter::once((*t).clone()).chain(partitions::descendants(w, &t)?) {
            if !targets.iter().any(|x| x.same_as(&t.schema, &t.name)) {
                targets.push(t);
            }
        }
    }
    targets.sort_by_key(|t| std::cmp::Reverse(t.above.len()));
    inheritance::heirs(w, &mut targets, cascade)?;
    let going: Vec<(String, String)> = targets.iter().map(|t| (t.schema.clone(), t.name.clone())).collect();
    for t in &targets {
        env.check_unused(w, &t.schema, &t.name, "DROP TABLE")?;
        rowlock::table(t.id, &t.name)?;
    }
    // Polityka może czytać inną tabelę z listy. Szukanie zależności wiąże wszystkie zapisane teksty, więc polityki znikają pierwsze.
    for (schema, name) in &going {
        for v in catalog::load_policies(&mut *w, schema, name)? {
            catalog::drop_view(w, &v.schema, &v.name)?;
        }
    }
    for (schema, name) in &going {
        // kaskada poprzedniej tabeli mogła zmienić tę (np. usunąć domenę jednej z kolumn), więc opis jest czytany od nowa
        let Some(t) = &catalog::load(&mut *w, schema, name)? else { continue };
        view::before_drop(w, env, &t.schema, &t.name, None, cascade, &going)?;
        // na wiersze partycji wskazują też klucze do tabel nad nią, o ile te zostają
        let mut aims = vec![(t.schema.as_str(), t.name.as_str())];
        aims.extend(t.above.iter().map(|a| (a.schema.as_str(), a.name.as_str())).filter(|a| !going.iter().any(|(s, n)| (s.as_str(), n.as_str()) == *a)));
        let aimed = |f: &ForeignKey| aims.contains(&(f.schema.as_str(), f.table.as_str()));
        for mut other in catalog::load_all(w)? {
            // tabele usuwane tą samą instrukcją nie przeszkadzają
            let goes = going.iter().any(|(gs, gn)| *gs == other.schema && *gn == other.name);
            if other.same_as(&t.schema, &t.name) || !other.foreign.iter().any(aimed) {
                continue;
            }
            if !goes && !cascade {
                let mut e = sql_err("2BP01", format!("cannot drop table {} because other objects depend on it", catalog::display_object(&t.schema, &t.name)));
                set_detail(&mut e, format!("a foreign key on table {} depends on table {}", catalog::display_object(&other.schema, &other.name), catalog::display_object(&t.schema, &t.name)));
                return Err(e.with_hint(CASCADE_HINT));
            }
            env.check_unused(w, &other.schema, &other.name, "DROP TABLE")?;
            rowlock::table(other.id, &other.name)?;
            other.foreign.retain(|f| !aimed(f));
            catalog::save_table(w, &other)?;
        }
        for name in t.columns.iter().filter_map(|c| c.sequence.as_ref()) {
            // Kolumny innych usuwanych tabel nie przeszkadzają, ale też tracą DEFAULT: zanim same znikną, ich wyrażenia mogą być jeszcze wiązane.
            let others = sequence_dependents(w, &t.schema, name, &|table, _| t.same_as(table.0, table.1))?;
            let goes = |d: &Dependent| matches!(d, Dependent::Default { schema, table, .. } if going.iter().any(|(s, n)| s == schema && n == table));
            if !cascade && let Some(d) = others.iter().find(|d| !goes(d)) {
                let mut e = sql_err("2BP01", format!("cannot drop table {} because other objects depend on it", catalog::display_object(&t.schema, &t.name)));
                set_detail(&mut e, format!("{d} depends on sequence {}", catalog::display_object(&t.schema, name)));
                return Err(e.with_hint(CASCADE_HINT));
            }
            routine::drop_list(w, env, &others)?;
        }
        let Some(t) = &catalog::load(&mut *w, schema, name)? else { continue };
        partitions::forget(w, t)?;
        inheritance::forget(w, t)?;
        catalog::drop_table(w, t)?;
    }
    Ok(())
}

/// `TRUNCATE`: opróżnia tabele bez czytania wierszy (jak `DELETE` bez `WHERE`, ale też z kluczami obcymi:
/// tabela wskazywana przez inną tabelę spoza listy to błąd, a z `CASCADE` ta tabela też jest czyszczona).
/// Jak w PostgreSQL nie uruchamia akcji kluczy obcych (`ON DELETE`) i nie zwraca liczby wierszy.
pub fn truncate(w: &mut WriteView, env: Env, names: &[ObjectName], only: &[usize], restart: bool, cascade: bool) -> Result<()> {
    let mut tables: Vec<Table> = Vec::new();
    let mut named = HashSet::new();
    for (i, n) in names.iter().enumerate() {
        let Some(t) = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n)? else {
            if env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), n)?.is_some() {
                return Err(view::not_a(&n.name, "table"));
            }
            return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", n.name.text), n.pos()));
        };
        if t.materialized.is_some() {
            return Err(view::not_a(&n.name, "table"));
        }
        if t.is_partitioned() && only.contains(&i) {
            return Err(sql_err_at("42809", "cannot truncate only a partitioned table", n.pos())
                .with_hint("Do not specify the ONLY keyword, or use TRUNCATE ONLY on the partitions directly."));
        }
        named.insert(t.id);
        let heirs = if only.contains(&i) { vec![] } else { inherit::descendants(w, &t)? };
        for t in std::iter::once((*t).clone()).chain(partitions::descendants(w, &t)?).chain(heirs) {
            if !tables.iter().any(|x| x.same_as(&t.schema, &t.name)) {
                tables.push(t);
            }
        }
    }
    let family: HashSet<u32> = tables.iter().map(|t| t.id).collect();
    let all = catalog::load_all(&mut *w)?;
    // dopisuje tabele wskazujące, aż lista przestanie rosnąć (kaskada przez kilka poziomów)
    let mut i = 0;
    while i < tables.len() {
        // na wiersze partycji wskazują też klucze do tabel nad nią
        let mut targets = vec![(tables[i].schema.clone(), tables[i].name.clone())];
        targets.extend(tables[i].above.iter().map(|a| (a.schema.clone(), a.name.clone())));
        let points = |t: &Table| t.foreign.iter().find(|f| targets.iter().any(|(s, n)| f.schema == *s && f.table == *n)).map(|f| f.table.clone());
        for other in &all {
            if tables.iter().any(|x| x.same_as(&other.schema, &other.name)) {
                continue;
            }
            let Some(tn) = points(other) else { continue };
            if !cascade {
                let mut e = sql_err("0A000", "cannot truncate a table referenced in a foreign key constraint");
                set_detail(&mut e, format!("Table \"{}\" references \"{}\".", other.name, tn));
                return Err(e);
            }
            tables.extend(catalog::load(&mut *w, &other.schema, &other.name)?);
        }
        i += 1;
    }
    for t in &tables {
        // partycje nazwanej tabeli obejmuje prawo do niej
        let covered = family.contains(&t.id) && !named.contains(&t.id);
        if !covered && !env.shared.objects.allows(&mut *w, env.private, || Object::table(t), privileges::TRUNCATE)? {
            return Err(privileges::denied(&Object::table(t)));
        }
        if restart {
            privileges::ddl::check_restart(w, env, t)?;
        }
        env.check_unused(w, &t.schema, &t.name, "TRUNCATE")?;
        rowlock::table(t.id, &t.name)?;
    }
    let in_use = InUse::tables(tables.iter().map(|t| (t.schema.clone(), t.name.clone())).collect(), env.in_use);
    let env = Env { in_use: Some(&in_use), ..env };
    for t in &tables {
        trigger::fire_before_statement(w, env, t, Event::Truncate, &[])?;
    }
    for t in &tables {
        if !t.is_partitioned() {
            for ix in &t.indexes {
                catalog::clear_index_storage(&mut *w, ix)?;
            }
            BTree::new(&mut *w, t.tree()).clear()?;
        }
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

pub fn alter_table(w: &mut WriteView, env: Env, name: &ObjectName, if_exists: bool, only: bool, actions: &[Alter]) -> Result<()> {
    if actions.iter().all(|a| matches!(a, Alter::NoEffect { column: None, index: None } | Alter::Owner(_))) {
        super::comment::require_relation(w, env, name, if_exists)?;
        let owners = actions.iter().filter_map(|a| if let Alter::Owner(to) = a { Some(to) } else { None });
        return owners.into_iter().try_for_each(|to| privileges::change::set_relation_owner(w, env, name, if_exists, to));
    }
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
                list if list.iter().all(|a| matches!(a, Alter::Default { .. })) => list.iter().try_for_each(|a| match a {
                    Alter::Default { column, default } => view::alter_default(w, env, name, if_exists, column, default.as_ref()),
                    _ => unreachable!("checked above"),
                }),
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
    actions.iter().try_for_each(|a| partitions::alter_family(w, env, &mut t, a, only))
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
    let renamed = View::new(t.schema.clone(), t.name.clone(), v.text, columns, v.deps, ViewOptions::default(), true)
        .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
    catalog::save_view(w, &renamed)
}

pub(super) fn column(t: &Table, n: &Name) -> Result<usize> {
    t.column(&n.text).ok_or_else(|| {
        sql_err_at("42703", format!("column \"{}\" of relation \"{}\" does not exist", n.text, t.name), n.pos)
    })
}

/// Widoki i polityki z `GROUP BY` po kluczu głównym czytają pozostałe kolumny tylko dzięki niemu: bez `CASCADE` blokują jego usunięcie.
fn before_key_drop(w: &mut WriteView, env: Env, t: &mut Table, key: &str, cascade: bool) -> Result<()> {
    let list = routine::dependents(w, env, routine::Target::PrimaryKey(&catalog::table_key(&t.schema, &t.name)))?;
    if list.is_empty() {
        return Ok(());
    }
    if !cascade {
        let what = format!("constraint {} on table {}", catalog::quote_ident(key), catalog::display_object(&t.schema, &t.name));
        let mut e = sql_err("2BP01", format!("cannot drop {what} because other objects depend on it"));
        set_detail(&mut e, list.iter().map(|d| format!("{d} depends on {what}")).collect::<Vec<_>>().join("\n"));
        return Err(e.with_hint(CASCADE_HINT));
    }
    routine::drop_list(w, env, &list)?;
    // razem z widokiem mogła zniknąć też część tej tabeli
    *t = catalog::load(&mut *w, &t.schema, &t.name)?.ok_or_else(|| sql_err("XX000", "table disappeared while its key was dropped"))?;
    Ok(())
}

fn no_constraint(t: &Table, n: &Name) -> Error {
    sql_err_at("42704", format!("constraint \"{}\" of relation \"{}\" does not exist", n.text, t.name), n.pos)
}

/// Wykonuje jedną zmianę i zapisuje opis tabeli.
fn alter(w: &mut WriteView, env: Env, t: &mut Table, action: &Alter) -> Result<()> {
    match action {
        Alter::NoEffect { column: name, index } => {
            if let Some(n) = name {
                column(t, n)?;
            }
            if let Some(n) = index
                && t.pk_name != n.text
                && !t.indexes.iter().any(|ix| ix.name == n.text)
            {
                return Err(sql_err_at("42704", format!("index \"{}\" for table \"{}\" does not exist", n.text, t.name), n.pos));
            }
            return Ok(());
        }
        Alter::Owner(to) => {
            let n = |text: &str| Name { text: text.to_string(), pos: 0 };
            return privileges::change::set_relation_owner(w, env, &ObjectName::qualified(n(&t.schema), n(&t.name)), false, to);
        }
        // opcje ma tylko zwykły widok, a ten nie ma opisu tabeli
        // partycje dołącza i odłącza `partitions::alter_family`
        Alter::Attach { .. } | Alter::Detach(_) | Alter::Inherit(_) | Alter::NoInherit(_) => return Err(sql_err("XX000", "unexpected change of partitions")),
        Alter::ViewOptions(_) => return Err(sql_err("42809", format!("\"{}\" is not a view", t.name))),
        Alter::Validate(name) => return validate_constraint(w, env, t, name),
        Alter::Add { if_not_exists, element, not_valid } => {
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
            if let Some(f) = &element.from_index {
                return constraint_from_index(w, env, t, f);
            }
            if let Some(pk) = &element.primary_key {
                if has_primary_key(t) {
                    return Err(sql_err("42P16", format!("multiple primary keys for table \"{}\" are not allowed", t.name)));
                }
                if separate_key(pk) {
                    let (columns, name) = new_primary_key(w, &t.schema, &t.name, &mut t.columns.clone(), pk)?;
                    // powtórzenia przed NULL-ami, jak w PostgreSQL
                    let ix = key_index(t, name, columns.clone(), pk);
                    build_index(w, env, t, ix)?;
                    scan_rows(w, t, |_, _, row| match columns.iter().find(|&&c| row[c].is_null()) {
                        Some(&c) => Err(contains_nulls(t, c)),
                        None => Ok(()),
                    })?;
                    columns.iter().for_each(|&c| t.columns[c].not_null = true);
                    return add_constraints(w, env, t, element, !not_valid);
                }
                let mut new = t.clone();
                (new.primary_key, new.pk_name) = new_primary_key(w, &t.schema, &t.name, &mut new.columns, pk)?;
                partitions::check_covers(&new, "PRIMARY KEY", &new.primary_key, &[])?;
                catalog::register_index(w, &t.schema, &new.pk_name, &t.name)?;
                rebuild(w, env, t, new, |_, row| Ok(row.to_vec()))?;
            }
            return add_constraints(w, env, t, element, !not_valid);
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
            if t.has_determining_key(&name.text) {
                before_key_drop(w, env, t, &name.text, *cascade)?;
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
                    destroy_index(w, t, ix)?;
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
            let ty = t.columns[c].ty;
            let default = default.as_ref().map(|e| names::anchored_default(w, env, &t.schema, e, ty)).transpose()?;
            if let Some((e, _)) = &default {
                check_default(w, env, e, &name.text, t.columns[c].ty, true, &t.schema)?;
            }
            t.columns[c].default = default;
            settle_default(&t.schema, &mut t.columns[c]);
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
            if expr.is_none() && t.columns[c].is_virtual {
                return Err(sql_err_at("0A000", "ALTER TABLE / DROP EXPRESSION is not supported for virtual generated columns", name.pos)
                    .with_detail(format!("Column \"{}\" of relation \"{}\" is a virtual generated column.", name.text, t.name)));
            }
            match expr {
                // policzone wartości zostają, kolumna staje się zwykła
                None => (t.columns[c].default, t.columns[c].generated) = (None, false),
                Some(e) => {
                    let mut new = t.clone();
                    new.columns[c].default = Some(names::anchored(w, env, &t.schema, e)?);
                    check_generated(w, &new, c)?;
                    recompute(w, env, t, new, c)?;
                }
            }
        }
        Alter::NotNull { column: name, set } => {
            let c = column(t, name)?;
            if *set && !t.columns[c].not_null {
                let mut one = t.clone();
                one.columns.iter_mut().enumerate().for_each(|(i, col)| col.not_null = i == c);
                scan_rows(w, t, |_, _, row| if one.null_violation(&row)?.is_some() { Err(contains_nulls(t, c)) } else { Ok(()) })?;
            }
            if !set && (t.primary_key.contains(&c) || t.indexes.iter().any(|ix| ix.primary && ix.key_columns().contains(&c))) {
                return Err(sql_err_at("42P16", format!("column \"{}\" is in a primary key", name.text), name.pos));
            }
            if !set && t.columns[c].identity.is_some() {
                return Err(sql_err_at("42601", format!("column \"{}\" of relation \"{}\" is an identity column", name.text, t.name), name.pos));
            }
            t.columns[c].not_null = *set;
            if !set {
                (t.columns[c].null_inherited, t.columns[c].null_no_inherit) = (false, false);
            }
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
        Alter::AddIdentity { column: name, identity, options, sequence } => {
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
            let seq = match sequence {
                None => pick_name(w, &t.schema, &t.name, &format!("{}_{}", t.name, name.text), "seq")?,
                Some(n) if n.schema_str().is_some_and(|s| s != t.schema) => return Err(other_schema(n.pos())),
                Some(n) => {
                    free_name(w, &t.schema, &n.name, false)?;
                    n.name.text.clone()
                }
            };
            catalog::create_sequence(w, &env.shared.objects, &t.schema, &seq, options, true)?;
            privileges::follow(w, &catalog::sequence_key(&t.schema, &seq), &catalog::table_key(&t.schema, &t.name))?;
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
            drop_owned_sequence(w, env, t, c, false)?;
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
            partitions::relinked(w, (&schema, &old), t)?;
            inheritance::relinked(w, (&schema, &old), t)?;
            if let Some(d) = env.deferred {
                crate::cache::lock(d).rename_table(&schema, &old, &new.text);
            }
            return update_referrers(w, &schema, &old, &schema, &new.text, |f| f.table = new.text.clone());
        }
        Alter::RenameColumn(old, new) => {
            let c = column(t, old)?;
            check_column_name(&new.text, new.pos)?;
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
            privileges::column_renamed(w, &catalog::table_key(&schema, &name), &old.text, &new.text)?;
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
                partitions::index_renamed(w, t, &old.text, &new.text)?;
            }
            let names = t.checks.iter_mut().map(|c| &mut c.name).chain(t.foreign.iter_mut().map(|f| &mut f.name));
            names.filter(|n| **n == old.text).for_each(|n| *n = new.text.clone());
            t.checks.sort_by(|a, b| a.name.cmp(&b.name));
            if let Some(d) = env.deferred {
                crate::cache::lock(d).rename_constraint(&t.schema, &t.name, &old.text, &new.text);
            }
        }
        Alter::RowSecurity { force, on } => {
            env.check_unused(w, &t.schema, &t.name, "alter table")?;
            *(if *force { &mut t.force_security } else { &mut t.row_security }) = *on;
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
    if new.is_partitioned() {
        *t = new;
        return Ok(());
    }
    new.root = BTree::create(w)?;
    for ix in &mut new.indexes {
        ix.root = catalog::create_index_storage(w, ix)?;
        ix.compact = ix.is_btree() || !ix.gin.is_empty(); // budujemy od nowa, więc od razu w krótkim zapisie
    }
    let checks = bind_checks(w, &new, env)?;
    let keep_numbers = t.primary_key.is_empty() && new.primary_key.is_empty();
    let mut number = 0u64;
    scan_rows(w, t, |w, key, row| {
        let row = map(w, &row)?;
        if let Some(c) = new.null_violation(&row)? {
            return Err(contains_nulls(&new, c));
        }
        checks.check_domains(w, env, &row)?;
        if let Some(i) = checks.violated_among(w, env, &row, |i| !new.checks[i].not_valid)? {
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
    new.indexes.iter().filter(|ix| ix.defer != Deferral::Never).try_for_each(|ix| check_duplicates(w, env, &new, ix))?;
    for ix in &t.indexes {
        catalog::destroy_index_storage(&mut *w, ix)?;
    }
    BTree::new(&mut *w, Root::Fixed(t.root)).destroy()?;
    *t = new;
    Ok(())
}

/// Nowa albo zmieniona kolumna wirtualna `c`: wierszy nie trzeba przepisywać, tylko sprawdzić z nimi NOT NULL i warunki CHECK.
fn redefine_virtual(w: &mut WriteView, env: Env, t: &mut Table, mut new: Table, c: usize) -> Result<()> {
    new.layout();
    new.bind_indexes(Some(&CatalogCollations::with_schema(w, &new.schema)))?;
    let reads = |check: &Check| {
        let mut uses = false;
        check.expr.visit_columns(&mut |_, n| uses |= n.text == new.columns[c].name);
        uses && !check.not_valid
    };
    let affected: Vec<bool> = new.checks.iter().map(reads).collect();
    if new.columns[c].not_null || affected.contains(&true) {
        let checks = bind_checks(w, &new, env)?;
        let width = new.columns.len();
        scan_rows(w, t, |w, _, mut row| {
            row.resize(width, Value::Null);
            if let Some(c) = new.null_violation(&row)? {
                return Err(contains_nulls(&new, c));
            }
            match checks.violated_among(w, env, &row, |i| affected[i])? {
                Some(i) => Err(check_violated(&new, &new.checks[i])),
                None => Ok(()),
            }
        })?;
    }
    *t = new;
    Ok(())
}

/// Przepisuje tabelę, licząc od nowa kolumnę generowaną `c` (może jej jeszcze nie być w starych wierszach).
fn recompute(w: &mut WriteView, env: Env, t: &mut Table, new: Table, c: usize) -> Result<()> {
    if new.columns[c].is_virtual {
        return redefine_virtual(w, env, t, new, c);
    }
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
    // Widoki całej rodziny partycji, zanim zmieni się pierwsza tabela: widok może czytać tabelę główną razem z jej partycją.
    if t.parent.is_none() {
        for part in partitions::descendants(w, t)? {
            view::before_add_column(w, env, &part.schema, &part.name, &col.name.text)?;
        }
        view::before_add_column(w, env, &t.schema, &t.name, &col.name.text)?;
    }
    let c = t.columns.len();
    if col.generated {
        check_generated(w, &new, c)?;
        return recompute(w, env, t, new, c);
    }
    let sequences = Session::new(w, &env.shared.objects, true, true).with_search_path(env.search_path()).with_plain_operators();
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
pub(super) fn drop_column(w: &mut WriteView, env: Env, t: &mut Table, c: usize, cascade: bool) -> Result<()> {
    drop_column_checked(w, env, t, c, cascade, true)
}

pub(super) fn drop_column_checked(w: &mut WriteView, env: Env, t: &mut Table, mut c: usize, cascade: bool, check_views: bool) -> Result<()> {
    for g in t.generated_from(c).into_iter().rev() {
        let (name, other) = (&t.columns[c].name, t.columns[g].name.clone());
        if !cascade {
            return Err(sql_err("2BP01", format!("cannot drop column {name} of table {} because other objects depend on it", t.name))
                .with_detail(format!("column {other} of table {0} depends on column {name} of table {0}", t.name))
                .with_hint(CASCADE_HINT));
        }
        if check_views {
            view::before_drop(w, env, &t.schema, &t.name, Some(&other), true, &[])?;
        }
        drop_column_checked(w, env, t, g, true, check_views)?;
        c -= usize::from(g < c);
    }
    partitions::check_key_column(t, c, "drop")?;
    let name = t.columns[c].name.clone();
    drop_owned_sequence(w, env, t, c, cascade)?;
    // razem z sekwencją mogły zniknąć inne kolumny tej tabeli (domena z `nextval`)
    let Some(c) = t.column(&name) else { return Ok(()) };
    let mut new = t.clone();
    let gone = new.columns.remove(c);
    if let Some(s) = &new.scheme {
        let mut s = super::partition::Scheme::clone(s);
        for k in &mut s.keys {
            if let Part::Column(x) = &mut k.part {
                *x -= usize::from(*x > c);
            }
        }
        new.scheme = Some(Arc::new(s));
    }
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
    from.is_string() && to.is_string() && from.folds_case() == to.folds_case() && length(to) >= length(from)
}

#[allow(clippy::too_many_arguments)]
fn change_type(w: &mut WriteView, env: Env, t: &mut Table, c: usize, ty: DataType, enum_def: Option<Arc<EnumDef>>, collation: Option<&ObjectName>, using: Option<&Expr>) -> Result<()> {
    partitions::check_key_column(t, c, "alter")?;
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
    if old.sequence.is_some() && old.default.is_none() && !ty.is_int() {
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
        check_generated(w, &new, c)?;
        return recompute(w, env, t, new, c);
    }
    if same_collation && using.is_none() && !ty.has_domain() && wider_text(old.ty, ty) {
        *t = new;
        return Ok(());
    }
    let this = Expr::Column { schema: None, table: None, name: Name { text: old.name.clone(), pos: 0 } };
    let value = {
        let lookup = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path());
        let b = Binder { tables: &[ScopeTable { schema: Some(&t.schema), visible: &t.name, table: t, offset: 0, row: TableRow::Stored }], ..Binder::plain(&[], env.now, Some(&lookup)) };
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

fn drop_owned_sequence(w: &mut WriteView, env: Env, t: &mut Table, c: usize, cascade: bool) -> Result<()> {
    let Some(name) = t.columns[c].sequence.take() else { return Ok(()) };
    let own = t.columns[c].name.clone();
    // partycje biorą numery z tej samej sekwencji i zaraz stracą tę samą kolumnę
    let family: Vec<_> = partitions::descendants(w, t)?.into_iter().map(|t| (t.schema, t.name)).collect();
    let ours = |table: (&str, &str)| t.same_as(table.0, table.1) || family.iter().any(|f| (f.0.as_str(), f.1.as_str()) == table);
    let others = sequence_dependents(w, &t.schema, &name, &|table, column| ours(table) && column == own)?;
    if !cascade && let Some(d) = others.first() {
        return Err(sql_err("2BP01", format!("cannot drop column {own} of table {} because other objects depend on it", t.name))
            .with_detail(format!("{d} depends on sequence {}", catalog::display_object(&t.schema, &name)))
            .with_hint(CASCADE_HINT));
    }
    if others.iter().any(|d| matches!(d, Dependent::Domain { .. })) {
        // domena zabiera kolumny ze wszystkich tabel, może też z tej: zmiany z ręki muszą być w pliku, a potem opis czytany od nowa
        catalog::save_table(w, t)?;
        routine::drop_list(w, env, &others)?;
        *t = catalog::load(&mut *w, &t.schema, &t.name)?.ok_or_else(|| sql_err("XX000", "table disappeared"))?;
    } else {
        routine::drop_list(w, env, &others)?;
    }
    // opis tej tabeli jest w ręku wołającego, więc zmiana z pliku by przepadła
    for d in &others {
        if let Dependent::Default { schema, table, column } = d
            && t.same_as(schema, table)
        {
            t.columns.iter_mut().filter(|x| x.name == *column).for_each(|x| x.default = None);
        }
    }
    if let Some(s) = env.shared.objects.sequence_in(w, true, &t.schema, &name)? {
        catalog::drop_sequence(w, &s)?;
    }
    Ok(())
}

/// Kto poza `skip` ((schemat, tabela), kolumna) bierze numery z tej sekwencji?
fn sequence_dependents(w: &mut WriteView, schema: &str, name: &str, skip: &dyn Fn((&str, &str), &str) -> bool) -> Result<Vec<Dependent>> {
    let mut list = names::dependents(w, names::Kind::Sequence, schema, name)?;
    list.retain(|d| !matches!(d, Dependent::Default { schema, table, column } if skip((schema, table), column)));
    Ok(list)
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
    if let Some(s) = &t.scheme {
        let mut s = super::partition::Scheme::clone(s);
        for k in &mut s.keys {
            if let Part::Expr(e) = &mut k.part {
                e.text = rename_in_expr(&e.text, old, new, table)?;
                e.expr = parse_expr(&e.text)?;
            }
        }
        t.scheme = Some(Arc::new(s));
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
        f.schema == base.schema && f.table == base.name && base.positions(&f.target).map_or(true, |cols| base.referenced_key(&cols, f.period).is_none())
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
    partitions::check_index(t, &ix)?;
    catalog::register_index(w, &t.schema, &ix.name, &t.name)?;
    fill_index(w, env, t, &mut ix)?;
    t.indexes.push(ix);
    Ok(())
}

/// Znajduje właściciela indeksu `(schema, table)` według `ObjectName` i `search_path`.
pub(super) fn resolve_index_owner(w: &mut WriteView, env: Env, name: &ObjectName) -> Result<Option<(String, String)>> {
    resolve_index_owner_in(w, env, name)
}

pub(super) fn resolve_index_owner_in(p: &mut dyn PageRead, env: Env, name: &ObjectName) -> Result<Option<(String, String)>> {
    match temp::real(name.schema_str(), env.search_path()) {
        Some("pg_catalog") | Some("information_schema") => Ok(None),
        Some(s) => {
            if !env.shared.objects.schema_exists(&mut *p, env.private, s)? {
                return Err(sql_err_at("3F000", format!("schema \"{s}\" does not exist"), name.pos()));
            }
            Ok(catalog::index_owner(&mut *p, s, &name.name.text)?.map(|t| (s.to_string(), t)))
        }
        None => {
            for s in env.search_path() {
                if temp::skipped(s) {
                    continue;
                }
                if let Some(t) = catalog::index_owner(&mut *p, s, &name.name.text)? {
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
    // pusta nazwa = wszystkie indeksy tabeli
    let whole = |list: Vec<Table>| list.into_iter().map(|t| (t, String::new())).collect::<Vec<_>>();
    let tables = match what {
        Reindex::Index(n) => {
            let Some((s, owner)) = resolve_index_owner(w, env, n)? else {
                let other = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n)?.is_some()
                    || env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), n)?.is_some();
                return Err(if other { view::not_a(&n.name, "index") } else { missing(n) });
            };
            let t = catalog::load(&mut *w, &s, &owner)?.ok_or_else(|| Error::Corruption(format!("index without table \"{s}.{owner}\"")))?;
            let mut list = partitions::index_family(w, &t, &n.name.text)?;
            list.push((t, n.name.text.clone()));
            list
        }
        Reindex::Table(n) => match env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n)? {
            Some(t) => whole(std::iter::once((*t).clone()).chain(partitions::descendants(w, &t)?).collect()),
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
            whole(catalog::load_tables_in(&mut *w, &s.text)?)
        }
        Reindex::Everything { system: true } => Vec::new(),
        Reindex::Everything { system: false } => whole(catalog::load_all(w)?),
    };
    for (mut t, name) in tables {
        env.check_idle(w, &t.schema, &t.name, "REINDEX")?;
        let mut changed = false;
        for i in 0..t.indexes.len() {
            if !name.is_empty() && name != t.indexes[i].name {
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
    if t.is_partitioned() {
        return Ok(()); // drzewa mają indeksy partycji
    }
    // najpierw usuwamy stare drzewo: nowe zajmie jego strony
    catalog::destroy_index_storage(&mut *w, &ix)?;
    ix.compact = ix.is_btree() || !ix.gin.is_empty();
    fill_index(w, env, t, &mut ix)?;
    t.indexes[i] = ix;
    Ok(())
}

/// Nowe drzewo indeksu z istniejących wierszy tabeli.
pub(super) fn fill_index(w: &mut WriteView, env: Env, t: &Table, ix: &mut Index) -> Result<()> {
    if t.is_partitioned() {
        ix.root = 0;
        return Ok(());
    }
    ix.root = catalog::create_index_storage(w, ix)?;
    let ix = &*ix;
    if let Some(spec) = ix.hnsw {
        w.note_unlogged(false);
        let mut builder = hnsw::Builder::new(spec, env.settings.maintenance_work_mem());
        scan_rows(w, t, |w, key, row| {
            for (k, v) in exec::entries_of(w, env, t, ix, &row, key)? {
                builder.push(w, ix, &k, &v)?;
            }
            Ok(())
        })?;
        return builder.finish(w, ix);
    }
    if !ix.gin.is_empty() && ix.compact {
        let mut sorter = super::spill::EntrySorter::new(env.settings.maintenance_work_mem(), w.is_encrypted());
        scan_rows(w, t, |w, key, row| {
            for (term, rk) in checked_entries(w, env, t, ix, &row, key)? {
                sorter.push(term, rk, Vec::new())?;
            }
            Ok(())
        })?;
        let mut entries = sorter.finish()?;
        return gin::build_compact(&mut *w, ix.root, &mut entries);
    }
    let mut sorter = super::spill::EntrySorter::new(env.settings.maintenance_work_mem(), w.is_encrypted());
    scan_rows(w, t, |w, key, row| {
        let list = checked_entries(w, env, t, ix, &row, key)?;
        // przy duplikacie komunikat potrzebuje wiersza; trzymamy tylko klucz wiersza dla indeksu UNIQUE
        for (k, v) in list {
            let rk = if ix.unique { key.to_vec() } else { Vec::new() };
            sorter.push(k, v, rk)?;
        }
        Ok(())
    })?;
    let mut entries = sorter.finish()?;
    let mut tree = BTree::new(&mut *w, Root::Fixed(ix.root));
    while let Some((k, v, row_key)) = entries.next_entry()? {
        if !tree.insert_new(&k, &v)? {
            if !ix.unique {
                // wpis zwykłego indeksu zawiera klucz wiersza, więc powtórzyć się może tylko w uszkodzonej tabeli
                return Err(Error::Corruption(format!("table \"{}\" returns the same row twice", t.name)));
            }
            let row = BTree::new(&mut *w, t.tree())
                .get_with(&row_key, |bytes| super::codec::decode_row(t, &row_key, bytes))?
                .ok_or_else(|| Error::Corruption(format!("row disappeared while building index \"{}\"", ix.name)))?;
            let mut e = sql_err("23505", format!("could not create unique index \"{}\"", ix.name));
            set_detail(&mut e, format!("{} is duplicated.", index_key_text(w, env, t, ix, &row)));
            return Err(e);
        }
    }
    check_duplicates(w, env, t, ix)
}

/// `EXCLUDE` i UNIQUE DEFERRABLE: drzewo przyjmuje powtórzenia, więc istniejące wiersze sprawdzamy osobno (zawsze od razu, jak w PostgreSQL).
fn check_duplicates(w: &mut WriteView, env: Env, t: &Table, ix: &Index) -> Result<()> {
    if !ix.exclude.is_empty() {
        return scan_rows(w, t, |w, _, row| exec::check_exclusion(w, env, t, ix, &row, Moment::Build));
    }
    if ix.defer == Deferral::Never {
        return Ok(());
    }
    let mut seen = std::collections::HashSet::new();
    scan_rows(w, t, |_, _, row| match unique_key_of(&row, ix) {
        Some(key) if !seen.insert(index_prefix(ix, &key)) => Err(duplicated(t, &ix.name, &ix.columns, &row)),
        _ => Ok(()),
    })
}

pub(super) fn destroy_index(w: &mut WriteView, t: &Table, ix: &Index) -> Result<()> {
    if !t.is_partitioned() {
        catalog::destroy_index_storage(&mut *w, ix)?;
    }
    catalog::unregister_index(w, &t.schema, &ix.name)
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
    pub nulls_equal: bool,
    pub opclasses: &'a [Option<Name>],
    pub collations: &'a [Option<ObjectName>],
    pub with: &'a [(Name, Option<String>)],
    pub predicate: Option<&'a (Expr, String)>,
    /// Operatory ograniczenia `EXCLUDE` z miejscem w tekście; puste = zwykły `CREATE INDEX`.
    pub exclude: &'a [(gist::Op, usize)],
}

/// Klasa operatorów części indeksu HNSW: zawsze podana (typy wektorowe nie mają domyślnej, jak w pgvector).
fn hnsw_ops(ty: DataType, opclass: Option<&Name>, pos: usize) -> Result<hnsw::Ops> {
    let Some(n) = opclass else {
        let msg = format!("data type {} has no default operator class for access method \"hnsw\"", ty.shown());
        return Err(sql_err_at("42704", msg, pos));
    };
    match hnsw::Ops::by_name(&n.text) {
        None => Err(sql_err_at("42704", format!("operator class \"{}\" does not exist for access method \"hnsw\"", n.text), n.pos)),
        Some(ops) if !ops.accepts(ty) => {
            Err(sql_err_at("42804", format!("operator class \"{}\" does not accept data type {}", n.text, ty.shown()), n.pos))
        }
        Some(ops) => Ok(ops),
    }
}

/// Klasa operatorów B+drzewa: zwykła dla typu (nic nie zmienia) albo `*_pattern_ops`.
fn btree_class(ty: DataType, n: &Name) -> Result<()> {
    use DataType::*;
    let ty = ty.storage_type();
    let accepts = match n.text.as_str() {
        "text_ops" | "text_pattern_ops" | "varchar_ops" | "varchar_pattern_ops" => matches!(ty, Text | Varchar(_)),
        "bpchar_ops" | "bpchar_pattern_ops" => matches!(ty, Char(_)),
        "int2_ops" => ty == SmallInt,
        "int4_ops" => ty == Integer,
        "int8_ops" => ty == BigInt,
        "oid_ops" => ty == Oid,
        "numeric_ops" => matches!(ty, Numeric(_)),
        "float4_ops" => ty == Real,
        "float8_ops" => ty == Double,
        "bool_ops" => ty == Boolean,
        "bytea_ops" => ty == Bytea,
        "date_ops" => ty == Date,
        "time_ops" => matches!(ty, Time(_)),
        "timestamp_ops" => matches!(ty, Timestamp(_)),
        "timestamptz_ops" => matches!(ty, Timestamptz(_)),
        "interval_ops" => matches!(ty, Interval(..)),
        "uuid_ops" => ty == Uuid,
        "jsonb_ops" => ty == Jsonb,
        "array_ops" => ty.is_array(),
        "enum_ops" => matches!(ty, Enum(_)),
        "record_ops" => ty.is_row(),
        "timetz_ops" => matches!(ty, TimeTz(_)),
        "inet_ops" | "cidr_ops" => matches!(ty, Inet | Cidr),
        "macaddr_ops" => ty == MacAddr,
        "macaddr8_ops" => ty == MacAddr8,
        "money_ops" => ty == Money,
        "range_ops" => matches!(ty, Range(_)),
        "multirange_ops" => matches!(ty, Multirange(_)),
        "tsvector_ops" => ty == TsVector,
        "tsquery_ops" => ty == TsQuery,
        "vector_ops" => matches!(ty, Vector(_)),
        "halfvec_ops" => matches!(ty, HalfVec(_)),
        "sparsevec_ops" => matches!(ty, SparseVec(_)),
        "bit_ops" => matches!(ty, Bit(_)),
        "varbit_ops" => matches!(ty, VarBit(_)),
        "citext_ops" | "citext_pattern_ops" if base_type::is_enabled(BaseKind::Citext) => ty == Base(BaseKind::Citext),
        "btree_hstore_ops" if base_type::is_enabled(BaseKind::Hstore) => ty == Base(BaseKind::Hstore),
        "ltree_ops" if base_type::is_enabled(BaseKind::Ltree) => ty == Base(BaseKind::Ltree),
        _ => return Err(sql_err_at("42704", format!("operator class \"{}\" does not exist for access method \"btree\"", n.text), n.pos)),
    };
    match accepts {
        true => Ok(()),
        false => Err(sql_err_at("42804", format!("operator class \"{}\" does not accept data type {}", n.text, ty.shown()), n.pos)),
    }
}

/// Sortowanie części indeksu z klasą `*_pattern_ops`: po bajtach, więc `LIKE 'abc%'` jest zakresem. Zwykłe teksty i tak leżą w tej kolejności.
/// `own` = sortowanie samej kolumny albo wyrażenia, `given` = z klauzuli `COLLATE`.
fn index_collation(btree: bool, opclass: Option<&Name>, own: &Collation, given: Option<(String, String)>) -> Option<(String, String)> {
    let pattern = btree && opclass.is_some_and(|n| n.text.ends_with("_pattern_ops"));
    let bytes = given.is_none() && *own == Collation::default();
    // `citext_pattern_ops` układa klucze tak jak `citext_ops`
    let bytes = bytes || own.is_fold();
    if pattern && !bytes { Some(("pg_catalog".into(), "C".into())) } else { given }
}

/// Klasa operatorów części indeksu: dla B+drzewa żadna (typ musi mieć kolejność), dla GIN podana albo domyślna.
fn index_ops(gin: bool, ty: DataType, opclass: Option<&Name>, pos: usize) -> Result<Option<Ops>> {
    if !gin {
        no_btree(ty, pos)?;
        if let Some(n) = opclass {
            btree_class(ty, n)?;
        }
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
    match Ops::by_name(&n.text, ty) {
        None => {
            let msg = format!("operator class \"{}\" does not exist for access method \"gin\"", n.text);
            Err(sql_err_at("42704", msg, n.pos))
        }
        Some(Err(())) => {
            Err(sql_err_at("42804", format!("operator class \"{}\" does not accept data type {}", n.text, ty.shown()), n.pos))
        }
        Some(Ok(ops)) => Ok(Some(ops)),
    }
}

fn resolve_index_collation(w: &mut WriteView, search: &[String], non_btree: bool, ty: DataType, coll: Option<&ObjectName>) -> Result<Option<(String, String)>> {
    let Some(n) = coll else {
        return Ok(None);
    };
    if non_btree {
        return Err(sql_err_at("0A000", "collations are not supported by non-btree index methods", n.pos()));
    }
    let resolved = catalog::resolve_collation_in(w, search, n.schema_str(), &n.name.text)?
        .ok_or_else(|| collation::unknown(&n.name))?;
    if !ty.is_collatable() {
        collation::without_collation(ty, &resolved.collation, n.pos())?;
        return Ok(None);
    }
    Ok(Some((resolved.schema, resolved.name)))
}

/// Klasy `gist`, których nazwa nie zaczyna się od `gist_`.
const GIST_CLASSES: [&str; 7] = ["range_ops", "multirange_ops", "tsvector_ops", "point_ops", "box_ops", "poly_ops", "circle_ops"];

/// Klasa operatorów części indeksu GiST: zakresy mają własną, a zwykłe typy te z rozszerzenia `btree_gist`.
fn gist_class(ty: DataType, opclass: Option<&Name>, pos: usize) -> Result<()> {
    use DataType::*;
    storable(ty, pos)?;
    let class = match ty.storage_type() {
        Range(_) => "range_ops",
        Multirange(_) => "multirange_ops",
        SmallInt => "gist_int2_ops",
        Integer => "gist_int4_ops",
        BigInt => "gist_int8_ops",
        Oid | Reg(_) => "gist_oid_ops",
        Numeric(_) => "gist_numeric_ops",
        Real => "gist_float4_ops",
        Double => "gist_float8_ops",
        Boolean => "gist_bool_ops",
        Text | Varchar(_) => "gist_text_ops",
        Char(_) => "gist_bpchar_ops",
        Bytea => "gist_bytea_ops",
        Date => "gist_date_ops",
        Time(_) => "gist_time_ops",
        Timestamp(_) => "gist_timestamp_ops",
        Timestamptz(_) => "gist_timestamptz_ops",
        Interval(..) => "gist_interval_ops",
        Uuid => "gist_uuid_ops",
        Enum(_) => "gist_enum_ops",
        TimeTz(_) => "gist_timetz_ops",
        Inet => "gist_inet_ops",
        Cidr => "gist_cidr_ops",
        MacAddr => "gist_macad_ops",
        MacAddr8 => "gist_macad8_ops",
        Money => "gist_cash_ops",
        Bit(_) => "gist_bit_ops",
        VarBit(_) => "gist_vbit_ops",
        TsVector => "tsvector_ops",
        Geo(GeoKind::Point) => "point_ops",
        Geo(GeoKind::Box) => "box_ops",
        Geo(GeoKind::Polygon) => "poly_ops",
        Geo(GeoKind::Circle) => "circle_ops",
        Base(BaseKind::Hstore) if base_type::is_enabled(BaseKind::Hstore) => GIST_HSTORE,
        Base(BaseKind::Ltree) if base_type::is_enabled(BaseKind::Ltree) => GIST_LTREE,
        Array(a) if a.element() == Base(BaseKind::Ltree) && base_type::is_enabled(BaseKind::Ltree) => GIST_LTREE_ARRAY,
        TsQuery => return Err(sql_err_at("0A000", "GiST indexes on type tsquery are not supported yet", pos)),
        _ => {
            let msg = format!("data type {} has no default operator class for access method \"gist\"", ty.shown());
            return Err(sql_err_at("42704", msg, pos));
        }
    };
    match opclass {
        Some(n) if n.text != class && (n.text.starts_with("gist_") || GIST_CLASSES.contains(&n.text.as_str())) => {
            Err(sql_err_at("42804", format!("operator class \"{}\" does not accept data type {}", n.text, ty.shown()), n.pos))
        }
        Some(n) if n.text != class => {
            Err(sql_err_at("42704", format!("operator class \"{}\" does not exist for access method \"gist\"", n.text), n.pos))
        }
        _ => Ok(()),
    }
}

/// Klasy z rozszerzeń `pg_trgm`, `hstore` i `ltree` istnieją dopiero po ich włączeniu.
fn check_trigram_classes(w: &mut WriteView, method: AccessMethod, opclasses: &[Option<Name>]) -> Result<()> {
    let (trgm, hstore, shown) = match method {
        AccessMethod::Gin => (gin::TRIGRAM_OPS, gin::HSTORE_OPS, "gin"),
        AccessMethod::Gist => (GIST_TRIGRAMS, GIST_HSTORE, "gist"),
        _ => return Ok(()),
    };
    if let Some(n) = opclasses.iter().flatten().find(|n| n.text == trgm)
        && !extension::has_trigrams(w)?
    {
        let e = sql_err_at("42704", format!("operator class \"{trgm}\" does not exist for access method \"{shown}\""), n.pos);
        return Err(e.with_hint("Use CREATE EXTENSION pg_trgm to enable it."));
    }
    if let Some(n) = opclasses.iter().flatten().find(|n| n.text == hstore)
        && !base_type::is_enabled(BaseKind::Hstore)
    {
        let e = sql_err_at("42704", format!("operator class \"{hstore}\" does not exist for access method \"{shown}\""), n.pos);
        return Err(e.with_hint("Use CREATE EXTENSION hstore to enable it."));
    }
    if method == AccessMethod::Gist
        && let Some(n) = opclasses.iter().flatten().find(|n| matches!(n.text.as_str(), GIST_LTREE | GIST_LTREE_ARRAY))
        && !base_type::is_enabled(BaseKind::Ltree)
    {
        let e = sql_err_at("42704", format!("operator class \"{}\" does not exist for access method \"gist\"", n.text), n.pos);
        return Err(e.with_hint("Use CREATE EXTENSION ltree to enable it."));
    }
    Ok(())
}

const GIST_TRIGRAMS: &str = "gist_trgm_ops";
const GIST_HSTORE: &str = "gist_hstore_ops";
const GIST_LTREE: &str = "gist_ltree_ops";
const GIST_LTREE_ARRAY: &str = "gist__ltree_ops";

/// Klasa GIN, której szuka część indeksu `gist`, gdy cały indeks powstanie jako GIN ([`described_index`]).
fn gist_ops(ty: DataType, opclass: Option<&Name>, pos: usize, exclude: bool) -> Result<Option<Ops>> {
    if let Some(n) = opclass.filter(|n| n.text == GIST_HSTORE) {
        if !Ops::Hstore.accepts(ty) {
            return Err(sql_err_at("42804", format!("operator class \"{}\" does not accept data type {}", n.text, ty.shown()), n.pos));
        }
        return Ok(if exclude { None } else { Some(Ops::Hstore) });
    }
    if opclass.is_none() && !exclude && ty.storage_type() == DataType::Base(BaseKind::Hstore) && base_type::is_enabled(BaseKind::Hstore) {
        return Ok(Some(Ops::Hstore));
    }
    if let Some(n) = opclass.filter(|n| matches!(n.text.as_str(), GIST_LTREE | GIST_LTREE_ARRAY)) {
        let ops = if n.text == GIST_LTREE { Ops::Ltree } else { Ops::LtreeArray };
        if !ops.accepts(ty) {
            return Err(sql_err_at("42804", format!("operator class \"{}\" does not accept data type {}", n.text, ty.shown()), n.pos));
        }
        return Ok(if exclude { None } else { Some(ops) });
    }
    if opclass.is_none() && !exclude && base_type::is_enabled(BaseKind::Ltree) {
        let st = ty.storage_type();
        if st == DataType::Base(BaseKind::Ltree) {
            return Ok(Some(Ops::Ltree));
        }
        if st.element() == Some(DataType::Base(BaseKind::Ltree)) {
            return Ok(Some(Ops::LtreeArray));
        }
    }
    let Some(n) = opclass.filter(|n| n.text == GIST_TRIGRAMS) else {
        gist_class(ty, opclass, pos)?;
        return Ok(if exclude { None } else { Ops::default_for(ty) });
    };
    if !Ops::Trigram.accepts(ty) {
        return Err(sql_err_at("42804", format!("operator class \"{}\" does not accept data type {}", n.text, ty.shown()), n.pos));
    }
    // w `EXCLUDE` liczy się sama równość, a tę ma zwykła klasa
    Ok(if exclude { Ops::default_for(ty) } else { Some(Ops::Trigram) })
}

/// Czy metoda indeksu ma dla typu `ty` ten operator (B+drzewo i skróty: tylko równość)?
fn exclusion_op(method: AccessMethod, ty: DataType, (known, pos): (gist::Op, usize)) -> Result<gist::Op> {
    let name = ty.shown();
    let range = ty.range_kind().is_some();
    let exists = match known {
        _ if geofn::is_geo(ty) => geofn::compares_itself(known.text(), ty),
        gist::Op::Overlaps | gist::Op::Adjacent => range || ty.is_array(),
        gist::Op::Same => false,
        gist::Op::Equal | gist::Op::NotEqual => true,
    };
    if !exists {
        return Err(sql_err_at("42883", format!("operator does not exist: {name} {} {name}", known.text()), pos));
    }
    let member = match known {
        gist::Op::Equal | gist::Op::NotEqual if method == AccessMethod::Gist && ty.storage_type() == DataType::TsVector => false,
        _ if geofn::is_geo(ty) => method == AccessMethod::Gist && matches!(known, gist::Op::Overlaps | gist::Op::Same),
        gist::Op::Equal => true,
        _ if method != AccessMethod::Gist => false,
        gist::Op::NotEqual => !range,
        _ => range,
    };
    if member {
        return Ok(known);
    }
    let msg = format!("operator {}({name},{name}) is not a member of the operator family of this index", known.text());
    Err(sql_err_at("42809", msg, pos).with_detail("The exclusion operator must be related to the index operator class for the constraint."))
}

pub fn create_index(w: &mut WriteView, env: Env, name: Option<&Name>, if_not_exists: bool, table: &ObjectName, only: bool, def: IndexDef) -> Result<()> {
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
    let (mut ix, labels) = described_index(w, env, &t, def, table.pos())?;
    ix.name = match name {
        Some(n) => n.text.clone(),
        None => pick_name(w, &t.schema, &t.name, &format!("{}_{}", t.name, labels.join("_")), "idx")?,
    };
    let old = t.clone();
    build_index(w, env, &mut t, ix)?;
    catalog::save_table(w, &t)?;
    if only { Ok(()) } else { partitions::index_added(w, env, &old, &t) }
}

/// Opis indeksu bez nazwy i drzewa, już sprawdzony, oraz nazwy części (do nazwy wymyślanej jak w PostgreSQL).
fn described_index(w: &mut WriteView, env: Env, t: &Table, def: IndexDef, table_pos: usize) -> Result<(Index, Vec<String>)> {
    let IndexDef { unique, method, parts, options, include, nulls_equal, opclasses, collations, with, predicate, exclude } = def;
    let (gin, is_hnsw, is_gist) = (method == AccessMethod::Gin, method == AccessMethod::Hnsw, method == AccessMethod::Gist);
    if is_gist && unique {
        return Err(sql_err_at("0A000", "access method \"gist\" does not support unique indexes", table_pos));
    }
    if gin && unique {
        return Err(sql_err_at("0A000", "access method \"gin\" does not support unique indexes", table_pos));
    }
    if gin && parts.len() > catalog::MAX_GIN_PARTS {
        return Err(sql_err_at("54011", format!("cannot use more than {} columns in an index", catalog::MAX_GIN_PARTS), table_pos));
    }
    if is_hnsw && unique {
        return Err(sql_err_at("0A000", "access method \"hnsw\" does not support unique indexes", table_pos));
    }
    if is_hnsw && parts.len() > 1 {
        return Err(sql_err_at("0A000", "access method \"hnsw\" does not support multicolumn indexes", table_pos));
    }
    if (gin || is_hnsw || is_gist) && options.iter().any(|&(desc, nulls_first)| desc || nulls_first) {
        let m = if gin { "gin" } else if is_gist { "gist" } else { "hnsw" };
        let msg = format!("access method \"{m}\" does not support ASC/DESC or NULLS FIRST/LAST options");
        return Err(sql_err_at("0A000", msg, table_pos));
    }
    if (gin || is_hnsw || is_gist) && !include.is_empty() {
        return Err(sql_err_at("0A000", "INCLUDE is supported only for btree indexes", table_pos));
    }
    let mut virtual_column = None;
    let mut note = |n: &Name| {
        if t.column(&n.text).is_some_and(|c| t.columns[c].is_virtual) {
            virtual_column.get_or_insert(n.pos);
        }
    };
    for p in parts {
        match p {
            IndexPart::Column(n) => note(n),
            IndexPart::Expr { expr, .. } => expr.visit_columns(&mut |_, n| note(n)),
        }
    }
    if let Some(p) = &predicate {
        p.0.visit_columns(&mut |_, n| note(n));
    }
    include.iter().for_each(&mut note);
    if let Some(pos) = virtual_column {
        return Err(sql_err_at("0A000", "indexes on virtual generated columns are not supported", pos));
    }
    let include_cols = included(t, include)?;
    let mut list = Vec::new();
    let mut opts = Vec::new();
    let mut colls = Vec::new();
    let mut labels = Vec::new();
    let mut gin_ops = Vec::new();
    let mut vector_ops = None;
    let mut operators = Vec::new();
    let mut as_gin = None;
    check_trigram_classes(w, method, opclasses)?;
    for (i, ((p, opclass), coll_name)) in parts.iter().zip(opclasses).zip(collations).enumerate() {
        let opt = match exclude.is_empty() {
            true => catalog::KeyOpt { desc: options[i].0, nulls_first: options[i].1 },
            false => catalog::KeyOpt::ASC,
        };
        match p {
            IndexPart::Column(n) => {
                let c = t.column(&n.text).ok_or_else(|| sql_err_at("42703", format!("column \"{}\" does not exist", n.text), n.pos))?;
                let mut ops = None;
                match method {
                    AccessMethod::Hnsw => vector_ops = Some(hnsw_ops(t.columns[c].ty, opclass.as_ref(), n.pos)?),
                    AccessMethod::Gist => {
                        ops = gist_ops(t.columns[c].ty, opclass.as_ref(), n.pos, !exclude.is_empty())?;
                        as_gin = as_gin.or(ops.filter(|o| matches!(o, Ops::TsVector | Ops::Trigram | Ops::Hstore | Ops::Ltree | Ops::LtreeArray)).map(|o| (o, n.pos)));
                    }
                    _ => ops = index_ops(gin, t.columns[c].ty, opclass.as_ref(), n.pos)?,
                }
                if let Some(&op) = exclude.get(i) {
                    operators.push(exclusion_op(method, t.columns[c].ty, op)?);
                }
                let coll = resolve_index_collation(w, env.search_path(), is_hnsw, t.columns[c].ty, coll_name.as_ref())?;
                let coll = index_collation(!gin && !is_hnsw, opclass.as_ref(), &t.columns[c].collation, coll);
                // powtórzona kolumna w indeksie nic nie wnosi
                if !exclude.is_empty() || !list.iter().any(|p| matches!(p, Part::Column(x) if *x == c)) {
                    list.push(Part::Column(c));
                    gin_ops.extend(ops);
                    opts.push(opt);
                    colls.push(coll);
                    labels.push(n.text.clone());
                }
            }
            IndexPart::Expr { expr, text, pos } => {
                let (expr, text) = names::anchored(w, env, &t.schema, &(expr.clone(), text.clone()))?;
                let (_, ty, deriv, _) = {
                    let lookup = CatalogCollations::with_schema(w, &t.schema);
                    catalog::bind_index_expr(t, &expr, false, false, Some(&lookup)).map_err(|e| e.or_at(*pos))?
                };
                let mut ops = None;
                match method {
                    AccessMethod::Hnsw => vector_ops = Some(hnsw_ops(ty, opclass.as_ref(), *pos)?),
                    AccessMethod::Gist => {
                        ops = gist_ops(ty, opclass.as_ref(), *pos, !exclude.is_empty())?;
                        as_gin = as_gin.or(ops.filter(|o| matches!(o, Ops::TsVector | Ops::Trigram | Ops::Hstore | Ops::Ltree | Ops::LtreeArray)).map(|o| (o, *pos)));
                    }
                    _ => ops = index_ops(gin, ty, opclass.as_ref(), *pos)?,
                }
                if let Some(&op) = exclude.get(i) {
                    operators.push(exclusion_op(method, ty, op)?);
                }
                let coll = resolve_index_collation(w, env.search_path(), is_hnsw, ty, coll_name.as_ref())?;
                let own = if coll.is_none() && ty.is_collatable() { deriv.resolve("index expression").unwrap_or_default() } else { Collation::default() };
                let coll = index_collation(!gin && !is_hnsw, opclass.as_ref(), &own, coll);
                if coll.is_none() && ty.is_collatable() {
                    deriv.resolve("index expression")?;
                }
                labels.push(match output_name(&expr) {
                    n if n == "?column?" => "expr".into(),
                    n => n,
                });
                list.push(Part::Expr(IndexExpr::new(text, expr)));
                gin_ops.extend(ops);
                opts.push(opt);
                colls.push(coll);
            }
        }
    }
    let predicate = match predicate {
        Some(e) => {
            let (expr, text) = names::anchored(w, env, &t.schema, e)?;
            catalog::bind_index_expr(t, &expr, true, false, Some(&CatalogCollations::with_schema(w, &t.schema)))?;
            Some(IndexExpr::new(text, expr))
        }
        None => None,
    };
    let mut ix = Index::new(String::new(), unique, false, list, predicate).with_options(opts).with_collations(colls).with_nulls_equal(nulls_equal);
    ix.include = include_cols;
    if let Some((ops, pos)) = as_gin {
        // pełny tekst szuka po słowach, podobieństwo po trójkach znaków, a hstore po kluczach i parach; do tego służy GIN
        let what = match ops {
            Ops::Trigram => "with gist_trgm_ops",
            Ops::Hstore => "on hstore",
            Ops::Ltree => "on ltree",
            Ops::LtreeArray => "on ltree[]",
            _ => "on tsvector",
        };
        if gin_ops.len() != ix.parts.len() {
            return Err(sql_err_at("0A000", format!("GiST indexes {what} together with ranges are not supported yet"), pos));
        }
        routine::warn(format!("USING gist is ignored: an index {what} is built as GIN, which finds the same rows"));
    }
    if gin || as_gin.is_some() {
        ix = ix.with_gin(gin_ops);
    }
    if let Some(ops) = vector_ops {
        ix = ix.with_hnsw(hnsw::options(ops, with)?);
    }
    if is_gist && as_gin.is_none() || !exclude.is_empty() {
        ix = ix.with_gist(operators);
    }
    Ok((bound_index(w, t, ix)?, labels))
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
    partitions::refuse_index_drop(&t, &n.name.text, n.pos())?;
    let old = t.clone();
    let ix = t.indexes.remove(i);
    release_referrers(w, env, &mut t, false, &format!("index {}", n.name.text))?;
    destroy_index(w, &t, &ix)?;
    catalog::save_table(w, &t)?;
    partitions::index_dropped(w, env, &old, &n.name.text)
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
    catalog::save_table(w, &t)?;
    partitions::index_renamed(w, &t, &n.name.text, &new.text)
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
    // kolumna tabeli, do której ta sekwencja należy (`serial`, IDENTITY)
    let owner = catalog::load_all_unbound(&mut *w)?
        .into_iter()
        .filter(|t| t.schema == seq.schema)
        .find_map(|t| t.columns.iter().position(|c| c.sequence.as_ref() == Some(&seq.name)).map(|c| (t, c)));
    if let Some((t, c)) = &owner
        && t.columns[*c].identity.is_some()
    {
        let (table, column) = (&t.name, &t.columns[*c].name);
        let msg = format!("cannot drop sequence {} because column {column} of table {table} requires it", seq.name);
        let hint = format!("You can drop column {column} of table {table} instead.");
        return Err(sql_err_at("2BP01", msg, n.pos()).with_hint(hint));
    }
    let dependents = names::dependents(w, names::Kind::Sequence, &seq.schema, &seq.name)?;
    // `serial` nie ma tekstu DEFAULT: numery bierze wprost ze swojej sekwencji (z własnym DEFAULT już jej nie używa)
    let serial = owner.as_ref().is_some_and(|(t, c)| t.columns[*c].default.is_none());
    if !cascade && (serial || !dependents.is_empty()) {
        let msg = format!("cannot drop sequence {} because other objects depend on it", seq.name);
        return Err(sql_err_at("2BP01", msg, n.pos()).with_hint(CASCADE_HINT));
    }
    routine::drop_list(w, env, &dependents)?;
    if let Some((t, c)) = owner
        && let Some(mut t) = catalog::load(&mut *w, &t.schema, &t.name)?
    {
        t.columns[c].sequence = None;
        catalog::save_table(w, &t)?;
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
/// `false` = nie ma takiej sekwencji (`IF EXISTS`).
pub fn alter_sequence(w: &mut WriteView, env: Env, n: &ObjectName, if_exists: bool, increment: Option<i64>, restart: Option<Option<i64>>) -> Result<bool> {
    let found = match env.shared.objects.resolve_sequence(w, true, env.search_path(), n.schema_str(), &n.name.text) {
        Ok(s) => s,
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(false),
        Err(e) => return Err(e),
    };
    let Some(seq) = found else {
        return no_sequence(n, if_exists).map(|()| false);
    };
    let options = SequenceOptions { increment: increment.unwrap_or(seq.options.increment), ..seq.options };
    let restart = restart.map(|r| r.unwrap_or(options.start));
    if increment.is_some() || restart.is_some() {
        catalog::alter_sequence(w, &env.shared.objects, &seq, options, restart)?;
    }
    Ok(true)
}

/// `ALTER SEQUENCE ... RENAME TO`; zna ją z nazwy też kolumna, do której sekwencja należy.
pub fn rename_sequence(w: &mut WriteView, env: Env, n: &ObjectName, if_exists: bool, new: &Name) -> Result<()> {
    let found = match env.shared.objects.resolve_sequence(w, true, env.search_path(), n.schema_str(), &n.name.text) {
        Ok(s) => s,
        Err(Error::Sql(e)) if e.code == "3F000" && if_exists => return Ok(()),
        Err(e) => return Err(e),
    };
    let Some(seq) = found else {
        return no_sequence(n, if_exists);
    };
    free_name(w, &seq.schema, new, false)?;
    names::moved(w, &Moves::one(Kind::Sequence, [&seq.schema, &seq.name], [&seq.schema, &new.text]))?;
    let tables = catalog::load_all_unbound(&mut *w)?;
    catalog::move_sequence(w, &seq, &seq.schema, &new.text)?;
    for mut t in tables.into_iter().filter(|t| t.schema == seq.schema) {
        if let Some(c) = t.columns.iter_mut().find(|c| c.sequence.as_ref() == Some(&seq.name)) {
            c.sequence = Some(new.text.clone());
            catalog::save_table(w, &t)?;
        }
    }
    Ok(())
}

fn other_schema(pos: usize) -> Error {
    sql_err_at("55000", "sequence must be in same schema as table it is linked to", pos)
}

/// `DEFAULT` kolumny, która ma własną sekwencję. Brak wartości domyślnej znaczy w opisie kolumny „numer z własnej sekwencji” (SERIAL), więc `nextval`
/// tej sekwencji zapisujemy jako brak, a prawdziwy brak – jako `NULL`.
fn settle_default(schema: &str, col: &mut Column) {
    let Some(own) = &col.sequence else { return };
    match &col.default {
        None => col.default = Some((Expr::Null, "NULL".into())),
        Some((_, text)) if col.ty.is_int() && names::takes_from(text, schema, own) => col.default = None,
        _ => {}
    }
}

/// `OWNED BY`: sekwencja znika razem z kolumną, do której należy, i numeruje ją od nowa `TRUNCATE ... RESTART IDENTITY`.
pub fn own_by(w: &mut WriteView, env: Env, n: &ObjectName, owner: &OwnedBy) -> Result<()> {
    let found = env.shared.objects.resolve_sequence(w, true, env.search_path(), n.schema_str(), &n.name.text)?;
    let Some(seq) = found else { return no_sequence(n, false) };
    // najpierw nowy właściciel: błąd w nim nie może zależeć od starego
    let target = match owner {
        None => None,
        Some((table, col)) => {
            let Some(t) = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), table)?.filter(|t| t.materialized.is_none()) else {
                super::comment::require_relation(w, env, table, false)?;
                return Err(sql_err_at("42809", format!("sequence cannot be owned by relation \"{}\"", table.name.text), table.pos()));
            };
            let objects = &env.shared.objects;
            if objects.owner(&mut *w, true, || Object::table(&t))? != objects.owner(&mut *w, true, || Object::sequence(&seq.schema, &seq.name))? {
                return Err(sql_err_at("55000", "sequence must have same owner as table it is linked to", table.pos()));
            }
            if t.schema != seq.schema {
                return Err(other_schema(table.pos()));
            }
            Some((t.name.clone(), column(&t, col)?, col.pos))
        }
    };
    let mut old = catalog::load_all_unbound(&mut *w)?
        .into_iter()
        .filter(|t| t.schema == seq.schema)
        .find_map(|t| t.columns.iter().position(|c| c.sequence.as_ref() == Some(&seq.name)).map(|c| (t, c)));
    if let Some((t, c)) = &old {
        if t.columns[*c].identity.is_some() {
            return Err(sql_err_at("0A000", "cannot change ownership of identity sequence", n.pos())
                .with_detail(format!("Sequence \"{}\" is linked to table \"{}\".", seq.name, t.name)));
        }
        if target.as_ref().is_some_and(|x| (&x.0, x.1) == (&t.name, *c)) {
            return Ok(());
        }
    }
    for table in old.iter().map(|o| &o.0.name).chain(target.iter().map(|x| &x.0)) {
        env.check_unused(w, &seq.schema, table, "ALTER SEQUENCE")?;
    }
    if let Some((t, c)) = &mut old {
        let col = &mut t.columns[*c];
        col.sequence = None;
        match &col.default {
            None => col.default = Some(names::next_value(&seq.name)?),
            Some((Expr::Null, _)) => col.default = None,
            _ => {}
        }
        catalog::save_table(w, t)?;
    }
    if let Some((table, c, pos)) = &target {
        let mut t = catalog::load(&mut *w, &seq.schema, table)?.ok_or_else(|| sql_err("XX000", "table disappeared"))?;
        let col = &mut t.columns[*c];
        if col.sequence.is_some() {
            return Err(sql_err_at("0A000", format!("column \"{}\" already owns a sequence; a second one is not supported yet", col.name), *pos));
        }
        if col.generated {
            return Err(sql_err_at("0A000", format!("generated column \"{}\" cannot own a sequence", col.name), *pos));
        }
        if col.default.is_none()
            && let DataType::Domain(id) = col.ty
            && let Some((_, text)) = domain::current().and_then(|dm| domain::effective_default(&dm, id))
        {
            col.default = Some((super::parser::parse_expr(&text)?, text));
        }
        col.sequence = Some(seq.name.clone());
        settle_default(&seq.schema, col);
        catalog::save_table(w, &t)?;
    }
    let mut seq = (*seq).clone();
    seq.owned = target.is_some();
    catalog::save_sequence_entry(w, &seq)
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
                    let family = std::iter::once((*t).clone()).chain(partitions::descendants(w, &t)?).chain(inherit::descendants(w, &t)?);
                    tables.extend(family.filter(|t| seen.insert(t.id)));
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

    if privileges::reader().is_some() {
        let mut allowed = Vec::with_capacity(tables.len());
        for t in tables {
            match env.shared.objects.allows(&mut *w, env.private, || Object::table(&t), privileges::MAINTAIN)? {
                true => allowed.push(t),
                false => routine::warn(format!("permission denied to vacuum \"{}\", skipping", t.name)),
            }
        }
        tables = allowed;
    }
    let mut any_changed = false;
    // Faza 1: logiczne pakowanie liści B+drzew i przebudowa grafów HNSW z pustymi miejscami.
    for mut t in tables.into_iter().filter(|t| !t.is_partitioned()) {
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
            } else if !t.indexes[i].gin.is_empty() && t.indexes[i].compact {
                if gin::compact(&mut *w, &t.indexes[i])? {
                    any_changed = true;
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

            let all_tables = catalog::load_all(w)?.into_iter().filter(|t| !t.is_partitioned());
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
                for t in all_tables.iter().filter(|t| !t.is_partitioned()) {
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
            CollationDef { schema: schema.clone(), name: coll_name.clone(), comment: None, oid: 0, ..existing }
        } else if resolved.name == "unicode" {
            CollationDef { schema: schema.clone(), name: coll_name.clone(), provider: Provider::Icu, locale: "und".into(), deterministic: true, comment: None, oid: 0 }
        } else if collation::is_builtin_bytewise(&resolved.name) {
            let locale = if resolved.name == "default" { "C.UTF-8".into() } else { resolved.name.clone() };
            CollationDef { schema: schema.clone(), name: coll_name.clone(), provider: Provider::Builtin, locale, deterministic: true, comment: None, oid: 0 }
        } else if let Some(tag) = resolved.name.strip_suffix("-x-icu") {
            CollationDef { schema: schema.clone(), name: coll_name.clone(), provider: Provider::Icu, locale: tag.into(), deterministic: true, comment: None, oid: 0 }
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
        CollationDef { schema, name: coll_name.clone(), provider, locale: loc, deterministic, comment: None, oid: 0 }
    };
    def.compile()?;
    catalog::save_collation(w, &def)?;
    privileges::created(w, &catalog::collation_key(&def.schema, &def.name))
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
        let dep_views: Vec<_> = catalog::load_queries(&mut *w)?
            .into_iter()
            .filter(|v| select_uses_collation(&v.query, target_schema, target))
            .collect();
        let types = catalog::load_all_types(&mut *w)?;
        let on_attribute = |a: &Attribute| a.collation_name.as_deref() == Some(target) && a.collation_schema.as_deref() == Some(target_schema);
        let dep_composites: Vec<CompositeDef> = types.composites.into_iter().filter(|c| c.attributes.iter().any(on_attribute)).collect();
        let dep_domains: Vec<DomainDef> = types
            .domains
            .into_iter()
            .filter(|d| d.collation_name.as_deref() == Some(target) && d.collation_schema.as_deref() == Some(target_schema))
            .collect();
        let dep_ranges = ranges::using(w, &|r| r.collation_name.as_deref() == Some(target) && r.collation_schema.as_deref() == Some(target_schema))?;
        let tables = catalog::load_all_unbound(&mut *w)?;
        let in_table = |t: &Table| t.columns.iter().any(matches_col) || t.indexes.iter().any(|ix| ix.collations.iter().any(matches_ix));
        let dependents = names::dependents(w, names::Kind::Collation, target_schema, target)?;
        if (!dep_views.is_empty() || !dep_domains.is_empty() || !dep_composites.is_empty() || !dep_ranges.is_empty() || !dependents.is_empty() || tables.iter().any(in_table)) && !cascade {
            let msg = format!("cannot drop collation \"{}\" because other objects depend on it", n.name.text);
            return Err(sql_err_at("2BP01", msg, n.pos()).with_hint(CASCADE_HINT));
        }
        for v in dep_views {
            drop_whole_view(w, env, &v.schema, &v.name, v.materialized)?;
        }
        routine::drop_list(w, env, &dependents)?;
        for (schema, name) in dep_domains.iter().map(|d| (&*d.schema, &*d.name)).chain(dep_ranges.iter().map(|r| (r.schema(), r.name()))) {
            if let Some(still) = catalog::load_type(&mut *w, schema, name)? {
                drop_user_type(w, env, still, n.pos(), true, "DROP COLLATION")?;
            }
        }
        for c in dep_composites {
            drop_attributes(w, env, &c, &on_attribute)?;
        }
        drop_columns(w, env, &tables, &matches_col, &|ix| ix.collations.iter().any(matches_ix), "DROP COLLATION")?;
        catalog::drop_collation(w, target_schema, target)?;
    }
    Ok(())
}

fn drop_whole_view(w: &mut WriteView, env: Env, schema: &str, name: &str, materialized: bool) -> Result<()> {
    if catalog::load_view(&mut *w, schema, name)?.is_none() {
        return Ok(()); // zniknął razem z innym
    }
    if schema.is_empty() {
        return catalog::drop_view(w, schema, name); // polityka: nic od niej nie zależy
    }
    let target = ObjectName::qualified(Name { text: schema.to_string(), pos: 0 }, Name { text: name.to_string(), pos: 0 });
    view::drop_views(w, env, &[target], true, true, materialized)
}

/// `CASCADE` przy usuwaniu czegoś, od czego zależy cała tabela. Mogła już zniknąć razem z inną.
pub(super) fn drop_whole_table(w: &mut WriteView, env: Env, schema: &str, table: &str) -> Result<()> {
    if catalog::load_one(&mut *w, schema, table)?.is_none() {
        return Ok(());
    }
    let name = |text: &str| Name { text: text.to_string(), pos: 0 };
    drop_tables(w, env, &[ObjectName::qualified(name(schema), name(table))], true, true)
}

/// Usuwa ze wszystkich tabel kolumny i indeksy, które wskażą `column` i `index` (`DROP TYPE`/`DROP COLLATION ... CASCADE`).
/// `tables` = opisy sprzed usuwania.
fn drop_columns(
    w: &mut WriteView,
    env: Env,
    tables: &[Table],
    column: &dyn Fn(&Column) -> bool,
    index: &dyn Fn(&Index) -> bool,
    command: &str,
) -> Result<()> {
    // widok zmaterializowany nie może stracić samej kolumny, więc znika cały
    for m in tables.iter().filter(|t| t.materialized.is_some() && t.columns.iter().any(column)) {
        drop_whole_view(w, env, &m.schema, &m.name, true)?;
    }
    // kolumny z klucza podziału nie da się usunąć osobno, więc jak w PostgreSQL znika cała tabela
    for t in tables {
        let keyed = |s: &super::partition::Scheme| (0..t.columns.len()).any(|c| column(&t.columns[c]) && s.uses_column(t, c));
        if t.scheme.as_ref().is_some_and(|s| keyed(s)) {
            drop_whole_table(w, env, &t.schema, &t.name)?;
        }
    }
    for old in tables {
        // kaskada poprzedniej tabeli mogła zmienić albo usunąć tę, więc opis trzeba wczytać od nowa
        let Some(mut t) = catalog::load(&mut *w, &old.schema, &old.name)? else { continue };
        if !t.columns.iter().any(column) && !t.indexes.iter().any(index) {
            continue;
        }
        env.check_unused(w, &t.schema, &t.name, command)?;
        rowlock::table(t.id, &t.name)?;
        for c in (0..t.columns.len()).rev() {
            // mogła zniknąć razem z kolumną, z której była liczona
            if t.columns.get(c).is_some_and(column) {
                let name = t.columns[c].name.clone();
                if t.has_family() {
                    partitions::cascade_column(w, env, &mut t, &name)?;
                    continue;
                }
                view::before_drop(w, env, &t.schema, &t.name, Some(&name), true, &[])?;
                drop_column(w, env, &mut t, c, true)?;
            }
        }
        for i in (0..t.indexes.len()).rev() {
            if index(&t.indexes[i]) {
                let ix = t.indexes.remove(i);
                destroy_index(w, &t, &ix)?;
            }
        }
        catalog::save_table(w, &t)?;
    }
    Ok(())
}

fn expr_uses_collation(e: &Expr, schema: &str, name: &str) -> bool {
    match e {
        Expr::Json(j) => j.exprs().any(|x| expr_uses_collation(x, schema, name)),
        Expr::Collate { expr, collation, .. } => {
            (collation.name.text == name && collation.schema_str().is_none_or(|s| s == schema))
                || expr_uses_collation(expr, schema, name)
        }
        Expr::String(_) | Expr::Number(_) | Expr::Boolean(_) | Expr::Null | Expr::Param(_) | Expr::Column { .. } | Expr::WholeRow { .. } | Expr::RowKeys | Expr::CurrentOf(_) => false,
        Expr::And(l) | Expr::Or(l) | Expr::Array(l, _) | Expr::Row(l, _) => l.iter().any(|x| expr_uses_collation(x, schema, name)),
        Expr::Not(x)
        | Expr::Neg(x, _)
        | Expr::Plus(x, _)
        | Expr::IsNull { expr: x, .. }
        | Expr::IsBool { expr: x, .. }
        | Expr::IsUnknown { expr: x, .. }
        | Expr::Named(_, x)
        | Expr::Field { expr: x, .. }
        | Expr::FieldAt { expr: x, .. }
        | Expr::Expand(x)
        | Expr::Cast { expr: x, .. } => expr_uses_collation(x, schema, name),
        Expr::Binary { left, right, .. } | Expr::Distinct { left, right, .. } => {
            expr_uses_collation(left, schema, name) || expr_uses_collation(right, schema, name)
        }
        Expr::Operator { left, right, .. } => left.iter().chain([right]).any(|x| expr_uses_collation(x, schema, name)),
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
                    Subscript::Field(_) => false,
                })
        }
        Expr::Case { operand, whens, otherwise, .. } => {
            operand.iter().chain(otherwise).any(|x| expr_uses_collation(x, schema, name))
                || whens.iter().any(|(w, t)| expr_uses_collation(w, schema, name) || expr_uses_collation(t, schema, name))
        }
        Expr::Scalar(s, _) | Expr::ArraySelect(s, _) | Expr::Exists(s) => select_uses_collation(s, schema, name),
        Expr::SetColumn { select, .. } => select.as_ref().is_some_and(|s| select_uses_collation(s, schema, name)),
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
        From::Table(t) => t.sample.as_ref().is_some_and(|s| s.args.iter().chain(&s.seed).any(|e| expr_uses_collation(e, schema, name))),
        From::Select { select, .. } => select_uses_collation(select, schema, name),
        From::Join { left, right, on, .. } => {
            from_uses_collation(left, schema, name)
                || from_uses_collation(right, schema, name)
                || matches!(on, JoinOn::On(e) if expr_uses_collation(e, schema, name))
        }
        From::Function(f) => {
            let named = |c: &ObjectName| c.name.text == name && c.schema_str().is_none_or(|s| s == schema);
            f.all_args().any(|e| expr_uses_collation(e, schema, name)) || f.all_fields().any(|d| d.collation.as_ref().is_some_and(named))
        }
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
    tsobject::set_path(env.search_path());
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
    match ty.element().unwrap_or(ty) {
        DataType::Enum(id) | DataType::Domain(id) | DataType::Composite(id) => Some(id),
        DataType::Range(RangeKind::User(id)) | DataType::Multirange(RangeKind::User(id)) => Some(id),
        DataType::Base(k) => Some(k.id()),
        _ => None,
    }
}

pub fn create_type(w: &mut WriteView, env: Env, name: &ObjectName, labels: &[String]) -> Result<()> {
    let schema = target_schema(w, env, name)?;
    if catalog::type_name_taken(&mut *w, &schema, &name.name.text)? {
        return Err(sql_err_at("42710", format!("type \"{}\" already exists", name.name.text), name.name.pos));
    }
    may_name_type(&name.name.text, name.name.pos)?;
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
    let def = EnumDef { id, schema, name: name.name.text.clone(), next_label_id, labels: built, comment: None, oid: 0 };
    catalog::save_enum(w, &def)?;
    privileges::created(w, &catalog::type_key(&def.schema, &def.name))?;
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
    if let UserType::Range(_) | UserType::Multirange(_) = &ut
        && let AlterTypeAction::RenameTo(to) = action
    {
        if catalog::type_name_taken(&mut *w, ut.schema(), &to.text)? {
            return Err(sql_err_at("42710", format!("type \"{}\" already exists", to.text), to.pos));
        }
        return ranges::relocate(w, env, &ut, ut.schema(), to);
    }
    if let UserType::Base(_) = &ut
        && let AlterTypeAction::RenameTo(to) = action
    {
        return Err(sql_err_at("0A000", format!("cannot rename type {} because it belongs to an extension", ut.display_name()), to.pos));
    }
    if let UserType::Composite(def) = &ut {
        return alter_composite(w, env, name, def, action);
    }
    if matches!(action, AlterTypeAction::RenameAttribute { .. } | AlterTypeAction::Attributes(_)) {
        return Err(sql_err_at("42809", format!("\"{}\" is not a composite type", name.name.text), name.pos()));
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
                rebuild_type_indexes(w, env, &|t| t == DataType::Enum(def.id))?;
                return Ok(());
            }
            catalog::save_enum(w, &def)?;
            refresh_enums(w, env)?;
            routine::rebuild_label_indexes(w, env)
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
            super::labels::renamed(w, env, &def, old, new)?;
            let mut l = (*def.labels[idx]).clone();
            l.label = new.clone();
            def.labels[idx] = Arc::new(l);
            catalog::save_enum(w, &def)?;
            refresh_enums(w, env)?;
            routine::rebuild_label_indexes(w, env)
        }
        AlterTypeAction::RenameTo(new_name) => {
            if def.name == new_name.text {
                return Ok(());
            }
            if catalog::type_name_taken(&mut *w, &def.schema, &new_name.text)? {
                return Err(sql_err_at("42710", format!("type \"{}\" already exists", new_name.text), new_name.pos));
            }
            view::before_type_rename(w, env, &def.schema, &def.name, &new_name.text)?;
            move_type(w, &UserType::Enum(Arc::new(def.clone())), &def.schema, &new_name.text)?;
            refresh_enums(w, env)
        }
        AlterTypeAction::RenameAttribute { .. } | AlterTypeAction::Attributes(_) => unreachable!("handled above"),
    }
}

/// Buduje od nowa klucze główne i indeksy na wartościach typu, o który pyta `changed` (także w środku typu złożonego): po zmianie
/// kolejności etykiet albo atrybutów te same wartości mają inne klucze. GIN `array_ops` haszuje numer etykiety, więc zależy tylko od
/// atrybutów.
fn rebuild_type_indexes(w: &mut WriteView, env: Env, changed_type: &dyn Fn(DataType) -> bool) -> Result<()> {
    let tables = catalog::load_all(w)?;
    for mut t in tables {
        let uses = |c: usize| t.columns[c].ty.holds(changed_type);
        let pk_uses = t.primary_key.iter().any(|&c| uses(c));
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
            let types = || (0..ix.parts.len()).map(|i| ix.part_type(&t, i));
            if !ix.is_btree() && !ix.gist && !types().any(|ty| ty.element().is_some_and(DataType::is_row)) {
                continue;
            }
            let col_uses = types().any(|ty| ty.holds(changed_type));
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

// ---------------------------------------------------------------- typy złożone (0.12.0, 24b)

fn attribute(w: &mut WriteView, env: Env, spec: &AttributeSpec, number: u32) -> Result<Attribute> {
    let (ty, _) = resolve_type_name(w, env, &spec.ty)?;
    storable(ty, spec.name.pos)?;
    let (collation_schema, collation_name, collation) = resolve_column_collation(w, env.search_path(), ty, spec.collation.as_ref())?;
    Ok(Attribute { number, name: spec.name.text.clone(), ty, collation_schema, collation_name, collation, comment: None })
}

/// Sprawdza, że można utworzyć typ o tej nazwie.
pub(super) fn free_type_name(w: &mut WriteView, schema: &str, name: &Name) -> Result<()> {
    if catalog::type_name_taken(&mut *w, schema, &name.text)? {
        return Err(sql_err_at("42710", format!("type \"{}\" already exists", name.text), name.pos));
    }
    may_name_type(&name.text, name.pos)
}

pub fn create_composite(w: &mut WriteView, env: Env, name: &ObjectName, specs: &[AttributeSpec]) -> Result<()> {
    let schema = target_schema(w, env, name)?;
    free_type_name(w, &schema, &name.name)?;
    if specs.len() > composite::MAX_ATTRIBUTES {
        return Err(sql_err("54011", format!("tables can have at most {} columns", composite::MAX_ATTRIBUTES)));
    }
    let mut attributes: Vec<Attribute> = Vec::with_capacity(specs.len());
    for (i, s) in specs.iter().enumerate() {
        if attributes.iter().any(|a| a.name == s.name.text) {
            return Err(sql_err_at("42701", format!("column \"{}\" specified more than once", s.name.text), s.name.pos));
        }
        attributes.push(attribute(w, env, s, i as u32 + 1)?);
    }
    let id = catalog::alloc_type_id(w, &env.shared.objects)?;
    let next_number = attributes.len() as u32 + 1;
    let key = catalog::type_key(&schema, &name.name.text);
    catalog::save_composite(w, &CompositeDef { id, schema, name: name.name.text.clone(), attributes, next_number, comment: None, oid: 0 })?;
    privileges::created(w, &key)?;
    refresh_types(w, env)
}

fn alter_composite(w: &mut WriteView, env: Env, name: &ObjectName, old: &CompositeDef, action: &AlterTypeAction) -> Result<()> {
    let actions = match action {
        AlterTypeAction::AddValue { .. } | AlterTypeAction::RenameValue { .. } => {
            return Err(sql_err_at("42809", format!("\"{}\" is not an enum", name.name.text), name.pos()));
        }
        AlterTypeAction::RenameTo(to) => {
            if catalog::type_name_taken(&mut *w, &old.schema, &to.text)? {
                return Err(sql_err_at("42710", format!("type \"{}\" already exists", to.text), to.pos));
            }
            view::before_type_rename(w, env, &old.schema, &old.name, &to.text)?;
            move_type(w, &UserType::Composite(Arc::new(old.clone())), &old.schema, &to.text)?;
            return refresh_types(w, env);
        }
        AlterTypeAction::RenameAttribute { old: from, new } => {
            let mut def = old.clone();
            let i = def.position(&from.text).ok_or_else(|| sql_err_at("42703", format!("column \"{}\" does not exist", from.text), from.pos))?;
            if def.position(&new.text).is_some() {
                return Err(sql_err_at("42701", format!("column \"{}\" of relation \"{}\" already exists", new.text, def.name), new.pos));
            }
            super::labels::attribute_renamed(w, env, def.id, &from.text, &new.text)?;
            def.attributes[i].name = new.text.clone();
            catalog::save_composite(w, &def)?;
            refresh_types(w, env)?;
            return verify_uses(w, env, &def);
        }
        AlterTypeAction::Attributes(list) => list,
    };
    ranges::check_attributes(w, old.id, &old.name)?;
    let mut def = old.clone();
    for a in actions {
        let missing = |n: &Name| sql_err_at("42703", format!("column \"{}\" of relation \"{}\" does not exist", n.text, old.name), n.pos);
        match a {
            AttributeAction::Add(spec) => {
                if def.position(&spec.name.text).is_some() {
                    let msg = format!("column \"{}\" of relation \"{}\" already exists", spec.name.text, def.name);
                    return Err(sql_err_at("42701", msg, spec.name.pos));
                }
                if def.attributes.len() >= composite::MAX_ATTRIBUTES {
                    return Err(sql_err("54011", format!("tables can have at most {} columns", composite::MAX_ATTRIBUTES)));
                }
                let added = attribute(w, env, spec, def.next_number)?;
                not_inside_itself(&def, &added, spec.name.pos)?;
                def.next_number = def.next_number.checked_add(1).ok_or_else(|| sql_err("54000", "attribute number limit exceeded"))?;
                def.attributes.push(added);
            }
            AttributeAction::Drop { name, if_exists, .. } => match def.position(&name.text) {
                Some(i) => drop(def.attributes.remove(i)),
                None if *if_exists => {}
                None => return Err(missing(name)),
            },
            AttributeAction::Alter(spec) => {
                let i = def.position(&spec.name.text).ok_or_else(|| missing(&spec.name))?;
                let users = catalog::load_all_unbound(&mut *w)?;
                let used = |t: &Table| t.columns.iter().find(|c| c.ty.holds(&|t| t == DataType::Composite(def.id))).map(|c| c.name.clone());
                if let Some((t, c)) = users.iter().find_map(|t| Some((t.name.as_str(), used(t)?))) {
                    return Err(sql_err_at("0A000", format!("cannot alter type \"{}\" because column \"{t}.{c}\" uses it", def.name), spec.name.pos));
                }
                // nowy numer: wartość sprzed zmiany (np. w zmiennej funkcji) nie może trafić do pliku jako wartość nowego typu
                let changed = attribute(w, env, spec, def.next_number)?;
                not_inside_itself(&def, &changed, spec.name.pos)?;
                def.next_number = def.next_number.checked_add(1).ok_or_else(|| sql_err("54000", "attribute number limit exceeded"))?;
                def.attributes[i] = Attribute { comment: def.attributes[i].comment.take(), ..changed };
            }
        }
    }
    replace_composite(w, env, &def)
}

/// Zapisuje zmienioną listę atrybutów. Wierszy nie przepisuje: atrybuty mają w nich stałe numery.
fn replace_composite(w: &mut WriteView, env: Env, def: &CompositeDef) -> Result<()> {
    let holds = |t: DataType| t == DataType::Composite(def.id);
    for t in catalog::load_all_unbound(&mut *w)?.iter().filter(|t| t.columns.iter().any(|c| c.ty.holds(&holds))) {
        env.check_unused(w, &t.schema, &t.name, "ALTER TYPE")?;
        rowlock::table(t.id, &t.name)?;
    }
    if let Some(UserType::Composite(old)) = catalog::load_type(&mut *w, &def.schema, &def.name)? {
        partitions::check_attributes(w, &old, def)?;
    }
    catalog::save_composite(w, def)?;
    refresh_types(w, env)?;
    verify_uses(w, env, def)?;
    rebuild_type_indexes(w, env, &holds)?;
    partitions::recheck(w, env, &|_| true)
}

/// Czy widoki i zapisane wyrażenia dalej działają po zmianie atrybutów?
fn verify_uses(w: &mut WriteView, env: Env, def: &CompositeDef) -> Result<()> {
    super::labels::verify(w, env).map_err(|e| match e {
        Error::Sql(s) => sql_err("2BP01", format!("cannot alter type {} because other objects depend on it", def.display_name())).with_detail(s.message),
        e => e,
    })
}

fn not_inside_itself(def: &CompositeDef, a: &Attribute, pos: usize) -> Result<()> {
    if a.ty.holds(&|t| t == DataType::Composite(def.id)) {
        return Err(sql_err_at("42P16", format!("composite type {} cannot be made a member of itself", def.display_name()), pos));
    }
    Ok(())
}

/// `CASCADE` przy usuwaniu typu albo sortowania: typ złożony traci atrybuty, które go używają.
fn drop_attributes(w: &mut WriteView, env: Env, def: &CompositeDef, gone: &dyn Fn(&Attribute) -> bool) -> Result<()> {
    let Some(UserType::Composite(now)) = catalog::load_type(&mut *w, &def.schema, &def.name)? else { return Ok(()) };
    let old = (*now).clone();
    let mut now = old.clone();
    now.attributes.retain(|a| !gone(a));
    // zakres z końcami tego typu straciłby kolejność, więc znika
    for r in ranges::using(w, &|r| r.subtype.holds(&|t| t == DataType::Composite(def.id)))? {
        if let Some(still) = catalog::load_type(&mut *w, r.schema(), r.name())? {
            drop_user_type(w, env, still, 0, true, "DROP TYPE")?;
        }
    }
    for t in partitions::blocked(w, &old, &now)? {
        drop_whole_table(w, env, &t.schema, &t.name)?;
    }
    replace_composite(w, env, &now)
}

fn move_attribute_collations(def: &mut CompositeDef, to: NewHome) -> bool {
    let mut moved = false;
    for a in &mut def.attributes {
        moved |= move_collation(&mut a.collation_schema, a.collation_name.as_deref(), to);
    }
    moved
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
    may_name_type(&name.name.text, name.name.pos)?;
    let (base_type, _) = resolve_type_name(w, env, ty)?;
    if base_type.element().unwrap_or(base_type) == DataType::Record {
        return Err(sql_err_at("42804", format!("\"{}\" is not a valid base type for a domain", base_type.shown()), name.name.pos));
    }
    storable(base_type, name.name.pos)?;
    let root_type = base_type.unwrap_domain();
    let (collation_schema, collation_name, coll) = resolve_column_collation(w, env.search_path(), base_type, collation)?;
    let default = default.map(|e| names::anchored_default(w, env, &schema, e, root_type)).transpose()?;
    if let Some((e, _)) = &default {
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
        default: default.map(|(_, s)| s),
        checks: Vec::new(),
        comment: None,
        oid: 0,
    };
    let mut used_names = HashSet::new();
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
        let expr_sql = names::anchor(w, env, &def.schema, expr_sql)?.unwrap_or_else(|| expr_sql.clone());
        let lookup = Session::new(w, &env.shared.objects, true, false).with_stored_path(&def.schema);
        domain::bind_check_expr(Some(&lookup), &def, &expr_sql, zone::Literals::Stored)?;
        def.checks.push(DomainCheck { name: cname, expr: expr_sql, validated: true, comment: None, oid: 0 });
    }
    catalog::save_domain(w, &def)?;
    privileges::created(w, &catalog::type_key(&def.schema, &def.name))?;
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
    move_type(w, &UserType::Domain(Arc::new(def.clone())), &def.schema, &new_name.text)?;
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
        // jak w PostgreSQL: wartości schowanych w typie złożonym nie sprawdzamy, tylko odmawiamy
        if let Some(c) = t.columns.iter().find(|c| !matches_ty(c.ty) && c.ty.holds(&matches_ty)) {
            return Err(sql_err("0A000", format!("cannot alter type \"{}\" because column \"{}.{}\" uses it", def.name, t.name, c.name)));
        }
        if cols.is_empty() {
            continue;
        }
        env.check_unused(w, &t.schema, &t.name, "ALTER DOMAIN")?;
        let bound = match check_constraint {
            Some(chk) => {
                let lookup = Session::new(w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_plain_operators();
                Some(domain::bind_check_expr(Some(&lookup), def, &chk.expr, zone::Literals::Utc)?)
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
            let (e, txt) = names::anchored(w, env, &def.schema, &(e.clone(), txt.clone()))?;
            check_default(w, env, &e, &def.name, def.root_type, true, &def.schema)?;
            def.default = Some(txt);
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
                routine::rebuild_domain_indexes(w, env)?;
            }
            Ok(())
        }
        AlterDomainAction::DropNotNull => {
            def.not_null = false;
            catalog::save_domain(w, &def)?;
            refresh_types(w, env)?;
            routine::rebuild_domain_indexes(w, env)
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
            refresh_types(w, env)?;
            routine::rebuild_domain_indexes(w, env)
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
                    routine::rebuild_domain_indexes(w, env)?;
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
                let expr_sql = names::anchor(w, env, &def.schema, expr_sql)?.unwrap_or_else(|| expr_sql.clone());
                let lookup = Session::new(w, &env.shared.objects, true, false).with_stored_path(&def.schema);
                domain::bind_check_expr(Some(&lookup), &def, &expr_sql, zone::Literals::Stored)?;
                let chk = DomainCheck { name: cname, expr: expr_sql, validated: !not_valid, comment: None, oid: 0 };
                if !not_valid {
                    validate_domain_in_tables(w, env, &def, false, Some(&chk))?;
                }
                def.checks.push(chk);
                catalog::save_domain(w, &def)?;
                refresh_types(w, env)?;
                routine::rebuild_domain_indexes(w, env)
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
        let member = match &ut {
            UserType::Composite(c) => Some(c.oid),
            UserType::Base(b) => Some(b.oid),
            _ => None,
        };
        if let Some(oid) = member {
            extension::check_drop_member(&mut *w, extension::Member::Type, oid, || format!("type {}", ut.display_name()))?;
        }
        drop_user_type(w, env, ut, n.pos(), cascade, "DROP TYPE")?;
    }
    Ok(())
}

pub(super) fn drop_user_type(w: &mut WriteView, env: Env, ut: UserType, pos: usize, cascade: bool, cmd: &str) -> Result<()> {
    let id = ut.id();
    // zakres ma dwie nazwy: własną i swojego wielozakresu
    let named: Vec<(String, String)> = match &ut {
        UserType::Multirange(r) => {
            let msg = format!("cannot drop type {} because type {} requires it", r.display_name(true), r.display_name(false));
            return Err(sql_err_at("2BP01", msg, pos).with_hint(format!("You can drop type {} instead.", r.display_name(false))));
        }
        UserType::Range(r) => [false, true].map(|m| (r.schema_of(m).to_string(), r.name_of(m).to_string())).into(),
        ut => vec![(ut.schema().to_string(), ut.name().to_string())],
    };
    let matches_col = |c: &Column| raw_user_type_id_of(c.ty) == Some(id);
    let types = catalog::load_all_types(&mut *w)?;
    let dep_domains: Vec<DomainDef> =
        types.domains.into_iter().filter(|d| d.id != id && raw_user_type_id_of(d.base_type) == Some(id)).collect();
    let on_attribute = |a: &Attribute| raw_user_type_id_of(a.ty) == Some(id);
    let dep_composites: Vec<CompositeDef> = types.composites.into_iter().filter(|c| c.attributes.iter().any(on_attribute)).collect();
    let dep_views: Vec<_> = catalog::load_queries(&mut *w)?
        .into_iter()
        .filter(|v| {
            v.columns.iter().any(|c| raw_user_type_id_of(c.data_type) == Some(id))
                || named.iter().any(|(s, n)| select_uses_type(&v.query, s, n))
        })
        .collect();
    let tables = catalog::load_all_unbound(&mut *w)?;
    let table_depends = tables.iter().any(|t| t.columns.iter().any(matches_col));
    let mut dependents = Vec::new();
    for (s, n) in &named {
        for d in names::dependents(w, names::Kind::Type, s, n)? {
            if !dependents.contains(&d) {
                dependents.push(d);
            }
        }
    }
    let dep_ranges = ranges::using(w, &|r| r.id != id && raw_user_type_id_of(r.subtype) == Some(id))?;
    let dep_funcs: Vec<_> = catalog::load_all_functions(&mut *w)?
        .into_iter()
        .filter(|f| {
            f.params.iter().any(|p| raw_user_type_id_of(p.ty) == Some(id))
                || matches!(f.return_type, ReturnType::Value(ty) if raw_user_type_id_of(ty) == Some(id))
                || f.outs.iter().any(|(_, ty)| raw_user_type_id_of(*ty) == Some(id))
                || f.aggregate().is_some_and(|d| raw_user_type_id_of(d.state) == Some(id))
                || f.row_of.as_ref().is_some_and(|r| named.contains(r))
        })
        .collect();
    let dep_operators: Vec<_> = operator::load(&mut *w)?
        .into_iter()
        .filter(|o| o.types().into_iter().chain([o.returns]).any(|t| raw_user_type_id_of(t) == Some(id)))
        .collect();
    if (!dep_operators.is_empty() || !dep_domains.is_empty() || !dep_composites.is_empty() || !dep_ranges.is_empty() || !dep_views.is_empty() || table_depends || !dependents.is_empty() || !dep_funcs.is_empty()) && !cascade {
        let what = match ut {
            UserType::Domain(_) => "domain",
            _ => "type",
        };
        let msg = format!("cannot drop {what} {} because other objects depend on it", ut.display_name());
        return Err(sql_err_at("2BP01", msg, pos).with_hint(CASCADE_HINT));
    }
    for (schema, name) in dep_domains.iter().map(|d| (&*d.schema, &*d.name)).chain(dep_ranges.iter().map(|r| (r.schema(), r.name()))) {
        if let Some(still) = catalog::load_type(&mut *w, schema, name)? {
            drop_user_type(w, env, still, pos, true, cmd)?;
        }
    }
    for c in dep_composites {
        drop_attributes(w, env, &c, &on_attribute)?;
    }
    for o in dep_operators {
        // poprzedni mógł pociągnąć ten za sobą
        if operator::load(&mut *w)?.iter().any(|x| x.key() == o.key()) {
            operator::drop_with_dependents(w, env, &o, true)?;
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
        drop_whole_view(w, env, &v.schema, &v.name, v.materialized)?;
    }
    routine::drop_list(w, env, &dependents)?;
    drop_columns(w, env, &tables, &matches_col, &|_| false, cmd)?;
    match ut {
        UserType::Enum(def) => catalog::drop_enum(w, &def)?,
        UserType::Domain(def) => catalog::drop_domain(w, &def)?,
        UserType::Composite(def) => catalog::drop_composite(w, &def)?,
        UserType::Range(def) | UserType::Multirange(def) => catalog::drop_range(w, &def)?,
        UserType::Base(def) => catalog::drop_base(w, &def)?,
    }
    refresh_types(w, env)
}

fn type_name_matches(ty: &TypeName, schema: &str, name: &str) -> bool {
    matches!(ty, TypeName::Custom { name: n, .. } if n.name.text == name && n.schema_str().is_none_or(|s| s == schema))
}

fn expr_uses_type(e: &Expr, schema: &str, name: &str) -> bool {
    match e {
        Expr::Json(j) => {
            j.returning.as_ref().is_some_and(|t| type_name_matches(t, schema, name)) || j.exprs().any(|x| expr_uses_type(x, schema, name))
        }
        Expr::Cast { expr, to, .. } => type_name_matches(to, schema, name) || expr_uses_type(expr, schema, name),
        Expr::String(_) | Expr::Number(_) | Expr::Boolean(_) | Expr::Null | Expr::Param(_) | Expr::Column { .. } | Expr::WholeRow { .. } | Expr::RowKeys | Expr::CurrentOf(_) => false,
        Expr::And(l) | Expr::Or(l) | Expr::Array(l, _) | Expr::Row(l, _) => l.iter().any(|x| expr_uses_type(x, schema, name)),
        Expr::Not(x)
        | Expr::Neg(x, _)
        | Expr::Plus(x, _)
        | Expr::IsNull { expr: x, .. }
        | Expr::IsBool { expr: x, .. }
        | Expr::IsUnknown { expr: x, .. }
        | Expr::Named(_, x)
        | Expr::Field { expr: x, .. }
        | Expr::FieldAt { expr: x, .. }
        | Expr::Expand(x)
        | Expr::Collate { expr: x, .. } => expr_uses_type(x, schema, name),
        Expr::Binary { left, right, .. } | Expr::Distinct { left, right, .. } => {
            expr_uses_type(left, schema, name) || expr_uses_type(right, schema, name)
        }
        Expr::Operator { left, right, .. } => left.iter().chain([right]).any(|x| expr_uses_type(x, schema, name)),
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
                    Subscript::Field(_) => false,
                })
        }
        Expr::Case { operand, whens, otherwise, .. } => {
            operand.iter().chain(otherwise).any(|x| expr_uses_type(x, schema, name))
                || whens.iter().any(|(w, t)| expr_uses_type(w, schema, name) || expr_uses_type(t, schema, name))
        }
        Expr::Scalar(s, _) | Expr::ArraySelect(s, _) | Expr::Exists(s) => select_uses_type(s, schema, name),
        Expr::SetColumn { select, .. } => select.as_ref().is_some_and(|s| select_uses_type(s, schema, name)),
        Expr::Quantified { expr, select, .. } => expr_uses_type(expr, schema, name) || select_uses_type(select, schema, name),
        Expr::QuantifiedArray { expr, array, .. } => expr_uses_type(expr, schema, name) || expr_uses_type(array, schema, name),
        Expr::Window { call, over, .. } => {
            expr_uses_type(call, schema, name)
                || over.partition.iter().chain(over.order.iter().map(|o| &o.expr)).any(|x| expr_uses_type(x, schema, name))
        }
        Expr::Call { schema: Some(s), name: n, .. } if s.text == schema && n == name => true, // konstruktor zakresu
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
        From::Table(t) => t.sample.as_ref().is_some_and(|s| s.args.iter().chain(&s.seed).any(|e| expr_uses_type(e, schema, name))),
        From::Select { select, .. } => select_uses_type(select, schema, name),
        From::Join { left, right, on, .. } => {
            from_uses_type(left, schema, name)
                || from_uses_type(right, schema, name)
                || matches!(on, JoinOn::On(e) if expr_uses_type(e, schema, name))
        }
        From::Function(f) => {
            let constructor = |f: &FuncRef| f.name.name.text == name && f.name.schema_str() == Some(schema);
            constructor(f) || f.others.iter().any(constructor) || f.types().any(|t| type_name_matches(t, schema, name)) || f.all_args().any(|e| expr_uses_type(e, schema, name))
        }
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
