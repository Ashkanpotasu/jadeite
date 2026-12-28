//! Klucze obce. Instrukcja najpierw zmienia wiersze, a [`Effects`] zbiera skutki: kaskady do
//! wykonania i klucze do sprawdzenia. [`Effects::settle`] na końcu instrukcji wykonuje kaskady
//! (te mogą dołożyć następne), a dopiero potem sprawdza klucze. Dzięki temu kolejność zmian
//! w jednej instrukcji nie ma znaczenia, np. `DELETE FROM drzewo` usuwa rodziców i dzieci naraz.
//!
//! Sprawdzenia ograniczeń DEFERRABLE (klucz obcy, UNIQUE) mogą czekać do zatwierdzenia transakcji: [`Deferred`] pamięta
//! wtedy same klucze, a nie wynik, więc liczy się stan na końcu. UNIQUE DEFERRABLE ma zwykły indeks (ten sam klucz może
//! w nim być wiele razy), a powtórzenia szuka [`KeyCheck`], tak samo jak brakującego wiersza nadrzędnego. W tej samej kolejce
//! czekają wywołania wyzwalaczy `CONSTRAINT TRIGGER` ([`Pending`]).

use std::collections::{HashMap, HashSet};
use crate::sync::{Arc, Mutex};

use super::ast::{Action, BinOp, Deferral, ObjectName, TriggerTiming};
use super::catalog::{self, ForeignKey, Index, Part, Table};
use super::codec::{index_prefix, index_target, push_key_collated, push_part};
use super::collation::Collation;
use super::access::equality_access;
use super::exec::{self, Change, Env, Moment, Spots, bind_checks, bind_generated, default_expr, delete_one_row, delete_rows, duplicate, key_text, matching_up_to, set_detail, update_one_row, update_rows};
use super::gist;
use super::privileges;
use super::range;
use super::rangefn;
use super::routine;
use super::run::{group_key, group_key_with};
use super::expr::{Binder, Bound, Session, eval};
use super::temp;
use super::trigger::{self, AfterRow, AfterStmt, Event, Pending, RowRunner, Transitions};
use super::types::{Value, cast};
use crate::btree::{BTree, Iter, Root, Source, prefix_end};
use crate::cache::lock;
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::interrupt;
use crate::pager::{PageRead, WriteView};
use crate::rowlock::{self, Mode};

#[derive(Default)]
pub struct Effects {
    cascades: Vec<Cascade>,
    checks: Vec<KeyCheck>,
    /// Wyzwalacze `AFTER` w kolejności uruchamiania.
    after: Vec<After>,
    /// Tabele z wyzwalaczami, na których ta instrukcja już działa: `((schemat, tabela), zdarzenie, nazwa wyzwalacza)` –
    /// każdy `BEFORE ... FOR EACH STATEMENT` uruchamia się najwyżej raz.
    began: Vec<((String, String), Event, String)>,
}

enum After {
    Row(AfterRow),
    Stmt(AfterStmt),
}

/// Klucze, które zniknęły z tabeli docelowej: stary → nowy (`None` = wiersz usunięto).
struct Cascade {
    child: Arc<Table>,
    foreign: usize,
    keys: Vec<(Vec<Value>, Option<Vec<Value>>)>,
}

/// Klucze do sprawdzenia. Klucz obcy: nie może na nie wskazywać żaden wiersz, jeśli brak ich w tabeli docelowej.
/// UNIQUE: każdy może wystąpić najwyżej raz.
struct KeyCheck {
    /// Tabela z ograniczeniem (przy kluczu obcym – wskazująca).
    table: Arc<Table>,
    constraint: Constraint,
    keys: Vec<Vec<Value>>,
    cause: Cause,
}

/// Numer ograniczenia w opisie tabeli.
#[derive(Clone, Copy)]
enum Constraint {
    Foreign(usize),
    /// Indeks UNIQUE DEFERRABLE.
    Unique(usize),
}

/// Co wywołało sprawdzenie.
#[derive(Clone, Copy, PartialEq)]
enum Cause {
    /// Zapis w tabeli z ograniczeniem.
    Written,
    /// Zmieniła się tabela docelowa klucza obcego (inny komunikat).
    ParentChanged,
    /// To samo przy RESTRICT, którego nie wolno odłożyć.
    Restrict,
}

/// Wartości kolumn; `None`, gdy któraś to NULL (MATCH SIMPLE: wtedy klucz obcy nie działa).
pub fn key_of(row: &[Value], columns: &[usize]) -> Option<Vec<Value>> {
    let key: Vec<Value> = columns.iter().map(|&c| row[c].clone()).collect();
    (!key.iter().any(Value::is_null)).then_some(key)
}

/// Klucz ograniczenia UNIQUE, który może się powtórzyć: z NULL-em tylko przy `NULLS NOT DISTINCT`.
pub fn unique_key_of(row: &[Value], ix: &Index) -> Option<Vec<Value>> {
    if ix.nulls_equal { Some(ix.columns.iter().map(|&c| row[c].clone()).collect()) } else { key_of(row, &ix.columns) }
}

/// Czy w tabeli docelowej jest wiersz o tym kluczu?
pub fn parent_exists<P: PageRead>(p: P, parent: &Table, f: &ForeignKey, key: &[Value]) -> Result<bool> {
    Ok(parent_rows(p, parent, f, key)?.is_some())
}

/// Tabela (albo partycja) i klucze jej wierszy.
type Found<'t> = (&'t Table, Vec<Vec<u8>>);

