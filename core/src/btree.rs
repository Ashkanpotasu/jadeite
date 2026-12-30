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
//!           duża wartość (overflow): [len_klucza u16][0x8000|12][klucz][długość u32][pierwsza strona u64]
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
//! Wartość, która z kluczem przekracza [`INLINE_LIMIT`] bajtów, trafia do łańcucha stron
//! przepełnienia (moduł `overflow`), a liść trzyma tylko odwołanie do niego. Najwyższy bit
//! pola „długość wartości” oznacza takie odwołanie.
//!
//! Duża wartość jest najpierw kompresowana (moduł `compress`, bit `0x4000` w polu długości).
//! Jeśli po kompresji zmieści się w liściu, zostaje tam: `[długość po rozpakowaniu u32][dane]`.
//! W przeciwnym razie łańcuch przepełnienia trzyma skompresowane dane, a odwołanie ma 16 B:
//! `[długość w łańcuchu u32][pierwsza strona u64][długość po rozpakowaniu u32]`.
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

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Bound;

use crate::compress;
use crate::error::{Error, Result};
use crate::overflow;
use crate::page::*;
use crate::pager::{Header, POS_UNKNOWN, PageRead, PageWrite, Snapshot, View, freelist_pages};

/// Maximum key length in bytes.
pub const MAX_KEY_SIZE: usize = 512;
/// Maximum value length in bytes (1 GiB). Values are held in memory as `Vec<u8>`.
pub const MAX_VALUE_SIZE: usize = 1 << 30;
/// Wpis (klucz + wartość) do tej wielkości leży w całości w liściu; większy dostaje
/// strony przepełnienia. Gwarantuje co najmniej 4 wpisy na liść.
const INLINE_LIMIT: usize = 1000;
/// Bit w polu „długość wartości” oznaczający odwołanie do stron przepełnienia.
const OVERFLOW_FLAG: u16 = 0x8000;
/// Rozmiar odwołania w komórce: długość u32 + pierwsza strona u64.
const OVERFLOW_REF: usize = 12;
/// Bit w polu „długość wartości”: wartość jest skompresowana.
const PACKED_FLAG: u16 = 0x4000;
/// Odwołanie do skompresowanego łańcucha: jak wyżej + długość po rozpakowaniu u32.
const PACKED_REF: usize = 16;
/// Pole długości bez flag.
const LEN_MASK: u16 = 0x3FFF;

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
/// Głębokość, której poprawne drzewo nigdy nie osiągnie (ochrona przed cyklem).
const MAX_DEPTH: usize = 64;

#[derive(Debug)]
enum Node {
    Leaf { keys: Vec<Vec<u8>>, vals: Vec<Payload> },
    Internal { keys: Vec<Vec<u8>>, children: Vec<PageId> },
}

/// Wartość tak, jak leży w liściu: albo cała, albo odwołanie do łańcucha przepełnienia
/// (jak kwit z szatni: liść trzyma numerek, płaszcz wisi gdzie indziej).
///
/// `V` to sposób trzymania bajtów: domyślnie własny `Vec<u8>`, a przy wstawianiu
/// pożyczony `&[u8]` od wołającego – dzięki temu `put` nie kopiuje wartości na stertę.
#[derive(Debug, Clone, PartialEq)]
enum Payload<V = Vec<u8>> {
    Inline(V),
    /// Skompresowana w liściu: `[długość po rozpakowaniu u32][dane]`.
    Packed(V),
    /// `raw` = długość po rozpakowaniu, 0 = łańcuch nieskompresowany.
    Overflow { len: u32, first: PageId, raw: u32 },
}

impl Payload<Cow<'_, [u8]>> {
    /// Kopia z własnymi bajtami (potrzebna, gdy liść trzeba zdekodować i przebudować).
    fn into_owned_payload(self) -> Payload {
        match self {
            Payload::Inline(v) => Payload::Inline(v.into_owned()),
            Payload::Packed(v) => Payload::Packed(v.into_owned()),
            Payload::Overflow { len, first, raw } => Payload::Overflow { len, first, raw },
        }
    }
}

impl<V: AsRef<[u8]>> Payload<V> {
    /// Bajty zajmowane w komórce liścia.
    fn local_len(&self) -> usize {
        match self {
            Payload::Inline(v) | Payload::Packed(v) => v.as_ref().len(),
            Payload::Overflow { raw: 0, .. } => OVERFLOW_REF,
            Payload::Overflow { .. } => PACKED_REF,
        }
    }

    /// Wartość pola „długość wartości” w komórce.
    fn len_field(&self) -> u16 {
        match self {
            Payload::Inline(v) => v.as_ref().len() as u16,
            Payload::Packed(v) => PACKED_FLAG | v.as_ref().len() as u16,
            Payload::Overflow { raw: 0, .. } => OVERFLOW_FLAG | OVERFLOW_REF as u16,
            Payload::Overflow { .. } => OVERFLOW_FLAG | PACKED_FLAG | PACKED_REF as u16,
        }
    }

    /// Zapisuje lokalną część wartości (`dst` ma długość `local_len()`).
    fn write_local(&self, dst: &mut [u8]) {
        match self {
            Payload::Inline(v) | Payload::Packed(v) => dst.copy_from_slice(v.as_ref()),
            Payload::Overflow { len, first, raw } => {
                put_u32(dst, 0, *len);
                put_u64(dst, 4, *first);
                if *raw != 0 {
                    put_u32(dst, 12, *raw);
                }
            }
        }
    }
}

/// Miejsce zajmowane przez wpis liścia: slot + komórka.
fn leaf_cell(k: &[u8], v: &Payload) -> usize {
    SLOT + LEAF_CELL_HDR + k.len() + v.local_len()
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

/// Komórka liścia odczytana ze strony (bez kopiowania).
struct LeafCell<'a> {
    off: usize,
    key: &'a [u8],
    /// Surowe pole „długość wartości” (z bitem przepełnienia).
    len_field: u16,
    /// Lokalna część wartości: cała wartość albo odwołanie do łańcucha.
    local: &'a [u8],
}

impl LeafCell<'_> {
    /// Rozmiar komórki (bez slotu).
    fn size(&self) -> usize {
        LEAF_CELL_HDR + self.key.len() + self.local.len()
    }

    fn payload(&self) -> Payload {
        match (self.len_field & OVERFLOW_FLAG != 0, self.len_field & PACKED_FLAG != 0) {
            (true, packed) => {
                let raw = if packed { get_u32(self.local, 12) } else { 0 };
                Payload::Overflow { len: get_u32(self.local, 0), first: get_u64(self.local, 4), raw }
            }
            (false, true) => Payload::Packed(self.local.to_vec()),
            (false, false) => Payload::Inline(self.local.to_vec()),
        }
    }
}

/// i-ta komórka liścia.
fn leaf_cell_at<'a>(buf: &'a PageBuf, id: PageId, l: &Layout, i: usize) -> Result<LeafCell<'a>> {
    let off = l.cell_off(buf, id, i, LEAF_CELL_HDR)?;
    let kl = get_u16(buf, off) as usize;
    let len_field = get_u16(buf, off + 2);
    let vl = (len_field & LEN_MASK) as usize;
    let well_formed = match (len_field & OVERFLOW_FLAG != 0, len_field & PACKED_FLAG != 0) {
        (true, false) => vl == OVERFLOW_REF,
        // długość po rozpakowaniu nie może być zerem: 0 znaczy „bez kompresji”
        (true, true) => vl == PACKED_REF,
        (false, true) => vl > 4,
        (false, false) => true,
    };
    if !well_formed {
        return Err(corrupt(id, "malformed value reference"));
    }
    let ks = off + LEAF_CELL_HDR;
    let vs = ks + kl;
    if vs + vl > PAGE_SIZE {
        return Err(corrupt(id, "leaf cell out of bounds"));
    }
    Ok(LeafCell { off, key: &buf[ks..vs], len_field, local: &buf[vs..vs + vl] })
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

fn write_leaf_cell<V: AsRef<[u8]>>(buf: &mut PageBuf, off: usize, k: &[u8], v: &Payload<V>) {
    put_u16(buf, off, k.len() as u16);
    put_u16(buf, off + 2, v.len_field());
    let ks = off + LEAF_CELL_HDR;
    buf[ks..ks + k.len()].copy_from_slice(k);
    let vs = ks + k.len();
    v.write_local(&mut buf[vs..vs + v.local_len()]);
}

impl Node {
    fn empty_leaf() -> Node {
        Node::Leaf { keys: Vec::new(), vals: Vec::new() }
    }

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
                content -= keys.iter().zip(vals).map(|(k, v)| leaf_cell(k, v) - SLOT).sum::<usize>();
                let mut off = content;
                for (i, (k, v)) in keys.iter().zip(vals).enumerate() {
                    write_leaf_cell(buf, off, k, v);
                    put_u16(buf, LEAF_HDR + i * SLOT, off as u16);
                    off += leaf_cell(k, v) - SLOT;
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
                    let c = leaf_cell_at(buf, id, &l, i)?;
                    keys.push(c.key.to_vec());
                    vals.push(c.payload());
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
            let c = leaf_cell_at(buf, id, &l, i)?;
            (c.off, c.size())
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
#[cfg(test)]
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

/// Porównanie kluczy, które mają takie same pierwsze `from` bajtów; zwraca też długość całego wspólnego początku.
///
/// Wyszukiwanie binarne zna już wspólny początek szukanego klucza z oboma końcami zakresu. Klucze są posortowane, więc każdy
/// klucz pomiędzy nimi zgadza się co najmniej na krótszym z nich i nie trzeba tych bajtów czytać znowu.
#[inline]
fn compare_from(a: &[u8], b: &[u8], from: usize) -> (Ordering, usize) {
    let mut at = from;
    // po 8 bajtów naraz: klucze są krótkie, a wywołanie `memcmp` kosztuje więcej niż takie porównanie
    while let (Some(x), Some(y)) = (a.get(at..).and_then(<[u8]>::first_chunk), b.get(at..).and_then(<[u8]>::first_chunk)) {
        let (x, y) = (u64::from_be_bytes(*x), u64::from_be_bytes(*y));
        if x != y {
            return (x.cmp(&y), at + ((x ^ y).leading_zeros() / 8) as usize);
        }
        at += 8;
    }
    while let (Some(x), Some(y)) = (a.get(at), b.get(at)) {
        if x != y {
            return (x.cmp(y), at);
        }
        at += 1;
    }
    (a.len().cmp(&b.len()), at)
}

/// Ile razy wyszukiwanie zgaduje miejsce z proporcji, zanim przejdzie na dzielenie na pół ([`search_page`]).
const GUESSES: usize = 3;
/// Zgadywane są tylko klucze tej długości, czyli liczby całkowite, daty i czas w kluczu głównym. Przy tekstach i kluczach indeksów
/// (nierówny rozkład) strzały chybiały i zapis masowy z indeksami był o 16% wolniejszy.
const GUESS_KEY: usize = 8;
/// Przy mniejszej liczbie kluczy dzielenie na pół i tak robi tylko kilka kroków.
const GUESS_MIN: usize = 8;

/// Miejsce `key` wśród `n` posortowanych kluczy strony: `Ok(i)` – jest na pozycji `i`, `Err(i)` – należałoby go wstawić na `i`.
///
/// Każde sięgnięcie do komórki w innym miejscu strony to zwykle czekanie na pamięć, a nie samo porównanie. Dlatego dla liczb najpierw czytane
/// są oba końce (procesor pobiera je naraz), a potem miejsce jest zgadywane z proporcji, jak przy szukaniu w słowniku. Rosnące
/// numery trafiają od razu. Po [`GUESSES`] próbach zostaje dzielenie na pół, więc nierówno rozłożone klucze kosztują najwyżej kilka kroków więcej.
#[inline(always)]
fn search_page<'a>(n: usize, key: &[u8], at: impl Fn(usize) -> Result<&'a [u8]>) -> Result<std::result::Result<usize, usize>> {
    let (mut lo, mut hi) = (0, n);
    let (mut same_lo, mut same_hi) = (0, 0);
    if n >= GUESS_MIN && key.len() == GUESS_KEY {
        let (mut first, mut last) = (at(0)?, at(n - 1)?);
        match compare_from(first, key, 0) {
            (Ordering::Less, same) => (lo, same_lo) = (1, same),
            (Ordering::Equal, _) => return Ok(Ok(0)),
            (Ordering::Greater, _) => return Ok(Err(0)),
        }
        match compare_from(last, key, 0) {
            (Ordering::Greater, same) => (hi, same_hi) = (n - 1, same),
            (Ordering::Equal, _) => return Ok(Ok(n - 1)),
            (Ordering::Less, _) => return Ok(Err(n)),
        }
        for _ in 0..GUESSES {
            if lo >= hi {
                return Ok(Err(lo));
            }
            let same = same_lo.min(same_hi);
            let (a, b, k) = (number(first, same), number(last, same), number(key, same));
            // `first` jest na pozycji `lo - 1`, `last` na `hi`; na uszkodzonej stronie (klucze nie po kolei) proporcja jest bez sensu,
            // stąd `min` i `clamp`
            let part = (k.saturating_sub(a) as f64 / b.saturating_sub(a).max(1) as f64).min(1.0);
            let mid = (lo - 1 + (part * (hi + 1 - lo) as f64 + 0.5) as usize).clamp(lo, hi - 1);
            let found = at(mid)?;
            match compare_from(found, key, same) {
                (Ordering::Less, same) => (lo, same_lo, first) = (mid + 1, same, found),
                (Ordering::Greater, same) => (hi, same_hi, last) = (mid, same, found),
                (Ordering::Equal, _) => return Ok(Ok(mid)),
            }
        }
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match compare_from(at(mid)?, key, same_lo.min(same_hi)) {
            (Ordering::Less, same) => (lo, same_lo) = (mid + 1, same),
            (Ordering::Greater, same) => (hi, same_hi) = (mid, same),
            (Ordering::Equal, _) => return Ok(Ok(mid)),
        }
    }
    Ok(Err(lo))
}

/// 8 bajtów klucza od miejsca `from` jako liczba (brakujące = 0): zachowuje kolejność kluczy o takim samym początku.
#[inline]
fn number(key: &[u8], from: usize) -> u64 {
    let rest = key.get(from..).unwrap_or(&[]);
    match (rest.first_chunk(), key.last_chunk()) {
        (Some(b), _) => u64::from_be_bytes(*b),
        _ if rest.is_empty() => 0,
        // końcówka krótsza niż 8 bajtów: ostatnie 8 bajtów klucza bez tych sprzed `from` (kopiowanie do bufora było widoczne w profilu)
        (None, Some(b)) => u64::from_be_bytes(*b) << (8 * (8 - rest.len())),
        (None, None) => rest.iter().fold(0, |n, b| n << 8 | u64::from(*b)) << (8 * (8 - rest.len())),
    }
}

/// Znajduje dziecko węzła wewnętrznego, bez alokacji.
/// Zwraca (dziecko, indeks dziecka, liczba kluczy).
fn raw_child(buf: &PageBuf, id: PageId, key: &[u8]) -> Result<(PageId, usize, usize)> {
    let l = Layout::read(buf, id, INT_HDR)?;
    // pierwszy klucz > key (odpowiednik partition_point(k <= key))
    let at = match search_page(l.n, key, |i| Ok(int_cell_at(buf, id, &l, i)?.1))? {
        Ok(i) => i + 1,
        Err(i) => i,
    };
    let child = if at == 0 { get_u64(buf, OFF_CHILD0) } else { int_cell_at(buf, id, &l, at - 1)?.2 };
    Ok((child, at, l.n))
}

/// Jak [`leaf_search`], ale z pozycją zapamiętaną przy ostatnim odczycie: gdy komórka `hint`
/// nadal zawiera `key`, pełne wyszukiwanie jest zbędne (UPDATE/DELETE świeżo przeczytanego wiersza).
fn searched_pos(buf: &PageBuf, id: PageId, l: &Layout, key: &[u8], hint: u16) -> Result<std::result::Result<usize, usize>> {
    if hint != POS_UNKNOWN && (hint as usize) < l.n && leaf_cell_at(buf, id, l, hint as usize)?.key == key {
        return Ok(Ok(hint as usize));
    }
    leaf_search(buf, id, l, key)
}

/// Szukanie w liściu: `Ok(i)` – klucz jest w komórce `i`,
/// `Err(i)` – klucza nie ma, a `i` to miejsce, w które należy go wstawić.
fn leaf_search(buf: &PageBuf, id: PageId, l: &Layout, key: &[u8]) -> Result<std::result::Result<usize, usize>> {
    search_page(l.n, key, |i| Ok(leaf_cell_at(buf, id, l, i)?.key))
}

/// i-te dziecko węzła wewnętrznego (`0..=l.n`).
fn int_child_at(buf: &PageBuf, id: PageId, l: &Layout, i: usize) -> Result<PageId> {
    if i == 0 {
        Ok(get_u64(buf, OFF_CHILD0))
    } else if i <= l.n {
        Ok(int_cell_at(buf, id, l, i - 1)?.2)
    } else {
        Err(corrupt(id, "child index out of bounds"))
    }
}

/// Pierwszy indeks `0..=l.n`, dla którego `pred(klucz)` jest fałszywe (jak `slice::partition_point`).
fn leaf_partition_point(buf: &PageBuf, id: PageId, l: &Layout, mut pred: impl FnMut(&[u8]) -> bool) -> Result<usize> {
    let (mut lo, mut hi) = (0, l.n);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if pred(leaf_cell_at(buf, id, l, mid)?.key) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}

/// Wyszukuje klucz w liściu bez dekodowania całej strony.
fn raw_leaf_get(buf: &PageBuf, id: PageId, key: &[u8]) -> Result<Option<Payload>> {
    let l = Layout::read(buf, id, LEAF_HDR)?;
    match leaf_search(buf, id, &l, key)? {
        Ok(i) => Ok(Some(leaf_cell_at(buf, id, &l, i)?.payload())),
        Err(_) => Ok(None),
    }
}

/// Ścieżka (strona, indeks dziecka), id liścia, czy liść jest skrajnie prawy.
type Descent = (DescentPath, PageId, bool);

/// Ścieżka zejścia od korzenia: pierwsze 8 poziomów bez alokacji (drzewa rzadko są głębsze), reszta w `Vec`.
pub(crate) struct DescentPath {
    inline: [(PageId, usize); 8],
    len: usize,
    spill: Vec<(PageId, usize)>,
}

impl DescentPath {
    fn new() -> DescentPath {
        DescentPath { inline: [(0, 0); 8], len: 0, spill: Vec::new() }
    }

