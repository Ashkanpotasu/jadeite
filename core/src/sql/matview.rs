//! Widoki zmaterializowane (0.2.0): `CREATE MATERIALIZED VIEW`, `REFRESH MATERIALIZED VIEW`.
//!
//! Widok zmaterializowany to dwa wpisy w katalogu pod tą samą nazwą: tabela (wiersze z ukrytym numerem, indeksy;
//! `Table::materialized` = czy ma dane) i widok z flagą `MATERIALIZED` (tekst zapytania, kolumny, zależności – jak
//! zwykły widok, więc `DROP`, zmiana nazwy i typu kolumn tabel pod spodem działają tak samo). Zapytania czytają
//! tabelę; `REFRESH` liczy zapytanie widoku od nowa i podmienia wszystkie wiersze.

use std::sync::Arc;

use super::ast::{Name, ObjectName, ViewOptions};
use super::catalog::{self, Table, View};
use super::codec::encode_row;
use super::exec::{Env, replace_rows, set_detail};
use super::routine::InUse;
use super::expr::Session;
use super::plan;
use super::privileges::Object;
use super::roles;
use super::run::Query;
use super::types::Value;
use super::view;
use super::temp;
use super::zone;
use super::sets::derived_with;
use crate::btree::Source;
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::pager::WriteView;

/// `CREATE MATERIALIZED VIEW`; `data` = `WITH DATA` (domyślnie), inaczej widok bez danych do pierwszego `REFRESH`.
pub fn create(w: &mut WriteView, env: Env, name: &ObjectName, if_not_exists: bool, names: &[Name], text: &str, data: bool) -> Result<()> {
    let schema = super::ddl::target_schema(w, env, name)?;
    let rel = &name.name.text;
    if catalog::name_taken(&mut *w, &schema, rel)? {
        if if_not_exists {
            return Ok(()); // PostgreSQL wypisuje tylko NOTICE
        }
        return Err(sql_err_at("42P07", format!("relation \"{rel}\" already exists"), name.name.pos));
    }
    let (columns, _, rec) = view::plan_recorded(w, env, &view::parse_query(text)?, false)?;
    if rec.deps().iter().any(|d| temp::is_temp_schema(&d.schema)) {
        return Err(sql_err("0A000", "materialized views must not use temporary objects"));
    }
    let columns = view::view_columns(columns, names, "too many column names were specified")?;
    let text = view::settled_text(w, env, text, &rec)?;
    let (again, derivs, rec) = view::plan_recorded(w, env, &view::parse_query(&text)?, true)?;
    if again.len() != columns.len() || again.iter().zip(&columns).any(|(a, c)| a.data_type != c.data_type) {
        return Err(sql_err("XX000", format!("materialized view \"{rel}\" changed its columns when its text was normalized")));
    }
    let v = View::new(schema.clone(), rel.clone(), text, columns, rec.deps(), ViewOptions::default(), true).ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
    let rows = if data { Some(rows(w, env, &v, true)?) } else { None };
    // kolumny dostają sortowania z zapytania, jak w zwykłym widoku
    let table_columns = derived_with(rel, &[], v.columns.clone(), &derivs, 0)?.columns.clone();
    let mut t = catalog::create(w, &env.shared.objects, &schema, rel, table_columns, (vec![], String::new()))?;
    t.materialized = Some(data);
    if let Some(rows) = rows {
        replace_rows(w, env, &t, rows)?;
    }
    catalog::save_table(w, &t)?;
    catalog::save_view(w, &v)
}

/// Wiersze zapytania widoku (wszystkie naraz – zapytanie widzi stan sprzed zmiany).
fn rows(w: &mut WriteView, env: Env, v: &View, private: bool) -> Result<Vec<Vec<Value>>> {
    let session = Session::new(w, &env.shared.objects, private, true).with_search_path(env.search_path()).with_plain_operators();
    let literals = zone::literals(zone::Literals::Utc);
    let (plan, columns) = plan::select(env.context(&session), &v.query, &[])?;
    drop((session, literals));
    if columns.len() != v.columns.len() || columns.iter().zip(&v.columns).any(|(a, b)| a.data_type != b.data_type) {
        return Err(sql_err("XX000", format!("materialized view \"{}\" no longer matches the tables it reads", v.name)));
    }
    let cx = env.cx(Source::Borrowed(w));
    let mut q = Query::new(Arc::new(plan));
    let mut out = Vec::new();
    while let Some(row) = q.next(&cx)? {
        out.push(row);
    }
    Ok(out)
}

