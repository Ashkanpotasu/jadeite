//! Indeks zakresów (`USING gist`, 0.12.0, 24d) i ograniczenie `EXCLUDE`.
//!
//! PostgreSQL trzyma zakresy w drzewie GiST. U nas to zwykłe B+drzewo z dobrze dobranym kluczem: zakresy są podzielone na **poziomy według
//! długości** (poziom `n` = krótsze niż 2ⁿ), a w poziomie ułożone według początku. Kto szuka zakresów, które zachodzą na `[a, b]`,
//! czyta w każdym poziomie tylko początki od `a − 2ⁿ` do `b`: dłuższy zakres w tym poziomie nie może leżeć, więc wcześniejsze na pewno
//! skończyły się przed `a`. Poziomów jest najwyżej kilkadziesiąt, w praktyce kilka (rezerwacje mają podobną długość).
//!
//! Końce są zamieniane na liczby u64 w tej samej kolejności co wartości, ale z możliwym zaokrągleniem (`numeric` idzie przez `f64`),
//! więc indeks tylko zawęża odczyt, a warunek sprawdza zawsze wiersz. Przy `EXCLUDE` wpis ma w wartości wszystkie części, więc konflikt
//! da się sprawdzić bez czytania wierszy.
//!
//! Wpis (część formatu pliku, wersja 28):
//! - klucz: `[części równe][poziom u8][koniec zakresu u64 BE][klucz wiersza]`; części równe = zwykłe typy (przy `EXCLUDE` te z `=`),
//!   zapisane jak w B+drzewie; poziom i koniec są tylko, gdy indeks ma część z zakresem;
//! - wartość: pusta albo (`EXCLUDE`) wszystkie części jak w kolumnie.
//!
//! Część z figurą (`point`, `box`...) zamiast poziomu i końca zakresu ma poziom i miejsce na płaszczyźnie: [`super::spatial`].
//!
//! Poziomy: `0`–`64` jak wyżej (koniec = początek zakresu), `65` bez dolnej granicy (koniec = górna), `66` bez górnej (koniec = dolna),
//! `67` bez obu, `68` pusty (koniec = 0). Wielozakres ma jeden wpis: od swojego początku do końca. NULL w dowolnej części = brak wpisu.

use std::borrow::Cow;
use std::ops::Bound as Limit;

use super::catalog::{Index, Table};
use super::codec::{Reader, push_key_collated, push_part, put_value};
use super::collation::Collation;
use super::range;
use super::spatial::{self, Rows, Window};
use super::types::{DataType, Value};
use crate::btree::{BTree, Root, Scan, prefix_end};
use crate::error::{Error, Result, sql_err};
use crate::pager::PageRead;

/// Operator części ograniczenia `EXCLUDE`: konflikt jest, gdy wszystkie części są nim związane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Equal,
    NotEqual,
    /// `&&`
    Overlaps,
    /// `-|-`
    Adjacent,
    /// `~=` (0.15.0, format 31)
    Same,
}

impl Op {
    const ALL: [Op; 5] = [Op::Equal, Op::NotEqual, Op::Overlaps, Op::Adjacent, Op::Same];

    /// Numer w opisie indeksu (format pliku).
    pub fn code(self) -> u8 {
        self as u8 + 1
    }

    pub fn from_code(c: u8) -> Option<Op> {
        Op::ALL.into_iter().find(|o| o.code() == c)
    }

    pub fn text(self) -> &'static str {
        match self {
            Op::Equal => "=",
            Op::NotEqual => "<>",
            Op::Overlaps => "&&",
            Op::Adjacent => "-|-",
            Op::Same => "~=",
        }
    }
}

const NO_LOWER: u8 = 65;
const NO_UPPER: u8 = 66;
const NO_LIMITS: u8 = 67;
const EMPTY: u8 = 68;

/// Odcinek na osi u64; `None` = bez granicy.
type Span = (Option<u64>, Option<u64>);

/// Miejsce wartości na osi; kolejność ta sama co wartości (różne mogą dostać to samo miejsce).
fn place(v: &Value, coll: &Collation) -> u64 {
    let signed = |n: i64| n as u64 ^ 1 << 63;
    match v {
        Value::Integer(n) | Value::Date(n) => signed(i64::from(*n)),
        Value::BigInt(n) | Value::Timestamp(n) | Value::Timestamptz(n) => signed(*n),
        Value::Numeric(n) if n.is_nan() => u64::MAX,
        Value::Numeric(n) => {
            let bits = (n.to_f64() + 0.0).to_bits();
            if bits >> 63 == 1 { !bits } else { bits | 1 << 63 }
        }
        // końce zakresu użytkownika (0.14.0): początek klucza, bo jego bajty mają kolejność wartości
        v => {
            let mut key = Vec::with_capacity(16);
            push_key_collated(&mut key, v, coll);
            key.resize(key.len().max(8), 0);
            u64::from_be_bytes(key[..8].try_into().expect("eight bytes"))
        }
    }
}

