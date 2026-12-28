//! Miejsca, do których trafiają zmieniane wiersze (0.13.0, 25b): sama tabela albo partycje, wybierane osobno dla każdego wiersza.
//!
//! Instrukcja działa na tabeli z polecenia ([`Target`]), a ograniczenia, indeksy, wyzwalacze i numery wierszy należą do [`Spot`]. Klucze
//! wierszy przeczytanych przez tabelę partycjonowaną mają na początku numer partycji ([`partition::joined_key`]).
//!
//! Tak samo zapisuje się tabelę z potomkami ([`crate::sql::inherit`]), tylko że wiersz nigdy nie zmienia tabeli, a potomek może mieć inne
//! kolumny. Instrukcja podaje i dostaje wiersze w układzie rodzica, a cała reszta (wyzwalacze, klucze, indeksy) widzi pełny wiersz potomka.

use super::*;
use crate::sql::ast::TriggerTiming;
use crate::sql::inherit::{self, Kin};
use crate::sql::partition::{self, LeafIndex, Leaves, joined_key, split_key};

/// Tabela z danymi i to, co trzeba policzyć przed zapisaniem w niej wiersza.
pub(in crate::sql) struct Spot {
    pub t: Arc<Table>,
    pub checks: Checks,
    pub generated: Generated,
    /// Wyzwalacze `BEFORE ... FOR EACH ROW`: INSERT, UPDATE, DELETE; zewnętrzne `None` = jeszcze nieprzygotowane.
    before: [Option<Option<RowRunner>>; 3],
    arbiters: Option<Vec<Arbiter>>,
    /// Instrukcja zapisuje wprost do tej tabeli, więc jeśli to partycja, trzeba sprawdzić jej granice.
    direct: bool,
    /// Ostatni ukryty numer wiersza.
    last_id: Option<u64>,
}

pub(in crate::sql) struct Spots<'a> {
    top: &'a Arc<Table>,
    leaves: Option<&'a Leaves>,
    /// `leaves` to tabele rodziny.
    kin: Option<&'a Kin>,
    /// Kolumny zmieniane przez UPDATE.
    columns: &'a [usize],
    instead: bool,
    list: Vec<Option<Box<Spot>>>,
}

/// Stary i nowy wiersz tabeli, w której wiersz naprawdę leży.
pub(in crate::sql) type WholeRows = (Vec<Value>, Option<Vec<Value>>);

/// Zapisana zmiana jednego wiersza. Różne miejsca = wiersz przeszedł do innej partycji.
pub(in crate::sql) struct Change {
    pub from: usize,
    pub to: usize,
    pub old: Option<Vec<Value>>,
    pub new: Option<Vec<Value>>,
    /// Stary i nowy wiersz potomka ze wszystkimi kolumnami (tylko w tabeli z potomkami).
    pub whole: Option<Box<WholeRows>>,
}

impl Change {
    pub fn at(i: usize, old: Option<Vec<Value>>, new: Option<Vec<Value>>) -> Change {
        Change { from: i, to: i, old, new, whole: None }
    }
}

fn slot(event: Event) -> usize {
    match event {
        Event::Insert => 0,
        Event::Update => 1,
        _ => 2,
    }
}

/// Czy zapis przez tabelę partycjonowaną uruchomi w którejś partycji wyzwalacz `BEFORE ... FOR EACH ROW`?
fn fires_before(list: &[Arc<Table>]) -> bool {
    let row = |t: &Table, e| trigger::has_before_row(t, e);
    list.iter().any(|t| !t.triggers.is_empty() && [Event::Insert, Event::Update, Event::Delete].into_iter().any(|e| row(t, e)))
}

