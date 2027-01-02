//! JSON jak w PostgreSQL: typ `json` (sprawdzony tekst, zachowany co do znaku) i `jsonb`
//! (postać binarna: klucze posortowane i bez powtórzeń, liczby jako `NUMERIC`).
//!
//! Postać binarna `jsonb` (część formatu pliku!):
//! ```text
//! wartość := typ u8, treść
//!   0 null | 1 false | 2 true
//!   3 liczba:  Numeric::encode
//!   4 tekst:   [długość varint][UTF-8]
//!   5 tablica: [n varint][n × koniec elementu u32][elementy]
//!   6 obiekt:  [n varint][n × koniec klucza u32][n × koniec wartości u32][klucze UTF-8][wartości]
//! ```
//! Końce liczone są od początku obszaru elementów (kluczy, wartości), więc każdy element jest
//! samodzielną wartością `jsonb` – operator `->` po prostu kopiuje jego bajty. Klucze są
//! posortowane jak w PostgreSQL (najpierw krótsze, potem po bajtach), więc pole znajduje się
//! wyszukiwaniem binarnym, bez czytania reszty dokumentu.
//!
//! Wartość czytana z pliku jest najpierw w całości sprawdzana ([`Jsonb::from_stored`]); dalszy
//! kod może więc polegać na jej poprawności.

use std::cmp::Ordering;
use std::fmt::{self, Write as _};
use std::str::FromStr;
use std::sync::Arc;

use super::codec::{Reader, put_varint};
use super::numeric::Numeric;
use super::record::Record;
use super::types::Value;
use crate::error::{Error, Result, SqlError};

const T_NULL: u8 = 0;
const T_FALSE: u8 = 1;
const T_TRUE: u8 = 2;
const T_NUMBER: u8 = 3;
const T_STRING: u8 = 4;
const T_ARRAY: u8 = 5;
const T_OBJECT: u8 = 6;

/// Najgłębsze zagnieżdżenie dokumentu (ochrona stosu; PostgreSQL ma tu limit stosu).
const MAX_DEPTH: usize = 1000;

pub(crate) fn err(code: &'static str, message: impl Into<String>, detail: Option<String>) -> Error {
    let mut e = SqlError::new(code, message);
    e.detail = detail;
    Error::Sql(Box::new(e))
}

fn invalid(detail: impl Into<String>) -> Error {
    err("22P02", "invalid input syntax for type json", Some(detail.into()))
}

fn ended() -> Error {
    invalid("The input string ended unexpectedly.")
}

fn nul_escape() -> Error {
    err("22P05", "unsupported Unicode escape sequence", Some("\\u0000 cannot be converted to text.".into()))
}

/// Kolejność kluczy obiektu `jsonb`: najpierw krótsze, potem po bajtach.
pub(crate) fn key_cmp(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.as_bytes().cmp(b.as_bytes()))
}

// ---------------------------------------------------------------- typy publiczne

/// Binary JSON (`jsonb`) value formatted with sorted, deduplicated keys like PostgreSQL.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Jsonb(Arc<[u8]>);

impl Jsonb {
    /// Parses JSON text into `jsonb` (syntax errors use SQLSTATE `22P02`).
    pub fn parse(text: &str) -> Result<Jsonb> {
        let parsed = parse(text)?;
        Ok(tree(text, parsed)?.encode())
    }

    /// Wartość z pliku: `None`, gdy bajty nie są poprawną postacią binarną.
    pub(crate) fn from_stored(bytes: &[u8]) -> Option<Jsonb> {
        validate(bytes, 0).then(|| Jsonb(bytes.into()))
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.0
    }

    pub(crate) fn root(&self) -> Node<'_> {
        Node(&self.0)
    }

    /// Klucz zachowujący kolejność `jsonb` (porównanie bajtów = porównanie wartości).
    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        top_key(self.root(), out);
    }
}

impl fmt::Display for Jsonb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = String::new();
        self.root().write(&mut s);
        f.write_str(&s)
    }
}

impl fmt::Debug for Jsonb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Jsonb").field(&self.to_string()).finish()
    }
}

impl FromStr for Jsonb {
    type Err = Error;
    fn from_str(s: &str) -> Result<Jsonb> {
        Jsonb::parse(s)
    }
}

/// Validated `json` value preserved verbatim (whitespace, key order, and duplicate keys retained).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Json(Arc<str>);

impl Json {
    pub fn parse(text: &str) -> Result<Json> {
        parse(text)?;
        Ok(Json(text.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Tekst z pliku (sprawdzony przy zapisie; ewentualne uszkodzenie wyjdzie przy użyciu).
    pub(crate) fn from_stored(text: String) -> Json {
        Json(text.into())
    }
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Json").field(&&*self.0).finish()
    }
}

impl FromStr for Json {
    type Err = Error;
    fn from_str(s: &str) -> Result<Json> {
        Json::parse(s)
    }
}

// ---------------------------------------------------------------- drzewo

/// Wartość JSON w pamięci – do budowania i zmieniania dokumentów.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tree {
    Null,
    Bool(bool),
    Number(Numeric),
    String(String),
    Array(Vec<Tree>),
    /// Posortowane wg [`key_cmp`], bez powtórzeń (pilnuje tego [`Tree::object`]).
    Object(Vec<(String, Tree)>),
}

impl Tree {
    pub fn number(self) -> Option<Numeric> {
        match self {
            Tree::Number(n) => Some(n),
            _ => None,
        }
    }

    /// Obiekt z par w dowolnej kolejności; przy powtórzonym kluczu wygrywa ostatnia para.
    pub fn object(mut pairs: Vec<(String, Tree)>) -> Tree {
        pairs.sort_by(|a, b| key_cmp(&a.0, &b.0)); // stabilne: powtórzenia zostają w kolejności
        let mut out: Vec<(String, Tree)> = Vec::with_capacity(pairs.len());
        for p in pairs {
            match out.last_mut() {
                Some(last) if last.0 == p.0 => *last = p,
                _ => out.push(p),
            }
        }
        Tree::Object(out)
    }