/// Tabela widoku zmaterializowanego `name` (inna relacja → 42809, brak → 42P01).
fn load(w: &mut WriteView, env: Env, name: &ObjectName) -> Result<Table> {
    match env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), name)? {
        Some(t) if t.materialized.is_some() => Ok((*t).clone()),
        Some(_) => Err(view::not_a(&name.name, "materialized view")),
        None if env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), name)?.is_some() => Err(view::not_a(&name.name, "materialized view")),
        None => Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", name.name.text), name.pos())),
    }
}

/// `REFRESH MATERIALIZED VIEW [CONCURRENTLY] ... [WITH [NO] DATA]`. Przy jednym pisarzu `CONCURRENTLY` niczego nie
/// przyspiesza (czytelnicy i tak widzą stan sprzed odświeżenia do commitu), ale jak w PostgreSQL sprawdza swoje warunki.
pub fn refresh(w: &mut WriteView, env: Env, name: &ObjectName, concurrently: bool, data: bool) -> Result<()> {
    let t = load(w, env, name)?;
    env.check_unused(w, &t.schema, &t.name, "REFRESH MATERIALIZED VIEW")?;
    let (schema, rel) = (t.schema.clone(), t.name.clone());
    let in_use = InUse::table(&schema, &rel, env.in_use);
    let env = Env { in_use: Some(&in_use), ..env };
    let populated = t.materialized == Some(true);
    if concurrently && !populated {
        return Err(sql_err("0A000", "CONCURRENTLY cannot be used when the materialized view is not populated"));
    }
    if concurrently && !data {
        return Err(sql_err("42601", "CONCURRENTLY and WITH NO DATA options cannot be used together"));
    }
    let v = catalog::load_view(&mut *w, &schema, &rel)?.filter(|v| v.materialized);
    let v = v.ok_or_else(|| Error::Corruption(format!("materialized view \"{rel}\" has no query")))?;
    // zapytanie działa w imieniu właściciela widoku, także gdy odświeża ktoś inny
    let owner = env.shared.objects.owner(&mut *w, env.private, || Object::view(&v))?;
    let acting = roles::enter(roles::Identity { current: owner, ..roles::acting() });
    let rows = if data { rows(w, env, &v, env.private)? } else { Vec::new() };
    drop(acting);
    let mut t = catalog::load(&mut *w, &schema, &rel)?
        .filter(|x| x.materialized.is_some())
        .ok_or_else(|| sql_err_at("42P01", format!("relation \"{}\" does not exist", name.name.text), name.pos()))?;
    if concurrently {
        concurrent_rules(&t, &rows)?;
    }
    replace_rows(w, env, &t, rows)?;
    if populated != data {
        t.materialized = Some(data);
        catalog::save_table(w, &t)?;
    }
    Ok(())
}

/// Warunki `CONCURRENTLY` z PostgreSQL: bez powtórzonych wierszy (bez NULL-i) i z indeksem unikalnym na samych kolumnach.
fn concurrent_rules(t: &Table, rows: &[Vec<Value>]) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for row in rows.iter().filter(|r| !r.iter().any(Value::is_null)) {
        if !seen.insert(encode_row(t, row)) {
            let msg = format!("new data for materialized view \"{}\" contains duplicate rows without any null columns", t.name);
            let mut e = sql_err("21000", msg);
            set_detail(&mut e, format!("Row: {}", record(row)));
            return Err(e);
        }
    }
    if !t.indexes.iter().any(|ix| ix.unique && !ix.columns.is_empty()) {
        let msg = format!("cannot refresh materialized view \"{}.{}\" concurrently", t.schema, t.name);
        let hint = "Create a unique index with no WHERE clause on one or more columns of the materialized view.";
        return Err(sql_err("55000", msg).with_hint(hint));
    }
    Ok(())
}

/// Wiersz jako tekst typu rekordowego PostgreSQL: `(1,"a b",)`.
fn record(row: &[Value]) -> String {
    let field = |v: &Value| match v {
        Value::Null => String::new(),
        v => {
            let s = v.to_string();
            if s.is_empty() || s.chars().any(|c| matches!(c, '"' | '\\' | '(' | ')' | ',') || c.is_whitespace()) {
                format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\"\""))
            } else {
                s
            }
        }
    };
    format!("({})", row.iter().map(field).collect::<Vec<_>>().join(","))
}
