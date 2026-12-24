//! Kolejność JOIN-ów i `EXPLAIN`.
//!
//! Kolejność jest wybierana przy każdym wykonaniu, z bieżących szacunków. Przestawiać wolno tylko
//! tabele połączone przez INNER JOIN; LEFT/RIGHT/FULL zostają na swoim miejscu.

use super::access::{Access, LOOKUP_COST, SORT_COST, Wanted, conjuncts, estimate, lookup_path, selectivity};
use super::ast::{BinOp, JoinKind, SetKind};
use super::catalog::Table;
use super::expr::Bound;
use super::plan::{self, Join, Node, NodeKind, SortKey, add};
use super::run::{Cx, MEMO_ROWS};
use crate::error::Result;

/// Zgadywana wielkość wyniku WITH, nieznana przed policzeniem.
const UNKNOWN_ROWS: f64 = 100.0;
/// Wiersze na jedną wartość nieunikalnego indeksu (tyle samo zakłada SQLite), gdy nie wiadomo nic więcej.
const ROWS_PER_KEY: f64 = 10.0;

/// Tabela, która wyznacza kolejność wierszy JOIN-a: pierwsza z lewej. Każdy jej wiersz jest łączony po kolei, więc gdy ORDER BY
/// używa tylko jej kolumn, wystarczy czytać ją we właściwej kolejności. Dalsze tabele mogą dołożyć do jej wiersza
/// kilka par, ale dla ORDER BY są one równe.
pub struct Driver<'n> {
    pub table: &'n Table,
    pub filter: Option<&'n Bound>,
    /// ORDER BY z kolumnami liczonymi w tej tabeli.
    pub order: Vec<SortKey>,
    /// Część jej wierszy, która przetrwa dalsze złączenia (zgadywana).
    part: f64,
}

impl Driver<'_> {
    /// `rows` = ile wierszy całego JOIN-a potrzeba.
    pub fn wanted(&self, rows: Option<f64>) -> Wanted<'_> {
        Wanted { order: &self.order, rows: rows.map(|n| n / self.part), ..Wanted::default() }
    }
}

/// `None`, gdy to nie JOIN albo kolejności nie da się wziąć z pierwszej tabeli.
pub fn driver<'n>(from: &'n Node, order: &[SortKey]) -> Option<Driver<'n>> {
    if order.is_empty() || !matches!(from.kind, NodeKind::Join(_)) {
        return None;
    }
    let (mut node, mut order, mut part) = (from, order.to_vec(), 1.0);
    loop {
        match &node.kind {
            // RIGHT i FULL dokładają na końcu prawe wiersze bez pary
            NodeKind::Join(j) if matches!(j.kind, JoinKind::Inner | JoinKind::Left) => {
                part *= selectivity(node.filter.as_ref());
                if j.kind == JoinKind::Inner {
                    part *= selectivity(j.right.filter.as_ref());
                }
                let place = |c: usize| j.output.as_ref().map_or(c, |o| o[c]);
                order = shift(&order, &|c| Some(place(c)).filter(|&c| c < j.left.width))?;
                node = &j.left;
            }
            NodeKind::Table(table) => return Some(Driver { table, filter: node.filter.as_ref(), order, part }),
            _ => return None,
        }
    }
}

/// ORDER BY z przenumerowanymi kolumnami; `None`, gdy któraś leży gdzie indziej (`place` = `None`). Pomija też odległości
/// wektorów: indeks HNSW daje wynik przybliżony i ograniczoną liczbę wierszy, z których JOIN mógłby część odrzucić.
fn shift(order: &[SortKey], place: &dyn Fn(usize) -> Option<usize>) -> Option<Vec<SortKey>> {
    let mut out = order.to_vec();
    for key in &mut out {
        let mut columns = Vec::new();
        key.expr.columns(&mut columns);
        if key.expr.has_subquery() || matches!(key.expr, Bound::Vec(_)) || columns.iter().any(|&c| place(c).is_none()) {
            return None;
        }
        key.expr.map_columns(0, &mut |c| Bound::Column(place(c).unwrap_or(c)));
    }
    Some(out)
}

/// LIMIT i liczba wierszy pierwszej tabeli, do których nie warto liczyć innych kolejności ([`settled`]).
const FEW_ROWS: f64 = 100.0;
const SHORT_RANGE: f64 = 10_000.0;

