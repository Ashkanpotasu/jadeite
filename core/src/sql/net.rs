//! Adresy sieciowe `inet` i `cidr` (0.12.0, 24f): tekst, porównanie, zapis i działania jak w PostgreSQL.
//!
//! Oba typy mają tę samą wartość: adres i długość maski. `cidr` to sieć, więc bity za maską są w nim zawsze zerowe.

use std::cmp::Ordering;
use std::fmt;
use std::net::{IpAddr, Ipv6Addr};

use super::ast::BinOp;
use super::builtin::F;
use super::codec::Reader;
use super::collation::{Collation, Derivation};
use super::expr::{Bound, Ty, Typed, coerce, no_operator};
use super::func::{Call, Scalar};
use super::types::{DataType, Value};
use crate::error::{Error, Result, sql_err};

/// IPv4 or IPv6 address with prefix length (`inet` or `cidr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Inet {
    /// IPv4 zajmuje pierwsze 4 bajty, reszta to zera.
    addr: [u8; 16],
    bits: u8,
    v6: bool,
    cidr: bool,
}

/// `cidr`, w którym za maską jest coś poza zerami.
const DIRTY: &str = "Value has bits set to right of mask.";

impl Inet {
    /// Creates an address with prefix length `bits`, or `None` if `bits` exceeds the address width.
    pub fn new(ip: IpAddr, bits: u8) -> Option<Inet> {
        let (mut addr, v6) = ([0; 16], ip.is_ipv6());
        match ip {
            IpAddr::V4(a) => addr[..4].copy_from_slice(&a.octets()),
            IpAddr::V6(a) => addr = a.octets(),
        }
        let out = Inet { addr, bits, v6, cidr: false };
        (bits <= out.max_bits()).then_some(out)
    }

    /// Returns the IP address without the prefix length.
    pub fn address(&self) -> IpAddr {
        match self.v6 {
            true => IpAddr::V6(Ipv6Addr::from(self.addr)),
            false => IpAddr::from([self.addr[0], self.addr[1], self.addr[2], self.addr[3]]),
        }
    }

    /// Returns the prefix length in bits.
    pub fn prefix_len(&self) -> u8 {
        self.bits
    }

    /// Returns whether this value is a `cidr` network address.
    pub fn is_cidr(&self) -> bool {
        self.cidr
    }

    fn max_bits(&self) -> u8 {
        if self.v6 { 128 } else { 32 }
    }

    fn bytes(&self) -> &[u8] {
        &self.addr[..if self.v6 { 16 } else { 4 }]
    }

    /// Adres jako liczba, wyrównany do najstarszego bitu (IPv4 leży w górnych 32 bitach).
    fn number(&self) -> u128 {
        u128::from_be_bytes(self.addr)
    }

    fn with_number(self, n: u128) -> Inet {
        Inet { addr: n.to_be_bytes(), ..self }
    }

    /// Jedynki na pierwszych `bits` bitach.
    fn mask(bits: u8) -> u128 {
        if bits == 0 { 0 } else { u128::MAX << (128 - u32::from(bits)) }
    }

    /// Wszystkie bity, które ma adres tej rodziny.
    fn width(&self) -> u128 {
        Inet::mask(self.max_bits())
    }

    /// Sieć, w której leży adres.
    pub(crate) fn network(self) -> Inet {
        Inet { cidr: true, ..self.with_number(self.number() & Inet::mask(self.bits)) }
    }

    pub(crate) fn as_inet(self) -> Inet {
        Inet { cidr: false, ..self }
    }

    pub(crate) fn parse(s: &str, cidr: bool) -> Result<Inet> {
        let name = if cidr { "cidr" } else { "inet" };
        let invalid = || sql_err("22P02", format!("invalid input syntax for type {name}: \"{s}\""));
        let mut out = if s.contains(':') { parse_v6(s) } else { parse_v4(s, cidr) }.ok_or_else(invalid)?;
        if cidr {
            if out.network().addr != out.addr {
                return Err(sql_err("22P02", format!("invalid cidr value: \"{s}\"")).with_detail(DIRTY));
            }
            out.cidr = true;
        }
        Ok(out)
    }