    pub fn encode(&self) -> Jsonb {
        let mut out = Vec::new();
        encode(self, &mut out);
        Jsonb(out.into())
    }
}

fn put_u32_at(out: &mut [u8], at: usize, v: usize) {
    out[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
}

fn encode(t: &Tree, out: &mut Vec<u8>) {
    match t {
        Tree::Null => out.push(T_NULL),
        Tree::Bool(b) => out.push(if *b { T_TRUE } else { T_FALSE }),
        Tree::Number(n) => {
            out.push(T_NUMBER);
            n.encode(out);
        }
        Tree::String(s) => {
            out.push(T_STRING);
            put_varint(out, s.len() as u64);
            out.extend(s.as_bytes());
        }
        Tree::Array(items) => {
            out.push(T_ARRAY);
            put_varint(out, items.len() as u64);
            let table = out.len();
            out.resize(table + 4 * items.len(), 0);
            let start = out.len();
            for (i, item) in items.iter().enumerate() {
                encode(item, out);
                let end = out.len() - start;
                put_u32_at(out, table + 4 * i, end);
            }
        }
        Tree::Object(pairs) => {
            out.push(T_OBJECT);
            let n = pairs.len();
            put_varint(out, n as u64);
            let table = out.len();
            out.resize(table + 8 * n, 0);
            let keys = out.len();
            for (i, (k, _)) in pairs.iter().enumerate() {
                out.extend(k.as_bytes());
                let end = out.len() - keys;
                put_u32_at(out, table + 4 * i, end);
            }
            let values = out.len();
            for (i, (_, v)) in pairs.iter().enumerate() {
                encode(v, out);
                let end = out.len() - values;
                put_u32_at(out, table + 4 * (n + i), end);
            }
        }
    }
}

// ---------------------------------------------------------------- parser

/// Sparsowany tekst z położeniem każdego węzła (operatory typu `json` zwracają dokładne
/// fragmenty wejścia).
pub(crate) struct Spanned {
    pub start: usize,
    pub end: usize,
    pub node: PNode,
}

pub(crate) enum PNode {
    Null,
    Bool(bool),
    Number,
    String(String),
    Array(Vec<Spanned>),
    Object(Vec<(String, Spanned)>),
}

/// Sprawdza i rozbiera tekst JSON (gramatyka RFC 8259, komunikaty jak w PostgreSQL).
pub(crate) fn parse(text: &str) -> Result<Spanned> {
    let mut p = Parser { s: text, b: text.as_bytes(), i: 0, depth: 0 };
    let v = p.value()?;
    p.ws();
    if p.i < p.b.len() {
        return Err(invalid(format!("Expected end of input, but found \"{}\".", p.token(p.i))));
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
    depth: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    /// Tekst tokenu od `at` (do komunikatu o błędzie).
    fn token(&self, at: usize) -> &str {
        let structural = |c: u8| matches!(c, b'{' | b'}' | b'[' | b']' | b',' | b':' | b'"');
        let Some(&c) = self.b.get(at) else { return "" };
        let mut end = at + self.s[at..].chars().next().map_or(1, char::len_utf8);
        if !structural(c) {
            while let Some(&c) = self.b.get(end) {
                if structural(c) || matches!(c, b' ' | b'\t' | b'\n' | b'\r') {
                    break;
                }
                end += 1;
            }
        }
        self.s.get(at..end).unwrap_or("")
    }

    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(err("54001", "stack depth limit exceeded", None));
        }
        Ok(())
    }

    /// Wartość JSON od bieżącego miejsca. Iteracyjnie, z jawnym stosem otwartych kontenerów: zagnieżdżenie
    /// (do [`MAX_DEPTH`]) nie zużywa stosu wątku wołającego – przy wywołaniu z Javy to stos wątku JVM, a jego
    /// przepełnienie kończy cały proces. Kolejność sprawdzeń (i komunikaty) jak w zwykłym parserze zstępującym.
    fn value(&mut self) -> Result<Spanned> {
        let mut open: Vec<OpenNode> = Vec::new();
        'value: loop {
            self.ws();
            let start = self.i;
            let Some(&c) = self.b.get(self.i) else { return Err(ended()) };
            let mut done = match c {
                b'[' | b'{' => {
                    self.enter()?;
                    self.i += 1;
                    self.ws();
                    let close = if c == b'[' { b']' } else { b'}' };
                    if self.b.get(self.i) == Some(&close) {
                        self.i += 1;
                        self.depth -= 1;
                        let node = if c == b'[' { PNode::Array(Vec::new()) } else { PNode::Object(Vec::new()) };
                        Spanned { start, end: self.i, node }
                    } else {
                        open.push(match c {
                            b'[' => OpenNode::Array { start, items: Vec::new() },
                            _ => OpenNode::Object { start, pairs: Vec::new(), key: self.key()? },
                        });
                        continue 'value;
                    }
                }
                _ => {
                    let node = self.scalar(c, start)?;
                    Spanned { start, end: self.i, node }
                }
            };
            // gotowa wartość trafia do kontenera nad nią; zamknięty kontener sam staje się gotową wartością
            loop {
                let Some(top) = open.pop() else { return Ok(done) };
                done = match top {
                    OpenNode::Array { start, mut items } => {
                        items.push(done);
                        self.ws();
                        match self.b.get(self.i) {
                            Some(b',') => {
                                self.i += 1;
                                open.push(OpenNode::Array { start, items });
                                continue 'value;
                            }
                            Some(b']') => self.i += 1,
                            None => return Err(ended()),
                            Some(_) => return Err(self.expected("\",\" or \"]\"")),
                        }
                        self.depth -= 1;
                        Spanned { start, end: self.i, node: PNode::Array(items) }
                    }
                    OpenNode::Object { start, mut pairs, key } => {
                        pairs.push((key, done));
                        self.ws();
                        match self.b.get(self.i) {
                            Some(b',') => {
                                self.i += 1;
                                let key = self.key()?;
                                open.push(OpenNode::Object { start, pairs, key });
                                continue 'value;
                            }
                            Some(b'}') => self.i += 1,
                            None => return Err(ended()),
                            Some(_) => return Err(self.expected("\",\" or \"}\"")),
                        }
                        self.depth -= 1;
                        Spanned { start, end: self.i, node: PNode::Object(pairs) }
                    }
                };
            }
        }
    }

    /// Klucz obiektu razem z dwukropkiem za nim.
    fn key(&mut self) -> Result<String> {
        self.ws();
        match self.b.get(self.i) {
            Some(b'"') => {}
            None => return Err(ended()),
            Some(_) => return Err(self.expected("string")),
        }
        let key = self.string()?;
        self.ws();
        match self.b.get(self.i) {
            Some(b':') => self.i += 1,
            None => return Err(ended()),
            Some(_) => return Err(self.expected("\":\"")),
        }
        Ok(key)
    }

    #[inline(never)]
    fn scalar(&mut self, c: u8, start: usize) -> Result<PNode> {
        Ok(match c {
            b'"' => PNode::String(self.string()?),
            b'-' | b'0'..=b'9' => {
                self.number()?;
                PNode::Number
            }
            _ => {
                let word = self.token(start);
                let node = match word {
                    "true" => PNode::Bool(true),
                    "false" => PNode::Bool(false),
                    "null" => PNode::Null,
                    _ if c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 => {
                        return Err(invalid(format!("Token \"{word}\" is invalid.")));
                    }
                    _ => return Err(invalid(format!("Expected JSON value, but found \"{word}\"."))),
                };
                self.i += word.len();
                node
            }
        })
    }

    /// `Expected <what>, but found "<token>".` w bieżącym miejscu.
    #[cold]
    #[inline(never)]
    fn expected(&self, what: &str) -> Error {
        invalid(format!("Expected {what}, but found \"{}\".", self.token(self.i)))
    }

    #[inline(never)]
    fn number(&mut self) -> Result<()> {
        let digits = |b: &[u8], mut i: usize| {
            while matches!(b.get(i), Some(b'0'..=b'9')) {
                i += 1;
            }
            i
        };
        let (b, start) = (self.b, self.i);
        let mut i = start + usize::from(b[start] == b'-');
        let mut ok = match b.get(i) {
            Some(b'0') => {
                i += 1;
                true
            }
            Some(b'1'..=b'9') => {
                i = digits(b, i);
                true
            }
            _ => false,
        };
        if ok && b.get(i) == Some(&b'.') {
            let d = i + 1;
            i = digits(b, d);
            ok = i > d;
        }
        if ok && matches!(b.get(i), Some(b'e' | b'E')) {
            let d = i + 1 + usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
            i = digits(b, d);
            ok = i > d;
        }
        // cyfry lub litery tuż za liczbą (`01`, `1x`) psują cały token
        if !ok || matches!(b.get(i), Some(c) if c.is_ascii_alphanumeric() || *c == b'.' || *c == b'_') {
            return Err(invalid(format!("Token \"{}\" is invalid.", self.token(start))));
        }
        self.i = i;
        Ok(())
    }

