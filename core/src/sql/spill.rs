//! Zapis tymczasowy na dysku (`work_mem`, `maintenance_work_mem`; 0.16.0, 28a).
//!
//! Gdy sortowanie, grupowanie, złączenie, `DISTINCT`, `UNION`/`INTERSECT`/`EXCEPT`, budowa indeksu,
//! kursor, `WITH` albo duży wynik nie mieszczą się w limicie pamięci, nadmiar trafia do pliku
//! tymczasowego. Dla bazy zaszyfrowanej każdy blok ma własny, losowy klucz sesyjny (XAES-256-GCM),
//! a plik jest zawsze usuwany przy porzuceniu (`Drop`).

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use crate::sync::atomic::{AtomicU64, Ordering as AtomicOrder};
use crate::sync::{Arc, Mutex};

use super::array::{Array, Dimension};
use super::bits::BitString;
use super::codec::Reader;
use super::collation::Collation;
use super::datetime::TimeTz;
use super::enum_type::EnumLabel;
use super::geo::{GeoKind, Geometry};
use super::hstore::Hstore;
use super::interval::Interval;
use super::json::{Json, Jsonb};
use super::ltree::{Lquery, Ltree, Ltxtquery};
use super::mac::Mac;
use super::money::Money;
use super::net::Inet;
use super::numeric::Numeric;
use super::oid::{Reg, RegKind};
use super::plan::SortKey;
use super::range::{Multirange, Range, RangeKind};
use super::record::{self, Record};
use super::run::compare_keys;
use super::tsearch::{TsQuery, TsVector};
use super::types::{DataType, Value};
use super::vector::{HalfVec, SparseVec, Vector};
use super::xml::Xml;
use crate::crypto::Cipher;
use crate::error::{Error, Result};
use crate::interrupt;

/// Docelowy rozmiar jednego bloku w pliku tymczasowym.
const BLOCK_BYTES: usize = 64 * 1024;
/// Ile maksymalnie przebiegów łączymy naraz przy scalaniu.
fn max_fanin(work_mem: usize) -> usize {
    (work_mem / 32_768).clamp(8, 64)
}

static NEXT_FILE_ID: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------- szacowanie pamięci

/// Przybliżony rozmiar pojedynczej wartości w pamięci (slot `Value` + sterta).
pub(crate) fn value_memory_bytes(v: &Value) -> usize {
    let extra = match v {
        Value::Null
        | Value::Boolean(_)
        | Value::SmallInt(_)
        | Value::Integer(_)
        | Value::BigInt(_)
        | Value::Double(_)
        | Value::Real(_)
        | Value::Date(_)
        | Value::Time(_)
        | Value::Timestamp(_)
        | Value::Timestamptz(_)
        | Value::Uuid(_)
        | Value::Interval(_)
        | Value::TimeTz(_)
        | Value::Inet(_)
        | Value::Mac(_)
        | Value::Money(_)
        | Value::Oid(_) => 0,
        Value::Text(s) | Value::Char(s) | Value::Jsonpath(s) => s.len(),
        Value::Bytea(b) => b.len(),
        Value::Numeric(_) => 32,
        Value::Json(j) => j.as_str().len() + 16,
        Value::Xml(x) => x.as_str().len() + 16,
        Value::Jsonb(j) => j.bytes().len() + 16,
        Value::TsVector(t) => t.lexemes().iter().map(|e| 32 + e.word.len() + e.positions.len() * 4).sum(),
        Value::TsQuery(q) => q.to_string().len() + 32,
        Value::Vector(v) => v.values().len() * 4 + 16,
        Value::HalfVec(v) => v.halves().len() * 2 + 16,
        Value::SparseVec(v) => v.values().len() * 8 + 24,
        Value::Bit(b) => b.len().div_ceil(8) + 16,
        Value::Enum(e) => e.label.len() + 32,
        Value::Record(r) => 48 + r.values().iter().map(value_memory_bytes).sum::<usize>(),
        Value::Range(r) => match r.raw_parts().1 {
            None => 48,
            Some(((l, _), (u, _))) => 64 + l.map_or(0, value_memory_bytes) + u.map_or(0, value_memory_bytes),
        },
        Value::Multirange(m) => {
            48 + m.ranges().iter().map(|r| match r.raw_parts().1 {
                None => 32,
                Some(((l, _), (u, _))) => 48 + l.map_or(0, value_memory_bytes) + u.map_or(0, value_memory_bytes),
            }).sum::<usize>()
        }
        Value::Array(a) => 48 + a.dims().len() * 8 + a.elements().iter().map(value_memory_bytes).sum::<usize>(),
        Value::Geo(g) => g.heap_size() + 16,
        Value::Reg(r) => r.text.len() + 32,
        Value::Hstore(h) => h.memory_bytes(),
        Value::Ltree(l) => l.memory_bytes(),
        Value::Lquery(q) => q.memory_bytes(),
        Value::Ltxtquery(q) => q.memory_bytes(),
    };
    size_of::<Value>().saturating_add(extra)
}

/// Przybliżony rozmiar całego wiersza w pamięci.
pub(crate) fn row_memory_bytes(row: &[Value]) -> usize {
    24usize.saturating_add(row.iter().map(value_memory_bytes).sum())
}

// ---------------------------------------------------------------- plik tymczasowy

struct TempFile {
    file: Option<File>,
    path: PathBuf,
}

