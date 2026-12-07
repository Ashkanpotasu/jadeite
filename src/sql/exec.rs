//! Wykonywanie instrukcji SQL na widoku stron (snapshot czytelnika albo transakcja pisarza).

use std::cell::{OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::{Bound as Range, Index};
use std::sync::Arc;

use super::Shared;
use super::ast::*;
use super::catalog::{self, Sequence, Table};
use super::codec::{decode_row, encode_row, index_entry, index_target, push_key, push_nullable, row_key};
use super::expr::{AggKind, Aggregate, Binder, Bound, Sequences, eval, eval_bool};
use super::numeric::Numeric;
use super::types::{DataType, Value, cast, compare};
use crate::btree::{BTree, Iter, MAX_KEY_SIZE, Root, Source, prefix_end};
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::pager::{PageRead, WriteView};

/// Limit PostgreSQL.
const MAX_COLUMNS: usize = 1600;

// ---------------------------------------------------------------- wynik zapytania

/// Opis kolumny wyniku.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: DataType,
}

/// Wiersz wyniku: `row[0]` albo `row.get("nazwa")`.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    columns: Arc<[ColumnInfo]>,
    values: Vec<Value>,
}

impl Row {
    /// Wartość pierwszej kolumny o tej nazwie (dokładnej – bez zmiany wielkości liter).
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.columns.iter().position(|c| c.name == name).map(|i| &self.values[i])
    }

    pub fn values(&self) -> &[Value] {
        &self.values
    }

    pub fn into_values(self) -> Vec<Value> {
        self.values
    }

    pub fn columns(&self) -> &[ColumnInfo] {
        &self.columns
    }
}

impl Index<usize> for Row {
    type Output = Value;
    fn index(&self, i: usize) -> &Value {
        &self.values[i]
    }
}

/// Wynik SELECT: iterator, który czyta wiersze dopiero w miarę pobierania (`ORDER BY`
/// po czymś innym niż klucz główny musi najpierw zebrać i posortować wszystkie).
pub struct Rows<'a> {
    columns: Arc<[ColumnInfo]>,
    state: State<'a>,
}

enum State<'a> {
    Running(Box<Running<'a>>),
    /// Wiersze już policzone (zapytanie w transakcji piszącej).
    Ready(std::vec::IntoIter<Row>),
    Done,
}

struct Running<'a> {
    plan: SelectPlan,
    scan: Scan<'a>,
    /// Wiersze po grupowaniu i/lub sortowaniu.
    collected: Option<std::vec::IntoIter<Vec<Value>>>,
    /// DISTINCT: wiersze już zwrócone.
    seen: Option<HashSet<Vec<u8>>>,
}

impl<'a> Rows<'a> {
    fn ready(columns: Arc<[ColumnInfo]>, rows: Vec<Vec<Value>>) -> Rows<'a> {
        let rows: Vec<Row> = rows.into_iter().map(|values| Row { columns: columns.clone(), values }).collect();
        Rows { columns, state: State::Ready(rows.into_iter()) }
    }

    pub fn columns(&self) -> &[ColumnInfo] {
        &self.columns
    }

    /// Liczy wszystkie wiersze od razu i uwalnia źródło danych.
    pub(crate) fn into_ready<'b>(self) -> Result<Rows<'b>> {
        let columns = self.columns.clone();
        let rows: Vec<Row> = self.collect::<Result<_>>()?;
        Ok(Rows { columns, state: State::Ready(rows.into_iter()) })
    }
}

impl Iterator for Rows<'_> {
    type Item = Result<Row>;

    fn next(&mut self) -> Option<Self::Item> {
        let result = match &mut self.state {
            State::Done => return None,
            State::Ready(rows) => return rows.next().map(Ok),
            State::Running(r) => r.next().transpose(),
        };
        if !matches!(result, Some(Ok(_))) {
            self.state = State::Done; // zwalnia snapshot od razu, nie dopiero w Drop
        }
        result.map(|r| r.map(|values| Row { columns: self.columns.clone(), values }))
    }
}

impl Running<'_> {
    /// Następny wiersz tabeli spełniający WHERE (albo już zebrany).
    fn input(&mut self) -> Result<Option<Vec<Value>>> {
        if let Some(rows) = &mut self.collected {
            return Ok(rows.next());
        }
        Ok(next_match(&mut self.scan, self.plan.table.as_deref(), self.plan.filter.as_ref())?.map(|(_, row)| row))
    }

    fn next(&mut self) -> Result<Option<Vec<Value>>> {
        if self.plan.limit == Some(0) {
            return Ok(None);
        }
        if self.collected.is_none() {
            if let Some(g) = self.plan.group.take() {
                self.collected = Some(self.group(&g)?.into_iter());
            }
            if !self.plan.order.is_empty() {
                self.collected = Some(self.sort()?.into_iter());
            }
        }
        loop {
            let Some(row) = self.input()? else { return Ok(None) };
            let out = project(&self.plan.items, &row)?;
            if let Some(seen) = &mut self.seen
                && !seen.insert(group_key(&out))
            {
                continue;
            }
            if self.plan.offset > 0 {
                self.plan.offset -= 1;
                continue;
            }
            if let Some(n) = &mut self.plan.limit {
                *n -= 1;
            }
            return Ok(Some(out));
        }
    }

    /// Grupuje wszystkie wiersze. Wynik: wartości kluczy, za nimi agregaty.
    fn group(&mut self, g: &GroupPlan) -> Result<Vec<Vec<Value>>> {
        let mut index: HashMap<Vec<u8>, usize> = HashMap::new();
        let mut groups: Vec<(Vec<Value>, Vec<Accumulator>)> = Vec::new();
        let start = || g.aggregates.iter().map(Accumulator::new).collect::<Vec<_>>();
        if g.keys.is_empty() {
            groups.push((Vec::new(), start())); // bez GROUP BY zawsze jest jedna grupa, nawet pusta
        }
        while let Some(row) = self.input()? {
            let i = if g.keys.is_empty() {
                0
            } else {
                let keys = project(&g.keys, &row)?;
                let next = groups.len();
                let i = *index.entry(group_key(&keys[..g.distinct_keys])).or_insert(next);
                if i == next {
                    groups.push((keys, start()));
                }
                i
            };
            for (acc, a) in groups[i].1.iter_mut().zip(&g.aggregates) {
                acc.add(a, &row)?;
            }
        }
        let mut out = Vec::with_capacity(groups.len());
        for (mut row, accs) in groups {
            for (acc, a) in accs.into_iter().zip(&g.aggregates) {
                row.push(acc.finish(a.kind)?);
            }
            if g.having.as_ref().map(|h| eval_bool(h, &row)).transpose()?.is_none_or(|h| h == Some(true)) {
                out.push(row);
            }
        }
        Ok(out)
    }

    fn sort(&mut self) -> Result<Vec<Vec<Value>>> {
        let mut rows = Vec::new();
        while let Some(row) = self.input()? {
            let keys: Vec<Value> =
                self.plan.order.iter().map(|o| Ok(eval(&o.expr, &row)?.into_owned())).collect::<Result<_>>()?;
            rows.push((keys, row));
        }
        let order = &self.plan.order;
        rows.sort_by(|(a, _), (b, _)| {
            let per_key = order.iter().zip(a.iter().zip(b)).map(|(o, (a, b))| match (a.is_null(), b.is_null()) {
                (true, true) => Ordering::Equal,
                (true, false) if o.nulls_first => Ordering::Less,
                (true, false) => Ordering::Greater,
                (false, true) if o.nulls_first => Ordering::Greater,
                (false, true) => Ordering::Less,
                _ if o.desc => compare(b, a),
                _ => compare(a, b),
            });
            per_key.fold(Ordering::Equal, Ordering::then)
        });
        Ok(rows.into_iter().map(|(_, row)| row).collect())
    }
}

