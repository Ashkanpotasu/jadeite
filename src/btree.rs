//! B+drzewo na stronach.
//!
//! Układ liścia:
//! ```text
//! 0  CRC32C | 4 typ=Leaf | 5 flagi | 6 liczba komórek u16 | 8 LSN u64 (zarezerwowane dla WAL)
//! 16 komórki: [len_klucza u16][len_wartości u16][klucz][wartość] ... (posortowane)
//! ```
//! Układ węzła wewnętrznego:
//! ```text
//! 0  CRC32C | 4 typ=Internal | 5 flagi | 6 liczba kluczy u16 | 8 LSN u64
//! 16 dziecko_0 u64
//! 24 komórki: [len_klucza u16][klucz][dziecko u64] ...
//! ```
//! Dziecko `i` zawiera klucze z przedziału `[klucz[i-1], klucz[i])`.
//!
//! Optymalizacje:
//! * **suffix truncation** – separator w rodzicu to najkrótszy prefiks, który rozdziela
//!   liście, więc węzły wewnętrzne mieszczą więcej kluczy, a drzewo jest płytsze;
//! * **podział 100/0 przy dopisywaniu na końcu** – przy kluczach rosnących (ID, czas)
//!   liście zostają pełne zamiast w połowie puste;
//! * puste strony po usunięciu danych wracają na listę wolnych i są używane ponownie.
//!
//! Liście nie mają wskaźników na sąsiadów; kursor używa stosu ścieżki. Ułatwia to
//! zwalnianie stron i przyszłe MVCC/copy-on-write.

use std::collections::HashSet;
use std::ops::Bound;

use crate::error::{Error, Result};
use crate::page::*;
use crate::pager::Pager;

/// Maksymalny rozmiar klucza w bajtach.
pub const MAX_KEY_SIZE: usize = 512;
/// Maksymalny łączny rozmiar klucza i wartości w bajtach
/// (większe wartości obsłużą strony przepełnienia w kolejnej fazie).
pub const MAX_ENTRY_SIZE: usize = 1000;

const LEAF_HDR: usize = 16;
const INT_HDR: usize = 24;

#[derive(Debug)]
enum Node {
    Leaf { keys: Vec<Vec<u8>>, vals: Vec<Vec<u8>> },
    Internal { keys: Vec<Vec<u8>>, children: Vec<PageId> },
}

fn leaf_cell(k: &[u8], v: &[u8]) -> usize {
    4 + k.len() + v.len()
}
fn int_cell(k: &[u8]) -> usize {
    2 + k.len() + 8
}

impl Node {
    fn size(&self) -> usize {
        match self {
            Node::Leaf { keys, vals } => {
                LEAF_HDR + keys.iter().zip(vals).map(|(k, v)| leaf_cell(k, v)).sum::<usize>()
            }
            Node::Internal { keys, .. } => {
                INT_HDR + keys.iter().map(|k| int_cell(k)).sum::<usize>()
            }
        }
    }

    fn encode(&self, buf: &mut PageBuf) {
        debug_assert!(self.size() <= PAGE_SIZE);
        buf.fill(0);
        match self {
            Node::Leaf { keys, vals } => {
                buf[OFF_TYPE] = PageType::Leaf as u8;
                put_u16(buf, 6, keys.len() as u16);
                let mut off = LEAF_HDR;
                for (k, v) in keys.iter().zip(vals) {
                    put_u16(buf, off, k.len() as u16);
                    put_u16(buf, off + 2, v.len() as u16);
                    off += 4;
                    buf[off..off + k.len()].copy_from_slice(k);
                    off += k.len();
                    buf[off..off + v.len()].copy_from_slice(v);
                    off += v.len();
                }
            }
            Node::Internal { keys, children } => {
                buf[OFF_TYPE] = PageType::Internal as u8;
                put_u16(buf, 6, keys.len() as u16);
                put_u64(buf, 16, children[0]);
                let mut off = INT_HDR;
                for (k, &c) in keys.iter().zip(&children[1..]) {
                    put_u16(buf, off, k.len() as u16);
                    off += 2;
                    buf[off..off + k.len()].copy_from_slice(k);
                    off += k.len();
                    put_u64(buf, off, c);
                    off += 8;
                }
            }
        }
    }

