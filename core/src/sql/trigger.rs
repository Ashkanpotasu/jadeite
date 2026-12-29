//! Wyzwalacze (0.9.0, 21e, 21f, 21h3): tworzenie, usuwanie, zmiana nazwy, sprawdzanie warunku `WHEN` i wywołanie w kolejności
//! alfabetycznej nazw. `BEFORE` i `AFTER` na tabelach, `INSTEAD OF` na widokach (zamiast zapisu), `CONSTRAINT TRIGGER` odkładane do
//! końca transakcji (razem z kluczami obcymi, [`super::foreign::Deferred`]) i tabele przejściowe `REFERENCING` ([`Transitions`]).

use std::cell::OnceCell;
use std::sync::Arc;

use super::base_type::BaseKind;
use super::ddl::partitions;
use super::ast::{CreateTrigger, Deferral, Expr, Name, ObjectName, TRIG_DELETE, TRIG_INSERT, TRIG_TRUNCATE, TRIG_UPDATE, TriggerLevel, TriggerTiming};
use super::catalog::{self, CatalogCollations, Table, Trigger, View};
use super::exec::Env;
use super::expr::{Binder, Bound, Lookup, ScopeTable, Session, TableRow, eval_bool};
use super::names;
use super::parser;
use super::plpgsql::{Shape, TriggerMeta};
use super::privileges;
use super::routine::{self, Function, Host, InUse};
use super::sets::{Ctes, derived_with};
use super::tsconfig::Config;
use super::oid::RegKind;
use super::types::{DataType, Value};
use super::zone;
use crate::btree::Source;
use crate::cache::lock;
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::pager::{PageRead, WriteView};
use crate::rowlock;

/// Zdarzenie, które uruchamia wyzwalacz.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Event {
    Insert,
    Update,
    Delete,
    Truncate,
}

impl Event {
    pub fn bit(self) -> u8 {
        match self {
            Event::Insert => TRIG_INSERT,
            Event::Update => TRIG_UPDATE,
            Event::Delete => TRIG_DELETE,
            Event::Truncate => TRIG_TRUNCATE,
        }
    }

    pub fn op_name(self) -> &'static str {
        match self {
            Event::Insert => "INSERT",
            Event::Update => "UPDATE",
            Event::Delete => "DELETE",
            Event::Truncate => "TRUNCATE",
        }
    }
}

pub fn timing_name(timing: TriggerTiming) -> &'static str {
    match timing {
        TriggerTiming::Before => "BEFORE",
        TriggerTiming::After => "AFTER",
        TriggerTiming::InsteadOf => "INSTEAD OF",
    }
}

fn matches_event(tr: &Trigger, timing: TriggerTiming, level: TriggerLevel, event: Event, updated_cols: &[usize]) -> bool {
    !tr.disabled
        && tr.timing == timing
        && tr.level == level
        && tr.events & event.bit() != 0
        && (event != Event::Update || tr.columns.is_empty() || tr.columns.iter().any(|c| updated_cols.contains(c)))
}

/// Czy tabela ma pasujący wyzwalacz `FOR EACH STATEMENT`?
pub fn has_statement(t: &Table, timing: TriggerTiming, event: Event, updated_cols: &[usize]) -> bool {
    t.triggers.iter().any(|tr| matches_event(tr, timing, TriggerLevel::Statement, event, updated_cols))
}

/// Nazwy wyzwalaczy `FOR EACH STATEMENT` pasujących do zdarzenia i kolumn.
pub fn matching_statement_names<'a>(t: &'a Table, timing: TriggerTiming, event: Event, updated_cols: &'a [usize]) -> impl Iterator<Item = &'a str> {
    t.triggers
        .iter()
        .filter(move |tr| matches_event(tr, timing, TriggerLevel::Statement, event, updated_cols))
        .map(|tr| tr.name.as_str())
}

/// Czy po zapisie potrzebne są stare i nowe wiersze: dla wyzwalacza `AFTER ... FOR EACH ROW` albo tabel przejściowych?
pub fn has_after_row(t: &Table, event: Event, updated_cols: &[usize]) -> bool {
    t.triggers.iter().any(|tr| has_transitions(tr, event) || matches_event(tr, TriggerTiming::After, TriggerLevel::Row, event, updated_cols))
}

/// Czy tabela ma wyzwalacz `BEFORE ... FOR EACH ROW` dla zdarzenia, obojętne przy których kolumnach?
pub fn has_before_row(t: &Table, event: Event) -> bool {
    let hit = |tr: &Trigger| !tr.disabled && tr.timing == TriggerTiming::Before && tr.level == TriggerLevel::Row && tr.events & event.bit() != 0;
    t.triggers.iter().any(hit)
}

/// Czy któryś wyzwalacz pyta o zmienione wiersze (`REFERENCING`)?
pub fn has_transition_tables(t: &Table, event: Event) -> bool {
    t.triggers.iter().any(|tr| has_transitions(tr, event))
}

fn has_transitions(tr: &Trigger, event: Event) -> bool {
    !tr.disabled && tr.events & event.bit() != 0 && (tr.old_table.is_some() || tr.new_table.is_some())
}

type TableRows = Arc<Vec<Vec<Value>>>;

