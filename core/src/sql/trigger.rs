//! Wyzwalacze `BEFORE` i `AFTER`, `FOR EACH ROW` i `FOR EACH STATEMENT` (0.9.0, 21e–21f):
//! tworzenie, usuwanie, zmiana nazwy, sprawdzanie warunku `WHEN` i wywołanie w kolejności alfabetycznej nazw wyzwalaczy.

use std::cell::OnceCell;
use std::sync::Arc;

use super::ast::{CreateTrigger, Expr, Name, TRIG_DELETE, TRIG_INSERT, TRIG_UPDATE, TriggerLevel, TriggerTiming};
use super::catalog::{self, CatalogCollations, Table, Trigger};
use super::exec::Env;
use super::expr::{Binder, Bound, Lookup, ScopeTable, Session, eval_bool};
use super::plpgsql::{Shape, TriggerMeta};
use super::routine::{self, Function, Host, InUse};
use super::types::Value;
use super::zone;
use crate::btree::Source;
use crate::error::{Result, sql_err, sql_err_at};
use crate::pager::{PageRead, WriteView};
use crate::rowlock;

/// Zdarzenie, które uruchamia wyzwalacz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Insert,
    Update,
    Delete,
}

impl Event {
    pub fn bit(self) -> u8 {
        match self {
            Event::Insert => TRIG_INSERT,
            Event::Update => TRIG_UPDATE,
            Event::Delete => TRIG_DELETE,
        }
    }

    pub fn op_name(self) -> &'static str {
        match self {
            Event::Insert => "INSERT",
            Event::Update => "UPDATE",
            Event::Delete => "DELETE",
        }
    }
}

fn timing_name(timing: TriggerTiming) -> &'static str {
    match timing {
        TriggerTiming::Before => "BEFORE",
        TriggerTiming::After => "AFTER",
    }
}

fn matches_event(tr: &Trigger, timing: TriggerTiming, level: TriggerLevel, event: Event, updated_cols: &[usize]) -> bool {
    tr.timing == timing
        && tr.level == level
        && tr.events & event.bit() != 0
        && (event != Event::Update || tr.columns.is_empty() || tr.columns.iter().any(|c| updated_cols.contains(c)))
}

/// Czy tabela ma pasujący wyzwalacz `FOR EACH STATEMENT`?
pub fn has_statement(t: &Table, timing: TriggerTiming, event: Event, updated_cols: &[usize]) -> bool {
    t.triggers.iter().any(|tr| matches_event(tr, timing, TriggerLevel::Statement, event, updated_cols))
}

/// Czy tabela ma pasujący wyzwalacz `AFTER ... FOR EACH ROW`?
pub fn has_after_row(t: &Table, event: Event, updated_cols: &[usize]) -> bool {
    t.triggers.iter().any(|tr| matches_event(tr, TriggerTiming::After, TriggerLevel::Row, event, updated_cols))
}

/// Kolejkowane zdarzenie `AFTER ... FOR EACH ROW`.
pub struct AfterRow {
    pub table: Arc<Table>,
    pub event: Event,
    pub updated_cols: Vec<usize>,
    pub old: Option<Vec<Value>>,
    pub new: Option<Vec<Value>>,
}

/// Kolejkowane zdarzenie `AFTER ... FOR EACH STATEMENT`.
pub struct AfterStmt {
    pub table: Arc<Table>,
    pub event: Event,
    pub updated_cols: Vec<usize>,
}