    /// Kolejność jak w PostgreSQL: rodzina, wspólna część sieci, długość maski, cały adres.
    pub(crate) fn compare(&self, other: &Inet) -> Ordering {
        let common = Inet::mask(self.bits.min(other.bits));
        (self.v6, self.number() & common)
            .cmp(&(other.v6, other.number() & common))
            .then(self.bits.cmp(&other.bits))
            .then(self.addr.cmp(&other.addr))
    }

    /// Klucz w kolejności [`Inet::compare`]: `[4 albo 6][sieć][długość maski][adres]`.
    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        out.push(if self.v6 { 6 } else { 4 });
        out.extend(self.network().bytes());
        out.push(self.bits);
        out.extend(self.bytes());
    }

    /// Wartość w wierszu: `[4 albo 6][długość maski][adres]`.
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        out.extend([if self.v6 { 6 } else { 4 }, self.bits]);
        out.extend(self.bytes());
    }

    /// `key` = zapis z klucza, inaczej z wiersza.
    pub(crate) fn decode(r: &mut Reader, cidr: bool, key: bool) -> Option<Inet> {
        let v6 = match r.u8().ok()? {
            4 => false,
            6 => true,
            _ => return None,
        };
        let len = if v6 { 16 } else { 4 };
        let network = if key { Some(r.bytes(len).ok()?) } else { None };
        let bits = r.u8().ok()?;
        let mut addr = [0; 16];
        addr[..len].copy_from_slice(r.bytes(len).ok()?);
        let out = Inet { addr, bits, v6, cidr };
        let clean = bits <= out.max_bits() && (!cidr || out.network().addr == addr);
        (clean && network.is_none_or(|n| n == out.network().bytes())).then_some(out)
    }

    fn address_text(&self) -> String {
        if self.v6 { v6_text(&self.addr) } else { self.address().to_string() }
    }

    /// Tekst z maską także wtedy, gdy obejmuje cały adres (rzutowanie na `text`).
    pub(crate) fn full_text(&self) -> String {
        format!("{}/{}", self.address_text(), self.bits)
    }

    /// `abbrev`: `cidr` bez bajtów za maską (`10.1/16`), `inet` jak zwykle.
    fn abbreviated(&self) -> String {
        match (self.cidr, self.v6) {
            (false, _) => self.to_string(),
            (true, false) => {
                let shown = usize::from(self.bits).div_ceil(8).max(1);
                let octets: Vec<String> = self.addr[..shown].iter().map(u8::to_string).collect();
                format!("{}/{}", octets.join("."), self.bits)
            }
            (true, true) => format!("{}/{}", short_v6(&self.addr, self.bits), self.bits),
        }
    }

    /// Czy sieć `other` zawiera ten adres (porównując tylko jej maskę)?
    fn shares(&self, other: &Inet, bits: u8) -> bool {
        self.v6 == other.v6 && (self.number() ^ other.number()) & Inet::mask(bits) == 0
    }

    /// `self << other`; `equal` = `<<=`.
    fn is_inside(&self, other: &Inet, equal: bool) -> bool {
        (self.bits > other.bits || (equal && self.bits == other.bits)) && self.shares(other, other.bits)
    }

    /// Adres przesunięty o `n`.
    fn shift(&self, n: i128) -> Result<Inet> {
        let unit = 128 - u32::from(self.max_bits());
        let value = self.number() >> unit;
        let sum = if n >= 0 { value.checked_add(n as u128) } else { value.checked_sub(n.unsigned_abs()) };
        match sum.filter(|&s| s <= self.width() >> unit) {
            Some(s) => Ok(self.as_inet().with_number(s << unit)),
            None => Err(sql_err("22003", "result is out of range")),
        }
    }

    fn minus(&self, other: &Inet) -> Result<i64> {
        if self.v6 != other.v6 {
            return Err(sql_err("22023", "cannot subtract inet values of different sizes"));
        }
        let unit = 128 - u32::from(self.max_bits());
        let (a, b) = (self.number() >> unit, other.number() >> unit);
        let (size, sign) = if a >= b { (a - b, 1) } else { (b - a, -1) };
        i128::try_from(size).ok().and_then(|d| i64::try_from(d * sign).ok()).ok_or_else(|| sql_err("22003", "result is out of range"))
    }

    fn with_bits(self, bits: i64) -> Result<Inet> {
        let bits = match bits {
            -1 => self.max_bits(),
            b if (0..=i64::from(self.max_bits())).contains(&b) => b as u8,
            b => return Err(sql_err("22023", format!("invalid mask length: {b}"))),
        };
        let out = Inet { bits, ..self };
        Ok(if self.cidr { out.network() } else { out })
    }

    /// Najmniejsza sieć, w której leżą oba adresy.
    fn merge(&self, other: &Inet) -> Result<Inet> {
        if self.v6 != other.v6 {
            return Err(sql_err("22023", "cannot merge addresses from different families"));
        }
        let same = (self.number() ^ other.number()).leading_zeros().min(128) as u8;
        Ok(Inet { bits: same.min(self.bits).min(other.bits), ..*self }.network())
    }
}

