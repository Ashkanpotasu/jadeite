//! Typy i wartości SQL: konwersje z/na tekst, rzutowania, porównania – jak w PostgreSQL.

use std::cmp::Ordering;
use std::fmt;

use crate::error::{Error, Result, sql_err};

/// Typ kolumny.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DataType {
    Boolean,
    SmallInt,
    Integer,
    BigInt,
    /// `DOUBLE PRECISION`
    Double,
    Text,
    /// `VARCHAR` albo `VARCHAR(n)` – najwyżej `n` znaków (nie bajtów).
    Varchar(Option<u32>),
    Bytea,
}

impl fmt::Display for DataType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DataType::Varchar(Some(n)) => write!(f, "character varying({n})"),
            t => f.write_str(t.base_name()),
        }
    }
}

impl DataType {
    /// Nazwa bez parametrów (tak PostgreSQL pisze typ w komunikatach o niezgodności).
    pub(crate) fn base_name(self) -> &'static str {
        match self {
            DataType::Boolean => "boolean",
            DataType::SmallInt => "smallint",
            DataType::Integer => "integer",
            DataType::BigInt => "bigint",
            DataType::Double => "double precision",
            DataType::Text => "text",
            DataType::Varchar(_) => "character varying",
            DataType::Bytea => "bytea",
        }
    }

    /// Wewnętrzna nazwa PostgreSQL (nazwa kolumny wyniku dla `SELECT 1::int`).
    pub(crate) fn internal_name(self) -> &'static str {
        match self {
            DataType::Boolean => "bool",
            DataType::SmallInt => "int2",
            DataType::Integer => "int4",
            DataType::BigInt => "int8",
            DataType::Double => "float8",
            DataType::Text => "text",
            DataType::Varchar(_) => "varchar",
            DataType::Bytea => "bytea",
        }
    }

    pub(crate) fn is_int(self) -> bool {
        matches!(self, DataType::SmallInt | DataType::Integer | DataType::BigInt)
    }

    pub(crate) fn is_number(self) -> bool {
        self.is_int() || self == DataType::Double
    }

    pub(crate) fn is_string(self) -> bool {
        matches!(self, DataType::Text | DataType::Varchar(_))
    }

    /// Czy wartości obu typów można porównywać operatorami `=`, `<` itd.
    pub(crate) fn comparable(self, other: DataType) -> bool {
        (self.is_number() && other.is_number()) || (self.is_string() && other.is_string()) || self == other
    }
}

/// Wartość SQL: parametr zapytania albo komórka wyniku.
///
/// Parametr ma typ swojej wartości (`1.into()` to `INTEGER`, `1i64.into()` to `BIGINT`,
/// `"x".into()` to `TEXT`); `Value::Null` pasuje do każdego typu.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Value {
    Null,
    Boolean(bool),
    SmallInt(i16),
    Integer(i32),
    BigInt(i64),
    Double(f64),
    /// `TEXT` i `VARCHAR`
    Text(String),
    Bytea(Vec<u8>),
}

macro_rules! value_from {
    ($($t:ty => $v:ident),*) => {$(
        impl From<$t> for Value {
            fn from(v: $t) -> Value {
                Value::$v(v.into())
            }
        }
    )*};
}
value_from!(bool => Boolean, i16 => SmallInt, i32 => Integer, i64 => BigInt, f64 => Double,
            &str => Text, String => Text, &[u8] => Bytea, Vec<u8> => Bytea);

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Value {
        v.map_or(Value::Null, Into::into)
    }
}

