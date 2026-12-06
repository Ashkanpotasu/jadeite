//! B+drzewo na stronach.
//!
//! Węzły to **strony slotowe** (slotted pages). Na początku strony, za nagłówkiem, leży
//! tablica slotów: 2-bajtowe offsety komórek, posortowane wg kluczy. Same komórki leżą
//! na końcu strony i rosną „w dół”, ku tablicy slotów. Dzięki temu:
//! * do i-tego klucza skaczemy od razu, więc szukamy **binarnie** (O(log n) porównań),
//! * wstawienie nie przesuwa komórek, tylko kilka slotów (zmiana w miejscu, bez dekodowania).
//!
//! ```text
//! wspólny nagłówek węzła:
//! 0  CRC32C | 4 typ | 5 flagi | 6 liczba komórek u16 | 8 LSN u64 (zarezerwowane dla WAL)
//! 16 początek obszaru komórek u16 | 18 bajty w dziurach u16 | 20..24 zarezerwowane
//!
//! liść:     24 sloty u16 ...        komórka: [len_klucza u16][len_wartości u16][klucz][wartość]
//! wewnętrzny: 24 dziecko_0 u64 | 32 sloty u16 ...  komórka: [len_klucza u16][dziecko u64][klucz]
//!
//! [nagłówek][slot0 slot1 ...]  ->  wolne  <-  [... komórka1][komórka0]
//!                            ^ koniec slotów  ^ początek obszaru komórek
//! ```
//! Dziecko `i` węzła wewnętrznego zawiera klucze z przedziału `[klucz[i-1], klucz[i])`.
//!
//! Usunięcie lub skrócenie komórki zostawia dziurę (licznik „bajty w dziurach”). Gdy brakuje
//! ciągłego miejsca, a z dziurami by się zmieściło, strona jest przebudowywana (kompaktowana).
//! Bajty usuniętych komórek są zerowane – usunięte dane nie zostają w pliku.
//!
//! Inne optymalizacje:
//! * **suffix truncation** – separator w rodzicu to najkrótszy prefiks, który rozdziela
//!   liście, więc węzły wewnętrzne mieszczą więcej kluczy, a drzewo jest płytsze;
//! * **podział 100/0 przy dopisywaniu na końcu** – przy kluczach rosnących (ID, czas)
//!   liście zostają pełne zamiast w połowie puste;
//! * puste strony po usunięciu danych wracają na listę wolnych i są używane ponownie.
//!
//! Liście nie mają wskaźników na sąsiadów; kursor używa stosu ścieżki. Ułatwia to
//! zwalnianie stron i przyszłe MVCC/copy-on-write.

use std::cmp::Ordering;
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

const OFF_NCELLS: usize = 6;
const OFF_CONTENT: usize = 16;
const OFF_FRAG: usize = 18;
const OFF_CHILD0: usize = 24;
const LEAF_HDR: usize = 24;
const INT_HDR: usize = 32;
/// Rozmiar jednego slotu (offset komórki u16).
const SLOT: usize = 2;
const LEAF_CELL_HDR: usize = 4;
const INT_CELL_HDR: usize = 10;

#[derive(Debug)]
enum Node {
    Leaf { keys: Vec<Vec<u8>>, vals: Vec<Vec<u8>> },
    Internal { keys: Vec<Vec<u8>>, children: Vec<PageId> },
}

/// Miejsce zajmowane przez wpis liścia: slot + komórka.
fn leaf_cell(k: &[u8], v: &[u8]) -> usize {
    SLOT + LEAF_CELL_HDR + k.len() + v.len()
}
/// Miejsce zajmowane przez wpis węzła wewnętrznego: slot + komórka.
fn int_cell(k: &[u8]) -> usize {
    SLOT + INT_CELL_HDR + k.len()
}

fn corrupt(id: PageId, what: &str) -> Error {
    Error::Corruption(format!("page {id}: {what}"))
}

/// Sprawdzony nagłówek strony węzła.
#[derive(Debug, Clone, Copy)]
struct Layout {
    /// Rozmiar nagłówka = początek tablicy slotów.
    hdr: usize,
    /// Liczba komórek (slotów).
    n: usize,
    /// Początek obszaru komórek.
    content: usize,
    /// Bajty w dziurach po usuniętych komórkach.
    frag: usize,
}

