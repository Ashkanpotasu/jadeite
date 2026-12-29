//! `NUMERIC`: dokładne liczby dziesiętne dowolnej długości (odpowiednik `BigDecimal` z Javy).
//!
//! Wartość = ±współczynnik / 10^skala, np. `12.50` to współczynnik 1250 i skala 2.
//! Współczynnik to duża liczba całkowita w systemie o podstawie 10^9 (najmniej znacząca
//! „cyfra” pierwsza). Skale wyników działań są takie jak w PostgreSQL.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

mod math;

use super::codec::{Reader, put_varint};
use crate::error::{Error, Result, sql_err};

const BASE: u64 = 1_000_000_000;
const BASE_DIGITS: usize = 9;
/// Limity PostgreSQL: cyfry przed przecinkiem i po nim.
const MAX_INT_DIGITS: i64 = 131_072;
const MAX_SCALE: usize = 16_383;

/// Exact arbitrary-precision decimal number. Equality is numeric (`1.0 == 1.00`).
#[derive(Debug, Clone, Default)]
pub struct Numeric {
    neg: bool,
    /// Bez zer na końcu wektora; pusty = zero.
    coef: Box<[u32]>,
    /// `u32` i `Box` zamiast `Vec`: całość ma 24 bajty, jak `String`, więc `Value` nie rośnie. Wartości specjalne: [`NAN`], [`INFINITE`].
    scale: u32,
}

/// `scale` wartości `NaN` i nieskończoności (0.14.0). Współczynnik jest wtedy pusty, a znak nieskończoności mówi `neg`.
const NAN: u32 = u32::MAX;
const INFINITE: u32 = u32::MAX - 1;
/// Skala w zapisie wiersza, od której zaczynają się wartości specjalne (format 30): `-Infinity`, `Infinity`, `NaN`.
const STORED_SPECIAL: u64 = 1 << 20;

fn overflow() -> Error {
    sql_err("22003", "value overflows numeric format")
}

// ---------------------------------------------------------------- duże liczby całkowite

fn trim(v: &mut Vec<u32>) {
    while v.last() == Some(&0) {
        v.pop();
    }
}

fn cmp_abs(a: &[u32], b: &[u32]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

fn add_abs(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len().max(b.len()) + 1);
    let mut carry = 0;
    for i in 0..a.len().max(b.len()) {
        let s = carry + u64::from(*a.get(i).unwrap_or(&0)) + u64::from(*b.get(i).unwrap_or(&0));
        out.push((s % BASE) as u32);
        carry = s / BASE;
    }
    out.push(carry as u32);
    trim(&mut out);
    out
}

/// `a - b` dla `a >= b`.
fn sub_abs(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0;
    for (i, &x) in a.iter().enumerate() {
        let y = u64::from(*b.get(i).unwrap_or(&0)) + borrow;
        let x = u64::from(x);
        borrow = u64::from(x < y);
        out.push((x + borrow * BASE - y) as u32);
    }
    trim(&mut out);
    out
}

fn mul_abs(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = vec![0u32; a.len() + b.len() + 1];
    for (i, &x) in a.iter().enumerate() {
        let mut carry = 0;
        for (j, &y) in b.iter().enumerate() {
            let t = u64::from(x) * u64::from(y) + u64::from(out[i + j]) + carry;
            out[i + j] = (t % BASE) as u32;
            carry = t / BASE;
        }
        out[i + b.len()] = carry as u32;
    }
    trim(&mut out);
    out
}

fn mul_small(a: &[u32], m: u64) -> Vec<u32> {
    mul_abs(a, &[m as u32])
}

fn mul_pow10(a: &[u32], n: usize) -> Vec<u32> {
    if a.is_empty() || n == 0 {
        return a.to_vec();
    }
    let mut out = vec![0; n / BASE_DIGITS];
    out.extend(mul_small(a, 10u64.pow((n % BASE_DIGITS) as u32)));
    out
}

fn div_small(a: &[u32], d: u64) -> (Vec<u32>, u64) {
    let mut out = vec![0; a.len()];
    let mut rem = 0;
    for i in (0..a.len()).rev() {
        let t = rem * BASE + u64::from(a[i]);
        out[i] = (t / d) as u32;
        rem = t % d;
    }
    trim(&mut out);
    (out, rem)
}

