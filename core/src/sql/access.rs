//! Dostęp do wierszy tabeli: wybór klucza, zakresu lub indeksu na podstawie warunku
//! i [`Cursor`], który czyta wybrane wiersze.

use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::ops::Bound as Range;

use super::arrayfn::ArrayFn;
use super::ast::{BinOp, Strategy};
use super::catalog::{Index, KeyOpt, Part, Table};
use super::codec::{ALL_COLUMNS, Columns, VALUES, decode_columns, decode_row, index_target, push_key_collated, push_part};
use super::collation::Collation;
use super::extension::{hstore::Search as HstoreSearch, hstore_search, ltree::Search as LtreeSearch, ltree_search, trigram_search};
use super::expr::{Bound, LikeExpr, Subqueries, cmp_with, eval};
use super::gin::{self, Ops, Plan};
use super::gist::{self, Relation, Shape};
use super::func::Scalar;
use super::builtin;
use super::geofn::GeoFn;
use super::rangefn::RangeFn;
use super::spatial::{self, Nearest, Target, Window};
use super::hnsw;
use super::settings;
use super::zone;
use super::jsonfn::JsonOp;
use super::tsfn::TsFn;
use super::partition::{Bounds, Key, Leaves, Level, Limit, Scheme, Step, joined_key};
use super::plan::SortKey;
use super::run::compare_keys;
use super::types::{DataType, Value, cast};
use crate::btree::{BTree, Near, Root, Scan, prefix_end};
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
    /// Wiersze od najbliższego podanemu punktowi, z indeksu `gist` na figurach (wynik dokładny).
    Nearest { index: usize, target: Box<Target> },
    /// Tabela partycjonowana: numer partycji ([`Leaves::list`]), sposób jej odczytu i czy od końca. Z niepustym `order` wiersze partycji
    /// (każda jest już w tej kolejności) są łączone w jeden posortowany ciąg.
    Parts { list: Vec<(usize, Access, bool)>, order: Vec<SortKey> },
}

impl Access {
    /// Czy każdy wiersz kosztuje osobne szukanie przez indeks?
    pub fn by_index(&self) -> bool {
        match self {
            Access::Index { .. } | Access::Gin { .. } | Access::Hnsw { .. } | Access::Nearest { .. } => true,
            Access::Parts { list, .. } => list.iter().any(|p| p.1.by_index()),
            _ => false,
        }
    }
}