    fn push(&mut self, e: (PageId, usize)) {
        if self.len < self.inline.len() {
            self.inline[self.len] = e;
            self.len += 1;
        } else {
            self.spill.push(e);
        }
    }

    fn pop(&mut self) -> Option<(PageId, usize)> {
        if let Some(e) = self.spill.pop() {
            return Some(e);
        }
        if self.len > 0 {
            self.len -= 1;
            Some(self.inline[self.len])
        } else {
            None
        }
    }

    fn len(&self) -> usize {
        self.len + self.spill.len()
    }
}

/// Statistics returned by an integrity check.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TreeStats {
    /// Tree depth (`0` = empty, `1` = single leaf).
    pub depth: usize,
    /// Total number of key-value entries.
    pub entries: u64,
    /// Number of leaf pages.
    pub leaf_pages: u64,
    /// Number of internal pages.
    pub internal_pages: u64,
    /// Number of overflow pages storing large values.
    pub overflow_pages: u64,
    /// Number of pages on the freelist.
    pub free_pages: u64,
    /// Total page count in the file, including the header.
    pub total_pages: u64,
    /// Average leaf page fill factor (`0.0`–`1.0`).
    pub leaf_fill: f64,
}

/// B+drzewo nad widokiem stron `P`: snapshot czytelnika (`PageRead`) albo transakcja
/// pisarza (`PageWrite`). Ten sam kod działa na obu – jak klasa generyczna w Javie.
pub(crate) struct BTree<P> {
    pub(crate) pager: P,
    root: Root,
}

/// Które drzewo w pliku. W jednym pliku jest ich wiele: dane klucz–wartość, katalog SQL
/// i po jednym na tabelę.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Root {
    /// Drzewo `db.put`/`db.get`; numer korzenia w nagłówku pliku (zmienia się z podziałami).
    Kv,
    /// Katalog SQL; numer korzenia też w nagłówku.
    Catalog,
    /// Tabela: korzeń **zawsze na tej samej stronie**. Przy podziale korzenia jego treść
    /// przenosi się na nową stronę, a korzeń staje się węzłem nad nią. Dzięki temu katalog
    /// nie zmienia się przy wstawianiu wierszy. Puste drzewo = pusty liść.
    Fixed(PageId),
}

/// Zbiera wyniki sprawdzania wielu drzew w jednym pliku.
#[derive(Default)]
pub(crate) struct Checker {
    stats: TreeStats,
    seen: HashSet<PageId>,
    leaf_bytes: u64,
}

impl Checker {
    /// Strona należąca do struktury spoza B+drzew (np. indeks HNSW); każda może być użyta raz.
    pub fn mark(&mut self, id: PageId) -> Result<()> {
        if !self.seen.insert(id) {
            return Err(Error::Corruption(format!("page {id} referenced more than once")));
        }
        Ok(())
    }

    /// Strona łańcucha przepełnienia spoza B+drzew.
    pub fn mark_overflow(&mut self, id: PageId) -> Result<()> {
        self.mark(id)?;
        self.stats.overflow_pages += 1;
        Ok(())
    }

    /// Po sprawdzeniu wszystkich drzew: lista wolnych stron i szukanie stron „zgubionych”.
    pub fn finish<P: PageRead>(mut self, mut pager: P) -> Result<TreeStats> {
        let stats = &mut self.stats;
        for id in freelist_pages(&mut pager)? {
            if !self.seen.insert(id) {
                return Err(Error::Corruption(format!("page {id} is both in use and free")));
            }
            stats.free_pages += 1;
        }
        stats.total_pages = pager.header().page_count;
        if self.seen.len() as u64 != stats.total_pages - 1 {
            return Err(Error::Corruption(format!(
                "{} pages leaked (neither in tree nor free)",
                stats.total_pages - 1 - self.seen.len() as u64
            )));
        }
        if stats.leaf_pages > 0 {
            stats.leaf_fill = self.leaf_bytes as f64 / (stats.leaf_pages as f64 * PAGE_SIZE as f64);
        }
        Ok(self.stats)
    }
}

/// Strumieniowy czytnik wartości w B+drzewie: małe wartości leżą w pamięci, duże czytają
/// strony przepełnienia (i dekompresują bloki LZ4 po 256 KiB) bez ładowania całości naraz.
#[allow(dead_code)]
pub enum ValueReader<'a, P: PageRead + ?Sized> {
    Inline(std::io::Cursor<Vec<u8>>),
    Overflow(overflow::Reader<'a, P>),
    Compressed(compress::StreamDecoder<overflow::Reader<'a, P>>),
}

#[allow(dead_code)]
impl<P: PageRead + ?Sized> ValueReader<'_, P> {
    pub fn len(&self) -> usize {
        match self {
            ValueReader::Inline(c) => c.get_ref().len(),
            ValueReader::Overflow(r) => r.len(),
            ValueReader::Compressed(d) => d.len(),
        }
    }

    pub fn read_chunk(&mut self, dst: &mut [u8]) -> Result<usize> {
        match self {
            ValueReader::Inline(c) => Ok(std::io::Read::read(c, dst).unwrap_or(0)),
            ValueReader::Overflow(r) => r.read_chunk(dst),
            ValueReader::Compressed(d) => d.read_chunk(dst),
        }
    }
}

impl<P: PageRead + ?Sized> std::io::Read for ValueReader<'_, P> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.read_chunk(buf).map_err(|e| match e {
            Error::Io(io) => io,
            other => std::io::Error::other(other.to_string()),
        })
    }
}

impl<P: PageRead> BTree<P> {
    pub fn new(pager: P, root: Root) -> Self {
        BTree { pager, root }
    }

    fn load(&mut self, id: PageId) -> Result<Node> {
        let buf = self.pager.read(id)?;
        Node::decode(buf, id)
    }

    pub fn root(&self) -> PageId {
        match self.root {
            Root::Kv => self.pager.header().root,
            Root::Catalog => self.pager.header().catalog_root,
            Root::Fixed(id) => id,
        }
    }

    fn is_fixed_root(&self, id: PageId) -> bool {
        self.root == Root::Fixed(id)
    }

    /// Największy klucz w drzewie.
    pub fn last_key(&mut self) -> Result<Option<Vec<u8>>> {
        let mut id = self.root();
        if id == 0 {
            return Ok(None);
        }
        for _ in 0..=MAX_DEPTH {
            let buf = self.pager.read(id)?;
            match buf[OFF_TYPE] {
                t if t == PageType::Internal as u8 => {
                    let l = Layout::read(buf, id, INT_HDR)?;
                    id = int_child_at(buf, id, &l, l.n)?;
                }
                t if t == PageType::Leaf as u8 => {
                    let l = Layout::read(buf, id, LEAF_HDR)?;
                    return Ok(if l.n == 0 { None } else { Some(leaf_cell_at(buf, id, &l, l.n - 1)?.key.to_vec()) });
                }
                other => return Err(corrupt(id, &format!("unexpected page type {other}"))),
            }
        }
        Err(Error::Corruption("tree too deep (cycle?)".into()))
    }