fn project(items: &[Bound], row: &[Value]) -> Result<Vec<Value>> {
    items.iter().map(|e| Ok(eval(e, row)?.into_owned())).collect()
}

/// Bajty równe dokładnie wtedy, gdy wartości są równe (NULL równy NULL, 1.0 równe 1.00).
fn group_key(values: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    values.iter().for_each(|v| push_nullable(&mut out, v));
    out
}

struct Accumulator {
    /// Liczba wartości różnych od NULL.
    count: i64,
    int: i128,
    exact: Numeric,
    float: f64,
    /// Najlepsza dotąd wartość (min, max, bool_and, bool_or).
    best: Value,
    seen: HashSet<Vec<u8>>,
}

impl Accumulator {
    fn new(_: &Aggregate) -> Accumulator {
        let (exact, best, seen) = (Numeric::default(), Value::Null, HashSet::new());
        Accumulator { count: 0, int: 0, exact, float: 0.0, best, seen }
    }

    fn add(&mut self, a: &Aggregate, row: &[Value]) -> Result<()> {
        let Some(arg) = &a.arg else {
            self.count += 1;
            return Ok(());
        };
        let v = eval(arg, row)?;
        if v.is_null() || (a.distinct && !self.seen.insert(group_key(std::slice::from_ref(&*v)))) {
            return Ok(());
        }
        self.count += 1;
        match a.kind {
            AggKind::Count => {}
            AggKind::Sum(_) | AggKind::Avg(_) => match (&*v, v.as_i64()) {
                (_, Some(n)) => self.int += i128::from(n),
                (Value::Numeric(n), _) => self.exact = self.exact.add(n)?,
                _ => self.float += v.as_f64().unwrap_or_default(),
            },
            kind => {
                let wins = match kind {
                    AggKind::Min | AggKind::BoolAnd => Ordering::Less,
                    _ => Ordering::Greater,
                };
                if self.best.is_null() || compare(&v, &self.best) == wins {
                    self.best = v.into_owned();
                }
            }
        }
        Ok(())
    }

    fn finish(self, kind: AggKind) -> Result<Value> {
        let count = Numeric::from(self.count);
        Ok(match kind {
            AggKind::Count => Value::BigInt(self.count),
            AggKind::Sum(_) | AggKind::Avg(_) if self.count == 0 => Value::Null,
            AggKind::Sum(DataType::Double) => Value::Double(self.float),
            AggKind::Avg(DataType::Double) => Value::Double(self.float / self.count as f64),
            AggKind::Sum(DataType::BigInt) => {
                Value::BigInt(self.int.try_into().map_err(|_| super::types::out_of_range(DataType::BigInt))?)
            }
            AggKind::Sum(_) => Value::Numeric(self.exact.add(&self.int.into())?),
            AggKind::Avg(_) => {
                let sum = self.exact.add(&self.int.into())?;
                Value::Numeric(sum.div(&count).unwrap_or(Ok(sum))?)
            }
            _ => self.best,
        })
    }
}

// ---------------------------------------------------------------- dostęp do wierszy

/// Które wpisy drzewa tabeli przeczytać. Warunek WHERE jest i tak sprawdzany na każdym
/// wierszu – tu chodzi tylko o to, żeby nie czytać całej tabeli bez potrzeby.
#[derive(Debug, Clone, PartialEq)]
enum Access {
    /// Konkretne klucze, rosnąco.
    Points(Vec<Vec<u8>>),
    Range(Range<Vec<u8>>, Range<Vec<u8>>),
    /// Wpisy indeksu o podanych początkach klucza, a przez nie wiersze.
    /// `true` = początki są całymi kluczami indeksu UNIQUE.
    Index(usize, Vec<Vec<u8>>, bool),
}