/// Tabela (albo partycja), w której leży wiersz o tym kluczu obcym, i klucz tego wiersza. Przy kluczu z `PERIOD` wierszy może być kilka:
/// wszystkie, których okresy razem pokrywają okres z klucza; `None` = nie pokrywają.
pub fn parent_rows<'t, P: PageRead>(p: P, parent: &'t Table, f: &ForeignKey, key: &[Value]) -> Result<Option<Found<'t>>> {
    let target = parent.positions(&f.target)?;
    if parent.is_partitioned() {
        // unikalność obejmuje kolumny podziału, więc sam klucz wyznacza partycję
        let mut row = vec![Value::Null; parent.columns.len()];
        for (&c, v) in target.iter().zip(key) {
            match cast(v.clone(), parent.columns[c].ty, false) {
                Ok(v) => row[c] = v,
                // `bigint` spoza zakresu kolumny docelowej: takiego wiersza na pewno nie ma
                Err(Error::Sql(e)) if e.code == "22003" => return Ok(None),
                Err(e) => return Err(e),
            }
        }
        let leaves = parent.loaded_leaves()?;
        return match leaves.find(&row, None)? {
            Some(i) => parent_rows(p, leaves.leaf(i)?, f, key),
            None => Ok(None),
        };
    }
    let not_unique = || Error::Corruption(format!("foreign key \"{}\" points to columns that are not unique", f.name));
    if f.period {
        let ix = parent.period_key(&target).ok_or_else(not_unique)?;
        let wanted = |c: &usize| key.iter().zip(&target).find(|(_, t)| *t == c).map_or(Value::Null, |(v, _)| v.clone());
        let values: Vec<_> = ix.key_columns().iter().map(wanted).collect();
        let covering = gist::covering(parent, ix, &values, &mut { p })?;
        return Ok(covering.map(|rows| (parent, rows)));
    }
    let (root, index, order) = parent.unique_key(&target).ok_or_else(not_unique)?;
    let mut k = Vec::with_capacity(16);
    for (i, (v, _)) in order.iter().filter_map(|c| key.iter().zip(&target).find(|(_, t)| *t == c)).enumerate() {
        match index {
            Some(ix) => push_part(&mut k, v, ix, i),
            None => push_key_collated(&mut k, v, &parent.columns[order[i]].collation),
        }
    }
    let Some(value) = BTree::new(p, root).get(&k)? else { return Ok(None) };
    Ok(Some((parent, vec![match index {
        Some(ix) => index_target(parent, ix, &k, &value)?.as_slice().to_vec(),
        None => k,
    }])))
}

/// Czy na tabelę (albo na tabelę partycjonowaną, do której należy) wskazuje klucz obcy?
pub fn is_referenced<P: PageRead>(p: &mut P, env: Env, t: &Table) -> Result<bool> {
    let mut names = std::iter::once((&t.schema, &t.name)).chain(t.above.iter().map(|a| (&a.schema, &a.name)));
    names.try_fold(false, |found, (schema, name)| Ok(found || !env.shared.objects.referrers(p, env.private, schema, name)?.is_empty()))
}

/// Sortowania kolumn wskazujących. Gdy któreś jest niedeterministyczne, obie strony klucza obcego mają to samo (`ddl`);
/// deterministyczne dają tę samą równość, więc zawsze wystarczy sortowanie tej strony.
fn collations(t: &Table, columns: &[usize]) -> Vec<Collation> {
    columns.iter().map(|&c| t.columns[c].collation.clone()).collect()
}

/// Wiersze tabeli, których kolumny mają jedną z podanych wartości (najwyżej `limit`).
fn find_rows(w: &mut WriteView, t: &Arc<Table>, columns: &[usize], keys: &[&Vec<Value>], limit: usize) -> Result<Vec<(Vec<u8>, Vec<Value>)>> {
    let collations = collations(t, columns);
    let filter = |key: &[Value]| {
        let eq = |(c, v): (&usize, &Value)| {
            Bound::Compare(BinOp::Eq, t.columns[*c].collation.clone(), Box::new(Bound::Column(*c)), Box::new(Bound::Const(v.clone())))
        };
        Bound::And(columns.iter().zip(key).map(eq).collect())
    };
    let wanted: HashMap<Vec<u8>, &Vec<Value>> = keys.iter().map(|k| (group_key_with(k, &collations), *k)).collect();
    let Some(first) = keys.first() else { return Ok(Vec::new()) };
    if equality_access(t, &filter(first), None)?.is_none() {
        // brak indeksu: jeden przebieg po tabeli dla wszystkich kluczy naraz
        let hit = |row: &[Value]| key_of(row, columns).is_some_and(|k| wanted.contains_key(&group_key_with(&k, &collations)));
        return matching_up_to(w, t, None, &hit, limit);
    }
    let mut out = Vec::new();
    // w kolejności kluczy, żeby błąd zawsze wskazywał ten sam
    let mut seen = HashSet::new();
    for key in keys {
        if out.len() >= limit {
            break;
        }
        if keys.len() > 1 && !seen.insert(group_key_with(key, &collations)) {
            continue;
        }
        out.extend(matching_up_to(w, t, Some(&filter(key)), &|_| true, limit - out.len())?);
    }
    Ok(out)
}

/// Wiersze wskazujące, które mogą mieć coś wspólnego z kluczami z okresem: te same wartości pozostałych kolumn i okres spełniający `fits` wobec
/// okresu któregoś klucza. `overlapping` = `fits` jest prawdą tylko dla okresów, które na siebie zachodzą, więc może pomóc indeks.
fn find_period_rows(
    w: &mut WriteView,
    t: &Arc<Table>,
    columns: &[usize],
    keys: &[&Vec<Value>],
    overlapping: bool,
    fits: &dyn Fn(&Value, &Value) -> bool,
) -> Result<Vec<Vec<Value>>> {
    let (Some(first), Some((&period, scalars))) = (keys.first(), columns.split_last()) else { return Ok(Vec::new()) };
    let collations = collations(t, scalars);
    let filter = |key: &[Value]| {
        let eq = |(c, v): (&usize, &Value)| {
            Bound::Compare(BinOp::Eq, t.columns[*c].collation.clone(), Box::new(Bound::Column(*c)), Box::new(Bound::Const(v.clone())))
        };
        let mut all: Vec<_> = scalars.iter().zip(key).map(eq).collect();
        if let (true, Some(v)) = (overlapping, key.last()) {
            all.push(rangefn::overlaps(Bound::Column(period), Bound::Const(v.clone())));
        }
        Bound::And(all)
    };
    let mut wanted: HashMap<Vec<u8>, Vec<&Vec<Value>>> = HashMap::new();
    for key in keys {
        wanted.entry(group_key_with(&key[..scalars.len()], &collations)).or_default().push(key);
    }
    let hit = |row: &[Value]| {
        key_of(row, columns).is_some_and(|k| {
            let same = wanted.get(&group_key_with(&k[..scalars.len()], &collations));
            same.is_some_and(|keys| keys.iter().any(|key| fits(&k[scalars.len()], &key[scalars.len()])))
        })
    };
    let spans = |ix: &Index| ix.gist && ix.gist_equal(t).all(|i| matches!(ix.parts[i], Part::Column(c) if scalars.contains(&c)));
    if !t.indexes.iter().any(spans) && equality_access(t, &filter(first), None)?.is_none() {
        return Ok(matching_up_to(w, t, None, &hit, usize::MAX)?.into_iter().map(|r| r.1).collect());
    }
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    for key in keys {
        for (id, row) in matching_up_to(w, t, Some(&filter(key)), &hit, usize::MAX)? {
            if seen.insert(id) {
                out.push(row);
            }
        }
    }
    Ok(out)
}

