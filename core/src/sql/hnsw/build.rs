//! Szybka, równoległa budowa indeksu HNSW w pamięci z jednoprzebiegowym zapisem na strony (0.16.0, 28b).
//!
//! Gdy wszystkie wektory, klucze i listy sąsiadów mieszczą się w `maintenance_work_mem`, graf powstaje
//! w płaskich tablicach w pamięci (bez odczytu i zapisu stron dla każdego wiersza), z równoległym
//! wstawianiem na blokadach podzielonych na wycinki (`Shard`). Po przekroczeniu budżetu bieżąca porcja
//! jest budowana równolegle i spłukiwana na dysk, a kolejne wiersze dopisywane są przez zwykłe
//! wstawianie do grafu na stronach (z wielokrotnym użyciem zbioru odwiedzonych i zapisem strony
//! głównej dopiero na końcu).

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap, VecDeque};

use super::{
    CHECKED_FURTHEST, Family, Graph, IN_OVERFLOW, MAX_HANDOVERS, MAX_NNZ, MAX_RECORD, MAX_SLOTS, Metric, Meta, OFF_COUNT, OFF_DEAD, OFF_EMPTY,
    OFF_ENTRY, OFF_ENTRY_LEVEL, OFF_FIRST, OFF_INSERT, OFF_MAP, OFF_NEXT, OFF_NEXT_EMPTY, OFF_SLOT_COUNT, OFF_START, Ops, QUICK_HANDOVERS,
    RECORD_HEADER, REF_LEN, Rec, SLOTS, Spec, Visited, corrupt, f32s, make_ref, max_level, put_ref, random_level, record_size, sparse_parts, u32s,
};
use crate::btree::{BTree, Root};
use crate::error::{Error, Result, sql_err};
use crate::interrupt::{self, Token};
use crate::overflow;
use crate::page::{OFF_TYPE, PAGE_SIZE, PageId, PageType, get_u64, put_u16, put_u32, put_u64};
use crate::pager::PageWrite;
use crate::sql::catalog::Index;
use crate::sql::vector::{self as vecs, Kind, half_to_f32};
use crate::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrder};
use crate::sync::{Mutex, RwLock};

/// Rozmiar paczki wierszy pobieranej przez wątek roboczy naraz.
const CHUNK: usize = 64;
/// Liczba pierwszych węzłów wstawianych jednowątkowo (rozgrzanie górnych warstw).
const WARMUP: usize = 64;
/// Minimalna liczba węzłów, przy której w ogóle uruchamiamy wątki pomocnicze.
const PARALLEL_MIN: usize = 256;

// ---------------------------------------------------------------- płaski magazyn wektorów

/// Niemutowalny po fazie skanowania, ciągły magazyn wektorów wszystkich wierszy.
enum Vectors {
    Empty,
    DenseF32 { dim: usize, data: Vec<f32> },
    DenseF16 { dim: usize, data: Vec<u16> },
    Sparse { dim: u32, offs: Vec<usize>, idx: Vec<u32>, val: Vec<f32> },
    Bits { bit_len: u32, stride: usize, data: Vec<u8> },
}

impl Vectors {
    fn byte_len(&self) -> usize {
        match self {
            Vectors::Empty => 0,
            Vectors::DenseF32 { data, .. } => data.len() * 4,
            Vectors::DenseF16 { data, .. } => data.len() * 2,
            Vectors::Sparse { offs, idx, val, .. } => offs.len() * size_of::<usize>() + idx.len() * 4 + val.len() * 4,
            Vectors::Bits { data, .. } => data.len(),
        }
    }

    fn push(&mut self, ops: Ops, stored: &[u8]) -> Result<()> {
        match ops.family() {
            Family::Vector => {
                if stored.is_empty() || !stored.len().is_multiple_of(4) {
                    return Err(corrupt("bad vector length"));
                }
                let dim = stored.len() / 4;
                if matches!(self, Vectors::Empty) {
                    *self = Vectors::DenseF32 { dim, data: Vec::new() };
                }
                let Vectors::DenseF32 { dim: d0, data } = self else { return Err(corrupt("vector of another type")) };
                vecs::check_same(Kind::Vector, dim, *d0)?;
                data.extend(f32s(stored));
            }
            Family::Half => {
                if stored.is_empty() || !stored.len().is_multiple_of(2) {
                    return Err(corrupt("bad halfvec length"));
                }
                let dim = stored.len() / 2;
                if matches!(self, Vectors::Empty) {
                    *self = Vectors::DenseF16 { dim, data: Vec::new() };
                }
                let Vectors::DenseF16 { dim: d0, data } = self else { return Err(corrupt("vector of another type")) };
                vecs::check_same(Kind::HalfVec, dim, *d0)?;
                data.extend(stored.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])));
            }
            Family::Sparse => {
                let (dim, bidx, bval) = sparse_parts(stored)?;
                let nnz = bidx.len() / 4;
                if nnz > MAX_NNZ {
                    return Err(sql_err("XX000", format!("sparsevec cannot have more than {MAX_NNZ} non-zero elements for hnsw index")));
                }
                if matches!(self, Vectors::Empty) {
                    *self = Vectors::Sparse { dim, offs: vec![0], idx: Vec::new(), val: Vec::new() };
                }
                let Vectors::Sparse { dim: d0, offs, idx, val } = self else { return Err(corrupt("vector of another type")) };
                vecs::check_same(Kind::SparseVec, dim as usize, *d0 as usize)?;
                idx.extend(u32s(bidx));
                val.extend(f32s(bval));
                offs.push(idx.len());
            }
            Family::Bit => {
                if stored.len() < 4 {
                    return Err(corrupt("short bit string"));
                }
                let len = u32::from_le_bytes([stored[0], stored[1], stored[2], stored[3]]);
                let stride = (len as usize).div_ceil(8);
                if stride != stored.len() - 4 {
                    return Err(corrupt("bad bit string length"));
                }
                if matches!(self, Vectors::Empty) {
                    *self = Vectors::Bits { bit_len: len, stride, data: Vec::new() };
                }
                let Vectors::Bits { bit_len, stride: s0, data } = self else { return Err(corrupt("vector of another type")) };
                if len != *bit_len {
                    return Err(sql_err("22000", format!("different bit lengths {len} and {bit_len}")));
                }
                if stride != *s0 {
                    return Err(corrupt("bad bit string length"));
                }
                data.extend_from_slice(&stored[4..]);
            }
        }
        Ok(())
    }

    fn stored_len(&self, id: usize) -> usize {
        match self {
            Vectors::Empty => 0,
            Vectors::DenseF32 { dim, .. } => dim * 4,
            Vectors::DenseF16 { dim, .. } => dim * 2,
            Vectors::Sparse { offs, .. } => 8 + (offs[id + 1] - offs[id]) * 8,
            Vectors::Bits { stride, .. } => 4 + stride,
        }
    }

    fn write_stored(&self, id: usize, out: &mut Vec<u8>) {
        out.clear();
        match self {
            Vectors::Empty => {}
            Vectors::DenseF32 { dim, data } => {
                let s = &data[id * dim..(id + 1) * dim];
                out.reserve(dim * 4);
                for &x in s {
                    out.extend_from_slice(&x.to_le_bytes());
                }
            }
            Vectors::DenseF16 { dim, data } => {
                let s = &data[id * dim..(id + 1) * dim];
                out.reserve(dim * 2);
                for &x in s {
                    out.extend_from_slice(&x.to_le_bytes());
                }
            }
            Vectors::Sparse { dim, offs, idx, val } => {
                let (s, e) = (offs[id], offs[id + 1]);
                out.reserve(8 + (e - s) * 8);
                out.extend_from_slice(&dim.to_le_bytes());
                out.extend_from_slice(&((e - s) as u32).to_le_bytes());
                for &i in &idx[s..e] {
                    out.extend_from_slice(&i.to_le_bytes());
                }
                for &x in &val[s..e] {
                    out.extend_from_slice(&x.to_le_bytes());
                }
            }
            Vectors::Bits { bit_len, stride, data } => {
                out.reserve(4 + stride);
                out.extend_from_slice(&bit_len.to_le_bytes());
                out.extend_from_slice(&data[id * stride..(id + 1) * stride]);
            }
        }
    }

    /// Odległość dwóch węzłów (identyczna kolejność jak `hnsw::distance`).
    #[inline]
    fn dist(&self, metric: Metric, a: u32, b: u32) -> f64 {
        let (ai, bi) = (a as usize, b as usize);
        match self {
            Vectors::Empty => 0.0,
            Vectors::DenseF32 { dim, data } => {
                let xa = &data[ai * dim..(ai + 1) * dim];
                let xb = &data[bi * dim..(bi + 1) * dim];
                f64::from(dense_f32(metric, xa, xb))
            }
            Vectors::DenseF16 { dim, data } => {
                let xa = &data[ai * dim..(ai + 1) * dim];
                let xb = &data[bi * dim..(bi + 1) * dim];
                f64::from(dense_f16(metric, xa, xb))
            }
            Vectors::Sparse { offs, idx, val, .. } => {
                let (sa, ea) = (offs[ai], offs[ai + 1]);
                let (sb, eb) = (offs[bi], offs[bi + 1]);
                f64::from(sparse_dist(metric, &idx[sa..ea], &val[sa..ea], &idx[sb..eb], &val[sb..eb]))
            }
            Vectors::Bits { stride, data, .. } => {
                let pa = &data[ai * stride..(ai + 1) * stride];
                let pb = &data[bi * stride..(bi + 1) * stride];
                bits_dist(metric, pa, pb)
            }
        }
    }
}

