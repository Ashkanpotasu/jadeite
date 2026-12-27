//! `EXPLAIN` i `EXPLAIN ANALYZE`: opis wykonania instrukcji w układzie podobnym do PostgreSQL i pomiar jego kroków.
//!
//! Opis powstaje z tego samego planu, który potem się wykonuje. Każdy węzeł i krok planu ma numer (`Node::id`, `SelectPlan::ids`),
//! zachowany w kopiach planu; pod tym numerem wykonanie zapisuje czas, wiersze i powtórzenia. Zapis leży w zmiennej wątku (jak
//! strefa sesji i przerywanie), więc funkcje wykonujące nie dostają dodatkowego argumentu, a zwykłe zapytanie płaci tylko za
//! sprawdzenie flagi w [`Cx`](super::run::Cx).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::access::{Access, Choice, Wanted, conjuncts, estimate, lookup_path};
use super::ast::{BinOp, ExplainOptions, JoinKind, SetKind};
use super::catalog::Table;
use super::expand;
use super::expr::{Bound, Subquery, SubqueryKind};
use super::order::{driver, reorder};
use super::plan::{Node, NodeKind, SelectPlan, new_ids};
use super::run::{Cx, row_count, wanted};
use crate::error::Result;

// Numery kroków planu względem `SelectPlan::ids`.
pub const LIMIT: u32 = 0;
pub const UNIQUE: u32 = 1;
pub const EXPAND_LAST: u32 = 2;
pub const SORT: u32 = 3;
pub const WINDOW: u32 = 4;
pub const GROUP: u32 = 5;
pub const EXPAND_GROUP: u32 = 6;
pub const RESULT: u32 = 7;
pub const STEPS: u32 = 8;

/// Linia opisu.
#[derive(Debug)]
struct Line {
    depth: usize,
    text: String,
    /// Szacowana liczba wierszy.
    rows: Option<f64>,
    /// Numer węzła lub kroku; `None` = linia, której nie mierzymy.
    id: Option<u32>,
    details: Vec<String>,
}

type Lines = Vec<Line>;

/// Pomiar jednego węzła, zsumowany ze wszystkich powtórzeń.
#[derive(Debug, Default, Clone)]
struct Stats {
    loops: u64,
    rows: u64,
    /// Czas do pierwszego wiersza.
    startup: Duration,
    total: Duration,
    /// Wiersze odrzucone przez warunek węzła i przez warunek złączenia.
    filtered: u64,
    unjoined: u64,
}

struct Recorder {
    options: ExplainOptions,
    started: Instant,
    /// Chwila, w której był gotowy pierwszy opis (koniec planowania).
    planned: Option<Instant>,
    /// Opis głównej instrukcji, potem zmian danych z listy WITH (z ich nazwami).
    sections: Vec<(Option<String>, Lines)>,
    current: usize,
    stats: HashMap<u32, Stats>,
    /// Węzły, których następny wiersz zaczyna nowe powtórzenie.
    fresh: HashSet<u32>,
    /// Trwające zmiany danych: numer ich węzła i chwila rozpoczęcia.
    changes: Vec<(u32, Instant)>,
    /// Gotowe wiersze zmian danych z WITH: adres i nazwa.
    named: Vec<(usize, String)>,
}

thread_local! {
    static RECORDER: RefCell<Option<Recorder>> = const { RefCell::new(None) };
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static TRACING: Cell<bool> = const { Cell::new(false) };
    /// Węzeł, który teraz pracuje (jemu przypisujemy odrzucone wiersze).
    static WORKING: Cell<u32> = const { Cell::new(0) };
}

fn with<T>(f: impl FnOnce(&mut Recorder) -> T) -> Option<T> {
    RECORDER.with_borrow_mut(|r| r.as_mut().map(f))
}

/// Czy wykonywana instrukcja jest opisywana (`EXPLAIN`, także bez `ANALYZE`)?
pub fn active() -> bool {
    ACTIVE.get()
}

/// Czy wykonanie jest mierzone (`EXPLAIN ANALYZE`)?
pub fn tracing() -> bool {
    TRACING.get()
}

/// Opis zbierany od [`start`] do [`finish`](Recording::finish). Porzucony (błąd instrukcji) sprząta po sobie.
pub struct Recording(());

