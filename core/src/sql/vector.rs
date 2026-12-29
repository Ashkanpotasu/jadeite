//! Wektory jak w pgvector (8d): `vector` (liczby `f32`), `halfvec` (`f16`) i `sparsevec` (rzadki: numery i wartości
//! niezerowych elementów). Zachowanie (tekst, błędy, wyniki działań) jak w pgvector, kod własny.
//!
//! Odległości liczymy tak jak pgvector bez instrukcji wektorowych: suma w `f32` po kolei od pierwszego elementu,
//! wynik zamieniany na `f64` (cosinus: iloczyn i normy w `f32`, dzielenie w `f64`). pgvector na procesorach z FMA
//! może łączyć mnożenie z dodawaniem, więc ostatni bit wyniku bywa tam inny – to cecha sprzętu, nie definicji.
//!
//! Postać w wierszu (format pliku 15):
//! - `vector`: `[wymiar varint][wymiar × f32 LE]`
//! - `halfvec`: `[wymiar varint][wymiar × f16 LE]`
//! - `sparsevec`: `[wymiar varint][nnz varint][nnz × numer u32 LE (od 0, rosnąco)][nnz × f32 LE (≠ 0)]`
//!
//! Klucz indeksu zachowuje kolejność pgvector (porównanie leksykograficzne po elementach, potem wymiar):
//! - `vector`/`halfvec`: każdy element `[1][liczba w kluczu: 4 B albo 2 B]`, na końcu `[0]`;
//! - `sparsevec`: jak gęsty wektor z zerami – element ujemny `[1][numer BE][liczba]`, dodatni `[3][!numer BE][liczba]`,
//!   koniec `[1][wymiar BE][0 0 0 0]` (koniec wektora jest „mniejszy” od każdej liczby na tej pozycji).
//!
//! Wszystkie trzy klucze gubią `-0` (= `0`), więc kolumna w kluczu głównym jest też zapisana w wierszu.

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use super::codec::{Reader, put_varint};
use crate::error::{Error, Result, sql_err};

/// Najwięcej wymiarów `vector` i `halfvec` (jak w pgvector).
pub const MAX_DIM: usize = 16_000;
/// Najwięcej wymiarów i niezerowych elementów `sparsevec`.
pub const SPARSE_MAX_DIM: usize = 1_000_000_000;
pub const SPARSE_MAX_NNZ: usize = 16_000;

/// Rodzaj wektora – do komunikatów.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Vector,
    HalfVec,
    SparseVec,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Vector => "vector",
            Kind::HalfVec => "halfvec",
            Kind::SparseVec => "sparsevec",
        }
    }

    fn max_dim(self) -> usize {
        match self {
            Kind::SparseVec => SPARSE_MAX_DIM,
            _ => MAX_DIM,
        }
    }
}

fn data_error(msg: String) -> Error {
    sql_err("22000", msg)
}

/// `wymiar` w dozwolonym zakresie.
pub fn check_dim(kind: Kind, dim: usize) -> Result<()> {
    if dim < 1 {
        return Err(data_error(format!("{} must have at least 1 dimension", kind.name())));
    }
    if dim > kind.max_dim() {
        return Err(sql_err("54000", format!("{} cannot have more than {} dimensions", kind.name(), kind.max_dim())));
    }
    Ok(())
}

/// Wymiar zgodny z typem kolumny (`vector(3)`).
pub fn check_expected(expected: Option<u32>, dim: usize) -> Result<()> {
    match expected {
        Some(n) if n as usize != dim => Err(data_error(format!("expected {n} dimensions, not {dim}"))),
        _ => Ok(()),
    }
}

/// Działanie na dwóch wektorach wymaga równych wymiarów.
pub fn check_same(kind: Kind, a: usize, b: usize) -> Result<()> {
    if a != b {
        return Err(data_error(format!("different {} dimensions {a} and {b}", kind.name())));
    }
    Ok(())
}

pub fn check_element(kind: Kind, x: f32) -> Result<()> {
    if x.is_nan() {
        return Err(data_error(format!("NaN not allowed in {}", kind.name())));
    }
    if x.is_infinite() {
        return Err(data_error(format!("infinite value not allowed in {}", kind.name())));
    }
    Ok(())
}

pub fn overflow() -> Error {
    sql_err("22003", "value out of range: overflow")
}

pub fn underflow() -> Error {
    sql_err("22003", "value out of range: underflow")
}

// ---------------------------------------------------------------- f16

/// `f16` → `f32` (dokładnie).
pub fn half_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let exp = u32::from((h >> 10) & 0x1F);
    let man = u32::from(h & 0x3FF);
    let bits = match (exp, man) {
        (0, 0) => sign,
        (0, m) => {
            // liczba podnormalna: m × 2^-24
            let v = m as f32 * f32::from_bits(0x3380_0000); // 2^-24
            return if sign != 0 { -v } else { v };
        }
        (31, 0) => sign | 0x7F80_0000,
        (31, m) => sign | 0x7FC0_0000 | (m << 13),
        (e, m) => sign | ((e + 127 - 15) << 23) | (m << 13),
    };
    f32::from_bits(bits)
}

