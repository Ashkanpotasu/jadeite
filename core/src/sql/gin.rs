//! Indeks GIN (8c2): odwrócony indeks dla `tsvector` (`@@`) i `jsonb` (`@>`, `<@`, `?`, `?|`, `?&`).
//!
//! Jak skorowidz w książce: każda wartość kolumny rozpada się na **termy** (leksemy, klucze i wartości JSON albo
//! skróty ścieżek JSON), a indeks pamięta, w których wierszach dany term występuje. Wpis to zwykły klucz B+drzewa
//! `[term][klucz wiersza]` z pustą wartością (decyzja właściciela, grudzień 2026: wpis na parę, nie listy wierszy jak
//! w PostgreSQL), więc wpisy jednego termu leżą obok siebie, posortowane po kluczu wiersza.
//!
//! Zapytanie zamienia się w [`Plan`]: AND = część wspólna list wierszy, OR = suma, prefiks = zakres termów. Indeks tylko
//! zawęża odczyt – wiersz i tak przechodzi przez cały warunek WHERE, więc wagi, frazy, negacje i dokładna semantyka `@>`
//! są sprawdzane na wierszu. Dzięki temu termy mogą być „za szerokie” (obcięte długie napisy, skróty ścieżek), byle każdy
//! pasujący wiersz miał wszystkie termy, których plan wymaga.
//!
//! Term (część formatu pliku, wersja 14): bajt rodzaju + treść.
//! - `1` leksem, `2` klucz JSON (też napis będący elementem tablicy albo samą wartością dokumentu – jak flaga KEY
//!   w PostgreSQL, żeby `?` znalazło oba), `7` napis będący wartością w obiekcie: tekst, w którym bajt `0` zapisany jest jako
//!   `0 FF`, zakończony `0 0`; dłuższy niż [`TEXT_MAX`] bajtów – obcięty (bez zmiany zakończenia);
//! - `3` null, `4` false, `5` true – bez treści;
//! - `6` liczba: klucz `Numeric::push_key` (równe liczby, np. `1` i `1.0`, mają równe klucze; sam wyznacza swój koniec);
//! - `8` (`jsonb_path_ops`) wartość prosta razem ze ścieżką kluczy od korzenia: 8 B skrótu FNV-1a 64 (big-endian).

use std::ops::Bound as Range;

use super::json::{self, Jsonb, Kind, Node as JsonNode};
use super::tsearch::{Node, TsQuery, TsVector};
use super::types::{DataType, Value};
use crate::btree::{BTree, Root, Scan, prefix_end};
use crate::error::{Error, Result};
use crate::pager::PageRead;

/// Klasa operatorów indeksu GIN (jak w PostgreSQL).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ops {
    /// `tsvector_ops`: leksemy.
    TsVector,
    /// `jsonb_ops` (domyślna dla `jsonb`): klucze i wartości; `@>`, `?`, `?|`, `?&`.
    Jsonb,
    /// `jsonb_path_ops`: wartości razem ze ścieżką; tylko `@>`, mniejszy i dokładniejszy.
    JsonbPath,
}

impl Ops {
    /// Numer w opisie indeksu (format pliku).
    pub fn code(self) -> u8 {
        match self {
            Ops::TsVector => 1,
            Ops::Jsonb => 2,
            Ops::JsonbPath => 3,
        }
    }

    pub fn from_code(c: u8) -> Option<Ops> {
        [Ops::TsVector, Ops::Jsonb, Ops::JsonbPath].into_iter().find(|o| o.code() == c)
    }

    pub fn name(self) -> &'static str {
        match self {
            Ops::TsVector => "tsvector_ops",
            Ops::Jsonb => "jsonb_ops",
            Ops::JsonbPath => "jsonb_path_ops",
        }
    }

    pub fn data_type(self) -> DataType {
        match self {
            Ops::TsVector => DataType::TsVector,
            Ops::Jsonb | Ops::JsonbPath => DataType::Jsonb,
        }
    }

    /// Klasa po nazwie (`None` = nie ma takiej).
    pub fn by_name(name: &str) -> Option<Ops> {
        [Ops::TsVector, Ops::Jsonb, Ops::JsonbPath].into_iter().find(|o| o.name() == name)
    }

    /// Klasa domyślna dla typu (`None` = typ nie ma klasy dla GIN).
    pub fn default_for(t: DataType) -> Option<Ops> {
        match t {
            DataType::TsVector => Some(Ops::TsVector),
            DataType::Jsonb => Some(Ops::Jsonb),
            _ => None,
        }
    }
}

/// Najdłuższy zapamiętany napis w termie (dłuższe są obcinane; wiersz i tak sprawdza warunek).
pub const TEXT_MAX: usize = 200;