/// Wiąże warunek `WHEN (...)` wyzwalacza z `OLD` i `NEW` (zależnie od poziomu i zdarzeń).
pub fn bind_when(t: &Table, level: TriggerLevel, events: u8, expr: &Expr, now: &OnceCell<i64>, lookup: &dyn Lookup) -> Result<Bound> {
    if level == TriggerLevel::Statement {
        let mut bad = None;
        expr.visit_columns(&mut |_, col| {
            if bad.is_none() {
                bad = Some(sql_err_at("42P01", "statement trigger's WHEN condition cannot reference column values", col.pos));
            }
        });
        if let Some(err) = bad {
            return Err(err);
        }
        let _literals = zone::literals(zone::Literals::Utc);
        let b = Binder { tables: &[], ..Binder::plain(&[], now, Some(lookup)) };
        let bound = b.boolean(expr, "WHEN")?;
        if bound.any(&|e| matches!(e, Bound::Subquery(_))) {
            return Err(sql_err("0A000", "cannot use subquery in trigger WHEN condition"));
        }
        return Ok(bound);
    }
    let allow_old = events & TRIG_INSERT == 0;
    let allow_new = events & TRIG_DELETE == 0;
    let mut bad = None;
    expr.visit_columns(&mut |table, col| {
        if bad.is_some() {
            return;
        }
        bad = match table {
            None => Some(sql_err_at("42703", format!("column \"{}\" does not exist", col.text), col.pos)),
            Some(tbl) if tbl.text == "old" && !allow_old => {
                Some(sql_err_at("42P01", "INSERT trigger's WHEN condition cannot reference OLD values", tbl.pos))
            }
            Some(tbl) if tbl.text == "new" && !allow_new => {
                Some(sql_err_at("42P01", "DELETE trigger's WHEN condition cannot reference NEW values", tbl.pos))
            }
            Some(tbl) if tbl.text != "old" && tbl.text != "new" => {
                Some(sql_err_at("42P01", format!("missing FROM-clause entry for table \"{}\"", tbl.text), tbl.pos))
            }
            _ => None,
        };
    });
    if let Some(err) = bad {
        return Err(err);
    }
    let width = t.columns.len();
    let scopes: Vec<ScopeTable<'_>> = match (allow_old, allow_new) {
        (true, true) => vec![
            ScopeTable { visible: "old", table: t, offset: 0 },
            ScopeTable { visible: "new", table: t, offset: width },
        ],
        (false, true) => vec![ScopeTable { visible: "new", table: t, offset: 0 }],
        (true, false) => vec![ScopeTable { visible: "old", table: t, offset: 0 }],
        (false, false) => Vec::new(),
    };
    let _literals = zone::literals(zone::Literals::Utc);
    let b = Binder { tables: &scopes, ..Binder::plain(&[], now, Some(lookup)) };
    let bound = b.boolean(expr, "WHEN")?;
    if bound.any(&|e| matches!(e, Bound::Subquery(_))) {
        return Err(sql_err("0A000", "cannot use subquery in trigger WHEN condition"));
    }
    Ok(bound)
}

fn when_holds(w: &mut WriteView, env: Env, e: &Bound, row: &[Value]) -> Result<Option<bool>> {
    if routine::is_used(e) { eval_bool(e, row, Some(&env.cx_read_only(Source::Borrowed(w)))) } else { eval_bool(e, row, None) }
}

/// Układa wiersz dla warunku `WHEN`: zgodny z `bind_when`.
fn when_row<'a>(allow_old: bool, allow_new: bool, old: Option<&'a [Value]>, new: Option<&'a [Value]>, buf: &'a mut Vec<Value>) -> &'a [Value] {
    match (allow_old, allow_new) {
        (true, true) => {
            buf.clear();
            if let Some(o) = old {
                buf.extend_from_slice(o);
            }
            if let Some(n) = new {
                buf.extend_from_slice(n);
            }
            buf.as_slice()
        }
        (false, true) => new.unwrap_or(&[]),
        (true, false) => old.unwrap_or(&[]),
        (false, false) => &[],
    }
}

/// Znajduje bezargumentową funkcję wyzwalacza i sprawdza, że zwraca `trigger`.
fn resolve_function(w: &mut dyn PageRead, env: Env, name: &Name) -> Result<Arc<Function>> {
    let list = env.shared.objects.functions(w, env.private, &name.text)?;
    let f = list.iter().find(|f| f.vars.list.is_empty()).cloned().ok_or_else(|| {
        sql_err_at("42883", format!("function {}() does not exist", name.text), name.pos)
    })?;
    if !f.is_trigger() {
        return Err(sql_err_at("42804", format!("function {} must return type trigger", name.text), name.pos));
    }
    Ok(f)
}