/// `f32` → `f16` z zaokrągleniem do najbliższej (remis – do parzystej); za duże → nieskończoność.
pub fn f32_to_half(x: f32) -> u16 {
    let bits = x.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let man = bits & 0x7F_FFFF;
    if exp == 0xFF {
        return if man == 0 { sign | 0x7C00 } else { sign | 0x7E00 | (man >> 13) as u16 };
    }
    let e = exp - 127 + 15; // wykładnik f16
    if e >= 31 {
        return sign | 0x7C00;
    }
    if e <= 0 {
        // podnormalna albo zero: mantysa z jedynką z przodu przesunięta w prawo
        if e < -10 {
            return sign;
        }
        let full = man | 0x80_0000;
        let shift = (14 - e) as u32; // 13 bitów różnicy mantys + przesunięcie podnormalne
        let mut m = full >> shift;
        let rest = full & ((1 << shift) - 1);
        let half = 1 << (shift - 1);
        if rest > half || (rest == half && m & 1 == 1) {
            m += 1;
        }
        return sign | m as u16;
    }
    let mut h = ((e as u32) << 10) | (man >> 13);
    let rest = man & 0x1FFF;
    if rest > 0x1000 || (rest == 0x1000 && h & 1 == 1) {
        h += 1; // przeniesienie do wykładnika daje poprawnie następną potęgę albo nieskończoność
    }
    sign | h as u16
}

pub fn half_is_inf(h: u16) -> bool {
    h & 0x7FFF == 0x7C00
}

pub fn half_is_zero(h: u16) -> bool {
    h & 0x7FFF == 0
}

// ---------------------------------------------------------------- liczby w tekście

/// Liczba odczytana jak `strtof`: wartość, koniec, czy to był napis `inf`, czy mantysa ma niezerową cyfrę.
struct Scanned {
    value: f32,
    end: usize,
    literal_inf: bool,
    nonzero: bool,
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C)
}

fn skip_space(s: &[u8], mut i: usize) -> usize {
    while s.get(i).is_some_and(|b| is_space(*b)) {
        i += 1;
    }
    i
}

fn starts_ci(s: &[u8], word: &str) -> bool {
    s.len() >= word.len() && s[..word.len()].eq_ignore_ascii_case(word.as_bytes())
}

