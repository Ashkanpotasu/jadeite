//! Kolejność JOIN-ów i `EXPLAIN`.
//!
//! Kolejność jest wybierana przy każdym wykonaniu, z bieżących szacunków. Przestawiać wolno tylko
//! tabele połączone przez INNER JOIN; LEFT/RIGHT/FULL zostają na swoim miejscu.

use std::sync::Arc;

use super::access::{Access, Choice, LOOKUP_COST, Wanted, conjuncts, estimate, lookup_path, selectivity};
use super::ast::{BinOp, JoinKind, SetKind};
use super::catalog::Table;
use super::expr::{Bound, Subquery, SubqueryKind};
use super::plan::{Join, Node, NodeKind, SelectPlan, add};
use super::run::{Cx, row_count, wanted};
use crate::error::Result;

/// Zgadywana wielkość wyniku WITH, nieznana przed policzeniem.
const UNKNOWN_ROWS: f64 = 100.0;
/// Wiersze na jedną wartość nieunikalnego indeksu (tyle samo zakłada SQLite).
const ROWS_PER_KEY: f64 = 10.0;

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
fn size(node: &Node, cx: &Cx) -> Result<(f64, f64, f64)> {
    let part = selectivity(node.filter.as_ref());
    Ok(match &node.kind {
        NodeKind::Table(t) => {
            let access = cx.choose(t, node.filter.as_ref(), Wanted::default())?.access;
            let source = &mut *cx.source.borrow_mut();
            let read = estimate(t, &access, source)?;
            let all = estimate(t, &Access::Range(std::ops::Bound::Unbounded, std::ops::Bound::Unbounded), source)?.max(1.0);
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
            let rows = if p.group.as_ref().is_some_and(|g| g.keys.is_empty()) { 1.0 } else { rows };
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

/// Koszt dołączenia węzła do `rows` wierszy złożonych z węzłów `joined` i liczba wierszy po tym.
fn step(leaf: &Leaf, joined: &[&Leaf], conditions: &[Condition], rows: f64) -> (f64, f64) {
    let within = |l: &Leaf, c: &usize| (l.base..l.base + l.node.width).contains(c);
    let known = |c: &usize| joined.iter().any(|l| within(l, c));
    let (mut equal, mut hash, mut other) = (Vec::new(), false, false);
    for c in conditions.iter().filter(|c| c.columns.iter().any(|c| within(leaf, c)) && c.columns.iter().all(|c| within(leaf, c) || known(c))) {
        let Some([a, b]) = &c.sides else {
            other = true;
            continue;
        };
        for (own, far) in [(a, b), (b, a)] {
            if !own.1.is_empty() && own.1.iter().all(|c| within(leaf, c)) && far.1.iter().all(known) {
                hash = true;
                equal.extend(own.0.map(|c| c - leaf.base));
            }
        }
    }
    let passing = leaf.rows / leaf.total.max(1.0);
    if let NodeKind::Table(t) = &leaf.node.kind
        && let Some((_, unique)) = lookup_path(t, &equal)
    {
        let each = if unique { 1.0 } else { leaf.total.min(ROWS_PER_KEY) };
        return (rows * each * LOOKUP_COST, rows * each * passing);
    }
    if hash {
        return (leaf.read * 2.0 + rows, rows.max(leaf.rows));
    }
    (leaf.read + rows * leaf.rows, rows * leaf.rows * if other { 0.33 } else { 1.0 })
}

/// Lepsza kolejność tabel albo `None`, gdy obecna wystarcza.
pub fn reorder(node: &Node, cx: &Cx) -> Result<Option<Node>> {
    let NodeKind::Join(j) = &node.kind else { return Ok(None) };
    if j.kind != JoinKind::Inner || j.lateral() {
        let (left, right) = (reorder(&j.left, cx)?, reorder(&j.right, cx)?);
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
    let (mut nodes, mut conditions) = (Vec::new(), Vec::new());
    flatten(node, 0, true, &mut nodes, &mut conditions);
    let inner = nodes.iter().map(|(n, _)| reorder(n, cx)).collect::<Result<Vec<_>>>()?;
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
                Bound::Compare(BinOp::Eq, a, b) if !e.has_subquery() => Some([side(a), side(b)]),
                _ => None,
            },
        })
        .collect();

    // dla każdej tabeli początkowej: zawsze dokładamy najtańszą z pozostałych
    let mut order: Vec<usize> = (0..leaves.len()).collect();
    if !conditions.iter().any(Bound::is_volatile) {
        let original = cost(&leaves, &described, &order);
        let mut best = original;
        let mut starts = order.clone();
        starts.sort_by(|a, b| leaves[*a].rows.total_cmp(&leaves[*b].rows));
        for start in starts.into_iter().take(8) {
            let mut picked = vec![start];
            let mut rows = leaves[start].rows;
            while picked.len() < leaves.len() {
                let joined: Vec<&Leaf> = picked.iter().map(|&i| &leaves[i]).collect();
                let rest = (0..leaves.len()).filter(|i| !picked.contains(i));
                let next = rest.map(|i| (i, step(&leaves[i], &joined, &described, rows)));
                let Some((i, (_, after))) = next.min_by(|a, b| (a.1.0 + a.1.1).total_cmp(&(b.1.0 + b.1.1))) else { break };
                picked.push(i);
                rows = after;
            }
            let total = cost(&leaves, &described, &picked);
            // szacunki są zgrubne, więc zmieniamy kolejność dopiero przy wyraźnym zysku
            if total < best && total * 2.0 < original {
                best = total;
                order = picked;
                changed = true;
            }
        }
    }
    Ok(changed.then(|| rebuild(node, &leaves, inner, conditions, &order)))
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

/// Składa grupę w podanej kolejności. Każdy warunek trafia do pierwszego JOIN-a, który ma już
/// wszystkie jego kolumny.
fn rebuild(old: &Node, leaves: &[Leaf], mut inner: Vec<Option<Node>>, conditions: Vec<Bound>, order: &[usize]) -> Node {
    let mut output = vec![0; old.width];
    let mut waiting = conditions;
    let mut tree: Option<Node> = None;
    let mut width = 0;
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
        tree = Some(Node { width, filter: None, kind: NodeKind::Join(Box::new(join)) });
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

// ---------------------------------------------------------------- EXPLAIN

/// Opis wykonania zapytania, w układzie podobnym do PostgreSQL.
pub fn explain(plan: &SelectPlan, cx: &Cx) -> Result<Vec<String>> {
    let mut out = Vec::new();
    describe(plan, 0, cx, &mut out)?;
    Ok(out)
}

fn line(out: &mut Vec<String>, depth: usize, text: String) {
    out.push(match depth {
        0 => text,
        d => format!("{}->  {text}", " ".repeat(6 * d - 4)),
    });
}

fn describe(plan: &SelectPlan, mut depth: usize, cx: &Cx, out: &mut Vec<String>) -> Result<()> {
    let from = match &plan.from {
        Some(f) => Some(reorder(f, cx)?.unwrap_or_else(|| f.clone())),
        None => None,
    };
    let mut hint = Wanted::default();
    let sorted = match &from {
        Some(Node { kind: NodeKind::Table(t), filter, .. }) if plan.group.is_none() && plan.windows.is_empty() && !plan.order.is_empty() => {
            let limit = row_count(plan.limit.as_ref(), cx, "LIMIT", "2201W")?;
            let offset = row_count(plan.offset.as_ref(), cx, "OFFSET", "2201X")?.unwrap_or(0);
            hint = wanted(plan, limit, offset);
            cx.choose(t, filter.as_ref(), hint)?.sorted
        }
        _ => false,
    };
    let steps = [
        (plan.limit.is_some() || plan.offset.is_some(), "Limit"),
        (plan.distinct, "Unique"),
        (!plan.order.is_empty() && !sorted, "Sort"),
        (!plan.windows.is_empty(), "WindowAgg"),
        (plan.group.as_ref().is_some_and(|g| !g.keys.is_empty()), "HashAggregate"),
        (plan.group.as_ref().is_some_and(|g| g.keys.is_empty()), "Aggregate"),
    ];
    for (_, name) in steps.iter().filter(|s| s.0) {
        line(out, depth, name.to_string());
        depth += 1;
    }
    match &from {
        Some(n) => describe_node(n, depth, None, hint, cx, out)?,
        None => line(out, depth, "Result".into()),
    }
    let mut own = SelectPlan { from: None, ..plan.clone() };
    let mut nested = Vec::new();
    own.each_expr(&mut |e| subqueries(e, &mut nested));
    describe_subqueries(nested, depth, cx, out)
}

fn subqueries(e: &Bound, out: &mut Vec<Subquery>) {
    let found = std::cell::RefCell::new(Vec::new());
    e.any(&|e| {
        if let Bound::Subquery(q) = e {
            found.borrow_mut().push((**q).clone());
        }
        false
    });
    out.append(&mut found.into_inner());
}

fn describe_subqueries(list: Vec<Subquery>, depth: usize, cx: &Cx, out: &mut Vec<String>) -> Result<()> {
    for q in list {
        let kind = match q.kind {
            SubqueryKind::Exists => "EXISTS",
            SubqueryKind::Scalar => "scalar",
            SubqueryKind::Compare { .. } => "IN/ANY/ALL",
            SubqueryKind::Array(_) => "ARRAY",
        };
        let when = if q.outer.is_empty() { "once" } else { "for each row" };
        line(out, depth + 1, format!("SubPlan ({kind}, {when})"));
        describe(&q.plan, depth + 2, cx, out)?;
    }
    Ok(())
}

/// `joined` = kolumny, po których JOIN szuka wierszy tej tabeli.
fn describe_node(n: &Node, depth: usize, joined: Option<&[usize]>, hint: Wanted, cx: &Cx, out: &mut Vec<String>) -> Result<()> {
    match &n.kind {
        NodeKind::Table(t) => line(out, depth, describe_table(t, n.filter.as_ref(), joined, hint, cx)?),
        NodeKind::Rows(rows) => line(out, depth, format!("Values Scan  (rows={})", rows.len())),
        NodeKind::Select(p) => {
            line(out, depth, "Subquery Scan".into());
            describe(p, depth + 1, cx, out)?;
        }
        NodeKind::LateralSelect(p) => {
            line(out, depth, "Subquery Scan (lateral)".into());
            describe(p, depth + 1, cx, out)?;
        }
        NodeKind::Set(s) => {
            let name = match s.kind {
                SetKind::Union => "Append",
                SetKind::Intersect => "SetOp Intersect",
                SetKind::Except => "SetOp Except",
            };
            line(out, depth, format!("{name}{}", if s.all { "" } else { " (distinct)" }));
            s.inputs.iter().try_for_each(|i| describe(&i.0, depth + 1, cx, out))?;
        }
        NodeKind::Recursive(r) => {
            line(out, depth, "Recursive Union".into());
            r.base.iter().chain([&r.step]).try_for_each(|i| describe(&i.0, depth + 1, cx, out))?;
        }
        NodeKind::Working(_) => line(out, depth, "WorkTable Scan".into()),
        NodeKind::Function(f) => line(out, depth, format!("Function Scan on {}", f.name)),
        NodeKind::Cte(c) => {
            let name = format!("CTE Scan on {}", c.name);
            // liczone raz, więc i opisane raz
            let known = out.iter().any(|l| l.trim_start_matches([' ', '-', '>']) == name);
            line(out, depth, name);
            if !known {
                describe(&c.plan, depth + 1, cx, out)?;
            }
        }
        NodeKind::Join(j) => {
            let columns: Vec<usize> = j.keys.iter().filter_map(|k| if let Bound::Column(c) = k.1 { Some(c) } else { None }).collect();
            let lookup = match (&j.right.kind, j.kind) {
                (NodeKind::Table(t), JoinKind::Inner | JoinKind::Left) => lookup_path(t, &columns).is_some(),
                _ => false,
            };
            let name = if lookup || j.keys.is_empty() || j.lateral() { "Nested Loop" } else { "Hash Join" };
            let kind = match j.kind {
                JoinKind::Inner => "",
                JoinKind::Left => " (left)",
                JoinKind::Right => " (right)",
                JoinKind::Full => " (full)",
            };
            line(out, depth, format!("{name}{kind}"));
            describe_node(&j.left, depth + 1, None, hint, cx, out)?;
            describe_node(&j.right, depth + 1, lookup.then_some(&columns[..]), hint, cx, out)?;
            let mut nested = Vec::new();
            j.on.iter().for_each(|e| subqueries(e, &mut nested));
            describe_subqueries(nested, depth, cx, out)?;
        }
    }
    let mut nested = Vec::new();
    n.filter.iter().for_each(|e| subqueries(e, &mut nested));
    describe_subqueries(nested, depth, cx, out)
}

fn describe_table(t: &Arc<Table>, filter: Option<&Bound>, joined: Option<&[usize]>, hint: Wanted, cx: &Cx) -> Result<String> {
    // wartości z lewej strony JOIN-a lub z zapytania zewnętrznego poznamy dopiero w trakcie
    let mut later = joined.map(<[usize]>::to_vec).unwrap_or_default();
    let mut parts = Vec::new();
    filter.iter().for_each(|f| conjuncts(f, &mut parts));
    for p in parts {
        let Bound::Compare(BinOp::Eq, a, b) = p else { continue };
        for (own, far) in [(a, b), (b, a)] {
            let outer = far.any(&|e| matches!(e, Bound::Outer(..))) && !far.any(&|e| matches!(e, Bound::Column(_)));
            if let (Bound::Column(c), true) = (&**own, outer) {
                later.push(*c);
            }
        }
    }
    if let Some((name, unique)) = lookup_path(t, &later) {
        return Ok(format!("Index Scan using {name} on {}{}", t.name, if unique { "  (rows=1)" } else { "" }));
    }
    let Choice { access, reverse, .. } = cx.choose(t, filter, hint)?;
    let back = if reverse { " Backward" } else { "" };
    let rows = estimate(t, &access, &mut *cx.source.borrow_mut())?.round();
    let whole = || Ok::<_, crate::error::Error>(estimate(t, &Access::Range(std::ops::Bound::Unbounded, std::ops::Bound::Unbounded), &mut *cx.source.borrow_mut())?.round());
    Ok(match &access {
        Access::Index { index, .. } => format!("Index Scan{back} using {} on {}  (rows={rows})", t.indexes[*index].name, t.name),
        Access::Gin { index, .. } => format!("Bitmap Index Scan using {} on {}  (rows={rows})", t.indexes[*index].name, t.name),
        Access::Hnsw { index, .. } => format!("Index Scan using {} on {}  (rows={rows})", t.indexes[*index].name, t.name),
        Access::Range(..) if !reverse && rows >= whole()? => format!("Seq Scan on {}  (rows={rows})", t.name),
        _ => format!("Index Scan{back} using {} on {}  (rows={rows})", t.pk_name, t.name),
    })
}
