//! Zapis wierszy w B+drzewie tabeli.
//!
//! **Klucz** = kolumny klucza głównego zakodowane tak, żeby porównanie bajtów dawało tę samą
//! kolejność co porównanie wartości (`memcomparable`):
//! * liczby całkowite (każda szerokość): 8 bajtów big-endian z odwróconym bitem znaku,
//! * `DOUBLE PRECISION`: bity IEEE 754, dla ujemnych odwrócone; `-0` = `0`, NaN na końcu,
//! * `BOOLEAN`: 1 bajt; `UUID`: 16 bajtów; daty i czas: jak liczby całkowite,
//! * `NUMERIC`: patrz `Numeric::push_key`,
//! * tekst: bajty UTF-8 + `00` (tekst nie może zawierać znaku zero),
//! * `BYTEA`: bajty, gdzie `00` → `00 FF`, na końcu `00 00`,
//! * `JSONB`: patrz `json::top_key` (kolejność jak w PostgreSQL; liczby jak `NUMERIC`, więc stratnie),
//! * `INTERVAL`: długość w mikrosekundach (i128, 16 B, jak liczby całkowite) – stratnie, wartość jest też w wierszu,
//! * `TSVECTOR`, `TSQUERY`: postać binarna z modułu `tsearch` (sama się kończy; ta kolejność to kolejność tych typów).
//!
//! Tabela bez klucza głównego ma ukryty numer wiersza: u64 big-endian.
//!
//! **Wartość** = pozostałe kolumny:
//! ```text
//! [liczba kolumn varint][bitmapa NULL, 1 bit na kolumnę][wartości różne od NULL po kolei]
//! liczba całkowita: zigzag varint | double: 8 B LE | boolean: 1 B | tekst, bytea: [długość varint][bajty]
//! ```
//! Wszystkie liczby całkowite mają ten sam zapis, więc zmiana INTEGER → BIGINT nie wymaga
//! przepisania tabeli. Liczba kolumn w wierszu pozwoli dodać kolumnę bez przepisania.
//!
//! (daty i czas jak liczby całkowite, `UUID` 16 B, `NUMERIC`: patrz `Numeric::encode`,
//! `JSON`: jak tekst, `JSONB`: [długość varint][postać binarna z modułu `json`],
//! `INTERVAL`: miesiące, dni, mikrosekundy – trzy liczby zigzag varint,
//! `TSVECTOR`, `TSQUERY`: [długość varint][postać binarna z modułu `tsearch`])
//!
//! Kolumny klucza nie są powtarzane w wartości – poza `DOUBLE` i `NUMERIC`, których klucz gubi
//! szczegóły (znak zera, końcowe zera: `1.0` i `1.00` to ten sam klucz).
//!
//! **Indeks** to osobne drzewo. Klucz: na kolumnę `01` + zakodowana wartość albo `02` dla NULL.
//! W indeksie unikalnym bez NULL-i wartością wpisu jest klucz wiersza; w pozostałych klucz
//! wiersza jest dopisany na końcu klucza, a wartość jest pusta.

use std::borrow::Cow;

use super::catalog::{Index, KeyOpt, Part, Table};
use super::expr::eval;
use super::interval::Interval;
use super::json::{self, Json, Jsonb};
use super::numeric::Numeric;
use super::bits::BitString;
use super::tsearch::{TsQuery, TsVector};
use super::vector::{HalfVec, SparseVec, Vector};
use super::types::{DataType, Value, int_value};
use crate::error::{Error, Result};

const SIGN: u64 = 1 << 63;
const REAL_SIGN: u32 = 1 << 31;

/// Czy z klucza da się odtworzyć dokładną wartość kolumny tego typu (`-0` i NaN są w kluczu ujednolicone,
/// `char(n)` traci spacje na końcu).
pub fn key_is_lossless(t: DataType) -> bool {
    !matches!(t, DataType::Double | DataType::Real | DataType::Char(_) | DataType::Numeric(_) | DataType::Jsonb | DataType::Interval(..))
        // wektory (`-0` = `0`) i bity: klucz tylko pomijamy przy odczycie, wartość jest w wierszu
        && !t.is_vector()
        && !t.is_bits()
        // tablica: klucze elementów bywają stratne, a odczyt z klucza tylko przeskakuje elementy
        && !matches!(t, DataType::Array(_))
}