    /// Schodzi od korzenia do liścia bez dekodowania węzłów wewnętrznych (zero-copy).
    /// Zwraca ścieżkę `(strona, indeks_dziecka)`, id liścia i czy to skrajnie prawy liść.
    fn descend(&mut self, key: &[u8]) -> Result<Descent> {
        let mut path = DescentPath::new();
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
            if path.len() > MAX_DEPTH {
                return Err(Error::Corruption("tree too deep (cycle?)".into()));
            }
        }
    }

    /// Szacuje liczbę wpisów od `start` (włącznie) do `end`, czytając tylko strony na obu
    /// brzegach zakresu. Zakres w jednym lub dwóch sąsiednich liściach wychodzi dokładnie.
    pub fn estimate(&mut self, start: &[u8], end: Option<&[u8]>) -> Result<f64> {
        let mut id = self.root();
        if id == 0 {
            return Ok(0.0);
        }
        for _ in 0..=MAX_DEPTH {
            let buf = self.pager.read(id)?;
            if buf[OFF_TYPE] != PageType::Internal as u8 {
                let (from, _) = self.estimate_part(id, Some(start), 0)?;
                let (after, _) = self.estimate_part(id, end, 0)?;
                return Ok((from - after).max(0.0));
            }
            let (first, lo, n) = raw_child(buf, id, start)?;
            let (last, hi) = match end {
                Some(e) => {
                    let (child, i, _) = raw_child(buf, id, e)?;
                    (child, i)
                }
                None => {
                    let l = Layout::read(buf, id, INT_HDR)?;
                    (if n == 0 { get_u64(buf, OFF_CHILD0) } else { int_cell_at(buf, id, &l, n - 1)?.2 }, n)
                }
            };
            if hi < lo {
                return Ok(0.0); // pusty zakres
            }
            if lo == hi {
                id = first;
                continue;
            }
            let (right, size1) = self.estimate_part(first, Some(start), 0)?;
            let (after, size2) = self.estimate_part(last, end, 0)?;
            return Ok(right + (hi - lo - 1) as f64 * size1.max(size2) + (size2 - after).max(0.0));
        }
        Err(Error::Corruption("tree too deep (cycle?)".into()))
    }

    /// Liczba stron drzewa bez łańcuchów przepełnienia. Liści nie czyta: liczą je strony nad nimi.
    pub fn pages(&mut self) -> Result<u64> {
        let root = self.root();
        if root == 0 {
            return Ok(0);
        }
        let (mut level, mut total) = (vec![root], 1u64);
        for _ in 0..=MAX_DEPTH {
            let mut next = Vec::new();
            for &id in &level {
                crate::interrupt::check()?;
                let buf = self.pager.read(id)?;
                if buf[OFF_TYPE] != PageType::Internal as u8 {
                    return Ok(total); // wszystkie liście są na tym samym poziomie
                }
                let l = Layout::read(buf, id, INT_HDR)?;
                next.push(get_u64(buf, OFF_CHILD0));
                for i in 0..l.n {
                    next.push(int_cell_at(buf, id, &l, i)?.2);
                }
            }
            total += next.len() as u64;
            if total > self.pager.header().page_count {
                return Err(Error::Corruption("tree has more pages than the file".into()));
            }
            level = next;
        }
        Err(Error::Corruption("tree too deep (cycle?)".into()))
    }

    /// Poddrzewo `id`: (ile wpisów od `key` w prawo, ile wszystkich). `None` = za końcem.
    fn estimate_part(&mut self, id: PageId, key: Option<&[u8]>, depth: usize) -> Result<(f64, f64)> {
        if depth > MAX_DEPTH {
            return Err(Error::Corruption("tree too deep (cycle?)".into()));
        }
        let buf = self.pager.read(id)?;
        match buf[OFF_TYPE] {
            t if t == PageType::Leaf as u8 => {
                let l = Layout::read(buf, id, LEAF_HDR)?;
                let at = match key {
                    Some(k) => leaf_search(buf, id, &l, k)?.unwrap_or_else(|i| i),
                    None => l.n,
                };
                Ok(((l.n - at) as f64, l.n as f64))
            }
            t if t == PageType::Internal as u8 => {
                let (child, i, n) = match key {
                    Some(k) => raw_child(buf, id, k)?,
                    None => {
                        let l = Layout::read(buf, id, INT_HDR)?;
                        (if l.n == 0 { get_u64(buf, OFF_CHILD0) } else { int_cell_at(buf, id, &l, l.n - 1)?.2 }, l.n, l.n)
                    }
                };
                // Ostatnie dziecko bywa prawie puste (dopisywanie rosnących kluczy), więc nie mówi
                // nic o wielkości pozostałych – mierzymy pierwsze.
                let first = (i == n && n > 0).then(|| get_u64(buf, OFF_CHILD0));
                let (part, size) = self.estimate_part(child, key, depth + 1)?;
                let other = match first {
                    Some(id) => self.estimate_part(id, Some(&[]), depth + 1)?.1,
                    None => size,
                };
                Ok((part + (n - i) as f64 * other, size + n as f64 * other))
            }
            other => Err(Error::Corruption(format!("page {id}: unexpected page type {other}"))),
        }
    }

    /// Odczytuje wartość dla `key` i przekazuje ją do `f`. Dla wartości mieszczącej się na stronie
    /// liścia (bez kompresji i łańcucha przepełnienia) `f` dostaje wycinek wprost ze strony.
    /// Uwaga: `f` działa pod blokadą odczytu shardu cache, więc nie może dotykać `Pager`/`Db`.
    pub fn get_with<R>(&mut self, key: &[u8], f: impl FnOnce(&[u8]) -> Result<R>) -> Result<Option<R>> {
        let root = self.root();
        self.get_from(root, &mut 0, key, f)
    }

    /// Jak [`BTree::get_with`] dla wielu kluczy po kolei: `near` pamięta węzeł nad ostatnio czytanym liściem.
    /// Bliski klucz znajduje się pod tym samym węzłem, więc nie trzeba schodzić od korzenia. Między wywołaniami drzewo
    /// nie może się zmienić (jak przy [`Scan`]).
    pub fn get_near<R>(&mut self, key: &[u8], near: &mut Near, f: impl FnOnce(&[u8]) -> Result<R>) -> Result<Option<R>> {
        let mut start = 0;
        if near.worth_trying() {
            let node = near.node;
            let mut found = Ok((0, 0, 0));
            self.pager.visit_page(node, &mut |buf| found = raw_child(buf, node, key))?;
            // klucz między dwoma kluczami węzła na pewno leży pod nim; przed pierwszym albo za ostatnim może być u sąsiada
            if let (child, i, n) = found?
                && 0 < i
                && i < n
            {
                start = child;
            }
            near.tried(start != 0);
        }
        if start == 0 {
            start = self.root();
        }
        self.get_from(start, &mut near.node, key, f)
    }

    /// Schodzi od strony `id`; `parent` = ostatni węzeł wewnętrzny na drodze.
    #[inline]
    fn get_from<R>(&mut self, mut id: PageId, parent: &mut PageId, key: &[u8], f: impl FnOnce(&[u8]) -> Result<R>) -> Result<Option<R>> {
        enum Step<R> {
            Next(PageId),
            Done(Option<R>, u16),
            Materialize(Payload, u16),
        }
        if id == 0 {
            return Ok(None);
        }
        let mut f = Some(f);
        for _ in 0..=MAX_DEPTH {
            let mut step: Result<Step<R>> = Ok(Step::Done(None, POS_UNKNOWN));
            self.pager.visit_page(id, &mut |buf| {
                step = match buf[OFF_TYPE] {
                    t if t == PageType::Internal as u8 => raw_child(buf, id, key).map(|(c, _, _)| Step::Next(c)),
                    t if t == PageType::Leaf as u8 => (|| {
                        let l = Layout::read(buf, id, LEAF_HDR)?;
                        match leaf_search(buf, id, &l, key)? {
                            Ok(i) => {
                                let c = leaf_cell_at(buf, id, &l, i)?;
                                let pos = u16::try_from(i).unwrap_or(POS_UNKNOWN);
                                if c.len_field & (OVERFLOW_FLAG | PACKED_FLAG) == 0 {
                                    let f = f.take().expect("leaf visited once");
                                    Ok(Step::Done(Some(f(c.local)?), pos))
                                } else {
                                    Ok(Step::Materialize(c.payload(), pos))
                                }
                            }
                            Err(_) => Ok(Step::Done(None, POS_UNKNOWN)),
                        }
                    })(),
                    other => Err(Error::Corruption(format!("page {id}: unexpected page type {other}"))),
                };
            })?;
            match step? {
                Step::Next(child) => (*parent, id) = (id, child),
                Step::Done(out, pos) => {
                    if let Root::Fixed(root) = self.root {
                        self.pager.note_leaf(root, id, pos, false);
                    }
                    return Ok(out);
                }
                Step::Materialize(p, pos) => {
                    let val = self.materialize(p)?;
                    if let Root::Fixed(root) = self.root {
                        self.pager.note_leaf(root, id, pos, false);
                    }
                    let f = f.take().expect("not called yet");
                    return Ok(Some(f(&val)?));
                }
            }
        }
        Err(Error::Corruption("tree too deep (cycle?)".into()))
    }

    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let Some(p) = self.get_payload(key)? else { return Ok(None) };
        Ok(Some(self.materialize(p)?))
    }

    /// Zwraca strumieniowy czytnik wartości dla `key` bez ładowania dużych łańcuchów przepełnienia w całości.
    #[allow(dead_code)]
    pub fn get_reader(&mut self, key: &[u8]) -> Result<Option<ValueReader<'_, P>>> {
        let Some(p) = self.get_payload(key)? else { return Ok(None) };
        Ok(Some(match p {
            Payload::Inline(v) => ValueReader::Inline(std::io::Cursor::new(v)),
            Payload::Packed(v) => ValueReader::Inline(std::io::Cursor::new(compress::unpack(&v[4..], get_u32(&v, 0))?)),
            Payload::Overflow { len, first, raw: 0 } => ValueReader::Overflow(overflow::Reader::new(&mut self.pager, first, len)?),
            Payload::Overflow { len, first, raw } => {
                let reader = overflow::Reader::new(&mut self.pager, first, len)?;
                ValueReader::Compressed(compress::StreamDecoder::new(reader, len as usize, raw)?)
            }
        }))
    }

    fn get_payload(&mut self, key: &[u8]) -> Result<Option<Payload>> {
        enum Step {
            Next(PageId),
            Found(Option<Payload>),
        }
        let mut id = self.root();
        if id == 0 {
            return Ok(None);
        }
        for _ in 0..=MAX_DEPTH {
            let mut step: Result<Step> = Ok(Step::Found(None));
            self.pager.visit_page(id, &mut |buf| {
                step = match buf[OFF_TYPE] {
                    t if t == PageType::Internal as u8 => raw_child(buf, id, key).map(|(c, _, _)| Step::Next(c)),
                    t if t == PageType::Leaf as u8 => raw_leaf_get(buf, id, key).map(Step::Found),
                    other => Err(Error::Corruption(format!("page {id}: unexpected page type {other}"))),
                };
            })?;
            match step? {
                Step::Next(child) => id = child,
                Step::Found(p) => return Ok(p),
            }
        }
        Err(Error::Corruption("tree too deep (cycle?)".into()))
    }

    /// Zamienia wartość z liścia na pełne bajty (dla przepełnienia czyta łańcuch).
    fn materialize(&mut self, p: Payload) -> Result<Vec<u8>> {
        match p {
            Payload::Inline(v) => Ok(v),
            Payload::Packed(v) => compress::unpack(&v[4..], get_u32(&v, 0)),
            Payload::Overflow { len, first, raw: 0 } => overflow::read(&mut self.pager, first, len),
            Payload::Overflow { len, first, raw } => compress::unpack(&overflow::read(&mut self.pager, first, len)?, raw),
        }
    }

    /// Pełne sprawdzenie struktury drzewa: kolejność kluczy, granice separatorów, równa
    /// głębokość liści, brak cykli i stron współdzielonych (także z innymi drzewami w `c`).
    pub fn check(&mut self, c: &mut Checker) -> Result<()> {
        let mut leaf_depth = None;
        let root = self.root();
        if root != 0 {
            self.check_node(root, None, None, 1, &mut leaf_depth, c)?;
        }
        c.stats.depth = c.stats.depth.max(leaf_depth.unwrap_or(0));
        Ok(())
    }

    fn check_node(
        &mut self,
        id: PageId,
        lo: Option<&[u8]>,
        hi: Option<&[u8]>,
        depth: usize,
        leaf_depth: &mut Option<usize>,
        c: &mut Checker,
    ) -> Result<()> {
        let corrupt = |what: String| Error::Corruption(format!("page {id}: {what}"));
        if !c.seen.insert(id) {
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
            Node::Leaf { keys, vals } => {
                for v in vals {
                    if let Payload::Overflow { len, first, .. } = v {
                        for page in overflow::pages(&mut self.pager, first, len)? {
                            if !c.seen.insert(page) {
                                return Err(corrupt(format!("overflow page {page} referenced more than once")));
                            }
                            c.stats.overflow_pages += 1;
                        }
                    }
                    if matches!(v, Payload::Packed(_) | Payload::Overflow { raw: 1.., .. }) {
                        self.materialize(v)?; // czy da się rozpakować
                    }
                }
                if keys.is_empty() && !self.is_fixed_root(id) {
                    return Err(corrupt("empty leaf".into()));
                }
                match *leaf_depth {
                    None => *leaf_depth = Some(depth),
                    Some(d) if d != depth => return Err(corrupt("leaves at different depths".into())),
                    _ => {}
                }
                c.stats.leaf_pages += 1;
                c.stats.entries += keys.len() as u64;
                c.leaf_bytes += size as u64;
            }
            Node::Internal { keys, children } => {
                c.stats.internal_pages += 1;
                for (i, &child) in children.iter().enumerate() {
                    let clo = if i == 0 { lo } else { Some(keys[i - 1].as_slice()) };
                    let chi = if i == keys.len() { hi } else { Some(keys[i].as_slice()) };
                    self.check_node(child, clo, chi, depth + 1, leaf_depth, c)?;
                }
            }
        }
        Ok(())
    }
}

/// Wynik próby wstawienia do liścia w miejscu.
enum Placed {
    Done,
    /// Klucza nie ma w tym liściu, a wołający chciał tylko nadpisać istniejący.
    Missing,
    /// Klucz już jest, a wołający nie pozwolił go nadpisać.
    Exists,
    /// Brak ciągłego miejsca – liść trzeba przebudować lub podzielić.
    NoRoom(Payload),
}

/// Co wolno zrobić z kluczem wstawianym do liścia.
#[derive(Clone, Copy, PartialEq)]
enum Put {
    /// Tylko nowy klucz.
    New,
    /// Nowy albo istniejący.
    Any,
    /// Tylko istniejący (liść wskazany z pamięci, bez schodzenia od korzenia).
    Existing,
}

/// Skąd pochodzi liść wskazany [`leaf_insert_in_place`]: z pełnego zejścia od korzenia
/// (klucz na pewno należy do liścia) albo z pamięci ostatniej operacji (trzeba to sprawdzić).
#[derive(Clone, Copy)]
enum Hint {
    Descended,
    Memo { pos: u16, rightmost: bool },
}

/// Wynik próby usunięcia klucza z liścia w miejscu.
enum Removed {
    Done,
    Missing,
    /// To jedyny wpis: znika cały liść, więc potrzebna jest ścieżka od korzenia. Nic jeszcze nie zmieniono.
    /// W środku łańcuch przepełnienia do zwolnienia.
    Last(Option<Payload>),
}

