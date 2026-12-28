//! Dziedziczenie tabel w DDL (0.15.0, 27c): `INHERITS`, `INHERIT`, `NO INHERIT` i przenoszenie zmian rodzica na dzieci.
//!
//! Dziecko ma własny, pełny opis. Przy każdej kolumnie i każdym CHECK pamięta tylko, czy ma je **wyłącznie** po rodzicach; ilu ich jest,
//! wynika z opisów rodziców. Dlatego po każdej zmianie u rodzica wystarczy [`settle`]: co przestało mieć oparcie w rodzicach, staje się własne.
//! Kolumna albo warunek, które dziecko ma tylko po rodzicach, znikają razem z ostatnim z nich.
//!
//! W trakcie zmiany opisy rodzica i dzieci na chwilę do siebie nie pasują; nikt nie może wtedy czytać takiej rodziny
//! ([`super::super::inherit::family`]).

use std::collections::HashSet;

use super::partitions::{same_text, shared_numbers, unmarked};
use super::*;
use super::super::catalog::Origin;
use super::super::inherit::descendants;
use super::super::like::Move;

/// Najdłuższy łańcuch rodzic – dziecko (chroni stos rekurencji).
const MAX_LEVELS: usize = 32;

type Key = (String, String);

fn key(t: &Table) -> Key {
    (t.schema.clone(), t.name.clone())
}

fn load(w: &mut WriteView, (schema, name): &Key) -> Result<Table> {
    catalog::load_one(&mut *w, schema, name)?.ok_or_else(|| Error::Corruption(format!("table \"{schema}.{name}\" does not exist")))
}

/// Opis tabeli z rodziny, gotowy do zmiany.
fn open(w: &mut WriteView, env: Env, k: &Key) -> Result<Table> {
    let t = load(w, k)?;
    env.check_unused(w, &t.schema, &t.name, "ALTER TABLE")?;
    rowlock::table(t.id, &t.name)?;
    Ok(t)
}

fn notice(message: String, detail: Option<&str>) {
    routine::emit_notice(routine::Notice { code: "00000", message, detail: detail.map(Into::into), hint: None });
}

fn at_start(text: &str) -> Name {
    Name { text: text.to_string(), pos: 0 }
}

/// NOT NULL, które przechodzi na dzieci.
fn passes_null(c: &Column) -> bool {
    c.not_null && !c.null_no_inherit
}

/// Warunek CHECK, który przechodzi na dzieci.
fn passes_check(t: &Table, name: &str) -> bool {
    t.checks.iter().any(|k| k.name == name && !k.no_inherit)
}

fn parents_of(w: &mut WriteView, t: &Table) -> Result<Vec<Table>> {
    t.parents.iter().map(|p| load(w, p)).collect()
}

/// Znaczniki pochodzenia zgodne z tym, co rodzice jeszcze mają.
fn settle(w: &mut WriteView, t: &mut Table) -> Result<()> {
    let parents = parents_of(w, t)?;
    for c in &mut t.columns {
        let mut above = parents.iter().filter_map(|p| p.column(&c.name).map(|i| &p.columns[i])).peekable();
        c.inherited &= above.peek().is_some();
        c.null_inherited &= above.any(passes_null);
    }
    for k in t.checks.iter_mut().filter(|k| k.origin != Origin::Own) {
        if !parents.iter().any(|p| passes_check(p, &k.name)) {
            k.origin = Origin::Own;
        }
    }
    Ok(())
}

/// Liczba pokoleń od tabeli w dół albo w górę (sama tabela = 1).
fn levels(w: &mut WriteView, t: &Table, next: fn(&Table) -> &Vec<Key>) -> Result<usize> {
    let mut layer: HashSet<Key> = HashSet::from([key(t)]);
    let mut n = 0;
    while !layer.is_empty() && n <= MAX_LEVELS {
        let mut below = HashSet::new();
        for k in &layer {
            below.extend(next(&load(w, k)?).iter().cloned());
        }
        (layer, n) = (below, n + 1);
    }
    Ok(n)
}

fn check_levels(n: usize) -> Result<()> {
    match n > MAX_LEVELS {
        true => Err(sql_err("54001", format!("tables can inherit at most {MAX_LEVELS} levels deep"))),
        false => Ok(()),
    }
}

// ---------------------------------------------------------------- CREATE TABLE ... INHERITS

fn wrong(msg: String, pos: usize) -> Error {
    sql_err_at("42809", msg, pos)
}

/// Czy z tej tabeli może dziedziczyć tabela ze schematu `schema`?
fn check_parent(p: &Table, schema: &str, pos: usize, what: &str) -> Result<()> {
    if p.is_partitioned() {
        return Err(wrong(format!("cannot inherit from partitioned table \"{}\"", p.name), pos));
    }
    if p.parent.is_some() {
        return Err(wrong(what.to_string(), pos));
    }
    match (temp::is_temp_schema(&p.schema), temp::is_temp_schema(schema)) {
        (true, false) => Err(wrong(format!("cannot inherit from temporary relation \"{}\"", p.name), pos)),
        // PostgreSQL pozwala: inne sesje takiego dziecka po prostu nie widzą
        (false, true) => Err(sql_err_at("0A000", format!("a temporary table cannot inherit from permanent table \"{}\"", p.name), pos)),
        _ => Ok(()),
    }
}