impl fmt::Display for Inet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.cidr || self.bits != self.max_bits() { f.write_str(&self.full_text()) } else { f.write_str(&self.address_text()) }
    }
}

/// Same cyfry jako liczba nie większa niż `max`.
fn number(s: &str, max: u32) -> Option<u8> {
    if s.is_empty() {
        return None;
    }
    let digits = s.chars().map(|c| c.to_digit(10));
    digits.into_iter().try_fold(0, |n, d| Some(n * 10 + d?).filter(|&n| n <= max)).map(|n| n as u8)
}

/// IPv4. Końcowe bajty wolno pominąć, gdy jest maska (`10.1/16`), a w `cidr` zawsze: maska wynika wtedy z klasy sieci.
fn parse_v4(s: &str, cidr: bool) -> Option<Inet> {
    let (body, bits) = match s.split_once('/') {
        Some((body, bits)) => (body, Some(number(bits, 32)?)),
        None => (s, None),
    };
    let mut octets = Vec::with_capacity(4);
    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")).filter(|_| cidr) {
        let digits: Vec<u8> = hex.chars().map(|c| c.to_digit(16).map(|d| d as u8)).collect::<Option<_>>()?;
        octets.extend(digits.chunks(2).map(|d| d[0] << 4 | d.get(1).copied().unwrap_or(0)));
    } else {
        // `inet` przyjmuje też kropkę na końcu (`10./8`), tak jak PostgreSQL
        let body = if cidr || bits.is_none() { body } else { body.strip_suffix('.').unwrap_or(body) };
        for part in body.split('.') {
            octets.push(number(part, 255)?);
        }
    }
    if octets.is_empty() || octets.len() > 4 {
        return None;
    }
    let given = octets.len() as u8 * 8;
    let bits = match bits {
        Some(b) if !cidr && b / 8 > octets.len() as u8 => return None,
        Some(b) => b,
        None if !cidr => if given == 32 { 32 } else { return None },
        None => {
            let class = match octets[0] {
                240.. => 32,
                224.. => 8,
                192.. => 24,
                128.. => 16,
                _ => 8,
            };
            match class.max(given) {
                8 if octets[0] == 224 => 4,
                b => b,
            }
        }
    };
    let mut addr = [0; 16];
    addr[..octets.len()].copy_from_slice(&octets);
    Some(Inet { addr, bits, v6: false, cidr: false })
}

fn parse_v6(s: &str) -> Option<Inet> {
    let (body, bits) = match s.split_once('/') {
        // bez zer na początku
        Some((_, bits)) if bits.len() > 1 && bits.starts_with('0') => return None,
        Some((body, bits)) => (body, number(bits, 128)?),
        None => (s, 128),
    };
    Inet::new(IpAddr::V6(body.parse().ok()?), bits)
}