/// Dzielenie pisemne (algorytm D Knutha): iloraz i reszta.
fn div_rem(a: &[u32], b: &[u32]) -> (Vec<u32>, Vec<u32>) {
    if cmp_abs(a, b).is_lt() {
        return (Vec::new(), a.to_vec());
    }
    if b.len() == 1 {
        let (q, r) = div_small(a, b[0].into());
        return (q, if r == 0 { Vec::new() } else { vec![r as u32] });
    }
    let n = b.len();
    // Normalizacja: po pomnożeniu pierwsza cyfra dzielnika jest duża, więc zgadywanie jest celne.
    let d = BASE / (u64::from(b[n - 1]) + 1);
    let mut u = mul_small(a, d);
    u.resize(a.len() + 1, 0);
    let v = mul_small(b, d);
    let (v1, v2) = (u64::from(v[n - 1]), u64::from(v[n - 2]));
    let mut q = vec![0; a.len() - n + 1];
    for j in (0..q.len()).rev() {
        let top = u64::from(u[j + n]) * BASE + u64::from(u[j + n - 1]);
        let (mut guess, mut rest) = (top / v1, top % v1);
        while guess >= BASE || guess * v2 > rest * BASE + u64::from(u[j + n - 2]) {
            guess -= 1;
            rest += v1;
            if rest >= BASE {
                break;
            }
        }
        let mut borrow = 0i64;
        let mut carry = 0;
        for i in 0..=n {
            let p = guess * u64::from(*v.get(i).unwrap_or(&0)) + carry;
            carry = p / BASE;
            let t = i64::from(u[i + j]) - (p % BASE) as i64 - borrow;
            borrow = i64::from(t < 0);
            u[i + j] = (t + borrow * BASE as i64) as u32;
        }
        if borrow > 0 {
            guess -= 1; // zgadliśmy o 1 za dużo: oddajemy jeden dzielnik
            let mut carry = 0;
            for i in 0..=n {
                let t = u64::from(u[i + j]) + u64::from(*v.get(i).unwrap_or(&0)) + carry;
                u[i + j] = (t % BASE) as u32;
                carry = t / BASE;
            }
        }
        q[j] = guess as u32;
    }
    trim(&mut q);
    u.truncate(n);
    (q, div_small(&u, d).0)
}

fn count_digits(a: &[u32]) -> usize {
    a.last().map_or(0, |top| (a.len() - 1) * BASE_DIGITS + top.ilog10() as usize + 1)
}

fn digits_text(a: &[u32]) -> String {
    let mut s = a.last().map_or(String::new(), |d| d.to_string());
    for d in a.iter().rev().skip(1) {
        s.push_str(&format!("{d:09}"));
    }
    s
}

fn from_digits(s: &str) -> Vec<u32> {
    let mut out: Vec<u32> = s.as_bytes().rchunks(BASE_DIGITS).map(|c| c.iter().fold(0, |n, d| n * 10 + u32::from(d - b'0'))).collect();
    trim(&mut out);
    out
}

// ---------------------------------------------------------------- liczby dziesiętne

impl Numeric {
    fn build(neg: bool, coef: Vec<u32>, scale: usize) -> Result<Numeric> {
        let scale = u32::try_from(scale).unwrap_or(u32::MAX);
        let n = Numeric { neg: neg && !coef.is_empty(), coef: coef.into(), scale };
        if n.top_exponent() >= MAX_INT_DIGITS {
            return Err(overflow());
        }
        Ok(n)
    }

    /// Wykładnik pierwszej cyfry znaczącej: 2 dla `123.4`, -3 dla `0.001`.
    fn top_exponent(&self) -> i64 {
        count_digits(&self.coef) as i64 - self.scale() as i64 - 1
    }

    pub fn nan() -> Numeric {
        Numeric { scale: NAN, ..Numeric::default() }
    }

    pub fn infinity(neg: bool) -> Numeric {
        Numeric { neg, scale: INFINITE, ..Numeric::default() }
    }

    pub fn is_nan(&self) -> bool {
        self.scale == NAN
    }

