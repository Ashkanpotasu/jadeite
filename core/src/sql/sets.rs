//! UNION / INTERSECT / EXCEPT, VALUES i WITH (także rekurencyjne).
//!
//! Każde zapytanie złożone zamienia się w zwykły SELECT, który czyta z jednego węzła
//! ([`NodeKind::Set`], [`NodeKind::Cte`]), więc ORDER BY i LIMIT działają bez osobnego kodu.

use std::cell::{Cell, RefCell};
use crate::sync::atomic::{AtomicUsize, Ordering};
use crate::sync::{Arc, Mutex};

use super::ast::*;
use super::catalog::{Column, Table};
use super::collation::{Collation, Derivation};
use super::exec::ColumnInfo;
use super::expr::{Bound, ScopeTable, TableRow, Ty, coerce, common_type, typed};
use super::explain;
use super::plan::{self, Context, Node, NodeKind, SelectPlan, select};
use super::run::CteRows;
use super::types::{DataType, Value};
use crate::error::{Result, sql_err, sql_err_at};

/// Najwyższy łańcuch zapytań WITH korzystających jedno z drugiego (w jednostkach
/// zagnieżdżenia z parsera) – ochrona stosu.
const MAX_CHAIN: usize = 150;

/// Jedno z łączonych zapytań i rzutowania na wspólne typy kolumn.
pub type Input = (Arc<SelectPlan>, Option<Vec<Bound>>);

#[derive(Debug, Clone)]
pub struct SetPlan {
    pub kind: SetKind,
    pub all: bool,
    pub inputs: Vec<Input>,
    pub collations: Vec<Collation>,
}

/// `WITH RECURSIVE`: najpierw `base`, potem `step` na wierszach z poprzedniego kroku, aż nic
/// nowego nie powstanie.
#[derive(Debug, Clone)]
pub struct Recursive {
    /// Numer, pod którym `step` znajduje wiersze poprzedniego kroku ([`NodeKind::Working`]).
    pub id: usize,
    pub all: bool,
    pub base: Vec<Input>,
    pub step: Input,
    /// Sortowania kolumn do wykrywania powtórzeń (puste przy UNION ALL).
    pub collations: Vec<Collation>,
}

/// Zapytanie z WITH liczone raz, choć czytane w kilku miejscach.
pub struct Cte {
    pub name: String,
    pub plan: Arc<SelectPlan>,
    /// Jak [`SelectPlan::outer_columns`] i [`SelectPlan::is_volatile`]. Zapamiętane, bo przy
    /// łańcuchu WITH używających się po kilka razy liczenie od nowa rosłoby wykładniczo.
    pub outer: Vec<(usize, usize)>,
    pub volatile: bool,
    /// Wiersze policzone do tej pory – tylko tyle, ile ktoś już przeczytał. Wspólne dla odwołań z różnych poziomów podzapytań.
    pub rows: SharedRows,
}

pub type SharedRows = Arc<Mutex<CteRows>>;

impl Cte {
    pub fn new(name: String, plan: Arc<SelectPlan>) -> Cte {
        Cte::with_rows(name, plan, SharedRows::default())
    }

    pub fn with_rows(name: String, plan: Arc<SelectPlan>, rows: SharedRows) -> Cte {
        Cte { name, outer: plan.outer_columns(), volatile: plan.is_volatile(), plan, rows }
    }
}

impl std::fmt::Debug for Cte {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Cte({})", self.name)
    }
}

/// Nazwy z WITH widoczne w zapytaniu.
#[derive(Default)]
pub struct Ctes<'a> {
    defs: RefCell<Vec<(String, Def)>>,
    parent: Option<&'a Ctes<'a>>,
    /// To tabele przejściowe wyzwalacza, nie nazwy z WITH.
    transitions: bool,
}

#[derive(Clone)]
enum Def {
    /// `depth` = ile zapytań zewnętrznych widać z miejsca, w którym stoi ta lista WITH.
    Ready { table: Arc<Table>, kind: NodeKind, height: usize, depth: usize },
    /// Odwołanie zapytania rekurencyjnego do samego siebie.
    Working { id: usize, table: Arc<Table>, level: usize, used: usize },
    /// Nazwa jest zajęta, ale w tym miejscu nie wolno jej użyć.
    Forbidden(&'static str, &'static str),
}

