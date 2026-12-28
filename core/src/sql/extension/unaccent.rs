//! `unaccent` (27d2): słownik pełnego tekstu, który usuwa znaki diakrytyczne, i funkcja robiąca to samo z dowolnym tekstem.
//!
//! PostgreSQL ma gotowy plik z regułami. My liczymy je sami przy `CREATE EXTENSION`: litera ze znakami i ligatura wynikają z rozkładu Unicode, a znaki,
//! które się nie rozkładają (`ł`, `ø`, `№`), bierzemy z małej tabeli z danych Unicode CLDR (`latin-ascii.rules`, robi ją `scripts/latin-ascii.py`).
//! Wynik jest ten sam co w PostgreSQL 19, bo jego plik powstaje z tych samych danych.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use icu_normalizer::DecomposingNormalizerBorrowed;

use super::super::ast::Volatility;
use super::super::oid::RegKind;
use super::super::tsobject;
use super::super::types::{DataType, Value};
use super::{Def, Eval, Output, Rows, RowsFn, text};
use crate::error::Result;

pub const NAME: &str = "unaccent";
const TEXT: DataType = DataType::Text;

pub const FUNCTIONS: &[Def] = &[
    function("unaccent_dict", &[("", DataType::Reg(RegKind::Dictionary)), ("", TEXT)], |_, v| {
        let Value::Reg(r) = &v[0] else { return Ok(vec![vec![Value::Null]]) };
        apply(r.oid, text(v, 1))
    }),
    function("unaccent", &[("", TEXT)], |call, v| apply(tsobject::unaccent_dictionary(&call.function.schema)?, text(v, 0))),
];

const fn function(id: &'static str, args: &'static [(&'static str, DataType)], eval: RowsFn) -> Def {
    Def { id, name: NAME, args, result: Output::Value(TEXT), volatility: Volatility::Stable, symbol: "unaccent_dict", strict: true, eval: Eval::Rows(eval) }
}

/// Pierwszy leksem z odpowiedzi słownika, a gdy słowa nie zna, sam tekst.
fn apply(dictionary: u32, word: &str) -> Result<Rows> {
    let answer = tsobject::engine(dictionary)?.answer(word);
    let first = answer.and_then(|l| l.into_iter().next()).map_or_else(|| word.to_string(), |l| l.word);
    Ok(vec![vec![Value::Text(first)]])
}

/// Zamiany tekstu na tekst; wygrywa najdłuższe dopasowanie.
#[derive(Debug, Default)]
pub struct Unaccent {
    map: HashMap<Box<str>, Box<str>>,
    /// Najdłuższe źródło w bajtach.
    longest: usize,
    /// Czy któreś źródło zaczyna się od znaku ASCII? Zwykle nie, więc takie znaki można przepisać bez szukania.
    ascii: bool,
}

impl Unaccent {
    /// Linie `co na_co`. Samo `co` znika, a wynik ze spacjami jest w cudzysłowie. Złe linie są pomijane.
    pub fn parse<'a>(lines: impl Iterator<Item = &'a str>) -> Unaccent {
        let mut out = Unaccent::default();
        for (from, to) in lines.filter_map(|l| rule(l).ok().flatten()) {
            out.longest = out.longest.max(from.len());
            out.ascii |= from.starts_with(|c: char| c.is_ascii());
            // z powtórzonych liczy się pierwsza
            out.map.entry(from.into()).or_insert_with(|| to.into());
        }
        out
    }

    /// Ostrzeżenia o liniach, które [`Unaccent::parse`] pominie.
    pub fn problems<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<&'static str> {
        let mut seen = HashMap::new();
        let check = |l| match rule(l) {
            Err(problem) => Some(problem),
            Ok(None) => None,
            Ok(Some((from, _))) => match seen.entry(from) {
                Entry::Occupied(_) => Some("duplicate source strings, first one will be used"),
                Entry::Vacant(e) => {
                    e.insert(());
                    None
                }
            },
        };
        lines.filter_map(check).collect()
    }

    /// Tekst po zamianach; `None` = nic się nie zmieniło.
    pub fn replace(&self, word: &str) -> Option<String> {
        let mut out: Option<String> = None;
        let mut at = 0;
        while let Some(c) = word[at..].chars().next() {
            let rest = &word[at..];
            let longest = if c.is_ascii() && !self.ascii { 0 } else { self.longest.min(rest.len()) };
            let longest = (1..=longest).rev().filter(|n| rest.is_char_boundary(*n));
            match longest.into_iter().find_map(|n| self.map.get(&rest[..n]).map(|to| (n, to))) {
                Some((n, to)) => {
                    out.get_or_insert_with(|| word[..at].to_string()).push_str(to);
                    at += n;
                }
                None => {
                    if let Some(o) = &mut out {
                        o.push(c);
                    }
                    at += c.len_utf8();
                }
            }
        }
        out
    }
}