/// Rodzice z `INHERITS (...)`.
pub(super) fn parents(w: &mut WriteView, env: Env, schema: &str, c: &CreateTable) -> Result<Vec<Table>> {
    let mut out: Vec<Table> = Vec::with_capacity(c.inherits.len());
    for n in &c.inherits {
        let Some(p) = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n)? else {
            if env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), n)?.is_some() {
                return Err(wrong(format!("inherited relation \"{}\" is not a table or foreign table", n.name.text), n.pos()));
            }
            return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", n.name.text), n.pos()));
        };
        if p.materialized.is_some() {
            return Err(wrong(format!("inherited relation \"{}\" is not a table or foreign table", p.name), n.pos()));
        }
        if out.iter().any(|x| x.id == p.id) {
            return Err(sql_err_at("42P07", format!("relation \"{}\" would be inherited from more than once", p.name), n.pos()));
        }
        check_parent(&p, schema, n.pos(), &format!("cannot inherit from partition \"{}\"", p.name))?;
        env.check_unused(w, &p.schema, &p.name, "CREATE TABLE")?;
        rowlock::table(p.id, &p.name)?;
        check_levels(levels(w, &p, |t| &t.parents)? + 1)?;
        out.push(load(w, &key(&p))?);
    }
    if let Some(by) = c.partition_by.as_ref().filter(|_| !out.is_empty()) {
        return Err(sql_err_at("42P17", "cannot create partitioned table as inheritance child", by.pos));
    }
    Ok(out)
}

/// Sortowanie kolumny. Jak w PostgreSQL liczy się nazwa: `"C"` to co innego niż domyślne, choć układa tak samo.
fn collation_of(c: &Column) -> (Option<&str>, &str) {
    let schema = c.collation_schema.as_deref().filter(|s| !s.is_empty() && *s != "pg_catalog");
    (schema, c.collation_name.as_deref().unwrap_or("default"))
}

/// Ta sama kolumna z dwóch miejsc musi mieć ten sam typ i sortowanie.
fn conflict(what: &str, a: &Column, b: &Column) -> Result<()> {
    if a.ty != b.ty {
        return Err(sql_err("42804", format!("{what} \"{}\" has a type conflict", a.name))
            .with_detail(format!("{} versus {}", enum_type::display_type_name(a.ty), enum_type::display_type_name(b.ty))));
    }
    if collation_of(a) != collation_of(b) {
        return Err(sql_err("42P21", format!("{what} \"{}\" has a collation conflict", a.name))
            .with_detail(format!("\"{}\" versus \"{}\"", collation_of(a).1, collation_of(b).1)));
    }
    Ok(())
}

fn different_kind(parent: &Column, child: &Column, code: &'static str) -> Error {
    let kind = |c: &Column| if c.is_virtual { "VIRTUAL" } else { "STORED" };
    sql_err(code, format!("column \"{}\" inherits from generated column of different kind", parent.name))
        .with_detail(format!("Parent column is {}, child column is {}.", kind(parent), kind(child)))
}

/// Wartość domyślna albo wyrażenie kolumny rodzica dla tabeli `to`.
fn inherited_default(w: &mut WriteView, to: &Move, c: &Column) -> Result<Option<(Expr, String)>> {
    match &c.default {
        Some((_, text)) => to.expr(w, text).map(Some),
        // `serial` bierze numery z sekwencji rodzica, a IDENTITY się nie dziedziczy
        None if c.identity.is_none() => shared_numbers(to.from, c),
        None => Ok(None),
    }
}