impl Ctes<'_> {
    /// Tabele przejściowe wyzwalacza na tabeli `t`: zachowują się jak nazwy z listy WITH, która otacza każde zapytanie funkcji.
    pub fn transitions<'n>(t: &Table, list: impl Iterator<Item = (&'n str, Arc<Vec<Vec<Value>>>)>) -> Ctes<'static> {
        let scope = Ctes { transitions: true, ..Ctes::default() };
        for (name, rows) in list {
            let columns = t.columns.iter().map(|c| Column { not_null: false, default: None, generated: false, is_virtual: false, identity: None, sequence: None, ..c.clone() }).collect();
            let table = Arc::new(Table::new(0, 0, name.into(), columns, vec![], String::new(), vec![], vec![]));
            scope.set(name, Def::Ready { table, kind: NodeKind::Rows(rows), height: 0, depth: 0 });
        }
        scope
    }

    /// Czy to nazwa tabeli przejściowej (nie wolno jej zmieniać)?
    pub fn is_transition(&self, name: &str) -> bool {
        self.transitions && self.defs.borrow().iter().any(|d| d.0 == name) || self.parent.is_some_and(|p| p.is_transition(name))
    }

    fn set(&self, name: &str, def: Def) {
        let mut defs = self.defs.borrow_mut();
        match defs.iter_mut().find(|d| d.0 == name) {
            Some(d) => d.1 = def,
            None => defs.push((name.into(), def)),
        }
    }
}

/// Opis wyniku zapytania jako tabeli; `names` zastępują początkowe nazwy kolumn.
pub fn derived_with(visible: &str, names: &[Name], columns: Vec<ColumnInfo>, derivs: &[Derivation], pos: usize) -> Result<Arc<Table>> {
    derived(visible, names, columns, derivs, pos, false)
}

/// To samo dla zapytania z WITH (`with`), którego dotyczy inny komunikat.
fn derived(visible: &str, names: &[Name], columns: Vec<ColumnInfo>, derivs: &[Derivation], pos: usize, with: bool) -> Result<Arc<Table>> {
    if names.len() > columns.len() {
        let kind = if with { "WITH query" } else { "table" };
        let msg = format!("{kind} \"{visible}\" has {} columns available but {} columns specified", columns.len(), names.len());
        return Err(sql_err_at("42P10", msg, pos));
    }
    let column = |(i, c): (usize, ColumnInfo)| {
        let (collation_schema, collation_name, collation) = match derivs.get(i).map(|d| d.clone().into_implicit()) {
            Some(Derivation::Implicit(nc)) if c.data_type.is_collatable() => (Some(nc.schema.clone()), Some(nc.name.clone()), nc.collation.clone()),
            _ => (None, None, Collation::of_type(c.data_type)),
        };
        Column {
            name: names.get(i).map_or(c.name, |n| n.text.clone()),
            ty: c.data_type,
            not_null: false,
            default: None,
            generated: false,
            is_virtual: false,
            identity: None,
            sequence: None,
            collation_schema,
            collation_name,
            collation,
            enum_def: None,
            shape: derivs.get(i).and_then(|d| if let Derivation::Fields(s) = d { Some(s.clone()) } else { None }),
            comment: None,
            inherited: false,
            null_inherited: false,
            null_no_inherit: false,
        }
    };
    let columns = columns.into_iter().enumerate().map(column).collect();
    Ok(Arc::new(Table::new(0, 0, visible.into(), columns, vec![], String::new(), vec![], vec![])))
}

/// Nadaje typ kolumnie, która jest literałem bez typu.
fn retype(plan: &mut SelectPlan, i: usize, ty: DataType, d: &Derivation) -> Result<()> {
    plan.untyped.retain(|u| *u != i);
    if i < plan.item_derivations.len() {
        plan.item_derivations[i] = d.clone();
    }
    if matches!(plan.items[i], Bound::Const(_) | Bound::Param(_)) {
        plan.items[i] = coerce(typed(plan.items[i].clone(), Ty::Unknown), ty)?.0;
    } else if let Some(Node { kind: NodeKind::Set(s), .. }) = &mut plan.from {
        for (input, _) in &mut Arc::make_mut(s).inputs {
            retype(Arc::make_mut(input), i, ty, d)?;
        }
    }
    Ok(())
}