const LEXEME: u8 = 1;
const KEY: u8 = 2;
const NULL: u8 = 3;
const FALSE: u8 = 4;
const TRUE: u8 = 5;
const NUMBER: u8 = 6;
const STRING: u8 = 7;
const PATH: u8 = 8;

/// Napis w termie: bajty (`0` jako `0 FF`), bez zakończenia – początek zakresu dla prefiksu.
fn push_text_body(out: &mut Vec<u8>, s: &[u8]) {
    for &b in &s[..s.len().min(TEXT_MAX)] {
        out.push(b);
        if b == 0 {
            out.push(0xFF);
        }
    }
}

fn text_term(kind: u8, s: &str) -> Vec<u8> {
    let mut t = vec![kind];
    push_text_body(&mut t, s.as_bytes());
    t.extend([0, 0]);
    t
}

/// Długość termu na początku wpisu (wpis = term + klucz wiersza). `None` = uszkodzony wpis.
fn term_len(entry: &[u8]) -> Option<usize> {
    match *entry.first()? {
        LEXEME | KEY | STRING => {
            let mut i = 1;
            loop {
                match (*entry.get(i)?, entry.get(i + 1)) {
                    (0, Some(0)) => return Some(i + 2),
                    (0, Some(0xFF)) => i += 2,
                    (0, _) => return None,
                    _ => i += 1,
                }
            }
        }
        NULL | FALSE | TRUE => Some(1),
        NUMBER => match *entry.get(1)? {
            1 => Some(2),
            sign @ (0 | 2) => {
                let end = if sign == 0 { 0xFF } else { 0 };
                let at = entry.get(6..)?.iter().position(|&b| b == end)?;
                Some(6 + at + 1)
            }
            _ => None,
        },
        PATH => (entry.len() >= 9).then_some(9),
        _ => None,
    }
}