/// Kolumny nowego dziecka: najpierw wszystkich rodziców, potem własne; wspólne są scalane.
pub(super) fn columns(w: &mut WriteView, parents: &[Table], (schema, table): (&str, &str), own: Vec<Column>) -> Result<Vec<Column>> {
    let mut out: Vec<Column> = Vec::new();
    let mut unclear: Vec<String> = Vec::new(); // różne wartości domyślne u rodziców
    for p in parents {
        let to = Move { from: p, schema, table };
        for old in &p.columns {
            let default = inherited_default(w, &to, old)?;
            let not_null = passes_null(old);
            if let Some(c) = out.iter_mut().find(|c| c.name == old.name) {
                notice(format!("merging multiple inherited definitions of column \"{}\"", c.name), None);
                conflict("inherited column", c, old)?;
                if (c.generated, c.is_virtual) != (old.generated, old.is_virtual) {
                    return Err(sql_err("42804", format!("inherited column \"{}\" has a generation conflict", c.name)));
                }
                c.not_null |= not_null;
                c.null_inherited = c.not_null;
                match (&c.default, default) {
                    (None, d) => c.default = d,
                    (Some(a), Some(b)) if !same_text(schema, &a.1, &b.1) => unclear.push(c.name.clone()),
                    _ => {}
                }
                continue;
            }
            let c = Column { default, not_null, inherited: true, null_inherited: not_null, null_no_inherit: false, identity: None, sequence: None, comment: None, ..old.clone() };
            out.push(c);
        }
    }
    for (n, new) in own.into_iter().enumerate() {
        let Some(at) = out.iter().position(|c| c.name == new.name) else {
            out.push(new);
            continue;
        };
        let c = &mut out[at];
        match at == n {
            true => notice(format!("merging column \"{}\" with inherited definition", c.name), None),
            false => notice(
                format!("moving and merging column \"{}\" with inherited definition", c.name),
                Some("User-specified column moved to the position of the inherited column."),
            ),
        }
        conflict("column", c, &new)?;
        let bad = |msg: String| Err(sql_err("42611", msg));
        if c.generated {
            if new.default.is_some() && !new.generated || new.sequence.is_some() && new.identity.is_none() {
                return bad(format!("column \"{}\" inherits from generated column but specifies default", c.name));
            }
            if new.identity.is_some() {
                return bad(format!("column \"{}\" inherits from generated column but specifies identity", c.name));
            }
            if new.generated && new.is_virtual != c.is_virtual {
                return Err(different_kind(c, &new, "42611"));
            }
        } else if new.generated {
            return Err(sql_err("42611", format!("child column \"{}\" specifies generation expression", c.name))
                .with_hint("A child table column cannot be generated unless its parent column is."));
        }
        if new.default.is_some() || new.sequence.is_some() {
            unclear.retain(|n| *n != c.name);
            c.default = new.default;
        }
        (c.identity, c.sequence, c.comment) = (new.identity, new.sequence, new.comment);
        c.inherited = false;
        c.not_null |= new.not_null;
        c.null_inherited &= !new.not_null;
    }
    if let Some(c) = out.iter().find(|c| unclear.contains(&c.name)) {
        let (what, give) = if c.generated { ("generation expressions", "generation expression") } else { ("default values", "default") };
        return Err(sql_err("42611", format!("column \"{}\" inherits conflicting {what}", c.name))
            .with_hint(format!("To resolve the conflict, specify a {give} explicitly.")));
    }
    Ok(out)
}

/// Nowe dziecko dostaje rodziców, a oni – je, razem z ich warunkami CHECK.
pub(super) fn link(w: &mut WriteView, env: Env, t: &mut Table, parents: &[Table]) -> Result<()> {
    t.parents = parents.iter().map(key).collect();
    catalog::save_table(w, t)?;
    for p in parents {
        let mut p = load(w, &key(p))?;
        p.children.push(key(t));
        catalog::save_table(w, &p)?;
    }
    for p in parents {
        for k in p.checks.iter().filter(|k| !k.no_inherit) {
            let (expr, text) = Move { from: p, schema: &t.schema, table: &t.name }.expr(w, &k.text)?;
            if let Some(own) = t.checks.iter().find(|x| x.name == k.name) {
                if same_text(&t.schema, &own.text, &text) {
                    continue;
                }
                return Err(sql_err("42710", format!("check constraint name \"{}\" appears multiple times but with different expressions", k.name)));
            }
            add_check(w, env, t, Some(&at_start(&k.name)), &[], (expr, text), zone::Literals::Utc, true, false)?;
            t.checks.iter_mut().filter(|x| x.name == k.name).for_each(|x| x.origin = Origin::Parent);
        }
    }
    Ok(())
}

/// Własny CHECK nowego dziecka o nazwie odziedziczonego: ten sam warunek jest scalany (`true`), inny to błąd.
pub(super) fn merged_check(t: &mut Table, name: &Name, text: &str, no_inherit: bool) -> Result<bool> {
    let (schema, table) = key(t);
    let Some(k) = t.checks.iter_mut().find(|k| k.name == name.text && k.origin == Origin::Parent) else { return Ok(false) };
    if !same_text(&schema, &k.text, text) {
        return Err(sql_err_at("42710", format!("constraint \"{}\" for relation \"{table}\" already exists", name.text), name.pos));
    }
    if no_inherit {
        return Err(sql_err_at("42P17", format!("constraint \"{}\" conflicts with inherited constraint on relation \"{table}\"", name.text), name.pos));
    }
    notice(format!("merging constraint \"{}\" with inherited definition", name.text), None);
    k.origin = Origin::Both;
    Ok(true)
}

// ---------------------------------------------------------------- INHERIT i NO INHERIT

fn refuse_partition(t: &Table) -> Result<()> {
    let no = |msg: &str| Err(sql_err("42809", msg));
    match () {
        () if t.is_partitioned() => no("cannot change inheritance of partitioned table"),
        () if t.parent.is_some() => no("cannot change inheritance of a partition"),
        () => Ok(()),
    }
}

fn find(w: &mut WriteView, env: Env, n: &ObjectName) -> Result<Table> {
    match env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n)? {
        Some(p) if p.materialized.is_none() => load(w, &key(&p)),
        None if env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), n)?.is_none() => {
            Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", n.name.text), n.pos()))
        }
        _ => Err(wrong(format!("ALTER action INHERIT cannot be performed on relation \"{}\"", n.name.text), n.pos())),
    }
}