pub fn start(options: ExplainOptions) -> Recording {
    let new = Recorder {
        options,
        started: crate::sync::now(),
        planned: None,
        sections: vec![(None, Vec::new())],
        current: 0,
        stats: HashMap::new(),
        fresh: HashSet::new(),
        changes: Vec::new(),
        named: Vec::new(),
    };
    RECORDER.set(Some(new));
    ACTIVE.set(true);
    TRACING.set(options.analyze);
    WORKING.set(0);
    Recording(())
}

impl Drop for Recording {
    fn drop(&mut self) {
        ACTIVE.set(false);
        TRACING.set(false);
        RECORDER.set(None);
    }
}

impl Recording {
    pub fn finish(self) -> Vec<String> {
        RECORDER.take().map_or_else(Vec::new, |r| r.render(crate::sync::now()))
    }
}

impl Recorder {
    fn render(&self, end: Instant) -> Vec<String> {
        let mut out = Vec::new();
        for (name, lines) in &self.sections {
            if let Some(name) = name {
                out.push(format!("  CTE {name}"));
            }
            let deeper = usize::from(name.is_some());
            for l in lines {
                self.line(l, l.depth + deeper, &mut out);
            }
        }
        if self.options.summary {
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            let planned = self.planned.unwrap_or(end);
            out.push(format!("Planning Time: {:.3} ms", ms(planned - self.started)));
            if self.options.analyze {
                out.push(format!("Execution Time: {:.3} ms", ms(end - planned)));
            }
        }
        out
    }

    fn line(&self, l: &Line, depth: usize, out: &mut Vec<String>) {
        let mut text = match depth {
            0 => String::new(),
            d => format!("{}->  ", " ".repeat(6 * d - 4)),
        };
        text.push_str(&l.text);
        if let Some(rows) = l.rows.filter(|_| self.options.costs) {
            text.push_str(&format!("  (rows={rows})"));
        }
        let mut details = l.details.clone();
        if let Some(id) = l.id.filter(|_| self.options.analyze) {
            match self.stats.get(&id).filter(|s| s.loops > 0) {
                None => text.push_str(" (never executed)"),
                Some(s) => {
                    let each = |n: f64| n / s.loops as f64;
                    let ms = |d: Duration| each(d.as_secs_f64() * 1000.0);
                    let time = match self.options.timing {
                        true => format!("time={:.3}..{:.3} ", ms(s.startup), ms(s.total)),
                        false => String::new(),
                    };
                    text.push_str(&format!(" (actual {time}rows={:.2} loops={})", each(s.rows as f64), s.loops));
                    for (n, what) in [(s.unjoined, "Join Filter"), (s.filtered, "Filter")] {
                        if n > 0 {
                            details.push(format!("Rows Removed by {what}: {:.0}", each(n as f64)));
                        }
                    }
                }
            }
        }
        out.push(text);
        out.extend(details.into_iter().map(|d| format!("{}{d}", " ".repeat(6 * depth + 2))));
    }

    fn stat(&mut self, id: u32) -> &mut Stats {
        self.stats.entry(id).or_default()
    }

    /// Jedno wywołanie węzła: `first` = pierwsze w tym powtórzeniu.
    fn add(&mut self, id: u32, first: bool, time: Duration, rows: u64) {
        let s = self.stat(id);
        if first || s.loops == 0 {
            s.loops += 1;
            s.startup += time;
        }
        s.total += time;
        s.rows += rows;
    }
}

// ---------------------------------------------------------------- pomiar

/// Zapytanie zaczyna czytać `n` od początku. Prawa strona złączenia zaczyna osobno, bo powtarza się dla lewych wierszy.
pub fn begin(n: &Node) {
    with(|r| {
        let mut next = Some(n);
        while let Some(n) = next {
            r.fresh.insert(n.id);
            next = if let NodeKind::Join(j) = &n.kind { Some(&j.left) } else { None };
        }
    });
}

/// Wykonuje `f` na rachunek węzła `id`.
fn working<T>(id: u32, f: impl FnOnce() -> T) -> (T, Duration) {
    let outer = WORKING.replace(id);
    let start = crate::sync::now();
    let out = f();
    let time = start.elapsed();
    WORKING.set(outer);
    (out, time)
}