impl<P: PageWrite> BTree<P> {
    fn set_root(&mut self, id: PageId) {
        match self.root {
            Root::Kv => self.pager.header_mut().root = id,
            Root::Catalog => self.pager.header_mut().catalog_root = id,
            Root::Fixed(_) => unreachable!("fixed root never moves"),
        }
    }

    /// Nowe, puste drzewo ze stałym korzeniem. Zwraca numer strony korzenia.
    pub fn create(pager: &mut P) -> Result<PageId> {
        let id = pager.allocate()?;
        Node::empty_leaf().encode(pager.overwrite(id)?);
        Ok(id)
    }

    /// Usuwa wszystkie wpisy, zwalniając strony (szybsze niż usuwanie po kluczu).
    /// Zostaje pusty korzeń. Zwraca liczbę usuniętych wpisów. Tylko dla [`Root::Fixed`].
    pub fn clear(&mut self) -> Result<u64> {
        self.pager.note_unlogged(true);
        let root = self.root();
        let n = self.clear_node(root, 1)?;
        self.store(root, &Node::empty_leaf())?;
        Ok(n)
    }

    /// Usuwa całe drzewo razem z korzeniem.
    pub fn destroy(mut self) -> Result<()> {
        self.pager.note_unlogged(true);
        let root = self.root();
        self.clear_node(root, 1)?;
        self.pager.free(root)
    }

    /// Zwalnia wszystko pod stroną `id` (bez niej samej).
    fn clear_node(&mut self, id: PageId, depth: usize) -> Result<u64> {
        if depth > MAX_DEPTH {
            return Err(Error::Corruption("tree too deep (cycle?)".into()));
        }
        match self.load(id)? {
            Node::Leaf { vals, .. } => {
                for v in &vals {
                    self.release(v)?;
                }
                Ok(vals.len() as u64)
            }
            Node::Internal { children, .. } => {
                let mut n = 0;
                for child in children {
                    n += self.clear_node(child, depth + 1)?;
                    self.pager.free(child)?;
                }
                Ok(n)
            }
        }
    }

    fn store(&mut self, id: PageId, node: &Node) -> Result<()> {
        let buf = self.pager.overwrite(id)?;
        node.encode(buf);
        Ok(())
    }

    /// Zwalnia łańcuch przepełnienia, jeśli wartość go ma.
    fn release(&mut self, p: &Payload) -> Result<()> {
        match *p {
            Payload::Inline(_) | Payload::Packed(_) => Ok(()),
            Payload::Overflow { len, first, .. } => overflow::free(&mut self.pager, first, len),
        }
    }

    /// Wstawia lub nadpisuje wpis bez przebudowy strony: nowa komórka trafia do wolnego
    /// miejsca, a sloty za nią przesuwają się o jeden. Przy okazji zwalnia stary łańcuch
    /// przepełnienia i zapisuje nowy (jedno wyszukiwanie w liściu na całą operację).
    /// Przy [`Put::New`] istniejący klucz zostaje nietknięty ([`Placed::Exists`]).
    /// `hint`: skąd pochodzi liść – po pełnym zejściu klucz na pewno należy do niego,
    /// a z pamięci ostatniej operacji trzeba to najpierw sprawdzić.
    fn leaf_insert_in_place(&mut self, leaf: PageId, key: &[u8], val: &[u8], put: Put, hint: Hint) -> Result<Placed> {
        let buf = self.pager.read(leaf)?;
        let l = Layout::read(buf, leaf, LEAF_HDR)?;
        let pos = match hint {
            Hint::Memo { pos, rightmost } => {
                if put == Put::Existing
                    && pos != POS_UNKNOWN
                    && (pos as usize) < l.n
                    && leaf_cell_at(buf, leaf, &l, pos as usize)?.key == key
                {
                    Ok(pos as usize) // UPDATE świeżo przeczytanego wiersza: zapamiętana komórka wciąż ma ten klucz
                } else if l.n == 0 {
                    if put == Put::New && rightmost {
                        Err(0)
                    } else {
                        return Ok(Placed::Missing);
                    }
                } else if compare_from(leaf_cell_at(buf, leaf, &l, 0)?.key, key, 0).0 != Ordering::Less {
                    return Ok(Placed::Missing); // klucz <= pierwsza komórka: należy do lewego sąsiada
                } else {
                    // klucz wewnątrz liścia albo za nim; porównanie z brzegami zastępuje pełne szukanie,
                    // gdy klucz należy do prawego sąsiada (losowe wstawienia do indeksów)
                    match compare_from(leaf_cell_at(buf, leaf, &l, l.n - 1)?.key, key, 0).0 {
                        Ordering::Less if put == Put::New && rightmost => Err(l.n), // sekwencyjny INSERT: dopisanie
                        Ordering::Less => return Ok(Placed::Missing), // za ostatnim kluczem: prawy sąsiad
                        Ordering::Equal => Ok(l.n - 1), // ostatnia komórka: duplikat (New) albo nadpisanie (Existing)
                        Ordering::Greater => leaf_search(buf, leaf, &l, key)?,
                    }
                }
            }
            Hint::Descended => leaf_search(buf, leaf, &l, key)?,
        };
        match put {
            Put::New if pos.is_ok() => return Ok(Placed::Exists),
            Put::Existing if pos.is_err() => return Ok(Placed::Missing),
            _ => {}
        }
        // nowy klucz z pamięci: pozycja musi wypadać wewnątrz liścia, inaczej klucz należy do sąsiada
        if let (Hint::Memo { rightmost, .. }, Put::New, Err(i)) = (hint, put, pos)
            && ((i == 0 && l.n > 0) || (i == l.n && !rightmost))
        {
            return Ok(Placed::Missing);
        }
        // (offset, rozmiar, pole długości) starej komórki; stary łańcuch od razu do zwolnienia
        let mut old_chain = None;
        let old = match pos {
            Ok(i) => {
                let c = leaf_cell_at(buf, leaf, &l, i)?;
                if c.len_field & OVERFLOW_FLAG != 0 {
                    old_chain = Some(c.payload());
                }
                Some((c.off, c.size(), c.len_field))
            }
            Err(_) => None,
        };
        // Zwolnienie przed zapisem nowego łańcucha: jego strony mogą być od razu użyte ponownie.
        // Liść się przy tym nie zmienia, więc `l`, `pos` i `old` pozostają aktualne.
        if let Some(chain) = old_chain {
            self.release(&chain)?;
        }
        let val = self.make_payload(key, val)?;
        let cell = LEAF_CELL_HDR + key.len() + val.local_len();
        match pos {
            Ok(i) => {
                let (off, old_cell, old_len_field) = old.expect("found key has a cell");
                if old_len_field == val.len_field() {
                    // ten sam rodzaj i długość: nadpisujemy wartość w miejscu
                    let vs = off + LEAF_CELL_HDR + key.len();
                    val.write_local(&mut self.pager.write(leaf)?[vs..vs + val.local_len()]);
                    return Ok(Placed::Done);
                }
                if l.gap() < cell {
                    return Ok(Placed::NoRoom(val.into_owned_payload()));
                }
                let new = l.content - cell;
                let buf = self.pager.write(leaf)?;
                buf[off..off + old_cell].fill(0); // stara wartość nie zostaje w pliku
                write_leaf_cell(buf, new, key, &val);
                put_u16(buf, l.slot_off(i), new as u16);
                put_u16(buf, OFF_CONTENT, new as u16);
                put_u16(buf, OFF_FRAG, (l.frag + old_cell) as u16);
                Ok(Placed::Done)
            }
            Err(i) => {
                if l.gap() < cell + SLOT {
                    return Ok(Placed::NoRoom(val.into_owned_payload()));
                }
                let new = l.content - cell;
                let buf = self.pager.write(leaf)?;
                write_leaf_cell(buf, new, key, &val);
                let (s, e) = (l.slot_off(i), l.slot_off(l.n));
                buf.copy_within(s..e, s + SLOT);
                put_u16(buf, s, new as u16);
                put_u16(buf, OFF_NCELLS, (l.n + 1) as u16);
                put_u16(buf, OFF_CONTENT, new as u16);
                Ok(Placed::Done)
            }
        }
    }