fn add_parent(w: &mut WriteView, env: Env, t: &mut Table, n: &ObjectName) -> Result<()> {
    refuse_partition(t)?;
    let mut p = find(w, env, n)?;
    check_parent(&p, &t.schema, n.pos(), "cannot inherit from a partition")?;
    if p.id == t.id || descendants(w, t)?.iter().any(|x| x.id == p.id) {
        return Err(sql_err_at("42P07", "circular inheritance not allowed", n.pos()).with_detail(format!("\"{}\" is already a child of \"{}\".", p.name, t.name)));
    }
    if let Some(tr) = t.triggers.iter().find(|tr| tr.level == TriggerLevel::Row && (tr.old_table.is_some() || tr.new_table.is_some())) {
        return Err(sql_err("0A000", format!("trigger \"{}\" prevents table \"{}\" from becoming an inheritance child", tr.name, t.name))
            .with_detail("ROW triggers with transition tables are not supported in inheritance hierarchies."));
    }
    if t.parents.contains(&key(&p)) {
        return Err(sql_err_at("42P07", format!("relation \"{}\" would be inherited from more than once", p.name), n.pos()));
    }
    check_levels(levels(w, &p, |t| &t.parents)? + levels(w, t, |t| &t.children)?)?;
    env.check_unused(w, &p.schema, &p.name, "ALTER TABLE")?;
    rowlock::table(p.id, &p.name)?;
    for a in &p.columns {
        let Some(i) = t.column(&a.name) else { return Err(sql_err("42804", format!("child table is missing column \"{}\"", a.name))) };
        same_column(t, i, a)?;
        if passes_null(a) && !t.columns[i].not_null {
            return Err(unmarked(t, i));
        }
    }
    for k in p.checks.iter().filter(|k| !k.no_inherit) {
        let (_, text) = Move { from: &p, schema: &t.schema, table: &t.name }.expr(w, &k.text)?;
        let (schema, table) = key(t);
        let Some(own) = t.checks.iter_mut().find(|x| x.name == k.name) else {
            return Err(sql_err("42804", format!("child table is missing constraint \"{}\"", k.name)));
        };
        if !same_text(&schema, &own.text, &text) {
            return Err(sql_err("42804", format!("child table \"{table}\" has different definition for check constraint \"{}\"", k.name)));
        }
        no_clash(own, k, "child table", &table)?;
        if own.origin == Origin::Own {
            own.origin = Origin::Both;
        }
    }
    t.parents.push(key(&p));
    catalog::save_table(w, t)?;
    p.children.push(key(t));
    catalog::save_table(w, &p)
}

/// Warunek dziecka `own` ma objąć także warunek rodzica `k`.
fn no_clash(own: &Check, k: &Check, kind: &str, table: &str) -> Result<()> {
    let what = match () {
        () if own.no_inherit => "non-inherited",
        () if own.not_valid && !k.not_valid => "NOT VALID",
        () => return Ok(()),
    };
    Err(sql_err("42P17", format!("constraint \"{}\" conflicts with {what} constraint on {kind} \"{table}\"", k.name)))
}

/// Czy kolumna `i` dziecka może być kolumną `a` rodzica?
fn same_column(t: &Table, i: usize, a: &Column) -> Result<()> {
    let b = &t.columns[i];
    let bad = |msg: String| Err(sql_err("42804", msg));
    if a.ty != b.ty {
        return bad(format!("child table \"{}\" has different type for column \"{}\"", t.name, a.name));
    }
    if collation_of(a) != collation_of(b) {
        return Err(sql_err("42P21", format!("child table \"{}\" has different collation for column \"{}\"", t.name, a.name)));
    }
    match (a.generated, b.generated) {
        (true, false) => bad(format!("column \"{}\" in child table must be a generated column", a.name)),
        (false, true) => bad(format!("column \"{}\" in child table must not be a generated column", a.name)),
        (true, true) if a.is_virtual != b.is_virtual => Err(different_kind(a, b, "42804")),
        _ => Ok(()),
    }
}

fn drop_parent(w: &mut WriteView, env: Env, t: &mut Table, n: &ObjectName) -> Result<()> {
    refuse_partition(t)?;
    let mut p = find(w, env, n)?;
    if !t.parents.contains(&key(&p)) {
        return Err(sql_err_at("42P01", format!("relation \"{}\" is not a parent of relation \"{}\"", p.name, t.name), n.pos()));
    }
    env.check_unused(w, &p.schema, &p.name, "ALTER TABLE")?;
    rowlock::table(p.id, &p.name)?;
    t.parents.retain(|x| *x != key(&p));
    settle(w, t)?;
    catalog::save_table(w, t)?;
    p.children.retain(|x| *x != key(t));
    catalog::save_table(w, &p)
}

// ---------------------------------------------------------------- ALTER TABLE

/// Jedna zmiana z `ALTER TABLE` razem z potomkami; `None` = tabela nie dziedziczy i nikt z niej nie dziedziczy.
pub(super) fn alter_family(w: &mut WriteView, env: Env, t: &mut Table, a: &Alter, only: bool) -> Result<Option<()>> {
    match a {
        Alter::Inherit(p) => add_parent(w, env, t, p)?,
        Alter::NoInherit(p) => drop_parent(w, env, t, p)?,
        Alter::Attach { .. } | Alter::Detach(_) => return Ok(None),
        _ if !t.inherits() => return Ok(None),
        _ => change(w, env, t, a, only)?,
    }
    if let Some(new) = catalog::load(&mut *w, &t.schema, &t.name)? {
        *t = new;
    }
    Ok(Some(()))
}