/// Mierzy pobranie jednego wiersza z węzła `id`.
pub fn one<T>(id: u32, f: impl FnOnce() -> Result<Option<T>>) -> Result<Option<T>> {
    let (out, time) = working(id, f);
    let row = matches!(out, Ok(Some(_)));
    with(|r| {
        let first = r.fresh.remove(&id);
        r.add(id, first, time, row.into());
    });
    out
}

/// Mierzy krok, który od razu daje wszystkie wiersze jednego powtórzenia (`count` = ile; `None` = krok się nie odbył).
pub fn all<T>(id: u32, f: impl FnOnce() -> Result<T>, count: impl FnOnce(&T) -> Option<usize>) -> Result<T> {
    let (out, time) = working(id, f);
    if let Ok(Some(rows)) = out.as_ref().map(count) {
        with(|r| r.add(id, true, time, rows as u64));
    }
    out
}

/// Mierzy wiersz wyniku zapytania: jego kroki LIMIT i DISTINCT.
pub fn output<T>(plan: &SelectPlan, first: bool, f: impl FnOnce() -> Result<Option<T>>) -> Result<Option<T>> {
    let limited = plan.limit.is_some() || plan.offset.is_some();
    if !limited && !plan.distinct {
        return f();
    }
    let (out, time) = working(plan.ids + if limited { LIMIT } else { UNIQUE }, f);
    let row = matches!(out, Ok(Some(_)));
    with(|r| {
        if limited {
            r.add(plan.ids + LIMIT, first, time, row.into());
        }
        if plan.distinct {
            // pod LIMIT-em wiersze liczy `unique`: część z nich pominie OFFSET
            r.add(plan.ids + UNIQUE, first, time, (row && !limited).into());
        }
    });
    out
}

/// DISTINCT przepuścił wiersz pod LIMIT-em albo OFFSET-em.
pub fn unique(plan: &SelectPlan) {
    if plan.limit.is_some() || plan.offset.is_some() {
        with(|r| r.stat(plan.ids + UNIQUE).rows += 1);
    }
}

/// Warunek bieżącego węzła odrzucił wiersz; `join` = warunek złączenia.
#[cold]
pub fn reject(join: bool) {
    with(|r| {
        let s = r.stat(WORKING.get());
        *(if join { &mut s.unjoined } else { &mut s.filtered }) += 1;
    });
}

// ---------------------------------------------------------------- opis

/// Odczyt celu zmiany danych.
pub enum Target<'a> {
    /// Wiersze tabeli spełniające warunek.
    Table(&'a Arc<Table>, Option<&'a Bound>),
    /// Wiersze szukane po kluczach ze źródła: nazwa klucza albo indeksu.
    Keys(&'a Table, String),
    /// Widok z wyzwalaczami `INSTEAD OF`: jego zapytanie.
    View(&'a SelectPlan),
    /// Wszystkie wiersze naraz, bez czytania (`DELETE` bez warunku).
    Whole,
    /// `INSERT` niczego nie czyta.
    Nothing,
}

/// Zmiana danych: `Insert on t`, pod nią odczyt celu i źródło wierszy.
pub struct Change<'a> {
    pub verb: &'static str,
    pub table: &'a str,
    pub target: Target<'a>,
    /// Zapytanie `INSERT ... SELECT` albo źródła z FROM / USING.
    pub source: Option<&'a SelectPlan>,
    /// Liczba wierszy z `VALUES`.
    pub values: Option<usize>,
    /// Pozostałe wyrażenia, w których mogą być podzapytania.
    pub exprs: Vec<&'a Bound>,
}

/// Dopisuje opis do bieżącej części.
fn write(lines: Lines) {
    with(|r| {
        r.planned.get_or_insert_with(crate::sync::now);
        let current = r.current;
        r.sections[current].1.extend(lines);
    });
}

/// Opis zapytania, które zaraz się wykona.
pub fn query(plan: &SelectPlan, cx: &Cx) -> Result<()> {
    let mut out = Vec::new();
    describe(plan, 0, cx, &mut out)?;
    write(out);
    Ok(())
}