    /// Mała wartość zostaje w liściu, duża jest kompresowana i zostaje w liściu, jeśli się
    /// zmieści; inaczej idzie do nowego łańcucha przepełnienia (skompresowana, gdy to oszczędza strony).
    fn make_payload<'v>(&mut self, key: &[u8], val: &'v [u8]) -> Result<Payload<Cow<'v, [u8]>>> {
        if key.len() + val.len() <= INLINE_LIMIT {
            return Ok(Payload::Inline(Cow::Borrowed(val)));
        }
        let packed = if self.pager.compression() { compress::pack(val) } else { None };
        let raw = val.len() as u32;
        let (data, raw) = match packed {
            Some(p) if key.len() + 4 + p.len() <= INLINE_LIMIT => {
                self.mark_new_format();
                let mut local = Vec::with_capacity(4 + p.len());
                local.extend_from_slice(&raw.to_le_bytes());
                local.extend_from_slice(&p);
                return Ok(Payload::Packed(Cow::Owned(local)));
            }
            Some(p) if p.len().div_ceil(overflow::OVERFLOW_CAP) < val.len().div_ceil(overflow::OVERFLOW_CAP) => {
                self.mark_new_format();
                (Cow::Owned(p), raw)
            }
            _ => (Cow::Borrowed(val), 0),
        };
        let first = overflow::write(&mut self.pager, &data)?;
        Ok(Payload::Overflow { len: data.len() as u32, first, raw })
    }

    /// Skompresowanej wartości nie zrozumie wersja sprzed formatu 8, więc plik musi dostać
    /// nowy numer w tej samej transakcji (nagłówek zapisany przy commicie ma bieżącą wersję).
    fn mark_new_format(&mut self) {
        if self.pager.header().version < crate::pager::FORMAT_VERSION {
            self.pager.header_mut().version = crate::pager::FORMAT_VERSION;
        }
    }

    /// Wstawia lub nadpisuje wpis czytając wartość strumieniowo bez ładowania całości do pamięci.
    #[allow(dead_code)]
    pub fn insert_from(&mut self, key: &[u8], reader: &mut dyn std::io::Read, len: usize) -> Result<()> {
        if key.len() > MAX_KEY_SIZE {
            return Err(Error::KeyTooLarge { len: key.len(), max: MAX_KEY_SIZE });
        }
        if len > MAX_VALUE_SIZE {
            return Err(Error::ValueTooLarge { len, max: MAX_VALUE_SIZE });
        }
        if len <= INLINE_LIMIT || self.pager.is_logging() {
            let mut buf = vec![0u8; len];
            reader.read_exact(&mut buf).map_err(Error::Io)?;
            return self.insert(key, &buf);
        }
        let can_pack = self.pager.compression()
            && len.saturating_add(4usize.saturating_mul(len.div_ceil(compress::BLOCK))) <= MAX_VALUE_SIZE;
        let payload = if can_pack {
            let mut writer = overflow::Writer::new(&mut self.pager);
            let packed_len = compress::pack_chunked(reader, len, |chunk| writer.write_all(chunk))?;
            let (first, stored_len) = writer.finish()?;
            debug_assert_eq!(packed_len, stored_len as usize);
            self.mark_new_format();
            Payload::Overflow { len: stored_len, first, raw: len as u32 }
        } else {
            let mut writer = overflow::Writer::new(&mut self.pager);
            let mut buf = vec![0u8; len.min(64 * 1024)];
            let mut left = len;
            while left > 0 {
                let want = left.min(buf.len());
                let n = match reader.read(&mut buf[..want]) {
                    Ok(0) => {
                        return Err(Error::Io(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "stream ended before declared length",
                        )));
                    }
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(Error::Io(e)),
                };
                writer.write_all(&buf[..n])?;
                left -= n;
            }
            let (first, stored_len) = writer.finish()?;
            Payload::Overflow { len: stored_len, first, raw: 0 }
        };
        let res = self.insert_payload(key, payload);
        if res.is_ok() {
            self.pager.note_watched(self.root, key);
        }
        self.pager.note_unlogged(res.is_err());
        res
    }

    #[allow(dead_code)]
    fn insert_payload(&mut self, key: &[u8], val: Payload) -> Result<()> {
        if self.root == Root::Fixed(0) {
            return Err(corrupt(0, "tree has no root page"));
        }
        if self.root() == 0 {
            let id = self.pager.allocate()?;
            self.store(id, &Node::Leaf { keys: vec![key.to_vec()], vals: vec![val] })?;
            self.set_root(id);
            return Ok(());
        }
        let (path, leaf, rightmost) = self.descend(key)?;
        let old_chain = {
            let buf = self.pager.read(leaf)?;
            let l = Layout::read(buf, leaf, LEAF_HDR)?;
            match leaf_search(buf, leaf, &l, key)? {
                Ok(i) => {
                    let c = leaf_cell_at(buf, leaf, &l, i)?;
                    (c.len_field & OVERFLOW_FLAG != 0).then(|| c.payload())
                }
                Err(_) => None,
            }
        };
        if let Some(chain) = old_chain {
            self.release(&chain)?;
        }
        self.place_and_split(path, leaf, rightmost, key, val).map(|_| ())
    }

    fn place_and_split(&mut self, mut path: DescentPath, leaf: PageId, rightmost: bool, key: &[u8], val: Payload) -> Result<bool> {
        let Node::Leaf { mut keys, mut vals } = self.load(leaf)? else { unreachable!() };
        let mut appended = false;
        match keys.binary_search_by(|k| k.as_slice().cmp(key)) {
            Ok(i) => vals[i] = val,
            Err(i) => {
                appended = i == keys.len();
                keys.insert(i, key.to_vec());
                vals.insert(i, val);
            }
        }
        let node = Node::Leaf { keys, vals };
        if node.size() <= PAGE_SIZE {
            return self.store(leaf, &node).map(|()| true);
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
                return self.store(parent, &node).map(|()| true);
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
        let new_page = self.pager.allocate()?;
        if self.is_fixed_root(left) {
            // Stały korzeń: lewa połowa przeprowadza się na nową stronę, korzeń zostaje.
            let moved = Box::new(*self.pager.read(left)?);
            *self.pager.overwrite(new_page)? = *moved;
            self.store(left, &Node::Internal { keys: vec![sep], children: vec![new_page, right] })?;
            return Ok(true);
        }
        self.store(new_page, &Node::Internal { keys: vec![sep], children: vec![left, right] })?;
        self.set_root(new_page);
        Ok(true)
    }

    /// Wstawia lub nadpisuje wpis.
    pub fn insert(&mut self, key: &[u8], val: &[u8]) -> Result<()> {
        self.insert_with(key, val, Put::Any)?;
        self.pager.note_change(self.root, key, Some(val));
        Ok(())
    }

    /// Wstawia wpis tylko, gdy klucza nie ma. `false` = klucz już istnieje (nic nie zmieniono).
    pub fn insert_new(&mut self, key: &[u8], val: &[u8]) -> Result<bool> {
        let done = self.insert_with(key, val, Put::New)?;
        if done {
            self.pager.note_change(self.root, key, Some(val));
        }
        Ok(done)
    }

    fn insert_with(&mut self, key: &[u8], val: &[u8], put: Put) -> Result<bool> {
        if key.len() > MAX_KEY_SIZE {
            return Err(Error::KeyTooLarge { len: key.len(), max: MAX_KEY_SIZE });
        }
        if val.len() > MAX_VALUE_SIZE {
            return Err(Error::ValueTooLarge { len: val.len(), max: MAX_VALUE_SIZE });
        }
        if self.root == Root::Fixed(0) {
            return Err(corrupt(0, "tree has no root page")); // uszkodzony numer strony; stałe drzewo zawsze ma korzeń
        }
        if self.root() == 0 {
            let val = self.make_payload(key, val)?.into_owned_payload();
            let id = self.pager.allocate()?;
            self.store(id, &Node::Leaf { keys: vec![key.to_vec()], vals: vec![val] })?;
            self.set_root(id);
            return Ok(true);
        }

        // nadpisanie zwykle dotyczy wpisu przed chwilą przeczytanego (UPDATE), a sekwencyjny INSERT dopisuje
        // za ostatnim kluczem skrajnie prawego liścia: obie drogi omijają schodzenie od korzenia;
        // gdy pamięć zawiedzie, `descend` i tak znajdzie właściwy liść
        let memo = match self.root {
            Root::Fixed(root) => self.pager.recent_leaf(root),
            _ => None,
        };
        let placed = match memo {
            // Nowy klucz z pamięci ma sens tylko dla liścia skrajnie prawego (sekwencyjny INSERT);
            // losowy klucz prawie nigdy nie trafia do zapamiętanego liścia, a szukanie w nim kosztuje
            Some(m) if put == Put::Any || m.rightmost => {
                let attempt = if put == Put::Any { Put::Existing } else { put };
                self.leaf_insert_in_place(m.leaf, key, val, attempt, Hint::Memo { pos: m.pos, rightmost: m.rightmost })?
            }
            _ => Placed::Missing,
        };
        let (path, leaf, rightmost, val) = match placed {
            Placed::Done => return Ok(true),
            Placed::Exists => return Ok(false), // duplikat: klucz jest w zapamiętanym liściu
            Placed::NoRoom(val) => {
                let (path, leaf, rightmost) = self.descend(key)?;
                (path, leaf, rightmost, val)
            }
            Placed::Missing => {
                let (path, leaf, rightmost) = self.descend(key)?;
                match self.leaf_insert_in_place(leaf, key, val, put, Hint::Descended)? {
                    Placed::NoRoom(val) => (path, leaf, rightmost, val),
                    Placed::Exists => return Ok(false),
                    Placed::Done | Placed::Missing => {
                        if let Root::Fixed(root) = self.root {
                            self.pager.note_leaf(root, leaf, POS_UNKNOWN, rightmost); // następny wiersz bywa tuż obok
                        }
                        return Ok(true);
                    }
                }
            }
        };

        // Brak ciągłego miejsca: przebudowa strony (kompaktowanie dziur) albo podział.
        self.place_and_split(path, leaf, rightmost, key, val)
    }

    /// Usuwa wpis bez przebudowy strony: zeruje komórkę i zsuwa sloty. `hint`: znana pozycja
    /// komórki z pamięci ostatniego odczytu (przed użyciem sprawdzana kluczem).
    fn leaf_delete_in_place(&mut self, leaf: PageId, key: &[u8], hint: u16) -> Result<Removed> {
        let buf = self.pager.read(leaf)?;
        let l = Layout::read(buf, leaf, LEAF_HDR)?;
        let Ok(i) = searched_pos(buf, leaf, &l, key, hint)? else {
            return Ok(Removed::Missing);
        };
        let c = leaf_cell_at(buf, leaf, &l, i)?;
        let (off, size) = (c.off, c.size());
        let chain = (c.len_field & OVERFLOW_FLAG != 0).then(|| c.payload());
        if l.n == 1 {
            return Ok(Removed::Last(chain));
        }
        if let Some(chain) = chain {
            self.release(&chain)?;
        }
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
        Ok(Removed::Done)
    }

    pub fn delete(&mut self, key: &[u8]) -> Result<bool> {
        let done = self.delete_entry(key)?;
        if done {
            self.pager.note_change(self.root, key, None);
        }
        Ok(done)
    }

    fn delete_entry(&mut self, key: &[u8]) -> Result<bool> {
        if self.root() == 0 {
            return Ok(false);
        }
        // jak przy nadpisaniu: usuwany wiersz został zwykle przed chwilą przeczytany
        if let Root::Fixed(root) = self.root
            && let Some(m) = self.pager.recent_leaf(root)
            && let Removed::Done = self.leaf_delete_in_place(m.leaf, key, m.pos)?
        {
            return Ok(true);
        }
        let (mut path, leaf, _) = self.descend(key)?;
        match self.leaf_delete_in_place(leaf, key, POS_UNKNOWN)? {
            Removed::Done => return Ok(true),
            Removed::Missing => return Ok(false),
            Removed::Last(chain) => {
                if let Some(chain) = chain {
                    self.release(&chain)?;
                }
            }
        }

        if self.is_fixed_root(leaf) {
            self.store(leaf, &Node::empty_leaf())?;
            return Ok(true);
        }
        // Liść pusty: zwalniamy go i usuwamy z rodziców (rekurencyjnie, jeśli też opustoszeją).
        self.pager.free(leaf)?;
        loop {
            let Some((parent, idx)) = path.pop() else {
                self.set_root(0); // usunięto ostatni wpis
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
                if self.is_fixed_root(parent) {
                    self.store(parent, &Node::empty_leaf())?;
                    return Ok(true);
                }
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
                    let child = children[0];
                    if self.is_fixed_root(root) {
                        let moved = Box::new(*self.pager.read(child)?);
                        *self.pager.overwrite(root)? = *moved;
                        self.pager.free(child)?;
                        continue;
                    }
                    self.pager.free(root)?;
                    self.set_root(child);
                }
                _ => break,
            }
        }
        Ok(true)
    }

    /// Pakuje wpisy drzewa w gęste liście i minimalne węzły wewnętrzne (dla `VACUUM`).
    /// Nie rozpakowuje ani nie kopiuje łańcuchów przepełnienia – przenosi jedynie odwołania.
    pub fn compact(&mut self) -> Result<bool> {
        self.pager.note_unlogged(true);
        let root = self.root();
        if root == 0 {
            return Ok(false);
        }
        {
            let buf = self.pager.read(root)?;
            if buf[OFF_TYPE] == PageType::Leaf as u8 {
                let l = Layout::read(buf, root, LEAF_HDR)?;
                if l.n == 0 && !self.is_fixed_root(root) {
                    self.pager.free(root)?;
                    self.set_root(0);
                    return Ok(true);
                }
                if l.frag == 0 {
                    return Ok(false);
                }
                let node = self.load(root)?;
                self.store(root, &node)?;
                return Ok(true);
            }
        }

        // Głębsze drzewo: zbieramy stare strony i pakujemy komórki liści po kolei od lewej.
        struct Pack {
            id: PageId,
            first: Vec<u8>,
            last: Vec<u8>,
        }
        let mut old_pages = Vec::new();
        let mut leaves: Vec<Pack> = Vec::new();
        let mut cur_keys: Vec<Vec<u8>> = Vec::new();
        let mut cur_vals: Vec<Payload> = Vec::new();
        let mut cur_size = LEAF_HDR;

        let mut stack: Vec<(PageId, usize, Vec<PageId>)> = Vec::new();
        let root_children = match self.load(root)? {
            Node::Internal { children, .. } => children,
            Node::Leaf { .. } => unreachable!(),
        };
        old_pages.push(root);
        stack.push((root, 0, root_children));

        while let Some((_, idx, children)) = stack.last_mut() {
            if *idx >= children.len() {
                stack.pop();
                continue;
            }
            let child = children[*idx];
            *idx += 1;
            if stack.len() > MAX_DEPTH {
                return Err(Error::Corruption("tree too deep (cycle?)".into()));
            }
            old_pages.push(child);
            match self.load(child)? {
                Node::Internal { children: grand, .. } => {
                    stack.push((child, 0, grand));
                }
                Node::Leaf { keys, vals } => {
                    crate::interrupt::check()?;
                    for (k, v) in keys.into_iter().zip(vals) {
                        let cell = leaf_cell(&k, &v);
                        if !cur_keys.is_empty() && cur_size + cell > PAGE_SIZE {
                            let id = self.pager.allocate()?;
                            let first = cur_keys.first().expect("non-empty leaf").clone();
                            let last = cur_keys.last().expect("non-empty leaf").clone();
                            self.store(id, &Node::Leaf { keys: std::mem::take(&mut cur_keys), vals: std::mem::take(&mut cur_vals) })?;
                            leaves.push(Pack { id, first, last });
                            cur_size = LEAF_HDR;
                        }
                        cur_size += cell;
                        cur_keys.push(k);
                        cur_vals.push(v);
                    }
                }
            }
        }
        if !cur_keys.is_empty() {
            let id = self.pager.allocate()?;
            let first = cur_keys.first().expect("non-empty leaf").clone();
            let last = cur_keys.last().expect("non-empty leaf").clone();
            self.store(id, &Node::Leaf { keys: cur_keys, vals: cur_vals })?;
            leaves.push(Pack { id, first, last });
        }

        if leaves.is_empty() {
            if let Root::Fixed(fixed) = self.root {
                self.store(fixed, &Node::empty_leaf())?;
                for id in old_pages {
                    if id != fixed {
                        self.pager.free(id)?;
                    }
                }
            } else {
                self.set_root(0);
                for id in old_pages {
                    self.pager.free(id)?;
                }
            }
            return Ok(true);
        }

        // Budowa węzłów wewnętrznych od dołu; każdy węzeł pamięta najniższy i najwyższy klucz swojego poddrzewa.
        let mut level = leaves;
        while level.len() > 1 {
            let mut next_level: Vec<(Vec<Pack>, usize)> = Vec::new();
            let mut group: Vec<Pack> = Vec::new();
            let mut size = INT_HDR;
            for item in level {
                if !group.is_empty() {
                    let sep = shortest_separator(&group.last().expect("non-empty group").last, &item.first);
                    let cell = int_cell(&sep);
                    if size + cell > PAGE_SIZE {
                        next_level.push((group, size));
                        group = Vec::new();
                        size = INT_HDR;
                    } else {
                        size += cell;
                    }
                }
                group.push(item);
            }
            if !group.is_empty() {
                next_level.push((group, size));
            }
            // Ostatni węzeł wewnętrzny nie zostaje z jednym dzieckiem, bo pełny poprzednik ma zawsze ≥ 8 dzieci.
            let n = next_level.len();
            if n >= 2 && next_level[n - 1].0.len() == 1 && next_level[n - 2].0.len() > 2 {
                let moved = next_level[n - 2].0.pop().expect("len > 2");
                next_level[n - 1].0.insert(0, moved);
            }
            let mut parents = Vec::with_capacity(next_level.len());
            for (group, _) in next_level {
                let first = group.first().expect("non-empty").first.clone();
                let last = group.last().expect("non-empty").last.clone();
                let mut keys = Vec::with_capacity(group.len().saturating_sub(1));
                let mut children = Vec::with_capacity(group.len());
                let mut last_prev = Vec::new();
                for (i, item) in group.into_iter().enumerate() {
                    if i > 0 {
                        keys.push(shortest_separator(&last_prev, &item.first));
                    }
                    last_prev = item.last;
                    children.push(item.id);
                }
                let id = self.pager.allocate()?;
                self.store(id, &Node::Internal { keys, children })?;
                parents.push(Pack { id, first, last });
            }
            level = parents;
        }

        let new_root = level[0].id;
        if let Root::Fixed(fixed) = self.root {
            let content = Box::new(*self.pager.read(new_root)?);
            *self.pager.overwrite(fixed)? = *content;
            self.pager.free(new_root)?;
            for id in old_pages {
                if id != fixed {
                    self.pager.free(id)?;
                }
            }
        } else {
            self.set_root(new_root);
            for id in old_pages {
                self.pager.free(id)?;
            }
        }
        Ok(true)
    }
}