/// Wiersze zmienione przez instrukcję: zawartość tabel przejściowych (`REFERENCING OLD TABLE AS ... NEW TABLE AS ...`).
#[derive(Default)]
pub struct Transitions(Vec<(String, String, Event, TableRows, TableRows)>);

impl Transitions {
    /// Zbiera wiersze tabel, których wyzwalacze o nie pytają.
    pub fn collect<'r>(rows: impl Iterator<Item = &'r AfterRow>) -> Transitions {
        let mut out = Transitions::default();
        for row in rows {
            if !row.table.triggers.iter().any(|tr| has_transitions(tr, row.event)) {
                continue;
            }
            let i = out
                .0
                .iter()
                .position(|(s, t, e, ..)| s == &row.table.schema && t == &row.table.name && *e == row.event)
                .unwrap_or_else(|| {
                    out.0.push((row.table.schema.clone(), row.table.name.clone(), row.event, Arc::default(), Arc::default()));
                    out.0.len() - 1
                });
            let (_, _, _, old, new) = &mut out.0[i];
            for (list, value) in [(old, &row.old), (new, &row.new)] {
                if let Some(v) = value {
                    Arc::make_mut(list).push(v.clone());
                }
            }
        }
        out
    }

    /// Nazwy widoczne w zapytaniach funkcji tego wyzwalacza; `None`, gdy ich nie ma.
    fn scope(&self, t: &Table, tr: &Trigger, event: Event) -> Option<Ctes<'static>> {
        if !has_transitions(tr, event) {
            return None;
        }
        let found = self.0.iter().find(|(s, name, e, ..)| s == &t.schema && name == &t.name && *e == event);
        let (old, new) = found.map(|(_, _, _, old, new)| (old.clone(), new.clone())).unwrap_or_default();
        let named = [(&tr.old_table, old), (&tr.new_table, new)];
        Some(Ctes::transitions(t, named.into_iter().filter_map(|(name, rows)| Some((name.as_deref()?, rows)))))
    }
}

/// Odłożone wywołanie wyzwalacza `CONSTRAINT TRIGGER`. Warunek `WHEN` był sprawdzony od razu, jak w PostgreSQL.
#[derive(Clone)]
pub struct Pending {
    pub schema: String,
    pub table: String,
    pub trigger: String,
    event: Event,
    old: Option<Vec<Value>>,
    new: Option<Vec<Value>>,
}

/// Kolejkowane zdarzenie `AFTER ... FOR EACH ROW`.
pub struct AfterRow {
    pub table: Arc<Table>,
    pub event: Event,
    pub updated_cols: Arc<[usize]>,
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
    bind_when_in(t, level, events, expr, now, lookup, zone::Literals::Utc)
}

fn bind_when_in(t: &Table, level: TriggerLevel, events: u8, expr: &Expr, now: &OnceCell<i64>, lookup: &dyn Lookup, mode: zone::Literals) -> Result<Bound> {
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
        let _literals = zone::literals(mode);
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
            ScopeTable { schema: None, visible: "old", table: t, offset: 0, row: TableRow::Rows },
            ScopeTable { schema: None, visible: "new", table: t, offset: width, row: TableRow::Rows },
        ],
        (false, true) => vec![ScopeTable { schema: None, visible: "new", table: t, offset: 0, row: TableRow::Rows }],
        (true, false) => vec![ScopeTable { schema: None, visible: "old", table: t, offset: 0, row: TableRow::Rows }],
        (false, false) => Vec::new(),
    };
    let _literals = zone::literals(mode);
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

/// Wbudowana funkcja wyzwalacza z PostgreSQL ([`update_tsvector`]). W opisie wyzwalacza jest zapisana ze schematem `pg_catalog`.
const UPDATE_TSVECTOR: &str = "tsvector_update_trigger";

/// Co uruchamia wyzwalacz.
enum Handler {
    Function(Arc<Function>),
    /// `by_column` = konfiguracja jest w kolumnie typu `regconfig`.
    UpdateTsVector { by_column: bool },
}

fn is_builtin(tr: &Trigger) -> bool {
    tr.function_schema == "pg_catalog" && matches!(tr.function.strip_prefix(UPDATE_TSVECTOR), Some("" | "_column"))
}

/// Schemat i nazwa funkcji dla nowego wyzwalacza. Wbudowana ma pierwszeństwo, bo `pg_catalog` jest zawsze pierwszy na ścieżce.
fn named_function(w: &mut dyn PageRead, env: Env, name: &ObjectName) -> Result<(String, String)> {
    if matches!(name.schema_str(), None | Some("pg_catalog")) && matches!(name.name.text.strip_prefix(UPDATE_TSVECTOR), Some("" | "_column")) {
        return Ok(("pg_catalog".into(), name.name.text.clone()));
    }
    let f = resolve_function(w, env, name)?;
    Ok((f.schema.clone(), f.name().to_string()))
}

/// Znajduje bezargumentową funkcję wyzwalacza i sprawdza, że zwraca `trigger`.
fn resolve_function(w: &mut dyn PageRead, env: Env, name: &ObjectName) -> Result<Arc<Function>> {
    let list = env.shared.objects.resolve_functions(w, env.private, env.search_path(), name.schema_str(), &name.name.text)?;
    let f = list.iter().find(|f| f.vars.list.is_empty()).cloned().ok_or_else(|| {
        sql_err_at("42883", format!("function {}() does not exist", name.name.text), name.pos())
    })?;
    if !f.is_trigger() {
        return Err(sql_err_at("42P17", format!("function {} must return type trigger", name.name.text), name.pos()));
    }
    Ok(f)
}

