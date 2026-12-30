//! Zdrowe liście, do których nie ma już drogi, bo uszkodzony jest węzeł drzewa nad nimi.
//!
//! Bez tego jedna zepsuta strona (np. korzeń) kosztowałaby całą tabelę. Zwolnione strony są zerowane, więc zdrowy liść, do którego
//! nie prowadzi żadne przejrzane drzewo, należy do jednego z drzew **otwartych**, czyli takich, które straciły węzeł. Liść trafia do
//! tabeli, gdy każdy jego wpis jest jej poprawnym wierszem i gdy żadna inna otwarta tabela nie pasuje tak samo dobrze: lepiej
//! zgłosić, że czegoś nie umiemy przypisać, niż włożyć wiersze do złej tabeli.

use std::collections::HashSet;
use std::ops::Bound;

use super::super::catalog::{Index, Table};
use super::super::{codec, hnsw};
use crate::Db;
use crate::btree::{self, BTree, Iter, Source};
use crate::error::Result;
use crate::interrupt;
use crate::page::{PAGE_SIZE, PageId};
use crate::recover::{KvTree, Recovered, SourceImage};
use crate::sql::types::Value;

type Entries = Vec<(Vec<u8>, Vec<u8>)>;

/// Co wiadomo o drzewach źródła po ich przejściu.
#[derive(Default)]
pub(super) struct Trees {
    /// Strony, do których prowadzi jakieś drzewo.
    pub owned: HashSet<PageId>,
    /// Tabele, które straciły węzeł (nazwy schematu i tabeli).
    pub open: HashSet<(String, String)>,
    /// To samo dla jakiegoś indeksu.
    pub open_index: bool,
    /// W pliku może być tabela, o której nie wiemy.
    pub unknown_tables: bool,
}

impl Trees {
    /// Zaznacza strony indeksu, żeby nikt nie wziął ich za wiersze.
    pub fn index(&mut self, source: &mut SourceImage, ix: &Index) {
        if ix.root == 0 {
            return;
        }
        let mut root = ix.root;
        if ix.hnsw.is_some() {
            self.owned.insert(root);
            let mut buf = Box::new([0u8; PAGE_SIZE]);
            match source.read_page(root, &mut buf).ok().and_then(|()| hnsw::map_in_meta(&buf)) {
                Some(map) => root = map,
                None => {
                    self.open_index = true;
                    return;
                }
            }
        }
        let walk = btree::walk_tolerant(root, &mut |id, dst| source.read_page(id, dst), &mut |_, _| {}, &mut self.owned);
        self.open_index |= walk.lost_subtree;
    }
}

/// Przegląda cały plik i oddaje osierocone liście ich tabelom albo drzewu klucz–wartość. `fits` = czy wiersz należy do tej partycji.
pub(super) fn salvage(
    source: &mut SourceImage,
    target: &Db,
    tables: &[Table],
    trees: &Trees,
    kv: &KvTree,
    fits: &dyn Fn(&Table, &[Value]) -> bool,
    stats: &mut Recovered,
) -> Result<()> {
    let open: Vec<&Table> = tables.iter().filter(|t| trees.open.contains(&(t.schema.clone(), t.name.clone()))).collect();
    if open.is_empty() && !kv.open {
        return Ok(());
    }
    // wpis klucz–wartość to dowolne bajty, więc niczego nie da się sprawdzić: liść jest z tego drzewa tylko, gdy nie może być z innego
    let sure_kv = kv.open && !trees.unknown_tables && !trees.open_index;
    let mut rows = vec![0u64; open.len()];
    let (mut kv_entries, mut left) = (0u64, 0u64);
    let mut buf = Box::new([0u8; PAGE_SIZE]);
    let mut pages = source.scan_page_ids();
    let mut unclear = Vec::new();
    let mut progress = false;
    let mut at = 0;
    loop {
        let Some(&id) = pages.get(at) else {
            // strona pasowała do kilku tabel, ale część z nich mogła już dostać swoje wiersze i odpaść
            if !progress || unclear.is_empty() {
                break;
            }
            (pages, progress, at) = (std::mem::take(&mut unclear), false, 0);
            continue;
        };
        at += 1;
        interrupt::check()?;
        if trees.owned.contains(&id) || kv.visited.contains(&id) || source.try_read_for_scan(id, &mut buf).is_err() {
            continue;
        }
        if !btree::leaf_keys_match(&buf, id, |_| true) {
            continue; // nie liść albo pusty
        }
        let (mut entries, mut skipped) = (Entries::new(), 0);
        if btree::extract_leaf_entries(&buf, id, &mut |page, dst| source.read_page(page, dst), &mut entries, &mut skipped).is_err() || entries.is_empty() {
            continue;
        }
        let mut owner = None;
        let mut candidates = 0;
        for (i, t) in open.iter().enumerate() {
            if is_leaf_of(target, t, &entries, fits)? {
                owner = Some(i);
                candidates += 1;
            }
        }
        match owner {
            Some(i) if candidates == 1 => {
                let mut w = target.pager.begin()?;
                let mut tree = BTree::new(&mut w, open[i].tree());
                for (k, v) in &entries {
                    if tree.insert_new(k, v)? {
                        rows[i] += 1;
                    } else {
                        skipped += 1;
                    }
                }
                w.commit()?;
                progress = true;
                stats.rows_skipped += skipped;
            }
            None if sure_kv => {
                let mut tx = target.begin()?;
                for (k, v) in &entries {
                    tx.put(k, v)?;
                }
                tx.commit()?;
                kv_entries += entries.len() as u64;
                stats.kv_skipped += skipped;
            }
            Some(_) => unclear.push(id),
            None => left += 1,
        }
    }
    left += unclear.len() as u64;
    for (t, n) in open.iter().zip(&rows).filter(|(_, n)| **n > 0) {
        stats.warn(format!("table \"{}.{}\": recovered {n} more row(s) from pages below a damaged tree node", t.schema, t.name));
    }
    if kv_entries > 0 {
        stats.warn(format!("recovered {kv_entries} key-value entries from pages below a damaged tree node"));
    }
    if left > 0 {
        stats.warn(format!("{left} intact page(s) with data could not be assigned to any table"));
    }
    stats.rows += rows.iter().sum::<u64>();
    stats.kv_entries += kv_entries;
    Ok(())
}

/// Czy każdy wpis liścia jest poprawnym wierszem tej tabeli, a jego klucze leżą w przerwie między kluczami już odzyskanymi (liście
/// jednego drzewa nigdy na siebie nie zachodzą).
fn is_leaf_of(target: &Db, t: &Table, entries: &Entries, fits: &dyn Fn(&Table, &[Value]) -> bool) -> Result<bool> {
    for (k, v) in entries {
        let Ok(row) = codec::decode_row(t, k, v) else { return Ok(false) };
        let sound = t.columns.iter().zip(&row).all(|(c, val)| if c.is_virtual { val.is_null() } else { !(c.not_null && val.is_null()) });
        if !sound || (!t.above.is_empty() && !fits(t, &row)) {
            return Ok(false);
        }
    }
    let (Some((first, _)), Some((last, _))) = (entries.first(), entries.last()) else { return Ok(false) };
    let snap = target.pager.snapshot();
    let mut view = snap.view();
    let inside = Iter::new(Source::Borrowed(&mut view), t.tree(), Bound::Included(first.as_slice()), Bound::Included(last.as_slice())).next();
    Ok(inside.transpose()?.is_none())
}