/// Rozbija warunek na części połączone AND.
fn conjuncts<'b>(e: &'b Bound, out: &mut Vec<&'b Bound>) {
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
    let v = eval(e, &[])?.into_owned();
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
fn choose_access(table: &Table, filter: Option<&Bound>) -> Result<(Access, usize, bool)> {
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

enum Scan<'a> {
    /// SELECT bez FROM: jeden pusty wiersz.
    Once(bool),
    Points(BTree<Source<'a>>, std::vec::IntoIter<Vec<u8>>),
    Range(Box<Iter<'a>>),
    /// Przez indeks. Klucze wierszy są zbierane porcjami na jeden początek klucza.
    Index { source: Source<'a>, table: Arc<Table>, index: usize, exact: bool, prefixes: std::vec::IntoIter<Vec<u8>>, keys: std::vec::IntoIter<Vec<u8>> },
}

impl<'a> Scan<'a> {
    fn new(source: Source<'a>, table: &Arc<Table>, access: Access) -> Scan<'a> {
        match access {
            Access::Points(keys) => Scan::Points(BTree::new(source, table.tree()), keys.into_iter()),
            Access::Range(start, end) => {
                let mut it = Iter::new(source, table.tree(), start.as_ref().map(Vec::as_slice), Range::Unbounded);
                it.set_end(end);
                Scan::Range(Box::new(it))
            }
            Access::Index(index, prefixes, exact) => {
                let (prefixes, keys) = (prefixes.into_iter(), Vec::new().into_iter());
                Scan::Index { source, table: table.clone(), index, exact, prefixes, keys }
            }
        }
    }

    fn next(&mut self) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        match self {
            Scan::Once(done) => Ok((!std::mem::replace(done, true)).then(Default::default)),
            Scan::Range(it) => it.next().transpose(),
            Scan::Index { source, table, index, exact, prefixes, keys } => loop {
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
                let mut it = Iter::new(Source::Borrowed(source), Root::Fixed(ix.root), Range::Included(&prefix), Range::Unbounded);
                it.set_end(prefix_end(&prefix));
                let found = it.map(|e| e.and_then(|(k, v)| index_target(table, ix, &k, v))).collect::<Result<Vec<_>>>()?;
                *keys = found.into_iter();
            },
            Scan::Points(tree, keys) => {
                for k in keys.by_ref() {
                    if let Some(v) = tree.get(&k)? {
                        return Ok(Some((k, v)));
                    }
                }
                Ok(None)
            }
        }
    }
}

/// Następny wpis spełniający warunek: (klucz, wiersz).
fn next_match(scan: &mut Scan, table: Option<&Table>, filter: Option<&Bound>) -> Result<Option<(Vec<u8>, Vec<Value>)>> {
    while let Some((key, value)) = scan.next()? {
        let row = match table {
            Some(t) => decode_row(t, &key, &value)?,
            None => Vec::new(),
        };
        if match filter {
            Some(f) => eval_bool(f, &row)? == Some(true),
            None => true,
        } {
            return Ok(Some((key, row)));
        }
    }
    Ok(None)
}

/// Wspólne dane wykonywanej instrukcji.
#[derive(Clone, Copy)]
pub(crate) struct Env<'a> {
    pub shared: &'a Shared,
    pub params: &'a [Value],
    /// Początek transakcji (mikrosekundy od 1970) – wartość `now()`.
    pub now: &'a OnceCell<i64>,
    /// Transakcja zmieniła schemat, więc nie może używać wspólnej pamięci opisów.
    pub private: bool,
}

impl Env<'_> {
    fn table<P: PageRead>(&self, p: &mut P, name: &Name) -> Result<Arc<Table>> {
        let t = self.shared.objects.table(p, self.private, &name.text)?;
        t.ok_or_else(|| sql_err_at("42P01", format!("relation \"{}\" does not exist", name.text), name.pos))
    }
}

fn visible(t: &TableRef) -> &str {
    t.alias.as_deref().unwrap_or(&t.name.text)
}

// ---------------------------------------------------------------- SELECT

struct SortKey {
    expr: Bound,
    desc: bool,
    nulls_first: bool,
}

struct GroupPlan {
    keys: Vec<Bound>,
    /// Ile pierwszych kluczy naprawdę rozróżnia grupy. Dalsze to kolumny zależne od klucza
    /// głównego tabeli: w grupie mają jedną wartość, więc wystarczy ją zapamiętać.
    distinct_keys: usize,
    aggregates: Vec<Aggregate>,
    having: Option<Bound>,
}

struct SelectPlan {
    table: Option<Arc<Table>>,
    filter: Option<Bound>,
    group: Option<Box<GroupPlan>>,
    items: Vec<Bound>,
    /// Puste także wtedy, gdy kolejność klucza głównego już jest właściwa.
    order: Vec<SortKey>,
    limit: Option<u64>,
    offset: u64,
}

/// Nazwa kolumny wyniku bez aliasu (reguły PostgreSQL).
fn output_name(e: &Expr) -> String {
    match e {
        Expr::Column { name, .. } => name.text.clone(),
        Expr::Call { name, .. } => name.clone(),
        Expr::Boolean(_) => "bool".into(),
        Expr::Cast { expr, to, .. } => match output_name(expr) {
            n if n == "?column?" => to.internal_name().into(),
            n => n,
        },
        _ => "?column?".into(),
    }
}

/// Lista wyników (SELECT, RETURNING): wyrażenia i opisy kolumn.
fn bind_items(b: &Binder, list: &[SelectItem]) -> Result<(Vec<Bound>, Vec<ColumnInfo>)> {
    let mut items = Vec::new();
    let mut columns = Vec::new();
    for item in list {
        match item {
            SelectItem::All { table: q, pos } => {
                if let Some(q) = q {
                    b.check_qualifier(q)?;
                }
                let Some(t) = b.table else {
                    return Err(sql_err_at("42601", "SELECT * with no tables specified is not valid", *pos));
                };
                for (i, c) in t.columns.iter().enumerate() {
                    items.push(Bound::Column(i));
                    columns.push(ColumnInfo { name: c.name.clone(), data_type: c.ty });
                }
            }
            SelectItem::Expr { expr, alias } => {
                let (e, data_type) = b.output(expr)?;
                items.push(e);
                columns.push(ColumnInfo { name: alias.clone().unwrap_or_else(|| output_name(expr)), data_type });
            }
        }
    }
    Ok((items, columns))
}

/// Wartość LIMIT lub OFFSET; NULL = brak.
fn row_count(env: Env, e: Option<&Expr>, what: &str, code: &'static str) -> Result<Option<u64>> {
    let Some(e) = e else { return Ok(None) };
    let n = Binder::plain(env.params, env.now, None).bind(e).map_err(|err| match err {
        Error::Sql(s) if s.code == "42703" => sql_err("42P10", format!("argument of {what} must not contain variables")),
        err => err,
    })?;
    let v = match n {
        (Bound::Const(Value::Null), _) => return Ok(None),
        (Bound::Const(Value::Text(s)), super::expr::Ty::Unknown) => super::types::parse_text(&s, DataType::BigInt)?,
        n => {
            let (e, t) = super::expr::output(n)?;
            if !t.is_number() {
                return Err(sql_err("42804", format!("argument of {what} must be type bigint, not type {}", t.base_name())));
            }
            cast(eval(&e, &[])?.into_owned(), DataType::BigInt, false)?
        }
    };
    match v.as_i64() {
        None => Ok(None),
        Some(n) => u64::try_from(n).map(Some).map_err(|_| sql_err(code, format!("{what} must not be negative"))),
    }
}

/// `writer`: SELECT działa w transakcji piszącej, więc może używać sekwencji.
/// Drugi wynik: sekwencje, których stan trzeba zapisać po przeczytaniu wierszy.
pub(crate) fn select<'a>(
    mut source: Source<'a>,
    env: Env,
    s: &Select,
    writer: bool,
) -> Result<(Rows<'a>, Vec<Arc<Sequence>>)> {
    let table = match &s.from {
        Some(t) => Some(env.table(&mut source, &t.name)?),
        None => None,
    };
    let sequences = Sequences::new(&mut source, &env.shared.objects, env.private);
    let aggregates = RefCell::default();
    let where_b = Binder {
        table: table.as_deref(),
        visible: s.from.as_ref().map_or("", visible),
        params: env.params,
        now: env.now,
        sequences: if writer { Some(&sequences) } else { None },
        aggregates: None,
    };
    let b = Binder { aggregates: Some(&aggregates), ..where_b };

    let (mut items, columns) = bind_items(&b, &s.items)?;
    let filter = s.filter.as_ref().map(|f| where_b.boolean(f, "WHERE")).transpose()?;
    let mut having = s.having.as_ref().map(|f| b.boolean(f, "HAVING")).transpose()?;
    let mut order = Vec::new();
    for o in &s.order {
        let expr = listed_expr(&b, o, &items, &columns, "ORDER BY")?;
        if s.distinct && !items.contains(&expr) {
            let msg = "for SELECT DISTINCT, ORDER BY expressions must appear in select list";
            return Err(sql_err_at("42P10", msg, o.pos));
        }
        order.push(SortKey { expr, desc: o.desc, nulls_first: o.nulls_first });
    }
    let mut keys = Vec::new();
    for g in &s.group {
        let e = listed_expr(&where_b, g, &items, &columns, "GROUP BY")?;
        if e.has_aggregate() {
            return Err(sql_err_at("42803", "aggregate functions are not allowed in GROUP BY", g.pos));
        }
        if !keys.contains(&e) {
            keys.push(e);
        }
    }
    let aggregates = aggregates.take();
    let used = sequences.into_used();
    let limit = row_count(env, s.limit.as_ref(), "LIMIT", "2201W")?;
    let offset = row_count(env, s.offset.as_ref(), "OFFSET", "2201X")?.unwrap_or(0);

    let mut group = None;
    if !s.group.is_empty() || !aggregates.is_empty() || having.is_some() {
        let distinct_keys = keys.len();
        if let Some(t) = &table
            && !t.primary_key.is_empty()
            && t.primary_key.iter().all(|c| keys.contains(&Bound::Column(*c)))
        {
            for c in (0..t.columns.len()).map(Bound::Column) {
                if !keys.contains(&c) {
                    keys.push(c);
                }
            }
        }
        for e in items.iter_mut().chain(&mut having).chain(order.iter_mut().map(|o| &mut o.expr)) {
            e.over_groups(&keys).map_err(|c| {
                let name = table.as_ref().map_or(String::new(), |t| format!("{}.{}", s.from.as_ref().map_or("", visible), t.columns[c].name));
                let msg = format!("column \"{name}\" must appear in the GROUP BY clause or be used in an aggregate function");
                sql_err("42803", msg)
            })?;
        }
        group = Some(Box::new(GroupPlan { keys, distinct_keys, aggregates, having }));
    }

    let scan = match &table {
        None => Scan::Once(false),
        Some(t) => {
            let (access, fixed, in_key_order) = choose_access(t, filter.as_ref())?;
            if group.is_none() && in_key_order && key_order_suffices(t, fixed, &order) {
                order.clear();
            }
            Scan::new(source, t, access)
        }
    };
    let plan = SelectPlan { table, filter, group, items, order, limit, offset };
    let running = Running { plan, scan, collected: None, seen: s.distinct.then(HashSet::new) };
    Ok((Rows { columns: columns.into(), state: State::Running(Box::new(running)) }, used))
}

