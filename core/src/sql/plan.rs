//! Planowanie SELECT: FROM staje się drzewem [`Node`], a warunki trafiają jak najniżej w tym
//! drzewie (im wcześniej odpadnie wiersz, tym mniej pracy wyżej). Kolejność JOIN-ów
//! wybiera dopiero `order`, przy wykonaniu.

use std::cell::{Cell, OnceCell, RefCell};
use std::sync::Arc;

use super::access::conjuncts;
use super::policy::{self, Rules};
use super::privileges::{self, Object};
use super::routine::Names;
use super::ast::*;
use super::catalog::{self, PolicyCommand, Table, View};
use super::collation::{Collation, Derivation};
use super::exec::ColumnInfo;
use super::expand::{self, Expansion};
use super::explain;
use super::operator::{self, Plain};
use super::expr::{self, AggKind, Aggregate, Binder, Bound, Lookup, Merged, ScopeTable, TableRow, Typed, coerce, common_type};
use super::sample::Sample;
use super::sets::{Cte, Ctes, Recursive, SetPlan, SharedRows, derived_with, set_query, with_query};
use super::srf::{self, FuncScan};
use super::types::{DataType, Value, parse_text};
use super::window::Window;
use super::zone;
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::rowlock::Mode;

#[derive(Debug, Clone, PartialEq)]
pub struct SortKey {
    pub expr: Bound,
    pub desc: bool,
    pub nulls_first: bool,
    pub collation: Collation,
}

impl SortKey {
    /// `ORDER BY` powtarza argument agregatu, który przyjmuje `text`: jak w PostgreSQL układa go wtedy jako tekst, więc `citext` z wielkością
    /// liter.
    pub fn as_text_argument(&mut self) {
        if self.collation.is_fold() {
            self.collation = Collation::default();
        }
    }
}

#[derive(Debug, Clone)]
pub struct GroupPlan {
    pub keys: Vec<Bound>,
    pub key_collations: Vec<Collation>,
    /// Ile pierwszych kluczy naprawdę rozróżnia grupy. Dalsze to kolumny zależne od klucza
    /// głównego tabeli: w grupie mają jedną wartość, więc wystarczy ją zapamiętać.
    pub distinct_keys: usize,
    pub aggregates: Vec<Aggregate>,
    pub having: Option<Bound>,
    /// Kilka zestawów kluczy naraz (`ROLLUP`, `CUBE`, `GROUPING SETS`); `None` = zwykłe grupowanie po wszystkich.
    pub sets: Option<Box<GroupingSets>>,
}

/// Każdy wiersz trafia do jednej grupy w każdym zestawie. Klucze spoza zestawu są w jego grupach NULL-ami.
#[derive(Debug, Clone)]
pub struct GroupingSets {
    /// Zestaw = znacznik na każdy klucz z `GroupPlan::keys`.
    pub sets: Vec<Vec<bool>>,
    /// Wywołania `GROUPING(...)`: numer agregatu i numery kluczy z argumentów.
    pub calls: Vec<(usize, Vec<usize>)>,
}

/// Najwięcej zestawów w jednym GROUP BY, jak w PostgreSQL.
const MAX_GROUPING_SETS: usize = 4096;

/// Rozwija GROUP BY do listy zestawów. `key_of` = numer klucza dla każdego wyrażenia z listy (równe wyrażenia mają wspólny klucz).
fn grouping_sets(g: &Grouping, key_of: &[usize]) -> Result<Vec<Vec<usize>>> {
    let limit = |n: usize| match n > MAX_GROUPING_SETS {
        true => Err(sql_err("54001", format!("too many grouping sets present (maximum {MAX_GROUPING_SETS})"))),
        false => Ok(()),
    };
    fn item(g: &GroupItem, limit: &dyn Fn(usize) -> Result<()>) -> Result<Vec<Vec<usize>>> {
        Ok(match g {
            GroupItem::One(e) => vec![e.clone()],
            GroupItem::Rollup(units) => {
                limit(units.len() + 1)?;
                (0..=units.len()).rev().map(|n| units[..n].concat()).collect()
            }
            GroupItem::Cube(units) => {
                if units.len() > 12 {
                    return Err(sql_err("54011", "CUBE is limited to 12 elements"));
                }
                let chosen = |bits: usize| units.iter().enumerate().filter(move |(i, _)| bits & (1 << (units.len() - 1 - i)) != 0);
                (0..1 << units.len()).rev().map(|bits| chosen(bits).flat_map(|(_, u)| u).copied().collect()).collect()
            }
            GroupItem::Sets(items) => {
                let mut out = Vec::new();
                for i in items {
                    out.append(&mut item(i, limit)?);
                    limit(out.len())?;
                }
                out
            }
        })
    }
    let mut sets = vec![Vec::new()];
    for i in &g.items {
        let more = item(i, &limit)?;
        limit(sets.len().saturating_mul(more.len()))?;
        sets = sets.iter().flat_map(|s| more.iter().map(move |m| [&s[..], m].concat())).collect();
    }
    for s in &mut sets {
        s.iter_mut().for_each(|e| *e = key_of[*e]);
        s.sort_unstable();
        s.dedup();
    }
    if g.distinct {
        let mut seen = std::collections::HashSet::new();
        sets.retain(|s| seen.insert(s.clone()));
    }
    Ok(sets)
}

#[derive(Debug, Clone)]
pub struct SelectPlan {
    /// Numer pierwszego z kroków planu (sortowanie, grupowanie...) dla `EXPLAIN ANALYZE`; ile ich jest, mówi [`explain::STEPS`].
    pub ids: u32,
    /// `None` = SELECT bez FROM: jeden pusty wiersz.
    pub from: Option<Node>,
    /// Warunek bez FROM (z FROM warunki są w węzłach).
    pub filter: Option<Bound>,
    pub group: Option<Box<GroupPlan>>,
    /// Funkcje okna; ich wyniki są kolumnami za wierszem z FROM lub z grupowania.
    pub windows: Vec<Window>,
    /// Funkcje zwracające wiersze z listy SELECT, GROUP BY i ORDER BY.
    pub expand: Option<Box<Expansion>>,
    pub items: Vec<Bound>,
    pub item_derivations: Vec<Derivation>,
    pub distinct: bool,
    /// `DISTINCT ON`: tyle pierwszych kluczy z `order` wyznacza grupę, z której zostaje pierwszy wiersz (0 = zwykły DISTINCT).
    pub distinct_on: usize,
    pub distinct_collations: Vec<Collation>,
    pub order: Vec<SortKey>,
    /// BIGINT bez kolumn; wartość znana dopiero przy wykonaniu (parametr).
    pub limit: Option<Bound>,
    /// `FETCH FIRST ... WITH TIES`.
    pub ties: bool,
    pub offset: Option<Bound>,
    /// Kolumny, które są literałami bez typu (UNION nada im typ z innych zapytań).
    pub untyped: Vec<usize>,
    /// `FOR UPDATE` i pokrewne: które wiersze blokować (0.7.0, 19f).
    pub locking: Option<Box<LockPlan>>,
}

/// Blokady wierszy jednego poziomu zapytania z `FOR UPDATE`. Klucz wiersza każdej tabeli powstaje z kolumn jej klucza
/// głównego w wierszu z FROM, tuż przed OFFSET i LIMIT (jak węzeł LockRows w PostgreSQL).
#[derive(Debug, Clone)]
pub struct LockPlan {
    pub targets: Vec<LockTarget>,
    /// Któregoś źródła nie da się blokować wierszami (podzapytanie, widok, tabela bez klucza głównego): blokada całej bazy.
    pub whole: bool,
}

#[derive(Debug, Clone)]
pub struct LockTarget {
    pub table: Arc<Table>,
    /// Numer pierwszej kolumny tabeli w wierszu z FROM.
    pub offset: usize,
    pub mode: Mode,
    pub wait: LockWait,
}

/// Plan blokad: źródła z FROM (nazwa widoczna, rodzaj, numer pierwszej kolumny). Kilka klauzul dla jednej tabeli = najsilniejsza blokada,
/// a z czekania `NOWAIT` przed `SKIP LOCKED` (jak w PostgreSQL).
fn lock_plan(locks: &[Lock], leaves: &[(&str, &NodeKind, usize)]) -> Option<Box<LockPlan>> {
    if locks.is_empty() {
        return None;
    }
    let mut plan = LockPlan { targets: Vec::new(), whole: false };
    for &(name, kind, offset) in leaves {
        let mut chosen: Option<(Mode, LockWait)> = None;
        for l in locks {
            let applies = match l.of.is_empty() {
                true => matches!(kind, NodeKind::Table(_) | NodeKind::Select(_) | NodeKind::LateralSelect(_)),
                false => l.of.iter().any(|n| n.text == name),
            };
            if applies {
                let rank = |w: LockWait| match w {
                    LockWait::Block => 0,
                    LockWait::SkipLocked => 1,
                    LockWait::NoWait => 2,
                };
                let (mode, wait) = chosen.unwrap_or((Mode::KeyShare, LockWait::Block));
                let new = Mode::of(l.strength);
                chosen = Some((mode.max(new), if rank(l.wait) > rank(wait) { l.wait } else { wait }));
            }
        }
        let Some((mode, wait)) = chosen else { continue };
        match kind {
            NodeKind::Table(t) if !t.primary_key.is_empty() && t.materialized.is_none() => {
                plan.targets.push(LockTarget { table: t.clone(), offset, mode, wait });
            }
            _ => plan.whole = true,
        }
    }
    Some(Box::new(plan))
}

