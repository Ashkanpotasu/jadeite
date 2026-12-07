//! Planowanie SELECT: FROM staje się drzewem [`Node`], a warunki trafiają jak najniżej w tym
//! drzewie (im wcześniej odpadnie wiersz, tym mniej pracy wyżej). Kolejność JOIN-ów jest na
//! razie taka, jak zapisano w SQL.

use std::cell::{OnceCell, RefCell};
use std::sync::Arc;

use super::access::conjuncts;
use super::ast::*;
use super::catalog::{Column, Table};
use super::exec::ColumnInfo;
use super::expr::{self, Aggregate, Binder, Bound, Lookup, Merged, ScopeTable, Typed, coerce, common_type, comparable, eval};
use super::types::{DataType, Value, cast, parse_text};
use crate::error::{Error, Result, sql_err, sql_err_at};

#[derive(Debug, Clone)]
pub struct SortKey {
    pub expr: Bound,
    pub desc: bool,
    pub nulls_first: bool,
}

#[derive(Debug, Clone)]
pub struct GroupPlan {
    pub keys: Vec<Bound>,
    /// Ile pierwszych kluczy naprawdę rozróżnia grupy. Dalsze to kolumny zależne od klucza
    /// głównego tabeli: w grupie mają jedną wartość, więc wystarczy ją zapamiętać.
    pub distinct_keys: usize,
    pub aggregates: Vec<Aggregate>,
    pub having: Option<Bound>,
}

#[derive(Debug, Clone)]
pub struct SelectPlan {
    /// `None` = SELECT bez FROM: jeden pusty wiersz.
    pub from: Option<Node>,
    /// Warunek bez FROM (z FROM warunki są w węzłach).
    pub filter: Option<Bound>,
    pub group: Option<Box<GroupPlan>>,
    pub items: Vec<Bound>,
    pub distinct: bool,
    pub order: Vec<SortKey>,
    pub limit: Option<u64>,
    pub offset: u64,
}

/// Źródło wierszy. Wyrażenia numerują kolumny od początku wiersza swojego węzła.
#[derive(Debug, Clone)]
pub struct Node {
    /// Liczba kolumn.
    pub width: usize,
    /// Warunek sprawdzany na gotowym wierszu węzła.
    pub filter: Option<Bound>,
    pub kind: NodeKind,
}

#[derive(Debug, Clone)]
pub enum NodeKind {
    Table(Arc<Table>),
    /// Tabela systemowa: gotowe wiersze.
    Rows(Arc<Vec<Vec<Value>>>),
    Select(Arc<SelectPlan>),
    Join(Box<Join>),
}

#[derive(Debug, Clone)]
pub struct Join {
    pub kind: JoinKind,
    pub left: Node,
    pub right: Node,
    /// Warunek złączenia na wierszu lewa + prawa strona.
    pub on: Option<Bound>,
    /// Równości z `on`: wyrażenie na lewym wierszu = wyrażenie na prawym.
    pub keys: Vec<(Bound, Bound)>,
}

/// Dokłada warunek przez AND.
fn add(slot: &mut Option<Bound>, e: Bound) {
    *slot = Some(match slot.take() {
        None => e,
        Some(Bound::And(mut list)) => {
            list.push(e);
            Bound::And(list)
        }
        Some(old) => Bound::And(vec![old, e]),
    });
}

/// Rozbija warunek na części połączone AND.
fn split(e: Bound) -> Vec<Bound> {
    let mut parts = Vec::new();
    conjuncts(&e, &mut parts);
    parts.into_iter().cloned().collect()
}

fn shift(mut e: Bound, by: usize) -> Bound {
    if by > 0 {
        e.map_columns(0, &mut |c| Bound::Column(c - by));
    }
    e
}

/// Której strony JOIN-a dotyczy warunek.
#[derive(PartialEq)]
enum Side {
    Left,
    Right,
    Both,
}

fn side(e: &Bound, left: usize) -> Side {
    let mut columns = Vec::new();
    e.columns(&mut columns);
    match e.is_volatile() {
        true => Side::Both,
        false if columns.iter().all(|c| *c < left) => Side::Left,
        false if columns.iter().all(|c| *c >= left) => Side::Right,
        false => Side::Both,
    }
}

