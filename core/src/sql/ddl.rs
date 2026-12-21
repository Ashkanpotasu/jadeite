//! Zmiany schematu: CREATE, ALTER i DROP dla tabel, indeksów i sekwencji.
//!
//! ALTER TABLE zmienia sam opis tabeli, gdy się da (nazwy, DEFAULT, nowa kolumna bez wartości,
//! dłuższy VARCHAR). Pozostałe zmiany przepisują tabelę do nowych drzew ([`rebuild`]).

use std::collections::{HashMap, HashSet};
use std::ops::Bound as Range;

use super::ast::*;
use super::catalog::{self, CatalogCollations, Check, Column, ForeignKey, Index, IndexExpr, Part, Table, View};
use super::collation::{self, Collation, CollationDef, Provider};
use super::exec::{Checks, ColumnInfo, Env, add_index_entry, bind_checks, checked_entries, checked_key, default_expr, index_key_text, key_text, set_detail};
use super::plan::output_name;
use super::routine::{self, InUse};
use super::expr::{Binder, Bound, ScopeTable, Session, eval};
use super::foreign::{key_of, missing_parent, parent_exists};
use super::trigger::{self, Event, Transitions};
use super::parser::{parse_expr, rename_in_expr};
use super::types::{DataType, Value};
use super::codec::{decode_row, encode_row, index_prefix};
use super::gin::Ops;
use super::hnsw;
use super::view;
use super::zone::{self, Dependence};
use crate::btree::{self, BTree, Iter, Root, Source};
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::page::{PageId, put_u64};
use crate::pager::{PageRead, PageWrite, WriteView, freelist_pages};
use crate::rowlock;

/// Limit PostgreSQL.
const MAX_COLUMNS: usize = 1600;

// ---------------------------------------------------------------- pomocnicze

