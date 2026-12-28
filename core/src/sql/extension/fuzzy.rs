//! Rozszerzenie `fuzzystrmatch` (0.15.0, 27d1): porównywanie słów według pisowni (odległość Levenshteina) i brzmienia (soundex, metaphone).

use super::super::array::Array;
use super::super::types::{DataType, Value};
use super::{Def, dmetaphone, int, sound, text};
use crate::error::{Result, sql_err};

const TEXT: DataType = DataType::Text;
const INT: DataType = DataType::Integer;

pub const FUNCTIONS: &[Def] = &[
    Def::new("levenshtein", "levenshtein", &[("", TEXT), ("", TEXT)], INT, |v| distance(v, [1; 3], None)),
    Def::new("levenshtein_with_costs", "levenshtein", &[("", TEXT), ("", TEXT), ("", INT), ("", INT), ("", INT)], INT, |v| distance(v, costs(v), None)),
    Def::new("levenshtein_less_equal", "levenshtein_less_equal", &[("", TEXT), ("", TEXT), ("", INT)], INT, |v| distance(v, [1; 3], Some(int(v, 2)))),
    Def::new("levenshtein_less_equal_with_costs", "levenshtein_less_equal", &[("", TEXT), ("", TEXT), ("", INT), ("", INT), ("", INT), ("", INT)], INT, |v| {
        distance(v, costs(v), Some(int(v, 5)))
    }),
    Def::new("metaphone", "metaphone", &[("", TEXT), ("", INT)], TEXT, |v| sound::metaphone(text(v, 0), int(v, 1)).map(Value::Text)),
    Def::new("soundex", "soundex", &[("", TEXT)], TEXT, |v| Ok(Value::Text(sound::soundex(text(v, 0))))),
    Def { symbol: "soundex", ..Def::new("text_soundex", "text_soundex", &[("", TEXT)], TEXT, |v| Ok(Value::Text(sound::soundex(text(v, 0))))) },
    Def::new("difference", "difference", &[("", TEXT), ("", TEXT)], INT, |v| Ok(Value::Integer(sound::difference(text(v, 0), text(v, 1))))),
    Def::new("dmetaphone", "dmetaphone", &[("", TEXT)], TEXT, |v| Ok(Value::Text(dmetaphone::codes(text(v, 0)).0))),
    Def::new("dmetaphone_alt", "dmetaphone_alt", &[("", TEXT)], TEXT, |v| Ok(Value::Text(dmetaphone::codes(text(v, 0)).1))),
    Def::new("daitch_mokotoff", "daitch_mokotoff", &[("", TEXT)], TEXT.array_of(), |v| {
        let codes = sound::daitch_mokotoff(text(v, 0));
        // słowo bez żadnej litery nie ma kodu
        Ok(if codes.is_empty() { Value::Null } else { Value::Array(Box::new(Array::new(TEXT, codes.into_iter().map(Value::Text).collect()))) })
    }),
];

/// Najdłuższy napis: czas rośnie z iloczynem długości.
const MAX_LENGTH: usize = 255;

/// Koszty wstawienia, usunięcia i zamiany litery.
fn costs(v: &[Value]) -> [i64; 3] {
    [2, 3, 4].map(|i| i64::from(int(v, i)))
}

/// Odległość między argumentami 0 i 1. Gdy przekracza nieujemny `limit`, wynikiem jest `limit + 1`.
fn distance(v: &[Value], costs: [i64; 3], limit: Option<i32>) -> Result<Value> {
    let (a, b) = (text(v, 0), text(v, 1));
    let limit = limit.filter(|l| *l >= 0).map(i64::from);
    let d = match a.is_ascii() && b.is_ascii() {
        true => edits(a.as_bytes(), b.as_bytes(), costs, limit)?,
        false => edits(&a.chars().collect::<Vec<_>>(), &b.chars().collect::<Vec<_>>(), costs, limit)?,
    };
    i32::try_from(d).map(Value::Integer).map_err(|_| sql_err("22003", "levenshtein distance out of range"))
}

fn edits<T: PartialEq>(from: &[T], to: &[T], [insert, delete, replace]: [i64; 3], limit: Option<i64>) -> Result<i64> {
    let (n, m) = (from.len() as i64, to.len() as i64);
    if n == 0 || m == 0 {
        return Ok(m * insert + n * delete);
    }
    if from.len() > MAX_LENGTH || to.len() > MAX_LENGTH {
        return Err(sql_err("22023", format!("levenshtein argument exceeds maximum length of {MAX_LENGTH} characters")));
    }
    // sama różnica długości wymaga co najmniej tylu wstawień albo usunięć
    let least = if m > n { (m - n) * insert } else { (n - m) * delete };
    if let Some(l) = limit.filter(|l| least > *l) {
        return Ok(l + 1);
    }
    // `row[i]` = koszt zamiany pierwszych `i` liter `from` w dotychczasową część `to`
    let mut row = [0; MAX_LENGTH + 1];
    for (i, x) in row[..=from.len()].iter_mut().enumerate() {
        *x = i as i64 * delete;
    }
    for t in to {
        let mut diagonal = row[0];
        row[0] += insert;
        let mut left = row[0];
        for (f, x) in from.iter().zip(&mut row[1..]) {
            let same = diagonal + if f == t { 0 } else { replace };
            diagonal = *x;
            left = same.min(diagonal + insert).min(left + delete);
            *x = left;
        }
    }
    let d = row[from.len()];
    Ok(limit.map_or(d, |l| d.min(l + 1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wprost z definicji: najtańsza z trzech ostatnich zmian.
    fn slow(a: &[u8], b: &[u8], c: [i64; 3]) -> i64 {
        match (a.split_last(), b.split_last()) {
            (None, _) => b.len() as i64 * c[0],
            (_, None) => a.len() as i64 * c[1],
            (Some((x, a0)), Some((y, b0))) => (slow(a0, b0, c) + if x == y { 0 } else { c[2] }).min(slow(a, b0, c) + c[0]).min(slow(a0, b, c) + c[1]),
        }
    }

    #[test]
    fn distances_match_the_definition() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for _ in 0..400 {
            let mut word = || (0..next(6)).map(|_| b'a' + next(3) as u8).collect::<Vec<_>>();
            let (a, b) = (word(), word());
            let c = [next(5) as i64, next(5) as i64, next(5) as i64];
            let want = slow(&a, &b, c);
            assert_eq!(edits(&a, &b, c, None).unwrap(), want, "{a:?} {b:?} {c:?}");
            let limit = next(8) as i64;
            if !a.is_empty() && !b.is_empty() {
                assert_eq!(edits(&a, &b, c, Some(limit)).unwrap(), want.min(limit + 1), "{a:?} {b:?} {c:?} {limit}");
            }
        }
    }
}