/// Czy obecna kolejność jest na pewno dobra: pierwsza tabela daje wiersze z indeksu w żądanej kolejności, LIMIT jest mały,
/// a każda następna dokłada najwyżej jeden wiersz, znaleziony po całym kluczu, i niczego nie odrzuca własnym warunkiem?
/// Samo szukanie lepszej kolejności trwałoby wtedy tyle, co odczyt kilku wierszy. Gdyby dołączane wiersze nie istniały
/// (brak klucza obcego), LIMIT nie przerwie odczytu, dlatego zakres w pierwszej tabeli też musi być krótki.
fn settled(node: &Node, goal: Wanted, cx: &Cx) -> Result<bool> {
    if goal.rows.is_none_or(|n| n > FEW_ROWS) {
        return Ok(false);
    }
    let mut at = node;
    while let NodeKind::Join(j) = &at.kind {
        let NodeKind::Table(t) = &j.right.kind else { return Ok(false) };
        let mut on = Vec::new();
        j.on.iter().for_each(|e| conjuncts(e, &mut on));
        let columns: Vec<usize> = j.keys.iter().filter_map(|k| match k.1 {
            // przy innym sortowaniu klucza nie da się użyć
            Bound::Column(c) if t.columns[c].collation == k.2 => Some(c),
            _ => None,
        }).collect();
        let by_key = on.len() == columns.len() && lookup_path(t, &columns).is_some_and(|(_, unique)| unique);
        if j.kind != JoinKind::Inner || j.lateral() || at.filter.is_some() || j.right.filter.is_some() || !by_key {
            return Ok(false);
        }
        at = &j.left;
    }
    let Some(d) = driver(node, goal.order) else { return Ok(false) };
    let choice = cx.choose(d.table, d.filter, d.wanted(goal.rows))?;
    Ok(choice.sorted && estimate(d.table, &choice.access, &cx.estimates, &mut *cx.source.borrow_mut())? <= SHORT_RANGE)
}

/// Węzeł w grupie INNER JOIN-ów.
struct Leaf<'n> {
    node: &'n Node,
    /// Pierwsza kolumna w wierszu całej grupy.
    base: usize,
    /// Wiersze: przeczytane, po filtrze, w całej tabeli.
    read: f64,
    rows: f64,
    total: f64,
}

/// Rozkłada drzewo INNER JOIN-ów na węzły i warunki (kolumny liczone w wierszu całej grupy).
fn flatten<'n>(node: &'n Node, base: usize, top: bool, leaves: &mut Vec<(&'n Node, usize)>, conditions: &mut Vec<Bound>) {
    match &node.kind {
        NodeKind::Join(j) if j.kind == JoinKind::Inner && !j.lateral() && j.output.is_none() && (top || node.filter.is_none()) => {
            flatten(&j.left, base, false, leaves, conditions);
            flatten(&j.right, base + j.left.width, false, leaves, conditions);
            let mut parts = Vec::new();
            j.on.iter().for_each(|on| conjuncts(on, &mut parts));
            for mut e in parts.into_iter().cloned() {
                e.map_columns(0, &mut |c| Bound::Column(c + base));
                conditions.push(e);
            }
        }
        _ => leaves.push((node, base)),
    }
}

/// (przeczytane, po filtrze, wszystkie) wiersze węzła.
pub fn size(node: &Node, cx: &Cx) -> Result<(f64, f64, f64)> {
    let part = selectivity(node.filter.as_ref());
    Ok(match &node.kind {
        NodeKind::Table(t) => {
            let access = cx.choose(t, node.filter.as_ref(), Wanted::default())?.access;
            let source = &mut *cx.source.borrow_mut();
            let read = estimate(t, &access, &cx.estimates, source)?;
            let all = estimate(t, &Access::Range(std::ops::Bound::Unbounded, std::ops::Bound::Unbounded), &cx.estimates, source)?.max(1.0);
            // warunek, który wybrał klucz lub indeks, jest już policzony
            let rows = if read < all { read } else { all * part };
            let cost = if matches!(access, Access::Index { .. } | Access::Gin { .. } | Access::Hnsw { .. }) { LOOKUP_COST } else { 1.0 };
            (read * cost, rows.min(all), all)
        }
        NodeKind::Rows(rows) => (rows.len() as f64, rows.len() as f64 * part, rows.len() as f64),
        NodeKind::Select(p) => {
            let (read, rows, _) = match &p.from {
                Some(n) => size(n, cx)?,
                None => (1.0, 1.0, 1.0),
            };
            let rows = if p.group.as_ref().is_some_and(|g| g.keys.is_empty() && g.sets.is_none()) { 1.0 } else { rows };
            (read, rows * part, rows)
        }
        NodeKind::Set(s) => {
            let inputs = if s.kind == SetKind::Union { &s.inputs[..] } else { &s.inputs[..1] };
            let sizes = inputs.iter().map(|(p, _)| p.from.as_ref().map_or(Ok((1.0, 1.0, 1.0)), |n| size(n, cx)));
            let (read, rows) = sizes.collect::<Result<Vec<_>>>()?.iter().fold((0.0, 0.0), |a, s| (a.0 + s.0, a.1 + s.1));
            (read, rows * part, rows)
        }
        NodeKind::Cte(_) | NodeKind::Recursive(_) | NodeKind::Working(_) | NodeKind::Function(_) | NodeKind::LateralSelect(_) => {
            (UNKNOWN_ROWS, UNKNOWN_ROWS * part, UNKNOWN_ROWS)
        }
        NodeKind::Join(j) => {
            // zwykle dołączamy szczegóły do głównego wiersza, więc wynik jest jak większa strona
            let (l, r) = (size(&j.left, cx)?, size(&j.right, cx)?);
            let rows = l.1.max(r.1);
            (l.0 + r.0, rows * part, rows)
        }
    })
}