/// Rezerwuje `n` kolejnych numerów dla węzłów albo kroków planu. Liczy się tylko to, żeby nie powtarzały się w jednej instrukcji.
pub fn new_ids(n: u32) -> u32 {
    thread_local!(static NEXT: Cell<u32> = const { Cell::new(1) });
    let id = NEXT.get();
    NEXT.set(id.checked_add(n).unwrap_or(1));
    id
}

/// Źródło wierszy. Wyrażenia numerują kolumny od początku wiersza swojego węzła.
#[derive(Debug, Clone)]
pub struct Node {
    /// Numer węzła dla `EXPLAIN ANALYZE`: ten sam w każdej kopii planu.
    pub id: u32,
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
    /// Podzapytanie LATERAL: liczone od nowa dla każdego lewego wiersza (jego kolumny zewnętrzne
    /// to kolumny lewego wiersza, przenumerowane od zera).
    LateralSelect(Arc<SelectPlan>),
    Set(Arc<SetPlan>),
    Recursive(Arc<Recursive>),
    /// Wiersze poprzedniego kroku zapytania rekurencyjnego o tym numerze.
    Working(usize),
    Cte(Arc<Cte>),
    Join(Box<Join>),
    /// Funkcja zwracająca wiersze.
    Function(Arc<FuncScan>),
}

#[derive(Debug, Clone)]
pub struct Join {
    pub kind: JoinKind,
    pub left: Node,
    pub right: Node,
    /// Warunek złączenia na wierszu lewa + prawa strona.
    pub on: Option<Bound>,
    /// Po zmianie kolejności tabel: gdzie w nowym wierszu jest i-ta kolumna pierwotnego.
    pub output: Option<Vec<usize>>,
    /// Równości z `on`: wyrażenie na lewym wierszu = wyrażenie na prawym, w tym sortowaniu.
    pub keys: Vec<(Bound, Bound, Collation)>,
}

impl Join {
    /// Prawa strona to funkcja albo podzapytanie liczona od nowa dla każdego lewego wiersza.
    pub fn lateral(&self) -> bool {
        matches!(&self.right.kind, NodeKind::Function(f) if f.lateral)
            || matches!(&self.right.kind, NodeKind::LateralSelect(_))
    }
}

/// Dokłada warunek przez AND.
pub fn add(slot: &mut Option<Bound>, e: Bound) {
    *slot = Some(match slot.take() {
        None => e,
        Some(Bound::And(mut list)) => {
            list.push(e);
            Bound::And(list)
        }
        Some(old) => Bound::And(vec![old, e]),
    });
}

/// Wyrażenia z listy SELECT.
pub(super) fn item_exprs(s: &Select) -> impl Iterator<Item = &Expr> {
    s.items.iter().filter_map(|i| match i {
        SelectItem::Expr { expr, .. } => Some(expr),
        SelectItem::All { .. } => None,
    })
}