/// Znajduje funkcję wyzwalacza w zapamiętanym schemacie (niezależnie od `search_path`).
fn load_trigger_function(w: &mut dyn PageRead, env: Env, tr: &Trigger) -> Result<Handler> {
    if is_builtin(tr) {
        return Ok(Handler::UpdateTsVector { by_column: tr.function != UPDATE_TSVECTOR });
    }
    let list = env.shared.objects.functions_in(w, env.private, &tr.function_schema, &tr.function)?;
    let f = list.iter().find(|f| f.vars.list.is_empty()).cloned().ok_or_else(|| {
        sql_err("42883", format!("function {}.{}() does not exist", tr.function_schema, tr.function))
    })?;
    if !f.is_trigger() {
        return Err(sql_err("42P17", format!("function {} must return type trigger", tr.function)));
    }
    Ok(Handler::Function(f))
}

/// `tsvector_update_trigger(kolumna tsvector, konfiguracja, kolumny z tekstem...)`: wpisuje do nowego wiersza wektor z tych tekstów. Przy `UPDATE` tylko
/// wtedy, gdy instrukcja ustawia którąś z kolumn z tekstem (`updated`). `tsvector_update_trigger_column` (`by_column`) bierze konfigurację z kolumny.
/// Błędy i ich kolejność jak w PostgreSQL.
fn update_tsvector(w: &mut dyn PageRead, env: Env, t: &Table, meta: &TriggerMeta, by_column: bool, updated: &[usize], new: Option<&[Value]>) -> Result<Option<Vec<Value>>> {
    let wrong = |what: &str| Err(sql_err("XX000", format!("{UPDATE_TSVECTOR}: {what}")));
    if meta.level != "ROW" {
        return wrong("must be fired for row");
    }
    if meta.when != "BEFORE" {
        return wrong("must be fired BEFORE event");
    }
    let Some(row) = new.filter(|_| meta.op != "DELETE") else {
        return wrong("must be fired for INSERT or UPDATE");
    };
    let [target, config, sources @ ..] = meta.args else {
        return wrong("arguments must be tsvector_field, ts_config, text_field1, ...)");
    };
    if sources.is_empty() {
        return wrong("arguments must be tsvector_field, ts_config, text_field1, ...)");
    }
    let column = |name: &String, what: &str| {
        t.column(name).ok_or_else(|| sql_err("42703", format!("{what}column \"{name}\" does not exist")))
    };
    let target_at = column(target, "tsvector ")?;
    if t.columns[target_at].ty.storage_type() != DataType::TsVector {
        return Err(sql_err("42804", format!("column \"{target}\" is not of tsvector type")));
    }
    let config = if by_column { configuration_in(t, config, row)? } else { configuration_named(w, env, config)? };
    let mut changed = meta.op == "INSERT";
    let mut texts = Vec::with_capacity(sources.len());
    for name in sources {
        let i = column(name, "")?;
        if !matches!(t.columns[i].ty.storage_type(), DataType::Text | DataType::Varchar(_) | DataType::Base(BaseKind::Citext)) {
            return Err(sql_err("42804", format!("column \"{name}\" is not of a character type")));
        }
        changed |= updated.contains(&i);
        texts.extend(row[i].as_str());
    }
    let mut row = row.to_vec();
    if changed {
        row[target_at] = Value::TsVector(config.join(texts.into_iter())?);
    }
    Ok(Some(row))
}

/// Konfiguracja z argumentu wyzwalacza.
fn configuration_named(w: &mut dyn PageRead, env: Env, config: &str) -> Result<Config> {
    let parsed = parser::parse_name(config)?;
    let missing = || sql_err("42704", format!("text search configuration \"{config}\" does not exist"));
    match parsed.schema_str() {
        None => Err(sql_err("22023", format!("text search configuration name \"{config}\" must be schema-qualified"))),
        Some(s) if s != "pg_catalog" && !env.shared.objects.schema_exists(w, env.private, s)? => {
            Err(sql_err("3F000", format!("schema \"{s}\" does not exist")))
        }
        Some(s) => Config::named(s, &parsed.name.text)?.ok_or_else(missing),
    }
}

/// Konfiguracja z kolumny typu `regconfig`.
fn configuration_in(t: &Table, name: &str, row: &[Value]) -> Result<Config> {
    let i = t.column(name).ok_or_else(|| sql_err("42703", format!("configuration column \"{name}\" does not exist")))?;
    if t.columns[i].ty.storage_type() != DataType::Reg(RegKind::Config) {
        return Err(sql_err("42804", format!("column \"{name}\" is not of regconfig type")));
    }
    match &row[i] {
        Value::Null => Err(sql_err("22004", format!("configuration column \"{name}\" must not be null"))),
        v => super::tsfn::configuration(v),
    }
}

/// Tabela albo widok, który ma wyzwalacze.
enum Owner {
    Table(Box<Table>),
    View(Box<View>),
}

