//! Zakresy (`int4range`, `daterange`...) i wielozakresy (`int4multirange`...) jak w PostgreSQL (0.12.0, 24c).
//!
//! Zakres to dwa końce albo „pusty”. Zakresy liczb całkowitych i dat mają zawsze postać `[a,b)`, więc `[1,3]` i `[1,4)`
//! to ta sama wartość. Wielozakres to lista zakresów: posortowana, bez pustych i bez stykających się.
//!
//! W wierszu (format pliku 28): `[długość varint][postać]`. Postać zakresu: bajt flag (1 = pusty, 2 = dolny koniec należy,
//! 4 = górny należy, 8 = jest dolny koniec, 16 = jest górny) i końce jak w kolumnie typu elementu. Postać wielozakresu:
//! `[liczba varint]` i zakresy. Klucz: `0` = pusty albo `1`, dolny koniec (`0` = brak, `1` + wartość + `0` należy / `1` nie),
//! górny (`1` + wartość + `0` nie należy / `1` należy, `2` = brak); wielozakres: klucze zakresów i `0`. Kolejność bajtów
//! jest kolejnością wartości.

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use super::codec::{self, Reader, put_varint};
use super::collation::Collation;
use super::datetime;
use super::range_type;
use super::types::{DataType, Value, parse_text};
use crate::error::{Error, Result, sql_err};

/// Kind of range type specifying the bound element type.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RangeKind {
    Integer,
    BigInt,
    Numeric,
    Timestamp,
    Timestamptz,
    Date,
    /// User-defined range type (`CREATE TYPE ... AS RANGE`) identified by catalog ID.
    User(u32),
}

impl RangeKind {
    pub(crate) const ALL: [RangeKind; 6] =
        [RangeKind::Integer, RangeKind::BigInt, RangeKind::Numeric, RangeKind::Timestamp, RangeKind::Timestamptz, RangeKind::Date];

    /// Returns the element [`DataType`] of this range's bounds.
    pub fn element(self) -> DataType {
        match self {
            RangeKind::Integer => DataType::Integer,
            RangeKind::BigInt => DataType::BigInt,
            RangeKind::Numeric => DataType::Numeric(None),
            RangeKind::Timestamp => DataType::Timestamp(6),
            RangeKind::Timestamptz => DataType::Timestamptz(6),
            RangeKind::Date => DataType::Date,
            RangeKind::User(id) => range_type::with(id, |r| r.def.subtype).unwrap_or(DataType::Text),
        }
    }

    /// Typ, jaki mają same wartości końców: `varchar`, `varbit` i domena leżą w nich tak jak typ, na którym stoją.
    pub(crate) fn stored_element(self) -> DataType {
        match self.element().storage_type().general() {
            DataType::Varchar(_) => DataType::Text,
            DataType::VarBit(_) => DataType::Bit(None),
            t => t,
        }
    }

    /// Sortowanie końców.
    pub(crate) fn collation(self) -> Collation {
        match self {
            RangeKind::User(id) => range_type::with(id, |r| if r.def.subtype.folds_case() { Collation::fold() } else { r.def.collation.clone() }).unwrap_or_default(),
            _ => Collation::default(),
        }
    }

