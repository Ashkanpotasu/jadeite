//! Indeks HNSW (8d2b): przybliżone wyszukiwanie najbliższych sąsiadów jak w pgvector
//! (`CREATE INDEX ... USING hnsw (v vector_l2_ops) WITH (m = 16, ef_construction = 64)`).
//!
//! HNSW (Hierarchical Navigable Small World) to graf w warstwach: warstwa 0 ma wszystkie wektory,
//! każda wyższa – coraz mniej (jak pociąg ekspresowy nad osobowym). Szukanie zaczyna się w punkcie
//! wejścia na najwyższej warstwie, schodzi zachłannie w dół i na warstwie 0 przegląda `ef_search`
//! najlepszych kandydatów. Wynik jest przybliżony, jak w pgvector.
//!
//! Graf leży na **własnych stronach** (nie we wpisach B+drzewa), ale zapisywanych przez pager,
//! więc WAL, MVCC, szyfrowanie i kopia zapasowa działają bez zmian. Format (plik w wersji 16):
//!
//! ```text
//! strona główna (typ 7, numer w katalogu):
//!   24 punkt wejścia u64 (0 = pusty indeks) | 32 jego warstwa u8
//!   40 pierwsza strona węzłów u64 | 48 strona do wstawiania u64 | 56 stos pustych stron węzłów u64
//!   64 liczba węzłów u64 | 72 korzeń B+drzewa „klucz wiersza → węzeł” u64
//! strona węzłów (typ 8):
//!   6 liczba slotów u16 | 16 początek obszaru rekordów u16 | 18 bajty w dziurach u16
//!   24 następna strona węzłów u64 | 32 następna pusta strona (stos) u64 | 40 sloty u16 (0 = wolny), najwyżej 255
//! rekord węzła:
//!   0 warstwa L u8 | 1 flagi u8 (1 = wektor w łańcuchu przepełnienia) | 2 długość klucza u16 | 4 długość wektora u32
//!   8 liczby sąsiadów na warstwach 0..=L, po u8
//!   sąsiedzi: warstwa 0 – miejsce na 2·m, każda wyższa – na m; odwołanie 6 B = (strona << 8 | slot) LE
//!   klucz wiersza | wektor (postać indeksu) albo numer pierwszej strony łańcucha u64
//! ```
//!
//! Postać wektora w indeksie: `vector` – f32 LE, `halfvec` – f16 LE, `sparsevec` – `[wymiar u32][nnz u32]
//! [numery u32…][wartości f32…]`, bity – `[liczba bitów u32][bajty]`. Dla klas `*_cosine_ops` wektor jest
//! znormalizowany (jak w pgvector), a odległością jest wtedy ujemny iloczyn skalarny – ta sama kolejność.
//!
//! Usuwanie (decyzja właściciela: od razu, bez VACUUM): węzeł znika z grafu, a sąsiedzi, którzy na niego
//! wskazywali, dostają nowych sąsiadów spośród jego sąsiadów. Odwołanie, które mimo to zostało (od węzła spoza
//! sąsiedztwa), wskazuje na wolny slot (pomijany) albo na nowy węzeł w tym slocie – to tylko dodatkowa krawędź
//! grafu. Strony węzłów wracają do pliku przy `VACUUM` (przebudowa grafu z dziurami), `DROP INDEX` i `DELETE` bez `WHERE` ([`clear`]).

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap, HashSet};

use super::ast::Name;
use super::catalog::Index;
use super::settings::{self, IterativeScan};
use super::types::{DataType, Value};
use super::vecfn::VecFn;
use super::vector::{self as vecs, Kind, f32_to_half, half_to_f32};
use crate::btree::{BTree, Checker, Iter, Root, Source};
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::overflow;
use crate::page::*;
use crate::pager::{PageRead, PageWrite};

mod build;
pub use build::{Builder, StagedGraph};

// ---------------------------------------------------------------- klasy operatorów i parametry

/// Klasa operatorów: typ i odległość (nazwy jak w pgvector).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ops {
    VectorL2 = 1,
    VectorIp,
    VectorCosine,
    VectorL1,
    HalfL2,
    HalfIp,
    HalfCosine,
    HalfL1,
    SparseL2,
    SparseIp,
    SparseCosine,
    SparseL1,
    BitHamming,
    BitJaccard,
}

const ALL: [Ops; 14] = [
    Ops::VectorL2,
    Ops::VectorIp,
    Ops::VectorCosine,
    Ops::VectorL1,
    Ops::HalfL2,
    Ops::HalfIp,
    Ops::HalfCosine,
    Ops::HalfL1,
    Ops::SparseL2,
    Ops::SparseIp,
    Ops::SparseCosine,
    Ops::SparseL1,
    Ops::BitHamming,
    Ops::BitJaccard,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Vector,
    Half,
    Sparse,
    Bit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Metric {
    L2,
    Ip,
    Cosine,
    L1,
    Hamming,
    Jaccard,
}

impl Ops {
    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(c: u8) -> Option<Ops> {
        ALL.get(usize::from(c).wrapping_sub(1)).copied()
    }

    pub fn by_name(name: &str) -> Option<Ops> {
        ALL.into_iter().find(|o| o.name() == name)
    }

    fn family(self) -> Family {
        match self.code() {
            1..=4 => Family::Vector,
            5..=8 => Family::Half,
            9..=12 => Family::Sparse,
            _ => Family::Bit,
        }
    }

    fn metric(self) -> Metric {
        match self {
            Ops::BitHamming => Metric::Hamming,
            Ops::BitJaccard => Metric::Jaccard,
            o => [Metric::L2, Metric::Ip, Metric::Cosine, Metric::L1][usize::from(o.code() - 1) % 4],
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Ops::VectorL2 => "vector_l2_ops",
            Ops::VectorIp => "vector_ip_ops",
            Ops::VectorCosine => "vector_cosine_ops",
            Ops::VectorL1 => "vector_l1_ops",
            Ops::HalfL2 => "halfvec_l2_ops",
            Ops::HalfIp => "halfvec_ip_ops",
            Ops::HalfCosine => "halfvec_cosine_ops",
            Ops::HalfL1 => "halfvec_l1_ops",
            Ops::SparseL2 => "sparsevec_l2_ops",
            Ops::SparseIp => "sparsevec_ip_ops",
            Ops::SparseCosine => "sparsevec_cosine_ops",
            Ops::SparseL1 => "sparsevec_l1_ops",
            Ops::BitHamming => "bit_hamming_ops",
            Ops::BitJaccard => "bit_jaccard_ops",
        }
    }

    /// Czy klasa przyjmuje typ (`bit varying` jak w PostgreSQL – binarnie zgodny z `bit`).
    pub fn accepts(self, ty: DataType) -> bool {
        let ty = ty.storage_type();
        matches!(
            (self.family(), ty),
            (Family::Vector, DataType::Vector(_))
                | (Family::Half, DataType::HalfVec(_))
                | (Family::Sparse, DataType::SparseVec(_))
                | (Family::Bit, DataType::Bit(_) | DataType::VarBit(_))
        )
    }

    /// Operator odległości, który indeks przyspiesza w `ORDER BY ... LIMIT`.
    pub fn distance(self) -> VecFn {
        match self.metric() {
            Metric::L2 => VecFn::L2,
            Metric::Ip => VecFn::NegInner,
            Metric::Cosine => VecFn::Cosine,
            Metric::L1 => VecFn::L1,
            Metric::Hamming => VecFn::Hamming,
            Metric::Jaccard => VecFn::Jaccard,
        }
    }

    /// Czy wartość zapytania jest typu tej klasy.
    fn takes(self, v: &Value) -> bool {
        matches!(
            (self.family(), v),
            (Family::Vector, Value::Vector(_)) | (Family::Half, Value::HalfVec(_)) | (Family::Sparse, Value::SparseVec(_)) | (Family::Bit, Value::Bit(_))
        )
    }
}

/// Indeks HNSW w opisie tabeli: klasa operatorów i parametry z `WITH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    pub ops: Ops,
    /// Liczba sąsiadów na warstwie (na warstwie 0 – dwa razy tyle), 2..=100.
    pub m: u8,
    /// Liczba kandydatów przy budowie, 4..=1000, ≥ 2·m.
    pub ef_construction: u16,
}

impl Spec {
    /// Zapis w opisie tabeli: `[klasa u8][m u8][ef_construction u16 LE]`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.ops.code());
        out.push(self.m);
        out.extend(self.ef_construction.to_le_bytes());
    }

    pub fn decode(b: [u8; 4]) -> Option<Spec> {
        let spec = Spec { ops: Ops::from_code(b[0])?, m: b[1], ef_construction: u16::from_le_bytes([b[2], b[3]]) };
        let ok = (2..=100).contains(&spec.m) && (4..=1000).contains(&spec.ef_construction) && spec.ef_construction >= 2 * u16::from(spec.m);
        ok.then_some(spec)
    }

    fn m(&self) -> usize {
        usize::from(self.m)
    }

    /// Miejsce na sąsiadów na warstwie.
    fn capacity(&self, layer: usize) -> usize {
        if layer == 0 { 2 * self.m() } else { self.m() }
    }
}

/// Parametry `WITH (m = 16, ef_construction = 64)` – komunikaty jak w PostgreSQL z pgvector.
pub fn options(ops: Ops, with: &[(Name, Option<String>)]) -> Result<Spec> {
    let (mut m, mut ef) = (None, None);
    for (name, value) in with {
        let key = name.text.to_lowercase();
        let (slot, min, max) = match key.as_str() {
            "m" => (&mut m, 2, 100),
            "ef_construction" => (&mut ef, 4, 1000),
            _ => return Err(sql_err_at("22023", format!("unrecognized parameter \"{}\"", name.text), name.pos)),
        };
        if slot.is_some() {
            return Err(sql_err_at("22023", format!("parameter \"{key}\" specified more than once"), name.pos));
        }
        let text = value.as_deref().unwrap_or("true");
        let Some(v) = settings::parse_int(text) else {
            return Err(sql_err_at("22023", format!("invalid value for integer option \"{key}\": {text}"), name.pos));
        };
        if v < min || v > max {
            let mut e = sql_err_at("22023", format!("value {text} out of bounds for option \"{key}\""), name.pos);
            if let Error::Sql(s) = &mut e {
                s.detail = Some(format!("Valid values are between \"{min}\" and \"{max}\"."));
            }
            return Err(e);
        }
        *slot = Some(v);
    }
    let m = m.unwrap_or(16);
    let ef = ef.unwrap_or(64);
    if ef < 2 * m {
        return Err(sql_err("22023", "ef_construction must be greater than or equal to 2 * m"));
    }
    Ok(Spec { ops, m: m as u8, ef_construction: ef as u16 })
}

/// Największy wymiar kolumny w indeksie (jak w pgvector: wektor musi zmieścić się na stronie PostgreSQL).
fn max_dimensions(family: Family) -> u32 {
    match family {
        Family::Vector => 2000,
        Family::Half => 4000,
        Family::Sparse => 1_000_000_000,
        Family::Bit => 64_000,
    }
}

/// Najwięcej niezerowych elementów `sparsevec` w indeksie.
const MAX_NNZ: usize = 1000;

/// Czy kolumnę (albo wyrażenie) typu `ty` da się zindeksować – błędy jak w pgvector.
pub fn check_type(ops: Ops, ty: DataType) -> Result<()> {
    let ty = ty.storage_type();
    if matches!(ty, DataType::VarBit(_)) {
        return Err(sql_err("XX000", "type not supported for hnsw index"));
    }
    let dims = match ty {
        DataType::Vector(n) | DataType::HalfVec(n) | DataType::SparseVec(n) | DataType::Bit(n) => n,
        _ => None,
    };
    let Some(dims) = dims else { return Err(sql_err("XX000", "column does not have dimensions")) };
    let max = max_dimensions(ops.family());
    if dims > max {
        return Err(sql_err("XX000", format!("column cannot have more than {max} dimensions for hnsw index")));
    }
    Ok(())
}

// ---------------------------------------------------------------- wektory w indeksie

/// Wektor do liczenia odległości (zapytanie albo węzeł).
#[derive(Debug, Clone)]
enum Point {
    /// `vector` i `halfvec` (po zamianie na f32).
    Dense(Vec<f32>),
    Sparse { dim: u32, idx: Vec<u32>, val: Vec<f32> },
    Bits { len: u32, bytes: Vec<u8> },
}