type Planned = (SelectPlan, Vec<ColumnInfo>);

/// Wiersze z RETURNING: opis kolumn, ich sortowania, wartości.
pub type Returned = (Vec<ColumnInfo>, Vec<Derivation>, Vec<Vec<Value>>);

/// Wszystko poza UNION ALL porównuje wiersze, więc typy kolumn muszą mieć równość i zgodne sortowania.
fn needs_equality(set: &SetOp, columns: &[ColumnInfo], derivs: &[Derivation]) -> Result<Vec<Collation>> {
    if !set.distinct() {
        return Ok(Vec::new());
    }
    columns.iter().try_for_each(|c| c.data_type.require(false))?;
    derivs.iter().map(|d| d.resolve(set.what)).collect()
}

/// Dopasowuje typy kolumn. Zwraca też numery kolumn, które wszędzie są literałami bez typu.
#[allow(clippy::type_complexity)]
fn unify(what: &str, distinct: bool, mut plans: Vec<Planned>) -> Result<(Vec<Input>, Vec<ColumnInfo>, Vec<Derivation>, Vec<usize>)> {
    let mut columns = plans[0].1.clone();
    if plans.iter().any(|p| p.1.len() != columns.len()) {
        return Err(sql_err("42601", match what {
            "VALUES" => "VALUES lists must all be the same length".to_string(),
            _ => format!("each {what} query must have the same number of columns"),
        }));
    }
    let mut untyped = Vec::new();
    let mut col_derivs = Vec::with_capacity(columns.len());
    for (i, c) in columns.iter_mut().enumerate() {
        let ty = |p: &Planned| if p.0.untyped.contains(&i) { Ty::Unknown } else { Ty::Is(p.1[i].data_type) };
        if plans.iter().all(|p| ty(p) == Ty::Unknown) {
            untyped.push(i);
            col_derivs.push(Derivation::None);
            continue;
        }
        c.data_type = common_type(plans.iter().map(|p| typed(Bound::Const(Value::Null), ty(p))).collect(), what)?.1;
        let deriv = if c.data_type.is_collatable() {
            let mut d = Derivation::None;
            for p in &plans {
                let pd = p.0.item_derivations.get(i).cloned().unwrap_or_else(|| Derivation::for_ty(ty(p)));
                d = if distinct { d.combine_strict(&pd)? } else { d.combine(&pd)? };
            }
            if d == Derivation::None { Derivation::Default } else { d }
        } else {
            Derivation::for_ty(Ty::Is(c.data_type))
        };
        for p in plans.iter_mut().filter(|p| p.0.untyped.contains(&i)) {
            retype(&mut p.0, i, c.data_type, &deriv)?;
            p.1[i].data_type = c.data_type;
        }
        col_derivs.push(deriv);
    }
    let input = |(plan, own): Planned| {
        let cast = |(i, (from, to)): (usize, (&ColumnInfo, &ColumnInfo))| match from.data_type == to.data_type {
            true => Bound::Column(i),
            false => Bound::Cast { expr: Box::new(Bound::Column(i)), to: to.data_type, explicit: false },
        };
        let same = own.iter().zip(&columns).all(|(a, b)| a.data_type == b.data_type);
        (Arc::new(plan), (!same).then(|| own.iter().zip(&columns).enumerate().map(cast).collect()))
    };
    Ok((plans.into_iter().map(input).collect(), columns.clone(), col_derivs, untyped))
}

/// Czy odwołanie rekurencyjne `id` stoi tam, gdzie PostgreSQL go zabrania (strona JOIN-a
/// uzupełniana NULL-ami, INTERSECT, EXCEPT)?
fn misplaced(n: &Node, id: usize, bad: bool) -> bool {
    let plan = |p: &SelectPlan, bad| p.from.as_ref().is_some_and(|n| misplaced(n, id, bad));
    match &n.kind {
        NodeKind::Working(w) => *w == id && bad,
        NodeKind::Select(p) | NodeKind::LateralSelect(p) => plan(p, bad),
        NodeKind::Set(s) => s.inputs.iter().any(|i| plan(&i.0, bad || s.kind != SetKind::Union)),
        NodeKind::Join(j) => {
            misplaced(&j.left, id, bad || matches!(j.kind, JoinKind::Right | JoinKind::Full))
                || misplaced(&j.right, id, bad || matches!(j.kind, JoinKind::Left | JoinKind::Full))
        }
        _ => false,
    }
}

