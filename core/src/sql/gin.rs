//! Indeks GIN (8c2, 0.3.0): odwrócony indeks dla `tsvector` (`@@`), `jsonb` (`@>`, `<@`, `?`, `?|`, `?&`)
//! oraz tablic (`array_ops`: `@>`, `<@`, `&&`, `=`).
//!
//! Jak skorowidz w książce: każda wartość kolumny rozpada się na **termy** (leksemy, klucze i wartości JSON,
//! skróty ścieżek JSON albo skróty elementów tablicy), a indeks pamięta, w których wierszach dany term występuje. Wpis to zwykły klucz B+drzewa
//! `[term][klucz wiersza]` z pustą wartością (decyzja właściciela, grudzień 2026: wpis na parę, nie listy wierszy jak
//! w PostgreSQL), więc wpisy jednego termu leżą obok siebie, posortowane po kluczu wiersza.
//!
//! Zapytanie zamienia się w [`Plan`]: AND = część wspólna list wierszy, OR = suma, prefiks = zakres termów. Indeks tylko
//! zawęża odczyt – wiersz i tak przechodzi przez cały warunek WHERE, więc wagi, frazy, negacje i dokładna semantyka `@>`
//! są sprawdzane na wierszu. Dzięki temu termy mogą być „za szerokie” (obcięte długie napisy, skróty ścieżek/elementów), byle każdy
//! pasujący wiersz miał wszystkie termy, których plan wymaga.
//!
//! Term (część formatu pliku, wersja 14; `9`/`10` od wersji 19): bajt rodzaju + treść.
//! - `1` leksem, `2` klucz JSON (też napis będący elementem tablicy albo samą wartością dokumentu – jak flaga KEY
//!   w PostgreSQL, żeby `?` znalazło oba), `7` napis będący wartością w obiekcie: tekst, w którym bajt `0` zapisany jest jako
//!   `0 FF`, zakończony `0 0`; dłuższy niż [`TEXT_MAX`] bajtów – obcięty (bez zmiany zakończenia);
//! - `3` null, `4` false, `5` true – bez treści;
//! - `6` liczba: klucz `Numeric::push_key` (równe liczby, np. `1` i `1.0`, mają równe klucze; sam wyznacza swój koniec);
//! - `8` (`jsonb_path_ops`) wartość prosta razem ze ścieżką kluczy od korzenia: 8 B skrótu FNV-1a 64 (big-endian);
//! - `12` (`gin_trgm_ops`, od wersji 31) trójka znaków ([`super::trigram`]), zapisana jak leksem;
//! - `9` (`array_ops`) nie-NULL element tablicy: 8 B skrótu FNV-1a 64 (big-endian) z `codec::push_key` elementu;
//! - `10` (`array_ops`) pusta tablica (`{}`) – bez treści (potrzebne dla `<@` i `= '{}'`);
//! - `11` (od wersji 28) wartość zwykłego typu, jak w rozszerzeniu `btree_gin`: [`scalar_body`] zapisane jak tekst w leksemie, więc kolejność
//!   termów to kolejność wartości i działają też zakresy. Etykieta `ENUM` to jej stały numer, dlatego tam działa tylko równość.
//!
//! Indeks na kilku częściach (od wersji 28) ma przed termem bajt z numerem części. Części są niezależne: NULL albo brak termów w jednej
//! nie ukrywa wiersza przed szukaniem po drugiej.

use std::ops::Bound as Range;

use std::borrow::Cow;

use super::array::Array;
use super::ltree::{Lquery, Ltree, LtxtNode, Ltxtquery, LqueryKind, Variant};
use super::catalog::{Index, KeyOpt};
use super::codec::push_option;
use super::collation::Collation;
use super::json::{self, Jsonb, Kind, Node as JsonNode};
use super::tsearch::{Node, TsQuery, TsVector};
use super::base_type::BaseKind;
use super::regex::{self, Need};
use super::trigram::{self, Trigram};
use super::types::{DataType, Value};
use crate::btree::{BTree, Root, Scan, prefix_end};
use crate::error::{Error, Result};
use crate::pager::PageRead;

mod postings;
pub(crate) use postings::{build_compact, build_compact_filtered, check, compact, delete_posting, delete_posting_raw, insert_posting, insert_posting_raw};

/// Klasa operatorów indeksu GIN (jak w PostgreSQL).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ops {
    /// `tsvector_ops`: leksemy.
    TsVector,
    /// `jsonb_ops` (domyślna dla `jsonb`): klucze i wartości; `@>`, `?`, `?|`, `?&`.
    Jsonb,
    /// `jsonb_path_ops`: wartości razem ze ścieżką; tylko `@>`, mniejszy i dokładniejszy.
    JsonbPath,
    /// `array_ops` (domyślna dla tablic o elementach z równością): `@>`, `<@`, `&&`, `=`.
    Array,
    /// Zwykłe typy (`int4_ops`, `text_ops`...) z rozszerzenia `btree_gin`: porównania i `LIKE 'abc%'`.
    Scalar,
    /// `gin_trgm_ops` z rozszerzenia `pg_trgm`: trójki znaków; podobieństwo, `LIKE '%abc%'`, wyrażenia regularne, `=`.
    Trigram,
    /// `gin_hstore_ops` z rozszerzenia `hstore`: klucze i pary klucz–wartość; `@>`, `<@`, `?`, `?|`, `?&`, `=`.
    Hstore,
    /// `gist_ltree_ops` z rozszerzenia `ltree`: etykiety, prefiksy ścieżki i cała ścieżka; `@>`, `<@`, `~`, `?`, `@`, `=`.
    Ltree,
    /// `gist__ltree_ops` z rozszerzenia `ltree`: to samo dla elementów `ltree[]`.
    LtreeArray,
}