    /// Nazwa wbudowanego typu zakresu albo wielozakresu; typ użytkownika ma ją w katalogu, tu dostaje ogólną.
    pub(crate) const fn base_name(self, multi: bool) -> &'static str {
        match (self, multi) {
            (RangeKind::Integer, false) => "int4range",
            (RangeKind::BigInt, false) => "int8range",
            (RangeKind::Numeric, false) => "numrange",
            (RangeKind::Timestamp, false) => "tsrange",
            (RangeKind::Timestamptz, false) => "tstzrange",
            (RangeKind::Date, false) => "daterange",
            (RangeKind::User(_), false) => "range",
            (RangeKind::Integer, true) => "int4multirange",
            (RangeKind::BigInt, true) => "int8multirange",
            (RangeKind::Numeric, true) => "nummultirange",
            (RangeKind::Timestamp, true) => "tsmultirange",
            (RangeKind::Timestamptz, true) => "tstzmultirange",
            (RangeKind::Date, true) => "datemultirange",
            (RangeKind::User(_), true) => "multirange",
        }
    }

    /// Nazwa typu zakresu.
    pub fn name(self) -> String {
        DataType::Range(self).shown().into_owned()
    }

    /// Nazwa typu wielozakresu.
    pub fn multi_name(self) -> String {
        DataType::Multirange(self).shown().into_owned()
    }

    pub(crate) const fn array_name(self, multi: bool) -> &'static str {
        match (self, multi) {
            (RangeKind::Integer, false) => "int4range[]",
            (RangeKind::BigInt, false) => "int8range[]",
            (RangeKind::Numeric, false) => "numrange[]",
            (RangeKind::Timestamp, false) => "tsrange[]",
            (RangeKind::Timestamptz, false) => "tstzrange[]",
            (RangeKind::Date, false) => "daterange[]",
            (RangeKind::User(_), false) => "range[]",
            (RangeKind::Integer, true) => "int4multirange[]",
            (RangeKind::BigInt, true) => "int8multirange[]",
            (RangeKind::Numeric, true) => "nummultirange[]",
            (RangeKind::Timestamp, true) => "tsmultirange[]",
            (RangeKind::Timestamptz, true) => "tstzmultirange[]",
            (RangeKind::Date, true) => "datemultirange[]",
            (RangeKind::User(_), true) => "multirange[]",
        }
    }

    pub(crate) const fn array_udt(self, multi: bool) -> &'static str {
        match (self, multi) {
            (RangeKind::Integer, false) => "_int4range",
            (RangeKind::BigInt, false) => "_int8range",
            (RangeKind::Numeric, false) => "_numrange",
            (RangeKind::Timestamp, false) => "_tsrange",
            (RangeKind::Timestamptz, false) => "_tstzrange",
            (RangeKind::Date, false) => "_daterange",
            (RangeKind::User(_), false) => "_range",
            (RangeKind::Integer, true) => "_int4multirange",
            (RangeKind::BigInt, true) => "_int8multirange",
            (RangeKind::Numeric, true) => "_nummultirange",
            (RangeKind::Timestamp, true) => "_tsmultirange",
            (RangeKind::Timestamptz, true) => "_tstzmultirange",
            (RangeKind::Date, true) => "_datemultirange",
            (RangeKind::User(_), true) => "_multirange",
        }
    }

    /// Kod wbudowanego rodzaju w katalogu (1–6).
    pub(crate) fn code(self) -> u32 {
        RangeKind::ALL.iter().position(|k| *k == self).map_or(0, |i| i as u32 + 1)
    }

    pub(crate) fn from_code(code: u32) -> Option<RangeKind> {
        RangeKind::ALL.get((code as usize).checked_sub(1)?).copied()
    }

    /// Wbudowany typ o tej nazwie: zakres (`false`) albo wielozakres (`true`).
    pub(crate) fn by_name(name: &str) -> Option<(RangeKind, bool)> {
        RangeKind::ALL.iter().find_map(|&k| match name {
            n if n == k.base_name(false) => Some((k, false)),
            n if n == k.base_name(true) => Some((k, true)),
            _ => None,
        })
    }
}

/// Koniec zakresu; `value = None` = bez ograniczenia z tej strony.
#[derive(Debug, Clone, PartialEq)]
struct Edge {
    value: Option<Value>,
    inclusive: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Lower,
    Upper,
}

/// Porównanie samych wartości końców (bez tego, czy koniec należy do zakresu).
fn cmp_values(coll: &Collation, a: &Edge, sa: Side, b: &Edge, sb: Side) -> Ordering {
    let outside = |s: Side| if s == Side::Lower { Ordering::Less } else { Ordering::Greater };
    match (&a.value, &b.value) {
        (None, None) if sa == sb => Ordering::Equal,
        (None, _) => outside(sa),
        (_, None) => outside(sb).reverse(),
        (Some(x), Some(y)) => coll.compare_value(x, y),
    }
}

/// Kolejność końców na osi: `[1` jest przed `(1`, a `1)` przed `1]`.
fn cmp_edges(coll: &Collation, a: &Edge, sa: Side, b: &Edge, sb: Side) -> Ordering {
    // przesunięcie końca, który nie należy: dolny zaczyna się tuż za wartością, górny kończy się tuż przed nią
    let shift = |e: &Edge, s: Side| match (e.inclusive || e.value.is_none(), s) {
        (true, _) => 0,
        (false, Side::Lower) => 1,
        (false, Side::Upper) => -1,
    };
    cmp_values(coll, a, sa, b, sb).then_with(|| shift(a, sa).cmp(&shift(b, sb)))
}

/// Czy górny koniec `a` i dolny koniec `b` stykają się bez dziury i bez wspólnego punktu?
/// (Zakresy liczb całkowitych i dat mają postać `[a,b)`, więc wystarczy porównać wartości).
fn touch(coll: &Collation, a: &Edge, b: &Edge) -> bool {
    a.value.is_some() && b.value.is_some() && cmp_values(coll, a, Side::Upper, b, Side::Lower).is_eq() && a.inclusive != b.inclusive
}