/// Rozbija warunek na części połączone AND.
pub(super) fn split(e: Bound) -> Vec<Bound> {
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

impl SelectPlan {
    /// Wszystkie kolumny jednego źródła, wiersze spełniające `filter` (cel zmiany danych przez widok z `INSTEAD OF`).
    pub fn scan(kind: NodeKind, width: usize, filter: Option<Bound>) -> SelectPlan {
        let mut node = Node { id: new_ids(1), width, filter: None, kind };
        for part in filter.into_iter().flat_map(split) {
            node.add_filter(part);
        }
        node.find_keys();
        SelectPlan {
            ids: new_ids(explain::STEPS),
            from: Some(node),
            filter: None,
            group: None,
            windows: Vec::new(),
            expand: None,
            items: (0..width).map(Bound::Column).collect(),
            item_derivations: Vec::new(),
            distinct: false,
            distinct_on: 0,
            distinct_collations: Vec::new(),
            order: Vec::new(),
            limit: None,
            ties: false,
            offset: None,
            untyped: Vec::new(),
            locking: None,
        }
    }
}

impl Node {
    /// Dokłada warunek z WHERE – tak nisko, jak wolno. Strona JOIN-a uzupełniana NULL-ami musi
    /// zostać nietknięta, bo warunek sprawdza się dopiero po uzupełnieniu.
    fn add_filter(&mut self, mut e: Bound) {
        if let NodeKind::Select(p) = &mut self.kind
            && p.accepts_filter(&e)
        {
            let SelectPlan { from: Some(from), items, .. } = Arc::make_mut(p) else { return };
            e.map_columns(0, &mut |c| items[c].clone());
            from.add_filter(e);
            from.find_keys();
            return;
        }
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

    /// Dokłada kolejne warunki do gotowego węzła (`UPDATE ... FROM`: to, co mówi tylko o źródłach).
    pub fn restrict(&mut self, parts: Vec<Bound>) {
        parts.into_iter().for_each(|e| self.add_filter(e));
        self.find_keys();
    }

    /// Wybiera równości, po których można szukać pasujących wierszy.
    pub fn find_keys(&mut self) {
        let NodeKind::Join(j) = &mut self.kind else { return };
        j.keys.clear();
        j.left.find_keys();
        j.right.find_keys();
        let mut parts = Vec::new();
        j.on.iter().for_each(|on| conjuncts(on, &mut parts));
        let width = j.left.width;
        for p in parts {
            let Bound::Compare(BinOp::Eq, coll, a, b) = p else { continue };
            if p.has_subquery() {
                continue;
            }
            j.keys.extend(match (side(a, width), side(b, width)) {
                (Side::Left, Side::Right) => Some(((**a).clone(), shift((**b).clone(), width), coll.clone())),
                (Side::Right, Side::Left) => Some(((**b).clone(), shift((**a).clone(), width), coll.clone())),
                _ => None,
            });
        }
    }

    fn each_expr(&mut self, f: &mut dyn FnMut(&mut Bound), copies: &mut Copies) {
        self.filter.iter_mut().for_each(&mut *f);
        match &mut self.kind {
            NodeKind::Table(_) | NodeKind::Rows(_) | NodeKind::Working(_) => {}
            NodeKind::Function(func) => Arc::make_mut(func).args.iter_mut().for_each(&mut *f),
            // podzapytanie w FROM widzi te same zapytania zewnętrzne, co całe zapytanie
            NodeKind::Select(p) => each_dependent(p, f, copies),
            // LATERAL: odwołania do lewego wiersza wiąże własne złączenie przy wykonaniu, nie zewnętrzne mapery planu
            NodeKind::LateralSelect(_) => {}
            NodeKind::Set(s) => Arc::make_mut(s).inputs.iter_mut().for_each(|i| each_dependent(&mut i.0, f, copies)),
            NodeKind::Recursive(r) => {
                let Recursive { base, step, .. } = Arc::make_mut(r);
                base.iter_mut().chain([step]).for_each(|i| each_dependent(&mut i.0, f, copies));
            }
            NodeKind::Cte(c) if c.outer.is_empty() => {}
            NodeKind::Cte(c) => {
                let key = Arc::as_ptr(c) as usize;
                *c = match copies.iter().find(|o| o.0 == key) {
                    Some((_, _, copy)) => copy.clone(),
                    None => {
                        let mut plan = c.plan.clone();
                        Arc::make_mut(&mut plan).each_in(f, copies);
                        let copy = Arc::new(Cte::with_rows(c.name.clone(), plan, mapped_rows(&c.rows)));
                        copies.push((key, c.clone(), copy.clone()));
                        copy
                    }
                };
            }
            NodeKind::Join(j) => {
                j.on.iter_mut().for_each(&mut *f);
                for (l, r, _) in &mut j.keys {
                    f(l);
                    f(r);
                }
                j.left.each_expr(f, copies);
                j.right.each_expr(f, copies);
            }
        }
    }

    /// Jak `each_expr`, ale bez zmian i bez wchodzenia do WITH (te dostaje `cte`).
    /// `lateral = false` pomija wnętrze `LateralSelect` (jego `outer` należy do własnego złączenia).
    fn visit(&self, lateral: bool, f: &mut dyn FnMut(&Bound), cte: &mut dyn FnMut(&Cte)) {
        self.filter.iter().for_each(&mut *f);
        match &self.kind {
            NodeKind::Table(_) | NodeKind::Rows(_) | NodeKind::Working(_) => {}
            NodeKind::Function(func) => func.args.iter().for_each(&mut *f),
            NodeKind::Select(p) => p.visit(lateral, f, cte),
            NodeKind::LateralSelect(p) if lateral => p.visit(true, f, cte),
            NodeKind::LateralSelect(_) => {}
            NodeKind::Set(s) => s.inputs.iter().for_each(|i| i.0.visit(lateral, f, cte)),
            NodeKind::Recursive(r) => r.base.iter().chain([&r.step]).for_each(|i| i.0.visit(lateral, f, cte)),
            NodeKind::Cte(c) => cte(c),
            NodeKind::Join(j) => {
                j.on.iter().for_each(&mut *f);
                j.left.visit(lateral, f, cte);
                j.right.visit(lateral, f, cte);
            }
        }
    }
}

/// Zmienione zapytania z WITH: adres oryginału, oryginał (żeby adres pozostał zajęty) i kopia.
/// Wszystkie odwołania mają nadal wspólną kopię, czyli i wspólny wynik.
type Copies = Vec<(usize, Arc<Cte>, Arc<Cte>)>;

thread_local! {
    /// Wyniki zapytań z WITH w trakcie przerabiania planu: (stary, nowy). Zapytanie użyte na kilku poziomach podzapytań ma
    /// kilka kopii planu, ale jeden wynik, więc np. `random()` daje wszędzie to samo. Pierwsze pole = zagnieżdżenie [`Mapping`].
    static MAPPED_ROWS: RefCell<(usize, Vec<(SharedRows, SharedRows)>)> = const { RefCell::new((0, Vec::new())) };
    /// Plan zmienia tylko numery poziomów, więc wyniki zostają wspólne.
    static SHIFTING: Cell<bool> = const { Cell::new(false) };
}

/// Czas przerabiania jednego planu razem z podzapytaniami w wyrażeniach.
struct Mapping;

impl Mapping {
    fn start() -> Mapping {
        MAPPED_ROWS.with_borrow_mut(|m| m.0 += 1);
        Mapping
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        let done = MAPPED_ROWS.with_borrow_mut(|m| {
            m.0 -= 1;
            if m.0 == 0 { std::mem::take(&mut m.1) } else { Vec::new() }
        });
        drop(done); // poza pożyczeniem: wynik może trzymać plan z następnymi zapytaniami
    }
}

/// Miejsce na wynik kopii zapytania z WITH.
fn mapped_rows(old: &SharedRows) -> SharedRows {
    if SHIFTING.get() {
        return old.clone();
    }
    MAPPED_ROWS.with_borrow_mut(|(_, list)| match list.iter().find(|r| Arc::ptr_eq(&r.0, old)) {
        Some((_, new)) => new.clone(),
        None => {
            let new = SharedRows::default();
            list.push((old.clone(), new.clone()));
            new
        }
    })
}

impl NodeKind {
    /// Przenosi zapytanie z WITH do podzapytania leżącego `by` poziomów głębiej: jego kolumny zewnętrzne są stamtąd o tyle dalej.
    pub(super) fn shift_outer(&mut self, by: usize) {
        let dependent = match self {
            NodeKind::Select(p) => !p.outer_columns().is_empty(),
            NodeKind::Cte(c) => !c.outer.is_empty(),
            _ => false,
        };
        if !dependent {
            return;
        }
        let mut node = Node { id: 0, width: 0, filter: None, kind: std::mem::replace(self, NodeKind::Working(0)) };
        let before = SHIFTING.replace(true);
        {
            let _mapping = Mapping::start();
            node.each_expr(&mut |e| e.shift_outer(1, by), &mut Vec::new());
        }
        SHIFTING.set(before);
        *self = node.kind;
    }
}

fn each_dependent(p: &mut Arc<SelectPlan>, f: &mut dyn FnMut(&mut Bound), copies: &mut Copies) {
    if !p.outer_columns().is_empty() {
        Arc::make_mut(p).each_in(f, copies);
    }
}

impl SelectPlan {
    /// Czy warunek na wyniku można sprawdzić już na wierszach z FROM?
    fn accepts_filter(&self, e: &Bound) -> bool {
        let simple = |e: &Bound| !e.is_volatile() && !e.has_subquery();
        let mut columns = Vec::new();
        e.columns(&mut columns);
        let plain = self.from.is_some() && self.group.is_none() && self.windows.is_empty() && self.limit.is_none() && self.offset.is_none();
        // DISTINCT zostawia jedną z wartości równych w sortowaniu niedeterministycznym; warunek z zewnątrz mógłby zmienić którą
        let plain = plain && self.distinct_on == 0 && (!self.distinct || self.distinct_collations.iter().all(Collation::is_deterministic));
        let width = self.from.as_ref().map_or(0, |n| n.width);
        // wyniku funkcji zwracającej wiersze nie ma jeszcze w wierszu z FROM
        let early = |e: &Bound| self.expand.is_none() || {
            let mut used = Vec::new();
            e.columns(&mut used);
            used.iter().all(|c| *c < width)
        };
        plain && simple(e) && columns.iter().all(|c| simple(&self.items[*c]) && early(&self.items[*c]))
    }

    /// Czy dwa wykonania mogą dać różne wyniki?
    pub fn is_volatile(&self) -> bool {
        let (mut here, mut nested) = (false, false);
        self.visit(true, &mut |e| here |= e.is_volatile(), &mut |c| nested |= c.volatile);
        here || nested
    }

    /// Odwiedza wyrażenia planu (wnętrza FROM-podzapytań tylko, gdy zależą od zewnętrznych).
    pub fn each_expr(&mut self, f: &mut dyn FnMut(&mut Bound)) {
        let _mapping = Mapping::start();
        self.each_in(f, &mut Vec::new());
    }

    fn each_in(&mut self, f: &mut dyn FnMut(&mut Bound), copies: &mut Copies) {
        self.items.iter_mut().chain(&mut self.filter).for_each(&mut *f);
        self.order.iter_mut().for_each(|o| f(&mut o.expr));
        self.windows.iter_mut().flat_map(Window::exprs).for_each(&mut *f);
        self.expand.iter_mut().flat_map(|e| e.exprs_mut()).for_each(&mut *f);
        if let Some(g) = &mut self.group {
            g.keys.iter_mut().chain(&mut g.having).for_each(&mut *f);
            g.aggregates.iter_mut().flat_map(|a| &mut a.direct).for_each(&mut *f);
            g.aggregates.iter_mut().flat_map(Aggregate::exprs_mut).for_each(&mut *f);
        }
        if let Some(n) = &mut self.from {
            n.each_expr(f, copies);
        }
    }

    fn visit(&self, lateral: bool, f: &mut dyn FnMut(&Bound), cte: &mut dyn FnMut(&Cte)) {
        self.items.iter().chain(&self.filter).for_each(&mut *f);
        self.order.iter().for_each(|o| f(&o.expr));
        self.windows.iter().for_each(|w| w.clone().exprs().for_each(|e| f(e)));
        self.expand.iter().flat_map(|e| e.exprs()).for_each(&mut *f);
        if let Some(g) = &self.group {
            g.keys.iter().chain(&g.having).for_each(&mut *f);
            g.aggregates.iter().flat_map(|a| &a.direct).for_each(&mut *f);
            g.aggregates.iter().flat_map(Aggregate::exprs).for_each(&mut *f);
        }
        if let Some(n) = &self.from {
            n.visit(lateral, f, cte);
        }
    }

    /// Użyte kolumny zapytań zewnętrznych: (poziom od 1, numer).
    pub fn outer_columns(&self) -> Vec<(usize, usize)> {
        let (mut out, mut nested) = (Vec::new(), Vec::new());
        self.visit(false, &mut |e| e.clone().outer_columns(&mut out), &mut |c| nested.extend_from_slice(&c.outer));
        out.append(&mut nested);
        out.sort_unstable();
        out.dedup();
        out
    }
}

// ---------------------------------------------------------------- FROM

/// Liść FROM znaleziony w katalogu.
pub(crate) struct Leaf<'s> {
    /// Schemat tabeli/widoku bez aliasu (`None` dla aliasów, CTE, podzapytań i funkcji w FROM).
    pub(crate) schema: Option<String>,
    pub(crate) visible: &'s str,
    pub(crate) table: Arc<Table>,
    pub(crate) kind: NodeKind,
    pub(crate) pos: usize,
    /// Co znaczy sama nazwa tego źródła.
    pub(crate) row: TableRow,
    /// Tabela albo widok do sprawdzenia przy `FOR UPDATE`; `None`, gdy nikt nie pyta o uprawnienia.
    pub(crate) object: Option<Object>,
    /// Warunek polityk: które wiersze tabeli widzi ta rola (kolumny tej tabeli od 0).
    pub(crate) policy: Option<Bound>,
}

impl Leaf<'_> {
    /// Wiersza tego źródła może w wyniku nie być.
    pub(crate) fn nullable(&mut self) {
        self.row = TableRow::Nullable;
        if let NodeKind::Table(t) = &mut self.kind
            && t.has_virtual()
        {
            *t = Arc::new(t.computing());
            self.table = match &self.table.denied {
                None => t.clone(),
                denied => Arc::new(Table { denied: denied.clone(), ..(**t).clone() }),
            };
        }
    }
}

/// Wspólne dane analizy jednego SELECT.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub session: &'a (dyn Lookup + 'a),
    pub params: &'a [Value],
    /// Jak w [`Binder`].
    pub reusable: bool,
    pub now: &'a OnceCell<i64>,
    /// Zapytanie, w którym to jest podzapytaniem.
    pub outer: Option<&'a Binder<'a>>,
    /// Nazwy z WITH.
    pub ctes: Option<&'a Ctes<'a>>,
    /// Ile podzapytań i WITH jest nad tym miejscem.
    pub level: usize,
    /// Tu zapisujemy wysokość użytych zapytań z WITH.
    pub deepest: Option<&'a Cell<usize>>,
    /// Jak w [`Binder`].
    pub vars: Option<&'a (dyn Names + 'a)>,
}

impl<'a> Context<'a> {
    /// Ile zapytań zewnętrznych widać z tego miejsca.
    pub(super) fn depth(&self) -> usize {
        std::iter::successors(self.outer, |b| b.outer).count()
    }