/// Odczyt liczby od `start` jak `strtof` (także szesnastkowej: `0x1.8p3`). `None` = brak liczby.
fn scan_float(text: &str, start: usize) -> Option<Scanned> {
    let s = text.as_bytes();
    let mut i = skip_space(s, start);
    let num_start = i;
    let negative = s.get(i) == Some(&b'-');
    if matches!(s.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let rest = &s[i..];
    if starts_ci(rest, "inf") {
        let len = if starts_ci(rest, "infinity") { 8 } else { 3 };
        let v = if negative { f32::NEG_INFINITY } else { f32::INFINITY };
        return Some(Scanned { value: v, end: i + len, literal_inf: true, nonzero: true });
    }
    if starts_ci(rest, "nan") {
        let mut end = i + 3;
        if s.get(end) == Some(&b'(')
            && let Some(close) = s[end..].iter().position(|b| !(b.is_ascii_alphanumeric() || *b == b'_' || *b == b'('))
            && s[end + close] == b')'
        {
            end += close + 1;
        }
        return Some(Scanned { value: f32::NAN, end, literal_inf: false, nonzero: true });
    }
    if starts_ci(rest, "0x")
        && (rest.get(2).is_some_and(u8::is_ascii_hexdigit) || (rest.get(2) == Some(&b'.') && rest.get(3).is_some_and(u8::is_ascii_hexdigit)))
    {
        return Some(scan_hex(s, i + 2, negative));
    }
    let digits_start = i;
    let mut nonzero = false;
    let mut digits = 0;
    while let Some(b) = s.get(i).filter(|b| b.is_ascii_digit()) {
        nonzero |= *b != b'0';
        digits += 1;
        i += 1;
    }
    if s.get(i) == Some(&b'.') {
        i += 1;
        while let Some(b) = s.get(i).filter(|b| b.is_ascii_digit()) {
            nonzero |= *b != b'0';
            digits += 1;
            i += 1;
        }
    }
    if digits == 0 {
        let _ = digits_start;
        return None;
    }
    if matches!(s.get(i), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(s.get(i + 1), Some(b'+' | b'-')));
        if s.get(i + 1 + sign).is_some_and(u8::is_ascii_digit) {
            i += 1 + sign;
            while s.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
    }
    let value: f32 = text[num_start..i].parse().ok()?;
    Some(Scanned { value, end: i, literal_inf: false, nonzero })
}

/// Liczba szesnastkowa `strtof` od `i` (za `0x`): cyfry, opcjonalnie `.` i cyfry, opcjonalnie `p` i wykładnik dziesiętny;
/// zaokrąglenie do najbliższej `f32` (remis do parzystej), także dla liczb podnormalnych.
fn scan_hex(s: &[u8], mut i: usize, negative: bool) -> Scanned {
    let (mut m, mut exp, mut sticky) = (0u64, 0i64, false);
    let mut digit = |d: u8, fraction: bool, m: &mut u64, exp: &mut i64| {
        let d = u64::from((d as char).to_digit(16).unwrap_or(0));
        if *m >> 60 == 0 {
            *m = *m * 16 + d;
            if fraction {
                *exp -= 4;
            }
        } else {
            sticky |= d != 0;
            if !fraction {
                *exp += 4;
            }
        }
    };
    while let Some(&d) = s.get(i).filter(|b| b.is_ascii_hexdigit()) {
        digit(d, false, &mut m, &mut exp);
        i += 1;
    }
    if s.get(i) == Some(&b'.') {
        i += 1;
        while let Some(&d) = s.get(i).filter(|b| b.is_ascii_hexdigit()) {
            digit(d, true, &mut m, &mut exp);
            i += 1;
        }
    }
    if matches!(s.get(i), Some(b'p' | b'P')) {
        let sign = usize::from(matches!(s.get(i + 1), Some(b'+' | b'-')));
        if s.get(i + 1 + sign).is_some_and(u8::is_ascii_digit) {
            let minus = s.get(i + 1) == Some(&b'-');
            i += 1 + sign;
            let mut p = 0i64;
            while let Some(b) = s.get(i).filter(|b| b.is_ascii_digit()) {
                p = (p * 10 + i64::from(b - b'0')).min(1 << 20);
                i += 1;
            }
            exp += if minus { -p } else { p };
        }
    }
    let nonzero = m != 0 || sticky;
    let magnitude = if m == 0 {
        0.0
    } else {
        let bits = i64::from(64 - m.leading_zeros());
        let top = exp + bits - 1; // wykładnik najstarszego bitu
        if top > 127 {
            f32::INFINITY
        } else {
            // bity znaczące: 24, mniej dla liczb podnormalnych (najmniejsza to 2^-149)
            let keep = (top + 150).min(24);
            let shift = bits - keep;
            let (q, e) = if shift <= 0 {
                (u128::from(m) << -shift, exp + shift)
            } else if shift > 64 {
                (0, exp + shift) // poniżej połowy najmniejszej liczby
            } else {
                let m = u128::from(m);
                let (q, rem, half) = (m >> shift, m & ((1u128 << shift) - 1), 1u128 << (shift - 1));
                let up = rem > half || (rem == half && (sticky || q & 1 == 1));
                (q + u128::from(up), exp + shift)
            };
            // q < 2^25, a 2^e mieści się w f64, więc iloczyn jest dokładny; zamiana na f32 też (albo daje nieskończoność)
            (q as f64 * f64::from_bits(((e + 1023) as u64) << 52)) as f32
        }
    };
    Scanned { value: if negative { -magnitude } else { magnitude }, end: i, literal_inf: false, nonzero }
}

fn syntax(kind: Kind, text: &str, detail: Option<&str>) -> Error {
    let mut e = sql_err("22P02", format!("invalid input syntax for type {}: \"{text}\"", kind.name()));
    if let (Some(d), Error::Sql(s)) = (detail, &mut e) {
        s.detail = Some(d.into());
    }
    e
}

fn out_of_range(kind: Kind, number: &str) -> Error {
    sql_err("22003", format!("\"{number}\" is out of range for type {}", kind.name()))
}

/// Tekst `[1,2,3]` → liczby (`vector` i `halfvec`; dla `halfvec` sprawdza też zakres `f16`).
fn parse_dense(text: &str, kind: Kind, expected: Option<u32>) -> Result<Vec<f32>> {
    let s = text.as_bytes();
    let mut i = skip_space(s, 0);
    if s.get(i) != Some(&b'[') {
        return Err(syntax(kind, text, Some("Vector contents must start with \"[\".")));
    }
    i = skip_space(s, i + 1);
    if s.get(i) == Some(&b']') {
        return Err(data_error(format!("{} must have at least 1 dimension", kind.name())));
    }
    let mut out = Vec::new();
    loop {
        if out.len() == MAX_DIM {
            return Err(sql_err("54000", format!("{} cannot have more than {MAX_DIM} dimensions", kind.name())));
        }
        i = skip_space(s, i);
        let Some(n) = scan_float(text, i) else { return Err(syntax(kind, text, None)) };
        let number = text[i..n.end].trim_start_matches(|c: char| c.is_ascii_whitespace());
        if n.value.is_infinite() && !n.literal_inf {
            return Err(out_of_range(kind, number));
        }
        let x = match kind {
            Kind::HalfVec => {
                let h = f32_to_half(n.value);
                if half_is_inf(h) && n.value.is_finite() {
                    return Err(out_of_range(kind, number));
                }
                half_to_f32(h)
            }
            _ => n.value,
        };
        check_element(kind, x)?;
        out.push(x);
        i = skip_space(s, n.end);
        match s.get(i) {
            Some(b',') => i += 1,
            Some(b']') => {
                i += 1;
                break;
            }
            _ => return Err(syntax(kind, text, None)),
        }
    }
    if skip_space(s, i) != s.len() {
        return Err(syntax(kind, text, Some("Junk after closing right brace.")));
    }
    check_expected(expected, out.len())?;
    Ok(out)
}

/// Tekst liczby `f32` jak w PostgreSQL (najkrótszy).
fn push_float(out: &mut String, x: f32) {
    out.push_str(&super::types::real_to_text(x));
}

// ---------------------------------------------------------------- vector

/// `vector`: 1 to 16,000 finite `f32` elements.
#[derive(Clone, PartialEq)]
pub struct Vector(Arc<[f32]>);

impl Vector {
    /// Constructs a vector from validated dimensions and finite elements.
    pub fn new(values: Vec<f32>) -> Result<Vector> {
        check_dim(Kind::Vector, values.len())?;
        values.iter().try_for_each(|x| check_element(Kind::Vector, *x))?;
        Ok(Vector(values.into()))
    }

    pub fn parse(text: &str, expected: Option<u32>) -> Result<Vector> {
        Ok(Vector(parse_dense(text, Kind::Vector, expected)?.into()))
    }

    pub fn values(&self) -> &[f32] {
        &self.0
    }

    pub fn dim(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, self.0.len() as u64);
        self.0.iter().for_each(|x| out.extend(x.to_le_bytes()));
    }

    pub(crate) fn decode(r: &mut Reader<'_>) -> Option<Vector> {
        let dim = r.len().ok()?;
        if !(1..=MAX_DIM).contains(&dim) {
            return None;
        }
        let bytes = r.bytes(dim * 4).ok()?;
        let v: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        v.iter().all(|x| x.is_finite()).then(|| Vector(v.into()))
    }

    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        for x in self.0.iter() {
            out.push(1);
            out.extend(f32_key(*x));
        }
        out.push(0);
    }
}