/// Surowe krańce zakresu (wypożyczone i własne) używane przy zapisie tymczasowym na dysk.
pub(crate) type RawEdges<'a> = ((Option<&'a Value>, bool), (Option<&'a Value>, bool));
pub(crate) type OwnedEdges = ((Option<Value>, bool), (Option<Value>, bool));

/// A range value (for example `[2026-12-01,2026-12-24)`).
#[derive(Debug, Clone, PartialEq)]
pub struct Range {
    kind: RangeKind,
    /// `None` = pusty.
    edges: Option<(Edge, Edge)>,
    /// Sortowanie końców, żeby porównania nie szukały definicji typu. Pusty zakres ma domyślne, bo nie ma czego porównać.
    coll: Collation,
}

fn malformed(s: &str, multi: bool, detail: &str) -> Error {
    let what = if multi { "multirange" } else { "range" };
    sql_err("22P02", format!("malformed {what} literal: \"{s}\"")).with_detail(detail)
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0B' | '\x0C')
}

const UNEXPECTED_END: &str = "Unexpected end of input.";

/// Koniec zakresu w tekście do `,`, `)` albo `]`: cudzysłowy i `\` jak w PostgreSQL. `None` = brak ograniczenia.
fn parse_edge<'t>(rest: &'t str, whole: &str) -> Result<(Option<String>, &'t str)> {
    if rest.starts_with([',', ')', ']']) {
        return Ok((None, rest));
    }
    let (mut out, mut quoted) = (String::new(), false);
    let mut chars = rest.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            ',' | ')' | ']' if !quoted => return Ok((Some(out), &rest[i..])),
            '\\' => match chars.next() {
                Some((_, c)) => out.push(c),
                None => break,
            },
            '"' if !quoted => quoted = true,
            '"' if chars.next_if(|x| x.1 == '"').is_some() => out.push('"'),
            '"' => quoted = false,
            c => out.push(c),
        }
    }
    Err(malformed(whole, false, UNEXPECTED_END))
}

impl Range {
    pub fn empty(kind: RangeKind) -> Range {
        Range { kind, edges: None, coll: Collation::default() }
    }

    /// Constructs a range with optional `lower` and `upper` bounds (`None` = unbounded).
    /// `lower_inc` and `upper_inc` indicate whether each bound is inclusive.
    pub fn new(kind: RangeKind, lower: Option<Value>, upper: Option<Value>, lower_inc: bool, upper_inc: bool) -> Result<Range> {
        let stored = kind.stored_element();
        for v in lower.iter().chain(&upper) {
            if v.data_type().map(DataType::general) != Some(stored.value_type()) {
                let given = v.data_type().map_or("null".into(), DataType::shown);
                return Err(sql_err("22023", format!("range bound of type {given} does not match range type {}", kind.name())));
            }
            v.validate()?;
        }
        Range::build(kind, Edge { value: lower, inclusive: lower_inc }, Edge { value: upper, inclusive: upper_inc })
    }

    fn build(kind: RangeKind, mut lower: Edge, mut upper: Edge) -> Result<Range> {
        lower.inclusive &= lower.value.is_some();
        upper.inclusive &= upper.value.is_some();
        let coll = kind.collation();
        if !Range::ordered(&coll, &lower, &upper)? {
            return Ok(Range::empty(kind));
        }
        if matches!(kind, RangeKind::Integer | RangeKind::BigInt | RangeKind::Date) {
            // jedna postać dla równych zakresów: `[a,b)`
            // nieskończona data zostaje taka, jaką podano: `[2020-01-01,infinity]`
            let finite = |v: &&mut Value| !matches!(v, Value::Date(d) if !datetime::is_finite_date(*d));
            if let Some(v) = lower.value.as_mut().filter(|_| !lower.inclusive).filter(finite) {
                step(v)?;
                lower.inclusive = true;
            }
            if let Some(v) = upper.value.as_mut().filter(|_| upper.inclusive).filter(finite) {
                step(v)?;
                upper.inclusive = false;
            }
            if !Range::ordered(&coll, &lower, &upper)? {
                return Ok(Range::empty(kind));
            }
        }
        Ok(Range { kind, edges: Some((lower, upper)), coll })
    }

    /// Czy między końcami coś leży? Końce w złej kolejności to błąd.
    fn ordered(coll: &Collation, lower: &Edge, upper: &Edge) -> Result<bool> {
        match cmp_values(coll, lower, Side::Lower, upper, Side::Upper) {
            Ordering::Greater => Err(sql_err("22000", "range lower bound must be less than or equal to range upper bound")),
            Ordering::Equal => Ok(lower.inclusive && upper.inclusive),
            Ordering::Less => Ok(true),
        }
    }