#[inline]
fn dense_f32(metric: Metric, a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0f32; 8];
    let (ac, ar) = a.as_chunks::<8>();
    let (bc, br) = b.as_chunks::<8>();
    match metric {
        Metric::L2 => {
            for (xc, yc) in ac.iter().zip(bc) {
                for i in 0..8 {
                    let d = xc[i] - yc[i];
                    acc[i] += d * d;
                }
            }
            for (&x, &y) in ar.iter().zip(br) {
                let d = x - y;
                acc[0] += d * d;
            }
            ((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7]))
        }
        Metric::L1 => {
            for (xc, yc) in ac.iter().zip(bc) {
                for i in 0..8 {
                    acc[i] += (xc[i] - yc[i]).abs();
                }
            }
            for (&x, &y) in ar.iter().zip(br) {
                acc[0] += (x - y).abs();
            }
            ((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7]))
        }
        _ => {
            for (xc, yc) in ac.iter().zip(bc) {
                for i in 0..8 {
                    acc[i] += xc[i] * yc[i];
                }
            }
            for (&x, &y) in ar.iter().zip(br) {
                acc[0] += x * y;
            }
            -(((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7])))
        }
    }
}

#[inline]
fn dense_f16(metric: Metric, a: &[u16], b: &[u16]) -> f32 {
    let mut acc = [0f32; 8];
    let (ac, ar) = a.as_chunks::<8>();
    let (bc, br) = b.as_chunks::<8>();
    match metric {
        Metric::L2 => {
            for (xc, yc) in ac.iter().zip(bc) {
                for i in 0..8 {
                    let d = half_to_f32(xc[i]) - half_to_f32(yc[i]);
                    acc[i] += d * d;
                }
            }
            for (&x, &y) in ar.iter().zip(br) {
                let d = half_to_f32(x) - half_to_f32(y);
                acc[0] += d * d;
            }
            ((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7]))
        }
        Metric::L1 => {
            for (xc, yc) in ac.iter().zip(bc) {
                for i in 0..8 {
                    acc[i] += (half_to_f32(xc[i]) - half_to_f32(yc[i])).abs();
                }
            }
            for (&x, &y) in ar.iter().zip(br) {
                acc[0] += (half_to_f32(x) - half_to_f32(y)).abs();
            }
            ((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7]))
        }
        _ => {
            for (xc, yc) in ac.iter().zip(bc) {
                for i in 0..8 {
                    acc[i] += half_to_f32(xc[i]) * half_to_f32(yc[i]);
                }
            }
            for (&x, &y) in ar.iter().zip(br) {
                acc[0] += half_to_f32(x) * half_to_f32(y);
            }
            -(((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7])))
        }
    }
}

#[inline]
fn sparse_dist(metric: Metric, ai: &[u32], av: &[f32], bi: &[u32], bv: &[f32]) -> f32 {
    let (mut i, mut j, mut d) = (0, 0, 0.0f32);
    let mut add = |x: f32, y: f32| {
        d += match metric {
            Metric::L2 => (x - y) * (x - y),
            Metric::L1 => (x - y).abs(),
            _ => -(x * y),
        };
    };
    while i < ai.len() || j < bi.len() {
        match (ai.get(i), bi.get(j)) {
            (Some(x), Some(y)) if x == y => {
                add(av[i], bv[j]);
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) if x > y => {
                add(0.0, bv[j]);
                j += 1;
            }
            (Some(_), _) => {
                add(av[i], 0.0);
                i += 1;
            }
            (None, _) => {
                add(0.0, bv[j]);
                j += 1;
            }
        }
    }
    d
}