    #[inline(never)]
    fn string(&mut self) -> Result<String> {
        self.i += 1; // otwierający cudzysłów
        let mut out = String::new();
        let mut high: Option<u32> = None; // pierwsza połowa pary surogatów
        let low_expected = || invalid("Unicode low surrogate must follow a high surrogate.");
        loop {
            // ciąg zwykłych znaków naraz
            let run = self.b[self.i..].iter().position(|&c| c == b'"' || c == b'\\' || c < 0x20);
            let end = self.i + run.unwrap_or(self.b.len() - self.i);
            if end > self.i {
                if high.is_some() {
                    return Err(low_expected());
                }
                out.push_str(&self.s[self.i..end]);
                self.i = end;
            }
            let Some(&c) = self.b.get(self.i) else { return Err(ended()) };
            match c {
                b'"' => {
                    if high.is_some() {
                        return Err(low_expected());
                    }
                    self.i += 1;
                    return Ok(out);
                }
                b'\\' => {
                    let Some(&e) = self.b.get(self.i + 1) else { return Err(ended()) };
                    if e != b'u' && high.is_some() {
                        return Err(low_expected());
                    }
                    self.i += 2;
                    let simple = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let hex = self.s.get(self.i..self.i + 4).filter(|h| h.bytes().all(|c| c.is_ascii_hexdigit()));
                            let Some(hex) = hex else {
                                return Err(invalid("\"\\u\" must be followed by four hexadecimal digits."));
                            };
                            let cp = u32::from_str_radix(hex, 16).unwrap_or(0);
                            self.i += 4;
                            match (cp, high) {
                                (0xD800..=0xDBFF, Some(_)) => {
                                    return Err(invalid("Unicode high surrogate must not follow a high surrogate."));
                                }
                                (0xD800..=0xDBFF, None) => high = Some(cp),
                                (0xDC00..=0xDFFF, Some(h)) => {
                                    let c = 0x10000 + ((h - 0xD800) << 10) + (cp - 0xDC00);
                                    out.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
                                    high = None;
                                }
                                (0xDC00..=0xDFFF, None) | (_, Some(_)) => return Err(low_expected()),
                                (cp, None) => out.push(char::from_u32(cp).unwrap_or('\u{FFFD}')),
                            }
                            continue;
                        }
                        _ => {
                            let ch = self.s[self.i - 1..].chars().next().unwrap_or('?');
                            return Err(invalid(format!("Escape sequence \"\\{ch}\" is invalid.")));
                        }
                    };
                    out.push(simple);
                }
                _ => return Err(invalid(format!("Character with value 0x{c:02x} must be escaped."))),
            }
        }
    }

}

/// Otwarty kontener w iteracyjnym parserze ([`Parser::value`]).
enum OpenNode {
    Array { start: usize, items: Vec<Spanned> },
    /// `key` – klucz wartości, która jest właśnie parsowana.
    Object { start: usize, pairs: Vec<(String, Spanned)>, key: String },
}

fn no_nul(s: String) -> Result<String> {
    if s.contains('\0') { Err(nul_escape()) } else { Ok(s) }
}

/// Sparsowany tekst → drzewo `jsonb` (liczby jako `NUMERIC`, bez `\u0000`). Iteracyjnie, jak [`Parser::value`].
fn tree(text: &str, root: Spanned) -> Result<Tree> {
    /// Kontener w budowie: pozostałe elementy, gotowe drzewa i (w obiekcie) klucz bieżącego elementu.
    enum Open {
        Array(std::vec::IntoIter<Spanned>, Vec<Tree>),
        Object(std::vec::IntoIter<(String, Spanned)>, Vec<(String, Tree)>, String),
    }
    let mut open: Vec<Open> = Vec::new();
    let mut next = root;
    loop {
        // w dół: kontenery się otwierają, aż trafi się wartość prosta albo pusty kontener
        let mut ready = loop {
            match next.node {
                PNode::Array(items) => {
                    let n = items.len();
                    let mut it = items.into_iter();
                    let Some(first) = it.next() else { break Tree::Array(Vec::new()) };
                    open.push(Open::Array(it, Vec::with_capacity(n)));
                    next = first;
                }
                PNode::Object(pairs) => {
                    let n = pairs.len();
                    let mut it = pairs.into_iter();
                    let Some((k, v)) = it.next() else { break Tree::object(Vec::new()) };
                    open.push(Open::Object(it, Vec::with_capacity(n), no_nul(k)?));
                    next = v;
                }
                node => break scalar_tree(&text[next.start..next.end], node)?,
            }
        };
        // w górę: gotowe drzewo do rodzica, potem jego następny element (w dół) albo zamknięcie
        loop {
            let Some(top) = open.pop() else { return Ok(ready) };
            ready = match top {
                Open::Array(mut it, mut out) => {
                    out.push(ready);
                    if let Some(item) = it.next() {
                        open.push(Open::Array(it, out));
                        next = item;
                        break;
                    }
                    Tree::Array(out)
                }
                Open::Object(mut it, mut out, key) => {
                    out.push((key, ready));
                    if let Some((k, v)) = it.next() {
                        open.push(Open::Object(it, out, no_nul(k)?));
                        next = v;
                        break;
                    }
                    Tree::object(out)
                }
            };
        }
    }
}

#[inline(never)]
fn scalar_tree(text: &str, node: PNode) -> Result<Tree> {
    Ok(match node {
        PNode::Null => Tree::Null,
        PNode::Bool(b) => Tree::Bool(b),
        PNode::Number => Tree::Number(text.parse()?),
        PNode::String(s) => Tree::String(no_nul(s)?),
        PNode::Array(_) | PNode::Object(_) => unreachable!("kontenery obsługuje tree"),
    })
}

// ---------------------------------------------------------------- postać binarna

/// Liczba elementów, tablica końców i dane kontenera (`per` = końce na element).
fn split_container(body: &[u8], per: usize) -> Option<(usize, &[u8], &[u8])> {
    let mut r = Reader(body);
    let n = r.len().ok()?;
    let (ends, data) = r.0.split_at_checked(n.checked_mul(4 * per)?)?;
    Some((n, ends, data))
}

fn u32_at(b: &[u8], i: usize) -> usize {
    let mut x = [0u8; 4];
    x.copy_from_slice(&b[4 * i..4 * i + 4]);
    u32::from_le_bytes(x) as usize
}

/// Czy bajty są poprawną (i kanoniczną) wartością `jsonb`. Nie panikuje na żadnych danych.
fn validate(b: &[u8], depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let Some((&t, body)) = b.split_first() else { return false };
    match t {
        T_NULL | T_FALSE | T_TRUE => body.is_empty(),
        T_NUMBER => {
            let mut r = Reader(body);
            Numeric::decode(&mut r).is_ok() && r.0.is_empty()
        }
        T_STRING => {
            let mut r = Reader(body);
            matches!(r.len(), Ok(n) if n == r.0.len()) && std::str::from_utf8(r.0).is_ok_and(|s| !s.contains('\0'))
        }
        T_ARRAY => {
            let Some((n, ends, data)) = split_container(body, 1) else { return false };
            let mut prev = 0;
            for i in 0..n {
                let end = u32_at(ends, i);
                if end < prev || end > data.len() || !validate(&data[prev..end], depth + 1) {
                    return false;
                }
                prev = end;
            }
            prev == data.len()
        }
        T_OBJECT => {
            let Some((n, ends, data)) = split_container(body, 2) else { return false };
            let keys_len = if n == 0 { 0 } else { u32_at(ends, n - 1) };
            let Some((keys, values)) = data.split_at_checked(keys_len) else { return false };
            let (mut prev, mut last_key) = (0, None::<&str>);
            for i in 0..n {
                let end = u32_at(ends, i);
                if end < prev || end > keys.len() {
                    return false;
                }
                let Ok(key) = std::str::from_utf8(&keys[prev..end]) else { return false };
                if key.contains('\0') || last_key.is_some_and(|l| key_cmp(l, key) != Ordering::Less) {
                    return false;
                }
                (prev, last_key) = (end, Some(key));
            }
            let mut prev = 0;
            for i in 0..n {
                let end = u32_at(ends, n + i);
                if end < prev || end > values.len() || !validate(&values[prev..end], depth + 1) {
                    return false;
                }
                prev = end;
            }
            prev == values.len()
        }
        _ => false,
    }
}