impl fmt::Display for Vector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&dense_text(self.0.iter().copied()))
    }
}

impl fmt::Debug for Vector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::str::FromStr for Vector {
    type Err = Error;
    fn from_str(s: &str) -> Result<Vector> {
        Vector::parse(s, None)
    }
}

fn dense_text(values: impl Iterator<Item = f32>) -> String {
    let mut s = String::from("[");
    for (i, x) in values.enumerate() {
        if i > 0 {
            s.push(',');
        }
        push_float(&mut s, x);
    }
    s.push(']');
    s
}

/// Klucz liczby `f32` zachowujący kolejność (`-0` = `0`).
fn f32_key(x: f32) -> [u8; 4] {
    let bits = if x == 0.0 { 0 } else { x.to_bits() };
    (if bits & 0x8000_0000 != 0 { !bits } else { bits | 0x8000_0000 }).to_be_bytes()
}

fn half_key(h: u16) -> [u8; 2] {
    let h = if half_is_zero(h) { 0 } else { h };
    (if h & 0x8000 != 0 { !h } else { h | 0x8000 }).to_be_bytes()
}

/// Porównanie elementów, potem wymiarów (jak `vector_cmp`).
fn compare_dense(a: impl Iterator<Item = f32>, b: impl Iterator<Item = f32>, la: usize, lb: usize) -> Ordering {
    for (x, y) in a.zip(b) {
        match x.partial_cmp(&y) {
            Some(Ordering::Equal) | None => {}
            Some(o) => return o,
        }
    }
    la.cmp(&lb)
}

impl Vector {
    pub(crate) fn compare(&self, other: &Vector) -> Ordering {
        compare_dense(self.0.iter().copied(), other.0.iter().copied(), self.dim(), other.dim())
    }
}

// ---------------------------------------------------------------- halfvec

/// `halfvec`: od 1 do 16 000 liczb `f16`.
#[derive(Clone, PartialEq)]
pub struct HalfVec(Arc<[u16]>);

impl HalfVec {
    pub fn parse(text: &str, expected: Option<u32>) -> Result<HalfVec> {
        let v = parse_dense(text, Kind::HalfVec, expected)?;
        Ok(HalfVec(v.into_iter().map(f32_to_half).collect()))
    }

    /// Constructs a half-precision vector from `f32` values, returning an out-of-range error if any overflows `f16`.
    pub fn from_f32(values: &[f32]) -> Result<HalfVec> {
        check_dim(Kind::HalfVec, values.len())?;
        let mut out = Vec::with_capacity(values.len());
        for &x in values {
            let h = f32_to_half(x);
            if half_is_inf(h) && x.is_finite() {
                return Err(out_of_range(Kind::HalfVec, &super::types::real_to_text(x)));
            }
            check_element(Kind::HalfVec, half_to_f32(h))?;
            out.push(h);
        }
        Ok(HalfVec(out.into()))
    }

    pub(crate) fn from_halves(values: Vec<u16>) -> HalfVec {
        HalfVec(values.into())
    }

    pub fn halves(&self) -> &[u16] {
        &self.0
    }

    pub fn to_f32(&self) -> Vec<f32> {
        self.0.iter().map(|h| half_to_f32(*h)).collect()
    }

    pub fn dim(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, self.0.len() as u64);
        self.0.iter().for_each(|x| out.extend(x.to_le_bytes()));
    }

    pub(crate) fn decode(r: &mut Reader<'_>) -> Option<HalfVec> {
        let dim = r.len().ok()?;
        if !(1..=MAX_DIM).contains(&dim) {
            return None;
        }
        let bytes = r.bytes(dim * 2).ok()?;
        let v: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        v.iter().all(|h| h & 0x7C00 != 0x7C00).then(|| HalfVec(v.into()))
    }

    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        for h in self.0.iter() {
            out.push(1);
            out.extend(half_key(*h));
        }
        out.push(0);
    }

    pub(crate) fn compare(&self, other: &HalfVec) -> Ordering {
        let f = |h: &u16| half_to_f32(*h);
        compare_dense(self.0.iter().map(f), other.0.iter().map(f), self.dim(), other.dim())
    }
}

