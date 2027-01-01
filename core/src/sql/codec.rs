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
//!
//! **Krótki zapis indeksu** (format 22, `Index::compact`; nowe indeksy B+drzewa mają go zawsze, starsze zostają przy
//! zapisie powyżej):
//! * NULL przed wartościami to `00`, po wartościach `FF`,
//! * liczba całkowita, data lub czas ([`push_int`]): pierwszy bajt mówi, ile bajtów zajmuje liczba, więc zastępuje też
//!   znacznik: `01`–`08` ujemna w 8–1 bajtach, `09`–`F6` liczba 0–237 wprost, `F7`–`FE` większa w 1–8 bajtach,
//! * inna wartość: `01` + zapis jak w kluczu głównym,
//! * z klucza wiersza zostają tylko kolumny, których nie ma wśród części indeksu (bez znacznika, liczby jak wyżej);
//!   resztę odczyt bierze z klucza indeksu ([`index_target`]).
//!
//! Wpis z INCLUDE ma długość klucza wiersza 0, gdy ten klucz jest już na końcu klucza wpisu.

use std::borrow::Cow;

use super::base_type::BaseKind;
use super::catalog::{Index, KeyOpt, Part, Table};
use super::collation::Collation;
use super::expr::{Subqueries, eval};
use super::datetime::TimeTz;
use super::interval::Interval;
use super::json::{self, Json, Jsonb};
use super::money::Money;
use super::geo::Geometry;
use super::mac::Mac;
use super::net::Inet;
use super::xml::Xml;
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
    let t = t.storage_type();
    !matches!(t, DataType::Double | DataType::Real | DataType::Char(_) | DataType::Numeric(_) | DataType::Jsonb | DataType::Interval(..) | DataType::Enum(_) | DataType::Base(_))
        // wektory (`-0` = `0`) i bity: klucz tylko pomijamy przy odczycie, wartość jest w wierszu
        && !t.is_vector()
        && !t.is_bits()
        // tablica: klucze elementów bywają stratne, a odczyt z klucza tylko przeskakuje elementy
        && !matches!(t, DataType::Array(_) | DataType::Composite(_) | DataType::Range(_) | DataType::Multirange(_))
}

/// Dopisuje do klucza jedną wartość (nie NULL).
pub fn push_key(out: &mut Vec<u8>, v: &Value) {
    push_key_collated(out, v, &Collation::default());
}