impl Node {
    /// Dokłada warunek z WHERE – tak nisko, jak wolno. Strona JOIN-a uzupełniana NULL-ami musi
    /// zostać nietknięta, bo warunek sprawdza się dopiero po uzupełnieniu.
    fn add_filter(&mut self, e: Bound) {
        if let NodeKind::Join(j) = &mut self.kind {
            match (side(&e, j.left.width), j.kind) {
                (Side::Left, JoinKind::Inner | JoinKind::Left) => return j.left.add_filter(e),
                (Side::Right, JoinKind::Inner | JoinKind::Right) => return j.right.add_filter(shift(e, j.left.width)),
                (Side::Both, JoinKind::Inner) if !e.is_volatile() => return add(&mut j.on, e),
                _ => {}
            }
        }
        add(&mut self.filter, e);
    }

    /// Wybiera równości, po których można szukać pasujących wierszy.
    fn find_keys(&mut self) {
        let NodeKind::Join(j) = &mut self.kind else { return };
        j.left.find_keys();
        j.right.find_keys();
        let mut parts = Vec::new();
        j.on.iter().for_each(|on| conjuncts(on, &mut parts));
        let width = j.left.width;
        for p in parts {
            let Bound::Compare(BinOp::Eq, a, b) = p else { continue };
            if p.has_subquery() {
                continue;
            }
            j.keys.extend(match (side(a, width), side(b, width)) {
                (Side::Left, Side::Right) => Some(((**a).clone(), shift((**b).clone(), width))),
                (Side::Right, Side::Left) => Some(((**b).clone(), shift((**a).clone(), width))),
                _ => None,
            });
        }
    }

    fn each_expr(&mut self, f: &mut dyn FnMut(&mut Bound)) {
        self.filter.iter_mut().for_each(&mut *f);
        match &mut self.kind {
            NodeKind::Table(_) | NodeKind::Rows(_) => {}
            NodeKind::Select(p) => {
                // podzapytanie w FROM widzi te same zapytania zewnętrzne, co całe zapytanie
                if !p.outer_columns().is_empty() {
                    Arc::make_mut(p).each_expr(f);
                }
            }
            NodeKind::Join(j) => {
                j.on.iter_mut().for_each(&mut *f);
                for (l, r) in &mut j.keys {
                    f(l);
                    f(r);
                }
                j.left.each_expr(f);
                j.right.each_expr(f);
            }
        }
    }
}

impl SelectPlan {
    /// Odwiedza wyrażenia planu (wnętrza FROM-podzapytań tylko, gdy zależą od zewnętrznych).
    pub fn each_expr(&mut self, f: &mut dyn FnMut(&mut Bound)) {
        self.items.iter_mut().chain(&mut self.filter).for_each(&mut *f);
        self.order.iter_mut().for_each(|o| f(&mut o.expr));
        if let Some(g) = &mut self.group {
            g.keys.iter_mut().chain(&mut g.having).for_each(&mut *f);
            g.aggregates.iter_mut().filter_map(|a| a.arg.as_mut()).for_each(&mut *f);
        }
        if let Some(n) = &mut self.from {
            n.each_expr(f);
        }
    }

    /// Użyte kolumny zapytań zewnętrznych: (poziom od 1, numer).
    pub fn outer_columns(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        self.clone().each_expr(&mut |e| e.outer_columns(&mut out));
        out.sort_unstable();
        out.dedup();
        out
    }
}

// ---------------------------------------------------------------- FROM

/// Liść FROM znaleziony w katalogu.
struct Leaf<'s> {
    visible: &'s str,
    table: Arc<Table>,
    kind: NodeKind,
    pos: usize,
}

/// Wspólne dane analizy jednego SELECT.
#[derive(Clone, Copy)]
struct Context<'a> {
    session: &'a (dyn Lookup + 'a),
    params: &'a [Value],
    now: &'a OnceCell<i64>,
    outer: Option<&'a Binder<'a>>,
}

