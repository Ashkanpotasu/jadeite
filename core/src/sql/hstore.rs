//! Typ `hstore` z rozszerzenia `hstore` (0.15.0, 27e3): posortowany zbiór par (klucz tekstowy → opcjonalna wartość tekstowa).
//!
//! Klucze są trzymane bez powtórzeń w kolejności PostgreSQL (`(długość, bajty)`). Natomiast [`Ord`] i zapis klucza B+drzewa
//! ([`Hstore::push_key`]) odpowiadają `hstore_cmp` z PostgreSQL: najpierw liczba par, potem porównanie par po bajtach UTF-8
//! klucza (`as_bytes()`) i wartości (`NULL` mniejsze od każdej wartości tekstowej, potem `as_bytes()`).

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

use super::array::Array;
use super::codec::{Reader, put_varint};
use super::json::Tree;
use super::numeric::Numeric;
use super::record::Record;
use super::types::{DataType, Value};
use crate::error::{Result, sql_err};

/// Klucz w porządku kanonicznym `hstore`: najpierw długość w bajtach, potem same bajty UTF-8.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key(String);

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        key_cmp(&self.0, &other.0)
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub(crate) fn key_cmp(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.as_bytes().cmp(b.as_bytes()))
}

fn value_cmp(a: Option<&str>, b: Option<&str>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(x), Some(y)) => x.as_bytes().cmp(y.as_bytes()),
    }
}

fn no_nul(s: &str) -> Result<()> {
    if s.contains('\0') {
        return Err(sql_err("22021", "invalid byte sequence for encoding \"UTF8\": 0x00"));
    }
    Ok(())
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// Key-value map from the `hstore` extension.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Hstore {
    /// Posortowane rosnąco według `(k.len(), k.as_bytes())`, bez powtórzeń.
    pairs: Vec<(String, Option<String>)>,
}

impl Hstore {
    pub fn empty() -> Hstore {
        Hstore { pairs: Vec::new() }
    }

    /// Builds an `hstore` map; on duplicate keys the first value wins (matching PostgreSQL `hstoreUniquePairs`).
    pub fn new(pairs: Vec<(String, Option<String>)>) -> Result<Hstore> {
        let mut map: BTreeMap<Key, Option<String>> = BTreeMap::new();
        for (k, v) in pairs {
            no_nul(&k)?;
            if let Some(ref s) = v {
                no_nul(s)?;
            }
            map.entry(Key(k)).or_insert(v);
        }
        Ok(Hstore { pairs: map.into_iter().map(|(k, v)| (k.0, v)).collect() })
    }

    pub fn from_single(key: String, value: Option<String>) -> Result<Hstore> {
        no_nul(&key)?;
        if let Some(ref s) = value {
            no_nul(s)?;
        }
        Ok(Hstore { pairs: vec![(key, value)] })
    }