impl<'a> Spots<'a> {
    pub fn new(top: &'a Arc<Table>, columns: &'a [usize], instead: bool) -> Result<Spots<'a>> {
        let leaves = if top.has_leaves() { Some(top.loaded_leaves()?) } else { None };
        let kin = leaves.and_then(Leaves::family);
        let mut list = Vec::new();
        list.resize_with(leaves.map_or(1, |l| l.list.len()), || None);
        Ok(Spots { top, leaves, kin, columns, instead, list })
    }

    /// Tabele, do których trafiają wiersze, takie jak w katalogu.
    fn tables(&self) -> &'a [Arc<Table>] {
        match (self.kin, self.leaves) {
            (Some(kin), _) => &kin.own,
            (None, Some(l)) => &l.list,
            (None, None) => std::slice::from_ref(self.top),
        }
    }

    /// Pełny wiersz potomka z nowymi wartościami kolumn, które widzi instrukcja. Reszta pochodzi prosto z tabeli.
    fn whole(&self, w: &mut WriteView, i: usize, key: &[u8], op: &str) -> Result<Vec<Value>> {
        let t = self.table(i)?;
        let bytes = BTree::new(&mut *w, t.tree()).get(key)?.ok_or_else(|| already_modified(op))?;
        decode_row(t, key, &bytes)
    }

    fn put(&self, i: usize, whole: &[Value], mut seen: Vec<Value>) -> Vec<Value> {
        seen.truncate(self.top.width());
        let mut row = match self.kin.and_then(|kin| kin.map(i)) {
            None => seen,
            Some(map) => {
                let mut row = whole.to_vec();
                inherit::put(map, &mut row, seen);
                row
            }
        };
        if let Some(t) = self.tables().get(i) {
            for (c, col) in t.columns.iter().enumerate() {
                if col.is_virtual && c < row.len() {
                    row[c] = Value::Null;
                }
            }
        }
        row
    }

    /// Wiersz miejsca `i` w układzie tabeli rodzinnej.
    fn seen(&self, i: usize, row: &[Value]) -> Result<Vec<Value>> {
        let map = self.kin.and_then(|kin| kin.map(i));
        let mut out = match map {
            None => row.to_vec(),
            Some(map) => inherit::seen(map, row),
        };
        let t = self.table(i)?;
        if !t.virtuals.is_empty() {
            for (c, e) in t.virtuals.iter() {
                let target = match map {
                    None => (*c < out.len()).then_some(*c),
                    Some(m) => m.iter().position(|&col| col == *c),
                };
                if let Some(pos) = target {
                    out[pos] = eval(e, row, None)?.into_owned();
                }
            }
        }
        if self.top.oid_column {
            out.push(Value::Oid(t.oid));
        }
        Ok(out)
    }

    /// Kolumny zmieniane przez UPDATE, w numeracji miejsca `i`.
    fn columns_of(&self, i: usize) -> Result<Vec<usize>> {
        let Some(kin) = self.kin else { return Ok(self.columns.to_vec()) };
        let mut out = match kin.map(i) {
            None => self.columns.to_vec(),
            Some(map) => self.columns.iter().map(|&c| map[c]).collect(),
        };
        self.table(i)?.add_generated(&mut out);
        Ok(out)
    }

    /// Czy UPDATE musi iść wiersz po wierszu, bo między wierszami działają wyzwalacze?
    pub fn row_by_row(&self) -> bool {
        let computed = |t: &Arc<Table>| t.has_generated(); // potomek może mieć własne wyrażenie
        self.leaves.is_some() && (fires_before(self.tables()) || self.kin.is_some() && self.tables().iter().any(computed))
    }

    /// Czy wstawione wiersze trzeba zapamiętać do końca instrukcji ([`Spots::settle`])?
    pub fn has_effects(&self) -> bool {
        let needs = |t: &Table| t.checks_writes() || t.triggers.iter().any(|tr| !tr.disabled);
        needs(self.top) || self.tables().iter().any(|t| needs(t))
    }

    /// Czy wstawienie wiersza w miejscu `i` uruchomi coś przed zapisem ([`Spots::enter`])?
    pub fn has_triggers(&self, i: usize) -> Result<bool> {
        let t = self.table(i)?;
        Ok(self.instead || !t.triggers.is_empty() && trigger::has_before_row(t, Event::Insert))
    }

    fn table(&self, i: usize) -> Result<&'a Arc<Table>> {
        if self.leaves.is_none() { Ok(self.top) } else { self.tables().get(i).ok_or_else(|| Error::Corruption("row of a missing partition".into())) }
    }

    /// Miejsce o numerze `i`.
    pub fn at(&mut self, w: &mut WriteView, env: Env, i: usize) -> Result<&mut Spot> {
        let t = self.table(i)?;
        let place = &mut self.list[i];
        if place.is_none() {
            let (checks, generated) = (bind_checks(w, t, env)?, bind_generated(w, t, env)?);
            *place = Some(Box::new(Spot { t: t.clone(), checks, generated, before: [None, None, None], arbiters: None, direct: self.leaves.is_none(), last_id: None }));
        }
        Ok(place.as_mut().expect("miejsce wpisane wyżej"))
    }

    /// Miejsce dla nowego wiersza.
    pub fn route(&self, w: &mut WriteView, env: Env, row: &[Value]) -> Result<usize> {
        let Some(l) = self.leaves else { return Ok(0) };
        // partycja, która sama jest podzielona: wiersz spoza niej nie ma czego szukać na niższych poziomach
        routed(w, env, self.top, |cx| {
            partition::check_place(self.top, row, cx)?;
            l.route(self.top, row, cx)
        })
    }

    /// Miejsce i klucz przeczytanego wiersza.
    pub fn split<'k>(&self, key: &'k [u8]) -> Result<(usize, &'k [u8])> {
        if self.leaves.is_none() { Ok((0, key)) } else { split_key(key) }
    }

    /// Klucz, pod którym widzi ten wiersz cała instrukcja.
    pub fn whole_key(&self, i: usize, key: Vec<u8>) -> Vec<u8> {
        if self.leaves.is_none() { key } else { joined_key(i as u32, &key) }
    }

    /// Uruchamia wyzwalacze wierszowe `BEFORE` (albo `INSTEAD OF`). `None` = pomiń wiersz.
    pub fn fire(&mut self, w: &mut WriteView, env: Env, i: usize, event: Event, old: Option<&[Value]>, new: Option<Vec<Value>>) -> Result<Option<Vec<Value>>> {
        let t = self.table(i)?;
        if t.triggers.is_empty() {
            return Ok(Some(new.unwrap_or_default()));
        }
        let (instead, columns) = (self.instead, if event == Event::Update { self.columns_of(i)? } else { Vec::new() });
        let place = self.at(w, env, i)?;
        let runner = &mut place.before[slot(event)];
        if runner.is_none() {
            let timing = if instead { TriggerTiming::InsteadOf } else { TriggerTiming::Before };
            *runner = Some(RowRunner::prepare(w, env, t, timing, event, &columns)?);
        }
        match runner.as_ref().and_then(Option::as_ref) {
            Some(r) => r.fire(w, env, t, old, new),
            None => Ok(Some(new.unwrap_or_default())),
        }
    }

    /// Miejsce nowego wiersza i sam wiersz po wyzwalaczach `BEFORE INSERT`.
    pub fn enter(&mut self, w: &mut WriteView, env: Env, row: Vec<Value>) -> Result<Option<(usize, Vec<Value>)>> {
        if self.kin.is_some() {
            // nowy wiersz trafia zawsze do samej tabeli z polecenia
            let row = self.put(0, &[], row);
            return match self.fire(w, env, 0, Event::Insert, None, Some(row))? {
                Some(row) => Ok(Some((0, self.seen(0, &row)?))),
                None => Ok(None),
            };
        }
        let i = self.route(w, env, &row)?;
        let Some(row) = self.fire(w, env, i, Event::Insert, None, Some(row))? else { return Ok(None) };
        let t = self.table(i)?;
        if self.leaves.is_some() && !t.triggers.is_empty() && !routed(w, env, t, |cx| partition::fits(t, &row, cx))? {
            return Err(sql_err("0A000", "moving row to another partition during a BEFORE FOR EACH ROW trigger is not supported")
                .with_detail(format!("Before executing the triggers, the row was to be in partition \"{}.{}\".", t.schema, t.name)));
        }
        Ok(Some((i, row)))
    }

    /// Ograniczenia, które obsługuje `ON CONFLICT`, w miejscu `i`.
    pub(super) fn arbiters(&mut self, w: &mut WriteView, env: Env, i: usize, c: &BoundConflict) -> Result<&[Arbiter]> {
        let (top, parted) = (self.top, self.leaves.is_some());
        let place = self.at(w, env, i)?;
        if place.arbiters.is_none() {
            place.arbiters = Some(if !parted {
                c.arbiters.clone()
            } else if c.any {
                all_arbiters(&place.t)?
            } else {
                let own = |a: &Arbiter| {
                    let name = match a {
                        Arbiter::PrimaryKey => &top.pk_name,
                        Arbiter::Index(i) => &top.indexes[*i].name,
                    };
                    partition::matching_index(top, &place.t, name).map(|x| match x {
                        LeafIndex::Primary => Arbiter::PrimaryKey,
                        LeafIndex::Index(i) => Arbiter::Index(i),
                    })
                };
                c.arbiters.iter().filter_map(own).collect()
            });
        }
        Ok(place.arbiters.as_deref().unwrap_or_default())
    }

    /// Zapisuje nową wersję wiersza po kolei tak jak PostgreSQL: wyzwalacze, kolumny generowane, polityki, ograniczenia, a gdy wiersz
    /// należy już do innej partycji – usunięcie i wstawienie. `None` = wiersz pominął wyzwalacz; `new` = `None` w wyniku: wiersz zniknął,
    /// bo wyzwalacz `BEFORE INSERT` nie wpuścił go do nowej partycji.
    #[allow(clippy::too_many_arguments)]
    pub fn change(
        &mut self,
        w: &mut WriteView,
        env: Env,
        read: &mut Option<&mut dyn PageRead>,
        checks: &[policy::Check],
        key: &[u8],
        old: &[Value],
        proposed: Vec<Value>,
    ) -> Result<Option<Change>> {
        let (i, key) = self.split(key)?;
        if self.kin.is_some() {
            return self.change_kin(w, env, read, checks, (i, key), proposed);
        }
        let Some(mut new) = self.fire(w, env, i, Event::Update, Some(old), Some(proposed))? else { return Ok(None) };
        let top = self.top;
        let place = self.at(w, env, i)?;
        place.generated.fill(w, env, &mut new, None)?;
        enforce(w, read, env, top, checks, Subject::New, &new)?;
        if self.instead {
            return Ok(Some(Change::at(i, None, Some(new))));
        }
        let to = self.route(w, env, &new)?;
        if to == i {
            let place = self.at(w, env, i)?;
            let new_key = update_one_row(w, env, &place.t, &place.checks, key, old, &new)?;
            env.touch(&place.t, key);
            env.touch(&place.t, &new_key);
            return Ok(Some(Change::at(i, None, Some(new))));
        }
        if self.fire(w, env, i, Event::Delete, Some(old), None)?.is_none() {
            return Ok(None);
        }
        delete_one_row(w, env, self.table(i)?, key, old)?;
        let Some(mut new) = self.fire(w, env, to, Event::Insert, None, Some(new))? else {
            return Ok(Some(Change { from: i, to, old: None, new: None, whole: None }));
        };
        let place = self.at(w, env, to)?;
        place.generated.fill(w, env, &mut new, None)?;
        enforce(w, read, env, top, checks, Subject::New, &new)?;
        place.insert(w, env, &new, true)?;
        Ok(Some(Change { from: i, to, old: None, new: Some(new), whole: None }))
    }

    /// [`Spots::change`] w tabeli z potomkami.
    fn change_kin(
        &mut self,
        w: &mut WriteView,
        env: Env,
        read: &mut Option<&mut dyn PageRead>,
        checks: &[policy::Check],
        (i, key): (usize, &[u8]),
        proposed: Vec<Value>,
    ) -> Result<Option<Change>> {
        let old = self.whole(w, i, key, "updated")?;
        let new = self.put(i, &old, proposed);
        let Some(mut new) = self.fire(w, env, i, Event::Update, Some(&old), Some(new))? else { return Ok(None) };
        self.at(w, env, i)?.generated.fill(w, env, &mut new, None)?;
        let seen = self.seen(i, &new)?;
        enforce(w, read, env, self.top, checks, Subject::New, &seen)?;
        let place = self.at(w, env, i)?;
        let new_key = update_one_row(w, env, &place.t, &place.checks, key, &old, &new)?;
        env.touch(&place.t, key);
        env.touch(&place.t, &new_key);
        Ok(Some(Change { whole: Some(Box::new((old, Some(new)))), ..Change::at(i, None, Some(seen)) }))
    }

    /// Usuwa wiersz celu; `None`, gdy pominął go wyzwalacz. Stary wiersz wpisuje do wyniku wołający.
    pub fn delete(&mut self, w: &mut WriteView, env: Env, key: &[u8], old: &[Value]) -> Result<Option<Change>> {
        let (i, key) = self.split(key)?;
        if self.kin.is_some() {
            let old = self.whole(w, i, key, "deleted")?;
            if self.fire(w, env, i, Event::Delete, Some(&old), None)?.is_none() {
                return Ok(None);
            }
            delete_one_row(w, env, self.table(i)?, key, &old)?;
            return Ok(Some(Change { whole: Some(Box::new((old, None))), ..Change::at(i, None, None) }));
        }
        if self.fire(w, env, i, Event::Delete, Some(old), None)?.is_none() {
            return Ok(None);
        }
        if !self.instead {
            delete_one_row(w, env, self.table(i)?, key, old)?;
        }
        Ok(Some(Change::at(i, None, None)))
    }

    /// UPDATE tabeli partycjonowanej bez wyzwalaczy `BEFORE`, w trzech etapach: znikają wiersze, które zmieniają partycję, potem zmieniają
    /// się pozostałe, a na końcu wchodzą przeniesione. Dzięki temu wiersze jednej instrukcji nie zderzają się ze sobą, jak w [`update_rows`].
    pub fn update(&mut self, w: &mut WriteView, env: Env, rows: Vec<(Vec<u8>, Vec<Value>, Vec<Value>)>) -> Result<Vec<Change>> {
        if self.kin.is_some() {
            return self.update_kin(w, env, rows);
        }
        let mut places = Vec::with_capacity(rows.len());
        for (key, _, new) in &rows {
            places.push((split_key(key)?.0, self.route(w, env, new)?));
        }
        let rows: Vec<_> = rows.into_iter().map(|(mut key, old, new)| (key.split_off(size_of::<u32>()), old, new)).collect();
        for ((from, to), (key, old, _)) in places.iter().zip(&rows) {
            if from != to {
                delete_one_row(w, env, self.table(*from)?, key, old)?;
            }
        }
        for i in 0..self.list.len() {
            let here = || places.iter().zip(&rows).filter(move |(p, _)| **p == (i, i)).map(|(_, r)| r);
            if here().next().is_some() {
                let columns = self.columns;
                let place = self.at(w, env, i)?;
                rewrite_rows(w, env, &place.t, &place.checks, columns, here())?;
            }
        }
        for ((from, to), (_, _, new)) in places.iter().zip(&rows) {
            if from != to {
                self.at(w, env, *to)?.insert(w, env, new, false)?;
            }
        }
        Ok(places.into_iter().zip(rows).map(|((from, to), (_, old, new))| Change { from, to, old: Some(old), new: Some(new), whole: None }).collect())
    }

    /// [`Spots::update`] w tabeli z potomkami: każda tabela osobno, jak zwykły UPDATE.
    fn update_kin(&mut self, w: &mut WriteView, env: Env, rows: Vec<(Vec<u8>, Vec<Value>, Vec<Value>)>) -> Result<Vec<Change>> {
        let mut parts: Vec<Vec<_>> = Vec::new();
        parts.resize_with(self.list.len(), Vec::new);
        let mut seen = Vec::with_capacity(rows.len());
        for (key, old, new) in rows {
            let (i, key) = split_key(&key)?;
            let whole = self.whole(w, i, key, "updated")?;
            let row = self.put(i, &whole, new.clone());
            seen.push((i, old, new));
            parts[i].push((key.to_vec(), whole, row));
        }
        for (i, part) in parts.iter().enumerate().filter(|(_, p)| !p.is_empty()) {
            let columns = self.columns_of(i)?;
            let place = self.at(w, env, i)?;
            rewrite_rows(w, env, &place.t, &place.checks, &columns, part.iter())?;
        }
        let mut parts: Vec<_> = parts.into_iter().map(Vec::into_iter).collect();
        let whole = |(_, old, new)| Box::new((old, Some(new)));
        Ok(seen.into_iter().map(|(i, old, new)| Change { whole: parts[i].next().map(whole), ..Change::at(i, Some(old), Some(new)) }).collect())
    }

    /// Skutki zapisanych zmian: klucze obce, sprawdzenia odłożone do końca i wyzwalacze `AFTER`.
    pub fn settle(self, w: &mut WriteView, env: Env, changes: Vec<Change>, effects: &mut Effects) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        if self.kin.is_some() {
            return self.settle_kin(w, env, changes, effects);
        }
        let columns: Arc<[usize]> = Arc::from(self.columns);
        let events = [(Event::Insert, &[][..]), (Event::Update, &columns[..]), (Event::Delete, &[][..])];
        let after = |t: &Table| events.map(|(e, c)| trigger::has_after_row(t, e, c));
        // wiersze, o które pytają tabele przejściowe w wyzwalaczach samej tabeli partycjonowanej
        let watched = if self.leaves.is_some() { events.map(|(e, _)| trigger::has_transition_tables(self.top, e)) } else { [false; 3] };
        let mut fires = vec![[false; 3]; self.list.len()];
        for (i, fires) in fires.iter_mut().enumerate() {
            let here = |c: &&Change| c.from == i || c.to == i;
            if !changes.iter().any(|c| here(&c)) {
                continue;
            }
            let t = self.table(i)?;
            *fires = after(t);
            if t.checks_writes() {
                let written = changes.iter().filter(|c| c.to == i).filter_map(|c| {
                    let new = c.new.as_deref()?;
                    Some((c.old.as_deref().filter(|_| c.from == i), new))
                });
                effects.written(t, written);
            }
            let updated = changes.iter().filter(|c| c.from == i && c.to == i).filter_map(|c| Some((c.old.as_deref()?, Some(c.new.as_deref()?))));
            effects.removed(w, env, t, updated)?;
            let moved = changes.iter().filter(|c| c.from == i && c.to != i).filter_map(|c| Some((c.old.as_deref()?, Some(c.new.as_deref()?))));
            effects.moved(w, env, t, self.top, moved)?;
            let deleted = changes.iter().filter(|c| c.from == i && c.new.is_none()).filter_map(|c| Some((c.old.as_deref()?, None)));
            effects.removed(w, env, t, deleted)?;
        }
        if !fires.iter().flatten().chain(&watched).any(|&f| f) {
            return Ok(());
        }
        let none: Arc<[usize]> = Arc::default();
        for Change { from, to, old, new, .. } in changes {
            let event = match (&old, &new) {
                (None, _) => Event::Insert,
                (_, None) => Event::Delete,
                _ => Event::Update,
            };
            let columns = if event == Event::Update { &columns } else { &none };
            if watched[slot(event)] {
                effects.push_after_row(self.top.clone(), event, columns, old.clone(), new.clone());
            }
            if from == to || new.is_none() {
                if fires[from][slot(event)] {
                    effects.push_after_row(self.table(from)?.clone(), event, columns, old, new);
                }
                continue;
            }
            // przejście do innej partycji to dla wyzwalaczy wierszowych usunięcie i wstawienie, jak w PostgreSQL
            if fires[from][slot(Event::Delete)] {
                effects.push_after_row(self.table(from)?.clone(), Event::Delete, &none, old, None);
            }
            if fires[to][slot(Event::Insert)] {
                effects.push_after_row(self.table(to)?.clone(), Event::Insert, &none, None, new);
            }
        }
        Ok(())
    }

    /// [`Spots::settle`] w tabeli z potomkami.
    fn settle_kin(self, w: &mut WriteView, env: Env, changes: Vec<Change>, effects: &mut Effects) -> Result<()> {
        type Whole = (Event, Option<Vec<Value>>, Option<Vec<Value>>);
        let width = self.top.width();
        let whole: Vec<(usize, Whole)> = changes
            .into_iter()
            .map(|c| match c.whole.map(|b| *b) {
                Some((old, None)) => (c.from, (Event::Delete, Some(old), None)),
                Some((old, new)) => (c.from, (Event::Update, Some(old), new)),
                None => (c.from, (Event::Insert, None, c.new.map(|mut new| {
                    new.truncate(width);
                    new
                }))),
            })
            .collect();
        let events = [Event::Insert, Event::Update, Event::Delete];
        let watched = events.map(|e| trigger::has_transition_tables(self.top, e));
        let mut fires = vec![[false; 3]; self.list.len()];
        let mut columns: Vec<Arc<[usize]>> = vec![Arc::default(); self.list.len()];
        for i in 0..self.list.len() {
            let here = || whole.iter().filter(move |c| c.0 == i).map(|c| &c.1);
            if here().next().is_none() {
                continue;
            }
            let t = self.table(i)?;
            columns[i] = self.columns_of(i)?.into();
            fires[i] = events.map(|e| trigger::has_after_row(t, e, if e == Event::Update { &columns[i] } else { &[] }));
            if t.checks_writes() {
                effects.written(t, here().filter_map(|(_, old, new)| Some((old.as_deref(), new.as_deref()?))));
            }
            effects.removed(w, env, t, here().filter(|c| c.0 == Event::Update).filter_map(|(_, old, new)| Some((old.as_deref()?, Some(new.as_deref()?)))))?;
            effects.removed(w, env, t, here().filter(|c| c.0 == Event::Delete).filter_map(|(_, old, _)| Some((old.as_deref()?, None))))?;
        }
        let none: Arc<[usize]> = Arc::default();
        for (i, (event, old, new)) in whole {
            let columns = if event == Event::Update { &columns[i] } else { &none };
            // wiersze samej tabeli z polecenia trafiają do jej tabel przejściowych razem z wpisem niżej
            if i != 0 && watched[slot(event)] {
                let seen = |row: &Option<Vec<Value>>| row.as_ref().map(|r| self.kin.and_then(|kin| kin.map(i)).map_or_else(|| r.clone(), |m| inherit::seen(m, r)));
                effects.push_after_row(self.top.clone(), event, &none, seen(&old), seen(&new));
            }
            if fires[i][slot(event)] {
                effects.push_after_row(self.table(i)?.clone(), event, columns, old, new);
            }
        }
        Ok(())
    }
}