impl TempFile {
    fn create() -> Result<TempFile> {
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        loop {
            let seq = NEXT_FILE_ID.fetch_add(1, AtomicOrder::Relaxed);
            let path = dir.join(format!("jadeite-spill-{pid}-{seq:x}.tmp"));
            let mut opts = OpenOptions::new();
            opts.read(true).write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&path) {
                Ok(file) => return Ok(TempFile { file: Some(file), path }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::Io(e)),
            }
        }
    }

    fn file(&mut self) -> Result<&mut File> {
        self.file.as_mut().ok_or_else(|| Error::Corruption("temporary spill file is closed".into()))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        self.file = None;
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Współdzielony plik tymczasowy złożony z niezależnie adresowanych bloków.
pub(crate) struct SpillFile {
    temp: TempFile,
    cipher: Option<Cipher>,
    next_block_id: u64,
    len: u64,
}

impl SpillFile {
    pub(crate) fn new(encrypted: bool) -> Result<SpillFile> {
        let temp = TempFile::create()?;
        let cipher = if encrypted { Some(Cipher::generate()?) } else { None };
        Ok(SpillFile { temp, cipher, next_block_id: 1, len: 0 })
    }

    /// Dopisuje blok `[block_id: u64 LE][len: u32 LE][dane]` i zwraca jego przesunięcie.
    pub(crate) fn append_block(&mut self, plain: &[u8]) -> Result<u64> {
        let id = self.next_block_id;
        self.next_block_id = self.next_block_id.wrapping_add(1);
        let offset = self.len;
        let owned;
        let payload = match &self.cipher {
            Some(c) => {
                owned = c.seal_chunk(offset, plain)?;
                owned.as_slice()
            }
            None => plain,
        };
        let len = u32::try_from(payload.len()).map_err(|_| Error::Corruption("spill block exceeds 4 GiB".into()))?;
        let f = self.temp.file()?;
        f.seek(SeekFrom::Start(offset))?;
        let mut head = [0u8; 12];
        head[..8].copy_from_slice(&id.to_le_bytes());
        head[8..12].copy_from_slice(&len.to_le_bytes());
        f.write_all(&head)?;
        f.write_all(payload)?;
        self.len = offset + 12 + u64::from(len);
        Ok(offset)
    }

    /// Odczytuje i (jeśli szyfrowany) odszyfrowuje blok spod przesunięcia `offset`.
    pub(crate) fn read_block(&mut self, offset: u64) -> Result<Vec<u8>> {
        if offset.checked_add(12).is_none_or(|n| n > self.len) {
            return Err(Error::Corruption("spill block offset out of bounds".into()));
        }
        let f = self.temp.file()?;
        f.seek(SeekFrom::Start(offset))?;
        let mut head = [0u8; 12];
        f.read_exact(&mut head)?;
        let len = u32::from_le_bytes(head[8..12].try_into().expect("4 bytes")) as usize;
        if offset.checked_add(12).and_then(|n| n.checked_add(len as u64)).is_none_or(|end| end > self.len) {
            return Err(Error::Corruption("spill block length out of bounds".into()));
        }
        let mut payload = vec![0u8; len];
        f.read_exact(&mut payload)?;
        match &self.cipher {
            Some(c) => c.open_chunk(offset, &payload),
            None => Ok(payload),
        }
    }
}

/// Bezstratne metadane typów współdzielone między blokami jednego pliku rozlania.
#[derive(Default)]
pub(crate) struct SpillMeta {
    enums: Vec<Arc<EnumLabel>>,
    shapes: Vec<Arc<record::Shape>>,
    types: Vec<DataType>,
    range_kinds: Vec<RangeKind>,
    collations: Vec<Collation>,
}

impl SpillMeta {
    fn intern_enum(&mut self, e: &Arc<EnumLabel>) -> u32 {
        if let Some(i) = self.enums.iter().position(|x| x.type_id == e.type_id && x.label_id == e.label_id && x.sort_order.to_bits() == e.sort_order.to_bits() && x.label == e.label) {
            return i as u32;
        }
        let i = self.enums.len() as u32;
        self.enums.push(e.clone());
        i
    }

    fn intern_shape(&mut self, s: &Arc<record::Shape>) -> u32 {
        if let Some(i) = self.shapes.iter().position(|x| Arc::ptr_eq(x, s) || x == s) {
            return i as u32;
        }
        let i = self.shapes.len() as u32;
        self.shapes.push(s.clone());
        i
    }

    fn intern_type(&mut self, t: DataType) -> u32 {
        if let Some(i) = self.types.iter().position(|x| *x == t) {
            return i as u32;
        }
        let i = self.types.len() as u32;
        self.types.push(t);
        i
    }

    fn intern_range_kind(&mut self, k: RangeKind) -> u32 {
        if let Some(i) = self.range_kinds.iter().position(|x| *x == k) {
            return i as u32;
        }
        let i = self.range_kinds.len() as u32;
        self.range_kinds.push(k);
        i
    }

    fn intern_collation(&mut self, c: &Collation) -> u32 {
        if let Some(i) = self.collations.iter().position(|x| x == c) {
            return i as u32;
        }
        let i = self.collations.len() as u32;
        self.collations.push(c.clone());
        i
    }
}

/// Współdzielony kontekst (plik + metadane) tworzony leniwie przy pierwszym zrzucie na dysk.
#[derive(Clone)]
pub(crate) struct Store {
    file: Arc<Mutex<SpillFile>>,
    meta: Arc<Mutex<SpillMeta>>,
}

impl Store {
    fn new(encrypted: bool) -> Result<Store> {
        Ok(Store { file: Arc::new(Mutex::new(SpillFile::new(encrypted)?)), meta: Arc::new(Mutex::new(SpillMeta::default())) })
    }

    fn with_meta<R>(&self, f: impl FnOnce(&mut SpillMeta) -> R) -> R {
        f(&mut self.meta.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn append(&self, plain: &[u8]) -> Result<u64> {
        self.file.lock().unwrap_or_else(|e| e.into_inner()).append_block(plain)
    }

    fn read(&self, offset: u64) -> Result<Vec<u8>> {
        self.file.lock().unwrap_or_else(|e| e.into_inner()).read_block(offset)
    }
}

// ---------------------------------------------------------------- serializacja wartości

fn corrupt() -> Error {
    Error::Corruption("malformed temporary spill record".into())
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn get_u8(r: &mut Reader<'_>) -> Result<u8> {
    r.u8().map_err(|_| corrupt())
}

fn get_u32(r: &mut Reader<'_>) -> Result<u32> {
    let b: [u8; 4] = r.bytes(4).map_err(|_| corrupt())?.try_into().expect("4 bytes");
    Ok(u32::from_le_bytes(b))
}

fn get_u64(r: &mut Reader<'_>) -> Result<u64> {
    let b: [u8; 8] = r.bytes(8).map_err(|_| corrupt())?.try_into().expect("8 bytes");
    Ok(u64::from_le_bytes(b))
}

pub(crate) fn encode_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_u32(out, b.len() as u32);
    out.extend_from_slice(b);
}

pub(crate) fn decode_bytes<'a>(r: &mut Reader<'a>) -> Result<&'a [u8]> {
    let len = get_u32(r)? as usize;
    r.bytes(len).map_err(|_| corrupt())
}

fn encode_str(out: &mut Vec<u8>, s: &str) {
    encode_bytes(out, s.as_bytes());
}

fn decode_str(r: &mut Reader<'_>) -> Result<String> {
    let b = decode_bytes(r)?;
    std::str::from_utf8(b).map(String::from).map_err(|_| corrupt())
}

fn encode_blob(out: &mut Vec<u8>, f: impl FnOnce(&mut Vec<u8>)) {
    let pos = out.len();
    out.extend_from_slice(&0u32.to_le_bytes());
    f(out);
    let len = (out.len() - pos - 4) as u32;
    out[pos..pos + 4].copy_from_slice(&len.to_le_bytes());
}

fn decode_blob<'a>(r: &mut Reader<'a>) -> Result<Reader<'a>> {
    Ok(Reader(decode_bytes(r)?))
}

fn encode_value(out: &mut Vec<u8>, v: &Value, meta: &mut SpillMeta) {
    match v {
        Value::Null => out.push(0),
        Value::Boolean(b) => {
            out.push(1);
            out.push(u8::from(*b));
        }
        Value::SmallInt(n) => {
            out.push(2);
            out.extend_from_slice(&n.to_le_bytes());
        }
        Value::Integer(n) => {
            out.push(3);
            out.extend_from_slice(&n.to_le_bytes());
        }
        Value::BigInt(n) => {
            out.push(4);
            out.extend_from_slice(&n.to_le_bytes());
        }
        Value::Double(d) => {
            out.push(5);
            out.extend_from_slice(&d.to_bits().to_le_bytes());
        }
        Value::Real(f) => {
            out.push(6);
            out.extend_from_slice(&f.to_bits().to_le_bytes());
        }
        Value::Text(s) => {
            out.push(7);
            encode_str(out, s);
        }
        Value::Char(s) => {
            out.push(8);
            encode_str(out, s);
        }
        Value::Bytea(b) => {
            out.push(9);
            encode_bytes(out, b);
        }
        Value::Numeric(n) => {
            out.push(10);
            encode_blob(out, |b| n.encode(b));
        }
        Value::Date(d) => {
            out.push(11);
            out.extend_from_slice(&d.to_le_bytes());
        }
        Value::Time(t) => {
            out.push(12);
            out.extend_from_slice(&t.to_le_bytes());
        }
        Value::Timestamp(t) => {
            out.push(13);
            out.extend_from_slice(&t.to_le_bytes());
        }
        Value::Timestamptz(t) => {
            out.push(14);
            out.extend_from_slice(&t.to_le_bytes());
        }
        Value::Uuid(u) => {
            out.push(15);
            out.extend_from_slice(u);
        }
        Value::Json(j) => {
            out.push(16);
            encode_str(out, j.as_str());
        }
        Value::Jsonb(j) => {
            out.push(17);
            encode_bytes(out, j.bytes());
        }
        Value::Jsonpath(p) => {
            out.push(18);
            encode_str(out, p);
        }
        Value::Interval(i) => {
            out.push(19);
            out.extend_from_slice(&i.months().to_le_bytes());
            out.extend_from_slice(&i.days().to_le_bytes());
            out.extend_from_slice(&i.micros().to_le_bytes());
        }
        Value::TsVector(t) => {
            out.push(20);
            encode_blob(out, |b| t.encode(b));
        }
        Value::TsQuery(q) => {
            out.push(21);
            encode_blob(out, |b| q.encode(b));
        }
        Value::Vector(v) => {
            out.push(22);
            encode_blob(out, |b| v.encode(b));
        }
        Value::HalfVec(v) => {
            out.push(23);
            encode_blob(out, |b| v.encode(b));
        }
        Value::SparseVec(v) => {
            out.push(24);
            encode_blob(out, |b| v.encode(b));
        }
        Value::Bit(b) => {
            out.push(25);
            encode_blob(out, |buf| b.encode(buf));
        }
        Value::Enum(e) => {
            out.push(26);
            put_u32(out, meta.intern_enum(e));
        }
        Value::Record(r) => {
            out.push(27);
            put_u32(out, meta.intern_shape(r.shape()));
            put_u32(out, r.values().len() as u32);
            for item in r.values() {
                encode_value(out, item, meta);
            }
        }
        Value::Range(r) => {
            out.push(28);
            encode_range(out, r, meta);
        }
        Value::Multirange(m) => {
            out.push(29);
            put_u32(out, meta.intern_range_kind(m.kind()));
            put_u32(out, m.ranges().len() as u32);
            for r in m.ranges() {
                encode_range(out, r, meta);
            }
        }
        Value::TimeTz(t) => {
            out.push(30);
            out.extend_from_slice(&t.time.to_le_bytes());
            out.extend_from_slice(&t.offset.to_le_bytes());
        }
        Value::Inet(a) => {
            out.push(31);
            out.push(u8::from(a.is_cidr()));
            encode_blob(out, |b| a.encode(b));
        }
        Value::Mac(m) => {
            out.push(32);
            out.push(u8::from(m.is_long()));
            out.extend_from_slice(m.bytes());
        }
        Value::Array(a) => {
            out.push(33);
            put_u32(out, meta.intern_type(a.element_type()));
            out.push(u8::from(a.is_spaced()));
            put_u32(out, a.dims().len() as u32);
            for d in a.dims() {
                put_u32(out, d.len);
                out.extend_from_slice(&d.lower.to_le_bytes());
            }
            put_u32(out, a.elements().len() as u32);
            for item in a.elements() {
                encode_value(out, item, meta);
            }
        }
        Value::Money(m) => {
            out.push(34);
            out.extend_from_slice(&m.0.to_le_bytes());
        }
        Value::Xml(x) => {
            out.push(35);
            encode_str(out, x.as_str());
        }
        Value::Geo(g) => {
            out.push(36);
            out.push(g.kind().code() as u8);
            encode_blob(out, |b| g.encode(b));
        }
        Value::Oid(o) => {
            out.push(37);
            put_u32(out, *o);
        }
        Value::Reg(r) => {
            out.push(38);
            out.push(r.kind.code() as u8);
            put_u32(out, r.oid);
            encode_str(out, &r.text);
        }
        Value::Hstore(h) => {
            out.push(39);
            encode_blob(out, |b| h.encode(b));
        }
        Value::Ltree(l) => {
            out.push(40);
            encode_blob(out, |b| l.encode(b));
        }
        Value::Lquery(q) => {
            out.push(41);
            encode_blob(out, |b| q.encode(b));
        }
        Value::Ltxtquery(q) => {
            out.push(42);
            encode_blob(out, |b| q.encode(b));
        }
    }
}

