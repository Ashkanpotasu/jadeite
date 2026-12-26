//! Typ `money` (0.13.0, 25e): kwota jako liczba groszy (centów) w `i64`, tekst jak w PostgreSQL z ustawieniem `lc_monetary = C`: `$1,234.56`.

use super::ast::BinOp;
use super::builtin::F;
use super::collation::{Collation, Derivation};
use super::expr::{Bound, Ty, Typed, coerce, no_operator};
use super::func::{Call, Scalar};
use super::types::{DataType, Value, cast};
use crate::error::{Error, Result, sql_err};

/// Kwota w setnych częściach waluty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Money(pub i64);

impl std::fmt::Display for Money {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.0.unsigned_abs();
        let whole = (n / 100).to_string();
        f.write_str(if self.0 < 0 { "-$" } else { "$" })?;
        for (i, c) in whole.chars().enumerate() {
            if i > 0 && (whole.len() - i) % 3 == 0 {
                f.write_str(",")?;
            }
            write!(f, "{c}")?;
        }
        write!(f, ".{:02}", n % 100)
    }
}

fn out_of_range() -> Error {
    sql_err("22003", "money out of range")
}

impl Money {
    /// Tekst jak w `cash_in`: `$` i przecinki są dowolne, minus na początku albo na końcu, nawias też znaczy minus.
    pub fn parse(text: &str) -> Result<Money> {
        let space = |c: char| c.is_ascii_whitespace() || c == '\x0b';
        let range = || sql_err("22003", format!("value \"{text}\" is out of range for type money"));
        let symbol = |s: &mut &str| {
            *s = s.trim_start_matches(space);
            *s = s.strip_prefix('$').unwrap_or(s).trim_start_matches(space);
        };
        let mut s = text;
        symbol(&mut s);
        let mut negative = false;
        if let Some(rest) = s.strip_prefix(['-', '(']) {
            negative = true;
            s = rest;
        } else {
            s = s.strip_prefix('+').unwrap_or(s);
        }
        symbol(&mut s);
        let (mut value, mut decimals) = (0i64, None::<u32>);
        // liczone na minusie, bo najmniejsza kwota nie ma dodatniego odpowiednika
        let push = |value: i64, digit: u8| value.checked_mul(10).and_then(|v| v.checked_sub((digit - b'0').into())).ok_or_else(range);
        while let Some(&c) = s.as_bytes().first() {
            match c {
                b'0'..=b'9' if decimals.is_none_or(|d| d < 2) => {
                    value = push(value, c)?;
                    decimals = decimals.map(|d| d + 1);
                }
                b'.' if decimals.is_none() => decimals = Some(0),
                b',' => {}
                _ => break,
            }
            s = &s[1..];
        }
        if matches!(s.as_bytes().first(), Some(b'5'..=b'9')) {
            value = value.checked_sub(1).ok_or_else(range)?;
        }
        for _ in decimals.unwrap_or(0)..2 {
            value = push(value, b'0')?;
        }
        for c in s.trim_start_matches(|c: char| c.is_ascii_digit()).chars() {
            match c {
                '-' => negative = true,
                ')' | '+' | '$' => {}
                c if space(c) => {}
                _ => return Err(sql_err("22P02", format!("invalid input syntax for type money: \"{text}\""))),
            }
        }
        let value = if negative { Some(value) } else { value.checked_neg() };
        value.map(Money).ok_or_else(range)
    }

    pub fn from_int(n: i64) -> Result<Money> {
        n.checked_mul(100).map(Money).ok_or_else(out_of_range)
    }

    /// Dokładna liczba dziesiętna, zaokrąglona do setnych.
    pub fn from_numeric(v: Value) -> Result<Money> {
        let text = cast(v, DataType::Numeric(Some((1000, 2))), true)?.to_string();
        let (sign, digits) = text.strip_prefix('-').map_or((1, text.as_str()), |d| (-1, d));
        let mut n = 0i64;
        for c in digits.bytes().filter(u8::is_ascii_digit) {
            n = n.checked_mul(10).and_then(|n| n.checked_add(sign * i64::from(c - b'0'))).ok_or_else(|| sql_err("22003", "bigint out of range"))?;
        }
        Ok(Money(n))
    }

    pub fn to_numeric(self) -> Result<Value> {
        let n = self.0.unsigned_abs();
        cast(Value::Text(format!("{}{}.{:02}", if self.0 < 0 { "-" } else { "" }, n / 100, n % 100)), DataType::Numeric(None), false)
    }

    pub fn plus(self, other: Money) -> Result<Money> {
        self.0.checked_add(other.0).map(Money).ok_or_else(out_of_range)
    }