    /// Dekodowanie z pełną kontrolą granic: uszkodzona strona daje błąd, nigdy panikę.
    fn decode(buf: &PageBuf, id: PageId) -> Result<Node> {
        let corrupt = |what: &str| Error::Corruption(format!("page {id}: {what}"));
        let n = get_u16(buf, 6) as usize;
        match buf[OFF_TYPE] {
            t if t == PageType::Leaf as u8 => {
                let mut keys = Vec::with_capacity(n);
                let mut vals = Vec::with_capacity(n);
                let mut off = LEAF_HDR;
                for _ in 0..n {
                    if off + 4 > PAGE_SIZE {
                        return Err(corrupt("leaf cell header out of bounds"));
                    }
                    let kl = get_u16(buf, off) as usize;
                    let vl = get_u16(buf, off + 2) as usize;
                    off += 4;
                    if off + kl + vl > PAGE_SIZE {
                        return Err(corrupt("leaf cell out of bounds"));
                    }
                    keys.push(buf[off..off + kl].to_vec());
                    off += kl;
                    vals.push(buf[off..off + vl].to_vec());
                    off += vl;
                }
                Ok(Node::Leaf { keys, vals })
            }
            t if t == PageType::Internal as u8 => {
                let mut keys = Vec::with_capacity(n);
                let mut children = Vec::with_capacity(n + 1);
                children.push(get_u64(buf, 16));
                let mut off = INT_HDR;
                for _ in 0..n {
                    if off + 2 > PAGE_SIZE {
                        return Err(corrupt("internal cell header out of bounds"));
                    }
                    let kl = get_u16(buf, off) as usize;
                    off += 2;
                    if off + kl + 8 > PAGE_SIZE {
                        return Err(corrupt("internal cell out of bounds"));
                    }
                    keys.push(buf[off..off + kl].to_vec());
                    off += kl;
                    children.push(get_u64(buf, off));
                    off += 8;
                }
                Ok(Node::Internal { keys, children })
            }
            other => Err(corrupt(&format!("unexpected page type {other}"))),
        }
    }
}

/// Indeks dziecka, w którym może leżeć `key`.
fn child_index(keys: &[Vec<u8>], key: &[u8]) -> usize {
    keys.partition_point(|k| k.as_slice() <= key)
}

/// Najkrótszy klucz `s`, dla którego `left < s <= right`.
fn shortest_separator(left: &[u8], right: &[u8]) -> Vec<u8> {
    debug_assert!(left < right);
    let common = left.iter().zip(right).take_while(|(a, b)| a == b).count();
    right[..common + 1].to_vec()
}

/// Indeks podziału tak, żeby obie połowy miały podobną liczbę bajtów.
fn split_index(sizes: impl Iterator<Item = usize> + Clone) -> usize {
    let total: usize = sizes.clone().sum();
    let len = sizes.clone().count();
    let mut acc = 0;
    for (i, s) in sizes.enumerate() {
        acc += s;
        if acc * 2 >= total {
            return (i + 1).clamp(1, len - 1);
        }
    }
    len - 1
}

/// Znajduje dziecko węzła wewnętrznego bez alokacji. Zwraca (dziecko, indeks, liczba kluczy).
fn raw_child(buf: &PageBuf, id: PageId, key: &[u8]) -> Result<(PageId, usize, usize)> {
    let n = get_u16(buf, 6) as usize;
    let mut child = get_u64(buf, 16);
    let mut off = INT_HDR;
    for i in 0..n {
        if off + 2 > PAGE_SIZE {
            return Err(Error::Corruption(format!("page {id}: internal cell out of bounds")));
        }
        let kl = get_u16(buf, off) as usize;
        let kend = off + 2 + kl;
        if kend + 8 > PAGE_SIZE {
            return Err(Error::Corruption(format!("page {id}: internal cell out of bounds")));
        }
        if &buf[off + 2..kend] > key {
            return Ok((child, i, n));
        }
        child = get_u64(buf, kend);
        off = kend + 8;
    }
    Ok((child, n, n))
}