/// Termy wartości kolumny: posortowane, bez powtórzeń. NULL i wartość bez termów (pusty `tsvector`, `{}`) – brak wpisów.
pub fn terms(ops: Ops, v: &Value) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    match (ops, v) {
        (Ops::TsVector, Value::TsVector(t)) => vector_terms(t, &mut out),
        (Ops::Jsonb, Value::Jsonb(j)) => json_terms(j.root(), true, &mut out),
        (Ops::JsonbPath, Value::Jsonb(j)) => path_terms(j.root(), FNV_START, &mut out),
        _ => {}
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn vector_terms(t: &TsVector, out: &mut Vec<Vec<u8>>) {
    out.extend(t.lexemes().iter().map(|l| text_term(LEXEME, &l.word)));
}

/// `element` = wartość jest elementem tablicy albo samym dokumentem (napis staje się wtedy kluczem).
fn json_terms(n: JsonNode, element: bool, out: &mut Vec<Vec<u8>>) {
    match n.kind() {
        Kind::Object(o) => {
            for i in 0..o.n {
                out.push(text_term(KEY, o.key(i)));
                json_terms(o.value(i), false, out);
            }
        }
        Kind::Array(a) => a.iter().for_each(|e| json_terms(e, true, out)),
        Kind::String(s) => out.push(text_term(if element { KEY } else { STRING }, s)),
        kind => out.push(scalar_term(kind)),
    }
}

fn scalar_term(kind: Kind) -> Vec<u8> {
    match kind {
        Kind::Null => vec![NULL],
        Kind::Bool(false) => vec![FALSE],
        Kind::Bool(true) => vec![TRUE],
        Kind::Number(b) => {
            let mut t = vec![NUMBER];
            json::number(b).push_key(&mut t);
            t
        }
        Kind::String(s) => text_term(STRING, s),
        Kind::Array(_) | Kind::Object(_) => Vec::new(),
    }
}

const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

fn fnv(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// `jsonb_path_ops`: skrót (ścieżka kluczy, wartość) dla każdej wartości prostej. Tablice nie dodają nic do ścieżki.
fn path_terms(n: JsonNode, h: u64, out: &mut Vec<Vec<u8>>) {
    match n.kind() {
        Kind::Object(o) => {
            for i in 0..o.n {
                let h = fnv(fnv(fnv(h, &[1]), o.key(i).as_bytes()), &[0]);
                path_terms(o.value(i), h, out);
            }
        }
        Kind::Array(a) => a.iter().for_each(|e| path_terms(e, h, out)),
        kind => {
            // napis bez obcinania i bez rozróżnienia klucz/wartość – liczy się sama wartość
            let value = match kind {
                Kind::String(s) => {
                    let mut v = vec![STRING];
                    v.extend(s.as_bytes());
                    v
                }
                kind => scalar_term(kind),
            };
            let mut t = vec![PATH];
            t.extend(fnv(fnv(h, &[2]), &value).to_be_bytes());
            out.push(t);
        }
    }
}

/// Wpisy indeksu dla wartości kolumny w wierszu o kluczu `row_key`.
pub fn entries(ops: Ops, v: &Value, row_key: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    terms(ops, v)
        .into_iter()
        .map(|mut t| {
            t.extend(row_key);
            (t, Vec::new())
        })
        .collect()
}

// ---------------------------------------------------------------- zapytania

/// Które wiersze mogą spełnić warunek. `All` = indeks nie pomoże (np. samo `!kot`, `@> '{}'`).
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    All,
    /// Wiersze z tym termem.
    Term(Vec<u8>),
    /// Wiersze z termem zaczynającym się od tych bajtów.
    Prefix(Vec<u8>),
    And(Vec<Plan>),
    Or(Vec<Plan>),
}

/// Część wspólna: warunki bez użytku znikają.
pub fn and(list: Vec<Plan>) -> Plan {
    let mut list: Vec<Plan> = list.into_iter().filter(|p| *p != Plan::All).collect();
    match list.len() {
        0 => Plan::All,
        1 => list.pop().unwrap_or(Plan::All),
        _ => Plan::And(list),
    }
}

/// Suma: jedna gałąź bez użytku = cała suma bez użytku.
fn or(mut list: Vec<Plan>) -> Plan {
    if list.is_empty() || list.contains(&Plan::All) {
        return Plan::All;
    }
    match list.len() {
        1 => list.pop().unwrap_or(Plan::All),
        _ => Plan::Or(list),
    }
}

/// `kolumna @@ zapytanie`.
pub fn tsquery(q: &TsQuery) -> Plan {
    fn node(n: &Node) -> Plan {
        match n {
            Node::Word(o) if o.prefix => {
                let mut p = vec![LEXEME];
                push_text_body(&mut p, o.word.as_bytes());
                Plan::Prefix(p)
            }
            Node::Word(o) => Plan::Term(text_term(LEXEME, &o.word)),
            // brak słowa nie zawęża; fraza wymaga wszystkich słów (pozycje sprawdza wiersz)
            Node::Not(_) => Plan::All,
            Node::And(list) | Node::Phrase(list, _) => and(list.iter().map(node).collect()),
            Node::Or(list) => or(list.iter().map(node).collect()),
        }
    }
    q.root().map_or(Plan::All, node)
}

/// `kolumna @> dokument`: wiersz musi mieć wszystkie termy dokumentu.
pub fn contains(ops: Ops, doc: &Jsonb) -> Plan {
    let list = match ops {
        Ops::TsVector => return Plan::All,
        ops => terms(ops, &Value::Jsonb(doc.clone())),
    };
    and(list.into_iter().map(Plan::Term).collect())
}

/// `kolumna ? klucz` (tylko `jsonb_ops`).
pub fn exists(ops: Ops, key: &str) -> Plan {
    match ops {
        Ops::Jsonb => Plan::Term(text_term(KEY, key)),
        _ => Plan::All,
    }
}

/// `?|` (`all` = false) i `?&` (`all` = true).
pub fn exists_list(ops: Ops, keys: &[Option<String>], all: bool) -> Plan {
    let list: Vec<Plan> = keys.iter().flatten().map(|k| exists(ops, k)).collect();
    if all { and(list) } else { or(list) }
}

fn term_range(p: &Plan) -> (Vec<u8>, Range<Vec<u8>>) {
    match p {
        Plan::Term(t) | Plan::Prefix(t) => (t.clone(), prefix_end(t)),
        _ => (Vec::new(), Range::Unbounded),
    }
}

/// Szacowana liczba wierszy.
pub fn estimate(plan: &Plan, root: u64, source: &mut impl PageRead) -> Result<f64> {
    Ok(match plan {
        Plan::All => f64::INFINITY,
        Plan::Term(_) | Plan::Prefix(_) => {
            let (start, end) = term_range(plan);
            let end = match &end {
                Range::Included(k) | Range::Excluded(k) => Some(&k[..]),
                Range::Unbounded => None,
            };
            BTree::new(source, Root::Fixed(root)).estimate(&start, end)?
        }
        Plan::And(list) => list.iter().map(|p| estimate(p, root, source)).try_fold(f64::INFINITY, |a, b| Ok::<_, Error>(a.min(b?)))?,
        Plan::Or(list) => list.iter().map(|p| estimate(p, root, source)).sum::<Result<f64>>()?,
    })
}

/// Klucze wierszy z planu, rosnąco, bez powtórzeń.
pub fn fetch(plan: &Plan, root: u64, source: &mut impl PageRead) -> Result<Vec<Vec<u8>>> {
    let corrupt = || Error::Corruption("malformed GIN index entry".into());
    Ok(match plan {
        Plan::All => return Err(Error::Corruption("GIN plan without terms".into())),
        Plan::Term(t) => {
            let (start, end) = term_range(plan);
            let mut scan = Scan::new(Root::Fixed(root), Range::Included(start), end);
            let mut keys = Vec::new();
            while let Some(e) = scan.next(source) {
                let (k, _) = e?;
                keys.push(k.get(t.len()..).ok_or_else(corrupt)?.to_vec());
            }
            keys
        }
        Plan::Prefix(_) => {
            let (start, end) = term_range(plan);
            let mut scan = Scan::new(Root::Fixed(root), Range::Included(start), end);
            let mut keys = Vec::new();
            while let Some(e) = scan.next(source) {
                let (k, _) = e?;
                let n = term_len(&k).ok_or_else(corrupt)?;
                keys.push(k[n..].to_vec());
            }
            keys.sort_unstable();
            keys.dedup();
            keys
        }
        Plan::And(list) => {
            let mut result: Option<Vec<Vec<u8>>> = None;
            for p in list {
                let keys = fetch(p, root, source)?;
                result = Some(match result {
                    None => keys,
                    Some(have) => intersect(have, keys),
                });
                if result.as_ref().is_some_and(Vec::is_empty) {
                    break;
                }
            }
            result.unwrap_or_default()
        }
        Plan::Or(list) => {
            let mut all = Vec::new();
            for p in list {
                all.extend(fetch(p, root, source)?);
            }
            all.sort_unstable();
            all.dedup();
            all
        }
    })
}

/// Część wspólna dwóch posortowanych list.
fn intersect(a: Vec<Vec<u8>>, b: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut b = b.into_iter().peekable();
    for k in a {
        while b.next_if(|x| *x < k).is_some() {}
        if b.next_if(|x| *x == k).is_some() {
            out.push(k);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> Value {
        Value::Jsonb(Jsonb::parse(s).unwrap())
    }

    #[test]
    fn terms_and_lengths() {
        let v = Value::TsVector(TsVector::parse("fat:1 cat:2 'with space'").unwrap());
        for t in terms(Ops::TsVector, &v) {
            assert_eq!(term_len(&t), Some(t.len()));
        }
        let doc = j(r#"{"a": [1, "x", 2.50, -3, 0, null, true, false], "b": {"c": "y"}}"#);
        let list = terms(Ops::Jsonb, &doc);
        for t in &list {
            assert_eq!(term_len(t), Some(t.len()), "{t:?}");
        }
        // 2.50 i 2.5 to ten sam term; napis w tablicy jest kluczem, w obiekcie – wartością
        assert!(list.contains(&terms(Ops::Jsonb, &j("2.5"))[0]));
        assert!(list.contains(&text_term(KEY, "x")) && list.contains(&text_term(STRING, "y")));
        let paths = terms(Ops::JsonbPath, &doc);
        assert!(paths.iter().all(|t| term_len(t) == Some(9)));
        assert!(paths.contains(&terms(Ops::JsonbPath, &j(r#"{"b": {"c": "y"}}"#))[0]));
        assert!(!paths.contains(&terms(Ops::JsonbPath, &j(r#"{"c": "y"}"#))[0]));
        // długi napis obcięty
        let long = "x".repeat(1000);
        assert_eq!(text_term(KEY, &long).len(), 1 + TEXT_MAX + 2);
    }

    #[test]
    fn plans() {
        let q = TsQuery::parse("fat & (rat | !cat) & !dog").unwrap();
        assert_eq!(tsquery(&q), Plan::Term(text_term(LEXEME, "fat")));
        assert_eq!(tsquery(&TsQuery::parse("!a").unwrap()), Plan::All);
        assert_eq!(tsquery(&TsQuery::parse("a | !b").unwrap()), Plan::All);
        assert!(matches!(tsquery(&TsQuery::parse("a <-> b:*").unwrap()), Plan::And(l) if matches!(l[1], Plan::Prefix(_))));
        assert_eq!(contains(Ops::Jsonb, &Jsonb::parse("{}").unwrap()), Plan::All);
        assert_eq!(exists(Ops::JsonbPath, "a"), Plan::All);
        assert_eq!(intersect(vec![vec![1], vec![3], vec![5]], vec![vec![2], vec![3], vec![5], vec![6]]), vec![vec![3], vec![5]]);
    }
}