/// Czy okres `new` mieści się w `old`, a reszta klucza jest ta sama? Skrócony okres pokrywa to, co pokrywało cały, więc jak w PostgreSQL
/// nie trzeba go sprawdzać.
fn shrinks(old: &[Value], new: &[Value], collations: &[Collation]) -> bool {
    let n = new.len() - 1;
    group_key_with(&old[..n], collations) == group_key_with(&new[..n], collations) && range::contains(range::list(&old[n]), range::list(&new[n]))
}

pub fn missing_parent(child: &Table, f: &ForeignKey, key: &[Value]) -> Error {
    let msg = format!("insert or update on table \"{}\" violates foreign key constraint \"{}\"", child.name, f.name);
    let mut e = sql_err("23503", msg);
    let mut row = vec![Value::Null; child.columns.len()];
    f.columns.iter().zip(key).for_each(|(&c, v)| row[c] = v.clone());
    set_detail(&mut e, format!("{} is not present in table \"{}\".", key_text(child, &f.columns, &row), f.table));
    e
}

fn still_referenced(child: &Table, f: &ForeignKey, key: &[Value]) -> Error {
    let (p, c) = (&f.table, &child.name);
    let mut e = sql_err("23503", format!("update or delete on table \"{p}\" violates foreign key constraint \"{}\" on table \"{c}\"", f.name));
    let key: Vec<String> = key.iter().map(Value::to_string).collect();
    set_detail(&mut e, format!("Key ({})=({}) is still referenced from table \"{c}\".", f.target.join(", "), key.join(", ")));
    e
}

impl Effects {
    pub fn is_empty(&self) -> bool {
        self.cascades.is_empty() && self.checks.is_empty() && self.after.is_empty()
    }

    pub fn push_after_row(&mut self, table: Arc<Table>, event: Event, updated_cols: &Arc<[usize]>, old: Option<Vec<Value>>, new: Option<Vec<Value>>) {
        self.after.push(After::Row(AfterRow { table, event, updated_cols: updated_cols.clone(), old, new }));
    }

    /// Koniec zmian `event` w tabeli `table`: kolej na wyzwalacze `AFTER ... FOR EACH STATEMENT`. Gdy ta sama tabela zmienia się
    /// w jednej instrukcji kilka razy (WITH, kaskada), uruchamiają się raz, po ostatniej zmianie, jak w PostgreSQL.
    pub fn end_statement(&mut self, table: &Arc<Table>, event: Event, updated_cols: &[usize]) {
        let table = table.base();
        if !table.triggers.iter().any(|tr| !tr.disabled) {
            return;
        }
        for name in trigger::matching_statement_names(table, TriggerTiming::Before, event, updated_cols) {
            if !self.began.iter().any(|((s, t), e, n)| *e == event && s == &table.schema && t == &table.name && n == name) {
                self.began.push(((table.schema.clone(), table.name.clone()), event, name.to_string()));
            }
        }
        let mut updated_cols = updated_cols.to_vec();
        let same = |a: &After| matches!(a, After::Stmt(s) if s.event == event && s.table.schema == table.schema && s.table.name == table.name);
        if let Some(i) = self.after.iter().position(same)
            && let After::Stmt(s) = self.after.remove(i)
        {
            updated_cols.extend(s.updated_cols);
        }
        if trigger::has_statement(table, TriggerTiming::After, event, &updated_cols) {
            self.after.push(After::Stmt(AfterStmt { table: table.clone(), event, updated_cols }));
        }
    }

    /// Dokłada skutki innej zmiany danych z tej samej instrukcji.
    pub fn append(&mut self, mut other: Effects) {
        self.cascades.append(&mut other.cascades);
        self.checks.append(&mut other.checks);
        self.began.append(&mut other.began);
        for a in other.after {
            if let After::Stmt(mut s) = a {
                let same = |o: &After| matches!(o, After::Stmt(o) if o.event == s.event && o.table.schema == s.table.schema && o.table.name == s.table.name);
                if let Some(i) = self.after.iter().position(same)
                    && let After::Stmt(prev) = self.after.remove(i)
                {
                    s.updated_cols.extend(prev.updated_cols);
                }
                self.after.push(After::Stmt(s));
            } else {
                self.after.push(a);
            }
        }
    }

