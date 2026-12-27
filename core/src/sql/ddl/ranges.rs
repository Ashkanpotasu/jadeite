//! Własne typy zakresów (0.14.0, 26f2): `CREATE TYPE ... AS RANGE` i zmiana nazwy albo schematu. Usuwanie jest wspólne dla wszystkich typów
//! ([`super::drop_user_type`]). Opis typu: [`super::super::range_type`].

use super::super::ast::{CreateRange, Name, ObjectName, ReturnType, Volatility};
use super::super::catalog::{self, UserType};
use super::super::collation::Collation;
use super::super::domain;
use super::super::exec::Env;
use super::super::names::{self, Kind, Moves};
use super::super::pg;
use super::super::privileges;
use super::super::range_type::{RangeDef, default_multi_name};
use super::super::types::DataType;
use super::super::view;
use super::{btree_class, no_btree, refresh_types, resolve_column_collation, resolve_type_name, storable, target_schema};
use crate::error::{Result, sql_err, sql_err_at};
use crate::pager::WriteView;
use crate::sync::Arc;

pub fn create(w: &mut WriteView, env: Env, c: &CreateRange) -> Result<()> {
    let name = &c.name;
    let taken = |n: &str, pos: usize| sql_err_at("42710", format!("type \"{n}\" already exists"), pos);
    let schema = target_schema(w, env, name)?;
    if catalog::type_name_taken(&mut *w, &schema, &name.name.text)? {
        return Err(taken(&name.name.text, name.pos()));
    }
    super::may_name_type(&name.name.text, name.pos())?;
    let (subtype, _) = resolve_type_name(w, env, &c.subtype)?;
    let subtype = subtype.general();
    // schemat wielozakresu sprawdzany tu, tak jak w PostgreSQL: przed resztą opcji
    let multi_schema = match &c.multirange {
        Some(m) => target_schema(w, env, m)?,
        None => schema.clone(),
    };
    if subtype.element().unwrap_or(subtype) == DataType::Record {
        return Err(sql_err_at("42804", format!("range subtype cannot be {}", subtype.shown()), name.pos()));
    }
    storable(subtype, name.pos())?;
    match &c.opclass {
        Some(o) => btree_class(subtype, &o.name)?,
        None => no_btree(subtype, name.pos())
            .map_err(|e| e.with_hint("You must specify an operator class for the range type or define a default operator class for the subtype."))?,
    }
    let (collation_schema, collation_name, collation) = collation(w, env, subtype, c.collation.as_ref())?;
    if c.canonical.is_some() {
        return Err(sql_err_at("42P17", "cannot specify a canonical function without a pre-created shell type", name.pos())
            .with_hint("Create the type as a shell type, then create its canonicalization function, then do a full CREATE TYPE."));
    }
    if let Some(f) = &c.diff {
        check_diff(w, env, f, subtype)?;
    }
    let multi_name = match &c.multirange {
        // `multirange_type_name = int`: jak w PostgreSQL nazwa nie może zasłonić typu wbudowanego w tym samym schemacie, a zwykły schemat go nie ma
        Some(m) => m.name.text.clone(),
        None => default_multi_name(&name.name.text),
    };
    super::may_name_type(&multi_name, c.multirange.as_ref().unwrap_or(name).pos())?;
    let own = multi_schema == schema && multi_name == name.name.text;
    if own || catalog::type_name_taken(&mut *w, &multi_schema, &multi_name)? {
        let e = taken(&multi_name, c.multirange.as_ref().unwrap_or(name).pos());
        if c.multirange.is_some() {
            return Err(e);
        }
        return Err(e
            .with_detail(format!("Failed while creating a multirange type for type \"{}\".", name.name.text))
            .with_hint("You can manually specify a multirange type name using the \"multirange_type_name\" attribute."));
    }
    no_function(w, &schema, &name.name)?;
    no_function(w, &multi_schema, &Name { text: multi_name.clone(), pos: name.pos() })?;
    let id = catalog::alloc_type_id(w, &env.shared.objects)?;
    let name = name.name.text.clone();
    let def = RangeDef {
        id, schema, name, subtype, collation_schema, collation_name, collation, multi_schema, multi_name, comment: None, multi_comment: None, oid: 0, multi_oid: 0,
    };
    catalog::save_range(w, &def)?;
    privileges::created(w, &catalog::type_key(&def.schema, &def.name))?;
    refresh_types(w, env)
}

/// Sortowanie końców: podane w `collation`, inaczej to z domeny, na której stoi zakres.
fn collation(w: &mut WriteView, env: Env, subtype: DataType, given: Option<&ObjectName>) -> Result<(Option<String>, Option<String>, Collation)> {
    if let Some(n) = given {
        if !subtype.storage_type().is_collatable() {
            return Err(sql_err_at("42809", "range collation specified but subtype does not support collation", n.pos()));
        }
        return resolve_column_collation(w, env.search_path(), subtype.storage_type(), given);
    }
    Ok(match (subtype, domain::current()) {
        (DataType::Domain(id), Some(map)) => domain::effective_collation(&map, id),
        _ => (None, None, Collation::default()),
    })
}