    pub fn is_infinite(&self) -> bool {
        self.scale == INFINITE
    }

    /// Returns `true` for `NaN` or infinity.
    pub fn is_special(&self) -> bool {
        self.scale >= INFINITE
    }

    /// Returns `-1`, `0`, or `1`. `NaN` returns `0`.
    fn signum(&self) -> i32 {
        match self {
            n if n.is_nan() || n.is_zero() => 0,
            n if n.neg => -1,
            _ => 1,
        }
    }

    pub fn is_zero(&self) -> bool {
        self.coef.is_empty() && !self.is_special()
    }

    pub fn is_negative(&self) -> bool {
        self.neg
    }

    /// Returns the number of fractional decimal digits (`0` for `NaN` and infinity).
    pub fn scale(&self) -> usize {
        if self.is_special() { 0 } else { self.scale as usize }
    }

    pub fn to_f64(&self) -> f64 {
        self.to_string().parse().unwrap_or(f64::NAN)
    }

    /// Z `DOUBLE`: 15 cyfr znaczących, jak w PostgreSQL.
    pub(crate) fn from_f64(d: f64) -> Result<Numeric> {
        Numeric::from_float(d, 15)
    }

    /// `real` → `numeric`: jak w PostgreSQL 6 cyfr znaczących (`0.1::real::numeric` = `0.1`).
    pub(crate) fn from_f32(f: f32) -> Result<Numeric> {
        Numeric::from_float(f.into(), 6)
    }

    /// Liczba zmiennoprzecinkowa zaokrąglona do `digits` cyfr znaczących (jak `%.*g` w PostgreSQL).
    fn from_float(d: f64, digits: usize) -> Result<Numeric> {
        if !d.is_finite() {
            return Ok(if d.is_nan() { Numeric::nan() } else { Numeric::infinity(d < 0.0) });
        }
        let text = format!("{d:.*e}", digits - 1);
        let (mantissa, exp) = text.split_once('e').ok_or_else(overflow)?;
        format!("{}e{exp}", mantissa.trim_end_matches('0')).parse()
    }

    pub(crate) fn neg(mut self) -> Numeric {
        self.neg = !self.neg && !self.is_zero() && !self.is_nan();
        self
    }

    pub(crate) fn abs(mut self) -> Numeric {
        self.neg = false;
        self
    }

    fn aligned(&self, scale: usize) -> Vec<u32> {
        mul_pow10(&self.coef, scale - self.scale())
    }

    #[cold]
    fn add_special(&self, o: &Numeric) -> Numeric {
        match (self.is_infinite(), o.is_infinite()) {
            _ if self.is_nan() || o.is_nan() => Numeric::nan(),
            (true, true) if self.neg != o.neg => Numeric::nan(),
            (true, _) => self.clone(),
            _ => o.clone(),
        }
    }

    pub(crate) fn add(&self, o: &Numeric) -> Result<Numeric> {
        if self.is_special() || o.is_special() {
            return Ok(self.add_special(o));
        }
        let scale = self.scale().max(o.scale());
        let (a, b) = (self.aligned(scale), o.aligned(scale));
        if self.neg == o.neg {
            return Numeric::build(self.neg, add_abs(&a, &b), scale);
        }
        match cmp_abs(&a, &b) {
            Ordering::Less => Numeric::build(o.neg, sub_abs(&b, &a), scale),
            _ => Numeric::build(self.neg, sub_abs(&a, &b), scale),
        }
    }

    pub(crate) fn sub(&self, o: &Numeric) -> Result<Numeric> {
        self.add(&o.clone().neg())
    }

    pub(crate) fn mul(&self, o: &Numeric) -> Result<Numeric> {
        if self.is_special() || o.is_special() {
            // także nieskończoność razy zero
            let sign = self.signum() * o.signum();
            return Ok(if sign == 0 { Numeric::nan() } else { Numeric::infinity(sign < 0) });
        }
        let n = Numeric::build(self.neg != o.neg, mul_abs(&self.coef, &o.coef), self.scale() + o.scale())?;
        if n.scale() > MAX_SCALE { n.round(MAX_SCALE) } else { Ok(n) }
    }