impl<'a> Context<'a> {
    fn binder<'b>(&'b self, tables: &'b [ScopeTable<'b>], merged: &'b [Merged]) -> Binder<'b> {
        Binder { tables, merged, outer: self.outer, ..Binder::plain(self.params, self.now, Some(self.session)) }
    }

    /// Kolumna z USING po jednej stronie JOIN-a.
    fn using(&self, n: &Name, tables: &[ScopeTable], merged: &[Merged]) -> Result<Typed> {
        let b = Binder { outer: None, ..self.binder(tables, merged) };
        b.column(None, n).map_err(|e| match e {
            Error::Sql(s) if s.code == "42703" => {
                sql_err_at("42703", format!("column \"{}\" specified in USING clause does not exist", n.text), n.pos)
            }
            e => e,
        })
    }

    fn table<'s>(&self, t: &'s TableRef) -> Result<Leaf<'s>> {
        let visible = t.alias.as_deref().unwrap_or(&t.name.text);
        let (table, kind) = if t.system {
            let (table, rows) = self.session.system(&t.name)?;
            (Arc::new(table), NodeKind::Rows(Arc::new(rows)))
        } else {
            let table = self.session.table(&t.name)?;
            (table.clone(), NodeKind::Table(table))
        };
        Ok(Leaf { visible, table, kind, pos: t.name.pos })
    }

    /// Tabele z FROM, od lewej do prawej.
    fn leaves<'s>(&self, from: &'s From, out: &mut Vec<Leaf<'s>>) -> Result<()> {
        match from {
            From::Join { left, right, .. } => {
                self.leaves(left, out)?;
                self.leaves(right, out)
            }
            From::Table(t) => {
                out.push(self.table(t)?);
                Ok(())
            }
            From::Select { select: s, alias, columns: names } => {
                let (plan, columns) = select(self.session, self.params, self.now, self.outer, s, &[])?;
                let visible = alias.as_ref().map_or("", |a| &a.text);
                let pos = alias.as_ref().map_or(0, |a| a.pos);
                if names.len() > columns.len() {
                    let msg = format!("table \"{visible}\" has {} columns available but {} columns specified", columns.len(), names.len());
                    return Err(sql_err_at("42P10", msg, pos));
                }
                let column = |(i, c): (usize, ColumnInfo)| Column {
                    name: names.get(i).map_or(c.name, |n| n.text.clone()),
                    ty: c.data_type,
                    not_null: false,
                    default: None,
                    identity: None,
                    sequence: None,
                };
                let columns = columns.into_iter().enumerate().map(column).collect();
                let table = Table::new(0, 0, visible.into(), columns, vec![], String::new(), vec![], vec![]);
                out.push(Leaf { visible, table: Arc::new(table), kind: NodeKind::Select(Arc::new(plan)), pos });
                Ok(())
            }
        }
    }

    /// Buduje drzewo. `tables` to wszystkie tabele zapytania, `next` – numer pierwszej tabeli
    /// tego fragmentu. ON widzi tylko tabele ze swojego JOIN-a.
    fn node(&self, from: &From, tables: &[ScopeTable], kinds: &mut Vec<NodeKind>, next: &mut usize) -> Result<(Node, Vec<Merged>)> {
        let From::Join { left, right, kind, on } = from else {
            let width = tables[*next].table.columns.len();
            *next += 1;
            return Ok((Node { width, filter: None, kind: kinds.remove(0) }, Vec::new()));
        };
        let first = *next;
        let (left, left_merged) = self.node(left, tables, kinds, next)?;
        let middle = *next;
        let (right, right_merged) = self.node(right, tables, kinds, next)?;
        let base = tables[first].offset;
        let mut conditions = Vec::new();
        let mut merged = Vec::new();
        let (mut left_merged, mut right_merged) = (left_merged, right_merged);
        if let JoinOn::Using(names) = on {
            for n in names {
                let l = self.using(n, &tables[first..middle], &left_merged)?;
                let r = self.using(n, &tables[middle..*next], &right_merged)?;
                let (l, r) = comparable("=", l, r).map_err(|e| e.or_at(n.pos))?;
                conditions.push(Bound::Compare(BinOp::Eq, Box::new(l.0.clone()), Box::new(r.0.clone())));
                let mut hides = Vec::new();
                l.0.columns(&mut hides);
                r.0.columns(&mut hides);
                for m in [&mut left_merged, &mut right_merged] {
                    if let Some(i) = m.iter().position(|m| m.name == n.text) {
                        hides.extend(m.remove(i).hides);
                    }
                }
                let (mut both, ty) = common_type(vec![l, r], "JOIN/USING")?;
                let expr = match kind {
                    JoinKind::Inner | JoinKind::Left => both.swap_remove(0),
                    JoinKind::Right => both.swap_remove(1),
                    JoinKind::Full => Bound::Coalesce(both),
                };
                merged.push(Merged { name: n.text.clone(), expr, ty, hides, before: base });
            }
        }
        merged.append(&mut left_merged);
        merged.append(&mut right_merged);
        if let JoinOn::On(e) = on {
            conditions.extend(split(self.binder(&tables[first..*next], &merged).boolean(e, "JOIN/ON")?));
        }
        let mut j = Join { kind: *kind, left, right, on: None, keys: Vec::new() };
        for e in conditions.into_iter().map(|e| shift(e, base)) {
            match (side(&e, j.left.width), j.kind) {
                (Side::Left, JoinKind::Inner | JoinKind::Right) => j.left.add_filter(e),
                (Side::Right, JoinKind::Inner | JoinKind::Left) => j.right.add_filter(shift(e, j.left.width)),
                _ => add(&mut j.on, e),
            }
        }
        Ok((Node { width: j.left.width + j.right.width, filter: None, kind: NodeKind::Join(Box::new(j)) }, merged))
    }
}

