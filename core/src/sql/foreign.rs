//! Klucze obce. Instrukcja najpierw zmienia wiersze, a [`Effects`] zbiera skutki: kaskady do
//! wykonania i klucze do sprawdzenia. [`Effects::settle`] na końcu instrukcji wykonuje kaskady
//! (te mogą dołożyć następne), a dopiero potem sprawdza klucze. Dzięki temu kolejność zmian
//! w jednej instrukcji nie ma znaczenia, np. `DELETE FROM drzewo` usuwa rodziców i dzieci naraz.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::ast::{Action, BinOp};
use super::catalog::{self, ForeignKey, Table};
use super::codec::{index_target, push_key_collated, push_part};
use super::collation::Collation;
use super::access::equality_access;
use super::exec::{Env, default_expr, delete_rows, key_text, matching_up_to, set_detail, update_rows};
use super::run::{group_key, group_key_with};
use super::expr::{Binder, Bound, Session, eval};
use super::types::{Value, cast};
use crate::btree::BTree;
use crate::error::{Error, Result, sql_err};
use crate::pager::{PageRead, WriteView};
use crate::rowlock::{self, Mode};

#[derive(Default)]
pub struct Effects {
    cascades: Vec<Cascade>,
    checks: Vec<KeyCheck>,
}

/// Klucze, które zniknęły z tabeli docelowej: stary → nowy (`None` = wiersz usunięto).
struct Cascade {
    child: Arc<Table>,
    foreign: usize,
    keys: Vec<(Vec<Value>, Option<Vec<Value>>)>,
}

/// Klucze, na które nie może wskazywać żaden wiersz, jeśli brak ich w tabeli docelowej.
struct KeyCheck {
    child: Arc<Table>,
    foreign: usize,
    keys: Vec<Vec<Value>>,
    /// Zmieniła się tabela docelowa, a nie wskazująca (inny komunikat).
    parent_changed: bool,
}

/// Wartości kolumn; `None`, gdy któraś to NULL (MATCH SIMPLE: wtedy klucz obcy nie działa).
pub fn key_of(row: &[Value], columns: &[usize]) -> Option<Vec<Value>> {
    let key: Vec<Value> = columns.iter().map(|&c| row[c].clone()).collect();
    (!key.iter().any(Value::is_null)).then_some(key)
}

/// Czy w tabeli docelowej jest wiersz o tym kluczu?
pub fn parent_exists<P: PageRead>(p: P, parent: &Table, f: &ForeignKey, key: &[Value]) -> Result<bool> {
    Ok(parent_row(p, parent, f, key)?.is_some())
}