/// Sprawdzona wartość `jsonb` (cała albo element innej).
#[derive(Clone, Copy)]
pub(crate) struct Node<'a>(&'a [u8]);

pub(crate) enum Kind<'a> {
    Null,
    Bool(bool),
    Number(&'a [u8]),
    String(&'a str),
    Array(Array<'a>),
    Object(Object<'a>),
}

#[derive(Clone, Copy)]
pub(crate) struct Array<'a> {
    pub n: usize,
    ends: &'a [u8],
    data: &'a [u8],
}

#[derive(Clone, Copy)]
pub(crate) struct Object<'a> {
    pub n: usize,
    ends: &'a [u8],
    keys: &'a [u8],
    values: &'a [u8],
}

fn span(ends: &[u8], i: usize, first: usize) -> (usize, usize) {
    let start = if i == first { 0 } else { u32_at(ends, i - 1) };
    (start, u32_at(ends, i))
}

impl<'a> Node<'a> {
    pub fn kind(self) -> Kind<'a> {
        let body = &self.0[1..];
        match self.0[0] {
            T_NULL => Kind::Null,
            T_FALSE => Kind::Bool(false),
            T_TRUE => Kind::Bool(true),
            T_NUMBER => Kind::Number(body),
            T_STRING => {
                let mut r = Reader(body);
                let _ = r.len();
                Kind::String(std::str::from_utf8(r.0).unwrap_or_default())
            }
            T_ARRAY => {
                let (n, ends, data) = split_container(body, 1).unwrap_or((0, &[], &[]));
                Kind::Array(Array { n, ends, data })
            }
            _ => {
                let (n, ends, data) = split_container(body, 2).unwrap_or((0, &[], &[]));
                let (keys, values) = data.split_at(if n == 0 { 0 } else { u32_at(ends, n - 1) });
                Kind::Object(Object { n, ends, keys, values })
            }
        }
    }

    pub fn to_jsonb(self) -> Jsonb {
        Jsonb(self.0.into())
    }

    pub fn is_scalar(self) -> bool {
        !matches!(self.0[0], T_ARRAY | T_OBJECT)
    }

    pub fn type_name(self) -> &'static str {
        match self.0[0] {
            T_NULL => "null",
            T_FALSE | T_TRUE => "boolean",
            T_NUMBER => "number",
            T_STRING => "string",
            T_ARRAY => "array",
            _ => "object",
        }
    }

    /// Tekst jak w PostgreSQL: `{"a": 1, "b": [1, 2]}`.
    pub fn write(self, out: &mut String) {
        match self.kind() {
            Kind::Null => out.push_str("null"),
            Kind::Bool(b) => out.push_str(if b { "true" } else { "false" }),
            Kind::Number(n) => {
                let _ = write!(out, "{}", number(n));
            }
            Kind::String(s) => escape(s, out),
            Kind::Array(a) => {
                out.push('[');
                for (i, e) in a.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    e.write(out);
                }
                out.push(']');
            }
            Kind::Object(o) => {
                out.push('{');
                for i in 0..o.n {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    escape(o.key(i), out);
                    out.push_str(": ");
                    o.value(i).write(out);
                }
                out.push('}');
            }
        }
    }

    pub fn text(self) -> String {
        let mut s = String::new();
        self.write(&mut s);
        s
    }

    /// `jsonb_pretty`: wcięcia po 4 spacje, jak w PostgreSQL (także pusty kontener w dwóch wierszach).
    pub fn pretty(self, out: &mut String, level: usize) {
        let indent = |out: &mut String, level: usize| {
            out.push('\n');
            out.extend(std::iter::repeat_n(' ', 4 * level));
        };
        match self.kind() {
            Kind::Array(a) => {
                out.push('[');
                for (i, e) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    indent(out, level + 1);
                    e.pretty(out, level + 1);
                }
                indent(out, level);
                out.push(']');
            }
            Kind::Object(o) => {
                out.push('{');
                for i in 0..o.n {
                    if i > 0 {
                        out.push(',');
                    }
                    indent(out, level + 1);
                    escape(o.key(i), out);
                    out.push_str(": ");
                    o.value(i).pretty(out, level + 1);
                }
                indent(out, level);
                out.push('}');
            }
            _ => self.write(out),
        }
    }

    /// `->>`: tekst bez cudzysłowów dla napisu, NULL dla `null`, inaczej zapis JSON.
    pub fn as_text(self) -> Option<String> {
        match self.kind() {
            Kind::Null => None,
            Kind::String(s) => Some(s.to_string()),
            _ => Some(self.text()),
        }
    }

    /// Wartość jako drzewo do zmian. Iteracyjnie, z jawnym stosem (jak [`Parser::value`]): głębokość dokumentu
    /// nie zużywa stosu wątku wołającego.
    pub fn to_tree(self) -> Tree {
        /// Kontener w budowie: numer bieżącego elementu i gotowe drzewa poprzednich.
        enum Open<'a> {
            Array(Array<'a>, usize, Vec<Tree>),
            Object(Object<'a>, usize, Vec<(String, Tree)>),
        }
        let mut open: Vec<Open> = Vec::new();
        let mut next = self;
        loop {
            let mut ready = match next.kind() {
                Kind::Null => Tree::Null,
                Kind::Bool(b) => Tree::Bool(b),
                Kind::Number(n) => Tree::Number(number(n)),
                Kind::String(s) => Tree::String(s.to_string()),
                Kind::Array(a) if a.n > 0 => {
                    open.push(Open::Array(a, 0, Vec::with_capacity(a.n)));
                    next = a.get(0);
                    continue;
                }
                Kind::Array(_) => Tree::Array(Vec::new()),
                Kind::Object(o) if o.n > 0 => {
                    open.push(Open::Object(o, 0, Vec::with_capacity(o.n)));
                    next = o.value(0);
                    continue;
                }
                Kind::Object(_) => Tree::Object(Vec::new()),
            };
            loop {
                let Some(top) = open.pop() else { return ready };
                ready = match top {
                    Open::Array(a, i, mut out) => {
                        out.push(ready);
                        if i + 1 < a.n {
                            next = a.get(i + 1);
                            open.push(Open::Array(a, i + 1, out));
                            break;
                        }
                        Tree::Array(out)
                    }
                    Open::Object(o, i, mut out) => {
                        out.push((o.key(i).to_string(), ready));
                        if i + 1 < o.n {
                            next = o.value(i + 1);
                            open.push(Open::Object(o, i + 1, out));
                            break;
                        }
                        Tree::Object(out)
                    }
                };
            }
        }
    }

    /// Pole obiektu.
    pub fn field(self, key: &str) -> Option<Node<'a>> {
        match self.kind() {
            Kind::Object(o) => o.find(key),
            _ => None,
        }
    }

    /// Element tablicy; ujemny numer liczy od końca.
    pub fn element(self, i: i64) -> Option<Node<'a>> {
        match self.kind() {
            Kind::Array(a) => index(i, a.n).map(|i| a.get(i)),
            _ => None,
        }
    }

    /// `#>`: kolejne pola lub elementy (element tablicy musi być liczbą).
    pub fn path(self, path: &[Option<String>]) -> Option<Node<'a>> {
        let mut n = self;
        for step in path {
            let step = step.as_deref()?;
            n = match n.kind() {
                Kind::Object(o) => o.find(step)?,
                Kind::Array(a) => index(step.trim().parse().ok()?, a.n).map(|i| a.get(i))?,
                _ => return None,
            };
        }
        Some(n)
    }
}