/// Jedna linia reguł: `Ok(None)` = pusta, `Err` = treść ostrzeżenia z PostgreSQL.
fn rule(line: &str) -> std::result::Result<Option<(&str, String)>, &'static str> {
    let space = |c: char| c.is_ascii_whitespace() || c == '\u{b}';
    let line = line.trim_matches(space);
    let Some(end) = line.find(space) else {
        return Ok((!line.is_empty()).then(|| (line, String::new())));
    };
    let (from, to) = (&line[..end], line[end..].trim_start_matches(space));
    let too_many = "invalid syntax: more than two strings in unaccent rule";
    let Some(quoted) = to.strip_prefix('"') else {
        return if to.contains(space) { Err(too_many) } else { Ok(Some((from, to.into()))) };
    };
    let mut out = String::new();
    let mut chars = quoted.chars();
    loop {
        match chars.next() {
            None => return Err("invalid syntax: unfinished quoted string in unaccent rule"),
            Some('"') if chars.as_str().starts_with('"') => {
                chars.next();
                out.push('"');
            }
            Some('"') if chars.as_str().trim_matches(space).is_empty() => return Ok(Some((from, out))),
            Some('"') => return Err(too_many),
            Some(c) => out.push(c),
        }
    }
}

/// Litery, na które zamieniamy inne: łacińskie i greckie bez znaków.
fn is_plain(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, '\u{391}'..='\u{3a9}' | '\u{3b1}'..='\u{3c9}')
}

/// Znaki łączące, które można usunąć.
fn is_removed(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{362}' | '\u{20dd}'..='\u{20e0}' | '\u{20e2}'..='\u{20e4}')
}

/// Czy to znak, którego nie zamieniamy według rozkładu, choć go ma? Tak samo robi PostgreSQL.
fn is_kept(c: char) -> bool {
    match c {
        // litery w kółkach i kwadratach to symbole, a cyfry rzymskie to liczby (są w tabeli)
        '\u{2160}'..='\u{2188}' | '\u{24b6}'..='\u{24e9}' | '\u{1f130}'..='\u{1f189}' => true,
        // rozkład idzie przez inny wariant litery (ϑ, ϒ, ſ)
        '\u{3d3}' | '\u{3d4}' | '\u{1e9b}' => true,
        // to samo w matematycznych literach greckich: pięć krojów po 58 znaków
        '\u{1d6a8}'..='\u{1d7c9}' => matches!((c as u32 - 0x1d6a8) % 58, 17 | 52..=57),
        _ => false,
    }
}

/// Wbudowane reguły w zapisie pliku `unaccent.rules`.
pub fn rules() -> String {
    let nfkd = DecomposingNormalizerBorrowed::new_nfkd();
    let mut out = String::new();
    let mut buffer = [0; 4];
    // dalej są tylko płaszczyzny bez liter z rozkładem na łacińskie i greckie
    for c in ('\u{a0}'..='\u{1ffff}').filter(|c| c.is_alphabetic() && !is_kept(*c)) {
        let parts = nfkd.normalize(c.encode_utf8(&mut buffer));
        let plain: String = parts.chars().filter(|p| is_plain(*p)).collect();
        let whole = parts.chars().next().is_some_and(is_plain) && parts.chars().all(|p| is_plain(p) || is_combining(p));
        if whole && !is_plain(c) {
            out.extend([c, '\t']);
            out.push_str(&plain);
            out.push('\n');
        }
    }
    for c in ('\u{300}'..='\u{20e4}').filter(|c| is_removed(*c)) {
        out.extend([c, '\n']);
    }
    // z PostgreSQL: rosyjskie Ё i stopnie
    out.push_str("Ё\tЕ\nё\tе\n℃\t°C\n℉\t°F\n");
    // pierwsza linia to informacja o źródle
    out.extend(include_str!("latin-ascii.rules").split_inclusive('\n').skip(1));
    out
}

/// Znak łączący: sam nie ma rozkładu, a z literą tworzy inny znak albo stoi za nią w rozkładzie.
fn is_combining(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_rules() {
        let text = rules();
        if let Ok(path) = std::env::var("JADEITE_UNACCENT_RULES") {
            std::fs::write(path, &text).unwrap();
        }
        assert!(Unaccent::problems(text.lines()).is_empty());
        // tyle ma PostgreSQL 19 (Unicode 17, CLDR 48); nowsze Unicode może dodać litery
        assert!((2662..2700).contains(&text.lines().count()));
        let u = Unaccent::parse(text.lines());
        let one = |s: &str| u.replace(s);
        assert_eq!(one("Zażółć gęślą jaźń").as_deref(), Some("Zazolc gesla jazn"));
        assert_eq!(one("½ ﬃ ㎞ 𝐀 Ǻ ᾧ ″").as_deref(), Some(" 1/2 ffi km A A ω \""));
        assert_eq!(one("e\u{301}\u{20dd}").as_deref(), Some("e"));
        assert_eq!(one("Kot Ⓐ ϓ 𝛝 漢字"), None);
        assert_eq!(one(""), None);
    }

    #[test]
    fn rule_syntax() {
        let lines = "ab  X\r\n a \n\nabc \"1 \"\"2\"\"\"  \nx y z\nx \"y\nx \"y\"z\na q\nb \"\"\n";
        assert_eq!(Unaccent::problems(lines.lines()).len(), 4);
        let u = Unaccent::parse(lines.split('\n'));
        assert_eq!(u.replace("abcabaż-x").as_deref(), Some("1 \"2\"Xż-x"));
        assert_eq!(u.replace("b").as_deref(), Some(""));
        assert_eq!(u.replace("x"), None);
    }
}