    /// Wiersze tabeli `t` zostały wstawione albo zmienione: (stary, nowy).
    pub fn written<'r>(&mut self, t: &Arc<Table>, rows: impl Iterator<Item = (Option<&'r [Value]>, &'r [Value])> + Clone) {
        for (i, f) in t.foreign.iter().enumerate() {
            let key = |(old, new): (Option<&[Value]>, &[Value])| {
                let new = key_of(new, &f.columns)?;
                let old = old.and_then(|o| key_of(o, &f.columns));
                let same = old.as_ref() == Some(&new) || f.period && old.is_some_and(|old| shrinks(&old, &new, &collations(t, &f.columns)));
                (!same).then_some(new)
            };
            let keys: Vec<_> = rows.clone().filter_map(key).collect();
            if !keys.is_empty() {
                self.checks.push(KeyCheck { table: t.clone(), constraint: Constraint::Foreign(i), keys, cause: Cause::Written });
            }
        }
        for (i, ix) in t.indexes.iter().enumerate().filter(|(_, ix)| ix.defer != Deferral::Never) {
            let key = |(old, new): (Option<&[Value]>, &[Value])| {
                if !ix.exclude.is_empty() {
                    // cały wiersz: części mogą być wyrażeniami, a te policzy dopiero sprawdzenie
                    return (old != Some(new)).then(|| new.to_vec());
                }
                let new = unique_key_of(new, ix)?;
                (old.and_then(|o| unique_key_of(o, ix)).as_ref() != Some(&new)).then_some(new)
            };
            let keys: Vec<_> = rows.clone().filter_map(key).collect();
            if !keys.is_empty() {
                self.checks.push(KeyCheck { table: t.clone(), constraint: Constraint::Unique(i), keys, cause: Cause::Written });
            }
        }
    }

    /// Wiersze tabeli `t` zostały usunięte albo zmienione: (stary, nowy).
    pub fn removed<'r>(
        &mut self,
        w: &mut WriteView,
        env: Env,
        t: &Table,
        rows: impl Iterator<Item = (&'r [Value], Option<&'r [Value]>)> + Clone,
    ) -> Result<()> {
        self.gone(w, env, t, (&t.schema, &t.name), rows.clone())?;
        t.above.iter().try_for_each(|a| self.gone(w, env, t, (&a.schema, &a.name), rows.clone()))
    }

    /// Wiersze przeszły z partycji `t` do innych partycji tabeli `top`. Dla kluczy obcych do samej partycji to usunięcie, a dla kluczy do
    /// całej tabeli – zmiana, jak w PostgreSQL.
    pub fn moved<'r>(
        &mut self,
        w: &mut WriteView,
        env: Env,
        t: &Table,
        top: &Table,
        rows: impl Iterator<Item = (&'r [Value], Option<&'r [Value]>)> + Clone,
    ) -> Result<()> {
        if rows.clone().next().is_none() {
            return Ok(());
        }
        self.gone(w, env, t, (&t.schema, &t.name), rows.clone().map(|(old, _)| (old, None)))?;
        for a in t.above.iter().take_while(|a| a.id != top.id) {
            if !env.shared.objects.referrers(w, env.private, &a.schema, &a.name)?.is_empty() {
                let msg = "cannot move tuple across partitions when a non-root ancestor of the source partition is directly referenced in a foreign key";
                return Err(sql_err("0A000", msg).with_detail(format!("A foreign key points to ancestor \"{}\" but not the root ancestor \"{}\".", a.name, top.name)));
            }
        }
        t.above.iter().skip_while(|a| a.id != top.id).try_for_each(|a| self.gone(w, env, t, (&a.schema, &a.name), rows.clone()))
    }

    /// Zmiany kluczy z kilku partycji są jedną kaskadą: gdy dwa wiersze zamieniają się kluczami, druga nie może ruszyć wierszy,
    /// które przestawiła pierwsza.
    fn cascade_later(&mut self, child: Arc<Table>, foreign: usize, keys: Vec<(Vec<Value>, Option<Vec<Value>>)>) {
        let deleted = |keys: &[(_, Option<_>)]| keys.iter().all(|k| k.1.is_none());
        match self.cascades.iter_mut().find(|c| c.child.id == child.id && c.foreign == foreign && deleted(&c.keys) == deleted(&keys)) {
            Some(c) => c.keys.extend(keys),
            None => self.cascades.push(Cascade { child, foreign, keys }),
        }
    }

    /// Skutki dla kluczy obcych wskazujących na tabelę `(schemat, nazwa)`: samą `t` albo jedną z tych, których jest partycją.
    fn gone<'r>(
        &mut self,
        w: &mut WriteView,
        env: Env,
        t: &Table,
        (schema, name): (&str, &str),
        rows: impl Iterator<Item = (&'r [Value], Option<&'r [Value]>)> + Clone,
    ) -> Result<()> {
        for child in env.shared.objects.referrers(w, env.private, schema, name)?.iter() {
            for (i, f) in child.foreign.iter().enumerate().filter(|(_, f)| f.schema == schema && f.table == name) {
                let target = t.positions(&f.target)?;
                let mut keys = Vec::new();
                for (old, new) in rows.clone() {
                    let Some(old) = key_of(old, &target) else { continue };
                    let new = new.map(|n| target.iter().map(|&c| n[c].clone()).collect::<Vec<_>>());
                    if new.as_ref().is_none_or(|n| group_key(n) != group_key(&old)) {
                        keys.push((old, new));
                    }
                }
                let Some((_, new)) = keys.first() else { continue };
                let child = child.clone();
                match if new.is_none() { f.on_delete } else { f.on_update } {
                    // w WITH wskazujące wiersze może jeszcze usunąć następna zmiana, więc sprawdzenie czeka do końca instrukcji
                    action if action == Action::Nothing || action == Action::Restrict && env.changes.is_some() => {
                        let keys = keys.into_iter().map(|k| k.0).collect();
                        let cause = if action == Action::Restrict { Cause::Restrict } else { Cause::ParentChanged };
                        self.checks.push(KeyCheck { table: child, constraint: Constraint::Foreign(i), keys, cause });
                    }
                    Action::Restrict => {
                        let old: Vec<_> = keys.iter().map(|k| &k.0).collect();
                        if let Some((_, row)) = find_rows(w, &child, &f.columns, &old, 1)?.first() {
                            return Err(still_referenced(&child, f, &key_of(row, &f.columns).unwrap_or_default()));
                        }
                    }
                    _ => self.cascade_later(child, i, keys),
                }
            }
        }
        Ok(())
    }

    pub fn settle(mut self, w: &mut WriteView, env: Env) -> Result<()> {
        while let Some(c) = self.cascades.pop() {
            self.cascade(w, env, c)?;
        }
        let transitions = Transitions::collect(self.after.iter().filter_map(|a| match a {
            After::Row(r) => Some(r),
            After::Stmt(_) => None,
        }));
        for a in self.after {
            match a {
                After::Row(r) => trigger::fire_after_row(w, env, &r, &transitions)?,
                After::Stmt(s) => trigger::fire_statement(w, env, &s.table, TriggerTiming::After, s.event, &s.updated_cols, &transitions)?,
            }
        }
        for c in self.checks {
            match env.deferred {
                Some(d) if c.cause != Cause::Restrict && c.is_postponed(&lock(d)) => lock(d).push(c),
                _ => c.run(w, env)?,
            }
        }
        Ok(())
    }

    /// Kaskada to dla wyzwalaczy `FOR EACH STATEMENT` zwykła instrukcja na tabeli wskazującej, także gdy nie znajdzie wierszy
    /// (jak w PostgreSQL).
    fn cascade(&mut self, w: &mut WriteView, env: Env, c: Cascade) -> Result<()> {
        let f = &c.child.foreign[c.foreign];
        let (event, columns) = match c.keys.iter().all(|k| k.1.is_none()) && f.on_delete == Action::Cascade {
            true => (Event::Delete, Vec::new()),
            false => (Event::Update, f.columns.clone()),
        };
        let mut columns = columns;
        c.child.add_generated(&mut columns);
        let child = c.child.clone();
        trigger::fire_before_statement_skip(w, env, &child, event, &columns, &mut self.began)?;
        self.cascade_rows(w, env, c)?;
        self.end_statement(&child, event, &columns);
        Ok(())
    }

    /// Wiersze, których nie dał ruszyć wyzwalacz, nadal wskazują na klucze, które zniknęły.
    fn check_skipped(&mut self, c: &Cascade, keys: Vec<Vec<Value>>) {
        if !keys.is_empty() {
            self.checks.push(KeyCheck { table: c.child.clone(), constraint: Constraint::Foreign(c.foreign), keys, cause: Cause::ParentChanged });
        }
    }

    fn cascade_rows(&mut self, w: &mut WriteView, env: Env, c: Cascade) -> Result<()> {
        let f = &c.child.foreign[c.foreign];
        let deleted = c.keys.iter().all(|k| k.1.is_none());
        let old: Vec<_> = c.keys.iter().map(|k| &k.0).collect();
        let mut rows = find_rows(w, &c.child, &f.columns, &old, usize::MAX)?;
        if rows.is_empty() {
            return Ok(());
        }
        let action = if deleted { f.on_delete } else { f.on_update };
        if deleted && action == Action::Cascade && c.child.is_partitioned() {
            let mut spots = Spots::new(&c.child, &[], false)?;
            let (mut changes, mut skipped) = (Vec::with_capacity(rows.len()), Vec::new());
            for (key, row) in rows {
                match spots.delete(w, env, &key, &row)? {
                    Some(change) => changes.push(Change { old: Some(row), ..change }),
                    None => skipped.extend(key_of(&row, &f.columns)),
                }
            }
            self.check_skipped(&c, skipped);
            return spots.settle(w, env, changes, self);
        }
        if deleted && action == Action::Cascade {
            let after = trigger::has_after_row(&c.child, Event::Delete, &[]);
            let none = Arc::default();
            if let Some(bd) = RowRunner::prepare(w, env, &c.child, TriggerTiming::Before, Event::Delete, &[])? {
                let mut deleted_rows = Vec::new();
                let mut skipped_keys = Vec::new();
                for (key, row) in rows {
                    if bd.fire(w, env, &c.child, Some(&row), None)?.is_none() {
                        if let Some(k) = key_of(&row, &f.columns) {
                            skipped_keys.push(k);
                        }
                        continue;
                    }
                    delete_one_row(w, env, &c.child, &key, &row)?;
                    if after {
                        self.push_after_row(c.child.clone(), Event::Delete, &none, Some(row.clone()), None);
                    }
                    deleted_rows.push(row);
                }
                if !skipped_keys.is_empty() {
                    self.checks.push(KeyCheck { table: c.child.clone(), constraint: Constraint::Foreign(c.foreign), keys: skipped_keys, cause: Cause::ParentChanged });
                }
                return self.removed(w, env, &c.child, deleted_rows.iter().map(|r| (r.as_slice(), None)));
            }
            if after {
                for (_, row) in &rows {
                    self.push_after_row(c.child.clone(), Event::Delete, &none, Some(row.clone()), None);
                }
            }
            return delete_rows(w, env, &c.child, rows, self);
        }
        let mut defaults = Vec::new();
        if action == Action::SetDefault {
            // kaskada to praca silnika, a nie zapis bieżącej roli
            let _guard = privileges::trusted();
            let sequences = Session::new(w, &env.shared.objects, env.private, true).with_search_path(env.search_path());
            let b = Binder::plain(&[], env.now, Some(&sequences));
            for &col in &f.columns {
                defaults.push(default_expr(&b, &c.child, col)?);
            }
            let used = sequences.into_used();
            let calls = defaults.iter().any(routine::is_used);
            let cx = env.cx(Source::Borrowed(w));
            defaults = defaults.iter().map(|e| Ok(Bound::Const(eval(e, &[], Some(&cx))?.into_owned()))).collect::<Result<_>>()?;
            drop(cx);
            if calls {
                rows = find_rows(w, &c.child, &f.columns, &old, usize::MAX)?; // funkcja mogła zmienić tę tabelę
            }
            used.iter().try_for_each(|s| catalog::save_sequence(w, s))?;
        }
        let generated = bind_generated(w, &c.child, env)?;
        let mut touched = f.columns.clone();
        c.child.add_generated(&mut touched);
        let collations = collations(&c.child, &f.columns);
        let new_keys: HashMap<Vec<u8>, &Option<Vec<Value>>> = c.keys.iter().map(|k| (group_key_with(&k.0, &collations), &k.1)).collect();
        let mut changes = Vec::with_capacity(rows.len());
        for (key, old) in rows {
            let mut new = old.clone();
            let target = key_of(&old, &f.columns).and_then(|k| new_keys.get(&group_key_with(&k, &collations)).copied());
            for (i, &col) in f.columns.iter().enumerate() {
                new[col] = match (action, target) {
                    (Action::Cascade, Some(Some(v))) => cast(v[i].clone(), c.child.columns[col].ty, false)?,
                    (Action::SetDefault, _) => eval(&defaults[i], &[], None)?.into_owned(),
                    _ => Value::Null,
                };
            }
            generated.fill(w, env, &mut new, Some(&touched))?;
            changes.push((key, old, new));
        }
        if c.child.is_partitioned() {
            let mut spots = Spots::new(&c.child, &touched, false)?;
            let (mut done, mut skipped) = (Vec::with_capacity(changes.len()), Vec::new());
            if spots.row_by_row() {
                for (key, old, new) in changes {
                    match spots.change(w, env, &mut None, &[], &key, &old, new)? {
                        Some(change) => done.push(Change { old: Some(old), ..change }),
                        None => skipped.extend(key_of(&old, &f.columns)),
                    }
                }
            } else {
                done = spots.update(w, env, changes)?;
            }
            self.check_skipped(&c, skipped);
            // jak niżej: wartość domyślna albo wyzwalacz mogły zostawić klucz, który właśnie zniknął
            let keys: Vec<_> = done.iter().filter_map(|d| key_of(d.new.as_deref()?, &f.columns)).collect();
            if !keys.is_empty() {
                self.checks.push(KeyCheck { table: c.child.clone(), constraint: Constraint::Foreign(c.foreign), keys, cause: Cause::Written });
            }
            return spots.settle(w, env, done, self);
        }
        let after = trigger::has_after_row(&c.child, Event::Update, &touched);
        let columns = Arc::from(touched.as_slice());
        if let Some(bu) = RowRunner::prepare(w, env, &c.child, TriggerTiming::Before, Event::Update, &touched)? {
            let checks = bind_checks(w, &c.child, env)?;
            let mut updated_rows = Vec::new();
            let mut skipped_keys = Vec::new();
            for (key, old, proposed) in changes {
                let Some(mut final_new) = bu.fire(w, env, &c.child, Some(&old), Some(proposed))? else {
                    if let Some(k) = key_of(&old, &f.columns) {
                        skipped_keys.push(k);
                    }
                    continue;
                };
                generated.fill(w, env, &mut final_new, None)?;
                let new_key = update_one_row(w, env, &c.child, &checks, &key, &old, &final_new)?;
                env.touch(&c.child, &key);
                env.touch(&c.child, &new_key);
                if after {
                    self.push_after_row(c.child.clone(), Event::Update, &columns, Some(old.clone()), Some(final_new.clone()));
                }
                updated_rows.push((old, final_new));
            }
            if !skipped_keys.is_empty() {
                self.checks.push(KeyCheck { table: c.child.clone(), constraint: Constraint::Foreign(c.foreign), keys: skipped_keys, cause: Cause::ParentChanged });
            }
            // wyzwalacz BEFORE UPDATE może przywrócić stary klucz obcy (np. `NEW.pid := OLD.pid`), co `Effects::written` pomija
            let keys: Vec<_> = updated_rows.iter().filter_map(|(_, new)| key_of(new, &f.columns)).collect();
            if !keys.is_empty() {
                self.checks.push(KeyCheck { table: c.child.clone(), constraint: Constraint::Foreign(c.foreign), keys, cause: Cause::Written });
            }
            self.written(&c.child, updated_rows.iter().map(|(old, new)| (Some(old.as_slice()), new.as_slice())));
            return self.removed(w, env, &c.child, updated_rows.iter().map(|(old, new)| (old.as_slice(), Some(new.as_slice()))));
        }
        if action == Action::SetDefault {
            // wartość domyślna może być tą, która właśnie zniknęła – sprawdzamy ją zawsze
            let keys = changes.iter().filter_map(|(_, _, new)| key_of(new, &f.columns)).collect();
            self.checks.push(KeyCheck { table: c.child.clone(), constraint: Constraint::Foreign(c.foreign), keys, cause: Cause::Written });
        }
        if after {
            for (_, old, new) in &changes {
                self.push_after_row(c.child.clone(), Event::Update, &columns, Some(old.clone()), Some(new.clone()));
            }
        }
        update_rows(w, env, &c.child, &touched, changes, self)
    }
}