/// Wyszukuje klucz w liściu bez dekodowania całej strony.
fn raw_leaf_get(buf: &PageBuf, id: PageId, key: &[u8]) -> Result<Option<Vec<u8>>> {
    let n = get_u16(buf, 6) as usize;
    let mut off = LEAF_HDR;
    for _ in 0..n {
        if off + 4 > PAGE_SIZE {
            return Err(Error::Corruption(format!("page {id}: leaf cell out of bounds")));
        }
        let kl = get_u16(buf, off) as usize;
        let vl = get_u16(buf, off + 2) as usize;
        let kstart = off + 4;
        let vstart = kstart + kl;
        if vstart + vl > PAGE_SIZE {
            return Err(Error::Corruption(format!("page {id}: leaf cell out of bounds")));
        }
        match buf[kstart..vstart].cmp(key) {
            std::cmp::Ordering::Equal => return Ok(Some(buf[vstart..vstart + vl].to_vec())),
            std::cmp::Ordering::Greater => return Ok(None),
            std::cmp::Ordering::Less => off = vstart + vl,
        }
    }
    Ok(None)
}

/// Ścieżka (strona, indeks dziecka), id liścia, czy liść jest skrajnie prawy.
type Descent = (Vec<(PageId, usize)>, PageId, bool);

/// Statystyki zwracane przez sprawdzenie integralności.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TreeStats {
    /// Głębokość drzewa (0 = puste, 1 = sam liść).
    pub depth: usize,
    pub entries: u64,
    pub leaf_pages: u64,
    pub internal_pages: u64,
    pub free_pages: u64,
    /// Wszystkie strony pliku łącznie z nagłówkiem.
    pub total_pages: u64,
    /// Średnie wypełnienie liści (0.0–1.0).
    pub leaf_fill: f64,
}

pub(crate) struct BTree {
    pub(crate) pager: Pager,
}

impl BTree {
    pub fn new(pager: Pager) -> Self {
        BTree { pager }
    }

    fn load(&mut self, id: PageId) -> Result<Node> {
        let buf = self.pager.read(id)?;
        Node::decode(buf, id)
    }

    fn store(&mut self, id: PageId, node: &Node) -> Result<()> {
        let buf = self.pager.overwrite(id)?;
        node.encode(buf);
        Ok(())
    }

    fn root(&self) -> PageId {
        self.pager.header().root
    }