/// Dopisuje do klucza jedną wartość (nie NULL).
pub fn push_key(out: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Null => unreachable!("NULL in primary key"),
        Value::Boolean(b) => out.push(*b as u8),
        Value::Double(d) => {
            let d = if *d == 0.0 { 0.0 } else if d.is_nan() { f64::NAN.abs() } else { *d };
            let bits = d.to_bits();
            out.extend((if bits & SIGN != 0 { !bits } else { bits | SIGN }).to_be_bytes());
        }
        Value::Real(r) => {
            let r = if *r == 0.0 { 0.0 } else if r.is_nan() { f32::NAN.abs() } else { *r };
            let bits = r.to_bits();
            out.extend((if bits & REAL_SIGN != 0 { !bits } else { bits | REAL_SIGN }).to_be_bytes());
        }
        // `char(n)` bez spacji na końcu: 'ab' i 'ab   ' to ten sam klucz, jak w porównaniu
        Value::Text(_) | Value::Char(_) => {
            out.extend(v.as_str().unwrap_or_default().as_bytes());
            out.push(0);
        }
        Value::Bytea(b) => {
            for &x in b {
                out.push(x);
                if x == 0 {
                    out.push(0xFF);
                }
            }
            out.extend([0, 0]);
        }
        Value::Uuid(u) => out.extend(u),
        Value::Numeric(n) => n.push_key(out),
        Value::Jsonb(j) => j.push_key(out),
        // długość w mikrosekundach (miesiąc = 30 dni): `'1 day'` i `'24 hours'` to ten sam klucz, jak w porównaniu
        Value::Interval(i) => out.extend((i.span() as u128 ^ 1 << 127).to_be_bytes()),
        Value::TsVector(t) => t.encode(out),
        Value::TsQuery(q) => q.encode(out),
        Value::Vector(v) => v.push_key(out),
        Value::HalfVec(v) => v.push_key(out),
        Value::SparseVec(v) => v.push_key(out),
        Value::Bit(b) => b.push_key(out),
        Value::Array(a) => a.push_key(out),
        // `json` i `jsonpath` nie mają równości – binder nie dopuści ich do kluczy; tu tylko bez paniki
        Value::Json(j) => {
            out.extend(j.as_str().bytes().filter(|&b| b != 0));
            out.push(0);
        }
        Value::Jsonpath(p) => {
            out.extend(p.bytes().filter(|&b| b != 0));
            out.push(0);
        }
        v => out.extend((integer(v) as u64 ^ SIGN).to_be_bytes()),
    }
}

/// Wartości zapisywane jak liczby całkowite.
fn integer(v: &Value) -> i64 {
    match *v {
        Value::Date(d) => d.into(),
        Value::Time(t) | Value::Timestamp(t) | Value::Timestamptz(t) => t,
        _ => v.as_i64().unwrap_or_default(),
    }
}

/// Odwrotność [`integer`]: sprawdza też zakres typu.
fn from_integer(n: i64, t: DataType) -> Result<Value> {
    let v = match t {
        DataType::Date => Value::Date(i32::try_from(n).map_err(|_| corrupt())?),
        DataType::Time(_) => Value::Time(n),
        DataType::Timestamp(_) => Value::Timestamp(n),
        DataType::Timestamptz(_) => Value::Timestamptz(n),
        _ => return int_value(n, t).map_err(|_| corrupt()),
    };
    v.validate().map_err(|_| corrupt())?;
    Ok(v)
}

/// Dopisuje wartość z oznaczeniem NULL (indeksy, GROUP BY, DISTINCT). NULL jest po wszystkich.
pub fn push_nullable(out: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Null => out.push(2),
        v => {
            out.push(1);
            push_key(out, v);
        }
    }
}

/// Dopisuje część klucza indeksu z jej kierunkiem i kolejnością NULL-i. NULL przed wartościami: znacznik 0,
/// po wartościach: 2 (wartość: 1). DESC odwraca bajty części, więc odwraca się też kolejność znaczników –
/// znacznik NULL dobieramy tak, żeby po odwróceniu NULL-e były po właściwej stronie.
pub fn push_part(out: &mut Vec<u8>, v: &Value, opt: KeyOpt) {
    let start = out.len();
    match v {
        Value::Null => out.push(if opt.nulls_first != opt.desc { 0 } else { 2 }),
        v => {
            out.push(1);
            push_key(out, v);
        }
    }
    if opt.desc {
        for b in &mut out[start..] {
            *b = !*b;
        }
    }
}

/// Wartości części klucza indeksu dla wiersza (kolumny albo policzone wyrażenia).
pub fn part_values<'r>(ix: &Index, row: &'r [Value]) -> Result<Vec<Cow<'r, Value>>> {
    let _utc = ix.in_utc();
    let mut out = Vec::with_capacity(ix.parts.len());
    for p in &ix.parts {
        out.push(match p {
            Part::Column(c) => Cow::Borrowed(&row[*c]),
            Part::Expr(e) => Cow::Owned(eval(&e.bound, row, None)?.into_owned()),
        });
    }
    Ok(out)
}