    fn plain(&self) -> Binder<'a> {
        let (ctes, level, deepest) = (self.ctes, self.level, self.deepest);
        Binder { reusable: self.reusable, ctes, level, deepest, vars: self.vars, ..Binder::plain(self.params, self.now, Some(self.session)) }
    }

    fn binder<'b>(&'b self, tables: &'b [ScopeTable<'b>], merged: &'b [Merged]) -> Binder<'b> {
        Binder { tables, merged, outer: self.outer, ..self.plain() }
    }

    /// Kolumna z USING po jednej stronie JOIN-a.
    fn using(&self, n: &Name, tables: &[ScopeTable], merged: &[Merged]) -> Result<Typed> {
        let b = Binder { outer: None, ..self.binder(tables, merged) };
        let found = match self.session.recorder() {
            Some(r) => r.using(|| b.column(None, None, n)),
            None => b.column(None, None, n),
        };
        found.map_err(|e| match e {
            Error::Sql(s) if s.code == "42703" => {
                sql_err_at("42703", format!("column \"{}\" specified in USING clause does not exist", n.text), n.pos)
            }
            e => e,
        })
    }

    fn table<'s>(&self, t: &'s TableRef) -> Result<Leaf<'s>> {
        let visible = t.alias.as_deref().unwrap_or(&t.name.name.text);
        let checks = privileges::reader().is_some();
        let mut object = None;
        let mut hidden = None;
        let names = |table| Table::with_names(table, visible, &t.columns, t.name.pos());
        let (schema, table, kind) = if let Some((table, kind)) = if t.qualified() { None } else { self.cte(&t.name.name)? } {
            (None, names(table)?, kind)
        } else if t.system() {
            let (table, rows) = self.session.system(&t.name)?;
            (t.alias.is_none().then(|| table.schema.clone()), names(Arc::new(table))?, NodeKind::Rows(Arc::new(rows)))
        } else {
            let found = self.session.table(&t.name).map(|table| Table::named(table, t));
            let (rel_schema, rel_name, table, kind) = match found {
                // jak w PostgreSQL: widok bez danych można wymienić w innym widoku, ale nie czytać
                Ok(table) if table.materialized == Some(false) && self.session.recorder().is_none() => {
                    let msg = format!("materialized view \"{}\" has not been populated", table.name);
                    return Err(sql_err_at("55000", msg, t.name.pos()).with_hint("Use the REFRESH MATERIALIZED VIEW command."));
                }
                Ok(table) => {
                    let mut shown = table.clone();
                    if table.row_security
                        && let Some(rules) = Rules::of(self.session, &table)?
                    {
                        hidden = policy::before(rules.using(&self.plain(), PolicyCommand::Select)?, None);
                    }
                    if checks {
                        object = Some(Object::table(&table));
                        shown = privileges::readable(self.session, || Object::table(&table), shown, true)?;
                    }
                    let read = match &t.sample {
                        None => table.clone(),
                        Some(s) => Arc::new(Table { sample: Some(Sample::bind(&self.plain(), s)?), ..(*table).clone() }),
                    };
                    (table.schema.clone(), table.name.clone(), shown, NodeKind::Table(read))
                }
                Err(Error::Sql(e)) if e.code == "42P01" => match self.session.view(&t.name)? {
                    Some(v) => {
                        let (mut table, kind) = self.view(&v, visible, t.name.pos())?;
                        if checks {
                            object = Some(Object::view(&v));
                            table = privileges::readable(self.session, || Object::view(&v), table, true)?;
                        }
                        (v.schema.clone(), v.name.clone(), table, kind)
                    }
                    None => return Err(Error::Sql(e)),
                },
                Err(e) => return Err(e),
            };
            let table = names(table)?;
            if let Some(r) = self.session.recorder() {
                r.relation(&rel_schema, &rel_name, &table, t.name.pos(), visible, t.alias.is_some());
            }
            (t.alias.is_none().then_some(rel_schema), table, kind)
        };
        if t.sample.is_some() && !matches!(kind, NodeKind::Table(_)) {
            return Err(sql_err_at("0A000", "TABLESAMPLE clause can only be applied to tables and materialized views", t.name.pos()));
        }
        Ok(Leaf { schema, visible, table, kind, pos: t.name.pos(), row: TableRow::Rows, object, policy: hidden })
    }

    /// Widok w FROM: jego zapytanie jak podzapytanie (bez dostępu do WITH i kolumn zapytania, które go czyta),
    /// z kolumnami o nazwach i typach z chwili utworzenia.
    pub(super) fn view(&self, v: &View, visible: &str, pos: usize) -> Result<(Arc<Table>, NodeKind)> {
        if self.level >= super::view::MAX_DEPTH {
            return Err(sql_err_at("54001", "views are nested too deeply", pos));
        }
        let cx = Context { outer: None, ctes: None, params: &[], level: self.level + 1, deepest: None, vars: None, ..*self };
        let _literals = zone::literals(zone::Literals::View);
        let _guard = privileges::as_owner(self.session, v)?;
        let _plain = Plain::new(self.session);
        let planned = match self.session.recorder() {
            Some(r) => r.nested(|| select(cx, &v.query, &[])),
            None => select(cx, &v.query, &[]),
        };
        let (plan, columns) = planned?;
        if columns.len() != v.columns.len() || columns.iter().zip(&v.columns).any(|(a, b)| a.data_type != b.data_type) {
            return Err(sql_err("XX000", format!("view \"{}\" no longer matches the tables it reads", v.name)));
        }
        let table = derived_with(visible, &[], v.columns.clone(), &plan.item_derivations, pos)?;
        Ok((table, NodeKind::Select(Arc::new(plan))))
    }

    /// Tabele z FROM, od lewej do prawej.
    pub(crate) fn leaves<'s>(&self, from: &'s From, out: &mut Vec<Leaf<'s>>) -> Result<()> {
        match from {
            From::Join { left, right, kind, .. } => {
                let first = out.len();
                self.leaves(left, out)?;
                let middle = out.len();
                self.leaves(right, out)?;
                let nullable = |l: &mut Leaf| {
                    if l.row == TableRow::Rows {
                        l.nullable();
                    }
                };
                if matches!(kind, JoinKind::Right | JoinKind::Full) {
                    out[first..middle].iter_mut().for_each(nullable);
                }
                if matches!(kind, JoinKind::Left | JoinKind::Full) {
                    out[middle..].iter_mut().for_each(nullable);
                }
                Ok(())
            }
            From::Table(t) => {
                out.push(self.table(t)?);
                Ok(())
            }
            From::Select { select: s, alias, columns: names, lateral } => {
                let (plan, columns) = if *lateral {
                    // LATERAL: podzapytanie widzi tabele stojące wcześniej (jak argumenty funkcji)
                    let mut offset = 0;
                    let scope: Vec<ScopeTable> = out
                        .iter()
                        .map(|l| {
                            offset += l.table.columns.len();
                            ScopeTable { schema: l.schema.as_deref(), visible: l.visible, table: &l.table, offset: offset - l.table.columns.len(), row: l.row }
                        })
                        .collect();
                    let outer = self.binder(&scope, &[]);
                    let (plan, columns) = select(Context { outer: Some(&outer), ..*self }, s, &[])?;
                    // odwołania dalej niż do tabel po lewej (poziom > 1) – jeszcze nieobsługiwane
                    if plan.outer_columns().iter().any(|(l, _)| *l > 1) {
                        return Err(sql_err("0A000", "a LATERAL subquery cannot refer to an outer query yet"));
                    }
                    (plan, columns)
                } else {
                    select(*self, s, &[])?
                };
                let visible = alias.as_ref().map_or("", |a| &a.text);
                let pos = alias.as_ref().map_or(0, |a| a.pos);
                let table = derived_with(visible, names, columns, &plan.item_derivations, pos)?;
                let plan = Arc::new(plan);
                let kind = if *lateral && !plan.outer_columns().is_empty() {
                    NodeKind::LateralSelect(plan)
                } else {
                    NodeKind::Select(plan)
                };
                out.push(Leaf { schema: None, visible, table, kind, pos, row: TableRow::Rows, object: None, policy: None });
                Ok(())
            }
            From::Function(f) => {
                // argumenty widzą tabele stojące wcześniej (LATERAL)
                let mut offset = 0;
                let scope: Vec<ScopeTable> = out
                    .iter()
                    .map(|l| {
                        offset += l.table.columns.len();
                        ScopeTable { schema: l.schema.as_deref(), visible: l.visible, table: &l.table, offset: offset - l.table.columns.len(), row: l.row }
                    })
                    .collect();
                let (scan, mut columns, derivs) = srf::bind(&self.binder(&scope, &[]), f)?;
                if let Some(r) = self.session.recorder() {
                    let together = !f.others.is_empty();
                    for f in std::iter::once(&**f).chain(&f.others).filter(|x| together || x.alias.is_none()) {
                        r.scan(f.name.pos(), together);
                    }
                }
                let visible = f.alias.as_ref().map_or(f.name.name.text.as_str(), |a| &a.text);
                if let (true, Some(a)) = (scan.is_scalar(), &f.alias) {
                    columns[0].name = a.text.clone();
                }
                let row = if scan.is_value(columns.len()) { TableRow::Scalar } else { TableRow::Rows };
                if scan.ordinality {
                    columns.push(ColumnInfo { name: "ordinality".into(), data_type: DataType::BigInt });
                }
                let pos = f.alias.as_ref().map_or(f.name.pos(), |a| a.pos);
                let table = derived_with(visible, &f.columns, columns, &derivs, pos)?;
                out.push(Leaf { schema: None, visible, table, kind: NodeKind::Function(Arc::new(scan)), pos, row, object: None, policy: None });
                Ok(())
            }
        }
    }

    /// Buduje drzewo. `tables` to wszystkie tabele zapytania, `next` – numer pierwszej tabeli
    /// tego fragmentu. ON widzi tylko tabele ze swojego JOIN-a.
    pub(crate) fn node(&self, from: &From, tables: &[ScopeTable], kinds: &mut Vec<(NodeKind, Option<Bound>)>, next: &mut usize) -> Result<(Node, Vec<Merged>)> {
        let From::Join { left, right, kind, on } = from else {
            let width = tables[*next].table.columns.len();
            *next += 1;
            let (kind, filter) = kinds.remove(0);
            return Ok((Node { id: new_ids(1), width, filter, kind }, Vec::new()));
        };
        let first = *next;
        let (left, left_merged) = self.node(left, tables, kinds, next)?;
        let middle = *next;
        let (mut right, right_merged) = self.node(right, tables, kinds, next)?;
        let base = tables[first].offset;
        lateral(&mut right, base, *kind, &tables[middle])?;
        if let NodeKind::Function(f) = &left.kind {
            let mut columns = Vec::new();
            f.args.iter().for_each(|a| a.columns(&mut columns));
            if !columns.is_empty() {
                return Err(sql_err("0A000", "a function in FROM may refer only to tables in the same JOIN on its left"));
            }
        }
        if has_unresolved_lateral(&left) {
            return Err(sql_err("0A000", "a subquery in FROM may refer only to tables in the same JOIN on its left"));
        }
        let mut conditions = Vec::new();
        let mut merged = Vec::new();
        let (mut left_merged, mut right_merged) = (left_merged, right_merged);
        let natural = if let JoinOn::Natural { start, end } = *on {
            let names = natural_columns(&tables[first..middle], &left_merged, &tables[middle..*next]);
            if let Some(r) = self.session.recorder() {
                r.natural(start, end, &names);
            }
            names
        } else {
            Vec::new()
        };
        let names: &[Name] = match on {
            JoinOn::Using(names) => names,
            JoinOn::Natural { .. } => &natural,
            _ => &[],
        };
        for n in names {
            let l = self.using(n, &tables[first..middle], &left_merged)?;
            let r = self.using(n, &tables[middle..*next], &right_merged)?;
            let (l, r) = self.binder(tables, &[]).comparable("=", l, r).map_err(|e| e.or_at(n.pos))?;
            let coll = l.2.combine(&r.2).and_then(|d| d.resolve("=")).map_err(|e| e.or_at(n.pos))?;
            conditions.push(Bound::Compare(BinOp::Eq, coll, Box::new(l.0.clone()), Box::new(r.0.clone())));
            let named = |t: &ScopeTable| t.table.column(&n.text).map(|i| t.offset + i);
            let mut hides: Vec<usize> = tables[first..*next].iter().filter_map(named).collect();
            for m in [&mut left_merged, &mut right_merged] {
                if let Some(i) = m.iter().position(|m| m.name == n.text) {
                    hides.extend(m.remove(i).hides);
                }
            }
            let (mut both, ty, derivation) = common_type(vec![l, r], "JOIN/USING")?;
            let expr = match kind {
                JoinKind::Inner | JoinKind::Left => both.swap_remove(0),
                JoinKind::Right => both.swap_remove(1),
                JoinKind::Full => Bound::Coalesce(both),
            };
            merged.push(Merged { name: n.text.clone(), expr, ty, derivation, hides, before: base });
        }
        merged.append(&mut left_merged);
        merged.append(&mut right_merged);
        if let JoinOn::On(e) = on {
            conditions.extend(split(self.binder(&tables[first..*next], &merged).boolean(e, "JOIN/ON")?));
        }
        let mut j = Join { kind: *kind, left, right, on: None, output: None, keys: Vec::new() };
        for e in conditions.into_iter().map(|e| shift(e, base)) {
            match (side(&e, j.left.width), j.kind) {
                (Side::Left, JoinKind::Inner | JoinKind::Right) => j.left.add_filter(e),
                (Side::Right, JoinKind::Inner | JoinKind::Left) => j.right.add_filter(shift(e, j.left.width)),
                _ => add(&mut j.on, e),
            }
        }
        Ok((Node { id: new_ids(1), width: j.left.width + j.right.width, filter: None, kind: NodeKind::Join(Box::new(j)) }, merged))
    }
}