fn change(w: &mut WriteView, env: Env, t: &mut Table, a: &Alter, only: bool) -> Result<()> {
    refuse_inherited(w, t, a)?;
    let only = only && !t.children.is_empty();
    if only {
        refuse_only(t, a)?;
    }
    let below: Vec<Key> = if only { vec![] } else { descendants(w, t)?.iter().map(key).collect() };
    let everywhere = |w: &mut WriteView, t: &mut Table| -> Result<()> {
        alter(w, env, t, a)?;
        below.iter().try_for_each(|k| {
            let mut c = open(w, env, k)?;
            alter(w, env, &mut c, a)
        })
    };
    match a {
        Alter::DropColumn { name, cascade, .. } if t.column(&name.text).is_some() => drop_everywhere(w, env, t, name, *cascade, only),
        Alter::RenameColumn(name, _) if t.column(&name.text).is_some() => {
            let has = |p: &Table| p.column(&name.text).is_some();
            outside(w, t, &below, &has, &|_| sql_err_at("42P16", format!("cannot rename inherited column \"{}\"", name.text), name.pos))?;
            everywhere(w, t)
        }
        Alter::Type { column: name, .. } if t.column(&name.text).is_some() => {
            let has = |p: &Table| p.column(&name.text).is_some();
            outside(w, t, &below, &has, &|c| sql_err_at("42P16", format!("cannot alter inherited column \"{}\" of relation \"{c}\"", name.text), name.pos))?;
            everywhere(w, t)
        }
        Alter::RenameConstraint(name, _) if passes_check(t, &name.text) => {
            let has = |p: &Table| passes_check(p, &name.text);
            outside(w, t, &below, &has, &|_| sql_err_at("42P16", format!("cannot rename inherited constraint \"{}\"", name.text), name.pos))?;
            everywhere(w, t)
        }
        Alter::Default { .. } | Alter::Expression { .. } => everywhere(w, t),
        Alter::Validate(name) if passes_check(t, &name.text) => everywhere(w, t),
        Alter::Add { element, not_valid, .. } => add(w, env, t, a, element, *not_valid, only),
        Alter::DropConstraint { name, cascade, .. } => {
            let passed = passes_check(t, &name.text);
            alter(w, env, t, a)?;
            t.children.iter().filter(|_| passed).try_for_each(|c| check_gone(w, env, c, &name.text, *cascade, only))
        }
        Alter::NotNull { column: name, set: true } => {
            let c = column(t, name)?;
            if t.columns[c].not_null {
                if t.columns[c].null_no_inherit && !only {
                    return Err(fixed_null(t, c));
                }
                t.columns[c].null_inherited = false;
                return catalog::save_table(w, t);
            }
            alter(w, env, t, a)?;
            if only {
                t.columns[c].null_no_inherit = true;
                return catalog::save_table(w, t);
            }
            t.children.iter().try_for_each(|k| null_below(w, env, k, &name.text))
        }
        Alter::NotNull { column: name, set: false } => {
            let passed = t.column(&name.text).is_some_and(|c| passes_null(&t.columns[c]));
            alter(w, env, t, a)?;
            t.children.iter().filter(|_| passed).try_for_each(|k| null_gone(w, env, k, &name.text, only))
        }
        _ => alter(w, env, t, a),
    }
}

fn fixed_null(t: &Table, c: usize) -> Error {
    let name = format!("{}_{}_not_null", t.name, t.columns[c].name);
    sql_err("0A000", format!("cannot change NO INHERIT status of NOT NULL constraint \"{name}\" on relation \"{}\"", t.name))
}

/// Zmiana obejmuje `t` i `below`; nie wolno jej zrobić, gdy któryś potomek ma tę samą rzecz także po rodzicu spoza tej grupy.
fn outside(w: &mut WriteView, t: &Table, below: &[Key], has: &dyn Fn(&Table) -> bool, error: &dyn Fn(&str) -> Error) -> Result<()> {
    for k in below {
        for p in load(w, k)?.parents {
            if p != key(t) && !below.contains(&p) && has(&load(w, &p)?) {
                return Err(error(&k.1));
            }
        }
    }
    Ok(())
}

