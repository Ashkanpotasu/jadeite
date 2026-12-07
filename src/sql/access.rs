//! Dostęp do wierszy tabeli: wybór klucza, zakresu lub indeksu na podstawie warunku
//! i [`Cursor`], który czyta wybrane wiersze.

use std::ops::Bound as Range;

use super::ast::BinOp;
use super::catalog::Table;
use super::codec::{index_target, push_key, push_nullable};
use super::expr::{Bound, Subqueries, eval};
use super::plan::SortKey;
use super::types::{DataType, Value, cast};
use crate::btree::{BTree, Root, Scan, prefix_end};
use crate::error::{Error, Result};
use crate::pager::PageRead;

/// Które wpisy drzewa tabeli przeczytać. Warunek WHERE jest i tak sprawdzany na każdym
/// wierszu – tu chodzi tylko o to, żeby nie czytać całej tabeli bez potrzeby.
#[derive(Debug, Clone, PartialEq)]
pub enum Access {
    /// Konkretne klucze, rosnąco.
    Points(Vec<Vec<u8>>),
    Range(Range<Vec<u8>>, Range<Vec<u8>>),
    /// Wpisy indeksu z podanych zakresów (od – włącznie, do), a przez nie wiersze.
    /// `exact` = początki zakresów są całymi kluczami indeksu UNIQUE.
    Index { index: usize, ranges: Vec<(Vec<u8>, Range<Vec<u8>>)>, exact: bool },
}

/// Rozbija warunek na części połączone AND.
pub fn conjuncts<'b>(e: &'b Bound, out: &mut Vec<&'b Bound>) {
    match e {
        Bound::And(list) => list.iter().for_each(|e| conjuncts(e, out)),
        e => out.push(e),
    }
}

/// Stała zapisana tak jak klucz kolumny typu `ty`. `None`, gdy porównanie wymagałoby
/// zamiany kolumny (np. kolumna INTEGER z liczbą ułamkową) – wtedy klucz nie pomoże.
fn key_value(e: &Bound, ty: DataType, cx: Subqueries) -> Result<Option<Value>> {
    if !e.is_const() {
        return Ok(None);
    }
    let v = eval(e, &[], cx)?.into_owned();
    Ok(match (ty, &v) {
        (_, Value::Null) => Some(v),
        (DataType::Double, _) => Some(cast(v, DataType::Double, false)?),
        (DataType::Numeric(_), Value::Double(_)) => None,
        (DataType::Numeric(_), _) => v.as_numeric().map(Value::Numeric),
        (t, Value::Double(_) | Value::Numeric(_)) if t.is_int() => None,
        (DataType::Date, Value::Timestamp(_) | Value::Timestamptz(_)) => None,
        (DataType::Timestamp(_) | DataType::Timestamptz(_), _) => Some(cast(v, ty.general(), false)?),
        _ => Some(v),
    })
}

/// Co warunek mówi o jednej kolumnie. Z kilku granic w tę samą stronę bierzemy pierwszą;
/// resztę załatwi filtr.
#[derive(Default)]
struct Limits {
    equal: Option<Value>,
    /// (czy włącznie, wartość)
    lower: Option<(bool, Value)>,
    upper: Option<(bool, Value)>,
}

impl Limits {
    /// `None` = warunek nigdy nie jest prawdą (porównanie z NULL).
    fn of(parts: &[&Bound], col: usize, ty: DataType, cx: Subqueries) -> Result<Option<Limits>> {
        let is_col = |e: &Bound| matches!(e, Bound::Column(c) if *c == col);
        let mut out = Limits::default();
        for p in parts {
            let bounds = match p {
                Bound::Compare(op, l, r) if is_col(l) => [Some((*op, &**r)), None],
                Bound::Compare(op, l, r) if is_col(r) => {
                    let flipped = match op {
                        BinOp::Lt => BinOp::Gt,
                        BinOp::Le => BinOp::Ge,
                        BinOp::Gt => BinOp::Lt,
                        BinOp::Ge => BinOp::Le,
                        op => *op,
                    };
                    [Some((flipped, &**l)), None]
                }
                Bound::Between { expr, low, high, not: false } if is_col(expr) => {
                    [Some((BinOp::Ge, &**low)), Some((BinOp::Le, &**high))]
                }
                _ => continue,
            };
            for (op, e) in bounds.into_iter().flatten() {
                let known = match op {
                    BinOp::Eq => out.equal.is_some(),
                    BinOp::Gt | BinOp::Ge => out.lower.is_some(),
                    BinOp::Lt | BinOp::Le => out.upper.is_some(),
                    _ => true,
                };
                if known {
                    continue;
                }
                match key_value(e, ty, cx)? {
                    None => {}
                    Some(Value::Null) => return Ok(None),
                    Some(v) => match op {
                        BinOp::Eq => out.equal = Some(v),
                        BinOp::Gt | BinOp::Ge => out.lower = Some((op == BinOp::Ge, v)),
                        _ => out.upper = Some((op == BinOp::Le, v)),
                    },
                }
            }
        }
        Ok(Some(out))
    }