/// Pozycja ORDER BY / GROUP BY: numer kolumny wyniku, jej nazwa albo dowolne wyrażenie.
/// Gdy nazwa pasuje i do wyniku, i do tabeli: ORDER BY bierze wynik, GROUP BY – tabelę.
fn listed_expr(b: &Binder, o: &OrderItem, items: &[Bound], columns: &[ColumnInfo], what: &str) -> Result<Bound> {
    match &o.expr {
        Expr::Number(n) => {
            let Ok(n) = n.parse::<i64>() else {
                return Err(sql_err_at("42601", format!("non-integer constant in {what}"), o.pos));
            };
            let i = usize::try_from(n).ok().and_then(|n| n.checked_sub(1));
            i.and_then(|i| items.get(i).cloned())
                .ok_or_else(|| sql_err_at("42P10", format!("{what} position {n} is not in select list"), o.pos))
        }
        Expr::String(_) | Expr::Boolean(_) | Expr::Null => {
            Err(sql_err_at("42601", format!("non-integer constant in {what}"), o.pos))
        }
        Expr::Column { table: None, name }
            if columns.iter().any(|c| c.name == name.text)
                && (what == "ORDER BY" || b.table.is_none_or(|t| t.column(&name.text).is_none())) =>
        {
            let mut hits = columns.iter().zip(items).filter(|(c, _)| c.name == name.text).map(|(_, e)| e);
            let first = hits.next().cloned().unwrap_or(Bound::Const(Value::Null));
            // ta sama kolumna wybrana dwa razy nie jest niejednoznaczna
            if hits.any(|e| *e != first) {
                return Err(sql_err_at("42702", format!("{what} \"{}\" is ambiguous", name.text), o.pos));
            }
            Ok(first)
        }
        e => Ok(b.output(e)?.0),
    }
}

/// Czy wiersze czytane w kolejności klucza głównego są już posortowane tak, jak trzeba?
fn key_order_suffices(t: &Table, fixed: usize, order: &[SortKey]) -> bool {
    let follows = |key: &[usize]| {
        order.len() <= key.len()
            && order.iter().zip(key).all(|(o, k)| !o.desc && matches!(o.expr, Bound::Column(c) if c == *k))
    };
    follows(&t.primary_key) || follows(&t.primary_key[fixed..])
}

// ---------------------------------------------------------------- instrukcje zmieniające

/// Wynik instrukcji: liczba zmienionych wierszy i wiersze z RETURNING (lub SELECT).
pub(crate) struct Outcome {
    pub count: u64,
    pub rows: Option<Rows<'static>>,
}

/// Wykonuje dowolną instrukcję w transakcji piszącej.
pub(crate) fn execute(w: &mut WriteView, env: Env, stmt: &Statement) -> Result<Outcome> {
    let objects = &env.shared.objects;
    match stmt {
        Statement::Empty => {}
        Statement::CreateTable(c) => create_table(w, env, c)?,
        Statement::DropTable { names, if_exists } => {
            for n in names {
                match catalog::load(&mut *w, &n.text)? {
                    Some(t) => catalog::drop_table(w, &t)?,
                    None if *if_exists => {}
                    None => return Err(sql_err_at("42P01", format!("table \"{}\" does not exist", n.text), n.pos)),
                }
            }
        }
        Statement::CreateSequence { name, if_not_exists, options } => {
            if free_name(w, name, *if_not_exists)? {
                catalog::create_sequence(w, objects, &name.text, *options, false)?;
            }
        }
        Statement::DropSequence { names, if_exists } => names.iter().try_for_each(|n| drop_sequence(w, env, n, *if_exists))?,
        Statement::CreateIndex { name, if_not_exists, unique, table, columns } => {
            create_index(w, env, name.as_ref(), *if_not_exists, *unique, table, columns)?;
        }
        Statement::DropIndex { names, if_exists } => names.iter().try_for_each(|n| drop_index(w, n, *if_exists))?,
        Statement::Insert(i) => return insert(w, env, i),
        Statement::Update(u) => return update(w, env, u),
        Statement::Delete { table, filter, returning } => return delete(w, env, table, filter.as_ref(), returning),
        Statement::Select(s) => {
            let (rows, used) = select(Source::Borrowed(w), env, s, true)?;
            let rows = rows.into_ready()?;
            used.iter().try_for_each(|s| catalog::save_sequence(w, s))?;
            return Ok(Outcome { count: 0, rows: Some(rows) });
        }
    }
    Ok(Outcome { count: 0, rows: None })
}