/// `true`, gdy nazwa jest wolna; zajęta to błąd albo (IF NOT EXISTS) `false`.
pub fn free_name(w: &mut WriteView, n: &Name, if_not_exists: bool) -> Result<bool> {
    match catalog::name_taken(&mut *w, &n.text)? {
        false => Ok(true),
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

/// Wolna nazwa indeksu lub sekwencji. `table` może jeszcze nie być w katalogu.
fn pick_name(w: &mut WriteView, table: &str, base: &str, label: &str) -> Result<String> {
    numbered(base, label, |n| Ok(n == table || catalog::name_taken(&mut *w, n)?))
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
fn check_default(w: &mut WriteView, env: Env, e: &Expr, column: &str, ty: DataType, new: bool) -> Result<()> {
    let sequences = Session::new(w, &env.shared.objects, true, true);
    let _literals = zone::literals(if new { zone::Literals::Stored } else { zone::Literals::Utc });
    Binder::plain(&[], env.now, Some(&sequences)).assign(e, column, ty).map(drop).map_err(|err| match err {
        Error::Sql(s) if s.code == "42703" => {
            sql_err_at("0A000", "cannot use column reference in DEFAULT expression", s.position.unwrap_or(0))
        }
        err => err,
    })
}

fn new_column(w: &mut WriteView, env: Env, table: &str, col: &ColumnSpec) -> Result<Column> {
    let name = &col.name.text;
    storable(col.ty, col.name.pos)?;
    if let Some((e, _)) = &col.default {
        check_default(w, env, e, name, col.ty, true)?;
    }
    let mut sequence = None;
    if let Some((_, options)) = &col.sequence {
        let seq = pick_name(w, table, &format!("{table}_{name}"), "seq")?;
        catalog::create_sequence(w, &env.shared.objects, &seq, *options, true)?;
        sequence = Some(seq);
    }
    let identity = col.sequence.and_then(|s| s.0);
    let (collation_name, collation) = resolve_column_collation(w, col.ty, col.collation.as_ref())?;
    Ok(Column {
        name: name.clone(),
        ty: col.ty,
        not_null: col.not_null,
        default: col.default.clone(),
        identity,
        sequence,
        collation_name,
        collation,
    })
}

fn resolve_column_collation(w: &mut WriteView, ty: DataType, coll: Option<&Name>) -> Result<(Option<String>, Collation)> {
    let Some(n) = coll else {
        return Ok((None, Collation::default()));
    };
    if !ty.is_collatable() {
        return Err(sql_err_at("42804", format!("collations are not supported by type {}", ty.base_name()), n.pos));
    }
    let resolved = catalog::resolve_collation(w, &n.text)?
        .ok_or_else(|| collation::unknown(n))?;
    Ok(((resolved.name != "default").then_some(resolved.name), resolved.collation))
}

/// Kolumny i nazwa klucza głównego; kolumny dostają NOT NULL.
fn new_primary_key(w: &mut WriteView, table: &str, columns: &mut [Column], (name, cols): &(Option<Name>, Vec<Name>)) -> Result<(Vec<usize>, String)> {
    let key = key_columns(columns, cols, "primary key constraint")?;
    key.iter().for_each(|&i| columns[i].not_null = true);
    let name = match name {
        Some(n) if n.text == table => return Err(sql_err_at("42P07", format!("relation \"{table}\" already exists"), n.pos)),
        Some(n) => {
            free_name(w, n, false)?;
            n.text.clone()
        }
        None => pick_name(w, table, table, "pkey")?,
    };
    Ok((key, name))
}

// ---------------------------------------------------------------- tabele

pub fn create_table(w: &mut WriteView, env: Env, c: &CreateTable) -> Result<()> {
    let table = &c.name.text;
    if !free_name(w, &c.name, c.if_not_exists)? {
        return Ok(());
    }
    if c.columns.len() > MAX_COLUMNS {
        return Err(sql_err("54011", format!("tables can have at most {MAX_COLUMNS} columns")));
    }
    let mut columns: Vec<Column> = Vec::with_capacity(c.columns.len());
    for col in &c.columns {
        if columns.iter().any(|x| x.name == col.name.text) {
            return Err(sql_err_at("42701", format!("column \"{}\" specified more than once", col.name.text), col.name.pos));
        }
        columns.push(new_column(w, env, table, col)?);
    }
    let key = match &c.primary_key {
        Some(pk) => new_primary_key(w, table, &mut columns, pk)?,
        None => Default::default(),
    };
    let mut t = catalog::create(w, &env.shared.objects, table, columns, key)?;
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
                free_name(w, n, false)?;
                n.text.clone()
            }
            None => pick_name(w, &t.name, &format!("{}_{}", t.name, join_names(&t.columns, &columns, "_")), "key")?,
        };
        let mut ix = Index::plain(name, true, true, columns).with_deferral(*defer);
        ix.part_collations = ix
            .parts
            .iter()
            .map(|p| match p {
                Part::Column(c) => t.columns[*c].collation.clone(),
                Part::Expr(_) => Collation::default(),
            })
            .collect();
        build_index(w, env, t, ix)?;
    }
    let names = c.checks.iter().map(|c| &c.0).chain(c.foreign.iter().map(|f| &f.0));
    let reserved: Vec<&str> = names.flatten().map(|n| n.text.as_str()).collect();
    for (name, expr, text) in &c.checks {
        let bound = {
            let lookup = Session::new(w, &env.shared.objects, true, false);
            let b = Binder { tables: &[ScopeTable { visible: &t.name, table: t, offset: 0 }], ..Binder::plain(&[], env.now, Some(&lookup)) };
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
        let check = Check { name, expr: expr.clone(), text: text.clone() };
        let one = Checks::new(vec![bound]);
        scan_rows(w, t, |w, _, row| match one.violated(w, env, &row)? {
            Some(_) => Err(check_violated(t, &check)),
            None => Ok(()),
        })?;
        t.checks.push(check);
        t.checks.sort_by(|a, b| a.name.cmp(&b.name)); // PostgreSQL sprawdza warunki alfabetycznie
    }
    for (name, r) in &c.foreign {
        add_foreign_key(w, t, name.as_ref(), &reserved, r)?;
    }
    catalog::save_table(w, t)
}

fn add_foreign_key(w: &mut WriteView, t: &mut Table, name: Option<&Name>, reserved: &[&str], r: &References) -> Result<()> {
    let columns = key_columns(&t.columns, &r.columns, "foreign key constraint")?;
    let parent = if r.table.text == t.name { Some(t.clone()) } else { catalog::load(&mut *w, &r.table.text)? };
    let parent = parent.filter(|p| p.materialized.is_none());
    let Some(parent) = parent else {
        if catalog::load_view(&mut *w, &r.table.text)?.is_some() {
            return Err(sql_err_at("42809", format!("referenced relation \"{}\" is not a table", r.table.text), r.table.pos));
        }
        return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", r.table.text), r.table.pos));
    };
    let target = match r.target.is_empty() {
        true if parent.primary_key.is_empty() => {
            return Err(sql_err_at("42704", format!("there is no primary key for referenced table \"{}\"", parent.name), r.table.pos));
        }
        true => parent.primary_key.clone(),
        false => key_columns(&parent.columns, &r.target, "foreign key constraint")?,
    };
    if target.len() != columns.len() {
        return Err(sql_err_at("42830", "number of referencing and referenced columns for foreign key disagree", r.table.pos));
    }
    if parent.unique_key(&target).is_none() {
        let same = |ix: &Index| ix.columns.len() == target.len() && target.iter().all(|c| ix.columns.contains(c));
        if parent.indexes.iter().any(|ix| ix.defer != Deferral::Never && same(ix)) {
            let msg = format!("cannot use a deferrable unique constraint for referenced table \"{}\"", parent.name);
            return Err(sql_err_at("55000", msg, r.table.pos));
        }
        let msg = format!("there is no unique constraint matching given keys for referenced table \"{}\"", parent.name);
        return Err(sql_err_at("42830", msg, r.table.pos));
    }
    let name = constraint_name(t, name, reserved, &format!("{}_{}", t.name, join_names(&t.columns, &columns, "_")), "fkey")?;
    for (&c, &p) in columns.iter().zip(&target) {
        let (a, b) = (t.columns[c].ty, parent.columns[p].ty);
        // przy sortowaniu niedeterministycznym równość zależy od sortowania, więc obie strony muszą mieć to samo
        let (ca, cb) = (&t.columns[c], &parent.columns[p]);
        if ca.collation != cb.collation && !(ca.collation.is_deterministic() && cb.collation.is_deterministic()) {
            let mut e = sql_err_at("42P21", format!("foreign key constraint \"{name}\" cannot be implemented"), r.table.pos);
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
        let mut e = sql_err_at(code, format!("foreign key constraint \"{name}\" cannot be implemented"), r.table.pos);
        let (ca, cb) = (&t.columns[c].name, &parent.columns[p].name);
        set_detail(&mut e, format!("Key columns \"{ca}\" and \"{cb}\" are of incompatible types: {} and {}.", a.base_name(), b.base_name()));
        return Err(e);
    }
    let f = ForeignKey {
        name,
        columns,
        table: parent.name.clone(),
        target: target.iter().map(|&c| parent.columns[c].name.clone()).collect(),
        on_delete: r.on_delete,
        on_update: r.on_update,
        defer: r.defer,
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

pub fn drop_tables(w: &mut WriteView, env: Env, names: &[Name], if_exists: bool, cascade: bool) -> Result<()> {
    for n in names {
        let Some(t) = catalog::load(&mut *w, &n.text)? else {
            if catalog::load_view(&mut *w, &n.text)?.is_some() {
                return Err(view::not_a(n, "table").with_hint("Use DROP VIEW to remove a view."));
            }
            if if_exists {
                continue;
            }
            return Err(sql_err_at("42P01", format!("table \"{}\" does not exist", n.text), n.pos));
        };
        if t.materialized.is_some() {
            return Err(view::not_a(n, "table").with_hint("Use DROP MATERIALIZED VIEW to remove a materialized view."));
        }
        let going: Vec<String> = names.iter().map(|n| n.text.clone()).collect();
        view::before_drop(w, env, &t.name, None, cascade, &going)?;
        for mut other in catalog::load_all(w)? {
            // tabele usuwane tą samą instrukcją nie przeszkadzają
            let goes = names.iter().any(|n| n.text == other.name);
            if other.name == t.name || !other.foreign.iter().any(|f| f.table == t.name) {
                continue;
            }
            if !goes && !cascade {
                let mut e = sql_err_at("2BP01", format!("cannot drop table {} because other objects depend on it", t.name), n.pos);
                set_detail(&mut e, format!("a foreign key on table {} depends on table {}", other.name, t.name));
                return Err(e.with_hint(CASCADE_HINT));
            }
            env.check_unused(w, &other.name, "DROP TABLE")?;
            rowlock::table(&other.name)?;
            other.foreign.retain(|f| f.table != t.name);
            catalog::save_table(w, &other)?;
        }
        catalog::drop_table(w, &t)?;
    }
    Ok(())
}

/// `TRUNCATE`: opróżnia tabele bez czytania wierszy (jak `DELETE` bez `WHERE`, ale też z kluczami obcymi:
/// tabela wskazywana przez inną tabelę spoza listy to błąd, a z `CASCADE` ta tabela też jest czyszczona).
/// Jak w PostgreSQL nie uruchamia akcji kluczy obcych (`ON DELETE`) i nie zwraca liczby wierszy.
pub fn truncate(w: &mut WriteView, env: Env, names: &[Name], restart: bool, cascade: bool) -> Result<()> {
    let mut tables: Vec<Table> = Vec::new();
    for n in names {
        let Some(t) = catalog::load(&mut *w, &n.text)? else {
            if catalog::load_view(&mut *w, &n.text)?.is_some() {
                return Err(view::not_a(n, "table"));
            }
            return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", n.text), n.pos));
        };
        if t.materialized.is_some() {
            return Err(view::not_a(n, "table"));
        }
        if !tables.iter().any(|x| x.name == t.name) {
            tables.push(t);
        }
    }
    let all = catalog::load_all(&mut *w)?;
    // dopisuje tabele wskazujące, aż lista przestanie rosnąć (kaskada przez kilka poziomów)
    let mut i = 0;
    while i < tables.len() {
        let target = tables[i].name.clone();
        for other in &all {
            if tables.iter().any(|x| x.name == other.name) || !other.foreign.iter().any(|f| f.table == target) {
                continue;
            }
            if !cascade {
                let mut e = sql_err("0A000", "cannot truncate a table referenced in a foreign key constraint");
                set_detail(&mut e, format!("Table \"{}\" references \"{}\".", other.name, target));
                return Err(e);
            }
            tables.push(other.clone());
        }
        i += 1;
    }
    tables.iter().try_for_each(|t| env.check_unused(w, &t.name, "TRUNCATE"))?;
    let in_use = InUse::tables(tables.iter().map(|t| t.name.clone()).collect(), env.in_use);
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
                if let Some(seq) = env.shared.objects.sequence(w, true, seq)? {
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

pub fn alter_table(w: &mut WriteView, env: Env, name: &Name, if_exists: bool, actions: &[Alter]) -> Result<()> {
    let Some(mut t) = catalog::load(&mut *w, &name.text)? else {
        if let [Alter::RenameTable(new)] = actions
            && catalog::index_owner(&mut *w, &name.text)?.is_some()
        {
            return rename_index(w, env, name, if_exists, new);
        }
        if catalog::load_view(&mut *w, &name.text)?.is_some() {
            // jak w PostgreSQL ALTER TABLE zmienia też nazwy widoku i jego kolumn
            return match actions {
                [Alter::RenameTable(new)] => view::alter_view(w, env, name, if_exists, (None, new), None),
                [Alter::RenameColumn(old, new)] => view::alter_view(w, env, name, if_exists, (Some(old), new), None),
                _ => Err(view::not_a(name, "table")),
            };
        }
        return match if_exists {
            true => Ok(()),
            false => Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", name.text), name.pos)),
        };
    };
    if t.materialized.is_some() {
        return match actions {
            [a @ (Alter::RenameTable(_) | Alter::RenameColumn(..))] => alter_matview(w, env, &mut t, a),
            _ => Err(view::not_a(name, "table")),
        };
    }
    actions.iter().try_for_each(|a| alter(w, env, &mut t, a))
}

/// Zmiana nazwy widoku zmaterializowanego albo jego kolumny: tabela jak zwykła, potem wpis widoku.
pub(super) fn alter_matview(w: &mut WriteView, env: Env, t: &mut Table, action: &Alter) -> Result<()> {
    let v = catalog::load_view(&mut *w, &t.name)?.filter(|v| v.materialized);
    let v = v.ok_or_else(|| Error::Corruption(format!("materialized view \"{}\" has no query", t.name)))?;
    alter(w, env, t, action)?;
    // `before_rename` poprawia tylko widoki zależne; zapytanie tego widoku nie czyta jego samego, więc tekst zostaje
    catalog::drop_view(w, &v.name)?;
    let columns = v.columns.iter().zip(&t.columns).map(|(c, n)| ColumnInfo { name: n.name.clone(), data_type: c.data_type }).collect();
    let renamed = View::new(t.name.clone(), v.text, columns, v.deps, None, true).ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?;
    catalog::save_view(w, &renamed)
}

fn column(t: &Table, n: &Name) -> Result<usize> {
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
                if !t.primary_key.is_empty() {
                    return Err(sql_err("42P16", format!("multiple primary keys for table \"{}\" are not allowed", t.name)));
                }
                let mut new = t.clone();
                (new.primary_key, new.pk_name) = new_primary_key(w, &t.name, &mut new.columns, pk)?;
                catalog::register_index(w, &new.pk_name, &t.name)?;
                rebuild(w, env, t, new, |_, row| Ok(row.to_vec()))?;
            }
            return add_constraints(w, env, t, element);
        }
        Alter::DropColumn { name, if_exists, cascade } => {
            if t.column(&name.text).is_none() && *if_exists {
                return Ok(());
            }
            let c = column(t, name)?;
            view::before_drop(w, env, &t.name, Some(&name.text), *cascade, &[])?;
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
                new.primary_key.clear();
                new.pk_name.clear();
            }
            release_referrers(w, env, &mut new, *cascade, &format!("constraint {}", name.text))?;
            if new.primary_key != t.primary_key {
                catalog::unregister_index(w, &name.text)?;
                rebuild(w, env, t, new, |_, row| Ok(row.to_vec()))?;
            } else {
                if let Some(ix) = t.indexes.iter().find(|ix| ix.name == name.text) {
                    destroy_index(w, ix)?;
                }
                *t = new;
            }
        }
        Alter::Type { column: name, ty, collation, using } => {
            storable(*ty, name.pos)?;
            let c = column(t, name)?;
            view::before_type_change(w, &t.name, &name.text)?;
            change_type(w, env, t, c, *ty, collation.as_ref(), using.as_ref())?;
        }
        Alter::Default { column: name, default } => {
            let c = column(t, name)?;
            if t.columns[c].identity.is_some() {
                return Err(sql_err_at("42601", format!("column \"{}\" of relation \"{}\" is an identity column", name.text, t.name), name.pos));
            }
            if t.columns[c].sequence.is_some() {
                return Err(sql_err_at("0A000", "changing the default of a SERIAL column is not supported yet", name.pos));
            }
            if let Some((e, _)) = default {
                check_default(w, env, e, &name.text, t.columns[c].ty, true)?;
            }
            t.columns[c].default = default.clone();
        }
        Alter::NotNull { column: name, set } => {
            let c = column(t, name)?;
            if *set && !t.columns[c].not_null {
                scan_rows(w, t, |_, _, row| if row[c].is_null() { Err(contains_nulls(t, c)) } else { Ok(()) })?;
            }
            if !set && t.primary_key.contains(&c) {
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
                alter_sequence(w, env, &Name { text: sequence, pos: name.pos }, false, *increment, *restart)?;
            }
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
            drop_owned_sequence(w, env, &mut t.columns[c])?;
        }
        Alter::RenameTable(new) => {
            free_name(w, new, false)?;
            view::before_rename(w, env, &t.name, None, &new.text)?;
            let old = t.name.clone();
            rename_in_checks(w, t, &old, &new.text, true)?;
            for f in t.foreign.iter_mut().filter(|f| f.table == old) {
                f.table = new.text.clone();
            }
            catalog::rename_table(w, t, &new.text)?;
            if let Some(d) = env.deferred {
                crate::cache::lock(d).rename_table(&old, &new.text);
            }
            return update_referrers(w, &old, &new.text, |f| f.table = new.text.clone());
        }
        Alter::RenameColumn(old, new) => {
            let c = column(t, old)?;
            if t.column(&new.text).is_some() {
                let msg = format!("column \"{}\" of relation \"{}\" already exists", new.text, t.name);
                return Err(sql_err_at("42701", msg, new.pos));
            }
            view::before_rename(w, env, &t.name, Some(&old.text), &new.text)?;
            t.columns[c].name = new.text.clone();
            rename_in_checks(w, t, &old.text, &new.text, false)?;
            let rename = |f: &mut ForeignKey| {
                f.target.iter_mut().filter(|n| **n == old.text).for_each(|n| *n = new.text.clone());
            };
            let name = t.name.clone();
            t.foreign.iter_mut().filter(|f| f.table == name).for_each(rename);
            update_referrers(w, &name, &name, rename)?;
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
                free_name(w, new, false)?;
                catalog::unregister_index(w, n)?;
                catalog::register_index(w, &new.text, &t.name)?;
                *n = new.text.clone();
            }
            let names = t.checks.iter_mut().map(|c| &mut c.name).chain(t.foreign.iter_mut().map(|f| &mut f.name));
            names.filter(|n| **n == old.text).for_each(|n| *n = new.text.clone());
            t.checks.sort_by(|a, b| a.name.cmp(&b.name));
        }
        Alter::Trigger { target, enable } => {
            env.check_unused(w, &t.name, "alter table")?;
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
    new.bind_indexes(Some(&CatalogCollations::new(w)))?; // kolumny mogły zmienić numery, typy albo sortowania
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

fn add_column(w: &mut WriteView, env: Env, t: &mut Table, col: &ColumnSpec, primary: bool) -> Result<()> {
    if t.columns.len() >= MAX_COLUMNS {
        return Err(sql_err("54011", format!("tables can have at most {MAX_COLUMNS} columns")));
    }
    let table = t.name.clone();
    let mut new = t.clone();
    new.columns.push(new_column(w, env, &t.name, col)?);
    let c = t.columns.len();
    let sequences = Session::new(w, &env.shared.objects, true, true);
    let default = default_expr(&Binder::plain(&[], env.now, Some(&sequences)), &new, c)?;
    let used = sequences.into_used();
    if default == Bound::Const(Value::Null) {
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
    let in_use = InUse::table(&t.name, env.in_use);
    let env = Env { in_use: Some(&in_use), ..env };
    let cx = env.cx(Source::Borrowed(w));
    (0..rows).map(|_| Ok(eval(default, &[], Some(&cx))?.into_owned())).collect()
}

/// Razem z kolumną znikają jej indeksy, ograniczenia i własna sekwencja (jak w PostgreSQL).
fn drop_column(w: &mut WriteView, env: Env, t: &mut Table, c: usize, cascade: bool) -> Result<()> {
    let mut new = t.clone();
    let mut gone = new.columns.remove(c);
    drop_owned_sequence(w, env, &mut gone)?;
    new.foreign.retain(|f| !f.columns.contains(&c));
    new.checks.retain(|check| {
        let mut uses = false;
        check.expr.visit_columns(&mut |_, n| uses |= n.text == gone.name);
        !uses
    });
    for ix in t.indexes.iter().filter(|ix| ix.uses_column(t, c)) {
        catalog::unregister_index(w, &ix.name)?;
    }
    new.indexes.retain(|ix| !ix.uses_column(t, c));
    new.indexes.iter_mut().for_each(|ix| ix.renumber(|x| if x > c { x - 1 } else { x }));
    if new.primary_key.contains(&c) {
        catalog::unregister_index(w, &new.pk_name)?;
        new.primary_key.clear();
        new.pk_name.clear();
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

fn change_type(w: &mut WriteView, env: Env, t: &mut Table, c: usize, ty: DataType, collation: Option<&Name>, using: Option<&Expr>) -> Result<()> {
    let old = t.columns[c].clone();
    let (new_coll_name, new_coll) = resolve_column_collation(w, ty, collation)?;
    let same_collation = new_coll_name == old.collation_name;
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
    let same_values = same_collation && using.is_none() && (wider_text(old.ty, ty) || (old.ty.is_int() && ty.is_int()));
    if !same_values {
        let name = &t.name;
        let points_here = |x: &Table| x.foreign.iter().any(|f| f.table == *name && f.target.contains(&old.name));
        if t.foreign.iter().any(|f| f.columns.contains(&c)) || catalog::load_all(w)?.iter().any(points_here) {
            return Err(sql_err("0A000", format!("changing the type of column \"{}\" used in a foreign key is not supported yet", old.name)));
        }
    }
    if let Some((e, _)) = &old.default {
        check_default(w, env, e, &old.name, ty, false)?;
    }
    let mut new = t.clone();
    new.columns[c].ty = ty;
    new.columns[c].collation_name = new_coll_name;
    new.columns[c].collation = new_coll;
    if same_collation && using.is_none() && wider_text(old.ty, ty) {
        *t = new;
        return Ok(());
    }
    let this = Expr::Column { table: None, name: Name { text: old.name.clone(), pos: 0 } };
    let value = {
        let lookup = Session::new(w, &env.shared.objects, true, false);
        let b = Binder { tables: &[ScopeTable { visible: &t.name, table: t, offset: 0 }], ..Binder::plain(&[], env.now, Some(&lookup)) };
        b.assign(using.unwrap_or(&this), &old.name, ty).map_err(|e| match e {
            Error::Sql(s) if s.code == "42804" && using.is_none() => {
                let mut e = sql_err("42804", format!("column \"{}\" cannot be cast automatically to type {}", old.name, ty.base_name()));
                set_detail(&mut e, "Add a USING clause with the conversion.".into());
                e
            }
            e => e,
        })?
    };
    if let Some(s) = &old.sequence
        && let Some(s) = env.shared.objects.sequence(w, true, s)?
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

fn drop_owned_sequence(w: &mut WriteView, env: Env, c: &mut Column) -> Result<()> {
    if let Some(name) = c.sequence.take()
        && let Some(s) = env.shared.objects.sequence(w, true, &name)?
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
    t.bind_indexes(Some(&CatalogCollations::new(w)))
}

/// Poprawia klucze obce wskazujące na tabelę `name` we wszystkich tabelach oprócz `skip`.
fn update_referrers(w: &mut WriteView, name: &str, skip: &str, change: impl Fn(&mut ForeignKey)) -> Result<()> {
    for mut other in catalog::load_all(w)? {
        if other.name != skip && other.foreign.iter().any(|f| f.table == name) {
            other.foreign.iter_mut().filter(|f| f.table == name).for_each(&change);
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
        f.table == base.name && base.positions(&f.target).map_or(true, |cols| base.unique_key(&cols).is_none())
    };
    let others: Vec<Table> = catalog::load_all(w)?.into_iter().filter(|o| o.name != base.name).collect();
    if !cascade && let Some(o) = others.iter().chain([&base]).find(|o| o.foreign.iter().any(broken)) {
        let mut e = sql_err("2BP01", format!("cannot drop {what} because other objects depend on it"));
        set_detail(&mut e, format!("a foreign key on table {} depends on it", o.name));
        return Err(e.with_hint(CASCADE_HINT));
    }
    t.foreign.retain(|f| !broken(f));
    for mut o in others.into_iter().filter(|o| o.foreign.iter().any(broken)) {
        env.check_unused(w, &o.name, "ALTER TABLE")?;
        rowlock::table(&o.name)?;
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
    catalog::register_index(w, &ix.name, &t.name)?;
    fill_index(w, env, t, &mut ix)?;
    t.indexes.push(ix);
    Ok(())
}

/// `REINDEX`: buduje indeksy od nowa z wierszy tabeli, więc stare dostają przy tym krótki zapis (format 22). Klucz główny
/// to sama tabela – nie ma osobnego drzewa do przebudowania.
pub fn reindex(w: &mut WriteView, env: Env, what: &Reindex) -> Result<()> {
    let missing = |n: &Name| sql_err_at("42P01", format!("relation \"{}\" does not exist", n.text), n.pos);
    let tables = match what {
        Reindex::Index(n) => {
            let Some(owner) = catalog::index_owner(&mut *w, &n.text)? else {
                let other = catalog::load(&mut *w, &n.text)?.is_some() || catalog::load_view(&mut *w, &n.text)?.is_some();
                return Err(if other { view::not_a(n, "index") } else { missing(n) });
            };
            vec![catalog::load(&mut *w, &owner)?.ok_or_else(|| Error::Corruption(format!("index without table \"{owner}\"")))?]
        }
        Reindex::Table(n) => match catalog::load(&mut *w, &n.text)? {
            Some(t) => vec![t],
            None => {
                let other = catalog::load_view(&mut *w, &n.text)?.is_some() || catalog::index_owner(&mut *w, &n.text)?.is_some();
                return Err(if other { view::not_a(n, "table or materialized view") } else { missing(n) });
            }
        },
        Reindex::Everything { system: true } => Vec::new(),
        Reindex::Everything { system: false } => catalog::load_all(w)?,
    };
    for mut t in tables {
        env.check_idle(w, &t.name, "REINDEX")?;
        let mut changed = false;
        for i in 0..t.indexes.len() {
            if matches!(what, Reindex::Index(n) if n.text != t.indexes[i].name) {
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

pub(super) fn destroy_index(w: &mut WriteView, ix: &Index) -> Result<()> {
    catalog::destroy_index_storage(&mut *w, ix)?;
    catalog::unregister_index(w, &ix.name)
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
    pub collations: &'a [Option<Name>],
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

fn resolve_index_collation(w: &mut WriteView, non_btree: bool, ty: DataType, coll: Option<&Name>) -> Result<Option<String>> {
    let Some(n) = coll else {
        return Ok(None);
    };
    if non_btree {
        return Err(sql_err_at("0A000", "collations are not supported by non-btree index methods", n.pos));
    }
    if !ty.is_collatable() {
        return Err(sql_err_at("42804", format!("collations are not supported by type {}", ty.base_name()), n.pos));
    }
    let resolved = catalog::resolve_collation(w, &n.text)?
        .ok_or_else(|| collation::unknown(n))?;
    Ok(Some(resolved.name))
}

pub fn create_index(w: &mut WriteView, env: Env, name: Option<&Name>, if_not_exists: bool, table: &Name, def: IndexDef) -> Result<()> {
    let IndexDef { unique, method, parts, options, include, opclasses, collations, with, predicate } = def;
    let (gin, is_hnsw) = (method == AccessMethod::Gin, method == AccessMethod::Hnsw);
    let Some(mut t) = catalog::load(&mut *w, &table.text)? else {
        if catalog::load_view(&mut *w, &table.text)?.is_some() {
            let mut e = sql_err_at("42809", format!("cannot create index on relation \"{}\"", table.text), table.pos);
            set_detail(&mut e, "This operation is not supported for views.".into());
            return Err(e);
        }
        return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", table.text), table.pos));
    };
    if let Some(n) = name
        && !free_name(w, n, if_not_exists)?
    {
        return Ok(());
    }
    env.check_idle(w, &t.name, "CREATE INDEX")?;
    if gin && unique {
        return Err(sql_err_at("0A000", "access method \"gin\" does not support unique indexes", table.pos));
    }
    if gin && parts.len() > 1 {
        return Err(sql_err_at("0A000", "multicolumn GIN indexes are not supported yet", table.pos));
    }
    if is_hnsw && unique {
        return Err(sql_err_at("0A000", "access method \"hnsw\" does not support unique indexes", table.pos));
    }
    if is_hnsw && parts.len() > 1 {
        return Err(sql_err_at("0A000", "access method \"hnsw\" does not support multicolumn indexes", table.pos));
    }
    if (gin || is_hnsw) && options.iter().any(|&(desc, nulls_first)| desc || nulls_first) {
        let m = if gin { "gin" } else { "hnsw" };
        let msg = format!("access method \"{m}\" does not support ASC/DESC or NULLS FIRST/LAST options");
        return Err(sql_err_at("0A000", msg, table.pos));
    }
    if (gin || is_hnsw) && !include.is_empty() {
        return Err(sql_err_at("0A000", "INCLUDE is supported only for btree indexes", table.pos));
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
                let coll = resolve_index_collation(w, gin || is_hnsw, t.columns[c].ty, coll_name.as_ref())?;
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
                    let lookup = CatalogCollations::new(w);
                    catalog::bind_index_expr(&t, expr, false, false, Some(&lookup)).map_err(|e| e.or_at(*pos))?
                };
                match is_hnsw {
                    true => vector_ops = Some(hnsw_ops(ty, opclass.as_ref(), *pos)?),
                    false => ops = index_ops(gin, ty, opclass.as_ref(), *pos)?,
                }
                let coll = resolve_index_collation(w, gin || is_hnsw, ty, coll_name.as_ref())?;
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
            let lookup = CatalogCollations::new(w);
            catalog::bind_index_expr(&t, e, true, false, Some(&lookup))?;
            Some(IndexExpr::new(text.clone(), e.clone()))
        }
        None => None,
    };
    let name = match name {
        Some(n) => n.text.clone(),
        None => pick_name(w, &t.name, &format!("{}_{}", t.name, names.join("_")), "idx")?,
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
    with.bind_indexes(Some(&CatalogCollations::new(w)))?;
    ix = with.indexes.pop().expect("just pushed");
    build_index(w, env, &mut t, ix)?;
    catalog::save_table(w, &t)
}

pub fn drop_index(w: &mut WriteView, env: Env, n: &Name, if_exists: bool) -> Result<()> {
    let Some(owner) = catalog::index_owner(&mut *w, &n.text)? else {
        return match if_exists {
            true => Ok(()),
            false => Err(sql_err_at("42704", format!("index \"{}\" does not exist", n.text), n.pos)),
        };
    };
    let mut t = catalog::load(&mut *w, &owner)?.ok_or_else(|| Error::Corruption(format!("index without table \"{owner}\"")))?;
    let Some(i) = t.indexes.iter().position(|ix| ix.name == n.text && !ix.constraint) else {
        let msg = format!("cannot drop index {0} because constraint {0} on table {owner} requires it", n.text);
        let hint = format!("You can drop constraint {} on table {owner} instead.", n.text);
        return Err(sql_err_at("2BP01", msg, n.pos).with_hint(hint));
    };
    env.check_idle(w, &owner, "DROP INDEX")?;
    let ix = t.indexes.remove(i);
    release_referrers(w, env, &mut t, false, &format!("index {}", n.text))?;
    destroy_index(w, &ix)?;
    catalog::save_table(w, &t)
}

/// `ALTER INDEX ... RENAME TO`. Nazwa indeksu klucza głównego i UNIQUE to nazwa ograniczenia, więc zmienia się razem z nią.
pub fn rename_index(w: &mut WriteView, env: Env, n: &Name, if_exists: bool, new: &Name) -> Result<()> {
    let Some(owner) = catalog::index_owner(&mut *w, &n.text)? else {
        if catalog::load(&mut *w, &n.text)?.is_some() || catalog::load_view(&mut *w, &n.text)?.is_some() {
            return Err(view::not_a(n, "index"));
        }
        return match if_exists {
            true => Ok(()),
            false => Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", n.text), n.pos)),
        };
    };
    let mut t = catalog::load(&mut *w, &owner)?.ok_or_else(|| Error::Corruption(format!("index without table \"{owner}\"")))?;
    let Some(ix) = t.indexes.iter_mut().find(|ix| ix.name == n.text && !ix.constraint) else {
        return alter(w, env, &mut t, &Alter::RenameConstraint(n.clone(), new.clone()));
    };
    free_name(w, new, false)?;
    catalog::unregister_index(w, &n.text)?;
    catalog::register_index(w, &new.text, &t.name)?;
    ix.name = new.text.clone();
    catalog::save_table(w, &t)
}

/// `cascade` usuwa też wartości domyślne, które biorą numery z sekwencji (także SERIAL). Kolumna IDENTITY nie może
/// istnieć bez swojej sekwencji, więc blokuje usunięcie zawsze, jak w PostgreSQL.
pub fn drop_sequence(w: &mut WriteView, env: Env, n: &Name, if_exists: bool, cascade: bool) -> Result<()> {
    let Some(seq) = env.shared.objects.sequence(w, true, &n.text)? else {
        return no_sequence(n, if_exists);
    };
    let quoted = [format!("'{}'", n.text), format!("'\"{}\"'", n.text), format!("'public.{}'", n.text)];
    let uses = |c: &Column| c.default.as_ref().is_some_and(|(_, text)| quoted.iter().any(|q| text.to_lowercase().contains(&q.to_lowercase())));
    for mut t in catalog::load_all(w)? {
        let mut changed = false;
        let table = t.name.clone();
        for c in t.columns.iter_mut() {
            let owner = c.sequence.as_ref() == Some(&seq.name);
            if owner && c.identity.is_some() {
                let msg = format!("cannot drop sequence {} because column {} of table {table} requires it", n.text, c.name);
                let hint = format!("You can drop column {} of table {table} instead.", c.name);
                return Err(sql_err_at("2BP01", msg, n.pos).with_hint(hint));
            }
            if !owner && !uses(c) {
                continue;
            }
            if !cascade {
                let msg = format!("cannot drop sequence {} because other objects depend on it", n.text);
                return Err(sql_err_at("2BP01", msg, n.pos).with_hint(CASCADE_HINT));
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

fn no_sequence(n: &Name, if_exists: bool) -> Result<()> {
    match if_exists {
        true => Ok(()),
        false => Err(sql_err_at("42P01", format!("sequence \"{}\" does not exist", n.text), n.pos)),
    }
}

/// `restart`: `Some(None)` = od wartości START.
pub fn alter_sequence(w: &mut WriteView, env: Env, n: &Name, if_exists: bool, increment: Option<i64>, restart: Option<Option<i64>>) -> Result<()> {
    let Some(seq) = env.shared.objects.sequence(w, true, &n.text)? else {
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
            if !seen.insert(n.text.as_str()) {
                continue;
            }
            match catalog::load(&mut *w, &n.text)? {
                Some(t) => tables.push(t),
                None => {
                    let other = catalog::load_view(&mut *w, &n.text)?.is_some()
                        || catalog::index_owner(&mut *w, &n.text)?.is_some();
                    return Err(if other {
                        view::not_a(n, "table or materialized view")
                    } else {
                        sql_err_at("42P01", format!("relation \"{}\" does not exist", n.text), n.pos)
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

pub fn create_collation(w: &mut WriteView, name: &Name, if_not_exists: bool, from: Option<&Name>, options: &[(Name, String)]) -> Result<()> {
    if collation::is_builtin(&name.text) || catalog::load_collation(&mut *w, &name.text)?.is_some() {
        if if_not_exists {
            return Ok(());
        }
        return Err(sql_err_at("42710", format!("collation \"{}\" already exists", name.text), name.pos));
    }
    let def = if let Some(src) = from {
        if let Some(existing) = catalog::load_collation(&mut *w, &src.text)? {
            CollationDef { name: name.text.clone(), ..existing }
        } else if src.text == "unicode" {
            CollationDef { name: name.text.clone(), provider: Provider::Icu, locale: "und".into(), deterministic: true }
        } else if collation::is_builtin_bytewise(&src.text) {
            let locale = if src.text == "default" { "C.UTF-8".into() } else { src.text.clone() };
            CollationDef { name: name.text.clone(), provider: Provider::Builtin, locale, deterministic: true }
        } else if collation::is_builtin(&src.text)
            && let Some(tag) = src.text.strip_suffix("-x-icu")
        {
            CollationDef { name: name.text.clone(), provider: Provider::Icu, locale: tag.into(), deterministic: true }
        } else {
            return Err(collation::unknown(src));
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
            return Err(sql_err_at("0A000", "ICU collation customization rules are not supported yet", name.pos));
        }
        if locale.is_some() && (lc_collate.is_some() || lc_ctype.is_some()) {
            return Err(dup(name.pos));
        }
        let loc = match (locale, lc_collate, lc_ctype) {
            (Some(l), None, None) => l,
            (None, Some(a), Some(b)) if a == b => a,
            (None, Some(_), Some(_)) => {
                return Err(sql_err_at("0A000", "lc_collate and lc_ctype must be equal", name.pos));
            }
            _ => return Err(sql_err_at("42P17", "parameter \"locale\" must be specified", name.pos)),
        };
        let deterministic = deterministic.unwrap_or(true);
        let is_builtin_loc = matches!(
            loc.as_str(),
            "C" | "POSIX" | "C.UTF-8" | "C.utf8" | "PG_C_UTF8" | "pg_c_utf8" | "UCS_BASIC" | "ucs_basic"
        );
        let provider = provider.unwrap_or(if deterministic && is_builtin_loc { Provider::Builtin } else { Provider::Icu });
        if provider == Provider::Builtin {
            if !deterministic {
                return Err(sql_err_at("0A000", "nondeterministic collations not supported with this provider", name.pos));
            }
            if !is_builtin_loc {
                return Err(sql_err_at("22023", format!("invalid locale name \"{loc}\" for builtin collation"), name.pos));
            }
        }
        CollationDef { name: name.text.clone(), provider, locale: loc, deterministic }
    };
    def.compile()?;
    catalog::save_collation(w, &def)
}

pub fn drop_collation(w: &mut WriteView, env: Env, names: &[Name], if_exists: bool, cascade: bool) -> Result<()> {
    for n in names {
        if collation::is_builtin(&n.text) {
            return Err(sql_err_at(
                "2BP01",
                format!("cannot drop collation \"{}\" because it is required by the database system", n.text),
                n.pos,
            ));
        }
        if catalog::load_collation(&mut *w, &n.text)?.is_none() {
            if if_exists {
                continue;
            }
            return Err(collation::unknown(n));
        }
        let target = n.text.as_str();
        let dep_views: Vec<_> = catalog::load_all_views(&mut *w)?
            .into_iter()
            .filter(|v| select_uses_collation(&v.query, target))
            .collect();
        let tables = catalog::load_all(w)?;
        let uses = |t: &Table| t.columns.iter().any(|c| c.collation_name.as_deref() == Some(target));
        let table_depends = tables.iter().any(|t| {
            t.columns.iter().any(|c| c.collation_name.as_deref() == Some(target) || c.default.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target)))
                || t.checks.iter().any(|c| expr_uses_collation(&c.expr, target))
                || t.triggers.iter().any(|tr| tr.when.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target)))
                || t.indexes.iter().any(|ix| ix.collations.iter().any(|c| c.as_deref() == Some(target)) || ix.exprs().any(|e| expr_uses_collation(&e.expr, target)))
        });
        let when_uses = |tr: &catalog::Trigger| tr.when.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target));
        let view_triggers = catalog::load_all_views(&mut *w)?.iter().any(|v| v.triggers.iter().any(when_uses));
        if (!dep_views.is_empty() || table_depends || view_triggers) && !cascade {
            let msg = format!("cannot drop collation \"{}\" because other objects depend on it", n.text);
            return Err(sql_err_at("2BP01", msg, n.pos).with_hint(CASCADE_HINT));
        }
        for v in dep_views {
            if catalog::load_view(&mut *w, &v.name)?.is_some() {
                view::drop_views(w, env, &[Name { text: v.name, pos: n.pos }], true, true, v.materialized)?;
            }
        }
        // widok zmaterializowany nie może stracić samej kolumny, więc znika cały
        for m in tables.iter().filter(|t| t.materialized.is_some() && uses(t)) {
            if catalog::load_view(&mut *w, &m.name)?.is_some() {
                view::drop_views(w, env, &[Name { text: m.name.clone(), pos: n.pos }], true, true, true)?;
            }
        }
        for name in tables.into_iter().map(|t| t.name) {
            // kaskada poprzedniej tabeli mogła zmienić albo usunąć tę, więc opis trzeba wczytać od nowa
            let Some(mut t) = catalog::load(&mut *w, &name)? else { continue };
            let touches = t.columns.iter().any(|c| c.collation_name.as_deref() == Some(target) || c.default.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target)))
                || t.indexes.iter().any(|ix| ix.collations.iter().any(|c| c.as_deref() == Some(target)) || ix.exprs().any(|e| expr_uses_collation(&e.expr, target)))
                || t.checks.iter().any(|c| expr_uses_collation(&c.expr, target))
                || t.triggers.iter().any(|tr| tr.when.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target)));
            if !touches {
                continue;
            }
            env.check_unused(w, &t.name, "DROP COLLATION")?;
            rowlock::table(&t.name)?;
            let mut changed = false;
            for c in (0..t.columns.len()).rev() {
                if t.columns[c].collation_name.as_deref() == Some(target) {
                    let col_name = t.columns[c].name.clone();
                    view::before_drop(w, env, &t.name, Some(&col_name), true, &[])?;
                    drop_column(w, env, &mut t, c, true)?;
                    changed = true;
                } else if t.columns[c].default.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target)) {
                    t.columns[c].default = None;
                    changed = true;
                }
            }
            let drop_ix: Vec<usize> = t
                .indexes
                .iter()
                .enumerate()
                .filter(|(_, ix)| {
                    ix.collations.iter().any(|c| c.as_deref() == Some(target))
                        || ix.exprs().any(|e| expr_uses_collation(&e.expr, target))
                })
                .map(|(i, _)| i)
                .collect();
            for i in drop_ix.into_iter().rev() {
                let ix = t.indexes.remove(i);
                destroy_index(w, &ix)?;
                changed = true;
            }
            let checks_before = t.checks.len();
            t.checks.retain(|c| !expr_uses_collation(&c.expr, target));
            if t.checks.len() != checks_before {
                changed = true;
            }
            let triggers_before = t.triggers.len();
            t.triggers.retain(|tr| !tr.when.as_ref().is_some_and(|(e, _)| expr_uses_collation(e, target)));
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
                env.check_unused(w, &v.name, "DROP COLLATION")?;
                v.triggers.retain(|tr| !when_uses(tr));
                if v.triggers.len() != before {
                    catalog::save_view(w, &v)?;
                }
            }
        }
        catalog::drop_collation(w, target)?;
    }
    Ok(())
}

fn expr_uses_collation(e: &Expr, name: &str) -> bool {
    match e {
        Expr::Collate { expr, collation, .. } => collation.text == name || expr_uses_collation(expr, name),
        Expr::String(_) | Expr::Number(_) | Expr::Boolean(_) | Expr::Null | Expr::Param(_) | Expr::Column { .. } => false,
        Expr::And(l) | Expr::Or(l) | Expr::Array(l, _) | Expr::Row(l, _) => l.iter().any(|x| expr_uses_collation(x, name)),
        Expr::Not(x)
        | Expr::Neg(x, _)
        | Expr::Plus(x, _)
        | Expr::IsNull { expr: x, .. }
        | Expr::IsBool { expr: x, .. }
        | Expr::IsUnknown { expr: x, .. }
        | Expr::Named(_, x)
        | Expr::Cast { expr: x, .. } => expr_uses_collation(x, name),
        Expr::Binary { left, right, .. } | Expr::Distinct { left, right, .. } => {
            expr_uses_collation(left, name) || expr_uses_collation(right, name)
        }
        Expr::SimilarTo { expr, pattern, escape, .. } | Expr::Like { expr, pattern, escape, .. } => {
            expr_uses_collation(expr, name)
                || expr_uses_collation(pattern, name)
                || escape.as_ref().is_some_and(|x| expr_uses_collation(x, name))
        }
        Expr::In { expr, list, .. } => expr_uses_collation(expr, name) || list.iter().any(|x| expr_uses_collation(x, name)),
        Expr::Between { expr, low, high, .. } => {
            expr_uses_collation(expr, name) || expr_uses_collation(low, name) || expr_uses_collation(high, name)
        }
        Expr::Subscript { expr, subs, .. } => {
            expr_uses_collation(expr, name)
                || subs.iter().any(|s| match s {
                    Subscript::Index(x) => expr_uses_collation(x, name),
                    Subscript::Slice(l, u) => l.iter().chain(u).any(|x| expr_uses_collation(x, name)),
                })
        }
        Expr::Case { operand, whens, otherwise, .. } => {
            operand.iter().chain(otherwise).any(|x| expr_uses_collation(x, name))
                || whens.iter().any(|(w, t)| expr_uses_collation(w, name) || expr_uses_collation(t, name))
        }
        Expr::Scalar(s, _) | Expr::ArraySelect(s, _) | Expr::Exists(s) => select_uses_collation(s, name),
        Expr::Quantified { expr, select, .. } => expr_uses_collation(expr, name) || select_uses_collation(select, name),
        Expr::QuantifiedArray { expr, array, .. } => expr_uses_collation(expr, name) || expr_uses_collation(array, name),
        Expr::Window { call, over, .. } => {
            expr_uses_collation(call, name)
                || over.partition.iter().chain(over.order.iter().map(|o| &o.expr)).any(|x| expr_uses_collation(x, name))
        }
        Expr::Call { args, agg, .. } => {
            args.iter().any(|x| expr_uses_collation(x, name))
                || agg.as_ref().is_some_and(|a| {
                    a.order.iter().any(|o| expr_uses_collation(&o.expr, name))
                        || a.filter.as_ref().is_some_and(|x| expr_uses_collation(x, name))
                })
        }
    }
}

fn from_uses_collation(f: &From, name: &str) -> bool {
    match f {
        From::Table(_) => false,
        From::Select { select, .. } => select_uses_collation(select, name),
        From::Join { left, right, on, .. } => {
            from_uses_collation(left, name)
                || from_uses_collation(right, name)
                || matches!(on, JoinOn::On(e) if expr_uses_collation(e, name))
        }
        From::Function(f) => f.args.iter().any(|e| expr_uses_collation(e, name)),
    }
}

fn select_uses_collation(s: &Select, name: &str) -> bool {
    s.with.iter().any(|w| select_uses_collation(&w.select, name))
        || s.set.as_ref().is_some_and(|op| op.inputs.iter().any(|i| select_uses_collation(i, name)))
        || s.items.iter().any(|it| matches!(it, SelectItem::Expr { expr, .. } if expr_uses_collation(expr, name)))
        || s.from.as_ref().is_some_and(|f| from_uses_collation(f, name))
        || s.filter.as_ref().is_some_and(|e| expr_uses_collation(e, name))
        || s.group.iter().chain(&s.order).any(|o| expr_uses_collation(&o.expr, name))
        || s.having.as_ref().is_some_and(|e| expr_uses_collation(e, name))
        || s.windows.iter().any(|(_, o)| o.partition.iter().chain(o.order.iter().map(|x| &x.expr)).any(|e| expr_uses_collation(e, name)))
}