impl Owner {
    fn load(w: &mut WriteView, env: Env, name: &ObjectName) -> Result<Option<Owner>> {
        if let Some(t) = env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), name)? {
            if t.materialized.is_some() {
                return Err(sql_err_at("42809", format!("relation \"{}\" cannot have triggers", name.name.text), name.pos())
                    .with_detail("This operation is not supported for materialized views."));
            }
            return Ok(Some(Owner::Table(Box::new((*t).clone()))));
        }
        Ok(env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), name)?.map(|v| Owner::View(Box::new((*v).clone()))))
    }

    fn existing(w: &mut WriteView, env: Env, name: &ObjectName) -> Result<Owner> {
        Owner::load(w, env, name)?.ok_or_else(|| sql_err_at("42P01", format!("relation \"{}\" does not exist", name.name.text), name.pos()))
    }

    fn schema(&self) -> &str {
        match self {
            Owner::Table(t) => &t.schema,
            Owner::View(v) => &v.schema,
        }
    }

    fn name(&self) -> &str {
        match self {
            Owner::Table(t) => &t.name,
            Owner::View(v) => &v.name,
        }
    }

    fn triggers(&mut self) -> &mut Vec<Trigger> {
        match self {
            Owner::Table(t) => &mut t.triggers,
            Owner::View(v) => &mut v.triggers,
        }
    }

    /// Kolumny jako tabela (do nazw i warunku `WHEN`).
    fn shape(&self) -> Result<Arc<Table>> {
        match self {
            Owner::Table(t) => Ok(Arc::new((**t).clone())),
            Owner::View(v) => view_shape(v),
        }
    }

    /// Tabela, której wyzwalacze wierszowe mają kopie w partycjach.
    fn partitioned(&self) -> Option<Table> {
        match self {
            Owner::Table(t) if t.is_partitioned() => Some((**t).clone()),
            _ => None,
        }
    }

    fn save(mut self, w: &mut WriteView) -> Result<()> {
        self.triggers().sort_by(|a, b| a.name.cmp(&b.name));
        match self {
            Owner::Table(t) => catalog::save_table(w, &t),
            Owner::View(v) => catalog::save_view(w, &v),
        }
    }

    /// Reguły PostgreSQL: co wolno na tabeli, a co na widoku.
    fn allows(&self, c: &CreateTrigger) -> Result<()> {
        let name = self.name();
        let wrong = |what: &str, why: &str| Err(sql_err_at("42809", format!("\"{name}\" is a {what}"), c.table.pos()).with_detail(why));
        let no = |msg: &str| Err(sql_err("0A000", msg));
        match self {
            Owner::Table(_) if c.timing == TriggerTiming::InsteadOf => return wrong("table", "Tables cannot have INSTEAD OF triggers."),
            Owner::View(_) if c.timing != TriggerTiming::InsteadOf && c.level == TriggerLevel::Row => {
                return wrong("view", "Views cannot have row-level BEFORE or AFTER triggers.");
            }
            Owner::View(_) if c.events & TRIG_TRUNCATE != 0 => return wrong("view", "Views cannot have TRUNCATE triggers."),
            Owner::View(_) if c.old_table.is_some() || c.new_table.is_some() => {
                return wrong("view", "Triggers on views cannot have transition tables.");
            }
            _ => {}
        }
        if let Owner::Table(t) = self
            && c.level == TriggerLevel::Row
            && (c.old_table.is_some() || c.new_table.is_some())
        {
            if t.is_partitioned() {
                return no("ROW triggers with transition tables are not supported on partitioned tables");
            }
            if t.parent.is_some() {
                return no("ROW triggers with transition tables are not supported on partitions");
            }
            if !t.parents.is_empty() {
                return no("ROW triggers with transition tables are not supported on inheritance children");
            }
        }
        if c.level == TriggerLevel::Row && c.events & TRIG_TRUNCATE != 0 {
            return no("TRUNCATE FOR EACH ROW triggers are not supported");
        }
        if c.timing == TriggerTiming::InsteadOf {
            if c.level != TriggerLevel::Row {
                return no("INSTEAD OF triggers must be FOR EACH ROW");
            }
            if c.when.is_some() {
                return no("INSTEAD OF triggers cannot have WHEN conditions");
            }
            if !c.columns.is_empty() {
                return no("INSTEAD OF triggers cannot have column lists");
            }
        }
        Ok(())
    }
}