/// Przepisuje numery stron w skopiowanym już drzewie B+drzewa według mapy `remap` (`VACUUM`).
/// Gdy `map_hnsw_refs = true`, przepisuje też 6-bajtowe odwołania `(strona << 8 | slot)` w liściach mapy HNSW.
pub(crate) fn remap_pages<P: PageWrite + ?Sized>(
    pager: &mut P,
    root: PageId,
    remap: &HashMap<PageId, PageId>,
    map_hnsw_refs: bool,
) -> Result<()> {
    if root == 0 {
        return Ok(());
    }
    let mut stack = vec![(root, 1usize)];
    while let Some((id, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Err(Error::Corruption("tree too deep (cycle?)".into()));
        }
        crate::interrupt::check()?;
        enum Kind {
            Internal { patches: Vec<(usize, PageId)>, children: Vec<PageId> },
            Leaf { u64_patches: Vec<(usize, PageId)>, ref_patches: Vec<(usize, u64)>, chains: Vec<PageId> },
        }
        let work = {
            let buf = pager.read(id)?;
            match buf[OFF_TYPE] {
                t if t == PageType::Internal as u8 => {
                    let l = Layout::read(buf, id, INT_HDR)?;
                    let mut patches = Vec::new();
                    let mut children = Vec::with_capacity(l.n + 1);
                    let c0 = get_u64(buf, OFF_CHILD0);
                    let d0 = remap.get(&c0).copied().unwrap_or(c0);
                    if d0 != c0 {
                        patches.push((OFF_CHILD0, d0));
                    }
                    children.push(d0);
                    for i in 0..l.n {
                        let (off, _, child) = int_cell_at(buf, id, &l, i)?;
                        let dest = remap.get(&child).copied().unwrap_or(child);
                        if dest != child {
                            patches.push((off + 2, dest));
                        }
                        children.push(dest);
                    }
                    Kind::Internal { patches, children }
                }
                t if t == PageType::Leaf as u8 => {
                    let l = Layout::read(buf, id, LEAF_HDR)?;
                    let mut u64_patches = Vec::new();
                    let mut ref_patches = Vec::new();
                    let mut chains = Vec::new();
                    for i in 0..l.n {
                        let c = leaf_cell_at(buf, id, &l, i)?;
                        let val_off = c.off + LEAF_CELL_HDR + c.key.len();
                        if c.len_field & OVERFLOW_FLAG != 0 {
                            let first = get_u64(c.local, 4);
                            let dest = remap.get(&first).copied().unwrap_or(first);
                            if dest != first {
                                u64_patches.push((val_off + 4, dest));
                            }
                            chains.push(dest);
                        } else if map_hnsw_refs && (c.len_field & PACKED_FLAG == 0) && c.local.len() == 6 {
                            let mut b = [0u8; 8];
                            b[..6].copy_from_slice(c.local);
                            let r = u64::from_le_bytes(b);
                            if let Some(&np) = remap.get(&(r >> 8)) {
                                ref_patches.push((val_off, (np << 8) | (r & 0xFF)));
                            }
                        }
                    }
                    Kind::Leaf { u64_patches, ref_patches, chains }
                }
                other => return Err(corrupt(id, &format!("unexpected page type {other}"))),
            }
        };
        match work {
            Kind::Internal { patches, children } => {
                if !patches.is_empty() {
                    let wbuf = pager.write(id)?;
                    for (off, dest) in patches {
                        put_u64(wbuf, off, dest);
                    }
                }
                for child in children.into_iter().rev() {
                    stack.push((child, depth + 1));
                }
            }
            Kind::Leaf { u64_patches, ref_patches, chains } => {
                if !u64_patches.is_empty() || !ref_patches.is_empty() {
                    let wbuf = pager.write(id)?;
                    for (off, dest) in u64_patches {
                        put_u64(wbuf, off, dest);
                    }
                    for (off, new_r) in ref_patches {
                        wbuf[off..off + 6].copy_from_slice(&new_r.to_le_bytes()[..6]);
                    }
                }
                for dest_first in chains {
                    overflow::remap_chain(pager, dest_first, remap)?;
                }
            }
        }
    }
    Ok(())
}

/// Iterator over a key range in ascending order.
pub struct Iter<'a> {
    source: Source<'a>,
    scan: Scan,
    /// Błąd do zwrócenia przy pierwszym `next`.
    error: Option<Error>,
}

impl std::fmt::Debug for Iter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Iter").finish_non_exhaustive()
    }
}

/// Pamięć [`BTree::get_near`]: węzeł nad ostatnio czytanym liściem i to, czy warto od niego zaczynać.
#[derive(Default)]
pub struct Near {
    /// 0 = jeszcze nic nie czytano.
    node: PageId,
    /// Chybienia z rzędu.
    misses: u8,
    /// Tyle kolejnych szukań idzie od razu od korzenia.
    skip: u8,
}

impl Near {
    fn worth_trying(&mut self) -> bool {
        if self.skip > 0 {
            self.skip -= 1;
            return false;
        }
        self.node != 0
    }

    /// Przy wierszach rozrzuconych losowo każda próba to zbędny odczyt strony, więc po dwóch chybieniach z rzędu
    /// próbujemy coraz rzadziej (co 4, 8 ... 64 wiersze). Trafienie przywraca próbę przy każdym wierszu.
    fn tried(&mut self, hit: bool) {
        self.misses = if hit { 0 } else { (self.misses + 1).min(6) };
        self.skip = if self.misses < 2 { 0 } else { 1 << self.misses };
    }
}

/// Pozycja iteratora bez źródła stron: dostaje je przy każdym kroku, więc kilka skanów (JOIN,
/// podzapytania) może na zmianę czytać z jednej transakcji. Drzewo nie może się w trakcie zmieniać.
/// Nie dekoduje ani węzłów wewnętrznych, ani całych liści – czyta po jednej komórce wprost ze strony.
pub(crate) struct Scan {
    root: Root,
    start: Bound<Vec<u8>>,
    end: Bound<Vec<u8>>,
    /// Ścieżka od korzenia: (strona wewnętrzna, liczba dzieci, indeks bieżącego dziecka).
    stack: Vec<(PageId, usize, usize)>,
    leaf: PageId,
    leaf_layout: Layout,
    pos: usize,
    /// Od końca zakresu. Wtedy `pos` = ile wpisów liścia zostało (zwracamy ten przed `pos`).
    reverse: bool,
    started: bool,
    done: bool,
}

/// Skąd iterator czyta strony.
pub(crate) enum Source<'a> {
    /// Własny snapshot (np. `db.iter()`): rejestracja żyje razem z iteratorem.
    Snapshot { view: View<'a>, _guard: Snapshot<'a> },
    /// Widok pożyczony od transakcji (czytającej albo piszącej – wtedy widzi jej zmiany).
    Borrowed(&'a mut (dyn PageRead + 'a)),
    /// Widok bez rejestracji – snapshot trzyma pożyczona transakcja czytelnika.
    View(View<'a>),
    /// Brak źródła (przerwana transakcja) – pusty nagłówek, każdy odczyt to błąd.
    Failed(Header),
}

impl PageRead for Source<'_> {
    fn read(&mut self, id: PageId) -> Result<&PageBuf> {
        match self {
            Source::Snapshot { view: v, .. } | Source::View(v) => v.read(id),
            Source::Borrowed(p) => p.read(id),
            Source::Failed(_) => Err(Error::TransactionAborted),
        }
    }
    #[inline]
    fn visit_page(&mut self, id: PageId, f: &mut dyn FnMut(&PageBuf)) -> Result<()> {
        match self {
            Source::Snapshot { view: v, .. } | Source::View(v) => v.visit_page(id, f),
            Source::Borrowed(p) => p.visit_page(id, f),
            Source::Failed(_) => Err(Error::TransactionAborted),
        }
    }
    fn read_uncached(&mut self, id: PageId, dst: &mut PageBuf) -> Result<()> {
        match self {
            Source::Snapshot { view: v, .. } | Source::View(v) => v.read_uncached(id, dst),
            Source::Borrowed(p) => p.read_uncached(id, dst),
            Source::Failed(_) => Err(Error::TransactionAborted),
        }
    }
    fn is_encrypted(&self) -> bool {
        match self {
            Source::Snapshot { view: v, .. } | Source::View(v) => v.is_encrypted(),
            Source::Borrowed(p) => p.is_encrypted(),
            Source::Failed(_) => false,
        }
    }
    fn header(&self) -> &Header {
        match self {
            Source::Snapshot { view: v, .. } | Source::View(v) => v.header(),
            Source::Borrowed(p) => p.header(),
            Source::Failed(h) => h,
        }
    }
    fn note_leaf(&mut self, root: PageId, leaf: PageId, pos: u16, rightmost: bool) {
        if let Source::Borrowed(p) = self {
            p.note_leaf(root, leaf, pos, rightmost); // zapamiętuje go tylko transakcja pisząca
        }
    }
    fn is_writable(&self) -> bool {
        matches!(self, Source::Borrowed(p) if p.is_writable())
    }
    fn write_with(&mut self, f: &mut dyn FnMut(&mut crate::pager::WriteView<'_>) -> Result<()>) -> Result<bool> {
        match self {
            Source::Borrowed(p) => p.write_with(f),
            _ => Ok(false),
        }
    }
    fn has_private_schema(&self) -> bool {
        matches!(self, Source::Borrowed(p) if p.has_private_schema())
    }

    fn transaction_number(&self) -> Option<u64> {
        match self {
            Source::Borrowed(p) => p.transaction_number(),
            _ => None,
        }
    }
}

impl<'a> Iter<'a> {
    pub(crate) fn new(source: Source<'a>, root: Root, start: Bound<&[u8]>, end: Bound<&[u8]>) -> Iter<'a> {
        let scan = Scan::new(root, start.map(|s| s.to_vec()), end.map(|e| e.to_vec()));
        Iter { source, scan, error: None }
    }

    /// Iterator, który od razu zwraca błąd (np. dla przerwanej transakcji).
    pub(crate) fn failed(error: Error) -> Iter<'a> {
        let mut it = Iter::new(Source::Failed(Header::new()), Root::Kv, Bound::Unbounded, Bound::Unbounded);
        it.error = Some(error);
        it
    }

    pub(crate) fn set_end(&mut self, end: Bound<Vec<u8>>) {
        self.scan.end = end;
    }
}

impl Iterator for Iter<'_> {
    type Item = Result<(Vec<u8>, Vec<u8>)>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(e) = self.error.take() {
            self.scan.done = true;
            return Some(Err(e));
        }
        self.scan.next(&mut self.source)
    }
}

impl Scan {
    pub fn new(root: Root, start: Bound<Vec<u8>>, end: Bound<Vec<u8>>) -> Scan {
        let leaf_layout = Layout { hdr: LEAF_HDR, n: 0, content: PAGE_SIZE, frag: 0 };
        Scan {
            root,
            start,
            end,
            stack: Vec::new(),
            leaf: 0,
            leaf_layout,
            pos: 0,
            reverse: false,
            started: false,
            done: false,
        }
    }

    /// Te same wpisy w kolejności malejącej.
    pub fn reversed(self) -> Scan {
        Scan { reverse: true, ..self }
    }

    fn seek(&mut self, source: &mut impl PageRead) -> Result<()> {
        let mut id = BTree::new(&mut *source, self.root).root();
        if id == 0 {
            self.done = true;
            return Ok(());
        }
        for _ in 0..=MAX_DEPTH {
            let buf = source.read(id)?;
            match buf[OFF_TYPE] {
                t if t == PageType::Internal as u8 => {
                    let (child, idx, n_children) = match if self.reverse { &self.end } else { &self.start } {
                        Bound::Unbounded if self.reverse => {
                            let l = Layout::read(buf, id, INT_HDR)?;
                            (int_child_at(buf, id, &l, l.n)?, l.n, l.n + 1)
                        }
                        Bound::Unbounded => {
                            let l = Layout::read(buf, id, INT_HDR)?;
                            (get_u64(buf, OFF_CHILD0), 0, l.n + 1)
                        }
                        Bound::Included(k) | Bound::Excluded(k) => {
                            let (c, i, n) = raw_child(buf, id, k)?;
                            (c, i, n + 1)
                        }
                    };
                    self.stack.push((id, n_children, idx));
                    id = child;
                }
                t if t == PageType::Leaf as u8 => {
                    let l = Layout::read(buf, id, LEAF_HDR)?;
                    self.pos = match (&self.start, &self.end) {
                        (_, Bound::Unbounded) if self.reverse => l.n,
                        (_, Bound::Included(e)) if self.reverse => {
                            leaf_partition_point(buf, id, &l, |k| k <= e.as_slice())?
                        }
                        (_, Bound::Excluded(e)) if self.reverse => {
                            leaf_partition_point(buf, id, &l, |k| k < e.as_slice())?
                        }
                        (Bound::Unbounded, _) => 0,
                        (Bound::Included(s), _) => leaf_partition_point(buf, id, &l, |k| k < s.as_slice())?,
                        (Bound::Excluded(s), _) => leaf_partition_point(buf, id, &l, |k| k <= s.as_slice())?,
                    };
                    self.leaf = id;
                    self.leaf_layout = l;
                    return Ok(());
                }
                other => return Err(corrupt(id, &format!("unexpected page type {other}"))),
            }
        }
        Err(Error::Corruption("tree too deep (cycle?)".into()))
    }

