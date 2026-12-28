//! Dziedziczenie tabel (0.15.0, 27c): `CREATE TABLE dziecko (...) INHERITS (rodzic)`.
//!
//! W odróżnieniu od partycji rodzic ma własne wiersze, a dziecko może mieć dodatkowe kolumny, inną ich kolejność i kilku rodziców. Opis
//! tabeli z katalogu dotyczy zawsze jej samej: tak widzą ją klucze obce, indeksy i cały DDL. Gdy instrukcja SQL wymienia tabelę bez `ONLY`,
//! dostaje zamiast niej **tabelę rodzinną** ([`Table::family`]): opis bez kluczy i indeksów, którego liśćmi ([`Leaves`]) są tabela
//! i wszyscy jej potomkowie. Odczyt i zapis idą więc tą samą drogą co przy partycjach.
//!
//! Instrukcja widzi wiersze w układzie rodzica. Do odczytu każdy potomek ma opis z kolumnami w tej kolejności, a jego własne stoją za nimi
//! ([`arranged`]); do zapisu – zwykły opis i spis, gdzie leżą w nim kolumny rodzica ([`Kin`]).

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use super::catalog::{CatalogCollations, Part, Table, load_one};
use super::expr::Lookup;
use super::partition::Leaves;
use super::types::Value;
use crate::error::{Error, Result};
use crate::pager::PageRead;

/// Tabele rodziny takie, jakie są w katalogu, i miejsca kolumn rodzica w każdej z nich.
#[derive(Debug, Clone)]
pub struct Kin {
    /// Pierwsza jest sama tabela z polecenia.
    pub own: Vec<Arc<Table>>,
    /// `None` = dokładnie te same kolumny.
    maps: Vec<Option<Arc<[usize]>>>,
    /// Opisy do siebie nie pasują: trwa zmiana kolumn całej rodziny. Zapytania można wtedy wiązać, ale nie wykonywać.
    pub torn: bool,
}

impl Kin {
    /// Gdzie w tabeli `i` leżą kolumny rodzica? `None` = na tych samych miejscach i nie ma żadnych innych.
    pub fn map(&self, i: usize) -> Option<&Arc<[usize]>> {
        self.maps.get(i).and_then(Option::as_ref)
    }
}

/// Wiersz potomka w układzie rodzica.
pub fn seen(map: &[usize], row: &[Value]) -> Vec<Value> {
    map.iter().map(|&c| row[c].clone()).collect()
}

/// Wpisuje do pełnego wiersza potomka wartości kolumn rodzica.
pub fn put(map: &[usize], row: &mut [Value], values: Vec<Value>) {
    for (&c, v) in map.iter().zip(values) {
        row[c] = v;
    }
}

fn broken(child: &str, parent: &str) -> Error {
    Error::Corruption(format!("table \"{child}\" does not inherit from \"{parent}\""))
}

/// Wszyscy potomkowie tabeli, każdy raz, bliżsi przed dalszymi.
pub fn descendants(pager: &mut dyn PageRead, t: &Table) -> Result<Vec<Table>> {
    let mut out = Vec::new();
    let mut known = HashSet::from([t.id]);
    let mut next: VecDeque<_> = t.children.iter().map(|c| (c.clone(), (t.schema.clone(), t.name.clone()))).collect();
    while let Some(((schema, name), parent)) = next.pop_front() {
        let child = load_one(&mut *pager, &schema, &name)?.filter(|c| c.parents.contains(&parent)).ok_or_else(|| broken(&name, &parent.1))?;
        if known.insert(child.id) {
            next.extend(child.children.iter().map(|c| (c.clone(), (schema.clone(), name.clone()))));
            out.push(child);
        }
    }
    Ok(out)
}