fn load_target_table(w: &mut WriteView, name: &Name) -> Result<Table> {
    if let Some(t) = catalog::load(&mut *w, &name.text)? {
        if t.materialized.is_some() {
            return Err(sql_err_at("42809", format!("\"{}\" is a materialized view", name.text), name.pos));
        }
        return Ok(t);
    }
    if catalog::load_view(&mut *w, &name.text)?.is_some() {
        return Err(sql_err_at("42809", format!("\"{}\" is a view", name.text), name.pos));
    }
    Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", name.text), name.pos))
}

pub fn create_trigger(w: &mut WriteView, env: Env, c: &CreateTrigger) -> Result<()> {
    env.check_unused(w, &c.table.text, "CREATE TRIGGER")?;
    rowlock::table(&c.table.text)?;
    let mut t = load_target_table(w, &c.table)?;
    let existing = t.triggers.iter().position(|tr| tr.name == c.name.text);
    if existing.is_some() && !c.or_replace {
        return Err(sql_err_at(
            "42710",
            format!("trigger \"{}\" for relation \"{}\" already exists", c.name.text, t.name),
            c.name.pos,
        ));
    }
    let mut cols = Vec::with_capacity(c.columns.len());
    for col in &c.columns {
        let idx = t.column(&col.text).ok_or_else(|| {
            sql_err_at("42703", format!("column \"{}\" of relation \"{}\" does not exist", col.text, t.name), col.pos)
        })?;
        cols.push(idx);
    }
    if let Some((expr, _)) = &c.when {
        let lookup = Session::new(w, &env.shared.objects, env.private, false);
        bind_when(&t, c.level, c.events, expr, env.now, &lookup)?;
    }
    let f = resolve_function(w, env, &c.function)?;
    let tr = Trigger {
        name: c.name.text.clone(),
        timing: c.timing,
        level: c.level,
        events: c.events,
        columns: cols,
        when: c.when.clone(),
        function: f.name().to_string(),
        args: c.args.clone(),
    };
    match existing {
        Some(i) => t.triggers[i] = tr,
        None => t.triggers.push(tr),
    }
    t.triggers.sort_by(|a, b| a.name.cmp(&b.name));
    catalog::save_table(w, &t)
}

pub fn drop_trigger(w: &mut WriteView, env: Env, name: &Name, table: &Name, if_exists: bool) -> Result<()> {
    env.check_unused(w, &table.text, "DROP TRIGGER")?;
    rowlock::table(&table.text)?;
    let Some(mut t) = catalog::load(&mut *w, &table.text)? else {
        if if_exists {
            return Ok(());
        }
        if catalog::load_view(&mut *w, &table.text)?.is_some() {
            return Err(sql_err_at("42704", format!("trigger \"{}\" for table \"{}\" does not exist", name.text, table.text), name.pos));
        }
        return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", table.text), table.pos));
    };
    if t.materialized.is_some() {
        return if if_exists {
            Ok(())
        } else {
            Err(sql_err_at("42809", format!("\"{}\" is a materialized view", table.text), table.pos))
        };
    }
    let Some(i) = t.triggers.iter().position(|tr| tr.name == name.text) else {
        return if if_exists {
            Ok(())
        } else {
            Err(sql_err_at("42704", format!("trigger \"{}\" for table \"{}\" does not exist", name.text, t.name), name.pos))
        };
    };
    t.triggers.remove(i);
    catalog::save_table(w, &t)
}

pub fn alter_trigger_rename(w: &mut WriteView, env: Env, name: &Name, table: &Name, new_name: &Name) -> Result<()> {
    env.check_unused(w, &table.text, "ALTER TRIGGER")?;
    rowlock::table(&table.text)?;
    let mut t = load_target_table(w, table)?;
    let Some(i) = t.triggers.iter().position(|tr| tr.name == name.text) else {
        return Err(sql_err_at("42704", format!("trigger \"{}\" for table \"{}\" does not exist", name.text, t.name), name.pos));
    };
    if name.text != new_name.text && t.triggers.iter().any(|tr| tr.name == new_name.text) {
        return Err(sql_err_at(
            "42710",
            format!("trigger \"{}\" for relation \"{}\" already exists", new_name.text, t.name),
            new_name.pos,
        ));
    }
    t.triggers[i].name = new_name.text.clone();
    t.triggers.sort_by(|a, b| a.name.cmp(&b.name));
    catalog::save_table(w, &t)
}