fn add(w: &mut WriteView, env: Env, t: &mut Table, a: &Alter, element: &CreateTable, not_valid: bool, only: bool) -> Result<()> {
    let old = t.clone();
    if let Some(c) = element.columns.first().filter(|c| c.sequence.as_ref().is_some_and(|s| s.0.is_some()) && t.column(&c.name.text).is_none())
        && !t.children.is_empty()
    {
        return Err(sql_err_at("42P16", "cannot recursively add identity column to table that has child tables", c.name.pos));
    }
    alter(w, env, t, a)?;
    let mut keyed = t.primary_key.clone();
    keyed.extend(t.indexes.iter().filter(|ix| ix.primary).flat_map(Index::key_columns));
    keyed.iter().for_each(|&c| t.columns[c].null_inherited = false);
    let was_null = |c: &&Column| old.column(&c.name).is_none_or(|i| !old.columns[i].not_null);
    let nulls: Vec<String> = t.columns.iter().filter(|c| c.not_null).filter(was_null).map(|c| c.name.clone()).collect();
    if only {
        t.columns.iter_mut().filter(|c| nulls.contains(&c.name)).for_each(|c| c.null_no_inherit = true);
    }
    catalog::save_table(w, t)?;
    if only || t.children.is_empty() {
        return Ok(());
    }
    let checks: Vec<Check> = t.checks.iter().filter(|k| !k.no_inherit && !old.checks.iter().any(|x| x.name == k.name)).cloned().collect();
    for k in &t.children {
        if let Some(col) = element.columns.first().filter(|_| t.columns.len() > old.columns.len()) {
            column_below(w, env, t, k, col)?;
        }
        checks.iter().try_for_each(|x| check_below(w, env, t, k, x, not_valid))?;
        nulls.iter().try_for_each(|n| null_below(w, env, k, n))?;
    }
    Ok(())
}

/// Nowa kolumna rodzica `p` w dziecku `k` i niżej.
fn column_below(w: &mut WriteView, env: Env, p: &Table, k: &Key, col: &ColumnSpec) -> Result<()> {
    let mut c = open(w, env, k)?;
    let new = &p.columns[column(p, &col.name)?];
    if let Some(i) = c.column(&new.name) {
        same_column(&c, i, new)?;
        notice(format!("merging definition of column \"{}\" for child \"{}\"", new.name, c.name), None);
        return Ok(());
    }
    let default = shared_numbers(p, new)?.or_else(|| col.default.clone());
    let mut alone = CreateTable::new(ObjectName::unqualified(at_start(&c.name)));
    alone.columns.push(ColumnSpec { default, sequence: None, ..col.clone() });
    alter(w, env, &mut c, &Alter::Add { if_not_exists: false, element: Box::new(alone), not_valid: false })?;
    let i = c.columns.len() - 1;
    (c.columns[i].inherited, c.columns[i].null_inherited) = (true, c.columns[i].not_null);
    catalog::save_table(w, &c)?;
    c.children.iter().try_for_each(|next| column_below(w, env, &c, next, col))
}

fn check_below(w: &mut WriteView, env: Env, p: &Table, k: &Key, check: &Check, not_valid: bool) -> Result<()> {
    let mut c = open(w, env, k)?;
    let (expr, text) = Move { from: p, schema: &c.schema, table: &c.name }.expr(w, &check.text)?;
    let (schema, table) = key(&c);
    if let Some(own) = c.checks.iter_mut().find(|x| x.name == check.name) {
        if !same_text(&schema, &own.text, &text) {
            return Err(sql_err("42710", format!("constraint \"{}\" for relation \"{table}\" already exists", check.name)));
        }
        no_clash(own, check, "relation", &table)?;
        notice(format!("merging constraint \"{}\" with inherited definition", check.name), None);
        if own.origin == Origin::Own {
            own.origin = Origin::Both;
        }
        return catalog::save_table(w, &c);
    }
    add_check(w, env, &mut c, Some(&at_start(&check.name)), &[], (expr, text), zone::Literals::Utc, !not_valid, false)?;
    c.checks.iter_mut().filter(|x| x.name == check.name).for_each(|x| x.origin = Origin::Parent);
    catalog::save_table(w, &c)?;
    c.children.iter().try_for_each(|next| check_below(w, env, &c, next, check, not_valid))
}

/// Rodzic nie ma już warunku `name`: dziecko, które miało go tylko po nim, też go traci.
fn check_gone(w: &mut WriteView, env: Env, k: &Key, name: &str, cascade: bool, only: bool) -> Result<()> {
    let mut c = open(w, env, k)?;
    let origin = |c: &Table| c.checks.iter().find(|x| x.name == name).map(|x| x.origin);
    let before = origin(&c);
    settle(w, &mut c)?;
    if only || before != Some(Origin::Parent) || origin(&c) != Some(Origin::Own) {
        return catalog::save_table(w, &c);
    }
    alter(w, env, &mut c, &Alter::DropConstraint { name: at_start(name), if_exists: true, cascade })?;
    c.children.iter().try_for_each(|next| check_gone(w, env, next, name, cascade, false))
}

fn null_below(w: &mut WriteView, env: Env, k: &Key, name: &str) -> Result<()> {
    let mut c = open(w, env, k)?;
    let i = column(&c, &at_start(name))?;
    if c.columns[i].null_no_inherit {
        return Err(fixed_null(&c, i));
    }
    // dzieci tabeli, która kolumnę dostała przed chwilą od rodzica, mogły mieć własną bez NOT NULL
    if !c.columns[i].not_null {
        alter(w, env, &mut c, &Alter::NotNull { column: at_start(name), set: true })?;
        c.columns[i].null_inherited = true;
        catalog::save_table(w, &c)?;
    }
    c.children.iter().try_for_each(|next| null_below(w, env, next, name))
}