    /// Przechodzi do następnego liścia (poprzedniego przy `reverse`). `false` = koniec drzewa.
    fn next_leaf(&mut self, source: &mut impl PageRead) -> Result<bool> {
        let mut id = loop {
            let Some((parent, n_children, idx)) = self.stack.last_mut() else { return Ok(false) };
            let next = if self.reverse { idx.checked_sub(1) } else { Some(*idx + 1) };
            if let Some(next) = next.filter(|n| *n < *n_children) {
                *idx = next;
                let parent = *parent;
                let mut child = Ok(0);
                source.visit_page(parent, &mut |buf| {
                    child = if buf[OFF_TYPE] != PageType::Internal as u8 {
                        Err(corrupt(parent, &format!("unexpected page type {}", buf[OFF_TYPE])))
                    } else {
                        Layout::read(buf, parent, INT_HDR).and_then(|l| int_child_at(buf, parent, &l, next))
                    };
                })?;
                break child?;
            }
            self.stack.pop();
        };
        while self.stack.len() <= MAX_DEPTH {
            let buf = source.read(id)?;
            match buf[OFF_TYPE] {
                t if t == PageType::Internal as u8 => {
                    if self.stack.len() >= MAX_DEPTH {
                        return Err(Error::Corruption("tree too deep (cycle?)".into()));
                    }
                    let l = Layout::read(buf, id, INT_HDR)?;
                    let idx = if self.reverse { l.n } else { 0 };
                    let child = int_child_at(buf, id, &l, idx)?;
                    self.stack.push((id, l.n + 1, idx));
                    id = child;
                }
                t if t == PageType::Leaf as u8 => {
                    let l = Layout::read(buf, id, LEAF_HDR)?;
                    self.leaf = id;
                    self.leaf_layout = l;
                    self.pos = if self.reverse { l.n } else { 0 };
                    return Ok(true);
                }
                other => return Err(corrupt(id, &format!("unexpected page type {other}"))),
            }
        }
        Err(Error::Corruption("tree too deep (cycle?)".into()))
    }

    /// Czyta kolejny wpis z zakresu i przekazuje `(klucz, wartość)` do `f`. Dla wartości mieszczącej
    /// się w liściu (bez kompresji i łańcucha przepełnienia) `f` dostaje wycinki wprost ze strony.
    pub fn next_entry<R>(
        &mut self,
        source: &mut impl PageRead,
        f: impl FnOnce(&[u8], &[u8]) -> Result<R>,
    ) -> Option<Result<R>> {
        if !self.started {
            self.started = true;
            if let Err(e) = self.seek(source) {
                self.done = true;
                return Some(Err(e));
            }
        }
        loop {
            if self.done {
                return None;
            }
            let at = if self.reverse { self.pos.checked_sub(1) } else { Some(self.pos) };
            if let Some(at) = at.filter(|i| *i < self.leaf_layout.n) {
                let leaf = self.leaf;
                let layout = self.leaf_layout;
                let buf = match source.read(leaf) {
                    Ok(b) => b,
                    Err(e) => {
                        self.done = true;
                        return Some(Err(e));
                    }
                };
                let cell = match leaf_cell_at(buf, leaf, &layout, at) {
                    Ok(c) => c,
                    Err(e) => {
                        self.done = true;
                        return Some(Err(e));
                    }
                };
                let past_end = match (&self.start, &self.end) {
                    (Bound::Included(s), _) if self.reverse => cell.key < s.as_slice(),
                    (Bound::Excluded(s), _) if self.reverse => cell.key <= s.as_slice(),
                    (_, Bound::Included(e)) if !self.reverse => cell.key > e.as_slice(),
                    (_, Bound::Excluded(e)) if !self.reverse => cell.key >= e.as_slice(),
                    _ => false,
                };
                if past_end {
                    self.done = true;
                    return None;
                }
                self.pos = if self.reverse { at } else { at + 1 };
                if cell.len_field & (OVERFLOW_FLAG | PACKED_FLAG) == 0 {
                    let res = f(cell.key, cell.local);
                    if res.is_err() {
                        self.done = true;
                    }
                    return Some(res);
                }
                let key = cell.key.to_vec();
                let payload = cell.payload();
                return match BTree::new(&mut *source, self.root).materialize(payload) {
                    Ok(val) => {
                        let res = f(&key, &val);
                        if res.is_err() {
                            self.done = true;
                        }
                        Some(res)
                    }
                    Err(e) => {
                        self.done = true;
                        Some(Err(e))
                    }
                };
            }
            match self.next_leaf(source) {
                Ok(true) => continue,
                Ok(false) => self.done = true,
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
            }
        }
    }

    pub fn next(&mut self, source: &mut impl PageRead) -> Option<Result<(Vec<u8>, Vec<u8>)>> {
        self.next_entry(source, |k, v| Ok((k.to_vec(), v.to_vec())))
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

/// Statystyki odpornego przejścia B+drzewa (`recover`).
#[derive(Debug, Default)]
pub(crate) struct WalkStats {
    pub damaged_pages: u64,
    pub skipped_entries: u64,
    /// Uszkodzony był węzeł (albo coś, co mogło nim być), więc strony pod nim zostały bez drogi.
    pub lost_subtree: bool,
}

/// Sprawdza, czy strona jest poprawnym, niepustym liściem i czy **każdy** jej surowy klucz spełnia predykat `pred`
/// (bez odczytywania łańcuchów overflow ani rozpakowywania wartości — używane przez skan awaryjny `recover`).
pub(crate) fn leaf_keys_match(buf: &PageBuf, id: PageId, pred: impl Fn(&[u8]) -> bool) -> bool {
    if buf[OFF_TYPE] != PageType::Leaf as u8 {
        return false;
    }
    let Ok(l) = Layout::read(buf, id, LEAF_HDR) else {
        return false;
    };
    if l.n == 0 {
        return false;
    }
    for i in 0..l.n {
        let Ok(cell) = leaf_cell_at(buf, id, &l, i) else {
            return false;
        };
        if !pred(cell.key) {
            return false;
        }
    }
    true
}

/// Odczytuje wszystkie poprawne wpisy z pojedynczej strony liścia (pomijając uszkodzone komórki i łańcuchy overflow).
pub(crate) fn extract_leaf_entries(
    buf: &PageBuf,
    id: PageId,
    read_page: &mut impl FnMut(PageId, &mut PageBuf) -> Result<()>,
    out: &mut Vec<(Vec<u8>, Vec<u8>)>,
    skipped: &mut u64,
) -> Result<()> {
    if buf[OFF_TYPE] != PageType::Leaf as u8 {
        return Err(corrupt(id, "not a leaf page"));
    }
    let l = Layout::read(buf, id, LEAF_HDR)?;
    for i in 0..l.n {
        let cell = match leaf_cell_at(buf, id, &l, i) {
            Ok(c) => c,
            Err(_) => {
                *skipped += 1;
                continue;
            }
        };
        let value = match cell.payload() {
            Payload::Inline(v) => v,
            Payload::Packed(v) => {
                let raw = get_u32(&v, 0);
                match compress::unpack(&v[4..], raw) {
                    Ok(u) => u,
                    Err(_) => {
                        *skipped += 1;
                        continue;
                    }
                }
            }
            Payload::Overflow { len, first, raw } => {
                let bytes = match overflow::read_tolerant(first, len, read_page) {
                    Ok(b) => b,
                    Err(_) => {
                        *skipped += 1;
                        continue;
                    }
                };
                if raw == 0 {
                    bytes
                } else {
                    match compress::unpack(&bytes, raw) {
                        Ok(u) => u,
                        Err(_) => {
                            *skipped += 1;
                            continue;
                        }
                    }
                }
            }
        };
        out.push((cell.key.to_vec(), value));
    }
    Ok(())
}

/// Odpornie przechodzi B+drzewo od `root`, omijając uszkodzone strony, cykle i zerwane łańcuchy overflow.
pub(crate) fn walk_tolerant(
    root: PageId,
    read_page: &mut impl FnMut(PageId, &mut PageBuf) -> Result<()>,
    on_entry: &mut impl FnMut(Vec<u8>, Vec<u8>),
    visited: &mut HashSet<PageId>,
) -> WalkStats {
    let mut stats = WalkStats::default();
    if root == 0 {
        return stats;
    }
    let mut stack = vec![(root, 0usize)];
    let mut buf = Box::new([0u8; PAGE_SIZE]);
    let mut entries = Vec::new();
    // wszystkie liście leżą na jednym poziomie, więc zepsuta strona z tego poziomu nie miała nic pod sobą
    let (mut leaves_at, mut broken_at) = (None, None::<usize>);
    let mut broken = |depth: usize| broken_at = Some(broken_at.map_or(depth, |d| d.min(depth)));
    while let Some((id, depth)) = stack.pop() {
        if id == 0 || depth > MAX_DEPTH || !visited.insert(id) {
            if id != 0 && depth > MAX_DEPTH {
                stats.damaged_pages += 1;
                broken(0);
            }
            continue;
        }
        if read_page(id, &mut buf).is_err() {
            stats.damaged_pages += 1;
            broken(depth);
            continue;
        }
        match buf[OFF_TYPE] {
            t if t == PageType::Internal as u8 => {
                let Ok(l) = Layout::read(&buf, id, INT_HDR) else {
                    stats.damaged_pages += 1;
                    broken(depth);
                    continue;
                };
                let mut children = Vec::with_capacity(l.n + 1);
                children.push(get_u64(&*buf, OFF_CHILD0));
                let mut bad_cells = 0u64;
                for i in 0..l.n {
                    match int_cell_at(&buf, id, &l, i) {
                        Ok((_, _, c)) => children.push(c),
                        Err(_) => bad_cells += 1,
                    }
                }
                if bad_cells > 0 {
                    stats.damaged_pages += 1;
                    broken(depth);
                }
                for child in children.into_iter().rev() {
                    if child != 0 {
                        stack.push((child, depth + 1));
                    }
                }
            }
            t if t == PageType::Leaf as u8 => {
                leaves_at = Some(depth);
                entries.clear();
                let mut skipped = 0u64;
                if extract_leaf_entries(&buf, id, read_page, &mut entries, &mut skipped).is_err() {
                    stats.damaged_pages += 1;
                    continue;
                }
                stats.skipped_entries += skipped;
                for (k, v) in entries.drain(..) {
                    on_entry(k, v);
                }
            }
            _ => {
                stats.damaged_pages += 1;
                broken(depth);
            }
        }
    }
    stats.lost_subtree = broken_at.is_some_and(|d| leaves_at.is_none_or(|l| d < l));
    stats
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
        let vals = (0u16..40)
            .map(|i| match i % 5 {
                0 => Payload::Overflow { len: 5000 + i as u32, first: 100 + i as u64, raw: 0 },
                1 => Payload::Overflow { len: 5000 + i as u32, first: 100 + i as u64, raw: 90_000 },
                2 => Payload::Packed(vec![i as u8; 7 + i as usize]),
                _ => Payload::Inline(vec![i as u8; (i % 7) as usize * 9]),
            })
            .collect();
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
            if let Ok(l) = Layout::read(&buf, 7, LEAF_HDR) {
                let _ = leaf_partition_point(&buf, 7, &l, |k| k < b"key-0012".as_slice());
            }
            if let Ok(l) = Layout::read(&buf, 7, INT_HDR) {
                let _ = int_child_at(&buf, 7, &l, l.n);
            }
        }
    }

    /// Odwołanie o złej długości dla swojego rodzaju jest odrzucane już przy odczycie komórki,
    /// bo później kod czyta z niego pola o stałych pozycjach.
    #[test]
    fn malformed_value_references_are_rejected() {
        let cases = [
            (Payload::Packed(vec![9; 8]), PACKED_FLAG | 3),
            (Payload::Packed(vec![9; 8]), PACKED_FLAG | 4),
            (Payload::Overflow { len: 5000, first: 3, raw: 0 }, OVERFLOW_FLAG | PACKED_FLAG | 12),
            (Payload::Overflow { len: 5000, first: 3, raw: 9000 }, OVERFLOW_FLAG | 16),
        ];
        for (val, bad) in cases {
            let mut buf = [0u8; PAGE_SIZE];
            Node::Leaf { keys: vec![b"k".to_vec()], vals: vec![val] }.encode(&mut buf);
            assert!(Node::decode(&buf, 7).is_ok());
            let cell = get_u16(&buf, 24) as usize;
            put_u16(&mut buf, cell + 2, bad);
            assert!(matches!(Node::decode(&buf, 7), Err(Error::Corruption(_))), "{bad:#x}");
        }
    }

    /// Wielo-poziomowy `Scan` (w przód i w tył, wszystkie rodzaje granic, wartości inline,
    /// skompresowane i przepełnienia) oraz `BTree::get_with` i `last_key`.
    #[test]
    fn scan_bounds_reverse_packed_and_overflow() {
        let dir = std::env::temp_dir().join(format!("jadeite-scan-test-{}", std::process::id()));
        let path = dir.with_extension("jdt");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let db = crate::Db::open_with(&path, crate::Options { compression: true, ..crate::Options::default() }).unwrap();

        // 400 wpisów: wystarczająco dużo na wielopoziomowe B+drzewo (wiele liści + strony wewnętrzne)
        let mut expected = Vec::new();
        let mut tx = db.begin().unwrap();
        for i in 0u32..400 {
            let k = format!("k-{i:04}").into_bytes();
            let v = match i % 4 {
                0 => format!("inline-{i}").into_bytes(),
                1 => b"compressible-block-".repeat(40), // packed inline
                2 => (0..6000).map(|j| ((i as usize * 31 + j * 17) & 0xff) as u8).collect(), // overflow raw
                _ => b"compressible-overflow-".repeat(400), // overflow packed
            };
            tx.put(&k, &v).unwrap();
            expected.push((k, v));
        }
        tx.commit().unwrap();

        let snap = db.pager.snapshot();
        let mut view = snap.view();

        // last_key i get_with na wszystkich wariantach (inline, packed, overflow raw/packed, brak)
        assert_eq!(BTree::new(&mut view, Root::Kv).last_key().unwrap(), Some(expected.last().unwrap().0.clone()));
        for (k, v) in expected.iter().take(16) {
            let got = BTree::new(&mut view, Root::Kv).get_with(k, |b| Ok(b.to_vec())).unwrap();
            assert_eq!(got.as_ref(), Some(v));
        }
        assert_eq!(BTree::new(&mut view, Root::Kv).get_with(b"missing", |b| Ok(b.len())).unwrap(), None);

        // Wszystkie kombinacje granic w przód i w tył
        let bounds = [
            (Bound::Unbounded, Bound::Unbounded, 0, 400),
            (Bound::Included(b"k-0050".to_vec()), Bound::Included(b"k-0250".to_vec()), 50, 251),
            (Bound::Excluded(b"k-0050".to_vec()), Bound::Excluded(b"k-0250".to_vec()), 51, 250),
            (Bound::Included(b"k-0100x".to_vec()), Bound::Excluded(b"k-0105".to_vec()), 101, 105),
            (Bound::Excluded(b"k-0399".to_vec()), Bound::Unbounded, 400, 400),
            (Bound::Included(b"k-0200".to_vec()), Bound::Included(b"k-0100".to_vec()), 0, 0),
        ];
        for (lo, hi, from, to) in bounds {
            let mut fwd = Scan::new(Root::Kv, lo.clone(), hi.clone());
            let mut got_fwd = Vec::new();
            while let Some(item) = fwd.next_entry(&mut view, |k, v| Ok((k.to_vec(), v.to_vec()))) {
                got_fwd.push(item.unwrap());
            }
            assert_eq!(got_fwd, expected[from..to]);

            let mut rev = Scan::new(Root::Kv, lo, hi).reversed();
            let mut got_rev = Vec::new();
            while let Some(item) = rev.next_entry(&mut view, |k, v| Ok((k.to_vec(), v.to_vec()))) {
                got_rev.push(item.unwrap());
            }
            got_rev.reverse();
            assert_eq!(got_rev, expected[from..to]);
        }

        drop(view);
        drop(snap);
        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    }