pub fn create_trigger(w: &mut WriteView, env: Env, c: &CreateTrigger) -> Result<()> {
    let mut owner = Owner::existing(w, env, &c.table)?;
    // odłożone sprawdzenia nie przeszkadzają: nowy wyzwalacz ich nie dotyczy, a odkładanego nie da się podmienić
    env.check_idle(w, owner.schema(), owner.name(), "CREATE TRIGGER")?;
    if let Owner::Table(t) = &owner {
        rowlock::table(t.id, &t.name)?;
    }
    owner.allows(c)?;
    let relation = owner.name().to_string();
    let existing = owner.triggers().iter().position(|tr| tr.name == c.name.text);
    if let Some(i) = existing {
        let msg = if !c.or_replace {
            format!("trigger \"{}\" for relation \"{relation}\" already exists", c.name.text)
        } else if owner.triggers()[i].constraint {
            format!("trigger \"{}\" for relation \"{relation}\" is a constraint trigger", c.name.text)
        } else {
            String::new()
        };
        if !msg.is_empty() {
            return Err(sql_err_at("42710", msg, c.name.pos));
        }
    }
    refuse_inherited(&mut owner, &c.name, "0A000", "replace")?;
    let shape = owner.shape()?;
    let mut cols = Vec::with_capacity(c.columns.len());
    for col in &c.columns {
        let idx = shape.column(&col.text).ok_or_else(|| {
            sql_err_at("42703", format!("column \"{}\" of relation \"{relation}\" does not exist", col.text), col.pos)
        })?;
        cols.push(idx);
    }
    let when = c.when.as_ref().map(|e| names::anchored(w, env, &shape.schema, e)).transpose()?;
    if let Some((expr, _)) = &when {
        let lookup = Session::new(w, &env.shared.objects, env.private, false).with_search_path(env.search_path()).with_stored_path(&shape.schema);
        bind_when_in(&shape, c.level, c.events, expr, env.now, &lookup, zone::Literals::Stored)?;
        let mut hidden = None;
        expr.visit_columns(&mut |table, n| {
            if table.is_some_and(|t| t.text == "new") && shape.column(&n.text).is_some_and(|i| shape.columns[i].generated) {
                hidden.get_or_insert(n.clone());
            }
        });
        if let Some(n) = hidden.filter(|_| c.timing == TriggerTiming::Before) {
            return Err(sql_err_at("42P17", "BEFORE trigger's WHEN condition cannot reference NEW generated columns", n.pos)
                .with_detail(format!("Column \"{}\" is a generated column.", n.text)));
        }
    }
    let (function_schema, function) = named_function(w, env, &c.function)?;
    let tr = Trigger {
        name: c.name.text.clone(),
        timing: c.timing,
        level: c.level,
        events: c.events,
        columns: cols,
        constraint: c.constraint,
        defer: c.defer,
        old_table: c.old_table.as_ref().map(|n| n.text.clone()),
        new_table: c.new_table.as_ref().map(|n| n.text.clone()),
        when,
        function_schema,
        function,
        args: c.args.clone(),
        disabled: false,
        inherited: false,
        comment: existing.and_then(|i| owner.triggers()[i].comment.clone()),
        oid: existing.map_or(0, |i| owner.triggers()[i].oid),
        constraint_oid: existing.map_or(0, |i| owner.triggers()[i].constraint_oid),
    };
    match existing {
        Some(i) => owner.triggers()[i] = tr,
        None => owner.triggers().push(tr),
    }
    let table = owner.partitioned();
    owner.save(w)?;
    match table {
        Some(t) => partitions::pass_trigger(w, env, &t, &c.name.text),
        None => Ok(()),
    }
}

/// Wyzwalacz partycji, który pochodzi z tabeli nadrzędnej, zmienia się tylko razem z nią.
fn refuse_inherited(owner: &mut Owner, name: &Name, code: &'static str, verb: &str) -> Result<()> {
    if !owner.triggers().iter().any(|tr| tr.inherited && tr.name == name.text) {
        return Ok(());
    }
    let Owner::Table(t) = owner else { return Ok(()) };
    let parent = t.parent.as_ref().map_or("", |p| &p.1);
    let what = format!("trigger {} on table {}", name.text, t.name);
    let msg = match verb {
        "drop" => format!("cannot drop {what} because trigger {} on table {parent} requires it", name.text),
        _ => format!("cannot {verb} trigger \"{}\" on table \"{}\"", name.text, t.name),
    };
    let hint = match verb {
        "drop" => format!("You can drop trigger {} on table {parent} instead.", name.text),
        _ => format!("{} the trigger on the partitioned table \"{parent}\" instead.", if verb == "rename" { "Rename" } else { "Replace" }),
    };
    Err(sql_err_at(code, msg, name.pos).with_hint(hint))
}

fn no_trigger(name: &Name, relation: &str) -> Error {
    sql_err_at("42704", format!("trigger \"{}\" for table \"{relation}\" does not exist", name.text), name.pos)
}

pub fn drop_trigger(w: &mut WriteView, env: Env, name: &Name, table: &ObjectName, if_exists: bool) -> Result<()> {
    let found = match if_exists {
        true => match Owner::load(w, env, table) {
            Ok(o) => o,
            Err(Error::Sql(e)) if e.code == "3F000" => return Ok(()),
            Err(e) => return Err(e),
        },
        false => Some(Owner::existing(w, env, table)?),
    };
    let Some(mut owner) = found else { return Ok(()) };
    env.check_unused(w, owner.schema(), owner.name(), "DROP TRIGGER")?;
    if let Owner::Table(t) = &owner {
        rowlock::table(t.id, &t.name)?;
    }
    let Some(i) = owner.triggers().iter().position(|tr| tr.name == name.text) else {
        return if if_exists { Ok(()) } else { Err(no_trigger(name, owner.name())) };
    };
    refuse_inherited(&mut owner, name, "2BP01", "drop")?;
    let table = owner.partitioned();
    owner.triggers().remove(i);
    owner.save(w)?;
    match table {
        Some(t) => partitions::lose_trigger(w, env, &t, &name.text),
        None => Ok(()),
    }
}