/// Czy zapytanie, które czyta odwołanie rekurencyjne `id`, używa agregatów?
fn aggregated(p: &SelectPlan, id: usize) -> bool {
    /// (czyta bezpośrednio, agregat w podzapytaniu)
    fn node(n: &Node, id: usize) -> (bool, bool) {
        match &n.kind {
            NodeKind::Working(w) => (*w == id, false),
            NodeKind::Select(p) | NodeKind::LateralSelect(p) => (false, aggregated(p, id)),
            NodeKind::Set(s) => (false, s.inputs.iter().any(|i| aggregated(&i.0, id))),
            NodeKind::Join(j) => {
                let (l, r) = (node(&j.left, id), node(&j.right, id));
                (l.0 || r.0, l.1 || r.1)
            }
            _ => (false, false),
        }
    }
    let (direct, nested) = p.from.as_ref().map_or((false, false), |n| node(n, id));
    nested || direct && p.group.as_ref().is_some_and(|g| !g.aggregates.is_empty())
}

/// SELECT * z gotowego węzła, z ORDER BY i LIMIT całego zapytania.
fn read_all(cx: Context, s: &Select, what: &str, t: &Table, kind: NodeKind, untyped: Vec<usize>) -> Result<Planned> {
    for o in &s.order {
        // nieistniejącą nazwę i literał zgłosi zwykła analiza ORDER BY
        let known = matches!(&o.expr, Expr::Column { table: None, .. } | Expr::Number(_) | Expr::String(_) | Expr::Null | Expr::Boolean(_));
        if !known && what != "VALUES" {
            let msg = "invalid UNION/INTERSECT/EXCEPT ORDER BY clause: only result column names can be used";
            return Err(sql_err_at("0A000", msg, o.pos));
        }
    }
    let outer = Select {
        items: vec![SelectItem::All { schema: None, table: None, pos: 0 }],
        order: s.order.clone(),
        limit: s.limit.clone(),
        ties: s.ties,
        offset: s.offset.clone(),
        ..Select::default()
    };
    let node = Node { id: plan::new_ids(1), width: t.columns.len(), filter: None, kind };
    let (mut plan, columns) = cx.select(&outer, &[], &[ScopeTable { schema: None, visible: "", table: t, offset: 0, row: TableRow::Rows }], &[], Some(node))?;
    plan.untyped = untyped;
    Ok((plan, columns))
}

/// Zapytanie złożone z kilku.
pub fn set_query(cx: Context, s: &Select, set: &SetOp, targets: &[DataType]) -> Result<Planned> {
    // w UNION literał bez typu dopasowuje się do innych zapytań, a nie do kolumny z INSERT
    let targets = if set.what == "VALUES" { targets } else { &[] };
    let plans = set.inputs.iter().map(|i| select(cx, i, targets)).collect::<Result<_>>()?;
    let (inputs, columns, derivs, untyped) = unify(set.what, set.distinct(), plans)?;
    let collations = needs_equality(set, &columns, &derivs)?;
    let kind = NodeKind::Set(Arc::new(SetPlan { kind: set.kind, all: set.all, inputs, collations }));
    read_all(cx, s, set.what, &*derived_with("", &[], columns, &derivs, 0)?, kind, untyped)
}

/// Analizuje listę WITH, a potem samo zapytanie.
pub fn with_query(cx: Context, s: &Select, targets: &[DataType]) -> Result<Planned> {
    let scope = Ctes::new(cx.ctes, s)?;
    for c in &s.with {
        if c.dml.is_some() {
            return Err(sql_err_at("0A000", "a data-modifying WITH query is not supported here", c.name.pos)); // EXPLAIN
        }
        scope.query(cx, s.recursive, c)?;
    }
    super::plan::body(Context { ctes: Some(&scope), level: cx.level + 1, ..cx }, s, targets)
}