    /// Zakres kluczy zaczynających się od `prefix`, zawężony granicami. `push` dopisuje wartość
    /// do klucza. `None` = pusty.
    fn range(&self, prefix: &[u8], push: fn(&mut Vec<u8>, &Value)) -> Option<(Vec<u8>, Range<Vec<u8>>)> {
        let with = |v: &Value| {
            let mut k = prefix.to_vec();
            push(&mut k, v);
            k
        };
        let start = match &self.lower {
            None => prefix.to_vec(),
            Some((true, v)) => with(v),
            Some((false, v)) => match prefix_end(&with(v)) {
                Range::Excluded(next) => next,
                _ => return None, // większego klucza już nie ma
            },
        };
        let end = match &self.upper {
            None => prefix_end(prefix),
            Some((false, v)) => Range::Excluded(with(v)),
            Some((true, v)) => prefix_end(&with(v)),
        };
        Some((start, end))
    }
}

/// Indeks użyteczny dla warunku i liczba kolumn ustalonych przez `=`/`IN`.
struct Candidate {
    fixed: usize,
    access: Access,
}

impl Candidate {
    fn exact(&self) -> bool {
        matches!(self.access, Access::Index { exact: true, .. })
    }
}

/// Indeksy, których pierwsze kolumny są ustalone przez `=` (pierwsza także przez IN), a następna
/// może mieć zakres. `ranges: false` pomija indeksy z samym zakresem.
fn candidates(table: &Table, parts: &[&Bound], ranges: bool, cx: Subqueries) -> Result<Vec<Candidate>> {
    let mut out = Vec::new();
    for (i, ix) in table.indexes.iter().enumerate() {
        let mut prefixes = vec![Vec::new()];
        let mut fixed = 0;
        let mut limits = None;
        for &col in &ix.columns {
            let ty = table.columns[col].ty;
            let is_col = |e: &Bound| matches!(e, Bound::Column(c) if *c == col);
            let mut options: Option<Vec<Value>> = None;
            for p in parts {
                let list = match p {
                    Bound::Compare(BinOp::Eq, l, r) if is_col(l) => std::slice::from_ref(&**r),
                    Bound::Compare(BinOp::Eq, l, r) if is_col(r) => std::slice::from_ref(&**l),
                    Bound::In { expr, list, not: false } if is_col(expr) && fixed == 0 => list,
                    _ => continue,
                };
                let keys = list.iter().map(|e| key_value(e, ty, cx)).collect::<Result<Option<Vec<_>>>>()?;
                if let Some(keys) = keys
                    && options.as_ref().is_none_or(|o| keys.len() < o.len())
                {
                    options = Some(keys);
                }
            }
            let Some(options) = options else {
                if ranges {
                    match Limits::of(parts, col, ty, cx)? {
                        None => prefixes.clear(),
                        Some(l) if l.lower.is_some() || l.upper.is_some() => limits = Some(l),
                        Some(_) => {}
                    }
                }
                break;
            };
            fixed += 1;
            prefixes = prefixes
                .iter()
                .flat_map(|p: &Vec<u8>| {
                    options.iter().filter(|v| !v.is_null()).map(move |v| {
                        let mut k = p.clone();
                        push_nullable(&mut k, v);
                        k
                    })
                })
                .collect();
        }
        if fixed == 0 && limits.is_none() && !prefixes.is_empty() {
            continue;
        }
        prefixes.sort_unstable();
        prefixes.dedup();
        let exact = ix.unique && fixed == ix.columns.len();
        let range = |mut p: Vec<u8>| match &limits {
            _ if exact => Some((p, Range::Unbounded)),
            None => {
                let end = prefix_end(&p);
                Some((p, end))
            }
            Some(l) => {
                p.push(1); // tylko wartości: wpisy NULL zaczynają się od 2
                l.range(&p, push_key)
            }
        };
        let ranges = prefixes.into_iter().filter_map(range).collect();
        out.push(Candidate { fixed, access: Access::Index { index: i, ranges, exact } });
    }
    Ok(out)
}

/// Wybrany sposób odczytu tabeli.
pub struct Choice {
    pub access: Access,
    /// Ile początkowych kolumn klucza głównego ustala `=`.
    pub fixed: usize,
    /// Czy wiersze wyjdą w kolejności klucza głównego.
    pub in_order: bool,
}

impl Choice {
    /// Czy czyta całą tabelę (albo zakres klucza głównego bez żadnej równości)?
    fn is_scan(&self) -> bool {
        matches!(self.access, Access::Range(..)) && self.fixed == 0
    }
}