    /// Zapis jak w PostgreSQL: grupy po 4 cyfry (bez zer na początku i końcu) i waga pierwszej z nich; `None` = zero.
    pub(crate) fn base_10000(&self) -> Option<(i32, Vec<i16>)> {
        if self.is_zero() {
            return None;
        }
        let text = digits_text(&self.coef);
        // wyrównanie do przecinka: tyle zer z obu stron, żeby grupy zaczynały się przy nim
        let after = self.scale().next_multiple_of(4);
        let text = format!("{text}{:0<1$}", "", after - self.scale());
        let text = format!("{text:0>0$}", text.len().next_multiple_of(4).max(after));
        let mut groups: Vec<i16> = text.as_bytes().chunks(4).map(|g| g.iter().fold(0, |n, b| n * 10 + i16::from(b - b'0'))).collect();
        let mut weight = groups.len() as i32 - (after / 4) as i32 - 1;
        let zeros = groups.iter().take_while(|g| **g == 0).count();
        groups.drain(..zeros);
        weight -= zeros as i32;
        while groups.last() == Some(&0) {
            groups.pop();
        }
        Some((weight, groups))
    }

    /// Skala ilorazu w PostgreSQL: co najmniej 16 cyfr znaczących, liczonych grupami po 4.
    fn div_scale(&self, o: &Numeric) -> usize {
        let group = |n: &Numeric| {
            if n.is_zero() {
                return (0, 0);
            }
            let e = n.top_exponent();
            let want = e.rem_euclid(4) as usize + 1;
            let text = digits_text(&n.coef);
            let first = format!("{text:0<want$}")[..want].parse::<i64>().unwrap_or(0);
            (e.div_euclid(4), first)
        };
        let ((w1, f1), (w2, f2)) = (group(self), group(o));
        let weight = w1 - w2 - i64::from(f1 <= f2);
        ((16 - weight * 4).max(0) as usize).max(self.scale()).max(o.scale()).min(1000)
    }

    /// Dzielenie; `None` przy dzieleniu przez zero.
    pub(crate) fn div(&self, o: &Numeric) -> Option<Result<Numeric>> {
        if self.is_special() || o.is_special() {
            return Some(Ok(match () {
                _ if self.is_nan() || o.is_nan() || (self.is_infinite() && o.is_infinite()) => Numeric::nan(),
                _ if o.is_infinite() => Numeric::default(),
                _ if o.is_zero() => return None,
                _ => Numeric::infinity(self.neg != o.neg),
            }));
        }
        if o.is_zero() {
            return None;
        }
        let scale = self.div_scale(o);
        // (a / 10^sa) / (b / 10^sb) * 10^scale = a * 10^(scale + sb) / (b * 10^sa)
        let a = mul_pow10(&self.coef, scale + o.scale());
        let b = mul_pow10(&o.coef, self.scale());
        Some(Numeric::build(self.neg != o.neg, div_half_up(&a, &b), scale))
    }

    /// Reszta ze znakiem dzielnej; `None` przy dzieleniu przez zero.
    pub(crate) fn rem(&self, o: &Numeric) -> Option<Result<Numeric>> {
        if self.is_special() || o.is_special() {
            return Some(Ok(match () {
                _ if self.is_nan() || o.is_nan() => Numeric::nan(),
                _ if o.is_zero() => return None,
                _ if self.is_infinite() => Numeric::nan(),
                _ => self.clone(),
            }));
        }
        if o.is_zero() {
            return None;
        }
        let scale = self.scale().max(o.scale());
        Some(Numeric::build(self.neg, div_rem(&self.aligned(scale), &o.aligned(scale)).1, scale))
    }

    /// Dokładnie `scale` cyfr po przecinku; połówki zaokrągla od zera (2.5 → 3, -2.5 → -3).
    pub(crate) fn round(&self, scale: usize) -> Result<Numeric> {
        if self.is_special() {
            return Ok(self.clone());
        }
        if scale >= self.scale() {
            return Numeric::build(self.neg, self.aligned(scale), scale);
        }
        Numeric::build(self.neg, div_half_up(&self.coef, &mul_pow10(&[1], self.scale() - scale)), scale)
    }