/// Warunek rozpisany na użyte kolumny.
struct Condition {
    columns: Vec<usize>,
    /// Dla `kolumna = wyrażenie`: obie strony jako (kolumna, jeśli to ona; użyte kolumny).
    sides: Option<[(Option<usize>, Vec<usize>); 2]>,
}

/// Ile wierszy węzła ma ten sam klucz, gdy drugą stroną złączenia jest klucz unikalny innej tabeli: milion produktów
/// w tysiącu kategorii to tysiąc produktów na kategorię.
fn rows_per_key(leaf: &Leaf, joined: &[&Leaf], far_columns: &[usize]) -> Option<f64> {
    joined.iter().find_map(|l| {
        let NodeKind::Table(t) = &l.node.kind else { return None };
        let columns: Vec<usize> = far_columns.iter().filter_map(|c| c.checked_sub(l.base)).filter(|&c| c < l.node.width).collect();
        let (_, unique) = lookup_path(t, &columns)?;
        unique.then(|| (leaf.total / l.total).max(1.0))
    })
}

/// Koszt dołączenia węzła do `rows` wierszy złożonych z węzłów `joined` i liczba wierszy po tym.
fn step(leaf: &Leaf, joined: &[&Leaf], conditions: &[Condition], rows: f64) -> (f64, f64) {
    let within = |l: &Leaf, c: &usize| (l.base..l.base + l.node.width).contains(c);
    let known = |c: &usize| joined.iter().any(|l| within(l, c));
    let (mut equal, mut far_columns, mut hash, mut other) = (Vec::new(), Vec::new(), false, false);
    for c in conditions.iter().filter(|c| c.columns.iter().any(|c| within(leaf, c)) && c.columns.iter().all(|c| within(leaf, c) || known(c))) {
        let Some([a, b]) = &c.sides else {
            other = true;
            continue;
        };
        for (own, far) in [(a, b), (b, a)] {
            if !own.1.is_empty() && own.1.iter().all(|c| within(leaf, c)) && far.1.iter().all(known) {
                hash = true;
                equal.extend(own.0.map(|c| c - leaf.base));
                far_columns.extend(own.0.and(far.0));
            }
        }
    }
    let passing = leaf.rows / leaf.total.max(1.0);
    if let NodeKind::Table(t) = &leaf.node.kind
        && let Some((_, unique)) = lookup_path(t, &equal)
    {
        let each = if unique { 1.0 } else { rows_per_key(leaf, joined, &far_columns).unwrap_or(leaf.total.min(ROWS_PER_KEY)) };
        // powtórzony klucz w małej tabeli bierze wiersze z pamięci (`Memo`)
        let searches = if leaf.total <= MEMO_ROWS { rows.min(leaf.total) } else { rows };
        return (searches * each * LOOKUP_COST + rows, rows * each * passing);
    }
    if hash {
        return (leaf.read * 2.0 + rows, rows.max(leaf.rows));
    }
    (leaf.read + rows * leaf.rows, rows * leaf.rows * if other { 0.33 } else { 1.0 })
}