impl fmt::Display for HalfVec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&dense_text(self.0.iter().map(|h| half_to_f32(*h))))
    }
}

impl fmt::Debug for HalfVec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::str::FromStr for HalfVec {
    type Err = Error;
    fn from_str(s: &str) -> Result<HalfVec> {
        HalfVec::parse(s, None)
    }
}

// ---------------------------------------------------------------- sparsevec

#[derive(Clone, PartialEq)]
struct Sparse {
    dim: u32,
    /// Numery od 0, rosnąco, bez powtórzeń.
    indices: Vec<u32>,
    /// Wartości ≠ 0.
    values: Vec<f32>,
}

/// `sparsevec`: dimension up to 1 billion with at most 16,000 non-zero elements. Formatted as `{1:1.5,3:2}/5` (1-based indices).
#[derive(Clone, PartialEq)]
pub struct SparseVec(Arc<Sparse>);

/// `strtol` dla numeru i wymiaru: liczba całkowita z odstępami i znakiem, obcięta do zakresu `i32`.
fn scan_int(s: &[u8], start: usize) -> Option<(i64, usize)> {
    let mut i = skip_space(s, start);
    let negative = s.get(i) == Some(&b'-');
    if matches!(s.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let digits = i;
    let mut n: i64 = 0;
    while let Some(b) = s.get(i).filter(|b| b.is_ascii_digit()) {
        n = n.saturating_mul(10).saturating_add(i64::from(b - b'0'));
        i += 1;
    }
    if i == digits {
        return None;
    }
    let n = if negative { -n } else { n };
    Some((n.clamp(i64::from(i32::MIN), i64::from(i32::MAX)), i))
}

impl SparseVec {
    pub fn parse(text: &str, expected: Option<u32>) -> Result<SparseVec> {
        let kind = Kind::SparseVec;
        let s = text.as_bytes();
        let mut i = skip_space(s, 0);
        if s.get(i) != Some(&b'{') {
            return Err(syntax(kind, text, Some("Vector contents must start with \"{\".")));
        }
        i = skip_space(s, i + 1);
        let mut entries: Vec<(i64, f32)> = Vec::new();
        if s.get(i) == Some(&b'}') {
            i += 1;
        } else {
            loop {
                if entries.len() >= SPARSE_MAX_NNZ {
                    let msg = format!("sparsevec cannot have more than {SPARSE_MAX_NNZ} non-zero elements");
                    return Err(sql_err("54000", msg));
                }
                let Some((index, end)) = scan_int(s, i) else { return Err(syntax(kind, text, None)) };
                i = skip_space(s, end);
                if s.get(i) != Some(&b':') {
                    return Err(syntax(kind, text, None));
                }
                i = skip_space(s, i + 1);
                let Some(n) = scan_float(text, i) else { return Err(syntax(kind, text, None)) };
                let number = &text[i..n.end];
                if (n.value.is_infinite() && !n.literal_inf) || (n.value == 0.0 && n.nonzero) {
                    return Err(out_of_range(kind, number));
                }
                check_element(kind, n.value)?;
                if n.value != 0.0 {
                    entries.push((index - 1, n.value));
                }
                i = skip_space(s, n.end);
                match s.get(i) {
                    Some(b',') => i += 1,
                    Some(b'}') => {
                        i += 1;
                        break;
                    }
                    _ => return Err(syntax(kind, text, None)),
                }
            }
        }
        i = skip_space(s, i);
        if s.get(i) != Some(&b'/') {
            return Err(syntax(kind, text, Some("Unexpected end of input.")));
        }
        let Some((dim, end)) = scan_int(s, i + 1) else { return Err(syntax(kind, text, None)) };
        if skip_space(s, end) != s.len() {
            return Err(syntax(kind, text, Some("Junk after closing.")));
        }
        if dim < 1 {
            return Err(data_error("sparsevec must have at least 1 dimension".into()));
        }
        check_dim(kind, dim as usize)?;
        check_expected(expected, dim as usize)?;
        entries.sort_by_key(|e| e.0);
        for (k, e) in entries.iter().enumerate() {
            if e.0 < 0 || e.0 >= dim {
                return Err(data_error("sparsevec index out of bounds".into()));
            }
            if k > 0 && entries[k - 1].0 == e.0 {
                return Err(data_error("sparsevec indices must not contain duplicates".into()));
            }
        }
        Ok(SparseVec(Arc::new(Sparse {
            dim: dim as u32,
            indices: entries.iter().map(|e| e.0 as u32).collect(),
            values: entries.iter().map(|e| e.1).collect(),
        })))
    }

    /// Constructs a sparse vector from dense `f32` values (omitting zeros).
    pub fn from_dense(values: &[f32]) -> Result<SparseVec> {
        check_dim(Kind::SparseVec, values.len())?;
        let (mut indices, mut out) = (Vec::new(), Vec::new());
        for (i, &x) in values.iter().enumerate() {
            check_element(Kind::SparseVec, x)?;
            if x != 0.0 {
                indices.push(i as u32);
                out.push(x);
            }
        }
        if out.len() > SPARSE_MAX_NNZ {
            return Err(sql_err("54000", format!("sparsevec cannot have more than {SPARSE_MAX_NNZ} non-zero elements")));
        }
        Ok(SparseVec(Arc::new(Sparse { dim: values.len() as u32, indices, values: out })))
    }

    /// Z gotowych części (numery rosnąco, wartości ≠ 0).
    pub(crate) fn from_parts(dim: u32, indices: Vec<u32>, values: Vec<f32>) -> SparseVec {
        SparseVec(Arc::new(Sparse { dim, indices, values }))
    }

    pub fn dim(&self) -> usize {
        self.0.dim as usize
    }

    pub fn indices(&self) -> &[u32] {
        &self.0.indices
    }

    pub fn values(&self) -> &[f32] {
        &self.0.values
    }

    pub fn to_dense(&self) -> Vec<f32> {
        let mut v = vec![0.0; self.dim()];
        for (i, x) in self.0.indices.iter().zip(&self.0.values) {
            v[*i as usize] = *x;
        }
        v
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, u64::from(self.0.dim));
        put_varint(out, self.0.indices.len() as u64);
        self.0.indices.iter().for_each(|i| out.extend(i.to_le_bytes()));
        self.0.values.iter().for_each(|x| out.extend(x.to_le_bytes()));
    }

    pub(crate) fn decode(r: &mut Reader<'_>) -> Option<SparseVec> {
        let dim = r.len().ok()?;
        let nnz = r.len().ok()?;
        if !(1..=SPARSE_MAX_DIM).contains(&dim) || nnz > SPARSE_MAX_NNZ.min(dim) {
            return None;
        }
        let indices: Vec<u32> = r.bytes(nnz * 4).ok()?.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
        let values: Vec<f32> = r.bytes(nnz * 4).ok()?.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        let ascending = indices.windows(2).all(|w| w[0] < w[1]) && indices.last().is_none_or(|i| (*i as usize) < dim);
        let valid = values.iter().all(|x| x.is_finite() && *x != 0.0);
        (ascending && valid).then(|| SparseVec(Arc::new(Sparse { dim: dim as u32, indices, values })))
    }

    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        for (i, x) in self.0.indices.iter().zip(&self.0.values) {
            if *x < 0.0 {
                out.push(1);
                out.extend(i.to_be_bytes());
            } else {
                out.push(3);
                out.extend((!i).to_be_bytes());
            }
            out.extend(f32_key(*x));
        }
        out.push(1);
        out.extend(self.0.dim.to_be_bytes());
        out.extend([0; 4]);
    }

    /// Kolejność jak gęstych wektorów z zerami, potem wymiar (jak `sparsevec_cmp`).
    pub(crate) fn compare(&self, other: &SparseVec) -> Ordering {
        let (a, b) = (&*self.0, &*other.0);
        let n = a.indices.len().min(b.indices.len());
        for k in 0..n {
            let (ia, ib) = (a.indices[k], b.indices[k]);
            if ia < ib {
                return if a.values[k] < 0.0 { Ordering::Less } else { Ordering::Greater };
            }
            if ia > ib {
                return if b.values[k] < 0.0 { Ordering::Greater } else { Ordering::Less };
            }
            match a.values[k].partial_cmp(&b.values[k]) {
                Some(Ordering::Equal) | None => {}
                Some(o) => return o,
            }
        }
        if a.indices.len() < b.indices.len() && b.indices[n] < a.dim {
            return if b.values[n] < 0.0 { Ordering::Greater } else { Ordering::Less };
        }
        if a.indices.len() > b.indices.len() && a.indices[n] < b.dim {
            return if a.values[n] < 0.0 { Ordering::Less } else { Ordering::Greater };
        }
        a.dim.cmp(&b.dim)
    }
}