    pub fn parse(s: &str, kind: RangeKind) -> Result<Range> {
        let bad = |detail: &str| malformed(s, false, detail);
        let text = s.trim_start_matches(is_space);
        if text.get(..5).is_some_and(|w| w.eq_ignore_ascii_case("empty")) {
            return match text[5..].trim_start_matches(is_space) {
                "" => Ok(Range::empty(kind)),
                _ => Err(bad("Junk after \"empty\" key word.")),
            };
        }
        let lower_inc = text.starts_with('[');
        let Some(rest) = text.strip_prefix(['[', '(']) else { return Err(bad("Missing left parenthesis or bracket.")) };
        let (lower, rest) = parse_edge(rest, s)?;
        let Some(rest) = rest.strip_prefix(',') else { return Err(bad("Missing comma after lower bound.")) };
        let (upper, rest) = parse_edge(rest, s)?;
        let upper_inc = rest.starts_with(']');
        let Some(rest) = rest.strip_prefix([']', ')']) else { return Err(bad("Too many commas.")) };
        if !rest.trim_start_matches(is_space).is_empty() {
            return Err(bad("Junk after right parenthesis or bracket."));
        }
        let read = |v: Option<String>| v.map(|v| parse_text(&v, kind.element())).transpose();
        Range::build(kind, Edge { value: read(lower)?, inclusive: lower_inc }, Edge { value: read(upper)?, inclusive: upper_inc })
    }

    pub fn kind(&self) -> RangeKind {
        self.kind
    }

    /// Surowe końce i sortowanie zakresu (do bezstratnego zapisu tymczasowego na dysk).
    pub(crate) fn raw_parts(&self) -> (RangeKind, Option<RawEdges<'_>>, &Collation) {
        let edges = self.edges.as_ref().map(|(l, u)| ((l.value.as_ref(), l.inclusive), (u.value.as_ref(), u.inclusive)));
        (self.kind, edges, &self.coll)
    }

    pub(crate) fn from_raw(kind: RangeKind, edges: Option<OwnedEdges>, coll: Collation) -> Range {
        let edges = edges.map(|((lv, li), (uv, ui))| (Edge { value: lv, inclusive: li }, Edge { value: uv, inclusive: ui }));
        Range { kind, edges, coll }
    }

    pub(crate) fn collation(&self) -> &Collation {
        &self.coll
    }

    pub fn is_empty(&self) -> bool {
        self.edges.is_none()
    }

    /// Returns the lower bound, or `None` if unbounded or empty.
    pub fn lower(&self) -> Option<&Value> {
        self.edges.as_ref()?.0.value.as_ref()
    }

    /// Returns the upper bound, or `None` if unbounded or empty.
    pub fn upper(&self) -> Option<&Value> {
        self.edges.as_ref()?.1.value.as_ref()
    }

    /// Ten sam zakres z końcami zamienionymi przez `f`, która nie zmienia ich kolejności (nowa nazwa etykiety `ENUM`).
    pub(crate) fn relabeled(&self, mut f: impl FnMut(&Value) -> Value) -> Range {
        let mut edge = |e: &Edge| Edge { value: e.value.as_ref().map(&mut f), inclusive: e.inclusive };
        Range { edges: self.edges.as_ref().map(|(a, b)| (edge(a), edge(b))), ..self.clone() }
    }

    pub fn lower_inclusive(&self) -> bool {
        self.edges.as_ref().is_some_and(|e| e.0.inclusive)
    }

    pub fn upper_inclusive(&self) -> bool {
        self.edges.as_ref().is_some_and(|e| e.1.inclusive)
    }

    /// Zakres jako lista: pusty = żadnego. Dzięki temu zakres i wielozakres mają wspólny kod działań.
    pub(crate) fn as_slice(&self) -> &[Range] {
        if self.is_empty() { &[] } else { std::slice::from_ref(self) }
    }

    fn ends(&self) -> (&Edge, &Edge) {
        let e = self.edges.as_ref().expect("a list of ranges has no empty ones");
        (&e.0, &e.1)
    }

    fn holds(&self, other: &Range) -> bool {
        let ((al, au), (bl, bu)) = (self.ends(), other.ends());
        cmp_edges(&self.coll, al, Side::Lower, bl, Side::Lower).is_le() && cmp_edges(&self.coll, au, Side::Upper, bu, Side::Upper).is_ge()
    }

    fn meets(&self, other: &Range) -> bool {
        let ((al, au), (bl, bu)) = (self.ends(), other.ends());
        cmp_edges(&self.coll, al, Side::Lower, bu, Side::Upper).is_le() && cmp_edges(&self.coll, bl, Side::Lower, au, Side::Upper).is_le()
    }