/// Opis zmiany danych. Zwraca numer odczytu celu – dla [`all`] i [`found_by`].
pub fn change(c: Change, cx: &Cx) -> Result<u32> {
    let id = new_ids(2);
    let scan = id + 1;
    let mut out = Vec::new();
    line(&mut out, 0, format!("{} on {}", c.verb, c.table), id);
    match c.target {
        Target::Table(t, filter) => {
            let (text, rows, leaves) = describe_table(t, filter, None, Wanted::default(), cx)?;
            out.push(Line { depth: 1, text, rows, id: Some(scan), details: Vec::new() });
            out.extend(leaves.into_iter().map(|(text, rows)| Line { depth: 2, text, rows, id: None, details: Vec::new() }));
            describe_subqueries(filter, 1, cx, &mut out)?;
        }
        Target::Keys(t, name) => line(&mut out, 1, by_key(t, &name), scan),
        Target::View(p) => {
            line(&mut out, 1, format!("Subquery Scan on {}", c.table), scan);
            describe(p, 2, cx, &mut out)?;
        }
        Target::Whole => out[0].details.push("Whole Table: cleared at once".into()),
        Target::Nothing => {}
    }
    match (c.source, c.values) {
        (Some(p), _) => describe(p, 1, cx, &mut out)?,
        (None, Some(1)) => out.push(Line { depth: 1, text: "Result".into(), rows: None, id: None, details: Vec::new() }),
        (None, Some(n)) => out.push(Line { depth: 1, text: "Values Scan".into(), rows: Some(n as f64), id: None, details: Vec::new() }),
        (None, None) => {}
    }
    describe_subqueries(c.exprs, 0, cx, &mut out)?;
    write(out);
    with(|r| r.changes.push((id, crate::sync::now())));
    Ok(scan)
}

fn by_key(t: &Table, name: &str) -> String {
    format!("Index Scan using {name} on {}", t.name)
}

/// `MERGE` wybiera sposób odczytu celu dopiero wtedy, gdy zna wiersze źródła, więc poprawia opis: szukał po kluczu `key` albo
/// czytał tabelę jak zwykłe zapytanie z warunkiem `filter`.
pub fn found_by(scan: u32, t: &Arc<Table>, key: Option<&str>, filter: Option<&Bound>, cx: &Cx) -> Result<()> {
    let (text, rows, leaves) = match key {
        Some(name) => (by_key(t, name), None, Vec::new()),
        None => describe_table(t, filter, None, Wanted::default(), cx)?,
    };
    with(|r| {
        let current = r.current;
        let lines = &mut r.sections[current].1;
        if let Some(i) = lines.iter().position(|l| l.id == Some(scan)) {
            (lines[i].text, lines[i].rows) = (text, rows);
            if t.is_partitioned() {
                let depth = lines[i].depth + 1;
                let old = lines[i + 1..].iter().take_while(|l| l.id.is_none() && l.depth == depth && l.text.contains(" Scan")).count();
                lines.splice(i + 1..i + 1 + old, leaves.into_iter().map(|(text, rows)| Line { depth, text, rows, id: None, details: Vec::new() }));
            }
        }
    });
    Ok(())
}

/// Liczba zmian danych opisanych do tej pory (dla [`changed`]).
pub fn changes() -> usize {
    if active() { with(|r| r.changes.len()).unwrap_or(0) } else { 0 }
}

/// Koniec zmiany danych, przed którą było ich `before`: czas, wiersze z RETURNING i liczby zmian (`tuples`).
pub fn changed(before: usize, returned: usize, tuples: &[(&str, u64)]) {
    with(|r| {
        let Some(&(id, start)) = r.changes.get(before) else { return };
        r.add(id, true, start.elapsed(), returned as u64);
        if r.options.analyze {
            let list: Vec<String> = tuples.iter().filter(|t| t.1 > 0).map(|(what, n)| format!("{what}={n}")).collect();
            let current = r.current;
            if let Some(l) = r.sections[current].1.iter_mut().find(|l| l.id == Some(id))
                && !list.is_empty()
            {
                l.details.insert(0, format!("Tuples: {}", list.join(" ")));
            }
        }
    });
}