pub fn alter_trigger_rename(w: &mut WriteView, env: Env, name: &Name, table: &ObjectName, new_name: &Name) -> Result<()> {
    let mut owner = Owner::existing(w, env, table)?;
    env.check_unused(w, owner.schema(), owner.name(), "ALTER TRIGGER")?;
    if let Owner::Table(t) = &owner {
        rowlock::table(t.id, &t.name)?;
    }
    let Some(i) = owner.triggers().iter().position(|tr| tr.name == name.text) else {
        return Err(no_trigger(name, owner.name()));
    };
    if name.text != new_name.text && owner.triggers().iter().any(|tr| tr.name == new_name.text) {
        let msg = format!("trigger \"{}\" for relation \"{}\" already exists", new_name.text, owner.name());
        return Err(sql_err_at("42710", msg, new_name.pos));
    }
    refuse_inherited(&mut owner, name, "0A000", "rename")?;
    let schema = owner.schema().to_string();
    let rel = owner.name().to_string();
    owner.triggers()[i].name = new_name.text.clone();
    let table = owner.partitioned();
    owner.save(w)?;
    if let Some(t) = table {
        partitions::rename_trigger(w, env, &t, &name.text, &new_name.text)?;
    }
    if let Some(d) = env.deferred {
        lock(d).rename_constraint(&schema, &rel, &name.text, &new_name.text);
    }
    Ok(())
}

/// Gotowe do wykonania wyzwalacze `BEFORE ... FOR EACH ROW` albo `INSTEAD OF` dla jednej instrukcji.
pub struct RowRunner {
    timing: TriggerTiming,
    event: Event,
    shape: Arc<Shape>,
    entries: Vec<Entry>,
    /// Kolumny ustawiane przez `UPDATE`.
    updated: Vec<usize>,
}

struct Entry {
    name: String,
    func: Handler,
    args: Vec<String>,
    when: Option<(Bound, bool, bool)>,
}

impl RowRunner {
    /// Zbiera i przygotowuje wyzwalacze pasujące do zdarzenia i zmienianych kolumn.
    pub fn prepare(w: &mut WriteView, env: Env, t: &Table, timing: TriggerTiming, event: Event, updated_cols: &[usize]) -> Result<Option<RowRunner>> {
        let matching: Vec<&Trigger> = t
            .triggers
            .iter()
            .filter(|tr| matches_event(tr, timing, TriggerLevel::Row, event, updated_cols))
            .collect();
        if matching.is_empty() {
            return Ok(None);
        }
        let mut entries = Vec::with_capacity(matching.len());
        for tr in matching {
            let func = load_trigger_function(w, env, tr)?;
            let when = match &tr.when {
                Some((expr, _)) => {
                    let allow_old = tr.events & TRIG_INSERT == 0;
                    let allow_new = tr.events & TRIG_DELETE == 0;
                    let _guard = privileges::trusted();
                    let lookup = Session::new(w, &env.shared.objects, env.private, false).with_search_path(env.search_path()).with_stored_path(&t.schema);
                    let bound = bind_when(t, TriggerLevel::Row, tr.events, expr, env.now, &lookup)?;
                    Some((bound, allow_old, allow_new))
                }
                None => None,
            };
            entries.push(Entry { name: tr.name.clone(), func, args: tr.args.clone(), when });
        }
        let shape = Arc::new(t.columns.iter().map(|c| (c.name.clone(), c.ty)).collect());
        Ok(Some(RowRunner { timing, event, shape, entries, updated: updated_cols.to_vec() }))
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
        let in_use = InUse::table(&t.schema, &t.name, env.in_use);
        let host = Host { in_use: Some(&in_use), ..env.host(Some(now)) };
        // jak w PostgreSQL: kolumny generowane powstaną dopiero po wyzwalaczach, więc `NEW` ma w nich NULL
        let hide = |new: &mut Option<Vec<Value>>| {
            if let Some(row) = new {
                t.columns.iter().zip(row).filter(|(c, _)| c.generated).for_each(|(_, v)| *v = Value::Null);
            }
        };
        hide(&mut new);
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
                when: timing_name(self.timing),
                level: "ROW",
                op: self.event.op_name(),
                table_schema: &t.schema,
                table_name: &t.name,
                args: &entry.args,
                tables: None,
            };
            let ret = match &entry.func {
                Handler::Function(f) => host.call_trigger(w, env.settings, f, &self.shape, meta, old, new.as_deref())?,
                Handler::UpdateTsVector { by_column } => update_tsvector(w, env, t, &meta, *by_column, &self.updated, new.as_deref())?,
            };
            let Some(ret) = ret else {
                return Ok(None);
            };
            if self.event != Event::Delete {
                new = Some(ret);
                hide(&mut new);
            }
        }
        Ok(Some(new.unwrap_or_default()))
    }
}

/// Wyzwalacze `BEFORE ... FOR EACH STATEMENT`; w WITH, które zmienia tę samą tabelę kilka razy, każdy uruchamia się raz.
pub fn fire_before_statement(w: &mut WriteView, env: Env, t: &Table, event: Event, updated_cols: &[usize]) -> Result<()> {
    let matching: Vec<Trigger> = t
        .triggers
        .iter()
        .filter(|tr| matches_event(tr, TriggerTiming::Before, TriggerLevel::Statement, event, updated_cols) && env.begins_trigger(t, event, &tr.name))
        .cloned()
        .collect();
    fire_matching_statement(w, env, t, TriggerTiming::Before, event, &matching, &Transitions::default())
}