impl Layout {
    /// Odczytuje i sprawdza nagłówek. Po sukcesie wszystkie sloty `0..n` leżą w stronie.
    fn read(buf: &PageBuf, id: PageId, hdr: usize) -> Result<Layout> {
        let n = get_u16(buf, OFF_NCELLS) as usize;
        let content = get_u16(buf, OFF_CONTENT) as usize;
        let frag = get_u16(buf, OFF_FRAG) as usize;
        if hdr + n * SLOT > content || content > PAGE_SIZE {
            return Err(corrupt(id, "slot array overlaps cell area"));
        }
        if frag > PAGE_SIZE - content {
            return Err(corrupt(id, "fragmented bytes exceed cell area"));
        }
        Ok(Layout { hdr, n, content, frag })
    }

    fn slot_off(&self, i: usize) -> usize {
        self.hdr + i * SLOT
    }

    /// Ciągłe wolne miejsce między tablicą slotów a komórkami.
    fn gap(&self) -> usize {
        self.content - self.slot_off(self.n)
    }

    /// Offset i-tej komórki, sprawdzony względem obszaru komórek.
    fn cell_off(&self, buf: &PageBuf, id: PageId, i: usize, cell_hdr: usize) -> Result<usize> {
        debug_assert!(i < self.n);
        let off = get_u16(buf, self.slot_off(i)) as usize;
        if off < self.content || off + cell_hdr > PAGE_SIZE {
            return Err(corrupt(id, "cell offset out of bounds"));
        }
        Ok(off)
    }
}

/// i-ta komórka liścia: (offset, klucz, wartość).
fn leaf_cell_at<'a>(buf: &'a PageBuf, id: PageId, l: &Layout, i: usize) -> Result<(usize, &'a [u8], &'a [u8])> {
    let off = l.cell_off(buf, id, i, LEAF_CELL_HDR)?;
    let kl = get_u16(buf, off) as usize;
    let vl = get_u16(buf, off + 2) as usize;
    let ks = off + LEAF_CELL_HDR;
    let vs = ks + kl;
    if vs + vl > PAGE_SIZE {
        return Err(corrupt(id, "leaf cell out of bounds"));
    }
    Ok((off, &buf[ks..vs], &buf[vs..vs + vl]))
}

/// i-ta komórka węzła wewnętrznego: (offset, klucz, dziecko).
fn int_cell_at<'a>(buf: &'a PageBuf, id: PageId, l: &Layout, i: usize) -> Result<(usize, &'a [u8], PageId)> {
    let off = l.cell_off(buf, id, i, INT_CELL_HDR)?;
    let kl = get_u16(buf, off) as usize;
    let child = get_u64(buf, off + 2);
    let ks = off + INT_CELL_HDR;
    if ks + kl > PAGE_SIZE {
        return Err(corrupt(id, "internal cell out of bounds"));
    }
    Ok((off, &buf[ks..ks + kl], child))
}