/// Dostęp przez równość, bez szacowania: klucz główny, potem indeks z największą liczbą
/// ustalonych kolumn. `None`, gdy zostaje tylko przeczytanie całej tabeli.
pub fn equality_access(table: &Table, filter: &Bound, cx: Subqueries) -> Result<Option<Access>> {
    let mut parts = Vec::new();
    conjuncts(filter, &mut parts);
    let primary = choose_primary(table, &parts, cx)?;
    if !primary.is_scan() {
        return Ok(Some(primary.access));
    }
    let best = candidates(table, &parts, false, cx)?.into_iter().rev().max_by_key(|c| c.fixed * 2 + usize::from(c.exact()));
    Ok(best.map(|c| c.access))
}

/// Ile razy drożej kosztuje wiersz przez indeks (wpis + osobne szukanie wiersza) niż kolejny
/// wiersz ciągłego skanu.
pub const LOOKUP_COST: f64 = 6.0;

/// Najtańszy dostęp dla warunku. Liczby wierszy są szacowane na żywo z drzew ([`estimate`]),
/// więc zawsze odpowiadają bieżącym danym i wartościom parametrów.
pub fn choose_access(table: &Table, filter: Option<&Bound>, cx: Subqueries, source: &mut impl PageRead) -> Result<Choice> {
    let mut parts = Vec::new();
    if let Some(f) = filter {
        conjuncts(f, &mut parts);
    }
    let primary = choose_primary(table, &parts, cx)?;
    if parts.is_empty() || table.indexes.is_empty() || !matches!(primary.access, Access::Range(..)) {
        return Ok(primary);
    }
    let mut found = candidates(table, &parts, true, cx)?;
    let by_index = |access| Ok(Choice { access, fixed: 0, in_order: false });
    if let Some(i) = found.iter().position(Candidate::exact) {
        return by_index(found.swap_remove(i).access);
    }
    let mut best: Option<(f64, Access)> = None;
    for c in found {
        let cost = estimate(table, &c.access, source)? * LOOKUP_COST;
        if best.as_ref().is_none_or(|b| cost < b.0) {
            best = Some((cost, c.access));
        }
    }
    match best {
        // `LOOKUP_COST`: przy kilku wierszach i tak czytamy całą stronę
        Some((cost, access)) if cost <= LOOKUP_COST || cost < estimate(table, &primary.access, source)? => by_index(access),
        _ => Ok(primary),
    }
}

/// Szacowana liczba wierszy do przeczytania.
pub fn estimate(table: &Table, access: &Access, source: &mut impl PageRead) -> Result<f64> {
    fn end(e: &Range<Vec<u8>>) -> Option<&[u8]> {
        match e {
            Range::Included(k) | Range::Excluded(k) => Some(k),
            Range::Unbounded => None,
        }
    }
    match access {
        Access::Points(keys) => Ok(keys.len() as f64),
        Access::Range(start, to) => {
            let start = match start {
                Range::Included(k) | Range::Excluded(k) => &k[..],
                Range::Unbounded => &[],
            };
            BTree::new(source, table.tree()).estimate(start, end(to))
        }
        Access::Index { ranges, exact: true, .. } => Ok(ranges.len() as f64),
        Access::Index { index, ranges, .. } => {
            // długa lista IN: wystarczy próbka
            let step = ranges.len().div_ceil(8).max(1);
            let mut tree = BTree::new(source, Root::Fixed(table.indexes[*index].root));
            let sample = ranges.iter().step_by(step);
            let rows = sample.map(|(from, to)| tree.estimate(from, end(to))).sum::<Result<f64>>()?;
            Ok(rows * step as f64)
        }
    }
}

/// Wybiera najwęższy zakres klucza głównego wynikający z warunków.
fn choose_primary(table: &Table, parts: &[&Bound], cx: Subqueries) -> Result<Choice> {
    let choice = |access, fixed| Ok(Choice { access, fixed, in_order: true });
    let mut prefix = Vec::new();
    for (n, &col) in table.primary_key.iter().enumerate() {
        let ty = table.columns[col].ty;
        if table.primary_key.len() == 1 {
            for p in parts {
                let Bound::In { expr, list, not: false } = p else { continue };
                if **expr != Bound::Column(col) {
                    continue;
                }
                let Some(values) = list.iter().map(|e| key_value(e, ty, cx)).collect::<Result<Option<Vec<_>>>>()? else { continue };
                let key = |v: &Value| {
                    let mut k = Vec::new();
                    push_key(&mut k, v);
                    k
                };
                let mut keys: Vec<_> = values.iter().filter(|v| !v.is_null()).map(key).collect();
                keys.sort_unstable();
                keys.dedup();
                return choice(Access::Points(keys), 0);
            }
        }
        let Some(limits) = Limits::of(parts, col, ty, cx)? else { return choice(Access::Points(Vec::new()), n) };
        if let Some(v) = &limits.equal {
            push_key(&mut prefix, v);
            continue;
        }
        // Pierwsza kolumna bez `=` może jeszcze zawęzić zakres; dalsze już nie.
        return choice(
            match limits.range(&prefix, push_key) {
                Some((start, end)) => Access::Range(Range::Included(start), end),
                None => Access::Points(Vec::new()),
            },
            n,
        );
    }
    if table.primary_key.is_empty() {
        return choice(Access::Range(Range::Unbounded, Range::Unbounded), 0);
    }
    choice(Access::Points(vec![prefix]), table.primary_key.len())
}