/// Jak [`fire_before_statement`], ale z listą już uruchomionych wyzwalaczy w kaskadzie kluczy obcych.
pub fn fire_before_statement_skip(
    w: &mut WriteView,
    env: Env,
    t: &Table,
    event: Event,
    updated_cols: &[usize],
    seen: &mut Vec<((String, String), Event, String)>,
) -> Result<()> {
    let mut matching = Vec::new();
    for tr in t.triggers.iter().filter(|tr| matches_event(tr, TriggerTiming::Before, TriggerLevel::Statement, event, updated_cols)) {
        if !seen.iter().any(|((s, tbl), ev, name)| *ev == event && s == &t.schema && tbl == &t.name && name == &tr.name) {
            seen.push(((t.schema.clone(), t.name.clone()), event, tr.name.clone()));
            matching.push(tr.clone());
        }
    }
    fire_matching_statement(w, env, t, TriggerTiming::Before, event, &matching, &Transitions::default())
}

/// Uruchamia pasujące wyzwalacze `BEFORE`/`AFTER ... FOR EACH STATEMENT`.
pub fn fire_statement(
    w: &mut WriteView,
    env: Env,
    t: &Table,
    timing: TriggerTiming,
    event: Event,
    updated_cols: &[usize],
    transitions: &Transitions,
) -> Result<()> {
    let matching: Vec<Trigger> = t
        .triggers
        .iter()
        .filter(|tr| matches_event(tr, timing, TriggerLevel::Statement, event, updated_cols))
        .cloned()
        .collect();
    fire_matching_statement(w, env, t, timing, event, &matching, transitions)
}

fn fire_matching_statement(
    w: &mut WriteView,
    env: Env,
    t: &Table,
    timing: TriggerTiming,
    event: Event,
    matching: &[Trigger],
    transitions: &Transitions,
) -> Result<()> {
    if matching.is_empty() {
        return Ok(());
    }
    let now = *env.now.get_or_init(super::now);
    let in_use = InUse::table(&t.schema, &t.name, env.in_use);
    let host = Host { in_use: Some(&in_use), ..env.host(Some(now)) };
    let shape = Arc::new(t.columns.iter().map(|c| (c.name.clone(), c.ty)).collect());
    for tr in matching {
        if let Some((expr, _)) = &tr.when {
            let _guard = privileges::trusted();
            let lookup = Session::new(w, &env.shared.objects, env.private, false).with_search_path(env.search_path()).with_stored_path(&t.schema);
            let bound = bind_when(t, TriggerLevel::Statement, tr.events, expr, env.now, &lookup)?;
            if when_holds(w, env, &bound, &[])? != Some(true) {
                continue;
            }
        }
        let func = load_trigger_function(w, env, tr)?;
        let scope = transitions.scope(t, tr, event);
        let meta = TriggerMeta {
            name: &tr.name,
            when: timing_name(timing),
            level: "STATEMENT",
            op: event.op_name(),
            table_schema: &t.schema,
            table_name: &t.name,
            args: &tr.args,
            tables: scope.as_ref(),
        };
        match func {
            Handler::Function(f) => host.call_trigger(w, env.settings, &f, &shape, meta, None, None)?,
            Handler::UpdateTsVector { by_column } => update_tsvector(w, env, t, &meta, by_column, &[], None)?,
        };
    }
    Ok(())
}