impl Point {
    /// Przybliżony rozmiar w pamięci (limit pamięci skanu iteracyjnego).
    fn bytes(&self) -> usize {
        match self {
            Point::Dense(v) => v.len() * 4,
            Point::Sparse { idx, .. } => idx.len() * 8,
            Point::Bits { bytes, .. } => bytes.len(),
        }
    }
}

/// Wartość jako punkt klasy `ops`. `None` = wartość poza indeksem (NULL; wektor zerowy w `*_cosine_ops`).
fn point(ops: Ops, v: &Value) -> Result<Option<Point>> {
    let mut p = match v {
        Value::Null => return Ok(None),
        _ if !ops.takes(v) => return Err(sql_err("XX000", format!("unexpected value for operator class {}", ops.name()))),
        Value::Vector(v) => Point::Dense(v.values().to_vec()),
        Value::HalfVec(v) => Point::Dense(v.to_f32()),
        Value::SparseVec(v) => Point::Sparse { dim: v.dim() as u32, idx: v.indices().to_vec(), val: v.values().to_vec() },
        Value::Bit(b) => Point::Bits { len: b.len() as u32, bytes: b.bytes().to_vec() },
        _ => return Ok(None),
    };
    if ops.metric() == Metric::Cosine {
        let values = match &mut p {
            Point::Dense(v) => v,
            Point::Sparse { val, .. } => val,
            Point::Bits { .. } => return Ok(Some(p)),
        };
        let norm = values.iter().map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>().sqrt();
        if norm == 0.0 {
            return Ok(None);
        }
        values.iter_mut().for_each(|x| *x = (f64::from(*x) / norm) as f32);
    }
    Ok(Some(p))
}

/// Postać wektora zapisywana w węźle.
fn encode(ops: Ops, p: &Point) -> Vec<u8> {
    let mut out = Vec::new();
    match p {
        Point::Dense(v) if ops.family() == Family::Half => v.iter().for_each(|x| out.extend(f32_to_half(*x).to_le_bytes())),
        Point::Dense(v) => v.iter().for_each(|x| out.extend(x.to_le_bytes())),
        Point::Sparse { dim, idx, val } => {
            out.extend(dim.to_le_bytes());
            out.extend((idx.len() as u32).to_le_bytes());
            idx.iter().for_each(|i| out.extend(i.to_le_bytes()));
            val.iter().for_each(|x| out.extend(x.to_le_bytes()));
        }
        Point::Bits { len, bytes } => {
            out.extend(len.to_le_bytes());
            out.extend(bytes);
        }
    }
    out
}

fn corrupt(what: &str) -> Error {
    Error::Corruption(format!("hnsw index: {what}"))
}

fn f32s(b: &[u8]) -> impl Iterator<Item = f32> + '_ {
    b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
}

fn u32s(b: &[u8]) -> impl Iterator<Item = u32> + '_ {
    b.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
}

/// Rzadki wektor zapisany w węźle: (wymiar, numery, wartości) po sprawdzeniu długości.
fn sparse_parts(b: &[u8]) -> Result<(u32, &[u8], &[u8])> {
    if b.len() < 8 {
        return Err(corrupt("short sparse vector"));
    }
    let nnz = u32::from_le_bytes([b[4], b[5], b[6], b[7]]) as usize;
    if nnz.checked_mul(8).and_then(|n| n.checked_add(8)) != Some(b.len()) {
        return Err(corrupt("bad sparse vector length"));
    }
    Ok((u32::from_le_bytes([b[0], b[1], b[2], b[3]]), &b[8..8 + nnz * 4], &b[8 + nnz * 4..]))
}

/// Punkt z postaci zapisanej w węźle.
fn decode(ops: Ops, b: &[u8]) -> Result<Point> {
    Ok(match ops.family() {
        Family::Vector if b.len().is_multiple_of(4) => Point::Dense(f32s(b).collect()),
        Family::Half if b.len().is_multiple_of(2) => Point::Dense(b.as_chunks::<2>().0.iter().map(|c| half_to_f32(u16::from_le_bytes([c[0], c[1]]))).collect()),
        Family::Sparse => {
            let (dim, idx, val) = sparse_parts(b)?;
            Point::Sparse { dim, idx: u32s(idx).collect(), val: f32s(val).collect() }
        }
        Family::Bit if b.len() >= 4 => {
            let len = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            if (len as usize).div_ceil(8) != b.len() - 4 {
                return Err(corrupt("bad bit string length"));
            }
            Point::Bits { len, bytes: b[4..].to_vec() }
        }
        _ => return Err(corrupt("bad vector length")),
    })
}

/// Postać wpisu indeksu dla wartości kolumny (`None` = wiersz poza indeksem).
pub fn entry_value(ops: Ops, v: &Value) -> Result<Option<Vec<u8>>> {
    Ok(point(ops, v)?.map(|p| encode(ops, &p)))
}

/// Odległość wektorów gęstych: `x` (punkt zapytania) i elementy zapisane w węźle (`conv` zamienia bajty na liczbę).
/// Osiem sum częściowych zamiast jednej po kolei – procesor liczy je równolegle (SIMD). Kolejność dodawania różni
/// się od operatora SQL, ale odległość w grafie służy tylko do wyboru kandydatów: wartość, po której wiersze są
/// sortowane na wyjściu, liczy wykonanie zapytania z wiersza.
fn dense<const N: usize>(metric: Metric, x: &[f32], b: &[[u8; N]], conv: impl Fn(&[u8; N]) -> f32) -> f32 {
    fn run<const N: usize>(x: &[f32], b: &[[u8; N]], conv: impl Fn(&[u8; N]) -> f32, f: impl Fn(f32, f32) -> f32) -> f32 {
        let mut acc = [0f32; 8];
        let (xs, xr) = x.as_chunks::<8>();
        let (bs, br) = b.as_chunks::<8>();
        for (xc, bc) in xs.iter().zip(bs) {
            for i in 0..8 {
                acc[i] += f(xc[i], conv(&bc[i]));
            }
        }
        for (a, c) in xr.iter().zip(br) {
            acc[0] += f(*a, conv(c));
        }
        ((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7]))
    }
    match metric {
        Metric::L2 => run(x, b, conv, |a, b| (a - b) * (a - b)),
        Metric::L1 => run(x, b, conv, |a, b| (a - b).abs()),
        _ => -run(x, b, conv, |a, b| a * b),
    }
}

/// Odległość punktu `a` od wektora zapisanego w węźle (mniejsza = bliżej). Dla L2 – kwadrat odległości,
/// dla iloczynu skalarnego i cosinusa – ujemny iloczyn: ta sama kolejność co operator.
fn distance(ops: Ops, a: &Point, b: &[u8]) -> Result<f64> {
    let dims = |kind: Kind, x: usize, y: usize| vecs::check_same(kind, y, x);
    let metric = ops.metric();
    Ok(match (ops.family(), a) {
        (Family::Vector, Point::Dense(x)) => {
            let (chunks, rest) = b.as_chunks::<4>();
            if !rest.is_empty() {
                return Err(corrupt("bad vector length"));
            }
            dims(Kind::Vector, x.len(), chunks.len())?;
            f64::from(dense(metric, x, chunks, |c| f32::from_le_bytes(*c)))
        }
        (Family::Half, Point::Dense(x)) => {
            let (chunks, rest) = b.as_chunks::<2>();
            if !rest.is_empty() {
                return Err(corrupt("bad halfvec length"));
            }
            dims(Kind::HalfVec, x.len(), chunks.len())?;
            f64::from(dense(metric, x, chunks, |c| half_to_f32(u16::from_le_bytes(*c))))
        }
        (Family::Sparse, Point::Sparse { dim, idx, val }) => {
            let (bdim, bidx, bval) = sparse_parts(b)?;
            dims(Kind::SparseVec, *dim as usize, bdim as usize)?;
            let bidx = bidx.as_chunks::<4>().0;
            let bval = bval.as_chunks::<4>().0;
            let (mut i, mut j, mut d) = (0, 0, 0.0f32);
            let mut add = |x: f32, y: f32| {
                d += match metric {
                    Metric::L2 => (x - y) * (x - y),
                    Metric::L1 => (x - y).abs(),
                    _ => -(x * y),
                }
            };
            while i < idx.len() || j < bidx.len() {
                match (idx.get(i), bidx.get(j).map(|c| u32::from_le_bytes(*c))) {
                    (Some(x), Some(y)) if *x == y => {
                        add(val[i], f32::from_le_bytes(bval[j]));
                        i += 1;
                        j += 1;
                    }
                    (Some(x), Some(y)) if *x > y => {
                        add(0.0, f32::from_le_bytes(bval[j]));
                        j += 1;
                    }
                    (Some(_), _) => {
                        add(val[i], 0.0);
                        i += 1;
                    }
                    (None, _) => {
                        add(0.0, f32::from_le_bytes(bval[j]));
                        j += 1;
                    }
                }
            }
            f64::from(d)
        }
        (Family::Bit, Point::Bits { len, bytes }) => {
            if b.len() < 4 {
                return Err(corrupt("short bit string"));
            }
            let blen = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            if blen != *len {
                return Err(sql_err("22000", format!("different bit lengths {blen} and {len}")));
            }
            let other = &b[4..];
            if other.len() != bytes.len() {
                return Err(corrupt("bad bit string length"));
            }
            let (mut ab, mut aa, mut bb, mut x) = (0u64, 0u64, 0u64, 0u64);
            let (ac, ar) = bytes.as_chunks::<8>();
            let (bc, br) = other.as_chunks::<8>();
            for (pc, qc) in ac.iter().zip(bc) {
                let p = u64::from_ne_bytes(*pc);
                let q = u64::from_ne_bytes(*qc);
                x += u64::from((p ^ q).count_ones());
                ab += u64::from((p & q).count_ones());
                aa += u64::from(p.count_ones());
                bb += u64::from(q.count_ones());
            }
            for (p, q) in ar.iter().zip(br) {
                x += u64::from((p ^ q).count_ones());
                ab += u64::from((p & q).count_ones());
                aa += u64::from(p.count_ones());
                bb += u64::from(q.count_ones());
            }
            match metric {
                Metric::Hamming => x as f64,
                _ if ab == 0 => 1.0,
                _ => 1.0 - ab as f64 / (aa + bb - ab) as f64,
            }
        }
        _ => return Err(corrupt("vector of another type")),
    })
}

// ---------------------------------------------------------------- strony

const OFF_ENTRY: usize = 24;
const OFF_ENTRY_LEVEL: usize = 32;
const OFF_FIRST: usize = 40;
const OFF_INSERT: usize = 48;
const OFF_EMPTY: usize = 56;
const OFF_COUNT: usize = 64;
const OFF_MAP: usize = 72;

/// Korzeń drzewa „klucz wiersza → węzeł” ze strony głównej; `None`, gdy to nie jest strona główna indeksu.
pub(crate) fn map_in_meta(page: &PageBuf) -> Option<PageId> {
    (page[OFF_TYPE] == PageType::HnswMeta as u8).then(|| get_u64(&page[..], OFF_MAP))
}

const OFF_SLOT_COUNT: usize = 6;
const OFF_START: usize = 16;
const OFF_DEAD: usize = 18;
const OFF_NEXT: usize = 24;
const OFF_NEXT_EMPTY: usize = 32;
const SLOTS: usize = 40;
const MAX_SLOTS: usize = 255;
/// Największy rekord: pusta strona z jednym slotem.
const MAX_RECORD: usize = PAGE_SIZE - SLOTS - 2;
const REF_LEN: usize = 6;
/// Rekord: nagłówek przed liczbami sąsiadów.
const RECORD_HEADER: usize = 8;
const IN_OVERFLOW: u8 = 1;
/// Gdy para z nowym węzłem nie wskazuje zbędnego sąsiada, z pozostałymi porównywanych jest tylu najdalszych ([`Graph::connect`]).
/// Najdalszy to często jedyny most do odległej grupy; bez tego sprawdzenia wypadałby zawsze on. Więcej niż 2 nic nie poprawiało.
const CHECKED_FURTHEST: usize = 2;
/// Ile razy z rzędu krawędź może przejść na bliższego sąsiada ([`Graph::link`]).
const MAX_HANDOVERS: usize = 8;
/// Po tylu przekazaniach węzeł oddaje miejsce sąsiada, do którego prowadzi inna droga: dłuższe łańcuchy są wolne, a niczego nie poprawiają.
const QUICK_HANDOVERS: usize = 2;