impl<'a> Ctes<'a> {
    /// Zasięg nazw listy WITH zapytania `s`; zapytania dopisuje się po kolei ([`query`](Ctes::query), [`rows`](Ctes::rows)).
    pub fn new(parent: Option<&'a Ctes<'a>>, s: &Select) -> Result<Ctes<'a>> {
        let scope = Ctes { parent, ..Ctes::default() };
        for (i, c) in s.with.iter().enumerate() {
            if s.with[..i].iter().any(|o| o.name.text == c.name.text) {
                return Err(sql_err_at("42712", format!("WITH query name \"{}\" specified more than once", c.name.text), c.name.pos));
            }
            if s.recursive {
                scope.set(&c.name.text, Def::Forbidden("0A000", "a forward reference between WITH queries is not supported yet"));
            }
        }
        Ok(scope)
    }

    /// Zwykłe zapytanie z listy WITH; widzi te dopisane wcześniej.
    pub fn query(&self, cx: Context, recursive: bool, c: &With) -> Result<()> {
        let deepest = Cell::new(0);
        let inner = Context { ctes: Some(self), level: cx.level + 1, deepest: Some(&deepest), ..cx };
        let (plan, columns, recursive) = match recursive {
            true => self::recursive(inner, self, c)?,
            false => {
                let (plan, columns) = select(inner, &c.select, &[])?;
                (plan, columns, false)
            }
        };
        let height = c.height + deepest.get();
        if height > MAX_CHAIN {
            return Err(sql_err_at("54001", "stack depth limit exceeded: too many WITH queries depend on each other", c.name.pos));
        }
        let table = derived(&c.name.text, &c.columns, columns, &plan.item_derivations, c.name.pos, true)?;
        let plan = Arc::new(plan);
        // użyte raz działa jak podzapytanie w FROM: warunki wchodzą do środka
        let kind = match c.inline && !recursive && !plan.is_volatile() {
            true => NodeKind::Select(plan),
            false => NodeKind::Cte(Arc::new(Cte::new(c.name.text.clone(), plan))),
        };
        self.set(&c.name.text, Def::Ready { table, kind, height, depth: cx.depth() });
        Ok(())
    }

    /// Wykonana zmiana danych z listy WITH (18c): jej wiersze z RETURNING są gotową tabelą. Bez RETURNING (`None`)
    /// nazwy nie można użyć, jak w PostgreSQL.
    pub fn rows(&self, c: &With, returned: Option<Returned>) -> Result<()> {
        let def = match returned {
            Some((columns, derivs, rows)) => {
                let table = derived(&c.name.text, &c.columns, columns, &derivs, c.name.pos, true)?;
                let rows = Arc::new(rows);
                explain::name_rows(&rows, &c.name.text);
                Def::Ready { table, kind: NodeKind::Rows(rows), height: c.height, depth: 0 }
            }
            None => Def::Forbidden("0A000", "does not have a RETURNING clause"),
        };
        self.set(&c.name.text, def);
        Ok(())
    }
}

