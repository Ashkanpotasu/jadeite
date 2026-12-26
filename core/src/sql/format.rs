//! Funkcje formatowania PostgreSQL: `to_char`, `to_date`, `to_timestamp` i `format`.
//! Tutaj `format`; liczby: `format/number.rs`; daty, czas i interwały: `format/pattern.rs` (podział wzorca), `format/moment.rs` (zapis),
//! `format/input.rs` (czytanie). Strefa sesji to zawsze UTC, nazwy dni i miesięcy są po angielsku (locale C).
//! Wyniki sprawdzone z prawdziwym PostgreSQL przez CI (`tests/data/postgres/{format,to_char,to_timestamp}.sql`).

mod input;
pub(super) mod moment;
pub(super) mod number;
mod pattern;

pub use input::{Moment, Template, to_date, to_timestamp};
pub use moment::to_char_moment;
pub use number::to_char_number;

use super::types::Value;
use crate::error::{Result, sql_err};

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];

#[derive(Clone, Copy, PartialEq)]
enum Case { Upper, Lower, Title }

fn case_of(s: &str) -> Case {
    // tylko litery – kropki w `A.M.`/`p.m.` nie psują rozpoznania wielkości
    let letters: Vec<char> = s.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.iter().all(|c| c.is_lowercase()) {
        Case::Lower
    } else if letters.first().is_some_and(|c| c.is_uppercase()) && letters[1..].iter().all(|c| c.is_lowercase()) {
        Case::Title
    } else {
        Case::Upper
    }
}

fn apply_case(s: &str, case: Case) -> String {
    match case {
        Case::Upper => s.to_uppercase(),
        Case::Lower => s.to_lowercase(),
        Case::Title => {
            let mut chars = s.chars();
            match chars.next() {
                Some(f) => f.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase(),
                None => String::new(),
            }
        }
    }
}

fn roman(mut n: i64) -> String {
    const TABLE: [(i64, &str); 13] = [
        (1000, "M"), (900, "CM"), (500, "D"), (400, "CD"), (100, "C"), (90, "XC"), (50, "L"),
        (40, "XL"), (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I"),
    ];
    let mut out = String::new();
    for (v, s) in TABLE {
        while n >= v {
            out.push_str(s);
            n -= v;
        }
    }
    out
}

pub fn to_timestamp_epoch(seconds: f64) -> Result<i64> {
    if seconds.is_nan() {
        return Err(sql_err("22008", "timestamp cannot be NaN"));
    }
    if seconds.is_infinite() {
        return Ok(super::datetime::infinity(seconds < 0.0));
    }
    let us = (seconds * 1e6).round_ties_even() as i64;
    super::datetime::check_timestamp(us)
}

// ---------------------------------------------------------------- format()

/// Tekst wartości jak w `concat`: boolean to `t`/`f` (nie `true`/`false`), `char(n)` ze spacjami.
pub(super) fn piece(v: &Value) -> String {
    match v {
        Value::Boolean(b) => if *b { "t" } else { "f" }.to_string(),
        Value::Char(s) => s.clone(),
        v => v.to_string(),
    }
}

/// Tekst jako literał SQL.
pub(super) fn quote_literal(s: &str) -> String {
    let s = s.replace('\'', "''");
    if s.contains('\\') { format!("E'{}'", s.replace('\\', "\\\\")) } else { format!("'{s}'") }
}

/// Limit długości wyniku `format()` (chroni przed OOM przy `%999999999s`).
const MAX_FORMAT_LEN: usize = 16 * 1024 * 1024;

pub fn format(fmt: &str, args: &[Value]) -> Result<String> {
    let mut out = String::new();
    let mut rest = fmt;
    // numer następnego argumentu; po `%3$s` zwykłe `%s` bierze czwarty, jak w PostgreSQL
    let mut next = 0;
    while let Some(at) = rest.find('%') {
        check_length(out.len().saturating_add(at))?;
        out += &rest[..at];
        rest = &rest[at + 1..];
        if let Some(tail) = rest.strip_prefix('%') {
            out.push('%');
            rest = tail;
            continue;
        }
        let spec = Spec::parse(&mut rest)?;
        let (mut left, mut width) = (spec.left, spec.width);
        if let Some(position) = spec.width_from {
            let v = argument(args, position, &mut next)?;
            let n: i32 = match v {
                Value::Null => 0,
                v => piece(v).trim().parse().map_err(|_| sql_err("22P02", format!("invalid input syntax for type integer: \"{}\"", piece(v))))?,
            };
            left |= n < 0;
            width = n.unsigned_abs() as usize;
        }
        let v = argument(args, spec.position, &mut next)?;
        let text = match (spec.conversion, v) {
            ('s', Value::Null) => String::new(),
            ('I', Value::Null) => return Err(sql_err("22004", "null values cannot be formatted as an SQL identifier")),
            ('L', Value::Null) => "NULL".to_string(),
            ('s', v) => piece(v),
            ('I', v) => super::parser::quote_ident_strict(&piece(v)),
            (_, v) => quote_literal(&piece(v)),
        };
        let pad = width.saturating_sub(text.chars().count());
        check_length(out.len().saturating_add(text.len()).saturating_add(pad))?;
        if !left {
            out.extend(std::iter::repeat_n(' ', pad));
        }
        out += &text;
        if left {
            out.extend(std::iter::repeat_n(' ', pad));
        }
    }
    check_length(out.len().saturating_add(rest.len()))?;
    out += rest;
    Ok(out)
}

fn check_length(n: usize) -> Result<()> {
    if n > MAX_FORMAT_LEN { Err(sql_err("54000", "format() output exceeds maximum length")) } else { Ok(()) }
}

/// Argument o podanym numerze (od 0) albo następny w kolejności.
fn argument<'a>(args: &'a [Value], position: Option<usize>, next: &mut usize) -> Result<&'a Value> {
    let at = position.unwrap_or(*next);
    *next = at + 1;
    args.get(at).ok_or_else(|| sql_err("22023", "too few arguments for format()"))
}