/// Czy klucz obcy ma na co wskazywać? Wiersz docelowy nie może potem zniknąć ani zmienić klucza, dopóki trwa ta transakcja (jak `FOR KEY SHARE`
/// w PostgreSQL), a jeśli ktoś ma na nim `FOR UPDATE`, trzeba na niego poczekać.
fn holds_parent(w: &mut WriteView, parent: &Table, f: &ForeignKey, key: &[Value]) -> Result<bool> {
    let Some((t, rows)) = parent_rows(&mut *w, parent, f, key)? else { return Ok(false) };
    rows.iter().try_for_each(|row| rowlock::write(t.id, &t.name, row, Mode::KeyShare))?;
    Ok(true)
}

impl KeyCheck {
    fn is_postponed(&self, d: &Deferred) -> bool {
        let (name, defer, _) = described(&self.table, self.constraint);
        d.postpones(&self.table.schema, &self.table.name, name, defer)
    }

    fn run(&self, w: &mut WriteView, env: Env) -> Result<()> {
        match self.constraint {
            Constraint::Foreign(i) => self.foreign(w, env, &self.table.foreign[i]),
            Constraint::Unique(i) => {
                let ix = &self.table.indexes[i];
                match ix.exclude.is_empty() {
                    true => self.unique(w, ix),
                    false => self.keys.iter().try_for_each(|row| exec::check_exclusion(w, env, &self.table, ix, row, Moment::Late)),
                }
            }
        }
    }