const ALL: [Ops; 9] = [Ops::TsVector, Ops::Jsonb, Ops::JsonbPath, Ops::Array, Ops::Scalar, Ops::Trigram, Ops::Hstore, Ops::Ltree, Ops::LtreeArray];

/// Nazwa klasy operatorów zwykłego typu (`None` = GIN go nie zna).
fn scalar_class(ty: DataType) -> Option<&'static str> {
    use DataType::*;
    Some(match ty.storage_type() {
        SmallInt => "int2_ops",
        Integer => "int4_ops",
        BigInt => "int8_ops",
        Oid | Reg(_) => "oid_ops",
        Numeric(_) => "numeric_ops",
        Real => "float4_ops",
        Double => "float8_ops",
        Boolean => "bool_ops",
        Text => "text_ops",
        Varchar(_) => "varchar_ops",
        Char(_) => "bpchar_ops",
        Bytea => "bytea_ops",
        Date => "date_ops",
        Time(_) => "time_ops",
        TimeTz(_) => "timetz_ops",
        Timestamp(_) => "timestamp_ops",
        Timestamptz(_) => "timestamptz_ops",
        Interval(..) => "interval_ops",
        Uuid => "uuid_ops",
        Enum(_) => "enum_ops",
        Bit(_) => "bit_ops",
        VarBit(_) => "varbit_ops",
        Inet => "inet_ops",
        Cidr => "cidr_ops",
        MacAddr => "macaddr_ops",
        MacAddr8 => "macaddr8_ops",
        Money => "money_ops",
        _ => return None,
    })
}

impl Ops {
    /// Numer w opisie indeksu (format pliku).
    pub fn code(self) -> u8 {
        match self {
            Ops::TsVector => 1,
            Ops::Jsonb => 2,
            Ops::JsonbPath => 3,
            Ops::Array => 4,
            Ops::Scalar => 5,
            Ops::Trigram => 6,
            Ops::Hstore => 7,
            Ops::Ltree => 8,
            Ops::LtreeArray => 9,
        }
    }

    pub fn from_code(c: u8) -> Option<Ops> {
        ALL.into_iter().find(|o| o.code() == c)
    }