/// Tekst wartości w formacie PostgreSQL (`NULL` jako `NULL`).
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("NULL"),
            Value::Boolean(b) => write!(f, "{b}"),
            Value::SmallInt(n) => write!(f, "{n}"),
            Value::Integer(n) => write!(f, "{n}"),
            Value::BigInt(n) => write!(f, "{n}"),
            Value::Double(d) => f.write_str(&double_to_text(*d)),
            Value::Text(s) => f.write_str(s),
            Value::Bytea(b) => {
                f.write_str("\\x")?;
                b.iter().try_for_each(|x| write!(f, "{x:02x}"))
            }
        }
    }
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Liczba całkowita dowolnej szerokości.
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Value::SmallInt(n) => Some(n.into()),
            Value::Integer(n) => Some(n.into()),
            Value::BigInt(n) => Some(n),
            _ => None,
        }
    }

    /// Liczba (także całkowita) jako `f64`.
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Value::Double(d) => Some(d),
            _ => self.as_i64().map(|n| n as f64),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Value::Boolean(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Bytea(b) => Some(b),
            _ => None,
        }
    }

    /// Typ wartości; `None` dla NULL.
    pub(crate) fn data_type(&self) -> Option<DataType> {
        Some(match self {
            Value::Null => return None,
            Value::Boolean(_) => DataType::Boolean,
            Value::SmallInt(_) => DataType::SmallInt,
            Value::Integer(_) => DataType::Integer,
            Value::BigInt(_) => DataType::BigInt,
            Value::Double(_) => DataType::Double,
            Value::Text(_) => DataType::Text,
            Value::Bytea(_) => DataType::Bytea,
        })
    }
}

/// Liczba całkowita w typie `t`, z kontrolą zakresu.
pub(crate) fn int_value(n: i64, t: DataType) -> Result<Value> {
    let v = match t {
        DataType::SmallInt => i16::try_from(n).ok().map(Value::SmallInt),
        DataType::Integer => i32::try_from(n).ok().map(Value::Integer),
        _ => Some(Value::BigInt(n)),
    };
    v.ok_or_else(|| out_of_range(t))
}

pub(crate) fn out_of_range(t: DataType) -> Error {
    sql_err("22003", format!("{} out of range", t.base_name()))
}

/// Porównanie dwóch wartości porównywalnych typów (binder sprawdził zgodność).
/// NaN jest równy sobie i większy od wszystkiego – jak w PostgreSQL. Tekst: po bajtach UTF-8.
pub(crate) fn compare(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Text(a), Value::Text(b)) => a.as_bytes().cmp(b.as_bytes()),
        (Value::Bytea(a), Value::Bytea(b)) => a.cmp(b),
        (Value::Boolean(a), Value::Boolean(b)) => a.cmp(b),
        _ => match (a.as_i64(), b.as_i64()) {
            (Some(a), Some(b)) => a.cmp(&b),
            _ => compare_f64(a.as_f64().unwrap_or(f64::NAN), b.as_f64().unwrap_or(f64::NAN)),
        },
    }
}