impl fmt::Display for SparseVec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = String::from("{");
        for (k, (i, x)) in self.0.indices.iter().zip(&self.0.values).enumerate() {
            if k > 0 {
                s.push(',');
            }
            s.push_str(&(i + 1).to_string());
            s.push(':');
            push_float(&mut s, *x);
        }
        s.push_str("}/");
        s.push_str(&self.0.dim.to_string());
        f.write_str(&s)
    }
}

impl std::str::FromStr for SparseVec {
    type Err = Error;
    fn from_str(s: &str) -> Result<SparseVec> {
        SparseVec::parse(s, None)
    }
}

impl fmt::Debug for SparseVec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

// ---------------------------------------------------------------- odległości

/// Odległości i normy na liczbach `f32` (wymiary już sprawdzone).
pub(crate) mod dense {
    pub fn l2_squared(a: &[f32], b: &[f32]) -> f32 {
        let mut d = 0.0f32;
        for (x, y) in a.iter().zip(b) {
            let diff = x - y;
            d += diff * diff;
        }
        d
    }

    pub fn inner(a: &[f32], b: &[f32]) -> f32 {
        let mut d = 0.0f32;
        for (x, y) in a.iter().zip(b) {
            d += x * y;
        }
        d
    }

    pub fn l1(a: &[f32], b: &[f32]) -> f32 {
        let mut d = 0.0f32;
        for (x, y) in a.iter().zip(b) {
            d += (x - y).abs();
        }
        d
    }