    /// Nazwa klasy dla części typu `ty`.
    pub fn name(self, ty: DataType) -> &'static str {
        match self {
            Ops::TsVector => "tsvector_ops",
            Ops::Jsonb => "jsonb_ops",
            Ops::JsonbPath => "jsonb_path_ops",
            Ops::Array => "array_ops",
            Ops::Scalar => scalar_class(ty).unwrap_or("scalar"),
            Ops::Trigram => TRIGRAM_OPS,
            Ops::Hstore => HSTORE_OPS,
            Ops::Ltree => LTREE_OPS,
            Ops::LtreeArray => LTREE_ARRAY_OPS,
        }
    }

    /// Czy klasa operatorów przyjmuje ten typ kolumny lub wyrażenia.
    pub fn accepts(self, ty: DataType) -> bool {
        let ty = ty.storage_type();
        match self {
            Ops::TsVector => ty == DataType::TsVector,
            Ops::Jsonb | Ops::JsonbPath => ty == DataType::Jsonb,
            Ops::Array => ty.element().is_some_and(|e| e.require(false).is_ok()),
            Ops::Scalar => scalar_class(ty).is_some(),
            Ops::Trigram => matches!(ty, DataType::Text | DataType::Varchar(_) | DataType::Base(BaseKind::Citext)),
            Ops::Hstore => ty == DataType::Base(BaseKind::Hstore),
            Ops::Ltree => ty == DataType::Base(BaseKind::Ltree),
            Ops::LtreeArray => ty == DataType::Array(super::types::ArrayType::LTREE),
        }
    }

    /// Klasa po nazwie dla części typu `ty` (`None` = nie ma takiej; `Err` = jest, ale nie dla tego typu).
    pub fn by_name(name: &str, ty: DataType) -> Option<std::result::Result<Ops, ()>> {
        const SCALARS: &[&str] = &[
            "int2_ops", "int4_ops", "int8_ops", "numeric_ops", "float4_ops", "float8_ops", "bool_ops", "text_ops", "varchar_ops", "bpchar_ops",
            "bytea_ops", "date_ops", "time_ops", "timetz_ops", "timestamp_ops", "timestamptz_ops", "interval_ops", "uuid_ops", "enum_ops",
            "bit_ops", "varbit_ops", "inet_ops", "cidr_ops", "macaddr_ops", "macaddr8_ops", "oid_ops",
        ];
        if let Some(ops) = ALL.iter().copied().find(|o| !matches!(*o, Ops::Scalar | Ops::Ltree | Ops::LtreeArray) && o.name(ty) == name) {
            return Some(if ops.accepts(ty) { Ok(ops) } else { Err(()) });
        }
        // `text_ops` pasuje też do `varchar`
        let own = scalar_class(ty).map(|c| c == name || (c == "varchar_ops" && name == "text_ops"));
        SCALARS.contains(&name).then(|| if own == Some(true) { Ok(Ops::Scalar) } else { Err(()) })
    }

    /// Klasa domyślna dla typu (`None` = typ nie ma klasy dla GIN).
    pub fn default_for(t: DataType) -> Option<Ops> {
        let t = t.storage_type();
        match t {
            DataType::TsVector => Some(Ops::TsVector),
            DataType::Jsonb => Some(Ops::Jsonb),
            DataType::Base(BaseKind::Hstore) => Some(Ops::Hstore),
            t if Ops::Array.accepts(t) => Some(Ops::Array),
            t if Ops::Scalar.accepts(t) => Some(Ops::Scalar),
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
const ELEM: u8 = 9;
const EMPTY: u8 = 10;
const SCALAR: u8 = 11;
const TRIGRAM: u8 = 12;
const HSTORE_KEY: u8 = 13;
const HSTORE_PAIR: u8 = 14;
const LTREE_LABEL: u8 = 15;
const LTREE_PREFIX: u8 = 16;
const LTREE_SELF: u8 = 17;

/// Nazwa klasy [`Ops::Trigram`].
pub const TRIGRAM_OPS: &str = "gin_trgm_ops";
/// Nazwa klasy [`Ops::Hstore`].
pub const HSTORE_OPS: &str = "gin_hstore_ops";
/// Nazwa klasy [`Ops::Ltree`].
pub const LTREE_OPS: &str = "gist_ltree_ops";
/// Nazwa klasy [`Ops::LtreeArray`].
pub const LTREE_ARRAY_OPS: &str = "gist__ltree_ops";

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
        LEXEME | KEY | STRING | SCALAR | TRIGRAM | HSTORE_KEY | LTREE_LABEL => {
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
        NULL | FALSE | TRUE | EMPTY => Some(1),
        NUMBER => match *entry.get(1)? {
            1 => Some(2),
            sign @ (0 | 2) => {
                let end = if sign == 0 { 0xFF } else { 0 };
                let at = entry.get(6..)?.iter().position(|&b| b == end)?;
                Some(6 + at + 1)
            }
            _ => None,
        },
        PATH | ELEM | HSTORE_PAIR | LTREE_PREFIX | LTREE_SELF => (entry.len() >= 9).then_some(9),
        _ => None,
    }
}

/// Termy wartości kolumny: posortowane, bez powtórzeń. NULL i wartość bez termów (pusty `tsvector`, `{}`) – brak wpisów.
pub fn terms(ops: Ops, v: &Value, coll: &Collation) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    match (ops, v) {
        (Ops::TsVector, Value::TsVector(t)) => vector_terms(t, &mut out),
        (Ops::Jsonb, Value::Jsonb(j)) => json_terms(j.root(), true, &mut out),
        (Ops::JsonbPath, Value::Jsonb(j)) => path_terms(j.root(), FNV_START, &mut out),
        (Ops::Array, Value::Array(a)) => array_terms(a, coll, &mut out),
        (Ops::Trigram, v) => out.extend(v.as_str().map(trigram::set).unwrap_or_default().into_iter().map(trigram_term)),
        (Ops::Hstore, Value::Hstore(h)) => hstore_terms(h, &mut out),
        (Ops::Ltree, Value::Ltree(l)) => ltree_terms(l, &mut out),
        (Ops::LtreeArray, Value::Array(a)) => {
            for e in a.elements() {
                if let Value::Ltree(l) = e {
                    ltree_terms(l, &mut out);
                }
            }
        }
        (Ops::Scalar, v) if !v.is_null() => out.push(scalar_value_term(v, coll)),
        _ => {}
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn trigram_term(t: Trigram) -> Vec<u8> {
    text_term(TRIGRAM, &t.iter().collect::<String>())
}

fn hstore_pair_term(k: &str, v: Option<&str>) -> Vec<u8> {
    let mut h = fnv(FNV_START, k.as_bytes());
    match v {
        None => h = fnv(h, &[0]),
        Some(s) => {
            h = fnv(h, &[1]);
            h = fnv(h, s.as_bytes());
        }
    }
    let mut t = Vec::with_capacity(9);
    t.push(HSTORE_PAIR);
    t.extend_from_slice(&h.to_be_bytes());
    t
}

fn hstore_terms(h: &super::hstore::Hstore, out: &mut Vec<Vec<u8>>) {
    for (k, v) in h.pairs() {
        out.push(text_term(HSTORE_KEY, k));
        out.push(hstore_pair_term(k, v.as_deref()));
    }
}

pub fn hstore_key(k: &str) -> Plan {
    Plan::Term(text_term(HSTORE_KEY, k))
}

pub fn hstore_exists_any(a: &Array) -> Plan {
    let list: Vec<Plan> = a.elements().iter().filter_map(|v| v.as_str().map(hstore_key)).collect();
    if list.is_empty() { Plan::Empty } else { or(list) }
}

pub fn hstore_exists_all(a: &Array) -> Plan {
    if a.elements().iter().any(Value::is_null) {
        return Plan::Empty;
    }
    let list: Vec<Plan> = a.elements().iter().filter_map(|v| v.as_str().map(hstore_key)).collect();
    if list.is_empty() { Plan::All } else { and(list) }
}

pub fn hstore_contains(h: &super::hstore::Hstore) -> Plan {
    if h.is_empty() {
        return Plan::All;
    }
    let list: Vec<Plan> = h.pairs().iter().map(|(k, v)| Plan::Term(hstore_pair_term(k, v.as_deref()))).collect();
    and(list)
}

fn ltree_hash_term(kind: u8, h: u64) -> Vec<u8> {
    let mut t = Vec::with_capacity(9);
    t.push(kind);
    t.extend_from_slice(&h.to_be_bytes());
    t
}

fn path_hash(labels: &[String]) -> u64 {
    let mut h = FNV_START;
    for (i, label) in labels.iter().enumerate() {
        if i > 0 {
            h = fnv(h, b".");
        }
        h = fnv(h, label.as_bytes());
    }
    h
}

fn ltree_terms(l: &Ltree, out: &mut Vec<Vec<u8>>) {
    let mut h = FNV_START;
    out.push(ltree_hash_term(LTREE_PREFIX, h));
    for (i, label) in l.labels().iter().enumerate() {
        out.push(text_term(LTREE_LABEL, label));
        if i > 0 {
            h = fnv(h, b".");
        }
        h = fnv(h, label.as_bytes());
        out.push(ltree_hash_term(LTREE_PREFIX, h));
    }
    out.push(ltree_hash_term(LTREE_SELF, h));
}

pub fn ltree_self(l: &Ltree) -> Plan {
    Plan::Term(ltree_hash_term(LTREE_SELF, path_hash(l.labels())))
}

pub fn ltree_descendant_of(l: &Ltree) -> Plan {
    Plan::Term(ltree_hash_term(LTREE_PREFIX, path_hash(l.labels())))
}

pub fn ltree_ancestor_of(l: &Ltree) -> Plan {
    let mut h = FNV_START;
    let mut list = vec![Plan::Term(ltree_hash_term(LTREE_SELF, h))];
    for (i, label) in l.labels().iter().enumerate() {
        if i > 0 {
            h = fnv(h, b".");
        }
        h = fnv(h, label.as_bytes());
        list.push(Plan::Term(ltree_hash_term(LTREE_SELF, h)));
    }
    or(list)
}

fn ltree_variant_plan(v: &Variant) -> Option<Plan> {
    if v.incase {
        return None;
    }
    let word = v.word.as_bytes();
    if !v.anyend && !v.sublexeme {
        return Some(Plan::Term(text_term(LTREE_LABEL, &v.word)));
    }
    let prefix = if v.sublexeme && v.anyend { v.word.split('_').next().unwrap_or("") } else { &v.word };
    if word.is_empty() || prefix.is_empty() || prefix.len() > TEXT_MAX {
        return None;
    }
    let mut t = vec![LTREE_LABEL];
    push_text_body(&mut t, prefix.as_bytes());
    Some(Plan::Prefix(t))
}

pub fn ltree_lquery(q: &Lquery) -> Option<Plan> {
    let mut required = Vec::new();
    for item in q.items() {
        if item.low == 0 {
            continue;
        }
        let LqueryKind::Labels { not: false, variants } = &item.kind else { continue };
        let mut branch = Vec::with_capacity(variants.len());
        for v in variants {
            branch.push(ltree_variant_plan(v)?);
        }
        if !branch.is_empty() {
            required.push(or(branch));
        }
    }
    (!required.is_empty()).then(|| and(required))
}

pub fn ltree_lquery_any(arr: &Array) -> Option<Plan> {
    let mut branches = Vec::new();
    for e in arr.elements() {
        match e {
            Value::Null => return None,
            Value::Lquery(q) => branches.push(ltree_lquery(q)?),
            _ => return None,
        }
    }
    Some(if branches.is_empty() { Plan::Empty } else { or(branches) })
}

fn ltxt_node_plan(n: &LtxtNode) -> Option<Plan> {
    match n {
        LtxtNode::Word(v) => ltree_variant_plan(v),
        LtxtNode::Not(_) => None,
        LtxtNode::And(a, b) => match (ltxt_node_plan(a), ltxt_node_plan(b)) {
            (Some(x), Some(y)) => Some(and(vec![x, y])),
            (Some(x), None) | (None, Some(x)) => Some(x),
            (None, None) => None,
        },
        LtxtNode::Or(a, b) => Some(or(vec![ltxt_node_plan(a)?, ltxt_node_plan(b)?])),
    }
}

pub fn ltree_ltxtquery(q: &Ltxtquery) -> Option<Plan> {
    ltxt_node_plan(q.root())
}

/// Wartość zwykłego typu jako bajty, których kolejność to kolejność wartości (jak część klucza w B+drzewie; liczby całkowite krótko).
fn scalar_body(v: &Value, coll: &Collation) -> Vec<u8> {
    let mut key = Vec::with_capacity(16);
    match v {
        // numer etykiety się nie zmienia, a kolejność etykiet tak
        Value::Enum(e) => key.extend(e.label_id.to_be_bytes()),
        v => push_option(&mut key, v, KeyOpt::ASC, true, coll),
    }
    let mut t = vec![SCALAR];
    push_text_body(&mut t, &key);
    t
}

fn scalar_value_term(v: &Value, coll: &Collation) -> Vec<u8> {
    let mut t = scalar_body(v, coll);
    t.extend([0, 0]);
    t
}

fn vector_terms(t: &TsVector, out: &mut Vec<Vec<u8>>) {
    out.extend(t.lexemes().iter().map(|l| text_term(LEXEME, &l.word)));
}

/// Term dla pojedynczego (nie-NULL) elementu tablicy: skrót FNV-1a 64 klucza z `codec::push_key`.
/// Dla enuma haszujemy niezmienne `label_id`, dzięki czemu indeks GIN przetrwa przeliczenie `sort_order`.
fn array_elem_term(v: &Value, coll: &Collation) -> Vec<u8> {
    let mut key = Vec::new();
    match v {
        Value::Enum(e) => key.extend(e.label_id.to_le_bytes()),
        // innych sortowań skrót nie zna, a zapytania z niedeterministycznymi nie używają indeksu
        _ if coll.is_fold() => super::codec::push_key_collated(&mut key, v, coll),
        _ => super::codec::push_key(&mut key, v),
    }
    let mut t = Vec::with_capacity(9);
    t.push(ELEM);
    t.extend(fnv(FNV_START, &key).to_be_bytes());
    t
}

/// `array_ops`: term na każdy nie-NULL element, a dla pustej tablicy `{}` – znacznik `EMPTY`.
fn array_terms(a: &Array, coll: &Collation, out: &mut Vec<Vec<u8>>) {
    if a.is_empty() {
        out.push(vec![EMPTY]);
        return;
    }
    for v in a.elements() {
        if !v.is_null() {
            out.push(array_elem_term(v, coll));
        }
    }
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

/// Wpisy indeksu dla wartości jego części w wierszu o kluczu `row_key`.
/// Dla `ix.compact` (format 32) zwraca pary `(term, row_key)`; dla starszych indeksów `(term || row_key, &[])`.
pub fn entries(ix: &Index, values: &[Cow<Value>], row_key: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    for (i, (ops, v)) in ix.gin.iter().zip(values).enumerate() {
        for mut t in terms(*ops, v, ix.part_collation(i)) {
            if ix.gin.len() > 1 {
                t.insert(0, i as u8);
            }
            if ix.compact {
                out.push((t, row_key.to_vec()));
            } else {
                t.extend(row_key);
                out.push((t, Vec::new()));
            }
        }
    }
    out
}

// ---------------------------------------------------------------- zapytania

/// Które wiersze mogą spełnić warunek. `All` = indeks nie pomoże (np. samo `!kot`, `@> '{}'`).
/// `Empty` = żaden wiersz nie może spełnić warunku (np. `a @> ARRAY[NULL]`, `a && '{}'`).
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    All,
    Empty,
    /// Wiersze z tym termem.
    Term(Vec<u8>),
    /// Wiersze z termem zaczynającym się od tych bajtów.
    Prefix(Vec<u8>),
    /// Wiersze z termem z tego zakresu bajtów.
    Between(Vec<u8>, Range<Vec<u8>>),
    And(Vec<Plan>),
    Or(Vec<Plan>),
    /// Wiersze, które ma co najmniej tyle z tych planów.
    AtLeast(usize, Vec<Plan>),
    /// Indeks zakresów ([`super::gist`]).
    Spans(super::gist::Query),
}

impl Plan {
    /// Ten sam plan dla części `i` indeksu na kilku częściach.
    pub fn at_part(self, i: usize) -> Plan {
        let put = |mut t: Vec<u8>| {
            t.insert(0, i as u8);
            t
        };
        match self {
            Plan::Term(t) => Plan::Term(put(t)),
            Plan::Prefix(t) => Plan::Prefix(put(t)),
            Plan::Between(from, to) => Plan::Between(put(from), match to {
                Range::Included(k) => Range::Included(put(k)),
                Range::Excluded(k) => Range::Excluded(put(k)),
                Range::Unbounded => prefix_end(&[i as u8]),
            }),
            Plan::And(list) => Plan::And(list.into_iter().map(|p| p.at_part(i)).collect()),
            Plan::Or(list) => Plan::Or(list.into_iter().map(|p| p.at_part(i)).collect()),
            Plan::AtLeast(n, list) => Plan::AtLeast(n, list.into_iter().map(|p| p.at_part(i)).collect()),
            p @ (Plan::All | Plan::Empty | Plan::Spans(_)) => p,
        }
    }
}

/// Zwykła wartość w tym zakresie (granice włącznie, bo długie teksty są obcięte; resztę sprawdza wiersz).
pub fn scalar_range(from: Option<&Value>, to: Option<&Value>, coll: &Collation) -> Plan {
    let start = from.map_or_else(|| vec![SCALAR], |v| scalar_body(v, coll));
    let end = to.map_or_else(|| prefix_end(&[SCALAR]), |v| prefix_end(&scalar_value_term(v, coll)));
    Plan::Between(start, end)
}

/// Zwykła wartość równa którejś z podanych; NULL nie jest równy niczemu.
pub fn scalar_any(values: &[Value], coll: &Collation) -> Plan {
    match values.iter().filter(|v| !v.is_null()).map(|v| Plan::Term(scalar_value_term(v, coll))).collect::<Vec<_>>() {
        list if list.is_empty() => Plan::Empty,
        list => or(list),
    }
}

/// Część wspólna: warunki bez użytku znikają, `Empty` zeruje całość.
pub fn and(list: Vec<Plan>) -> Plan {
    if list.contains(&Plan::Empty) {
        return Plan::Empty;
    }
    let mut list: Vec<Plan> = list.into_iter().filter(|p| *p != Plan::All).collect();
    match list.len() {
        0 => Plan::All,
        1 => list.pop().unwrap_or(Plan::All),
        _ => Plan::And(list),
    }
}

/// Suma: jedna gałąź bez użytku = cała suma bez użytku; `Empty` znika.
pub fn or(list: Vec<Plan>) -> Plan {
    if list.is_empty() || list.contains(&Plan::All) {
        return Plan::All;
    }
    let mut list: Vec<Plan> = list.into_iter().filter(|p| *p != Plan::Empty).collect();
    match list.len() {
        0 => Plan::Empty,
        1 => list.pop().unwrap_or(Plan::Empty),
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

/// Najwięcej trójek, których naraz wymaga plan z `LIKE` albo `=`: kolejne prawie nic już nie odsiewają, a każda kosztuje szukanie w indeksie.
const MAX_TRIGRAMS: usize = 32;

fn all_trigrams(mut list: Vec<Trigram>) -> Plan {
    list.truncate(MAX_TRIGRAMS);
    and(list.into_iter().map(|t| Plan::Term(trigram_term(t))).collect())
}

/// `kolumna = stała` (`gin_trgm_ops`).
pub fn trigram_eq(text: &str) -> Plan {
    all_trigrams(trigram::set(text))
}

/// `kolumna % stała` i podobne: tekst podobny co najmniej w stopniu `limit`.
pub fn trigram_similar(text: &str, limit: f64) -> Plan {
    let list = trigram::set(text);
    match trigram::needed(list.len(), limit) {
        None => Plan::Empty,
        Some(0) => Plan::All,
        Some(n) => {
            let all = list.len();
            let list: Vec<Plan> = list.into_iter().map(|t| Plan::Term(trigram_term(t))).collect();
            if n == all { and(list) } else if n == 1 { or(list) } else { Plan::AtLeast(n, list) }
        }
    }
}

/// `kolumna LIKE wzorzec` albo `ILIKE`.
pub fn trigram_like(pattern: &str, escape: Option<char>) -> Plan {
    // kawałki między `%` i `_`
    let mut pieces = vec![String::new()];
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        let c = match c {
            c if Some(c) == escape => match chars.next() {
                Some(c) => c,
                None => return Plan::All, // błąd wzorca zgłosi wiersz
            },
            '%' | '_' => {
                pieces.push(String::new());
                continue;
            }
            c => c,
        };
        if let Some(p) = pieces.last_mut() {
            p.push(c);
        }
    }
    let last = pieces.len() - 1;
    let mut list: Vec<Trigram> = pieces.iter().enumerate().flat_map(|(i, p)| trigram::required(p, (i > 0, i < last))).collect();
    list.sort_unstable();
    list.dedup();
    all_trigrams(list)
}

/// `kolumna ~ wzorzec`; `None` = błędny wzorzec (zgłosi go wiersz).
pub fn trigram_regex(pattern: &str, icase: bool) -> Option<Plan> {
    fn plan(n: &Need) -> Plan {
        match n {
            Need::Piece(p) => all_trigrams(trigram::required(p, (true, true))),
            Need::All(list) => and(list.iter().map(plan).collect()),
            Need::Any(list) if list.is_empty() => Plan::Empty,
            Need::Any(list) => or(list.iter().map(plan).collect()),
        }
    }
    regex::compile(pattern, icase).ok().map(|r| plan(&r.needs()))
}

/// `kolumna @> dokument`: wiersz musi mieć wszystkie termy dokumentu.
pub fn contains(ops: Ops, doc: &Jsonb) -> Plan {
    let list = match ops {
        Ops::TsVector | Ops::Array | Ops::Scalar | Ops::Trigram | Ops::Hstore | Ops::Ltree | Ops::LtreeArray => return Plan::All,
        ops => terms(ops, &Value::Jsonb(doc.clone()), &Collation::default()),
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
    if all && keys.iter().any(Option::is_none) {
        return Plan::Empty;
    }
    let list: Vec<Plan> = keys.iter().flatten().map(|k| exists(ops, k)).collect();
    if !all && list.is_empty() {
        return Plan::Empty;
    }
    if all { and(list) } else { or(list) }
}

fn array_elem_terms(a: &Array, coll: &Collation) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = a.elements().iter().filter(|v| !v.is_null()).map(|v| array_elem_term(v, coll)).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// `kolumna @> stała` (`array_ops`): NULL w stałej = zawsze false; `{}` = pełny skan; inaczej AND wszystkich elementów.
pub fn array_contains(a: &Array, coll: &Collation) -> Plan {
    if a.elements().iter().any(Value::is_null) {
        return Plan::Empty;
    }
    if a.is_empty() {
        return Plan::All;
    }
    and(array_elem_terms(a, coll).into_iter().map(Plan::Term).collect())
}

/// `kolumna && stała` (`array_ops`): brak nie-NULL elementów = zawsze false; inaczej OR wszystkich nie-NULL elementów.
pub fn array_overlaps(a: &Array, coll: &Collation) -> Plan {
    let list: Vec<Plan> = array_elem_terms(a, coll).into_iter().map(Plan::Term).collect();
    if list.is_empty() { Plan::Empty } else { or(list) }
}

/// `kolumna <@ stała` (`array_ops`): pusta tablica też pasuje (`EMPTY`), albo którykolwiek nie-NULL element ze stałej.
pub fn array_contained_by(a: &Array, coll: &Collation) -> Plan {
    let mut list = vec![Plan::Term(vec![EMPTY])];
    list.extend(array_elem_terms(a, coll).into_iter().map(Plan::Term));
    or(list)
}

/// `kolumna = stała` (`array_ops`): `{}` szuka `EMPTY`, niepusta z nie-NULL elementami – AND po nich, same NULL-e – pełny skan.
pub fn array_eq(a: &Array, coll: &Collation) -> Plan {
    if a.is_empty() {
        return Plan::Term(vec![EMPTY]);
    }
    let list: Vec<Plan> = array_elem_terms(a, coll).into_iter().map(Plan::Term).collect();
    if list.is_empty() { Plan::All } else { and(list) }
}

fn term_range(p: &Plan) -> (Vec<u8>, Range<Vec<u8>>) {
    match p {
        Plan::Term(t) | Plan::Prefix(t) => (t.clone(), prefix_end(t)),
        Plan::Between(from, to) => (from.clone(), to.clone()),
        _ => (Vec::new(), Range::Unbounded),
    }
}

/// Plany od tego, który ma najmniej wierszy.
fn by_size<'a>(list: impl IntoIterator<Item = &'a Plan>, compact: bool, root: u64, source: &mut impl PageRead) -> Result<Vec<(f64, &'a Plan)>> {
    let mut out = list.into_iter().map(|p| Ok((estimate(p, compact, root, source)?, p))).collect::<Result<Vec<_>>>()?;
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(out)
}

/// Szacowana liczba wierszy.
pub fn estimate(plan: &Plan, compact: bool, root: u64, source: &mut impl PageRead) -> Result<f64> {
    Ok(match plan {
        Plan::All => f64::INFINITY,
        Plan::Empty => 0.0,
        Plan::Term(_) | Plan::Prefix(_) | Plan::Between(..) => {
            let (start, end) = term_range(plan);
            let end_ref = match &end {
                Range::Included(k) | Range::Excluded(k) => Some(&k[..]),
                Range::Unbounded => None,
            };
            let est = BTree::new(&mut *source, Root::Fixed(root)).estimate(&start, end_ref)?;
            if !compact || est == 0.0 {
                return Ok(est);
            }
            let cap = if est <= 16.0 { usize::MAX } else { 8 };
            let mut scan = Scan::new(Root::Fixed(root), Range::Included(start), end);
            let (mut total, mut chunks) = (0f64, 0usize);
            while chunks < cap
                && let Some(n) = scan.next_entry(&mut *source, |_, v| Ok(1 + postings::posting_count(v)?))
            {
                total += n? as f64;
                chunks += 1;
            }
            if est <= 16.0 { total } else if chunks == 0 { est } else { est * (total / chunks as f64) }
        }
        Plan::Spans(q) => q.estimate(root, source)?,
        Plan::And(list) => list.iter().map(|p| estimate(p, compact, root, source)).try_fold(f64::INFINITY, |a, b| Ok::<_, Error>(a.min(b?)))?,
        Plan::Or(list) => list.iter().map(|p| estimate(p, compact, root, source)).sum::<Result<f64>>()?,
        Plan::AtLeast(n, list) => {
            let sizes = by_size(list, compact, root, source)?;
            // każdy szukany wiersz jest na `n` listach, w tym na którejś z najkrótszych
            let (all, first): (f64, f64) = (sizes.iter().map(|s| s.0).sum(), sizes[..=sizes.len().saturating_sub(*n)].iter().map(|s| s.0).sum());
            first.min(all / *n as f64)
        }
    })
}

/// Ile wpisów następnego warunku wolno przeczytać na każdy już znaleziony wiersz. Odczyt wiersza kosztuje tyle co kilka wpisów, więc
/// częsty warunek (`tenant = 5`) obok rzadkiego (`tags @> '{x}'`) taniej sprawdzić na samych wierszach.
const ENTRIES_PER_ROW: f64 = 8.0;

/// Lista wierszy jednego termu, którą przy AND czytamy bez wcześniejszego szacowania.
const SHORT_LIST: usize = 256;

/// Klucze wierszy z termem, rosnąco; `None`, gdy jest ich więcej niż `limit`.
fn fetch_term(t: &[u8], limit: usize, compact: bool, root: u64, source: &mut impl PageRead) -> Result<Option<Vec<Vec<u8>>>> {
    let mut scan = Scan::new(Root::Fixed(root), Range::Included(t.to_vec()), prefix_end(t));
    let mut keys = Vec::new();
    if compact {
        let mut over = false;
        while let Some(res) = scan.next_entry(source, |k, v| {
            let k0 = k.get(t.len()..).ok_or_else(|| Error::Corruption("malformed GIN index entry".into()))?;
            let cnt = 1 + postings::posting_count(v)?;
            if keys.len().saturating_add(cnt) >= limit {
                over = true;
                return Ok(());
            }
            postings::decode_chunk(k0, v, &mut keys)
        }) {
            res?;
            if over {
                return Ok(None);
            }
        }
        return Ok(Some(keys));
    }
    while let Some(e) = scan.next_entry(source, |k, _| {
        Ok(k.get(t.len()..).ok_or_else(|| Error::Corruption("malformed GIN index entry".into()))?.to_vec())
    }) {
        if keys.len() == limit {
            return Ok(None);
        }
        keys.push(e?);
    }
    Ok(Some(keys))
}

/// Klucze wierszy z planu, rosnąco, bez powtórzeń. `parts` = wpisy zaczynają się numerem części.
pub fn fetch(plan: &Plan, parts: bool, compact: bool, root: u64, source: &mut impl PageRead) -> Result<Vec<Vec<u8>>> {
    let corrupt = || Error::Corruption("malformed GIN index entry".into());
    Ok(match plan {
        Plan::All => return Err(Error::Corruption("GIN plan without terms".into())),
        Plan::Empty => Vec::new(),
        Plan::Term(t) => fetch_term(t, usize::MAX, compact, root, source)?.unwrap_or_default(),
        Plan::Prefix(_) | Plan::Between(..) => {
            let skip = usize::from(parts);
            let (start, end) = term_range(plan);
            let mut scan = Scan::new(Root::Fixed(root), Range::Included(start), end);
            let mut keys = Vec::new();
            if compact {
                while let Some(res) = scan.next_entry(source, |k, v| {
                    let n = k.get(skip..).and_then(term_len).ok_or_else(corrupt)?;
                    postings::decode_chunk(&k[skip + n..], v, &mut keys)
                }) {
                    res?;
                }
            } else {
                while let Some(e) = scan.next_entry(source, |k, _| {
                    let n = k.get(skip..).and_then(term_len).ok_or_else(corrupt)?;
                    Ok(k[skip + n..].to_vec())
                }) {
                    keys.push(e?);
                }
            }
            keys.sort_unstable();
            keys.dedup();
            keys
        }
        Plan::Spans(q) => q.fetch(root, source)?,
        Plan::And(list) => {
            let mut result: Option<Vec<Vec<u8>>> = None;
            // krótkie listy od razu, bo szacowanie kosztuje tyle co ich odczyt
            let mut rest = Vec::new();
            for p in list {
                let Plan::Term(t) = p else {
                    rest.push(p);
                    continue;
                };
                let limit = result.as_ref().map_or(SHORT_LIST, |r| r.len() * ENTRIES_PER_ROW as usize);
                match (fetch_term(t, limit, compact, root, source)?, result.take()) {
                    (Some(keys), None) => result = Some(keys),
                    (Some(keys), Some(have)) => result = Some(intersect(have, keys)),
                    // za długa, żeby pomogła znalezionym już wierszom
                    (None, Some(have)) => result = Some(have),
                    (None, None) => rest.push(p),
                }
                if result.as_ref().is_some_and(Vec::is_empty) {
                    return Ok(Vec::new());
                }
            }
            // reszta od najrzadszego
            for (cost, p) in by_size(rest, compact, root, source)? {
                if result.as_ref().is_some_and(|r| cost > r.len() as f64 * ENTRIES_PER_ROW) {
                    break;
                }
                let keys = fetch(p, parts, compact, root, source)?;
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
        Plan::AtLeast(n, list) => {
            let sizes = by_size(list, compact, root, source)?;
            // wiersz, którego nie ma na żadnej z tych list, jest najwyżej na `n - 1` pozostałych
            let (first, rest) = sizes.split_at(sizes.len() + 1 - *n);
            let mut all = Vec::new();
            for (_, p) in first {
                all.extend(fetch(p, parts, compact, root, source)?);
            }
            // każda lista jest bez powtórzeń, więc wiersz stoi obok siebie tyle razy, na ilu listach jest
            all.sort_unstable();
            let mut found: Vec<(Vec<u8>, usize)> = all.chunk_by(|a, b| a == b).map(|same| (same[0].clone(), same.len())).collect();
            let mut needed = *n;
            for (i, (size, p)) in rest.iter().enumerate() {
                if *size > found.len() as f64 * ENTRIES_PER_ROW {
                    // długie listy taniej sprawdzić na samych wierszach, więc przyjmujemy, że każdy na nich jest
                    needed = needed.saturating_sub(rest.len() - i);
                    break;
                }
                let mut keys = fetch(p, parts, compact, root, source)?.into_iter().peekable();
                for (key, count) in &mut found {
                    while keys.next_if(|k| k < key).is_some() {}
                    *count += usize::from(keys.next_if(|k| k == key).is_some());
                }
                let left = rest.len() - i - 1;
                found.retain(|f| f.1 + left >= needed);
            }
            found.into_iter().filter(|f| f.1 >= needed).map(|f| f.0).collect()
        }
        Plan::Or(list) => {
            let mut all = Vec::new();
            for p in list {
                all.extend(fetch(p, parts, compact, root, source)?);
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

    fn terms(ops: Ops, v: &Value) -> Vec<Vec<u8>> {
        super::terms(ops, v, &Collation::default())
    }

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
        // tablice (`array_ops`): stały term 9 B na element, `EMPTY` (1 B) dla `{}`, równe wartości → ten sam term
        let a1 = Value::from(Array::new(DataType::Numeric(None), vec![Value::Numeric("1.0".parse().unwrap()), Value::Null]));
        let a2 = Value::from(Array::new(DataType::Numeric(None), vec![Value::Numeric("1.00".parse().unwrap())]));
        assert_eq!(terms(Ops::Array, &a1), terms(Ops::Array, &a2));
        assert!(terms(Ops::Array, &a1).iter().all(|t| term_len(t) == Some(9)));
        let empty = Value::from(Array::empty(DataType::Integer));
        assert_eq!(terms(Ops::Array, &empty), vec![vec![EMPTY]]);
        assert_eq!(term_len(&[EMPTY]), Some(1));
        let long_arr = Value::from(Array::new(DataType::Text, vec![Value::Text(long)]));
        assert_eq!(terms(Ops::Array, &long_arr)[0].len(), 9);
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
        // plany array_ops
        let empty = Array::empty(DataType::Integer);
        let with_null = Array::new(DataType::Integer, vec![Value::Integer(1), Value::Null]);
        let pair = Array::new(DataType::Integer, vec![Value::Integer(1), Value::Integer(2)]);
        assert_eq!(array_contains(&empty, &Collation::default()), Plan::All);
        assert_eq!(array_contains(&with_null, &Collation::default()), Plan::Empty);
        assert!(matches!(array_contains(&pair, &Collation::default()), Plan::And(l) if l.len() == 2));
        assert_eq!(array_overlaps(&empty, &Collation::default()), Plan::Empty);
        assert!(matches!(array_overlaps(&pair, &Collation::default()), Plan::Or(l) if l.len() == 2));
        assert_eq!(array_contained_by(&empty, &Collation::default()), Plan::Term(vec![EMPTY]));
        assert!(matches!(array_contained_by(&pair, &Collation::default()), Plan::Or(l) if l.len() == 3 && l.contains(&Plan::Term(vec![EMPTY]))));
        assert_eq!(array_eq(&empty, &Collation::default()), Plan::Term(vec![EMPTY]));
        assert_eq!(array_eq(&Array::new(DataType::Integer, vec![Value::Null]), &Collation::default()), Plan::All);
    }
}