    /// Najmniejszy zakres, w którym mieszczą się oba (`range_merge`).
    pub(crate) fn merge(&self, other: &Range) -> Range {
        if self.is_empty() {
            return other.clone();
        }
        if other.is_empty() {
            return self.clone();
        }
        let ((al, au), (bl, bu)) = (self.ends(), other.ends());
        let lower = if cmp_edges(&self.coll, al, Side::Lower, bl, Side::Lower).is_le() { al } else { bl };
        let upper = if cmp_edges(&self.coll, au, Side::Upper, bu, Side::Upper).is_ge() { au } else { bu };
        Range { kind: self.kind, edges: Some((lower.clone(), upper.clone())), coll: self.coll.clone() }
    }

    pub(crate) fn intersect(&self, other: &Range) -> Range {
        if self.is_empty() || other.is_empty() || !self.meets(other) {
            return Range::empty(self.kind);
        }
        let ((al, au), (bl, bu)) = (self.ends(), other.ends());
        let lower = if cmp_edges(&self.coll, al, Side::Lower, bl, Side::Lower).is_ge() { al } else { bl };
        let upper = if cmp_edges(&self.coll, au, Side::Upper, bu, Side::Upper).is_le() { au } else { bu };
        Range { kind: self.kind, edges: Some((lower.clone(), upper.clone())), coll: self.coll.clone() }
    }

    pub(crate) fn union(&self, other: &Range) -> Result<Range> {
        let (a, b) = (self.as_slice(), other.as_slice());
        if !a.is_empty() && !b.is_empty() && !overlaps(a, b) && !adjacent(a, b) {
            return Err(sql_err("22000", "result of range union would not be contiguous"));
        }
        Ok(self.merge(other))
    }

    /// To, co zostaje po wycięciu `other`: najwyżej dwa kawałki.
    fn cut(&self, other: &Range) -> Vec<Range> {
        if !self.meets(other) {
            return vec![self.clone()];
        }
        let ((al, au), (bl, bu)) = (self.ends(), other.ends());
        let mut out = Vec::new();
        let flip = |e: &Edge| Edge { value: e.value.clone(), inclusive: !e.inclusive };
        if cmp_edges(&self.coll, al, Side::Lower, bl, Side::Lower).is_lt() {
            out.push(Range { kind: self.kind, edges: Some((al.clone(), flip(bl))), coll: self.coll.clone() });
        }
        if cmp_edges(&self.coll, au, Side::Upper, bu, Side::Upper).is_gt() {
            out.push(Range { kind: self.kind, edges: Some((flip(bu), au.clone())), coll: self.coll.clone() });
        }
        out
    }

    pub(crate) fn minus(&self, other: &Range) -> Result<Range> {
        if self.is_empty() || other.is_empty() {
            return Ok(self.clone());
        }
        let mut left = self.cut(other);
        match left.len() {
            0 => Ok(Range::empty(self.kind)),
            1 => Ok(left.remove(0)),
            _ => Err(sql_err("22000", "result of range difference would not be contiguous")),
        }
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        let Some((lower, upper)) = &self.edges else { return out.push(EMPTY) };
        let mut flags = 0;
        for (set, bit) in [(lower.inclusive, LOWER_INC), (upper.inclusive, UPPER_INC), (lower.value.is_some(), HAS_LOWER), (upper.value.is_some(), HAS_UPPER)] {
            flags |= if set { bit } else { 0 };
        }
        out.push(flags);
        lower.value.iter().chain(&upper.value).for_each(|v| codec::put_value(out, v));
    }