/// Lepsza kolejność tabel albo `None`, gdy obecna wystarcza. `goal` = żądana kolejność wierszy i ich liczba (LIMIT): tabela, która
/// daje tę kolejność bez sortowania, opłaca się na początku, bo czytanie kończy się po kilku wierszach.
pub fn reorder(node: &Node, goal: Wanted, cx: &Cx) -> Result<Option<Node>> {
    let NodeKind::Join(j) = &node.kind else { return Ok(None) };
    if j.kind != JoinKind::Inner || j.lateral() {
        let order = match j.kind {
            JoinKind::Inner | JoinKind::Left if j.output.is_none() => shift(goal.order, &|c| Some(c).filter(|&c| c < j.left.width)),
            _ => None,
        };
        let goal = Wanted { order: order.as_deref().unwrap_or_default(), ..goal };
        let (left, right) = (reorder(&j.left, goal, cx)?, reorder(&j.right, Wanted::default(), cx)?);
        if left.is_none() && right.is_none() {
            return Ok(None);
        }
        let mut new = node.clone();
        if let NodeKind::Join(j) = &mut new.kind {
            j.left = left.unwrap_or_else(|| j.left.clone());
            j.right = right.unwrap_or_else(|| j.right.clone());
        }
        return Ok(Some(new));
    }
    if settled(node, goal, cx)? {
        return Ok(None);
    }
    let (mut nodes, mut conditions) = (Vec::new(), Vec::new());
    flatten(node, 0, true, &mut nodes, &mut conditions);
    let inner = nodes.iter().map(|(n, _)| reorder(n, Wanted::default(), cx)).collect::<Result<Vec<_>>>()?;
    let mut changed = inner.iter().any(Option::is_some);
    let mut leaves = Vec::with_capacity(nodes.len());
    for (node, base) in nodes {
        let (read, rows, total) = size(node, cx)?;
        leaves.push(Leaf { node, base, read, rows, total });
    }
    let uses = |e: &Bound| {
        let mut out = Vec::new();
        e.columns(&mut out);
        out
    };
    let side = |e: &Bound| (if let Bound::Column(c) = e { Some(*c) } else { None }, uses(e));
    let described: Vec<Condition> = conditions
        .iter()
        .map(|e| Condition {
            columns: uses(e),
            sides: match e {
                Bound::Compare(BinOp::Eq, _, a, b) if !e.has_subquery() => Some([side(a), side(b)]),
                _ => None,
            },
        })
        .collect();

    let mut order: Vec<usize> = (0..leaves.len()).collect();
    if !conditions.iter().any(Bound::is_volatile) {
        let original = cost(&leaves, &described, &order);
        let mut best = original;
        let mut starts = order.clone();
        starts.sort_by(|a, b| leaves[*a].rows.total_cmp(&leaves[*b].rows));
        for start in starts.into_iter().take(8) {
            let (picked, _) = greedy(&leaves, &described, start);
            let total = cost(&leaves, &described, &picked);
            // szacunki są zgrubne, więc zmieniamy kolejność dopiero przy wyraźnym zysku
            if total < best && total * 2.0 < original {
                best = total;
                order = picked;
                changed = true;
            }
        }
        if let Some((picked, total)) = ordered(&leaves, &described, goal, selectivity(node.filter.as_ref()), cx)?
            && picked[0] != order[0]
            && total * 2.0 < best + greedy(&leaves, &described, order[0]).1 * SORT_COST
        {
            order = picked;
            changed = true;
        }
    }
    Ok(changed.then(|| rebuild(node, &leaves, inner, conditions, &order)))
}

/// Kolejność od podanej tabeli: zawsze dokładamy najtańszą z pozostałych. Także liczba wierszy wyniku.
fn greedy(leaves: &[Leaf], conditions: &[Condition], start: usize) -> (Vec<usize>, f64) {
    let mut picked = vec![start];
    let mut rows = leaves[start].rows;
    while picked.len() < leaves.len() {
        let joined: Vec<&Leaf> = picked.iter().map(|&i| &leaves[i]).collect();
        let rest = (0..leaves.len()).filter(|i| !picked.contains(i));
        let next = rest.map(|i| (i, step(&leaves[i], &joined, conditions, rows)));
        let Some((i, (_, after))) = next.min_by(|a, b| (a.1.0 + a.1.1).total_cmp(&(b.1.0 + b.1.1))) else { break };
        picked.push(i);
        rows = after;
    }
    (picked, rows)
}