type Entry = (Vec<u8>, Vec<u8>);

/// Wpisy indeksu dla jednego wiersza. B+drzewo ma najwyżej jeden (`one`), GIN – po jednym na term (`many`).
/// Osobne pole zamiast samego `Vec`: alokacja listy przy każdym wpisie zwykłego indeksu spowalniała INSERT o ~8%.
#[derive(Debug, PartialEq, Default)]
pub struct Entries {
    one: Option<Entry>,
    many: Vec<Entry>,
}

impl Entries {
    pub fn iter(&self) -> impl Iterator<Item = &Entry> {
        self.one.iter().chain(&self.many)
    }

    pub fn is_empty(&self) -> bool {
        self.one.is_none() && self.many.is_empty()
    }
}

impl IntoIterator for Entries {
    type Item = Entry;
    type IntoIter = std::iter::Chain<std::option::IntoIter<Entry>, std::vec::IntoIter<Entry>>;
    fn into_iter(self) -> Self::IntoIter {
        self.one.into_iter().chain(self.many)
    }
}

/// Wszystkie wpisy indeksu dla wiersza: jeden (B+drzewo), żaden (wiersz poza indeksem częściowym, w GIN – wartość bez
/// termów) albo po jednym na term (GIN, [`super::gin`]). HNSW: jeden wpis (klucz wiersza, wektor w postaci indeksu),
/// żaden dla NULL i wektora zerowego w `*_cosine_ops` ([`super::hnsw`]).
pub fn index_entries(ix: &Index, row: &[Value], row_key: &[u8]) -> Result<Entries> {
    if ix.is_btree() {
        return Ok(Entries { one: index_entry(ix, row, row_key)?, many: Vec::new() });
    }
    if let Some(p) = &ix.predicate
        && !p.holds(row)?
    {
        return Ok(Entries::default());
    }
    let values = part_values(ix, row)?;
    if let Some(spec) = ix.hnsw {
        let one = match values.first() {
            Some(v) => super::hnsw::entry_value(spec.ops, v)?.map(|stored| (row_key.to_vec(), stored)),
            None => None,
        };
        return Ok(Entries { one, many: Vec::new() });
    }
    let Some(ops) = ix.gin else { return Ok(Entries::default()) };
    let many = values.first().map_or_else(Vec::new, |v| super::gin::entries(ops, v, row_key));
    Ok(Entries { one: None, many })
}

/// Wpis indeksu dla wiersza: (klucz, wartość). `None`, gdy wiersz nie spełnia warunku indeksu
/// częściowego. Błąd = wyrażenie indeksu nie dało się policzyć dla tego wiersza.
pub fn index_entry(ix: &Index, row: &[Value], row_key: &[u8]) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
    if let Some(p) = &ix.predicate
        && !p.holds(row)?
    {
        return Ok(None);
    }
    let mut key = Vec::with_capacity(32);
    let mut nulls = false;
    if ix.columns.is_empty() {
        for (i, v) in part_values(ix, row)?.iter().enumerate() {
            nulls |= v.is_null();
            push_part(&mut key, v, ix.opt(i));
        }
    } else {
        // zwykły indeks bez kopii wartości
        for (i, &c) in ix.columns.iter().enumerate() {
            nulls |= row[c].is_null();
            push_part(&mut key, &row[c], ix.opt(i));
        }
    }
    // INCLUDE: kolumny przechowywane we wpisie (nie w kluczu); klucz wiersza z przedrostkiem długości
    let value = if ix.include.is_empty() {
        Vec::new()
    } else {
        let mut v = Vec::new();
        put_varint(&mut v, row_key.len() as u64);
        v.extend(row_key);
        for &c in &ix.include {
            match &row[c] {
                Value::Null => v.push(0),
                x => {
                    v.push(1);
                    put_value(&mut v, x);
                }
            }
        }
        v
    };
    if ix.unique && !nulls {
        return Ok(Some((key, if ix.include.is_empty() { row_key.to_vec() } else { value })));
    }
    key.extend(row_key);
    Ok(Some((key, value)))
}