    fn foreign(&self, w: &mut WriteView, env: Env, f: &ForeignKey) -> Result<()> {
        let parent = env.existing(w, &f.schema, &f.table)?;
        let mut seen = HashSet::new();
        let mut missing = Vec::new();
        for key in &self.keys {
            if self.keys.len() > 1 && !seen.insert(group_key(key)) {
                continue;
            }
            if !holds_parent(w, &parent, f, key)? {
                missing.push(key);
            }
        }
        if f.period {
            return if missing.is_empty() { Ok(()) } else { self.foreign_period(w, &parent, f, &missing) };
        }
        // wiersz wskazujący mogła w międzyczasie usunąć kaskada albo dalsza część transakcji
        let Some((_, row)) = find_rows(w, &self.table, &f.columns, &missing, 1)?.pop() else { return Ok(()) };
        let collations = collations(&self.table, &f.columns);
        let found = group_key_with(&key_of(&row, &f.columns).unwrap_or_default(), &collations);
        let key = missing.iter().find(|k| group_key_with(k, &collations) == found).or(missing.first());
        let key = key.map_or(&[][..], |k| k.as_slice());
        Err(match self.cause {
            Cause::Written => missing_parent(&self.table, f, key),
            _ => still_referenced(&self.table, f, key),
        })
    }

    /// Klucz z okresem: `missing` to klucze, których okresów tabela docelowa nie pokrywa w całości.
    fn foreign_period(&self, w: &mut WriteView, parent: &Table, f: &ForeignKey, missing: &[&Vec<Value>]) -> Result<()> {
        let written = self.cause == Cause::Written;
        let last = f.columns.len() - 1;
        let collations = collations(&self.table, &f.columns[..last]);
        // Zapis: wiersz mógł w międzyczasie zniknąć albo skrócić okres, a tego osobno nie sprawdzamy (`shrinks`).
        // Zmiana tabeli docelowej: obchodzą nas wiersze, których okres zahacza o ten, który zniknął.
        let fits = |own: &Value, key: &Value| {
            let (own, key) = (range::list(own), range::list(key));
            if written { range::contains(key, own) } else { range::overlaps(own, key) }
        };
        for row in find_period_rows(w, &self.table, &f.columns, missing, !written, &fits)? {
            let own = key_of(&row, &f.columns).unwrap_or_default();
            let scalars = group_key_with(&own[..last], &collations);
            for key in missing.iter().filter(|k| group_key_with(&k[..last], &collations) == scalars) {
                if !fits(&own[last], &key[last]) {
                    continue;
                }
                let broken = match written {
                    true if own[last] == key[last] => true,
                    true => !range::list(&own[last]).is_empty() && !holds_parent(w, parent, f, &own)?,
                    false => {
                        let mut common = own.clone();
                        common[last] = range::common(&own[last], &key[last])?;
                        !holds_parent(w, parent, f, &common)?
                    }
                };
                if broken {
                    return Err(if written { missing_parent(&self.table, f, &own) } else { still_referenced(&self.table, f, key) });
                }
            }
        }
        Ok(())
    }