fn compare_f64(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

/// Tekst liczby zmiennoprzecinkowej: najkrótszy, który po odczytaniu daje tę samą liczbę.
fn double_to_text(d: f64) -> String {
    if d.is_nan() {
        return "NaN".into();
    }
    if d.is_infinite() {
        return if d > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    let sci = format!("{d:e}");
    let (mantissa, exp) = sci.split_once('e').expect("exponent form");
    let exp: i32 = exp.parse().expect("exponent");
    if (-4..15).contains(&exp) {
        format!("{d}")
    } else {
        format!("{mantissa}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    }
}

fn invalid_input(t: DataType, s: &str) -> Error {
    sql_err("22P02", format!("invalid input syntax for type {}: \"{s}\"", t.base_name()))
}

/// Białe znaki, które PostgreSQL pomija wokół liczb i wartości logicznych.
fn trim(s: &str) -> &str {
    s.trim_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C'])
}

/// Czyta wartość typu `t` z tekstu (literał `'...'` albo rzutowanie z tekstu).
pub(crate) fn parse_text(s: &str, t: DataType) -> Result<Value> {
    match t {
        DataType::Text | DataType::Varchar(None) => Ok(Value::Text(s.to_string())),
        DataType::Varchar(Some(_)) => fit_varchar(s.to_string(), t, false).map(Value::Text),
        DataType::SmallInt | DataType::Integer | DataType::BigInt => {
            let body = trim(s);
            let digits = body.strip_prefix(['+', '-']).unwrap_or(body);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid_input(t, s));
            }
            body.parse::<i64>().ok().and_then(|n| int_value(n, t).ok()).ok_or_else(|| {
                sql_err("22003", format!("value \"{s}\" is out of range for type {}", t.base_name()))
            })
        }
        DataType::Double => parse_double(s).map(Value::Double),
        DataType::Boolean => {
            let b = trim(s).to_ascii_lowercase();
            let is = |word: &str, min: usize| b.len() >= min && word.starts_with(b.as_str());
            if is("true", 1) || is("yes", 1) || is("on", 2) || b == "1" {
                Ok(Value::Boolean(true))
            } else if is("false", 1) || is("no", 1) || is("off", 2) || b == "0" {
                Ok(Value::Boolean(false))
            } else {
                Err(invalid_input(t, s))
            }
        }
        DataType::Bytea => parse_bytea(s).map(Value::Bytea),
    }
}

fn parse_double(s: &str) -> Result<f64> {
    let t = trim(s);
    let d: f64 = t.parse().map_err(|_| invalid_input(DataType::Double, s))?;
    // Rust po cichu zamienia za duże liczby na nieskończoność, a za małe na zero.
    let mantissa = t.split(['e', 'E']).next().unwrap_or("");
    let overflow = d.is_infinite() && t.contains(|c: char| c.is_ascii_digit());
    let underflow = d == 0.0 && mantissa.contains(|c: char| ('1'..='9').contains(&c));
    if overflow || underflow {
        return Err(sql_err("22003", format!("\"{t}\" is out of range for type double precision")));
    }
    Ok(d)
}

/// `\x48656c` (szesnastkowo) albo starszy format „escape”: `abc\000\\`.
fn parse_bytea(s: &str) -> Result<Vec<u8>> {
    if let Some(hex) = s.strip_prefix("\\x") {
        let mut out = Vec::with_capacity(hex.len() / 2);
        let mut high = None;
        for c in hex.chars() {
            if high.is_none() && c.is_ascii_whitespace() {
                continue;
            }
            let d = c.to_digit(16).ok_or_else(|| sql_err("22023", format!("invalid hexadecimal digit: \"{c}\"")))?;
            match high.take() {
                None => high = Some(d),
                Some(h) => out.push((h * 16 + d) as u8),
            }
        }
        if high.is_some() {
            return Err(sql_err("22023", "invalid hexadecimal data: odd number of digits"));
        }
        return Ok(out);
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            out.push(b[i]);
            i += 1;
        } else if b.get(i + 1) == Some(&b'\\') {
            out.push(b'\\');
            i += 2;
        } else {
            match b.get(i + 1..i + 4) {
                Some(&[x @ b'0'..=b'3', y @ b'0'..=b'7', z @ b'0'..=b'7']) => {
                    out.push((x - b'0') * 64 + (y - b'0') * 8 + (z - b'0'));
                    i += 4;
                }
                _ => return Err(invalid_input(DataType::Bytea, s)),
            }
        }
    }
    Ok(out)
}

/// Dopasowuje tekst do `VARCHAR(n)`. Jawne rzutowanie obcina po cichu; przypisanie do
/// kolumny zgłasza błąd, chyba że nadmiar to same spacje (tak każe standard SQL).
fn fit_varchar(mut s: String, t: DataType, explicit: bool) -> Result<String> {
    let DataType::Varchar(Some(max)) = t else { return Ok(s) };
    if let Some((cut, _)) = s.char_indices().nth(max as usize) {
        if !explicit && s[cut..].contains(|c| c != ' ') {
            return Err(sql_err("22001", format!("value too long for type {t}")));
        }
        s.truncate(cut);
    }
    Ok(s)
}

/// Czy istnieje rzutowanie `from` → `to`? `explicit`: `CAST`/`::`; inaczej przypisanie
/// do kolumny (INSERT/UPDATE), które dopuszcza mniej.
pub(crate) fn can_cast(from: DataType, to: DataType, explicit: bool) -> bool {
    let int4_bool = matches!((from, to), (DataType::Integer, DataType::Boolean) | (DataType::Boolean, DataType::Integer));
    from == to || to.is_string() || (from.is_number() && to.is_number()) || (explicit && (from.is_string() || int4_bool))
}

/// Wykonuje rzutowanie dozwolone przez [`can_cast`].
pub(crate) fn cast(v: Value, to: DataType, explicit: bool) -> Result<Value> {
    match (v, to) {
        (Value::Null, _) => Ok(Value::Null),
        (Value::Text(s), t) if t.is_string() => fit_varchar(s, t, explicit).map(Value::Text),
        (v, t) if t.is_string() => fit_varchar(v.to_string(), t, explicit).map(Value::Text),
        (Value::Text(s), t) => parse_text(&s, t),
        (Value::Integer(n), DataType::Boolean) => Ok(Value::Boolean(n != 0)),
        (Value::Boolean(b), DataType::Integer) => Ok(Value::Integer(b.into())),
        (Value::Double(d), t) if t.is_int() => {
            let r = d.round_ties_even();
            // 2^63 nie mieści się w i64, a -2^63 tak
            if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&r) {
                return Err(out_of_range(t));
            }
            int_value(r as i64, t)
        }
        (v, DataType::Double) if v.as_f64().is_some() => Ok(Value::Double(v.as_f64().unwrap_or_default())),
        (v, t) => match v.as_i64() {
            Some(n) if t.is_int() => int_value(n, t),
            _ => Ok(v), // ten sam typ
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_text_matches_postgres() {
        for (d, s) in [
            (0.0, "0"), (-0.0, "-0"), (1.0, "1"), (0.1, "0.1"), (1e14, "100000000000000"), (1e15, "1e+15"),
            (0.0001, "0.0001"), (0.00001, "1e-05"), (1.5e300, "1.5e+300"), (f64::NAN, "NaN"),
            (f64::NEG_INFINITY, "-Infinity"), (1234567890123456.0, "1.234567890123456e+15"),
        ] {
            assert_eq!(double_to_text(d), s);
        }
    }

    #[test]
    fn text_input() {
        use DataType::*;
        assert_eq!(parse_text(" -42 ", Integer).unwrap(), Value::Integer(-42));
        assert_eq!(parse_text("-9223372036854775808", BigInt).unwrap(), Value::BigInt(i64::MIN));
        assert_eq!(parse_text("YE", Boolean).unwrap(), Value::Boolean(true));
        assert_eq!(parse_text("of", Boolean).unwrap(), Value::Boolean(false));
        assert_eq!(parse_text("\\x00fF 10", Bytea).unwrap(), Value::Bytea(vec![0, 255, 16]));
        assert_eq!(parse_text("a\\001\\\\", Bytea).unwrap(), Value::Bytea(vec![b'a', 1, b'\\']));
        assert_eq!(parse_text("ąę  ", Varchar(Some(2))).unwrap(), Value::Text("ąę".into()));
        for (s, t, code) in [
            ("", Integer, "22P02"), ("1.5", Integer, "22P02"), ("40000", SmallInt, "22003"),
            ("99999999999999999999", BigInt, "22003"), ("o", Boolean, "22P02"), ("", Boolean, "22P02"),
            ("1e999", Double, "22003"), ("1e-999", Double, "22003"), ("abc", Double, "22P02"),
            ("\\x1", Bytea, "22023"), ("\\9", Bytea, "22P02"), ("\\x0g", Bytea, "22023"), ("ąęć", Varchar(Some(2)), "22001"),
        ] {
            assert_eq!(parse_text(s, t).unwrap_err().sqlstate(), code, "{s:?} as {t}");
        }
    }
}