/// `%[n$][-][szerokość | * | *n$]rodzaj`
struct Spec {
    position: Option<usize>,
    left: bool,
    width: usize,
    /// Szerokość podana argumentem: `*` (następnym) albo `*n$`.
    width_from: Option<Option<usize>>,
    conversion: char,
}

impl Spec {
    fn parse(rest: &mut &str) -> Result<Spec> {
        let mut spec = Spec { position: None, left: false, width: 0, width_from: None, conversion: 's' };
        let number = take_number(rest)?;
        match number {
            Some(n) if rest.starts_with('$') => {
                *rest = &rest[1..];
                spec.position = Some(index(n)?);
            }
            Some(n) => spec.width = n,
            None => {}
        }
        if number.is_none() || spec.position.is_some() {
            while let Some(tail) = rest.strip_prefix('-') {
                spec.left = true;
                *rest = tail;
            }
            if let Some(tail) = rest.strip_prefix('*') {
                *rest = tail;
                spec.width_from = Some(match take_number(rest)? {
                    Some(n) => {
                        *rest = rest.strip_prefix('$').ok_or_else(|| sql_err("22023", "width argument position must be ended by \"$\""))?;
                        Some(index(n)?)
                    }
                    None => None,
                });
            } else if let Some(n) = take_number(rest)? {
                spec.width = n;
            }
        }
        let c = rest.chars().next().ok_or_else(|| {
            sql_err("22023", "unterminated format() type specifier").with_hint("For a single \"%\" use \"%%\".")
        })?;
        if !matches!(c, 's' | 'I' | 'L') {
            return Err(sql_err("22023", format!("unrecognized format() type specifier \"{c}\"")).with_hint("For a single \"%\" use \"%%\"."));
        }
        *rest = &rest[c.len_utf8()..];
        spec.conversion = c;
        Ok(spec)
    }
}

fn index(n: usize) -> Result<usize> {
    n.checked_sub(1).ok_or_else(|| sql_err("22023", "format specifies argument 0, but arguments are numbered from 1"))
}

fn take_number(rest: &mut &str) -> Result<Option<usize>> {
    let end = rest.bytes().position(|b| !b.is_ascii_digit()).unwrap_or(rest.len());
    let (digits, tail) = rest.split_at(end);
    if digits.is_empty() {
        return Ok(None);
    }
    *rest = tail;
    match digits.parse::<i32>() {
        Ok(n) => Ok(Some(n as usize)),
        Err(_) => Err(sql_err("22003", "number is out of range")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roman_numbers() {
        assert_eq!([4, 9, 1994, 2024, 3999].map(roman), ["IV", "IX", "MCMXCIV", "MMXXIV", "MMMCMXCIX"]);
    }
}