/// `true`, gdy nazwa jest wolna; zajęta to błąd albo (IF NOT EXISTS) `false`.
fn free_name(w: &mut WriteView, n: &Name, if_not_exists: bool) -> Result<bool> {
    match catalog::name_taken(&mut *w, &n.text)? {
        false => Ok(true),
        true if if_not_exists => Ok(false),
        true => Err(sql_err_at("42P07", format!("relation \"{}\" already exists", n.text), n.pos)),
    }
}

/// Nazwa w stylu PostgreSQL: `tabela_kolumny_etykieta`, do 63 bajtów, z numerem, gdy zajęta.
fn pick_name(w: &mut WriteView, base: &str, label: &str, taken: &mut Vec<String>) -> Result<String> {
    for n in 0.. {
        let label = if n == 0 { label.to_string() } else { format!("{label}{n}") };
        let name = format!("{}_{label}", &base[..base.floor_char_boundary(62 - label.len())]);
        if !taken.contains(&name) && !catalog::name_taken(&mut *w, &name)? {
            taken.push(name.clone());
            return Ok(name);
        }
    }
    unreachable!("some suffix is free")
}

/// Numery kolumn z listy nazw (klucz główny, UNIQUE, indeks).
fn key_columns(columns: &[catalog::Column], names: &[Name], what: &str) -> Result<Vec<usize>> {
    let mut key = Vec::with_capacity(names.len());
    for n in names {
        let Some(i) = columns.iter().position(|x| x.name == n.text) else {
            return Err(sql_err_at("42703", format!("column \"{}\" named in key does not exist", n.text), n.pos));
        };
        if key.contains(&i) {
            return Err(sql_err_at("42701", format!("column \"{}\" appears twice in {what}", n.text), n.pos));
        }
        key.push(i);
    }
    Ok(key)
}

fn join_names(columns: &[catalog::Column], key: &[usize], sep: &str) -> String {
    key.iter().map(|&c| columns[c].name.as_str()).collect::<Vec<_>>().join(sep)
}

fn create_table(w: &mut WriteView, env: Env, c: &CreateTable) -> Result<()> {
    let table = &c.name.text;
    if !free_name(w, &c.name, c.if_not_exists)? {
        return Ok(());
    }
    if c.columns.len() > MAX_COLUMNS {
        return Err(sql_err("54011", format!("tables can have at most {MAX_COLUMNS} columns")));
    }
    let mut taken = vec![table.clone()];
    let mut columns: Vec<catalog::Column> = Vec::with_capacity(c.columns.len());
    for col in &c.columns {
        let name = &col.name.text;
        if columns.iter().any(|x| x.name == *name) {
            return Err(sql_err_at("42701", format!("column \"{name}\" specified more than once"), col.name.pos));
        }
        if let Some((e, _)) = &col.default {
            // sprawdzamy typ od razu, a nie dopiero przy pierwszym INSERT
            let sequences = Sequences::new(w, &env.shared.objects, true);
            Binder::plain(&[], env.now, Some(&sequences)).assign(e, name, col.ty).map_err(|err| match err {
                Error::Sql(s) if s.code == "42703" => {
                    sql_err_at("0A000", "cannot use column reference in DEFAULT expression", s.position.unwrap_or(0))
                }
                err => err,
            })?;
        }
        let sequence = match &col.sequence {
            None => None,
            Some((_, options)) => {
                let seq = pick_name(w, &format!("{table}_{name}"), "seq", &mut taken)?;
                catalog::create_sequence(w, &env.shared.objects, &seq, *options, true)?;
                Some(seq)
            }
        };
        columns.push(catalog::Column {
            name: name.clone(),
            ty: col.ty,
            not_null: col.not_null,
            default: col.default.clone(),
            identity: col.sequence.and_then(|s| s.0),
            sequence,
        });
    }
    let mut explicit = |w: &mut WriteView, n: &Name| {
        if taken.contains(&n.text) || catalog::name_taken(&mut *w, &n.text)? {
            return Err(sql_err_at("42P07", format!("relation \"{}\" already exists", n.text), n.pos));
        }
        taken.push(n.text.clone());
        Ok(n.text.clone())
    };
    let mut key = Vec::new();
    let mut pk_name = None;
    if let Some((name, cols)) = &c.primary_key {
        key = key_columns(&columns, cols, "primary key constraint")?;
        key.iter().for_each(|&i| columns[i].not_null = true);
        pk_name = name.as_ref().map(|n| explicit(w, n)).transpose()?;
    }
    let mut indexes = Vec::new();
    for (name, cols) in &c.unique {
        let cols = key_columns(&columns, cols, "unique constraint")?;
        let name = name.as_ref().map(|n| explicit(w, n)).transpose()?;
        indexes.push(catalog::Index { name: name.unwrap_or_default(), root: 0, unique: true, constraint: true, columns: cols });
    }
    if !key.is_empty() && pk_name.is_none() {
        pk_name = Some(pick_name(w, table, "pkey", &mut taken)?);
    }
    for ix in indexes.iter_mut().filter(|ix| ix.name.is_empty()) {
        ix.name = pick_name(w, &format!("{table}_{}", join_names(&columns, &ix.columns, "_")), "key", &mut taken)?;
    }

    // Warunki CHECK analizujemy na gotowym opisie tabeli. Ich nazwy są unikalne w obrębie tabeli.
    let draft = Table::new(0, 0, table.clone(), columns, vec![], String::new(), vec![], vec![]);
    let mut checks: Vec<catalog::Check> = Vec::new();
    for (name, expr, text) in &c.checks {
        let b = Binder { table: Some(&draft), visible: table, ..Binder::plain(&[], env.now, None) };
        let mut used = Vec::new();
        b.boolean(expr, "CHECK")?.columns(&mut used);
        used.dedup();
        let exists = |n: &str| checks.iter().any(|c| c.name == n) || c.checks.iter().any(|c| c.0.as_ref().is_some_and(|x| x.text == n));
        let name = match name {
            Some(n) if checks.iter().any(|c| c.name == n.text) => {
                let msg = format!("constraint \"{}\" for relation \"{table}\" already exists", n.text);
                return Err(sql_err_at("42710", msg, n.pos));
            }
            Some(n) => n.text.clone(),
            None => {
                let base = match used[..] {
                    [c] => format!("{table}_{}", draft.columns[c].name),
                    _ => table.clone(),
                };
                let base = &base[..base.floor_char_boundary(50)];
                let mut names = (0..).map(|n| if n == 0 { format!("{base}_check") } else { format!("{base}_check{n}") });
                names.find(|n| !exists(n)).unwrap_or_default()
            }
        };
        checks.push(catalog::Check { name, expr: expr.clone(), text: text.clone() });
    }
    checks.sort_by(|a, b| a.name.cmp(&b.name)); // PostgreSQL sprawdza warunki alfabetycznie
    catalog::create(w, &env.shared.objects, table, draft.columns, (key, pk_name.unwrap_or_default()), indexes, checks)
}