    /// Zaokrąglenie do `i64`; `None`, gdy się nie mieści.
    pub(crate) fn to_i64(&self) -> Option<i64> {
        self.round(0).ok()?.to_string().parse().ok()
    }

    /// Błąd zamiany `NaN` albo nieskończoności na liczbę całkowitą.
    pub(crate) fn not_an_integer(&self, type_name: &str) -> Option<Error> {
        let what = if self.is_nan() { "NaN" } else { "infinity" };
        self.is_special().then(|| sql_err("0A000", format!("cannot convert {what} to {type_name}")))
    }

    /// Dopasowuje do `NUMERIC(precision, scale)`.
    pub(crate) fn fit(&self, precision: u16, scale: u16) -> Result<Numeric> {
        if self.is_infinite() {
            let mut e = sql_err("22003", "numeric field overflow");
            if let Error::Sql(e) = &mut e {
                e.detail = Some(format!("A field with precision {precision}, scale {scale} cannot hold an infinite value."));
            }
            return Err(e);
        }
        let n = self.round(scale.into())?;
        if count_digits(&n.coef) > precision.into() {
            let max = precision as i32 - scale as i32;
            let mut e = sql_err("22003", "numeric field overflow");
            if let Error::Sql(e) = &mut e {
                let bound = if max == 0 { "1".to_string() } else { format!("10^{max}") };
                e.detail = Some(format!(
                    "A field with precision {precision}, scale {scale} must round to an absolute value less than {bound}."
                ));
            }
            return Err(e);
        }
        Ok(n)
    }

    /// Klucz B+drzewa: znak, wykładnik, cyfry parami (każda para + 1), zero na końcu.
    /// Dla liczb ujemnych wszystko po znaku jest odwrócone. Równe liczby = równe klucze.
    /// Nieskończoność ma największy możliwy wykładnik i żadnych cyfr, a `NaN` (większy od niej) ten sam wykładnik i jedną cyfrę.
    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        if self.is_special() {
            return out.extend_from_slice(match (self.is_nan(), self.neg) {
                (true, _) => &[2, 0xFF, 0xFF, 0xFF, 0xFF, 1, 0],
                (_, true) => &[0, 0, 0, 0, 0, 0xFF],
                _ => &[2, 0xFF, 0xFF, 0xFF, 0xFF, 0],
            });
        }
        if self.is_zero() {
            return out.push(1);
        }
        out.push(if self.neg { 0 } else { 2 });
        let start = out.len();
        out.extend((self.top_exponent() as i32 as u32 ^ 1 << 31).to_be_bytes());
        for pair in digits_text(&self.coef).trim_end_matches('0').as_bytes().chunks(2) {
            out.push((pair[0] - b'0') * 10 + pair.get(1).map_or(0, |d| d - b'0') + 1);
        }
        out.push(0);
        if self.neg {
            out[start..].iter_mut().for_each(|b| *b = !*b);
        }
    }

    /// Zapis w wierszu: [skala * 2 + znak][liczba „cyfr”][cyfry], wszystko jako varint. Wartość specjalna: [2^20 + 0..2][0].
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        if self.is_special() {
            let kind = if self.is_nan() { 2 } else { u64::from(!self.neg) };
            put_varint(out, STORED_SPECIAL + kind);
            return put_varint(out, 0);
        }
        put_varint(out, (self.scale() as u64) << 1 | u64::from(self.neg));
        put_varint(out, self.coef.len() as u64);
        self.coef.iter().for_each(|&d| put_varint(out, d.into()));
    }

    pub(crate) fn decode(r: &mut Reader) -> Result<Numeric> {
        let corrupt = || Error::Corruption("malformed numeric value".into());
        let head = r.varint()?;
        if head >= STORED_SPECIAL {
            return match (head - STORED_SPECIAL, r.varint()?) {
                (sign @ (0 | 1), 0) => Ok(Numeric::infinity(sign == 0)),
                (2, 0) => Ok(Numeric::nan()),
                _ => Err(corrupt()),
            };
        }
        let scale = usize::try_from(head >> 1).ok().filter(|s| *s <= MAX_SCALE).ok_or_else(corrupt)?;
        let mut coef = Vec::new();
        for _ in 0..r.len()? {
            coef.push(u32::try_from(r.varint()?).ok().filter(|d| u64::from(*d) < BASE).ok_or_else(corrupt)?);
        }
        if coef.last() == Some(&0) {
            return Err(corrupt());
        }
        Numeric::build(head & 1 == 1, coef, scale).map_err(|_| corrupt())
    }
}