    /// Podobieństwo cosinusowe; wektor zerowy → NaN (0/0), jak w pgvector.
    pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
        let (mut s, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
        for (x, y) in a.iter().zip(b) {
            s += x * y;
            na += x * x;
            nb += y * y;
        }
        f64::from(s) / (f64::from(na) * f64::from(nb)).sqrt()
    }

    /// Norma liczona w `f64`.
    pub fn norm(a: &[f32]) -> f64 {
        a.iter().map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>().sqrt()
    }
}

/// `1 - podobieństwo` z podobieństwem przyciętym do [-1, 1] (NaN zostaje).
pub(crate) fn cosine_distance(similarity: f64) -> f64 {
    1.0 - similarity.clamp(-1.0, 1.0)
}

/// Odległości wektorów rzadkich: scalanie po numerach, suma w `f32` w kolejności numerów.
pub(crate) mod sparse {
    use super::SparseVec;

    /// Woła `pair` dla wspólnych numerów, `only_a`/`only_b` dla pozostałych – w kolejności numerów.
    fn merge(a: &SparseVec, b: &SparseVec, mut f: impl FnMut(Option<f32>, Option<f32>)) {
        let (ai, av, bi, bv) = (a.indices(), a.values(), b.indices(), b.values());
        let (mut i, mut j) = (0, 0);
        while i < ai.len() || j < bi.len() {
            match (ai.get(i), bi.get(j)) {
                (Some(x), Some(y)) if x == y => {
                    f(Some(av[i]), Some(bv[j]));
                    i += 1;
                    j += 1;
                }
                (Some(x), Some(y)) if x > y => {
                    f(None, Some(bv[j]));
                    j += 1;
                }
                (Some(_), _) => {
                    f(Some(av[i]), None);
                    i += 1;
                }
                (None, _) => {
                    f(None, Some(bv[j]));
                    j += 1;
                }
            }
        }
    }

    pub fn l2_squared(a: &SparseVec, b: &SparseVec) -> f32 {
        let mut d = 0.0f32;
        merge(a, b, |x, y| {
            let diff = x.unwrap_or(0.0) - y.unwrap_or(0.0);
            d += match (x, y) {
                (Some(_), Some(_)) => diff * diff,
                (Some(x), None) => x * x,
                (None, Some(y)) => y * y,
                (None, None) => 0.0,
            };
        });
        d
    }

    pub fn inner(a: &SparseVec, b: &SparseVec) -> f32 {
        let mut d = 0.0f32;
        merge(a, b, |x, y| {
            if let (Some(x), Some(y)) = (x, y) {
                d += x * y;
            }
        });
        d
    }

    pub fn l1(a: &SparseVec, b: &SparseVec) -> f32 {
        let mut d = 0.0f32;
        merge(a, b, |x, y| {
            d += match (x, y) {
                (Some(x), Some(y)) => (x - y).abs(),
                (Some(x), None) => x.abs(),
                (None, Some(y)) => y.abs(),
                (None, None) => 0.0,
            };
        });
        d
    }

    pub fn cosine_similarity(a: &SparseVec, b: &SparseVec) -> f64 {
        let s = inner(a, b);
        let norm = |v: &SparseVec| v.values().iter().fold(0.0f32, |n, x| n + x * x);
        f64::from(s) / (f64::from(norm(a)) * f64::from(norm(b))).sqrt()
    }