/// Zmiana danych z listy WITH dostaje własną część opisu, za główną instrukcją.
pub fn section<T>(name: &str, f: impl FnOnce() -> T) -> T {
    let outer = with(|r| {
        r.sections.push((Some(name.to_string()), Vec::new()));
        std::mem::replace(&mut r.current, r.sections.len() - 1)
    });
    let out = f();
    with(|r| r.current = outer.unwrap_or(0));
    out
}

/// Gotowe wiersze (`NodeKind::Rows`) należą do nazwy z listy WITH.
pub fn name_rows(rows: &Arc<Vec<Vec<super::types::Value>>>, name: &str) {
    if active() {
        with(|r| r.named.push((Arc::as_ptr(rows) as usize, name.to_string())));
    }
}

fn line(out: &mut Lines, depth: usize, text: String, id: u32) {
    out.push(Line { depth, text, rows: None, id: Some(id), details: Vec::new() });
}

fn describe(plan: &SelectPlan, mut depth: usize, cx: &Cx, out: &mut Lines) -> Result<()> {
    let limit = row_count(plan.limit.as_ref(), cx, "LIMIT", "2201W")?;
    let offset = row_count(plan.offset.as_ref(), cx, "OFFSET", "2201X")?.unwrap_or(0);
    let goal = wanted(plan, limit, offset);
    let from = match &plan.from {
        Some(f) => Some(reorder(f, goal, cx)?.unwrap_or_else(|| f.clone())),
        None => None,
    };
    let first = from.as_ref().and_then(|f| driver(f, goal.order));
    let mut hint = Wanted::default();
    let sorted = match (&from, &first) {
        (Some(Node { kind: NodeKind::Table(t), filter, .. }), _) if !goal.order.is_empty() => {
            hint = goal;
            cx.choose(t, filter.as_ref(), hint)?.sorted
        }
        (_, Some(d)) => {
            hint = d.wanted(goal.rows);
            cx.choose(d.table, d.filter, hint)?.sorted
        }
        _ => false,
    };
    let expands = |stage: usize| plan.expand.as_ref().is_some_and(|e| !e.stages[stage].is_empty());
    let before_sort = plan.expand.as_ref().is_some_and(|e| e.before_sort);
    let steps = [
        (plan.limit.is_some() || plan.offset.is_some(), "Limit", LIMIT),
        (plan.distinct && plan.distinct_on == 0, "Unique", UNIQUE),
        (expands(expand::LAST) && !before_sort, "ProjectSet", EXPAND_LAST),
        (plan.distinct_on > 0, "Unique", UNIQUE),
        (!plan.order.is_empty() && !sorted, "Sort", SORT),
        (expands(expand::LAST) && before_sort, "ProjectSet", EXPAND_LAST),
        (!plan.windows.is_empty(), "WindowAgg", WINDOW),
        (plan.group.as_ref().is_some_and(|g| g.sets.is_some()), "MixedAggregate", GROUP),
        (plan.group.as_ref().is_some_and(|g| !g.keys.is_empty() && g.sets.is_none()), "HashAggregate", GROUP),
        (plan.group.as_ref().is_some_and(|g| g.keys.is_empty() && g.sets.is_none()), "Aggregate", GROUP),
        (expands(expand::GROUP), "ProjectSet", EXPAND_GROUP),
    ];
    for (_, name, step) in steps.iter().filter(|s| s.0) {
        line(out, depth, name.to_string(), plan.ids + step);
        depth += 1;
    }
    match &from {
        Some(n) => describe_node(n, depth, None, hint, cx, out)?,
        None => line(out, depth, "Result".into(), plan.ids + RESULT),
    }
    let mut own = SelectPlan { from: None, ..plan.clone() };
    let mut exprs = Vec::new();
    own.each_expr(&mut |e| exprs.push(e.clone()));
    describe_subqueries(&exprs, depth, cx, out)
}