/// IPv6 jak w PostgreSQL: najdłuższy ciąg zer (co najmniej dwa słowa) jako `::`, a IPv4 osadzone w IPv6 z kropkami.
fn v6_text(addr: &[u8; 16]) -> String {
    let words: Vec<u16> = addr.chunks(2).map(|w| u16::from_be_bytes([w[0], w[1]])).collect();
    let mut best = (0, 0);
    let mut i = 0;
    while i < 8 {
        let len = words[i..].iter().take_while(|&&w| w == 0).count();
        if len > best.1.max(1) {
            best = (i, len);
        }
        i += len.max(1);
    }
    let (start, len) = best;
    let mapped = start == 0 && (len == 6 || (len == 5 && words[5] == 0xffff));
    let mut out = String::new();
    let mut i = 0;
    while i < 8 {
        if len > 0 && i == start {
            out.push_str("::");
            i += len;
            continue;
        }
        if i > 0 && !out.ends_with("::") {
            out.push(':');
        }
        if i == 6 && mapped {
            out.push_str(&format!("{}.{}.{}.{}", addr[12], addr[13], addr[14], addr[15]));
            break;
        }
        out.push_str(&format!("{:x}", words[i]));
        i += 1;
    }
    out
}

/// IPv6 w `abbrev(cidr)`: tylko słowa objęte maską (co najmniej dwa), z najdłuższym ciągiem zer jako `:`.
fn short_v6(addr: &[u8; 16], bits: u8) -> String {
    if bits == 0 {
        return "::".into();
    }
    let count = usize::from(bits).div_ceil(16).max(2);
    let words: Vec<u16> = addr.chunks(2).take(count).map(|w| u16::from_be_bytes([w[0], w[1]])).collect();
    let mut best = (0, 0);
    let mut i = 0;
    while i < count {
        let len = words[i..].iter().take_while(|&&w| w == 0).count();
        if len > best.1 {
            best = (i, len);
        }
        i += len.max(1);
    }
    let (start, len) = best;
    let mapped = len != count && start == 0 && (len == 6 || (len == 5 && words[5] == 0xffff) || (len == 7 && addr[14] != 0 && addr[15] != 1));
    let mut out = String::new();
    for i in 0..count {
        if (start..start + len).contains(&i) {
            if i == start {
                out.push(':');
            }
            if i == count - 1 {
                out.push(':');
            }
        } else if mapped && i > 5 {
            out.push(if i == 6 { ':' } else { '.' });
            out.push_str(&addr[i * 2].to_string());
            if i != 7 || bits > 120 {
                out.push_str(&format!(".{}", addr[i * 2 + 1]));
            }
        } else {
            if !out.is_empty() {
                out.push(':');
            }
            out.push_str(&format!("{:x}", words[i]));
        }
    }
    out
}

// ---------------------------------------------------------------- operatory i funkcje

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NetFn {
    /// `<<` i `<<=`.
    Inside { equal: bool },
    /// `&&`
    Overlaps,
    And,
    Or,
    Not,
    /// Adres przesunięty o liczbę.
    Shift { back: bool },
    Minus,
    Abbrev, Broadcast, Family, Host, HostMask, Merge, SameFamily, MaskLen, NetMask, Network, SetMaskLen,
}

const INET: DataType = DataType::Inet;

fn is_net(t: Ty) -> bool {
    matches!(t, Ty::Is(DataType::Inet | DataType::Cidr))
}

pub fn handles_op(op: BinOp, l: Ty, r: Ty) -> bool {
    use BinOp::*;
    matches!(op, InsideEq | AroundEq) || (matches!(op, ShiftLeft | ShiftRight | TsAnd | BitAnd | BitOr | Add | Sub) && (is_net(l) || is_net(r)))
}

fn call(f: NetFn, args: Vec<Bound>, t: DataType) -> Typed {
    let call = Call { f: Scalar::Table(F::Net(f)), args, collation: Collation::default(), stable: false };
    (Bound::Call(Box::new(call)), Ty::Is(t), Derivation::for_ty(Ty::Is(t)))
}

