//! Dostęp do wierszy tabeli: wybór klucza, zakresu lub indeksu na podstawie warunku
//! i [`Cursor`], który czyta wybrane wiersze.

use std::ops::Bound as Range;

use super::ast::BinOp;
use super::catalog::Table;
use super::codec::{index_target, push_key, push_nullable};
use super::expr::{Bound, eval};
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
    /// Wpisy indeksu o podanych początkach klucza, a przez nie wiersze.
    /// `true` = początki są całymi kluczami indeksu UNIQUE.
    Index(usize, Vec<Vec<u8>>, bool),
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
fn key_value(e: &Bound, ty: DataType) -> Result<Option<Value>> {
    if !e.is_const() {
        return Ok(None);
    }
    let v = eval(e, &[], None)?.into_owned();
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

/// Indeks, którego pierwsze kolumny są ustalone przez `=` (albo jedyna/pierwsza przez IN).
/// Bez statystyk nie wiadomo, czy zakres (`<`, `>`) przez indeks się opłaca – to zadanie
/// planera w fazie 6, więc na razie indeks służy tylko do równości.
fn choose_index(table: &Table, parts: &[&Bound]) -> Result<Option<Access>> {
    let mut best: Option<(usize, Access)> = None;
    for (i, ix) in table.indexes.iter().enumerate() {
        let mut prefixes = vec![Vec::new()];
        let mut fixed = 0;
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
                let keys = list.iter().map(|e| key_value(e, ty)).collect::<Result<Option<Vec<_>>>>()?;
                if let Some(keys) = keys
                    && options.as_ref().is_none_or(|o| keys.len() < o.len())
                {
                    options = Some(keys);
                }
            }
            let Some(options) = options else { break };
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
        prefixes.sort_unstable();
        prefixes.dedup();
        let score = fixed * 2 + usize::from(ix.unique && fixed == ix.columns.len());
        if fixed > 0 && best.as_ref().is_none_or(|b| score > b.0) {
            best = Some((score, Access::Index(i, prefixes, ix.unique && fixed == ix.columns.len())));
        }
    }
    Ok(best.map(|b| b.1))
}

/// Najpierw równość po kluczu głównym, potem indeks, potem zakres klucza głównego.
/// Trzeci wynik: czy wiersze wyjdą w kolejności klucza głównego.
pub fn choose_access(table: &Table, filter: Option<&Bound>) -> Result<(Access, usize, bool)> {
    let (access, fixed) = choose_primary(table, filter)?;
    if let (Some(f), Access::Range(..), 0) = (filter, &access, fixed) {
        let mut parts = Vec::new();
        conjuncts(f, &mut parts);
        if let Some(ix) = choose_index(table, &parts)? {
            return Ok((ix, 0, false));
        }
    }
    Ok((access, fixed, true))
}

/// Wybiera najwęższy zakres klucza głównego wynikający z WHERE. Zwraca też, ile
/// początkowych kolumn klucza jest ustalonych przez `=`.
fn choose_primary(table: &Table, filter: Option<&Bound>) -> Result<(Access, usize)> {
    let nothing = |fixed| Ok((Access::Points(Vec::new()), fixed));
    let mut parts = Vec::new();
    if let Some(f) = filter {
        conjuncts(f, &mut parts);
    }
    let mut prefix = Vec::new();
    for (n, &col) in table.primary_key.iter().enumerate() {
        let ty = table.columns[col].ty;
        let is_col = |e: &Bound| matches!(e, Bound::Column(c) if *c == col);
        let mut equal = None;
        let (mut lower, mut upper) = (None, None);
        // Z kilku granic w tę samą stronę bierzemy pierwszą; resztę załatwi filtr.
        for p in &parts {
            let mut bounds: Vec<(BinOp, &Bound)> = Vec::new();
            match p {
                Bound::Compare(op, l, r) if is_col(l) => bounds.push((*op, r)),
                Bound::Compare(op, l, r) if is_col(r) => {
                    let flipped = match op {
                        BinOp::Lt => BinOp::Gt,
                        BinOp::Le => BinOp::Ge,
                        BinOp::Gt => BinOp::Lt,
                        BinOp::Ge => BinOp::Le,
                        op => *op,
                    };
                    bounds.push((flipped, l));
                }
                Bound::Between { expr, low, high, not: false } if is_col(expr) => {
                    bounds.extend([(BinOp::Ge, &**low), (BinOp::Le, &**high)]);
                }
                Bound::In { expr, list, not: false } if table.primary_key.len() == 1 && is_col(expr) => {
                    let mut keys = Vec::with_capacity(list.len());
                    let mut usable = true;
                    for item in list {
                        match key_value(item, ty)? {
                            None => usable = false,
                            Some(Value::Null) => {}
                            Some(v) => {
                                let mut k = Vec::new();
                                push_key(&mut k, &v);
                                keys.push(k);
                            }
                        }
                    }
                    if usable {
                        keys.sort_unstable();
                        keys.dedup();
                        return Ok((Access::Points(keys), 0));
                    }
                }
                _ => {}
            }
            for (op, e) in bounds {
                let slot = match op {
                    BinOp::Eq => &mut equal,
                    BinOp::Gt | BinOp::Ge => &mut lower,
                    BinOp::Lt | BinOp::Le => &mut upper,
                    _ => continue,
                };
                if slot.is_some() {
                    continue;
                }
                match key_value(e, ty)? {
                    None => {}
                    Some(Value::Null) => return nothing(n), // porównanie z NULL nigdy nie jest prawdą
                    Some(v) => *slot = Some((op, v)),
                }
            }
        }
        if let Some((_, v)) = equal {
            push_key(&mut prefix, &v);
            continue;
        }
        // Pierwsza kolumna bez `=` może jeszcze zawęzić zakres; dalsze już nie.
        let with = |v: &Value| {
            let mut k = prefix.clone();
            push_key(&mut k, v);
            k
        };
        let start = match &lower {
            None => Range::Included(prefix.clone()),
            Some((BinOp::Ge, v)) => Range::Included(with(v)),
            Some((_, v)) => match prefix_end(&with(v)) {
                Range::Excluded(next) => Range::Included(next),
                _ => return nothing(n), // większego klucza już nie ma
            },
        };
        let end = match &upper {
            None => prefix_end(&prefix),
            Some((BinOp::Lt, v)) => Range::Excluded(with(v)),
            Some((_, v)) => prefix_end(&with(v)),
        };
        return Ok((Access::Range(start, end), n));
    }
    if table.primary_key.is_empty() {
        return Ok((Access::Range(Range::Unbounded, Range::Unbounded), 0));
    }
    Ok((Access::Points(vec![prefix]), table.primary_key.len()))
}