#[inline]
fn bits_dist(metric: Metric, a: &[u8], b: &[u8]) -> f64 {
    let (mut ab, mut aa, mut bb, mut x) = (0u64, 0u64, 0u64, 0u64);
    let (ac, ar) = a.as_chunks::<8>();
    let (bc, br) = b.as_chunks::<8>();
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

// ---------------------------------------------------------------- Builder (RAM + przelew na dysk)

struct DiskTail {
    meta: Meta,
    visited: Visited,
}

/// Budowniczy indeksu HNSW dla `CREATE INDEX`, `REINDEX` i `VACUUM`.
pub struct Builder {
    spec: Spec,
    budget: usize,
    vectors: Vectors,
    keys: Vec<u8>,
    key_offs: Vec<u32>,
    levels: Vec<u8>,
    upper_count: usize,
    tail: Option<DiskTail>,
}

impl Builder {
    pub fn new(spec: Spec, budget: usize) -> Builder {
        Builder {
            spec,
            budget,
            vectors: Vectors::Empty,
            keys: Vec::new(),
            key_offs: vec![0],
            levels: Vec::new(),
            upper_count: 0,
            tail: None,
        }
    }

    fn estimated_bytes_base(&self) -> usize {
        let n = self.levels.len();
        let cap0 = self.spec.capacity(0);
        let links0 = n.saturating_mul(cap0.saturating_mul(4).saturating_add(1));
        let upper = self.upper_count.saturating_mul(self.spec.m().saturating_mul(8).saturating_add(64));
        self.vectors
            .byte_len()
            .saturating_add(self.keys.len())
            .saturating_add(self.key_offs.len().saturating_mul(4))
            .saturating_add(n)
            .saturating_add(links0)
            .saturating_add(upper)
    }

    fn estimated_bytes_with(&self, key_len: usize, stored_len: usize, level: usize) -> usize {
        let vec_extra = match self.spec.ops.family() {
            Family::Vector | Family::Half => stored_len,
            Family::Sparse => stored_len.saturating_sub(8).saturating_add(size_of::<usize>()),
            Family::Bit => stored_len.saturating_sub(4),
        };
        let cap0 = self.spec.capacity(0);
        let node_extra = vec_extra
            .saturating_add(key_len)
            .saturating_add(4 + 1 + cap0 * 4 + 1)
            .saturating_add(if level > 0 { self.spec.m() * 8 + 64 } else { 0 });
        self.estimated_bytes_base().saturating_add(node_extra)
    }

    pub fn push<P: PageWrite>(&mut self, p: &mut P, ix: &Index, key: &[u8], stored: &[u8]) -> Result<()> {
        interrupt::check()?;
        if let Some(tail) = &mut self.tail {
            let mut g = Graph { p: &mut *p, root: ix.root, spec: self.spec, meta: tail.meta };
            g.insert_with(key, stored, &mut tail.visited, false)?;
            tail.meta = g.meta;
            return Ok(());
        }
        let level = random_level(key, self.spec.m()).min(max_level(&self.spec, key.len()));
        let key_overflow = self.keys.len().saturating_add(key.len()) > u32::MAX as usize;
        let id_overflow = self.levels.len() >= u32::MAX as usize;
        if !self.levels.is_empty() && (key_overflow || id_overflow || self.estimated_bytes_with(key.len(), stored.len(), level) > self.budget) {
            let meta = self.build_and_flush(p, ix)?;
            let mut g = Graph { p: &mut *p, root: ix.root, spec: self.spec, meta };
            let mut visited = Visited::default();
            g.insert_with(key, stored, &mut visited, false)?;
            self.tail = Some(DiskTail { meta: g.meta, visited });
            return Ok(());
        }
        self.vectors.push(self.spec.ops, stored)?;
        self.keys.extend_from_slice(key);
        self.key_offs.push(self.keys.len() as u32);
        self.levels.push(level as u8);
        if level > 0 {
            self.upper_count += 1;
        }
        Ok(())
    }

    pub fn finish<P: PageWrite>(mut self, p: &mut P, ix: &Index) -> Result<()> {
        if let Some(tail) = self.tail.take() {
            let mut g = Graph { p, root: ix.root, spec: self.spec, meta: tail.meta };
            return g.save_meta();
        }
        if self.levels.is_empty() {
            return Ok(());
        }
        let _ = self.build_and_flush(p, ix)?;
        Ok(())
    }

    /// Próbuje dodać węzeł do bufora w pamięci bez dostępu do stron (`CREATE INDEX CONCURRENTLY`).
    /// Zwraca `Ok(false)`, gdy przekroczony został budżet pamięci (wołający odkłada resztę na dysk).
    pub fn try_push_staged(&mut self, key: &[u8], stored: &[u8]) -> Result<bool> {
        interrupt::check()?;
        let level = random_level(key, self.spec.m()).min(max_level(&self.spec, key.len()));
        let key_overflow = self.keys.len().saturating_add(key.len()) > u32::MAX as usize;
        let id_overflow = self.levels.len() >= u32::MAX as usize;
        if !self.levels.is_empty() && (key_overflow || id_overflow || self.estimated_bytes_with(key.len(), stored.len(), level) > self.budget) {
            return Ok(false);
        }
        self.vectors.push(self.spec.ops, stored)?;
        self.keys.extend_from_slice(key);
        self.key_offs.push(self.keys.len() as u32);
        self.levels.push(level as u8);
        if level > 0 {
            self.upper_count += 1;
        }
        Ok(true)
    }

    /// Buduje graf równolegle w pamięci bez trzymania blokady pisarza (`CREATE INDEX CONCURRENTLY`).
    pub fn build_staged(self) -> Result<StagedGraph> {
        if self.levels.is_empty() {
            return Ok(StagedGraph {
                spec: self.spec,
                vectors: Vectors::Empty,
                keys: Vec::new(),
                key_offs: vec![0],
                levels: Vec::new(),
                built: None,
            });
        }
        let n = self.levels.len();
        let cap0 = self.spec.capacity(0);
        let use_dists0 = self.spec.ops.family() != Family::Bit
            && self.estimated_bytes_base().saturating_add(n.saturating_mul(cap0.saturating_mul(4))) <= self.budget;
        let mem = MemGraph::new(self.spec, &self.vectors, &self.levels, use_dists0);
        mem.build(Token::current())?;
        let built = mem.into_built();
        Ok(StagedGraph {
            spec: self.spec,
            vectors: self.vectors,
            keys: self.keys,
            key_offs: self.key_offs,
            levels: self.levels,
            built: Some(built),
        })
    }

    fn build_and_flush<P: PageWrite>(&mut self, p: &mut P, ix: &Index) -> Result<Meta> {
        let n = self.levels.len();
        let cap0 = self.spec.capacity(0);
        let use_dists0 = self.spec.ops.family() != Family::Bit
            && self.estimated_bytes_base().saturating_add(n.saturating_mul(cap0.saturating_mul(4))) <= self.budget;
        let token = Token::current();
        let mem = MemGraph::new(self.spec, &self.vectors, &self.levels, use_dists0);
        mem.build(token)?;
        let meta = mem.flush_to_disk(p, ix, &self.vectors, &self.keys, &self.key_offs, &self.levels)?;
        self.vectors = Vectors::Empty;
        self.keys = Vec::new();
        self.key_offs = vec![0];
        self.levels = Vec::new();
        self.upper_count = 0;
        Ok(meta)
    }
}

/// Gotowy graf HNSW zbudowany w pamięci poza blokadą pisarza.
pub struct StagedGraph {
    spec: Spec,
    vectors: Vectors,
    keys: Vec<u8>,
    key_offs: Vec<u32>,
    levels: Vec<u8>,
    built: Option<BuiltShards>,
}

impl StagedGraph {
    pub fn flush_to_disk<P: PageWrite>(self, p: &mut P, ix: &Index) -> Result<bool> {
        let Some(built) = self.built else { return Ok(false) };
        let _ = flush_built(p, ix, self.spec, &built, &self.vectors, &self.keys, &self.key_offs, &self.levels)?;
        Ok(true)
    }
}

struct BuiltShards {
    cap0: usize,
    shard_bits: u32,
    shard_mask: usize,
    shards: Vec<Shard>,
    entry: (u32, usize),
}

impl BuiltShards {
    fn read_neighbors(&self, id: u32, layer: usize, out: &mut Vec<u32>) {
        out.clear();
        let si = (id as usize) & self.shard_mask;
        let li = (id as usize) >> self.shard_bits;
        let shard = &self.shards[si];
        if layer == 0 {
            let n = usize::from(shard.len0[li]);
            let base = li * self.cap0;
            out.extend_from_slice(&shard.links0[base..base + n]);
        } else if let Some(layers) = shard.upper.get(&id)
            && let Some(list) = layers.get(layer - 1)
        {
            out.extend(list.iter().map(|&(nbr, _)| nbr));
        }
    }
}

// ---------------------------------------------------------------- równoległy graf w pamięci

#[derive(Debug, Clone, Copy, PartialEq)]
struct MCand {
    d: f64,
    id: u32,
}

impl Eq for MCand {}
impl Ord for MCand {
    fn cmp(&self, o: &Self) -> Ordering {
        self.d.total_cmp(&o.d).then(self.id.cmp(&o.id))
    }
}
impl PartialOrd for MCand {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

struct Shard {
    links0: Vec<u32>,
    dists0: Vec<f32>,
    len0: Vec<u8>,
    upper: HashMap<u32, Vec<Vec<(u32, f32)>>>,
}

struct Scratch {
    visited: Vec<u16>,
    epoch: u16,
    c: BinaryHeap<Reverse<MCand>>,
    w: BinaryHeap<MCand>,
    eps: Vec<MCand>,
    layer_w: Vec<MCand>,
    chosen: Vec<MCand>,
    pruned: Vec<MCand>,
    cands: Vec<MCand>,
    nbrs: Vec<u32>,
    around: Vec<u32>,
    last: Vec<u32>,
    led: Vec<u32>,
    queue: VecDeque<u32>,
}

impl Scratch {
    fn new(n: usize) -> Scratch {
        Scratch {
            visited: vec![0u16; n],
            epoch: 0,
            c: BinaryHeap::new(),
            w: BinaryHeap::new(),
            eps: Vec::new(),
            layer_w: Vec::new(),
            chosen: Vec::new(),
            pruned: Vec::new(),
            cands: Vec::new(),
            nbrs: Vec::new(),
            around: Vec::new(),
            last: Vec::new(),
            led: Vec::new(),
            queue: VecDeque::new(),
        }
    }

    #[inline]
    fn next_gen(&mut self) {
        if self.epoch == u16::MAX {
            self.visited.fill(0);
            self.epoch = 1;
        } else {
            self.epoch += 1;
        }
    }

    #[inline]
    fn mark(&mut self, id: u32) -> bool {
        let slot = &mut self.visited[id as usize];
        if *slot == self.epoch {
            false
        } else {
            *slot = self.epoch;
            true
        }
    }
}

struct MemGraph<'a> {
    spec: Spec,
    metric: Metric,
    vectors: &'a Vectors,
    levels: &'a [u8],
    cap0: usize,
    use_dists0: bool,
    shard_bits: u32,
    shard_mask: usize,
    shards: Vec<RwLock<Shard>>,
    entry: RwLock<(u32, usize)>,
}

impl<'a> MemGraph<'a> {
    fn new(spec: Spec, vectors: &'a Vectors, levels: &'a [u8], use_dists0: bool) -> MemGraph<'a> {
        let n = levels.len();
        let cap0 = spec.capacity(0);
        let shard_bits = match n {
            0..=1023 => 6,
            1024..=4095 => 7,
            4096..=16383 => 8,
            16384..=65535 => 9,
            65536..=262143 => 10,
            _ => 11,
        };
        let shard_count = 1usize << shard_bits;
        let shard_mask = shard_count - 1;
        let mut shards: Vec<Shard> = (0..shard_count)
            .map(|s| {
                let local_n = (n + shard_mask - s) >> shard_bits;
                Shard {
                    links0: vec![0u32; local_n * cap0],
                    dists0: if use_dists0 { vec![0f32; local_n * cap0] } else { Vec::new() },
                    len0: vec![0u8; local_n],
                    upper: HashMap::new(),
                }
            })
            .collect();
        for (id, &lvl) in levels.iter().enumerate() {
            if lvl > 0 {
                shards[id & shard_mask].upper.insert(id as u32, vec![Vec::new(); usize::from(lvl)]);
            }
        }
        let shards = shards.into_iter().map(RwLock::new).collect();
        MemGraph {
            spec,
            metric: spec.ops.metric(),
            vectors,
            levels,
            cap0,
            use_dists0,
            shard_bits,
            shard_mask,
            shards,
            entry: RwLock::new((0, usize::from(levels[0]))),
        }
    }

    #[inline]
    fn loc(&self, id: u32) -> (usize, usize) {
        ((id as usize) & self.shard_mask, (id as usize) >> self.shard_bits)
    }

    #[inline]
    fn dist(&self, a: u32, b: u32) -> f64 {
        self.vectors.dist(self.metric, a, b)
    }

    fn read_neighbors(&self, id: u32, layer: usize, out: &mut Vec<u32>) {
        out.clear();
        let (si, li) = self.loc(id);
        let shard = self.shards[si].read().unwrap_or_else(|e| e.into_inner());
        if layer == 0 {
            let n = usize::from(shard.len0[li]);
            let base = li * self.cap0;
            out.extend_from_slice(&shard.links0[base..base + n]);
        } else if let Some(layers) = shard.upper.get(&id)
            && let Some(list) = layers.get(layer - 1)
        {
            out.extend(list.iter().map(|&(nbr, _)| nbr));
        }
    }

    fn points_to_any(&self, id: u32, layer: usize, targets: &[u32]) -> bool {
        let (si, li) = self.loc(id);
        let shard = self.shards[si].read().unwrap_or_else(|e| e.into_inner());
        if layer == 0 {
            let n = usize::from(shard.len0[li]);
            let base = li * self.cap0;
            shard.links0[base..base + n].iter().any(|x| targets.contains(x))
        } else if let Some(layers) = shard.upper.get(&id)
            && let Some(list) = layers.get(layer - 1)
        {
            list.iter().any(|&(x, _)| targets.contains(&x))
        } else {
            false
        }
    }

    fn set_own_neighbors(&self, id: u32, layer: usize, list: &[MCand]) {
        let cap = self.spec.capacity(layer);
        let len = list.len().min(cap);
        let (si, li) = self.loc(id);
        let mut shard = self.shards[si].write().unwrap_or_else(|e| e.into_inner());
        if layer == 0 {
            shard.len0[li] = len as u8;
            let base = li * self.cap0;
            for (i, c) in list.iter().take(len).enumerate() {
                shard.links0[base + i] = c.id;
                if self.use_dists0 {
                    shard.dists0[base + i] = c.d as f32;
                }
            }
        } else if let Some(layers) = shard.upper.get_mut(&id)
            && let Some(dst) = layers.get_mut(layer - 1)
        {
            dst.clear();
            dst.extend(list.iter().take(len).map(|c| (c.id, c.d as f32)));
        }
    }

    fn search_layer(&self, q: u32, eps: &[MCand], ef: usize, layer: usize, sc: &mut Scratch) {
        sc.c.clear();
        sc.w.clear();
        for &ep in eps {
            sc.c.push(Reverse(ep));
            sc.w.push(ep);
        }
        while let Some(Reverse(cur)) = sc.c.pop() {
            if sc.w.peek().is_some_and(|f| cur.d > f.d) {
                break;
            }
            self.read_neighbors(cur.id, layer, &mut sc.nbrs);
            for i in 0..sc.nbrs.len() {
                let e = sc.nbrs[i];
                if !sc.mark(e) {
                    continue;
                }
                let cand = MCand { d: self.dist(q, e), id: e };
                if sc.w.len() < ef || sc.w.peek().is_some_and(|f| cand < *f) {
                    sc.c.push(Reverse(cand));
                    sc.w.push(cand);
                    if sc.w.len() > ef {
                        sc.w.pop();
                    }
                }
            }
        }
        sc.layer_w.clear();
        let mut sorted = std::mem::take(&mut sc.w).into_sorted_vec();
        std::mem::swap(&mut sc.layer_w, &mut sorted);
        sc.w = BinaryHeap::new();
    }

    fn descend(&self, q: u32, entry: u32, entry_level: usize, to: usize, sc: &mut Scratch) {
        sc.eps.clear();
        sc.eps.push(MCand { d: self.dist(q, entry), id: entry });
        for layer in (to + 1..=entry_level).rev() {
            sc.next_gen();
            for i in 0..sc.eps.len() {
                let ep_id = sc.eps[i].id;
                sc.mark(ep_id);
            }
            let eps_copy = std::mem::take(&mut sc.eps);
            self.search_layer(q, &eps_copy, 1, layer, sc);
            std::mem::swap(&mut sc.eps, &mut sc.layer_w);
            sc.eps.truncate(1);
        }
    }

    fn select(&self, cands: &[MCand], lm: usize, chosen: &mut Vec<MCand>, pruned: &mut Vec<MCand>) {
        chosen.clear();
        if cands.len() <= lm {
            chosen.extend_from_slice(cands);
            return;
        }
        pruned.clear();
        for &c in cands {
            if chosen.len() >= lm {
                break;
            }
            let mut good = true;
            for x in chosen.iter() {
                if self.dist(c.id, x.id) <= c.d {
                    good = false;
                    break;
                }
            }
            if good { chosen.push(c) } else { pruned.push(c) }
        }
        for &c in pruned.iter() {
            if chosen.len() >= lm {
                break;
            }
            chosen.push(c);
        }
    }

    fn nearer(&self, others: &[MCand], c: MCand) -> Option<MCand> {
        for x in others {
            let d = self.dist(c.id, x.id);
            if d <= c.d {
                return Some(MCand { d, id: x.id });
            }
        }
        None
    }

    fn nearest(&self, from: impl Iterator<Item = u32>, x: u32) -> Option<MCand> {
        let mut near: Option<MCand> = None;
        for y in from {
            if y != x {
                let d = self.dist(x, y);
                if near.is_none_or(|n| d < n.d) {
                    near = Some(MCand { d, id: y });
                }
            }
        }
        near
    }

    /// Atomowe dołączenie `new` do listy sąsiadów węzła `e` (trzyma blokadę tylko jednego wycinka).
    fn connect(&self, e: u32, layer: usize, new: MCand, cands: &mut Vec<MCand>) -> Option<(MCand, u32)> {
        if e == new.id || usize::from(self.levels[e as usize]) < layer {
            return None;
        }
        let lm = self.spec.capacity(layer);
        let (si, li) = self.loc(e);
        let mut shard = self.shards[si].write().unwrap_or_else(|e| e.into_inner());
        cands.clear();
        if layer == 0 {
            let n = usize::from(shard.len0[li]);
            let base = li * self.cap0;
            if shard.links0[base..base + n].contains(&new.id) {
                return None;
            }
            if n < lm {
                shard.links0[base + n] = new.id;
                if self.use_dists0 {
                    shard.dists0[base + n] = new.d as f32;
                }
                shard.len0[li] = (n + 1) as u8;
                return None;
            }
            for i in 0..n {
                let x = shard.links0[base + i];
                if x != e {
                    let d = if self.use_dists0 { f64::from(shard.dists0[base + i]) } else { self.dist(e, x) };
                    cands.push(MCand { d, id: x });
                }
            }
        } else {
            let layers = shard.upper.get_mut(&e)?;
            let list = layers.get_mut(layer - 1)?;
            if list.iter().any(|&(x, _)| x == new.id) {
                return None;
            }
            if list.len() < lm {
                list.push((new.id, new.d as f32));
                return None;
            }
            for &(x, d) in list.iter() {
                if x != e {
                    cands.push(MCand { d: f64::from(d), id: x });
                }
            }
        }
        cands.push(new);
        cands.sort_unstable();
        cands.dedup_by_key(|c| c.id);
        let mut out = None;
        if cands.len() > lm {
            let mut via = None;
            for i in (0..cands.len()).rev() {
                let c = cands[i];
                if c.id == new.id {
                    continue;
                }
                let d = self.dist(new.id, c.id);
                if c > new && d <= c.d {
                    out = Some((MCand { d, id: cands.remove(i).id }, new.id));
                    break;
                }
                if c < new && d <= new.d {
                    via = Some(MCand { d, id: c.id });
                    break;
                }
            }
            if let Some(near) = via {
                cands.retain(|c| c.id != new.id);
                out = Some((MCand { d: near.d, id: new.id }, near.id));
            }
            if out.is_none() {
                for i in (1..cands.len()).rev().take(CHECKED_FURTHEST) {
                    if let Some(near) = self.nearer(&cands[..i], cands[i]) {
                        out = Some((MCand { d: near.d, id: cands.remove(i).id }, near.id));
                        break;
                    }
                }
            }
            if out.is_none()
                && let Some(gone) = cands.pop()
                && let Some(near) = self.nearest(cands.iter().map(|c| c.id), gone.id)
            {
                out = Some((MCand { d: near.d, id: gone.id }, near.id));
            }
        }
        if layer == 0 {
            let base = li * self.cap0;
            let len = cands.len().min(lm);
            shard.len0[li] = len as u8;
            for (i, c) in cands.iter().take(len).enumerate() {
                shard.links0[base + i] = c.id;
                if self.use_dists0 {
                    shard.dists0[base + i] = c.d as f32;
                }
            }
        } else if let Some(layers) = shard.upper.get_mut(&e)
            && let Some(list) = layers.get_mut(layer - 1)
        {
            list.clear();
            list.extend(cands.iter().take(lm).map(|c| (c.id, c.d as f32)));
        }
        out
    }

    fn leads(&self, from: &[u32], layer: usize, to: u32) -> bool {
        from.iter().any(|&x| x != to && self.points_to_any(x, layer, &[to]))
    }

    fn leads_in_two(&self, e: u32, from: &[u32], layer: usize, to: u32, last: &mut Vec<u32>, tmp: &mut Vec<u32>) -> bool {
        if self.leads(from, layer, to) {
            return true;
        }
        last.clear();
        self.read_neighbors(to, layer, tmp);
        for &w in tmp.iter() {
            if w != e && w != to && self.points_to_any(w, layer, &[to]) {
                last.push(w);
            }
        }
        if last.is_empty() {
            return false;
        }
        from.iter().filter(|&&x| x != to).any(|&x| last.contains(&x) || self.points_to_any(x, layer, last))
    }

    fn swap_spare(&self, e: u32, layer: usize, new: u32, sc: &mut Scratch) -> bool {
        self.read_neighbors(e, layer, &mut sc.around);
        if sc.around.contains(&new) {
            return true;
        }
        sc.led.clear();
        self.read_neighbors(new, layer, &mut sc.nbrs);
        sc.led.extend_from_slice(&sc.nbrs);
        for i in 0..sc.around.len() {
            let x = sc.around[i];
            self.read_neighbors(x, layer, &mut sc.nbrs);
            sc.led.extend(sc.nbrs.iter().copied().filter(|&y| y != x));
        }
        let Some(victim) = (0..sc.around.len()).rev().find_map(|i| sc.led.contains(&sc.around[i]).then_some(sc.around[i])) else {
            return false;
        };
        let d_new = self.dist(e, new) as f32;
        let (si, li) = self.loc(e);
        let mut shard = self.shards[si].write().unwrap_or_else(|e| e.into_inner());
        if layer == 0 {
            let n = usize::from(shard.len0[li]);
            let base = li * self.cap0;
            let live = &mut shard.links0[base..base + n];
            if live.contains(&new) {
                return true;
            }
            if let Some(pos) = live.iter().position(|&x| x == victim) {
                live[pos] = new;
                if self.use_dists0 {
                    shard.dists0[base + pos] = d_new;
                }
                return true;
            }
        } else if let Some(layers) = shard.upper.get_mut(&e)
            && let Some(list) = layers.get_mut(layer - 1)
        {
            if list.iter().any(|&(x, _)| x == new) {
                return true;
            }
            if let Some(pos) = list.iter().position(|&(x, _)| x == victim) {
                list[pos] = (new, d_new);
                return true;
            }
        }
        false
    }

    fn hang(&self, e: u32, layer: usize, x: u32, sc: &mut Scratch) {
        sc.next_gen();
        sc.mark(e);
        sc.queue.clear();
        sc.queue.push_back(e);
        let cap = self.spec.capacity(layer);
        while let Some(y) = sc.queue.pop_front() {
            self.read_neighbors(y, layer, &mut sc.nbrs);
            if sc.nbrs.contains(&x) {
                return;
            }
            if sc.nbrs.is_empty() {
                continue;
            }
            if sc.nbrs.len() < cap {
                let d_x = self.dist(y, x) as f32;
                let (si, li) = self.loc(y);
                let mut shard = self.shards[si].write().unwrap_or_else(|e| e.into_inner());
                if layer == 0 {
                    let n = usize::from(shard.len0[li]);
                    let base = li * self.cap0;
                    if shard.links0[base..base + n].contains(&x) {
                        return;
                    }
                    if n < cap {
                        shard.links0[base + n] = x;
                        if self.use_dists0 {
                            shard.dists0[base + n] = d_x;
                        }
                        shard.len0[li] = (n + 1) as u8;
                        return;
                    }
                } else if let Some(layers) = shard.upper.get_mut(&y)
                    && let Some(list) = layers.get_mut(layer - 1)
                {
                    if list.iter().any(|&(z, _)| z == x) {
                        return;
                    }
                    if list.len() < cap {
                        list.push((x, d_x));
                        return;
                    }
                }
            }
            if self.swap_spare(y, layer, x, sc) {
                return;
            }
            // `swap_spare` nadpisuje `sc.nbrs`, więc wczytujemy sąsiadów `y` ponownie.
            self.read_neighbors(y, layer, &mut sc.nbrs);
            for i in 0..sc.nbrs.len() {
                let z = sc.nbrs[i];
                if sc.mark(z) {
                    sc.queue.push_back(z);
                }
            }
        }
    }

    fn link(&self, mut e: u32, layer: usize, mut new: MCand, keep: bool, sc: &mut Scratch) -> bool {
        let mut linked = true;
        for step in 0..MAX_HANDOVERS {
            let Some((gone, via)) = self.connect(e, layer, new, &mut sc.cands) else { break };
            if step == 0 && gone.id == new.id {
                linked = false;
                if !keep {
                    break;
                }
            }
            self.read_neighbors(e, layer, &mut sc.around);
            if sc.around.contains(&gone.id) {
                break;
            }
            // Najpierw sprawdź sam `via`, który ma prowadzić do `gone` (taniej niż `leads_in_two`).
            if (via != gone.id && self.points_to_any(via, layer, &[gone.id]))
                || self.leads_in_two(e, &sc.around, layer, gone.id, &mut sc.last, &mut sc.nbrs)
            {
                break;
            }
            if (step >= QUICK_HANDOVERS || gone.id == new.id && gone.d >= new.d) && self.swap_spare(e, layer, gone.id, sc) {
                break;
            }
            (e, new) = (via, gone);
            if step + 1 == MAX_HANDOVERS {
                self.hang(e, layer, new.id, sc);
            }
        }
        linked
    }

    fn squeeze_in(&self, r: u32, near: u32, layer: usize) {
        let cap = self.spec.capacity(layer);
        let d_near_r = self.dist(near, r) as f32;
        let moved = {
            let (si, li) = self.loc(near);
            let mut shard = self.shards[si].write().unwrap_or_else(|e| e.into_inner());
            if layer == 0 {
                let n = usize::from(shard.len0[li]);
                let base = li * self.cap0;
                if n == 0 || shard.links0[base..base + n].contains(&r) {
                    return;
                }
                let moved = shard.links0[base + n - 1];
                shard.links0[base + n - 1] = r;
                if self.use_dists0 {
                    shard.dists0[base + n - 1] = d_near_r;
                }
                moved
            } else if let Some(layers) = shard.upper.get_mut(&near)
                && let Some(list) = layers.get_mut(layer - 1)
            {
                if list.is_empty() || list.iter().any(|&(x, _)| x == r) {
                    return;
                }
                let (moved, _) = list.pop().expect("non-empty");
                list.push((r, d_near_r));
                moved
            } else {
                return;
            }
        };
        let d_r_moved = self.dist(r, moved) as f32;
        let (si, li) = self.loc(r);
        let mut shard = self.shards[si].write().unwrap_or_else(|e| e.into_inner());
        if layer == 0 {
            let n = usize::from(shard.len0[li]);
            let base = li * self.cap0;
            if shard.links0[base..base + n].contains(&moved) {
                return;
            }
            let at = n.min(cap - 1);
            shard.links0[base + at] = moved;
            if self.use_dists0 {
                shard.dists0[base + at] = d_r_moved;
            }
            shard.len0[li] = (at + 1) as u8;
        } else if let Some(layers) = shard.upper.get_mut(&r)
            && let Some(list) = layers.get_mut(layer - 1)
        {
            if list.iter().any(|&(x, _)| x == moved) {
                return;
            }
            list.truncate(cap - 1);
            list.push((moved, d_r_moved));
        }
    }

    fn insert_with_entry(&self, id: u32, level: usize, ep: u32, top: usize, sc: &mut Scratch) {
        let upto = level.min(top);
        self.descend(id, ep, top, upto, sc);
        let ef = usize::from(self.spec.ef_construction);
        for layer in (0..=upto).rev() {
            sc.next_gen();
            for i in 0..sc.eps.len() {
                let cid = sc.eps[i].id;
                sc.mark(cid);
            }
            sc.mark(id);
            let eps_copy = std::mem::take(&mut sc.eps);
            self.search_layer(id, &eps_copy, ef, layer, sc);
            self.select(&sc.layer_w, self.spec.capacity(layer), &mut sc.chosen, &mut sc.pruned);
            self.set_own_neighbors(id, layer, &sc.chosen);
            let mut linked = sc.chosen.is_empty();
            for i in 0..sc.chosen.len() {
                let c = sc.chosen[i];
                linked |= self.link(c.id, layer, MCand { d: c.d, id }, false, sc);
            }
            if !linked {
                self.squeeze_in(id, sc.chosen[0].id, layer);
            }
            std::mem::swap(&mut sc.eps, &mut sc.layer_w);
        }
    }

    fn insert_node(&self, id: u32, sc: &mut Scratch) {
        let level = usize::from(self.levels[id as usize]);
        let (ep, top) = *self.entry.read().unwrap_or_else(|e| e.into_inner());
        if level > top {
            let mut guard = self.entry.write().unwrap_or_else(|e| e.into_inner());
            let (ep, top) = *guard;
            self.insert_with_entry(id, level, ep, top, sc);
            if level > top {
                *guard = (id, level);
            }
        } else {
            self.insert_with_entry(id, level, ep, top, sc);
        }
    }

    fn build(&self, token: Token) -> Result<()> {
        let n = self.levels.len();
        if n <= 1 {
            return Ok(());
        }
        #[cfg(test)]
        let under_sched = crate::sync::sched::index().is_some();
        #[cfg(not(test))]
        let under_sched = false;

        let threads = if n < PARALLEL_MIN || token.is_stepped() || under_sched {
            1
        } else {
            std::thread::available_parallelism().map_or(1, |x| x.get()).min((n / 128).max(1))
        };

        let warm = n.min(WARMUP);
        let mut sc = Scratch::new(n);
        for id in 1..warm {
            if token.is_stepped() {
                interrupt::check()?;
            } else {
                token.check()?;
            }
            self.insert_node(id as u32, &mut sc);
        }
        if warm >= n {
            return Ok(());
        }
        if threads <= 1 {
            for id in warm..n {
                if token.is_stepped() {
                    interrupt::check()?;
                } else if id & 31 == 0 {
                    token.check()?;
                }
                self.insert_node(id as u32, &mut sc);
            }
            return Ok(());
        }

        let next = AtomicUsize::new(warm);
        let cancelled = AtomicBool::new(false);
        let first_err: Mutex<Option<Error>> = Mutex::new(None);
        let worker = |sc: &mut Scratch| {
            loop {
                if cancelled.load(AtomicOrder::Relaxed) {
                    break;
                }
                if let Err(e) = token.check() {
                    cancelled.store(true, AtomicOrder::Relaxed);
                    let mut err = first_err.lock().unwrap_or_else(|e| e.into_inner());
                    if err.is_none() {
                        *err = Some(e);
                    }
                    break;
                }
                let start = next.fetch_add(CHUNK, AtomicOrder::Relaxed);
                if start >= n {
                    break;
                }
                let end = (start + CHUNK).min(n);
                for id in start..end {
                    if cancelled.load(AtomicOrder::Relaxed) {
                        return;
                    }
                    self.insert_node(id as u32, sc);
                }
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..threads {
                let mut wsc = Scratch::new(n);
                scope.spawn(move || worker(&mut wsc));
            }
            worker(&mut sc);
        });
        if let Some(e) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
            return Err(e);
        }
        self.repair_layer0(&mut sc);
        Ok(())
    }

    /// Po równoległym wstawianiu dwa wątki mogą naraz usunąć dwie różne krawędzie zapasowe do tego samego węzła
    /// (wyścig sprawdzenie → zapis w `leads_in_two`). Jedno przejście wszerz po płaskich tablicach warstwy 0
    /// wychwytuje i naprawia każdy nieosiągalny węzeł (dla grafu spójnego kosztuje ~1 ms na 100 tys. węzłów).
    fn repair_layer0(&self, sc: &mut Scratch) {
        let n = self.levels.len();
        let (entry, entry_level) = *self.entry.read().unwrap_or_else(|e| e.into_inner());
        let ef = usize::from(self.spec.ef_construction).max(32);
        let max_links = usize::from(self.spec.m).clamp(1, 4);
        let mut reached = vec![false; n];
        let mut queue = VecDeque::new();
        let mut nbrs = Vec::new();
        let mut cands: Vec<MCand> = Vec::new();
        for _round in 0..8 {
            reached.fill(false);
            queue.clear();
            reached[entry as usize] = true;
            queue.push_back(entry);
            let mut reached_count = 1usize;
            while let Some(u) = queue.pop_front() {
                self.read_neighbors(u, 0, &mut nbrs);
                for &v in &nbrs {
                    if !reached[v as usize] {
                        reached[v as usize] = true;
                        reached_count += 1;
                        queue.push_back(v);
                    }
                }
            }
            if reached_count == n {
                return;
            }
            for u in 0..n {
                if reached[u] {
                    continue;
                }
                let uid = u as u32;
                cands.clear();
                // Najpierw najbliżsi już osiągalni sąsiedzi samego `u`.
                self.read_neighbors(uid, 0, &mut nbrs);
                for &v in &nbrs {
                    if reached[v as usize] && !cands.iter().any(|c| c.id == v) {
                        cands.push(MCand { d: self.dist(uid, v), id: v });
                    }
                }
                if cands.is_empty() {
                    self.descend(uid, entry, entry_level, 0, sc);
                    sc.next_gen();
                    for i in 0..sc.eps.len() {
                        let cid = sc.eps[i].id;
                        sc.mark(cid);
                    }
                    let eps_copy = std::mem::take(&mut sc.eps);
                    self.search_layer(uid, &eps_copy, ef, 0, sc);
                    for c in &sc.layer_w {
                        if reached[c.id as usize] && !cands.iter().any(|x| x.id == c.id) {
                            cands.push(*c);
                        }
                    }
                }
                if cands.is_empty() {
                    cands.push(MCand { d: self.dist(uid, entry), id: entry });
                }
                cands.sort_by(|a, b| a.d.total_cmp(&b.d).then_with(|| a.id.cmp(&b.id)));
                cands.truncate(max_links);
                for (idx, &near) in cands.iter().enumerate() {
                    let keep = idx == 0;
                    let linked = self.link(near.id, 0, MCand { d: near.d, id: uid }, keep, sc);
                    if keep && !linked && !self.points_to_any(near.id, 0, &[uid]) {
                        self.squeeze_in(uid, near.id, 0);
                    }
                    self.link(uid, 0, MCand { d: near.d, id: near.id }, keep, sc);
                }
                // Oznacz `u` i wszystko, co jest od niego osiągalne.
                reached[u] = true;
                reached_count += 1;
                queue.push_back(uid);
                while let Some(cur) = queue.pop_front() {
                    self.read_neighbors(cur, 0, &mut nbrs);
                    for &v in &nbrs {
                        if !reached[v as usize] {
                            reached[v as usize] = true;
                            reached_count += 1;
                            queue.push_back(v);
                        }
                    }
                }
                if reached_count == n {
                    break;
                }
            }
        }
    }

    fn into_built(self) -> BuiltShards {
        BuiltShards {
            cap0: self.cap0,
            shard_bits: self.shard_bits,
            shard_mask: self.shard_mask,
            shards: self.shards.into_iter().map(|s| s.into_inner().unwrap_or_else(|e| e.into_inner())).collect(),
            entry: self.entry.into_inner().unwrap_or_else(|e| e.into_inner()),
        }
    }

    fn flush_to_disk<P: PageWrite>(
        self,
        p: &mut P,
        ix: &Index,
        vectors: &Vectors,
        keys: &[u8],
        key_offs: &[u32],
        levels: &[u8],
    ) -> Result<Meta> {
        let spec = self.spec;
        let built = self.into_built();
        flush_built(p, ix, spec, &built, vectors, keys, key_offs, levels)
    }
}