fn div_half_up(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (q, r) = div_rem(a, b);
    if cmp_abs(&mul_small(&r, 2), b).is_ge() { add_abs(&q, &[1]) } else { q }
}

impl Ord for Numeric {
    /// `NaN` compares equal to itself and greater than all other values, including infinity.
    fn cmp(&self, o: &Numeric) -> Ordering {
        if self.is_special() || o.is_special() {
            let rank = |n: &Numeric| if n.is_nan() { 2 } else if n.is_infinite() { n.signum() } else { 0 };
            return rank(self).cmp(&rank(o));
        }
        let sign = |n: &Numeric| if n.is_zero() { 0 } else if n.neg { -1 } else { 1 };
        let magnitude = || {
            self.top_exponent().cmp(&o.top_exponent()).then_with(|| {
                let scale = self.scale().max(o.scale());
                cmp_abs(&self.aligned(scale), &o.aligned(scale))
            })
        };
        sign(self).cmp(&sign(o)).then_with(|| match sign(self) {
            0 => Ordering::Equal,
            1 => magnitude(),
            _ => magnitude().reverse(),
        })
    }
}

impl PartialOrd for Numeric {
    fn partial_cmp(&self, o: &Numeric) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl PartialEq for Numeric {
    fn eq(&self, o: &Numeric) -> bool {
        self.cmp(o).is_eq()
    }
}

impl Eq for Numeric {}

impl From<i128> for Numeric {
    fn from(n: i128) -> Numeric {
        let mut rest = n.unsigned_abs();
        let mut coef = Vec::new();
        while rest > 0 {
            coef.push((rest % BASE as u128) as u32);
            rest /= BASE as u128;
        }
        Numeric { neg: n < 0, coef: coef.into(), scale: 0 }
    }
}

impl From<i64> for Numeric {
    fn from(n: i64) -> Numeric {
        i128::from(n).into()
    }
}

impl fmt::Display for Numeric {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_special() {
            return f.write_str(if self.is_nan() { "NaN" } else if self.neg { "-Infinity" } else { "Infinity" });
        }
        let width = self.scale() + 1;
        let text = format!("{:0>width$}", digits_text(&self.coef));
        let (int, frac) = text.split_at(text.len() - self.scale());
        let sign = if self.neg { "-" } else { "" };
        if frac.is_empty() { write!(f, "{sign}{int}") } else { write!(f, "{sign}{int}.{frac}") }
    }
}

impl FromStr for Numeric {
    type Err = Error;