    /// Schodzi od korzenia do liścia bez dekodowania węzłów wewnętrznych (zero-copy).
    /// Zwraca ścieżkę `(strona, indeks_dziecka)`, id liścia i czy to skrajnie prawy liść.
    fn descend(&mut self, key: &[u8]) -> Result<Descent> {
        let mut path = Vec::with_capacity(8);
        let mut id = self.root();
        let mut rightmost = true;
        loop {
            let buf = self.pager.read(id)?;
            match buf[OFF_TYPE] {
                t if t == PageType::Internal as u8 => {
                    let (child, idx, n) = raw_child(buf, id, key)?;
                    rightmost &= idx == n;
                    path.push((id, idx));
                    id = child;
                }
                t if t == PageType::Leaf as u8 => return Ok((path, id, rightmost)),
                other => {
                    return Err(Error::Corruption(format!("page {id}: unexpected page type {other}")));
                }
            }
            if path.len() > 64 {
                return Err(Error::Corruption("tree too deep (cycle?)".into()));
            }
        }
    }

    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if self.root() == 0 {
            return Ok(None);
        }
        let (_, leaf, _) = self.descend(key)?;
        let buf = self.pager.read(leaf)?;
        raw_leaf_get(buf, leaf, key)
    }

    pub fn insert(&mut self, key: &[u8], val: &[u8]) -> Result<()> {
        if key.len() > MAX_KEY_SIZE {
            return Err(Error::KeyTooLarge { len: key.len(), max: MAX_KEY_SIZE });
        }
        if key.len() + val.len() > MAX_ENTRY_SIZE {
            return Err(Error::EntryTooLarge { len: key.len() + val.len(), max: MAX_ENTRY_SIZE });
        }
        if self.root() == 0 {
            let id = self.pager.allocate()?;
            self.store(id, &Node::Leaf { keys: vec![key.to_vec()], vals: vec![val.to_vec()] })?;
            self.pager.set_root(id);
            return Ok(());
        }

        let (mut path, leaf, rightmost) = self.descend(key)?;
        let Node::Leaf { mut keys, mut vals } = self.load(leaf)? else { unreachable!() };
        let mut appended = false;
        match keys.binary_search_by(|k| k.as_slice().cmp(key)) {
            Ok(i) => vals[i] = val.to_vec(),
            Err(i) => {
                appended = i == keys.len();
                keys.insert(i, key.to_vec());
                vals.insert(i, val.to_vec());
            }
        }
        let node = Node::Leaf { keys, vals };
        if node.size() <= PAGE_SIZE {
            return self.store(leaf, &node);
        }

        // Podział liścia.
        let Node::Leaf { mut keys, mut vals } = node else { unreachable!() };
        let mid = if rightmost && appended {
            keys.len() - 1 // dopisywanie rosnących kluczy: lewy liść zostaje pełny
        } else {
            split_index(keys.iter().zip(vals.iter()).map(|(k, v)| leaf_cell(k, v)))
        };
        let rkeys = keys.split_off(mid);
        let rvals = vals.split_off(mid);
        let mut sep = shortest_separator(keys.last().unwrap(), &rkeys[0]);
        let mut right = self.pager.allocate()?;
        self.store(right, &Node::Leaf { keys: rkeys, vals: rvals })?;
        self.store(leaf, &Node::Leaf { keys, vals })?;
        let mut left = leaf;

        // Propagacja separatora w górę ścieżki.
        while let Some((parent, idx)) = path.pop() {
            let Node::Internal { mut keys, mut children } = self.load(parent)? else {
                return Err(Error::Corruption(format!("page {parent}: expected internal node")));
            };
            keys.insert(idx, sep);
            children.insert(idx + 1, right);
            let node = Node::Internal { keys, children };
            if node.size() <= PAGE_SIZE {
                return self.store(parent, &node);
            }
            let Node::Internal { mut keys, mut children } = node else { unreachable!() };
            let mid = split_index(keys.iter().map(|k| int_cell(k))).clamp(1, keys.len() - 2);
            let rkeys = keys.split_off(mid + 1);
            sep = keys.pop().unwrap();
            let rchildren = children.split_off(mid + 1);
            right = self.pager.allocate()?;
            self.store(right, &Node::Internal { keys: rkeys, children: rchildren })?;
            self.store(parent, &Node::Internal { keys, children })?;
            left = parent;
        }

        // Podzielił się korzeń: drzewo rośnie o poziom.
        let new_root = self.pager.allocate()?;
        self.store(new_root, &Node::Internal { keys: vec![sep], children: vec![left, right] })?;
        self.pager.set_root(new_root);
        Ok(())
    }

    pub fn delete(&mut self, key: &[u8]) -> Result<bool> {
        if self.root() == 0 {
            return Ok(false);
        }
        let (mut path, leaf, _) = self.descend(key)?;
        let Node::Leaf { mut keys, mut vals } = self.load(leaf)? else { unreachable!() };
        let Ok(i) = keys.binary_search_by(|k| k.as_slice().cmp(key)) else {
            return Ok(false);
        };
        keys.remove(i);
        vals.remove(i);
        if !keys.is_empty() {
            self.store(leaf, &Node::Leaf { keys, vals })?;
            return Ok(true);
        }

        // Liść pusty: zwalniamy go i usuwamy z rodziców (rekurencyjnie, jeśli też opustoszeją).
        self.pager.free(leaf)?;
        loop {
            let Some((parent, idx)) = path.pop() else {
                self.pager.set_root(0); // usunięto ostatni wpis
                return Ok(true);
            };
            let Node::Internal { mut keys, mut children } = self.load(parent)? else {
                return Err(Error::Corruption(format!("page {parent}: expected internal node")));
            };
            children.remove(idx);
            if !keys.is_empty() {
                keys.remove(idx.saturating_sub(1));
            }
            if children.is_empty() {
                self.pager.free(parent)?;
                continue;
            }
            self.store(parent, &Node::Internal { keys, children })?;
            break;
        }

        // Korzeń z jednym dzieckiem jest zbędny – drzewo robi się płytsze.
        loop {
            let root = self.root();
            match self.load(root)? {
                Node::Internal { children, .. } if children.len() == 1 => {
                    self.pager.free(root)?;
                    self.pager.set_root(children[0]);
                }
                _ => break,
            }
        }
        Ok(true)
    }

    pub fn range(&mut self, start: Bound<&[u8]>, end: Bound<&[u8]>) -> Iter<'_> {
        Iter {
            tree: self,
            start: start.map(|s| s.to_vec()),
            end: end.map(|e| e.to_vec()),
            stack: Vec::new(),
            keys: Vec::new(),
            vals: Vec::new(),
            pos: 0,
            started: false,
            done: false,
        }
    }

    /// Pełne sprawdzenie struktury: kolejność kluczy, granice separatorów, równa głębokość
    /// liści, brak cykli, oraz to, że każda strona jest albo w drzewie, albo na liście wolnych.
    pub fn check(&mut self) -> Result<TreeStats> {
        let mut stats = TreeStats::default();
        let mut seen = HashSet::new();
        let mut leaf_depth = None;
        let mut leaf_bytes = 0u64;
        let root = self.root();
        if root != 0 {
            self.check_node(root, None, None, 1, &mut leaf_depth, &mut stats, &mut seen, &mut leaf_bytes)?;
        }
        stats.depth = leaf_depth.unwrap_or(0);
        for id in self.pager.freelist_pages()? {
            if !seen.insert(id) {
                return Err(Error::Corruption(format!("page {id} is both in use and free")));
            }
            stats.free_pages += 1;
        }
        stats.total_pages = self.pager.header().page_count;
        if seen.len() as u64 != stats.total_pages - 1 {
            return Err(Error::Corruption(format!(
                "{} pages leaked (neither in tree nor free)",
                stats.total_pages - 1 - seen.len() as u64
            )));
        }
        if stats.leaf_pages > 0 {
            stats.leaf_fill = leaf_bytes as f64 / (stats.leaf_pages as f64 * PAGE_SIZE as f64);
        }
        Ok(stats)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_node(
        &mut self,
        id: PageId,
        lo: Option<&[u8]>,
        hi: Option<&[u8]>,
        depth: usize,
        leaf_depth: &mut Option<usize>,
        stats: &mut TreeStats,
        seen: &mut HashSet<PageId>,
        leaf_bytes: &mut u64,
    ) -> Result<()> {
        let corrupt = |what: String| Error::Corruption(format!("page {id}: {what}"));
        if !seen.insert(id) {
            return Err(corrupt("referenced more than once".into()));
        }
        let node = self.load(id)?;
        let keys = match &node {
            Node::Leaf { keys, .. } | Node::Internal { keys, .. } => keys,
        };
        if keys.windows(2).any(|w| w[0] >= w[1]) {
            return Err(corrupt("keys not strictly sorted".into()));
        }
        if let (Some(lo), Some(first)) = (lo, keys.first())
            && first.as_slice() < lo
        {
            return Err(corrupt("key below parent separator".into()));
        }
        if let (Some(hi), Some(last)) = (hi, keys.last())
            && last.as_slice() >= hi
        {
            return Err(corrupt("key above parent separator".into()));
        }
        let size = node.size();
        match node {
            Node::Leaf { keys, .. } => {
                if keys.is_empty() {
                    return Err(corrupt("empty leaf".into()));
                }
                match *leaf_depth {
                    None => *leaf_depth = Some(depth),
                    Some(d) if d != depth => return Err(corrupt("leaves at different depths".into())),
                    _ => {}
                }
                stats.leaf_pages += 1;
                stats.entries += keys.len() as u64;
                *leaf_bytes += size as u64;
            }
            Node::Internal { keys, children } => {
                stats.internal_pages += 1;
                for (i, &child) in children.iter().enumerate() {
                    let clo = if i == 0 { lo } else { Some(keys[i - 1].as_slice()) };
                    let chi = if i == keys.len() { hi } else { Some(keys[i].as_slice()) };
                    self.check_node(child, clo, chi, depth + 1, leaf_depth, stats, seen, leaf_bytes)?;
                }
            }
        }
        Ok(())
    }
}

