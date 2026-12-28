//! Rozszerzenie `citext` (0.15.0, 27e1): tekst porównywany bez wielkości liter.
//!
//! Porównania, sortowanie i `LIKE` zna sam silnik ([`Collation::fold`](super::super::collation::Collation::fold)). Tu są tylko warianty funkcji
//! wbudowanych, które szukają w tekście bez wielkości liter. O tym, że to one mają policzyć wywołanie, decyduje `Binder::extension_schema`.

use super::super::array::Array;
use super::super::ast::Volatility;
use super::super::base_type::BaseKind;
use super::super::regex;
use super::super::types::{DataType, Value};
use super::{Def, Eval, Output, Rows, int, text};
use crate::error::Result;

const TEXT: DataType = DataType::Text;
const INT: DataType = DataType::Integer;
const CITEXT: DataType = DataType::Base(BaseKind::Citext);

/// Nazwy z [`FUNCTIONS`]; każda jest też funkcją wbudowaną.
pub const OVERLOADS: [&str; 9] = [
    "regexp_match", "regexp_matches", "regexp_replace", "regexp_split_to_array", "regexp_split_to_table", "replace", "split_part", "strpos", "translate",
];

pub const FUNCTIONS: &[Def] = &[
    Def::new("regexp_match", "regexp_match", &[("string", CITEXT), ("pattern", CITEXT)], TEXT.array_of(), first_match),
    Def::new("regexp_match_flags", "regexp_match", &[("string", CITEXT), ("pattern", CITEXT), ("flags", TEXT)], TEXT.array_of(), first_match),
    rows("regexp_matches", "regexp_matches", &[("string", CITEXT), ("pattern", CITEXT)], TEXT.array_of(), matches),
    rows("regexp_matches_flags", "regexp_matches", &[("string", CITEXT), ("pattern", CITEXT), ("flags", TEXT)], TEXT.array_of(), matches),
    Def::new("regexp_replace", "regexp_replace", &[("string", CITEXT), ("pattern", CITEXT), ("replacement", TEXT)], TEXT, |v| {
        regex::replace(text(v, 0), text(v, 1), text(v, 2), "i").map(Value::Text)
    }),
    Def::new("regexp_replace_flags", "regexp_replace", &[("string", CITEXT), ("pattern", CITEXT), ("replacement", TEXT), ("flags", TEXT)], TEXT, |v| {
        regex::replace(text(v, 0), text(v, 1), text(v, 2), &flags(v, 3)).map(Value::Text)
    }),
    Def::new("regexp_split_to_array", "regexp_split_to_array", &[("string", CITEXT), ("pattern", CITEXT)], TEXT.array_of(), |v| pieces(v).map(array)),
    Def::new("regexp_split_to_array_flags", "regexp_split_to_array", &[("string", CITEXT), ("pattern", CITEXT), ("flags", TEXT)], TEXT.array_of(), |v| {
        pieces(v).map(array)
    }),
    rows("regexp_split_to_table", "regexp_split_to_table", &[("string", CITEXT), ("pattern", CITEXT)], TEXT, split_rows),
    rows("regexp_split_to_table_flags", "regexp_split_to_table", &[("string", CITEXT), ("pattern", CITEXT), ("flags", TEXT)], TEXT, split_rows),
    // jak w PostgreSQL: trzeci argument jest wzorcem zamiany, więc `\&` znaczy znaleziony tekst
    Def::new("replace", "replace", &[("", CITEXT), ("", CITEXT), ("", CITEXT)], TEXT, |v| {
        regex::replace(text(v, 0), &literal(text(v, 1)), text(v, 2), "gi").map(Value::Text)
    }),
    // inaczej niż wariant dla `text`: kawałek, którego nie ma, to NULL, a ujemny numer nie liczy od końca
    Def::new("split_part", "split_part", &[("", CITEXT), ("", CITEXT), ("", INT)], TEXT, |v| {
        let list = regex::split(text(v, 0), &literal(text(v, 1)), "i")?;
        let at = usize::try_from(int(v, 2)).ok().and_then(|n| n.checked_sub(1));
        Ok(at.and_then(|i| list.into_iter().nth(i)).map_or(Value::Null, Value::Text))
    }),
    Def::new("strpos", "strpos", &[("", CITEXT), ("", CITEXT)], INT, |v| {
        let (s, wanted) = (lower(text(v, 0)), lower(text(v, 1)));
        Ok(Value::Integer(s.find(&wanted).map_or(0, |at| s[..at].chars().count() as i32 + 1)))
    }),
    Def::new("translate", "translate", &[("", CITEXT), ("", CITEXT), ("", TEXT)], TEXT, |v| {
        let to: Vec<char> = text(v, 2).chars().collect();
        let once = |s: &str, from: String| -> String {
            let from: Vec<char> = from.chars().collect();
            s.chars().filter_map(|c| from.iter().position(|f| *f == c).map_or(Some(c), |i| to.get(i).copied())).collect()
        };
        let small = once(text(v, 0), lower(text(v, 1)));
        Ok(Value::Text(once(&small, upper(text(v, 1)))))
    }),
];

const fn rows(id: &'static str, name: &'static str, args: &'static [(&'static str, DataType)], result: DataType, eval: super::RowsFn) -> Def {
    Def { id, name, args, result: Output::Set(result), volatility: Volatility::Immutable, symbol: id, strict: true, eval: Eval::Rows(eval) }
}

/// Znak po znaku, jak `lower` w PostgreSQL.
fn lower(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

fn upper(s: &str) -> String {
    s.chars().flat_map(char::to_uppercase).collect()
}

/// Opcje wyrażenia regularnego: bez wielkości liter, chyba że wśród podanych jest `c`.
fn flags(v: &[Value], i: usize) -> String {
    let given = v.get(i).and_then(Value::as_str).unwrap_or_default();
    if given.contains('c') { given.into() } else { format!("{given}i") }
}

/// Zwykły tekst jako wzorzec.
fn literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if !c.is_ascii_alphanumeric() && c != '_' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn array(list: Vec<String>) -> Value {
    Array::new(TEXT, list.into_iter().map(Value::Text).collect()).into()
}

fn pieces(v: &[Value]) -> Result<Vec<String>> {
    regex::split(text(v, 0), text(v, 1), &flags(v, 2))
}

fn split_rows(_: &mut super::Call, v: &[Value]) -> Result<Rows> {
    Ok(pieces(v)?.into_iter().map(|p| vec![Value::Text(p)]).collect())
}

fn captures(source: &str, re: &regex::Regex, m: &regex::Match) -> Value {
    let list = m.captures(source, re.ncap()).into_iter().map(|c| c.map_or(Value::Null, Value::Text));
    Array::new(TEXT, list.collect()).into()
}

fn first_match(v: &[Value]) -> Result<Value> {
    let source = text(v, 0);
    let re = regex::compile_with(text(v, 1), regex::parse_flags_no_g(&flags(v, 2))?)?;
    Ok(re.find_from(source, 0)?.map_or(Value::Null, |m| captures(source, &re, &m)))
}

fn matches(_: &mut super::Call, v: &[Value]) -> Result<Rows> {
    let source = text(v, 0);
    let (options, all) = regex::parse_flags(&flags(v, 2))?;
    let re = regex::compile_with(text(v, 1), options)?;
    let found = if all { re.find_all_from(source, 0)? } else { re.find_from(source, 0)?.into_iter().collect() };
    Ok(found.iter().map(|m| vec![captures(source, &re, m)]).collect())
}