    pub fn len(&self) -> usize {
        self.pairs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    pub fn pairs(&self) -> &[(String, Option<String>)] {
        &self.pairs
    }

    fn position(&self, key: &str) -> std::result::Result<usize, usize> {
        self.pairs.binary_search_by(|(k, _)| key_cmp(k, key))
    }

    /// Returns `None` if absent, or `Some(value)` where `None` represents a SQL `NULL` value for the key.
    pub fn get(&self, key: &str) -> Option<Option<&str>> {
        let i = self.position(key).ok()?;
        Some(self.pairs[i].1.as_deref())
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.position(key).is_ok()
    }

    pub fn defined(&self, key: &str) -> bool {
        self.get(key).flatten().is_some()
    }

    pub fn contains(&self, sub: &Hstore) -> bool {
        sub.pairs.iter().all(|(k, v)| match self.get(k) {
            Some(mine) => mine == v.as_deref(),
            None => false,
        })
    }

    pub fn exists_any(&self, keys: &Array) -> bool {
        keys.elements().iter().any(|k| k.as_str().is_some_and(|s| self.contains_key(s)))
    }

    pub fn exists_all(&self, keys: &Array) -> bool {
        keys.elements().iter().all(|k| k.as_str().is_some_and(|s| self.contains_key(s)))
    }

    pub fn concat(&self, other: &Hstore) -> Hstore {
        let mut out = Vec::with_capacity(self.pairs.len() + other.pairs.len());
        let (mut i, mut j) = (0, 0);
        while i < self.pairs.len() && j < other.pairs.len() {
            match key_cmp(&self.pairs[i].0, &other.pairs[j].0) {
                Ordering::Less => {
                    out.push(self.pairs[i].clone());
                    i += 1;
                }
                Ordering::Greater => {
                    out.push(other.pairs[j].clone());
                    j += 1;
                }
                Ordering::Equal => {
                    out.push(other.pairs[j].clone());
                    i += 1;
                    j += 1;
                }
            }
        }
        out.extend_from_slice(&self.pairs[i..]);
        out.extend_from_slice(&other.pairs[j..]);
        Hstore { pairs: out }
    }

    pub fn delete_key(&self, key: &str) -> Hstore {
        let pairs = self.pairs.iter().filter(|(k, _)| k != key).cloned().collect();
        Hstore { pairs }
    }

    pub fn delete_keys(&self, keys: &Array) -> Hstore {
        let pairs = self.pairs.iter().filter(|(k, _)| !keys.elements().iter().any(|x| x.as_str() == Some(k.as_str()))).cloned().collect();
        Hstore { pairs }
    }

    pub fn delete_hstore(&self, other: &Hstore) -> Hstore {
        let pairs = self.pairs.iter().filter(|(k, v)| other.get(k) != Some(v.as_deref())).cloned().collect();
        Hstore { pairs }
    }

    pub fn set_key(&self, key: String, value: Option<String>) -> Result<Hstore> {
        no_nul(&key)?;
        if let Some(ref s) = value {
            no_nul(s)?;
        }
        let mut pairs = self.pairs.clone();
        match self.position(&key) {
            Ok(i) => pairs[i].1 = value,
            Err(i) => pairs.insert(i, (key, value)),
        }
        Ok(Hstore { pairs })
    }

    pub fn slice(&self, keys: &Array) -> Hstore {
        let mut pairs = Vec::new();
        for (k, v) in &self.pairs {
            if keys.elements().iter().any(|x| x.as_str() == Some(k.as_str())) {
                pairs.push((k.clone(), v.clone()));
            }
        }
        Hstore { pairs }
    }

    pub fn slice_array(&self, keys: &Array) -> Array {
        let items = keys.elements().iter().map(|k| match k.as_str().and_then(|s| self.get(s)).flatten() {
            Some(s) => Value::Text(s.to_string()),
            None => Value::Null,
        });
        let dims = keys.dims().to_vec();
        Array::with_dims(DataType::Text, dims, items.collect()).unwrap_or_else(|_| Array::new(DataType::Text, Vec::new()))
    }

    pub fn keys_array(&self) -> Array {
        Array::new(DataType::Text, self.pairs.iter().map(|(k, _)| Value::Text(k.clone())).collect())
    }

    pub fn values_array(&self) -> Array {
        Array::new(DataType::Text, self.pairs.iter().map(|(_, v)| v.clone().map_or(Value::Null, Value::Text)).collect())
    }

    pub fn to_array(&self) -> Array {
        let mut items = Vec::with_capacity(self.pairs.len() * 2);
        for (k, v) in &self.pairs {
            items.push(Value::Text(k.clone()));
            items.push(v.clone().map_or(Value::Null, Value::Text));
        }
        Array::new(DataType::Text, items)
    }

    pub fn to_matrix(&self) -> Array {
        if self.pairs.is_empty() {
            return Array::new(DataType::Text, Vec::new());
        }
        let dims = vec![super::array::Dimension { len: self.pairs.len() as u32, lower: 1 }, super::array::Dimension { len: 2, lower: 1 }];
        let items = self.to_array().into_elements();
        Array::with_dims(DataType::Text, dims, items).unwrap_or_else(|_| Array::new(DataType::Text, Vec::new()))
    }

    pub fn from_array(a: &Array) -> Result<Hstore> {
        let dims = a.dims();
        if dims.is_empty() {
            return Ok(Hstore::empty());
        }
        if dims.len() == 1 {
            if a.elements().len() % 2 != 0 {
                return Err(sql_err("2202E", "array must have even number of elements"));
            }
        } else if dims.len() == 2 {
            if dims[1].len != 2 {
                return Err(sql_err("2202E", "array must have two columns"));
            }
        } else {
            return Err(sql_err("2202E", "array must be one-dimensional or two-dimensional"));
        }
        let mut pairs = Vec::with_capacity(a.elements().len() / 2);
        for chunk in a.elements().as_chunks::<2>().0 {
            let key = match &chunk[0] {
                Value::Null => return Err(sql_err("22004", "null value not allowed for hstore key")),
                v => v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()),
            };
            let val = match &chunk[1] {
                Value::Null => None,
                v => Some(v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())),
            };
            pairs.push((key, val));
        }
        Hstore::new(pairs)
    }

    pub fn from_arrays(keys: &Array, vals: Option<&Array>) -> Result<Hstore> {
        if keys.dims().len() > 1 {
            return Err(sql_err("2202E", "arrays must be one-dimensional"));
        }
        if let Some(vals) = vals {
            if vals.dims().len() > 1 {
                return Err(sql_err("2202E", "arrays must be one-dimensional"));
            }
            if keys.elements().len() != vals.elements().len() {
                return Err(sql_err("2202E", "arrays must have same bounds"));
            }
        }
        let mut pairs = Vec::with_capacity(keys.elements().len());
        for (i, k) in keys.elements().iter().enumerate() {
            let key = match k {
                Value::Null => return Err(sql_err("22004", "null value not allowed for hstore key")),
                v => v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()),
            };
            let val = match vals.and_then(|a| a.elements().get(i)) {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())),
            };
            pairs.push((key, val));
        }
        Hstore::new(pairs)
    }

    pub fn from_record(r: &Record) -> Result<Hstore> {
        let mut pairs = Vec::with_capacity(r.values().len());
        for (name, v) in r.fields() {
            let val = match v {
                Value::Null => None,
                Value::Boolean(true) => Some("t".into()),
                Value::Boolean(false) => Some("f".into()),
                Value::Inet(a) => Some(a.full_text()),
                Value::Xml(x) => Some(x.as_str().into()),
                other => Some(other.to_string()),
            };
            pairs.push((name.to_string(), val));
        }
        Hstore::new(pairs)
    }

    pub(crate) fn to_json_tree(&self, loose: bool) -> Tree {
        let mut map = Vec::with_capacity(self.pairs.len());
        for (k, v) in &self.pairs {
            let val = match v {
                None => Tree::Null,
                Some(s) if loose => loose_json_value(s),
                Some(s) => Tree::String(s.clone()),
            };
            map.push((k.clone(), val));
        }
        Tree::object(map)
    }

    pub(crate) fn write_json(&self, out: &mut String, loose: bool) {
        out.push('{');
        for (i, (k, v)) in self.pairs.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            super::json::escape(k, out);
            out.push_str(": ");
            match v {
                None => out.push_str("null"),
                Some(s) if loose => match loose_json_value(s) {
                    Tree::Bool(b) => out.push_str(if b { "true" } else { "false" }),
                    Tree::Number(_) => out.push_str(s),
                    _ => super::json::escape(s, out),
                },
                Some(s) => super::json::escape(s, out),
            }
        }
        out.push('}');
    }

    pub(crate) fn memory_bytes(&self) -> usize {
        self.pairs.iter().map(|(k, v)| 48 + k.len() + v.as_ref().map_or(0, String::len)).sum()
    }

    /// Parses text in PostgreSQL `hstore_in` format.
    pub fn parse(s: &str) -> Result<Hstore> {
        let bad = |why: &str| sql_err("42601", format!("Syntax error near '{why}'")).with_detail(format!("Invalid input syntax for type hstore: \"{s}\"."));
        let mut chars = s.chars().peekable();
        let mut pairs = Vec::new();
        loop {
            while chars.peek().is_some_and(|c| is_ws(*c)) {
                chars.next();
            }
            if chars.peek().is_none() {
                break;
            }
            let (key, _) = parse_word(&mut chars, true, s)?;
            while chars.peek().is_some_and(|c| is_ws(*c)) {
                chars.next();
            }
            match (chars.next(), chars.next()) {
                (Some('='), Some('>')) => {}
                (Some(c), _) => return Err(bad(&c.to_string())),
                (None, _) => return Err(sql_err("42601", "Unexpected end of string")),
            }
            while chars.peek().is_some_and(|c| is_ws(*c)) {
                chars.next();
            }
            let (raw, quoted) = parse_word(&mut chars, false, s)?;
            let val = if !quoted && raw.eq_ignore_ascii_case("NULL") { None } else { Some(raw) };
            pairs.push((key, val));
            while chars.peek().is_some_and(|c| is_ws(*c)) {
                chars.next();
            }
            match chars.next() {
                None => break,
                Some(',') => {}
                Some(c) => return Err(bad(&c.to_string())),
            }
        }
        Hstore::new(pairs)
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, self.pairs.len() as u64);
        for (k, v) in &self.pairs {
            put_varint(out, k.len() as u64);
            out.extend_from_slice(k.as_bytes());
            match v {
                None => out.push(0),
                Some(s) => {
                    put_varint(out, 1);
                    put_varint(out, s.len() as u64);
                    out.extend_from_slice(s.as_bytes());
                }
            }
        }
    }

    pub(crate) fn decode(data: &[u8]) -> Option<Hstore> {
        let mut r = Reader(data);
        let n = r.len().ok()?;
        let mut pairs: Vec<(String, Option<String>)> = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            let k = r.string().ok()?;
            if k.contains('\0') {
                return None;
            }
            if let Some((prev, _)) = pairs.last()
                && key_cmp(prev, &k) != Ordering::Less
            {
                return None;
            }
            let v = match r.u8().ok()? {
                0 => None,
                1 => {
                    let s = r.string().ok()?;
                    if s.contains('\0') {
                        return None;
                    }
                    Some(s)
                }
                _ => return None,
            };
            pairs.push((k, v));
        }
        r.0.is_empty().then_some(Hstore { pairs })
    }

    /// Zapis do klucza B+drzewa: zachowuje dokładnie kolejność [`Ord`] i sam wyznacza swój koniec.
    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&(self.pairs.len() as u32).to_be_bytes());
        for (k, v) in &self.pairs {
            out.extend_from_slice(k.as_bytes());
            out.push(0);
            match v {
                None => out.push(0),
                Some(s) => {
                    out.push(1);
                    out.extend_from_slice(s.as_bytes());
                    out.push(0);
                }
            }
        }
    }
}