fn null_gone(w: &mut WriteView, env: Env, k: &Key, name: &str, only: bool) -> Result<()> {
    let mut c = open(w, env, k)?;
    let i = column(&c, &at_start(name))?;
    let before = c.columns[i].null_inherited;
    settle(w, &mut c)?;
    if only || !before || c.columns[i].null_inherited || c.columns[i].identity.is_some() {
        return catalog::save_table(w, &c);
    }
    alter(w, env, &mut c, &Alter::NotNull { column: at_start(name), set: false })?;
    c.children.iter().try_for_each(|next| null_gone(w, env, next, name, false))
}

/// `DROP COLUMN` w tabeli i w potomkach, którzy mają tę kolumnę tylko po tabelach, które ją tracą.
fn drop_everywhere(w: &mut WriteView, env: Env, t: &mut Table, name: &Name, cascade: bool, only: bool) -> Result<()> {
    let below = descendants(w, t)?;
    let mut gone = vec![t.clone()];
    let mut grown = !only;
    while grown {
        grown = false;
        for c in &below {
            if gone.iter().any(|g| g.id == c.id) || !c.column(&name.text).is_some_and(|i| c.columns[i].inherited) {
                continue;
            }
            let mut kept = false;
            for p in &c.parents {
                kept |= !gone.iter().any(|g| key(g) == *p) && load(w, p)?.column(&name.text).is_some();
            }
            if !kept {
                gone.push(c.clone());
                grown = true;
            }
        }
    }
    // kolumna generowana dziecka może zależeć od innych kolumn niż u rodzica, a rodzicowi nie wolno jej zabrać
    for g in &gone {
        for x in g.generated_from(column(g, name)?) {
            let other = &g.columns[x].name;
            for p in &g.parents {
                let p = match gone.iter().find(|x| key(x) == *p) {
                    Some(p) => p.clone(),
                    None => load(w, p)?,
                };
                let follows = p.column(&name.text).filter(|_| gone.iter().any(|x| x.id == p.id)).is_some_and(|c| p.generated_from(c).iter().any(|&i| p.columns[i].name == *other));
                if p.column(other).is_some() && !follows {
                    let msg = format!("cannot drop column {} of table {} because inherited column {other} depends on it", name.text, g.name);
                    return Err(sql_err_at("2BP01", msg, name.pos));
                }
            }
        }
    }
    let drop = Alter::DropColumn { name: name.clone(), if_exists: true, cascade };
    children_first(&mut gone);
    for g in &gone {
        // `CASCADE` poprzedniej tabeli mógł już zmienić albo usunąć tę
        if catalog::load_one(&mut *w, &g.schema, &g.name)?.is_some() {
            let mut g = open(w, env, &key(g))?;
            alter(w, env, &mut g, &drop)?;
        }
    }
    for c in &below {
        if let Some(mut c) = catalog::load_one(&mut *w, &c.schema, &c.name)? {
            settle(w, &mut c)?;
            catalog::save_table(w, &c)?;
        }
    }
    Ok(())
}

/// Kolumna, która znika z powodu `CASCADE` innego obiektu, znika naraz z całej rodziny.
pub(super) fn cascade_column(w: &mut WriteView, env: Env, t: &mut Table, name: &str) -> Result<()> {
    catalog::save_table(w, t)?;
    for p in t.parents.clone() {
        if let Some(mut p) = catalog::load_one(&mut *w, &p.0, &p.1)?
            && p.column(name).is_some()
        {
            cascade_column(w, env, &mut p, name)?;
        }
    }
    if let Some(mut now) = catalog::load_one(&mut *w, &t.schema, &t.name)?
        && now.column(name).is_some()
    {
        drop_everywhere(w, env, &mut now, &at_start(name), true, false)?;
    }
    if let Some(now) = catalog::load(&mut *w, &t.schema, &t.name)? {
        *t = now;
    }
    Ok(())
}

/// Czego nie da się zmienić w dziecku, bo ma to po rodzicu.
fn refuse_inherited(w: &mut WriteView, t: &Table, a: &Alter) -> Result<()> {
    if t.parents.is_empty() {
        return Ok(());
    }
    let parents = parents_of(w, t)?;
    let above = |n: &Name| parents.iter().filter_map(|p| p.column(&n.text).map(|i| &p.columns[i])).collect::<Vec<_>>();
    let has = |n: &Name| t.column(&n.text).is_some() && !above(n).is_empty();
    let no = |msg: String, pos: usize| Err(sql_err_at("42P16", msg, pos));
    let inherited = |n: &Name| t.checks.iter().any(|k| k.name == n.text && k.origin != Origin::Own);
    match a {
        Alter::DropColumn { name, .. } if has(name) => no(format!("cannot drop inherited column \"{}\"", name.text), name.pos),
        Alter::RenameColumn(name, _) if has(name) => no(format!("cannot rename inherited column \"{}\"", name.text), name.pos),
        Alter::Type { column: name, .. } if has(name) => no(format!("cannot alter inherited column \"{}\"", name.text), name.pos),
        Alter::Expression { column: name, expr: None, .. } if above(name).iter().any(|c| c.generated) => {
            no("cannot drop generation expression from inherited column".into(), name.pos)
        }
        Alter::NotNull { column: name, set: false } if above(name).into_iter().any(passes_null) => {
            no(format!("cannot drop inherited constraint \"{0}_{1}_not_null\" of relation \"{0}\"", t.name, name.text), name.pos)
        }
        Alter::DropConstraint { name, .. } if inherited(name) => {
            no(format!("cannot drop inherited constraint \"{}\" of relation \"{}\"", name.text, t.name), name.pos)
        }
        Alter::RenameConstraint(name, _) if inherited(name) => no(format!("cannot rename inherited constraint \"{}\"", name.text), name.pos),
        _ => Ok(()),
    }
}