    fn from_f64(x: f64) -> Result<Value> {
        let x = x.round_ties_even();
        // 2^63 nie mieści się już w i64
        if x.is_nan() || !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&x) {
            return Err(out_of_range());
        }
        Ok(Value::Money(Money(x as i64)))
    }

    /// Kwota słowami, jak `cash_words`.
    fn words(self) -> String {
        const SMALL: [&str; 20] = [
            "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen",
            "sixteen", "seventeen", "eighteen", "nineteen",
        ];
        const TENS: [&str; 10] = ["", "ten", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
        fn below_thousand(n: u64) -> String {
            let (hundreds, rest) = (SMALL[(n / 100) as usize % 20], n % 100);
            let tail = match rest {
                0..20 => SMALL[rest as usize].to_string(),
                _ if rest % 10 == 0 => TENS[(rest / 10) as usize].to_string(),
                _ => format!("{} {}", TENS[(rest / 10) as usize], SMALL[(rest % 10) as usize]),
            };
            match (n / 100, rest) {
                (0, _) => tail,
                (_, 0) => format!("{hundreds} hundred"),
                (_, 1..20) => format!("{hundreds} hundred and {tail}"),
                _ => format!("{hundreds} hundred {tail}"),
            }
        }
        let n = self.0.unsigned_abs();
        let (dollars, cents) = (n / 100, n % 100);
        let mut out = String::from(if self.0 < 0 { "minus " } else { "" });
        let mut unit = 1_000_000_000_000_000;
        for name in ["quadrillion", "trillion", "billion", "million", "thousand"] {
            if dollars / unit % 1000 > 0 {
                out += &format!("{} {name} ", below_thousand(dollars / unit % 1000));
            }
            unit /= 1000;
        }
        if dollars % 1000 > 0 || dollars == 0 {
            out += &below_thousand(dollars % 1000);
        }
        out += if dollars == 1 { " dollar and " } else { " dollars and " };
        out += &below_thousand(cents);
        out += if cents == 1 { " cent" } else { " cents" };
        out[..1].make_ascii_uppercase();
        out
    }
}

// ---------------------------------------------------------------- operatory i funkcje

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MoneyFn {
    Add, Sub,
    /// Kwota razy liczba całkowita albo zmiennoprzecinkowa.
    Times,
    Over,
    /// Ile razy jedna kwota mieści się w drugiej.
    Ratio,
    Words,
}

const MONEY: DataType = DataType::Money;

pub fn handles_op(op: BinOp, l: Ty, r: Ty) -> bool {
    matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) && [l, r].contains(&Ty::Is(MONEY))
}

#[inline(never)]
pub fn bind_op(op: BinOp, l: Typed, r: Typed) -> Result<Typed> {
    let types = (l.1, r.1);
    let missing = || no_operator(op.symbol(), types.0, types.1);
    let call = |f, args, t: DataType| {
        let call = Call { f: Scalar::Table(F::Money(f)), args, collation: Collation::default(), stable: false };
        Ok((Bound::Call(Box::new(call)), Ty::Is(t), Derivation::None))
    };
    let money = |a: Typed| match a.1 {
        Ty::Unknown => coerce(a, MONEY).map(|a| a.0),
        Ty::Is(MONEY) => Ok(a.0),
        _ => Err(missing()),
    };
    // liczba całkowita zostaje dokładna, każda inna działa jako `double precision`
    let factor = |a: Typed| match a.1 {
        Ty::Is(t) if t.is_int() => Ok(a.0),
        Ty::Unknown => coerce(a, DataType::Double).map(|a| a.0),
        Ty::Is(DataType::Double) => Ok(a.0),
        Ty::Is(DataType::Real | DataType::Numeric(_)) => Ok(Bound::Cast { expr: Box::new(a.0), to: DataType::Double, explicit: false }),
        _ => Err(missing()),
    };
    let is_money = |t: Ty| t == Ty::Is(MONEY);
    match op {
        BinOp::Add => call(MoneyFn::Add, vec![money(l)?, money(r)?], MONEY),
        BinOp::Sub => call(MoneyFn::Sub, vec![money(l)?, money(r)?], MONEY),
        BinOp::Mul if is_money(l.1) => call(MoneyFn::Times, vec![l.0, factor(r)?], MONEY),
        BinOp::Mul => call(MoneyFn::Times, vec![r.0, factor(l)?], MONEY),
        _ if matches!(r.1, Ty::Unknown | Ty::Is(MONEY)) => call(MoneyFn::Ratio, vec![money(l)?, money(r)?], DataType::Double),
        _ if is_money(l.1) => call(MoneyFn::Over, vec![l.0, factor(r)?], MONEY),
        _ => Err(missing()),
    }
}

pub fn eval(f: MoneyFn, v: &[Value]) -> Result<Value> {
    let bad = || Error::Corruption("money function on other values".into());
    let Value::Money(a) = v[0] else { return Err(bad()) };
    let other = || if let Some(Value::Money(b)) = v.get(1) { Ok(*b) } else { Err(bad()) };
    let zero = || sql_err("22012", "division by zero");
    let checked = |n: Option<i64>| n.map(|n| Value::Money(Money(n))).ok_or_else(out_of_range);
    match f {
        MoneyFn::Add => a.plus(other()?).map(Value::Money),
        MoneyFn::Sub => checked(a.0.checked_sub(other()?.0)),
        MoneyFn::Words => Ok(Value::Text(a.words())),
        MoneyFn::Ratio => match other()?.0 {
            0 => Err(zero()),
            b => Ok(Value::Double(a.0 as f64 / b as f64)),
        },
        MoneyFn::Times | MoneyFn::Over => {
            let times = f == MoneyFn::Times;
            if let Value::Double(x) = v[1] {
                return if times {
                    Money::from_f64(a.0 as f64 * x)
                } else if x == 0.0 {
                    Err(zero())
                } else {
                    Money::from_f64(a.0 as f64 / x)
                };
            }
            match v[1].as_i64().ok_or_else(bad)? {
                n if times => checked(a.0.checked_mul(n)),
                0 => Err(zero()),
                n => checked(a.0.checked_div(n)),
            }
        }
    }
}