    /// `None` = uszkodzone dane.
    pub(crate) fn decode(r: &mut Reader, kind: RangeKind) -> Option<Range> {
        let flags = r.u8().ok()?;
        if flags == EMPTY {
            return Some(Range::empty(kind));
        }
        if flags & !(LOWER_INC | UPPER_INC | HAS_LOWER | HAS_UPPER) != 0 {
            return None;
        }
        let mut edge = |has: u8, inc: u8| {
            let value = if flags & has != 0 { Some(r.value(kind.element()).ok()?) } else { None };
            Some(Edge { value, inclusive: flags & inc != 0 })
        };
        let (lower, upper) = (edge(HAS_LOWER, LOWER_INC)?, edge(HAS_UPPER, UPPER_INC)?);
        // zapisany zakres ma już swoją jedyną postać
        let built = Range::build(kind, lower.clone(), upper.clone()).ok()?;
        // końców zakresu użytkownika nikt nie przelicza, a porównanie wprost odrzuciłoby `NaN`
        let same = match (&built.edges, kind) {
            (Some((l, u)), RangeKind::User(_)) => l.inclusive == lower.inclusive && u.inclusive == upper.inclusive,
            (edges, _) => edges.as_ref().is_some_and(|(l, u)| *l == lower && *u == upper),
        };
        same.then_some(built)
    }

    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        let Some((lower, upper)) = &self.edges else { return out.push(0) };
        out.push(1);
        match &lower.value {
            None => out.push(0),
            Some(v) => {
                out.push(1);
                codec::push_key_collated(out, v, &self.coll);
                out.push(!lower.inclusive as u8);
            }
        }
        match &upper.value {
            None => out.push(2),
            Some(v) => {
                out.push(1);
                codec::push_key_collated(out, v, &self.coll);
                out.push(upper.inclusive as u8);
            }
        }
    }

    pub(crate) fn validate(&self) -> Result<()> {
        self.lower().into_iter().chain(self.upper()).try_for_each(Value::validate)
    }
}

const EMPTY: u8 = 1;
const LOWER_INC: u8 = 2;
const UPPER_INC: u8 = 4;
const HAS_LOWER: u8 = 8;
const HAS_UPPER: u8 = 16;

/// Następna liczba albo następny dzień.
fn step(v: &mut Value) -> Result<()> {
    let out = |t: &str| sql_err("22003", format!("{t} out of range"));
    match v {
        Value::Integer(n) => *n = n.checked_add(1).ok_or_else(|| out("integer"))?,
        Value::BigInt(n) => *n = n.checked_add(1).ok_or_else(|| out("bigint"))?,
        Value::Date(d) => *d = datetime::check_date(i64::from(*d) + 1).map_err(|_| sql_err("22008", "date out of range"))?,
        _ => {}
    }
    Ok(())
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some((lower, upper)) = &self.edges else { return f.write_str("empty") };
        let edge = |f: &mut fmt::Formatter<'_>, e: &Edge| {
            let Some(v) = &e.value else { return Ok(()) };
            let s = super::array::element_text(v);
            if s.is_empty() || s.contains(|c: char| matches!(c, '"' | '\\' | '(' | ')' | '[' | ']' | ',') || is_space(c)) {
                write!(f, "\"{}\"", s.replace('\\', "\\\\").replace('"', "\"\""))
            } else {
                f.write_str(&s)
            }
        };
        f.write_str(if lower.inclusive { "[" } else { "(" })?;
        edge(f, lower)?;
        f.write_str(",")?;
        edge(f, upper)?;
        f.write_str(if upper.inclusive { "]" } else { ")" })
    }
}

// ---------------------------------------------------------------- wspólne działania na listach zakresów

pub(crate) fn compare_lists(a: &[Range], b: &[Range]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let ((al, au), (bl, bu)) = (x.ends(), y.ends());
        let o = cmp_edges(&x.coll, al, Side::Lower, bl, Side::Lower).then_with(|| cmp_edges(&x.coll, au, Side::Upper, bu, Side::Upper));
        if o.is_ne() {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

/// Zakresy z `list`, które mogą sięgać do `r` (lista jest posortowana i rozłączna, więc wystarczy szukanie binarne).
fn reaching<'a>(list: &'a [Range], r: &Range) -> &'a [Range] {
    let from = list.partition_point(|x| cmp_edges(&x.coll, x.ends().1, Side::Upper, r.ends().0, Side::Lower).is_lt());
    let to = list.partition_point(|x| cmp_edges(&x.coll, x.ends().0, Side::Lower, r.ends().1, Side::Upper).is_le());
    &list[from.min(to)..to]
}

pub(crate) fn contains(a: &[Range], b: &[Range]) -> bool {
    b.iter().all(|y| reaching(a, y).iter().any(|x| x.holds(y)))
}

pub(crate) fn contains_value(a: &[Range], v: &Value) -> bool {
    let edge = Edge { value: Some(v.clone()), inclusive: true };
    a.iter().any(|x| {
        let (l, u) = x.ends();
        cmp_edges(&x.coll, l, Side::Lower, &edge, Side::Lower).is_le() && cmp_edges(&x.coll, u, Side::Upper, &edge, Side::Upper).is_ge()
    })
}

pub(crate) fn overlaps(a: &[Range], b: &[Range]) -> bool {
    let (few, many) = if a.len() < b.len() { (a, b) } else { (b, a) };
    few.iter().any(|x| !reaching(many, x).is_empty())
}