/// Wspólne kolumny `NATURAL JOIN`: nazwy obecne po obu stronach, bez powtórzeń, w kolejności, w jakiej `*` pokazuje
/// lewą stronę (kolumny złączone wcześniej przez `USING` stoją na jej początku). Dwuznaczność zgłasza `USING`.
fn natural_columns(left: &[ScopeTable], merged: &[Merged], right: &[ScopeTable]) -> Vec<Name> {
    let on_right = |name: &str| right.iter().any(|t| t.table.columns.iter().any(|c| c.name == name));
    let mut out: Vec<Name> = Vec::new();
    for (_, name) in star(left, merged) {
        if !out.iter().any(|n| n.text == name) && on_right(name) {
            out.push(Name { text: name.into(), pos: 0 });
        }
    }
    out
}

/// Kolumna pokazywana przez `*`: ze złączenia przez `USING` albo zwykła (tabela i numer kolumny w niej).
enum Shown<'a> {
    Merged(&'a Merged),
    Column(&'a ScopeTable<'a>, usize),
}

/// Kolumny, które pokazuje `*`, po kolei.
fn star<'a>(tables: &'a [ScopeTable<'a>], merged: &'a [Merged]) -> impl Iterator<Item = (Shown<'a>, &'a str)> {
    tables.iter().flat_map(move |t| {
        let first = merged.iter().filter(|m| m.before == t.offset).map(|m| (Shown::Merged(m), m.name.as_str()));
        let hidden = |i: usize| merged.iter().any(|m| m.hides.contains(&(t.offset + i)));
        let own = t.table.columns[..t.table.width()].iter().enumerate().filter(move |(i, _)| !hidden(*i));
        first.chain(own.map(move |(i, c)| (Shown::Column(t, i), c.name.as_str())))
    })
}

fn has_unresolved_lateral(n: &Node) -> bool {
    match &n.kind {
        NodeKind::LateralSelect(p) => !p.outer_columns().is_empty(),
        NodeKind::Join(j) => has_unresolved_lateral(&j.left),
        _ => false,
    }
}