#[allow(clippy::too_many_arguments)]
fn flush_built<P: PageWrite>(
    p: &mut P,
    ix: &Index,
    spec: Spec,
    built: &BuiltShards,
    vectors: &Vectors,
    keys: &[u8],
    key_offs: &[u32],
    levels: &[u8],
) -> Result<Meta> {
    let n = levels.len();
    let map = get_u64(p.read(ix.root)?, OFF_MAP);
    let key_of = |id: usize| &keys[key_offs[id] as usize..key_offs[id + 1] as usize];

    // Najpierw zapisz łańcuchy przepełnienia (dla wektorów nie mieszczących się w rekordzie strony).
    let mut overflow_pages: HashMap<u32, PageId> = HashMap::new();
    let mut vec_buf = Vec::new();
    for id in 0..n {
        interrupt::check()?;
        let level = usize::from(levels[id]);
        let kl = key_offs[id + 1] as usize - key_offs[id] as usize;
        let vl = vectors.stored_len(id);
        if record_size(&spec, level, kl, vl) > MAX_RECORD {
            vectors.write_stored(id, &mut vec_buf);
            let first = overflow::write(&mut *p, &vec_buf)?;
            overflow_pages.insert(id as u32, first);
        }
    }

    // Wyznacz układ wszystkich stron węzłów w jednym przebiegu.
    let mut refs = vec![0u64; n];
    let mut pages: Vec<(PageId, usize, usize)> = Vec::new();
    let mut offs = vec![0u16; n];
    let mut cur_page = p.allocate()?;
    let mut page_start = 0usize;
    let mut slots_used = 0usize;
    let mut bytes_used = 0usize;
    for id in 0..n {
        let level = usize::from(levels[id]);
        let kl = key_offs[id + 1] as usize - key_offs[id] as usize;
        let is_ov = overflow_pages.contains_key(&(id as u32));
        let vl = vectors.stored_len(id);
        let rec_len = record_size(&spec, level, kl, if is_ov { 8 } else { vl });
        let need = SLOTS + 2 * (slots_used + 1) + bytes_used + rec_len;
        if slots_used > 0 && (slots_used >= MAX_SLOTS || need > PAGE_SIZE) {
            pages.push((cur_page, page_start, id));
            cur_page = p.allocate()?;
            page_start = id;
            slots_used = 0;
            bytes_used = 0;
        }
        bytes_used += rec_len;
        let off = PAGE_SIZE - bytes_used;
        offs[id] = off as u16;
        refs[id] = make_ref(cur_page, slots_used);
        slots_used += 1;
    }
    pages.push((cur_page, page_start, n));

    // Zapisz każdą stronę węzłów dokładnie raz.
    let mut nbrs = Vec::new();
    for (pi, &(page_id, start_id, end_id)) in pages.iter().enumerate() {
        interrupt::check()?;
        let next_page = pages.get(pi + 1).map_or(0, |x| x.0);
        let count = end_id - start_id;
        let page_start_off = offs[end_id - 1];
        let buf = p.overwrite(page_id)?;
        buf.fill(0);
        buf[OFF_TYPE] = PageType::HnswNodes as u8;
        put_u16(buf, OFF_SLOT_COUNT, count as u16);
        put_u16(buf, OFF_START, page_start_off);
        put_u16(buf, OFF_DEAD, 0);
        put_u64(buf, OFF_NEXT, next_page);
        put_u64(buf, OFF_NEXT_EMPTY, 0);
        for id in start_id..end_id {
            let slot = id - start_id;
            let off = usize::from(offs[id]);
            let level = usize::from(levels[id]);
            let key = key_of(id);
            let vl = vectors.stored_len(id);
            let ov = overflow_pages.get(&(id as u32)).copied();
            let rec = Rec { off, level, key_len: key.len(), vec_len: vl, overflow: ov.is_some() };
            put_u16(buf, SLOTS + 2 * slot, off as u16);
            buf[off] = level as u8;
            buf[off + 1] = if ov.is_some() { IN_OVERFLOW } else { 0 };
            put_u16(buf, off + 2, key.len() as u16);
            put_u32(buf, off + 4, vl as u32);
            for layer in 0..=level {
                built.read_neighbors(id as u32, layer, &mut nbrs);
                let cap = spec.capacity(layer);
                let cnt = nbrs.len().min(cap);
                buf[off + RECORD_HEADER + layer] = cnt as u8;
                let base = rec.layer_start(&spec, layer);
                for (i, &nbr) in nbrs.iter().take(cnt).enumerate() {
                    put_ref(buf, base + i * REF_LEN, refs[nbr as usize]);
                }
            }
            let k_at = rec.key_start(&spec);
            buf[k_at..k_at + key.len()].copy_from_slice(key);
            let v_at = rec.vec_start(&spec);
            if let Some(first) = ov {
                put_u64(buf, v_at, first);
            } else {
                vectors.write_stored(id, &mut vec_buf);
                buf[v_at..v_at + vec_buf.len()].copy_from_slice(&vec_buf);
            }
        }
    }

    // Wpisz mapę klucz wiersza → węzeł.
    let mut tree = BTree::new(&mut *p, Root::Fixed(map));
    for (id, &r) in refs.iter().enumerate() {
        interrupt::check()?;
        if !tree.insert_new(key_of(id), &r.to_le_bytes()[..REF_LEN])? {
            return Err(corrupt("row is already in the index"));
        }
    }

    let (entry_id, entry_level) = built.entry;
    let meta = Meta {
        entry: refs[entry_id as usize],
        entry_level,
        first: pages[0].0,
        insert: pages[pages.len() - 1].0,
        empty: 0,
        count: n as u64,
        map,
    };
    let buf = p.write(ix.root)?;
    put_u64(buf, OFF_ENTRY, meta.entry);
    buf[OFF_ENTRY_LEVEL] = meta.entry_level as u8;
    put_u64(buf, OFF_FIRST, meta.first);
    put_u64(buf, OFF_INSERT, meta.insert);
    put_u64(buf, OFF_EMPTY, meta.empty);
    put_u64(buf, OFF_COUNT, meta.count);
    put_u64(buf, OFF_MAP, meta.map);
    Ok(meta)
}