/// Od początku do końca zakresu albo wielozakresu; `None` = pusty.
fn span(v: &Value) -> Option<Span> {
    let list = range::list(v);
    let coll = list.first()?.collation();
    Some((list.first()?.lower().map(|v| place(v, coll)), list.last()?.upper().map(|v| place(v, coll))))
}

fn push_level(out: &mut Vec<u8>, v: &Value) {
    let (level, end) = match span(v) {
        None => (EMPTY, 0),
        Some((None, None)) => (NO_LIMITS, 0),
        Some((None, Some(b))) => (NO_LOWER, b),
        Some((Some(a), None)) => (NO_UPPER, a),
        Some((Some(a), Some(b))) => ((64 - b.saturating_sub(a).leading_zeros()) as u8, a),
    };
    out.push(level);
    out.extend(end.to_be_bytes());
}

impl Index {
    /// Części zapisane na początku klucza, wszystkie szukane przez `=`.
    pub fn gist_equal(&self, t: &Table) -> impl Iterator<Item = usize> {
        (0..self.parts.len()).filter(|&i| {
            let ty = self.part_type(t, i);
            ty.range_kind().is_none() && !spatial::is_spatial(ty) && self.exclude.get(i).is_none_or(|op| *op == Op::Equal)
        })
    }

    /// Część z zakresem albo figurą, według której leżą wpisy.
    pub fn gist_range(&self, t: &Table) -> Option<usize> {
        let find = |ops: &[Option<Op>]| {
            (0..self.parts.len()).find(|&i| {
                let ty = self.part_type(t, i);
                (ty.range_kind().is_some() || spatial::is_spatial(ty)) && ops.contains(&self.exclude.get(i).copied())
            })
        };
        find(&[None, Some(Op::Overlaps), Some(Op::Adjacent), Some(Op::Same)]).or_else(|| find(&[Some(Op::Equal)]))
    }
}