    fn unique(&self, w: &mut WriteView, ix: &Index) -> Result<()> {
        for key in &self.keys {
            let prefix = index_prefix(ix, key);
            let mut it = Iter::new(Source::Borrowed(&mut *w), Root::Fixed(ix.root), std::ops::Bound::Included(&prefix), std::ops::Bound::Unbounded);
            it.set_end(prefix_end(&prefix));
            if it.take(2).collect::<Result<Vec<_>>>()?.len() > 1 {
                let mut row = vec![Value::Null; self.table.columns.len()];
                ix.columns.iter().zip(key).for_each(|(&c, v)| row[c] = v.clone());
                return Err(duplicate(&self.table, &ix.name, &ix.columns, &row));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- sprawdzenia odłożone do końca transakcji

/// Stan ograniczeń DEFERRABLE w jednej transakcji: tryby z `SET CONSTRAINTS` i klucze czekające na sprawdzenie.
/// Kopia jest tania (bez kluczy), bo robi ją każdy savepoint.
#[derive(Clone, Default)]
pub struct Deferred {
    /// Z `SET CONSTRAINTS ALL`.
    all: Option<bool>,
    /// ((schemat, tabela), ograniczenie) → czy odłożone; ważniejsze niż `all`.
    named: HashMap<((String, String), String), bool>,
    waiting: Option<Arc<Batch>>,
}

/// Klucze i wywołania wyzwalaczy odłożone między dwoma savepointami. Savepoint dzieli wcześniejsze z transakcją, więc powrót do niego
/// po prostu porzuca późniejsze.
struct Batch {
    checks: Vec<Waiting>,
    events: Vec<Pending>,
    before: Option<Arc<Batch>>,
}

impl Drop for Batch {
    /// Bez tego długi łańcuch zwalniałby się rekurencyjnie i przepełnił stos.
    fn drop(&mut self) {
        let mut next = self.before.take();
        while let Some(mut b) = next.and_then(Arc::into_inner) {
            next = b.before.take();
        }
    }
}

/// [`KeyCheck`] bez opisu tabeli: ten może się zmienić, zanim transakcja się skończy (np. `CREATE INDEX`).
#[derive(Clone)]
struct Waiting {
    schema: String,
    table: String,
    /// Tabela docelowa klucza obcego: (schemat, tabela).
    parent: Option<(String, String)>,
    constraint: String,
    keys: Vec<Vec<Value>>,
    cause: Cause,
}

impl Waiting {
    fn joins(&self, schema: &str, table: &str, constraint: &str, cause: Cause) -> bool {
        self.cause == cause && self.constraint == constraint && self.schema == schema && self.table == table
    }
}

fn described(t: &Table, c: Constraint) -> (&str, Deferral, Option<(&str, &str)>) {
    match c {
        Constraint::Foreign(i) => (&t.foreign[i].name, t.foreign[i].defer, Some((&t.foreign[i].schema, &t.foreign[i].table))),
        Constraint::Unique(i) => (&t.indexes[i].name, t.indexes[i].defer, None),
    }
}

impl Deferred {
    pub fn is_empty(&self) -> bool {
        self.waiting.is_none()
    }

    /// Czy ograniczenie (albo wyzwalacz `CONSTRAINT TRIGGER`) `name` tabeli `(schema, table)` czeka na koniec transakcji?
    pub fn postpones(&self, schema: &str, table: &str, name: &str, defer: Deferral) -> bool {
        if defer == Deferral::Never {
            return false;
        }
        let named = match self.named.is_empty() {
            true => None,
            false => self.named.get(&((schema.to_string(), table.to_string()), name.to_string())).copied(),
        };
        named.or(self.all).unwrap_or(defer == Deferral::Deferred)
    }

    /// Paczka od ostatniego savepointu, do której wolno dopisywać.
    fn batch(&mut self) -> Option<&mut Batch> {
        if self.waiting.as_mut().and_then(Arc::get_mut).is_none() {
            let before = self.waiting.take(); // ostatnią paczkę trzyma też savepoint
            self.waiting = Some(Arc::new(Batch { checks: Vec::new(), events: Vec::new(), before }));
        }
        self.waiting.as_mut().and_then(Arc::get_mut)
    }

    pub fn push_event(&mut self, p: Pending) {
        if let Some(batch) = self.batch() {
            batch.events.push(p);
        }
    }

    fn push(&mut self, c: KeyCheck) {
        let (name, _, parent) = described(&c.table, c.constraint);
        let Some(batch) = self.batch() else { return };
        if let Some(w) = batch.checks.iter_mut().find(|w| w.joins(&c.table.schema, &c.table.name, name, c.cause)) {
            w.keys.extend(c.keys);
            return;
        }
        let (constraint, parent) = (name.to_string(), parent.map(|(s, t)| (s.to_string(), t.to_string())));
        batch.checks.push(Waiting {
            schema: c.table.schema.clone(),
            table: c.table.name.clone(),
            parent,
            constraint,
            keys: c.keys,
            cause: c.cause,
        });
    }

    /// Zabiera wszystko, co czeka, od najstarszych: klucze po jednej pozycji na ograniczenie, wywołania w kolejności zmian.
    fn take(&mut self) -> (Vec<Waiting>, Vec<Pending>) {
        let mut batches = Vec::new();
        let mut next = self.waiting.take();
        while let Some(b) = next {
            let (checks, events, before) = match Arc::try_unwrap(b) {
                Ok(mut b) => (std::mem::take(&mut b.checks), std::mem::take(&mut b.events), b.before.take()),
                Err(b) => (b.checks.clone(), b.events.clone(), b.before.clone()),
            };
            batches.push((checks, events));
            next = before;
        }
        let mut out: Vec<Waiting> = Vec::new();
        let mut all_events = Vec::new();
        for (checks, mut events) in batches.into_iter().rev() {
            for c in checks {
                match out.iter_mut().find(|w| w.joins(&c.schema, &c.table, &c.constraint, c.cause)) {
                    Some(w) => w.keys.extend(c.keys),
                    None => out.push(c),
                }
            }
            all_events.append(&mut events);
        }
        (out, all_events)
    }

    /// Aktualizuje nazwę tabeli w zapamiętanych ustawieniach `SET CONSTRAINTS ...`.
    pub fn rename_table(&mut self, schema: &str, old: &str, new: &str) {
        if self.named.is_empty() {
            return;
        }
        let moved: Vec<_> = self
            .named
            .iter()
            .filter(|(((s, t), _), _)| s == schema && t == old)
            .map(|((_, c), &v)| (c.clone(), v))
            .collect();
        self.named.retain(|((s, t), _), _| !(s == schema && t == old));
        for (c, v) in moved {
            self.named.insert(((schema.to_string(), new.to_string()), c), v);
        }
    }

    /// Aktualizuje schemat tabeli w zapamiętanych ustawieniach `SET CONSTRAINTS ...`.
    pub fn move_table(&mut self, old_schema: &str, table: &str, new_schema: &str) {
        if self.named.is_empty() {
            return;
        }
        let moved: Vec<_> = self
            .named
            .iter()
            .filter(|(((s, t), _), _)| s == old_schema && t == table)
            .map(|((_, c), &v)| (c.clone(), v))
            .collect();
        self.named.retain(|((s, t), _), _| !(s == old_schema && t == table));
        for (c, v) in moved {
            self.named.insert(((new_schema.to_string(), table.to_string()), c), v);
        }
    }

    /// Aktualizuje nazwę schematu w zapamiętanych ustawieniach `SET CONSTRAINTS ...`.
    pub fn rename_schema(&mut self, old_schema: &str, new_schema: &str) {
        if self.named.is_empty() {
            return;
        }
        let moved: Vec<_> = self
            .named
            .iter()
            .filter(|(((s, _), _), _)| s == old_schema)
            .map(|(((_, t), c), &v)| (t.clone(), c.clone(), v))
            .collect();
        self.named.retain(|((s, _), _), _| s != old_schema);
        for (t, c, v) in moved {
            self.named.insert(((new_schema.to_string(), t), c), v);
        }
    }

    /// Aktualizuje nazwę ograniczenia lub wyzwalacza w zapamiętanych ustawieniach `SET CONSTRAINTS ...`.
    pub fn rename_constraint(&mut self, schema: &str, table: &str, old: &str, new: &str) {
        if self.named.is_empty() {
            return;
        }
        if let Some(v) = self.named.remove(&((schema.to_string(), table.to_string()), old.to_string())) {
            self.named.insert(((schema.to_string(), table.to_string()), new.to_string()), v);
        }
    }

    /// Tabela z czekającymi sprawdzeniami nie może się zmienić ani zniknąć (jak w PostgreSQL).
    pub fn check_unused(&self, schema: &str, table: &str, command: &str) -> Result<()> {
        let mut next = self.waiting.as_ref();
        while let Some(b) = next {
            let hit = b.checks.iter().any(|c| {
                (c.schema == schema && c.table == table)
                    || c.parent.as_ref().is_some_and(|(s, t)| s == schema && t == table)
            });
            let ev = b.events.iter().any(|e| e.schema == schema && e.table == table);
            if hit || ev {
                return Err(sql_err("55006", format!("cannot {command} \"{table}\" because it has pending trigger events")));
            }
            next = b.before.as_ref();
        }
        Ok(())
    }
}

/// Wykonuje to, co odłożono: przy zatwierdzaniu (`all`) wszystko, po `SET CONSTRAINTS` to, czego już nie wolno odkładać.
/// Wyzwalacz może odłożyć następne wywołania, więc przy zatwierdzaniu trwa to, aż nic nie zostanie.
pub fn check_deferred(w: &mut WriteView, env: Env, cell: &Mutex<Deferred>, all: bool) -> Result<()> {
    let env = Env { deferred: Some(cell), ..env };
    let mut rounds = 0usize;
    loop {
        interrupt::check()?;
        let (waiting, events) = lock(cell).take();
        if waiting.is_empty() && events.is_empty() {
            return Ok(());
        }
        // najpierw wraca to, co ma dalej czekać: gdy wyzwalacz zacznie działać, kolejka musi być już pełna
        let mut checks = Vec::new();
        for c in waiting {
            let table = env.existing(w, &c.schema, &c.table)?;
            let foreign = table.foreign.iter().position(|f| f.name == c.constraint).map(Constraint::Foreign);
            let unique = || table.indexes.iter().position(|ix| ix.constraint && ix.name == c.constraint).map(Constraint::Unique);
            let Some(constraint) = foreign.or_else(unique) else { continue };
            let check = KeyCheck { table, constraint, keys: c.keys, cause: c.cause };
            let mut d = lock(cell);
            if !all && check.is_postponed(&d) { d.push(check) } else { checks.push(check) }
        }
        let mut ready = Vec::new();
        for p in events {
            let defer = if all { Deferral::Never } else { p.deferral(w, env)? };
            let mut d = lock(cell);
            if d.postpones(&p.schema, &p.table, &p.trigger, defer) { d.push_event(p) } else { ready.push(p) }
        }
        if !ready.is_empty() {
            rounds += 1;
            if rounds > super::routine::MAX_TRIGGER_DEPTH {
                return Err(sql_err("54001", "stack depth limit exceeded"));
            }
        }
        let mut names: Vec<(String, String)> = Vec::new();
        let mut push_name = |schema: &str, name: &str| {
            if !names.iter().any(|(s, n)| s == schema && n == name) {
                names.push((schema.to_string(), name.to_string()));
            }
        };
        for p in &ready {
            push_name(&p.schema, &p.table);
        }
        for c in &checks {
            push_name(&c.table.schema, &c.table.name);
            if let Constraint::Foreign(i) = c.constraint {
                push_name(&c.table.foreign[i].schema, &c.table.foreign[i].table);
            }
        }
        let in_use = super::routine::InUse::tables(Arc::from(names), env.in_use);
        let env_in = Env { in_use: Some(&in_use), ..env };
        ready.iter().try_for_each(|p| trigger::fire_pending(w, env_in, p))?;
        checks.iter().try_for_each(|c| c.run(w, env_in))?;
        if !all {
            return Ok(());
        }
    }
}

/// `SET CONSTRAINTS`. Poza transakcją sprawdza tylko nazwy, bo tryb i tak skończyłby się razem z instrukcją.
pub fn set_constraints(w: &mut WriteView, env: Env, names: Option<&[ObjectName]>, deferred: bool) -> Result<()> {
    let mut chosen = Vec::new();
    if let Some(names) = names {
        let mut tables = catalog::load_all(w)?;
        tables.retain(|t| temp::visible(&t.schema, env.search_path()));
        for n in names {
            let schema = temp::real(n.schema_str(), env.search_path());
            if let Some(s) = schema
                && !env.shared.objects.schema_exists(&mut *w, env.private, s)?
            {
                return Err(sql_err_at("3F000", format!("schema \"{s}\" does not exist"), n.pos()));
            }
            let mut found = false;
            for t in tables.iter().filter(|t| schema.is_none_or(|s| s == t.schema)) {
                let keys = t.foreign.iter().map(|f| (&f.name, f.defer)).chain(t.indexes.iter().filter(|ix| ix.constraint).map(|ix| (&ix.name, ix.defer)));
                let rest = t.checks.iter().map(|c| &c.name).chain((!t.primary_key.is_empty()).then_some(&t.pk_name)).map(|n| (n, Deferral::Never));
                let triggers = t.triggers.iter().filter(|tr| tr.constraint).map(|tr| (&tr.name, tr.defer));
                for (name, defer) in keys.chain(rest).chain(triggers).filter(|(name, _)| **name == n.name.text) {
                    found = true;
                    if defer != Deferral::Never {
                        chosen.push(((t.schema.clone(), t.name.clone()), name.clone()));
                    } else if deferred {
                        return Err(sql_err_at("42809", format!("constraint \"{name}\" is not deferrable"), n.pos()));
                    }
                }
            }
            if !found {
                return Err(sql_err_at("42704", format!("constraint \"{}\" does not exist", n.name.text), n.pos()));
            }
        }
    }
    let Some(cell) = env.deferred else { return Ok(()) };
    {
        let mut d = lock(cell);
        if names.is_none() {
            d.all = Some(deferred);
            d.named.clear();
        }
        d.named.extend(chosen.into_iter().map(|k| (k, deferred)));
    }
    if deferred { Ok(()) } else { check_deferred(w, env, cell, false) }
}