fn write_leaf_cell(buf: &mut PageBuf, off: usize, k: &[u8], v: &[u8]) {
    put_u16(buf, off, k.len() as u16);
    put_u16(buf, off + 2, v.len() as u16);
    let ks = off + LEAF_CELL_HDR;
    buf[ks..ks + k.len()].copy_from_slice(k);
    buf[ks + k.len()..ks + k.len() + v.len()].copy_from_slice(v);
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

    /// Koduje węzeł w zwartej postaci (bez dziur): komórki dosunięte do końca strony,
    /// ułożone rosnąco wg kluczy (skan czyta pamięć sekwencyjnie, do przodu).
    fn encode(&self, buf: &mut PageBuf) {
        debug_assert!(self.size() <= PAGE_SIZE);
        buf.fill(0);
        let mut content = PAGE_SIZE;
        let n = match self {
            Node::Leaf { keys, vals } => {
                buf[OFF_TYPE] = PageType::Leaf as u8;
                content -= keys.iter().zip(vals).map(|(k, v)| LEAF_CELL_HDR + k.len() + v.len()).sum::<usize>();
                let mut off = content;
                for (i, (k, v)) in keys.iter().zip(vals).enumerate() {
                    write_leaf_cell(buf, off, k, v);
                    put_u16(buf, LEAF_HDR + i * SLOT, off as u16);
                    off += LEAF_CELL_HDR + k.len() + v.len();
                }
                keys.len()
            }
            Node::Internal { keys, children } => {
                buf[OFF_TYPE] = PageType::Internal as u8;
                put_u64(buf, OFF_CHILD0, children[0]);
                content -= keys.iter().map(|k| INT_CELL_HDR + k.len()).sum::<usize>();
                let mut off = content;
                for (i, (k, &c)) in keys.iter().zip(&children[1..]).enumerate() {
                    put_u16(buf, off, k.len() as u16);
                    put_u64(buf, off + 2, c);
                    let ks = off + INT_CELL_HDR;
                    buf[ks..ks + k.len()].copy_from_slice(k);
                    put_u16(buf, INT_HDR + i * SLOT, off as u16);
                    off = ks + k.len();
                }
                keys.len()
            }
        };
        put_u16(buf, OFF_NCELLS, n as u16);
        put_u16(buf, OFF_CONTENT, content as u16);
    }

    /// Dekodowanie z pełną kontrolą granic: uszkodzona strona daje błąd, nigdy panikę.
    fn decode(buf: &PageBuf, id: PageId) -> Result<Node> {
        match buf[OFF_TYPE] {
            t if t == PageType::Leaf as u8 => {
                let l = Layout::read(buf, id, LEAF_HDR)?;
                let mut keys = Vec::with_capacity(l.n);
                let mut vals = Vec::with_capacity(l.n);
                for i in 0..l.n {
                    let (_, k, v) = leaf_cell_at(buf, id, &l, i)?;
                    keys.push(k.to_vec());
                    vals.push(v.to_vec());
                }
                Ok(Node::Leaf { keys, vals })
            }
            t if t == PageType::Internal as u8 => {
                let l = Layout::read(buf, id, INT_HDR)?;
                let mut keys = Vec::with_capacity(l.n);
                let mut children = Vec::with_capacity(l.n + 1);
                children.push(get_u64(buf, OFF_CHILD0));
                for i in 0..l.n {
                    let (_, k, c) = int_cell_at(buf, id, &l, i)?;
                    keys.push(k.to_vec());
                    children.push(c);
                }
                Ok(Node::Internal { keys, children })
            }
            other => Err(corrupt(id, &format!("unexpected page type {other}"))),
        }
    }
}

/// Sprawdza rozmieszczenie komórek: wszystkie w obszarze komórek, bez nakładania się,
/// a zajęte bajty + dziury = cały obszar komórek.
fn check_layout(buf: &PageBuf, id: PageId) -> Result<()> {
    let leaf = match buf[OFF_TYPE] {
        t if t == PageType::Leaf as u8 => true,
        t if t == PageType::Internal as u8 => false,
        other => return Err(corrupt(id, &format!("unexpected page type {other}"))),
    };
    let l = Layout::read(buf, id, if leaf { LEAF_HDR } else { INT_HDR })?;
    let mut cells = Vec::with_capacity(l.n);
    for i in 0..l.n {
        cells.push(if leaf {
            let (off, k, v) = leaf_cell_at(buf, id, &l, i)?;
            (off, LEAF_CELL_HDR + k.len() + v.len())
        } else {
            let (off, k, _) = int_cell_at(buf, id, &l, i)?;
            (off, INT_CELL_HDR + k.len())
        });
    }
    cells.sort_unstable();
    let mut end = l.content;
    let mut used = 0;
    for (off, len) in cells {
        if off < end {
            return Err(corrupt(id, "overlapping cells"));
        }
        end = off + len;
        used += len;
    }
    if used + l.frag != PAGE_SIZE - l.content {
        return Err(corrupt(id, "free space accounting mismatch"));
    }
    Ok(())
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

/// Znajduje dziecko węzła wewnętrznego wyszukiwaniem binarnym, bez alokacji.
/// Zwraca (dziecko, indeks dziecka, liczba kluczy).
fn raw_child(buf: &PageBuf, id: PageId, key: &[u8]) -> Result<(PageId, usize, usize)> {
    let l = Layout::read(buf, id, INT_HDR)?;
    // pierwszy klucz > key (odpowiednik partition_point(k <= key))
    let (mut lo, mut hi) = (0, l.n);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let (_, k, _) = int_cell_at(buf, id, &l, mid)?;
        if k <= key {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let child = if lo == 0 { get_u64(buf, OFF_CHILD0) } else { int_cell_at(buf, id, &l, lo - 1)?.2 };
    Ok((child, lo, l.n))
}

/// Wyszukiwanie binarne w liściu: `Ok(i)` – klucz jest w komórce `i`,
/// `Err(i)` – klucza nie ma, a `i` to miejsce, w które należy go wstawić.
fn leaf_search(buf: &PageBuf, id: PageId, l: &Layout, key: &[u8]) -> Result<std::result::Result<usize, usize>> {
    let (mut lo, mut hi) = (0, l.n);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let (_, k, _) = leaf_cell_at(buf, id, l, mid)?;
        match k.cmp(key) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Ok(Ok(mid)),
        }
    }
    Ok(Err(lo))
}