/// Klucz wiersza, na który wskazuje wpis indeksu (wycinek z `key` lub `value`, bez alokacji).
pub fn index_target<'a>(t: &Table, ix: &Index, key: &'a [u8], value: &'a [u8]) -> Result<&'a [u8]> {
    if !ix.include.is_empty() {
        // wpis INCLUDE: [długość klucza wiersza][klucz wiersza][kolumny INCLUDE]
        let mut v = Reader(value);
        let len = v.len()?;
        return v.bytes(len);
    }
    if !value.is_empty() {
        return Ok(value);
    }
    let mut r = Reader(key);
    for i in 0..ix.parts.len() {
        let ty = ix.part_type(t, i);
        if ix.opt(i).desc {
            // część odwrócona: czytamy z kopii z odwróconymi bajtami i przesuwamy się o tyle samo bajtów
            let mut buf = r.0.to_vec();
            for b in &mut buf {
                *b = !*b;
            }
            let mut inv = Reader(&buf);
            match inv.u8()? {
                1 => drop(inv.key_value(ty)?),
                0 | 2 => {}
                _ => return Err(corrupt()),
            }
            let used = buf.len() - inv.0.len();
            r.bytes(used)?;
        } else {
            match r.u8()? {
                1 => drop(r.key_value(ty)?),
                0 | 2 => {}
                _ => return Err(corrupt()),
            }
        }
    }
    Ok(r.0)
}

/// Klucz wiersza (tabela z kluczem głównym).
pub fn row_key(table: &Table, row: &[Value]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    for &c in &table.primary_key {
        push_key(&mut out, &row[c]);
    }
    out
}

pub fn put_varint(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// Wartość wiersza: kolumny `table.stored`.
pub fn encode_row(table: &Table, row: &[Value]) -> Vec<u8> {
    let cols = &table.stored;
    let text = |&c: &usize| if let Value::Text(s) | Value::Char(s) = &row[c] { s.len() } else { 0 };
    let mut out = Vec::with_capacity(16 + cols.len() * 8 + cols.iter().map(text).sum::<usize>());
    put_varint(&mut out, cols.len() as u64);
    let nulls = out.len();
    out.resize(nulls + cols.len().div_ceil(8), 0);
    for (i, &c) in cols.iter().enumerate() {
        match &row[c] {
            Value::Null => out[nulls + i / 8] |= 1 << (i % 8),
            v => put_value(&mut out, v),
        }
    }
    out
}

/// Jedna wartość (nie NULL) w postaci wiersza – także element tablicy.
pub(crate) fn put_value(out: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Null => {}
        Value::Boolean(b) => out.push(*b as u8),
        Value::Double(d) => out.extend(d.to_le_bytes()),
        Value::Real(r) => out.extend(r.to_le_bytes()),
        Value::Text(s) | Value::Char(s) => {
            put_varint(out, s.len() as u64);
            out.extend(s.as_bytes());
        }
        Value::Bytea(b) => {
            put_varint(out, b.len() as u64);
            out.extend(b);
        }
        Value::Uuid(u) => out.extend(u),
        Value::Numeric(n) => n.encode(out),
        Value::Json(j) => {
            put_varint(out, j.as_str().len() as u64);
            out.extend(j.as_str().as_bytes());
        }
        Value::Jsonpath(p) => {
            put_varint(out, p.len() as u64);
            out.extend(p.as_bytes());
        }
        Value::Jsonb(j) => {
            put_varint(out, j.bytes().len() as u64);
            out.extend(j.bytes());
        }
        Value::Interval(i) => {
            for n in [i.months().into(), i.days().into(), i.micros()] {
                put_varint(out, zigzag(n));
            }
        }
        Value::TsVector(_) | Value::TsQuery(_) | Value::Vector(_) | Value::HalfVec(_) | Value::SparseVec(_) | Value::Bit(_)
        | Value::Array(_) => {
            let mut b = Vec::new();
            match v {
                Value::TsVector(x) => x.encode(&mut b),
                Value::TsQuery(x) => x.encode(&mut b),
                Value::Vector(x) => x.encode(&mut b),
                Value::HalfVec(x) => x.encode(&mut b),
                Value::SparseVec(x) => x.encode(&mut b),
                Value::Bit(x) => x.encode(&mut b),
                Value::Array(x) => super::array::encode(x, &mut b),
                _ => unreachable!("value with a length prefix"),
            }
            put_varint(out, b.len() as u64);
            out.extend(b);
        }
        v => put_varint(out, zigzag(integer(v))),
    }
}

fn zigzag(n: i64) -> u64 {
    ((n << 1) ^ (n >> 63)) as u64
}

/// Czytnik bajtów z kontrolą granic: za krótkie dane to `Error::Corruption`, nie panika.
pub struct Reader<'a>(pub &'a [u8]);