/// Klucz główny albo indeks, którym da się szukać po równości na kolumnach `columns`:
/// (nazwa, czy trafi najwyżej jeden wiersz).
pub fn lookup_path<'t>(t: &'t Table, columns: &[usize]) -> Option<(&'t str, bool)> {
    let full = |key: &[usize]| !key.is_empty() && key.iter().all(|c| columns.contains(c));
    let starts = |key: &[usize]| key.first().is_some_and(|c| columns.contains(c));
    let unique = t.indexes.iter().find(|ix| ix.unique && full(&ix.columns));
    let any = || t.indexes.iter().find(|ix| starts(&ix.columns));
    if full(&t.primary_key) {
        return Some((&t.pk_name, true));
    }
    if starts(&t.primary_key) {
        return Some((&t.pk_name, false));
    }
    unique.map(|ix| (&ix.name[..], true)).or_else(|| any().map(|ix| (&ix.name[..], false)))
}

/// Czy wiersze czytane w kolejności klucza głównego są już posortowane tak, jak trzeba?
pub fn key_order_suffices(t: &Table, fixed: usize, order: &[SortKey]) -> bool {
    let follows = |key: &[usize]| {
        order.len() <= key.len()
            && order.iter().zip(key).all(|(o, k)| !o.desc && matches!(o.expr, Bound::Column(c) if c == *k))
    };
    follows(&t.primary_key) || follows(&t.primary_key[fixed..])
}

/// Wpis drzewa: (klucz, wartość).
type Entry = (Vec<u8>, Vec<u8>);

/// Pozycja odczytu tabeli. Nie trzyma źródła stron – dostaje je przy każdym kroku, więc kilka
/// kursorów (JOIN, podzapytania) może na zmianę czytać z jednej transakcji.
pub enum Cursor {
    Points(std::vec::IntoIter<Vec<u8>>),
    Range(Box<Scan>),
    Index { index: usize, exact: bool, ranges: std::vec::IntoIter<(Vec<u8>, Range<Vec<u8>>)>, scan: Option<Box<Scan>> },
}

impl Cursor {
    pub fn new(table: &Table, access: Access) -> Cursor {
        match access {
            Access::Points(keys) => Cursor::Points(keys.into_iter()),
            Access::Range(start, end) => Cursor::Range(Box::new(Scan::new(table.tree(), start, end))),
            Access::Index { index, ranges, exact } => Cursor::Index { index, exact, ranges: ranges.into_iter(), scan: None },
        }
    }

    pub fn next(&mut self, table: &Table, source: &mut impl PageRead) -> Result<Option<Entry>> {
        match self {
            Cursor::Points(keys) => {
                for k in keys.by_ref() {
                    if let Some(v) = BTree::new(&mut *source, table.tree()).get(&k)? {
                        return Ok(Some((k, v)));
                    }
                }
                Ok(None)
            }
            Cursor::Range(scan) => scan.next(source).transpose(),
            Cursor::Index { index, exact, ranges, scan } => {
                let ix = &table.indexes[*index];
                let key = loop {
                    if let Some(s) = scan {
                        if let Some((k, v)) = s.next(source).transpose()? {
                            break index_target(table, ix, &k, v)?;
                        }
                        *scan = None;
                    }
                    let Some((start, end)) = ranges.next() else { return Ok(None) };
                    if !*exact {
                        *scan = Some(Box::new(Scan::new(Root::Fixed(ix.root), Range::Included(start), end)));
                    // cały klucz UNIQUE: najwyżej jeden wpis, więc zwykły odczyt zamiast iteratora
                    } else if let Some(v) = BTree::new(&mut *source, Root::Fixed(ix.root)).get(&start)? {
                        break index_target(table, ix, &start, v)?;
                    }
                };
                let row = BTree::new(&mut *source, table.tree()).get(&key)?;
                let row = row.ok_or_else(|| Error::Corruption("index points to a missing row".into()))?;
                Ok(Some((key, row)))
            }
        }
    }
}