pub(crate) fn skip_key(r: &mut Reader) -> Option<()> {
    let n = u32::from_be_bytes(r.array().ok()?) as usize;
    for _ in 0..n {
        let k_end = r.0.iter().position(|&b| b == 0)?;
        r.0 = &r.0[k_end + 1..];
        match r.u8().ok()? {
            0 => {}
            1 => {
                let v_end = r.0.iter().position(|&b| b == 0)?;
                r.0 = &r.0[v_end + 1..];
            }
            _ => return None,
        }
    }
    Some(())
}

fn parse_word(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, is_key: bool, whole: &str) -> Result<(String, bool)> {
    let bad = |msg: &str| sql_err("42601", msg).with_detail(format!("Invalid input syntax for type hstore: \"{whole}\"."));
    match chars.peek().copied() {
        None => Err(bad("Unexpected end of string")),
        Some('"') => {
            chars.next();
            let mut out = String::new();
            loop {
                match chars.next() {
                    None => return Err(bad("Unexpected end of string")),
                    Some('"') => return Ok((out, true)),
                    Some('\\') => match chars.next() {
                        None => return Err(bad("Unexpected end of string")),
                        Some(c) => out.push(c),
                    },
                    Some(c) => out.push(c),
                }
            }
        }
        Some(c @ ('=' | '>')) => Err(bad(&format!("Syntax error near '{c}'"))),
        Some(',') if !is_key => Err(bad("Syntax error near ','")),
        Some(_) => {
            let mut out = String::new();
            while let Some(&c) = chars.peek() {
                if is_ws(c) || (!is_key && c == ',') || c == '=' || c == '>' || c == '"' {
                    break;
                }
                chars.next();
                if c == '\\' {
                    match chars.next() {
                        None => return Err(bad("Unexpected end of string")),
                        Some(ch) => out.push(ch),
                    }
                } else {
                    out.push(c);
                }
            }
            if out.is_empty() {
                let what = if is_key { "key" } else { "value" };
                return Err(bad(&format!("Unexpected end of {what}")));
            }
            Ok((out, false))
        }
    }
}