/// Odwołanie do węzła: strona << 8 | slot.
type Ref = u64;

/// Zbiór odwiedzonych węzłów. Klucz to numer węzła, nie dane z zewnątrz, więc wystarcza mnożenie przez stałą
/// (domyślny SipHash, odporny na złośliwe klucze, był tu widoczny w profilu budowy indeksu).
type Visited = HashSet<Ref, std::hash::BuildHasherDefault<RefHasher>>;

#[derive(Default)]
struct RefHasher(u64);

impl std::hash::Hasher for RefHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(*b)).wrapping_mul(0x51_7C_C1_B7_27_22_0A_95);
        }
    }

    fn write_u64(&mut self, n: u64) {
        // górne bity iloczynu są najlepiej wymieszane, a hashbrown bierze z nich część
        self.0 = (n ^ self.0).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(26);
    }
}

fn make_ref(page: PageId, slot: usize) -> Ref {
    page << 8 | slot as u64
}

fn get_ref(b: &[u8], off: usize) -> Ref {
    let mut x = [0u8; 8];
    x[..REF_LEN].copy_from_slice(&b[off..off + REF_LEN]);
    u64::from_le_bytes(x)
}

fn put_ref(b: &mut [u8], off: usize, r: Ref) {
    b[off..off + REF_LEN].copy_from_slice(&r.to_le_bytes()[..REF_LEN]);
}

/// Stan indeksu ze strony głównej.
#[derive(Debug, Clone, Copy)]
struct Meta {
    entry: Ref,
    entry_level: usize,
    first: PageId,
    insert: PageId,
    empty: PageId,
    count: u64,
    map: PageId,
}

/// Położenie rekordu węzła na stronie (sprawdzone).
#[derive(Debug, Clone, Copy)]
struct Rec {
    off: usize,
    level: usize,
    key_len: usize,
    vec_len: usize,
    overflow: bool,
}

fn record_size(spec: &Spec, level: usize, key_len: usize, vec_part: usize) -> usize {
    RECORD_HEADER + (level + 1) + (2 * spec.m() + level * spec.m()) * REF_LEN + key_len + vec_part
}

impl Rec {
    fn vec_part(&self) -> usize {
        if self.overflow { 8 } else { self.vec_len }
    }

    fn size(&self, spec: &Spec) -> usize {
        record_size(spec, self.level, self.key_len, self.vec_part())
    }

    fn layer_start(&self, spec: &Spec, layer: usize) -> usize {
        let before = if layer == 0 { 0 } else { 2 * spec.m() + (layer - 1) * spec.m() };
        self.off + RECORD_HEADER + self.level + 1 + before * REF_LEN
    }

    fn key_start(&self, spec: &Spec) -> usize {
        self.layer_start(spec, self.level + 1)
    }

    fn vec_start(&self, spec: &Spec) -> usize {
        self.key_start(spec) + self.key_len
    }
}

/// Rekord w slocie `slot` strony węzłów; `None` = wolny slot.
fn record(buf: &PageBuf, id: PageId, slot: usize, spec: &Spec) -> Result<Option<Rec>> {
    let bad = |what: &str| Error::Corruption(format!("hnsw page {id}: {what}"));
    let n = usize::from(get_u16(buf, OFF_SLOT_COUNT));
    if n > MAX_SLOTS {
        return Err(bad("too many slots"));
    }
    if slot >= n {
        return Err(bad("reference to a missing slot"));
    }
    let off = usize::from(get_u16(buf, SLOTS + 2 * slot));
    if off == 0 {
        return Ok(None);
    }
    let start = usize::from(get_u16(buf, OFF_START));
    if off < start || start < SLOTS + 2 * n || off + RECORD_HEADER > PAGE_SIZE {
        return Err(bad("record outside the record area"));
    }
    let rec = Rec {
        off,
        level: usize::from(buf[off]),
        key_len: usize::from(get_u16(buf, off + 2)),
        vec_len: get_u32(buf, off + 4) as usize,
        overflow: buf[off + 1] & IN_OVERFLOW != 0,
    };
    if buf[off + 1] & !IN_OVERFLOW != 0 || off + rec.size(spec) > PAGE_SIZE || rec.vec_len == 0 {
        return Err(bad("bad record"));
    }
    for layer in 0..=rec.level {
        if usize::from(buf[off + RECORD_HEADER + layer]) > spec.capacity(layer) {
            return Err(bad("too many neighbors"));
        }
    }
    Ok(Some(rec))
}

/// Wynik szukania: odległość i węzeł; porządek po odległości (NaN na końcu), potem po węźle.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Cand {
    d: f64,
    r: Ref,
}

impl Eq for Cand {}

impl Ord for Cand {
    fn cmp(&self, o: &Self) -> Ordering {
        self.d.total_cmp(&o.d).then(self.r.cmp(&o.r))
    }
}

impl PartialOrd for Cand {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// Graf jednego indeksu nad źródłem stron.
struct Graph<P> {
    p: P,
    root: PageId,
    spec: Spec,
    meta: Meta,
}

fn spec_of(ix: &Index) -> Result<Spec> {
    ix.hnsw.ok_or_else(|| corrupt("not an hnsw index"))
}

impl<P: PageRead> Graph<P> {
    fn open(mut p: P, ix: &Index) -> Result<Graph<P>> {
        let spec = spec_of(ix)?;
        let buf = p.read(ix.root)?;
        if buf[OFF_TYPE] != PageType::HnswMeta as u8 {
            return Err(corrupt("root is not an hnsw page"));
        }
        let meta = Meta {
            entry: get_u64(buf, OFF_ENTRY),
            entry_level: usize::from(buf[OFF_ENTRY_LEVEL]),
            first: get_u64(buf, OFF_FIRST),
            insert: get_u64(buf, OFF_INSERT),
            empty: get_u64(buf, OFF_EMPTY),
            count: get_u64(buf, OFF_COUNT),
            map: get_u64(buf, OFF_MAP),
        };
        Ok(Graph { p, root: ix.root, spec, meta })
    }

    fn page(&mut self, id: PageId) -> Result<&PageBuf> {
        let buf = self.p.read(id)?;
        if buf[OFF_TYPE] != PageType::HnswNodes as u8 {
            return Err(Error::Corruption(format!("hnsw page {id}: wrong page type")));
        }
        Ok(buf)
    }

    fn rec(&mut self, r: Ref) -> Result<Option<Rec>> {
        let spec = self.spec;
        let (id, slot) = (r >> 8, (r & 0xFF) as usize);
        let buf = self.page(id)?;
        record(buf, id, slot, &spec)
    }

    /// Sąsiedzi węzła na warstwie (pusto, gdy węzła nie ma albo nie sięga tej warstwy).
    fn neighbors(&mut self, r: Ref, layer: usize) -> Result<Vec<Ref>> {
        let spec = self.spec;
        let (id, slot) = (r >> 8, (r & 0xFF) as usize);
        let buf = self.page(id)?;
        let Some(rec) = record(buf, id, slot, &spec)? else { return Ok(Vec::new()) };
        if layer > rec.level {
            return Ok(Vec::new());
        }
        let n = usize::from(buf[rec.off + RECORD_HEADER + layer]);
        let start = rec.layer_start(&spec, layer);
        Ok((0..n).map(|i| get_ref(buf, start + i * REF_LEN)).filter(|r| *r >> 8 != 0).collect())
    }

    fn key(&mut self, r: Ref) -> Result<Option<Vec<u8>>> {
        let spec = self.spec;
        let (id, slot) = (r >> 8, (r & 0xFF) as usize);
        let buf = self.page(id)?;
        let Some(rec) = record(buf, id, slot, &spec)? else { return Ok(None) };
        let at = rec.key_start(&spec);
        Ok(Some(buf[at..at + rec.key_len].to_vec()))
    }

    fn level(&mut self, r: Ref) -> Result<Option<usize>> {
        Ok(self.rec(r)?.map(|rec| rec.level))
    }

    /// Wektor węzła w postaci indeksu.
    fn stored(&mut self, r: Ref) -> Result<Option<Vec<u8>>> {
        let spec = self.spec;
        let (id, slot) = (r >> 8, (r & 0xFF) as usize);
        let buf = self.page(id)?;
        let Some(rec) = record(buf, id, slot, &spec)? else { return Ok(None) };
        let at = rec.vec_start(&spec);
        if !rec.overflow {
            return Ok(Some(buf[at..at + rec.vec_len].to_vec()));
        }
        let first = get_u64(buf, at);
        Ok(Some(overflow::read(&mut self.p, first, rec.vec_len as u32)?))
    }

    fn point_of(&mut self, r: Ref) -> Result<Option<Point>> {
        let ops = self.spec.ops;
        self.stored(r)?.map(|b| decode(ops, &b)).transpose()
    }

    /// Odległość punktu od węzła; `None` = wolny slot.
    fn dist(&mut self, q: &Point, r: Ref) -> Result<Option<f64>> {
        let spec = self.spec;
        let (id, slot) = (r >> 8, (r & 0xFF) as usize);
        let buf = self.page(id)?;
        let Some(rec) = record(buf, id, slot, &spec)? else { return Ok(None) };
        let at = rec.vec_start(&spec);
        if !rec.overflow {
            return distance(spec.ops, q, &buf[at..at + rec.vec_len]).map(Some);
        }
        let first = get_u64(buf, at);
        let bytes = overflow::read(&mut self.p, first, rec.vec_len as u32)?;
        distance(spec.ops, q, &bytes).map(Some)
    }

    /// Szukanie na jednej warstwie od punktów `eps` (już w `visited`): `ef` najbliższych, rosnąco.
    /// `discarded` zbiera węzły odrzucone – skan iteracyjny zaczyna od nich następną porcję.
    fn search_layer(
        &mut self,
        q: &Point,
        eps: &[Cand],
        ef: usize,
        layer: usize,
        visited: &mut Visited,
        mut discarded: Option<&mut BinaryHeap<Reverse<Cand>>>,
    ) -> Result<Vec<Cand>> {
        let mut c: BinaryHeap<Reverse<Cand>> = eps.iter().copied().map(Reverse).collect();
        let mut w: BinaryHeap<Cand> = eps.iter().copied().collect();
        while let Some(Reverse(cur)) = c.pop() {
            if w.peek().is_some_and(|f| cur.d > f.d) {
                break;
            }
            for e in self.neighbors(cur.r, layer)? {
                if !visited.insert(e) {
                    continue;
                }
                let Some(d) = self.dist(q, e)? else { continue };
                let cand = Cand { d, r: e };
                if w.len() < ef || w.peek().is_some_and(|f| cand < *f) {
                    c.push(Reverse(cand));
                    w.push(cand);
                    if w.len() > ef
                        && let Some(out) = w.pop()
                        && let Some(ds) = discarded.as_deref_mut()
                    {
                        ds.push(Reverse(out));
                    }
                } else if let Some(ds) = discarded.as_deref_mut() {
                    ds.push(Reverse(cand));
                }
            }
        }
        Ok(w.into_sorted_vec())
    }

    /// Punkt wejścia i zejście zachłanne do warstwy `to` (włącznie): punkty startu dla tej warstwy.
    fn descend(&mut self, q: &Point, to: usize) -> Result<Vec<Cand>> {
        let entry = self.meta.entry;
        let d = self.dist(q, entry)?.ok_or_else(|| corrupt("entry point is missing"))?;
        let mut eps = vec![Cand { d, r: entry }];
        for layer in (to + 1..=self.meta.entry_level).rev() {
            let mut visited: Visited = eps.iter().map(|c| c.r).collect();
            eps = self.search_layer(q, &eps, 1, layer, &mut visited, None)?;
            eps.truncate(1);
        }
        Ok(eps)
    }

    /// Wybór sąsiadów heurystyką z pgvector: kandydat odpada, gdy jest bliżej któregoś już wybranego
    /// niż punktu bazowego; odrzuconymi uzupełnia się listę do `lm` (keepPrunedConnections).
    fn select(&mut self, cands: Vec<Cand>, lm: usize) -> Result<Vec<Cand>> {
        if cands.len() <= lm {
            return Ok(cands);
        }
        let (mut r, mut pruned) = (Vec::with_capacity(lm), Vec::new());
        for c in cands {
            if r.len() >= lm {
                break;
            }
            let Some(pc) = self.point_of(c.r)? else { continue };
            let mut good = true;
            for x in &r {
                let x: &Cand = x;
                if self.dist(&pc, x.r)?.is_some_and(|d| d <= c.d) {
                    good = false;
                    break;
                }
            }
            if good { r.push(c) } else { pruned.push(c) }
        }
        for c in pruned {
            if r.len() >= lm {
                break;
            }
            r.push(c);
        }
        Ok(r)
    }