fn drop_sequence(w: &mut WriteView, env: Env, n: &Name, if_exists: bool) -> Result<()> {
    let Some(seq) = env.shared.objects.sequence(w, true, &n.text)? else {
        return match if_exists {
            true => Ok(()),
            false => Err(sql_err_at("42P01", format!("sequence \"{}\" does not exist", n.text), n.pos)),
        };
    };
    let quoted = [format!("'{}'", n.text), format!("'\"{}\"'", n.text), format!("'public.{}'", n.text)];
    let uses = |c: &catalog::Column| c.default.as_ref().is_some_and(|(_, text)| quoted.iter().any(|q| text.to_lowercase().contains(&q.to_lowercase())));
    if seq.owned || catalog::load_all(w)?.iter().any(|t| t.columns.iter().any(uses)) {
        let msg = format!("cannot drop sequence {} because other objects depend on it", n.text);
        return Err(sql_err_at("2BP01", msg, n.pos));
    }
    catalog::drop_sequence(w, &seq)
}

fn create_index(
    w: &mut WriteView,
    env: Env,
    name: Option<&Name>,
    if_not_exists: bool,
    unique: bool,
    table: &Name,
    columns: &[Name],
) -> Result<()> {
    let Some(mut t) = catalog::load(&mut *w, &table.text)? else { return env.table(w, table).map(drop) };
    if let Some(n) = name
        && !free_name(w, n, if_not_exists)?
    {
        return Ok(());
    }
    let mut cols = Vec::new();
    for n in columns {
        // powtórzona kolumna w indeksie nic nie wnosi
        let c = t.column(&n.text).ok_or_else(|| sql_err_at("42703", format!("column \"{}\" does not exist", n.text), n.pos))?;
        if !cols.contains(&c) {
            cols.push(c);
        }
    }
    let name = match name {
        Some(n) => n.text.clone(),
        None => pick_name(w, &format!("{}_{}", t.name, join_names(&t.columns, &cols, "_")), "idx", &mut Vec::new())?,
    };
    let root = BTree::create(w)?;
    let ix = catalog::Index { name, root, unique, constraint: false, columns: cols };
    let t = {
        catalog::register_index(w, &ix.name, &t.name)?;
        t.indexes.push(ix);
        Arc::new(t)
    };
    let ix = t.indexes.last().expect("index was just added");
    let mut entries = Vec::new();
    for (key, row) in matching(w, &t, None)? {
        entries.push((checked_entry(ix, &row, &key)?, row));
    }
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0)); // po kolei = pełne strony
    let mut tree = BTree::new(&mut *w, Root::Fixed(root));
    for ((k, v), row) in &entries {
        if !tree.insert_new(k, v)? {
            let mut e = sql_err("23505", format!("could not create unique index \"{}\"", ix.name));
            set_detail(&mut e, format!("{} is duplicated.", key_text(&t, &ix.columns, row)));
            return Err(e);
        }
    }
    catalog::save_table(w, &t)
}

fn drop_index(w: &mut WriteView, n: &Name, if_exists: bool) -> Result<()> {
    let Some(owner) = catalog::index_owner(&mut *w, &n.text)? else {
        return match if_exists {
            true => Ok(()),
            false => Err(sql_err_at("42704", format!("index \"{}\" does not exist", n.text), n.pos)),
        };
    };
    let mut t = catalog::load(&mut *w, &owner)?.ok_or_else(|| Error::Corruption(format!("index without table \"{owner}\"")))?;
    let Some(i) = t.indexes.iter().position(|ix| ix.name == n.text && !ix.constraint) else {
        let msg = format!("cannot drop index {0} because constraint {0} on table {owner} requires it", n.text);
        return Err(sql_err_at("2BP01", msg, n.pos));
    };
    let ix = t.indexes.remove(i);
    BTree::new(&mut *w, Root::Fixed(ix.root)).destroy()?;
    catalog::unregister_index(w, &ix.name)?;
    catalog::save_table(w, &t)
}

// ---------------------------------------------------------------- zmiany danych

fn set_detail(e: &mut Error, detail: String) {
    if let Error::Sql(e) = e {
        e.detail = Some(detail);
    }
}

/// `Key (a, b)=(1, x)`
fn key_text(t: &Table, columns: &[usize], row: &[Value]) -> String {
    let vals: Vec<String> = columns.iter().map(|&c| row[c].to_string()).collect();
    format!("Key ({})=({})", join_names(&t.columns, columns, ", "), vals.join(", "))
}

fn duplicate(t: &Table, name: &str, columns: &[usize], row: &[Value]) -> Error {
    let mut e = sql_err("23505", format!("duplicate key value violates unique constraint \"{name}\""));
    set_detail(&mut e, format!("{} already exists.", key_text(t, columns, row)));
    e
}

/// Sprawdza NOT NULL (w kolejności kolumn) i CHECK (w kolejności nazw; NULL przechodzi).
fn check_row(t: &Table, checks: &[Bound], row: &[Value]) -> Result<()> {
    let failed = |code, msg: String| {
        let cut = |v: &Value| match v {
            Value::Null => "null".to_string(),
            v => {
                let s = v.to_string();
                if s.len() > 64 { format!("{}...", &s[..s.floor_char_boundary(64)]) } else { s }
            }
        };
        let mut e = sql_err(code, msg);
        set_detail(&mut e, format!("Failing row contains ({}).", row.iter().map(cut).collect::<Vec<_>>().join(", ")));
        Err(e)
    };
    if let Some((c, _)) = t.columns.iter().zip(row).find(|(c, v)| c.not_null && v.is_null()) {
        let msg = format!("null value in column \"{}\" of relation \"{}\" violates not-null constraint", c.name, t.name);
        return failed("23502", msg);
    }
    for (e, c) in checks.iter().zip(&t.checks) {
        if eval_bool(e, row)? == Some(false) {
            let msg = format!("new row for relation \"{}\" violates check constraint \"{}\"", t.name, c.name);
            return failed("23514", msg);
        }
    }
    Ok(())
}