/// Czy typy części nadal pasują do indeksu (także po `ALTER COLUMN ... TYPE`)?
pub fn check_types(t: &Table, ix: &Index) -> Result<()> {
    for i in 0..ix.parts.len() {
        let ty = ix.part_type(t, i);
        match ix.exclude.get(i) {
            Some(Op::Overlaps | Op::Same) | None if spatial::is_spatial(ty) => {}
            Some(op @ (Op::Overlaps | Op::Adjacent | Op::Same)) if ty.range_kind().is_none() || *op == Op::Same => {
                let name = ty.shown();
                return Err(sql_err("42883", format!("operator does not exist: {name} {} {name}", op.text())));
            }
            _ if ty.require(true).is_err() => {
                return Err(sql_err("42704", format!("data type {} has no default operator class for access method \"gist\"", ty.shown())));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Wpis dla wiersza o tych wartościach części; `None`, gdy któraś jest NULL-em.
pub fn entry(t: &Table, ix: &Index, values: &[Cow<Value>], row_key: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    if values.iter().any(|v| v.is_null()) {
        return None;
    }
    let mut key = Vec::with_capacity(32);
    ix.gist_equal(t).for_each(|i| push_part(&mut key, &values[i], ix, i));
    let mut val = Vec::new();
    match ix.gist_range(t) {
        Some(i) if spatial::is_spatial(ix.part_type(t, i)) => {
            let area = spatial::push(&mut key, &values[i]);
            if ix.exclude.is_empty() {
                val = area;
            }
        }
        Some(i) => push_level(&mut key, &values[i]),
        None => {}
    }
    key.extend(row_key);
    if !ix.exclude.is_empty() {
        values.iter().for_each(|v| put_value(&mut val, v));
    }
    Some((key, val))
}

/// Czego szukamy w indeksie.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// Zapisane części równe.
    pub prefix: Vec<u8>,
    pub shape: Shape,
}

/// Czego szukamy w części, według której leżą wpisy.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// Indeks ma same części równe.
    Equal,
    /// Zakresów, które mogą dotykać tego odcinka (`None` = żadnych); `empty` = także pustych.
    Spans { span: Option<Span>, empty: bool },
    /// Figur z tego okna; `rects` = prostokąt figury jest w wartości wpisu (nie przy `EXCLUDE`).
    Window { window: Box<Window>, rects: bool },
}

impl Query {
    /// Jak daleko od początku leży klucz wiersza.
    fn head(&self) -> usize {
        self.prefix.len()
            + match self.shape {
                Shape::Equal => 0,
                Shape::Spans { .. } => 9,
                Shape::Window { .. } => spatial::HEAD,
            }
    }

    /// Początki (albo końce) zakresów na tym poziomie, które mogą pasować; `None` = żadne.
    fn limits(&self, level: u8) -> Option<(u64, u64)> {
        let Shape::Spans { span, empty } = self.shape else { return None };
        if level == EMPTY {
            return empty.then_some((0, u64::MAX));
        }
        let (low, high) = span?;
        let (low, high) = (low.unwrap_or(0), high.unwrap_or(u64::MAX));
        Some(match level {
            0..=64 => {
                let longest = if level == 0 { 0 } else { u64::MAX >> (64 - level) };
                (low.saturating_sub(longest), high)
            }
            NO_LOWER => (low, u64::MAX),
            NO_UPPER => (0, high),
            _ => (0, u64::MAX),
        })
    }

    /// Przedziały kluczy do przeczytania, po jednym na poziom, który jest w indeksie. `visit` zwraca `false`, żeby skończyć.
    fn levels<P: PageRead>(&self, root: u64, source: &mut P, mut visit: impl FnMut(&mut P, Vec<u8>, Limit<Vec<u8>>) -> Result<bool>) -> Result<()> {
        let end = if self.prefix.is_empty() { Limit::Unbounded } else { prefix_end(&self.prefix) };
        if self.shape == Shape::Equal {
            return visit(source, self.prefix.clone(), end).map(drop);
        }
        let at = |level: u8, n: u64| [&self.prefix[..], &[level], &n.to_be_bytes()].concat();
        let mut from = self.prefix.clone();
        loop {
            // pierwszy wpis za poprzednim poziomem mówi, jaki poziom jest następny
            let mut scan = Scan::new(Root::Fixed(root), Limit::Included(from), end.clone());
            let level = match scan.next_entry(source, |k, _| k.get(self.prefix.len()).copied().ok_or_else(corrupt)) {
                Some(level) => level?,
                None => return Ok(()),
            };
            if let Some((a, b)) = self.limits(level)
                && !visit(source, at(level, a), prefix_end(&at(level, b)))?
            {
                return Ok(());
            }
            let Some(next) = level.checked_add(1) else { return Ok(()) };
            from = [&self.prefix[..], &[next]].concat();
        }
    }

    /// Szacowana liczba pasujących wpisów.
    pub fn estimate(&self, root: u64, source: &mut impl PageRead) -> Result<f64> {
        if let Shape::Window { window, rects } = &self.shape {
            return Rows::new(root, &self.prefix, window, *rects).estimate(source);
        }
        let mut sum = 0.0;
        self.levels(root, source, |source, start, end| {
            let end = match &end {
                Limit::Included(k) | Limit::Excluded(k) => Some(&k[..]),
                Limit::Unbounded => None,
            };
            sum += BTree::new(source, Root::Fixed(root)).estimate(&start, end)?;
            Ok(true)
        })?;
        Ok(sum)
    }

    /// Wpisy, które mogą pasować: (klucz wiersza, wartość). `found` zwraca `false`, żeby skończyć.
    fn each(&self, root: u64, source: &mut impl PageRead, mut found: impl FnMut(&[u8], &[u8]) -> Result<bool>) -> Result<()> {
        if let Shape::Window { window, rects } = &self.shape {
            return Rows::new(root, &self.prefix, window, *rects).each(source, found);
        }
        self.levels(root, source, |source, start, end| {
            let mut scan = Scan::new(Root::Fixed(root), Limit::Included(start), end);
            while let Some(more) = scan.next_entry(source, |k, v| found(k.get(self.head()..).ok_or_else(corrupt)?, v)) {
                if !more? {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }

    /// Klucze wierszy, rosnąco.
    pub fn fetch(&self, root: u64, source: &mut impl PageRead) -> Result<Vec<Vec<u8>>> {
        let mut keys = Vec::new();
        self.each(root, source, |key, _| {
            keys.push(key.to_vec());
            Ok(true)
        })?;
        keys.sort_unstable();
        Ok(keys)
    }
}

fn corrupt() -> Error {
    Error::Corruption("malformed range index entry".into())
}

/// Związek zakresu z indeksu ze stałą, który indeks umie zawęzić.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Relation {
    /// `&&`, `@> element`, `-|-`: musi dotykać stałej.
    Touches,
    /// `@> zakres`: pusty zakres jest w każdym.
    Contains,
    /// `<@`, `=`: pusty też może pasować.
    Within,
    /// Zaczyna się nie dalej niż początek stałej (`<<`).
    StartsBy,
    /// Zaczyna się nie dalej niż koniec stałej (`&<`).
    StartsByEnd,
    /// Sięga co najmniej do końca stałej (`>>`).
    ReachesEnd,
    /// Sięga co najmniej do początku stałej (`&>`).
    ReachesStart,
}

/// Odcinek do przeszukania i to, czy pasują też puste; `None` = indeks nic nie zawęzi.
pub fn search(relation: Relation, v: &Value, part: DataType) -> Option<(Option<Span>, bool)> {
    let kind = part.range_kind()?.0;
    let span = match v {
        // miejsca na osi mają sens tylko w obrębie jednego typu; element pierwszy, bo sam może być zakresem
        v if v.data_type().map(DataType::general) == Some(kind.stored_element().value_type()) => {
            let at = place(v, &kind.collation());
            Some((Some(at), Some(at)))
        }
        Value::Range(_) | Value::Multirange(_) => span(v),
        _ => return None,
    };
    let side = |f: &dyn Fn(Span) -> Span| (span.map(f), false);
    Some(match relation {
        Relation::Contains if span.is_none() => return None,
        Relation::Within => (span, true),
        Relation::Touches | Relation::Contains => (span, false),
        Relation::StartsBy => side(&|(low, _)| (None, low)),
        Relation::StartsByEnd => side(&|(_, high)| (None, high)),
        Relation::ReachesEnd => side(&|(_, high)| (high, None)),
        Relation::ReachesStart => side(&|(low, _)| (low, None)),
    })
}

/// Początek wpisu z częściami, które muszą być równe: dwa wiersze mogą stać w konflikcie tylko z tym samym.
pub fn equal_prefix(t: &Table, ix: &Index, values: &[Value]) -> Vec<u8> {
    let mut prefix = Vec::with_capacity(32);
    ix.gist_equal(t).for_each(|i| push_part(&mut prefix, &values[i], ix, i));
    prefix
}

/// Wpis, który stoi w konflikcie z wierszem o częściach `mine`: (klucz wiersza, części). `stored` = ten wiersz ma już swój wpis,
/// więc jeden taki sam wpis to on sam.
pub fn conflict(t: &Table, ix: &Index, mine: &[Value], stored: bool, source: &mut impl PageRead) -> Result<Option<(Vec<u8>, Vec<Value>)>> {
    conflict_by(t, ix, mine, stored, source, |mine, theirs| all_related(ix, 0..mine.len(), mine, theirs))
}

#[allow(clippy::type_complexity)]
fn conflict_by<P: PageRead>(
    t: &Table,
    ix: &Index,
    mine: &[Value],
    stored: bool,
    source: &mut P,
    related: impl Fn(&[Value], &[Value]) -> Result<bool>,
) -> Result<Option<(Vec<u8>, Vec<Value>)>> {
    if mine.iter().any(Value::is_null) {
        return Ok(None);
    }
    let prefix = equal_prefix(t, ix, mine);
    let shape = match ix.gist_range(t) {
        None => Shape::Equal,
        Some(i) if spatial::is_spatial(ix.part_type(t, i)) => Shape::Window { window: Box::new(spatial::conflicts(ix.exclude[i], &mine[i])), rects: false },
        Some(i) => {
            let span = span(&mine[i]);
            // pusty zakres nie zachodzi na nic, ale jest równy pustemu
            Shape::Spans { span, empty: span.is_none() && ix.exclude[i] == Op::Equal }
        }
    };
    let query = Query { prefix, shape };
    let mut own = Vec::new();
    mine.iter().for_each(|v| put_value(&mut own, v));
    // odłożone sprawdzenie: wiersza mogło już nie być, a wtedy cudze konflikty go nie dotyczą
    let (mut same, mut hit) = (0, None);
    query.each(ix.root, source, |key, val| {
        same += usize::from(val == own);
        if hit.is_some() || val == own && stored && same == 1 {
            return Ok(hit.is_none() || same == 0);
        }
        let mut r = Reader(val);
        let theirs = (0..mine.len()).map(|i| r.value(ix.part_type(t, i))).collect::<Result<Vec<_>>>()?;
        if related(mine, &theirs)? {
            hit = Some((key.to_vec(), theirs));
            return Ok(stored && same == 0);
        }
        Ok(true)
    })?;
    Ok(hit.filter(|_| !stored || same > 0))
}

/// Klucze wierszy, które mają te same wartości części równych co `wanted`, a ich okresy razem pokrywają okres z `wanted` (ostatnia część);
/// `None` = nie pokrywają. Bierze wszystkie wiersze zachodzące na ten okres. Tylko dla kluczy z okresem ([`Index::period`]).
pub fn covering(t: &Table, ix: &Index, wanted: &[Value], source: &mut impl PageRead) -> Result<Option<Vec<Vec<u8>>>> {
    let Some((period, scalars)) = wanted.split_last() else { return Ok(None) };
    let Some(span) = span(period) else { return Ok(None) };
    let query = Query { prefix: equal_prefix(t, ix, wanted), shape: Shape::Spans { span: Some(span), empty: false } };
    let (mut rows, mut periods) = (Vec::new(), Vec::new());
    query.each(ix.root, source, |key, val| {
        crate::interrupt::check()?;
        let mut r = Reader(val);
        let theirs = (0..wanted.len()).map(|i| r.value(ix.part_type(t, i))).collect::<Result<Vec<_>>>()?;
        if all_related(ix, 0..scalars.len(), wanted, &theirs)? && range::overlaps(range::list(period), range::list(&theirs[scalars.len()])) {
            rows.push(key.to_vec());
            periods.extend_from_slice(range::list(&theirs[scalars.len()]));
        }
        Ok(true)
    })?;
    let covered = match periods.first() {
        Some(first) => range::contains(range::Multirange::new(first.kind(), periods.clone())?.ranges(), range::list(period)),
        None => false,
    };
    Ok(covered.then_some(rows))
}

fn all_related(ix: &Index, parts: std::ops::Range<usize>, mine: &[Value], theirs: &[Value]) -> Result<bool> {
    for i in parts {
        if !related(ix, i, &mine[i], &theirs[i])? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn related(ix: &Index, i: usize, a: &Value, b: &Value) -> Result<bool> {
    let equal = || ix.part_collation(i).compare_value(a, b).is_eq();
    Ok(match (ix.exclude[i], a, b) {
        // tolerancja figur nie zawsze jest symetryczna; jak w PostgreSQL istniejący wiersz stoi po lewej
        (Op::Overlaps, Value::Geo(a), Value::Geo(b)) => b.meets(a)?,
        (Op::Same, Value::Geo(a), Value::Geo(b)) => b.same(a)?,
        (Op::Equal, ..) => equal(),
        (Op::NotEqual, ..) => !equal(),
        (Op::Overlaps, ..) => range::overlaps(range::list(a), range::list(b)),
        (Op::Adjacent, ..) => range::adjacent(range::list(a), range::list(b)),
        (Op::Same, ..) => return Err(corrupt()),
    })
}

/// Integralność ograniczenia `EXCLUDE`: żadne dwa wpisy nie stoją w konflikcie. Zgodność wpisów z wierszami sprawdza `catalog::check_indexes`.
pub fn check(t: &Table, ix: &Index, source: &mut impl PageRead) -> Result<()> {
    let mut scan = Scan::new(Root::Fixed(ix.root), Limit::Unbounded, Limit::Unbounded);
    while let Some(e) = scan.next(source) {
        let (_, val) = e?;
        let mut r = Reader(&val);
        let mine = (0..ix.parts.len()).map(|i| r.value(ix.part_type(t, i))).collect::<Result<Vec<_>>>()?;
        // przy figurach mniejszych niż tolerancja `a && b` nie zawsze znaczy `b && a`, a zapis sprawdzał tylko jedną stronę
        let all = 0..mine.len();
        let both = |a: &[Value], b: &[Value]| Ok(all_related(ix, all.clone(), a, b)? && all_related(ix, all.clone(), b, a)?);
        if conflict_by(t, ix, &mine, true, source, both)?.is_some() {
            return Err(Error::Corruption(format!("exclusion constraint \"{}\" of table \"{}\" is broken", ix.name, t.name)));
        }
    }
    Ok(())
}
