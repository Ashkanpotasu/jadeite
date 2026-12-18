//! Dostęp do wierszy tabeli: wybór klucza, zakresu lub indeksu na podstawie warunku
//! i [`Cursor`], który czyta wybrane wiersze.

use std::cell::RefCell;
use std::ops::Bound as Range;

use super::arrayfn::ArrayFn;
use super::ast::BinOp;
use super::catalog::{Index, KeyOpt, Part, Table};
use super::codec::{index_target, push_key, push_part};
use super::expr::{Bound, Subqueries, eval};
use super::gin::{self, Ops, Plan};
use super::hnsw;
use super::settings;
use super::zone;
use super::jsonfn::JsonOp;
use super::tsfn::TsFn;
use super::plan::SortKey;
use super::types::{DataType, Value, cast};
use crate::btree::{BTree, Root, Scan, prefix_end};
use crate::error::{Error, Result};
use crate::page::PageId;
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
    /// Wiersze wskazane przez indeks GIN (rosnąco po kluczu wiersza).
    Gin { index: usize, plan: Box<Plan> },
    /// Najbliżsi sąsiedzi `query` z indeksu HNSW, od najbliższego (wynik przybliżony, jak w pgvector).
    Hnsw { index: usize, query: Box<Value>, settings: settings::Hnsw },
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
        // real porównuje się z innymi liczbami jako double: granica zaokrąglona do real przesunęłaby zakres
        (DataType::Real, Value::Real(_)) => Some(v),
        (DataType::Real, _) => None,
        (DataType::Numeric(_), Value::Double(_) | Value::Real(_)) => None,
        (DataType::Numeric(_), _) => v.as_numeric().map(Value::Numeric),
        (t, Value::Double(_) | Value::Real(_) | Value::Numeric(_)) if t.is_int() => None,
        (DataType::Date, Value::Timestamp(_) | Value::Timestamptz(_)) => None,
        // chwile i czas na zegarze sesji biegną w innej kolejności przy zmianie czasu
        (DataType::Timestamp(_), Value::Timestamptz(_)) if !zone::is_utc() => None,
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
    /// Granice dla wyrażenia rozpoznawanego przez `is_col` (kolumna albo wyrażenie indeksu).
    /// `None` = warunek nigdy nie jest prawdą (porównanie z NULL).
    fn of(parts: &[&Bound], is_col: &dyn Fn(&Bound) -> bool, ty: DataType, cx: Subqueries) -> Result<Option<Limits>> {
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
        if !ix.is_btree() || !usable(ix, parts) {
            continue;
        }
        let mut prefixes = vec![Vec::new()];
        let mut fixed = 0;
        let mut limits = None;
        for (n, part) in ix.parts.iter().enumerate() {
            let ty = ix.part_type(table, n);
            let is_col = |e: &Bound| is_part(part, e);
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
                    match Limits::of(parts, &is_col, ty, cx)? {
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
                        push_part(&mut k, v, ix.opt(n));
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
        let exact = ix.unique && fixed == ix.parts.len();
        let range = |mut p: Vec<u8>| match &limits {
            _ if exact => Some((p, Range::Unbounded)),
            None => {
                let end = prefix_end(&p);
                Some((p, end))
            }
            Some(l) if ix.opt(fixed).desc => {
                // część DESC: znacznik wartości odwrócony, granice zamienione i odwrócone
                p.push(!1);
                let flipped = Limits { equal: l.equal.clone(), lower: l.upper.clone(), upper: l.lower.clone() };
                let push = |out: &mut Vec<u8>, v: &Value| {
                    let start = out.len();
                    push_key(out, v);
                    for b in &mut out[start..] {
                        *b = !*b;
                    }
                };
                flipped.range(&p, push)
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

/// Indeksy GIN pomocne dla warunku: `@@`, `@>`, `<@`, `?`, `?|`, `?&`, `&&`, `=` ze stałą po drugiej stronie.
/// Plany z kilku członów WHERE dla jednego indeksu łączy AND.
fn gin_candidates(table: &Table, parts: &[&Bound], cx: Subqueries) -> Result<Vec<Candidate>> {
    let mut out = Vec::new();
    for (index, ix) in table.indexes.iter().enumerate() {
        let Some(ops) = ix.gin else { continue };
        if !usable(ix, parts) {
            continue;
        }
        let mut plans = Vec::new();
        for p in parts {
            if let Some(plan) = gin_plan(ops, &ix.parts[0], p, cx)? {
                plans.push(plan);
            }
        }
        match gin::and(plans) {
            Plan::All => {}
            plan => out.push(Candidate { fixed: 0, access: Access::Gin { index, plan: Box::new(plan) } }),
        }
    }
    Ok(out)
}

/// Plan GIN dla jednego członu WHERE (`None` = człon nie dotyczy indeksu).
fn gin_plan(ops: Ops, part: &Part, p: &Bound, cx: Subqueries) -> Result<Option<Plan>> {
    let constant = |e: &Bound| -> Result<Option<Value>> {
        Ok(match e.is_const() {
            true => Some(eval(e, &[], cx)?.into_owned()),
            false => None,
        })
    };
    Ok(match p {
        Bound::Ts(c) if ops == Ops::TsVector && c.f == TsFn::Match && is_part(part, &c.args[0]) => match constant(&c.args[1])? {
            Some(Value::TsQuery(q)) => Some(gin::tsquery(&q)),
            _ => None,
        },
        Bound::Json(c) if matches!(ops, Ops::Jsonb | Ops::JsonbPath) => {
            let (doc, other) = match c.op {
                JsonOp::Contains | JsonOp::Exists | JsonOp::ExistsAny | JsonOp::ExistsAll => (c.args.first(), c.args.get(1)),
                JsonOp::ContainedBy => (c.args.get(1), c.args.first()),
                _ => return Ok(None),
            };
            if !doc.is_some_and(|d| is_part(part, d)) {
                return Ok(None);
            }
            let value = match other {
                Some(e) => constant(e)?,
                None => None,
            };
            match (c.op, value) {
                (JsonOp::Contains | JsonOp::ContainedBy, Some(Value::Jsonb(j))) => Some(gin::contains(ops, &j)),
                (JsonOp::Exists, Some(v)) => v.as_str().map(|k| gin::exists(ops, k)),
                (JsonOp::ExistsAny, Some(Value::Array(a))) => {
                    let keys: Vec<Option<String>> = a.elements().iter().map(|v| v.as_str().map(str::to_string)).collect();
                    Some(gin::exists_list(ops, &keys, false))
                }
                (JsonOp::ExistsAll, Some(Value::Array(a))) => {
                    let keys: Vec<Option<String>> = a.elements().iter().map(|v| v.as_str().map(str::to_string)).collect();
                    Some(gin::exists_list(ops, &keys, true))
                }
                (_, Some(Value::Null)) => Some(Plan::Empty),
                _ => None,
            }
        }
        Bound::Array(c) if ops == Ops::Array => match c.f {
            ArrayFn::Contains { flip } => {
                // `left @> right` (flip = false) albo `left <@ right` (flip = true)
                let (a, b) = (&c.args[0], &c.args[1]);
                if is_part(part, a) {
                    match constant(b)? {
                        Some(Value::Array(arr)) => Some(if flip { gin::array_contained_by(&arr) } else { gin::array_contains(&arr) }),
                        Some(Value::Null) => Some(Plan::Empty),
                        _ => None,
                    }
                } else if is_part(part, b) {
                    match constant(a)? {
                        Some(Value::Array(arr)) => Some(if flip { gin::array_contains(&arr) } else { gin::array_contained_by(&arr) }),
                        Some(Value::Null) => Some(Plan::Empty),
                        _ => None,
                    }
                } else {
                    None
                }
            }
            ArrayFn::Overlaps => {
                let other = if is_part(part, &c.args[0]) {
                    Some(&c.args[1])
                } else if is_part(part, &c.args[1]) {
                    Some(&c.args[0])
                } else {
                    None
                };
                match other {
                    Some(e) => match constant(e)? {
                        Some(Value::Array(arr)) => Some(gin::array_overlaps(&arr)),
                        Some(Value::Null) => Some(Plan::Empty),
                        _ => None,
                    },
                    None => None,
                }
            }
            _ => None,
        },
        Bound::Compare(BinOp::Eq, l, r) if ops == Ops::Array => {
            let other = if is_part(part, l) {
                Some(r.as_ref())
            } else if is_part(part, r) {
                Some(l.as_ref())
            } else {
                None
            };
            match other {
                Some(e) => match constant(e)? {
                    Some(Value::Array(arr)) => Some(gin::array_eq(&arr)),
                    Some(Value::Null) => Some(Plan::Empty),
                    _ => None,
                },
                None => None,
            }
        }
        _ => None,
    })
}

/// Czy wyrażenie z warunku to ta część klucza indeksu?
fn is_part(part: &Part, e: &Bound) -> bool {
    match part {
        Part::Column(c) => matches!(e, Bound::Column(x) if x == c),
        Part::Expr(x) => *e == x.bound && x.valid_here(),
    }
}

/// Czy wyrażenie odpowiada części klucza indeksu (dla dopasowania w `ON CONFLICT`).
pub(super) fn matches_part(part: &Part, e: &Bound) -> bool {
    is_part(part, e)
}

/// Czy warunek `filter` gwarantuje warunek indeksu (dla dopasowania w `ON CONFLICT (...) WHERE ...`).
pub(super) fn predicate_matches(ix: &Index, filter: Option<&Bound>) -> bool {
    let Some(_) = &ix.predicate else { return true };
    let Some(f) = filter else { return false };
    let mut parts = Vec::new();
    conjuncts(f, &mut parts);
    usable(ix, &parts)
}

/// Czy indeksu można użyć przy tym warunku: zwykły zawsze, częściowy – gdy warunek zapytania
/// gwarantuje warunek indeksu (wiersze spoza niego nie mają wpisów).
fn usable(ix: &Index, parts: &[&Bound]) -> bool {
    let Some(p) = &ix.predicate else { return true };
    if !p.valid_here() {
        return false;
    }
    let mut need = Vec::new();
    conjuncts(&p.bound, &mut need);
    need.iter().all(|n| parts.iter().any(|q| implies(q, n)))
}

/// Czy z prawdziwości `q` wynika prawdziwość `n` (proste przypadki, jak w PostgreSQL)?
fn implies(q: &Bound, n: &Bound) -> bool {
    if q == n {
        return true;
    }
    match (q, n) {
        // równość i różność w odwrotnej kolejności
        (Bound::Compare(a @ (BinOp::Eq | BinOp::Ne), l, r), Bound::Compare(b, nl, nr)) => a == b && l == nr && r == nl,
        // `x IS NOT NULL` wynika z każdego porównania x (porównanie z NULL nigdy nie jest prawdą)
        (_, Bound::IsNull { expr, not: true }) => match q {
            Bound::Compare(_, l, r) => l == expr || r == expr,
            Bound::In { expr: e, not: false, .. } | Bound::Between { expr: e, not: false, .. } | Bound::Like { expr: e, not: false, .. } => e == expr,
            Bound::IsBool { expr: e, not: false, .. } => e == expr,
            _ => false,
        },
        _ => false,
    }
}

/// Wybrany sposób odczytu tabeli.
pub struct Choice {
    pub access: Access,
    /// Ile początkowych kolumn klucza (głównego albo indeksu) ustala `=`.
    fixed: usize,
    /// Czytać od końca.
    pub reverse: bool,
    /// Wiersze wyjdą już w żądanej kolejności.
    pub sorted: bool,
}

/// Żądana kolejność wierszy i ile pierwszych z nich potrzeba (`None` = wszystkie).
#[derive(Clone, Copy, Default)]
pub struct Wanted<'a> {
    pub order: &'a [SortKey],
    pub rows: Option<f64>,
    /// Ustawienia sesji (`hnsw.ef_search`...).
    pub settings: settings::Hnsw,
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

/// Koszt posortowania jednego wiersza, w tej samej jednostce.
pub const SORT_COST: f64 = 3.0;

/// Najtańszy dostęp dla warunku. Liczby wierszy są szacowane na żywo z drzew ([`estimate`]),
/// więc zawsze odpowiadają bieżącym danym i wartościom parametrów.
pub fn choose_access(table: &Table, filter: Option<&Bound>, wanted: Wanted, cx: Subqueries, memo: &Estimates, source: &mut impl PageRead) -> Result<Choice> {
    let mut parts = Vec::new();
    if let Some(f) = filter {
        conjuncts(f, &mut parts);
    }
    let mut primary = choose_primary(table, &parts, cx)?;
    let direction = direction(table, &primary, wanted.order);
    primary.sorted = direction.is_some();
    primary.reverse = direction == Some(true);
    if !matches!(primary.access, Access::Range(..)) || table.indexes.is_empty() || (parts.is_empty() && primary.sorted) {
        return Ok(primary);
    }
    let hnsw = hnsw_choice(table, &parts, wanted, cx)?;
    let mut found = if parts.is_empty() { Vec::new() } else { candidates(table, &parts, true, cx)? };
    if !parts.is_empty() {
        found.extend(gin_candidates(table, &parts, cx)?);
    }
    if let Some(i) = found.iter().position(Candidate::exact) {
        return Ok(by_index(table, found.swap_remove(i), wanted.order));
    }
    if found.is_empty() && wanted.order.is_empty() {
        return Ok(primary);
    }
    // (wiersze do przeczytania, koszt jednego, sposób)
    let mut options = Vec::with_capacity(found.len() + 1);
    let mut used = Vec::new();
    for c in found {
        if let Access::Index { index, .. } = c.access {
            used.push(index);
        }
        options.push((estimate(table, &c.access, memo, source)?, LOOKUP_COST, by_index(table, c, wanted.order)));
    }
    // przy kilku wierszach nie ma czego porównywać: i tak czytamy całą stronę
    if let Some(i) = options.iter().position(|o| o.0 <= 1.0) {
        return Ok(options.swap_remove(i).2);
    }
    let all = estimate(table, &primary.access, memo, source)?;
    // ile wierszy spełni cały warunek: tyle, co najwęższy indeks, a bez niego zgadujemy
    let fewest = options.iter().map(|o| o.0).fold(f64::INFINITY, f64::min);
    let matching = if fewest < all { fewest } else { all * selectivity(filter) }.max(1.0);
    options.push((all, 1.0, primary));
    if !wanted.order.is_empty() {
        // indeks bez warunku, za to w dobrej kolejności
        let ordered = |i: &usize| table.indexes[*i].is_btree() && !used.contains(i) && usable(&table.indexes[*i], &parts);
        for index in (0..table.indexes.len()).filter(ordered) {
            let access = Access::Index { index, ranges: vec![(Vec::new(), Range::Unbounded)], exact: false };
            let c = by_index(table, Candidate { fixed: 0, access }, wanted.order);
            if c.sorted {
                options.push((estimate(table, &c.access, memo, source)?, LOOKUP_COST, c));
            }
        }
    }
    let cost = |(rows, each, c): &(f64, f64, Choice)| match (c.sorted || wanted.order.is_empty(), wanted.rows) {
        // zakładamy, że pasujące wiersze są rozłożone równo, więc LIMIT przerwie odczyt po tej części
        (true, Some(n)) => rows * each * (n / matching.min(rows.max(1.0))).min(1.0),
        (true, None) => rows * each,
        (false, _) => rows * each + matching * SORT_COST,
    };
    let best = options.iter().enumerate().min_by(|a, b| cost(a.1).total_cmp(&cost(b.1))).map_or(0, |b| b.0);
    if let Some((choice, c)) = hnsw
        && c < cost(&options[best])
    {
        return Ok(choice);
    }
    Ok(options.swap_remove(best).2)
}

/// `ORDER BY część <op> stała LIMIT n` przez indeks HNSW (jak w pgvector: tylko operator z indeksowaną częścią
/// po lewej, rosnąco) i koszt: `ef_search` wierszy przez indeks. Indeks pomija NULL-e i daje wynik przybliżony.
fn hnsw_choice(table: &Table, parts: &[&Bound], wanted: Wanted, cx: Subqueries) -> Result<Option<(Choice, f64)>> {
    let ([key], Some(_)) = (wanted.order, wanted.rows) else { return Ok(None) };
    let Bound::Vec(call) = &key.expr else { return Ok(None) };
    if key.desc || key.nulls_first || !call.op || call.args.len() != 2 || !call.args[1].is_const() {
        return Ok(None);
    }
    for (index, ix) in table.indexes.iter().enumerate() {
        let Some(spec) = ix.hnsw else { continue };
        if spec.ops.distance() != call.f || !is_part(&ix.parts[0], &call.args[0]) || !usable(ix, parts) {
            continue;
        }
        let query = eval(&call.args[1], &[], cx)?.into_owned();
        if hnsw::Search::new(spec.ops, &query, wanted.settings)?.is_none() {
            continue; // NULL, wektor zerowy przy cosinusie: zwykłe sortowanie
        }
        let cost = f64::from(wanted.settings.ef_search) * LOOKUP_COST;
        let access = Access::Hnsw { index, query: Box::new(query), settings: wanted.settings };
        return Ok(Some((Choice { access, fixed: 0, reverse: false, sorted: true }, cost)));
    }
    Ok(None)
}

fn by_index(table: &Table, c: Candidate, order: &[SortKey]) -> Choice {
    let mut choice = Choice { access: c.access, fixed: c.fixed, reverse: false, sorted: false };
    let direction = direction(table, &choice, order);
    choice.sorted = direction.is_some();
    choice.reverse = direction == Some(true);
    choice
}

/// Część wierszy, która przejdzie warunek (zgadywana).
pub fn selectivity(filter: Option<&Bound>) -> f64 {
    let mut parts = Vec::new();
    filter.iter().for_each(|f| conjuncts(f, &mut parts));
    parts.iter().map(|p| if matches!(p, Bound::Compare(BinOp::Eq, ..)) { 0.1 } else { 0.33 }).product()
}

/// Czy wiersze czytane tym sposobem są już posortowane tak, jak trzeba: `Some(false)` – tak,
/// `Some(true)` – tak, ale czytane od końca, `None` – nie. Części indeksu mają swój kierunek
/// i kolejność NULL-i; skan od końca odwraca jedno i drugie.
fn direction(t: &Table, c: &Choice, order: &[SortKey]) -> Option<bool> {
    if order.is_empty() {
        return None;
    }
    // wpis indeksu kończy się kluczem wiersza, więc przy równych wartościach decyduje klucz główny
    let (parts, opts, single) = match &c.access {
        Access::Index { index, ranges, .. } => {
            let ix = &t.indexes[*index];
            (&ix.parts[..], &ix.options[..], ranges.len() <= 1)
        }
        Access::Points(keys) => (&[][..], &[][..], keys.len() <= 1),
        Access::Gin { .. } | Access::Hnsw { .. } => (&[][..], &[][..], false),
        Access::Range(..) => (&[][..], &[][..], true),
    };
    let primary: Vec<Part> = t.primary_key.iter().map(|&c| Part::Column(c)).collect();
    let mut key: Vec<(&Part, KeyOpt)> = parts.iter().enumerate().map(|(i, p)| (p, opts.get(i).copied().unwrap_or(KeyOpt::ASC))).collect();
    key.extend(primary.iter().map(|p| (p, KeyOpt::ASC)));
    let fixed = if single { c.fixed } else { 0 };
    let mut at = fixed;
    let mut rev: Option<bool> = None;
    for o in order {
        if key[..fixed].iter().any(|(p, _)| is_part(p, &o.expr)) {
            continue; // w całym wyniku jedna wartość
        }
        if !t.primary_key.is_empty() && at == key.len() {
            break; // cały klucz główny: dalej nie ma już remisów
        }
        let (p, opt) = key.get(at)?;
        if !is_part(p, &o.expr) {
            return None;
        }
        let r = *rev.get_or_insert(o.desc != opt.desc);
        if o.desc != (opt.desc ^ r) {
            return None;
        }
        let not_null = matches!(o.expr, Bound::Column(column) if t.columns[column].not_null);
        if !not_null && o.nulls_first != (opt.nulls_first ^ r) {
            return None;
        }
        at += 1;
    }
    Some(rev.unwrap_or(false))
}

/// Szacunki z jednego zapytania. Wybór kolejności JOIN-ów i dostępu pyta kilka razy o te same zakresy, a każde pytanie
/// schodzi po drzewie. Po zmianie danych w trakcie instrukcji szacunek może być stary – wybiera tylko drogę, nie wynik.
#[derive(Default)]
pub struct Estimates(RefCell<Vec<Estimate>>);

struct Estimate {
    root: PageId,
    start: Vec<u8>,
    end: Option<Vec<u8>>,
    rows: f64,
}

impl Estimates {
    /// Podzapytanie liczone dla każdego wiersza ma za każdym razem inny zakres, więc pamiętamy tylko kilka pierwszych.
    const MAX: usize = 8;

    fn get(&self, root: Root, start: &[u8], end: Option<&[u8]>, source: &mut impl PageRead) -> Result<f64> {
        let mut tree = BTree::new(source, root);
        let id = tree.root();
        if let Some(e) = self.0.borrow().iter().find(|e| e.root == id && e.start == start && e.end.as_deref() == end) {
            return Ok(e.rows);
        }
        let rows = tree.estimate(start, end)?;
        let mut list = self.0.borrow_mut();
        if list.len() < Self::MAX {
            list.push(Estimate { root: id, start: start.to_vec(), end: end.map(<[u8]>::to_vec), rows });
        }
        Ok(rows)
    }
}

/// Szacowana liczba wierszy do przeczytania.
pub fn estimate(table: &Table, access: &Access, memo: &Estimates, source: &mut impl PageRead) -> Result<f64> {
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
            memo.get(table.tree(), start, end(to), source)
        }
        Access::Index { ranges, exact: true, .. } => Ok(ranges.len() as f64),
        Access::Gin { index, plan } => gin::estimate(plan, table.indexes[*index].root, source),
        Access::Hnsw { settings, .. } => Ok(f64::from(settings.ef_search)),
        Access::Index { index, ranges, .. } => {
            // długa lista IN: wystarczy próbka
            let step = ranges.len().div_ceil(8).max(1);
            let root = table.indexes[*index].root;
            let sample = ranges.iter().step_by(step);
            let rows = sample.map(|(from, to)| memo.get(Root::Fixed(root), from, end(to), source)).sum::<Result<f64>>()?;
            Ok(rows * step as f64)
        }
    }
}

/// Wybiera najwęższy zakres klucza głównego wynikający z warunków.
fn choose_primary(table: &Table, parts: &[&Bound], cx: Subqueries) -> Result<Choice> {
    let choice = primary_by_columns(table, parts, cx)?;
    if matches!(choice.access, Access::Points(_)) {
        return Ok(choice);
    }
    for p in parts {
        if let Bound::Or(list) = p
            && let Some(keys) = keys_of_any(table, list, cx)?
        {
            return Ok(Choice { access: Access::Points(keys), fixed: 0, reverse: false, sorted: false });
        }
    }
    Ok(choice)
}

/// Klucze wierszy dla `x OR y OR ...`, gdy każdy człon sam wyznacza cały klucz główny: `id = 1 OR id = 2`,
/// a przede wszystkim `(a, b) IN ((1, 2), (3, 4))`, które wiązanie zamienia właśnie na taki warunek.
fn keys_of_any(table: &Table, list: &[Bound], cx: Subqueries) -> Result<Option<Vec<Vec<u8>>>> {
    let mut keys = Vec::new();
    for e in list {
        let mut parts = Vec::new();
        conjuncts(e, &mut parts);
        match primary_by_columns(table, &parts, cx)?.access {
            Access::Points(found) => keys.extend(found),
            _ => return Ok(None),
        }
    }
    keys.sort_unstable();
    keys.dedup();
    Ok(Some(keys))
}

fn primary_by_columns(table: &Table, parts: &[&Bound], cx: Subqueries) -> Result<Choice> {
    let choice = |access, fixed| Ok(Choice { access, fixed, reverse: false, sorted: false });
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
        let Some(limits) = Limits::of(parts, &|e| matches!(e, Bound::Column(c) if *c == col), ty, cx)? else { return choice(Access::Points(Vec::new()), n) };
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

/// Krótki klucz wiersza trzymany na stosie (do 64 B: BIGINT, UUID, klucze złożone), żeby odczyt
/// przez indeks nie alokował bufora przy każdym trafieniu.
enum SmallKey {
    Inline([u8; 64], u8),
    Heap(Vec<u8>),
}

impl SmallKey {
    #[inline]
    fn from_slice(s: &[u8]) -> Self {
        if s.len() <= 64 {
            let mut buf = [0u8; 64];
            buf[..s.len()].copy_from_slice(s);
            SmallKey::Inline(buf, s.len() as u8)
        } else {
            SmallKey::Heap(s.to_vec())
        }
    }

    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            SmallKey::Inline(b, n) => &b[..*n as usize],
            SmallKey::Heap(v) => v,
        }
    }
}

/// Pozycja odczytu tabeli. Nie trzyma źródła stron – dostaje je przy każdym kroku, więc kilka
/// kursorów (JOIN, podzapytania) może na zmianę czytać z jednej transakcji.
pub enum Cursor {
    Points(std::vec::IntoIter<Vec<u8>>),
    Range(Box<Scan>),
    Index { index: usize, exact: bool, ranges: std::vec::IntoIter<(Vec<u8>, Range<Vec<u8>>)>, scan: Option<Box<Scan>>, reverse: bool },
    /// Klucze wierszy z indeksu GIN – zbierane przy pierwszym odczycie (`plan` znika), potem jak `Points`.
    Gin { index: usize, plan: Option<Box<Plan>>, keys: std::vec::IntoIter<Vec<u8>>, reverse: bool },
    /// Skan indeksu HNSW – zaczyna się przy pierwszym odczycie (`query` znika).
    Hnsw { index: usize, query: Option<(Box<Value>, settings::Hnsw)>, search: Option<Box<hnsw::Search>> },
}

fn scan(root: Root, start: Range<Vec<u8>>, end: Range<Vec<u8>>, reverse: bool) -> Box<Scan> {
    let s = Scan::new(root, start, end);
    Box::new(if reverse { s.reversed() } else { s })
}

impl Cursor {
    pub fn new(table: &Table, access: Access, reverse: bool) -> Cursor {
        match access {
            Access::Points(mut keys) => {
                if reverse {
                    keys.reverse();
                }
                Cursor::Points(keys.into_iter())
            }
            Access::Range(start, end) => Cursor::Range(scan(table.tree(), start, end, reverse)),
            Access::Index { index, mut ranges, exact } => {
                if reverse {
                    ranges.reverse();
                }
                Cursor::Index { index, exact, ranges: ranges.into_iter(), scan: None, reverse }
            }
            Access::Gin { index, plan } => Cursor::Gin { index, plan: Some(plan), keys: Vec::new().into_iter(), reverse },
            Access::Hnsw { index, query, settings } => Cursor::Hnsw { index, query: Some((query, settings)), search: None },
        }
    }

    /// Czy trafi najwyżej kilka wierszy, wskazanych całym kluczem?
    pub fn is_point(&self) -> bool {
        matches!(self, Cursor::Points(_) | Cursor::Index { exact: true, .. })
    }

    /// Czyta kolejny wpis tabeli i przekazuje `(klucz, wartość)` do `f`. Gdy wartość mieści się
    /// na stronie liścia (bez kompresji i łańcucha przepełnienia), `f` dostaje wycinki bez alokacji.
    pub fn next_with<R>(
        &mut self,
        table: &Table,
        source: &mut impl PageRead,
        f: impl FnOnce(&[u8], &[u8]) -> Result<R>,
    ) -> Result<Option<R>> {
        match self {
            Cursor::Points(keys) => {
                let mut f = Some(f);
                for k in keys.by_ref() {
                    if let Some(r) = BTree::new(&mut *source, table.tree())
                        .get_with(&k, |v| (f.take().expect("called once"))(&k, v))?
                    {
                        return Ok(Some(r));
                    }
                }
                Ok(None)
            }
            Cursor::Range(scan) => scan.next_entry(source, f).transpose(),
            Cursor::Hnsw { index, query, search } => {
                let ix = &table.indexes[*index];
                if let Some((q, settings)) = query.take() {
                    let spec = ix.hnsw.ok_or_else(|| Error::Corruption("not an hnsw index".into()))?;
                    *search = hnsw::Search::new(spec.ops, &q, settings)?.map(Box::new);
                }
                let Some(s) = search else { return Ok(None) };
                let Some(key) = s.next(ix, source)? else { return Ok(None) };
                BTree::new(&mut *source, table.tree())
                    .get_with(&key, |v| f(&key, v))?
                    .ok_or_else(|| Error::Corruption("index points to a missing row".into()))
                    .map(Some)
            }
            Cursor::Gin { index, plan, keys, reverse } => {
                if let Some(p) = plan.take() {
                    let mut found = gin::fetch(&p, table.indexes[*index].root, source)?;
                    if *reverse {
                        found.reverse();
                    }
                    *keys = found.into_iter();
                }
                let Some(key) = keys.next() else { return Ok(None) };
                BTree::new(&mut *source, table.tree())
                    .get_with(&key, |v| f(&key, v))?
                    .ok_or_else(|| Error::Corruption("index points to a missing row".into()))
                    .map(Some)
            }
            Cursor::Index { index, exact, ranges, scan: current, reverse } => {
                let ix = &table.indexes[*index];
                let key = loop {
                    if let Some(s) = current {
                        if let Some(target) = s
                            .next_entry(source, |k, v| Ok(SmallKey::from_slice(index_target(table, ix, k, v)?)))
                            .transpose()?
                        {
                            break target;
                        }
                        *current = None;
                    }
                    let Some((start, end)) = ranges.next() else { return Ok(None) };
                    if !*exact {
                        *current = Some(scan(Root::Fixed(ix.root), Range::Included(start), end, *reverse));
                    // cały klucz UNIQUE: najwyżej jeden wpis, więc zwykły odczyt zamiast iteratora
                    } else if let Some(target) = BTree::new(&mut *source, Root::Fixed(ix.root))
                        .get_with(&start, |v| Ok(SmallKey::from_slice(index_target(table, ix, &start, v)?)))?
                    {
                        break target;
                    }
                };
                let k = key.as_slice();
                BTree::new(&mut *source, table.tree())
                    .get_with(k, |v| f(k, v))?
                    .ok_or_else(|| Error::Corruption("index points to a missing row".into()))
                    .map(Some)
            }
        }
    }
}