// ---------------------------------------------------------------- SELECT

/// Nazwa kolumny wyniku bez aliasu (reguły PostgreSQL).
fn output_name(e: &Expr) -> String {
    match e {
        Expr::Column { name, .. } => name.text.clone(),
        Expr::Call { name, .. } => name.clone(),
        Expr::Boolean(_) => "bool".into(),
        Expr::Case { .. } => "case".into(),
        Expr::Exists(_) => "exists".into(),
        Expr::Scalar(s, _) => match s.items.first() {
            Some(SelectItem::Expr { expr, alias }) => alias.clone().unwrap_or_else(|| output_name(expr)),
            _ => "?column?".into(),
        },
        Expr::Cast { expr, to, .. } => match output_name(expr) {
            n if n == "?column?" => to.internal_name().into(),
            n => n,
        },
        _ => "?column?".into(),
    }
}

/// Lista wyników (SELECT, RETURNING): wyrażenia i opisy kolumn. `targets` = typy kolumn, do
/// których trafi wynik (INSERT ... SELECT) – przejmuje je literał bez typu.
pub fn bind_items(b: &Binder, list: &[SelectItem], targets: &[DataType]) -> Result<(Vec<Bound>, Vec<ColumnInfo>)> {
    let mut items = Vec::new();
    let mut columns = Vec::new();
    for item in list {
        match item {
            SelectItem::All { table: q, pos } => {
                let one;
                let tables = match q {
                    None => b.tables,
                    Some(q) => {
                        one = [*b.qualified(q).ok_or_else(|| b.no_table(q))?];
                        &one[..]
                    }
                };
                if tables.is_empty() {
                    return Err(sql_err_at("42601", "SELECT * with no tables specified is not valid", *pos));
                }
                let merged = if q.is_none() { b.merged } else { &[] };
                for t in tables {
                    for m in merged.iter().filter(|m| m.before == t.offset) {
                        items.push(m.expr.clone());
                        columns.push(ColumnInfo { name: m.name.clone(), data_type: m.ty });
                    }
                    for (i, c) in t.table.columns.iter().enumerate() {
                        if !merged.iter().any(|m| m.hides.contains(&(t.offset + i))) {
                            items.push(Bound::Column(t.offset + i));
                            columns.push(ColumnInfo { name: c.name.clone(), data_type: c.ty });
                        }
                    }
                }
            }
            SelectItem::Expr { expr: e, alias } => {
                let mut bound = b.bind(e)?;
                if let Some(t) = targets.get(items.len()) {
                    bound = coerce(bound, *t)?;
                }
                let (bound, data_type) = expr::output(bound)?;
                items.push(bound);
                columns.push(ColumnInfo { name: alias.clone().unwrap_or_else(|| output_name(e)), data_type });
            }
        }
    }
    Ok((items, columns))
}

/// Wartość LIMIT lub OFFSET; NULL = brak.
fn row_count(params: &[Value], now: &OnceCell<i64>, e: Option<&Expr>, what: &str, code: &'static str) -> Result<Option<u64>> {
    let Some(e) = e else { return Ok(None) };
    let n = Binder::plain(params, now, None).bind(e).map_err(|err| match err {
        Error::Sql(s) if s.code == "42703" => sql_err("42P10", format!("argument of {what} must not contain variables")),
        err => err,
    })?;
    let v = match n {
        (Bound::Const(Value::Null), _) => return Ok(None),
        (Bound::Const(Value::Text(s)), expr::Ty::Unknown) => parse_text(&s, DataType::BigInt)?,
        n => {
            let (e, t) = expr::output(n)?;
            if !t.is_number() {
                return Err(sql_err("42804", format!("argument of {what} must be type bigint, not type {}", t.base_name())));
            }
            cast(eval(&e, &[], None)?.into_owned(), DataType::BigInt, false)?
        }
    };
    match v.as_i64() {
        None => Ok(None),
        Some(n) => u64::try_from(n).map(Some).map_err(|_| sql_err(code, format!("{what} must not be negative"))),
    }
}