/// Gotowe do wykonania wyzwalacze `BEFORE ... FOR EACH ROW` dla jednej instrukcji.
pub struct BeforeRunner {
    event: Event,
    shape: Arc<Shape>,
    entries: Vec<Entry>,
}

struct Entry {
    name: String,
    func: Arc<Function>,
    args: Vec<String>,
    when: Option<(Bound, bool, bool)>,
}

impl BeforeRunner {
    /// Zbiera i przygotowuje wyzwalacze pasujące do zdarzenia i zmienianych kolumn.
    pub fn prepare(w: &mut WriteView, env: Env, t: &Table, event: Event, updated_cols: &[usize]) -> Result<Option<BeforeRunner>> {
        let matching: Vec<&Trigger> = t
            .triggers
            .iter()
            .filter(|tr| matches_event(tr, TriggerTiming::Before, TriggerLevel::Row, event, updated_cols))
            .collect();
        if matching.is_empty() {
            return Ok(None);
        }
        let mut entries = Vec::with_capacity(matching.len());
        for tr in matching {
            let func = resolve_function(w, env, &Name { text: tr.function.clone(), pos: 0 })?;
            let when = match &tr.when {
                Some((expr, _)) => {
                    let allow_old = tr.events & TRIG_INSERT == 0;
                    let allow_new = tr.events & TRIG_DELETE == 0;
                    let lookup = Session::new(w, &env.shared.objects, env.private, false);
                    let bound = bind_when(t, TriggerLevel::Row, tr.events, expr, env.now, &lookup)?;
                    Some((bound, allow_old, allow_new))
                }
                None => None,
            };
            entries.push(Entry { name: tr.name.clone(), func, args: tr.args.clone(), when });
        }
        let shape = Arc::new(t.columns.iter().map(|c| (c.name.clone(), c.ty)).collect());
        Ok(Some(BeforeRunner { event, shape, entries }))
    }

    /// Uruchamia wyzwalacze po kolei. Zwraca `Ok(None)`, gdy któryś zwrócił `NULL` (pomiń wiersz).
    pub fn fire(
        &self,
        w: &mut WriteView,
        env: Env,
        t: &Table,
        old: Option<&[Value]>,
        mut new: Option<Vec<Value>>,
    ) -> Result<Option<Vec<Value>>> {
        let now = *env.now.get_or_init(super::now);
        let in_use = InUse::table(&t.name, env.in_use);
        let host = Host { in_use: Some(&in_use), ..env.host(Some(now)) };
        let mut buf = Vec::new();
        for entry in &self.entries {
            if let Some((expr, allow_old, allow_new)) = &entry.when {
                let row = when_row(*allow_old, *allow_new, old, new.as_deref(), &mut buf);
                if when_holds(w, env, expr, row)? != Some(true) {
                    continue;
                }
            }
            let meta = TriggerMeta {
                name: &entry.name,
                when: "BEFORE",
                level: "ROW",
                op: self.event.op_name(),
                table_id: t.id,
                table_name: &t.name,
                args: &entry.args,
            };
            let Some(ret) = host.call_trigger(w, env.settings, &entry.func, &self.shape, meta, old, new.as_deref())? else {
                return Ok(None);
            };
            if self.event != Event::Delete {
                new = Some(ret);
            }
        }
        Ok(Some(new.unwrap_or_default()))
    }
}