/// Zapytanie z listy WITH RECURSIVE. Trzeci wynik: czy naprawdę odwołuje się do siebie.
fn recursive(cx: Context, scope: &Ctes, c: &With) -> Result<(SelectPlan, Vec<ColumnInfo>, bool)> {
    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
    let name = &c.name.text;
    let union = c.select.set.as_deref().filter(|set| set.kind == SetKind::Union && set.inputs.len() > 1 && c.select.with.is_empty());
    let Some((set, (last, first))) = union.and_then(|set| Some((set, set.inputs.split_last()?))) else {
        scope.set(name, Def::Forbidden("42P19", "a recursive query must have the form: non-recursive-term UNION [ALL] recursive-term"));
        let (plan, columns) = select(cx, &c.select, &[])?;
        return Ok((plan, columns, false));
    };
    scope.set(name, Def::Forbidden("42P19", "a recursive reference must not appear within the non-recursive term"));
    let mut plans = first.iter().map(|s| select(cx, s, &[])).collect::<Result<Vec<_>>>()?;
    let (_, mut columns, derivs, _) = unify(set.what, set.distinct(), plans.iter().map(|p| (p.0.clone(), p.1.clone())).collect())?;
    columns.iter_mut().for_each(|c| c.data_type = c.data_type.general());
    let table = derived(name, &c.columns, columns.clone(), &derivs, c.name.pos, true)?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    scope.set(name, Def::Working { id, table, level: cx.level, used: 0 });
    let step = select(cx, last, &[])?;
    let used = match scope.defs.borrow().iter().find(|d| d.0 == *name) {
        Some((_, Def::Working { used, .. })) => *used,
        _ => 0,
    };
    let wrong = |msg: &str| Err(sql_err_at("42P19", format!("recursive query \"{name}\": {msg}"), c.name.pos));
    if let Some(l) = c.select.locks.first() {
        return Err(sql_err("0A000", match used {
            0 => format!("{} is not allowed with UNION/INTERSECT/EXCEPT", l.strength.clause()),
            _ => "FOR UPDATE/SHARE in a recursive query is not implemented".into(),
        }));
    }
    if used > 1 {
        return wrong("the recursive reference must not appear more than once");
    }
    if used == 1 {
        if step.0.from.as_ref().is_some_and(|n| misplaced(n, id, false)) {
            return wrong("the recursive reference must not appear within an outer join, INTERSECT or EXCEPT");
        }
        if aggregated(&step.0, id) {
            return wrong("aggregate functions are not allowed in the recursive term");
        }
        if !c.select.order.is_empty() || c.select.limit.is_some() || c.select.offset.is_some() {
            return Err(sql_err_at("0A000", "ORDER BY, LIMIT and OFFSET in a recursive query are not implemented", c.name.pos));
        }
    }
    plans.push(step);
    let (mut inputs, mut unified, derivs, untyped) = unify(set.what, set.distinct(), plans)?;
    let collations = needs_equality(set, &unified, &derivs)?;
    if used == 0 {
        let kind = NodeKind::Set(Arc::new(SetPlan { kind: set.kind, all: set.all, inputs, collations }));
        let (plan, columns) = read_all(cx, &c.select, set.what, &*derived_with("", &[], unified, &derivs, 0)?, kind, untyped)?;
        return Ok((plan, columns, false));
    }
    for (i, (base, all)) in columns.iter().zip(&mut unified).enumerate() {
        all.data_type = all.data_type.general();
        if base.data_type != all.data_type {
            let (a, b) = (base.data_type.shown(), all.data_type.shown());
            let msg = format!("recursive query \"{name}\" column {} has type {a} in non-recursive term but type {b} overall", i + 1);
            return Err(sql_err_at("42804", msg, c.name.pos));
        }
    }
    let step = inputs.pop().ok_or_else(|| sql_err("XX000", "recursive query without a recursive term"))?;
    let kind = NodeKind::Recursive(Arc::new(Recursive { id, all: set.all, base: inputs, step, collations }));
    let (plan, columns) = read_all(cx, &Select::default(), set.what, &*derived_with("", &[], unified, &derivs, 0)?, kind, Vec::new())?;
    Ok((plan, columns, true))
}

impl Context<'_> {
    /// Tabela z WITH o tej nazwie.
    pub fn cte(&self, name: &Name) -> Result<Option<(Arc<Table>, NodeKind)>> {
        let mut scope = self.ctes;
        while let Some(s) = scope {
            if let Some((_, def)) = s.defs.borrow_mut().iter_mut().find(|d| d.0 == name.text) {
                return match def {
                    Def::Ready { table, kind, height, depth } => {
                        if let Some(d) = self.deepest {
                            d.set(d.get().max(*height));
                        }
                        let mut kind = kind.clone();
                        // odwołanie z głębszego podzapytania: zapytania zewnętrzne są stąd o tyle dalej
                        let deeper = self.depth().saturating_sub(*depth);
                        if deeper > 0 {
                            kind.shift_outer(deeper);
                        }
                        Ok(Some((table.clone(), kind)))
                    }
                    Def::Working { level, .. } if *level != self.level => {
                        let msg = format!("recursive reference to query \"{}\" must not appear within a subquery", name.text);
                        Err(sql_err_at("42P19", msg, name.pos))
                    }
                    Def::Working { id, table, used, .. } => {
                        *used += 1;
                        Ok(Some((table.clone(), NodeKind::Working(*id))))
                    }
                    Def::Forbidden(code, msg) => Err(sql_err_at(code, format!("\"{}\": {msg}", name.text), name.pos)),
                };
            }
            scope = s.parent;
        }
        Ok(None)
    }
}