/// Plan zapytania i opis kolumn wyniku. `outer` = zapytanie, w którym to jest podzapytaniem.
pub fn select<'a>(
    session: &'a (dyn Lookup + 'a),
    params: &'a [Value],
    now: &'a OnceCell<i64>,
    outer: Option<&'a Binder<'a>>,
    s: &Select,
    targets: &[DataType],
) -> Result<(SelectPlan, Vec<ColumnInfo>)> {
    let cx = Context { session, params, now, outer };
    let f = match &s.from {
        None => return cx.select(s, targets, &[], &[], None),
        // najczęstszy przypadek bez list na stercie: alokacje są tu droższe niż reszta analizy
        Some(From::Table(t)) => {
            let leaf = cx.table(t)?;
            let node = Node { width: leaf.table.columns.len(), filter: None, kind: leaf.kind };
            return cx.select(s, targets, &[ScopeTable { visible: leaf.visible, table: &leaf.table, offset: 0 }], &[], Some(node));
        }
        Some(f) => f,
    };
    let mut leaves = Vec::new();
    cx.leaves(f, &mut leaves)?;
    let mut tables: Vec<ScopeTable> = Vec::with_capacity(leaves.len());
    let mut kinds = Vec::with_capacity(leaves.len());
    let mut offset = 0;
    for Leaf { visible, table, kind, pos } in &mut leaves {
        if !visible.is_empty() && tables.iter().any(|t| t.visible == *visible) {
            return Err(sql_err_at("42712", format!("table name \"{visible}\" specified more than once"), *pos));
        }
        tables.push(ScopeTable { visible, table, offset });
        kinds.push(std::mem::replace(kind, NodeKind::Rows(Arc::default())));
        offset += table.columns.len();
    }
    let (node, merged) = cx.node(f, &tables, &mut kinds, &mut 0)?;
    cx.select(s, targets, &tables, &merged, Some(node))
}

impl Context<'_> {
    /// Reszta zapytania, gdy FROM jest już znane.
    fn select(&self, s: &Select, targets: &[DataType], tables: &[ScopeTable], merged: &[Merged], mut from: Option<Node>) -> Result<(SelectPlan, Vec<ColumnInfo>)> {
        let Context { session, params, now, outer } = *self;
        let aggregates = RefCell::default();
        let where_b = Binder { tables, merged, outer, ..Binder::plain(params, now, Some(session)) };
        let b = Binder { aggregates: Some(&aggregates), ..where_b };
        let (mut items, columns) = bind_items(&b, &s.items, targets)?;
        let mut filter = s.filter.as_ref().map(|f| where_b.boolean(f, "WHERE")).transpose()?;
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
        let limit = row_count(params, now, s.limit.as_ref(), "LIMIT", "2201W")?;
        let offset = row_count(params, now, s.offset.as_ref(), "OFFSET", "2201X")?.unwrap_or(0);

        let mut group = None;
        if !s.group.is_empty() || !aggregates.is_empty() || having.is_some() {
            let distinct_keys = keys.len();
            for t in tables {
                let key = &t.table.primary_key;
                if !key.is_empty() && key.iter().all(|c| keys.contains(&Bound::Column(t.offset + c))) {
                    for c in (0..t.table.columns.len()).map(|c| Bound::Column(t.offset + c)) {
                        if !keys.contains(&c) {
                            keys.push(c);
                        }
                    }
                }
            }
            for e in items.iter_mut().chain(&mut having).chain(order.iter_mut().map(|o| &mut o.expr)) {
                e.over_groups(&keys).map_err(|c| {
                    let t = tables.iter().rev().find(|t| t.offset <= c);
                    let name = t.map_or(String::new(), |t| format!("{}.{}", t.visible, t.table.columns[c - t.offset].name));
                    let msg = format!("column \"{name}\" must appear in the GROUP BY clause or be used in an aggregate function");
                    sql_err("42803", msg)
                })?;
            }
            group = Some(Box::new(GroupPlan { keys, distinct_keys, aggregates, having }));
        }
        if let Some(node) = &mut from {
            match (&node.kind, filter.take()) {
                (NodeKind::Join(_), Some(f)) => split(f).into_iter().for_each(|e| node.add_filter(e)),
                (_, f) => node.filter = f,
            }
            node.find_keys();
        }
        Ok((SelectPlan { from, filter, group, items, distinct: s.distinct, order, limit, offset }, columns))
    }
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
                && (what == "ORDER BY" || !b.has_column(&name.text)) =>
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