    /// `12`, `-1.50`, `.5`, `1e-3`
    fn from_str(s: &str) -> Result<Numeric> {
        let invalid = || sql_err("22P02", format!("invalid input syntax for type numeric: \"{s}\""));
        let body = s.strip_prefix(['+', '-']).unwrap_or(s);
        if s.eq_ignore_ascii_case("nan") {
            return Ok(Numeric::nan());
        }
        if ["inf", "infinity"].iter().any(|w| body.eq_ignore_ascii_case(w)) {
            return Ok(Numeric::infinity(s.starts_with('-')));
        }
        let prefixed = body.starts_with('0') && body[1..].starts_with(['x', 'X', 'o', 'O', 'b', 'B']);
        // po zamianie nie ma już ani przedrostka, ani `_`, więc drugi raz tu nie wejdzie
        if prefixed || body.contains('_') {
            // `0x1F` i `1_000.5`: każda grupa cyfr osobno
            let sign = &s[..s.len() - body.len()];
            let plain = match prefixed {
                true => super::lexer::plain_number(body).ok_or_else(invalid)?,
                false => {
                    let b = body.as_bytes();
                    let digit = |i: Option<usize>| i.and_then(|i| b.get(i)).is_some_and(u8::is_ascii_digit);
                    if !b.iter().enumerate().all(|(i, c)| *c != b'_' || digit(i.checked_sub(1)) && digit(Some(i + 1))) {
                        return Err(invalid());
                    }
                    body.replace('_', "")
                }
            };
            return format!("{sign}{plain}").parse().map_err(|_| invalid());
        }
        let (mantissa, exp) = match body.split_once(['e', 'E']) {
            None => (body, 0),
            Some((m, e)) => {
                let digits = e.strip_prefix(['+', '-']).unwrap_or(e);
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(invalid());
                }
                (m, e.parse::<i64>().map_err(|_| overflow())?)
            }
        };
        let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        if int.len() + frac.len() == 0 || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        if exp.abs() > MAX_INT_DIGITS {
            return Err(overflow()); // zanim zaczniemy dopisywać miliardy zer
        }
        let coef = from_digits(&[int, frac].concat());
        let scale = frac.len() as i64 - exp;
        let neg = s.starts_with('-');
        let n = if scale < 0 {
            Numeric::build(neg, mul_pow10(&coef, -scale as usize), 0)?
        } else {
            Numeric::build(neg, coef, scale as usize)?
        };
        if n.scale() > MAX_SCALE { n.round(MAX_SCALE) } else { Ok(n) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> Numeric {
        s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    /// Wyniki z PostgreSQL 16.
    #[test]
    fn arithmetic_matches_postgres() {
        for (a, op, b, want) in [
            ("1.10", '+', "2.2", "3.30"), ("0.1", '+', "0.2", "0.3"), ("1", '-', "1.00", "0.00"), ("5", '-', "7.5", "-2.5"),
            ("1.5", '*', "-1.5", "-2.25"), ("10", '/', "4", "2.5000000000000000"), ("1", '/', "3", "0.33333333333333333333"),
            ("2", '/', "3", "0.66666666666666666667"), ("100", '/', "3", "33.3333333333333333"), ("-7", '%', "3", "-1"),
            ("5.5", '%', "2", "1.5"), ("10000", '/', "1", "10000.0000000000000000"), ("1", '/', "10000", "0.000100000000000000000000"), ("1", '/', "1", "1.00000000000000000000"),
            ("0", '/', "5", "0.00000000000000000000"),
        ] {
            let (x, y) = (n(a), n(b));
            let r = match op {
                '+' => x.add(&y),
                '-' => x.sub(&y),
                '*' => x.mul(&y),
                '/' => x.div(&y).unwrap(),
                _ => x.rem(&y).unwrap(),
            };
            assert_eq!(r.unwrap().to_string(), want, "{a} {op} {b}");
        }
        for (s, scale, want) in [("2.5", 0, "3"), ("-2.5", 0, "-3"), ("2.449", 1, "2.4"), ("9.99", 1, "10.0"), ("1", 2, "1.00"), ("-0.4", 0, "0")] {
            assert_eq!(n(s).round(scale).unwrap().to_string(), want);
        }
        assert_eq!(n("1e3").to_string(), "1000");
        assert_eq!(n("1.5e-3").to_string(), "0.0015");
        assert_eq!(Numeric::from_f64(0.1 + 0.2).unwrap().to_string(), "0.3");
        assert_eq!(Numeric::from_f64(1e20).unwrap().to_string(), "100000000000000000000");
        assert_eq!(n("999.99").fit(5, 2).unwrap().to_string(), "999.99");
        assert!(n("999.995").fit(5, 2).is_err());
        for bad in ["", ".", "1e", "a", "1.2.3", "--1", "1e999999999", "1e99999999999999999999", "-NaN", "infin"] {
            assert!(bad.parse::<Numeric>().is_err(), "{bad}");
        }
    }

    /// Wyniki z PostgreSQL.
    #[test]
    fn special_values() {
        let all = ["-Infinity", "-1e1000", "-2", "0", "0.5", "1e1000", "Infinity", "NaN"];
        for (i, a) in all.iter().enumerate() {
            for (j, b) in all.iter().enumerate() {
                let (x, y) = (n(a), n(b));
                assert_eq!(x.cmp(&y), i.cmp(&j), "{a} {b}");
                let (mut p, mut q) = (Vec::new(), Vec::new());
                x.push_key(&mut p);
                y.push_key(&mut q);
                assert_eq!(p.cmp(&q), i.cmp(&j), "{a} {b}");
            }
            let mut buf = Vec::new();
            n(a).encode(&mut buf);
            assert_eq!(Numeric::decode(&mut Reader(&buf)).unwrap(), n(a));
        }
        let inf = n("inf");
        for (got, want) in [
            (inf.add(&n("-inf")), "NaN"), (inf.sub(&n("5")), "Infinity"), (n("1").sub(&inf), "-Infinity"), (inf.mul(&n("0")), "NaN"),
            (inf.mul(&n("-2")), "-Infinity"), (inf.div(&n("-2")).unwrap(), "-Infinity"), (n("7").div(&inf).unwrap(), "0"),
            (n("NaN").div(&n("0")).unwrap(), "NaN"), (n("7").rem(&inf).unwrap(), "7"), (inf.rem(&n("7")).unwrap(), "NaN"),
            (inf.sqrt(), "Infinity"), (n("-inf").exp(), "0"), (inf.ln(), "Infinity"), (n("NaN").power(&n("0")), "1"),
            (n("-inf").power(&n("3")), "-Infinity"), (n("0.5").power(&inf), "0"), (n("0.5").power(&n("-inf")), "Infinity"),
        ] {
            assert_eq!(got.unwrap().to_string(), want);
        }
        assert!(inf.div(&n("0")).is_none() && inf.fit(5, 2).is_err() && n("-inf").sqrt().is_err() && n("-inf").ln().is_err());
        for bytes in [vec![0x83, 0x80, 0x40, 0], vec![0x80, 0x80, 0x40, 1]] {
            assert!(Numeric::decode(&mut Reader(&bytes)).is_err());
        }
    }

    /// Losowe liczby: małe porównywane z `i128`, duże przez tożsamość `a = q*b + r`.
    #[test]
    fn random_arithmetic_and_keys() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut seen = Vec::new();
        for _ in 0..20_000 {
            let (a, b) = ((rnd() as i64 >> (rnd() % 60)) as i128, (rnd() as i64 >> (rnd() % 60)) as i128);
            let (x, y) = (Numeric::from(a), Numeric::from(b));
            assert_eq!(x.add(&y).unwrap().to_string(), (a + b).to_string());
            assert_eq!(x.mul(&y).unwrap().to_string(), (a * b).to_string());
            assert_eq!(x.cmp(&y), a.cmp(&b));
            if b != 0 {
                assert_eq!(x.rem(&y).unwrap().unwrap().to_string(), (a % b).to_string());
            }
            // duże liczby, często z cyframi 0 i 999999999 (najtrudniejsze dla dzielenia)
            let big = |len: u64, rnd: &mut dyn FnMut() -> u64| {
                let mut v: Vec<u32> = (0..1 + rnd() % len)
                    .map(|_| match rnd() % 4 {
                        0 => 0,
                        1 => BASE as u32 - 1,
                        _ => (rnd() % BASE) as u32,
                    })
                    .collect();
                trim(&mut v);
                v
            };
            let (p, q) = (big(9, &mut rnd), big(5, &mut rnd));
            if !q.is_empty() {
                let (d, r) = div_rem(&p, &q);
                assert!(cmp_abs(&r, &q).is_lt());
                assert_eq!(add_abs(&mul_abs(&d, &q), &r), p);
            }
            seen.push(Numeric::build(rnd() % 2 == 0, big(3, &mut rnd), (rnd() % 25) as usize).unwrap());
            seen.push(Numeric::build(rnd() % 2 == 0, vec![1 + (rnd() % 120) as u32], (rnd() % 4) as usize).unwrap());
        }
        for w in seen.windows(2) {
            let key = |n: &Numeric| {
                let mut k = Vec::new();
                n.push_key(&mut k);
                k
            };
            assert_eq!(key(&w[0]).cmp(&key(&w[1])), w[0].cmp(&w[1]), "{} vs {}", w[0], w[1]);
            let mut buf = Vec::new();
            w[0].encode(&mut buf);
            assert_eq!(Numeric::decode(&mut Reader(&buf)).unwrap().to_string(), w[0].to_string());
            assert_eq!(n(&w[0].to_string()), w[0]);
        }
    }
}