/// Uruchamia pasujące wyzwalacze `AFTER ... FOR EACH ROW` dla jednego zapisanego wiersza; odkładane trafiają do `env.deferred`.
pub fn fire_after_row(w: &mut WriteView, env: Env, item: &AfterRow, transitions: &Transitions) -> Result<()> {
    let t = &item.table;
    if t.has_leaves() {
        return Ok(()); // wyzwalacze wierszowe mają partycje i tabele rodziny; ten wpis niesie wiersze dla tabel przejściowych
    }
    let mut buf = Vec::new();
    for tr in t.triggers.iter().filter(|tr| matches_event(tr, TriggerTiming::After, TriggerLevel::Row, item.event, &item.updated_cols)) {
        if let Some((expr, _)) = &tr.when {
            let allow_old = tr.events & TRIG_INSERT == 0;
            let allow_new = tr.events & TRIG_DELETE == 0;
            let _guard = privileges::trusted();
            let lookup = Session::new(w, &env.shared.objects, env.private, false).with_search_path(env.search_path()).with_stored_path(&t.schema);
            let bound = bind_when(t, TriggerLevel::Row, tr.events, expr, env.now, &lookup)?;
            let row = when_row(allow_old, allow_new, item.old.as_deref(), item.new.as_deref(), &mut buf);
            if when_holds(w, env, &bound, row)? != Some(true) {
                continue;
            }
        }
        if tr.defer != Deferral::Never
            && let Some(d) = env.deferred
        {
            let mut d = lock(d);
            if d.postpones(&t.schema, &t.name, &tr.name, tr.defer) {
                d.push_event(Pending {
                    schema: t.schema.clone(),
                    table: t.name.clone(),
                    trigger: tr.name.clone(),
                    event: item.event,
                    old: item.old.clone(),
                    new: item.new.clone(),
                });
                continue;
            }
        }
        let scope = transitions.scope(t, tr, item.event);
        call_after_row(w, env, t, tr, item.event, scope.as_ref(), item.old.as_deref(), item.new.as_deref())?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn call_after_row(
    w: &mut WriteView,
    env: Env,
    t: &Table,
    tr: &Trigger,
    event: Event,
    tables: Option<&Ctes>,
    old: Option<&[Value]>,
    new: Option<&[Value]>,
) -> Result<()> {
    let now = *env.now.get_or_init(super::now);
    let in_use = InUse::table(&t.schema, &t.name, env.in_use);
    let host = Host { in_use: Some(&in_use), ..env.host(Some(now)) };
    let shape = Arc::new(t.columns.iter().map(|c| (c.name.clone(), c.ty)).collect());
    let func = load_trigger_function(w, env, tr)?;
    let meta = TriggerMeta {
        name: &tr.name,
        when: "AFTER",
        level: "ROW",
        op: event.op_name(),
        table_schema: &t.schema,
        table_name: &t.name,
        args: &tr.args,
        tables,
    };
    match func {
        Handler::Function(f) => host.call_trigger(w, env.settings, &f, &shape, meta, old, new).map(drop),
        Handler::UpdateTsVector { by_column } => update_tsvector(w, env, t, &meta, by_column, &[], new).map(drop),
    }
}

/// Wyzwalacz, na który czekało wywołanie. Tabeli z czekającymi nie da się w międzyczasie zmienić ([`super::foreign::Deferred::check_unused`]),
/// więc zapamiętane wiersze nadal do niej pasują.
pub fn fire_pending(w: &mut WriteView, env: Env, p: &Pending) -> Result<()> {
    let Some(t) = env.shared.objects.table_in(w, env.private, &p.schema, &p.table)? else { return Ok(()) };
    let Some(tr) = t.triggers.iter().find(|tr| tr.name == p.trigger) else { return Ok(()) };
    if tr.disabled {
        return Ok(());
    }
    call_after_row(w, env, &t, tr, p.event, None, p.old.as_deref(), p.new.as_deref())
}

impl Pending {
    pub fn deferral(&self, w: &mut WriteView, env: Env) -> Result<Deferral> {
        let t = env.shared.objects.table_in(w, env.private, &self.schema, &self.table)?;
        Ok(t.and_then(|t| t.triggers.iter().find(|tr| tr.name == self.trigger).map(|tr| tr.defer)).unwrap_or(Deferral::Never))
    }
}

/// Widok jako tabela z jego kolumnami i schematem (dla `WHEN`).
pub fn view_shape(v: &View) -> Result<Arc<Table>> {
    let mut shape = (*derived_with(&v.name, &[], v.columns.clone(), &[], 0)?).clone();
    shape.schema = v.schema.clone();
    Ok(Arc::new(shape))
}

/// Sprawdza zapisane wyzwalacze w katalogu (dla `check_integrity`).
pub fn check(p: &mut dyn PageRead, tables: &[Table]) -> Result<()> {
    for t in tables {
        check_list(p, t, &t.triggers, false)?;
    }
    for v in catalog::load_all_views(p)?.iter().filter(|v| !v.triggers.is_empty()) {
        check_list(p, &*view_shape(v)?, &v.triggers, true)?;
    }
    Ok(())
}

pub(super) fn check_list(p: &mut dyn PageRead, t: &Table, triggers: &[Trigger], view: bool) -> Result<()> {
    let now = OnceCell::new();
    for tr in triggers {
        let bad = |what: String| Error::Corruption(format!("trigger \"{}\" on table \"{}\" {what}", tr.name, t.name));
        let valid_kind = if view {
            (if tr.timing == TriggerTiming::InsteadOf {
                tr.level == TriggerLevel::Row && tr.when.is_none() && tr.columns.is_empty()
            } else {
                tr.level == TriggerLevel::Statement
            }) && tr.events & TRIG_TRUNCATE == 0
                && !tr.constraint
                && tr.old_table.is_none()
                && tr.new_table.is_none()
        } else {
            tr.timing != TriggerTiming::InsteadOf
                && (tr.events & TRIG_TRUNCATE == 0 || tr.level == TriggerLevel::Statement)
                && (!tr.constraint || tr.timing == TriggerTiming::After && tr.level == TriggerLevel::Row)
        };
        if !valid_kind {
            return Err(bad("has the wrong kind for its relation".into()));
        }
        let funcs = catalog::load_functions(p, &tr.function_schema, &tr.function)?;
        if !is_builtin(tr) && !funcs.iter().any(|f| f.vars.list.is_empty() && f.is_trigger()) {
            return Err(bad(format!("references missing trigger function \"{}.{}()\"", tr.function_schema, tr.function)));
        }
        if let Some((expr, _)) = &tr.when {
            let lookup = CatalogCollations::with_schema(p, &t.schema);
            bind_when(t, tr.level, tr.events, expr, &now, &lookup).map_err(|_| bad("has an invalid WHEN condition".into()))?;
        }
    }
    Ok(())
}