/// Numer elementu tablicy o `n` elementach (ujemny od końca).
fn index(i: i64, n: usize) -> Option<usize> {
    let i = if i < 0 { i.checked_add(n as i64)? } else { i };
    usize::try_from(i).ok().filter(|&i| i < n)
}

pub(crate) fn number(b: &[u8]) -> Numeric {
    Numeric::decode(&mut Reader(b)).unwrap_or_default()
}

impl<'a> Array<'a> {
    pub fn get(self, i: usize) -> Node<'a> {
        let (s, e) = span(self.ends, i, 0);
        Node(&self.data[s..e])
    }

    pub fn iter(self) -> impl Iterator<Item = Node<'a>> {
        (0..self.n).map(move |i| self.get(i))
    }
}

impl<'a> Object<'a> {
    pub fn key(self, i: usize) -> &'a str {
        let (s, e) = span(self.ends, i, 0);
        std::str::from_utf8(&self.keys[s..e]).unwrap_or_default()
    }

    pub fn value(self, i: usize) -> Node<'a> {
        let (s, e) = span(self.ends, self.n + i, self.n);
        Node(&self.values[s..e])
    }

    pub fn find(self, key: &str) -> Option<Node<'a>> {
        let (mut lo, mut hi) = (0, self.n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            match key_cmp(self.key(mid), key) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Some(self.value(mid)),
            }
        }
        None
    }
}