/// Klucz wiersza w tabeli docelowej o tym kluczu obcym.
fn parent_row<P: PageRead>(p: P, parent: &Table, f: &ForeignKey, key: &[Value]) -> Result<Option<Vec<u8>>> {
    let target = parent.positions(&f.target)?;
    let (root, index, order) = parent
        .unique_key(&target)
        .ok_or_else(|| Error::Corruption(format!("foreign key \"{}\" points to columns that are not unique", f.name)))?;
    let mut k = Vec::with_capacity(16);
    for (i, (v, _)) in order.iter().filter_map(|c| key.iter().zip(&target).find(|(_, t)| *t == c)).enumerate() {
        match index {
            Some(ix) => push_part(&mut k, v, ix, i),
            None => push_key_collated(&mut k, v, &parent.columns[order[i]].collation),
        }
    }
    let Some(value) = BTree::new(p, root).get(&k)? else { return Ok(None) };
    Ok(Some(match index {
        Some(ix) => index_target(parent, ix, &k, &value)?.as_slice().to_vec(),
        None => k,
    }))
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
    for key in wanted.values() {
        if out.len() >= limit {
            break;
        }
        out.extend(matching_up_to(w, t, Some(&filter(key)), &|_| true, limit - out.len())?);
    }
    Ok(out)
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
    /// Dokłada skutki innej zmiany danych z tej samej instrukcji.
    pub fn append(&mut self, mut other: Effects) {
        self.cascades.append(&mut other.cascades);
        self.checks.append(&mut other.checks);
    }

    /// Wiersze tabeli `t` zostały wstawione albo zmienione: (stary, nowy).
    pub fn written<'r>(&mut self, t: &Arc<Table>, rows: impl Iterator<Item = (Option<&'r [Value]>, &'r [Value])> + Clone) {
        for (i, f) in t.foreign.iter().enumerate() {
            let key = |(old, new): (Option<&[Value]>, &[Value])| {
                let new = key_of(new, &f.columns)?;
                (old.and_then(|o| key_of(o, &f.columns)).as_ref() != Some(&new)).then_some(new)
            };
            let keys: Vec<_> = rows.clone().filter_map(key).collect();
            if !keys.is_empty() {
                self.checks.push(KeyCheck { child: t.clone(), foreign: i, keys, parent_changed: false });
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
        for child in env.shared.objects.referrers(w, env.private, &t.name)?.iter() {
            for (i, f) in child.foreign.iter().enumerate().filter(|(_, f)| f.table == t.name) {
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
                        self.checks.push(KeyCheck { child, foreign: i, keys, parent_changed: true });
                    }
                    Action::Restrict => {
                        let old: Vec<_> = keys.iter().map(|k| &k.0).collect();
                        if let Some((_, row)) = find_rows(w, &child, &f.columns, &old, 1)?.first() {
                            return Err(still_referenced(&child, f, &key_of(row, &f.columns).unwrap_or_default()));
                        }
                    }
                    _ => self.cascades.push(Cascade { child, foreign: i, keys }),
                }
            }
        }
        Ok(())
    }

    pub fn settle(mut self, w: &mut WriteView, env: Env) -> Result<()> {
        while let Some(c) = self.cascades.pop() {
            self.cascade(w, env, c)?;
        }
        for c in &self.checks {
            let f = &c.child.foreign[c.foreign];
            let parent = env.existing(w, &f.table)?;
            let mut seen = HashSet::new();
            for key in &c.keys {
                if c.keys.len() > 1 && !seen.insert(group_key(key)) {
                    continue;
                }
                if let Some(row) = parent_row(&mut *w, &parent, f, key)? {
                    // wiersz nadrzędny nie może zniknąć ani zmienić klucza, dopóki ktoś inny ma na nim FOR UPDATE (jak FOR KEY SHARE w PostgreSQL)
                    rowlock::write(&parent.name, &row, Mode::KeyShare)?;
                    continue;
                }
                // wiersz wskazujący mogła w międzyczasie usunąć kaskada
                if !find_rows(w, &c.child, &f.columns, &[key], 1)?.is_empty() {
                    return Err(if c.parent_changed { still_referenced(&c.child, f, key) } else { missing_parent(&c.child, f, key) });
                }
            }
        }
        Ok(())
    }

    fn cascade(&mut self, w: &mut WriteView, env: Env, c: Cascade) -> Result<()> {
        let f = &c.child.foreign[c.foreign];
        let deleted = c.keys.iter().all(|k| k.1.is_none());
        let old: Vec<_> = c.keys.iter().map(|k| &k.0).collect();
        let rows = find_rows(w, &c.child, &f.columns, &old, usize::MAX)?;
        if rows.is_empty() {
            return Ok(());
        }
        let action = if deleted { f.on_delete } else { f.on_update };
        if deleted && action == Action::Cascade {
            return delete_rows(w, env, &c.child, rows, self);
        }
        let mut defaults = Vec::new();
        if action == Action::SetDefault {
            let sequences = Session::new(w, &env.shared.objects, env.private, true);
            let b = Binder::plain(&[], env.now, Some(&sequences));
            for &col in &f.columns {
                defaults.push(default_expr(&b, &c.child, col)?);
            }
            let used = sequences.into_used();
            defaults = defaults.iter().map(|e| Ok(Bound::Const(eval(e, &[], None)?.into_owned()))).collect::<Result<_>>()?;
            used.iter().try_for_each(|s| catalog::save_sequence(w, s))?;
        }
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
            changes.push((key, old, new));
        }
        if action == Action::SetDefault {
            // wartość domyślna może być tą, która właśnie zniknęła – sprawdzamy ją zawsze
            let keys = changes.iter().filter_map(|(_, _, new)| key_of(new, &f.columns)).collect();
            self.checks.push(KeyCheck { child: c.child.clone(), foreign: c.foreign, keys, parent_changed: false });
        }
        update_rows(w, env, &c.child, &f.columns, changes, self)
    }
}