/// `ALTER TABLE ONLY` na tabeli z dziećmi: co musi objąć też dzieci.
fn refuse_only(t: &Table, a: &Alter) -> Result<()> {
    let no = |msg: String, pos: usize| Err(sql_err_at("42P16", msg, pos));
    match a {
        Alter::Add { element, if_not_exists, .. } => match element.columns.first() {
            Some(c) if !(*if_not_exists && t.column(&c.name.text).is_some()) => no("column must be added to child tables too".into(), c.name.pos),
            _ if element.checks.iter().any(|k| !k.no_inherit) => Err(sql_err("42P16", "constraint must be added to child tables too")),
            _ => Ok(()),
        },
        Alter::Type { column, .. } => no(format!("type of inherited column \"{}\" must be changed in child tables too", column.text), column.pos),
        Alter::RenameColumn(name, _) => no(format!("inherited column \"{}\" must be renamed in child tables too", name.text), name.pos),
        Alter::RenameConstraint(name, _) if passes_check(t, &name.text) => {
            no(format!("inherited constraint \"{}\" must be renamed in child tables too", name.text), name.pos)
        }
        Alter::Expression { column, expr: None, .. } => Err(sql_err_at("0A000", "ALTER TABLE / DROP EXPRESSION must be applied to child tables too", column.pos)),
        Alter::Validate(name) if t.checks.iter().any(|k| k.name == name.text && k.not_valid && !k.no_inherit) => {
            no("constraint must be validated on child tables too".into(), name.pos)
        }
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------- DROP TABLE i nazwy

/// Układa tabele tak, żeby każda stała po swoich dzieciach.
pub(super) fn children_first(list: &mut Vec<Table>) {
    let mut left = std::mem::take(list);
    while !left.is_empty() {
        let names: HashSet<Key> = left.iter().map(key).collect();
        let (ready, rest): (Vec<_>, Vec<_>) = left.into_iter().partition(|t| !t.children.iter().any(|c| names.contains(c)));
        if ready.is_empty() {
            return list.extend(rest); // cykl jest tylko w uszkodzonym pliku
        }
        list.extend(ready);
        left = rest;
    }
}

/// Dopisuje do usuwanych tabel ich potomków (`CASCADE`) albo odmawia, gdy ktoś jeszcze z nich dziedziczy.
pub(super) fn heirs(w: &mut WriteView, targets: &mut Vec<Table>, cascade: bool) -> Result<()> {
    for i in 0..targets.len() {
        let t = targets[i].clone();
        for c in descendants(w, &t)? {
            if targets.iter().any(|x| x.id == c.id) {
                continue;
            }
            if !cascade {
                let shown = |t: &Table| catalog::display_object(&t.schema, &t.name);
                let mut e = sql_err("2BP01", format!("cannot drop table {} because other objects depend on it", shown(&t)));
                set_detail(&mut e, format!("table {} depends on table {}", shown(&c), shown(&t)));
                return Err(e.with_hint(CASCADE_HINT));
            }
            targets.push(c);
        }
    }
    children_first(targets);
    Ok(())
}

/// Tabela `t` zaraz zniknie: rodzice i dzieci przestają ją znać.
pub(super) fn forget(w: &mut WriteView, t: &Table) -> Result<()> {
    let me = key(t);
    for (s, n) in &t.parents {
        if let Some(mut p) = catalog::load_one(&mut *w, s, n)? {
            p.children.retain(|c| *c != me);
            catalog::save_table(w, &p)?;
        }
    }
    for (s, n) in &t.children {
        if let Some(mut c) = catalog::load_one(&mut *w, s, n)? {
            c.parents.retain(|p| *p != me);
            settle(w, &mut c)?;
            catalog::save_table(w, &c)?;
        }
    }
    Ok(())
}

/// Tabela `old` nazywa się teraz tak jak `t`: poprawia opisy jej rodziców i dzieci.
pub(super) fn relinked(w: &mut WriteView, old: (&str, &str), t: &Table) -> Result<()> {
    for k in t.parents.iter().chain(&t.children) {
        if let Some(mut x) = catalog::load_one(&mut *w, &k.0, &k.1)? {
            for link in x.parents.iter_mut().chain(&mut x.children).filter(|l| (l.0.as_str(), l.1.as_str()) == old) {
                *link = key(t);
            }
            catalog::save_table(w, &x)?;
        }
    }
    Ok(())
}

/// Schemat `old` zmienił nazwę. Czy w opisie `t` coś się przez to zmieniło?
pub(super) fn schema_renamed(t: &mut Table, old: &str, new: &str) -> bool {
    let mut changed = false;
    for link in t.parents.iter_mut().chain(&mut t.children).filter(|l| l.0 == old) {
        link.0 = new.to_string();
        changed = true;
    }
    changed
}