fn encode_range(out: &mut Vec<u8>, r: &Range, meta: &mut SpillMeta) {
    let (kind, edges, coll) = r.raw_parts();
    put_u32(out, meta.intern_range_kind(kind));
    put_u32(out, meta.intern_collation(coll));
    match edges {
        None => out.push(0),
        Some(((lv, li), (uv, ui))) => {
            let mut flags = 1u8;
            if li { flags |= 2; }
            if ui { flags |= 4; }
            if lv.is_some() { flags |= 8; }
            if uv.is_some() { flags |= 16; }
            out.push(flags);
            if let Some(v) = lv {
                encode_value(out, v, meta);
            }
            if let Some(v) = uv {
                encode_value(out, v, meta);
            }
        }
    }
}

fn decode_value(r: &mut Reader<'_>, meta: &SpillMeta) -> Result<Value> {
    let tag = get_u8(r)?;
    Ok(match tag {
        0 => Value::Null,
        1 => Value::Boolean(get_u8(r)? != 0),
        2 => Value::SmallInt(i16::from_le_bytes(r.bytes(2).map_err(|_| corrupt())?.try_into().expect("2"))),
        3 => Value::Integer(i32::from_le_bytes(r.bytes(4).map_err(|_| corrupt())?.try_into().expect("4"))),
        4 => Value::BigInt(i64::from_le_bytes(r.bytes(8).map_err(|_| corrupt())?.try_into().expect("8"))),
        5 => Value::Double(f64::from_bits(get_u64(r)?)),
        6 => Value::Real(f32::from_bits(get_u32(r)?)),
        7 => Value::Text(decode_str(r)?),
        8 => Value::Char(decode_str(r)?),
        9 => Value::Bytea(decode_bytes(r)?.to_vec()),
        10 => {
            let mut br = decode_blob(r)?;
            Value::Numeric(Numeric::decode(&mut br)?)
        }
        11 => Value::Date(i32::from_le_bytes(r.bytes(4).map_err(|_| corrupt())?.try_into().expect("4"))),
        12 => Value::Time(i64::from_le_bytes(r.bytes(8).map_err(|_| corrupt())?.try_into().expect("8"))),
        13 => Value::Timestamp(i64::from_le_bytes(r.bytes(8).map_err(|_| corrupt())?.try_into().expect("8"))),
        14 => Value::Timestamptz(i64::from_le_bytes(r.bytes(8).map_err(|_| corrupt())?.try_into().expect("8"))),
        15 => Value::Uuid(r.bytes(16).map_err(|_| corrupt())?.try_into().expect("16")),
        16 => Value::Json(Json::from_stored(decode_str(r)?)),
        17 => Value::Jsonb(Jsonb::from_stored(decode_bytes(r)?).ok_or_else(corrupt)?),
        18 => Value::Jsonpath(decode_str(r)?),
        19 => {
            let months = i32::from_le_bytes(r.bytes(4).map_err(|_| corrupt())?.try_into().expect("4"));
            let days = i32::from_le_bytes(r.bytes(4).map_err(|_| corrupt())?.try_into().expect("4"));
            let micros = i64::from_le_bytes(r.bytes(8).map_err(|_| corrupt())?.try_into().expect("8"));
            Value::Interval(Interval::new(months, days, micros))
        }
        20 => {
            let mut br = decode_blob(r)?;
            Value::TsVector(TsVector::decode(&mut br).ok_or_else(corrupt)?)
        }
        21 => {
            let mut br = decode_blob(r)?;
            Value::TsQuery(TsQuery::decode(&mut br).ok_or_else(corrupt)?)
        }
        22 => {
            let mut br = decode_blob(r)?;
            Value::Vector(Vector::decode(&mut br).ok_or_else(corrupt)?)
        }
        23 => {
            let mut br = decode_blob(r)?;
            Value::HalfVec(HalfVec::decode(&mut br).ok_or_else(corrupt)?)
        }
        24 => {
            let mut br = decode_blob(r)?;
            Value::SparseVec(SparseVec::decode(&mut br).ok_or_else(corrupt)?)
        }
        25 => {
            let mut br = decode_blob(r)?;
            Value::Bit(BitString::decode(&mut br).ok_or_else(corrupt)?)
        }
        26 => {
            let idx = get_u32(r)? as usize;
            Value::Enum(meta.enums.get(idx).ok_or_else(corrupt)?.clone())
        }
        27 => {
            let sidx = get_u32(r)? as usize;
            let shape = meta.shapes.get(sidx).ok_or_else(corrupt)?.clone();
            let count = get_u32(r)? as usize;
            let mut values = Vec::with_capacity(count.min(r.0.len()));
            for _ in 0..count {
                values.push(decode_value(r, meta)?);
            }
            Value::Record(Box::new(Record::new(shape, values)?))
        }
        28 => Value::Range(Arc::new(decode_range(r, meta)?)),
        29 => {
            let kidx = get_u32(r)? as usize;
            let kind = *meta.range_kinds.get(kidx).ok_or_else(corrupt)?;
            let count = get_u32(r)? as usize;
            let mut ranges = Vec::with_capacity(count.min(r.0.len()));
            for _ in 0..count {
                ranges.push(decode_range(r, meta)?);
            }
            Value::Multirange(Arc::new(Multirange::from_raw(kind, ranges)))
        }
        30 => {
            let time = i64::from_le_bytes(r.bytes(8).map_err(|_| corrupt())?.try_into().expect("8"));
            let offset = i32::from_le_bytes(r.bytes(4).map_err(|_| corrupt())?.try_into().expect("4"));
            Value::TimeTz(TimeTz { time, offset })
        }
        31 => {
            let cidr = get_u8(r)? != 0;
            let mut br = decode_blob(r)?;
            Value::Inet(Inet::decode(&mut br, cidr, false).ok_or_else(corrupt)?)
        }
        32 => {
            let long = get_u8(r)? != 0;
            let len = if long { 8 } else { 6 };
            let mut br = Reader(r.bytes(len).map_err(|_| corrupt())?);
            Value::Mac(Mac::decode(&mut br, long)?)
        }
        33 => {
            let tidx = get_u32(r)? as usize;
            let elem = *meta.types.get(tidx).ok_or_else(corrupt)?;
            let spaced = get_u8(r)? != 0;
            let ndims = get_u32(r)? as usize;
            let mut dims = Vec::with_capacity(ndims.min(r.0.len() / 8));
            for _ in 0..ndims {
                let len = get_u32(r)?;
                let lower = i32::from_le_bytes(r.bytes(4).map_err(|_| corrupt())?.try_into().expect("4"));
                dims.push(Dimension { len, lower });
            }
            let nitems = get_u32(r)? as usize;
            let mut items = Vec::with_capacity(nitems.min(r.0.len()));
            for _ in 0..nitems {
                items.push(decode_value(r, meta)?);
            }
            if spaced {
                Value::Array(Box::new(Array::spaced(elem, items)))
            } else {
                Value::Array(Box::new(Array::with_dims(elem, dims, items)?))
            }
        }
        34 => Value::Money(Money(i64::from_le_bytes(r.bytes(8).map_err(|_| corrupt())?.try_into().expect("8")))),
        35 => Value::Xml(Xml::trusted(decode_str(r)?)),
        36 => {
            let kind = GeoKind::from_code(u32::from(get_u8(r)?)).ok_or_else(corrupt)?;
            let mut br = decode_blob(r)?;
            Value::Geo(Box::new(Geometry::decode(&mut br, kind)?))
        }
        37 => Value::Oid(get_u32(r)?),
        38 => {
            let kind = RegKind::from_code(u32::from(get_u8(r)?)).ok_or_else(corrupt)?;
            let oid = get_u32(r)?;
            let text = decode_str(r)?.into_boxed_str();
            Value::Reg(Box::new(Reg { kind, oid, text }))
        }
        39 => {
            let b = decode_bytes(r)?;
            Value::Hstore(Box::new(Hstore::decode(b).ok_or_else(corrupt)?))
        }
        40 => {
            let b = decode_bytes(r)?;
            Value::Ltree(Box::new(Ltree::decode(b).ok_or_else(corrupt)?))
        }
        41 => {
            let b = decode_bytes(r)?;
            Value::Lquery(Box::new(Lquery::decode(b).ok_or_else(corrupt)?))
        }
        42 => {
            let b = decode_bytes(r)?;
            Value::Ltxtquery(Box::new(Ltxtquery::decode(b).ok_or_else(corrupt)?))
        }
        _ => return Err(corrupt()),
    })
}