/// Operator na adresach; `cidr` działa w nich jak `inet`.
#[inline(never)]
pub fn bind_op(op: BinOp, l: Typed, r: Typed) -> Result<Typed> {
    let types = (l.1, r.1);
    let missing = || no_operator(op.symbol(), types.0, types.1);
    let is_int = |t: Ty| matches!(t, Ty::Is(t) if t.is_int());
    let (first, second) = match op {
        BinOp::Add if is_net(l.1) => (l, r),
        BinOp::Add => (r, l),
        _ => (l, r),
    };
    if op == BinOp::Add || (op == BinOp::Sub && is_int(second.1)) {
        if !is_net(first.1) || !(is_int(second.1) || second.1 == Ty::Unknown) {
            return Err(missing());
        }
        let (n, t, _) = coerce(second, DataType::BigInt)?;
        let n = if t == Ty::Is(DataType::BigInt) { n } else { Bound::Cast { expr: Box::new(n), to: DataType::BigInt, explicit: false } };
        return Ok(call(NetFn::Shift { back: op == BinOp::Sub }, vec![first.0, n], INET));
    }
    let net = |a: Typed| match a.1 {
        Ty::Unknown => coerce(a, INET).map(|a| a.0),
        t if is_net(t) => Ok(a.0),
        _ => Err(missing()),
    };
    let (a, b) = (net(first)?, net(second)?);
    let boolean = DataType::Boolean;
    Ok(match op {
        BinOp::ShiftLeft => call(NetFn::Inside { equal: false }, vec![a, b], boolean),
        BinOp::InsideEq => call(NetFn::Inside { equal: true }, vec![a, b], boolean),
        BinOp::ShiftRight => call(NetFn::Inside { equal: false }, vec![b, a], boolean),
        BinOp::AroundEq => call(NetFn::Inside { equal: true }, vec![b, a], boolean),
        BinOp::TsAnd => call(NetFn::Overlaps, vec![a, b], boolean),
        BinOp::BitAnd => call(NetFn::And, vec![a, b], INET),
        BinOp::BitOr => call(NetFn::Or, vec![a, b], INET),
        _ => call(NetFn::Minus, vec![a, b], DataType::BigInt),
    })
}

/// `~ adres`
pub fn bind_not(a: Bound) -> Typed {
    call(NetFn::Not, vec![a], INET)
}

pub fn eval(f: NetFn, v: &[Value]) -> Result<Value> {
    let bad = || Error::Corruption("network function on other values".into());
    let Value::Inet(a) = v[0] else { return Err(bad()) };
    let other = || match v.get(1) {
        Some(Value::Inet(b)) => Ok(*b),
        _ => Err(bad()),
    };
    let int = || v.get(1).and_then(Value::as_i64).unwrap_or_default();
    let both = |word: &str, f: fn(u128, u128) -> u128| {
        let b = other()?;
        if a.v6 != b.v6 {
            return Err(sql_err("22023", format!("cannot {word} inet values of different sizes")));
        }
        Ok(Value::Inet(Inet { bits: a.bits.max(b.bits), ..a.as_inet().with_number(f(a.number(), b.number())) }))
    };
    let whole = |n: u128| Value::Inet(Inet { bits: a.max_bits(), ..a.as_inet().with_number(n) });
    Ok(match f {
        NetFn::Inside { equal } => Value::Boolean(a.is_inside(&other()?, equal)),
        NetFn::Overlaps => {
            let b = other()?;
            Value::Boolean(a.shares(&b, a.bits.min(b.bits)))
        }
        NetFn::And => both("AND", |a, b| a & b)?,
        NetFn::Or => both("OR", |a, b| a | b)?,
        NetFn::Not => Value::Inet(a.as_inet().with_number(!a.number() & a.width())),
        NetFn::Shift { back } => {
            let n = i128::from(int());
            Value::Inet(a.shift(if back { -n } else { n })?)
        }
        NetFn::Minus => Value::BigInt(a.minus(&other()?)?),
        NetFn::Abbrev => Value::Text(a.abbreviated()),
        NetFn::Broadcast => Value::Inet(a.as_inet().with_number(a.number() | (!Inet::mask(a.bits) & a.width()))),
        NetFn::Family => Value::Integer(if a.v6 { 6 } else { 4 }),
        NetFn::Host => Value::Text(a.address_text()),
        NetFn::HostMask => whole(!Inet::mask(a.bits) & a.width()),
        NetFn::NetMask => whole(Inet::mask(a.bits)),
        NetFn::Merge => Value::Inet(a.merge(&other()?)?),
        NetFn::SameFamily => Value::Boolean(a.v6 == other()?.v6),
        NetFn::MaskLen => Value::Integer(a.bits.into()),
        NetFn::Network => Value::Inet(a.network()),
        NetFn::SetMaskLen => Value::Inet(a.with_bits(int())?),
    })
}