    /// Węzeł z najwyższą warstwą poza `except` (nowy punkt wejścia przy usuwaniu starego).
    fn top(&mut self, except: Ref) -> Result<Option<(Ref, usize)>> {
        let mut best: Option<(Ref, usize)> = None;
        let mut page = self.meta.first;
        let mut seen = 0u64;
        while page != 0 {
            seen += 1;
            if seen > self.p.header().page_count {
                return Err(corrupt("cycle in the page list"));
            }
            let spec = self.spec;
            let buf = self.page(page)?;
            let n = usize::from(get_u16(buf, OFF_SLOT_COUNT));
            for slot in 0..n.min(MAX_SLOTS) {
                if let Some(rec) = record(buf, page, slot, &spec)?
                    && make_ref(page, slot) != except
                    && best.is_none_or(|b| rec.level > b.1)
                {
                    best = Some((make_ref(page, slot), rec.level));
                }
            }
            page = get_u64(buf, OFF_NEXT);
        }
        Ok(best)
    }

    fn map_get(&mut self, key: &[u8]) -> Result<Option<Ref>> {
        match BTree::new(&mut self.p, Root::Fixed(self.meta.map)).get(key)? {
            Some(v) if v.len() == REF_LEN => Ok(Some(get_ref(&v, 0))),
            Some(_) => Err(corrupt("bad map entry")),
            None => Ok(None),
        }
    }
}

/// Warstwa nowego węzła: losowa jak w HNSW (P(≥ k) = m⁻ᵏ), ale wyznaczona skrótem klucza wiersza,
/// więc powtarzalna (testy, odtworzenie indeksu).
fn random_level(key: &[u8], m: usize) -> usize {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    let u = ((h >> 11) as f64 + 1.0) / (1u64 << 53) as f64;
    (-u.ln() / (m as f64).ln()).floor() as usize
}

/// Najwyższa warstwa, przy której rekord (z wektorem w łańcuchu) mieści się na stronie.
fn max_level(spec: &Spec, key_len: usize) -> usize {
    let base = record_size(spec, 0, key_len, 8);
    ((MAX_RECORD - base) / (1 + spec.m() * REF_LEN)).min(255)
}

impl<P: PageWrite> Graph<P> {
    fn save_meta(&mut self) -> Result<()> {
        let m = self.meta;
        let buf = self.p.write(self.root)?;
        put_u64(buf, OFF_ENTRY, m.entry);
        buf[OFF_ENTRY_LEVEL] = m.entry_level as u8;
        put_u64(buf, OFF_FIRST, m.first);
        put_u64(buf, OFF_INSERT, m.insert);
        put_u64(buf, OFF_EMPTY, m.empty);
        put_u64(buf, OFF_COUNT, m.count);
        put_u64(buf, OFF_MAP, m.map);
        Ok(())
    }

    fn write_page(&mut self, id: PageId) -> Result<&mut PageBuf> {
        let buf = self.p.write(id)?;
        if buf[OFF_TYPE] != PageType::HnswNodes as u8 {
            return Err(Error::Corruption(format!("hnsw page {id}: wrong page type")));
        }
        Ok(buf)
    }

    fn set_neighbors(&mut self, r: Ref, layer: usize, list: &[Ref]) -> Result<()> {
        let spec = self.spec;
        let id = r >> 8;
        let rec = self.rec(r)?.ok_or_else(|| corrupt("node is missing"))?;
        let cap = spec.capacity(layer);
        debug_assert!(list.len() <= cap && layer <= rec.level);
        let buf = self.write_page(id)?;
        buf[rec.off + RECORD_HEADER + layer] = list.len().min(cap) as u8;
        let start = rec.layer_start(&spec, layer);
        buf[start..start + cap * REF_LEN].fill(0);
        for (i, r) in list.iter().take(cap).enumerate() {
            put_ref(buf, start + i * REF_LEN, *r);
        }
        Ok(())
    }

    /// Przesuwa rekordy na koniec strony (sloty zostają), likwidując dziury.
    fn compact(&mut self, id: PageId) -> Result<()> {
        let spec = self.spec;
        let old = *self.page(id)?;
        let n = usize::from(get_u16(&old, OFF_SLOT_COUNT));
        let buf = self.write_page(id)?;
        let mut end = PAGE_SIZE;
        buf[SLOTS + 2 * n..].fill(0);
        for slot in 0..n {
            if let Some(rec) = record(&old, id, slot, &spec)? {
                let size = rec.size(&spec);
                // rekordy zachodzące na siebie mogą razem nie zmieścić się za slotami
                end = end.checked_sub(size).filter(|&e| e >= SLOTS + 2 * n).ok_or_else(|| corrupt("node records overlap"))?;
                buf[end..end + size].copy_from_slice(&old[rec.off..rec.off + size]);
                put_u16(buf, SLOTS + 2 * slot, end as u16);
            }
        }
        put_u16(buf, OFF_START, end as u16);
        put_u16(buf, OFF_DEAD, 0);
        Ok(())
    }

    /// Miejsce na rekord na stronie: (slot, offset); `None` = nie mieści się.
    fn try_place(&mut self, id: PageId, size: usize) -> Result<Option<(usize, usize)>> {
        let buf = self.page(id)?;
        let n = usize::from(get_u16(buf, OFF_SLOT_COUNT));
        let (start, dead) = (usize::from(get_u16(buf, OFF_START)), usize::from(get_u16(buf, OFF_DEAD)));
        if start > PAGE_SIZE || start < SLOTS + 2 * n || dead > PAGE_SIZE - start {
            return Err(corrupt("malformed node page"));
        }
        let slot = match (0..n).find(|s| get_u16(buf, SLOTS + 2 * s) == 0) {
            Some(s) => s,
            None if n < MAX_SLOTS => n,
            None => return Ok(None),
        };
        let slots_end = SLOTS + 2 * n.max(slot + 1);
        if start < slots_end || start - slots_end < size {
            if start + dead < slots_end || start + dead - slots_end < size {
                return Ok(None);
            }
            self.compact(id)?;
        }
        let buf = self.write_page(id)?;
        // po kompaktowaniu miejsca może być mniej, niż obiecywał licznik dziur
        let off = usize::from(get_u16(buf, OFF_START)).checked_sub(size).filter(|&o| o >= slots_end);
        let off = off.ok_or_else(|| corrupt("wrong count of dead bytes on a node page"))?;
        put_u16(buf, OFF_START, off as u16);
        put_u16(buf, SLOTS + 2 * slot, off as u16);
        if slot == n {
            put_u16(buf, OFF_SLOT_COUNT, (n + 1) as u16);
        }
        Ok(Some((slot, off)))
    }

    /// Strona i miejsce na nowy rekord: bieżąca strona do wstawiania, pusta ze stosu albo nowa.
    fn place(&mut self, size: usize) -> Result<(PageId, usize, usize)> {
        if self.meta.insert != 0
            && let Some((slot, off)) = self.try_place(self.meta.insert, size)?
        {
            return Ok((self.meta.insert, slot, off));
        }
        let id = if self.meta.empty != 0 {
            let id = self.meta.empty;
            let buf = self.write_page(id)?;
            let next = get_u64(buf, OFF_NEXT_EMPTY);
            put_u64(buf, OFF_NEXT_EMPTY, 0);
            self.meta.empty = next;
            id
        } else {
            let id = self.p.allocate()?;
            let buf = self.p.overwrite(id)?;
            buf.fill(0);
            buf[OFF_TYPE] = PageType::HnswNodes as u8;
            put_u16(buf, OFF_START, PAGE_SIZE as u16);
            put_u64(buf, OFF_NEXT, self.meta.first);
            self.meta.first = id;
            id
        };
        self.meta.insert = id;
        let (slot, off) = self.try_place(id, size)?.ok_or_else(|| corrupt("record does not fit on an empty page"))?;
        Ok((id, slot, off))
    }

    /// Nowy rekord bez sąsiadów.
    fn add_record(&mut self, level: usize, key: &[u8], stored: &[u8]) -> Result<Ref> {
        let spec = self.spec;
        let inline = record_size(&spec, level, key.len(), stored.len());
        let overflow = inline > MAX_RECORD;
        let first = if overflow { overflow::write(&mut self.p, stored)? } else { 0 };
        let size = if overflow { record_size(&spec, level, key.len(), 8) } else { inline };
        let (id, slot, off) = self.place(size)?;
        let rec = Rec { off, level, key_len: key.len(), vec_len: stored.len(), overflow };
        let buf = self.write_page(id)?;
        buf[off..off + size].fill(0);
        buf[off] = level as u8;
        buf[off + 1] = if overflow { IN_OVERFLOW } else { 0 };
        put_u16(buf, off + 2, key.len() as u16);
        put_u32(buf, off + 4, stored.len() as u32);
        let k = rec.key_start(&spec);
        buf[k..k + key.len()].copy_from_slice(key);
        let v = rec.vec_start(&spec);
        if overflow {
            put_u64(buf, v, first);
        } else {
            buf[v..v + stored.len()].copy_from_slice(stored);
        }
        Ok(make_ref(id, slot))
    }

    /// Usuwa rekord (zeruje go); pusta strona trafia na stos pustych.
    fn remove_record(&mut self, r: Ref) -> Result<()> {
        let spec = self.spec;
        let (id, slot) = (r >> 8, (r & 0xFF) as usize);
        let rec = self.rec(r)?.ok_or_else(|| corrupt("node is missing"))?;
        if rec.overflow {
            let first = get_u64(self.page(id)?, rec.vec_start(&spec));
            overflow::free(&mut self.p, first, rec.vec_len as u32)?;
        }
        let size = rec.size(&spec);
        let (insert, empty) = (self.meta.insert, self.meta.empty);
        let buf = self.write_page(id)?;
        buf[rec.off..rec.off + size].fill(0);
        put_u16(buf, SLOTS + 2 * slot, 0);
        let dead = usize::from(get_u16(buf, OFF_DEAD)) + size;
        put_u16(buf, OFF_DEAD, dead as u16);
        let n = usize::from(get_u16(buf, OFF_SLOT_COUNT));
        if id != insert && (0..n).all(|s| get_u16(buf, SLOTS + 2 * s) == 0) {
            put_u64(buf, OFF_NEXT_EMPTY, empty);
            self.meta.empty = id;
        }
        Ok(())
    }

    /// Dodaje `new` do sąsiadów węzła `e` na warstwie. Przy pełnej liście wypada najdalszy zbędny sąsiad, czyli taki, który leży
    /// bliżej innego sąsiada niż `e` (jak w pgvector), także sam `new`; gdy zbędnego nie ma – najdalszy. Wynik: kto wypadł
    /// (z odległością od sąsiada, który ma przejąć krawędź) i ten sąsiad.
    ///
    /// Sprawdzane są tylko pary z `new`: dotychczasowi sąsiedzi byli już porównani między sobą, a liczenie każdej pary od nowa
    /// (rzędu lm² odległości zamiast lm) spowalniało budowę indeksu 4 razy.
    fn connect(&mut self, e: Ref, layer: usize, new: Cand) -> Result<Option<(Cand, Ref)>> {
        let lm = self.spec.capacity(layer);
        let mut list = self.neighbors(e, layer)?;
        if e == new.r || list.contains(&new.r) || self.rec(e)?.is_none_or(|rec| rec.level < layer) {
            return Ok(None);
        }
        if list.len() < lm {
            list.push(new.r);
            self.set_neighbors(e, layer, &list)?;
            return Ok(None);
        }
        let Some(pe) = self.point_of(e)? else { return Ok(None) };
        let mut cands = Vec::with_capacity(list.len() + 1);
        for x in list {
            if x != e
                && let Some(d) = self.dist(&pe, x)?
            {
                cands.push(Cand { d, r: x });
            }
        }
        cands.push(new);
        cands.sort();
        cands.dedup_by_key(|c| c.r);
        let mut out = None;
        if cands.len() > lm {
            // zbędny przez parę z nowym: dalszy sąsiad leżący bliżej nowego niż `e` albo sam nowy, gdy leży bliżej któregoś z bliższych
            let Some(pn) = self.point_of(new.r)? else { return Ok(None) };
            let mut via = None;
            for i in (0..cands.len()).rev() {
                let c = cands[i];
                if c.r == new.r {
                    continue;
                }
                let Some(d) = self.dist(&pn, c.r)? else { continue };
                if c > new && d <= c.d {
                    out = Some((Cand { d, r: cands.remove(i).r }, new.r));
                    break;
                }
                if c < new && d <= new.d {
                    via = Some(Cand { d, r: c.r });
                    break;
                }
            }
            if let Some(near) = via {
                cands.retain(|c| c.r != new.r);
                out = Some((Cand { d: near.d, r: new.r }, near.r));
            }
            if out.is_none() {
                for i in (1..cands.len()).rev().take(CHECKED_FURTHEST) {
                    if let Some(near) = self.nearer(&cands[..i], cands[i])? {
                        out = Some((Cand { d: near.d, r: cands.remove(i).r }, near.r));
                        break;
                    }
                }
            }
            if out.is_none()
                && let Some(gone) = cands.pop()
            {
                let near = self.nearest(cands.iter().map(|c| c.r), gone.r)?;
                out = near.map(|n| (Cand { d: n.d, r: gone.r }, n.r));
            }
        }
        let refs: Vec<Ref> = cands.iter().map(|c| c.r).collect();
        self.set_neighbors(e, layer, &refs)?;
        Ok(out)
    }