/// Końce całej listy: dolny pierwszego i górny ostatniego zakresu; przy nich sortowanie, według którego się je porównuje.
fn span(list: &[Range]) -> Option<(&Edge, &Edge, &Collation)> {
    let first = list.first()?;
    Some((first.ends().0, list.last()?.ends().1, &first.coll))
}

/// `a << b`: całe `a` leży przed `b`.
pub(crate) fn before(a: &[Range], b: &[Range]) -> bool {
    matches!((span(a), span(b)), (Some((_, au, c)), Some((bl, ..))) if cmp_edges(c, au, Side::Upper, bl, Side::Lower).is_lt())
}

/// `a &< b`: `a` nie wystaje za koniec `b`.
pub(crate) fn not_right(a: &[Range], b: &[Range]) -> bool {
    matches!((span(a), span(b)), (Some((_, au, c)), Some((_, bu, _))) if cmp_edges(c, au, Side::Upper, bu, Side::Upper).is_le())
}

/// `a &> b`: `a` nie zaczyna się przed początkiem `b`.
pub(crate) fn not_left(a: &[Range], b: &[Range]) -> bool {
    matches!((span(a), span(b)), (Some((al, _, c)), Some((bl, ..))) if cmp_edges(c, al, Side::Lower, bl, Side::Lower).is_ge())
}

/// `a -|- b`: stykają się, bez wspólnego punktu.
pub(crate) fn adjacent(a: &[Range], b: &[Range]) -> bool {
    matches!((span(a), span(b)), (Some((al, au, c)), Some((bl, bu, _))) if touch(c, au, bl) || touch(c, bu, al))
}

/// A multirange value (for example `{[1,3),[5,9)}`).
#[derive(Debug, Clone, PartialEq)]
pub struct Multirange {
    kind: RangeKind,
    ranges: Vec<Range>,
}

impl Multirange {
    /// Normalizes the ranges by removing empty entries, sorting, and merging overlapping or adjacent ranges.
    pub fn new(kind: RangeKind, mut ranges: Vec<Range>) -> Result<Multirange> {
        if let Some(r) = ranges.iter().find(|r| r.kind != kind) {
            return Err(sql_err("22023", format!("range of type {} does not match multirange type {}", r.kind.name(), kind.multi_name())));
        }
        ranges.retain(|r| !r.is_empty());
        ranges.sort_by(|a, b| compare_lists(a.as_slice(), b.as_slice()));
        let mut out: Vec<Range> = Vec::with_capacity(ranges.len());
        for r in ranges {
            match out.last_mut() {
                Some(last) if last.meets(&r) || touch(&last.coll, last.ends().1, r.ends().0) => *last = last.merge(&r),
                _ => out.push(r),
            }
        }
        Ok(Multirange { kind, ranges: out })
    }

    pub fn parse(s: &str, kind: RangeKind) -> Result<Multirange> {
        let bad = |detail: &str| malformed(s, true, detail);
        let Some(text) = s.trim_start_matches(is_space).strip_prefix('{') else { return Err(bad("Missing left brace.")) };
        let mut ranges = Vec::new();
        let mut rest = text;
        // `first` = jeszcze przed pierwszym zakresem: tylko tu wolno od razu zamknąć nawias
        let mut first = true;
        loop {
            rest = rest.trim_start_matches(is_space);
            if rest.starts_with(['[', '(']) {
                let end = range_end(rest).ok_or_else(|| bad(UNEXPECTED_END))?;
                ranges.push(Range::parse(&rest[..end], kind)?);
                rest = &rest[end..];
            } else if rest.get(..5).is_some_and(|w| w.eq_ignore_ascii_case("empty")) {
                rest = &rest[5..];
            } else if first && rest.starts_with('}') {
                rest = &rest[1..];
                break;
            } else {
                return Err(bad(if rest.is_empty() { UNEXPECTED_END } else { "Expected range start." }));
            }
            first = false;
            rest = rest.trim_start_matches(is_space);
            match rest.chars().next() {
                Some(',') => rest = &rest[1..],
                Some('}') => {
                    rest = &rest[1..];
                    break;
                }
                None => return Err(bad(UNEXPECTED_END)),
                Some(_) => return Err(bad("Expected comma or end of multirange.")),
            }
        }
        if !rest.trim_start_matches(is_space).is_empty() {
            return Err(bad("Junk after closing right brace."));
        }
        Multirange::new(kind, ranges)
    }

    pub fn kind(&self) -> RangeKind {
        self.kind
    }

    pub(crate) fn from_raw(kind: RangeKind, ranges: Vec<Range>) -> Multirange {
        Multirange { kind, ranges }
    }

    /// Returns the non-empty, disjoint ranges in ascending order.
    pub fn ranges(&self) -> &[Range] {
        &self.ranges
    }