/// Funkcja po prawej stronie JOIN-a, której argumenty czytają lewą stronę (zaczynającą się
/// od kolumny `base`), dostaje kolumny w numeracji lewego wiersza. Podzapytanie LATERAL – tak samo.
fn lateral(right: &mut Node, base: usize, kind: JoinKind, me: &ScopeTable) -> Result<()> {
    let bad_kind = || {
        let msg = format!("invalid reference to FROM-clause entry for table \"{}\"", me.visible);
        let mut e = sql_err("42P10", msg);
        if let Error::Sql(s) = &mut e {
            s.detail = Some("The combining JOIN type must be INNER or LEFT for a LATERAL reference.".into());
        }
        e
    };
    match &mut right.kind {
        NodeKind::Function(f) => {
            let mut columns = Vec::new();
            f.args.iter().for_each(|a| a.columns(&mut columns));
            if columns.is_empty() {
                return Ok(());
            }
            if columns.iter().any(|c| *c < base) {
                let msg = "a function in FROM may refer only to tables in the same JOIN on its left";
                return Err(sql_err("0A000", msg));
            }
            if !matches!(kind, JoinKind::Inner | JoinKind::Left) {
                return Err(bad_kind());
            }
            let f = Arc::make_mut(f);
            for a in &mut f.args {
                a.map_columns(0, &mut |c| Bound::Column(c - base));
            }
            f.lateral = true;
        }
        NodeKind::LateralSelect(p) => {
            let columns = p.outer_columns();
            if columns.is_empty() {
                return Ok(());
            }
            if columns.iter().any(|(_, c)| *c < base) {
                let msg = "a subquery in FROM may refer only to tables in the same JOIN on its left";
                return Err(sql_err("0A000", msg));
            }
            if !matches!(kind, JoinKind::Inner | JoinKind::Left) {
                return Err(bad_kind());
            }
            // kolumny zewnętrzne (poziom 1, także w zagnieżdżonych podzapytaniach) → numeracja lewego wiersza
            Arc::make_mut(p).each_expr(&mut |e| e.map_columns(1, &mut |c| Bound::Column(c - base)));
        }
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------- SELECT

/// Pierwszy SELECT z UNION – od niego pochodzą nazwy kolumn.
fn first_select(s: &Select) -> &Select {
    s.set.as_ref().and_then(|set| set.inputs.first()).map_or(s, first_select)
}

/// Nazwa kolumny wyniku bez aliasu (reguły PostgreSQL).
pub fn output_name(e: &Expr) -> String {
    match e {
        Expr::Column { name, .. } | Expr::Field { name, .. } => name.text.clone(),
        Expr::FieldAt { name, .. } => name.clone(),
        Expr::WholeRow { table, .. } => table.text.clone(),
        Expr::Expand(e) => output_name(e),
        Expr::Row(..) => "row".into(),
        Expr::Json(j) => j.op.name().into(),
        // operator jednoargumentowy zapisany jako wywołanie (`~ x`, `|/ x`) nie daje nazwy
        Expr::Call { name, .. } if matches!(name.as_str(), "~" | "|/" | "||/") => "?column?".into(),
        Expr::Call { name, .. } => name.clone(),
        Expr::Window { call, .. } => output_name(call),
        Expr::Boolean(_) => "bool".into(),
        Expr::Case { .. } => "case".into(),
        Expr::Exists(_) => "exists".into(),
        Expr::Scalar(s, _) => match first_select(s).items.first() {
            Some(SelectItem::Expr { expr, alias, .. }) => alias.clone().unwrap_or_else(|| output_name(expr)),
            _ => "?column?".into(),
        },
        Expr::Cast { expr, to, .. } => match output_name(expr) {
            n if n == "?column?" => match to {
                TypeName::Builtin(d) => d.internal_name().into(),
                TypeName::Custom { name, .. } => name.name.text.clone(),
            },
            n => n,
        },
        Expr::Collate { expr, .. } => output_name(expr),
        _ => "?column?".into(),
    }
}

/// Kolumna, od której element listy bez aliasu bierze nazwę (`t.a`, `a::text`) – jak w [`output_name`].
fn column_named(e: &Expr) -> Option<&Name> {
    match e {
        Expr::Column { name, .. } | Expr::Field { name, .. } => Some(name),
        Expr::Cast { expr, .. } | Expr::Collate { expr, .. } => column_named(expr),
        _ => None,
    }
}

/// Miejsce wywołania funkcji, od której element listy bez aliasu bierze nazwę – jak w [`output_name`].
fn call_named(e: &Expr) -> Option<usize> {
    match e {
        Expr::Call { pos, .. } => Some(*pos),
        Expr::Window { call: expr, .. } | Expr::Cast { expr, .. } | Expr::Collate { expr, .. } => call_named(expr),
        _ => None,
    }
}

/// Lista wyników (SELECT, RETURNING): wyrażenia, ich sortowania i opisy kolumn. `targets` = typy kolumn, do
/// których trafi wynik (INSERT ... SELECT) – przejmuje je literał bez typu.
#[allow(clippy::type_complexity)]
pub fn bind_items_with_derivations(
    b: &Binder,
    list: &[SelectItem],
    targets: &[DataType],
) -> Result<(Vec<Bound>, Vec<Derivation>, Vec<ColumnInfo>, Vec<usize>)> {
    let mut items = Vec::new();
    let mut derivs = Vec::new();
    let mut columns = Vec::new();
    let mut untyped = Vec::new();
    // `VALUES (t.*, 1)`: nazwy `column1`, `column2`... liczą się po rozwinięciu
    let numbered = list.iter().any(|i| matches!(i, SelectItem::Expr { expr: Expr::Expand(_), alias: Some(_), .. }));
    let mut add = |items: &mut Vec<Bound>, derivs: &mut Vec<Derivation>, columns: &mut Vec<ColumnInfo>, e: &Expr, name: String| {
        let mut bound = b.bind(e)?;
        if let Some(t) = targets.get(items.len()) {
            bound = coerce(bound, *t)?;
        }
        if bound.1 == expr::Ty::Unknown {
            untyped.push(items.len());
        }
        let (bound, data_type, deriv) = expr::output_with_derivation(bound)?;
        items.push(bound);
        derivs.push(deriv);
        columns.push(ColumnInfo { name: if numbered { format!("column{}", items.len()) } else { name }, data_type });
        Ok::<_, Error>(())
    };
    for item in list {
        match item {
            SelectItem::All { schema, table: q, pos } => {
                let one;
                let tables = match q {
                    None => b.tables,
                    Some(q) => match b.qualified(schema.as_ref(), q) {
                        Some(t) => {
                            one = [*t];
                            &one[..]
                        }
                        // tabela z zapytania zewnętrznego albo zmienna wierszowa PL/pgSQL
                        None => {
                            for (name, e) in b.expand_row(&Expr::WholeRow { schema: schema.clone(), table: q.clone() })? {
                                add(&mut items, &mut derivs, &mut columns, &e, name)?;
                            }
                            continue;
                        }
                    },
                };
                if tables.is_empty() {
                    return Err(sql_err_at("42601", "SELECT * with no tables specified is not valid", *pos));
                }
                let merged = if q.is_none() { b.merged } else { &[] };
                let mut expanded = Vec::new();
                for (shown, name) in star(tables, merged) {
                    let (bound, data_type, deriv, column) = match shown {
                        Shown::Merged(m) => (m.expr.clone(), m.ty, m.derivation.clone(), None),
                        Shown::Column(t, i) => {
                            let c = &t.table.columns[i];
                            (t.value(i)?, c.ty, c.derivation(), Some((t, i)))
                        }
                    };
                    items.push(bound);
                    derivs.push(deriv);
                    columns.push(ColumnInfo { name: name.into(), data_type });
                    expanded.push((column, name));
                }
                if let Some(r) = b.session.and_then(|s| s.recorder()) {
                    r.star(*pos, &expanded);
                }
            }
            SelectItem::Expr { expr: Expr::Expand(e), .. } => {
                for (name, e) in b.expand_row(e)? {
                    add(&mut items, &mut derivs, &mut columns, &e, name)?;
                }
            }
            SelectItem::Expr { expr: e, alias, end } => {
                if let (None, Some(r)) = (alias, b.session.and_then(|s| s.recorder())) {
                    if let Some(name) = column_named(e) {
                        r.item(name.pos, *end);
                    } else if let Some(call) = call_named(e) {
                        r.call_item(call, *end);
                    }
                }
                add(&mut items, &mut derivs, &mut columns, e, alias.clone().unwrap_or_else(|| output_name(e)))?;
            }
        }
    }
    Ok((items, derivs, columns, untyped))
}

/// LIMIT lub OFFSET; NULL = brak.
pub fn row_count(b: &Binder, e: Option<&Expr>, what: &str) -> Result<Option<Bound>> {
    let Some(e) = e else { return Ok(None) };
    let n = b.bind(e).map_err(|err| match err {
        Error::Sql(s) if s.code == "42703" => sql_err("42P10", format!("argument of {what} must not contain variables")),
        err => err,
    })?;
    let (e, t) = match n {
        (Bound::Const(Value::Null), ..) => return Ok(None),
        (Bound::Const(Value::Text(s)), expr::Ty::Unknown, _) => return Ok(Some(Bound::Const(parse_text(&s, DataType::BigInt)?))),
        n @ (Bound::Param(_), expr::Ty::Unknown, _) => expr::output(coerce(n, DataType::BigInt)?)?,
        n => expr::output(n)?,
    };
    if !t.is_number() {
        return Err(sql_err("42804", format!("argument of {what} must be type bigint, not type {}", t.shown())));
    }
    Ok(Some(Bound::Cast { expr: Box::new(e), to: DataType::BigInt, explicit: false }))
}

/// Plan zapytania i opis kolumn wyniku.
pub fn select(cx: Context, s: &Select, targets: &[DataType]) -> Result<(SelectPlan, Vec<ColumnInfo>)> {
    if s.with.is_empty() { body(cx, s, targets) } else { with_query(cx, s, targets) }
}

/// Zapytanie, gdy nazwy z jego WITH są już znane.
pub fn body(cx: Context, s: &Select, targets: &[DataType]) -> Result<(SelectPlan, Vec<ColumnInfo>)> {
    if let Some(set) = &s.set {
        if let Some(l) = s.locks.first() {
            return Err(sql_err("0A000", format!("{} is not allowed with UNION/INTERSECT/EXCEPT", l.strength.clause())));
        }
        return set_query(cx, s, set, targets);
    }
    let f = match &s.from {
        None => {
            check_locks(&s.locks, &[])?;
            return cx.select(s, targets, &[], &[], None);
        }
        // najczęstszy przypadek bez list na stercie: alokacje są tu droższe niż reszta analizy
        Some(From::Table(t)) => {
            let mut leaf = cx.table(t)?;
            if !s.locks.is_empty() {
                check_locks(&s.locks, &[(leaf.visible, &leaf.kind, false)])?;
                may_lock(cx, &s.locks, std::slice::from_mut(&mut leaf))?;
            }
            let locking = lock_plan(&s.locks, &[(leaf.visible, &leaf.kind, 0)]);
            let node = Node { id: new_ids(1), width: leaf.table.columns.len(), filter: leaf.policy, kind: leaf.kind };
            let (mut plan, columns) = cx.select(
                s,
                targets,
                &[ScopeTable { schema: leaf.schema.as_deref(), visible: leaf.visible, table: &leaf.table, offset: 0, row: TableRow::Rows }],
                &[],
                Some(node),
            )?;
            plan.locking = locking;
            return Ok((plan, columns));
        }
        Some(f) => f,
    };
    let mut leaves = Vec::new();
    cx.leaves(f, &mut leaves)?;
    if !s.locks.is_empty() {
        let mut nullable = Vec::with_capacity(leaves.len());
        nullable_sides(f, false, &mut nullable);
        let described: Vec<_> = leaves.iter().zip(nullable).map(|(l, n)| (l.visible, &l.kind, n)).collect();
        check_locks(&s.locks, &described)?;
        may_lock(cx, &s.locks, &mut leaves)?;
    }
    let mut tables: Vec<ScopeTable> = Vec::with_capacity(leaves.len());
    let mut kinds = Vec::with_capacity(leaves.len());
    let mut offset = 0;
    let locking = match s.locks.is_empty() {
        true => None,
        false => {
            let mut at = 0;
            let described: Vec<_> = leaves.iter().map(|l| {
                at += l.table.columns.len();
                (l.visible, &l.kind, at - l.table.columns.len())
            }).collect();
            lock_plan(&s.locks, &described)
        }
    };
    for Leaf { schema, visible, table, kind, pos, row, policy, .. } in &mut leaves {
        if !visible.is_empty() && tables.iter().any(|t| t.visible == *visible) {
            return Err(sql_err_at("42712", format!("table name \"{visible}\" specified more than once"), *pos));
        }
        tables.push(ScopeTable { schema: schema.as_deref(), visible, table, offset, row: *row });
        kinds.push((std::mem::replace(kind, NodeKind::Rows(Arc::default())), policy.take()));
        offset += table.columns.len();
    }
    let (node, merged) = cx.node(f, &tables, &mut kinds, &mut 0)?;
    let (mut plan, columns) = cx.select(s, targets, &tables, &merged, Some(node))?;
    plan.locking = locking;
    Ok((plan, columns))
}

/// `FOR UPDATE` i podobne wymagają prawa `UPDATE` do choć jednej kolumny blokowanej tabeli, a jej wiersze muszą spełnić także polityki `UPDATE`.
fn may_lock(cx: Context, locks: &[Lock], leaves: &mut [Leaf]) -> Result<()> {
    for l in leaves {
        if let Some(o) = &l.object
            && locks.iter().any(|k| k.of.is_empty() || k.of.iter().any(|n| n.text == l.visible))
        {
            privileges::check_any(cx.session, o, privileges::UPDATE)?;
            if let NodeKind::Table(t) = &l.kind
                && let Some(rules) = Rules::of(cx.session, t)?
            {
                l.policy = policy::before(rules.using(&cx.plain(), PolicyCommand::Update)?, l.policy.take());
            }
        }
    }
    Ok(())
}

/// Dla każdego liścia FROM (w kolejności `leaves`): czy leży po stronie uzupełnianej NULL-ami w złączeniu zewnętrznym.
fn nullable_sides(f: &From, null: bool, out: &mut Vec<bool>) {
    match f {
        From::Join { left, right, kind, .. } => {
            nullable_sides(left, null || matches!(kind, JoinKind::Right | JoinKind::Full), out);
            nullable_sides(right, null || matches!(kind, JoinKind::Left | JoinKind::Full), out);
        }
        _ => out.push(null),
    }
}

/// Klauzule `FOR UPDATE` wobec źródeł z FROM: (nazwa, rodzaj, czy po stronie NULL-i). Sprawdzenia i komunikaty jak
/// w PostgreSQL; samą blokadą jest transakcja pisząca, którą taki SELECT bierze w całości (jeden pisarz naraz).
fn check_locks(locks: &[Lock], leaves: &[(&str, &NodeKind, bool)]) -> Result<()> {
    for l in locks {
        let what = l.strength.clause();
        let mut nullable = false;
        if l.of.is_empty() {
            // bez OF: wszystkie tabele i podzapytania; funkcje i WITH są pomijane
            nullable = leaves.iter().any(|(_, k, n)| *n && matches!(k, NodeKind::Table(_) | NodeKind::Select(_) | NodeKind::LateralSelect(_)));
        }
        for n in &l.of {
            let Some((_, kind, null)) = leaves.iter().find(|(name, ..)| *name == n.text) else {
                let msg = format!("relation \"{}\" in {what} clause not found in FROM clause", n.text);
                return Err(sql_err_at("42P01", msg, n.pos));
            };
            match kind {
                NodeKind::Function(_) => return Err(sql_err_at("0A000", format!("{what} cannot be applied to a function"), n.pos)),
                NodeKind::Cte(_) | NodeKind::Recursive(_) | NodeKind::Working(_) => {
                    return Err(sql_err_at("0A000", format!("{what} cannot be applied to a WITH query"), n.pos));
                }
                _ => nullable |= *null,
            }
        }
        if nullable {
            return Err(sql_err("0A000", format!("{what} cannot be applied to the nullable side of an outer join")));
        }
    }
    Ok(())
}

impl Context<'_> {
    /// Reszta zapytania, gdy FROM jest już znane.
    pub fn select(&self, s: &Select, targets: &[DataType], tables: &[ScopeTable], merged: &[Merged], mut from: Option<Node>) -> Result<(SelectPlan, Vec<ColumnInfo>)> {
        let aggregates = RefCell::default();
        let where_b = self.binder(tables, merged);
        let windows = RefCell::default();
        let group_b = Binder { aggregates: Some(&aggregates), ..where_b };
        let srfs = RefCell::default();
        let b = Binder { windows: Ok(&windows), srfs: Ok(&srfs), named_windows: &s.windows, ..group_b };
        b.check_named_windows()?;
        let (mut items, item_derivations, columns, untyped) = bind_items_with_derivations(&b, &s.items, targets)?;
        let mut distinct_collations = Vec::new();
        let first_only = !s.distinct_on.is_empty();
        if s.distinct && !first_only {
            for (c, d) in columns.iter().zip(&item_derivations) {
                c.data_type.require(false)?;
                distinct_collations.push(d.resolve("SELECT DISTINCT")?);
            }
        }
        let mut filter = s.filter.as_ref().map(|f| where_b.boolean(f, "WHERE")).transpose()?;
        let mut having = s.having.as_ref().map(|f| group_b.boolean(f, "HAVING")).transpose()?;
        let mut order = Vec::new();
        let order_b = Binder { same_srf: true, ..b };
        for o in &s.order {
            let (expr, collation) = listed_expr(&order_b, o, &items, &item_derivations, &columns, "ORDER BY")?;
            if s.distinct && !first_only && !items.contains(&expr) {
                let msg = "for SELECT DISTINCT, ORDER BY expressions must appear in select list";
                return Err(sql_err_at("42P10", msg, o.pos));
            }
            order.push(SortKey { expr, desc: o.desc, nulls_first: o.nulls_first, collation });
        }
        let distinct_on = match first_only {
            true => distinct_on(&order_b, s, &items, &item_derivations, &columns, &mut order)?,
            false => 0,
        };
        let mut keys = Vec::new();
        let mut key_collations = Vec::new();
        let keys_b = Binder { srfs: Ok(&srfs), same_srf: true, ..where_b };
        let mut key_of = Vec::with_capacity(s.group.len());
        for g in &s.group {
            let (e, coll) = listed_expr(&keys_b, g, &items, &item_derivations, &columns, "GROUP BY")?;
            let inside = match srfs.borrow().is_empty() {
                true => Vec::new(),
                false => argument_kinds(&srfs.borrow(), &e),
            };
            if e.has_aggregate() || inside.iter().any(|k| k.0) {
                return Err(sql_err_at("42803", "aggregate functions are not allowed in GROUP BY", g.pos));
            }
            if e.has_window() || inside.iter().any(|k| k.1) {
                return Err(sql_err_at("42P20", "window functions are not allowed in GROUP BY", g.pos));
            }
            let seen = keys.iter().zip(&key_collations).position(|(k, kc)| *k == e && *kc == coll);
            key_of.push(seen.unwrap_or(keys.len()));
            if seen.is_none() {
                keys.push(e);
                key_collations.push(coll);
            }
        }
        let sets = match &s.grouping {
            Some(g) => grouping_sets(g, &key_of)?,
            None => Vec::new(),
        };
        let mut aggregates = aggregates.take();
        let mut windows = windows.take();
        let mut srfs = srfs.take();
        if let Some(l) = s.locks.first() {
            // kolejność sprawdzeń jak w PostgreSQL (`CheckSelectLocking`)
            let reason = [
                (s.distinct, "DISTINCT clause"),
                (s.is_grouped(), "GROUP BY clause"),
                (s.having.is_some(), "HAVING clause"),
                (!aggregates.is_empty(), "aggregate functions"),
                (!windows.is_empty(), "window functions"),
                (!srfs.is_empty(), "set-returning functions in the target list"),
            ];
            if let Some((_, why)) = reason.iter().find(|r| r.0) {
                return Err(sql_err("0A000", format!("{} is not allowed with {why}", l.strength.clause())));
            }
        }
        let mut width = from.as_ref().map_or(0, |n| n.width);
        let counts = Binder { session: None, ..self.plain() };
        let limit = row_count(&counts, s.limit.as_ref(), "LIMIT")?;
        let offset = row_count(&counts, s.offset.as_ref(), "OFFSET")?;

        let mut expand = (!srfs.is_empty()).then(Box::<Expansion>::default);
        let mut group = None;
        if !keys.is_empty() || !sets.is_empty() || !aggregates.is_empty() || having.is_some() {
            let distinct_keys = keys.len();
            let calls = grouping_calls(&mut aggregates, &keys)?;
            // kolumny dopisane do kluczy dzięki kluczowi głównemu tabeli: zapytanie, które je czyta, od niego zależy
            let mut by_key = Vec::new();
            for t in tables {
                let first = keys.len();
                let key = t.table.determining_key();
                if !key.is_empty()
                    && key.iter().all(|c| {
                        let found = keys.iter().zip(&key_collations).position(|(k, kc)| *k == Bound::Column(t.offset + c) && *kc == t.table.columns[*c].collation);
                        // klucz główny musi być w każdym zestawie, inaczej grupa miałaby wiele wartości pozostałych kolumn
                        found.is_some_and(|i| i >= distinct_keys || sets.iter().all(|s| s.contains(&i)))
                    })
                {
                    for c in 0..t.table.columns.len() {
                        let col = Bound::Column(t.offset + c);
                        if !keys.contains(&col) {
                            keys.push(col);
                            key_collations.push(t.table.columns[c].collation.clone());
                        }
                    }
                    by_key.push((t.table, first..keys.len()));
                }
            }
            let mut place = vec![None; srfs.len()];
            if let Some(x) = &mut expand {
                x.stages[expand::GROUP] = expand::place(&srfs, expand::used(&keys), width, &mut place);
            }
            if super::cursor::has_keys(s)
                && let Some(last) = items.last_mut()
            {
                *last = Bound::Const(Value::Null); // wiersz grupy nie jest wierszem tabeli
            }
            let ungrouped = |c: usize| {
                let t = tables.iter().rev().find(|t| t.offset <= c);
                let name = t.map_or(String::new(), |t| format!("{}.{}", t.visible, t.table.columns[c - t.offset].name));
                sql_err("42803", format!("column \"{name}\" must appear in the GROUP BY clause or be used in an aggregate function"))
            };
            let mut later = Vec::new();
            // stała z GROUP BY (`SELECT 5 ... GROUP BY ROLLUP (1)`) jest kluczem tylko jako cała kolumna wyniku; wewnątrz wyrażenia zostaje sobą, jak w PostgreSQL
            let whole = items.iter_mut().chain(order.iter_mut().map(|o| &mut o.expr)).map(|e| (e, true));
            for (e, whole) in whole.chain(having.iter_mut().chain(windows.iter_mut().flat_map(Window::exprs)).map(|e| (e, false))) {
                match keys.iter().position(|k| whole && k == e) {
                    Some(i) => *e = Bound::Column(i),
                    None => e.over_groups(&keys).map_err(ungrouped)?,
                }
                if expand.is_some() {
                    later.append(&mut expand::used([&*e]));
                }
            }
            // funkcje liczone po grupowaniu też widzą już tylko grupy; argumenty mają mniejsze numery niż funkcja
            for i in (0..srfs.len()).rev() {
                if later.contains(&i) {
                    srfs[i].args.iter_mut().try_for_each(|a| a.over_groups(&keys)).map_err(ungrouped)?;
                    later.append(&mut expand::used(&srfs[i].args));
                }
            }
            for a in aggregates.iter_mut().flat_map(|a| &mut a.direct) {
                a.over_groups(&keys).map_err(|c| {
                    ungrouped(c).with_detail("Direct arguments of an ordered-set aggregate must use only grouped columns.")
                })?;
            }
            if operator::is_traced() {
                let mut read = Vec::new();
                let args = later.iter().flat_map(|&i| &srfs[i].args).chain(aggregates.iter().flat_map(|a| &a.direct));
                let rest = having.iter().chain(windows.iter_mut().flat_map(Window::exprs).map(|e| &*e)).chain(args);
                items.iter().chain(order.iter().map(|o| &o.expr)).chain(rest).for_each(|e| e.columns(&mut read));
                for (t, added) in by_key {
                    if read.iter().any(|c| added.contains(c)) {
                        operator::trace(|| catalog::table_key(&t.schema, &t.name));
                    }
                }
            }
            keys.iter_mut().for_each(|k| k.over_srfs(&place));
            width = keys.len() + aggregates.len();
            group = Some(Box::new(GroupPlan {
                // jeden zestaw to zwykłe grupowanie; klucze dopisane przez klucz główny należą do każdego
                sets: (sets.len() > 1).then(|| {
                    let mark = |s: Vec<usize>| (0..keys.len()).map(|i| i >= distinct_keys || s.contains(&i)).collect();
                    Box::new(GroupingSets { sets: sets.into_iter().map(mark).collect(), calls })
                }),
                keys,
                key_collations,
                distinct_keys,
                aggregates,
                having,
            }));
        }
        if !windows.is_empty() {
            srfs.iter_mut().flat_map(|f| &mut f.args).for_each(|e| e.over_windows(width));
            items.iter_mut().chain(order.iter_mut().map(|o| &mut o.expr)).for_each(|e| e.over_windows(width));
        }
        if let Some(x) = &mut expand {
            let mut place = vec![None; srfs.len()];
            let sorted = expand::used(order.iter().map(|o| &o.expr));
            x.before_sort = !sorted.is_empty() || (first_only && s.order.is_empty()); // jak w PostgreSQL: z ORDER BY dopiero po wyborze wierszy
            let chosen = expand::used(&items).into_iter().chain(sorted).collect();
            x.stages[expand::LAST] = expand::place(&srfs, chosen, width + windows.len(), &mut place);
            items.iter_mut().chain(order.iter_mut().map(|o| &mut o.expr)).for_each(|e| e.over_srfs(&place));
        }
        if let Some(node) = &mut from {
            match (&node.kind, filter.take()) {
                (NodeKind::Join(_) | NodeKind::Select(_), Some(f)) => split(f).into_iter().for_each(|e| node.add_filter(e)),
                (_, f) => node.filter = policy::before(node.filter.take().map_or_else(Vec::new, split), f),
            }
            node.find_keys();
        }
        Ok((
            SelectPlan {
                ids: new_ids(explain::STEPS),
                from,
                filter,
                group,
                windows,
                expand,
                items,
                item_derivations,
                distinct: s.distinct,
                distinct_on,
                distinct_collations,
                order,
                limit,
                ties: s.ties,
                offset,
                untyped,
                locking: None,
            },
            columns,
        ))
    }
}

/// Zamienia argumenty `GROUPING(...)` na numery kluczy grupowania.
fn grouping_calls(aggregates: &mut [Aggregate], keys: &[Bound]) -> Result<Vec<(usize, Vec<usize>)>> {
    let mut out = Vec::new();
    for (i, a) in aggregates.iter_mut().enumerate().filter(|(_, a)| a.kind == AggKind::Grouping) {
        let find = |k: SortKey| {
            keys.iter()
                .position(|x| *x == k.expr)
                .ok_or_else(|| sql_err("42803", "arguments to GROUPING must be grouping expressions of the associated query level"))
        };
        out.push((i, std::mem::take(&mut a.order).into_iter().map(find).collect::<Result<_>>()?));
    }
    Ok(out)
}

/// `DISTINCT ON (wyrażenia)`: ORDER BY musi się od nich zaczynać (w dowolnej kolejności), a brakujące są dopisywane na jego końcu, jak w
/// PostgreSQL. Dzięki temu wiersze jednej grupy stoją po sortowaniu obok siebie. Zwraca liczbę kluczy grupy na początku `order`.
fn distinct_on(b: &Binder, s: &Select, items: &[Bound], derivs: &[Derivation], columns: &[ColumnInfo], order: &mut Vec<SortKey>) -> Result<usize> {
    let mut wanted: Vec<(SortKey, usize)> = Vec::new();
    for o in &s.distinct_on {
        let (expr, collation) = listed_expr(b, o, items, derivs, columns, "DISTINCT ON")?;
        if !wanted.iter().any(|(k, _)| k.expr == expr) {
            wanted.push((SortKey { expr, desc: false, nulls_first: false, collation }, o.pos));
        }
    }
    let is_wanted = |k: &SortKey| wanted.iter().any(|(w, _)| w.expr == k.expr);
    let mut seen: Vec<Bound> = Vec::new();
    order.retain(|k| {
        let repeated = seen.contains(&k.expr);
        seen.push(k.expr.clone());
        !repeated
    });
    let n = order.iter().take_while(|k| is_wanted(k)).count();
    if n < order.len() && n < wanted.len() {
        let missing = wanted.iter().find(|(w, _)| !order[..n].iter().any(|k| k.expr == w.expr));
        let msg = "SELECT DISTINCT ON expressions must match initial ORDER BY expressions";
        return Err(sql_err_at("42P10", msg, missing.map_or(0, |m| m.1)));
    }
    let count = wanted.len();
    for (key, _) in wanted {
        if !order.iter().any(|k| k.expr == key.expr) {
            order.push(key);
        }
    }
    Ok(count)
}

/// Dla każdej funkcji zwracającej wiersze użytej w wyrażeniu (także w argumentach innej): czy jej argumenty mają agregat i okno.
fn argument_kinds(srfs: &[FuncScan], e: &Bound) -> Vec<(bool, bool)> {
    let chosen = expand::with_arguments(srfs, expand::used([e]));
    let kinds = |f: &FuncScan| (f.args.iter().any(Bound::has_aggregate), f.args.iter().any(Bound::has_window));
    srfs.iter().zip(chosen).filter(|s| s.1).map(|s| kinds(s.0)).collect()
}

/// Pozycja ORDER BY / GROUP BY: numer kolumny wyniku, jej nazwa albo dowolne wyrażenie.
/// Gdy nazwa pasuje i do wyniku, i do tabeli: ORDER BY bierze wynik, GROUP BY – tabelę.
fn listed_expr(
    b: &Binder,
    o: &OrderItem,
    items: &[Bound],
    derivs: &[Derivation],
    columns: &[ColumnInfo],
    what: &str,
) -> Result<(Bound, Collation)> {
    let (e, ty, d) = listed_typed(b, o, items, derivs, columns, what)?;
    ty.require(what != "GROUP BY").map_err(|e| e.or_at(o.pos))?;
    let coll = d.resolve(what).map_err(|e| e.or_at(o.pos))?;
    Ok((e, coll))
}

fn listed_typed(
    b: &Binder,
    o: &OrderItem,
    items: &[Bound],
    derivs: &[Derivation],
    columns: &[ColumnInfo],
    what: &str,
) -> Result<(Bound, DataType, Derivation)> {
    match &o.expr {
        Expr::Number(n) => {
            let Ok(n) = n.parse::<i64>() else {
                return Err(sql_err_at("42601", format!("non-integer constant in {what}"), o.pos));
            };
            let i = usize::try_from(n).ok().and_then(|n| n.checked_sub(1));
            i.and_then(|i| Some((items.get(i)?.clone(), columns[i].data_type, derivs[i].clone())))
                .ok_or_else(|| sql_err_at("42P10", format!("{what} position {n} is not in select list"), o.pos))
        }
        Expr::String(_) | Expr::Boolean(_) | Expr::Null => {
            Err(sql_err_at("42601", format!("non-integer constant in {what}"), o.pos))
        }
        Expr::Column { schema: None, table: None, name }
            if columns.iter().any(|c| c.name == name.text)
                && (what != "GROUP BY" || !b.has_column(&name.text)) =>
        {
            let mut hits = columns.iter().enumerate().filter(|(_, c)| c.name == name.text);
            let (idx, column) = hits.next().expect("checked above");
            let first = &items[idx];
            // ta sama kolumna wybrana dwa razy nie jest niejednoznaczna
            if hits.any(|(i, _)| &items[i] != first) {
                return Err(sql_err_at("42702", format!("{what} \"{}\" is ambiguous", name.text), o.pos));
            }
            Ok((first.clone(), column.data_type, derivs[idx].clone()))
        }
        e => b.output_with_derivation(e),
    }
}
