//! Adresy kart sieciowych `macaddr` (6 bajtów) i `macaddr8` (8 bajtów, EUI-64) z 0.14.0 (26f): tekst i działania jak w PostgreSQL.

use std::fmt;

use super::ast::BinOp;
use super::builtin::F;
use super::codec::Reader;
use super::collation::{Collation, Derivation};
use super::expr::{Bound, Ty, Typed, coerce, no_operator};
use super::func::{Call, Scalar};
use super::types::{DataType, Value};
use crate::error::{Error, Result, sql_err};

/// MAC address (`macaddr`: 6 bytes, or `macaddr8`: 8 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Mac {
    long: bool,
    /// Krótki adres zajmuje pierwsze 6 bajtów, reszta to zera.
    bytes: [u8; 8],
}

impl Mac {
    /// Adres `macaddr`.
    pub fn new(bytes: [u8; 6]) -> Mac {
        let [a, b, c, d, e, f] = bytes;
        Mac { long: false, bytes: [a, b, c, d, e, f, 0, 0] }
    }

    /// Adres `macaddr8`.
    pub fn new8(bytes: [u8; 8]) -> Mac {
        Mac { long: true, bytes }
    }

    /// Returns the address bytes (6 for `macaddr`, 8 for `macaddr8`).
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..if self.long { 8 } else { 6 }]
    }

    /// Returns whether this value is an 8-byte `macaddr8` address.
    pub fn is_long(&self) -> bool {
        self.long
    }

    pub(crate) fn data_type(&self) -> DataType {
        if self.long { DataType::MacAddr8 } else { DataType::MacAddr }
    }

    pub(crate) fn parse(s: &str, long: bool) -> Result<Mac> {
        let invalid = || {
            let name = if long { "macaddr8" } else { "macaddr" };
            sql_err("22P02", format!("invalid input syntax for type {name}: \"{s}\""))
        };
        if long {
            return parse_long(s).ok_or_else(invalid);
        }
        let Some(numbers) = parse_short(s) else { return Err(invalid()) };
        let mut out = [0; 6];
        for (o, n) in out.iter_mut().zip(numbers) {
            *o = u8::try_from(n).map_err(|_| sql_err("22003", format!("invalid octet value in \"macaddr\" value: \"{s}\"")))?;
        }
        Ok(Mac::new(out))
    }

    /// Klucz i wartość w wierszu: same bajty, bo ich kolejność jest kolejnością adresów.
    pub(crate) fn decode(r: &mut Reader, long: bool) -> Result<Mac> {
        let mut bytes = [0; 8];
        let len = if long { 8 } else { 6 };
        bytes[..len].copy_from_slice(r.bytes(len)?);
        Ok(Mac { long, bytes })
    }

    /// Rzutowanie między typami: krótki adres dostaje w środku `ff:fe`, a długi musi je tam mieć.
    pub(crate) fn convert(self, long: bool) -> Result<Mac> {
        let [a, b, c, d, e, f, g, h] = self.bytes;
        match (self.long, long) {
            (false, true) => Ok(Mac::new8([a, b, c, 0xff, 0xfe, d, e, f])),
            (true, false) if (d, e) == (0xff, 0xfe) => Ok(Mac::new([a, b, c, f, g, h])),
            (true, false) => Err(sql_err("22003", "macaddr8 data out of range to convert to macaddr").with_hint(
                "Only addresses that have FF and FE as values in the 4th and 5th bytes from the left, for example \
                 xx:xx:xx:ff:fe:xx:xx:xx, are eligible to be converted from macaddr8 to macaddr.",
            )),
            _ => Ok(self),
        }
    }

    fn map(self, f: impl Fn(usize, u8) -> u8) -> Mac {
        let mut out = self;
        let len = self.bytes().len();
        out.bytes[..len].iter_mut().enumerate().for_each(|(i, b)| *b = f(i, *b));
        out
    }
}

impl fmt::Display for Mac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, b) in self.bytes().iter().enumerate() {
            write!(f, "{}{b:02x}", if i == 0 { "" } else { ":" })?;
        }
        Ok(())
    }
}

/// Białe znaki jak `isspace` w C.
fn blank(b: &u8) -> bool {
    matches!(b, b' ' | b'\t'..=b'\r')
}

/// Jeden z siedmiu zapisów, które zna PostgreSQL. Tylko w pierwszych dwóch bajt może mieć jedną cyfrę (albo za dużo: wtedy jest poza zakresem).
fn parse_short(s: &str) -> Option<[u32; 6]> {
    let one_by_one = |sep: u8| scan(s, usize::MAX, |i| (i < 5).then_some(sep));
    let pairs = |sep: u8, group: usize| scan(s, 2, move |i| (i < 5 && (i + 1) % group == 0).then_some(sep));
    one_by_one(b':')
        .or_else(|| one_by_one(b'-'))
        .or_else(|| pairs(b':', 3))
        .or_else(|| pairs(b'-', 3))
        .or_else(|| pairs(b'.', 2))
        .or_else(|| pairs(b'-', 2))
        .or_else(|| scan(s, 2, |_| None))
}