/// Iterator po zakresie kluczy, w kolejności rosnącej.
pub struct Iter<'a> {
    tree: &'a mut BTree,
    start: Bound<Vec<u8>>,
    end: Bound<Vec<u8>>,
    /// Ścieżka od korzenia: (dzieci węzła, indeks bieżącego dziecka).
    stack: Vec<(Vec<PageId>, usize)>,
    keys: Vec<Vec<u8>>,
    vals: Vec<Vec<u8>>,
    pos: usize,
    started: bool,
    done: bool,
}

impl Iter<'_> {
    pub(crate) fn set_end(&mut self, end: Bound<Vec<u8>>) {
        self.end = end;
    }

    fn seek(&mut self) -> Result<()> {
        let mut id = self.tree.root();
        if id == 0 {
            self.done = true;
            return Ok(());
        }
        loop {
            match self.tree.load(id)? {
                Node::Internal { keys, children } => {
                    let idx = match &self.start {
                        Bound::Unbounded => 0,
                        Bound::Included(s) | Bound::Excluded(s) => child_index(&keys, s),
                    };
                    id = children[idx];
                    self.stack.push((children, idx));
                }
                Node::Leaf { keys, vals } => {
                    self.pos = match &self.start {
                        Bound::Unbounded => 0,
                        Bound::Included(s) => keys.partition_point(|k| k < s),
                        Bound::Excluded(s) => keys.partition_point(|k| k <= s),
                    };
                    self.keys = keys;
                    self.vals = vals;
                    return Ok(());
                }
            }
        }
    }

    /// Przechodzi do następnego liścia. `false` = koniec drzewa.
    fn next_leaf(&mut self) -> Result<bool> {
        let mut id = loop {
            let Some((children, idx)) = self.stack.last_mut() else { return Ok(false) };
            if *idx + 1 < children.len() {
                *idx += 1;
                break children[*idx];
            }
            self.stack.pop();
        };
        loop {
            match self.tree.load(id)? {
                Node::Internal { children, .. } => {
                    id = children[0];
                    self.stack.push((children, 0));
                }
                Node::Leaf { keys, vals } => {
                    self.keys = keys;
                    self.vals = vals;
                    self.pos = 0;
                    return Ok(true);
                }
            }
        }
    }
}