    /// Pierwszy z `others`, który leży bliżej `c` niż węzeł, od którego liczona jest `c.d` (albo tak samo blisko).
    fn nearer(&mut self, others: &[Cand], c: Cand) -> Result<Option<Cand>> {
        let Some(pc) = self.point_of(c.r)? else { return Ok(None) };
        for x in others {
            if let Some(d) = self.dist(&pc, x.r)?
                && d <= c.d
            {
                return Ok(Some(Cand { d, r: x.r }));
            }
        }
        Ok(None)
    }

    /// Dodaje krawędź `e` → `new` i pilnuje, żeby węzeł, który przy tym wypadł z listy, nie stał się nieosiągalny: gdy żaden
    /// z pozostałych sąsiadów do niego nie prowadzi, krawędź przejmuje sąsiad leżący bliżej niego, i tak dalej. Bez tego
    /// ginęło jedyne połączenie z małą grupą daleką od reszty (pgvector też na to cierpi, choć rzadziej).
    /// `keep` = pilnować też samego `new`, gdy od razu wypadł. Wynik: czy `e` wskazuje teraz na `new`.
    fn link(&mut self, mut e: Ref, layer: usize, mut new: Cand, keep: bool) -> Result<bool> {
        let mut linked = true;
        for step in 0..MAX_HANDOVERS {
            let Some((gone, via)) = self.connect(e, layer, new)? else { break };
            if step == 0 && gone.r == new.r {
                linked = false;
                if !keep {
                    break;
                }
            }
            let around = self.neighbors(e, layer)?;
            if self.leads_in_two(e, &around, layer, gone.r)? {
                break;
            }
            // sąsiedzi są od niego równie daleko co `e` (np. duplikaty), więc dalsze przekazywanie krążyłoby w kółko
            if (step >= QUICK_HANDOVERS || gone.r == new.r && gone.d >= new.d) && self.swap_spare(e, layer, gone.r)? {
                break;
            }
            (e, new) = (via, gone);
            if step + 1 == MAX_HANDOVERS {
                self.hang(e, layer, new)?;
            }
        }
        Ok(linked)
    }

    /// Zapewnia drogę z `e` do `x`, gdy przekazywanie krawędzi nie znalazło dla niej miejsca (zwykle przy małym `m`): idzie wszerz
    /// od `e` do pierwszego węzła, który ma wolne miejsce albo zbędnego sąsiada. Dojście do samego `x` znaczy, że droga już jest.
    fn hang(&mut self, e: Ref, layer: usize, x: Cand) -> Result<()> {
        let mut seen: Visited = [e].into_iter().collect();
        let mut queue = std::collections::VecDeque::from([e]);
        while let Some(y) = queue.pop_front() {
            let mut list = self.neighbors(y, layer)?;
            if list.contains(&x.r) {
                return Ok(());
            }
            // pusta lista = węzeł właśnie usuwany albo już usunięty
            if list.is_empty() {
                continue;
            }
            if list.len() < self.spec.capacity(layer) {
                list.push(x.r);
                return self.set_neighbors(y, layer, &list);
            }
            if self.swap_spare(y, layer, x.r)? {
                return Ok(());
            }
            queue.extend(list.into_iter().filter(|z| seen.insert(*z)));
        }
        Ok(())
    }