/// Napis JSON w cudzysłowach (znaki sterujące jako `\uXXXX`, jak w PostgreSQL).
pub(crate) fn escape(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

// ---------------------------------------------------------------- kolejność

/// Kolejność `jsonb` z PostgreSQL. Na najwyższym poziomie obiekt jest największy, a tablice
/// i wartości proste (traktowane jak tablica jednego elementu) porównuje się najpierw liczbą
/// elementów – stąd pusta tablica jest mniejsza nawet od `null`. Wewnątrz: null < napis < liczba
/// < logiczna < tablica < obiekt; kontenery najpierw liczbą elementów, potem po kolei.
fn top_key(n: Node, out: &mut Vec<u8>) {
    match n.kind() {
        Kind::Object(_) => {
            out.push(3);
            inner_key(n, out);
        }
        Kind::Array(a) => {
            out.push(2);
            out.extend((a.n as u32).to_be_bytes());
            out.push(1);
            a.iter().for_each(|e| inner_key(e, out));
        }
        _ => {
            out.push(2);
            out.extend(1u32.to_be_bytes());
            out.push(0);
            inner_key(n, out);
        }
    }
}

fn inner_key(n: Node, out: &mut Vec<u8>) {
    match n.kind() {
        Kind::Null => out.push(1),
        Kind::String(s) => {
            out.push(2);
            out.extend(s.as_bytes());
            out.push(0);
        }
        Kind::Number(b) => {
            out.push(3);
            number(b).push_key(out);
        }
        Kind::Bool(b) => out.extend([4, b as u8]),
        Kind::Array(a) => {
            out.push(5);
            out.extend((a.n as u32).to_be_bytes());
            a.iter().for_each(|e| inner_key(e, out));
        }
        Kind::Object(o) => {
            out.push(6);
            out.extend((o.n as u32).to_be_bytes());
            for i in 0..o.n {
                out.extend(o.key(i).as_bytes());
                out.push(0);
                inner_key(o.value(i), out);
            }
        }
    }
}

/// Pomija klucz z [`Jsonb::push_key`] (wpis indeksu). Uszkodzone dane dają `None`.
pub(crate) fn skip_key(r: &mut Reader, skip_number: &mut dyn FnMut(&mut Reader) -> Result<()>) -> Option<()> {
    match r.u8().ok()? {
        3 => skip_inner(r, skip_number, 0),
        2 => {
            let n = u32::from_be_bytes(r.array().ok()?);
            match r.u8().ok()? {
                0 if n == 1 => skip_inner(r, skip_number, 0),
                1 => (0..n).try_for_each(|_| skip_inner(r, skip_number, 0)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn skip_inner(r: &mut Reader, skip_number: &mut dyn FnMut(&mut Reader) -> Result<()>, depth: usize) -> Option<()> {
    if depth > MAX_DEPTH {
        return None;
    }
    let skip_string = |r: &mut Reader| {
        let n = r.0.iter().position(|&b| b == 0)?;
        r.bytes(n + 1).ok().map(drop)
    };
    match r.u8().ok()? {
        1 => Some(()),
        2 => skip_string(r),
        3 => skip_number(r).ok(),
        4 => r.u8().ok().map(drop),
        5 => {
            let n = u32::from_be_bytes(r.array().ok()?);
            (0..n).try_for_each(|_| skip_inner(r, skip_number, depth + 1))
        }
        6 => {
            let n = u32::from_be_bytes(r.array().ok()?);
            (0..n).try_for_each(|_| {
                skip_string(r)?;
                skip_inner(r, skip_number, depth + 1)
            })
        }
        _ => None,
    }
}

pub(crate) fn compare(a: &Jsonb, b: &Jsonb) -> Ordering {
    let (mut x, mut y) = (Vec::new(), Vec::new());
    a.push_key(&mut x);
    b.push_key(&mut y);
    x.cmp(&y)
}

fn scalar_eq(a: Node, b: Node) -> bool {
    match (a.kind(), b.kind()) {
        (Kind::String(x), Kind::String(y)) => x == y,
        _ => {
            let (mut x, mut y) = (Vec::new(), Vec::new());
            inner_key(a, &mut x);
            inner_key(b, &mut y);
            x == y
        }
    }
}

// ---------------------------------------------------------------- operacje

/// `a @> b`: czy `a` zawiera `b` (struktura i wartości; elementy tablic w dowolnej kolejności).
/// Wyjątek z PostgreSQL: tablica na najwyższym poziomie zawiera też pojedynczą wartość prostą.
pub(crate) fn contains(a: Node, b: Node) -> bool {
    match (a.kind(), b.kind()) {
        (Kind::Array(x), _) if b.is_scalar() => x.iter().any(|e| e.is_scalar() && scalar_eq(e, b)),
        _ => deep_contains(a, b),
    }
}

fn deep_contains(a: Node, b: Node) -> bool {
    match (a.kind(), b.kind()) {
        (Kind::Object(x), Kind::Object(y)) => (0..y.n).all(|i| {
            let want = y.value(i);
            match x.find(y.key(i)) {
                Some(have) if want.is_scalar() => have.is_scalar() && scalar_eq(have, want),
                Some(have) => have.0[0] == want.0[0] && deep_contains(have, want),
                None => false,
            }
        }),
        (Kind::Array(x), Kind::Array(y)) => y.iter().all(|want| {
            if want.is_scalar() {
                x.iter().any(|have| have.is_scalar() && scalar_eq(have, want))
            } else {
                x.iter().any(|have| have.0[0] == want.0[0] && deep_contains(have, want))
            }
        }),
        _ if a.is_scalar() && b.is_scalar() => scalar_eq(a, b),
        _ => false,
    }
}

/// `?`: klucz obiektu albo napis w tablicy (lub sam napis).
pub(crate) fn exists(a: Node, key: &str) -> bool {
    match a.kind() {
        Kind::Object(o) => o.find(key).is_some(),
        Kind::Array(x) => x.iter().any(|e| matches!(e.kind(), Kind::String(s) if s == key)),
        Kind::String(s) => s == key,
        _ => false,
    }
}

/// `||`: złączenie obiektów (prawy wygrywa) albo tablic; wartość prosta działa jak tablica
/// jednego elementu, a obiekt obok tablicy staje się jej elementem.
pub(crate) fn concat(a: Node, b: Node) -> Jsonb {
    let items = |n: Node| match n.to_tree() {
        Tree::Array(v) => v,
        t => vec![t],
    };
    match (a.to_tree(), b.to_tree()) {
        (Tree::Object(mut x), Tree::Object(y)) => {
            x.extend(y);
            Tree::object(x)
        }
        _ => {
            let mut x = items(a);
            x.extend(items(b));
            Tree::Array(x)
        }
    }
    .encode()
}

fn scalar_err(what: &str) -> Error {
    err("22023", format!("cannot {what} scalar"), None)
}

/// `- 'klucz'` / `- '{k1,k2}'`: usuwa pola obiektu albo takie napisy z tablicy.
pub(crate) fn delete_keys(a: Node, keys: &[&str]) -> Result<Jsonb> {
    Ok(match a.to_tree() {
        Tree::Object(pairs) => Tree::Object(pairs.into_iter().filter(|(k, _)| !keys.contains(&k.as_str())).collect()),
        Tree::Array(items) => {
            Tree::Array(items.into_iter().filter(|e| !matches!(e, Tree::String(s) if keys.contains(&s.as_str()))).collect())
        }
        _ => return Err(scalar_err("delete from")),
    }
    .encode())
}

/// `- n`: usuwa element tablicy (ujemny od końca; poza zakresem – bez zmian).
pub(crate) fn delete_index(a: Node, i: i64) -> Result<Jsonb> {
    match a.to_tree() {
        Tree::Array(mut items) => {
            if let Some(i) = index(i, items.len()) {
                items.remove(i);
            }
            Ok(Tree::Array(items).encode())
        }
        Tree::Object(_) => Err(err("22023", "cannot delete from object using integer index", None)),
        _ => Err(scalar_err("delete from")),
    }
}

fn path_step(path: &[Option<String>], pos: usize) -> Result<&str> {
    path[pos].as_deref().ok_or_else(|| err("22004", format!("path element at position {} is null", pos + 1), None))
}

fn path_index(step: &str, pos: usize) -> Result<i64> {
    step.trim().parse::<i64>().map_err(|_| {
        err("22P02", format!("path element at position {} is not an integer: \"{step}\"", pos + 1), None)
    })
}

/// `#-`: usuwa wartość pod ścieżką (nieistniejąca ścieżka – bez zmian).
pub(crate) fn delete_path(a: Node, path: &[Option<String>]) -> Result<Jsonb> {
    if a.is_scalar() {
        return Err(scalar_err("delete path in"));
    }
    if matches!(a.kind(), Kind::Array(l) if l.iter().next().is_none()) || matches!(a.kind(), Kind::Object(o) if o.n == 0) {
        return Ok(a.to_tree().encode()); // nie ma czego usuwać, więc ścieżki nikt nie sprawdza
    }
    for i in 0..path.len() {
        path_step(path, i)?;
    }
    let mut t = a.to_tree();
    if !path.is_empty() {
        remove_at(&mut t, path, 0)?;
    }
    Ok(t.encode())
}

fn remove_at(t: &mut Tree, path: &[Option<String>], pos: usize) -> Result<()> {
    let step = path_step(path, pos)?;
    let last = pos + 1 == path.len();
    match t {
        Tree::Object(pairs) => {
            if let Ok(i) = pairs.binary_search_by(|(k, _)| key_cmp(k, step)) {
                if last {
                    pairs.remove(i);
                } else {
                    remove_at(&mut pairs[i].1, path, pos + 1)?;
                }
            }
        }
        Tree::Array(items) => {
            if let Some(i) = index(path_index(step, pos)?, items.len()) {
                if last {
                    items.remove(i);
                } else {
                    remove_at(&mut items[i], path, pos + 1)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// `jsonb_set` (`insert = None`) i `jsonb_insert` (`Some(po)`): wstawia lub podmienia wartość
/// pod ścieżką. Brakujące pośrednie elementy – bez zmian.
pub(crate) fn set(a: Node, path: &[Option<String>], new: Tree, create: bool, insert: Option<bool>) -> Result<Jsonb> {
    if a.is_scalar() {
        return Err(scalar_err("set path in"));
    }
    for i in 0..path.len() {
        path_step(path, i)?;
    }
    let mut t = a.to_tree();
    if !path.is_empty() {
        set_at(&mut t, path, 0, new, create, insert)?;
    }
    Ok(t.encode())
}

fn set_at(t: &mut Tree, path: &[Option<String>], pos: usize, new: Tree, create: bool, insert: Option<bool>) -> Result<()> {
    let step = path_step(path, pos)?;
    let last = pos + 1 == path.len();
    match t {
        Tree::Object(pairs) => match pairs.binary_search_by(|(k, _)| key_cmp(k, step)) {
            Ok(i) if !last => set_at(&mut pairs[i].1, path, pos + 1, new, create, insert)?,
            Ok(_) if insert.is_some() => return Err(err("22023", "cannot replace existing key", None)),
            Ok(i) => pairs[i].1 = new,
            Err(i) if last && (create || insert.is_some()) => pairs.insert(i, (step.to_string(), new)),
            Err(_) => {}
        },
        Tree::Array(items) => {
            let i = path_index(step, pos)?;
            let n = items.len() as i64;
            let at = if i < 0 { i + n } else { i };
            if !last {
                if (0..n).contains(&at) {
                    set_at(&mut items[at as usize], path, pos + 1, new, create, insert)?;
                }
            } else if let Some(after) = insert {
                let at = (if after { at + 1 } else { at }).clamp(0, n) as usize;
                items.insert(at, new);
            } else if (0..n).contains(&at) {
                items[at as usize] = new;
            } else if create {
                if at < 0 { items.insert(0, new) } else { items.push(new) }
            }
        }
        _ => {}
    }
    Ok(())
}

/// `jsonb_strip_nulls`: usuwa pola obiektów o wartości `null`, a z `arrays` także takie elementy tablic.
pub(crate) fn strip_nulls(t: Tree, arrays: bool) -> Tree {
    match t {
        Tree::Object(pairs) => {
            Tree::Object(pairs.into_iter().filter(|(_, v)| *v != Tree::Null).map(|(k, v)| (k, strip_nulls(v, arrays))).collect())
        }
        Tree::Array(items) => Tree::Array(items.into_iter().filter(|v| !arrays || *v != Tree::Null).map(|v| strip_nulls(v, arrays)).collect()),
        t => t,
    }
}

/// To samo dla `json`: bez odstępów, ale z kolejnością i powtórzeniami kluczy oraz zapisem liczb z wejścia.
pub(crate) fn write_without_nulls(text: &str, s: &Spanned, arrays: bool, out: &mut String) {
    let is_null = |s: &Spanned| matches!(s.node, PNode::Null);
    match &s.node {
        PNode::Object(pairs) => {
            out.push('{');
            for (i, (k, v)) in pairs.iter().filter(|p| !is_null(&p.1)).enumerate() {
                if i > 0 {
                    out.push(',');
                }
                escape(k, out);
                out.push(':');
                write_without_nulls(text, v, arrays, out);
            }
            out.push('}');
        }
        PNode::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().filter(|v| !arrays || !is_null(v)).enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_without_nulls(text, v, arrays, out);
            }
            out.push(']');
        }
        PNode::String(v) => escape(v, out),
        _ => out.push_str(&text[s.start..s.end]),
    }
}

pub(crate) fn array_length(a: Node) -> Result<i32> {
    match a.kind() {
        Kind::Array(x) => Ok(x.n as i32),
        Kind::Object(_) => Err(err("22023", "cannot get array length of a non-array", None)),
        _ => Err(err("22023", "cannot get array length of a scalar", None)),
    }
}

// ---------------------------------------------------------------- wartości SQL

/// Tekst daty/czasu w JSON-ie (ISO 8601 z `T`, strefa jako `+00:00`).
pub(crate) fn moment_text(v: &Value) -> String {
    let s = v.to_string();
    match v {
        Value::Timestamp(_) => s.replacen(' ', "T", 1),
        Value::Timestamptz(us) => super::zone::timestamptz_text(*us, true),
        _ => s,
    }
}

/// Wartość SQL jako JSON (`to_jsonb`); NULL to `null`.
pub(crate) fn from_value(v: &Value) -> Result<Tree> {
    Ok(match v {
        Value::Null => Tree::Null,
        Value::Boolean(b) => Tree::Bool(*b),
        Value::Numeric(n) if !n.is_special() => Tree::Number(n.clone()),
        Value::Double(d) if d.is_finite() => Tree::Number(v.to_string().parse()?),
        Value::Real(r) if r.is_finite() => Tree::Number(v.to_string().parse()?),
        Value::Text(s) => Tree::String(no_nul(s.clone())?),
        Value::Jsonb(j) => j.root().to_tree(),
        Value::Json(j) => {
            let parsed = parse(j.as_str())?;
            tree(j.as_str(), parsed)?
        }
        Value::Date(_) | Value::Time(_) | Value::Timestamp(_) | Value::Timestamptz(_) => Tree::String(moment_text(v)),
        Value::Array(a) => array_to_tree(a.dims(), a.elements())?,
        Value::Record(r) => Tree::object(r.fields().map(|(n, v)| Ok((n.to_string(), from_value(v)?))).collect::<Result<_>>()?),
        Value::Hstore(h) => h.to_json_tree(false),
        v => match v.as_i64() {
            Some(n) => Tree::Number(n.into()),
            None => Tree::String(v.to_string()), // bytea, uuid, NaN/nieskończoność
        },
    })
}

fn array_to_tree(dims: &[super::array::Dimension], items: &[Value]) -> Result<Tree> {
    let Some((first, rest)) = dims.split_first() else {
        return Ok(Tree::Array(Vec::new()));
    };
    let n = first.len as usize;
    if rest.is_empty() {
        return Ok(Tree::Array(items.iter().map(from_value).collect::<Result<_>>()?));
    }
    let stride = items.len() / n;
    let mut out = Vec::with_capacity(n);
    for chunk in items.chunks_exact(stride) {
        out.push(array_to_tree(rest, chunk)?);
    }
    Ok(Tree::Array(out))
}

fn write_array(dims: &[super::array::Dimension], items: &[Value], separator: &str, out: &mut String) -> Result<()> {
    out.push('[');
    if let Some((first, rest)) = dims.split_first() {
        let n = first.len as usize;
        if rest.is_empty() {
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(separator);
                }
                write_value(v, out)?;
            }
        } else {
            let stride = items.len() / n;
            for (i, chunk) in items.chunks_exact(stride).enumerate() {
                if i > 0 {
                    out.push_str(separator);
                }
                write_array(rest, chunk, ",", out)?;
            }
        }
    }
    out.push(']');
    Ok(())
}

fn write_record(r: &Record, separator: &str, out: &mut String) -> Result<()> {
    out.push('{');
    for (i, (name, v)) in r.fields().enumerate() {
        if i > 0 {
            out.push_str(separator);
        }
        escape(name, out);
        out.push(':');
        write_value(v, out)?;
    }
    out.push('}');
    Ok(())
}

/// Wiersz albo tablica z każdym elementem w osobnej linii (`row_to_json(x, true)`); w głębi już bez podziału, jak w PostgreSQL.
pub(crate) fn write_lines(v: &Value, out: &mut String) -> Result<()> {
    match v {
        Value::Record(r) => write_record(r, ",\n ", out),
        Value::Array(a) => write_array(a.dims(), a.elements(), ",\n ", out),
        v => write_value(v, out),
    }
}

/// Wartość SQL jako tekst JSON (`to_json`, `json_build_*`): `json` i `jsonb` bez zmian.
pub(crate) fn write_value(v: &Value, out: &mut String) -> Result<()> {
    match v {
        Value::Null => out.push_str("null"),
        Value::Json(j) => out.push_str(j.as_str()),
        Value::Jsonb(j) => j.root().write(out),
        Value::Double(d) if d.is_finite() => out.push_str(&v.to_string()),
        Value::Real(r) if r.is_finite() => out.push_str(&v.to_string()),
        Value::Text(s) => escape(s, out),
        Value::Array(a) => write_array(a.dims(), a.elements(), ",", out)?,
        Value::Record(r) => write_record(r, ",", out)?,
        Value::Hstore(h) => h.write_json(out, false),
        _ => from_value(v)?.encode().root().write(out),
    }
    Ok(())
}

// ---------------------------------------------------------------- typ json (tekst)

/// Krok ścieżki w dokumencie `json`.
pub(crate) enum Step<'s> {
    Key(&'s str),
    Index(i64),
    /// Element ścieżki `#>`: pole obiektu albo numer elementu tablicy.
    Path(&'s str),
}

/// Fragment dokumentu `json` pod ścieżką (dokładny tekst wejścia). Powtórzony klucz: ostatni.
pub(crate) fn json_find<'t>(root: &'t Spanned, steps: &[Step]) -> Option<&'t Spanned> {
    let mut n = root;
    for step in steps {
        n = match (&n.node, step) {
            (PNode::Object(pairs), Step::Key(k) | Step::Path(k)) => &pairs.iter().rev().find(|(key, _)| key == k)?.1,
            (PNode::Array(items), Step::Index(i)) => &items[index(*i, items.len())?],
            (PNode::Array(items), Step::Path(p)) => &items[index(p.trim().parse().ok()?, items.len())?],
            _ => return None,
        };
    }
    Some(n)
}

pub(crate) fn json_type_name(n: &Spanned) -> &'static str {
    match n.node {
        PNode::Null => "null",
        PNode::Bool(_) => "boolean",
        PNode::Number => "number",
        PNode::String(_) => "string",
        PNode::Array(_) => "array",
        PNode::Object(_) => "object",
    }
}

/// `->>` dla `json`.
pub(crate) fn json_text(text: &str, n: &Spanned) -> Result<Option<String>> {
    Ok(match &n.node {
        PNode::Null => None,
        PNode::String(s) => Some(no_nul(s.clone())?),
        _ => Some(text[n.start..n.end].to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> Jsonb {
        Jsonb::parse(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn text_matches_postgres() {
        for (input, want) in [
            (r#"{"b": 1, "a": 2, "aa": 3, "b": 4}"#, r#"{"a": 2, "b": 4, "aa": 3}"#),
            ("[1,2.50,-0,1e3,1.5E-3, 0.10]", "[1, 2.50, 0, 1000, 0.0015, 0.10]"),
            (r#" {"a" : [ true , false , null , "x\ny\u0001\"\\\/" ] } "#, r#"{"a": [true, false, null, "x\ny\u0001\"\\/"]}"#),
            (r#""\ud83d\ude00 ąę""#, "\"😀 ąę\""),
            ("{}", "{}"),
            ("[]", "[]"),
            ("[[],{}]", "[[], {}]"),
        ] {
            assert_eq!(j(input).to_string(), want, "{input}");
        }
    }

    #[test]
    fn syntax_errors_match_postgres() {
        for (input, code, detail) in [
            ("", "22P02", "The input string ended unexpectedly."),
            ("[1,]", "22P02", "Expected JSON value, but found \"]\"."),
            ("01", "22P02", "Token \"01\" is invalid."),
            ("tru", "22P02", "Token \"tru\" is invalid."),
            ("{\"a\" 1}", "22P02", "Expected \":\", but found \"1\"."),
            ("{1:2}", "22P02", "Expected string, but found \"1\"."),
            ("[1 2]", "22P02", "Expected \",\" or \"]\", but found \"2\"."),
            ("{\"a\":1 \"b\"}", "22P02", "Expected \",\" or \"}\", but found \"\"\"."),
            ("1 2", "22P02", "Expected end of input, but found \"2\"."),
            ("\"\\x\"", "22P02", "Escape sequence \"\\x\" is invalid."),
            ("\"\\ud800\"", "22P02", "Unicode low surrogate must follow a high surrogate."),
            ("\"\\u12\"", "22P02", "\"\\u\" must be followed by four hexadecimal digits."),
            ("\"a\tb\"", "22P02", "Character with value 0x09 must be escaped."),
            ("\"\\u0000\"", "22P05", "\\u0000 cannot be converted to text."),
        ] {
            let Err(Error::Sql(e)) = Jsonb::parse(input) else { panic!("{input} parsed") };
            assert_eq!((e.code, e.detail.as_deref()), (code, Some(detail)), "{input}");
        }
        assert!(Json::parse("\"\\u0000\"").is_ok()); // json zachowuje tekst
        let deep = "[".repeat(MAX_DEPTH + 1);
        assert_eq!(Jsonb::parse(&deep).unwrap_err().sqlstate(), "54001");
    }

    #[test]
    fn ordering_matches_postgres() {
        // rosnąco, wg dokumentacji PostgreSQL (z wyjątkiem pustej tablicy na górze)
        let sorted = [
            "[]", "null", r#""a""#, r#""b""#, "1", "1.5", "false", "true", "[1]", "[null, 1]", "[1, 1]",
            // klucze porównywane w kolejności zapisu (krótsze pierwsze) – przykład z dokumentacji PostgreSQL
            r#"{"b": 1}"#, r#"{"b": 1, "d": 1}"#, r#"{"aa": 1, "c": 1}"#,
        ];
        for w in sorted.windows(2) {
            assert_eq!(compare(&j(w[0]), &j(w[1])), Ordering::Less, "{} < {}", w[0], w[1]);
        }
        assert_eq!(compare(&j("1.0"), &j("1")), Ordering::Equal);
    }

    #[test]
    fn operations() {
        let doc = j(r#"{"a": {"b": [1, 2, {"c": "x"}]}, "d": null}"#);
        let r = doc.root();
        assert_eq!(r.field("a").and_then(|a| a.field("b")).and_then(|b| b.element(-1)).map(Node::text).as_deref(), Some(r#"{"c": "x"}"#));
        let p = |s: &[&str]| s.iter().map(|x| Some((*x).to_string())).collect::<Vec<_>>();
        let path = p(&["a", "b", "2", "c"]);
        assert_eq!(r.path(&path).and_then(Node::as_text).as_deref(), Some("x"));
        assert!(r.field("d").and_then(Node::as_text).is_none());
        assert!(contains(r, j(r#"{"a": {"b": [{"c": "x"}, 1]}}"#).root()));
        assert!(!contains(r, j(r#"{"a": {"b": 1}}"#).root()));
        assert!(contains(j("[1, 2]").root(), j("1").root()));
        assert!(!contains(j("1").root(), j("[1]").root()));
        assert!(exists(j(r#"["a", 1]"#).root(), "a") && !exists(r, "x"));
        assert_eq!(concat(j("[1]").root(), j("2").root()).to_string(), "[1, 2]");
        assert_eq!(concat(j(r#"{"a":1}"#).root(), j("[2]").root()).to_string(), r#"[{"a": 1}, 2]"#);
        assert_eq!(concat(j(r#"{"a":1,"b":2}"#).root(), j(r#"{"a":3}"#).root()).to_string(), r#"{"a": 3, "b": 2}"#);
        assert_eq!(delete_path(r, &p(&["a", "b", "0"])).unwrap().to_string(), r#"{"a": {"b": [2, {"c": "x"}]}, "d": null}"#);
        let new = Tree::Bool(true);
        assert_eq!(set(j("[1,2]").root(), &p(&["5"]), new.clone(), true, None).unwrap().to_string(), "[1, 2, true]");
        assert_eq!(set(j("[1,2]").root(), &p(&["-9"]), new.clone(), true, None).unwrap().to_string(), "[true, 1, 2]");
        assert_eq!(set(j("[1,2]").root(), &p(&["0"]), new.clone(), true, Some(true)).unwrap().to_string(), "[1, true, 2]");
        assert_eq!(strip_nulls(r.to_tree(), false).encode().to_string(), r#"{"a": {"b": [1, 2, {"c": "x"}]}}"#);
        let mut p = String::new();
        j(r#"{"a":[],"b":[1]}"#).root().pretty(&mut p, 0);
        assert_eq!(p, "{\n    \"a\": [\n    ],\n    \"b\": [\n        1\n    ]\n}");
    }

    #[test]
    fn stored_bytes_are_validated() {
        // NUL w napisie i w kluczu (PostgreSQL go nie dopuszcza)
        assert!(Jsonb::from_stored(&[T_STRING, 1, b'a']).is_some());
        assert!(Jsonb::from_stored(&[T_STRING, 1, 0]).is_none());
        let key = |k: u8| [T_OBJECT, 1, 1, 0, 0, 0, 1, 0, 0, 0, k, T_NULL];
        assert!(Jsonb::from_stored(&key(b'a')).is_some());
        assert!(Jsonb::from_stored(&key(0)).is_none());
        // klucz indeksu: wartość prosta musi mieć licznik 1
        let skip = |bytes: &[u8]| {
            let mut r = Reader(bytes);
            skip_key(&mut r, &mut |_| Ok(())).is_some() && r.0.is_empty()
        };
        assert!(skip(&[2, 0, 0, 0, 1, 0, 1]));
        assert!(!skip(&[2, 0, 0, 0, 2, 0, 1]));
        assert!(skip(&[2, 0, 0, 0, 2, 1, 1, 1]));
        let doc = j(r#"{"a": [1, "x", {"b": null}], "bb": 2.5}"#);
        let bytes = doc.bytes().to_vec();
        assert!(Jsonb::from_stored(&bytes).is_some());
        let mut seed = 7u64;
        for round in 0..20_000 {
            let mut bad = bytes.clone();
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            match round % 3 {
                0 => bad.truncate(seed as usize % bad.len()),
                _ => {
                    let i = seed as usize % bad.len();
                    bad[i] = (seed >> 32) as u8;
                }
            }
            if let Some(v) = Jsonb::from_stored(&bad) {
                // przeszło sprawdzenie: każda operacja musi działać bez paniki
                let _ = (v.to_string(), v.root().to_tree(), contains(v.root(), doc.root()));
                let mut k = Vec::new();
                v.push_key(&mut k);
            }
        }
    }
}