fn decode_range(r: &mut Reader<'_>, meta: &SpillMeta) -> Result<Range> {
    let kidx = get_u32(r)? as usize;
    let kind = *meta.range_kinds.get(kidx).ok_or_else(corrupt)?;
    let cidx = get_u32(r)? as usize;
    let coll = meta.collations.get(cidx).ok_or_else(corrupt)?.clone();
    let flags = get_u8(r)?;
    if flags == 0 {
        return Ok(Range::from_raw(kind, None, coll));
    }
    let li = flags & 2 != 0;
    let ui = flags & 4 != 0;
    let lv = if flags & 8 != 0 { Some(decode_value(r, meta)?) } else { None };
    let uv = if flags & 16 != 0 { Some(decode_value(r, meta)?) } else { None };
    Ok(Range::from_raw(kind, Some(((lv, li), (uv, ui))), coll))
}

pub(crate) fn encode_row(out: &mut Vec<u8>, row: &[Value], meta: &mut SpillMeta) {
    put_u32(out, row.len() as u32);
    for v in row {
        encode_value(out, v, meta);
    }
}

pub(crate) fn decode_row(r: &mut Reader<'_>, meta: &SpillMeta) -> Result<Vec<Value>> {
    let count = get_u32(r)? as usize;
    let mut row = Vec::with_capacity(count.min(r.0.len()));
    for _ in 0..count {
        row.push(decode_value(r, meta)?);
    }
    Ok(row)
}

/// Deterministyczny skrót FNV-1a 64 z ziarnem (dla partycjonowania hashowego i rekurencyjnego podziału).
pub(crate) fn hash_bytes(seed: u64, bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^ (h >> 33)
}

// ---------------------------------------------------------------- SpillList

/// Lista wierszy, która po przekroczeniu `work_mem` przelewa się do bloków w pliku tymczasowym.
pub(crate) struct SpillList {
    work_mem: usize,
    encrypted: bool,
    store: Option<Store>,
    blocks: Vec<u64>,
    mem: Vec<Vec<Value>>,
    mem_bytes: usize,
    buf: Vec<u8>,
    count: usize,
}

impl SpillList {
    pub(crate) fn new(work_mem: usize, encrypted: bool) -> SpillList {
        SpillList { work_mem, encrypted, store: None, blocks: Vec::new(), mem: Vec::new(), mem_bytes: 0, buf: Vec::new(), count: 0 }
    }

    pub(crate) fn is_spilled(&self) -> bool {
        self.store.is_some()
    }

    pub(crate) fn len(&self) -> usize {
        self.count
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub(crate) fn push(&mut self, row: Vec<Value>) -> Result<()> {
        let sz = row_memory_bytes(&row);
        self.count += 1;
        if self.store.is_none() && self.mem_bytes.saturating_add(sz) <= self.work_mem {
            self.mem.push(row);
            self.mem_bytes = self.mem_bytes.saturating_add(sz);
            return Ok(());
        }
        if self.store.is_none() {
            self.store = Some(Store::new(self.encrypted)?);
            let existing = std::mem::take(&mut self.mem);
            self.mem_bytes = 0;
            for r in existing {
                self.encode_into_buf(&r)?;
            }
        }
        self.encode_into_buf(&row)
    }

    fn encode_into_buf(&mut self, row: &[Value]) -> Result<()> {
        let store = self.store.as_ref().expect("store initialized");
        store.with_meta(|m| encode_row(&mut self.buf, row, m));
        if self.buf.len() >= BLOCK_BYTES {
            self.flush_buf()?;
        }
        Ok(())
    }

    fn flush_buf(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let store = self.store.as_ref().expect("store initialized");
        let off = store.append(&self.buf)?;
        self.blocks.push(off);
        self.buf.clear();
        Ok(())
    }

    pub(crate) fn finish(&mut self) -> Result<()> {
        if self.store.is_some() {
            self.flush_buf()?;
        }
        Ok(())
    }

    pub(crate) fn into_reader(mut self) -> Result<SpillListReader> {
        self.finish()?;
        match self.store {
            None => Ok(SpillListReader::Memory(self.mem.into_iter(), self.count)),
            Some(store) => Ok(SpillListReader::Disk {
                store,
                blocks: Arc::from(self.blocks),
                block_idx: 0,
                data: Vec::new(),
                pos: 0,
                left: self.count,
            }),
        }
    }

    /// Tworzy czytnik nie zabierając listy (np. wielokrotny skan prawej strony Nested Loop).
    pub(crate) fn reader(&self) -> Result<SpillListReader> {
        match &self.store {
            None => Ok(SpillListReader::Memory(self.mem.clone().into_iter(), self.count)),
            Some(store) => {
                debug_assert!(self.buf.is_empty(), "call finish() before reader()");
                Ok(SpillListReader::Disk {
                    store: store.clone(),
                    blocks: Arc::from(self.blocks.as_slice()),
                    block_idx: 0,
                    data: Vec::new(),
                    pos: 0,
                    left: self.count,
                })
            }
        }
    }
}

pub(crate) enum SpillListReader {
    Memory(std::vec::IntoIter<Vec<Value>>, usize),
    Disk {
        store: Store,
        blocks: Arc<[u64]>,
        block_idx: usize,
        data: Vec<u8>,
        pos: usize,
        left: usize,
    },
}

impl SpillListReader {
    pub(crate) fn len(&self) -> usize {
        match self {
            SpillListReader::Memory(_, n) => *n,
            SpillListReader::Disk { left, .. } => *left,
        }
    }

    pub(crate) fn next_row(&mut self) -> Result<Option<Vec<Value>>> {
        match self {
            SpillListReader::Memory(it, left) => {
                interrupt::check()?;
                let r = it.next();
                if r.is_some() {
                    *left -= 1;
                }
                Ok(r)
            }
            SpillListReader::Disk { store, blocks, block_idx, data, pos, left } => {
                if *left == 0 {
                    return Ok(None);
                }
                interrupt::check()?;
                while *pos >= data.len() {
                    if *block_idx >= blocks.len() {
                        return Err(corrupt());
                    }
                    *data = store.read(blocks[*block_idx])?;
                    *block_idx += 1;
                    *pos = 0;
                }
                let mut reader = Reader(&data[*pos..]);
                let row = store.with_meta(|m| decode_row(&mut reader, m))?;
                *pos = data.len() - reader.0.len();
                *left -= 1;
                Ok(Some(row))
            }
        }
    }
}

// ---------------------------------------------------------------- IndexedSpill

/// Kolekcja wierszy z dostępem swobodnym (`get(i)`), używana przez kursory i `WITH` (`CteRows`).
/// Po przekroczeniu `work_mem` przelewa się do bloków na dysku i trzyma 1-blokowy cache ostatniego odczytu.
pub(crate) struct IndexedSpill {
    work_mem: usize,
    encrypted: bool,
    store: Option<Store>,
    mem: Vec<Vec<Value>>,
    mem_bytes: usize,
    /// Dla wierszy zrzuconych: `(numer bloku, przesunięcie w bloku)`.
    offsets: Vec<(u32, u32)>,
    blocks: Vec<u64>,
    /// Niezapisany ogon (dla leniwych `CteRows`, gdzie `push` przeplata się z `get`).
    tail: Vec<Vec<Value>>,
    tail_bytes: usize,
    cache: Mutex<Option<(u32, Vec<u8>)>>,
}

impl IndexedSpill {
    pub(crate) fn new(work_mem: usize, encrypted: bool) -> IndexedSpill {
        IndexedSpill {
            work_mem,
            encrypted,
            store: None,
            mem: Vec::new(),
            mem_bytes: 0,
            offsets: Vec::new(),
            blocks: Vec::new(),
            tail: Vec::new(),
            tail_bytes: 0,
            cache: Mutex::new(None),
        }
    }

    pub(crate) fn in_memory(rows: Vec<Vec<Value>>) -> IndexedSpill {
        let mut s = IndexedSpill::new(usize::MAX, false);
        s.mem = rows;
        s
    }

    #[cfg(test)]
    pub(crate) fn is_spilled(&self) -> bool {
        self.store.is_some()
    }