/// `subtype_diff`: funkcja `(typ, typ) -> double precision`, niezmienna.
fn check_diff(w: &mut WriteView, env: Env, f: &ObjectName, subtype: DataType) -> Result<()> {
    let shown = match f.schema_str() {
        Some(s) => format!("{s}.{}", f.name.text),
        None => f.name.text.clone(),
    };
    let shown = format!("{shown}({0}, {0})", subtype.shown());
    let wrong = |what: &str| Err(sql_err_at("42P17", format!("range subtype diff function {shown} must {what}"), f.pos()));
    const DOUBLE: &str = "return type double precision";
    if f.schema_str().is_none_or(|s| s == pg::PG_CATALOG) {
        let ty = subtype.storage_type().udt_name();
        if pg::subtype_diffs().any(|(n, t)| n == f.name.text && t == ty) {
            return Ok(());
        }
        if let Some((returns, immutable)) = pg::builtin_function(&f.name.text, &[ty, ty]) {
            return if returns != "float8" { wrong(DOUBLE) } else if !immutable { wrong("be immutable") } else { Ok(()) };
        }
    }
    let list = env.shared.objects.resolve_functions(&mut *w, env.private, env.search_path(), f.schema_str(), &f.name.text)?;
    let Some(found) = list.iter().find(|x| x.types().eq([subtype, subtype])) else {
        return Err(sql_err_at("42883", format!("function {shown} does not exist"), f.pos()));
    };
    if !matches!(found.return_type, ReturnType::Value(DataType::Double)) || found.set {
        return wrong(DOUBLE);
    }
    if found.volatility != Volatility::Immutable { wrong("be immutable") } else { Ok(()) }
}

/// Zakres jest też funkcją, która go tworzy (`czas('10:00', '12:00')`), więc w jednym schemacie nie może być funkcji o tej nazwie.
/// PostgreSQL odrzuca tylko te same typy argumentów; u nas zapisane wyrażenie zna samą nazwę i nie wiedziałoby, o co chodzi.
fn no_function(w: &mut WriteView, schema: &str, name: &Name) -> Result<()> {
    if catalog::load_functions(&mut *w, schema, &name.text)?.is_empty() {
        return Ok(());
    }
    let msg = format!("a function named \"{}\" already exists in schema \"{schema}\"", name.text);
    Err(sql_err_at("42723", msg, name.pos).with_detail("A range type also creates constructor functions with its own name."))
}

/// To samo od strony nowej funkcji.
pub fn no_constructor(w: &mut WriteView, schema: &str, name: &Name) -> Result<()> {
    match catalog::load_type(&mut *w, schema, &name.text)? {
        Some(UserType::Range(_) | UserType::Multirange(_)) => {
            Err(sql_err_at("42723", format!("function \"{}\" already exists as a constructor of the range type", name.text), name.pos))
        }
        _ => Ok(()),
    }
}

/// Zmienia nazwę albo schemat zakresu lub wielozakresu.
pub fn relocate(w: &mut WriteView, env: Env, ut: &UserType, schema: &str, name: &Name) -> Result<()> {
    let (from, to) = ([ut.schema(), ut.name()], [schema, name.text.as_str()]);
    if from == to {
        return Ok(());
    }
    super::may_name_type(&name.text, name.pos)?;
    no_function(w, schema, name)?;
    view::before_type_move(w, env, from, to)?;
    names::moved(w, &Moves::one(Kind::Type, from, to))?;
    let (UserType::Range(def) | UserType::Multirange(def)) = ut else { return Err(sql_err("XX000", "not a range type")) };
    catalog::move_range(w, def, matches!(ut, UserType::Multirange(_)), schema, &name.text)?;
    refresh_types(w, env)
}

/// Atrybuty typu złożonego wyznaczają kolejność jego wartości, a ta końce zapisanych już zakresów.
pub fn check_attributes(w: &mut WriteView, id: u32, name: &str) -> Result<()> {
    let ranges = catalog::load_all_types(&mut *w)?.ranges;
    match ranges.iter().find(|r| r.subtype.holds(&|t| t == DataType::Composite(id))) {
        Some(r) => Err(sql_err("0A000", format!("cannot alter type \"{name}\" because range type {} uses it", r.display_name(false)))),
        None => Ok(()),
    }
}

/// Zakresy z końcami typu, który wskaże `uses` (`DROP ... CASCADE`).
pub fn using(w: &mut WriteView, uses: &dyn Fn(&RangeDef) -> bool) -> Result<Vec<UserType>> {
    Ok(catalog::load_all_types(&mut *w)?.ranges.into_iter().filter(|r| uses(r)).map(|r| UserType::Range(Arc::new(r))).collect())
}