fn describe_subqueries<'b>(exprs: impl IntoIterator<Item = &'b Bound>, depth: usize, cx: &Cx, out: &mut Lines) -> Result<()> {
    let found: RefCell<Vec<Subquery>> = RefCell::default();
    for e in exprs {
        e.any(&|e| {
            if let Bound::Subquery(q) = e {
                found.borrow_mut().push((**q).clone());
            }
            false
        });
    }
    for q in found.into_inner() {
        let kind = match q.kind {
            SubqueryKind::Exists => "EXISTS",
            SubqueryKind::Scalar | SubqueryKind::CompareRow { single: true, .. } => "scalar",
            SubqueryKind::Compare { .. } | SubqueryKind::Test { .. } | SubqueryKind::CompareRow { .. } => "IN/ANY/ALL",
            SubqueryKind::Array(_) => "ARRAY",
            SubqueryKind::Column { index: 0, .. } => "SET",
            SubqueryKind::Column { .. } => continue,
        };
        let when = if q.outer.is_empty() { "once" } else { "for each row" };
        out.push(Line { depth: depth + 1, text: format!("SubPlan ({kind}, {when})"), rows: None, id: None, details: Vec::new() });
        describe(&q.plan, depth + 2, cx, out)?;
    }
    Ok(())
}

/// `joined` = kolumny, po których JOIN szuka wierszy tej tabeli; `hint` dotyczy pierwszej tabeli z lewej.
fn describe_node(n: &Node, depth: usize, joined: Option<&[usize]>, hint: Wanted, cx: &Cx, out: &mut Lines) -> Result<()> {
    match &n.kind {
        NodeKind::Table(t) => {
            let (text, rows, leaves) = describe_table(t, n.filter.as_ref(), joined, hint, cx)?;
            out.push(Line { depth, text, rows, id: Some(n.id), details: Vec::new() });
            out.extend(leaves.into_iter().map(|(text, rows)| Line { depth: depth + 1, text, rows, id: None, details: Vec::new() }));
        }
        NodeKind::Rows(rows) => {
            let name = with(|r| r.named.iter().find(|(at, _)| *at == Arc::as_ptr(rows) as usize).map(|(_, name)| name.clone())).flatten();
            let estimated = name.is_none().then_some(rows.len() as f64);
            let text = name.map_or_else(|| "Values Scan".into(), |name| format!("CTE Scan on {name}"));
            out.push(Line { depth, text, rows: estimated, id: Some(n.id), details: Vec::new() });
        }
        NodeKind::Select(p) => {
            line(out, depth, "Subquery Scan".into(), n.id);
            describe(p, depth + 1, cx, out)?;
        }
        NodeKind::LateralSelect(p) => {
            line(out, depth, "Subquery Scan (lateral)".into(), n.id);
            describe(p, depth + 1, cx, out)?;
        }
        NodeKind::Set(s) => {
            let name = match s.kind {
                SetKind::Union => "Append",
                SetKind::Intersect => "SetOp Intersect",
                SetKind::Except => "SetOp Except",
            };
            line(out, depth, format!("{name}{}", if s.all { "" } else { " (distinct)" }), n.id);
            s.inputs.iter().try_for_each(|i| describe(&i.0, depth + 1, cx, out))?;
        }
        NodeKind::Recursive(r) => {
            line(out, depth, "Recursive Union".into(), n.id);
            r.base.iter().chain([&r.step]).try_for_each(|i| describe(&i.0, depth + 1, cx, out))?;
        }
        NodeKind::Working(_) => line(out, depth, "WorkTable Scan".into(), n.id),
        NodeKind::Function(f) => line(out, depth, format!("Function Scan on {}", f.name), n.id),
        NodeKind::Cte(c) => {
            let name = format!("CTE Scan on {}", c.name);
            // liczone raz, więc i opisane raz
            let known = out.iter().any(|l| l.text == name);
            line(out, depth, name, n.id);
            if !known {
                describe(&c.plan, depth + 1, cx, out)?;
            }
        }
        NodeKind::Join(j) => {
            let columns: Vec<usize> = j.keys.iter().filter_map(|k| if let Bound::Column(c) = k.1 { Some(c) } else { None }).collect();
            let lookup = match (&j.right.kind, j.kind) {
                (NodeKind::Table(t), JoinKind::Inner | JoinKind::Left) => lookup_path(t, &columns).is_some(),
                _ => false,
            };
            let name = if lookup || j.keys.is_empty() || j.lateral() { "Nested Loop" } else { "Hash Join" };
            let kind = match j.kind {
                JoinKind::Inner => "",
                JoinKind::Left => " (left)",
                JoinKind::Right => " (right)",
                JoinKind::Full => " (full)",
            };
            line(out, depth, format!("{name}{kind}"), n.id);
            describe_node(&j.left, depth + 1, None, hint, cx, out)?;
            describe_node(&j.right, depth + 1, lookup.then_some(&columns[..]), Wanted::default(), cx, out)?;
            describe_subqueries(&j.on, depth, cx, out)?;
        }
    }
    describe_subqueries(&n.filter, depth, cx, out)
}