    pub fn norm(a: &SparseVec) -> f64 {
        a.values().iter().map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>().sqrt()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_floats_like_strtof() {
        let f = |t: &str| scan_float(t, 0).map(|s| (s.value, s.end));
        assert_eq!(f("0x10"), Some((16.0, 4)));
        assert_eq!(f("-0X1.8p1"), Some((-3.0, 8)));
        assert_eq!(f("0x.8"), Some((0.5, 4)));
        assert_eq!(f("0x1p-149"), Some((f32::from_bits(1), 8)));
        assert_eq!(f("0x1p-150").map(|v| v.0), Some(0.0)); // dokładnie połowa najmniejszej: remis do parzystej
        assert_eq!(f("0x1.8p-149").map(|v| v.0), Some(f32::from_bits(2)));
        assert_eq!(f("0x1.000001p0").map(|v| v.0), Some(1.0));
        assert_eq!(f("0x1.000003p0").map(|v| v.0), Some(1.0 + 2f32.powi(-22)));
        assert_eq!(f("0x1.0000010000000000000001p0").map(|v| v.0), Some(1.0 + 2f32.powi(-23))); // ponad połowę (bity za 64)
        assert_eq!(f("0x1.fffffffp127").map(|v| v.0), Some(f32::INFINITY));
        assert_eq!(f("0x1p128").map(|v| v.0), Some(f32::INFINITY));
        assert_eq!(f("0xg"), Some((0.0, 1))); // samo „0”, jak strtof
    }

    fn code(r: Result<impl std::fmt::Debug>) -> String {
        match r {
            Err(Error::Sql(e)) => format!("{} {}", e.code, e.message),
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn text_like_pgvector() {
        for (input, out) in [
            ("[1,2,3]", "[1,2,3]"),
            (" [ 1 , -2.5 ,3e2 ] ", "[1,-2.5,300]"),
            ("[0.1]", "[0.1]"),
            ("[1e-50]", "[0]"),
            ("[-0]", "[-0]"),
            ("[1234567]", "[1.234567e+06]"),
            ("[+.5,5.]", "[0.5,5]"),
        ] {
            assert_eq!(Vector::parse(input, None).unwrap().to_string(), out, "{input}");
        }
        for (input, err) in [
            ("[]", "22000 vector must have at least 1 dimension"),
            ("[ ]", "22000 vector must have at least 1 dimension"),
            ("1,2", "22P02 invalid input syntax for type vector: \"1,2\""),
            ("[1,]", "22P02 invalid input syntax for type vector: \"[1,]\""),
            ("[1 2]", "22P02 invalid input syntax for type vector: \"[1 2]\""),
            ("[1]x", "22P02 invalid input syntax for type vector: \"[1]x\""),
            ("[nan]", "22000 NaN not allowed in vector"),
            ("[-inf]", "22000 infinite value not allowed in vector"),
            ("[1e39]", "22003 \"1e39\" is out of range for type vector"),
        ] {
            assert_eq!(code(Vector::parse(input, None)), err, "{input}");
        }
        assert_eq!(code(Vector::parse("[1,2]", Some(3))), "22000 expected 3 dimensions, not 2");
        let big = format!("[{}]", vec!["1"; 16001].join(","));
        assert_eq!(code(Vector::parse(&big, None)), "54000 vector cannot have more than 16000 dimensions");
    }

    #[test]
    fn halves_round_to_nearest_even() {
        for x in [0.0f32, 1.0, -2.5, 0.1, 65504.0, 6.1035156e-5, 5.9604645e-8, 1e-8, 3.0e-8, 65519.0] {
            let h = f32_to_half(x);
            let back = half_to_f32(h);
            // porównanie z dokładnym zaokrągleniem przez f64
            let candidates: Vec<f32> = (0..=0x7BFFu16).map(half_to_f32).collect();
            let best = candidates.iter().copied().min_by(|a, b| {
                let (da, db) = ((f64::from(*a) - f64::from(x.abs())).abs(), (f64::from(*b) - f64::from(x.abs())).abs());
                da.total_cmp(&db)
            });
            assert_eq!(back.abs(), best.unwrap(), "{x}");
        }
        assert_eq!(f32_to_half(65520.0), 0x7C00);
        assert_eq!(code(HalfVec::parse("[65520]", None)), "22003 \"65520\" is out of range for type halfvec");
        assert_eq!(HalfVec::parse("[0.1,65504]", None).unwrap().to_string(), "[0.099975586,65504]");
    }

    #[test]
    fn sparse_text_and_order() {
        let s = SparseVec::parse("{3:2, 1:1.5,4:0}/5", None).unwrap();
        assert_eq!(s.to_string(), "{1:1.5,3:2}/5");
        assert_eq!(SparseVec::parse("{}/3", None).unwrap().to_string(), "{}/3");
        for (input, err) in [
            ("{1:1,1:2}/3", "22000 sparsevec indices must not contain duplicates"),
            ("{0:1}/3", "22000 sparsevec index out of bounds"),
            ("{4:1}/3", "22000 sparsevec index out of bounds"),
            ("{1:1}/0", "22000 sparsevec must have at least 1 dimension"),
            ("{1:1}", "22P02 invalid input syntax for type sparsevec: \"{1:1}\""),
            ("[1]/2", "22P02 invalid input syntax for type sparsevec: \"[1]/2\""),
            ("{1:1e-50}/2", "22003 \"1e-50\" is out of range for type sparsevec"),
        ] {
            assert_eq!(code(SparseVec::parse(input, None)), err, "{input}");
        }
        // kolejność jak gęstych wektorów, klucz zgodny z porównaniem
        let list = ["{}/3", "{1:-1}/3", "{2:-1}/3", "{3:1}/3", "{2:1}/3", "{1:1}/3", "{1:1}/2", "{}/2", "{2:-5}/4", "{3:-1}/4", "{}/4"];
        let vs: Vec<SparseVec> = list.iter().map(|s| SparseVec::parse(s, None).unwrap()).collect();
        for a in &vs {
            for b in &vs {
                let (da, db) = (a.to_dense(), b.to_dense());
                let want = compare_dense(da.iter().copied(), db.iter().copied(), da.len(), db.len());
                assert_eq!(a.compare(b), want, "{a} {b}");
                let (mut ka, mut kb) = (Vec::new(), Vec::new());
                a.push_key(&mut ka);
                b.push_key(&mut kb);
                assert_eq!(ka.cmp(&kb), want, "key {a} {b}");
            }
        }
    }

    #[test]
    fn distances() {
        let a = [1.0f32, 2.0, 3.0];
        let b = [4.0f32, 6.0, 3.0];
        assert_eq!(dense::l2_squared(&a, &b).sqrt(), 5.0);
        assert_eq!(dense::inner(&a, &b), 25.0);
        assert_eq!(dense::l1(&a, &b), 7.0);
        assert!(dense::cosine_similarity(&[0.0, 0.0], &a[..2]).is_nan());
        let (sa, sb) = (SparseVec::from_dense(&a).unwrap(), SparseVec::from_dense(&b).unwrap());
        assert_eq!(sparse::l2_squared(&sa, &sb), 25.0);
        assert_eq!(sparse::inner(&sa, &sb), 25.0);
        assert_eq!(sparse::l1(&sa, &sb), 7.0);
    }
}