impl Spot {
    /// Klucz nowego wiersza. `renumber`: wyzwalacz albo funkcja mogły same wstawić wiersz do tej tabeli.
    pub fn new_key(&mut self, w: &mut WriteView, row: &[Value], renumber: bool) -> Result<Vec<u8>> {
        if !self.t.primary_key.is_empty() {
            return checked_key(&self.t, row);
        }
        let renumber = renumber || self.checks.calls || self.generated.calls || matches!(self.before[0], Some(Some(_)));
        let next = match self.last_id {
            Some(id) if !renumber => id + 1,
            last => next_row_id(&mut BTree::new(&mut *w, self.t.tree()))?.max(last.map_or(0, |id| id + 1)),
        };
        let next = rowlock::row_id(self.t.id, next);
        self.last_id = Some(next);
        Ok(next.to_be_bytes().to_vec())
    }

    /// Zapisuje nowy wiersz pod gotowym kluczem. `encoded` = bufor wspólny dla wierszy jednej instrukcji.
    pub fn put(&self, w: &mut WriteView, env: Env, key: &[u8], row: &[Value], encoded: &mut Vec<u8>) -> Result<()> {
        let t = &self.t;
        encoded.clear();
        encode_row_into(encoded, t, row);
        check_key(t, key)?;
        if !BTree::new(&mut *w, t.tree()).insert_new(key, encoded)? {
            return Err(duplicate(t, &t.pk_name, &t.primary_key, row));
        }
        hold_key(t, key)?;
        t.indexes.iter().try_for_each(|ix| add_index_entry(w, env, t, ix, key, row))?;
        env.touch(t, key);
        Ok(())
    }

    /// Ograniczenia nowego wiersza.
    pub fn check(&self, w: &mut WriteView, env: Env, row: &[Value]) -> Result<()> {
        check_row(w, env, &self.t, &self.checks, row)?;
        if self.direct { routed(w, env, &self.t, |cx| partition::check_place(&self.t, row, cx)) } else { Ok(()) }
    }

    /// Sprawdza ograniczenia i zapisuje wiersz.
    pub fn insert(&mut self, w: &mut WriteView, env: Env, row: &[Value], renumber: bool) -> Result<()> {
        self.check(w, env, row)?;
        let key = self.new_key(w, row, renumber)?;
        self.put(w, env, &key, row, &mut Vec::new())
    }
}