    /// Cykliczny węzeł wewnętrzny w uszkodzonym B+drzewie (dziecko wskazuje z powrotem na korzeń)
    /// musi w `Scan::next_leaf` zwrócić `Error::Corruption`, a nie zapętlić się do OOM.
    /// Porównanie od wspólnego początku daje to samo co zwykłe, dla każdego dozwolonego `from`, a wyszukiwanie – to samo co `Vec`.
    /// Szukanie z zapamiętanym węzłem daje to samo co od korzenia: klucze po kolei, w losowej kolejności i nieistniejące,
    /// także przed pierwszym i za ostatnim w całym drzewie.
    #[test]
    fn get_near_matches_get() {
        let db = crate::Db::memory().unwrap();
        // długie klucze: po kilkanaście na węzeł, więc drzewo ma kilka poziomów
        let key = |i: u64| format!("{}{i:06}{}", "a".repeat(i as usize % 7 % 2 * 3), "z".repeat(300)).into_bytes();
        let mut tx = db.begin().unwrap();
        for i in (0..6000).step_by(2) {
            tx.put(&key(i), &i.to_le_bytes()).unwrap();
        }
        tx.commit().unwrap();
        let snap = db.pager.snapshot();
        let mut view = snap.view();
        let mut rng = Rng(0xABCD_EF01_2345_6789);
        let (mut near, mut reused) = (Near::default(), 0);
        let mut at = 0;
        for step in 0..40_000 {
            at = match step / 1000 % 4 {
                0 => (at + rng.below(5)) % 6002,
                1 => (at + 6001) % 6002,
                _ => rng.below(6002),
            };
            let before = near.node;
            let found = BTree::new(&mut view, Root::Kv).get_near(&key(at), &mut near, |v| Ok(v.to_vec())).unwrap();
            assert_eq!(found, (at < 6000 && at % 2 == 0).then(|| at.to_le_bytes().to_vec()), "{at}");
            reused += usize::from(before == near.node);
        }
        assert!(near.node != 0 && (5_000..39_000).contains(&reused), "{reused}");
        for k in [&b""[..], b"\xFF"] {
            assert_eq!(BTree::new(&mut view, Root::Kv).get_near(k, &mut near, |v| Ok(v.len())).unwrap(), None);
        }
        // drzewo z samym liściem nie ma węzła do zapamiętania
        let small = crate::Db::memory().unwrap();
        small.put(b"a", b"1").unwrap();
        let snap = small.pager.snapshot();
        let mut none = Near::default();
        for _ in 0..2 {
            assert_eq!(BTree::new(snap.view(), Root::Kv).get_near(b"a", &mut none, |v| Ok(v.len())).unwrap(), Some(1));
        }
        assert_eq!(none.node, 0);
    }

    /// Przy kluczach rozrzuconych po całym drzewie próby szybko rzedną, a pojedyncze chybienie ani późniejsze trafienia niczego nie wyłączają.
    #[test]
    fn near_gives_up_on_scattered_keys() {
        let tries = |near: &mut Near, n: usize, hit: &dyn Fn(usize) -> bool| {
            (0..n).filter(|&i| near.worth_trying() && { near.tried(hit(i)); true }).count()
        };
        let mut near = Near { node: 1, ..Near::default() };
        assert!(tries(&mut near, 20, &|_| false) <= 4);
        assert!(tries(&mut near, 100_000, &|_| false) < 2_000);
        // wiersze znów leżą obok siebie: najdalej po 64 pominiętych wraca do prób przy każdym
        assert!(tries(&mut near, 1_000, &|_| true) >= 936);
        assert_eq!(tries(&mut near, 1_000, &|i| i % 3 != 0), 1_000);
    }

    #[test]
    fn compare_from_matches_plain_comparison() {
        let mut rng = Rng(0x1234_5678_9ABC_DEF1);
        // mało różnych bajtów i długości wokół 8 i 16: dużo wspólnych początków i kluczy będących początkiem innych
        let mut key = || -> Vec<u8> { (0..rng.next() % 20).map(|_| [0, 1, 255][(rng.next() % 16).min(2) as usize]).collect() };
        for _ in 0..20_000 {
            let (a, b) = (key(), key());
            let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
            for from in 0..=same {
                assert_eq!(compare_from(&a, &b, from), (a.cmp(&b), same), "{a:?} {b:?} from {from}");
            }
        }
        for _ in 0..500 {
            let mut keys: Vec<Vec<u8>> = (0..40).map(|_| key()).collect();
            keys.sort();
            keys.dedup();
            let (mut leaf, mut internal) = ([0u8; PAGE_SIZE], [0u8; PAGE_SIZE]);
            Node::Leaf { keys: keys.clone(), vals: keys.iter().map(|_| Payload::Inline(Vec::new())).collect() }.encode(&mut leaf);
            Node::Internal { keys: keys.clone(), children: (1..=keys.len() as u64 + 1).collect() }.encode(&mut internal);
            let l = Layout::read(&leaf, 1, LEAF_HDR).unwrap();
            for k in (0..20).map(|_| key()).chain(keys.iter().cloned()) {
                assert_eq!(leaf_search(&leaf, 1, &l, &k).unwrap(), keys.binary_search(&k));
                let at = keys.partition_point(|x| *x <= k);
                assert_eq!(raw_child(&internal, 1, &k).unwrap(), (at as u64 + 1, at, keys.len()));
            }
        }
    }

    /// Uszkodzony numer korzenia (0) to błąd, nie panika.
    #[test]
    fn insert_into_a_tree_without_root_is_corruption() {
        let db = crate::Db::memory().unwrap();
        let mut w = db.pager.begin().unwrap();
        assert!(matches!(BTree::new(&mut w, Root::Fixed(0)).insert(b"k", b"v"), Err(Error::Corruption(_))));
    }

    /// Zgadywanie miejsca z proporcji: zawsze ten sam wynik co zwykłe szukanie, rosnące numery w najwyżej 3 odczytach komórek,
    /// a przy najgorszym rozkładzie tylko kilka odczytów więcej niż przy dzieleniu na pół. Klucze nie po kolei nie mogą wywołać paniki.
    #[test]
    fn page_search_guesses_well_and_never_fails() {
        let mut rng = Rng(0x0020_4B55);
        let long = |n: u64| [b"prefix-".as_slice(), &n.to_be_bytes(), b"-end"].concat();
        for n in [0usize, 1, 2, 7, 8, 9, 35, 200] {
            let even: Vec<Vec<u8>> = (0..n as u64).map(|i| (1_000_000 + i).to_be_bytes().to_vec()).collect();
            let sparse: Vec<Vec<u8>> = (0..n as u64).map(|i| (i * 1000 + rng.next() % 1000).to_be_bytes().to_vec()).collect();
            let skewed: Vec<Vec<u8>> = (0..n.min(60) as u32).map(|i| (1u64 << i).to_be_bytes().to_vec()).collect();
            let text: Vec<Vec<u8>> = (0..n as u64).map(|i| long(i * i * i)).collect();
            for (name, keys) in [("even", &even), ("sparse", &sparse), ("skewed", &skewed), ("text", &text)] {
                let halves = keys.len().next_power_of_two().ilog2() as usize + 1;
                let between = keys.iter().flat_map(|k| [[k.as_slice(), b"\0"].concat(), k[..k.len() - 1].to_vec()]);
                for k in keys.iter().cloned().chain(between).chain([vec![], vec![0xFF; 20]]) {
                    let reads = std::cell::Cell::new(0);
                    let found = search_page(keys.len(), &k, |i| {
                        reads.set(reads.get() + 1);
                        Ok(keys[i].as_slice())
                    });
                    assert_eq!(found.unwrap(), keys.binary_search(&k), "{name} {n} {k:?}");
                    let most = if name == "even" && keys.contains(&k) && n >= GUESS_MIN { 3 } else if k.len() == GUESS_KEY { halves + 2 + GUESSES } else { halves };
                    assert!(reads.get() <= most, "{name} {n}: {} reads", reads.get());
                }
            }
        }
        for _ in 0..20_000 {
            let keys: Vec<Vec<u8>> = (0..rng.next() % 40).map(|_| (0..rng.next() % 10).map(|_| rng.next() as u8).collect()).collect();
            let k: Vec<u8> = (0..GUESS_KEY).map(|_| rng.next() as u8).collect();
            let at = search_page(keys.len(), &k, |i| Ok(keys[i].as_slice())).unwrap().unwrap_or_else(|i| i);
            assert!(at <= keys.len());
        }
    }

    #[test]
    fn cyclic_tree_scan_returns_corruption_instead_of_looping() {
        struct MemPages {
            header: crate::pager::Header,
            pages: Vec<PageBuf>,
        }
        impl PageRead for MemPages {
            fn read(&mut self, id: PageId) -> Result<&PageBuf> {
                self.pages.get(id as usize).ok_or_else(|| corrupt(id, "out of range"))
            }
            fn read_uncached(&mut self, id: PageId, dst: &mut PageBuf) -> Result<()> {
                *dst = *self.read(id)?;
                Ok(())
            }
            fn header(&self) -> &crate::pager::Header {
                &self.header
            }
        }
        let mut header = crate::pager::Header::new();
        header.page_count = 3;
        header.root = 1;
        let mut p1 = [0u8; PAGE_SIZE];
        let mut p2 = [0u8; PAGE_SIZE];
        // Strona 1 (Internal): child[0] = pusty liść 2, child[1] = 1 (cykl na siebie)
        Node::Internal { keys: vec![b"m".to_vec()], children: vec![2, 1] }.encode(&mut p1);
        Node::empty_leaf().encode(&mut p2);
        let mut src = MemPages { header, pages: vec![[0u8; PAGE_SIZE], p1, p2] };
        let mut fwd = Scan::new(Root::Kv, Bound::Unbounded, Bound::Unbounded);
        assert!(matches!(fwd.next(&mut src), Some(Err(Error::Corruption(_)))));

        // Lustrzany cykl dla skanu wstecz: child[0] = 1, child[1] = 2
        Node::Internal { keys: vec![b"m".to_vec()], children: vec![1, 2] }.encode(&mut src.pages[1]);
        let mut rev = Scan::new(Root::Kv, Bound::Unbounded, Bound::Unbounded).reversed();
        assert!(matches!(rev.next(&mut src), Some(Err(Error::Corruption(_)))));
    }

    #[test]
    fn stream_insert_and_get_reader_roundtrip() {
        use crate::SyncMode;
        use crate::pager::Pager;
        use crate::storage::sim::SimDisk;
        for compress in [false, true] {
            let disk = SimDisk::new(2);
            let pager = Pager::open(
                disk.file(0),
                disk.file(1),
                &crate::Options { cache_pages: 32, sync: SyncMode::Normal, compression: compress, ..Default::default() },
            )
            .unwrap();
            let mut w = pager.begin().unwrap();
            let mut tree = BTree::new(&mut w, Root::Kv);
            let inline = b"short inline value".to_vec();
            let big = b"streaming btree payload pattern 0123456789! ".repeat(14_000); // > 512 KiB
            let mut c1 = std::io::Cursor::new(&inline);
            let mut c2 = std::io::Cursor::new(&big);
            tree.insert_from(b"k1", &mut c1, inline.len()).unwrap();
            tree.insert_from(b"k2", &mut c2, big.len()).unwrap();
            // nadpisanie istniejącego klucza strumieniowego
            let replaced = b"replaced stream value!".repeat(15_000);
            let mut c3 = std::io::Cursor::new(&replaced);
            tree.insert_from(b"k2", &mut c3, replaced.len()).unwrap();
            tree.check(&mut Checker::default()).unwrap();
            w.commit().unwrap();

            let snap = pager.snapshot();
            let mut r = snap.view();
            let mut tree = BTree::new(&mut r, Root::Kv);
            for (k, expected) in [(b"k1".as_slice(), inline.as_slice()), (b"k2".as_slice(), replaced.as_slice())] {
                let mut reader = tree.get_reader(k).unwrap().unwrap();
                assert_eq!(reader.len(), expected.len());
                let mut got = Vec::new();
                std::io::Read::read_to_end(&mut reader, &mut got).unwrap();
                assert_eq!(got, expected);
                assert_eq!(tree.get(k).unwrap().unwrap(), expected);
            }
            assert!(tree.get_reader(b"missing").unwrap().is_none());
        }
    }
}
