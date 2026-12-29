//! Typ `money` (0.13.0, 25e): kwota jako liczba groszy (centów) w `i64`. W pliku jest sama liczba, a znak waluty dopisuje dopiero tekst:
//! domyślnie dolar (`$1,234.56`), po `SET lc_monetary = 'pl_PL'` złotówka (`1 234,56 zł`). Zmiana waluty niczego nie przelicza, jak w PostgreSQL.

use super::ast::BinOp;
use super::builtin::F;
use super::collation::{Collation, Derivation};
use super::expr::{Bound, Ty, Typed, coerce, no_operator};
use super::func::{Call, Scalar};
use super::types::{DataType, Value, cast};
use super::zone;
use crate::error::{Error, Result, sql_err};

/// A monetary amount stored in hundredths of a currency unit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Money(pub i64);

/// Zapis kwot w jednym kraju (`lc_monetary`). Tylko waluty z dwoma miejscami po przecinku, bo tyle trzyma plik.
#[derive(Debug)]
pub struct Currency {
    pub name: &'static str,
    symbol: &'static str,
    /// Symbol po kwocie (zawsze z odstępem) czy przed nią?
    after: bool,
    /// Odstęp między symbolem przed kwotą a kwotą.
    space: bool,
    decimal: char,
    group: char,
}

impl PartialEq for Currency {
    fn eq(&self, other: &Currency) -> bool {
        self.name == other.name
    }
}

/// Wąska spacja, której się nie łamie: tak grupuje cyfry większość krajów Europy.
const THIN: char = '\u{202f}';

const fn before(name: &'static str, symbol: &'static str, space: bool, group: char, decimal: char) -> Currency {
    Currency { name, symbol, after: false, space, decimal, group }
}

const fn after(name: &'static str, symbol: &'static str, group: char) -> Currency {
    Currency { name, symbol, after: true, space: true, decimal: ',', group }
}

/// Nazwa domyślnego zapisu.
pub const DOLLAR: &str = "en_US";
static DEFAULT: Currency = before(DOLLAR, "$", false, ',', '.');

static CURRENCIES: &[Currency] = &[
    after("cs_CZ", "Kč", THIN), after("da_DK", "kr.", '.'), after("de_AT", "€", '.'), before("de_CH", "CHF", true, '\u{2019}', '.'),
    after("de_DE", "€", '.'), after("el_GR", "€", '.'), before("en_AU", "$", false, ',', '.'), before("en_CA", "$", false, ',', '.'),
    before("en_GB", "£", false, ',', '.'), before("en_IE", "€", false, ',', '.'), before("en_NZ", "$", false, ',', '.'), after("es_ES", "€", '.'),
    after("et_EE", "€", THIN), after("fi_FI", "€", THIN), after("fr_BE", "€", THIN), after("fr_FR", "€", THIN), after("hr_HR", "€", '.'),
    after("hu_HU", "Ft", THIN), after("it_IT", "€", '.'), after("lt_LT", "€", THIN), after("lv_LV", "€", THIN), after("nb_NO", "kr", THIN),
    before("nl_BE", "€", true, '.', ','), before("nl_NL", "€", true, '.', ','), after("pl_PL", "zł", THIN), before("pt_BR", "R$", true, '.', ','),
    after("pt_PT", "€", '.'), after("ro_RO", "lei", '.'), after("sk_SK", "€", THIN), after("sl_SI", "€", '.'), after("sv_SE", "kr", THIN),
    before("tr_TR", "₺", false, '.', ','), after("uk_UA", "₴", THIN),
];

impl Currency {
    /// Wartość `SET lc_monetary`, np. `pl_PL` albo `pl_PL.UTF-8`; `None` = dolar (`C`, `POSIX`, `en_US` albo pusty napis).
    pub fn find(value: &str) -> Result<Option<&'static Currency>> {
        let name = value.split(['.', '@']).next().unwrap_or_default().trim().replace('-', "_");
        if ["", "C", "POSIX", DOLLAR].iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            return Ok(None);
        }
        CURRENCIES.iter().find(|c| c.name.eq_ignore_ascii_case(&name)).map(Some).ok_or_else(|| {
            let names: Vec<_> = CURRENCIES.iter().map(|c| c.name).collect();
            super::settings::invalid("lc_monetary", value).with_hint(format!("Available values: C, {DOLLAR}, {}.", names.join(", ")))
        })
    }

    /// Kwota w zapisie obowiązującym w tej sesji.
    fn current() -> &'static Currency {
        zone::currency().unwrap_or(&DEFAULT)
    }

    /// Czy znak rozdziela grupy cyfr? Wąskiej spacji i `’` nie ma na klawiaturze, więc zwykła spacja i apostrof też.
    fn groups(&self, c: char) -> bool {
        c == self.group || (self.group == THIN && matches!(c, ' ' | '\u{a0}')) || (self.group == '\u{2019}' && c == '\'')
    }
}