/// Wyszukuje klucz w liściu bez dekodowania całej strony.
fn raw_leaf_get(buf: &PageBuf, id: PageId, key: &[u8]) -> Result<Option<Vec<u8>>> {
    let l = Layout::read(buf, id, LEAF_HDR)?;
    match leaf_search(buf, id, &l, key)? {
        Ok(i) => Ok(Some(leaf_cell_at(buf, id, &l, i)?.2.to_vec())),
        Err(_) => Ok(None),
    }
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

    /// Wstawia lub nadpisuje wpis bez przebudowy strony: nowa komórka trafia do wolnego
    /// miejsca, a sloty za nią przesuwają się o jeden. Zwraca `false`, gdy brakuje ciągłego
    /// miejsca – wtedy wołający przebudowuje stronę (kompaktuje albo dzieli).
    fn leaf_insert_in_place(&mut self, leaf: PageId, key: &[u8], val: &[u8]) -> Result<bool> {
        let buf = self.pager.read(leaf)?;
        let l = Layout::read(buf, leaf, LEAF_HDR)?;
        let cell = LEAF_CELL_HDR + key.len() + val.len();
        match leaf_search(buf, leaf, &l, key)? {
            Ok(i) => {
                let (off, _, old) = leaf_cell_at(buf, leaf, &l, i)?;
                let old_len = old.len();
                if old_len == val.len() {
                    // ta sama długość: nadpisujemy wartość w miejscu
                    let vs = off + LEAF_CELL_HDR + key.len();
                    self.pager.write(leaf)?[vs..vs + old_len].copy_from_slice(val);
                    return Ok(true);
                }
                if l.gap() < cell {
                    return Ok(false);
                }
                let old_cell = LEAF_CELL_HDR + key.len() + old_len;
                let new = l.content - cell;
                let buf = self.pager.write(leaf)?;
                buf[off..off + old_cell].fill(0); // stara wartość nie zostaje w pliku
                write_leaf_cell(buf, new, key, val);
                put_u16(buf, l.slot_off(i), new as u16);
                put_u16(buf, OFF_CONTENT, new as u16);
                put_u16(buf, OFF_FRAG, (l.frag + old_cell) as u16);
                Ok(true)
            }
            Err(i) => {
                if l.gap() < cell + SLOT {
                    return Ok(false);
                }
                let new = l.content - cell;
                let buf = self.pager.write(leaf)?;
                write_leaf_cell(buf, new, key, val);
                let (s, e) = (l.slot_off(i), l.slot_off(l.n));
                buf.copy_within(s..e, s + SLOT);
                put_u16(buf, s, new as u16);
                put_u16(buf, OFF_NCELLS, (l.n + 1) as u16);
                put_u16(buf, OFF_CONTENT, new as u16);
                Ok(true)
            }
        }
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
        if self.leaf_insert_in_place(leaf, key, val)? {
            return Ok(());
        }

        // Brak ciągłego miejsca: przebudowa strony (kompaktowanie dziur) albo podział.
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
        let buf = self.pager.read(leaf)?;
        let l = Layout::read(buf, leaf, LEAF_HDR)?;
        let Ok(i) = leaf_search(buf, leaf, &l, key)? else {
            return Ok(false);
        };
        if l.n > 1 {
            // Usunięcie w miejscu: zerujemy komórkę i zsuwamy sloty.
            let (off, k, v) = leaf_cell_at(buf, leaf, &l, i)?;
            let size = LEAF_CELL_HDR + k.len() + v.len();
            let buf = self.pager.write(leaf)?;
            buf[off..off + size].fill(0);
            let (s, e) = (l.slot_off(i), l.slot_off(l.n));
            buf.copy_within(s + SLOT..e, s);
            buf[e - SLOT..e].fill(0);
            put_u16(buf, OFF_NCELLS, (l.n - 1) as u16);
            if off == l.content {
                put_u16(buf, OFF_CONTENT, (off + size) as u16); // komórka na brzegu: bez dziury
            } else {
                put_u16(buf, OFF_FRAG, (l.frag + size) as u16);
            }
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
        check_layout(self.pager.read(id)?, id)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministyczny generator (xorshift64*).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545F4914F6CDD1D)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn sample_leaf() -> Node {
        let keys = (0u16..40).map(|i| format!("key-{i:04}").into_bytes()).collect();
        let vals = (0u16..40).map(|i| vec![i as u8; (i % 7) as usize * 9]).collect();
        Node::Leaf { keys, vals }
    }

    fn sample_internal() -> Node {
        let keys = (0u16..40).map(|i| format!("sep-{i:04}").into_bytes()).collect();
        let children = (1u64..=41).collect();
        Node::Internal { keys, children }
    }

    #[test]
    fn encode_decode_roundtrip_and_search() {
        let mut buf = [0u8; PAGE_SIZE];
        sample_leaf().encode(&mut buf);
        check_layout(&buf, 1).unwrap();
        let Node::Leaf { keys, vals } = Node::decode(&buf, 1).unwrap() else { panic!() };
        for (k, v) in keys.iter().zip(&vals) {
            assert_eq!(raw_leaf_get(&buf, 1, k).unwrap().as_ref(), Some(v));
        }
        assert_eq!(raw_leaf_get(&buf, 1, b"key-0005x").unwrap(), None);
        assert_eq!(raw_leaf_get(&buf, 1, b"").unwrap(), None);
        assert_eq!(raw_leaf_get(&buf, 1, b"zzz").unwrap(), None);

        sample_internal().encode(&mut buf);
        check_layout(&buf, 1).unwrap();
        let Node::Internal { keys, children } = Node::decode(&buf, 1).unwrap() else { panic!() };
        for probe in [&b""[..], b"sep-0000", b"sep-0000a", b"sep-0017", b"sep-0039", b"zzz"] {
            let idx = child_index(&keys, probe);
            assert_eq!(raw_child(&buf, 1, probe).unwrap(), (children[idx], idx, keys.len()));
        }
    }

    /// Uszkodzone strony (losowe bajty w nagłówku, slotach i komórkach) muszą dawać
    /// `Error::Corruption` albo poprawny wynik – nigdy panikę ani odczyt poza stroną.
    #[test]
    fn corrupted_nodes_never_panic() {
        let mut rng = Rng(0xDEADBEEF);
        let mut valid = [[0u8; PAGE_SIZE]; 2];
        sample_leaf().encode(&mut valid[0]);
        sample_internal().encode(&mut valid[1]);
        for round in 0..20_000 {
            let mut buf = valid[round % 2];
            for _ in 0..1 + rng.below(6) {
                // psujemy głównie początek strony (nagłówek + sloty), czasem dowolne miejsce
                let pos = if rng.below(4) == 0 { rng.below(PAGE_SIZE as u64) } else { rng.below(120) };
                buf[pos as usize] = rng.next() as u8;
            }
            let _ = Node::decode(&buf, 7);
            let _ = check_layout(&buf, 7);
            let _ = raw_leaf_get(&buf, 7, b"key-0012");
            let _ = raw_child(&buf, 7, b"sep-0012");
        }
    }
}