fn bind_checks(t: &Table, env: Env) -> Result<Vec<Bound>> {
    let b = Binder { table: Some(t), visible: &t.name, ..Binder::plain(&[], env.now, None) };
    t.checks.iter().map(|c| b.boolean(&c.expr, "CHECK")).collect()
}

fn checked_key(t: &Table, row: &[Value]) -> Result<Vec<u8>> {
    let key = row_key(t, row);
    if key.len() > MAX_KEY_SIZE {
        let msg = format!("primary key value is {} bytes long, maximum is {MAX_KEY_SIZE}", key.len());
        return Err(sql_err("54000", msg));
    }
    Ok(key)
}

fn checked_entry(ix: &catalog::Index, row: &[Value], key: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let entry = index_entry(ix, row, key);
    if entry.0.len() > MAX_KEY_SIZE {
        let msg = format!("index row size {} exceeds maximum {MAX_KEY_SIZE} for index \"{}\"", entry.0.len(), ix.name);
        return Err(sql_err("54000", msg));
    }
    Ok(entry)
}

fn add_index_entry(w: &mut WriteView, t: &Table, ix: &catalog::Index, key: &[u8], row: &[Value]) -> Result<()> {
    let (k, v) = checked_entry(ix, row, key)?;
    match BTree::new(w, Root::Fixed(ix.root)).insert_new(&k, &v)? {
        true => Ok(()),
        false => Err(duplicate(t, &ix.name, &ix.columns, row)),
    }
}

fn remove_index_entry(w: &mut WriteView, ix: &catalog::Index, key: &[u8], row: &[Value]) -> Result<()> {
    match BTree::new(w, Root::Fixed(ix.root)).delete(&index_entry(ix, row, key).0)? {
        true => Ok(()),
        false => Err(Error::Corruption(format!("index \"{}\" has no entry for an existing row", ix.name))),
    }
}

fn insert_row(w: &mut WriteView, t: &Table, key: &[u8], row: &[Value]) -> Result<()> {
    if !BTree::new(&mut *w, t.tree()).insert_new(key, &encode_row(t, row))? {
        return Err(duplicate(t, &t.pk_name, &t.primary_key, row));
    }
    t.indexes.iter().try_for_each(|ix| add_index_entry(w, t, ix, key, row))
}

fn target_column(t: &Table, n: &Name) -> Result<usize> {
    t.column(&n.text).ok_or_else(|| {
        sql_err_at("42703", format!("column \"{}\" of relation \"{}\" does not exist", n.text, t.name), n.pos)
    })
}

/// Wartość domyślna kolumny: z jej sekwencji, z DEFAULT albo NULL.
fn default_expr(b: &Binder, t: &Table, c: usize) -> Result<Bound> {
    let col = &t.columns[c];
    let b = Binder { params: &[], ..Binder::plain(&[], b.now, b.sequences) };
    match (&col.sequence, &col.default) {
        (Some(s), _) => b.next_value(s, col.ty),
        (_, Some((e, _))) => b.assign(e, &col.name, col.ty),
        _ => Ok(Bound::Const(Value::Null)),
    }
}

/// Zbiera wiersze RETURNING.
struct Returning {
    items: Vec<Bound>,
    columns: Vec<ColumnInfo>,
    rows: Vec<Vec<Value>>,
}

impl Returning {
    fn new(b: &Binder, t: &Table, visible: &str, list: &[SelectItem]) -> Result<Returning> {
        let (items, columns) = bind_items(&Binder { table: Some(t), visible, ..*b }, list)?;
        Ok(Returning { items, columns, rows: Vec::new() })
    }

    fn add(&mut self, row: &[Value]) -> Result<()> {
        if !self.items.is_empty() {
            self.rows.push(project(&self.items, row)?);
        }
        Ok(())
    }

    /// Kończy instrukcję: zapisuje stan użytych sekwencji.
    fn finish(self, w: &mut WriteView, used: &[Arc<Sequence>], count: u64) -> Result<Outcome> {
        used.iter().try_for_each(|s| catalog::save_sequence(w, s))?;
        let rows = (!self.items.is_empty()).then(|| Rows::ready(self.columns.into(), self.rows));
        Ok(Outcome { count, rows })
    }
}

fn insert(w: &mut WriteView, env: Env, ins: &Insert) -> Result<Outcome> {
    let t = env.table(w, &ins.table.name)?;
    let targets = match &ins.columns {
        None => (0..t.columns.len()).collect(),
        Some(names) => {
            let mut out = Vec::with_capacity(names.len());
            for n in names {
                let c = target_column(&t, n)?;
                if out.contains(&c) {
                    return Err(sql_err_at("42701", format!("column \"{}\" specified more than once", n.text), n.pos));
                }
                out.push(c);
            }
            out
        }
    };
    let given = ins.rows[0].len();
    if given > targets.len() {
        return Err(sql_err("42601", "INSERT has more expressions than target columns"));
    }
    if given < targets.len() && ins.columns.is_some() {
        return Err(sql_err("42601", "INSERT has more target columns than expressions"));
    }
    let sequences = Sequences::new(w, &env.shared.objects, env.private);
    let b = Binder::plain(env.params, env.now, Some(&sequences));
    // Najpierw cała analiza, potem wykonanie: błąd typu w ostatnim wierszu wyprzedza duplikat w pierwszym.
    let mut rows = Vec::with_capacity(ins.rows.len());
    for exprs in &ins.rows {
        let mut bound = Vec::with_capacity(given);
        for (e, &c) in exprs.iter().zip(&targets) {
            let col = &t.columns[c];
            bound.push(match e {
                Some(_) if col.identity == Some(Identity::Always) && !ins.overriding => {
                    let mut e = sql_err("428C9", format!("cannot insert a non-DEFAULT value into column \"{}\"", col.name));
                    set_detail(&mut e, format!("Column \"{}\" is an identity column defined as GENERATED ALWAYS.", col.name));
                    return Err(e);
                }
                Some(e) => b.assign(e, &col.name, col.ty)?,
                None => default_expr(&b, &t, c)?,
            });
        }
        rows.push(bound);
    }
    let omitted: Vec<(usize, Bound)> = (0..t.columns.len())
        .filter(|c| !targets[..given].contains(c))
        .map(|c| Ok((c, default_expr(&b, &t, c)?)))
        .collect::<Result<_>>()?;
    let mut returning = Returning::new(&b, &t, visible(&ins.table), &ins.returning)?;
    let used = sequences.into_used();
    let checks = bind_checks(&t, env)?;

    let mut next_id = if t.primary_key.is_empty() { next_row_id(&mut BTree::new(&mut *w, t.tree()))? } else { 0 };
    let mut row = vec![Value::Null; t.columns.len()];
    for exprs in &rows {
        for (c, e) in targets.iter().zip(exprs).chain(omitted.iter().map(|(c, e)| (c, e))) {
            row[*c] = eval(e, &[])?.into_owned();
        }
        check_row(&t, &checks, &row)?;
        let key = if t.primary_key.is_empty() {
            next_id += 1;
            (next_id - 1).to_be_bytes().to_vec()
        } else {
            checked_key(&t, &row)?
        };
        insert_row(w, &t, &key, &row)?;
        returning.add(&row)?;
    }
    returning.finish(w, &used, rows.len() as u64)
}