    pub(crate) fn len(&self) -> usize {
        if self.store.is_some() { self.offsets.len() + self.tail.len() } else { self.mem.len() }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn configure(&mut self, work_mem: usize, encrypted: bool) {
        if self.is_empty() && self.store.is_none() {
            self.work_mem = work_mem;
            self.encrypted = encrypted;
        }
    }

    pub(crate) fn push(&mut self, row: Vec<Value>) -> Result<()> {
        let sz = row_memory_bytes(&row);
        if self.store.is_none() {
            if self.mem_bytes.saturating_add(sz) <= self.work_mem {
                self.mem.push(row);
                self.mem_bytes = self.mem_bytes.saturating_add(sz);
                return Ok(());
            }
            self.store = Some(Store::new(self.encrypted)?);
            self.tail = std::mem::take(&mut self.mem);
            self.tail_bytes = self.mem_bytes;
            self.mem_bytes = 0;
        }
        self.tail.push(row);
        self.tail_bytes = self.tail_bytes.saturating_add(sz);
        if self.tail_bytes >= BLOCK_BYTES {
            self.flush_tail()?;
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self) -> Result<()> {
        if self.store.is_some() {
            self.flush_tail()?;
        }
        Ok(())
    }

    fn flush_tail(&mut self) -> Result<()> {
        if self.tail.is_empty() {
            return Ok(());
        }
        let store = self.store.as_ref().expect("store initialized");
        let rows = std::mem::take(&mut self.tail);
        self.tail_bytes = 0;
        let mut buf = Vec::with_capacity(BLOCK_BYTES);
        let mut block_idx = self.blocks.len() as u32;
        for row in rows {
            if !buf.is_empty() && buf.len() >= BLOCK_BYTES {
                let off = store.append(&buf)?;
                self.blocks.push(off);
                buf.clear();
                block_idx = self.blocks.len() as u32;
            }
            let pos = u32::try_from(buf.len()).map_err(|_| Error::Corruption("spill block offset overflow".into()))?;
            self.offsets.push((block_idx, pos));
            store.with_meta(|m| encode_row(&mut buf, &row, m));
        }
        if !buf.is_empty() {
            let off = store.append(&buf)?;
            self.blocks.push(off);
        }
        Ok(())
    }

    pub(crate) fn get(&self, i: usize) -> Result<Option<Vec<Value>>> {
        if self.store.is_none() {
            return Ok(self.mem.get(i).cloned());
        }
        if i >= self.offsets.len() {
            return Ok(self.tail.get(i - self.offsets.len()).cloned());
        }
        let (block_idx, pos) = self.offsets[i];
        let store = self.store.as_ref().expect("store initialized");
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let need_load = cache.as_ref().is_none_or(|(id, _)| *id != block_idx);
        if need_load {
            let off = *self.blocks.get(block_idx as usize).ok_or_else(corrupt)?;
            let data = store.read(off)?;
            *cache = Some((block_idx, data));
        }
        let (_, data) = cache.as_ref().expect("cache populated");
        let mut reader = Reader(data.get(pos as usize..).ok_or_else(corrupt)?);
        let row = store.with_meta(|m| decode_row(&mut reader, m))?;
        Ok(Some(row))
    }
}

// ---------------------------------------------------------------- ExternalSorter (ORDER BY)

struct SortRun {
    store: Store,
    blocks: Vec<u64>,
    block_idx: usize,
    data: Vec<u8>,
    pos: usize,
    left: usize,
}

impl SortRun {
    fn next_item(&mut self) -> Result<Option<(Vec<Value>, Vec<Value>)>> {
        if self.left == 0 {
            return Ok(None);
        }
        while self.pos >= self.data.len() {
            if self.block_idx >= self.blocks.len() {
                return Err(corrupt());
            }
            self.data = self.store.read(self.blocks[self.block_idx])?;
            self.block_idx += 1;
            self.pos = 0;
        }
        let mut r = Reader(&self.data[self.pos..]);
        let item = self.store.with_meta(|m| -> Result<_> { Ok((decode_row(&mut r, m)?, decode_row(&mut r, m)?)) })?;
        self.pos = self.data.len() - r.0.len();
        self.left -= 1;
        Ok(Some(item))
    }
}

struct HeapItem {
    run: usize,
    keys: Vec<Value>,
    row: Vec<Value>,
    order: Arc<[SortKey]>,
}

impl Eq for HeapItem {}
impl PartialEq for HeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Ord for HeapItem {
    /// Min-heap: najmniejszy klucz idzie na wierzch.
    fn cmp(&self, other: &Self) -> Ordering {
        compare_keys(&self.order, &other.keys, &self.keys).then_with(|| other.run.cmp(&self.run))
    }
}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub(crate) enum SortStream {
    Memory(std::vec::IntoIter<Vec<Value>>),
    Merge(Box<MergeStream>),
}

pub(crate) struct MergeStream {
    runs: Vec<SortRun>,
    heap: BinaryHeap<HeapItem>,
    order: Arc<[SortKey]>,
}

impl MergeStream {
    fn new(mut runs: Vec<SortRun>, order: Arc<[SortKey]>) -> Result<MergeStream> {
        let mut heap = BinaryHeap::with_capacity(runs.len());
        for (i, run) in runs.iter_mut().enumerate() {
            if let Some((keys, row)) = run.next_item()? {
                heap.push(HeapItem { run: i, keys, row, order: order.clone() });
            }
        }
        Ok(MergeStream { runs, heap, order })
    }

    pub(crate) fn remaining(&self) -> usize {
        self.heap.len() + self.runs.iter().map(|r| r.left).sum::<usize>()
    }

    pub(crate) fn next_row(&mut self) -> Result<Option<Vec<Value>>> {
        let Some(top) = self.heap.pop() else { return Ok(None) };
        interrupt::check()?;
        if let Some((keys, row)) = self.runs[top.run].next_item()? {
            self.heap.push(HeapItem { run: top.run, keys, row, order: self.order.clone() });
        }
        Ok(Some(top.row))
    }
}

/// Zewnętrzne sortowanie wierszy (`ORDER BY`): do `work_mem` sortuje w pamięci,
/// powyżej dzieli na posortowane przebiegi na dysku i scala k-drogowo.
pub(crate) struct ExternalSorter {
    order: Arc<[SortKey]>,
    work_mem: usize,
    encrypted: bool,
    limit_hint: Option<usize>,
    buf: Vec<(Vec<Value>, Vec<Value>)>,
    mem_bytes: usize,
    store: Option<Store>,
    runs: Vec<(Vec<u64>, usize)>,
}

impl ExternalSorter {
    pub(crate) fn new(order: Vec<SortKey>, work_mem: usize, encrypted: bool, limit_hint: Option<usize>) -> ExternalSorter {
        ExternalSorter {
            order: Arc::from(order),
            work_mem,
            encrypted,
            limit_hint,
            buf: Vec::new(),
            mem_bytes: 0,
            store: None,
            runs: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, keys: Vec<Value>, row: Vec<Value>) -> Result<()> {
        let sz = row_memory_bytes(&keys).saturating_add(row_memory_bytes(&row));
        self.buf.push((keys, row));
        self.mem_bytes = self.mem_bytes.saturating_add(sz);
        let soft_limit = self.limit_hint.and_then(|n| n.checked_mul(2)).map(|n| n.max(1000));
        if self.runs.is_empty() && soft_limit.is_some_and(|m| self.buf.len() > m) && self.mem_bytes < self.work_mem {
            self.trim_top_n();
        } else if self.mem_bytes >= self.work_mem {
            if self.runs.is_empty() && self.limit_hint.is_some() {
                self.trim_top_n();
                if self.mem_bytes < self.work_mem {
                    return Ok(());
                }
            }
            self.flush_run()?;
        }
        Ok(())
    }

    fn trim_top_n(&mut self) {
        let order = &self.order;
        self.buf.sort_by(|a, b| compare_keys(order, &a.0, &b.0));
        self.buf.truncate(self.limit_hint.unwrap_or(usize::MAX));
        self.mem_bytes = self.buf.iter().map(|(k, r)| row_memory_bytes(k).saturating_add(row_memory_bytes(r))).sum();
    }

    fn flush_run(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        interrupt::check()?;
        let order = &self.order;
        self.buf.sort_by(|a, b| compare_keys(order, &a.0, &b.0));
        let store = match &self.store {
            Some(s) => s.clone(),
            None => self.store.insert(Store::new(self.encrypted)?).clone(),
        };
        let rows = std::mem::take(&mut self.buf);
        self.mem_bytes = 0;
        let count = rows.len();
        let mut blocks = Vec::new();
        let mut encoded = Vec::with_capacity(BLOCK_BYTES);
        for (keys, row) in rows {
            store.with_meta(|m| {
                encode_row(&mut encoded, &keys, m);
                encode_row(&mut encoded, &row, m);
            });
            if encoded.len() >= BLOCK_BYTES {
                blocks.push(store.append(&encoded)?);
                encoded.clear();
            }
        }
        if !encoded.is_empty() {
            blocks.push(store.append(&encoded)?);
        }
        self.runs.push((blocks, count));
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<SortStream> {
        if self.runs.is_empty() {
            let order = &self.order;
            self.buf.sort_by(|a, b| compare_keys(order, &a.0, &b.0));
            return Ok(SortStream::Memory(self.buf.into_iter().map(|(_, r)| r).collect::<Vec<_>>().into_iter()));
        }
        self.flush_run()?;
        let store = self.store.take().expect("store exists when runs non-empty");
        let fanin = max_fanin(self.work_mem);
        while self.runs.len() > fanin {
            let batch: Vec<_> = self.runs.drain(..fanin).collect();
            let run_readers = batch
                .into_iter()
                .map(|(blocks, left)| SortRun { store: store.clone(), blocks, block_idx: 0, data: Vec::new(), pos: 0, left })
                .collect();
            let mut merge = MergeStream::new(run_readers, self.order.clone())?;
            let mut blocks = Vec::new();
            let mut encoded = Vec::with_capacity(BLOCK_BYTES);
            let mut count = 0usize;
            while let Some(top) = merge.heap.pop() {
                interrupt::check()?;
                store.with_meta(|m| {
                    encode_row(&mut encoded, &top.keys, m);
                    encode_row(&mut encoded, &top.row, m);
                });
                count += 1;
                if encoded.len() >= BLOCK_BYTES {
                    blocks.push(store.append(&encoded)?);
                    encoded.clear();
                }
                if let Some((keys, row)) = merge.runs[top.run].next_item()? {
                    merge.heap.push(HeapItem { run: top.run, keys, row, order: merge.order.clone() });
                }
            }
            if !encoded.is_empty() {
                blocks.push(store.append(&encoded)?);
            }
            self.runs.push((blocks, count));
        }
        let run_readers = self
            .runs
            .into_iter()
            .map(|(blocks, left)| SortRun { store: store.clone(), blocks, block_idx: 0, data: Vec::new(), pos: 0, left })
            .collect();
        Ok(SortStream::Merge(Box::new(MergeStream::new(run_readers, self.order)?)))
    }
}

// ---------------------------------------------------------------- EntrySorter (budowa indeksów)

pub(crate) type IndexEntry = (Vec<u8>, Vec<u8>, Vec<u8>);

pub(crate) struct EntryRun {
    store: Arc<Mutex<SpillFile>>,
    blocks: Vec<u64>,
    block_idx: usize,
    data: Vec<u8>,
    pos: usize,
    left: usize,
}

impl EntryRun {
    fn next_entry(&mut self) -> Result<Option<IndexEntry>> {
        if self.left == 0 {
            return Ok(None);
        }
        while self.pos >= self.data.len() {
            if self.block_idx >= self.blocks.len() {
                return Err(corrupt());
            }
            self.data = self.store.lock().unwrap_or_else(|e| e.into_inner()).read_block(self.blocks[self.block_idx])?;
            self.block_idx += 1;
            self.pos = 0;
        }
        let mut r = Reader(&self.data[self.pos..]);
        let k = decode_bytes(&mut r)?.to_vec();
        let v = decode_bytes(&mut r)?.to_vec();
        let rk = decode_bytes(&mut r)?.to_vec();
        self.pos = self.data.len() - r.0.len();
        self.left -= 1;
        Ok(Some((k, v, rk)))
    }
}

pub(crate) struct EntryHeapItem {
    run: usize,
    entry: IndexEntry,
}

impl Eq for EntryHeapItem {}
impl PartialEq for EntryHeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Ord for EntryHeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        (&other.entry.0, &other.entry.1).cmp(&(&self.entry.0, &self.entry.1)).then_with(|| other.run.cmp(&self.run))
    }
}
impl PartialOrd for EntryHeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub(crate) enum EntryStream {
    Memory(std::vec::IntoIter<IndexEntry>),
    Merge { runs: Vec<EntryRun>, heap: BinaryHeap<EntryHeapItem> },
}

impl EntryStream {
    pub(crate) fn next_entry(&mut self) -> Result<Option<IndexEntry>> {
        match self {
            EntryStream::Memory(it) => {
                interrupt::check()?;
                Ok(it.next())
            }
            EntryStream::Merge { runs, heap } => {
                let Some(top) = heap.pop() else { return Ok(None) };
                interrupt::check()?;
                if let Some(entry) = runs[top.run].next_entry()? {
                    heap.push(EntryHeapItem { run: top.run, entry });
                }
                Ok(Some(top.entry))
            }
        }
    }
}

/// Zewnętrzne sortowanie wpisów indeksu (`maintenance_work_mem`).
pub(crate) struct EntrySorter {
    budget: usize,
    encrypted: bool,
    buf: Vec<IndexEntry>,
    mem_bytes: usize,
    store: Option<Arc<Mutex<SpillFile>>>,
    runs: Vec<(Vec<u64>, usize)>,
}

impl EntrySorter {
    pub(crate) fn new(budget: usize, encrypted: bool) -> EntrySorter {
        EntrySorter { budget, encrypted, buf: Vec::new(), mem_bytes: 0, store: None, runs: Vec::new() }
    }

    pub(crate) fn push(&mut self, k: Vec<u8>, v: Vec<u8>, row_key: Vec<u8>) -> Result<()> {
        let sz = 72usize.saturating_add(k.len()).saturating_add(v.len()).saturating_add(row_key.len());
        self.buf.push((k, v, row_key));
        self.mem_bytes = self.mem_bytes.saturating_add(sz);
        if self.mem_bytes >= self.budget {
            self.flush_run()?;
        }
        Ok(())
    }

    fn flush_run(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        interrupt::check()?;
        self.buf.sort_unstable_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        let store = match &self.store {
            Some(s) => s.clone(),
            None => self.store.insert(Arc::new(Mutex::new(SpillFile::new(self.encrypted)?))).clone(),
        };
        let entries = std::mem::take(&mut self.buf);
        self.mem_bytes = 0;
        let count = entries.len();
        let mut blocks = Vec::new();
        let mut encoded = Vec::with_capacity(BLOCK_BYTES);
        for (k, v, rk) in entries {
            encode_bytes(&mut encoded, &k);
            encode_bytes(&mut encoded, &v);
            encode_bytes(&mut encoded, &rk);
            if encoded.len() >= BLOCK_BYTES {
                blocks.push(store.lock().unwrap_or_else(|e| e.into_inner()).append_block(&encoded)?);
                encoded.clear();
            }
        }
        if !encoded.is_empty() {
            blocks.push(store.lock().unwrap_or_else(|e| e.into_inner()).append_block(&encoded)?);
        }
        self.runs.push((blocks, count));
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<EntryStream> {
        if self.runs.is_empty() {
            self.buf.sort_unstable_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
            return Ok(EntryStream::Memory(self.buf.into_iter()));
        }
        self.flush_run()?;
        let store = self.store.take().expect("store exists");
        let fanin = max_fanin(self.budget);
        while self.runs.len() > fanin {
            let batch: Vec<_> = self.runs.drain(..fanin).collect();
            let mut runs: Vec<_> = batch
                .into_iter()
                .map(|(blocks, left)| EntryRun { store: store.clone(), blocks, block_idx: 0, data: Vec::new(), pos: 0, left })
                .collect();
            let mut heap = BinaryHeap::with_capacity(runs.len());
            for (i, r) in runs.iter_mut().enumerate() {
                if let Some(entry) = r.next_entry()? {
                    heap.push(EntryHeapItem { run: i, entry });
                }
            }
            let mut blocks = Vec::new();
            let mut encoded = Vec::with_capacity(BLOCK_BYTES);
            let mut count = 0usize;
            while let Some(top) = heap.pop() {
                interrupt::check()?;
                encode_bytes(&mut encoded, &top.entry.0);
                encode_bytes(&mut encoded, &top.entry.1);
                encode_bytes(&mut encoded, &top.entry.2);
                count += 1;
                if encoded.len() >= BLOCK_BYTES {
                    blocks.push(store.lock().unwrap_or_else(|e| e.into_inner()).append_block(&encoded)?);
                    encoded.clear();
                }
                if let Some(entry) = runs[top.run].next_entry()? {
                    heap.push(EntryHeapItem { run: top.run, entry });
                }
            }
            if !encoded.is_empty() {
                blocks.push(store.lock().unwrap_or_else(|e| e.into_inner()).append_block(&encoded)?);
            }
            self.runs.push((blocks, count));
        }
        let mut runs: Vec<_> = self
            .runs
            .into_iter()
            .map(|(blocks, left)| EntryRun { store: store.clone(), blocks, block_idx: 0, data: Vec::new(), pos: 0, left })
            .collect();
        let mut heap = BinaryHeap::with_capacity(runs.len());
        for (i, r) in runs.iter_mut().enumerate() {
            if let Some(entry) = r.next_entry()? {
                heap.push(EntryHeapItem { run: i, entry });
            }
        }
        Ok(EntryStream::Merge { runs, heap })
    }
}

// ---------------------------------------------------------------- SpillPartitions

/// Partycjonowanie hashowe na dysku dla `GROUP BY`, `DISTINCT`, `UNION`/`INTERSECT`/`EXCEPT` i Grace Hash Join.
pub(crate) struct SpillPartitions {
    store: Store,
    seed: u64,
    part_buf: usize,
    buffers: Vec<Vec<u8>>,
    blocks: Vec<Vec<u64>>,
    counts: Vec<usize>,
}

impl SpillPartitions {
    pub(crate) fn count_for(work_mem: usize) -> usize {
        if work_mem >= 512 * 1024 { 32 } else { 8 }
    }

    pub(crate) fn new(work_mem: usize, encrypted: bool, seed: u64) -> Result<SpillPartitions> {
        let count = SpillPartitions::count_for(work_mem);
        let part_buf = (work_mem / (2 * count)).clamp(2048, 32_768);
        Ok(SpillPartitions {
            store: Store::new(encrypted)?,
            seed,
            part_buf,
            buffers: vec![Vec::new(); count],
            blocks: vec![Vec::new(); count],
            counts: vec![0; count],
        })
    }

    pub(crate) fn partition_of(&self, key: &[u8]) -> usize {
        (hash_bytes(self.seed, key) as usize) % self.buffers.len()
    }

    fn flush(&mut self, p: usize) -> Result<()> {
        if self.buffers[p].is_empty() {
            return Ok(());
        }
        let off = self.store.append(&self.buffers[p])?;
        self.blocks[p].push(off);
        self.buffers[p].clear();
        Ok(())
    }

    /// Zapisuje parę `(klucz, wiersz)` do partycji wyznaczonej przez `key`.
    pub(crate) fn push_key_row(&mut self, key: &[u8], row: &[Value]) -> Result<()> {
        let p = self.partition_of(key);
        self.counts[p] += 1;
        let buf = &mut self.buffers[p];
        self.store.with_meta(|m| {
            encode_bytes(buf, key);
            encode_row(buf, row, m);
        });
        if buf.len() >= self.part_buf {
            self.flush(p)?;
        }
        Ok(())
    }

    /// Zapisuje trójkę `(klucz, klucze_grupy, wiersz)` dla `GROUP BY`.
    pub(crate) fn push_group(&mut self, key: &[u8], keys: &[Value], row: &[Value]) -> Result<()> {
        let p = self.partition_of(key);
        self.counts[p] += 1;
        let buf = &mut self.buffers[p];
        self.store.with_meta(|m| {
            encode_bytes(buf, key);
            encode_row(buf, keys, m);
            encode_row(buf, row, m);
        });
        if buf.len() >= self.part_buf {
            self.flush(p)?;
        }
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<Vec<PartitionReader>> {
        let n = self.buffers.len();
        for p in 0..n {
            self.flush(p)?;
        }
        Ok(self
            .blocks
            .into_iter()
            .zip(self.counts)
            .map(|(blocks, left)| PartitionReader { store: self.store.clone(), blocks, block_idx: 0, data: Vec::new(), pos: 0, left })
            .collect())
    }
}

pub(crate) type GroupEntry = (Vec<u8>, Vec<Value>, Vec<Value>);

pub(crate) struct PartitionReader {
    store: Store,
    blocks: Vec<u64>,
    block_idx: usize,
    data: Vec<u8>,
    pos: usize,
    left: usize,
}

impl PartitionReader {
    pub(crate) fn is_empty(&self) -> bool {
        self.left == 0
    }

    fn ensure_data(&mut self) -> Result<bool> {
        if self.left == 0 {
            return Ok(false);
        }
        while self.pos >= self.data.len() {
            if self.block_idx >= self.blocks.len() {
                return Err(corrupt());
            }
            self.data = self.store.read(self.blocks[self.block_idx])?;
            self.block_idx += 1;
            self.pos = 0;
        }
        Ok(true)
    }

    pub(crate) fn next_key_row(&mut self) -> Result<Option<(Vec<u8>, Vec<Value>)>> {
        if !self.ensure_data()? {
            return Ok(None);
        }
        let mut r = Reader(&self.data[self.pos..]);
        let key = decode_bytes(&mut r)?.to_vec();
        let row = self.store.with_meta(|m| decode_row(&mut r, m))?;
        self.pos = self.data.len() - r.0.len();
        self.left -= 1;
        Ok(Some((key, row)))
    }

    pub(crate) fn next_group(&mut self) -> Result<Option<GroupEntry>> {
        if !self.ensure_data()? {
            return Ok(None);
        }
        let mut r = Reader(&self.data[self.pos..]);
        let key = decode_bytes(&mut r)?.to_vec();
        let (keys, row) = self.store.with_meta(|m| -> Result<_> { Ok((decode_row(&mut r, m)?, decode_row(&mut r, m)?)) })?;
        self.pos = self.data.len() - r.0.len();
        self.left -= 1;
        Ok(Some((key, keys, row)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::geo::Point;
    use crate::sql::record::Field;
    use std::net::{IpAddr, Ipv4Addr};

    fn all_sample_values() -> Vec<Value> {
        let shape = record::Shape::new(vec![
            Field { name: "a".into(), ty: DataType::Integer, deriv: crate::sql::collation::Derivation::None },
            Field { name: "b".into(), ty: DataType::Text, deriv: crate::sql::collation::Derivation::None },
        ]);
        let rec = Record::new(shape, vec![Value::Integer(42), Value::Text("rec".into())]).unwrap();
        let enum_lbl = Arc::new(EnumLabel { type_id: 99, label_id: 3, sort_order: 1.5, label: "green".into() });
        let r1 = Range::new(RangeKind::Integer, Some(Value::Integer(1)), Some(Value::Integer(5)), true, false).unwrap();
        let r2 = Range::new(RangeKind::Integer, Some(Value::Integer(10)), Some(Value::Integer(12)), true, true).unwrap();
        let mr = Multirange::new(RangeKind::Integer, vec![r1.clone(), r2]).unwrap();
        vec![
            Value::Null,
            Value::Boolean(true),
            Value::SmallInt(-12),
            Value::Integer(123456),
            Value::BigInt(-9876543210),
            Value::Double(-0.0),
            Value::Double(f64::NAN),
            Value::Real(3.25),
            Value::Text("zażółć".into()),
            Value::Char("ab  ".into()),
            Value::Bytea(vec![0, 1, 255]),
            Value::Numeric("12345.6789".parse().unwrap()),
            Value::Date(19000),
            Value::Time(3_600_000_000),
            Value::Timestamp(1_700_000_000_000_000),
            Value::Timestamptz(1_700_000_000_000_000),
            Value::Uuid([7; 16]),
            Value::Json(Json::parse("{\"k\":1}").unwrap()),
            Value::Jsonb(Jsonb::parse("{\"k\":[1,2]}").unwrap()),
            Value::Jsonpath("$.k".into()),
            Value::Interval(Interval::new(2, 3, 4)),
            Value::TsVector(TsVector::parse("hello world").unwrap()),
            Value::TsQuery(TsQuery::parse("hello & world").unwrap()),
            Value::Vector(Vector::new(vec![1.0, 2.0, 3.0]).unwrap()),
            Value::HalfVec(HalfVec::parse("[1,2,3]", None).unwrap()),
            Value::SparseVec(SparseVec::parse("{1:1.5,3:2}/5", None).unwrap()),
            Value::Bit(BitString::from_bytes(5, vec![0b1011_0000])),
            Value::Enum(enum_lbl),
            Value::Record(Box::new(rec)),
            Value::Range(Arc::new(r1)),
            Value::Multirange(Arc::new(mr)),
            Value::TimeTz(TimeTz { time: 7_200_000_000, offset: 3600 }),
            Value::Inet(Inet::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 24).unwrap()),
            Value::Mac(Mac::new([1, 2, 3, 4, 5, 6])),
            Value::Mac(Mac::new8([1, 2, 3, 4, 5, 6, 7, 8])),
            Value::Array(Box::new(Array::with_dims(DataType::Integer, vec![Dimension { len: 2, lower: 0 }], vec![Value::Integer(1), Value::Null]).unwrap())),
            Value::Money(Money(1234)),
            Value::Xml(Xml::trusted("<a>hi</a>".into())),
            Value::Geo(Box::new(Geometry::Point(Point::new(1.5, -2.5)))),
            Value::Oid(16384),
            Value::Reg(Box::new(Reg { kind: RegKind::Class, oid: 1259, text: "pg_class".into() })),
            Value::Hstore(Box::new(Hstore::parse("a=>1, b=>NULL").unwrap())),
            Value::Ltree(Box::new(Ltree::parse("Top.Science").unwrap())),
            Value::Lquery(Box::new(Lquery::parse("Top.*{1,2}").unwrap())),
            Value::Ltxtquery(Box::new(Ltxtquery::parse("Top & !Other").unwrap())),
        ]
    }

    #[test]
    fn roundtrip_all_variants_plain_and_encrypted() {
        let samples = all_sample_values();
        for encrypted in [false, true] {
            let mut list = SpillList::new(128, encrypted);
            list.push(samples.clone()).unwrap();
            list.push(vec![Value::Text("SECRET_PLAINTEXT_MARKER_999".into())]).unwrap();
            assert!(list.is_spilled());
            list.finish().unwrap();
            if encrypted {
                let store = list.store.as_ref().unwrap();
                let path = store.file.lock().unwrap().temp.path.clone();
                let disk = std::fs::read(&path).unwrap();
                assert!(!disk.windows(27).any(|w| w == b"SECRET_PLAINTEXT_MARKER_999"));
            }
            let mut reader = list.into_reader().unwrap();
            let got = reader.next_row().unwrap().unwrap();
            assert_eq!(got.len(), samples.len());
            for (a, b) in got.iter().zip(&samples) {
                match (a, b) {
                    (Value::Double(x), Value::Double(y)) => assert_eq!(x.to_bits(), y.to_bits()),
                    _ => assert_eq!(a, b),
                }
            }
            assert_eq!(reader.next_row().unwrap().unwrap(), vec![Value::Text("SECRET_PLAINTEXT_MARKER_999".into())]);
            assert!(reader.next_row().unwrap().is_none());
        }
    }

    #[test]
    fn external_sorter_multipass_and_indexed_spill() {
        let order = vec![SortKey { expr: crate::sql::expr::Bound::Column(0), desc: false, nulls_first: false, collation: Collation::default() }];
        let mut sorter = ExternalSorter::new(order, 16 * 1024, false, None);
        let mut expected = Vec::new();
        for i in (0..4000i32).rev() {
            let k = (i.wrapping_mul(1103515245).wrapping_add(12345)) & 0xFFFF;
            let row = vec![Value::Integer(k), Value::Text(format!("payload-{i:04}-xxxxxxxxxx"))];
            expected.push(row.clone());
            sorter.push(vec![Value::Integer(k)], row).unwrap();
        }
        expected.sort_by_key(|r| r[0].as_i64().unwrap());
        let mut out = Vec::new();
        match sorter.finish().unwrap() {
            SortStream::Memory(it) => out.extend(it),
            SortStream::Merge(mut m) => {
                while let Some(r) = m.next_row().unwrap() {
                    out.push(r);
                }
            }
        }
        assert_eq!(out.len(), expected.len());
        for (a, b) in out.iter().zip(&expected) {
            assert_eq!(a[0], b[0]);
        }

        let mut idx = IndexedSpill::new(1024, true);
        for i in 0..200i32 {
            idx.push(vec![Value::Integer(i), Value::Text("v".repeat(32))]).unwrap();
        }
        assert!(idx.is_spilled());
        idx.finish().unwrap();
        assert_eq!(idx.len(), 200);
        assert_eq!(idx.get(199).unwrap().unwrap()[0], Value::Integer(199));
        assert_eq!(idx.get(0).unwrap().unwrap()[0], Value::Integer(0));
        assert_eq!(idx.get(73).unwrap().unwrap()[0], Value::Integer(73));
    }

    #[test]
    fn entry_sorter_multipass() {
        let mut sorter = EntrySorter::new(8 * 1024, true);
        let mut want = Vec::new();
        for i in (0..1000u32).rev() {
            let k = format!("k{:06}", (i * 7919) % 10000).into_bytes();
            let v = format!("v{i:04}").into_bytes();
            let rk = i.to_be_bytes().to_vec();
            want.push((k.clone(), v.clone(), rk.clone()));
            sorter.push(k, v, rk).unwrap();
        }
        want.sort_unstable_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        let mut stream = sorter.finish().unwrap();
        let mut got = Vec::new();
        while let Some(e) = stream.next_entry().unwrap() {
            got.push(e);
        }
        assert_eq!(got, want);
    }

    #[test]
    fn corrupted_spill_blocks_and_counts_return_corruption() {
        // Błędna długość i przesunięcie oraz zamiana bloków szyfrowanych.
        let mut f = SpillFile::new(true).unwrap();
        let off0 = f.append_block(b"block-zero").unwrap();
        let off1 = f.append_block(b"block-one").unwrap();
        assert_eq!(f.read_block(off0).unwrap(), b"block-zero");
        assert_eq!(f.read_block(off1).unwrap(), b"block-one");
        assert!(matches!(f.read_block(u64::MAX), Err(Error::Corruption(_))));
        assert!(matches!(f.read_block(f.len + 1), Err(Error::Corruption(_))));

        // Zamiana zawartości bloku 0 i bloku 1 musi nie przejść weryfikacji AAD (offset).
        let raw = std::fs::read(&f.temp.path).unwrap();
        let b0_end = off1 as usize;
        let b1_len = raw.len() - b0_end;
        let mut swapped = Vec::with_capacity(raw.len());
        swapped.extend_from_slice(&raw[b0_end..]);
        swapped.extend_from_slice(&raw[..b0_end]);
        std::fs::write(&f.temp.path, &swapped).unwrap();
        assert!(matches!(f.read_block(0), Err(Error::Corruption(_))));
        assert!(matches!(f.read_block(b1_len as u64), Err(Error::Corruption(_))));

        // Zdegenerowana ogromna długość bloku -> Error::Corruption zamiast OOM.
        let mut f2 = SpillFile::new(false).unwrap();
        let off = f2.append_block(b"hi").unwrap();
        let mut bad = std::fs::read(&f2.temp.path).unwrap();
        bad[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        std::fs::write(&f2.temp.path, &bad).unwrap();
        assert!(matches!(f2.read_block(off), Err(Error::Corruption(_))));

        // Ogromne liczniki w decode_row i decode_value (Record, Multirange, Array) -> Corruption, nie OOM.
        let meta = SpillMeta::default();
        let mut r = Reader(&[0xFF, 0xFF, 0xFF, 0x7F]);
        assert!(matches!(decode_row(&mut r, &meta), Err(Error::Corruption(_))));
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() as usize) % n
        }
    }

    fn env_u64(name: &str) -> Option<u64> {
        std::env::var(name).ok().and_then(|v| v.parse().ok())
    }

    #[test]
    fn fuzz_spill_decode_and_file_corruption() {
        let rounds = env_u64("JADEITE_SPILL_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 200 } else { 2000 });
        let seed = env_u64("JADEITE_SPILL_SEED").unwrap_or(0);
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);

        // 1. Zmutowane i losowe bufory dla decode_row i decode_value (puste i pełne SpillMeta).
        let empty_meta = SpillMeta::default();
        let mut full_meta = SpillMeta::default();
        let mut valid_row = Vec::new();
        encode_row(&mut valid_row, &all_sample_values(), &mut full_meta);
        let mut valid_val = Vec::new();
        encode_value(&mut valid_val, &Value::Text("hello world".into()), &mut full_meta);

        for _ in 0..rounds {
            let meta = if rng.below(2) == 0 { &full_meta } else { &empty_meta };
            let buf: Vec<u8> = match rng.below(4) {
                0 => {
                    let len = rng.below(96);
                    (0..len).map(|_| rng.next() as u8).collect()
                }
                1 => {
                    let mut v = valid_row.clone();
                    let flips = 1 + rng.below(5);
                    for _ in 0..flips {
                        if !v.is_empty() {
                            let i = rng.below(v.len());
                            v[i] = match rng.below(3) {
                                0 => rng.next() as u8,
                                1 => [0, 1, 0x7f, 0x80, 0xff][rng.below(5)],
                                _ => v[i] ^ (1 << rng.below(8)),
                            };
                        }
                    }
                    v
                }
                2 => {
                    let cut = rng.below(valid_row.len() + 1);
                    valid_row[..cut].to_vec()
                }
                _ => {
                    let mut v = valid_val.clone();
                    if !v.is_empty() {
                        let i = rng.below(v.len());
                        v[i] ^= 1 << rng.below(8);
                    }
                    v
                }
            };
            let mut r1 = Reader(&buf);
            let _ = decode_row(&mut r1, meta);
            let mut r2 = Reader(&buf);
            let _ = decode_value(&mut r2, meta);
        }

        // 2. Uszkodzenia nagłówków, bajtów i obcięcia w SpillFile (jawny i szyfrowany).
        let file_rounds = (rounds / 10).clamp(20, 200);
        for round in 0..file_rounds {
            let encrypted = round % 2 == 1;
            let mut f = SpillFile::new(encrypted).unwrap();
            let path = f.temp.path.clone();
            let mut offsets = Vec::new();
            for i in 0..4usize {
                let len = 32 + rng.below(2048);
                let payload = vec![(i as u8).wrapping_mul(37).wrapping_add(1); len];
                offsets.push(f.append_block(&payload).unwrap());
            }
            let raw = std::fs::read(&path).unwrap();
            let mut bad = raw.clone();
            match rng.below(4) {
                0 => {
                    // obcięcie
                    let cut = rng.below(bad.len());
                    bad.truncate(cut);
                }
                1 => {
                    // zepsucie pola długości w nagłówku bloku
                    let off = offsets[rng.below(offsets.len())] as usize;
                    if off + 12 <= bad.len() {
                        let bogus: u32 = [0, 1, u32::MAX, 0x7FFF_FFFF, 100_000][rng.below(5)];
                        bad[off + 8..off + 12].copy_from_slice(&bogus.to_le_bytes());
                    }
                }
                _ => {
                    // odwrócenie bajtu w nagłówku albo treści bloku
                    if !bad.is_empty() {
                        let i = rng.below(bad.len());
                        bad[i] ^= 1 << rng.below(8);
                    }
                }
            }
            std::fs::write(&path, &bad).unwrap();
            for &off in &offsets {
                let _ = f.read_block(off);
            }
            // W szyfrowanym pliku przy modyfikacji samego payloadu (bez obcięcia i bez nagłówka) musi być Error::Corruption.
            if encrypted && bad.len() == raw.len() {
                let off = offsets[0] as usize;
                let mut payload_flip = raw.clone();
                payload_flip[off + 12] ^= 0x01;
                std::fs::write(&path, &payload_flip).unwrap();
                assert!(matches!(f.read_block(offsets[0]), Err(Error::Corruption(_))));
            }
            let _ = f.read_block(rng.next());
            drop(f);
            assert!(!path.exists(), "spill temp file leaked");
        }
    }
}