fn corrupt() -> Error {
    Error::Corruption("malformed table row or catalog entry".into())
}

impl<'a> Reader<'a> {
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n).ok_or_else(corrupt)?;
        self.0 = tail;
        Ok(head)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.bytes(N)?.try_into().map_err(|_| corrupt())
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    pub fn varint(&mut self) -> Result<u64> {
        let mut n = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.u8()?;
            if shift == 63 && b > 1 {
                break;
            }
            n |= u64::from(b & 0x7F) << shift;
            if b < 0x80 {
                return Ok(n);
            }
        }
        Err(corrupt())
    }

    fn zigzag(&mut self) -> Result<i64> {
        let z = self.varint()?;
        Ok((z >> 1) as i64 ^ -((z & 1) as i64))
    }

    pub fn len(&mut self) -> Result<usize> {
        usize::try_from(self.varint()?).map_err(|_| corrupt())
    }

    /// `[długość][bajty UTF-8]`
    pub fn string(&mut self) -> Result<String> {
        let n = self.len()?;
        String::from_utf8(self.bytes(n)?.to_vec()).map_err(|_| corrupt())
    }

    pub fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(corrupt()),
        }
    }

    pub fn finish(&self) -> Result<()> {
        if self.0.is_empty() { Ok(()) } else { Err(corrupt()) }
    }

    /// Bajty do pierwszego zera (zero jest pomijane).
    fn until_zero(&mut self) -> Result<&'a [u8]> {
        let n = self.0.iter().position(|&b| b == 0).ok_or_else(corrupt)?;
        let out = self.bytes(n)?;
        self.u8()?;
        Ok(out)
    }

    fn key_value(&mut self, t: DataType) -> Result<Value> {
        match t {
            DataType::Boolean => self.bool().map(Value::Boolean),
            DataType::Uuid => self.array().map(Value::Uuid),
            DataType::Numeric(_) => {
                // dokładna wartość jest w wierszu; tu tylko przeskakujemy
                self.skip_numeric()?;
                Ok(Value::Null)
            }
            DataType::Jsonb => {
                json::skip_key(self, &mut |r| r.skip_numeric()).ok_or_else(corrupt)?;
                Ok(Value::Null)
            }
            DataType::Double => {
                let bits = u64::from_be_bytes(self.array()?);
                Ok(Value::Double(f64::from_bits(if bits & SIGN != 0 { bits & !SIGN } else { !bits })))
            }
            DataType::Real => {
                let bits = u32::from_be_bytes(self.array()?);
                Ok(Value::Real(f32::from_bits(if bits & REAL_SIGN != 0 { bits & !REAL_SIGN } else { !bits })))
            }
            DataType::Interval(..) => {
                // dokładna wartość jest w wierszu (`key_is_lossless`)
                self.bytes(16)?;
                Ok(Value::Null)
            }
            DataType::TsVector => TsVector::decode(self).map(Value::TsVector).ok_or_else(corrupt),
            DataType::TsQuery => TsQuery::decode(self).map(Value::TsQuery).ok_or_else(corrupt),
            // tablica: pełna wartość jest w wierszu (`key_is_lossless`); tu tylko przeskakujemy
            DataType::Array(a) => {
                loop {
                    match self.u8()? {
                        0 => break,
                        1 => drop(self.key_value(a.element())?),
                        2 => {}
                        _ => return Err(corrupt()),
                    }
                }
                let ndims = self.u8()? as usize;
                if ndims > super::array::MAX_DIMS {
                    return Err(corrupt());
                }
                self.bytes(ndims * 8)?;
                Ok(Value::Null)
            }
            // pełna wartość jest w wierszu (`key_is_lossless`); tu tylko przeskakujemy
            DataType::Vector(_) | DataType::HalfVec(_) => {
                let width = if matches!(t, DataType::Vector(_)) { 4 } else { 2 };
                while self.bool()? {
                    self.bytes(width)?;
                }
                Ok(Value::Null)
            }
            DataType::SparseVec(_) => {
                loop {
                    let e = self.bytes(9)?;
                    if e[0] == 1 && e[5..] == [0; 4] {
                        return Ok(Value::Null);
                    }
                }
            }
            DataType::Bit(_) | DataType::VarBit(_) => {
                loop {
                    self.until_zero()?;
                    match self.u8()? {
                        0 => break,
                        0xFF => {}
                        _ => return Err(corrupt()),
                    }
                }
                self.bytes(4)?;
                Ok(Value::Null)
            }
            DataType::Json | DataType::Jsonpath => Err(corrupt()),
            t if !t.is_string() && t != DataType::Bytea => {
                from_integer((u64::from_be_bytes(self.array()?) ^ SIGN) as i64, t)
            }
            DataType::Text | DataType::Varchar(_) => {
                String::from_utf8(self.until_zero()?.to_vec()).map(Value::Text).map_err(|_| corrupt())
            }
            // pełna wartość (ze spacjami) jest w wierszu – `key_is_lossless`
            DataType::Char(_) => {
                String::from_utf8(self.until_zero()?.to_vec()).map(Value::Char).map_err(|_| corrupt())
            }
            DataType::Bytea => {
                let mut out = Vec::new();
                loop {
                    out.extend(self.until_zero()?);
                    match self.u8()? {
                        0 => return Ok(Value::Bytea(out)),
                        0xFF => out.push(0),
                        _ => return Err(corrupt()),
                    }
                }
            }
            _ => Err(corrupt()),
        }
    }

    /// Pomija klucz `NUMERIC` (patrz `Numeric::push_key`).
    fn skip_numeric(&mut self) -> Result<()> {
        let end = match self.u8()? {
            0 => 0xFF,
            1 => return Ok(()),
            2 => 0,
            _ => return Err(corrupt()),
        };
        self.bytes(4)?;
        while self.u8()? != end {}
        Ok(())
    }

    /// Przeskakuje wartość typu `t` w postaci wiersza. Typy z długością na początku nie są przy tym kopiowane.
    fn skip(&mut self, t: DataType) -> Result<()> {
        if t.is_string() || matches!(t, DataType::Bytea | DataType::Json | DataType::Jsonb) {
            let n = self.len()?;
            return self.bytes(n).map(drop);
        }
        self.value(t).map(drop)
    }

    /// Wartość typu `t` w postaci wiersza (kolumna albo element tablicy).
    pub(crate) fn value(&mut self, t: DataType) -> Result<Value> {
        match t {
            DataType::Json => self.string().map(|s| Value::Json(Json::from_stored(s))),
            DataType::Jsonpath => self.string().map(Value::Jsonpath),
            DataType::Jsonb => {
                let n = self.len()?;
                Jsonb::from_stored(self.bytes(n)?).map(Value::Jsonb).ok_or_else(corrupt)
            }
            DataType::Boolean => self.bool().map(Value::Boolean),
            DataType::Uuid => self.array().map(Value::Uuid),
            DataType::Numeric(_) => Numeric::decode(self).map(Value::Numeric),
            DataType::Double => Ok(Value::Double(f64::from_le_bytes(self.array()?))),
            DataType::Real => Ok(Value::Real(f32::from_le_bytes(self.array()?))),
            DataType::Text | DataType::Varchar(_) => self.string().map(Value::Text),
            DataType::Char(_) => self.string().map(Value::Char),
            DataType::Bytea => {
                let n = self.len()?;
                Ok(Value::Bytea(self.bytes(n)?.to_vec()))
            }
            DataType::TsVector | DataType::TsQuery => {
                let n = self.len()?;
                let mut inner = Reader(self.bytes(n)?);
                let v = match t {
                    DataType::TsVector => TsVector::decode(&mut inner).map(Value::TsVector),
                    _ => TsQuery::decode(&mut inner).map(Value::TsQuery),
                };
                match v {
                    Some(v) if inner.0.is_empty() => Ok(v),
                    _ => Err(corrupt()),
                }
            }
            DataType::Vector(_) | DataType::HalfVec(_) | DataType::SparseVec(_) | DataType::Bit(_) | DataType::VarBit(_) => {
                let n = self.len()?;
                let mut inner = Reader(self.bytes(n)?);
                let v = match t {
                    DataType::Vector(_) => Vector::decode(&mut inner).map(Value::Vector),
                    DataType::HalfVec(_) => HalfVec::decode(&mut inner).map(Value::HalfVec),
                    DataType::SparseVec(_) => SparseVec::decode(&mut inner).map(Value::SparseVec),
                    _ => BitString::decode(&mut inner).map(Value::Bit),
                };
                match v {
                    Some(v) if inner.0.is_empty() => Ok(v),
                    _ => Err(corrupt()),
                }
            }
            DataType::Array(a) => {
                let n = self.len()?;
                let mut inner = Reader(self.bytes(n)?);
                match super::array::decode(&mut inner, a.element()) {
                    Some(v) if inner.0.is_empty() => Ok(Value::Array(Box::new(v))),
                    _ => Err(corrupt()),
                }
            }
            DataType::Interval(..) => {
                let months = i32::try_from(self.zigzag()?).map_err(|_| corrupt())?;
                let days = i32::try_from(self.zigzag()?).map_err(|_| corrupt())?;
                Ok(Value::Interval(Interval::new(months, days, self.zigzag()?)))
            }
            _ => from_integer(self.zigzag()?, t),
        }
    }
}