/// Tabela rodzinna; `t` musi mieć dzieci.
pub fn family(pager: &mut dyn PageRead, t: &Table) -> Result<Table> {
    let mut own = vec![Arc::new(t.clone())];
    let mut maps = vec![None];
    let mut list = vec![own[0].clone()];
    let mut torn = false;
    for child in descendants(&mut *pager, t)? {
        let place = |c: &super::catalog::Column| child.column(&c.name).filter(|&i| child.columns[i].ty == c.ty);
        let Some(map) = t.columns.iter().map(place).collect::<Option<Vec<usize>>>() else {
            torn = true;
            break;
        };
        let straight = map.iter().enumerate().all(|(i, &c)| i == c);
        let child = Arc::new(child);
        list.push(if straight {
            if child.virtuals.iter().any(|(c, _)| *c >= t.columns.len()) {
                let mut trimmed = (*child).clone();
                trimmed.virtuals = trimmed.virtuals.iter().filter(|(c, _)| *c < t.columns.len()).cloned().collect();
                Arc::new(trimmed)
            } else {
                child.clone()
            }
        } else {
            let lookup = CatalogCollations::with_schema(&mut *pager, &child.schema);
            Arc::new(arranged(&child, t.columns.len(), &map, &lookup)?)
        });
        maps.push(if straight && child.columns.len() == map.len() { None } else { Some(map.into()) });
        own.push(child);
    }
    let kin = Kin { own, maps, torn };
    let mut all = Table { leaves: Some(Arc::new(Leaves::kin(list, kin))), indexes: Vec::new(), ..t.clone() };
    all.clear_primary_key();
    all.layout();
    if all.has_virtual() {
        all = all.computing();
    }
    Ok(all)
}

/// Opis potomka do odczytu: najpierw kolumny rodzica w jego kolejności, potem pozostałe. Kolumny wirtualne liczy się z wyrażeń potomka.
fn arranged(child: &Table, top_width: usize, map: &[usize], lookup: &dyn Lookup) -> Result<Table> {
    let order: Vec<usize> = map.iter().copied().chain((0..child.columns.len()).filter(|c| !map.contains(c))).collect();
    let mut at = vec![0; order.len()];
    order.iter().enumerate().for_each(|(new, &old)| at[old] = new);
    let mut t = child.clone();
    t.columns = order.iter().map(|&c| child.columns[c].clone()).collect();
    t.primary_key.iter_mut().chain(&mut t.stored).for_each(|c| *c = at[*c]);
    t.shuffled = !t.stored.is_sorted();
    t.indexes.iter_mut().for_each(|ix| ix.renumber(|c| at[c]));
    // reszta opisu nie jest potrzebna do odczytu
    (t.checks, t.foreign, t.triggers) = Default::default();
    if t.indexes.iter().any(|ix| ix.parts.iter().any(|p| matches!(p, Part::Expr(_))) || ix.predicate.is_some()) {
        t.bind_indexes(Some(lookup))?;
    } else if t.has_virtual() {
        t.bind_virtuals(Some(lookup))?;
    }
    if !t.virtuals.is_empty() {
        t.virtuals = t.virtuals.iter().filter(|(c, _)| *c < top_width).cloned().collect();
    }
    Ok(t)
}

/// Zgodność opisu tabeli z jej rodzicami i dziećmi; sprawdzanie całego pliku. `find` daje opis innej tabeli.
pub fn check<'t>(t: &Table, find: &dyn Fn(&str, &str) -> Option<&'t Table>) -> std::result::Result<(), String> {
    let me = (t.schema.clone(), t.name.clone());
    for c in &t.children {
        if !find(&c.0, &c.1).is_some_and(|c| c.parents.contains(&me)) {
            return Err(format!("table \"{}\" does not inherit from \"{}\"", c.1, t.name));
        }
    }
    let mut parents = Vec::new();
    for p in &t.parents {
        let up = find(&p.0, &p.1).filter(|p| p.children.contains(&me)).ok_or_else(|| format!("table \"{}\" is not a parent of \"{}\"", p.1, t.name))?;
        parents.push(up);
        for c in &up.columns {
            let own = t.column(&c.name).map(|i| &t.columns[i]);
            if !own.is_some_and(|own| own.ty == c.ty && own.generated == c.generated && own.is_virtual == c.is_virtual && (own.not_null || !c.not_null || c.null_no_inherit)) {
                return Err(format!("column \"{}\" of table \"{}\" does not match its parent \"{}\"", c.name, t.name, up.name));
            }
        }
        if let Some(k) = up.checks.iter().find(|k| !k.no_inherit && !t.checks.iter().any(|x| x.name == k.name && x.origin != super::catalog::Origin::Own)) {
            return Err(format!("table \"{}\" is missing constraint \"{}\" of its parent \"{}\"", t.name, k.name, up.name));
        }
    }
    if let Some(c) = t.columns.iter().find(|c| c.inherited && !parents.iter().any(|p| p.column(&c.name).is_some())) {
        return Err(format!("column \"{}\" of table \"{}\" is inherited from no table", c.name, t.name));
    }
    Ok(())
}