/// Ukryty numer dla nowego wiersza: o jeden większy od największego.
fn next_row_id(tree: &mut BTree<&mut WriteView>) -> Result<u64> {
    match tree.last_key()? {
        None => Ok(1),
        Some(k) => <[u8; 8]>::try_from(k.as_slice())
            .ok()
            .and_then(|b| u64::from_be_bytes(b).checked_add(1))
            .ok_or_else(|| Error::Corruption("invalid hidden row number".into())),
    }
}

/// Wszystkie pasujące wiersze naraz – dopiero potem zmieniamy drzewo. Inaczej UPDATE mógłby
/// trafić na wiersz, który sam przed chwilą przesunął, i zmienić go drugi raz.
fn matching(w: &mut WriteView, t: &Arc<Table>, filter: Option<&Bound>) -> Result<Vec<(Vec<u8>, Vec<Value>)>> {
    let (access, ..) = choose_access(t, filter)?;
    let mut scan = Scan::new(Source::Borrowed(w), t, access);
    let mut out = Vec::new();
    while let Some(m) = next_match(&mut scan, Some(t), filter)? {
        out.push(m);
    }
    Ok(out)
}

fn update(w: &mut WriteView, env: Env, u: &Update) -> Result<Outcome> {
    let t = env.table(w, &u.table.name)?;
    let sequences = Sequences::new(w, &env.shared.objects, env.private);
    let b = Binder {
        table: Some(&t),
        visible: visible(&u.table),
        ..Binder::plain(env.params, env.now, Some(&sequences))
    };
    let mut set: Vec<(usize, Bound)> = Vec::with_capacity(u.set.len());
    for (n, e) in &u.set {
        let c = target_column(&t, n)?;
        if set.iter().any(|s| s.0 == c) {
            return Err(sql_err_at("42601", format!("multiple assignments to same column \"{}\"", n.text), n.pos));
        }
        let e = match e {
            Some(_) if t.columns[c].identity == Some(Identity::Always) => {
                return Err(sql_err_at("428C9", format!("column \"{}\" can only be updated to DEFAULT", n.text), n.pos));
            }
            Some(e) => b.assign(e, &t.columns[c].name, t.columns[c].ty)?,
            None => default_expr(&b, &t, c)?,
        };
        set.push((c, e));
    }
    let filter = u.filter.as_ref().map(|f| b.boolean(f, "WHERE")).transpose()?;
    let mut returning = Returning::new(&b, &t, visible(&u.table), &u.returning)?;
    let used = sequences.into_used();
    let checks = bind_checks(&t, env)?;

    let rows = matching(w, &t, filter.as_ref())?;
    let count = rows.len() as u64;
    // Dwa etapy: najpierw znikają wszystkie stare klucze i wpisy indeksów, potem wchodzą nowe.
    // Dzięki temu `SET id = id + 1` nie zderza się samo ze sobą.
    let mut moved = Vec::new();
    let mut entries = Vec::new();
    for (key, old) in rows {
        let mut new = old.clone();
        for (c, e) in &set {
            new[*c] = eval(e, &old)?.into_owned();
        }
        check_row(&t, &checks, &new)?;
        returning.add(&new)?;
        let new_key = if t.primary_key.is_empty() { key.clone() } else { checked_key(&t, &new)? };
        if new_key != key {
            BTree::new(&mut *w, t.tree()).delete(&key)?;
            t.indexes.iter().try_for_each(|ix| remove_index_entry(w, ix, &key, &old))?;
            moved.push((new_key, new));
            continue;
        }
        BTree::new(&mut *w, t.tree()).insert(&key, &encode_row(&t, &new))?;
        let changed: Vec<usize> = (0..t.indexes.len())
            .filter(|&i| index_entry(&t.indexes[i], &old, &key) != index_entry(&t.indexes[i], &new, &key))
            .collect();
        if !changed.is_empty() {
            changed.iter().try_for_each(|&i| remove_index_entry(w, &t.indexes[i], &key, &old))?;
            entries.push((key, new, changed));
        }
    }
    for (key, row) in &moved {
        insert_row(w, &t, key, row)?;
    }
    for (key, row, changed) in &entries {
        changed.iter().try_for_each(|&i| add_index_entry(w, &t, &t.indexes[i], key, row))?;
    }
    returning.finish(w, &used, count)
}

fn delete(w: &mut WriteView, env: Env, table: &TableRef, filter: Option<&Expr>, returning: &[SelectItem]) -> Result<Outcome> {
    let t = env.table(w, &table.name)?;
    if filter.is_none() && returning.is_empty() {
        for ix in &t.indexes {
            BTree::new(&mut *w, Root::Fixed(ix.root)).clear()?;
        }
        return Ok(Outcome { count: BTree::new(w, t.tree()).clear()?, rows: None });
    }
    let sequences = Sequences::new(w, &env.shared.objects, env.private);
    let b = Binder {
        table: Some(&t),
        visible: visible(table),
        ..Binder::plain(env.params, env.now, Some(&sequences))
    };
    let filter = filter.map(|f| b.boolean(f, "WHERE")).transpose()?;
    let mut returning = Returning::new(&b, &t, visible(table), returning)?;
    let used = sequences.into_used();
    let rows = matching(w, &t, filter.as_ref())?;
    for (key, row) in &rows {
        returning.add(row)?;
        BTree::new(&mut *w, t.tree()).delete(key)?;
        t.indexes.iter().try_for_each(|ix| remove_index_entry(w, ix, key, row))?;
    }
    returning.finish(w, &used, rows.len() as u64)
}