/// Sposób odczytu tabeli, szacowana liczba wierszy i to samo dla każdej czytanej partycji.
type Described = (String, Option<f64>, Vec<(String, Option<f64>)>);

fn describe_table(t: &Arc<Table>, filter: Option<&Bound>, joined: Option<&[usize]>, hint: Wanted, cx: &Cx) -> Result<Described> {
    // wartości z lewej strony JOIN-a lub z zapytania zewnętrznego poznamy dopiero w trakcie
    let mut later = joined.map(<[usize]>::to_vec).unwrap_or_default();
    let mut parts = Vec::new();
    filter.iter().for_each(|f| conjuncts(f, &mut parts));
    for p in parts {
        let Bound::Compare(BinOp::Eq, _, a, b) = p else { continue };
        for (own, far) in [(a, b), (b, a)] {
            let outer = far.any(&|e| matches!(e, Bound::Outer(..))) && !far.any(&|e| matches!(e, Bound::Column(_)));
            if let (Bound::Column(c), true) = (&**own, outer) {
                later.push(*c);
            }
        }
    }
    if let Some((name, unique)) = lookup_path(t, &later) {
        return Ok((by_key(t, name), unique.then_some(1.0), Vec::new()));
    }
    let Choice { access, reverse, .. } = cx.choose(t, filter, hint)?;
    if let Access::Parts { list, order } = &access {
        let leaves = t.loaded_leaves()?;
        let one = |(i, a, reverse): &(usize, Access, bool)| describe_access(leaves.leaf(*i)?, a, *reverse, cx);
        let inner = list.iter().map(one).collect::<Result<Vec<_>>>()?;
        let name = if order.is_empty() { "Append" } else { "Merge Append" };
        let rows = inner.iter().filter_map(|l| l.1).fold(0.0, |all, n| all + n); // `sum` z pustej listy daje -0
        return Ok(sampled(t, format!("{name} on {}", t.name), Some(rows), inner));
    }
    let (text, rows) = describe_access(t, &access, reverse, cx)?;
    Ok(sampled(t, text, rows, Vec::new()))
}

/// Opis tabeli z `TABLESAMPLE`.
fn sampled(t: &Table, text: String, rows: Option<f64>, inner: Vec<(String, Option<f64>)>) -> Described {
    match &t.sample {
        None => (text, rows, inner),
        Some(s) => (format!("Sample {text}"), rows.map(|n| (n * s.fraction()).round()), inner),
    }
}

fn describe_access(t: &Table, access: &Access, reverse: bool, cx: &Cx) -> Result<(String, Option<f64>)> {
    let back = if reverse { " Backward" } else { "" };
    let rows = estimate(t, access, &cx.estimates, &mut *cx.source.borrow_mut())?.round();
    let whole = || Ok::<_, crate::error::Error>(estimate(t, &Access::Range(std::ops::Bound::Unbounded, std::ops::Bound::Unbounded), &cx.estimates, &mut *cx.source.borrow_mut())?.round());
    let text = match access {
        Access::Index { index, .. } => format!("Index Scan{back} using {} on {}", t.indexes[*index].name, t.name),
        Access::Gin { index, .. } => format!("Bitmap Index Scan using {} on {}", t.indexes[*index].name, t.name),
        Access::Hnsw { index, .. } | Access::Nearest { index, .. } => format!("Index Scan using {} on {}", t.indexes[*index].name, t.name),
        Access::Range(..) if !reverse && rows >= whole()? => format!("Seq Scan on {}", t.name),
        _ => format!("Index Scan{back} using {} on {}", t.pk_name, t.name),
    };
    Ok((text, Some(rows)))
}