/// Dopisuje do klucza wartość z uwzględnieniem sortowania tekstów (`coll`).
pub fn push_key_collated(out: &mut Vec<u8>, v: &Value, coll: &Collation) {
    if !coll.is_default() {
        match v {
            Value::Text(_) | Value::Char(_) => return coll.push_str_key(v.as_str().unwrap_or_default(), out),
            Value::Array(a) => return a.push_key_with(out, coll),
            _ => {}
        }
    }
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
        Value::Enum(e) => {
            let r = if e.sort_order == 0.0 { 0.0 } else { e.sort_order };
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
        // chwila doby w UTC, potem strefa: najpierw bardziej na wschód
        Value::TimeTz(t) => {
            let (utc, west) = t.order();
            out.extend((utc as u64 ^ SIGN).to_be_bytes());
            out.extend((west as u32 ^ REAL_SIGN).to_be_bytes());
        }
        Value::Inet(a) => a.push_key(out),
        Value::Mac(a) => out.extend(a.bytes()),
        // nie bywa kluczem; w tablicy skrótów o równości i tak decyduje porównanie, bo `=` ma tolerancję
        Value::Geo(_) => {}
        Value::Money(m) => out.extend((m.0 as u64 ^ SIGN).to_be_bytes()),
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
        Value::Range(r) => r.push_key(out),
        Value::Multirange(m) => m.push_key(out),
        Value::Hstore(h) => h.push_key(out),
        Value::Ltree(l) => l.push_key(out),
        Value::Lquery(_) | Value::Ltxtquery(_) => {}
        // osłonięty jak `bytea`, więc da się go przeskoczyć bez definicji typu (także po zmianie atrybutów)
        Value::Record(r) => {
            let mut key = Vec::new();
            r.push_key(&mut key);
            for x in key {
                out.push(x);
                if x == 0 {
                    out.push(0xFF);
                }
            }
            out.extend([0, 0]);
        }
        // `json`, `jsonpath` i `xml` nie mają równości – binder nie dopuści ich do kluczy; tu tylko bez paniki
        Value::Json(j) => {
            out.extend(j.as_str().bytes().filter(|&b| b != 0));
            out.push(0);
        }
        Value::Xml(x) => {
            out.extend(x.as_str().bytes().filter(|&b| b != 0));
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
        DataType::Oid => Value::Oid(u32::try_from(n).map_err(|_| corrupt())?),
        DataType::Reg(k) => super::pg::shown_reg(k, u32::try_from(n).map_err(|_| corrupt())?.into())?,
        _ => return int_value(n, t).map_err(|_| corrupt()),
    };
    v.validate().map_err(|_| corrupt())?;
    Ok(v)
}

/// Dopisuje wartość z oznaczeniem NULL (indeksy, GROUP BY, DISTINCT). NULL jest po wszystkich.
pub fn push_nullable(out: &mut Vec<u8>, v: &Value) {
    push_nullable_collated(out, v, &Collation::default());
}

pub fn push_nullable_collated(out: &mut Vec<u8>, v: &Value, coll: &Collation) {
    match v {
        Value::Null => out.push(2),
        v => {
            out.push(1);
            push_key_collated(out, v, coll);
        }
    }
}

/// Czy wartości tego typu są zapisywane jak liczby całkowite ([`integer`])?
fn is_integer(t: DataType) -> bool {
    use DataType::*;
    matches!(t.storage_type(), SmallInt | Integer | BigInt | Oid | Reg(_) | Date | Time(_) | Timestamp(_) | Timestamptz(_))
}

/// Największa liczba zapisana w samym pierwszym bajcie.
const ONE_BYTE: u64 = 0xF6 - 9;

/// Liczba w krótkim zapisie: 1–9 bajtów, kolejność bajtów = kolejność liczb, żaden zapis nie jest początkiem innego.
fn push_int(out: &mut Vec<u8>, n: i64) {
    let bytes = (n as u64).to_be_bytes();
    // ile bajtów trzeba na tę liczbę bez zer (ujemna: bez jedynek) na początku; najmniej jeden
    let len = 8 - ((if n < 0 { !n } else { n }) as u64 | 1).leading_zeros() as usize / 8;
    match n {
        ..0 => out.push(9 - len as u8),
        _ if n as u64 <= ONE_BYTE => return out.push(9 + n as u8),
        _ => out.push(0xF6 + len as u8),
    }
    out.extend(&bytes[8 - len..]);
}

/// Część klucza indeksu o największej i najmniejszej możliwej wartości: wszystkie wartości (bez NULL-i) leżą w krótkim
/// zapisie od bajtu `VALUES.0` włącznie do `VALUES.1` wyłącznie, także po odwróceniu bajtów dla DESC.
pub const VALUES: (u8, u8) = (1, 0xFF);

/// Dopisuje `i`-tą część klucza indeksu z jej kierunkiem i kolejnością NULL-i. NULL przed wartościami: znacznik 0,
/// po wartościach: 2 (wartość: 1). DESC odwraca bajty części, więc odwraca się też kolejność znaczników –
/// znacznik NULL dobieramy tak, żeby po odwróceniu NULL-e były po właściwej stronie.
pub fn push_part(out: &mut Vec<u8>, v: &Value, ix: &Index, i: usize) {
    push_option(out, v, ix.opt(i), ix.compact, ix.part_collation(i));
}

pub(super) fn push_option(out: &mut Vec<u8>, v: &Value, opt: KeyOpt, compact: bool, coll: &Collation) {
    let start = out.len();
    match v {
        Value::Null if opt.nulls_first != opt.desc => out.push(0),
        Value::Null => out.push(if compact { 0xFF } else { 2 }),
        Value::SmallInt(_) | Value::Integer(_) | Value::BigInt(_) | Value::Oid(_) | Value::Reg(_) | Value::Date(_) | Value::Time(_) | Value::Timestamp(_)
        | Value::Timestamptz(_)
            if compact =>
        {
            push_int(out, integer(v));
        }
        v => {
            out.push(1);
            push_key_collated(out, v, coll);
        }
    }
    if opt.desc {
        for b in &mut out[start..] {
            *b = !*b;
        }
    }
}

/// Wartości części klucza indeksu dla wiersza (kolumny albo policzone wyrażenia).
pub fn part_values<'r>(ix: &Index, row: &'r [Value], cx: Subqueries) -> Result<Vec<Cow<'r, Value>>> {
    let _utc = ix.in_utc();
    let mut out = Vec::with_capacity(ix.parts.len());
    for p in &ix.parts {
        out.push(match p {
            Part::Column(c) => Cow::Borrowed(&row[*c]),
            // indeks sprzed 0.14.0 może zamieniać tekst na datę, ale nie taki, który jutro znaczy co innego
            Part::Expr(e) if e.zone == super::zone::Dependence::Session => {
                let (v, asked) = super::datetime::words::watch(|| eval(&e.bound, row, cx).map(Cow::into_owned));
                if asked {
                    return Err(crate::error::sql_err("0A000", "an index expression cannot depend on the current time"));
                }
                Cow::Owned(v?)
            }
            Part::Expr(e) => Cow::Owned(eval(&e.bound, row, cx)?.into_owned()),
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
/// `cx` jest potrzebne tylko indeksowi, który woła funkcje użytkownika ([`Index::calls`]).
pub fn index_entries(t: &Table, ix: &Index, row: &[Value], row_key: &[u8], cx: Subqueries) -> Result<Entries> {
    if ix.is_btree() {
        return Ok(Entries { one: index_entry(t, ix, row, row_key, cx)?, many: Vec::new() });
    }
    if let Some(p) = &ix.predicate
        && !p.holds(row, cx)?
    {
        return Ok(Entries::default());
    }
    let values = part_values(ix, row, cx)?;
    if ix.gist {
        return Ok(Entries { one: super::gist::entry(t, ix, &values, row_key), many: Vec::new() });
    }
    if let Some(spec) = ix.hnsw {
        let one = match values.first() {
            Some(v) => super::hnsw::entry_value(spec.ops, v)?.map(|stored| (row_key.to_vec(), stored)),
            None => None,
        };
        return Ok(Entries { one, many: Vec::new() });
    }
    Ok(Entries { one: None, many: super::gin::entries(ix, &values, row_key) })
}

/// Wpis indeksu dla wiersza: (klucz, wartość). `None`, gdy wiersz nie spełnia warunku indeksu
/// częściowego. Błąd = wyrażenie indeksu nie dało się policzyć dla tego wiersza.
pub fn index_entry(t: &Table, ix: &Index, row: &[Value], row_key: &[u8], cx: Subqueries) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
    let mut key = Vec::with_capacity(32);
    let mut val = Vec::new();
    if index_entry_into(t, ix, row, row_key, cx, &mut key, &mut val)? {
        Ok(Some((key, val)))
    } else {
        Ok(None)
    }
}

/// Jak [`index_entry`], ale zapisuje klucz i wartość do podanych buforów (pętla INSERT bez alokacji na wpis).
/// Zwraca `false`, gdy wiersz nie spełnia warunku indeksu częściowego.
pub fn index_entry_into(
    t: &Table,
    ix: &Index,
    row: &[Value],
    row_key: &[u8],
    cx: Subqueries,
    key: &mut Vec<u8>,
    val: &mut Vec<u8>,
) -> Result<bool> {
    if let Some(p) = &ix.predicate
        && !p.holds(row, cx)?
    {
        return Ok(false);
    }
    key.clear();
    val.clear();
    let mut nulls = false;
    if ix.columns.is_empty() {
        for (i, v) in part_values(ix, row, cx)?.iter().enumerate() {
            nulls |= v.is_null();
            push_part(key, v, ix, i);
        }
    } else {
        // zwykły indeks bez kopii wartości
        for (i, &c) in ix.columns.iter().enumerate() {
            nulls |= row[c].is_null();
            push_part(key, &row[c], ix, i);
        }
    }
    let in_key = !ix.unique || nulls && !ix.nulls_equal;
    // INCLUDE: kolumny przechowywane we wpisie (nie w kluczu); klucz wiersza z przedrostkiem długości
    if !ix.include.is_empty() {
        // w krótkim zapisie klucz wiersza jest raz: tu albo na końcu klucza
        if ix.compact && in_key {
            put_varint(val, 0);
        } else if ix.compact {
            let mut short = Vec::with_capacity(16);
            push_short_row_key(t, ix, row, row_key, &mut short)?;
            put_varint(val, short.len() as u64);
            val.extend(short);
        } else {
            put_varint(val, row_key.len() as u64);
            val.extend(row_key);
        }
        for &c in &ix.include {
            match &row[c] {
                Value::Null => val.push(0),
                x => {
                    val.push(1);
                    put_value(val, x);
                }
            }
        }
    }
    if !in_key {
        if ix.include.is_empty() {
            if ix.compact {
                push_short_row_key(t, ix, row, row_key, val)?;
            } else {
                val.extend(row_key);
            }
        }
        return Ok(true);
    }
    if ix.compact {
        push_short_row_key(t, ix, row, row_key, key)?;
    } else {
        key.extend(row_key);
    }
    Ok(true)
}

/// Początek wpisów indeksu o tych wartościach wszystkich części (bez klucza wiersza).
pub fn index_prefix(ix: &Index, values: &[Value]) -> Vec<u8> {
    let mut key = Vec::with_capacity(32);
    values.iter().enumerate().for_each(|(i, v)| push_part(&mut key, v, ix, i));
    key
}

/// Numer części indeksu, która jest kolumną `c` z tym samym sortowaniem co w tabeli.
fn part_of(t: &Table, ix: &Index, c: usize) -> Option<usize> {
    ix.parts.iter().enumerate().position(|(i, p)| {
        matches!(p, Part::Column(x) if *x == c) && ix.part_collation(i) == &t.columns[c].collation
    })
}

/// Dopisuje klucz wiersza bez kolumn, które indeks już ma (krótki zapis) do `out`.
fn push_short_row_key(t: &Table, ix: &Index, row: &[Value], row_key: &[u8], out: &mut Vec<u8>) -> Result<()> {
    if t.primary_key.is_empty() {
        push_int(out, u64::from_be_bytes(Reader(row_key).array()?) as i64); // ukryty numer wiersza
    }
    for &c in t.primary_key.iter().filter(|&&c| part_of(t, ix, c).is_none()) {
        match &row[c] {
            v if is_integer(t.columns[c].ty) => push_int(out, integer(v)),
            v => push_key_collated(out, v, &t.columns[c].collation),
        }
    }
    Ok(())
}

/// Krótki klucz wiersza trzymany na stosie (do 64 B: BIGINT, UUID, klucze złożone), żeby odczyt
/// przez indeks nie alokował bufora przy każdym trafieniu.
pub enum SmallKey {
    Inline([u8; 64], u8),
    Heap(Vec<u8>),
}

impl SmallKey {
    #[inline]
    fn new() -> Self {
        SmallKey::Inline([0; 64], 0)
    }

    #[inline]
    fn extend(&mut self, s: &[u8]) {
        match self {
            SmallKey::Inline(buf, n) => {
                let end = *n as usize + s.len();
                if let Some(free) = buf.get_mut(*n as usize..end) {
                    free.copy_from_slice(s);
                    *n = end as u8;
                } else {
                    *self = SmallKey::Heap([&buf[..*n as usize], s].concat());
                }
            }
            SmallKey::Heap(v) => v.extend(s),
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            SmallKey::Inline(b, n) => &b[..*n as usize],
            SmallKey::Heap(v) => v,
        }
    }
}

/// Klucz wiersza, na który wskazuje wpis indeksu.
pub fn index_target(t: &Table, ix: &Index, key: &[u8], value: &[u8]) -> Result<SmallKey> {
    let mut out = SmallKey::new();
    if ix.compact {
        compact_target(t, ix, key, value, &mut out)?;
    } else {
        out.extend(full_target(t, ix, key, value)?);
    }
    Ok(out)
}

/// Składa klucz wiersza z części indeksu i krótkiego klucza wiersza.
fn compact_target(t: &Table, ix: &Index, key: &[u8], value: &[u8], out: &mut SmallKey) -> Result<()> {
    let mut v = Reader(value);
    let mut tail = match ix.include.is_empty() {
        true => v,
        false => {
            let len = v.len()?;
            Reader(v.bytes(len)?)
        }
    };
    let all_in_parts = !t.primary_key.is_empty() && t.primary_key.iter().all(|&c| part_of(t, ix, c).is_some());
    if tail.0.is_empty() && !all_in_parts {
        tail = Reader(key);
        for i in 0..ix.parts.len() {
            tail.skip_part_collated(ix.part_type(t, i), ix.opt(i).desc, ix.part_collation(i))?;
        }
    }
    if t.primary_key.is_empty() {
        out.extend(&tail.int(0)?.to_be_bytes());
    }
    for &c in &t.primary_key {
        let ty = t.columns[c].ty;
        let coll = &t.columns[c].collation;
        let Some(i) = part_of(t, ix, c) else {
            match is_integer(ty) {
                true => out.extend(&(tail.int(0)? as u64 ^ SIGN).to_be_bytes()),
                false => out.extend(tail.span(|r| r.skip_key_collated(ty, coll))?),
            }
            continue;
        };
        let mut r = Reader(key);
        for before in 0..i {
            r.skip_part_collated(ix.part_type(t, before), ix.opt(before).desc, ix.part_collation(before))?;
        }
        let desc = ix.opt(i).desc;
        if is_integer(ty) {
            out.extend(&(r.int(if desc { 0xFF } else { 0 })? as u64 ^ SIGN).to_be_bytes());
            continue;
        }
        // znacznik wartości (kolumna klucza głównego nigdy nie jest NULL) i zapis taki sam jak w kluczu wiersza
        let part = r.span(|r| r.skip_part_collated(ty, desc, ix.part_collation(i)))?;
        let (&mark, bytes) = part.split_first().ok_or_else(corrupt)?;
        if mark != if desc { !1 } else { 1 } {
            return Err(corrupt());
        }
        match desc {
            true => out.extend(&bytes.iter().map(|b| !b).collect::<Vec<_>>()),
            false => out.extend(bytes),
        }
    }
    if all_in_parts { Ok(()) } else { tail.finish() }
}

/// Klucz wiersza z wpisu w zapisie sprzed formatu 22 (wycinek z `key` lub `value`).
fn full_target<'a>(t: &Table, ix: &Index, key: &'a [u8], value: &'a [u8]) -> Result<&'a [u8]> {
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
        let coll = ix.part_collation(i);
        if ix.opt(i).desc {
            // część odwrócona: czytamy z kopii z odwróconymi bajtami i przesuwamy się o tyle samo bajtów
            let mut buf = r.0.to_vec();
            for b in &mut buf {
                *b = !*b;
            }
            let mut inv = Reader(&buf);
            match inv.u8()? {
                1 => inv.skip_key_collated(ty, coll)?,
                0 | 2 => {}
                _ => return Err(corrupt()),
            }
            let used = buf.len() - inv.0.len();
            r.bytes(used)?;
        } else {
            match r.u8()? {
                1 => r.skip_key_collated(ty, coll)?,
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
    row_key_into(&mut out, table, row);
    out
}

/// Jak [`row_key`], ale zapisuje do podanego bufora (pętla INSERT bez alokacji na wiersz).
pub fn row_key_into(out: &mut Vec<u8>, table: &Table, row: &[Value]) {
    out.clear();
    for &c in &table.primary_key {
        push_key_collated(out, &row[c], &table.columns[c].collation);
    }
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
    let mut out = Vec::new();
    encode_row_into(&mut out, table, row);
    out
}

/// Jak [`encode_row`], ale dokleja do istniejącego bufora (pętle UPDATE/INSERT nie alokują na wiersz).
pub fn encode_row_into(out: &mut Vec<u8>, table: &Table, row: &[Value]) {
    let cols = &table.stored;
    let text = |&c: &usize| if let Value::Text(s) | Value::Char(s) = &row[c] { s.len() } else { 0 };
    out.reserve(16 + cols.len() * 8 + cols.iter().map(text).sum::<usize>());
    put_varint(out, cols.len() as u64);
    let nulls = out.len();
    out.resize(nulls + cols.len().div_ceil(8), 0);
    for (i, &c) in cols.iter().enumerate() {
        match &row[c] {
            Value::Null => out[nulls + i / 8] |= 1 << (i % 8),
            v => put_value(out, v),
        }
    }
}

/// Wartość wiersza z podmienionymi kolumnami `set` (bez klucza głównego) – to samo, co [`encode_row_into`] po podmianie w rozpakowanym
/// wierszu, ale pozostałe kolumny są przepisywane jako bajty, bez tworzenia wartości.
pub fn patch_row_into(out: &mut Vec<u8>, table: &Table, value: &[u8], set: &[usize], new: &[Value]) -> Result<()> {
    let mut v = Reader(value);
    let count = v.len()?;
    let total = table.stored.len();
    if count > total {
        return Err(corrupt());
    }
    let old_nulls = v.bytes(count.div_ceil(8))?;
    out.reserve(value.len() + 8 * (set.len() + 1));
    put_varint(out, total as u64);
    let nulls = out.len();
    out.extend(old_nulls);
    out.resize(nulls + total.div_ceil(8), 0);
    // wiersz sprzed ADD COLUMN: brakujące kolumny to NULL
    (count..total).for_each(|i| out[nulls + i / 8] |= 1 << (i % 8));
    let mut kept = v.0; // bajty jeszcze nieprzepisane
    let mut left = set.len();
    for (i, &c) in table.stored.iter().enumerate() {
        if left == 0 {
            break;
        }
        let at = set.iter().position(|s| *s == c);
        if at.is_some() {
            out.extend(&kept[..kept.len() - v.0.len()]);
        }
        if i < count && old_nulls[i / 8] >> (i % 8) & 1 == 0 {
            v.skip(table.columns[c].ty)?;
        }
        if let Some(at) = at {
            kept = v.0;
            left -= 1;
            match &new[at] {
                Value::Null => out[nulls + i / 8] |= 1 << (i % 8),
                x => {
                    out[nulls + i / 8] &= !(1 << (i % 8));
                    put_value(out, x);
                }
            }
        }
    }
    out.extend(kept);
    Ok(())
}

/// Jedna wartość (nie NULL) w postaci wiersza – także element tablicy.
pub(crate) fn put_value(out: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Null => {}
        Value::Boolean(b) => out.push(*b as u8),
        Value::Double(d) => out.extend(d.to_le_bytes()),
        Value::Real(r) => out.extend(r.to_le_bytes()),
        Value::Enum(e) => out.extend(e.label_id.to_le_bytes()),
        Value::Text(s) | Value::Char(s) => {
            put_varint(out, s.len() as u64);
            out.extend(s.as_bytes());
        }
        Value::Bytea(b) => {
            put_varint(out, b.len() as u64);
            out.extend(b);
        }
        Value::Uuid(u) => out.extend(u),
        Value::TimeTz(t) => {
            put_varint(out, zigzag(t.time));
            put_varint(out, zigzag(t.offset.into()));
        }
        Value::Inet(a) => a.encode(out),
        Value::Mac(a) => out.extend(a.bytes()),
        Value::Money(m) => put_varint(out, zigzag(m.0)),
        Value::Xml(x) => {
            put_varint(out, x.as_str().len() as u64);
            out.extend(x.as_str().as_bytes());
        }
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
        Value::Geo(g) => g.encode(out),
        Value::Interval(i) => {
            for n in [i.months().into(), i.days().into(), i.micros()] {
                put_varint(out, zigzag(n));
            }
        }
        Value::TsVector(_) | Value::TsQuery(_) | Value::Vector(_) | Value::HalfVec(_) | Value::SparseVec(_) | Value::Bit(_)
        | Value::Array(_) | Value::Range(_) | Value::Multirange(_) | Value::Hstore(_) | Value::Ltree(_) | Value::Lquery(_) | Value::Ltxtquery(_) => {
            let mut b = Vec::new();
            match v {
                Value::TsVector(x) => x.encode(&mut b),
                Value::TsQuery(x) => x.encode(&mut b),
                Value::Vector(x) => x.encode(&mut b),
                Value::HalfVec(x) => x.encode(&mut b),
                Value::SparseVec(x) => x.encode(&mut b),
                Value::Bit(x) => x.encode(&mut b),
                Value::Array(x) => super::array::encode(x, &mut b),
                Value::Range(x) => x.encode(&mut b),
                Value::Multirange(x) => x.encode(&mut b),
                Value::Hstore(x) => x.encode(&mut b),
                Value::Ltree(x) => x.encode(&mut b),
                Value::Lquery(x) => x.encode(&mut b),
                Value::Ltxtquery(x) => x.encode(&mut b),
                _ => unreachable!("value with a length prefix"),
            }
            put_varint(out, b.len() as u64);
            out.extend(b);
        }
        // typ złożony; zwykłych wierszy `ddl::storable` nie wpuszcza do kolumn
        Value::Record(r) => {
            let mut b = Vec::new();
            super::composite::encode(r, &mut b);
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

    #[inline]
    pub fn varint(&mut self) -> Result<u64> {
        // liczby do 127 i długości krótkich tekstów
        if let Some((&b, rest)) = self.0.split_first()
            && b < 0x80
        {
            self.0 = rest;
            return Ok(u64::from(b));
        }
        self.long_varint()
    }

    fn long_varint(&mut self) -> Result<u64> {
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
        let t = t.storage_type();
        match t {
            DataType::Boolean => self.bool().map(Value::Boolean),
            DataType::Uuid => self.array().map(Value::Uuid),
            DataType::TimeTz(_) => {
                let utc = (u64::from_be_bytes(self.array()?) ^ SIGN) as i64;
                let west = (u32::from_be_bytes(self.array()?) ^ REAL_SIGN) as i32;
                let offset = west.checked_neg().ok_or_else(corrupt)?;
                let time = utc.checked_add(i64::from(offset) * 1_000_000).ok_or_else(corrupt)?;
                TimeTz { time, offset }.check().map(Value::TimeTz).map_err(|_| corrupt())
            }
            DataType::Money => Ok(Value::Money(Money((u64::from_be_bytes(self.array()?) ^ SIGN) as i64))),
            DataType::Inet | DataType::Cidr => Inet::decode(self, t == DataType::Cidr, true).map(Value::Inet).ok_or_else(corrupt),
            DataType::MacAddr | DataType::MacAddr8 => Mac::decode(self, t == DataType::MacAddr8).map(Value::Mac),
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
            DataType::Enum(_) => {
                self.bytes(4)?;
                Ok(Value::Null)
            }
            DataType::Composite(_) => self.key_value(DataType::Bytea).map(|_| Value::Null),
            DataType::Base(BaseKind::Hstore) => {
                super::hstore::skip_key(self).ok_or_else(corrupt)?;
                Ok(Value::Null)
            }
            DataType::Base(BaseKind::Ltree) => {
                super::ltree::skip_key(self).ok_or_else(corrupt)?;
                Ok(Value::Null)
            }
            DataType::Base(BaseKind::Lquery | BaseKind::Ltxtquery) => Err(corrupt()),
            // pełna wartość jest w wierszu
            DataType::Range(k) | DataType::Multirange(k) => {
                let (element, coll) = (k.element(), k.collation());
                let mut end = |r: &mut Reader| r.skip_key_collated(element, &coll);
                while super::range::skip_key(self, &mut end).ok_or_else(corrupt)? && matches!(t, DataType::Multirange(_)) {}
                Ok(Value::Null)
            }
            DataType::Json | DataType::Jsonpath | DataType::Xml | DataType::Record | DataType::Geo(_) => Err(corrupt()),
            t if !t.is_string() && t != DataType::Bytea => {
                from_integer((u64::from_be_bytes(self.array()?) ^ SIGN) as i64, t)
            }
            DataType::Text | DataType::Varchar(_) | DataType::Base(BaseKind::Citext) => {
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

    /// Liczba w krótkim zapisie ([`push_int`]); `flip` = `FF` dla części DESC.
    fn int(&mut self, flip: u8) -> Result<i64> {
        let head = self.u8()? ^ flip;
        let (len, sign) = match head {
            0 | 0xFF => return Err(corrupt()), // NULL
            1..=8 => (9 - head, u64::MAX),
            9..=0xF6 => return Ok(i64::from(head - 9)),
            _ => (head - 0xF6, 0),
        };
        Ok(self.bytes(len.into())?.iter().fold(sign, |n, b| n << 8 | u64::from(b ^ flip)) as i64)
    }

    /// Bajty przeczytane przez `f`.
    fn span(&mut self, f: impl FnOnce(&mut Reader<'a>) -> Result<()>) -> Result<&'a [u8]> {
        let all = self.0;
        f(self)?;
        Ok(&all[..all.len() - self.0.len()])
    }

    fn skip_part_collated(&mut self, t: DataType, desc: bool, coll: &Collation) -> Result<()> {
        let head = *self.0.first().ok_or_else(corrupt)?;
        if matches!(head, 0 | 0xFF) {
            return self.u8().map(drop);
        }
        if is_integer(t) {
            return self.int(if desc { 0xFF } else { 0 }).map(drop);
        }
        if !desc {
            return if self.u8()? == 1 { self.skip_key_collated(t, coll) } else { Err(corrupt()) };
        }
        // czytamy z kopii z odwróconymi bajtami i przesuwamy się o tyle samo
        let copy: Vec<u8> = self.0.iter().map(|b| !b).collect();
        let mut r = Reader(&copy);
        let used = r.span(|r| r.skip_part_collated(t, false, coll))?.len();
        self.bytes(used).map(drop)
    }

    fn skip_key_collated(&mut self, t: DataType, coll: &Collation) -> Result<()> {
        let t = t.storage_type();
        match t {
            DataType::Text | DataType::Varchar(_) | DataType::Char(_) | DataType::Base(BaseKind::Citext) => coll.skip_str_key(self),
            DataType::Array(a) if !coll.is_default() => {
                loop {
                    match self.u8()? {
                        0 => break,
                        1 => self.skip_key_collated(a.element(), coll)?,
                        2 => {}
                        _ => return Err(corrupt()),
                    }
                }
                let ndims = self.u8()? as usize;
                if ndims > super::array::MAX_DIMS {
                    return Err(corrupt());
                }
                self.bytes(ndims * 8).map(drop)
            }
            t if is_integer(t) => self.bytes(8).map(drop),
            t => self.key_value(t).map(drop),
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
        let t = t.storage_type();
        if t.is_string() || matches!(t, DataType::Bytea | DataType::Json | DataType::Jsonb | DataType::Xml | DataType::Array(_) | DataType::Composite(_) | DataType::Range(_) | DataType::Multirange(_) | DataType::Base(BaseKind::Hstore | BaseKind::Ltree | BaseKind::Lquery | BaseKind::Ltxtquery)) {
            let n = self.len()?;
            return self.bytes(n).map(drop);
        }
        if matches!(t, DataType::Enum(_)) {
            return self.bytes(4).map(drop);
        }
        self.value(t).map(drop)
    }

    /// Wartość typu `t` w postaci wiersza (kolumna albo element tablicy).
    pub(crate) fn value(&mut self, t: DataType) -> Result<Value> {
        self.value_with(t, None)
    }

    /// Jak [`Reader::value`], ale z podaną definicją enuma dla kolumny (unika szukania w TLS na każdym wierszu).
    /// Najczęstsze typy idą od razu, lista pozostałych jest długa i osobno (31a).
    #[inline]
    pub(crate) fn value_with(&mut self, t: DataType, enum_def: Option<&std::sync::Arc<super::enum_type::EnumDef>>) -> Result<Value> {
        match t {
            DataType::BigInt => self.zigzag().map(Value::BigInt),
            DataType::Integer => i32::try_from(self.zigzag()?).map(Value::Integer).map_err(|_| corrupt()),
            DataType::Text | DataType::Varchar(_) => self.string().map(Value::Text),
            _ => self.other_value(t, enum_def),
        }
    }

    #[inline(never)]
    fn other_value(&mut self, t: DataType, enum_def: Option<&std::sync::Arc<super::enum_type::EnumDef>>) -> Result<Value> {
        let t = t.storage_type();
        match t {
            DataType::Json => self.string().map(|s| Value::Json(Json::from_stored(s))),
            DataType::Jsonpath => self.string().map(Value::Jsonpath),
            DataType::Money => self.zigzag().map(|n| Value::Money(Money(n))),
            DataType::Xml => self.string().map(|s| Value::Xml(Xml::trusted(s))),
            DataType::Geo(k) => Geometry::decode(self, k).map(Value::from),
            DataType::Jsonb => {
                let n = self.len()?;
                Jsonb::from_stored(self.bytes(n)?).map(Value::Jsonb).ok_or_else(corrupt)
            }
            DataType::Boolean => self.bool().map(Value::Boolean),
            DataType::Uuid => self.array().map(Value::Uuid),
            DataType::TimeTz(_) => {
                let (time, offset) = (self.zigzag()?, self.zigzag()?);
                let offset = i32::try_from(offset).map_err(|_| corrupt())?;
                TimeTz { time, offset }.check().map(Value::TimeTz).map_err(|_| corrupt())
            }
            DataType::Inet | DataType::Cidr => Inet::decode(self, t == DataType::Cidr, false).map(Value::Inet).ok_or_else(corrupt),
            DataType::MacAddr | DataType::MacAddr8 => Mac::decode(self, t == DataType::MacAddr8).map(Value::Mac),
            DataType::Numeric(_) => Numeric::decode(self).map(Value::Numeric),
            DataType::Double => Ok(Value::Double(f64::from_le_bytes(self.array()?))),
            DataType::Real => Ok(Value::Real(f32::from_le_bytes(self.array()?))),
            DataType::Enum(type_id) => {
                let label_id = u32::from_le_bytes(self.array()?);
                let found = enum_def
                    .filter(|d| d.id == type_id)
                    .and_then(|d| d.by_id(label_id).cloned())
                    .or_else(|| super::enum_type::get(type_id).and_then(|d| d.by_id(label_id).cloned()));
                found.map(Value::Enum).ok_or_else(corrupt)
            }
            DataType::Text | DataType::Varchar(_) | DataType::Base(BaseKind::Citext) => self.string().map(Value::Text),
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
                match super::array::decode_with(&mut inner, a.element(), enum_def) {
                    Some(v) if inner.0.is_empty() => Ok(Value::Array(Box::new(v))),
                    _ => Err(corrupt()),
                }
            }
            DataType::Range(k) | DataType::Multirange(k) => {
                let n = self.len()?;
                let mut inner = Reader(self.bytes(n)?);
                let v = match t {
                    DataType::Range(_) => super::range::Range::decode(&mut inner, k).map(Value::from),
                    _ => super::range::Multirange::decode(&mut inner, k).map(Value::from),
                };
                match v {
                    Some(v) if inner.0.is_empty() => Ok(v),
                    _ => Err(corrupt()),
                }
            }
            DataType::Composite(id) => {
                let n = self.len()?;
                super::composite::decode(self.bytes(n)?, id).ok_or_else(corrupt)
            }
            DataType::Base(BaseKind::Hstore) => {
                let n = self.len()?;
                super::hstore::Hstore::decode(self.bytes(n)?).map(Value::from).ok_or_else(corrupt)
            }
            DataType::Base(BaseKind::Ltree) => {
                let n = self.len()?;
                super::ltree::Ltree::decode(self.bytes(n)?).map(Value::from).ok_or_else(corrupt)
            }
            DataType::Base(BaseKind::Lquery) => {
                let n = self.len()?;
                super::ltree::Lquery::decode(self.bytes(n)?).map(Value::from).ok_or_else(corrupt)
            }
            DataType::Base(BaseKind::Ltxtquery) => {
                let n = self.len()?;
                super::ltree::Ltxtquery::decode(self.bytes(n)?).map(Value::from).ok_or_else(corrupt)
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
#[inline]
pub fn decode_columns(table: &Table, key: &[u8], value: &[u8], columns: Columns) -> Result<Vec<Value>> {
    if table.computes {
        return decode_computed(table, key, value, columns);
    }
    let mut row = Vec::with_capacity(table.columns.len());
    decode_columns_into(&mut row, table, key, value, columns)?;
    Ok(row)
}

/// Wiersz z policzonymi kolumnami wirtualnymi, o które ktoś pyta ([`Table::computing`]).
#[cold]
#[inline(never)]
fn decode_computed(table: &Table, key: &[u8], value: &[u8], columns: Columns) -> Result<Vec<Value>> {
    let wanted = |c: usize| columns == ALL_COLUMNS || (c < 64 && columns >> c & 1 == 1);
    let list = || table.virtuals.iter().filter(|v| wanted(v.0));
    let mut sources = Vec::new();
    list().for_each(|(_, e)| e.columns(&mut sources));
    let all = columns == ALL_COLUMNS || sources.iter().any(|&c| c >= 64);
    let read = if all { ALL_COLUMNS } else { sources.iter().fold(columns, |set, c| set | 1 << c) };
    let mut row = Vec::with_capacity(table.columns.len());
    decode_columns_into(&mut row, table, key, value, read)?;
    for (c, e) in list() {
        row[*c] = super::expr::eval(e, &row, None)?.into_owned();
    }
    Ok(row)
}

/// Jak [`decode_columns`], ale zapisuje do podanego bufora (pętla UPDATE bez alokacji na wiersz).
pub fn decode_columns_into(row: &mut Vec<Value>, table: &Table, key: &[u8], value: &[u8], columns: Columns) -> Result<()> {
    let needed = |c: usize| columns == ALL_COLUMNS || (c < 64 && columns >> c & 1 == 1);
    // `stored` rośnie, więc za ostatnią potrzebną kolumną można przerwać
    let end = if columns == ALL_COLUMNS || table.shuffled { usize::MAX } else { 64 - columns.leading_zeros() as usize };
    row.clear();
    row.resize_with(table.columns.len(), || Value::Null);
    let mut k = Reader(key);
    if table.primary_key.is_empty() {
        k.array::<8>()?;
    }
    for &c in &table.primary_key {
        if table.columns[c].collation.is_default() {
            row[c] = k.key_value(table.columns[c].ty)?;
        } else {
            k.skip_key_collated(table.columns[c].ty, &table.columns[c].collation)?;
        }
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
            row[c] = v.value_with(table.columns[c].ty, table.columns[c].enum_def.as_ref())?;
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
    Ok(())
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
            .map(|(i, &ty)| Column {
                name: format!("c{i}"),
                ty,
                not_null: false,
                default: None,
                generated: false,
                is_virtual: false,
                identity: None,
                sequence: None,
                collation_schema: None,
                collation_name: None,
                collation: Collation::default(),
                enum_def: None,
                comment: None,
                shape: None,
                inherited: false,
                null_inherited: false,
                null_no_inherit: false,
            })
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
                    push_option(&mut k, v, opt, false, &Collation::default());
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

    /// Liczby brzegowe każdej długości zapisu.
    fn edge_integers() -> Vec<i64> {
        let mut out = vec![0, 1, 236, 237, 238, 239, -1, -2, i64::MAX, i64::MIN, i64::MAX - 1, i64::MIN + 1];
        for shift in 1..63 {
            for d in -1..=1 {
                out.extend([(1 << shift) + d, -(1i64 << shift) + d]);
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Krótki zapis liczb: kolejność bajtów = kolejność liczb (w obie strony), odczyt oddaje liczbę i zna jej koniec.
    #[test]
    fn short_integers_sort_and_roundtrip() {
        let encode = |n: i64| {
            let mut k = Vec::new();
            push_int(&mut k, n);
            k
        };
        for (n, len) in [(0, 1), (237, 1), (238, 2), (255, 2), (256, 3), (-1, 2), (-256, 2), (-257, 3), (i64::MAX, 9), (i64::MIN, 9)] {
            assert_eq!(encode(n).len(), len, "{n}");
        }
        let all = edge_integers();
        for pair in all.windows(2) {
            let (a, b) = (encode(pair[0]), encode(pair[1]));
            assert!(a < b && !b.starts_with(&a), "{pair:?}");
            let flip = |k: &[u8]| k.iter().map(|b| !b).collect::<Vec<_>>();
            assert!(flip(&a) > flip(&b), "{pair:?}");
        }
        for n in all {
            let mut k = encode(n);
            assert!((VALUES.0..VALUES.1).contains(&k[0]) && (VALUES.0..VALUES.1).contains(&!k[0]), "{n}");
            k.push(77);
            for flip in [0, 0xFF] {
                let bytes: Vec<u8> = k.iter().map(|b| b ^ flip).collect();
                let mut r = Reader(&bytes);
                assert_eq!((r.int(flip).unwrap(), r.0), (n, &[77 ^ flip][..]));
                assert!(Reader(&bytes[..bytes.len() - 2]).int(flip).is_err(), "{n}");
            }
        }
    }

    /// Krótki zapis części: kierunek i NULL-e jak zadeklarowane; NULL-e poza zakresem wartości ([`VALUES`]).
    #[test]
    fn short_part_keys_sort_as_declared() {
        let numbers: Vec<Value> = edge_integers().into_iter().map(Value::BigInt).collect();
        let texts = ["", "a", "ab", "b", "ą"].map(Value::from).to_vec();
        for vals in [numbers, texts] {
            for (desc, nulls_first) in [(false, false), (false, true), (true, false), (true, true)] {
                let key = |v: &Value| {
                    let mut k = Vec::new();
                    push_option(&mut k, v, KeyOpt { desc, nulls_first }, true, &Collation::default());
                    k
                };
                let mut keys: Vec<_> = vals.iter().map(key).collect();
                if desc {
                    keys.reverse();
                }
                assert!(keys.iter().all(|k| (VALUES.0..VALUES.1).contains(&k[0])));
                let null = key(&Value::Null);
                keys.insert(if nulls_first { 0 } else { keys.len() }, null);
                assert!(keys.is_sorted_by(|a, b| a < b), "desc {desc}, nulls first {nulls_first}");
            }
        }
    }

    /// Wpis w krótkim zapisie wskazuje swój wiersz, a uszkodzony nigdy nie wywołuje paniki.
    #[test]
    fn short_entries_find_their_row_and_never_panic() {
        use DataType::*;
        let t = table(&[Integer, Text, BigInt, Numeric(None), Date], vec![1, 2, 3]);
        let row = vec![Value::Integer(500), "ab".into(), Value::BigInt(-70_000), Value::Numeric("-1.50".parse().unwrap()), Value::Null];
        let key = row_key(&t, &row);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        for parts in [vec![0], vec![4, 0], vec![2, 0], vec![3, 2, 1], vec![1, 4], vec![0, 3]] {
            for flags in 0..16 {
                let opt = |i: usize| KeyOpt { desc: flags >> i & 1 == 1, nulls_first: i == 1 };
                let mut ix = Index::plain("i".into(), flags & 4 != 0, false, parts.clone()).with_options((0..parts.len()).map(opt).collect());
                if flags & 8 != 0 {
                    ix.include = vec![0, 4];
                }
                let (k, v) = index_entry(&t, &ix, &row, &key, None).unwrap().unwrap();
                assert_eq!(index_target(&t, &ix, &k, &v).unwrap().as_slice(), key, "{parts:?} {flags}");
                for _ in 0..2000 {
                    let (mut k, mut v) = (k.clone(), v.clone());
                    for b in [&mut k, &mut v] {
                        if !b.is_empty() {
                            let i = rnd(b.len());
                            b[i] = rnd(256) as u8;
                            b.truncate(rnd(b.len() * 4));
                        }
                    }
                    let _ = index_target(&t, &ix, &k, &v);
                }
            }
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