/// Zbiór kolumn tabeli: bit na kolumnę. Kolumny od 64. mieszczą się tylko w [`ALL_COLUMNS`].
pub type Columns = u64;
pub const ALL_COLUMNS: Columns = u64::MAX;

/// Składa wiersz z klucza i wartości.
pub fn decode_row(table: &Table, key: &[u8], value: &[u8]) -> Result<Vec<Value>> {
    decode_columns(table, key, value, ALL_COLUMNS)
}

/// Jak [`decode_row`], ale kolumny spoza `columns` mogą zostać NULL-em: zapytanie ich nie czyta, więc szkoda czasu
/// na kopiowanie tekstów.
pub fn decode_columns(table: &Table, key: &[u8], value: &[u8], columns: Columns) -> Result<Vec<Value>> {
    let needed = |c: usize| columns == ALL_COLUMNS || (c < 64 && columns >> c & 1 == 1);
    // `stored` rośnie, więc za ostatnią potrzebną kolumną można przerwać
    let end = if columns == ALL_COLUMNS { usize::MAX } else { 64 - columns.leading_zeros() as usize };
    let mut row = vec![Value::Null; table.columns.len()];
    let mut k = Reader(key);
    if table.primary_key.is_empty() {
        k.array::<8>()?;
    }
    for &c in &table.primary_key {
        row[c] = k.key_value(table.columns[c].ty)?;
    }
    k.finish()?;
    let mut v = Reader(value);
    // Mniej kolumn niż w tabeli: wiersz sprzed ADD COLUMN. Brakujące (ostatnie) to NULL.
    let count = v.len()?;
    if count > table.stored.len() {
        return Err(corrupt());
    }
    let nulls = v.bytes(count.div_ceil(8))?;
    for (i, &c) in table.stored[..count].iter().enumerate() {
        if c >= end {
            break;
        }
        if nulls[i / 8] >> (i % 8) & 1 == 1 {
            row[c] = Value::Null;
        } else if needed(c) {
            row[c] = v.value(table.columns[c].ty)?;
        } else {
            v.skip(table.columns[c].ty)?;
        }
    }
    if end == usize::MAX {
        v.finish()?;
    }
    if table.primary_key.iter().any(|&c| row[c].is_null() && needed(c)) {
        return Err(corrupt());
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::super::catalog::{Column, Table};
    use super::super::datetime::DAY;
    use super::super::types::compare;
    use super::*;

    fn table(types: &[DataType], primary_key: Vec<usize>) -> Table {
        let columns = types
            .iter()
            .enumerate()
            .map(|(i, &ty)| Column { name: format!("c{i}"), ty, not_null: false, default: None, identity: None, sequence: None })
            .collect();
        Table::new(1, 1, "t".into(), columns, primary_key, "t_pkey".into(), vec![], vec![])
    }

    /// Klucz części indeksu sortuje się jak zadeklarowany kierunek i kolejność NULL-i.
    #[test]
    fn part_keys_sort_as_declared() {
        let vals = [
            Value::Null,
            Value::Integer(-1),
            Value::Integer(0),
            Value::Integer(2),
            Value::Text("a".into()),
            Value::Text("ab".into()),
        ];
        for (desc, nulls_first) in [(false, false), (false, true), (true, false), (true, true)] {
            let opt = KeyOpt { desc, nulls_first };
            let mut keyed: Vec<(Vec<u8>, Option<&Value>)> = vals
                .iter()
                .map(|v| {
                    let mut k = Vec::new();
                    push_part(&mut k, v, opt);
                    (k, if v.is_null() { None } else { Some(v) })
                })
                .collect();
            keyed.sort_by(|a, b| a.0.cmp(&b.0));
            let mut expected: Vec<Option<&Value>> = vals.iter().map(|v| if v.is_null() { None } else { Some(v) }).collect();
            expected.sort_by(|a, b| match (a, b) {
                (None, None) => std::cmp::Ordering::Equal,
                (None, Some(_)) => if nulls_first { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater },
                (Some(_), None) => if nulls_first { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less },
                (Some(x), Some(y)) => {
                    let c = compare(x, y);
                    if desc { c.reverse() } else { c }
                }
            });
            let got: Vec<Option<&Value>> = keyed.iter().map(|(_, v)| *v).collect();
            assert_eq!(got, expected, "{opt:?}");
        }
    }

    /// Dla każdej pary wartości kolejność kluczy = kolejność wartości; odczyt daje to samo.
    #[test]
    fn keys_sort_like_values() {
        let ints = [i64::MIN, -300, -1, 0, 1, 255, 256, i64::MAX].map(Value::BigInt).to_vec();
        let doubles = [f64::NEG_INFINITY, -1.5, -1e-300, -0.0, 0.0, 1e-300, 2.0, f64::INFINITY, f64::NAN, -f64::NAN]
            .map(Value::Double)
            .to_vec();
        let texts = ["", "a", "a\u{1}", "aa", "ab", "b", "z", "ą"].map(Value::from).to_vec();
        let reals = [f32::NEG_INFINITY, -1.5, -1e-40, -0.0, 0.0, 1e-40, 2.0, f32::MAX, f32::INFINITY, f32::NAN]
            .map(Value::Real)
            .to_vec();
        // char(3): wartości dopełnione spacjami; 'a\u{1} ' > 'a  ', bo spacje na końcu się nie liczą
        let chars = ["   ", "a  ", "a\u{1} ", "aa ", "ab ", "b  ", "ą  "].map(|s| Value::Char(s.into())).to_vec();
        let bytes = [&[][..], &[0], &[0, 0], &[0, 1], &[0, 255], &[1], &[255], &[255, 0]].map(Value::from).to_vec();
        let numerics = ["-1e30", "-10.5", "-10", "-0.001", "0", "0.00", "0.001", "9.99", "10", "10.0", "1e30"]
            .map(|s| Value::Numeric(s.parse().unwrap()))
            .to_vec();
        let times = [-DAY, -1, 0, 1, DAY].map(Value::Timestamptz).to_vec();
        let bools = vec![Value::Boolean(false), Value::Boolean(true)];
        for (ty, vals) in [
            (DataType::BigInt, ints),
            (DataType::Double, doubles),
            (DataType::Real, reals),
            (DataType::Text, texts),
            (DataType::Char(Some(3)), chars),
            (DataType::Bytea, bytes),
            (DataType::Boolean, bools),
            (DataType::Numeric(None), numerics),
            (DataType::Timestamptz(6), times),
        ] {
            // druga kolumna sprawdza, że koniec pierwszej wartości nie miesza się z następną
            let t = table(&[ty, DataType::Integer], vec![0, 1]);
            for a in &vals {
                for b in &vals {
                    for (x, y) in [(1, 2), (2, 1), (1, 1)] {
                        let (ra, rb) = ([a.clone(), Value::Integer(x)], [b.clone(), Value::Integer(y)]);
                        let expected = compare(a, b).then(x.cmp(&y));
                        assert_eq!(row_key(&t, &ra).cmp(&row_key(&t, &rb)), expected, "{ra:?} vs {rb:?}");
                    }
                }
                let row = vec![a.clone(), Value::Integer(7)];
                let back = decode_row(&t, &row_key(&t, &row), &encode_row(&t, &row)).unwrap();
                assert_eq!(format!("{back:?}"), format!("{row:?}"));
            }
        }
    }

    #[test]
    fn rows_roundtrip_and_corruption_never_panics() {
        use DataType::*;
        let t = table(&[Integer, Text, BigInt, Double, Boolean, Bytea, SmallInt, Text, Text, Numeric(None), Date, Uuid], vec![7, 0]);
        let row = vec![
            Value::Integer(-5), "zażółć".into(), i64::MIN.into(), Value::Double(-0.0), true.into(),
            vec![0u8, 1, 255].into(), Value::SmallInt(-1), "key".into(), Value::Null,
            Value::Numeric("-123456789012.50".parse().unwrap()), Value::Date(-5), Value::Uuid([7; 16]),
        ];
        let (key, val) = (row_key(&t, &row), encode_row(&t, &row));
        assert_eq!(decode_row(&t, &key, &val).unwrap(), row);
        let mut x = 0x1234_5678_9ABC_DEF1u64;
        let mut rnd = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        for _ in 0..50_000 {
            let (mut k, mut v) = (key.clone(), val.clone());
            for _ in 0..1 + rnd(3) {
                let i = rnd(k.len());
                k[i] = rnd(256) as u8;
                let i = rnd(v.len());
                v[i] = rnd(256) as u8;
            }
            k.truncate(rnd(k.len() * 4));
            v.truncate(rnd(v.len() * 4));
            let _ = decode_row(&t, &k, &v);
            let _ = super::super::catalog::decode_table("t", &v);
        }
    }
}