    /// Wstawia `new` do pełnej listy `e` w miejsce sąsiada, do którego prowadzi też inny sąsiad. `false` = nie ma takiego.
    fn swap_spare(&mut self, e: Ref, layer: usize, new: Ref) -> Result<bool> {
        let mut list = self.neighbors(e, layer)?;
        let mut led = self.neighbors(new, layer)?;
        for &x in &list {
            led.extend(self.neighbors(x, layer)?.iter().filter(|y| **y != x));
        }
        if let Some(i) = (0..list.len()).rev().find(|&i| led.contains(&list[i])) {
            list[i] = new;
            self.set_neighbors(e, layer, &list)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Czy `x` wskazuje na `to`?
    fn points_to(&mut self, x: Ref, layer: usize, to: Ref) -> Result<bool> {
        self.points_to_any(x, layer, &[to])
    }

    /// Czy `x` wskazuje na któryś z węzłów `to`? Porównuje wprost na stronie, bo przy budowie indeksu to najczęstsze pytanie.
    fn points_to_any(&mut self, x: Ref, layer: usize, to: &[Ref]) -> Result<bool> {
        let spec = self.spec;
        let (id, slot) = (x >> 8, (x & 0xFF) as usize);
        let buf = self.page(id)?;
        let Some(rec) = record(buf, id, slot, &spec)?.filter(|rec| layer <= rec.level) else { return Ok(false) };
        let n = usize::from(buf[rec.off + RECORD_HEADER + layer]);
        let start = rec.layer_start(&spec, layer);
        Ok((0..n).any(|i| to.contains(&get_ref(buf, start + i * REF_LEN))))
    }

    /// Czy któryś z węzłów `from` wskazuje na `to`?
    fn leads(&mut self, from: &[Ref], layer: usize, to: Ref) -> Result<bool> {
        for x in from {
            if *x != to && self.points_to(*x, layer, to)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Najbliższy węzłowi `x` spośród `from`.
    fn nearest(&mut self, from: impl Iterator<Item = Ref>, x: Ref) -> Result<Option<Cand>> {
        let Some(px) = self.point_of(x)? else { return Ok(None) };
        let mut near: Option<Cand> = None;
        for y in from {
            if y != x
                && let Some(d) = self.dist(&px, y)?
                && near.is_none_or(|n| d < n.d)
            {
                near = Some(Cand { d, r: y });
            }
        }
        Ok(near)
    }

    /// Pilnuje, żeby z `y` dało się dojść do `x`: wprost, przez jeden lub dwa węzły albo nową krawędzią.
    fn ensure(&mut self, y: Ref, layer: usize, x: Cand) -> Result<()> {
        let list = self.neighbors(y, layer)?;
        if !list.contains(&x.r) && !self.leads_in_two(y, &list, layer, x.r)? {
            self.link(y, layer, x, true)?;
        }
        Ok(())
    }

    /// Czy z sąsiadów `from` węzła `e` dojdzie się do `to` wprost albo przez jeszcze jeden węzeł? Szuka go wśród sąsiadów `to`,
    /// bo połączenia są zwykle wzajemne. Droga nie może prowadzić przez `e`: właśnie jego krawędź do `to` znika.
    fn leads_in_two(&mut self, e: Ref, from: &[Ref], layer: usize, to: Ref) -> Result<bool> {
        if self.leads(from, layer, to)? {
            return Ok(true);
        }
        // najpierw ostatni krok (zwykle mało węzłów), potem czy któryś sąsiad prowadzi do jednego z nich: pytanie każdego
        // o każdego to rząd lm² odczytów list zamiast 2·lm
        let mut last = Vec::new();
        for w in self.neighbors(to, layer)? {
            if w != e && w != to && self.points_to(w, layer, to)? {
                last.push(w);
            }
        }
        if last.is_empty() {
            return Ok(false);
        }
        for x in from.iter().filter(|x| **x != to) {
            if last.contains(x) || self.points_to_any(*x, layer, &last)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Nowy węzeł `r`, którego nikt nie przyjął (pełne listy równie bliskich sąsiadów, np. same duplikaty): najbliższy `near`
    /// oddaje mu miejsce ostatniego sąsiada, a `r` przejmuje krawędź do niego, więc wszystko, co było osiągalne, takie zostaje.
    fn squeeze_in(&mut self, r: Ref, near: Ref, layer: usize) -> Result<()> {
        let mut theirs = self.neighbors(near, layer)?;
        let Some(moved) = theirs.pop() else { return Ok(()) };
        let mut own = self.neighbors(r, layer)?;
        if !own.contains(&moved) {
            own.truncate(self.spec.capacity(layer) - 1);
            own.push(moved);
            self.set_neighbors(r, layer, &own)?;
        }
        theirs.push(r);
        self.set_neighbors(near, layer, &theirs)
    }

    fn insert(&mut self, key: &[u8], stored: &[u8]) -> Result<()> {
        self.insert_with(key, stored, &mut Visited::default(), true)
    }

    fn insert_with(&mut self, key: &[u8], stored: &[u8], visited: &mut Visited, save_meta: bool) -> Result<()> {
        let spec = self.spec;
        let q = decode(spec.ops, stored)?;
        if let Point::Sparse { idx, .. } = &q
            && idx.len() > MAX_NNZ
        {
            return Err(sql_err("XX000", format!("sparsevec cannot have more than {MAX_NNZ} non-zero elements for hnsw index")));
        }
        let level = random_level(key, spec.m()).min(max_level(&spec, key.len()));
        let r = self.add_record(level, key, stored)?;
        let map = self.meta.map;
        if !BTree::new(&mut self.p, Root::Fixed(map)).insert_new(key, &r.to_le_bytes()[..REF_LEN])? {
            return Err(corrupt("row is already in the index"));
        }
        self.meta.count += 1;
        if self.meta.entry == 0 {
            self.meta.entry = r;
            self.meta.entry_level = level;
            return if save_meta { self.save_meta() } else { Ok(()) };
        }
        let top = self.meta.entry_level;
        let mut eps = self.descend(&q, level.min(top))?;
        for layer in (0..=level.min(top)).rev() {
            visited.clear();
            let want = usize::from(spec.ef_construction) * spec.capacity(layer);
            if visited.capacity() < want {
                visited.reserve(want - visited.capacity());
            }
            visited.extend(eps.iter().map(|c| c.r));
            visited.insert(r);
            let w = self.search_layer(&q, &eps, usize::from(spec.ef_construction), layer, visited, None)?;
            let chosen = self.select(w.clone(), spec.capacity(layer))?;
            let refs: Vec<Ref> = chosen.iter().map(|c| c.r).collect();
            self.set_neighbors(r, layer, &refs)?;
            let mut linked = chosen.is_empty();
            for c in &chosen {
                linked |= self.link(c.r, layer, Cand { d: c.d, r }, false)?;
            }
            if !linked {
                self.squeeze_in(r, chosen[0].r, layer)?;
            }
            eps = w;
        }
        if level > top {
            self.meta.entry = r;
            self.meta.entry_level = level;
        }
        if save_meta { self.save_meta() } else { Ok(()) }
    }

    /// Usuwa węzeł wiersza i od razu naprawia sąsiedztwa (decyzja właściciela: bez VACUUM).
    fn delete(&mut self, key: &[u8]) -> Result<()> {
        let r = self.map_get(key)?.ok_or_else(|| corrupt("row is not in the index"))?;
        let map = self.meta.map;
        BTree::new(&mut self.p, Root::Fixed(map)).delete(key)?;
        let level = self.level(r)?.ok_or_else(|| corrupt("node is missing"))?;
        let point = self.point_of(r)?.ok_or_else(|| corrupt("node is missing"))?;
        if self.meta.entry == r {
            // przed naprawą, bo to od nowego punktu wejścia wszystko ma być osiągalne
            (self.meta.entry, self.meta.entry_level) = self.top(r)?.unwrap_or((0, 0));
        }
        // wyżej niż punkt wejścia był tylko usuwany węzeł
        let layers = if self.meta.entry == 0 { 0 } else { level.min(self.meta.entry_level) + 1 };
        for layer in 0..layers {
            let lm = self.spec.capacity(layer);
            let mut around = self.neighbors(r, layer)?;
            around.sort_unstable();
            around.dedup();
            around.retain(|x| *x != r);
            // także węzły, które wskazują na usuwany bez wzajemności: to mogła być jedyna droga do jego sąsiadów
            let eps = self.descend(&point, layer)?;
            let mut visited: Visited = eps.iter().map(|c| c.r).collect();
            self.search_layer(&point, &eps, self.spec.ef_construction.into(), layer, &mut visited, None)?;
            // szukanie nie przeszło przez usuwany węzeł, więc nie wiadomo, kto do niego prowadził: jego sąsiadów łączy z resztą punkt wejścia
            if (!visited.contains(&r) || eps.iter().any(|c| c.r == r)) && !around.contains(&self.meta.entry) {
                around.push(self.meta.entry);
            }
            // najpierw wszyscy zapominają o usuwanym, żeby żadna sprawdzana niżej droga nie prowadziła przez niego
            let heir = self.nearest(around.iter().copied(), r)?.map(|c| c.r);
            self.set_neighbors(r, layer, &[])?;
            for x in visited {
                if x != r && self.points_to(x, layer, r)? && !around.contains(&x) {
                    // miejsce po usuwanym zajmuje jego najbliższy sąsiad; wybór sąsiadów od nowa byłby tu za drogi, bo na jeden
                    // węzeł potrafią wskazywać setki innych
                    let mut list = self.neighbors(x, layer)?;
                    list.retain(|y| *y != r);
                    if let Some(heir) = heir.filter(|h| !list.contains(h)) {
                        list.push(heir);
                    }
                    self.set_neighbors(x, layer, &list)?;
                }
            }
            let mut broken = Vec::with_capacity(around.len());
            for &y in &around {
                let mut list = self.neighbors(y, layer)?;
                if list.contains(&r) {
                    list.retain(|x| *x != r);
                    self.set_neighbors(y, layer, &list)?;
                    broken.push(y);
                }
            }
            for y in broken {
                let mut list = self.neighbors(y, layer)?;
                let before = list.clone();
                for &x in &around {
                    if x != y && !list.contains(&x) {
                        list.push(x);
                    }
                }
                if list.len() > lm {
                    let Some(py) = self.point_of(y)? else { continue };
                    let mut cands = Vec::with_capacity(list.len());
                    for x in list {
                        if x != y
                            && let Some(d) = self.dist(&py, x)?
                        {
                            cands.push(Cand { d, r: x });
                        }
                    }
                    cands.sort();
                    list = self.select(cands, lm)?.iter().map(|c| c.r).collect();
                }
                self.set_neighbors(y, layer, &list)?;
                for x in before {
                    if !list.contains(&x)
                        && !self.leads(&list, layer, x)?
                        && let Some(near) = self.nearest(list.iter().copied(), x)?
                    {
                        self.link(near.r, layer, Cand { d: near.d, r: x }, true)?;
                    }
                }
            }
            // usunięty węzeł mógł być jedyną drogą między swoimi sąsiadami: każdy kolejny dostaje drogę w obie strony do
            // najbliższego z poprzednich
            for i in 1..around.len() {
                if let Some(near) = self.nearest(around[..i].iter().copied(), around[i])? {
                    self.ensure(near.r, layer, Cand { d: near.d, r: around[i] })?;
                    self.ensure(around[i], layer, near)?;
                }
            }
        }
        self.remove_record(r)?;
        self.meta.count = self.meta.count.checked_sub(1).ok_or_else(|| corrupt("node count"))?;
        self.save_meta()
    }
}

// ---------------------------------------------------------------- utrzymanie (zmiany danych, DDL)

/// Nowy, pusty indeks; zwraca numer strony głównej.
pub fn create<P: PageWrite>(p: &mut P) -> Result<PageId> {
    let map = BTree::create(p)?;
    let root = p.allocate()?;
    let buf = p.overwrite(root)?;
    buf.fill(0);
    buf[OFF_TYPE] = PageType::HnswMeta as u8;
    put_u64(buf, OFF_MAP, map);
    Ok(root)
}

/// Dodaje wiersz (`stored` = wpis z [`entry_value`]).
pub fn insert<P: PageWrite>(mut p: P, ix: &Index, key: &[u8], stored: &[u8]) -> Result<()> {
    p.note_unlogged(false);
    Graph::open(p, ix)?.insert(key, stored)
}

pub fn delete<P: PageWrite>(mut p: P, ix: &Index, key: &[u8]) -> Result<()> {
    p.note_unlogged(false);
    Graph::open(p, ix)?.delete(key)
}

/// Usuwa wiersz z indeksu HNSW tylko wtedy, gdy istnieje w mapie (bez błędu przy braku).
pub fn delete_if_present<P: PageWrite>(mut p: P, ix: &Index, key: &[u8]) -> Result<bool> {
    p.note_unlogged(false);
    let mut g = Graph::open(p, ix)?;
    if g.map_get(key)?.is_none() {
        return Ok(false);
    }
    g.delete(key)?;
    Ok(true)
}

/// Usuwa cały indeks razem ze stroną główną.
pub fn destroy<P: PageWrite>(p: P, ix: &Index) -> Result<()> {
    let mut g = Graph::open(p, ix)?;
    g.free_nodes()?;
    let map = g.meta.map;
    BTree::new(&mut g.p, Root::Fixed(map)).destroy()?;
    g.p.free(g.root)
}

/// Opróżnia indeks (`DELETE` bez `WHERE`); strona główna i drzewo mapy zostają na swoich miejscach.
pub fn clear<P: PageWrite>(p: P, ix: &Index) -> Result<()> {
    let mut g = Graph::open(p, ix)?;
    g.free_nodes()?;
    let map = g.meta.map;
    BTree::new(&mut g.p, Root::Fixed(map)).clear()?;
    let buf = g.p.overwrite(g.root)?;
    buf.fill(0);
    buf[OFF_TYPE] = PageType::HnswMeta as u8;
    put_u64(buf, OFF_MAP, map);
    Ok(())
}

/// Czy graf HNSW ma puste strony węzłów albo wolne sloty/dziury po usuniętych wierszach (dla `VACUUM`).
pub fn has_waste<P: PageRead>(p: P, ix: &Index) -> Result<bool> {
    let mut g = Graph::open(p, ix)?;
    if g.meta.empty != 0 {
        return Ok(true);
    }
    let mut page = g.meta.first;
    let mut seen = 0u64;
    while page != 0 {
        seen += 1;
        if seen > g.p.header().page_count {
            return Err(corrupt("cycle in the page list"));
        }
        let buf = *g.page(page)?;
        if get_u16(&buf, OFF_DEAD) > 0 {
            return Ok(true);
        }
        let n = usize::from(get_u16(&buf, OFF_SLOT_COUNT));
        for slot in 0..n {
            if get_u16(&buf, SLOTS + 2 * slot) == 0 {
                return Ok(true);
            }
        }
        page = get_u64(&buf, OFF_NEXT);
    }
    Ok(false)
}

/// Liczba stron indeksu: strona główna, strony węzłów i drzewo mapy.
pub fn pages<P: PageRead>(p: P, ix: &Index) -> Result<u64> {
    let mut g = Graph::open(p, ix)?;
    let (mut page, mut seen) = (g.meta.first, 0u64);
    while page != 0 {
        seen += 1;
        if seen > g.p.header().page_count {
            return Err(corrupt("cycle in the page list"));
        }
        page = get_u64(g.page(page)?, OFF_NEXT);
    }
    let map = g.meta.map;
    Ok(1 + seen + BTree::new(&mut g.p, Root::Fixed(map)).pages()?)
}

/// Numer korzenia drzewa `klucz wiersza → węzeł` w grafie HNSW.
pub fn map_root<P: PageRead>(p: P, ix: &Index) -> Result<PageId> {
    Ok(Graph::open(p, ix)?.meta.map)
}

/// Przepisuje wszystkie numery stron przeniesionych w `VACUUM` wewnątrz grafu HNSW i jego drzewa mapy.
pub fn remap_pages<P: PageWrite>(mut p: P, ix: &Index, remap: &HashMap<PageId, PageId>) -> Result<()> {
    let spec = ix.hnsw.ok_or_else(|| corrupt("missing HNSW spec"))?;
    let mut meta_buf = *p.read(ix.root)?;
    let mut meta_changed = false;
    let entry = get_u64(&meta_buf, OFF_ENTRY);
    if entry != 0
        && let Some(&np) = remap.get(&(entry >> 8))
    {
        put_u64(&mut meta_buf, OFF_ENTRY, make_ref(np, (entry & 0xFF) as usize));
        meta_changed = true;
    }
    for off in [OFF_FIRST, OFF_INSERT, OFF_EMPTY, OFF_MAP] {
        let old = get_u64(&meta_buf, off);
        if old != 0
            && let Some(&np) = remap.get(&old)
        {
            put_u64(&mut meta_buf, off, np);
            meta_changed = true;
        }
    }
    if meta_changed {
        *p.overwrite(ix.root)? = meta_buf;
    }
    let map = get_u64(&meta_buf, OFF_MAP);
    crate::btree::remap_pages(&mut p, map, remap, true)?;

    let mut cur = get_u64(&meta_buf, OFF_FIRST);
    let mut seen = 0u64;
    while cur != 0 {
        crate::interrupt::check()?;
        seen += 1;
        if seen > p.header().page_count {
            return Err(corrupt("cycle in the page list"));
        }
        let mut buf = *p.read(cur)?;
        let mut changed = false;
        let next = get_u64(&buf, OFF_NEXT);
        let dest_next = if next == 0 { 0 } else { remap.get(&next).copied().unwrap_or(next) };
        if dest_next != next {
            put_u64(&mut buf, OFF_NEXT, dest_next);
            changed = true;
        }
        let next_empty = get_u64(&buf, OFF_NEXT_EMPTY);
        if next_empty != 0
            && let Some(&np) = remap.get(&next_empty)
        {
            put_u64(&mut buf, OFF_NEXT_EMPTY, np);
            changed = true;
        }
        let n = usize::from(get_u16(&buf, OFF_SLOT_COUNT));
        let mut chains = Vec::new();
        for slot in 0..n {
            let Some(rec) = record(&buf, cur, slot, &spec)? else { continue };
            for layer in 0..=rec.level {
                let cnt = usize::from(buf[rec.off + RECORD_HEADER + layer]);
                let base = rec.layer_start(&spec, layer);
                for i in 0..cnt {
                    let r = get_ref(&buf, base + i * REF_LEN);
                    if let Some(&np) = remap.get(&(r >> 8)) {
                        put_ref(&mut buf, base + i * REF_LEN, make_ref(np, (r & 0xFF) as usize));
                        changed = true;
                    }
                }
            }
            if rec.overflow {
                let at = rec.vec_start(&spec);
                let first = get_u64(&buf, at);
                let dest_first = remap.get(&first).copied().unwrap_or(first);
                if dest_first != first {
                    put_u64(&mut buf, at, dest_first);
                    changed = true;
                }
                chains.push(dest_first);
            }
        }
        if changed {
            *p.overwrite(cur)? = buf;
        }
        for dest_first in chains {
            overflow::remap_chain(&mut p, dest_first, remap)?;
        }
        cur = dest_next;
    }
    Ok(())
}

impl<P: PageWrite> Graph<P> {
    /// Zwalnia wszystkie strony węzłów i łańcuchy przepełnienia wektorów.
    fn free_nodes(&mut self) -> Result<()> {
        let spec = self.spec;
        let mut page = self.meta.first;
        let mut seen = 0u64;
        while page != 0 {
            seen += 1;
            if seen > self.p.header().page_count {
                return Err(corrupt("cycle in the page list"));
            }
            let buf = *self.page(page)?;
            let n = usize::from(get_u16(&buf, OFF_SLOT_COUNT));
            for slot in 0..n {
                if let Some(rec) = record(&buf, page, slot, &spec)?
                    && rec.overflow
                {
                    overflow::free(&mut self.p, get_u64(&buf, rec.vec_start(&spec)), rec.vec_len as u32)?;
                }
            }
            let next = get_u64(&buf, OFF_NEXT);
            self.p.free(page)?;
            page = next;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- wyszukiwanie

/// Limit pamięci skanu iteracyjnego: `work_mem` PostgreSQL (4 MiB) × `hnsw.scan_mem_multiplier`.
const WORK_MEM: f64 = 4.0 * 1024.0 * 1024.0;

/// Skan `ORDER BY kolumna <op> zapytanie LIMIT n` przez indeks: klucze wierszy od najbliższych.
/// Bez `hnsw.iterative_scan` – najwyżej `hnsw.ef_search` wierszy (jak w pgvector); z nim kolejne porcje,
/// aż do `hnsw.max_scan_tuples` przejrzanych węzłów albo limitu pamięci.
#[derive(Debug)]
pub struct Search {
    q: Point,
    settings: settings::Hnsw,
    visited: Visited,
    discarded: BinaryHeap<Reverse<Cand>>,
    batch: std::vec::IntoIter<Cand>,
    started: bool,
    done: bool,
    /// Ostatnio zwrócona odległość (`strict_order`).
    last: f64,
}

impl PartialEq for Search {
    fn eq(&self, _: &Self) -> bool {
        false
    }
}

impl Search {
    /// `None` = zapytanie, którego indeks nie obsłuży (NULL, wektor zerowy przy cosinusie, inny typ).
    pub fn new(ops: Ops, query: &Value, settings: settings::Hnsw) -> Result<Option<Search>> {
        if !ops.takes(query) {
            return Ok(None);
        }
        let Some(q) = point(ops, query)? else { return Ok(None) };
        let s = Search {
            q,
            settings,
            visited: Visited::default(),
            discarded: BinaryHeap::new(),
            batch: Vec::new().into_iter(),
            started: false,
            done: false,
            last: f64::NEG_INFINITY,
        };
        Ok(Some(s))
    }

    fn ef(&self) -> usize {
        usize::try_from(self.settings.ef_search).unwrap_or(40).max(1)
    }

    /// Następny klucz wiersza; `None` = koniec.
    pub fn next(&mut self, ix: &Index, source: &mut impl PageRead) -> Result<Option<Vec<u8>>> {
        loop {
            if let Some(c) = self.batch.next() {
                if self.settings.iterative_scan == IterativeScan::StrictOrder && c.d < self.last {
                    continue;
                }
                self.last = self.last.max(c.d);
                let mut g = Graph::open(&mut *source, ix)?;
                match g.key(c.r)? {
                    Some(k) => return Ok(Some(k)),
                    None => continue,
                }
            }
            if self.done {
                return Ok(None);
            }
            let iterative = self.settings.iterative_scan != IterativeScan::Off;
            let ef = self.ef();
            let mut g = Graph::open(&mut *source, ix)?;
            let eps = if !self.started {
                self.started = true;
                if g.meta.entry == 0 {
                    self.done = true;
                    continue;
                }
                let eps = g.descend(&self.q, 0)?;
                self.visited.extend(eps.iter().map(|c| c.r));
                eps
            } else {
                let memory = (self.visited.len() + self.discarded.len()) as f64 * (64 + self.q.bytes()) as f64;
                let tuples = i64::try_from(self.visited.len()).unwrap_or(i64::MAX);
                if self.discarded.is_empty()
                    || tuples >= i64::from(self.settings.max_scan_tuples)
                    || memory > WORK_MEM * self.settings.scan_mem_multiplier
                {
                    self.done = true;
                    continue;
                }
                let mut eps = Vec::with_capacity(ef);
                while eps.len() < ef
                    && let Some(Reverse(c)) = self.discarded.pop()
                {
                    eps.push(c);
                }
                eps
            };
            let discarded = if iterative { Some(&mut self.discarded) } else { None };
            let w = g.search_layer(&self.q, &eps, ef, 0, &mut self.visited, discarded)?;
            if !iterative {
                self.done = true;
            }
            self.batch = w.into_iter();
        }
    }
}

// ---------------------------------------------------------------- sprawdzanie integralności

/// Sprawdza strony indeksu (każda raz, zgodne z grafem) i jego zawartość względem wierszy tabeli:
/// `expected` = (klucz wiersza, wpis z [`entry_value`]).
pub fn check(p: &mut dyn PageRead, ix: &Index, c: &mut Checker, mut expected: Vec<(Vec<u8>, Vec<u8>)>) -> Result<()> {
    let bad = |what: String| Error::Corruption(format!("hnsw index \"{}\": {what}", ix.name));
    let mut g = Graph::open(&mut *p, ix)?;
    let spec = g.spec;
    c.mark(ix.root)?;
    let map = g.meta.map;
    BTree::new(&mut g.p, Root::Fixed(map)).check(c)?;
    // strony węzłów i węzły
    let mut slots: HashMap<PageId, usize> = HashMap::new();
    // węzeł: klucz wiersza, poziom, listy sąsiadów na każdej warstwie
    type Node = (Vec<u8>, usize, Vec<Vec<Ref>>);
    let mut nodes: HashMap<Ref, Node> = HashMap::new();
    let mut page = g.meta.first;
    while page != 0 {
        if slots.contains_key(&page) || slots.len() as u64 > g.p.header().page_count {
            return Err(bad("cycle in the page list".into()));
        }
        c.mark(page)?;
        let buf = *g.page(page)?;
        let n = usize::from(get_u16(&buf, OFF_SLOT_COUNT));
        let start = usize::from(get_u16(&buf, OFF_START));
        let mut used = Vec::new();
        for slot in 0..n {
            let Some(rec) = record(&buf, page, slot, &spec)? else { continue };
            used.push((rec.off, rec.size(&spec)));
            let r = make_ref(page, slot);
            let key = buf[rec.key_start(&spec)..rec.key_start(&spec) + rec.key_len].to_vec();
            if rec.overflow {
                let first = get_u64(&buf, rec.vec_start(&spec));
                for id in overflow::pages(&mut g.p, first, rec.vec_len as u32)? {
                    c.mark_overflow(id)?;
                }
            }
            decode(spec.ops, &g.stored(r)?.ok_or_else(|| bad("node vanished".into()))?)?;
            let mut lists = Vec::new();
            for layer in 0..=rec.level {
                lists.push(g.neighbors(r, layer)?);
            }
            nodes.insert(r, (key, rec.level, lists));
        }
        used.sort_unstable();
        let total: usize = used.iter().map(|u| u.1).sum();
        if used.windows(2).any(|w| w[0].0 + w[0].1 > w[1].0)
            || n > MAX_SLOTS
            || start < SLOTS + 2 * n
            || total + usize::from(get_u16(&buf, OFF_DEAD)) != PAGE_SIZE - start
        {
            return Err(bad(format!("page {page} has a bad layout")));
        }
        slots.insert(page, n);
        page = get_u64(&buf, OFF_NEXT);
    }
    // stos pustych stron i strona do wstawiania
    let mut empty = g.meta.empty;
    let mut stacked = HashSet::new();
    while empty != 0 {
        if !slots.contains_key(&empty) || !stacked.insert(empty) || nodes.keys().any(|r| r >> 8 == empty) {
            return Err(bad("bad list of empty pages".into()));
        }
        empty = get_u64(g.page(empty)?, OFF_NEXT_EMPTY);
    }
    if (g.meta.insert != 0 && !slots.contains_key(&g.meta.insert)) || (g.meta.first == 0) != slots.is_empty() {
        return Err(bad("bad insert page".into()));
    }
    // sąsiedzi: odwołania do stron indeksu (wolny slot dozwolony – patrz opis modułu)
    for lists in nodes.values().map(|n| &n.2) {
        for list in lists {
            if list.iter().any(|r| slots.get(&(r >> 8)).is_none_or(|n| (r & 0xFF) as usize >= *n)) {
                return Err(bad("neighbor outside the index".into()));
            }
        }
    }
    // punkt wejścia = węzeł z najwyższą warstwą
    let top = nodes.values().map(|n| n.1).max();
    match (top, nodes.get(&g.meta.entry)) {
        (None, _) if g.meta.entry == 0 => {}
        (Some(t), Some(e)) if e.1 == t && g.meta.entry_level == t => {}
        _ => return Err(bad("bad entry point".into())),
    }
    if g.meta.count != nodes.len() as u64 {
        return Err(bad("node count does not match".into()));
    }
    // mapa klucz → węzeł i zawartość względem tabeli
    expected.sort_unstable();
    let mut found = 0;
    let entries: Vec<(Vec<u8>, Vec<u8>)> =
        Iter::new(Source::Borrowed(&mut g.p), Root::Fixed(map), std::ops::Bound::Unbounded, std::ops::Bound::Unbounded).collect::<Result<_>>()?;
    for (k, v) in entries {
        if v.len() != REF_LEN {
            return Err(bad("bad map entry".into()));
        }
        let r = get_ref(&v, 0);
        if nodes.get(&r).is_none_or(|n| n.0 != k) {
            return Err(bad("map points to a wrong node".into()));
        }
        let stored = g.stored(r)?.ok_or_else(|| bad("node vanished".into()))?;
        if expected.get(found) != Some(&(k, stored)) {
            return Err(Error::Corruption(format!("index \"{}\" does not match table", ix.name)));
        }
        found += 1;
    }
    if found != expected.len() || found != nodes.len() {
        return Err(Error::Corruption(format!("index \"{}\" does not match table", ix.name)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ops_codes_names_and_metrics() {
        for o in ALL {
            assert_eq!(Ops::from_code(o.code()), Some(o));
            assert_eq!(Ops::by_name(o.name()), Some(o));
        }
        assert_eq!(Ops::from_code(0), None);
        assert_eq!(Ops::from_code(15), None);
        assert_eq!(Ops::HalfCosine.distance(), VecFn::Cosine);
        assert_eq!(Ops::SparseIp.distance(), VecFn::NegInner);
        assert_eq!(Ops::BitJaccard.distance(), VecFn::Jaccard);
    }

    #[test]
    fn levels_are_rare_and_capped() {
        let spec = Spec { ops: Ops::VectorL2, m: 16, ef_construction: 64 };
        let levels: Vec<usize> = (0u32..100_000).map(|i| random_level(&i.to_be_bytes(), 16)).collect();
        let above = levels.iter().filter(|l| **l >= 1).count();
        assert!((5_000..7_500).contains(&above), "{above}"); // ~1/16
        assert!(max_level(&spec, 512) >= 10);
        let big = Spec { ops: Ops::VectorL2, m: 100, ef_construction: 200 };
        let l = max_level(&big, 512);
        assert!(record_size(&big, l, 512, 8) <= MAX_RECORD && record_size(&big, l + 1, 512, 8) > MAX_RECORD);
    }

    #[test]
    fn stored_vectors_round_trip_and_distances() {
        let v = Value::Vector(vecs::Vector::new(vec![3.0, 4.0]).unwrap());
        let s = entry_value(Ops::VectorCosine, &v).unwrap().unwrap();
        let p = decode(Ops::VectorCosine, &s).unwrap();
        assert!(matches!(&p, Point::Dense(x) if (x[0] - 0.6).abs() < 1e-6));
        assert_eq!(entry_value(Ops::VectorCosine, &Value::Vector(vecs::Vector::new(vec![0.0, 0.0]).unwrap())).unwrap(), None);
        let q = point(Ops::VectorL2, &Value::Vector(vecs::Vector::new(vec![0.0, 0.0]).unwrap())).unwrap().unwrap();
        let s = entry_value(Ops::VectorL2, &v).unwrap().unwrap();
        assert_eq!(distance(Ops::VectorL2, &q, &s).unwrap(), 25.0);
        let q3 = point(Ops::VectorL2, &Value::Vector(vecs::Vector::new(vec![0.0, 0.0, 1.0]).unwrap())).unwrap().unwrap();
        assert!(distance(Ops::VectorL2, &q3, &s).is_err());
        assert!(decode(Ops::VectorL2, &[1, 2, 3]).is_err());
        assert!(decode(Ops::SparseL2, &[1, 0, 0, 0, 9, 0, 0, 0]).is_err());
        assert!(decode(Ops::BitHamming, &[9, 0, 0, 0, 1]).is_err());
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn unit(&mut self) -> f32 {
            (self.next() >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
        }
    }

    /// Węzły warstwy 0, do których da się dojść od `from` (krawędzie do usuniętych węzłów nie liczą się).
    fn reachable<P: PageRead>(g: &mut Graph<P>, from: Ref) -> Visited {
        let mut seen: Visited = [from].into_iter().collect();
        let mut stack = vec![from];
        while let Some(x) = stack.pop() {
            for y in g.neighbors(x, 0).unwrap() {
                if g.rec(y).unwrap().is_some() && seen.insert(y) {
                    stack.push(y);
                }
            }
        }
        seen
    }

    /// Mała grupa (prawie) jednakowych wektorów daleko od reszty, wstawiona na początku, na końcu albo wymieszana: cały graf musi
    /// być osiągalny, a szukanie w jej pobliżu musi ją znaleźć. Tak samo po usunięciu wierszy najbliższych grupie, czyli mostów do niej.
    /// Przy najmniejszych `m` sprawdzana jest tylko osiągalność po wstawianiu (szukanie i naprawa są wtedy przybliżone).
    #[test]
    fn distant_groups_stay_reachable() {
        let sizes: &[usize] = if cfg!(debug_assertions) { &[3, 40] } else { &[1, 3, 10, 40, 120] };
        let rows = if cfg!(debug_assertions) { 400 } else { 1200 };
        for (case, &size) in sizes.iter().flat_map(|s| [s; 6]).enumerate() {
            let (dim, spread) = (if case % 2 == 0 { 2 } else { 8 }, if case % 4 < 2 { 0.0 } else { 0.001 });
            let mut rng = Rng(0x9E37_79B9 + case as u64);
            let mut all: Vec<Vec<f32>> = (0..rows).map(|_| (0..dim).map(|_| rng.unit()).collect()).collect();
            let group: Vec<Vec<f32>> = (0..size).map(|_| (0..dim).map(|_| 20.0 + rng.unit() * spread).collect()).collect();
            for (i, v) in group.iter().enumerate() {
                let at = match case % 3 {
                    0 => i,
                    1 => all.len(),
                    _ => rng.next() as usize % all.len(),
                };
                all.insert(at, v.clone());
            }
            let db = crate::Db::memory().unwrap();
            let mut p = db.pager.begin().unwrap();
            let root = create(&mut p).unwrap();
            let map = get_u64(p.read(root).unwrap(), OFF_MAP);
            let meta = Meta { entry: 0, entry_level: 0, first: 0, insert: 0, empty: 0, count: 0, map };
            let m = [8, 2, 8, 4, 8][case % 5];
            let mut g = Graph { p, root, spec: Spec { ops: Ops::VectorL2, m, ef_construction: 4 * u16::from(m) }, meta };
            let key = |i: usize| (i as u32).to_be_bytes();
            for (i, v) in all.iter().enumerate() {
                g.insert(&key(i), &v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
            }
            let mut plain: Vec<usize> = (0..all.len()).filter(|&i| all[i][0] < 2.0).collect();
            plain.sort_by(|&a, &b| all[b].iter().sum::<f32>().total_cmp(&all[a].iter().sum()));
            for removed in [0, rows / 4] {
                for &i in &plain[..removed] {
                    g.delete(&key(i)).unwrap();
                }
                let what = format!("case {case}: m {m}, group of {size}, {removed} removed");
                // z punktu wejścia i z dowolnego innego węzła, bo szukanie schodzi na warstwę 0 w różnych miejscach
                let other = g.map_get(&key(plain[rows - 1])).unwrap().unwrap();
                for from in [g.meta.entry, other] {
                    assert_eq!(reachable(&mut g, from).len(), all.len() - removed, "{what}");
                }
                if m < 8 {
                    break;
                }
                for q in group.iter().take(5) {
                    let q = Point::Dense(q.clone());
                    let eps = g.descend(&q, 0).unwrap();
                    let mut visited: Visited = eps.iter().map(|c| c.r).collect();
                    let found = g.search_layer(&q, &eps, 40, 0, &mut visited, None).unwrap();
                    assert_eq!(found.iter().filter(|c| c.d < 1.0).count(), size.min(40), "{what}");
                }
            }
        }
    }

    #[test]
    fn parallel_build_distant_groups_stay_reachable() {
        let sizes: &[usize] = if cfg!(debug_assertions) { &[3, 40] } else { &[1, 3, 10, 40, 120] };
        let rows = if cfg!(debug_assertions) { 400 } else { 1200 };
        for (case, &size) in sizes.iter().flat_map(|s| [s; 6]).enumerate() {
            let (dim, spread) = (if case % 2 == 0 { 2 } else { 8 }, if case % 4 < 2 { 0.0 } else { 0.001 });
            let mut rng = Rng(0x9E37_79B9 + case as u64);
            let mut all: Vec<Vec<f32>> = (0..rows).map(|_| (0..dim).map(|_| rng.unit()).collect()).collect();
            let group: Vec<Vec<f32>> = (0..size).map(|_| (0..dim).map(|_| 20.0 + rng.unit() * spread).collect()).collect();
            for (i, v) in group.iter().enumerate() {
                let at = match case % 3 {
                    0 => i,
                    1 => all.len(),
                    _ => rng.next() as usize % all.len(),
                };
                all.insert(at, v.clone());
            }
            let db = crate::Db::memory().unwrap();
            let mut p = db.pager.begin().unwrap();
            let root = create(&mut p).unwrap();
            let m = [8, 2, 8, 4, 8][case % 5];
            let spec = Spec { ops: Ops::VectorL2, m, ef_construction: 4 * u16::from(m) };
            let mut ix = Index::new(format!("h_{case}"), false, false, vec![], None).with_hnsw(spec);
            ix.root = root;
            let key = |i: usize| (i as u32).to_be_bytes().to_vec();
            let mut expected = Vec::with_capacity(all.len());
            let mut builder = Builder::new(spec, 64 * 1024 * 1024);
            for (i, v) in all.iter().enumerate() {
                let k = key(i);
                let s: Vec<u8> = v.iter().flat_map(|f| f.to_le_bytes()).collect();
                builder.push(&mut p, &ix, &k, &s).unwrap();
                expected.push((k, s));
            }
            builder.finish(&mut p, &ix).unwrap();
            let mut checker = Checker::default();
            check(&mut p, &ix, &mut checker, expected).unwrap();

            let mut g = Graph::open(&mut p, &ix).unwrap();
            let plain: usize = (0..all.len()).find(|&i| all[i][0] < 2.0).unwrap();
            let other = g.map_get(&key(plain)).unwrap().unwrap();
            let what = format!("parallel case {case}: m {m}, group of {size}");
            for from in [g.meta.entry, other] {
                assert_eq!(reachable(&mut g, from).len(), all.len(), "{what}");
            }
            if m >= 8 {
                let want = size.min(40);
                let min_recall = if want <= 10 { want } else { want - want / 10 };
                for q in group.iter().take(5) {
                    let q = Point::Dense(q.clone());
                    let eps = g.descend(&q, 0).unwrap();
                    let mut visited: Visited = eps.iter().map(|c| c.r).collect();
                    let found = g.search_layer(&q, &eps, 40, 0, &mut visited, None).unwrap();
                    assert!(
                        found.iter().filter(|c| c.d < 1.0).count() >= min_recall,
                        "{what}: expected at least {min_recall} of {want} cluster hits"
                    );
                }
            }
        }
    }

    #[test]
    fn parallel_build_all_families_overflow_and_spill() {
        let mut rng = Rng(0x28B0_0001);
        let mut samples = |ops: Ops, n: usize| -> Vec<Vec<u8>> {
            (0..n)
                .map(|i| {
                    let v = match ops.family() {
                        Family::Vector => Value::Vector(vecs::Vector::new((0..16).map(|_| rng.unit() + 0.01).collect()).unwrap()),
                        Family::Half => Value::HalfVec(vecs::HalfVec::from_halves((0..16).map(|_| f32_to_half(rng.unit() + 0.01)).collect())),
                        Family::Sparse => {
                            let a = (i % 10) as u32;
                            let b = a + 3;
                            Value::SparseVec(vecs::SparseVec::from_parts(32, vec![a, b], vec![rng.unit() + 0.1, rng.unit() + 0.1]))
                        }
                        Family::Bit => {
                            let mut bytes = vec![0u8; 4];
                            let x = rng.next() as u32;
                            bytes.copy_from_slice(&x.to_le_bytes());
                            Value::Bit(crate::sql::bits::BitString::from_bytes(32, bytes))
                        }
                    };
                    entry_value(ops, &v).unwrap().unwrap()
                })
                .collect()
        };

        for (ops, budget) in [
            (Ops::VectorL2, 64 * 1024 * 1024),
            (Ops::VectorIp, 64 * 1024 * 1024),
            (Ops::VectorCosine, 64 * 1024 * 1024),
            (Ops::VectorL1, 64 * 1024 * 1024),
            (Ops::VectorL2, 8 * 1024), // wymusza przelew RAM -> DiskTail
            (Ops::HalfL2, 64 * 1024 * 1024),
            (Ops::HalfCosine, 8 * 1024),
            (Ops::SparseL2, 64 * 1024 * 1024),
            (Ops::SparseL1, 64 * 1024 * 1024),
            (Ops::SparseCosine, 8 * 1024),
            (Ops::BitHamming, 64 * 1024 * 1024),
            (Ops::BitJaccard, 8 * 1024),
        ] {
            let db = crate::Db::memory().unwrap();
            let mut p = db.pager.begin().unwrap();
            let root = create(&mut p).unwrap();
            let spec = Spec { ops, m: 8, ef_construction: 32 };
            let mut ix = Index::new(format!("ix_{}", ops.name()), false, false, vec![], None).with_hnsw(spec);
            ix.root = root;
            let data = samples(ops, 300);
            let mut expected = Vec::with_capacity(data.len());
            let mut builder = Builder::new(spec, budget);
            for (i, s) in data.iter().enumerate() {
                let k = (i as u32).to_be_bytes().to_vec();
                builder.push(&mut p, &ix, &k, s).unwrap();
                expected.push((k, s.clone()));
            }
            builder.finish(&mut p, &ix).unwrap();
            let mut checker = Checker::default();
            check(&mut p, &ix, &mut checker, expected).unwrap();
        }

        // overflow: vector(2000) > MAX_RECORD
        {
            let db = crate::Db::memory().unwrap();
            let mut p = db.pager.begin().unwrap();
            let root = create(&mut p).unwrap();
            let spec = Spec { ops: Ops::VectorL2, m: 4, ef_construction: 16 };
            let mut ix = Index::new("ov".into(), false, false, vec![], None).with_hnsw(spec);
            ix.root = root;
            let mut expected = Vec::new();
            let mut builder = Builder::new(spec, 64 * 1024 * 1024);
            for i in 0..24u32 {
                let v = Value::Vector(vecs::Vector::new((0..2000).map(|j| ((i as usize + j) % 17) as f32 * 0.1).collect()).unwrap());
                let s = entry_value(Ops::VectorL2, &v).unwrap().unwrap();
                let k = i.to_be_bytes().to_vec();
                builder.push(&mut p, &ix, &k, &s).unwrap();
                expected.push((k, s));
            }
            builder.finish(&mut p, &ix).unwrap();
            let mut checker = Checker::default();
            check(&mut p, &ix, &mut checker, expected).unwrap();
        }

        // sparsevec > MAX_NNZ musi dać XX000
        {
            let db = crate::Db::memory().unwrap();
            let mut p = db.pager.begin().unwrap();
            let root = create(&mut p).unwrap();
            let spec = Spec { ops: Ops::SparseL2, m: 4, ef_construction: 16 };
            let mut ix = Index::new("sp_big".into(), false, false, vec![], None).with_hnsw(spec);
            ix.root = root;
            let idx: Vec<u32> = (0..=MAX_NNZ as u32).collect();
            let val = vec![1.0f32; idx.len()];
            let v = Value::SparseVec(vecs::SparseVec::from_parts(2000, idx, val));
            let s = entry_value(Ops::SparseL2, &v).unwrap().unwrap();
            let mut builder = Builder::new(spec, 64 * 1024 * 1024);
            let err = builder.push(&mut p, &ix, &0u32.to_be_bytes(), &s).unwrap_err();
            assert_eq!(err.sqlstate(), "XX000");
        }
    }
}