/// Kolejność zaczynająca od tabeli, która daje wiersze już posortowane, i jej koszt do chwili, gdy LIMIT przerwie czytanie.
/// `None`, gdy nie ma LIMIT-u albo takiej tabeli.
fn ordered(leaves: &[Leaf], conditions: &[Condition], goal: Wanted, part: f64, cx: &Cx) -> Result<Option<(Vec<usize>, f64)>> {
    let Some(limit) = goal.rows.filter(|_| !goal.order.is_empty()) else { return Ok(None) };
    for (start, leaf) in leaves.iter().enumerate() {
        let NodeKind::Table(t) = &leaf.node.kind else { continue };
        let Some(order) = shift(goal.order, &|c| c.checked_sub(leaf.base).filter(|&c| c < leaf.node.width)) else { continue };
        let (picked, rows) = greedy(leaves, conditions, start);
        // zakładamy, że wiersze wyniku są rozłożone równo w kolejności czytania
        let share = (limit / (rows * part).max(1.0)).min(1.0);
        let wanted = Wanted { order: &order, rows: Some(leaf.rows * share), ..Wanted::default() };
        let choice = cx.choose(t, leaf.node.filter.as_ref(), wanted)?;
        if !choice.sorted {
            return Ok(None);
        }
        let each = if matches!(choice.access, Access::Index { .. }) { LOOKUP_COST } else { 1.0 };
        let read = estimate(t, &choice.access, &cx.estimates, &mut *cx.source.borrow_mut())? * each;
        let joins = cost(leaves, conditions, &picked) - leaf.read;
        return Ok(Some((picked, (read + joins) * share)));
    }
    Ok(None)
}

fn cost(leaves: &[Leaf], conditions: &[Condition], order: &[usize]) -> f64 {
    let mut joined = vec![&leaves[order[0]]];
    let (mut total, mut rows) = (joined[0].read, joined[0].rows);
    for &i in &order[1..] {
        let (cost, after) = step(&leaves[i], &joined, conditions, rows);
        total += cost + after;
        rows = after;
        joined.push(&leaves[i]);
    }
    total
}

/// Numery JOIN-ów rozłożonych przez [`flatten`], od korzenia. Złożone na nowo dostają te same, żeby pomiar z `EXPLAIN ANALYZE` trafił
/// do swojej linii opisu.
fn join_ids(node: &Node, top: bool, out: &mut Vec<u32>) {
    if let NodeKind::Join(j) = &node.kind
        && j.kind == JoinKind::Inner
        && !j.lateral()
        && j.output.is_none()
        && (top || node.filter.is_none())
    {
        out.push(node.id);
        join_ids(&j.left, false, out);
        join_ids(&j.right, false, out);
    }
}

/// Składa grupę w podanej kolejności. Każdy warunek trafia do pierwszego JOIN-a, który ma już
/// wszystkie jego kolumny.
fn rebuild(old: &Node, leaves: &[Leaf], mut inner: Vec<Option<Node>>, conditions: Vec<Bound>, order: &[usize]) -> Node {
    let mut output = vec![0; old.width];
    let mut waiting = conditions;
    let mut tree: Option<Node> = None;
    let mut width = 0;
    let mut ids = Vec::new();
    join_ids(old, true, &mut ids);
    for &i in order {
        let leaf = &leaves[i];
        (0..leaf.node.width).for_each(|c| output[leaf.base + c] = width + c);
        width += leaf.node.width;
        let right = inner[i].take().unwrap_or_else(|| leaf.node.clone());
        let Some(left) = tree.take() else {
            tree = Some(right);
            continue;
        };
        let mut on = None;
        for mut e in std::mem::take(&mut waiting) {
            let mut columns = Vec::new();
            e.columns(&mut columns);
            let ready = |c: &usize| leaves.iter().zip(0..).any(|(l, n)| {
                (l.base..l.base + l.node.width).contains(c) && order.iter().take_while(|&&o| o != i).chain([&i]).any(|o| *o == n)
            });
            if columns.iter().all(ready) {
                e.map_columns(0, &mut |c| Bound::Column(output[c]));
                add(&mut on, e);
            } else {
                waiting.push(e);
            }
        }
        let join = Join { kind: JoinKind::Inner, left, right, on, output: None, keys: Vec::new() };
        tree = Some(Node { id: ids.pop().unwrap_or_else(|| plan::new_ids(1)), width, filter: None, kind: NodeKind::Join(Box::new(join)) });
    }
    let mut tree = tree.unwrap_or_else(|| old.clone());
    tree.find_keys();
    tree.filter = old.filter.clone();
    if let NodeKind::Join(j) = &mut tree.kind
        && output.iter().enumerate().any(|(i, o)| i != *o)
    {
        j.output = Some(output);
    }
    tree
}