impl Iterator for Iter<'_> {
    type Item = Result<(Vec<u8>, Vec<u8>)>;

    fn next(&mut self) -> Option<Self::Item> {
        if !self.started {
            self.started = true;
            if let Err(e) = self.seek() {
                self.done = true;
                return Some(Err(e));
            }
        }
        loop {
            if self.done {
                return None;
            }
            if self.pos < self.keys.len() {
                let k = &self.keys[self.pos];
                let past_end = match &self.end {
                    Bound::Unbounded => false,
                    Bound::Included(e) => k > e,
                    Bound::Excluded(e) => k >= e,
                };
                if past_end {
                    self.done = true;
                    return None;
                }
                let item = (
                    std::mem::take(&mut self.keys[self.pos]),
                    std::mem::take(&mut self.vals[self.pos]),
                );
                self.pos += 1;
                return Some(Ok(item));
            }
            match self.next_leaf() {
                Ok(true) => continue,
                Ok(false) => self.done = true,
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
            }
        }
    }
}

/// Górna granica (wyłączna) dla wszystkich kluczy zaczynających się od `prefix`.
pub(crate) fn prefix_end(prefix: &[u8]) -> Bound<Vec<u8>> {
    let mut v = prefix.to_vec();
    while let Some(last) = v.last_mut() {
        if *last == 0xFF {
            v.pop();
        } else {
            *last += 1;
            return Bound::Excluded(v);
        }
    }
    Bound::Unbounded
}