/// Uruchamia pasujące wyzwalacze `BEFORE`/`AFTER ... FOR EACH STATEMENT`.
pub fn fire_statement(
    w: &mut WriteView,
    env: Env,
    t: &Table,
    timing: TriggerTiming,
    event: Event,
    updated_cols: &[usize],
) -> Result<()> {
    let matching: Vec<Trigger> = t
        .triggers
        .iter()
        .filter(|tr| matches_event(tr, timing, TriggerLevel::Statement, event, updated_cols))
        .cloned()
        .collect();
    if matching.is_empty() {
        return Ok(());
    }
    let now = *env.now.get_or_init(super::now);
    let in_use = InUse::table(&t.name, env.in_use);
    let host = Host { in_use: Some(&in_use), ..env.host(Some(now)) };
    let shape = Arc::new(t.columns.iter().map(|c| (c.name.clone(), c.ty)).collect());
    for tr in &matching {
        if let Some((expr, _)) = &tr.when {
            let lookup = Session::new(w, &env.shared.objects, env.private, false);
            let bound = bind_when(t, TriggerLevel::Statement, tr.events, expr, env.now, &lookup)?;
            if when_holds(w, env, &bound, &[])? != Some(true) {
                continue;
            }
        }
        let func = resolve_function(w, env, &Name { text: tr.function.clone(), pos: 0 })?;
        let meta = TriggerMeta {
            name: &tr.name,
            when: timing_name(timing),
            level: "STATEMENT",
            op: event.op_name(),
            table_id: t.id,
            table_name: &t.name,
            args: &tr.args,
        };
        host.call_trigger(w, env.settings, &func, &shape, meta, None, None)?;
    }
    Ok(())
}

/// Uruchamia pasujące wyzwalacze `AFTER ... FOR EACH ROW` dla jednego zapisanego wiersza.
pub fn fire_after_row(w: &mut WriteView, env: Env, item: &AfterRow) -> Result<()> {
    let t = &item.table;
    let matching: Vec<Trigger> = t
        .triggers
        .iter()
        .filter(|tr| matches_event(tr, TriggerTiming::After, TriggerLevel::Row, item.event, &item.updated_cols))
        .cloned()
        .collect();
    if matching.is_empty() {
        return Ok(());
    }
    let now = *env.now.get_or_init(super::now);
    let in_use = InUse::table(&t.name, env.in_use);
    let host = Host { in_use: Some(&in_use), ..env.host(Some(now)) };
    let shape = Arc::new(t.columns.iter().map(|c| (c.name.clone(), c.ty)).collect());
    let mut buf = Vec::new();
    for tr in &matching {
        if let Some((expr, _)) = &tr.when {
            let allow_old = tr.events & TRIG_INSERT == 0;
            let allow_new = tr.events & TRIG_DELETE == 0;
            let lookup = Session::new(w, &env.shared.objects, env.private, false);
            let bound = bind_when(t, TriggerLevel::Row, tr.events, expr, env.now, &lookup)?;
            let row = when_row(allow_old, allow_new, item.old.as_deref(), item.new.as_deref(), &mut buf);
            if when_holds(w, env, &bound, row)? != Some(true) {
                continue;
            }
        }
        let func = resolve_function(w, env, &Name { text: tr.function.clone(), pos: 0 })?;
        let meta = TriggerMeta {
            name: &tr.name,
            when: "AFTER",
            level: "ROW",
            op: item.event.op_name(),
            table_id: t.id,
            table_name: &t.name,
            args: &tr.args,
        };
        host.call_trigger(w, env.settings, &func, &shape, meta, item.old.as_deref(), item.new.as_deref())?;
    }
    Ok(())
}

/// Sprawdza zapisane wyzwalacze w katalogu (dla `check_integrity`).
pub fn check(p: &mut dyn PageRead, tables: &[Table]) -> Result<()> {
    let now = OnceCell::new();
    for t in tables {
        for tr in &t.triggers {
            let funcs = catalog::load_functions(p, &tr.function)?;
            let found = funcs.iter().find(|f| f.vars.list.is_empty() && f.is_trigger());
            if found.is_none() {
                return Err(crate::error::Error::Corruption(format!(
                    "trigger \"{}\" on table \"{}\" references missing trigger function \"{}()\"",
                    tr.name, t.name, tr.function
                )));
            }
            if let Some((expr, _)) = &tr.when {
                let lookup = CatalogCollations::new(p);
                bind_when(t, tr.level, tr.events, expr, &now, &lookup).map_err(|_| {
                    crate::error::Error::Corruption(format!(
                        "trigger \"{}\" on table \"{}\" has an invalid WHEN condition",
                        tr.name, t.name
                    ))
                })?;
            }
        }
    }
    Ok(())
}