fn loose_json_value(s: &str) -> Tree {
    match s {
        "t" => Tree::Bool(true),
        "f" => Tree::Bool(false),
        _ if is_json_number(s) => s.parse::<Numeric>().map(Tree::Number).unwrap_or_else(|_| Tree::String(s.to_string())),
        _ => Tree::String(s.to_string()),
    }
}

fn is_json_number(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if b.get(i) == Some(&b'-') {
        i += 1;
    }
    match b.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => {
            i += 1;
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
        _ => return false,
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        if !b.get(i).is_some_and(u8::is_ascii_digit) {
            return false;
        }
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !b.get(i).is_some_and(u8::is_ascii_digit) {
            return false;
        }
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    i == b.len()
}

fn write_escaped(s: &str, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str("\"")?;
    for c in s.chars() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            c => fmt::Write::write_char(f, c)?,
        }
    }
    f.write_str("\"")
}

impl fmt::Display for Hstore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, (k, v)) in self.pairs.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write_escaped(k, f)?;
            f.write_str("=>")?;
            match v {
                None => f.write_str("NULL")?,
                Some(s) => write_escaped(s, f)?,
            }
        }
        Ok(())
    }
}

impl Ord for Hstore {
    fn cmp(&self, other: &Self) -> Ordering {
        self.pairs.len().cmp(&other.pairs.len()).then_with(|| {
            for ((ka, va), (kb, vb)) in self.pairs.iter().zip(&other.pairs) {
                let ord = ka.as_bytes().cmp(kb.as_bytes()).then_with(|| value_cmp(va.as_deref(), vb.as_deref()));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            Ordering::Equal
        })
    }
}

impl PartialOrd for Hstore {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