impl std::fmt::Display for Money {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let c = Currency::current();
        let n = self.0.unsigned_abs();
        let whole = (n / 100).to_string();
        if self.0 < 0 {
            f.write_str("-")?;
        }
        if !c.after {
            f.write_str(c.symbol)?;
            f.write_str(if c.space { " " } else { "" })?;
        }
        for (i, digit) in whole.chars().enumerate() {
            if i > 0 && (whole.len() - i) % 3 == 0 {
                write!(f, "{}", c.group)?;
            }
            write!(f, "{digit}")?;
        }
        write!(f, "{}{:02}", c.decimal, n % 100)?;
        if c.after { write!(f, " {}", c.symbol) } else { Ok(()) }
    }
}

impl std::str::FromStr for Money {
    type Err = Error;
    fn from_str(s: &str) -> Result<Money> {
        Money::parse(s)
    }
}

fn out_of_range() -> Error {
    sql_err("22003", "money out of range")
}

impl Money {
    /// Parses a currency literal using the session's `lc_monetary` formatting rules.
    pub fn parse(text: &str) -> Result<Money> {
        let currency = Currency::current();
        let space = |c: char| c.is_ascii_whitespace() || matches!(c, '\x0b' | '\u{a0}' | THIN);
        let range = || sql_err("22003", format!("value \"{text}\" is out of range for type money"));
        let symbol = |s: &mut &str| {
            *s = s.trim_start_matches(space);
            *s = s.strip_prefix(currency.symbol).unwrap_or(s).trim_start_matches(space);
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
        let push = |value: i64, digit: u32| value.checked_mul(10).and_then(|v| v.checked_sub(digit.into())).ok_or_else(range);
        while let Some(c) = s.chars().next() {
            match c.to_digit(10) {
                Some(digit) if decimals.is_none_or(|d| d < 2) => {
                    value = push(value, digit)?;
                    decimals = decimals.map(|d| d + 1);
                }
                None if c == currency.decimal && decimals.is_none() => decimals = Some(0),
                None if currency.groups(c) => {}
                _ => break,
            }
            s = &s[c.len_utf8()..];
        }
        if matches!(s.as_bytes().first(), Some(b'5'..=b'9')) {
            value = value.checked_sub(1).ok_or_else(range)?;
        }
        for _ in decimals.unwrap_or(0)..2 {
            value = push(value, 0)?;
        }
        s = s.trim_start_matches(|c: char| c.is_ascii_digit());
        while let Some(c) = s.chars().next() {
            if let Some(rest) = s.strip_prefix(currency.symbol) {
                s = rest;
                continue;
            }
            match c {
                '-' => negative = true,
                ')' | '+' => {}
                c if space(c) => {}
                _ => return Err(sql_err("22P02", format!("invalid input syntax for type money: \"{text}\""))),
            }
            s = &s[c.len_utf8()..];
        }
        let value = if negative { Some(value) } else { value.checked_neg() };
        value.map(Money).ok_or_else(range)
    }

    pub(crate) fn from_int(n: i64) -> Result<Money> {
        n.checked_mul(100).map(Money).ok_or_else(out_of_range)
    }

    /// Dokładna liczba dziesiętna, zaokrąglona do setnych.
    pub(crate) fn from_numeric(v: Value) -> Result<Money> {
        if let Some(e) = v.as_numeric().and_then(|n| n.not_an_integer("bigint")) {
            return Err(e);
        }
        let text = cast(v, DataType::Numeric(Some((1000, 2))), true)?.to_string();
        let (sign, digits) = text.strip_prefix('-').map_or((1, text.as_str()), |d| (-1, d));
        let mut n = 0i64;
        for c in digits.bytes().filter(u8::is_ascii_digit) {
            n = n.checked_mul(10).and_then(|n| n.checked_add(sign * i64::from(c - b'0'))).ok_or_else(|| sql_err("22003", "bigint out of range"))?;
        }
        Ok(Money(n))
    }

    pub(crate) fn to_numeric(self) -> Result<Value> {
        let n = self.0.unsigned_abs();
        cast(Value::Text(format!("{}{}.{:02}", if self.0 < 0 { "-" } else { "" }, n / 100, n % 100)), DataType::Numeric(None), false)
    }

    pub(crate) fn plus(self, other: Money) -> Result<Money> {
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