/// Czy wiersze czytane w kolejności klucza głównego są już posortowane tak, jak trzeba?
pub fn key_order_suffices(t: &Table, fixed: usize, order: &[SortKey]) -> bool {
    let follows = |key: &[usize]| {
        order.len() <= key.len()
            && order.iter().zip(key).all(|(o, k)| !o.desc && matches!(o.expr, Bound::Column(c) if c == *k))
    };
    follows(&t.primary_key) || follows(&t.primary_key[fixed..])
}

/// Czy taki dostęp (wynik [`choose_access`]) czyta całą tabelę?
pub fn is_full_scan(access: &Access, fixed: usize) -> bool {
    matches!(access, Access::Range(..)) && fixed == 0
}

/// Czy ten warunek wymaga przeczytania całej tabeli?
pub fn uses_full_scan(t: &Table, filter: &Bound) -> Result<bool> {
    let (access, fixed, _) = choose_access(t, Some(filter))?;
    Ok(is_full_scan(&access, fixed))
}

/// Wpis drzewa: (klucz, wartość).
type Entry = (Vec<u8>, Vec<u8>);

/// Pozycja odczytu tabeli. Nie trzyma źródła stron – dostaje je przy każdym kroku, więc kilka
/// kursorów (JOIN, podzapytania) może na zmianę czytać z jednej transakcji.
pub enum Cursor {
    Points(std::vec::IntoIter<Vec<u8>>),
    Range(Box<Scan>),
    /// Przez indeks. Klucze wierszy są zbierane porcjami na jeden początek klucza.
    Index { index: usize, exact: bool, prefixes: std::vec::IntoIter<Vec<u8>>, keys: std::vec::IntoIter<Vec<u8>> },
}

impl Cursor {
    pub fn new(table: &Table, access: Access) -> Cursor {
        let none = Vec::new().into_iter();
        match access {
            Access::Points(keys) => Cursor::Points(keys.into_iter()),
            Access::Range(start, end) => Cursor::Range(Box::new(Scan::new(table.tree(), start, end))),
            Access::Index(index, prefixes, exact) => Cursor::Index { index, exact, prefixes: prefixes.into_iter(), keys: none },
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
            Cursor::Index { index, exact, prefixes, keys } => loop {
                if let Some(k) = keys.next() {
                    let row = BTree::new(&mut *source, table.tree()).get(&k)?;
                    let row = row.ok_or_else(|| Error::Corruption("index points to a missing row".into()))?;
                    return Ok(Some((k, row)));
                }
                let Some(prefix) = prefixes.next() else { return Ok(None) };
                let ix = &table.indexes[*index];
                if *exact {
                    // cały klucz UNIQUE: najwyżej jeden wpis, więc zwykły odczyt zamiast iteratora
                    if let Some(v) = BTree::new(&mut *source, Root::Fixed(ix.root)).get(&prefix)? {
                        *keys = vec![index_target(table, ix, &prefix, v)?].into_iter();
                    }
                    continue;
                }
                let end = prefix_end(&prefix);
                let mut scan = Scan::new(Root::Fixed(ix.root), Range::Included(prefix), end);
                let mut found = Vec::new();
                while let Some((k, v)) = scan.next(source).transpose()? {
                    found.push(index_target(table, ix, &k, v)?);
                }
                *keys = found.into_iter();
            },
        }
    }
}