/// Partycje z danymi, w których mogą być wiersze spełniające warunki.
fn chosen_leaves(leaves: &Leaves, parts: &[&Bound], cx: Subqueries) -> Result<Vec<usize>> {
    fn walk(level: &Level, parts: &[&Bound], cx: Subqueries, out: &mut Vec<usize>) -> Result<()> {
        let kept = kept_children(&level.scheme, parts, cx)?;
        for (step, _) in level.steps.iter().zip(kept).filter(|(_, kept)| *kept) {
            match step {
                Step::Leaf(i) => out.push(*i),
                Step::Down(next) => walk(next, parts, cx, out)?,
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    let Some(top) = leaves.top() else { return Ok((0..leaves.list.len()).collect()) };
    walk(top, parts, cx, &mut out)?;
    // OR: partycja zostaje, gdy pasuje do którejś części; błąd stałej zgłosi dopiero wiersz, który do niej dojdzie
    for list in parts.iter().filter_map(|p| if let Bound::Or(list) = p { Some(list) } else { None }).filter(|l| l.len() <= MAX_ARMS) {
        if out.len() <= 1 {
            break;
        }
        let one = |arm: &Bound| {
            let mut parts = Vec::new();
            conjuncts(arm, &mut parts);
            chosen_leaves(leaves, &parts, cx)
        };
        if let Ok(arms) = list.iter().map(one).collect::<Result<Vec<_>>>() {
            out.retain(|i| arms.iter().any(|a| a.contains(i)));
        }
    }
    Ok(out)
}

/// Dłuższe warunki OR i tak zwykle czytają większość partycji.
const MAX_ARMS: usize = 32;

/// Które partycje jednego poziomu trzeba przeczytać. Wynik może być za szeroki, nigdy za wąski.
fn kept_children(s: &Scheme, parts: &[&Bound], cx: Subqueries) -> Result<Vec<bool>> {
    /// Tyle kombinacji wartości sprawdzamy po kolei; przy większej liczbie i tak czytamy większość partycji.
    const MAX_COMBINATIONS: usize = 256;
    let none = || Ok(vec![false; s.children.len()]);
    let mut kept = vec![true; s.children.len()];
    let mut exact = vec![Vec::new()];
    for (n, key) in s.keys.iter().enumerate() {
        if let Part::Expr(e) = &key.part
            && !e.valid_here()
        {
            exact.clear();
            continue;
        }
        let Some(limits) = Limits::of(parts, &|e| is_part(&key.part, e), key.ty, &key.coll, cx)? else { return none() };
        let equal = match &limits.equal {
            Some(v) => Some(vec![v.clone()]),
            None => listed(parts, key, cx)?,
        };
        if n == 0 && s.strategy != Strategy::Hash {
            for (k, c) in kept.iter_mut().zip(&s.children) {
                *k = limits.may_meet(&c.bounds, key, s.keys.len() == 1);
            }
        }
        match equal {
            Some(values) if exact.len() * values.len() <= MAX_COMBINATIONS => {
                exact = exact.iter().flat_map(|e| values.iter().map(|v| [&e[..], std::slice::from_ref(v)].concat())).collect();
            }
            _ => exact.clear(),
        }
    }
    // cały klucz podziału jest znany, więc wiadomo dokładnie, gdzie leży każda kombinacja; pusta lista zostaje przy `exact.clear()`
    if exact.first().is_some_and(|e| e.len() == s.keys.len()) {
        kept = vec![false; s.children.len()];
        for i in exact.iter().filter_map(|e| s.find(e)) {
            kept[i] = true;
        }
    }
    for p in parts {
        let Bound::Or(list) = p else { continue };
        let mut any = vec![false; s.children.len()];
        for e in list {
            let mut own = Vec::new();
            conjuncts(e, &mut own);
            any.iter_mut().zip(kept_children(s, &own, cx)?).for_each(|(a, k)| *a |= k);
        }
        kept.iter_mut().zip(any).for_each(|(k, a)| *k &= a);
    }
    Ok(kept)
}

/// Wartości z `klucz IN (stałe)`, bez NULL-i.
fn listed(parts: &[&Bound], key: &Key, cx: Subqueries) -> Result<Option<Vec<Value>>> {
    for p in parts {
        let Bound::In(i) = p else { continue };
        if i.not || !is_part(&key.part, &i.expr) || !fits(BinOp::Eq, &i.collation, &key.coll) {
            continue;
        }
        if let Some(mut values) = i.list.iter().map(|e| key_value(e, key.ty, cx)).collect::<Result<Option<Vec<_>>>>()? {
            values.retain(|v| !v.is_null());
            if !values.is_empty() {
                return Ok(Some(values));
            }
        }
    }
    Ok(None)
}

/// Odczyt tabeli partycjonowanej: każda partycja, która może mieć pasujące wiersze, ma własny sposób dostępu.
/// Warunki dla tabeli `i` z rodziny: `tableoid` to dla niej stała, a kolumna o tym numerze jest u dziecka jego własna. Zewnętrzne `None` =
/// żaden warunek o `tableoid` nie pyta, wewnętrzne = w tej tabeli nie ma pasujących wierszy.
fn for_member(leaves: &Leaves, i: usize, parts: &[&Bound], cx: Subqueries) -> Result<Option<Option<Bound>>> {
    let Some(kin) = leaves.family() else { return Ok(None) };
    let width = kin.own[0].columns.len();
    if !parts.iter().any(|p| p.any(&|e| matches!(e, Bound::Column(c) if *c >= width))) {
        return Ok(None);
    }
    let oid = kin.own[i].oid;
    let mut out = Vec::with_capacity(parts.len());
    for p in parts {
        let mut p = (*p).clone();
        p.map_columns(0, &mut |c| if c < width { Bound::Column(c) } else { Bound::Const(Value::Oid(oid)) });
        // błąd stałej zgłosi dopiero wiersz
        if p.is_const() && matches!(eval(&p, &[], cx).as_deref(), Ok(Value::Null | Value::Boolean(false))) {
            return Ok(Some(None));
        }
        out.push(p);
    }
    Ok(Some(Some(Bound::And(out))))
}

fn choose_parts(leaves: &Leaves, filter: Option<&Bound>, wanted: Wanted, cx: Subqueries, memo: &Estimates, source: &mut impl PageRead) -> Result<Choice> {
    let mut parts = Vec::new();
    filter.iter().for_each(|f| conjuncts(f, &mut parts));
    let mut chosen = Vec::new();
    for i in chosen_leaves(leaves, &parts, cx)? {
        match for_member(leaves, i, &parts, cx)? {
            None => chosen.push((i, None)),
            Some(Some(own)) => chosen.push((i, Some(own))),
            Some(None) => {}
        }
    }
    let mut choose = |wanted: Wanted| {
        let one = |(i, own): &(usize, Option<Bound>)| choose_plain(leaves.leaf(*i)?, own.as_ref().or(filter), wanted, cx, memo, source).map(|c| (*i, c));
        chosen.iter().map(one).collect::<Result<Vec<_>>>()
    };
    // wyrażenie z funkcją użytkownika wymaga bazy, a tej przy łączeniu wierszy nie ma
    let width = leaves.family().map_or(usize::MAX, |k| k.own[0].columns.len());
    let simple = !wanted.order.iter().any(|k| k.expr.has_subquery() || k.expr.any(&|e| matches!(e, Bound::Column(c) if *c >= width)));
    let wanted = if simple { wanted } else { Wanted { order: &[], ..wanted } };
    let mut list = choose(wanted)?;
    let sorted = !wanted.order.is_empty() && list.iter().all(|(_, c)| c.sorted);
    if !sorted && list.iter().any(|(_, c)| c.sorted) {
        list = choose(Wanted { order: &[], rows: None, ..wanted })?;
    }
    let order = if sorted && list.len() > 1 { wanted.order.to_vec() } else { Vec::new() };
    let list = list.into_iter().map(|(i, c)| (i, c.access, c.reverse)).collect();
    Ok(Choice { access: Access::Parts { list, order }, fixed: 0, reverse: false, sorted })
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
pub(super) fn key_value(e: &Bound, ty: DataType, cx: Subqueries) -> Result<Option<Value>> {
    let ty = ty.storage_type();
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
        (DataType::Timestamp(_) | DataType::Timestamptz(_) | DataType::TimeTz(_), _) => Some(cast(v, ty.general(), false)?),
        // godziny ze strefą układają się według UTC, a nie zegara
        (DataType::Time(_), Value::TimeTz(_)) => None,
        _ => Some(v),
    })
}

/// Czy warunek z sortowaniem `used` można sprawdzić na kluczach ułożonych według `key`? Kolejność zależy od sortowania,
/// ale równość w każdym deterministycznym znaczy to samo (te same bajty), więc tam mogą się różnić.
fn fits(op: BinOp, used: &Collation, key: &Collation) -> bool {
    used == key || (op == BinOp::Eq && used.is_deterministic() && key.is_deterministic())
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
    /// Czy wartość pierwszej części klucza podziału, która spełnia warunek, może leżeć w partycji o tych granicach? `single` = klucz ma jedną część.
    fn may_meet(&self, bounds: &Bounds, key: &Key, single: bool) -> bool {
        let cmp = |a: &Value, b: &Value| key.coll.compare_value(a, b);
        let equal = self.equal.as_ref().map(|v| (true, v));
        let lower = equal.or(self.lower.as_ref().map(|(i, v)| (*i, v)));
        let upper = equal.or(self.upper.as_ref().map(|(i, v)| (*i, v)));
        if lower.is_none() && upper.is_none() {
            return true;
        }
        match bounds {
            Bounds::List(values) => values.iter().filter(|v| !v.is_null()).any(|v| {
                lower.is_none_or(|(i, l)| cmp(v, l) == Ordering::Greater || i && cmp(v, l) == Ordering::Equal)
                    && upper.is_none_or(|(i, u)| cmp(v, u) == Ordering::Less || i && cmp(v, u) == Ordering::Equal)
            }),
            Bounds::Range(from, to) => {
                let starts = match (upper, from.first()) {
                    (Some((i, u)), Some(Limit::Value(f))) => cmp(f, u) == Ordering::Less || i && cmp(f, u) == Ordering::Equal,
                    (_, Some(Limit::Max)) => false,
                    _ => true,
                };
                let ends = match (lower, to.first()) {
                    // przy kilku częściach wartość równa górnej granicy może jeszcze należeć do partycji
                    (Some((i, l)), Some(Limit::Value(t))) => cmp(l, t) == Ordering::Less || i && !single && cmp(l, t) == Ordering::Equal,
                    (_, Some(Limit::Min)) => false,
                    _ => true,
                };
                starts && ends
            }
            Bounds::Default | Bounds::Hash { .. } => true,
        }
    }

    /// Granice dla wyrażenia rozpoznawanego przez `is_col` (kolumna albo wyrażenie indeksu).
    /// `None` = warunek nigdy nie jest prawdą (porównanie z NULL). `coll` = sortowanie, w którym leżą klucze.
    fn of(parts: &[&Bound], is_col: &dyn Fn(&Bound) -> bool, ty: DataType, coll: &Collation, cx: Subqueries) -> Result<Option<Limits>> {
        let mut out = Limits::default();
        for p in parts {
            if let Bound::Like(l) = p {
                if is_col(&l.expr) && coll.is_default() && out.starts_with(l, cx)? { return Ok(None) }
                continue;
            }
            let bounds = match p {
                Bound::Compare(op, c, l, r) if is_col(l) && fits(*op, c, coll) => [Some((*op, &**r)), None],
                Bound::Compare(op, c, l, r) if is_col(r) && fits(*op, c, coll) => {
                    [Some((flip(*op), &**l)), None]
                }
                Bound::Between(b) if !b.not && !b.symmetric && is_col(&b.expr) && b.collation == *coll => {
                    [Some((BinOp::Ge, &b.low)), Some((BinOp::Le, &b.high))]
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

    /// `kolumna LIKE 'abc%'` na kluczach ułożonych po bajtach: od `abc` do `abd`. `true` = wzorzec jest NULL-em, więc nic nie pasuje.
    fn starts_with(&mut self, l: &LikeExpr, cx: Subqueries) -> Result<bool> {
        let constant = l.pattern.is_const() && l.escape.as_ref().is_none_or(Bound::is_const);
        if l.not || l.ci || !l.collation.is_deterministic() || !constant || (self.lower.is_some() && self.upper.is_some()) {
            return Ok(false);
        }
        let pattern = eval(&l.pattern, &[], cx)?;
        if pattern.is_null() {
            return Ok(true);
        }
        let escape = match &l.escape {
            None => Some('\\'),
            Some(e) => match eval(e, &[], cx)?.as_str() {
                Some(e) => e.chars().next(),
                None => return Ok(true),
            },
        };
        let mut start = String::new();
        let mut chars = pattern.as_str().unwrap_or_default().chars();
        while let Some(c) = chars.next() {
            match c {
                c if Some(c) == escape => match chars.next() {
                    Some(c) => start.push(c),
                    None => break,
                },
                '%' | '_' => break,
                c => start.push(c),
            }
        }
        if start.is_empty() {
            return Ok(false);
        }
        // kolejność bajtów UTF-8 to kolejność numerów znaków, więc następny początek ma ostatni znak o jeden większy
        let mut next = start.clone();
        while let Some(last) = next.pop() {
            if let Some(c) = (last..=char::MAX).nth(1) {
                next.push(c);
                self.upper.get_or_insert((false, Value::Text(next)));
                break;
            }
        }
        self.lower.get_or_insert((true, Value::Text(start)));
        Ok(false)
    }

    /// Zakres kluczy `from..to` zawężony granicami. `with` daje klucz dla wartości. `None` = pusty.
    fn range(&self, from: Vec<u8>, to: Range<Vec<u8>>, with: impl Fn(&Value) -> Vec<u8>) -> Option<(Vec<u8>, Range<Vec<u8>>)> {
        let start = match &self.lower {
            None => from,
            Some((true, v)) => with(v),
            Some((false, v)) => match prefix_end(&with(v)) {
                Range::Excluded(next) => next,
                _ => return None, // większego klucza już nie ma
            },
        };
        let end = match &self.upper {
            None => to,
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
    candidates_of(table, &table.indexes, 0, parts, ranges, cx)
}

/// Jak [`candidates`], ale tylko dla `indexes`, czyli wycinka indeksów tabeli od numeru `first`.
fn candidates_of(table: &Table, indexes: &[Index], first: usize, parts: &[&Bound], ranges: bool, cx: Subqueries) -> Result<Vec<Candidate>> {
    let mut out = Vec::new();
    for (i, ix) in (first..).zip(indexes) {
        if !ix.is_btree() || !usable(ix, parts, cx) {
            continue;
        }
        let mut prefixes = vec![Vec::new()];
        let mut fixed = 0;
        let mut limits = None;
        for (n, part) in ix.parts.iter().enumerate() {
            let ty = ix.part_type(table, n);
            let coll = ix.part_collation(n);
            let is_col = |e: &Bound| is_part(part, e);
            let mut options: Option<Vec<Value>> = None;
            for p in parts {
                let list = match p {
                    Bound::Compare(BinOp::Eq, c, l, r) if is_col(l) && fits(BinOp::Eq, c, coll) => std::slice::from_ref(&**r),
                    Bound::Compare(BinOp::Eq, c, l, r) if is_col(r) && fits(BinOp::Eq, c, coll) => std::slice::from_ref(&**l),
                    Bound::In(i) if !i.not && is_col(&i.expr) && fixed == 0 && fits(BinOp::Eq, &i.collation, coll) => &i.list[..],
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
                    match Limits::of(parts, &is_col, ty, coll, cx)? {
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
                        push_part(&mut k, v, ix, n);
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
        let range = |p: Vec<u8>| match &limits {
            _ if exact => Some((p, Range::Unbounded)),
            None => {
                let end = prefix_end(&p);
                Some((p, end))
            }
            Some(l) => {
                let desc = ix.opt(fixed).desc;
                let and = |b: u8| [&p[..], &[b]].concat();
                // tylko wartości, bez wpisów NULL
                let (from, to) = if ix.compact {
                    (and(VALUES.0), Range::Excluded(and(VALUES.1)))
                } else {
                    let values = and(if desc { !1 } else { 1 });
                    let end = prefix_end(&values);
                    (values, end)
                };
                let with = |v: &Value| {
                    let mut k = p.clone();
                    push_part(&mut k, v, ix, fixed);
                    k
                };
                if desc {
                    // część DESC: bajty są odwrócone, więc granice zamieniają się miejscami
                    let flipped = Limits { equal: None, lower: l.upper.clone(), upper: l.lower.clone() };
                    return flipped.range(from, to, with);
                }
                l.range(from, to, with)
            }
        };
        let ranges = prefixes.into_iter().filter_map(range).collect();
        out.push(Candidate { fixed, access: Access::Index { index: i, ranges, exact } });
    }
    Ok(out)
}

/// Indeksy GIN pomocne dla warunku: `@@`, `@>`, `<@`, `?`, `?|`, `?&`, `&&`, a w częściach zwykłych typów porównania, `IN` i `LIKE 'abc%'`,
/// zawsze ze stałą po drugiej stronie. Plany z kilku członów WHERE dla jednego indeksu łączy AND.
fn gin_candidates(table: &Table, parts: &[&Bound], cx: Subqueries) -> Result<Vec<Candidate>> {
    let mut out = Vec::new();
    for (index, ix) in table.indexes.iter().enumerate() {
        if ix.gin.is_empty() || !usable(ix, parts, cx) {
            continue;
        }
        match gin_plans(table, ix, parts, cx)? {
            Plan::All => {}
            plan => out.push(Candidate { fixed: 0, access: Access::Gin { index, plan: Box::new(plan) } }),
        }
    }
    Ok(out)
}

/// Plan indeksu GIN dla członów połączonych przez AND. `OR` pomaga, gdy pomaga każda jego gałąź.
fn gin_plans(table: &Table, ix: &Index, parts: &[&Bound], cx: Subqueries) -> Result<Plan> {
    let mut plans = Vec::new();
    for (i, &ops) in ix.gin.iter().enumerate() {
        let part = &ix.parts[i];
        let mut found = Vec::new();
        if ops == Ops::Scalar {
            found.push(gin_scalar(table, ix, i, parts, cx)?);
        } else {
            for p in parts {
                found.extend(gin_plan(ops, part, p, cx)?);
            }
        }
        plans.extend(found.into_iter().map(|p| if ix.gin.len() > 1 { p.at_part(i) } else { p }));
    }
    for p in parts {
        let Bound::Or(list) = p else { continue };
        let mut branches = Vec::with_capacity(list.len());
        for branch in list {
            let mut inner = Vec::new();
            conjuncts(branch, &mut inner);
            branches.push(gin_plans(table, ix, &inner, cx)?);
            if branches.last() == Some(&Plan::All) {
                break;
            }
        }
        plans.push(gin::or(branches));
    }
    Ok(gin::and(plans))
}

/// Plan dla części zwykłego typu: równość albo `IN`, inaczej zakres.
fn gin_scalar(table: &Table, ix: &Index, i: usize, parts: &[&Bound], cx: Subqueries) -> Result<Plan> {
    let (part, ty, coll) = (&ix.parts[i], ix.part_type(table, i), ix.part_collation(i));
    let is_col = |e: &Bound| is_part(part, e);
    let Some(limits) = Limits::of(parts, &is_col, ty, coll, cx)? else { return Ok(Plan::Empty) };
    if let Some(v) = limits.equal {
        return Ok(gin::scalar_any(&[v], coll));
    }
    for p in parts {
        if let Bound::In(list) = p
            && !list.not
            && is_col(&list.expr)
            && fits(BinOp::Eq, &list.collation, coll)
            && let Some(values) = list.list.iter().map(|e| key_value(e, ty, cx)).collect::<Result<Option<Vec<_>>>>()?
        {
            return Ok(gin::scalar_any(&values, coll));
        }
    }
    let (from, to) = (limits.lower.map(|l| l.1), limits.upper.map(|l| l.1));
    if (from.is_none() && to.is_none()) || matches!(ty.storage_type(), DataType::Enum(_)) {
        return Ok(Plan::All);
    }
    Ok(gin::scalar_range(from.as_ref(), to.as_ref(), coll))
}

/// Początek wpisów indeksu `gist`: części równe, z których każda musi mieć `= stała`.
enum Fixed {
    /// Którejś części brakuje warunku, więc indeks nie pomoże.
    Unknown,
    /// Porównanie z NULL-em: nic nie pasuje.
    Never,
    Prefix(Vec<u8>),
}

fn gist_fixed(table: &Table, ix: &Index, parts: &[&Bound], cx: Subqueries) -> Result<Fixed> {
    let (mut prefix, mut never) = (Vec::new(), false);
    for i in ix.gist_equal(table) {
        let part = &ix.parts[i];
        let mut value = None;
        for p in parts {
            let Bound::Compare(BinOp::Eq, c, l, r) = p else { continue };
            let other = if is_part(part, l) { r } else if is_part(part, r) { l } else { continue };
            if fits(BinOp::Eq, c, ix.part_collation(i)) {
                value = key_value(other, ix.part_type(table, i), cx)?;
            }
            if value.is_some() {
                break;
            }
        }
        let Some(v) = value else { return Ok(Fixed::Unknown) };
        never |= v.is_null();
        push_part(&mut prefix, &v, ix, i);
    }
    Ok(if never { Fixed::Never } else { Fixed::Prefix(prefix) })
}

/// Indeksy zakresów i figur pomocne dla warunku: wszystkie części równe muszą mieć `= stała`, a część z zakresem albo figurą może mieć jeden
/// z jej operatorów ze stałą po drugiej stronie.
fn gist_candidates(table: &Table, parts: &[&Bound], cx: Subqueries) -> Result<Vec<Candidate>> {
    let mut out = Vec::new();
    for (index, ix) in table.indexes.iter().enumerate().filter(|(_, ix)| ix.gist) {
        if !usable(ix, parts, cx) || !ix.parts.iter().all(|p| never_null(table, p, parts, cx)) {
            continue;
        }
        let mut found = |plan| out.push(Candidate { fixed: 0, access: Access::Gin { index, plan: Box::new(plan) } });
        let prefix = match gist_fixed(table, ix, parts, cx)? {
            Fixed::Unknown => continue,
            Fixed::Never => {
                found(Plan::Empty);
                continue;
            }
            Fixed::Prefix(p) => p,
        };
        let Some(i) = ix.gist_range(table) else {
            if !prefix.is_empty() {
                found(Plan::Spans(gist::Query { prefix, shape: Shape::Equal }));
            }
            continue;
        };
        if spatial::is_spatial(ix.part_type(table, i)) {
            match gist_window(&ix.parts[i], ix.part_type(table, i), parts, cx)? {
                None => found(Plan::Empty),
                Some(w) if w == Window::ALL && prefix.is_empty() => {}
                Some(w) => found(Plan::Spans(window_query(ix, prefix, w))),
            }
            continue;
        }
        let plan = |(span, empty)| Plan::Spans(gist::Query { prefix: prefix.clone(), shape: Shape::Spans { span, empty } });
        let mut plans = Vec::new();
        for p in parts {
            let Some((relation, other)) = gist_relation(&ix.parts[i], p) else { continue };
            if !other.is_const() {
                continue;
            }
            match eval(other, &[], cx)?.into_owned() {
                Value::Null => plans.push(Plan::Empty),
                v => plans.extend(gist::search(relation, &v, ix.part_type(table, i)).map(plan)),
            }
        }
        if plans.is_empty() && !prefix.is_empty() {
            plans.push(plan((Some((None, None)), true)));
        }
        match gin::and(plans) {
            Plan::All => {}
            plan => found(plan),
        }
    }
    Ok(out)
}

fn window_query(ix: &Index, prefix: Vec<u8>, window: Window) -> gist::Query {
    gist::Query { prefix, shape: Shape::Window { window: Box::new(window), rects: ix.exclude.is_empty() } }
}

/// Gdzie mogą leżeć figury spełniające wszystkie warunki o tej części indeksu; `None` = nigdzie (porównanie z NULL-em).
fn gist_window(part: &Part, ty: DataType, parts: &[&Bound], cx: Subqueries) -> Result<Option<Window>> {
    let mut window = Window::ALL;
    for p in parts {
        let Bound::Call(c) = p else { continue };
        let (Scalar::Table(builtin::F::Geo(f)), [a, b]) = (&c.f, &c.args[..]) else { continue };
        let (flip, other) = if is_part(part, a) { (false, b) } else if is_part(part, b) { (true, a) } else { continue };
        if !other.is_const() {
            continue;
        }
        match eval(other, &[], cx)?.into_owned() {
            Value::Null => return Ok(None),
            v => window = spatial::window(*f, flip, &v, ty).map_or(window, |w| window.and(&w)),
        }
    }
    Ok(Some(window))
}

/// `ORDER BY część <-> punkt LIMIT n` przez indeks `gist` na figurach. Warunki o tej samej figurze zawężają szukanie, a pozostałe sprawdza wiersz.
fn nearest(table: &Table, parts: &[&Bound], wanted: Wanted, cx: Subqueries) -> Result<Option<Choice>> {
    let ([key], Some(_)) = (wanted.order, wanted.rows) else { return Ok(None) };
    let Bound::Call(call) = &key.expr else { return Ok(None) };
    let (Scalar::Table(builtin::F::Geo(GeoFn::Distance)), [a, b]) = (&call.f, &call.args[..]) else { return Ok(None) };
    // odległość liczy tu sam odczyt, bez dostępu do funkcji użytkownika
    if key.desc || key.nulls_first || key.expr.has_subquery() {
        return Ok(None);
    }
    for (index, ix) in table.indexes.iter().enumerate().filter(|(_, ix)| ix.gist) {
        let Some(i) = ix.gist_range(table).filter(|&i| spatial::is_spatial(ix.part_type(table, i))) else { continue };
        let other = if is_part(&ix.parts[i], a) { 1 } else if is_part(&ix.parts[i], b) { 0 } else { continue };
        // pozostałe części mają `= stała`, więc wiersz z NULL-em w nich i tak nie pasuje
        let complete = (0..ix.parts.len()).all(|n| n == i || never_null(table, &ix.parts[n], parts, cx));
        if !call.args[other].is_const() || !complete || !usable(ix, parts, cx) {
            continue;
        }
        let Fixed::Prefix(prefix) = gist_fixed(table, ix, parts, cx)? else { continue };
        let ty = ix.part_type(table, i);
        let Some(window) = gist_window(&ix.parts[i], ty, parts, cx)? else { continue };
        let nullable = !never_null(table, &ix.parts[i], parts, cx);
        // odczyt nie zna parametrów zapytania, więc dostaje odległość z gotowym punktem
        let point = eval(&call.args[other], &[], cx)?.into_owned();
        let mut distance = call.clone();
        distance.args[other] = Bound::Const(point.clone());
        let Some(target) = Target::new(prefix, window, &point, Bound::Call(distance), nullable, ty) else { continue };
        let access = Access::Nearest { index, target: Box::new(target) };
        return Ok(Some(Choice { access, fixed: 0, reverse: false, sorted: true }));
    }
    Ok(None)
}

/// Czy szukany wiersz na pewno ma wartość w tej części? Wiersz z NULL-em nie ma wpisu w indeksie `gist`.
fn never_null(table: &Table, part: &Part, parts: &[&Bound], cx: Subqueries) -> bool {
    if matches!(part, Part::Column(c) if table.columns[*c].not_null) {
        return true;
    }
    parts.iter().any(|p| match p {
        // porównanie z NULL-em i ścisła funkcja od NULL-a nigdy nie są prawdą
        Bound::Compare(_, _, a, b) => is_part(part, a) || is_part(part, b),
        Bound::Call(c) if matches!(c.f, Scalar::Range(_) | Scalar::Table(builtin::F::Geo(_))) => c.args.iter().any(|a| is_part(part, a)),
        Bound::IsNull { expr, not: true } => is_part(part, expr),
        _ => match part {
            Part::Column(c) => implies(p, &Bound::IsNull { expr: Box::new(Bound::Column(*c)), not: true }, cx),
            Part::Expr(_) => false,
        },
    })
}

/// Co człon WHERE mówi o części z zakresem i z czym ją porównuje.
fn gist_relation<'b>(part: &Part, p: &'b Bound) -> Option<(Relation, &'b Bound)> {
    let (left, right, a, b) = match p {
        Bound::Compare(BinOp::Eq, _, a, b) => (Relation::Within, Relation::Within, &**a, &**b),
        Bound::Call(c) => {
            let (Scalar::Range(f), [a, b]) = (&c.f, &c.args[..]) else { return None };
            // co wiadomo, gdy część indeksu stoi po lewej i po prawej
            let (left, right) = match f {
                RangeFn::Overlaps | RangeFn::Adjacent => (Relation::Touches, Relation::Touches),
                RangeFn::Contains => (Relation::Contains, Relation::Within),
                RangeFn::ContainsValue if is_part(part, a) => (Relation::Touches, Relation::Touches),
                RangeFn::Before => (Relation::StartsBy, Relation::ReachesEnd),
                RangeFn::NotRight => (Relation::StartsByEnd, Relation::ReachesEnd),
                RangeFn::NotLeft => (Relation::ReachesStart, Relation::StartsBy),
                _ => return None,
            };
            (left, right, a, b)
        }
        _ => return None,
    };
    match () {
        _ if is_part(part, a) => Some((left, b)),
        _ if is_part(part, b) => Some((right, a)),
        _ => None,
    }
}

/// Plan indeksu trójek (`gin_trgm_ops`) dla jednego członu WHERE. Trójki nie znają wielkości liter, więc sortowanie przeszkadza tylko wtedy, gdy uznaje za
/// równe teksty różniące się czymś więcej.
fn trigram_plan(part: &Part, p: &Bound, cx: Subqueries) -> Result<Option<Plan>> {
    let constant = |e: &Bound| -> Result<Option<Value>> { if e.is_const() { Ok(Some(eval(e, &[], cx)?.into_owned())) } else { Ok(None) } };
    let known = |c: &Collation| c.is_deterministic() || c.is_fold();
    // `None` = nie stała, NULL nigdy nie daje prawdy
    let search = |e: &Bound, plan: &dyn Fn(&str) -> Plan| Ok(constant(e)?.map(|v| v.as_str().map_or(Plan::Empty, plan)));
    // `citext` uznaje `İ` za równe `i` z kropką jako osobnym znakiem, a trójki nie
    let equal = |t: &str, c: &Collation| if c.is_fold() && t.contains(['\u{130}', '\u{307}']) { Plan::All } else { gin::trigram_eq(t) };
    match p {
        Bound::Compare(BinOp::Eq, c, l, r) if known(c) && is_part(part, l) => search(r, &|t| equal(t, c)),
        Bound::Compare(BinOp::Eq, c, l, r) if known(c) && is_part(part, r) => search(l, &|t| equal(t, c)),
        Bound::Like(l) if !l.not && known(&l.collation) && is_part(part, &l.expr) => {
            let escape = match &l.escape {
                None => Some('\\'),
                Some(e) => match constant(e)? {
                    None => return Ok(None),
                    Some(v) => match v.as_str() {
                        None => return Ok(Some(Plan::Empty)),
                        Some(e) => {
                            if e.chars().count() > 1 {
                                return Ok(None);
                            }
                            e.chars().next()
                        }
                    },
                },
            };
            search(&l.pattern, &|t| gin::trigram_like(t, escape))
        }
        Bound::Call(c) => match (c.f, &c.args[..]) {
            (Scalar::Regex { ic, neg: false }, [e, pattern]) if is_part(part, e) => search(pattern, &|t| gin::trigram_regex(t, ic).unwrap_or(Plan::All)),
            (Scalar::Native { def, .. }, [a, b]) => {
                let Some((places, limit)) = trigram_search(def) else { return Ok(None) };
                let args = [a, b];
                match places.iter().find(|p| is_part(part, args[p.0])) {
                    Some(p) => search(args[p.1], &|t| gin::trigram_similar(t, limit)),
                    None => Ok(None),
                }
            }
            _ => Ok(None),
        },
        _ => Ok(None),
    }
}

/// Plan indeksu `gin_hstore_ops` dla jednego członu WHERE.
fn hstore_plan(part: &Part, p: &Bound, cx: Subqueries) -> Result<Option<Plan>> {
    let constant = |e: &Bound| -> Result<Option<Value>> {
        if e.is_const() { Ok(Some(eval(e, &[], cx)?.into_owned())) } else { Ok(None) }
    };
    let contains = |e: &Bound| -> Result<Option<Plan>> {
        Ok(match constant(e)? {
            Some(Value::Hstore(h)) => Some(gin::hstore_contains(&h)),
            Some(Value::Null) => Some(Plan::Empty),
            _ => None,
        })
    };
    match p {
        Bound::Compare(BinOp::Eq, _, l, r) if is_part(part, l) => contains(r),
        Bound::Compare(BinOp::Eq, _, l, r) if is_part(part, r) => contains(l),
        Bound::Call(c) => match (c.f, &c.args[..]) {
            (Scalar::Native { def, .. }, [a, b]) => match hstore_search(def) {
                Some(HstoreSearch::Exist) if is_part(part, a) => Ok(constant(b)?.map(|v| v.as_str().map_or(Plan::Empty, gin::hstore_key))),
                Some(HstoreSearch::ExistsAny) if is_part(part, a) => Ok(match constant(b)? {
                    Some(Value::Array(arr)) => Some(gin::hstore_exists_any(&arr)),
                    Some(Value::Null) => Some(Plan::Empty),
                    _ => None,
                }),
                Some(HstoreSearch::ExistsAll) if is_part(part, a) => Ok(match constant(b)? {
                    Some(Value::Array(arr)) => Some(gin::hstore_exists_all(&arr)),
                    Some(Value::Null) => Some(Plan::Empty),
                    _ => None,
                }),
                Some(HstoreSearch::Contains) if is_part(part, a) => contains(b),
                Some(HstoreSearch::Contained) if is_part(part, b) => contains(a),
                _ => Ok(None),
            },
            _ => Ok(None),
        },
        _ => Ok(None),
    }
}

/// Plan indeksu `gist_ltree_ops` / `gist__ltree_ops` (zbudowanych jako GIN) dla jednego członu WHERE.
fn ltree_plan(ops: Ops, part: &Part, p: &Bound, cx: Subqueries) -> Result<Option<Plan>> {
    let constant = |e: &Bound| -> Result<Option<Value>> {
        if e.is_const() { Ok(Some(eval(e, &[], cx)?.into_owned())) } else { Ok(None) }
    };
    let on_path = |e: &Bound, f: fn(&super::ltree::Ltree) -> Plan| -> Result<Option<Plan>> {
        Ok(match constant(e)? {
            Some(Value::Ltree(l)) => Some(f(&l)),
            Some(Value::Null) => Some(Plan::Empty),
            _ => None,
        })
    };
    let on_lquery = |e: &Bound| -> Result<Option<Plan>> {
        Ok(match constant(e)? {
            Some(Value::Lquery(q)) => gin::ltree_lquery(&q),
            Some(Value::Null) => Some(Plan::Empty),
            _ => None,
        })
    };
    let on_lquery_any = |e: &Bound| -> Result<Option<Plan>> {
        Ok(match constant(e)? {
            Some(Value::Array(arr)) => gin::ltree_lquery_any(&arr),
            Some(Value::Null) => Some(Plan::Empty),
            _ => None,
        })
    };
    let on_ltxtquery = |e: &Bound| -> Result<Option<Plan>> {
        Ok(match constant(e)? {
            Some(Value::Ltxtquery(q)) => gin::ltree_ltxtquery(&q),
            Some(Value::Null) => Some(Plan::Empty),
            _ => None,
        })
    };
    match p {
        Bound::Compare(BinOp::Eq, _, l, r) if ops == Ops::Ltree && is_part(part, l) => on_path(r, gin::ltree_self),
        Bound::Compare(BinOp::Eq, _, l, r) if ops == Ops::Ltree && is_part(part, r) => on_path(l, gin::ltree_self),
        Bound::Call(c) => match (c.f, &c.args[..]) {
            (Scalar::Native { def, .. }, [a, b]) => match ltree_search(def) {
                Some(LtreeSearch::Ancestor) if is_part(part, a) => on_path(b, gin::ltree_ancestor_of),
                Some(LtreeSearch::Ancestor) if ops == Ops::Ltree && is_part(part, b) => on_path(a, gin::ltree_descendant_of),
                Some(LtreeSearch::Descendant) if is_part(part, a) => on_path(b, gin::ltree_descendant_of),
                Some(LtreeSearch::Descendant) if ops == Ops::Ltree && is_part(part, b) => on_path(a, gin::ltree_ancestor_of),
                Some(LtreeSearch::RevAncestor) if is_part(part, b) => on_path(a, gin::ltree_ancestor_of),
                Some(LtreeSearch::RevDescendant) if is_part(part, b) => on_path(a, gin::ltree_descendant_of),
                Some(LtreeSearch::Lquery) if is_part(part, a) => on_lquery(b),
                Some(LtreeSearch::RevLquery) if is_part(part, b) => on_lquery(a),
                Some(LtreeSearch::LqueryAny) if is_part(part, a) => on_lquery_any(b),
                Some(LtreeSearch::RevLqueryAny) if is_part(part, b) => on_lquery_any(a),
                Some(LtreeSearch::Ltxtquery) if is_part(part, a) => on_ltxtquery(b),
                Some(LtreeSearch::RevLtxtquery) if is_part(part, b) => on_ltxtquery(a),
                _ => Ok(None),
            },
            _ => Ok(None),
        },
        _ => Ok(None),
    }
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
        p if ops == Ops::Trigram => trigram_plan(part, p, cx)?,
        p if ops == Ops::Hstore => hstore_plan(part, p, cx)?,
        p if matches!(ops, Ops::Ltree | Ops::LtreeArray) => ltree_plan(ops, part, p, cx)?,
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
        // termy to skróty bajtów elementów, więc sortowanie, w którym różne bajty bywają równe, nie może użyć indeksu
        Bound::Array(c) if ops == Ops::Array && (c.collation.is_deterministic() || c.collation.is_fold()) => match c.f {
            ArrayFn::Contains { flip } => {
                // `left @> right` (flip = false) albo `left <@ right` (flip = true)
                let (a, b) = (&c.args[0], &c.args[1]);
                if is_part(part, a) {
                    match constant(b)? {
                        Some(Value::Array(arr)) => Some(if flip { gin::array_contained_by(&arr, &c.collation) } else { gin::array_contains(&arr, &c.collation) }),
                        Some(Value::Null) => Some(Plan::Empty),
                        _ => None,
                    }
                } else if is_part(part, b) {
                    match constant(a)? {
                        Some(Value::Array(arr)) => Some(if flip { gin::array_contains(&arr, &c.collation) } else { gin::array_contained_by(&arr, &c.collation) }),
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
                        Some(Value::Array(arr)) => Some(gin::array_overlaps(&arr, &c.collation)),
                        Some(Value::Null) => Some(Plan::Empty),
                        _ => None,
                    },
                    None => None,
                }
            }
            _ => None,
        },
        Bound::Compare(BinOp::Eq, c, l, r) if ops == Ops::Array && (c.is_deterministic() || c.is_fold()) => {
            let other = if is_part(part, l) {
                Some(r.as_ref())
            } else if is_part(part, r) {
                Some(l.as_ref())
            } else {
                None
            };
            match other {
                Some(e) => match constant(e)? {
                    Some(Value::Array(arr)) => Some(gin::array_eq(&arr, c)),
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
    usable(ix, &parts, None)
}

/// Czy indeksu można użyć przy tym warunku: zwykły zawsze, częściowy – gdy warunek zapytania
/// gwarantuje warunek indeksu (wiersze spoza niego nie mają wpisów).
fn usable(ix: &Index, parts: &[&Bound], cx: Subqueries) -> bool {
    let Some(p) = &ix.predicate else { return true };
    p.valid_here() && implied(parts, &p.bound, cx)
}

/// Czy z członów `parts`, połączonych przez AND, wynika prawdziwość `n`? `false` znaczy też „nie wiadomo”.
fn implied(parts: &[&Bound], n: &Bound, cx: Subqueries) -> bool {
    if parts.iter().any(|q| implies(q, n, cx)) {
        return true;
    }
    match n {
        Bound::And(list) => list.iter().all(|n| implied(parts, n, cx)),
        Bound::Or(list) => list.iter().any(|n| implied(parts, n, cx)),
        // każda granica może wynikać z innego członu
        Bound::Between(b) if !b.not && !b.symmetric => {
            let bound = |op, v: &Bound| Bound::Compare(op, b.collation.clone(), Box::new(b.expr.clone()), Box::new(v.clone()));
            implied(parts, &bound(BinOp::Ge, &b.low), cx) && implied(parts, &bound(BinOp::Le, &b.high), cx)
        }
        _ => false,
    }
}

/// Czy z prawdziwości samego `q` wynika prawdziwość `n` (przypadki, które zna też PostgreSQL)?
fn implies(q: &Bound, n: &Bound, cx: Subqueries) -> bool {
    if q == n {
        return true;
    }
    if let Bound::Or(list) = q {
        return list.iter().all(|q| {
            let mut parts = Vec::new();
            conjuncts(q, &mut parts);
            implied(&parts, n, cx)
        });
    }
    match (q, n) {
        // równość i różność w odwrotnej kolejności
        (Bound::Compare(a @ (BinOp::Eq | BinOp::Ne), c, l, r), Bound::Compare(b, nc, nl, nr)) if a == b && c == nc && l == nr && r == nl => true,
        // `x IS NOT NULL` wynika z każdego porównania x (porównanie z NULL nigdy nie jest prawdą)
        (_, Bound::IsNull { expr, not: true }) => match q {
            Bound::Compare(_, _, l, r) => l == expr || r == expr,
            Bound::In(i) => !i.not && i.expr == **expr,
            Bound::Between(b) => !b.not && b.expr == **expr,
            Bound::Like(l) => !l.not && l.expr == **expr,
            Bound::IsBool { expr: e, not: false, .. } => e == expr,
            _ => false,
        },
        (_, Bound::Compare(op, coll, l, r)) => {
            let (expr, op, limit) = match (constant(r, cx), constant(l, cx)) {
                (Some(v), _) => (l, *op, v),
                (None, Some(v)) => (r, flip(*op), v),
                _ => return false,
            };
            forces(q, expr, coll, cx, &|known, v| follows(known, v, op, &limit, coll))
        }
        (_, Bound::In(i)) => {
            let Some(list) = i.list.iter().map(|e| constant(e, cx)).collect::<Option<Vec<_>>>() else { return false };
            forces(q, &i.expr, &i.collation, cx, &|known, v| match i.not {
                false => known == BinOp::Eq && list.iter().any(|x| follows(known, v, BinOp::Eq, x, &i.collation)),
                true => list.iter().all(|x| follows(known, v, BinOp::Ne, x, &i.collation)),
            })
        }
        _ => false,
    }
}

/// Czy `q` ogranicza wyrażenie `expr` tak, że każde z jego ograniczeń „`expr` op wartość” wystarcza (`enough`)?
fn forces(q: &Bound, expr: &Bound, coll: &Collation, cx: Subqueries, enough: &dyn Fn(BinOp, &Value) -> bool) -> bool {
    let holds = |op, e: &Bound| constant(e, cx).is_some_and(|v| enough(op, &v));
    match q {
        Bound::Compare(op, c, l, r) if c == coll => (**l == *expr && holds(*op, r)) || (**r == *expr && holds(flip(*op), l)),
        Bound::Between(b) if !b.not && !b.symmetric && b.collation == *coll && b.expr == *expr => holds(BinOp::Ge, &b.low) || holds(BinOp::Le, &b.high),
        Bound::In(i) if !i.not && i.collation == *coll && i.expr == *expr => i.list.iter().all(|e| holds(BinOp::Eq, e)),
        _ => false,
    }
}

/// Czy z „x `known` v” wynika „x `op` limit”?
fn follows(known: BinOp, v: &Value, op: BinOp, limit: &Value, coll: &Collation) -> bool {
    let Some(order) = certain_order(v, limit, coll) else { return false };
    match (known, op) {
        (BinOp::Eq, BinOp::Eq) | (BinOp::Ne, BinOp::Ne) => order.is_eq(),
        (BinOp::Eq, BinOp::Ne) => order.is_ne(),
        (BinOp::Eq | BinOp::Ge, BinOp::Gt) | (BinOp::Ge, BinOp::Ne) => order.is_gt(),
        (BinOp::Eq | BinOp::Ge | BinOp::Gt, BinOp::Ge) | (BinOp::Gt, BinOp::Gt | BinOp::Ne) => order.is_ge(),
        (BinOp::Eq | BinOp::Le, BinOp::Lt) | (BinOp::Le, BinOp::Ne) => order.is_lt(),
        (BinOp::Eq | BinOp::Le | BinOp::Lt, BinOp::Le) | (BinOp::Lt, BinOp::Lt | BinOp::Ne) => order.is_le(),
        _ => false,
    }
}

/// Kolejność dwóch stałych, z którymi porównywane jest to samo wyrażenie. `None`, gdy wyrażenie mogłoby je widzieć inaczej: każde
/// porównanie sprowadza obie strony do wspólnego typu, więc `double` nie odróżnia np. 2^53 od 2^53 + 1.
fn certain_order(a: &Value, b: &Value, coll: &Collation) -> Option<Ordering> {
    let order = cmp_with(coll, a, b)?;
    let exact = |v: &Value| matches!(v, Value::Numeric(_)) || v.as_i64().is_some();
    if exact(a) && exact(b) {
        let double = |v: &Value| match cast(v.clone(), DataType::Double, false) {
            Ok(Value::Double(d)) => Some(d),
            _ => None,
        };
        return (double(a)?.partial_cmp(&double(b)?) == Some(order)).then_some(order);
    }
    (a.data_type()?.general() == b.data_type()?.general()).then_some(order)
}

/// Wartość stałej; `None` dla NULL-a, wyrażenia z kolumną i parametru, którego wartości jeszcze nie ma.
fn constant(e: &Bound, cx: Subqueries) -> Option<Value> {
    if !e.is_const() || cx.is_none() && e.any(&|e| matches!(e, Bound::Param(_))) {
        return None;
    }
    // błąd (np. dzielenie przez zero) zgłosi samo zapytanie
    eval(e, &[], cx).ok().map(Cow::into_owned).filter(|v| !v.is_null())
}

/// Operator po zamianie stron.
fn flip(op: BinOp) -> BinOp {
    match op {
        BinOp::Lt => BinOp::Gt,
        BinOp::Le => BinOp::Ge,
        BinOp::Gt => BinOp::Lt,
        BinOp::Ge => BinOp::Le,
        op => op,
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
    equality_of(table, &parts, cx)
}

fn equality_of(table: &Table, parts: &[&Bound], cx: Subqueries) -> Result<Option<Access>> {
    if table.has_leaves() {
        let leaves = table.loaded_leaves()?;
        let mut list = Vec::new();
        for i in chosen_leaves(leaves, parts, cx)? {
            let found = match for_member(leaves, i, parts, cx)? {
                None => equality_of(leaves.leaf(i)?, parts, cx)?,
                Some(Some(own)) => equality_access(leaves.leaf(i)?, &own, cx)?,
                Some(None) => continue,
            };
            let Some(a) = found else { return Ok(None) };
            list.push((i, a, false));
        }
        return Ok(Some(Access::Parts { list, order: Vec::new() }));
    }
    let primary = choose_primary(table, parts, cx)?;
    if !primary.is_scan() {
        return Ok(Some(primary.access));
    }
    let best = candidates(table, parts, false, cx)?.into_iter().rev().max_by_key(|c| c.fixed * 2 + usize::from(c.exact()));
    Ok(best.map(|c| c.access))
}

/// Którędy szukać wierszy po równości: klucz główny (`Some(None)`) albo indeks o podanym numerze. `parts` to warunki
/// dla jednej, przykładowej wartości; wygrywa droga z najmniejszą liczbą wierszy. `None` = zostaje cała tabela.
pub fn best_lookup(table: &Table, parts: &[&Bound], cx: Subqueries, memo: &Estimates, source: &mut impl PageRead) -> Result<Option<Option<usize>>> {
    if table.has_leaves() {
        return Ok(equality_of(table, parts, cx)?.map(|_| None));
    }
    let mut best = None;
    for via in std::iter::once(None).chain((0..table.indexes.len()).map(Some)) {
        let Some(access) = lookup(table, parts, via, cx)? else { continue };
        let rows = estimate(table, &access, memo, source)?;
        if best.is_none_or(|(least, _)| rows < least) {
            best = Some((rows, via));
        }
    }
    Ok(best.map(|(_, via)| via))
}

/// Dostęp przez równość wskazaną drogą (patrz [`best_lookup`]).
pub fn lookup(table: &Table, parts: &[&Bound], via: Option<usize>, cx: Subqueries) -> Result<Option<Access>> {
    if table.has_leaves() {
        return equality_of(table, parts, cx); // każda partycja wybiera swoją drogę
    }
    Ok(match via {
        None => Some(choose_primary(table, parts, cx)?).filter(|c| !c.is_scan()).map(|c| c.access),
        Some(i) => candidates_of(table, &table.indexes[i..=i], i, parts, false, cx)?.pop().map(|c| c.access),
    })
}

/// Ile razy drożej kosztuje wiersz przez indeks (wpis + osobne szukanie wiersza) niż kolejny
/// wiersz ciągłego skanu.
pub const LOOKUP_COST: f64 = 6.0;

/// Koszt posortowania jednego wiersza, w tej samej jednostce.
pub const SORT_COST: f64 = 3.0;

/// Najtańszy dostęp dla warunku. Liczby wierszy są szacowane na żywo z drzew ([`estimate`]),
/// więc zawsze odpowiadają bieżącym danym i wartościom parametrów.
pub fn choose_access(table: &Table, filter: Option<&Bound>, wanted: Wanted, cx: Subqueries, memo: &Estimates, source: &mut impl PageRead) -> Result<Choice> {
    if table.has_leaves() {
        return choose_parts(table.loaded_leaves()?, filter, wanted, cx, memo, source);
    }
    choose_plain(table, filter, wanted, cx, memo, source)
}

fn choose_plain(table: &Table, filter: Option<&Bound>, wanted: Wanted, cx: Subqueries, memo: &Estimates, source: &mut impl PageRead) -> Result<Choice> {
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
        found.extend(gist_candidates(table, &parts, cx)?);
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
        let ordered = |i: &usize| table.indexes[*i].is_btree() && !used.contains(i) && usable(&table.indexes[*i], &parts, cx);
        for index in (0..table.indexes.len()).filter(ordered) {
            let access = Access::Index { index, ranges: vec![(Vec::new(), Range::Unbounded)], exact: false };
            let c = by_index(table, Candidate { fixed: 0, access }, wanted.order);
            if c.sorted {
                options.push((estimate(table, &c.access, memo, source)?, LOOKUP_COST, c));
            }
        }
    }
    if let Some(c) = nearest(table, &parts, wanted, cx)? {
        // szukanie najbliższych czyta po drodze także sąsiednie części płaszczyzny
        options.push((estimate(table, &c.access, memo, source)?, LOOKUP_COST * 2.0, c));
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
        if spec.ops.distance() != call.f || !is_part(&ix.parts[0], &call.args[0]) || !usable(ix, parts, cx) {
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
        Access::Gin { .. } | Access::Hnsw { .. } | Access::Nearest { .. } | Access::Parts { .. } => (&[][..], &[][..], false),
        Access::Range(..) => (&[][..], &[][..], true),
    };
    let primary: Vec<Part> = t.primary_key.iter().map(|&c| Part::Column(c)).collect();
    let part_collation = |i: usize| if let Access::Index { index, .. } = &c.access { t.indexes[*index].part_collation(i) } else { unreachable!("only an index has parts") };
    let mut key: Vec<(&Part, KeyOpt, &Collation)> =
        parts.iter().enumerate().map(|(i, p)| (p, opts.get(i).copied().unwrap_or(KeyOpt::ASC), part_collation(i))).collect();
    key.extend(primary.iter().zip(&t.primary_key).map(|(p, &c)| (p, KeyOpt::ASC, &t.columns[c].collation)));
    let fixed = if single { c.fixed } else { 0 };
    let mut at = fixed;
    let mut rev: Option<bool> = None;
    for o in order {
        if key[..fixed].iter().any(|(p, _, c)| is_part(p, &o.expr) && (c.is_deterministic() || **c == o.collation)) {
            continue; // w całym wyniku jedna wartość (albo same wartości równe w tym sortowaniu)
        }
        if !t.primary_key.is_empty() && at == key.len() {
            break; // cały klucz główny: dalej nie ma już remisów
        }
        let (p, opt, coll) = key.get(at)?;
        if !is_part(p, &o.expr) || **coll != o.collation {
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
    if let (true, Access::Range(..)) = (table.has_leaves(), access) {
        // cała tabela partycjonowana
        let leaves = table.loaded_leaves()?;
        return leaves.list.iter().map(|t| memo.get(t.tree(), &[], None, source)).sum();
    }
    match access {
        Access::Parts { list, .. } => {
            let leaves = table.loaded_leaves()?;
            let mut rows = 0.0;
            for (i, a, _) in list {
                rows += estimate(leaves.leaf(*i)?, a, memo, source)?;
            }
            Ok(rows)
        }
        Access::Points(keys) => Ok(keys.len() as f64),
        Access::Range(start, to) => {
            let start = match start {
                Range::Included(k) | Range::Excluded(k) => &k[..],
                Range::Unbounded => &[],
            };
            memo.get(table.tree(), start, end(to), source)
        }
        Access::Index { ranges, exact: true, .. } => Ok(ranges.len() as f64),
        Access::Gin { index, plan } => gin::estimate(plan, table.indexes[*index].compact, table.indexes[*index].root, source),
        Access::Hnsw { settings, .. } => Ok(f64::from(settings.ef_search)),
        Access::Nearest { index, target } if target.is_everywhere() && table.indexes[*index].predicate.is_none() => memo.get(table.tree(), &[], None, source),
        Access::Nearest { index, target } => window_query(&table.indexes[*index], target.prefix.clone(), target.window).estimate(table.indexes[*index].root, source),
        Access::Index { index, ranges, .. } => {
            // cały indeks bez warunku: tyle wpisów, ile wierszy w tabeli
            if matches!(&ranges[..], [(from, Range::Unbounded)] if from.is_empty()) && table.indexes[*index].predicate.is_none() {
                return memo.get(table.tree(), &[], None, source);
            }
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
        let (ty, coll) = (table.columns[col].ty, &table.columns[col].collation);
        if table.primary_key.len() == 1 {
            for p in parts {
                let Bound::In(i) = p else { continue };
                if i.not || i.expr != Bound::Column(col) || !fits(BinOp::Eq, &i.collation, coll) {
                    continue;
                }
                let Some(values) = i.list.iter().map(|e| key_value(e, ty, cx)).collect::<Result<Option<Vec<_>>>>()? else { continue };
                let key = |v: &Value| {
                    let mut k = Vec::new();
                    push_key_collated(&mut k, v, coll);
                    k
                };
                let mut keys: Vec<_> = values.iter().filter(|v| !v.is_null()).map(key).collect();
                keys.sort_unstable();
                keys.dedup();
                return choice(Access::Points(keys), 0);
            }
        }
        let Some(limits) = Limits::of(parts, &|e| matches!(e, Bound::Column(c) if *c == col), ty, coll, cx)? else { return choice(Access::Points(Vec::new()), n) };
        if let Some(v) = &limits.equal {
            push_key_collated(&mut prefix, v, coll);
            continue;
        }
        // Pierwsza kolumna bez `=` może jeszcze zawęzić zakres; dalsze już nie.
        return choice(
            match limits.range(prefix.clone(), prefix_end(&prefix), |v| {
                let mut k = prefix.clone();
                push_key_collated(&mut k, v, coll);
                k
            }) {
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

/// Pozycja odczytu tabeli. Nie trzyma źródła stron – dostaje je przy każdym kroku, więc kilka
/// kursorów (JOIN, podzapytania) może na zmianę czytać z jednej transakcji.
pub enum Cursor {
    Points(std::vec::IntoIter<Vec<u8>>),
    Range(Box<Scan>),
    Index { index: usize, exact: bool, ranges: std::vec::IntoIter<(Vec<u8>, Range<Vec<u8>>)>, scan: Option<Box<Scan>>, reverse: bool, near: Near },
    /// Klucze wierszy z indeksu GIN – zbierane przy pierwszym odczycie (`plan` znika), potem jak `Points`.
    Gin { index: usize, plan: Option<Box<Plan>>, keys: std::vec::IntoIter<Vec<u8>>, reverse: bool },
    /// Skan indeksu HNSW – zaczyna się przy pierwszym odczycie (`query` znika).
    Hnsw { index: usize, query: Option<(Box<Value>, settings::Hnsw)>, search: Option<Box<hnsw::Search>> },
    Nearest { index: usize, search: Box<Nearest> },
    /// Partycje jedna po drugiej; `current` = czytana teraz.
    Parts { list: std::vec::IntoIter<(usize, Access, bool)>, current: Option<(usize, Box<Cursor>)> },
    /// Partycje, z których każda jest posortowana, łączone w jeden ciąg.
    Merge(Box<Merge>),
}

/// Wiersz z tabeli, którą czyta kursor: jej opis (przy partycjach – opis partycji) i numer partycji.
#[derive(Clone, Copy)]
pub struct Place<'t> {
    pub table: &'t Table,
    pub leaf: Option<usize>,
    /// Tabela rodzinna, gdy liście mogą mieć inne kolumny niż ona ([`super::inherit`]).
    top: Option<&'t Table>,
}

impl Place<'_> {
    /// Klucz wiersza dla wołającego, który widzi całą tabelę ([`joined_key`]).
    pub fn key(&self, key: &[u8]) -> Vec<u8> {
        match self.leaf {
            None => key.to_vec(),
            Some(i) => joined_key(i as u32, key),
        }
    }

    /// Wiersz w układzie tabeli, którą czyta kursor.
    #[inline]
    pub fn row(&self, key: &[u8], value: &[u8], columns: Columns) -> Result<Vec<Value>> {
        match self.top {
            None => decode_columns(self.table, key, value, columns),
            Some(top) => self.row_of(top, key, value, columns),
        }
    }

    #[inline(never)]
    fn row_of(&self, top: &Table, key: &[u8], value: &[u8], columns: Columns) -> Result<Vec<Value>> {
        let width = top.width();
        let own = if width < 64 { (1 << width) - 1 } else { ALL_COLUMNS };
        let mut row = decode_columns(self.table, key, value, columns & own)?;
        row.truncate(width);
        if top.oid_column {
            row.push(Value::Oid(self.table.oid));
        }
        Ok(row)
    }
}

/// Wiersz z partycji: numer liścia, klucz i zapisana wartość.
type Found = (usize, Vec<u8>, Vec<u8>);

pub struct Merge {
    order: Vec<SortKey>,
    /// Jeszcze nieotwarte.
    waiting: Vec<(usize, Access, bool)>,
    /// Następny wiersz każdej partycji, od ostatniego w kolejności.
    heads: Vec<Head>,
}

struct Head {
    leaf: usize,
    cursor: Cursor,
    key: Vec<u8>,
    value: Vec<u8>,
    sort: Vec<Value>,
}

impl Merge {
    /// Czyta następny wiersz partycji i wstawia ją na jego miejsce.
    fn advance(&mut self, leaves: &Leaves, leaf: usize, mut cursor: Cursor, source: &mut impl PageRead) -> Result<()> {
        let table = leaves.leaf(leaf)?;
        let Some((key, value)) = cursor.next_plain(table, source, |k, v| Ok((k.to_vec(), v.to_vec())))? else { return Ok(()) };
        let row = decode_row(table, &key, &value)?;
        let sort = self.order.iter().map(|k| Ok(eval(&k.expr, &row, None)?.into_owned())).collect::<Result<Vec<_>>>()?;
        let later = |h: &Head| compare_keys(&self.order, &h.sort, &sort).then(h.leaf.cmp(&leaf)) == Ordering::Greater;
        let at = self.heads.partition_point(later);
        self.heads.insert(at, Head { leaf, cursor, key, value, sort });
        Ok(())
    }

    fn next(&mut self, leaves: &Leaves, source: &mut impl PageRead) -> Result<Option<Found>> {
        for (i, access, reverse) in std::mem::take(&mut self.waiting) {
            let cursor = Cursor::new(leaves.leaf(i)?, access, reverse);
            self.advance(leaves, i, cursor, source)?;
        }
        let Some(Head { leaf, cursor, key, value, .. }) = self.heads.pop() else { return Ok(None) };
        self.advance(leaves, leaf, cursor, source)?;
        Ok(Some((leaf, key, value)))
    }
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
                Cursor::Index { index, exact, ranges: ranges.into_iter(), scan: None, reverse, near: Near::default() }
            }
            Access::Gin { index, plan } => Cursor::Gin { index, plan: Some(plan), keys: Vec::new().into_iter(), reverse },
            Access::Parts { list, order } if order.is_empty() => Cursor::Parts { list: list.into_iter(), current: None },
            Access::Parts { list, order } => Cursor::Merge(Box::new(Merge { order, waiting: list, heads: Vec::new() })),
            Access::Nearest { index, target } => Cursor::Nearest { index, search: Box::new(Nearest::new(*target)) },
            Access::Hnsw { index, query, settings } => Cursor::Hnsw { index, query: Some((query, settings)), search: None },
        }
    }

    /// Czy trafi najwyżej kilka wierszy, wskazanych całym kluczem?
    pub fn is_point(&self) -> bool {
        matches!(self, Cursor::Points(_) | Cursor::Index { exact: true, .. })
    }

    /// Czyta kolejny wpis tabeli i przekazuje `(miejsce, klucz, wartość)` do `f`. Gdy wartość mieści się
    /// na stronie liścia (bez kompresji i łańcucha przepełnienia), `f` dostaje wycinki bez alokacji.
    #[inline]
    pub fn next_with<R>(
        &mut self,
        table: &Table,
        source: &mut impl PageRead,
        f: impl Fn(Place, &[u8], &[u8]) -> Result<R>,
    ) -> Result<Option<R>> {
        if !table.has_leaves() {
            return self.next_plain(table, source, |k, v| f(Place { table, leaf: None, top: None }, k, v));
        }
        self.next_part(table, source, f)
    }

    fn next_part<R>(&mut self, table: &Table, source: &mut impl PageRead, f: impl Fn(Place, &[u8], &[u8]) -> Result<R>) -> Result<Option<R>> {
        let leaves = table.loaded_leaves()?;
        let top = leaves.family().map(|_| table);
        match self {
            Cursor::Parts { list, current } => loop {
                if let Some((i, cursor)) = current {
                    let place = Place { table: leaves.leaf(*i)?, leaf: Some(*i), top };
                    if let Some(r) = cursor.next_plain(place.table, source, |k, v| f(place, k, v))? {
                        return Ok(Some(r));
                    }
                }
                let Some((i, access, reverse)) = list.next() else { return Ok(None) };
                *current = Some((i, Box::new(Cursor::new(leaves.leaf(i)?, access, reverse))));
            },
            Cursor::Merge(m) => match m.next(leaves, source)? {
                Some((i, k, v)) => f(Place { table: leaves.leaf(i)?, leaf: Some(i), top }, &k, &v).map(Some),
                None => Ok(None),
            },
            _ => Err(Error::Corruption(format!("table \"{}\" is read without its partitions", table.name))),
        }
    }

    fn next_plain<R>(
        &mut self,
        table: &Table,
        source: &mut impl PageRead,
        f: impl FnOnce(&[u8], &[u8]) -> Result<R>,
    ) -> Result<Option<R>> {
        match self {
            Cursor::Parts { .. } | Cursor::Merge(_) => Err(Error::Corruption(format!("table \"{}\" has no partitions", table.name))),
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
            Cursor::Nearest { index, search } => {
                let ix = &table.indexes[*index];
                let Some(key) = search.next(table, ix.root, ix.exclude.is_empty(), source)? else { return Ok(None) };
                BTree::new(&mut *source, table.tree())
                    .get_with(&key, |v| f(&key, v))?
                    .ok_or_else(|| Error::Corruption("index points to a missing row".into()))
                    .map(Some)
            }
            Cursor::Gin { index, plan, keys, reverse } => {
                if let Some(p) = plan.take() {
                    let ix = &table.indexes[*index];
                    let mut found = gin::fetch(&p, ix.gin.len() > 1, ix.compact, ix.root, source)?;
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
            Cursor::Index { index, exact, ranges, scan: current, reverse, near } => {
                let ix = &table.indexes[*index];
                let key = loop {
                    if let Some(s) = current {
                        if let Some(target) = s
                            .next_entry(source, |k, v| index_target(table, ix, k, v))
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
                        .get_with(&start, |v| index_target(table, ix, &start, v))?
                    {
                        break target;
                    }
                };
                let k = key.as_slice();
                BTree::new(&mut *source, table.tree())
                    .get_near(k, near, |v| f(k, v))?
                    .ok_or_else(|| Error::Corruption("index points to a missing row".into()))
                    .map(Some)
            }
        }
    }
}