    pub(crate) fn relabeled(&self, mut f: impl FnMut(&Value) -> Value) -> Multirange {
        Multirange { kind: self.kind, ranges: self.ranges.iter().map(|r| r.relabeled(&mut f)).collect() }
    }

    pub(crate) fn union(&self, other: &Multirange) -> Result<Multirange> {
        Multirange::new(self.kind, self.ranges.iter().chain(&other.ranges).cloned().collect())
    }

    pub(crate) fn intersect(&self, other: &Multirange) -> Result<Multirange> {
        let mut out = Vec::new();
        for r in &self.ranges {
            crate::interrupt::check()?;
            out.extend(reaching(&other.ranges, r).iter().map(|x| r.intersect(x)));
        }
        Multirange::new(self.kind, out)
    }

    pub(crate) fn minus(&self, other: &Multirange) -> Result<Multirange> {
        let mut out = Vec::new();
        for r in &self.ranges {
            crate::interrupt::check()?;
            let mut left = Some(r.clone());
            // wycinane zakresy idą od lewej, więc dalej kroimy tylko ostatni kawałek
            for x in reaching(&other.ranges, r) {
                let Some(piece) = left.take() else { break };
                let mut parts = piece.cut(x);
                let ends_same = parts.last().is_some_and(|p| p.ends().1 == r.ends().1);
                left = if ends_same { parts.pop() } else { None };
                out.extend(parts);
            }
            out.extend(left);
        }
        Multirange::new(self.kind, out)
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, self.ranges.len() as u64);
        self.ranges.iter().for_each(|r| r.encode(out));
    }

    /// `None` = uszkodzone dane.
    pub(crate) fn decode(r: &mut Reader, kind: RangeKind) -> Option<Multirange> {
        let n = r.len().ok()?;
        let mut ranges: Vec<Range> = Vec::new();
        for _ in 0..n {
            let next = Range::decode(r, kind)?;
            if next.is_empty() || ranges.last().is_some_and(|last| !before(last.as_slice(), next.as_slice()) || touch(&last.coll, last.ends().1, next.ends().0)) {
                return None;
            }
            ranges.push(next);
        }
        Some(Multirange { kind, ranges })
    }

    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        self.ranges.iter().for_each(|r| r.push_key(out));
        out.push(0);
    }

    pub(crate) fn validate(&self) -> Result<()> {
        self.ranges.iter().try_for_each(Range::validate)
    }
}

/// Gdzie kończy się zakres na początku `s` (za nawiasem zamykającym)?
fn range_end(s: &str) -> Option<usize> {
    let mut quoted = false;
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            // podwojony cudzysłów w środku zamyka i od razu otwiera napis, więc wynik jest ten sam
            '"' => quoted = !quoted,
            ']' | ')' if !quoted => return Some(i + 1),
            _ => {}
        }
    }
    None
}

impl fmt::Display for Multirange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("{")?;
        for (i, r) in self.ranges.iter().enumerate() {
            write!(f, "{}{r}", if i > 0 { "," } else { "" })?;
        }
        f.write_str("}")
    }
}

/// Przeskakuje klucz zakresu; `false` = pusty zakres (albo koniec wielozakresu).
pub(crate) fn skip_key(r: &mut Reader, value: &mut dyn FnMut(&mut Reader) -> Result<()>) -> Option<bool> {
    match r.u8().ok()? {
        0 => return Some(false),
        1 => {}
        _ => return None,
    }
    for none in [0, 2] {
        match r.u8().ok()? {
            1 => {
                value(r).ok()?;
                r.bool().ok()?;
            }
            b if b == none => {}
            _ => return None,
        }
    }
    Some(true)
}

impl From<Range> for Value {
    fn from(r: Range) -> Value {
        Value::Range(Arc::new(r))
    }
}

impl From<Multirange> for Value {
    fn from(m: Multirange) -> Value {
        Value::Multirange(Arc::new(m))
    }
}

/// Część wspólna dwóch okresów tego samego typu.
pub(crate) fn common(a: &Value, b: &Value) -> Result<Value> {
    Ok(match (a, b) {
        (Value::Range(a), Value::Range(b)) => Value::Range(a.intersect(b).into()),
        (Value::Multirange(a), Value::Multirange(b)) => Value::Multirange(a.intersect(b)?.into()),
        _ => Value::Null,
    })
}

/// Zakresy z wartości: zakres jako lista z najwyżej jednym elementem.
pub(crate) fn list(v: &Value) -> &[Range] {
    match v {
        Value::Range(r) => r.as_slice(),
        Value::Multirange(m) => m.ranges(),
        _ => &[],
    }
}