/// Sześć liczb szesnastkowych po najwyżej `width` cyfr; `after(i)` = znak, który musi stać za liczbą `i`.
fn scan(s: &str, width: usize, after: impl Fn(usize) -> Option<u8>) -> Option<[u32; 6]> {
    let mut rest = s.as_bytes();
    let mut out = [0; 6];
    for (i, o) in out.iter_mut().enumerate() {
        rest = rest.trim_ascii_start();
        let digits = rest.iter().take(width).take_while(|b| b.is_ascii_hexdigit()).count();
        if digits == 0 {
            return None;
        }
        *o = rest[..digits].iter().fold(0u32, |n, &b| n.saturating_mul(16).saturating_add(char::from(b).to_digit(16).unwrap_or(0)));
        rest = &rest[digits..];
        if let Some(sep) = after(i) {
            rest = rest.strip_prefix(&[sep])?;
        }
    }
    rest.iter().all(blank).then_some(out)
}

/// Pary cyfr, między którymi może stać zawsze ten sam znak (`:`, `-` albo `.`); sześć bajtów to skrócony zapis ośmiu.
fn parse_long(s: &str) -> Option<Mac> {
    let mut rest = s.as_bytes();
    while let Some(tail) = rest.split_first().filter(|(b, _)| blank(b)).map(|(_, tail)| tail) {
        rest = tail;
    }
    let (mut out, mut count, mut spacer) = ([0; 8], 0, None);
    while let [a, b, tail @ ..] = rest {
        let digit = |b: &u8| char::from(*b).to_digit(16);
        *out.get_mut(count)? = (digit(a)? << 4 | digit(b)?) as u8;
        count += 1;
        rest = tail;
        if let [c @ (b':' | b'-' | b'.'), tail @ ..] = rest {
            if *spacer.get_or_insert(*c) != *c {
                return None;
            }
            rest = tail;
        }
        if matches!(count, 6 | 8) && rest.first().is_some_and(blank) {
            if !rest.iter().all(blank) {
                return None;
            }
            rest = &[];
        }
    }
    match count {
        6 => Mac::new([out[0], out[1], out[2], out[3], out[4], out[5]]).convert(true).ok(),
        8 => Some(Mac::new8(out)),
        _ => None,
    }
}

// ---------------------------------------------------------------- operatory i funkcje

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MacFn {
    And,
    Or,
    Not,
    /// `trunc`: zostaje tylko numer producenta (pierwsze 3 bajty).
    Trunc,
    /// `macaddr8_set7bit`
    SetSeventhBit,
}

fn call(f: MacFn, args: Vec<Bound>, t: DataType) -> Typed {
    let call = Call { f: Scalar::Table(F::Mac(f)), args, collation: Collation::default(), stable: false };
    (Bound::Call(Box::new(call)), Ty::Is(t), Derivation::for_ty(Ty::Is(t)))
}

fn is_mac(t: Ty) -> bool {
    matches!(t, Ty::Is(t) if t.is_mac())
}

pub fn handles_op(op: BinOp, l: Ty, r: Ty) -> bool {
    matches!(op, BinOp::BitAnd | BinOp::BitOr) && (is_mac(l) || is_mac(r))
}

#[inline(never)]
pub fn bind_op(op: BinOp, l: Typed, r: Typed) -> Result<Typed> {
    let missing = no_operator(op.symbol(), l.1, r.1);
    let t = match (l.1, r.1) {
        (Ty::Is(a), Ty::Is(b)) if a == b => a,
        (Ty::Is(t), Ty::Unknown) | (Ty::Unknown, Ty::Is(t)) => t,
        _ => return Err(missing),
    };
    let args = vec![coerce(l, t)?.0, coerce(r, t)?.0];
    Ok(call(if op == BinOp::BitAnd { MacFn::And } else { MacFn::Or }, args, t))
}

/// `~ adres`
pub fn bind_not(a: Bound, t: DataType) -> Typed {
    call(MacFn::Not, vec![a], t)
}

pub fn eval(f: MacFn, v: &[Value]) -> Result<Value> {
    let bad = || Error::Corruption("network card address function on other values".into());
    let Value::Mac(a) = v[0] else { return Err(bad()) };
    let other = || match v.get(1) {
        Some(Value::Mac(b)) if a.long == b.long => Ok(*b),
        _ => Err(bad()),
    };
    Ok(Value::Mac(match f {
        MacFn::And => {
            let b = other()?;
            a.map(|i, x| x & b.bytes[i])
        }
        MacFn::Or => {
            let b = other()?;
            a.map(|i, x| x | b.bytes[i])
        }
        MacFn::Not => a.map(|_, x| !x),
        MacFn::Trunc => a.map(|i, x| if i < 3 { x } else { 0 }),
        MacFn::SetSeventhBit => a.map(|i, x| if i == 0 { x | 2 } else { x }),
    }))
}
