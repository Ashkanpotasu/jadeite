//! Wykonywanie planu SELECT wiersz po wierszu. Wszystkie operatory (skany, JOIN-y, podzapytania)
//! czytają przez jeden [`Cx`], każdy pożycza z niego źródło stron tylko na chwilę odczytu.

use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use super::access::{self, Choice, Cursor, Estimates, Place, Wanted, choose_access, conjuncts, equality_access};
use super::order;
use super::ast::{BinOp, JoinKind, SetKind};
use super::catalog::{Index, Part, Table};
use super::interval::Interval;
use super::sample::Sample;
use super::codec::{ALL_COLUMNS, Columns, push_nullable, push_nullable_collated, row_key};
use super::collation::Collation;
use super::plan::LockPlan;
use super::routine::{Function, Host};
use crate::rowlock;
use super::json::{self, Tree};
use super::jsonfn;
use super::vecfn;
use super::expand::{self, Expanding};
use super::explain;
use super::aggregate::UserAggregate;
use super::expr::{AggKind, Aggregate, Bound, RunSubquery, SharedRow, Subqueries, Subquery, SubqueryKind, InExpr, eval, eval_bool, quantified_with};
use super::numeric::Numeric;
use super::orderedset::{self, OrderedSet};
use super::plan::{GroupPlan, GroupingSets, Join, Node, NodeKind, SelectPlan, SortKey};
use super::rowcmp;
use super::sets::{Recursive, SetPlan};
use super::srf::Scan;
use super::array::{self, Array};
use super::types::{DataType, Value, float_overflow, out_of_range, real};
use super::settings::Settings;
use super::spill;
use super::window;
use super::zone;
use crate::btree::{BTree, Root, Source};
use crate::error::{Error, Result, sql_err};
use crate::interrupt;
use crate::pager::PageRead;

/// Kontekst wykonania: skąd czytać strony i wartości parametrów.
pub struct Cx<'a> {
    pub source: RefCell<Source<'a>>,
    params: Cow<'a, [Value]>,
    /// Wiersze ostatniego kroku zapytań rekurencyjnych, wg numeru.
    working: RefCell<HashMap<usize, Arc<Vec<Vec<Value>>>>>,
    /// Ustawienia sesji (`SET`).
    pub settings: Settings,
    pub estimates: Estimates,
    /// Potrzebne tylko funkcjom użytkownika.
    host: Option<Host<'a>>,
    /// Osobny widok zapisu, gdy `source` jest snapshotem (`SELECT fn() FROM t`, w którym `fn` zmienia `t`).
    writer: Option<RefCell<&'a mut (dyn crate::pager::PageRead + 'a)>>,
    /// `EXPLAIN ANALYZE`: mierz każdy krok.
    pub traced: bool,
}

/// Część [`Cx`] należąca do jednego zapytania. Pętla w PL/pgSQL odkłada ją na czas swojej treści, która liczy inne zapytania.
#[derive(Default)]
pub struct LoopState<'a> {
    params: Cow<'a, [Value]>,
    working: HashMap<usize, Arc<Vec<Vec<Value>>>>,
    estimates: Estimates,
}

/// Wynik podzapytania niezależnego od wiersza zewnętrznego.
#[derive(Debug)]
pub struct Results {
    /// Pierwsza kolumna.
    values: Vec<Value>,
    /// Całe wiersze – tylko dla porównania z krotką.
    rows: Vec<Vec<Value>>,
    /// Dla IN: skrót wartości → numery w `values` albo `rows` (wiersze z NULL-em są osobno, pod pustym skrótem).
    index: HashMap<Vec<u8>, Vec<usize>>,
    has_null: bool,
}

/// Największy wynik `IN (SELECT ...)`, którym szukamy po kluczu zamiast czytać całą tabelę.
const MAX_LOOKUPS: usize = 1000;

impl<'a> Cx<'a> {
    pub fn new(source: Source<'a>) -> Cx<'a> {
        Cx::with_params(source, Cow::Borrowed(&[]))
    }

    /// Dla planu, w którym parametry są jako [`Bound::Param`].
    pub fn with_params(source: Source<'a>, params: Cow<'a, [Value]>) -> Cx<'a> {
        Cx {
            source: RefCell::new(source),
            params,
            working: RefCell::default(),
            settings: Settings::default(),
            estimates: Estimates::default(),
            host: None,
            writer: None,
            traced: explain::tracing(),
        }
    }

    /// Zaczyna następne zapytanie z tymi wartościami parametrów.
    pub fn start(&mut self, params: Vec<Value>) {
        self.params = Cow::Owned(params);
        self.estimates = Estimates::default();
    }

    /// Tabele, które czyta następne zapytanie ([`Host::reading`]).
    pub fn set_reading(&mut self, tables: Option<Arc<[String]>>) {
        if let Some(h) = &mut self.host {
            h.reading = tables;
        }
    }

    /// Nowa chwila `now()` po `COMMIT` w procedurze.
    pub fn set_now(&mut self, now: i64) {
        if let Some(h) = &mut self.host {
            h.now = now.into();
        }
    }

    pub fn swap(&mut self, s: &mut LoopState<'a>) {
        std::mem::swap(&mut self.params, &mut s.params);
        std::mem::swap(self.working.get_mut(), &mut s.working);
        std::mem::swap(&mut self.estimates, &mut s.estimates);
    }

    pub fn with_host(mut self, host: Host<'a>) -> Cx<'a> {
        self.host = Some(host);
        self
    }

    pub fn with_writer(mut self, writer: &'a mut (dyn crate::pager::PageRead + 'a)) -> Cx<'a> {
        self.writer = Some(RefCell::new(writer));
        self
    }

    /// Ten sam kontekst z ustawieniami sesji.
    pub fn with_settings(mut self, settings: &Settings) -> Cx<'a> {
        self.settings = settings.clone();
        self
    }

    /// Czy baza danych jest szyfrowana (pliki rozlania na dysku dostaną wtedy klucz sesyjny).
    pub(crate) fn is_encrypted(&self) -> bool {
        self.source.borrow().is_encrypted()
    }

    /// Wartości pierwszej kolumny, najwyżej `limit`.
    fn values(&self, plan: Arc<SelectPlan>, limit: usize) -> Result<Vec<Value>> {
        let mut query = Query::new(plan);
        let mut out = Vec::new();
        while out.len() < limit
            && let Some(row) = query.next(self)?
        {
            out.push(row.into_iter().next().unwrap_or(Value::Null));
        }
        Ok(out)
    }

    /// Wiersze podzapytania; dla `krotka op (SELECT ...)` najwyżej dwa, bo drugi to już błąd.
    fn rows(&self, plan: Arc<SelectPlan>, kind: &SubqueryKind) -> Result<Vec<Vec<Value>>> {
        let limit = if matches!(kind, SubqueryKind::CompareRow { single: true, .. } | SubqueryKind::Column { .. }) { 2 } else { usize::MAX };
        let mut query = Query::new(plan);
        let mut out = Vec::new();
        while out.len() < limit
            && let Some(row) = query.next(self)?
        {
            out.push(row);
        }
        Ok(out)
    }

    /// Jak [`Cx::cached`], ale dla porównania z krotką.
    fn cached_rows<'q>(&self, q: &'q Subquery) -> Result<&'q Results> {
        if let Some(r) = q.cache.get() {
            return Ok(r);
        }
        let rows = self.rows(q.plan.clone(), &q.kind)?;
        let mut index: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
        for (i, row) in rows.iter().enumerate() {
            let key = if row.iter().any(Value::is_null) { Vec::new() } else { bucket(row, q.kind.collations()) };
            index.entry(key).or_default().push(i);
        }
        Ok(q.cache.get_or_init(|| Results { values: Vec::new(), rows, index, has_null: false }))
    }

    fn shared_column(&self, q: &Subquery, index: usize, shared: &SharedRow, row: &[Value]) -> Result<Value> {
        let taken = |known: &mut Vec<Option<Value>>| match q.outer.is_empty() {
            true => known.get(index).cloned().flatten(), // jeden wynik dla wszystkich wierszy
            false => known.get_mut(index).and_then(Option::take),
        };
        if let Some(v) = taken(&mut shared.0.lock().unwrap()) {
            return Ok(v);
        }
        let mut rows = self.rows(q.plan_for(row), &q.kind)?;
        if rows.len() > 1 {
            return Err(too_many_rows());
        }
        let found = rows.pop().unwrap_or_else(|| vec![Value::Null; q.plan.items.len()]);
        let mut known = shared.0.lock().unwrap();
        *known = found.into_iter().map(Some).collect();
        Ok(taken(&mut known).unwrap_or(Value::Null))
    }

    /// Wynik podzapytania niezależnego od wiersza – liczony raz.
    fn cached<'q>(&self, q: &'q Subquery) -> Result<&'q Results> {
        if let Some(r) = q.cache.get() {
            return Ok(r);
        }
        let limit = match q.kind {
            SubqueryKind::Exists => 1,
            SubqueryKind::Scalar | SubqueryKind::Column { .. } => 2,
            SubqueryKind::Compare { .. } | SubqueryKind::Test { .. } | SubqueryKind::CompareRow { .. } | SubqueryKind::Array(_) => usize::MAX,
        };
        let values = self.values(q.plan.clone(), limit)?;
        let mut r = Results { has_null: values.iter().any(Value::is_null), values, rows: Vec::new(), index: HashMap::new() };
        if matches!(q.kind, SubqueryKind::Compare { op: BinOp::Eq, all: false, .. } | SubqueryKind::Compare { op: BinOp::Ne, all: true, .. }) {
            for (i, v) in r.values.iter().enumerate().filter(|(_, v)| !v.is_null()) {
                r.index.entry(bucket([v], q.kind.collations())).or_default().push(i);
            }
        }
        Ok(q.cache.get_or_init(|| r))
    }

    /// Warunek do wyboru klucza: wyniki podzapytań `kolumna = (SELECT ...)` i `kolumna IN
    /// (SELECT ...)` zamienione na stałe. `None` = nic do zamiany.
    fn with_results(&self, t: &Table, filter: &Bound) -> Result<Option<Bound>> {
        if !filter.has_subquery() {
            return Ok(None);
        }
        let keyed = |e: &Bound| match e {
            Bound::Column(c) => {
                t.primary_key.contains(c)
                    || t.indexes.iter().any(|ix| ix.columns.contains(c))
                    || t.scheme.as_ref().is_some_and(|s| s.keys.iter().any(|k| matches!(k.part, Part::Column(x) if x == *c)))
            }
            _ => false,
        };
        let mut parts = Vec::new();
        conjuncts(filter, &mut parts);
        let mut out = Vec::with_capacity(parts.len());
        for p in parts {
            out.push(match p {
                Bound::Compare(op, coll, l, r) => match (&**l, &**r) {
                    (c, Bound::Subquery(q)) if keyed(c) && q.outer.is_empty() => {
                        Bound::Compare(*op, coll.clone(), l.clone(), Box::new(Bound::Const(self.run(q, None, &[])?)))
                    }
                    (Bound::Subquery(q), c) if keyed(c) && q.outer.is_empty() => {
                        Bound::Compare(*op, coll.clone(), Box::new(Bound::Const(self.run(q, None, &[])?)), r.clone())
                    }
                    _ => p.clone(),
                },
                Bound::Subquery(q) => match &q.kind {
                    SubqueryKind::Compare { expr, op: BinOp::Eq, all: false, collation } if keyed(expr) && q.outer.is_empty() => {
                        let r = self.cached(q)?;
                        if r.values.len() > MAX_LOOKUPS {
                            continue;
                        }
                        let list = r.values.iter().map(|v| Bound::Const(v.clone())).collect();
                        Bound::In(Box::new(InExpr { expr: expr.clone(), list, not: false, collation: collation.clone() }))
                    }
                    SubqueryKind::CompareRow { exprs, op: BinOp::Eq, all: false, single, collations } if exprs.iter().any(keyed) && q.outer.is_empty() => {
                        let r = self.cached_rows(q)?;
                        if r.rows.len() > if *single { 1 } else { MAX_LOOKUPS } {
                            continue; // drugi wiersz zgłosi jako błąd sam warunek
                        }
                        let equal = |((e, v), c): ((&Bound, &Value), &Collation)| {
                            Bound::Compare(BinOp::Eq, c.clone(), Box::new(e.clone()), Box::new(Bound::Const(v.clone())))
                        };
                        Bound::Or(r.rows.iter().map(|row| Bound::And(exprs.iter().zip(row).zip(collations).map(equal).collect())).collect())
                    }
                    _ => continue,
                },
                p => p.clone(),
            });
        }
        Ok(Some(Bound::And(out)))
    }

    /// Wiersze tabeli spełniające warunek (dla UPDATE i DELETE).
    pub fn matching(&self, t: &Table, filter: Option<&Bound>, hit: &dyn Fn(&[Value]) -> bool, limit: usize) -> Result<Vec<(Vec<u8>, Vec<Value>)>> {
        let mut cursor = Cursor::new(t, self.choose(t, filter, Wanted::default())?.access, false);
        let mut out = Vec::new();
        while out.len() < limit
            && let Some(m) = self.next_keyed_row(&mut cursor, t, filter)?
        {
            if hit(&m.1) {
                out.push(m);
            }
        }
        Ok(out)
    }

    /// Wiersze tabeli dla kilku kluczy naraz (`parts` = warunki równości dla jednego klucza), rosnąco po kluczu wiersza i bez powtórzeń.
    /// `None`, gdy nie ma czym szukać albo gdy trzeba by przeczytać więcej niż `budget` wierszy. Numer = użyty indeks, bez numeru – klucz główny.
    pub fn matching_keys(&self, t: &Table, keys: &[Vec<Bound>], filter: Option<&Bound>, budget: f64) -> Result<Option<(Option<usize>, Vec<KeyedRow>)>> {
        let refs = |k: usize| keys[k].iter().collect::<Vec<_>>();
        if keys.is_empty() {
            return Ok(Some((None, Vec::new())));
        }
        let via = {
            let mut source = self.source.borrow_mut();
            if keys.len() as f64 >= budget {
                return Ok(None);
            }
            let Some(via) = access::best_lookup(t, &refs(0), Some(self), &self.estimates, &mut *source)? else { return Ok(None) };
            // kilka kluczy na próbę, zanim zaczniemy czytać
            let step = keys.len().div_ceil(8);
            let mut rows = 0.0;
            for k in (0..keys.len()).step_by(step) {
                let Some(a) = access::lookup(t, &refs(k), via, Some(self))? else { return Ok(None) };
                rows += access::estimate(t, &a, &self.estimates, &mut *source)?;
            }
            if rows * step as f64 >= budget {
                return Ok(None);
            }
            via
        };
        let mut out = BTreeMap::new();
        let mut read = 0.0;
        for k in 0..keys.len() {
            let Some(access) = access::lookup(t, &refs(k), via, Some(self))? else { return Ok(None) };
            let mut cursor = Cursor::new(t, access, false);
            while let Some((key, row)) = self.next_keyed_row(&mut cursor, t, filter)? {
                out.insert(key, row);
                read += 1.0;
                // próba trafiła w rzadkie klucze, a reszta jest częsta
                if read > budget {
                    return Ok(None);
                }
            }
        }
        Ok(Some((via, out.into_iter().collect())))
    }

    /// Jak [`Cx::matching`], ale z zapisaną postacią wiersza, a z wartości tylko `columns` (muszą obejmować kolumny warunku).
    pub fn matching_raw(&self, t: &Table, filter: Option<&Bound>, columns: Columns) -> Result<Vec<RawRow>> {
        let mut cursor = Cursor::new(t, self.choose(t, filter, Wanted::default())?.access, false);
        let mut out = Vec::new();
        while let Some(((key, raw), row)) =
            self.next_entry(&mut cursor, t, filter, |p, k, v| Ok(((p.key(k), v.to_vec()), p.row(k, v, columns)?)))?
        {
            out.push((key, raw, row));
        }
        Ok(out)
    }

    pub fn choose(&self, t: &Table, filter: Option<&Bound>, wanted: Wanted) -> Result<Choice> {
        let resolved = filter.map(|f| self.with_results(t, f)).transpose()?.flatten();
        let wanted = Wanted { settings: self.settings.hnsw, ..wanted };
        choose_access(t, resolved.as_ref().or(filter), wanted, Some(self), &self.estimates, &mut *self.source.borrow_mut())
    }

    /// Następny wiersz spełniający warunek, z wypełnionymi kolumnami `columns` (muszą obejmować kolumny warunku).
    fn next_row(&self, cursor: &mut Cursor, t: &Table, filter: Option<&Bound>, columns: Columns) -> Result<Option<Vec<Value>>> {
        Ok(self.next_entry(cursor, t, filter, |p, k, v| Ok(((), p.row(k, v, columns)?)))?.map(|(_, row)| row))
    }

    fn next_keyed_row(&self, cursor: &mut Cursor, t: &Table, filter: Option<&Bound>) -> Result<Option<(Vec<u8>, Vec<Value>)>> {
        self.next_entry(cursor, t, filter, |p, k, v| Ok((p.key(k), p.row(k, v, ALL_COLUMNS)?)))
    }

    #[inline]
    fn next_entry<R>(
        &self,
        cursor: &mut Cursor,
        t: &Table,
        filter: Option<&Bound>,
        decode: impl Fn(Place, &[u8], &[u8]) -> Result<(R, Vec<Value>)>,
    ) -> Result<Option<(R, Vec<Value>)>> {
        if let Some(s) = &t.sample {
            return self.next_sampled(cursor, t, s, filter, decode);
        }
        loop {
            let Some(found) = cursor.next_with(t, &mut *self.source.borrow_mut(), &decode)? else { return Ok(None) };
            if self.accepts(filter, &found.1)? {
                return Ok(Some(found));
            }
        }
    }

    /// Jak [`Cx::next_entry`] przy `TABLESAMPLE`: o próbie decyduje klucz wiersza, więc wychodzi ta sama każdą drogą dostępu.
    #[cold]
    #[inline(never)]
    fn next_sampled<R>(
        &self,
        cursor: &mut Cursor,
        t: &Table,
        sample: &Sample,
        filter: Option<&Bound>,
        decode: impl Fn(Place, &[u8], &[u8]) -> Result<(R, Vec<Value>)>,
    ) -> Result<Option<(R, Vec<Value>)>> {
        let decode = |p: Place, k: &[u8], v: &[u8]| if sample.takes(p.table.id, k) { decode(p, k, v).map(Some) } else { Ok(None) };
        loop {
            interrupt::check()?;
            let Some(found) = cursor.next_with(t, &mut *self.source.borrow_mut(), decode)? else { return Ok(None) };
            if let Some(found) = found
                && self.accepts(filter, &found.1)?
            {
                return Ok(Some(found));
            }
        }
    }

    #[inline]
    fn accepts(&self, filter: Option<&Bound>, row: &[Value]) -> Result<bool> {
        let ok = self.holds(filter, row)?;
        if !ok && self.traced {
            explain::reject(false);
        }
        Ok(ok)
    }

    /// Jak [`Cx::accepts`] dla warunku ON.
    #[inline]
    fn joins(&self, on: Option<&Bound>, row: &[Value]) -> Result<bool> {
        let ok = self.holds(on, row)?;
        if !ok && self.traced {
            explain::reject(true);
        }
        Ok(ok)
    }

    fn holds(&self, filter: Option<&Bound>, row: &[Value]) -> Result<bool> {
        interrupt::check()?;
        Ok(match filter {
            // po pierwszej niespełnionej części (także NULL) następnych nie wolno liczyć: przed nimi stoją warunki polityk (`policy.rs`)
            Some(Bound::And(parts)) => {
                for p in parts {
                    if eval_bool(p, row, Some(self))? != Some(true) {
                        return Ok(false);
                    }
                }
                true
            }
            Some(f) => eval_bool(f, row, Some(self))? == Some(true),
            None => true,
        })
    }

    /// Pobranie jednego wiersza z węzła `id`, mierzone przy `EXPLAIN ANALYZE`.
    #[inline]
    fn one<T>(&self, id: u32, f: impl FnOnce() -> Result<Option<T>>) -> Result<Option<T>> {
        if self.traced { explain::one(id, f) } else { f() }
    }

    /// To samo dla kroku, który daje wszystkie wiersze naraz.
    #[inline]
    pub fn all<T>(&self, id: u32, f: impl FnOnce() -> Result<Vec<T>>) -> Result<Vec<T>> {
        if self.traced { explain::all(id, f, |rows| Some(rows.len())) } else { f() }
    }

    /// Jak [`Cx::all`]; `None` = krok się nie odbył.
    pub fn all_or<T>(&self, id: u32, f: impl FnOnce() -> Result<Option<Vec<T>>>) -> Result<Option<Vec<T>>> {
        if self.traced { explain::all(id, f, |rows| rows.as_ref().map(Vec::len)) } else { f() }
    }

    /// Ile wierszy wolno przeczytać po kluczach, żeby było to tańsze niż zwykły odczyt tabeli z warunkiem `filter`.
    pub fn key_budget(&self, t: &Table, filter: Option<&Bound>) -> Result<f64> {
        let access = self.choose(t, filter, Wanted::default())?.access;
        let rows = access::estimate(t, &access, &self.estimates, &mut *self.source.borrow_mut())?;
        Ok(if access.by_index() { rows } else { rows / access::LOOKUP_COST })
    }

    /// Węzeł `n` będzie czytany od początku.
    #[inline]
    fn begin(&self, n: &Node) {
        if self.traced {
            explain::begin(n);
        }
    }
}

impl RunSubquery for Cx<'_> {
    fn clock(&self) -> Option<i64> {
        self.host.as_ref()?.now.get().copied()
    }

    fn run_row(&self, q: &Subquery, left: &[Value], row: &[Value]) -> Result<Value> {
        let SubqueryKind::CompareRow { op, all, single, collations, .. } = &q.kind else { unreachable!("called only for row comparisons") };
        if !q.outer.is_empty() {
            let rows = self.rows(q.plan_for(row), &q.kind)?;
            return if *single { rowcmp::single_with(left, *op, collations, &rows) } else { Ok(rowcmp::quantified_with(left, *op, collations, *all, rows.iter())) };
        }
        let r = self.cached_rows(q)?;
        if *single {
            return rowcmp::single_with(left, *op, collations, &r.rows);
        }
        if !matches!((op, all), (BinOp::Eq, false) | (BinOp::Ne, true)) || left.iter().any(Value::is_null) {
            return Ok(rowcmp::quantified_with(left, *op, collations, *all, r.rows.iter()));
        }
        // IN / NOT IN: wystarczy porównać z wierszami o tym samym skrócie i z tymi, które mają NULL
        let hits = |key: &[u8]| r.index.get(key).into_iter().flatten().map(|&i| &r.rows[i]);
        Ok(rowcmp::quantified_with(left, *op, collations, *all, hits(&bucket(left, collations)).chain(hits(&[]))))
    }

    fn call(&self, f: &Function, args: Vec<Value>) -> Result<Value> {
        let host = self.host.as_ref().ok_or_else(|| sql_err("0A000", format!("cannot use function {} here", f.signature())))?;
        if let Some(writer) = &self.writer {
            host.call(&mut **writer.borrow_mut(), &self.settings, f, args)
        } else {
            host.call(&mut *self.source.borrow_mut(), &self.settings, f, args)
        }
    }

    fn call_rows(&self, f: &Function, args: Vec<Value>) -> Result<Vec<Vec<Value>>> {
        let host = self.host.as_ref().ok_or_else(|| sql_err("0A000", format!("cannot use function {} here", f.signature())))?;
        if let Some(writer) = &self.writer {
            host.call_rows(&mut **writer.borrow_mut(), &self.settings, f, args)
        } else {
            host.call_rows(&mut *self.source.borrow_mut(), &self.settings, f, args)
        }
    }

    fn query(&self, sql: &str, run: bool) -> Result<(super::plpgsql::Shape, Vec<Vec<Value>>)> {
        let host = self.host.as_ref().ok_or_else(|| sql_err("0A000", "cannot run a query given as text here"))?;
        if let Some(writer) = &self.writer {
            host.query(&mut **writer.borrow_mut(), &self.settings, sql, run)
        } else {
            host.query(&mut *self.source.borrow_mut(), &self.settings, sql, run)
        }
    }

    fn param(&self, i: usize) -> &Value {
        self.params.get(i).unwrap_or(&Value::Null)
    }

    fn pages(&self, root: u64) -> Result<u64> {
        let mut p = self.source.borrow_mut();
        if root == 0 { Ok(p.header().page_count) } else { BTree::new(&mut *p, Root::Fixed(root)).pages() }
    }

    fn graph_pages(&self, ix: &Index) -> Result<u64> {
        super::hnsw::pages(&mut *self.source.borrow_mut(), ix)
    }

    fn transaction_number(&self) -> Option<u64> {
        match &self.writer {
            Some(w) => w.borrow().transaction_number(),
            None => self.source.borrow().transaction_number(),
        }
    }

    fn run(&self, q: &Subquery, left: Option<&Value>, row: &[Value]) -> Result<Value> {
        if let SubqueryKind::Column { index, row: shared } = &q.kind {
            return self.shared_column(q, *index, shared, row);
        }
        let fresh;
        let values = if q.outer.is_empty() {
            let r = self.cached(q)?;
            if let (SubqueryKind::Compare { op, all, collation, .. }, Some(left), false) = (&q.kind, left, r.index.is_empty())
                && !left.is_null()
            {
                // IN / NOT IN: wystarczy porównać z wartościami o tym samym skrócie
                let hits = r.index.get(&bucket([left], q.kind.collations())).map_or(&[][..], |v| v);
                let hits = hits.iter().map(|&i| &r.values[i]);
                return Ok(quantified_with(collation, left, *op, *all, hits.chain(r.has_null.then_some(&Value::Null))));
            }
            &r.values
        } else {
            let limit = match q.kind {
                SubqueryKind::Exists => 1,
                SubqueryKind::Scalar | SubqueryKind::Column { .. } => 2,
                SubqueryKind::Compare { .. } | SubqueryKind::Test { .. } | SubqueryKind::CompareRow { .. } | SubqueryKind::Array(_) => usize::MAX,
            };
            fresh = self.values(q.plan_for(row), limit)?;
            &fresh
        };
        match (&q.kind, left) {
            (SubqueryKind::Exists, _) => Ok(Value::Boolean(!values.is_empty())),
            (SubqueryKind::Array(elem), _) => Ok(match elem.element() {
                // podzapytanie zwraca tablice: wynik ma o wymiar więcej
                Some(inner) => {
                    let parts = values.iter().map(|v| match v {
                        Value::Array(a) => Some((**a).clone()),
                        _ => None,
                    });
                    array::stack(inner, parts.collect(), true)?.into()
                }
                None => Array::new(*elem, values.to_vec()).into(),
            }),
            (SubqueryKind::Compare { op, all, collation, .. }, Some(left)) => Ok(quantified_with(collation, left, *op, *all, values.iter())),
            (SubqueryKind::Test { test, .. }, Some(left)) => test.eval(left.clone(), values.iter(), Some(self)),
            _ if values.len() > 1 => Err(too_many_rows()),
            _ => Ok(values.first().cloned().unwrap_or(Value::Null)),
        }
    }
}

pub fn too_many_rows() -> Error {
    sql_err("21000", "more than one row returned by a subquery used as an expression")
}

/// Skrót wartości: równe wartości (także różnych typów, np. 1 i 1.0) mają ten sam skrót.
/// W drugą stronę nie musi to być prawdą, więc trafienia trzeba jeszcze porównać.
pub(super) fn bucket<'v>(values: impl IntoIterator<Item = &'v Value>, collations: &'v [Collation]) -> Vec<u8> {
    let mut out = Vec::new();
    for (v, coll) in with_collations(values, collations) {
        match (v.as_f64(), v.as_moment()) {
            (Some(n), _) => {
                let n = if n.is_nan() { f64::NAN } else { n + 0.0 }; // -0.0 + 0.0 = 0.0
                out.extend(n.to_bits().to_be_bytes());
            }
            // `timestamp` może się równać `timestamptz`, więc oba idą jako ta sama chwila w strefie sesji
            (_, Some(t)) => out.extend(if matches!(v, Value::Timestamptz(_)) { t } else { zone::to_utc(t) }.to_be_bytes()),
            // `time` może się równać `timetz`, więc dostaje strefę tak samo jak w porównaniu
            _ if matches!(v, Value::Time(_)) => push_equal(&mut out, &Value::TimeTz(super::types::as_timetz(v)), coll),
            _ => push_equal(&mut out, v, coll),
        }
    }
    out
}

// ---------------------------------------------------------------- operatory

/// Stan odczytu węzła planu.
enum State {
    /// Kursor i kolumny, które zapytanie czyta.
    Table(Option<Cursor>, Columns),
    Rows(usize),
    Select(Box<Query>),
    Set(Box<SetState>),
    Recursive(Box<RecursiveState>),
    Working(Option<Arc<Vec<Vec<Value>>>>, usize),
    /// Ile wierszy zapytania z WITH już przeczytano.
    Cte(usize),
    Join(Box<JoinState>),
    /// W pudełku, żeby nie powiększać `State` (tworzonego przy każdym zapytaniu).
    Function(Option<Box<Scan>>),
}

/// Maksymalna głębokość rekurencyjnego podziału partycji na dysku (gwarantuje zakończenie przy silnym skosie kluczy).
const MAX_SPILL_DEPTH: u8 = 4;

struct DedupActive {
    reader: spill::PartitionReader,
    depth: u8,
    seen: HashSet<Vec<u8>>,
    bytes: usize,
    sub: Option<spill::SpillPartitions>,
}

/// Strumieniowa deduplikacja partycji na dysku z rekurencyjnym podziałem przy przekroczeniu `work_mem`.
fn next_dedup(
    tasks: &mut VecDeque<(spill::PartitionReader, u8)>,
    active: &mut Option<DedupActive>,
    work_mem: usize,
    encrypted: bool,
) -> Result<Option<Vec<Value>>> {
    loop {
        if let Some(cur) = active {
            while let Some((key, row)) = cur.reader.next_key_row()? {
                interrupt::check()?;
                if cur.seen.contains(&key) {
                    continue;
                }
                let cost = key.len().saturating_add(64);
                if cur.sub.is_none() && cur.depth < MAX_SPILL_DEPTH && !cur.seen.is_empty() && cur.bytes.saturating_add(cost) > work_mem {
                    cur.sub = Some(spill::SpillPartitions::new(work_mem, encrypted, u64::from(cur.depth) + 1)?);
                }
                if let Some(sub) = &mut cur.sub {
                    sub.push_key_row(&key, &row)?;
                } else {
                    cur.bytes = cur.bytes.saturating_add(cost);
                    cur.seen.insert(key);
                    return Ok(Some(row));
                }
            }
            if let Some(sub) = cur.sub.take() {
                let next_depth = cur.depth + 1;
                for pr in sub.finish()?.into_iter().rev() {
                    if !pr.is_empty() {
                        tasks.push_front((pr, next_depth));
                    }
                }
            }
            *active = None;
        }
        let Some((reader, depth)) = tasks.pop_front() else { return Ok(None) };
        if reader.is_empty() {
            continue;
        }
        *active = Some(DedupActive { reader, depth, seen: HashSet::new(), bytes: 0, sub: None });
    }
}

struct SetState(SetMode);

impl Default for SetState {
    fn default() -> SetState {
        SetState(SetMode::Streaming { at: 0, query: None, seen: HashSet::new(), seen_bytes: 0, right: None })
    }
}

struct SetOpSpilled {
    tasks: VecDeque<(spill::PartitionReader, spill::PartitionReader, u8)>,
    pending_dedup: VecDeque<(spill::PartitionReader, u8)>,
    dedup_active: Option<DedupActive>,
    active: Option<SetOpActive>,
    work_mem: usize,
    encrypted: bool,
}

enum SetMode {
    Streaming {
        /// Które zapytanie jest czytane.
        at: usize,
        query: Option<Query>,
        seen: HashSet<Vec<u8>>,
        seen_bytes: usize,
        /// INTERSECT/EXCEPT: ile razy wiersz występuje po prawej stronie.
        right: Option<HashMap<Vec<u8>, usize>>,
    },
    UnionSpilled {
        tasks: VecDeque<(spill::PartitionReader, u8)>,
        active: Option<DedupActive>,
        work_mem: usize,
        encrypted: bool,
    },
    SetOpSpilled(Box<SetOpSpilled>),
}

struct SetOpActive {
    left: spill::PartitionReader,
    counts: HashMap<Vec<u8>, usize>,
    seen: HashSet<Vec<u8>>,
    seen_bytes: usize,
    sub_dedup: Option<spill::SpillPartitions>,
    depth: u8,
}

#[derive(Default)]
struct RecursiveState {
    started: bool,
    /// Wiersze ostatniego kroku i ile z nich już zwrócono.
    rows: Arc<Vec<Vec<Value>>>,
    at: usize,
    seen: HashSet<Vec<u8>>,
}

/// Policzona część zapytania z WITH.
pub struct CteRows {
    rows: spill::IndexedSpill,
    query: Option<Query>,
    done: bool,
}

impl Default for CteRows {
    fn default() -> CteRows {
        CteRows { rows: spill::IndexedSpill::new(4 * 1024 * 1024, false), query: None, done: false }
    }
}

/// Następny wiersz jednego z łączonych zapytań, we wspólnych typach.
fn next_input(query: &mut Query, casts: Option<&Vec<Bound>>, cx: &Cx) -> Result<Option<Vec<Value>>> {
    match (query.next(cx)?, casts) {
        (Some(row), Some(casts)) => project(casts, &row, Some(cx)).map(Some),
        (row, _) => Ok(row),
    }
}

fn push_non_empty_pairs(
    tasks: &mut VecDeque<(spill::PartitionReader, spill::PartitionReader, u8)>,
    left: spill::SpillPartitions,
    right: spill::SpillPartitions,
    depth: u8,
    keep_unmatched_right: bool,
) -> Result<()> {
    for (lp, rp) in left.finish()?.into_iter().zip(right.finish()?) {
        if !lp.is_empty() || (keep_unmatched_right && !rp.is_empty()) {
            tasks.push_back((lp, rp, depth));
        }
    }
    Ok(())
}

impl SetState {
    fn next(&mut self, s: &SetPlan, cx: &Cx) -> Result<Option<Vec<Value>>> {
        let work_mem = cx.settings.work_mem();
        let encrypted = cx.is_encrypted();
        loop {
            match &mut self.0 {
                SetMode::UnionSpilled { tasks, active, work_mem, encrypted } => {
                    return next_dedup(tasks, active, *work_mem, *encrypted);
                }
                SetMode::SetOpSpilled(sp) => {
                    let SetOpSpilled { tasks, pending_dedup, dedup_active, active, work_mem, encrypted } = &mut **sp;
                    if let Some(row) = next_dedup(pending_dedup, dedup_active, *work_mem, *encrypted)? {
                        return Ok(Some(row));
                    }
                    if let Some(cur) = active {
                        while let Some((key, row)) = cur.left.next_key_row()? {
                            interrupt::check()?;
                            let hit = match cur.counts.get_mut(&key) {
                                Some(0) | None => false,
                                Some(n) => {
                                    *n -= usize::from(s.all);
                                    true
                                }
                            };
                            if hit != (s.kind == SetKind::Intersect) {
                                continue;
                            }
                            if s.all {
                                return Ok(Some(row));
                            }
                            if cur.seen.contains(&key) {
                                continue;
                            }
                            let cost = key.len().saturating_add(64);
                            if cur.sub_dedup.is_none() && cur.depth < MAX_SPILL_DEPTH && cur.seen_bytes.saturating_add(cost) > *work_mem {
                                cur.sub_dedup = Some(spill::SpillPartitions::new(*work_mem, *encrypted, u64::from(cur.depth) + 1)?);
                            }
                            if let Some(sub) = &mut cur.sub_dedup {
                                sub.push_key_row(&key, &row)?;
                            } else {
                                cur.seen_bytes = cur.seen_bytes.saturating_add(cost);
                                cur.seen.insert(key);
                                return Ok(Some(row));
                            }
                        }
                        if let Some(sub) = cur.sub_dedup.take() {
                            let next_depth = cur.depth + 1;
                            for pr in sub.finish()?.into_iter().rev() {
                                if !pr.is_empty() {
                                    pending_dedup.push_front((pr, next_depth));
                                }
                            }
                        }
                        *active = None;
                        continue;
                    }
                    let Some((mut lp, mut rp, depth)) = tasks.pop_front() else { return Ok(None) };
                    if lp.is_empty() {
                        continue;
                    }
                    let mut counts: HashMap<Vec<u8>, usize> = HashMap::new();
                    let mut mem_bytes = 0usize;
                    let mut spilled: Option<(spill::SpillPartitions, spill::SpillPartitions)> = None;
                    while let Some((key, val_row)) = rp.next_key_row()? {
                        interrupt::check()?;
                        let delta = val_row.first().and_then(Value::as_i64).unwrap_or(1) as usize;
                        if let Some((_, sub_r)) = &mut spilled {
                            sub_r.push_key_row(&key, &[Value::BigInt(delta as i64)])?;
                            continue;
                        }
                        if let Some(c) = counts.get_mut(&key) {
                            *c += delta;
                            continue;
                        }
                        let cost = key.len().saturating_add(80);
                        if depth < MAX_SPILL_DEPTH && !counts.is_empty() && mem_bytes.saturating_add(cost) > *work_mem {
                            let mut sub_r = spill::SpillPartitions::new(*work_mem, *encrypted, u64::from(depth) + 1)?;
                            let sub_l = spill::SpillPartitions::new(*work_mem, *encrypted, u64::from(depth) + 1)?;
                            for (k, c) in counts.drain() {
                                sub_r.push_key_row(&k, &[Value::BigInt(c as i64)])?;
                            }
                            sub_r.push_key_row(&key, &[Value::BigInt(delta as i64)])?;
                            spilled = Some((sub_l, sub_r));
                        } else {
                            mem_bytes = mem_bytes.saturating_add(cost);
                            counts.insert(key, delta);
                        }
                    }
                    if let Some((mut sub_l, sub_r)) = spilled {
                        while let Some((key, row)) = lp.next_key_row()? {
                            interrupt::check()?;
                            sub_l.push_key_row(&key, &row)?;
                        }
                        push_non_empty_pairs(tasks, sub_l, sub_r, depth + 1, false)?;
                        continue;
                    }
                    *active = Some(SetOpActive {
                        left: lp,
                        counts,
                        seen: HashSet::new(),
                        seen_bytes: 0,
                        sub_dedup: None,
                        depth,
                    });
                }
                SetMode::Streaming { at, query, seen, seen_bytes, right } => {
                    if s.kind != SetKind::Union && right.is_none() {
                        let mut counts: HashMap<Vec<u8>, usize> = HashMap::new();
                        let mut mem_bytes = 0usize;
                        let mut spill_pair: Option<(spill::SpillPartitions, spill::SpillPartitions)> = None;
                        for (plan, casts) in &s.inputs[1..] {
                            let mut q = Query::new(plan.clone());
                            while let Some(row) = next_input(&mut q, casts.as_ref(), cx)? {
                                interrupt::check()?;
                                let key = group_key_with(&row, &s.collations);
                                if let Some((_, right_parts)) = &mut spill_pair {
                                    right_parts.push_key_row(&key, &[Value::BigInt(1)])?;
                                    continue;
                                }
                                if let Some(c) = counts.get_mut(&key) {
                                    *c += 1;
                                    continue;
                                }
                                let cost = key.len().saturating_add(80);
                                if mem_bytes.saturating_add(cost) > work_mem {
                                    let left_parts = spill::SpillPartitions::new(work_mem, encrypted, 0)?;
                                    let mut right_parts = spill::SpillPartitions::new(work_mem, encrypted, 0)?;
                                    for (k, c) in counts.drain() {
                                        right_parts.push_key_row(&k, &[Value::BigInt(c as i64)])?;
                                    }
                                    right_parts.push_key_row(&key, &[Value::BigInt(1)])?;
                                    spill_pair = Some((left_parts, right_parts));
                                } else {
                                    mem_bytes = mem_bytes.saturating_add(cost);
                                    counts.insert(key, 1);
                                }
                            }
                        }
                        if let Some((mut left_parts, right_parts)) = spill_pair {
                            let (plan, casts) = &s.inputs[0];
                            let mut q = Query::new(plan.clone());
                            while let Some(row) = next_input(&mut q, casts.as_ref(), cx)? {
                                interrupt::check()?;
                                let key = group_key_with(&row, &s.collations);
                                left_parts.push_key_row(&key, &row)?;
                            }
                            let mut tasks = VecDeque::new();
                            push_non_empty_pairs(&mut tasks, left_parts, right_parts, 0, false)?;
                            self.0 = SetMode::SetOpSpilled(Box::new(SetOpSpilled {
                                tasks,
                                pending_dedup: VecDeque::new(),
                                dedup_active: None,
                                active: None,
                                work_mem,
                                encrypted,
                            }));
                            continue;
                        }
                        *right = Some(counts);
                    }
                    let inputs = if s.kind == SetKind::Union { &s.inputs[..] } else { &s.inputs[..1] };
                    while let Some((plan, casts)) = inputs.get(*at) {
                        let q = query.get_or_insert_with(|| Query::new(plan.clone()));
                        let Some(row) = next_input(q, casts.as_ref(), cx)? else {
                            *query = None;
                            *at += 1;
                            continue;
                        };
                        if s.kind == SetKind::Union && s.all {
                            return Ok(Some(row));
                        }
                        let key = group_key_with(&row, &s.collations);
                        if let Some(counts) = right {
                            let hit = match counts.get_mut(&key) {
                                Some(0) | None => false,
                                Some(n) => {
                                    // ALL: każdy wiersz z prawej odpowiada tylko jednemu z lewej
                                    *n -= usize::from(s.all);
                                    true
                                }
                            };
                            if hit != (s.kind == SetKind::Intersect) {
                                continue;
                            }
                        }
                        if s.all {
                            return Ok(Some(row));
                        }
                        if seen.contains(&key) {
                            continue;
                        }
                        let cost = key.len().saturating_add(64);
                        if seen_bytes.saturating_add(cost) > work_mem {
                            let mut parts = spill::SpillPartitions::new(work_mem, encrypted, 0)?;
                            parts.push_key_row(&key, &row)?;
                            let frozen_seen = std::mem::take(seen);
                            let frozen_right = right.take();
                            let mut active_q = query.take();
                            let mut cur_at = *at;
                            let mut cur_casts = casts.as_ref();
                            while let Some(q) = &mut active_q {
                                while let Some(r) = next_input(q, cur_casts, cx)? {
                                    interrupt::check()?;
                                    let k = group_key_with(&r, &s.collations);
                                    if let Some(counts) = &frozen_right {
                                        let hit = matches!(counts.get(&k), Some(&n) if n > 0);
                                        if hit != (s.kind == SetKind::Intersect) {
                                            continue;
                                        }
                                    }
                                    if !frozen_seen.contains(&k) {
                                        parts.push_key_row(&k, &r)?;
                                    }
                                }
                                cur_at += 1;
                                if let Some((next_plan, next_casts)) = inputs.get(cur_at) {
                                    active_q = Some(Query::new(next_plan.clone()));
                                    cur_casts = next_casts.as_ref();
                                } else {
                                    active_q = None;
                                }
                            }
                            drop(frozen_seen);
                            drop(frozen_right);
                            let mut tasks = VecDeque::new();
                            for pr in parts.finish()? {
                                if !pr.is_empty() {
                                    tasks.push_back((pr, 0));
                                }
                            }
                            self.0 = SetMode::UnionSpilled { tasks, active: None, work_mem, encrypted };
                            break;
                        }
                        *seen_bytes = seen_bytes.saturating_add(cost);
                        seen.insert(key);
                        return Ok(Some(row));
                    }
                    if matches!(self.0, SetMode::Streaming { .. }) {
                        return Ok(None);
                    }
                }
            }
        }
    }
}

impl RecursiveState {
    fn next(&mut self, r: &Recursive, cx: &Cx) -> Result<Option<Vec<Value>>> {
        loop {
            if let Some(row) = self.rows.get(self.at) {
                self.at += 1;
                return Ok(Some(row.clone()));
            }
            let inputs = match self.started {
                false => &r.base[..],
                true if self.rows.is_empty() => return Ok(None),
                true => std::slice::from_ref(&r.step),
            };
            self.started = true;
            cx.working.borrow_mut().insert(r.id, self.rows.clone());
            let mut rows = Vec::new();
            for (plan, casts) in inputs {
                let mut query = Query::new(plan.clone());
                while let Some(row) = next_input(&mut query, casts.as_ref(), cx)? {
                    if r.all || self.seen.insert(group_key_with(&row, &r.collations)) {
                        rows.push(row);
                    }
                }
            }
            self.rows = Arc::new(rows);
            self.at = 0;
        }
    }
}

struct JoinState {
    left: State,
    right: Right,
    /// Potrzebne kolumny prawej strony; `None` = wszystkie.
    right_needed: Option<Vec<bool>>,
    /// To samo, gdy prawa strona jest tabelą.
    right_columns: Columns,
    /// Sortowania kluczy złączenia, gdy prawa strona jest wczytana z tablicą skrótów.
    collations: Vec<Collation>,
    /// Bieżący lewy wiersz i kandydaci z prawej.
    current: Option<Current>,
    /// RIGHT/FULL: które prawe wiersze znalazły parę.
    matched: Vec<bool>,
    /// Pozycja w niedopasowanych prawych wierszach, gdy lewa strona się skończyła.
    tail: Option<Tail>,
    /// Ktoś wyżej liczy na to, że wynik ma kolejność lewych wierszy ([`State::keep_order`]).
    in_order: bool,
}

enum Tail {
    Loaded(usize),
    Spilled(Box<spill::SpillListReader>, usize),
}

struct Current {
    row: Vec<Value>,
    candidates: Candidates,
    matched: bool,
}

enum Candidates {
    /// Wiersze znalezione po kluczu lub indeksie.
    Rows(std::vec::IntoIter<Vec<Value>>),
    /// Jak `Rows`, ale wspólne dla wszystkich lewych wierszy z tym samym kluczem.
    Known(Found, usize),
    /// Numery wierszy wczytanej prawej strony.
    All(std::ops::Range<usize>),
    /// Trafienia z tablicy skrótów.
    Hits(Arc<[usize]>, usize),
    /// Przelana prawa strona dla złączeń bez równości.
    Spilled(Box<spill::SpillListReader>, usize),
    /// Wiersze funkcji liczonej dla tego lewego wiersza (LATERAL).
    Function(Box<Scan>),
    /// Wiersze podzapytania LATERAL liczonego dla tego lewego wiersza.
    Lateral(Box<Query>),
}

/// Jak szukać pasujących wierszy prawej strony.
enum Right {
    Undecided,
    /// Po kluczu głównym lub indeksie, osobno dla każdego lewego wiersza.
    Lookup(Option<Box<Memo>>),
    /// Cała prawa strona w pamięci; `hash` = skrót kolumn złączenia → numery wierszy.
    Loaded { rows: Vec<Vec<Value>>, hash: Option<HashMap<Vec<u8>, Arc<[usize]>>> },
    /// Cała prawa strona przelana na dysk (dla złączeń bez równości).
    Spilled(Box<spill::SpillList>),
    /// Grace Hash Join na dysku (dla złączeń z równością).
    Grace(Box<GraceJoin>),
    /// Gotowy wynik takiego złączenia, ułożony z powrotem w kolejności lewych wierszy ([`JoinState::in_order`]).
    Sorted(spill::SortStream),
}

struct GraceCurrent {
    row: Vec<Value>,
    /// Numer lewego wiersza ([`GraceJoin::numbered`]).
    seq: i64,
    hits: Arc<[usize]>,
    at: usize,
    matched: bool,
}

struct GraceActive {
    right_rows: Vec<Vec<Value>>,
    hash: HashMap<Vec<u8>, Arc<[usize]>>,
    matched: Vec<bool>,
    left: spill::PartitionReader,
    current: Option<GraceCurrent>,
    tail: Option<usize>,
}

enum GracePhase {
    Partitions,
    LeftNulls,
    RightNulls,
    Done,
}

struct GraceJoin {
    work_mem: usize,
    encrypted: bool,
    tasks: VecDeque<(spill::PartitionReader, spill::PartitionReader, u8)>,
    left_nulls: Option<spill::SpillListReader>,
    right_nulls: Option<spill::SpillListReader>,
    active: Option<GraceActive>,
    phase: GracePhase,
    /// Każdy lewy wiersz ma na końcu dopisany swój numer (tylko INNER i LEFT).
    numbered: bool,
    /// Numer lewego wiersza, z którego powstał ostatnio zwrócony.
    seq: i64,
}

impl GraceJoin {
    /// Zdejmuje numer z lewego wiersza czytanego z dysku.
    fn number(numbered: bool, row: &mut Vec<Value>) -> i64 {
        if numbered { row.pop().and_then(|v| v.as_i64()).unwrap_or_default() } else { 0 }
    }

    /// Podział na partycje miesza wiersze, więc układa cały wynik według numerów lewych wierszy.
    fn sorted(mut self, j: &Join, cx: &Cx) -> Result<spill::SortStream> {
        let mut sorter = spill::ExternalSorter::new(vec![by_number()], self.work_mem, self.encrypted, None);
        while let Some(row) = self.next(j, cx)? {
            sorter.push(vec![Value::BigInt(self.seq)], row)?;
        }
        sorter.finish()
    }

    fn next(&mut self, j: &Join, cx: &Cx) -> Result<Option<Vec<Value>>> {
        let keeps_left = matches!(j.kind, JoinKind::Left | JoinKind::Full);
        let keeps_right = matches!(j.kind, JoinKind::Right | JoinKind::Full);
        loop {
            if let Some(cur) = &mut self.active {
                if let Some(i) = &mut cur.tail {
                    while *i < cur.right_rows.len() {
                        interrupt::check()?;
                        *i += 1;
                        if !cur.matched[*i - 1] {
                            let mut row = vec![Value::Null; j.left.width];
                            row.extend_from_slice(&cur.right_rows[*i - 1]);
                            return Ok(Some(row));
                        }
                    }
                    self.active = None;
                    continue;
                }
                if let Some(GraceCurrent { row: lrow, seq, hits, at, matched }) = &mut cur.current {
                    self.seq = *seq;
                    while *at < hits.len() {
                        interrupt::check()?;
                        let idx = hits[*at];
                        *at += 1;
                        let mut row = Vec::with_capacity(j.left.width + j.right.width);
                        row.extend_from_slice(lrow);
                        row.extend_from_slice(&cur.right_rows[idx]);
                        if cx.joins(j.on.as_ref(), &row)? {
                            *matched = true;
                            if keeps_right {
                                cur.matched[idx] = true;
                            }
                            return Ok(Some(row));
                        }
                    }
                    let GraceCurrent { row: mut lrow, matched, .. } = cur.current.take().expect("checked above");
                    if !matched && keeps_left {
                        lrow.resize(j.left.width + j.right.width, Value::Null);
                        return Ok(Some(lrow));
                    }
                    continue;
                }
                match cur.left.next_key_row()? {
                    Some((key, mut lrow)) => {
                        interrupt::check()?;
                        let seq = GraceJoin::number(self.numbered, &mut lrow);
                        if let Some(hits) = cur.hash.get(&key) {
                            cur.current = Some(GraceCurrent { row: lrow, seq, hits: hits.clone(), at: 0, matched: false });
                        } else if keeps_left {
                            self.seq = seq;
                            lrow.resize(j.left.width + j.right.width, Value::Null);
                            return Ok(Some(lrow));
                        }
                    }
                    None if keeps_right => cur.tail = Some(0),
                    None => self.active = None,
                }
                continue;
            }
            match self.phase {
                GracePhase::Partitions => {
                    let Some((mut lp, mut rp, depth)) = self.tasks.pop_front() else {
                        self.phase = GracePhase::LeftNulls;
                        continue;
                    };
                    if (rp.is_empty() && !keeps_left) || (lp.is_empty() && !keeps_right) {
                        continue;
                    }
                    let mut right_rows: Vec<Vec<Value>> = Vec::new();
                    let mut index: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
                    let mut mem_bytes = 0usize;
                    let mut spilled: Option<(spill::SpillPartitions, spill::SpillPartitions)> = None;
                    while let Some((key, row)) = rp.next_key_row()? {
                        interrupt::check()?;
                        if let Some((_, sub_r)) = &mut spilled {
                            sub_r.push_key_row(&key, &row)?;
                            continue;
                        }
                        let cost = spill::row_memory_bytes(&row).saturating_add(key.len() + 48);
                        if depth < MAX_SPILL_DEPTH && !right_rows.is_empty() && mem_bytes.saturating_add(cost) > self.work_mem {
                            let sub_l = spill::SpillPartitions::new(self.work_mem, self.encrypted, u64::from(depth) + 1)?;
                            let mut sub_r = spill::SpillPartitions::new(self.work_mem, self.encrypted, u64::from(depth) + 1)?;
                            for (k, idxs) in index.drain() {
                                for idx in idxs {
                                    sub_r.push_key_row(&k, &right_rows[idx])?;
                                }
                            }
                            sub_r.push_key_row(&key, &row)?;
                            right_rows.clear();
                            spilled = Some((sub_l, sub_r));
                        } else {
                            let idx = right_rows.len();
                            right_rows.push(row);
                            index.entry(key).or_default().push(idx);
                            mem_bytes = mem_bytes.saturating_add(cost);
                        }
                    }
                    if let Some((mut sub_l, sub_r)) = spilled {
                        while let Some((key, row)) = lp.next_key_row()? {
                            interrupt::check()?;
                            sub_l.push_key_row(&key, &row)?;
                        }
                        push_non_empty_pairs(&mut self.tasks, sub_l, sub_r, depth + 1, keeps_right)?;
                        continue;
                    }
                    let matched = if keeps_right { vec![false; right_rows.len()] } else { Vec::new() };
                    let hash = index.into_iter().map(|(k, v)| (k, v.into())).collect();
                    self.active = Some(GraceActive { right_rows, hash, matched, left: lp, current: None, tail: None });
                }
                GracePhase::LeftNulls => {
                    if let Some(lr) = &mut self.left_nulls
                        && let Some(mut lrow) = lr.next_row()?
                    {
                        self.seq = GraceJoin::number(self.numbered, &mut lrow);
                        lrow.resize(j.left.width + j.right.width, Value::Null);
                        return Ok(Some(lrow));
                    }
                    self.left_nulls = None;
                    self.phase = GracePhase::RightNulls;
                }
                GracePhase::RightNulls => {
                    if let Some(rr) = &mut self.right_nulls
                        && let Some(rrow) = rr.next_row()?
                    {
                        let mut row = vec![Value::Null; j.left.width];
                        row.extend_from_slice(&rrow);
                        return Ok(Some(row));
                    }
                    self.right_nulls = None;
                    self.phase = GracePhase::Done;
                }
                GracePhase::Done => return Ok(None),
            }
        }
    }
}

/// Do ilu wierszy prawej tabeli planer liczy na to, że [`Memo`] pomieści wszystkie.
pub const MEMO_ROWS: f64 = 50_000.0;
/// Ile pamięci mogą zająć zapamiętane wiersze (w przybliżeniu).
const MEMO_BYTES: usize = 16 << 20;
/// Co ile lewych wierszy sprawdzać, czy klucze się powtarzają.
const MEMO_CHECK: u32 = 10_000;

/// Wiersze znalezione dla jednego klucza.
type Found = Arc<[Vec<Value>]>;

/// Prawe wiersze znalezione dla ostatnich kluczy. Wiele lewych wierszy ma zwykle ten sam klucz (produkty jednej kategorii),
/// więc nie trzeba za każdym razem schodzić po drzewie.
#[derive(Default)]
struct Memo {
    found: HashMap<Vec<u8>, Found>,
    /// Ostatnio zapamiętany klucz. Do `found` trafia dopiero przy następnym, bo często jest jedyny.
    last: Option<(Vec<u8>, Found)>,
    /// Bufor na klucz, żeby nie alokować go dla każdego wiersza.
    key: Vec<u8>,
    bytes: usize,
    asked: u32,
    hits: u32,
}

impl Memo {
    /// Warunek z losowością albo podzapytaniem może za każdym razem dać co innego.
    fn new(j: &Join) -> Option<Box<Memo>> {
        let fixed = |f: &Bound| !f.is_volatile() && !f.has_subquery();
        (j.right.filter.as_ref().is_none_or(fixed) && j.keys.iter().all(|k| fixed(&k.0))).then(Box::default)
    }

    fn get<'e>(&mut self, key: impl Iterator<Item = &'e Bound>, row: &[Value], cx: &Cx) -> Result<Option<Found>> {
        self.key.clear();
        for e in key {
            push_nullable(&mut self.key, &*eval(e, row, Some(cx))?);
        }
        let hit = match &self.last {
            Some((key, rows)) if *key == self.key => Some(rows.clone()),
            _ => self.found.get(&self.key).cloned(),
        };
        self.asked += 1;
        self.hits += u32::from(hit.is_some());
        Ok(hit)
    }

    /// Zapamiętuje wiersze dla klucza z ostatniego `get`. `size` = ich rozmiar w pliku.
    fn put(&mut self, rows: Vec<Vec<Value>>, size: usize) -> Candidates {
        let values: usize = rows.iter().map(|r| 64 + r.len() * size_of::<Value>()).sum();
        let bytes = self.bytes + 128 + self.key.len() + values + size;
        if bytes > MEMO_BYTES {
            return Candidates::Rows(rows.into_iter());
        }
        self.bytes = bytes;
        let rows: Found = rows.into();
        if let Some((key, rows)) = self.last.replace((self.key.clone(), rows.clone())) {
            self.found.insert(key, rows);
        }
        Candidates::Known(rows, 0)
    }

    /// Klucze prawie się nie powtarzają, więc pamiętanie tylko kosztuje.
    fn useless(&mut self) -> bool {
        if self.asked < MEMO_CHECK {
            return false;
        }
        let rare = self.hits < self.asked / 50;
        (self.asked, self.hits) = (0, 0);
        rare
    }
}

/// Klucz wiersza i jego wartości.
pub type KeyedRow = (Vec<u8>, Vec<Value>);
/// Klucz wiersza, jego zapisana postać i wartości potrzebnych kolumn (pozostałe to NULL).
pub type RawRow = (Vec<u8>, Vec<u8>, Vec<Value>);

/// Zaznacza kolumny użyte w wyrażeniu. Numery spoza wiersza (wyniki okien) pomija.
pub fn mark<'e>(needed: &mut [bool], exprs: impl IntoIterator<Item = &'e Bound>) {
    let mut columns = Vec::new();
    exprs.into_iter().for_each(|e| e.columns(&mut columns));
    for c in columns {
        if let Some(n) = needed.get_mut(c) {
            *n = true;
        }
    }
}

pub fn column_set(needed: &[bool]) -> Columns {
    if needed.len() > 64 || needed.iter().all(|n| *n) {
        return ALL_COLUMNS;
    }
    needed.iter().rev().fold(0, |set, n| set << 1 | Columns::from(*n))
}

impl State {
    fn new(n: &Node) -> State {
        match &n.kind {
            NodeKind::Table(_) => State::Table(None, ALL_COLUMNS),
            NodeKind::Rows(_) => State::Rows(0),
            NodeKind::Select(p) | NodeKind::LateralSelect(p) => State::Select(Box::new(Query::new(p.clone()))),
            NodeKind::Set(_) => State::Set(Box::default()),
            NodeKind::Recursive(_) => State::Recursive(Box::default()),
            NodeKind::Working(_) => State::Working(None, 0),
            NodeKind::Cte(_) => State::Cte(0),
            NodeKind::Function(_) => State::Function(None),
            NodeKind::Join(j) => State::Join(Box::new(JoinState {
                left: State::new(&j.left),
                right: Right::Undecided,
                right_needed: None,
                right_columns: ALL_COLUMNS,
                current: None,
                collations: Vec::new(),
                matched: Vec::new(),
                tail: None,
                in_order: false,
            })),
        }
    }

    /// Zapytanie pominęło sortowanie, bo pierwsza tabela daje kolejność ORDER BY: żadne złączenie po drodze nie może jej zgubić.
    fn keep_order(&mut self) {
        if let State::Join(j) = self {
            j.in_order = true;
            j.left.keep_order();
        }
    }

    /// Stan pierwszej tabeli z lewej.
    fn first(&mut self) -> Option<&mut State> {
        match self {
            State::Join(j) => j.left.first(),
            State::Table(..) => Some(self),
            _ => None,
        }
    }

    /// Mówi tabelom, których kolumn wiersza tego węzła ktoś potrzebuje. Wołane przed pierwszym wierszem.
    fn prune(&mut self, n: &Node, mut needed: Vec<bool>) {
        mark(&mut needed, &n.filter);
        match (self, &n.kind) {
            (State::Table(_, columns), _) => *columns = column_set(&needed),
            // prawa strona LATERAL czyta lewy wiersz w dowolnym miejscu swojego planu
            (State::Join(s), NodeKind::Join(j)) if !j.lateral() => {
                let mut row = match &j.output {
                    None => needed,
                    Some(output) => {
                        let mut row = vec![false; j.left.width + j.right.width];
                        output.iter().zip(&needed).for_each(|(&at, n)| row[at] |= n);
                        row
                    }
                };
                mark(&mut row, &j.on); // zawiera też `keys`
                let mut right = row.split_off(j.left.width);
                s.left.prune(&j.left, row);
                s.right_needed = Some(right.clone());
                mark(&mut right, &j.right.filter);
                s.right_columns = column_set(&right);
            }
            _ => {}
        }
    }

    fn next(&mut self, n: &Node, cx: &Cx) -> Result<Option<Vec<Value>>> {
        if cx.traced { self.measured(n, cx) } else { self.advance(n, cx) }
    }

    /// Osobno, żeby zwykła droga (każdy wiersz każdego zapytania) została jedną małą funkcją.
    #[cold]
    #[inline(never)]
    fn measured(&mut self, n: &Node, cx: &Cx) -> Result<Option<Vec<Value>>> {
        explain::one(n.id, || self.advance(n, cx))
    }

    #[inline(always)]
    fn advance(&mut self, n: &Node, cx: &Cx) -> Result<Option<Vec<Value>>> {
        let filter = n.filter.as_ref();
        if let (State::Table(cursor, columns), NodeKind::Table(t)) = (&mut *self, &n.kind) {
            let cursor = match cursor {
                Some(c) => c,
                None => cursor.insert(Cursor::new(t, cx.choose(t, filter, Wanted::default())?.access, false)),
            };
            return cx.next_row(cursor, t, filter, *columns);
        }
        loop {
            let row = match (&mut *self, &n.kind) {
                (State::Rows(i), NodeKind::Rows(rows)) => {
                    *i += 1;
                    rows.get(*i - 1).cloned()
                }
                (State::Select(q), _) => q.next(cx)?,
                (State::Set(s), NodeKind::Set(p)) => s.next(p, cx)?,
                (State::Recursive(s), NodeKind::Recursive(p)) => s.next(p, cx)?,
                (State::Working(rows, i), NodeKind::Working(id)) => {
                    let rows = rows.get_or_insert_with(|| cx.working.borrow().get(id).cloned().unwrap_or_default());
                    *i += 1;
                    rows.get(*i - 1).cloned()
                }
                (State::Cte(i), NodeKind::Cte(c)) => {
                    let CteRows { rows, query, done } = &mut *c.rows.lock().unwrap_or_else(|e| e.into_inner());
                    rows.configure(cx.settings.work_mem(), cx.is_encrypted());
                    if *i == rows.len() && !*done {
                        let row = query.get_or_insert_with(|| Query::new(c.plan.clone())).next(cx)?;
                        match row {
                            Some(r) => rows.push(r)?,
                            None => {
                                *done = true;
                                rows.finish()?;
                            }
                        }
                    }
                    let row = rows.get(*i)?;
                    *i += usize::from(row.is_some());
                    row
                }
                (State::Function(scan), NodeKind::Function(f)) => {
                    let scan = match scan {
                        Some(s) => s,
                        None => scan.insert(Box::new(Scan::start(f, &[], Some(cx))?)),
                    };
                    scan.next(f)?
                }
                (State::Join(s), NodeKind::Join(j)) => match (s.next(j, cx)?, &j.output) {
                    (Some(mut row), Some(o)) => Some(o.iter().map(|&i| std::mem::replace(&mut row[i], Value::Null)).collect()),
                    (row, _) => row,
                },
                _ => None,
            };
            match row {
                Some(row) if !cx.accepts(filter, &row)? => {}
                row => return Ok(row),
            }
        }
    }
}

impl JoinState {
    fn next(&mut self, j: &Join, cx: &Cx) -> Result<Option<Vec<Value>>> {
        let keeps_right = matches!(j.kind, JoinKind::Right | JoinKind::Full);
        loop {
            if let Right::Grace(g) = &mut self.right {
                return g.next(j, cx);
            }
            if let Right::Sorted(stream) = &mut self.right {
                return match stream {
                    spill::SortStream::Memory(rows) => Ok(rows.next()),
                    spill::SortStream::Merge(m) => m.next_row(),
                };
            }
            if let Some(tail) = &mut self.tail {
                // prawe wiersze bez pary, z NULL-ami po lewej
                match (tail, &self.right) {
                    (Tail::Loaded(i), Right::Loaded { rows, .. }) => {
                        while *i < rows.len() {
                            *i += 1;
                            if !self.matched[*i - 1] {
                                let mut row = vec![Value::Null; j.left.width];
                                row.extend_from_slice(&rows[*i - 1]);
                                return Ok(Some(row));
                            }
                        }
                        return Ok(None);
                    }
                    (Tail::Spilled(reader, i), Right::Spilled(_)) => {
                        while let Some(rrow) = reader.next_row()? {
                            let idx = *i;
                            *i += 1;
                            if !self.matched[idx] {
                                let mut row = vec![Value::Null; j.left.width];
                                row.extend_from_slice(&rrow);
                                return Ok(Some(row));
                            }
                        }
                        return Ok(None);
                    }
                    _ => return Ok(None),
                }
            }
            if let Some(cur) = &mut self.current {
                loop {
                    let owned;
                    // ostatni kandydat: lewy wiersz nie będzie już potrzebny, więc można go przenieść zamiast kopiować
                    let mut last = false;
                    let (number, right) = match (&mut cur.candidates, &self.right) {
                        (Candidates::Known(rows, at), _) => {
                            *at += 1;
                            let Some(r) = rows.get(*at - 1) else { break };
                            last = *at == rows.len();
                            (None, r)
                        }
                        (Candidates::Rows(rows), _) => match rows.next() {
                            Some(r) => {
                                owned = r;
                                last = rows.len() == 0;
                                (None, &owned)
                            }
                            None => break,
                        },
                        (Candidates::Spilled(reader, at), Right::Spilled(_)) => match reader.next_row()? {
                            Some(r) => {
                                let idx = *at;
                                *at += 1;
                                owned = r;
                                last = reader.len() == 0;
                                (Some(idx), &owned)
                            }
                            None => break,
                        },
                        (Candidates::Function(scan), _) => {
                            let NodeKind::Function(f) = &j.right.kind else { break };
                            match cx.one(j.right.id, || accepted(cx, &j.right, || scan.next(f)))? {
                                Some(r) => {
                                    owned = r;
                                    (None, &owned)
                                }
                                None => break,
                            }
                        }
                        (Candidates::Lateral(q), _) => match cx.one(j.right.id, || accepted(cx, &j.right, || q.next(cx)))? {
                            Some(r) => {
                                owned = r;
                                (None, &owned)
                            }
                            None => break,
                        },
                        (c, Right::Loaded { rows, .. }) => {
                            let i = match c {
                                Candidates::All(range) => range.next(),
                                Candidates::Hits(hits, at) => {
                                    *at += 1;
                                    hits.get(*at - 1).copied()
                                }
                                _ => None,
                            };
                            let Some(i) = i else { break };
                            (Some(i), &rows[i])
                        }
                        _ => break,
                    };
                    let mut row = if last {
                        std::mem::take(&mut cur.row)
                    } else {
                        let mut row = Vec::with_capacity(j.left.width + j.right.width);
                        row.extend_from_slice(&cur.row);
                        row
                    };
                    row.extend_from_slice(right);
                    if cx.joins(j.on.as_ref(), &row)? {
                        cur.matched = true;
                        if let (true, Some(i)) = (keeps_right, number) {
                            self.matched[i] = true;
                        }
                        return Ok(Some(row));
                    }
                    if last {
                        row.truncate(j.left.width);
                        cur.row = row; // LEFT JOIN uzupełni go NULL-ami
                    }
                }
                let Current { mut row, matched, .. } = self.current.take().expect("checked above");
                if !matched && matches!(j.kind, JoinKind::Left | JoinKind::Full) {
                    row.resize(j.left.width + j.right.width, Value::Null);
                    return Ok(Some(row));
                }
            }
            match self.left.next(&j.left, cx)? {
                Some(row) => {
                    let candidates = self.candidates(j, &row, cx)?;
                    if matches!(self.right, Right::Grace(_) | Right::Sorted(_)) {
                        continue; // `row` został już przekazany do GraceJoin
                    }
                    self.current = Some(Current { row, candidates, matched: false });
                }
                None if keeps_right => {
                    self.load(j, cx, None)?;
                    self.tail = match &self.right {
                        Right::Loaded { .. } => Some(Tail::Loaded(0)),
                        Right::Spilled(list) => Some(Tail::Spilled(Box::new(list.reader()?), 0)),
                        Right::Grace(_) => continue,
                        _ => None,
                    };
                }
                None => return Ok(None),
            }
        }
    }

    fn candidates(&mut self, j: &Join, row: &[Value], cx: &Cx) -> Result<Candidates> {
        if let NodeKind::Function(f) = &j.right.kind
            && f.lateral
        {
            cx.begin(&j.right);
            return Ok(Candidates::Function(Box::new(Scan::start(f, row, Some(cx))?)));
        }
        if let NodeKind::LateralSelect(p) = &j.right.kind {
            // kolumny lewego wiersza stają się stałymi (jak plan_for podzapytań skorelowanych)
            let mut plan = (**p).clone();
            plan.each_expr(&mut |e| e.map_columns(1, &mut |c| Bound::Const(row[c].clone())));
            cx.begin(&j.right);
            return Ok(Candidates::Lateral(Box::new(Query::new(Arc::new(plan)))));
        }
        if matches!(self.right, Right::Undecided) {
            self.right = Right::Lookup(Memo::new(j));
        }
        if let Right::Lookup(memo) = &mut self.right {
            if let (NodeKind::Table(t), JoinKind::Inner | JoinKind::Left) = (&j.right.kind, j.kind) {
                let key = || j.keys.iter().filter(|k| matches!(k.1, Bound::Column(_))).map(|k| &k.0);
                if memo.as_mut().is_some_and(|m| m.useless()) {
                    *memo = None;
                }
                if let Some(m) = memo
                    && let Some(rows) = m.get(key(), row, cx)?
                {
                    return Ok(Candidates::Known(rows, 0));
                }
                let values = project(key(), row, Some(cx))?;
                let columns = self.right_columns;
                let found = match cx.traced {
                    false => lookup(j, t, values, columns, cx)?,
                    true => explain::all(j.right.id, || lookup(j, t, values, columns, cx), |f| f.as_ref().map(|f| f.0.len()))?,
                };
                if let Some((rows, size)) = found {
                    return Ok(match memo {
                        Some(m) => m.put(rows, size),
                        None => Candidates::Rows(rows.into_iter()),
                    });
                }
            }
            self.load(j, cx, Some(row))?;
        }
        match &self.right {
            Right::Loaded { rows, hash } => {
                let Some(hash) = hash else { return Ok(Candidates::All(0..rows.len())) };
                let key = project(j.keys.iter().map(|k| &k.0), row, Some(cx))?;
                // NULL nigdy nie jest równy, więc taki wiersz nie ma pary
                let hits = if key.iter().any(Value::is_null) { None } else { hash.get(&bucket(&key, &self.collations)) };
                Ok(Candidates::Hits(hits.cloned().unwrap_or_default(), 0))
            }
            Right::Spilled(list) => Ok(Candidates::Spilled(Box::new(list.reader()?), 0)),
            _ => Ok(Candidates::All(0..0)),
        }
    }

    /// Wczytuje prawą stronę do pamięci; po przekroczeniu `work_mem` przechodzi na Grace Hash Join lub przelany Nested Loop.
    fn load(&mut self, j: &Join, cx: &Cx, first_left: Option<&[Value]>) -> Result<()> {
        if matches!(self.right, Right::Loaded { .. } | Right::Spilled(_) | Right::Grace(_) | Right::Sorted(_)) {
            return Ok(());
        }
        let work_mem = cx.settings.work_mem();
        let encrypted = cx.is_encrypted();
        let keeps_left = matches!(j.kind, JoinKind::Left | JoinKind::Full);
        let keeps_right = matches!(j.kind, JoinKind::Right | JoinKind::Full);
        let mut state = State::new(&j.right);
        cx.begin(&j.right);
        if let Some(needed) = &self.right_needed {
            state.prune(&j.right, needed.clone());
        }
        self.collations = j.keys.iter().map(|k| k.2.clone()).collect();
        let mut rows: Vec<Vec<Value>> = Vec::new();
        let mut index: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
        let mut mem_bytes = 0usize;
        while let Some(row) = state.next(&j.right, cx)? {
            let cost = spill::row_memory_bytes(&row).saturating_add(if j.keys.is_empty() { 0 } else { 48 });
            if mem_bytes.saturating_add(cost) > work_mem && !rows.is_empty() {
                if j.keys.is_empty() {
                    let mut list = spill::SpillList::new(work_mem, encrypted);
                    for r in rows {
                        list.push(r)?;
                    }
                    list.push(row)?;
                    while let Some(r) = state.next(&j.right, cx)? {
                        interrupt::check()?;
                        list.push(r)?;
                    }
                    list.finish()?;
                    self.matched = if keeps_right { vec![false; list.len()] } else { Vec::new() };
                    self.right = Right::Spilled(Box::new(list));
                    return Ok(());
                }
                let mut r_parts = spill::SpillPartitions::new(work_mem, encrypted, 0)?;
                let mut l_parts = spill::SpillPartitions::new(work_mem, encrypted, 0)?;
                let mut right_nulls = keeps_right.then(|| spill::SpillList::new(work_mem, encrypted));
                let mut left_nulls = keeps_left.then(|| spill::SpillList::new(work_mem, encrypted));
                let mut in_index = if keeps_right { vec![false; rows.len()] } else { Vec::new() };
                for (k, idxs) in index {
                    for idx in idxs {
                        r_parts.push_key_row(&k, &rows[idx])?;
                        if keeps_right {
                            in_index[idx] = true;
                        }
                    }
                }
                if let Some(rn) = &mut right_nulls {
                    for (idx, r) in rows.into_iter().enumerate() {
                        if !in_index[idx] {
                            rn.push(r)?;
                        }
                    }
                }
                // bieżący prawy wiersz i reszta prawej strony
                let mut push_right = |r: Vec<Value>| -> Result<()> {
                    let key = project(j.keys.iter().map(|k| &k.1), &r, Some(cx))?;
                    if key.iter().any(Value::is_null) {
                        if let Some(rn) = &mut right_nulls {
                            rn.push(r)?;
                        }
                    } else {
                        r_parts.push_key_row(&bucket(&key, &self.collations), &r)?;
                    }
                    Ok(())
                };
                push_right(row)?;
                while let Some(r) = state.next(&j.right, cx)? {
                    interrupt::check()?;
                    push_right(r)?;
                }
                // pierwszy już pobrany lewy wiersz i reszta lewej strony
                let (numbered, mut seq) = (self.in_order, 0);
                let mut push_left = |mut r: Vec<Value>| -> Result<()> {
                    let key = project(j.keys.iter().map(|k| &k.0), &r, Some(cx))?;
                    if numbered {
                        seq += 1;
                        r.push(Value::BigInt(seq));
                    }
                    if key.iter().any(Value::is_null) {
                        if let Some(ln) = &mut left_nulls {
                            ln.push(r)?;
                        }
                    } else {
                        l_parts.push_key_row(&bucket(&key, &self.collations), &r)?;
                    }
                    Ok(())
                };
                if let Some(first) = first_left {
                    push_left(first.to_vec())?;
                    while let Some(r) = self.left.next(&j.left, cx)? {
                        interrupt::check()?;
                        push_left(r)?;
                    }
                }
                let mut tasks = VecDeque::new();
                push_non_empty_pairs(&mut tasks, l_parts, r_parts, 0, keeps_right)?;
                let left_nulls = left_nulls.map(spill::SpillList::into_reader).transpose()?;
                let right_nulls = right_nulls.map(spill::SpillList::into_reader).transpose()?;
                let grace = GraceJoin {
                    work_mem,
                    encrypted,
                    tasks,
                    left_nulls,
                    right_nulls,
                    active: None,
                    phase: GracePhase::Partitions,
                    numbered,
                    seq: 0,
                };
                self.right = if numbered { Right::Sorted(grace.sorted(j, cx)?) } else { Right::Grace(Box::new(grace)) };
                return Ok(());
            }
            if !j.keys.is_empty() {
                let key = project(j.keys.iter().map(|k| &k.1), &row, Some(cx))?;
                if !key.iter().any(Value::is_null) {
                    let bk = bucket(&key, &self.collations);
                    mem_bytes = mem_bytes.saturating_add(bk.len());
                    index.entry(bk).or_default().push(rows.len());
                }
            }
            mem_bytes = mem_bytes.saturating_add(cost);
            rows.push(row);
        }
        self.matched = vec![false; rows.len()];
        let hash = (!j.keys.is_empty()).then(|| index.into_iter().map(|(k, v)| (k, v.into())).collect());
        self.right = Right::Loaded { rows, hash };
        Ok(())
    }
}

/// Następny wiersz prawej strony LATERAL, który spełnia jej warunek.
fn accepted(cx: &Cx, right: &Node, mut next: impl FnMut() -> Result<Option<Vec<Value>>>) -> Result<Option<Vec<Value>>> {
    loop {
        match next()? {
            Some(row) if !cx.accepts(right.filter.as_ref(), &row)? => {}
            row => return Ok(row),
        }
    }
}

/// Wiersze prawej tabeli pasujące do lewego wiersza, znalezione po kluczu głównym lub indeksie, i ich rozmiar w pliku.
/// `key` = lewe strony równości, których prawa strona jest kolumną. `None`, gdy te kolumny nie mają klucza ani indeksu.
#[allow(clippy::type_complexity)]
fn lookup(j: &Join, t: &Table, key: Vec<Value>, columns: Columns, cx: &Cx) -> Result<Option<(Vec<Vec<Value>>, usize)>> {
    let own = j.keys.iter().filter(|k| matches!(k.1, Bound::Column(_)));
    let parts = own.zip(key).map(|((_, r, c), v)| Bound::Compare(BinOp::Eq, c.clone(), Box::new(r.clone()), Box::new(Bound::Const(v)))).collect();
    let Some(access) = equality_access(t, &Bound::And(parts), Some(cx))? else { return Ok(None) };
    let mut cursor = Cursor::new(t, access, false);
    let (mut out, mut size) = (Vec::new(), 0);
    let decode = |p: Place, k: &[u8], v: &[u8]| Ok((k.len() + v.len(), p.row(k, v, columns)?));
    while let Some((n, row)) = cx.next_entry(&mut cursor, t, j.right.filter.as_ref(), decode)? {
        size += n;
        out.push(row);
    }
    Ok(Some((out, size)))
}

// ---------------------------------------------------------------- zapytanie

/// W jakiej kolejności i ile wierszy FROM potrzebuje zapytanie. Grupowanie i okna czytają wszystko, w dowolnej kolejności.
pub fn wanted(plan: &SelectPlan, limit: Option<u64>, offset: u64) -> Wanted<'_> {
    if plan.group.is_some() || !plan.windows.is_empty() {
        return Wanted::default();
    }
    if plan.expand.as_ref().is_some_and(|e| e.before_sort) {
        return Wanted::default();
    }
    // DISTINCT odrzuca nieznaną część wierszy, a funkcje zwracające wiersze dokładają nieznaną liczbę, więc LIMIT nic nie mówi o ich liczbie
    let rows = limit.filter(|_| !plan.distinct && plan.expand.is_none()).map(|n| n as f64 + offset as f64);
    Wanted { order: &plan.order, rows, ..Wanted::default() }
}

/// Wartość LIMIT lub OFFSET; NULL = brak.
pub fn row_count(e: Option<&Bound>, cx: &Cx, what: &str, code: &'static str) -> Result<Option<u64>> {
    let Some(e) = e else { return Ok(None) };
    match eval(e, &[], Some(cx))?.as_i64() {
        None => Ok(None),
        Some(n) => u64::try_from(n).map(Some).map_err(|_| sql_err(code, format!("{what} must not be negative"))),
    }
}

/// Strumień zebranych wierszy (po grupowaniu, oknach lub sortowaniu).
enum RowStream {
    Memory(std::vec::IntoIter<Vec<Value>>),
    Merge(Box<spill::MergeStream>),
    Group(Box<GroupStream>),
}

impl RowStream {
    fn next(&mut self, cx: &Cx) -> Result<Option<Vec<Value>>> {
        match self {
            RowStream::Memory(it) => Ok(it.next()),
            RowStream::Merge(m) => m.next_row(),
            RowStream::Group(g) => g.next(cx),
        }
    }

    fn known_len(&self) -> Option<usize> {
        match self {
            RowStream::Memory(it) => Some(it.len()),
            RowStream::Merge(m) => Some(m.remaining()),
            RowStream::Group(_) => None,
        }
    }
}

/// Strumień wyników `GROUP BY` / `GROUPING SETS` po przelaniu na dysk.
struct GroupStream {
    plan: GroupPlan,
    /// `GROUPING(...)` policzone z góry dla każdego zestawu.
    set_calls: Vec<Vec<(usize, i32)>>,
    ready: std::vec::IntoIter<Vec<Value>>,
    tasks: VecDeque<(spill::PartitionReader, u8)>,
    work_mem: usize,
    encrypted: bool,
}

impl GroupStream {
    fn new(plan: GroupPlan, ready: Vec<Vec<Value>>, parts: Vec<spill::PartitionReader>, work_mem: usize, encrypted: bool) -> GroupStream {
        let set_calls = match &plan.sets {
            None => Vec::new(),
            Some(s) => s
                .sets
                .iter()
                .map(|set| {
                    let bits = |keys: &[usize]| keys.iter().fold(0, |n, k| n << 1 | i32::from(!set[*k]));
                    s.calls.iter().map(|(i, keys)| (*i, bits(keys))).collect()
                })
                .collect(),
        };
        let mut tasks = VecDeque::new();
        for pr in parts {
            if !pr.is_empty() {
                tasks.push_back((pr, 0));
            }
        }
        GroupStream { plan, set_calls, ready: ready.into_iter(), tasks, work_mem, encrypted }
    }

    fn next(&mut self, cx: &Cx) -> Result<Option<Vec<Value>>> {
        let start = || self.plan.aggregates.iter().map(Accumulator::new).collect::<Vec<_>>();
        loop {
            if let Some(row) = self.ready.next() {
                return Ok(Some(row));
            }
            let Some((mut reader, depth)) = self.tasks.pop_front() else { return Ok(None) };
            if reader.is_empty() {
                continue;
            }
            let mut index: HashMap<Vec<u8>, usize> = HashMap::new();
            let mut groups: Vec<(usize, Vec<Value>, Vec<Accumulator>)> = Vec::new();
            let mut mem_bytes = 0usize;
            let mut sub: Option<spill::SpillPartitions> = None;
            let acc_bytes = self.plan.aggregates.len().saturating_mul(size_of::<Accumulator>());
            while let Some((key, keys, row)) = reader.next_group()? {
                interrupt::check()?;
                let i = match index.get(&key) {
                    Some(&i) => i,
                    None => {
                        if let Some(parts) = &mut sub {
                            parts.push_group(&key, &keys, &row)?;
                            continue;
                        }
                        let cost = key.len().saturating_add(64).saturating_add(spill::row_memory_bytes(&keys)).saturating_add(acc_bytes);
                        if depth < MAX_SPILL_DEPTH && mem_bytes.saturating_add(cost) > self.work_mem && !groups.is_empty() {
                            let mut parts = spill::SpillPartitions::new(self.work_mem, self.encrypted, u64::from(depth) + 1)?;
                            parts.push_group(&key, &keys, &row)?;
                            sub = Some(parts);
                            continue;
                        }
                        let si = match &self.plan.sets {
                            Some(_) if key.len() >= 4 => u32::from_le_bytes(key[..4].try_into().expect("4 bytes")) as usize,
                            _ => 0,
                        };
                        let own = match &self.plan.sets {
                            Some(s) => keys.into_iter().zip(&s.sets[si]).map(|(v, used)| if *used { v } else { Value::Null }).collect(),
                            None => keys,
                        };
                        index.insert(key, groups.len());
                        groups.push((si, own, start()));
                        mem_bytes = mem_bytes.saturating_add(cost);
                        groups.len() - 1
                    }
                };
                for (acc, a) in groups[i].2.iter_mut().zip(&self.plan.aggregates) {
                    acc.add(a, &row, Some(cx))?;
                }
            }
            if let Some(parts) = sub {
                let next_depth = depth + 1;
                for pr in parts.finish()?.into_iter().rev() {
                    if !pr.is_empty() {
                        self.tasks.push_front((pr, next_depth));
                    }
                }
            }
            let mut out = Vec::with_capacity(groups.len());
            for (si, row, accs) in groups {
                interrupt::check()?;
                let calls = if self.set_calls.is_empty() { &[][..] } else { &self.set_calls[si][..] };
                out.extend(finish_row(&self.plan, row, accs, calls, cx)?);
            }
            self.ready = out.into_iter();
        }
    }
}

struct UnorderedDistinct {
    tasks: VecDeque<(spill::PartitionReader, u8)>,
    active: Option<DedupActive>,
    work_mem: usize,
    encrypted: bool,
}

/// Stan deduplikacji dla `DISTINCT` i `DISTINCT ON`.
enum DistinctState {
    /// `DISTINCT ON`: tylko klucz ostatniej grupy.
    Last(Option<Vec<u8>>),
    /// `DISTINCT` w pamięci (strumieniowo do `work_mem`).
    Memory { set: HashSet<Vec<u8>>, bytes: usize },
    /// Przelane `DISTINCT` bez `ORDER BY`.
    UnorderedSpilled(Box<UnorderedDistinct>),
    /// Przelane `DISTINCT` z `ORDER BY`: wiersze posortowane po oryginalnym numerze `seq`.
    OrderedSpilled {
        stream: spill::SortStream,
        out_width: usize,
        has_ties: bool,
    },
}

/// Wykonywane zapytanie (główne albo podzapytanie).
pub struct Query {
    plan: Arc<SelectPlan>,
    from: Option<State>,
    started: bool,
    /// Lista SELECT to same różne kolumny w rosnącej kolejności, więc wartości można przenieść z wiersza bez kopiowania ([`take`]).
    takes: bool,
    /// Zwykłe zapytanie: każdy wiersz z [`Query::input`] to jeden wiersz wyniku, chyba że odrzuci go `LIMIT` albo `OFFSET` ([`Query::is_plain`]).
    plain: bool,
    /// Wiersze po grupowaniu i/lub sortowaniu.
    collected: Option<RowStream>,
    /// Numer kroku `EXPLAIN ANALYZE`, który mierzy strumieniowe `GROUP BY` po przelaniu na dysk.
    collected_traced: Option<u32>,
    /// DISTINCT: wiersze już zwrócone (lub strumień przelany na dysk).
    seen: Option<DistinctState>,
    limit: Option<u64>,
    /// `WITH TIES` po ostatnim wierszu z limitu: jego wartości z ORDER BY.
    ties: Option<Box<[Value]>>,
    offset: u64,
    expanding: Option<Box<Expanding>>,
}

impl Query {
    pub fn plan(&self) -> &SelectPlan {
        &self.plan
    }

    pub fn new(plan: Arc<SelectPlan>) -> Query {
        let seen = plan.distinct.then(|| {
            if plan.distinct_on > 0 {
                DistinctState::Last(None)
            } else {
                DistinctState::Memory { set: HashSet::new(), bytes: 0 }
            }
        });
        let takes = plan.items.is_sorted_by(|a, b| matches!((a, b), (Bound::Column(a), Bound::Column(b)) if a < b))
            && matches!(plan.items.first(), Some(Bound::Column(_)));
        let expanding = plan.expand.as_ref().map(|e| Box::new(Expanding::new(e)));
        Query {
            from: plan.from.as_ref().map(State::new),
            expanding,
            plan,
            started: false,
            takes,
            plain: false,
            collected: None,
            collected_traced: None,
            seen,
            limit: None,
            ties: None,
            offset: 0,
        }
    }

    /// Następny wiersz z FROM spełniający WHERE (albo już zebrany).
    fn input(&mut self, cx: &Cx) -> Result<Option<Vec<Value>>> {
        interrupt::check()?;
        if let Some(rows) = &mut self.collected {
            return match self.collected_traced {
                Some(id) => cx.one(id, || rows.next(cx)),
                None => rows.next(cx),
            };
        }
        if let (Some(state), Some(node)) = (&mut self.from, &self.plan.from) {
            return state.next(node, cx);
        }
        // bez FROM: jeden pusty wiersz
        self.collected = Some(RowStream::Memory(Vec::new().into_iter()));
        self.collected_traced = None;
        if cx.traced {
            return explain::all(self.plan.ids + explain::RESULT, || Ok(cx.accepts(self.plan.filter.as_ref(), &[])?.then(Vec::new)), |r| Some(r.iter().len()));
        }
        Ok(cx.accepts(self.plan.filter.as_ref(), &[])?.then(Vec::new))
    }

    /// Wiersze dla funkcji etapu: gdy liczą się po sortowaniu, `DISTINCT ON` wybiera wiersze przed nimi.
    fn picked(&mut self, e: &expand::Expansion, stage: usize, cx: &Cx) -> Result<Option<Vec<Value>>> {
        loop {
            let row = self.input(cx)?;
            match &row {
                Some(r) if stage == expand::LAST && !e.before_sort && self.plan.distinct_on > 0 && !self.first_of_group(r, cx)? => {}
                _ => return Ok(row),
            }
        }
    }

    /// Jak [`Query::input`], z wierszami dołożonymi przez funkcje danego etapu (`expand`).
    fn expanded(&mut self, stage: usize, cx: &Cx) -> Result<Option<Vec<Value>>> {
        let Some(mut state) = self.expanding.take() else { return self.input(cx) };
        let plan = self.plan.clone();
        let step = if stage == expand::GROUP { explain::EXPAND_GROUP } else { explain::EXPAND_LAST };
        let row = match &plan.expand {
            Some(e) => cx.one(plan.ids + step, || state.next(e, stage, cx, &mut || self.picked(e, stage, cx))),
            None => self.input(cx),
        };
        self.expanding = Some(state);
        row
    }

    fn start(&mut self, cx: &Cx) -> Result<()> {
        self.started = true;
        self.limit = row_count(self.plan.limit.as_ref(), cx, "LIMIT", "2201W")?;
        self.offset = row_count(self.plan.offset.as_ref(), cx, "OFFSET", "2201X")?.unwrap_or(0);
        if self.limit == Some(0) {
            return Ok(());
        }
        if let Some(from) = self.plan.from.as_ref()
            && let Some(better) = order::reorder(from, wanted(&self.plan, self.limit, self.offset), cx)?
        {
            self.from = Some(State::new(&better));
            self.plan = Arc::new(SelectPlan { from: Some(better), ..(*self.plan).clone() });
        }
        let plan = self.plan.clone();
        if let Some(from) = &plan.from {
            cx.begin(from);
        }
        let goal = wanted(&plan, self.limit, self.offset);
        let mut in_order = false;
        if let Some(Node { kind: NodeKind::Table(t), filter, .. }) = &plan.from {
            // bez ORDER BY sam LIMIT nie zmienia sposobu dostępu
            let goal = if goal.order.is_empty() { Wanted::default() } else { goal };
            let Choice { access, reverse, sorted, .. } = cx.choose(t, filter.as_ref(), goal)?;
            in_order = sorted && !goal.order.is_empty();
            self.from = Some(State::Table(Some(Cursor::new(t, access, reverse && in_order)), ALL_COLUMNS));
        } else if let Some(d) = plan.from.as_ref().and_then(|f| order::driver(f, goal.order)) {
            let Choice { access, reverse, sorted, .. } = cx.choose(d.table, d.filter, d.wanted(goal.rows))?;
            if let Some(first) = self.from.as_mut().and_then(State::first) {
                *first = State::Table(Some(Cursor::new(d.table, access, reverse)), ALL_COLUMNS);
                in_order = sorted;
            }
            if in_order && let Some(from) = &mut self.from {
                from.keep_order();
            }
        }
        self.prune();
        if in_order {
            return Ok(());
        }
        if let Some(g) = &plan.group {
            let id = plan.ids + explain::GROUP;
            let stream = match cx.traced {
                true => explain::all(id, || self.group(g, cx), |s| s.known_len().or(Some(0)))?,
                false => self.group(g, cx)?,
            };
            self.collected_traced = (cx.traced && stream.known_len().is_none()).then_some(id);
            self.collected = Some(stream);
        }
        if !plan.windows.is_empty() {
            let width = match (&plan.group, &plan.from) {
                (Some(g), _) => g.keys.len() + g.aggregates.len(),
                (None, from) => from.as_ref().map_or(0, |n| n.width),
            };
            let rows = cx.all(plan.ids + explain::WINDOW, || {
                let mut rows = Vec::new();
                while let Some(row) = self.input(cx)? {
                    rows.push(row);
                }
                window::run(&plan.windows, width, rows, cx)
            })?;
            self.collected = Some(RowStream::Memory(rows.into_iter()));
            self.collected_traced = None;
        }
        if !plan.order.is_empty() {
            let stream = match cx.traced {
                true => explain::all(plan.ids + explain::SORT, || self.sort(cx), |s| s.known_len())?,
                false => self.sort(cx)?,
            };
            self.collected = Some(stream);
            self.collected_traced = None;
        }
        Ok(())
    }

    /// Wyznacza kolumny, których zapytanie naprawdę używa.
    fn prune(&mut self) {
        let (Some(state), Some(from)) = (&mut self.from, &self.plan.from) else { return };
        match state {
            // dla pojedynczych wierszy samo wyznaczanie kosztuje więcej niż ich odczyt
            State::Table(Some(c), _) if c.is_point() => return,
            State::Table(..) | State::Join(_) => {}
            _ => return,
        }
        let mut needed = vec![false; from.width];
        match &self.plan.group {
            Some(g) => mark(&mut needed, g.keys.iter().chain(g.aggregates.iter().flat_map(Aggregate::exprs))),
            None => {
                mark(&mut needed, self.plan.items.iter().chain(self.plan.order.iter().map(|o| &o.expr)));
                self.plan.windows.iter().for_each(|w| mark(&mut needed, w.clone().exprs().map(|e| &*e)));
            }
        }
        mark(&mut needed, self.plan.expand.iter().flat_map(|e| e.exprs()));
        // klucze wierszy do blokad `FOR UPDATE`
        for t in self.plan.locking.iter().flat_map(|l| &l.targets) {
            t.table.primary_key.iter().for_each(|&c| needed[t.offset + c] = true);
        }
        state.prune(from, needed);
    }

    pub fn next(&mut self, cx: &Cx) -> Result<Option<Vec<Value>>> {
        if self.plain {
            while self.limit != Some(0) {
                let Some(row) = self.input(cx)? else { return Ok(None) };
                let out = match self.takes {
                    true => take(&self.plan.items, row),
                    false => project(&self.plan.items, &row, Some(cx))?,
                };
                if self.offset > 0 {
                    self.offset -= 1;
                    continue;
                }
                if let Some(n) = &mut self.limit {
                    *n -= 1;
                }
                return Ok(Some(out));
            }
            return Ok(None);
        }
        if cx.traced { self.measured(cx) } else { self.advance(cx) }
    }

    /// Czy w [`Query::advance`] nie ma dla żadnego wiersza nic do zrobienia poza listą SELECT, `LIMIT` i `OFFSET`. Rozstrzygane raz,
    /// na starcie: sprawdzanie tych rzadkich przypadków przy każdym wierszu kosztowało kilka procent dużego odczytu (31a).
    /// Nowy krok w `advance` musi trafić też tutaj.
    fn is_plain(&self, cx: &Cx) -> bool {
        let p = &self.plan;
        !cx.traced
            && !p.distinct
            && self.seen.is_none()
            && p.expand.is_none()
            && p.locking.is_none()
            && p.distinct_on == 0
            && !p.ties
    }

    #[cold]
    #[inline(never)]
    fn measured(&mut self, cx: &Cx) -> Result<Option<Vec<Value>>> {
        let (plan, first) = (self.plan.clone(), !self.started);
        explain::output(&plan, first, || self.advance(cx))
    }

    #[inline(never)]
    fn advance(&mut self, cx: &Cx) -> Result<Option<Vec<Value>>> {
        if !self.started {
            // „cała baza” zapada od razu, także gdy zapytanie nie znajdzie żadnego wiersza
            if self.plan.locking.as_ref().is_some_and(|l| l.whole) && rowlock::active() {
                rowlock::whole()?;
            }
            self.start(cx)?;
            self.plain = self.is_plain(cx);
        }
        if self.limit == Some(0) && self.ties.is_none() {
            return Ok(None);
        }
        loop {
            let (out, place) = match &mut self.seen {
                Some(DistinctState::UnorderedSpilled(u)) => {
                    let Some(row) = next_dedup(&mut u.tasks, &mut u.active, u.work_mem, u.encrypted)? else { return Ok(None) };
                    (row, None)
                }
                Some(DistinctState::OrderedSpilled { stream, out_width, has_ties }) => {
                    let next = match stream {
                        spill::SortStream::Memory(it) => it.next(),
                        spill::SortStream::Merge(m) => m.next_row()?,
                    };
                    let Some(mut row) = next else { return Ok(None) };
                    row.remove(0); // numer kolejności `seq`
                    let place = has_ties.then(|| row.split_off(*out_width));
                    (row, place)
                }
                _ => {
                    let row = match &self.plan.expand {
                        Some(e) if !e.before_sort => self.expanded(expand::LAST, cx)?,
                        _ => self.input(cx)?,
                    };
                    let Some(row) = row else { return Ok(None) };
                    if let Some(l) = &self.plan.locking
                        && !lock_rows(l, &row)?
                    {
                        continue;
                    }
                    let picked = self.plan.expand.as_ref().is_some_and(|e| !e.before_sort); // już w `picked`
                    if self.plan.distinct_on > 0 && !picked && !self.first_of_group(&row, cx)? {
                        continue;
                    }
                    // przed `take`, które zabiera wartości z wiersza
                    let place = match self.plan.ties && self.limit.is_some_and(|n| n <= 1) {
                        true => Some(project(self.plan.order.iter().map(|o| &o.expr), &row, Some(cx))?),
                        false => None,
                    };
                    if let (Some(last), Some(place)) = (&self.ties, &place)
                        && compare_keys(&self.plan.order, last, place) != Ordering::Equal
                    {
                        self.ties = None;
                        return Ok(None);
                    }
                    let out = match self.takes {
                        true => take(&self.plan.items, row),
                        false => project(&self.plan.items, &row, Some(cx))?,
                    };
                    if let Some(DistinctState::Memory { set, bytes }) = &mut self.seen
                        && self.plan.distinct_on == 0
                    {
                        let key = group_key_with(&out, &self.plan.distinct_collations);
                        // jedno szukanie w zbiorze na wiersz; osobne `contains` dopiero przy braku miejsca
                        let total = bytes.saturating_add(key.len().saturating_add(64));
                        if total > cx.settings.work_mem() {
                            if !set.contains(&key) {
                                self.spill_distinct(key, out, place, cx)?;
                            }
                            continue;
                        }
                        if !set.insert(key) {
                            continue;
                        }
                        *bytes = total;
                    }
                    (out, place)
                }
            };
            if let (Some(last), Some(place)) = (&self.ties, &place)
                && compare_keys(&self.plan.order, last, place) != Ordering::Equal
            {
                self.ties = None;
                return Ok(None);
            }
            if cx.traced && self.plan.distinct && self.plan.distinct_on == 0 {
                explain::unique(&self.plan);
            }
            if self.offset > 0 {
                self.offset -= 1;
                continue;
            }
            if let Some(n) = &mut self.limit
                && *n > 0
            {
                *n -= 1;
                if *n == 0 {
                    self.ties = place.map(Vec::into_boxed_slice);
                }
            }
            return Ok(Some(out));
        }
    }

    /// Przelewa `DISTINCT` na dysk po przekroczeniu `work_mem`, zachowując kolejność `ORDER BY` (jeśli jest).
    #[cold]
    #[inline(never)]
    fn spill_distinct(&mut self, first_key: Vec<u8>, first_out: Vec<Value>, first_place: Option<Vec<Value>>, cx: &Cx) -> Result<()> {
        let work_mem = cx.settings.work_mem();
        let encrypted = cx.is_encrypted();
        let frozen = match self.seen.take() {
            Some(DistinctState::Memory { set, .. }) => set,
            _ => HashSet::new(),
        };
        let ordered = !self.plan.order.is_empty();
        let has_ties = ordered && self.plan.ties;
        let out_width = first_out.len();
        let mut parts = spill::SpillPartitions::new(work_mem, encrypted, 0)?;
        let mut seq = 0i64;
        let mut push_entry = |key: &[u8], out: Vec<Value>, place: Option<Vec<Value>>| -> Result<()> {
            if !ordered {
                return parts.push_key_row(key, &out);
            }
            let mut tagged = Vec::with_capacity(1 + out.len() + place.as_ref().map_or(0, Vec::len));
            tagged.push(Value::BigInt(seq));
            seq += 1;
            tagged.extend(out);
            if let Some(p) = place {
                tagged.extend(p);
            }
            parts.push_key_row(key, &tagged)
        };
        push_entry(&first_key, first_out, first_place)?;
        loop {
            let row = match &self.plan.expand {
                Some(e) if !e.before_sort => self.expanded(expand::LAST, cx)?,
                _ => self.input(cx)?,
            };
            let Some(row) = row else { break };
            interrupt::check()?;
            if let Some(l) = &self.plan.locking
                && !lock_rows(l, &row)?
            {
                continue;
            }
            let place = has_ties.then(|| project(self.plan.order.iter().map(|o| &o.expr), &row, Some(cx))).transpose()?;
            let out = match self.takes {
                true => take(&self.plan.items, row),
                false => project(&self.plan.items, &row, Some(cx))?,
            };
            let key = group_key_with(&out, &self.plan.distinct_collations);
            if frozen.contains(&key) {
                continue;
            }
            push_entry(&key, out, place)?;
        }
        drop(frozen);
        let mut tasks = VecDeque::new();
        for pr in parts.finish()? {
            if !pr.is_empty() {
                tasks.push_back((pr, 0));
            }
        }
        if !ordered {
            self.seen = Some(DistinctState::UnorderedSpilled(Box::new(UnorderedDistinct { tasks, active: None, work_mem, encrypted })));
            return Ok(());
        }
        let mut sorter = spill::ExternalSorter::new(vec![by_number()], work_mem, encrypted, None);
        let mut active = None;
        while let Some(row) = next_dedup(&mut tasks, &mut active, work_mem, encrypted)? {
            let key = row[0].clone();
            sorter.push(vec![key], row)?;
        }
        self.seen = Some(DistinctState::OrderedSpilled { stream: sorter.finish()?, out_width, has_ties });
        Ok(())
    }

    /// `DISTINCT ON`: czy to pierwszy wiersz swojej grupy? Grupy idą po kolei, więc wystarczy pamiętać klucz ostatniej.
    #[inline(never)]
    fn first_of_group(&mut self, row: &[Value], cx: &Cx) -> Result<bool> {
        let keys = &self.plan.order[..self.plan.distinct_on];
        let mut key = Vec::new();
        for k in keys {
            push_equal(&mut key, &*eval(&k.expr, row, Some(cx))?, &k.collation);
        }
        let last = match self.seen.get_or_insert(DistinctState::Last(None)) {
            DistinctState::Last(last) => last,
            _ => return Ok(true),
        };
        if last.as_deref() == Some(key.as_slice()) {
            return Ok(false);
        }
        *last = Some(key);
        if cx.traced {
            explain::unique(&self.plan);
        }
        Ok(true)
    }

    /// Grupuje wszystkie wiersze. Wynik: wartości kluczy, za nimi agregaty.
    fn group(&mut self, g: &GroupPlan, cx: &Cx) -> Result<RowStream> {
        if let Some(s) = &g.sets {
            return self.group_by_sets(g, s, cx);
        }
        let work_mem = cx.settings.work_mem();
        let encrypted = cx.is_encrypted();
        let mut index: HashMap<Vec<u8>, usize> = HashMap::new();
        let mut groups: Vec<(Vec<Value>, Vec<Accumulator>)> = Vec::new();
        let start = || g.aggregates.iter().map(Accumulator::new).collect::<Vec<_>>();
        if g.keys.is_empty() {
            groups.push((Vec::new(), start())); // bez GROUP BY zawsze jest jedna grupa, nawet pusta
        }
        let acc_bytes = g.aggregates.len().saturating_mul(size_of::<Accumulator>());
        let mut mem_bytes = 0usize;
        let mut spilled: Option<spill::SpillPartitions> = None;
        let mut key = Vec::new(); // jeden bufor dla wszystkich wierszy
        while let Some(row) = self.expanded(expand::GROUP, cx)? {
            let i = if g.keys.is_empty() {
                0
            } else {
                // każdy klucz liczony raz: wyrażenie z losowością dałoby za drugim razem co innego
                let keys = g.keys.iter().map(|e| eval(e, &row, Some(cx))).collect::<Result<Vec<_>>>()?;
                key.clear();
                keys[..g.distinct_keys].iter().zip(&g.key_collations).for_each(|(v, c)| push_equal(&mut key, v, c));
                match index.get(&key) {
                    Some(&i) => i,
                    None => {
                        let owned_keys: Vec<Value> = keys.into_iter().map(|v| v.into_owned()).collect();
                        if let Some(parts) = &mut spilled {
                            parts.push_group(&key, &owned_keys, &row)?;
                            continue;
                        }
                        let cost = key.len().saturating_add(64).saturating_add(spill::row_memory_bytes(&owned_keys)).saturating_add(acc_bytes);
                        if mem_bytes.saturating_add(cost) > work_mem && !groups.is_empty() {
                            let mut parts = spill::SpillPartitions::new(work_mem, encrypted, 0)?;
                            parts.push_group(&key, &owned_keys, &row)?;
                            spilled = Some(parts);
                            continue;
                        }
                        index.insert(key.clone(), groups.len());
                        groups.push((owned_keys, start()));
                        mem_bytes = mem_bytes.saturating_add(cost);
                        groups.len() - 1
                    }
                }
            };
            for (acc, a) in groups[i].1.iter_mut().zip(&g.aggregates) {
                acc.add(a, &row, Some(cx))?;
            }
        }
        let mut out = Vec::with_capacity(groups.len());
        for (row, accs) in groups {
            interrupt::check()?;
            out.extend(finish_row(g, row, accs, &[], cx)?);
        }
        match spilled {
            None => Ok(RowStream::Memory(out.into_iter())),
            Some(parts) => Ok(RowStream::Group(Box::new(GroupStream::new(g.clone(), out, parts.finish()?, work_mem, encrypted)))),
        }
    }

    /// Grupowanie po kilku zestawach kluczy naraz: każdy wiersz jest dodawany do jednej grupy w każdym zestawie, w jednym przejściu.
    #[inline(never)]
    fn group_by_sets(&mut self, g: &GroupPlan, s: &GroupingSets, cx: &Cx) -> Result<RowStream> {
        type Groups = Vec<(Vec<Value>, Vec<Accumulator>)>;
        let work_mem = cx.settings.work_mem();
        let encrypted = cx.is_encrypted();
        let start = || g.aggregates.iter().map(Accumulator::new).collect::<Vec<_>>();
        let mut found: Vec<(HashMap<Vec<u8>, usize>, Groups)> = s.sets.iter().map(|_| Default::default()).collect();
        for ((index, groups), set) in found.iter_mut().zip(&s.sets) {
            // pusty zestaw `()` ma zawsze jedną grupę, nawet bez wierszy
            if !set.contains(&true) {
                index.insert(Vec::new(), 0);
                groups.push((vec![Value::Null; g.keys.len()], start()));
            }
        }
        let acc_bytes = g.aggregates.len().saturating_mul(size_of::<Accumulator>());
        let mut mem_bytes = 0usize;
        let mut spilled: Option<spill::SpillPartitions> = None;
        let (mut parts, mut ends, mut key, mut pkey) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        while let Some(row) = self.expanded(expand::GROUP, cx)? {
            let keys = g.keys.iter().map(|e| eval(e, &row, Some(cx))).collect::<Result<Vec<_>>>()?;
            parts.clear();
            ends.clear();
            for (v, c) in keys[..g.distinct_keys].iter().zip(&g.key_collations) {
                push_equal(&mut parts, v, c);
                ends.push(parts.len());
            }
            for (si, ((index, groups), set)) in found.iter_mut().zip(&s.sets).enumerate() {
                key.clear();
                for (i, end) in ends.iter().enumerate().filter(|(i, _)| set[*i]) {
                    key.extend_from_slice(&parts[i.checked_sub(1).map_or(0, |b| ends[b])..*end]);
                }
                let i = match index.get(&key) {
                    Some(&i) => i,
                    None => {
                        let own: Vec<Value> = keys.iter().zip(set).map(|(v, used)| if *used { (**v).clone() } else { Value::Null }).collect();
                        let cost = key.len().saturating_add(64).saturating_add(spill::row_memory_bytes(&own)).saturating_add(acc_bytes);
                        let has_groups = !groups.is_empty() || mem_bytes > 0;
                        if spilled.is_some() || (mem_bytes.saturating_add(cost) > work_mem && has_groups) {
                            let sp = match &mut spilled {
                                Some(sp) => sp,
                                None => spilled.insert(spill::SpillPartitions::new(work_mem, encrypted, 0)?),
                            };
                            pkey.clear();
                            pkey.extend_from_slice(&(si as u32).to_le_bytes());
                            pkey.extend_from_slice(&key);
                            let full_keys: Vec<Value> = keys.iter().map(|v| (**v).clone()).collect();
                            sp.push_group(&pkey, &full_keys, &row)?;
                            continue;
                        }
                        index.insert(key.clone(), groups.len());
                        groups.push((own, start()));
                        mem_bytes = mem_bytes.saturating_add(cost);
                        groups.len() - 1
                    }
                };
                for (acc, a) in groups[i].1.iter_mut().zip(&g.aggregates) {
                    acc.add(a, &row, Some(cx))?;
                }
            }
        }
        let mut out = Vec::new();
        for ((_, groups), set) in found.into_iter().zip(&s.sets) {
            let bits = |keys: &[usize]| keys.iter().fold(0, |n, k| n << 1 | i32::from(!set[*k]));
            let calls: Vec<(usize, i32)> = s.calls.iter().map(|(i, keys)| (*i, bits(keys))).collect();
            for (row, accs) in groups {
                interrupt::check()?;
                out.extend(finish_row(g, row, accs, &calls, cx)?);
            }
        }
        match spilled {
            None => Ok(RowStream::Memory(out.into_iter())),
            Some(sp) => Ok(RowStream::Group(Box::new(GroupStream::new(g.clone(), out, sp.finish()?, work_mem, encrypted)))),
        }
    }

    /// Sortuje wszystkie wiersze. Przy LIMIT trzyma w pamięci tylko te, które mogą się przydać.
    fn sort(&mut self, cx: &Cx) -> Result<RowStream> {
        let plan = self.plan.clone();
        // funkcje zwracające wiersze liczone po sortowaniu mogą z wiersza nie dać nic, więc LIMIT nie ogranicza wtedy sortowania
        let (before_sort, after_sort) = plan.expand.as_ref().map_or((false, false), |e| (e.before_sort, !e.before_sort));
        let needed = self.limit.filter(|_| !plan.distinct && !after_sort && !plan.ties).and_then(|n| usize::try_from(n.checked_add(self.offset)?).ok());
        let mut sorter = spill::ExternalSorter::new(plan.order.clone(), cx.settings.work_mem(), cx.is_encrypted(), needed);
        while let Some(row) = if before_sort { self.expanded(expand::LAST, cx)? } else { self.input(cx)? } {
            let keys = project(plan.order.iter().map(|o| &o.expr), &row, Some(cx))?;
            sorter.push(keys, row)?;
        }
        Ok(match sorter.finish()? {
            spill::SortStream::Memory(it) => RowStream::Memory(it),
            spill::SortStream::Merge(m) => RowStream::Merge(m),
        })
    }
}

/// Gotowy wiersz grupy: wartości kluczy, za nimi agregaty. `None`, gdy odrzuca go HAVING. `calls` = wyniki `GROUPING(...)`.
fn finish_row(g: &GroupPlan, mut row: Vec<Value>, accs: Vec<Accumulator>, calls: &[(usize, i32)], cx: &Cx) -> Result<Option<Vec<Value>>> {
    row.reserve_exact(accs.len());
    for (acc, a) in accs.into_iter().zip(&g.aggregates) {
        let v = match a.kind {
            AggKind::OrderedSet(kind) => acc.finish_ordered(kind, a, &project(&a.direct, &row, Some(cx))?)?,
            _ => acc.finish_group(a, Some(cx))?,
        };
        row.push(v);
    }
    calls.iter().for_each(|(i, bits)| row[g.keys.len() + i] = Value::Integer(*bits));
    let kept = g.having.as_ref().map(|h| eval_bool(h, &row, Some(cx))).transpose()?.is_none_or(|h| h == Some(true));
    Ok(kept.then_some(row))
}

/// `FOR UPDATE`: blokuje wiersze tabel, z których powstał wiersz wyniku (przed OFFSET i LIMIT, jak w PostgreSQL).
/// `false` = wiersz zajęty i `SKIP LOCKED`.
fn lock_rows(l: &LockPlan, row: &[Value]) -> Result<bool> {
    if !rowlock::active() {
        return Ok(true);
    }
    if l.whole {
        return Ok(true); // już przy starcie zapytania
    }
    for t in &l.targets {
        let key = row_key(&t.table, &row[t.offset..]);
        if !rowlock::lock_row(t.table.id, &t.table.name, key, t.mode, t.wait)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Rosnąco według numeru, który jest jedynym kluczem sortowania.
fn by_number() -> SortKey {
    SortKey { expr: Bound::Column(0), desc: false, nulls_first: false, collation: Collation::default() }
}

/// Porównuje wartości wyrażeń z ORDER BY.
pub fn compare_keys(order: &[SortKey], a: &[Value], b: &[Value]) -> Ordering {
    let per_key = order.iter().zip(a.iter().zip(b)).map(|(o, (a, b))| match (a.is_null(), b.is_null()) {
        (true, true) => Ordering::Equal,
        (true, false) if o.nulls_first => Ordering::Less,
        (true, false) => Ordering::Greater,
        (false, true) if o.nulls_first => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ if o.desc => o.collation.compare_value(b, a),
        _ => o.collation.compare_value(a, b),
    });
    per_key.fold(Ordering::Equal, Ordering::then)
}

pub fn project<'e>(items: impl IntoIterator<Item = &'e Bound>, row: &[Value], cx: Subqueries) -> Result<Vec<Value>> {
    items.into_iter().map(|e| Ok(eval(e, row, cx)?.into_owned())).collect()
}

/// Jak [`project`] dla kolumn w rosnącej kolejności: wartości są przenoszone, nie kopiowane.
fn take(items: &[Bound], mut row: Vec<Value>) -> Vec<Value> {
    if row.len() > 2 * items.len() {
        // wynik bywa zbierany w pamięci, więc nie trzymamy w nim miejsca po całym szerokim wierszu
        return columns(items).map(|c| std::mem::replace(&mut row[c], Value::Null)).collect();
    }
    // i-ta kolumna ma numer co najmniej `i`, więc zamiana nie rusza tych, które dopiero nadejdą
    columns(items).enumerate().for_each(|(i, c)| row.swap(i, c));
    row.truncate(items.len());
    row
}

fn columns(items: &[Bound]) -> impl Iterator<Item = usize> {
    items.iter().filter_map(|e| match e {
        Bound::Column(c) => Some(*c),
        _ => None,
    })
}

/// Dopisuje do klucza, według którego porównujemy tylko równość. Przy sortowaniu deterministycznym równe są tylko te same
/// bajty, więc wystarczy zwykły zapis; liczenie klucza ICU byłoby tu zbędnym kosztem.
fn push_equal(out: &mut Vec<u8>, v: &Value, coll: &Collation) {
    if coll.is_deterministic() { push_nullable(out, v) } else { push_nullable_collated(out, v, coll) }
}

/// Wartości z ich sortowaniami; brakujące sortowania to domyślne.
fn with_collations<'v>(values: impl IntoIterator<Item = &'v Value>, collations: &'v [Collation]) -> impl Iterator<Item = (&'v Value, &'v Collation)> {
    values.into_iter().zip(collations.iter().chain(std::iter::repeat(Collation::DEFAULT)))
}

/// Bajty równe dokładnie wtedy, gdy wartości są równe w swoich sortowaniach (NULL równy NULL, 1.0 równe 1.00).
pub fn group_key_with(values: &[Value], collations: &[Collation]) -> Vec<u8> {
    let mut out = Vec::new();
    with_collations(values, collations).for_each(|(v, c)| push_equal(&mut out, v, c));
    out
}

/// Bajty równe dokładnie wtedy, gdy wartości są równe (NULL równy NULL, 1.0 równe 1.00).
pub fn group_key(values: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    values.iter().for_each(|v| push_nullable(&mut out, v));
    out
}

/// Dodatkowy stan rzadkich agregatów trzymany na stercie, żeby nie powiększać `Accumulator`.
enum AggExtra {
    Jsonb(Vec<(String, Tree)>),
    Json(Vec<(String, String)>),
    Text(String),
    Bytes(Vec<u8>),
    Moments(super::stats::Moments),
    Pairs(super::stats::Pairs),
    Ranges(Vec<super::range::Range>),
    Ordered(Vec<(Vec<Value>, Value, Option<Value>)>),
}

pub struct Accumulator {
    /// Liczba wartości różnych od NULL.
    count: i64,
    int: i128,
    exact: Numeric,
    float: f64,
    /// Najlepsza dotąd wartość (min, max, bool_and, bool_or); w `sum`/`avg` na `interval` – suma
    /// (osobne pole powiększało strukturę i spowalniało GROUP BY o ~5%).
    best: Value,
    seen: HashSet<Vec<u8>>,
    /// Dane agregatów JSON, tekstowych i bufor wierszy przed sortowaniem `ORDER BY`.
    extra: Option<Box<AggExtra>>,
}

impl Accumulator {
    pub fn new(_: &Aggregate) -> Accumulator {
        let (exact, best, seen) = (Numeric::default(), Value::Null, HashSet::new());
        Accumulator { count: 0, int: 0, exact, float: 0.0, best, seen, extra: None }
    }

    pub fn add(&mut self, a: &Aggregate, row: &[Value], cx: Subqueries) -> Result<()> {
        if let Some(f) = &a.filter
            && eval_bool(f, row, cx)? != Some(true)
        {
            return Ok(());
        }
        if !a.order.is_empty() {
            let v1 = match &a.arg {
                Some(e) => eval(e, row, cx)?.into_owned(),
                None => Value::Null,
            };
            let v2 = a.arg2.as_ref().map(|e| eval(e, row, cx).map(Cow::into_owned)).transpose()?;
            let mut keys = Vec::with_capacity(a.order.len());
            for k in &a.order {
                keys.push(eval(&k.expr, row, cx)?.into_owned());
            }
            if matches!(a.kind, AggKind::OrderedSet(k) if !k.is_hypothetical()) && keys[0].is_null() {
                return Ok(());
            }
            let list = match self.extra.as_deref_mut() {
                Some(AggExtra::Ordered(v)) => v,
                _ => {
                    self.extra = Some(Box::new(AggExtra::Ordered(Vec::new())));
                    let Some(AggExtra::Ordered(v)) = self.extra.as_deref_mut() else { unreachable!() };
                    v
                }
            };
            list.push((keys, v1, v2));
            return Ok(());
        }
        let Some(arg) = &a.arg else {
            self.count += 1;
            return Ok(());
        };
        let v1 = eval(arg, row, cx)?;
        let v2 = a.arg2.as_ref().map(|e| eval(e, row, cx)).transpose()?;
        self.add_values(a, v1, v2, cx)
    }

    /// `*_unique` i `*_strict`: czy ta para wchodzi do obiektu? Klucz pominiętej pary też nie może się powtórzyć, jak w PostgreSQL.
    #[inline(never)]
    fn takes_pair(&mut self, kind: AggKind, key: &Value, null: bool) -> Result<bool> {
        let (AggKind::JsonbObjectAgg { strict, unique } | AggKind::JsonObjectAgg { strict, unique }) = kind else { return Ok(true) };
        if unique {
            let key = jsonfn::key_text(key);
            // przedrostek oddziela te klucze od wartości zapamiętanych dla DISTINCT
            if !self.seen.insert([b"\xFFkey", key.as_bytes()].concat()) {
                return Err(super::sqljson::duplicate(matches!(kind, AggKind::JsonObjectAgg { .. }).then_some(&key)));
            }
        }
        Ok(!(strict && null))
    }

    fn add_values(&mut self, a: &Aggregate, v1: Cow<'_, Value>, v2: Option<Cow<'_, Value>>, cx: Subqueries) -> Result<()> {
        let kind = a.kind;
        let is_object = matches!(kind, AggKind::JsonbObjectAgg { .. } | AggKind::JsonObjectAgg { .. });
        if is_object && v1.is_null() {
            let (code, msg) = if matches!(kind, AggKind::JsonbObjectAgg { .. }) {
                ("22023", "key value must not be null")
            } else {
                ("22004", "field name must not be null")
            };
            return Err(crate::error::sql_err(code, msg));
        }
        let keeps_null = matches!(kind, AggKind::JsonbAgg { .. } | AggKind::JsonAgg { .. } | AggKind::ArrayAgg { .. } | AggKind::User) || is_object;
        if v1.is_null() && !keeps_null {
            return Ok(());
        }
        if matches!(kind, AggKind::Regression(_)) && v2.as_deref().is_none_or(Value::is_null) {
            return Ok(());
        }
        if a.distinct {
            let mut key = Vec::new();
            push_equal(&mut key, &v1, &a.collation);
            if let Some(v2) = &v2 {
                push_equal(&mut key, v2, &a.collation);
            }
            if !self.seen.insert(key) {
                return Ok(());
            }
        }
        if let Some(u) = &a.user {
            return self.advance(u, v1.into_owned(), cx);
        }
        self.count += 1;
        match kind {
            // pominięty NULL też się liczy: wynikiem jest wtedy pusta tablica albo obiekt, nie NULL
            AggKind::JsonbAgg { strict: true } | AggKind::JsonAgg { strict: true, .. } if v1.is_null() => {}
            AggKind::JsonbObjectAgg { strict, unique } | AggKind::JsonObjectAgg { strict, unique }
                if (strict || unique) && !self.takes_pair(kind, &v1, v2.as_deref().is_none_or(Value::is_null))? => {}
            AggKind::JsonbAgg { .. } => self.push_jsonb(String::new(), json::from_value(&v1)?),
            AggKind::JsonbObjectAgg { .. } => {
                let k = jsonfn::key_text(&v1);
                let v = json::from_value(v2.as_deref().unwrap_or(&Value::Null))?;
                self.push_jsonb(k, v);
            }
            AggKind::XmlAgg => {
                if let Value::Xml(x) = &*v1 {
                    self.push_json(String::new(), x.as_str().into());
                }
            }
            AggKind::JsonAgg { .. } => {
                let mut s = String::new();
                json::write_value(&v1, &mut s)?;
                self.push_json(String::new(), s);
            }
            AggKind::JsonObjectAgg { .. } => {
                let k = jsonfn::key_text(&v1);
                let mut s = String::new();
                json::write_value(v2.as_deref().unwrap_or(&Value::Null), &mut s)?;
                self.push_json(k, s);
            }
            AggKind::StringAggText => {
                let buf = match self.extra.as_deref_mut() {
                    Some(AggExtra::Text(s)) => s,
                    _ => {
                        self.extra = Some(Box::new(AggExtra::Text(String::new())));
                        let Some(AggExtra::Text(s)) = self.extra.as_deref_mut() else { unreachable!() };
                        s
                    }
                };
                if self.count > 1
                    && let Some(d) = v2.as_deref().and_then(Value::as_str)
                {
                    buf.push_str(d);
                }
                if let Some(s) = v1.as_str() {
                    buf.push_str(s);
                }
            }
            AggKind::StringAggBytes => {
                let buf = match self.extra.as_deref_mut() {
                    Some(AggExtra::Bytes(b)) => b,
                    _ => {
                        self.extra = Some(Box::new(AggExtra::Bytes(Vec::new())));
                        let Some(AggExtra::Bytes(b)) = self.extra.as_deref_mut() else { unreachable!() };
                        b
                    }
                };
                if self.count > 1
                    && let Some(Value::Bytea(d)) = v2.as_deref()
                {
                    buf.extend_from_slice(d);
                }
                if let Value::Bytea(s) = &*v1 {
                    buf.extend_from_slice(s);
                }
            }
            AggKind::ArrayAgg { elem, array, .. } => {
                if array && v1.is_null() {
                    return Err(crate::error::sql_err("22004", "cannot accumulate null arrays"));
                }
                if !matches!(self.best, Value::Array(_)) {
                    self.best = Value::Array(Box::new(super::array::Array::empty(elem)));
                }
                if let Value::Array(acc) = &mut self.best {
                    if array {
                        if let Value::Array(other) = &*v1 {
                            acc.push_array(other, self.count == 1)?;
                        }
                    } else {
                        acc.push_scalar(v1.into_owned())?;
                    }
                }
            }
            AggKind::Count => {}
            AggKind::Variance { .. } => self.moments().add(&v1)?,
            AggKind::RangeAgg(_) => {
                if !matches!(self.extra.as_deref(), Some(AggExtra::Ranges(_))) {
                    self.extra = Some(Box::new(AggExtra::Ranges(Vec::new())));
                }
                if let Some(AggExtra::Ranges(list)) = self.extra.as_deref_mut() {
                    list.extend_from_slice(super::range::list(&v1));
                }
            }
            AggKind::RangeIntersect => {
                self.best = if self.count == 1 { v1.into_owned() } else { super::rangefn::combine(super::rangefn::RangeFn::Intersect, &self.best, &v1)? };
            }
            AggKind::AnyValue => {
                if self.count == 1 {
                    self.best = v1.into_owned();
                }
            }
            AggKind::Bits(op) => {
                self.best = if self.count == 1 { v1.into_owned() } else { super::builtin::bitwise(op, &self.best, &v1)? };
            }
            AggKind::Regression(_) => {
                if !matches!(self.extra.as_deref(), Some(AggExtra::Pairs(_))) {
                    self.extra = Some(Box::new(AggExtra::Pairs(Default::default())));
                }
                if let (Some(AggExtra::Pairs(p)), Some(y), Some(x)) = (self.extra.as_deref_mut(), v1.as_f64(), v2.as_deref().and_then(Value::as_f64)) {
                    p.add(y, x)?;
                }
            }
            AggKind::Sum(_) | AggKind::Avg(_) => match (&*v1, v1.as_i64()) {
                (_, Some(n)) => self.int += i128::from(n),
                (Value::Numeric(n), _) => self.exact = self.exact.add(n)?,
                (Value::Money(m), _) => self.int += i128::from(m.0),
                (Value::Interval(i), _) => self.best = Value::Interval(self.interval_sum().add(i)?),
                // wektory: suma jak `+`, średnia w f64 (stan w `best`, opis w `vecfn`)
                (Value::Vector(_) | Value::HalfVec(_), _) => match kind {
                    AggKind::Sum(_) => vecfn::agg_sum(&mut self.best, &v1)?,
                    _ => vecfn::agg_avg_add(&mut self.best, &v1)?,
                },
                // sum(real) dodaje jak PostgreSQL w f32 (wynik każdego dodawania zaokrąglony do f32)
                (Value::Real(r), _) if kind == AggKind::Sum(DataType::Real) => {
                    let d = self.float + f64::from(*r);
                    self.float = match real(d, || float_overflow(d))? {
                        Value::Real(r) => r.into(),
                        _ => d,
                    };
                }
                _ => self.float += v1.as_f64().unwrap_or_default(),
            },
            kind => {
                let wins = match kind {
                    AggKind::Min | AggKind::BoolAnd => Ordering::Less,
                    _ => Ordering::Greater,
                };
                if self.best.is_null() || a.collation.compare_value(&v1, &self.best) == wins {
                    self.best = v1.into_owned();
                }
            }
        }
        Ok(())
    }

    /// Dodaje wiersz do agregatu użytkownika. Stan leży w `best`, a `count` mówi tylko, czy już powstał.
    #[inline(never)]
    fn advance(&mut self, u: &UserAggregate, arg: Value, cx: Subqueries) -> Result<()> {
        let mut row = Vec::with_capacity(u.args + 1);
        row.push(Value::Null);
        match arg {
            Value::Record(r) if u.args != 1 => row.extend(r.into_values()),
            v => row.push(v),
        }
        if u.strict && row[1..].iter().any(Value::is_null) {
            return Ok(());
        }
        if self.count == 0 {
            self.count = 1;
            match &u.init {
                Some(e) => self.best = eval(e, &[], cx)?.into_owned(),
                // jak w PostgreSQL: stanem zostaje pierwszy argument
                None if u.strict && u.args > 0 => {
                    self.best = row.swap_remove(1);
                    return Ok(());
                }
                None => {}
            }
        }
        if u.strict && self.best.is_null() {
            return Ok(());
        }
        row[0] = std::mem::replace(&mut self.best, Value::Null);
        self.best = eval(&u.transition, &row, cx)?.into_owned();
        Ok(())
    }

    #[inline(never)]
    fn finish_user(&self, u: &UserAggregate, cx: Subqueries) -> Result<Value> {
        let state = match &u.init {
            Some(e) if self.count == 0 => eval(e, &[], cx)?.into_owned(),
            _ => self.best.clone(),
        };
        match &u.finish {
            Some(f) => Ok(eval(f, &[state], cx)?.into_owned()),
            None => Ok(state),
        }
    }

    fn moments(&mut self) -> &mut super::stats::Moments {
        if !matches!(self.extra.as_deref(), Some(AggExtra::Moments(_))) {
            self.extra = Some(Box::new(AggExtra::Moments(Default::default())));
        }
        let Some(AggExtra::Moments(m)) = self.extra.as_deref_mut() else { unreachable!() };
        m
    }

    fn push_jsonb(&mut self, key: String, val: Tree) {
        let list = match self.extra.as_deref_mut() {
            Some(AggExtra::Jsonb(v)) => v,
            _ => {
                self.extra = Some(Box::new(AggExtra::Jsonb(Vec::new())));
                let Some(AggExtra::Jsonb(v)) = self.extra.as_deref_mut() else { unreachable!() };
                v
            }
        };
        list.push((key, val));
    }

    fn push_json(&mut self, key: String, val: String) {
        let list = match self.extra.as_deref_mut() {
            Some(AggExtra::Json(v)) => v,
            _ => {
                self.extra = Some(Box::new(AggExtra::Json(Vec::new())));
                let Some(AggExtra::Json(v)) = self.extra.as_deref_mut() else { unreachable!() };
                v
            }
        };
        list.push((key, val));
    }

    /// Cofa `add` (okno przesunęło się dalej). `false` = nie da się, trzeba policzyć od nowa:
    /// min/max nie pamiętają poprzednich wartości, a NUMERIC pamiętałby za dużą skalę.
    pub fn remove(&mut self, a: &Aggregate, row: &[Value], cx: Subqueries) -> Result<bool> {
        if let Some(f) = &a.filter
            && eval_bool(f, row, cx)? != Some(true)
        {
            return Ok(true);
        }
        if a.order_sensitive() {
            return Ok(false);
        }
        let Some(arg) = &a.arg else {
            self.count -= 1;
            return Ok(true);
        };
        let v = eval(arg, row, cx)?;
        if v.is_null() {
            return Ok(true);
        }
        match (a.kind, v.as_i64()) {
            (AggKind::Count, _) => {}
            (AggKind::Sum(_) | AggKind::Avg(_), _) if let Value::Interval(i) = &*v => {
                if !i.is_finite() {
                    return Ok(false); // nieskończoności nie da się odjąć
                }
                self.best = Value::Interval(self.interval_sum().sub(i)?);
            }
            (AggKind::Sum(_) | AggKind::Avg(_), Some(n)) => self.int -= i128::from(n),
            (AggKind::Sum(_), _) if let Value::Money(m) = &*v => self.int -= i128::from(m.0),
            (AggKind::Variance { .. }, Some(n)) => self.moments().remove(n)?,
            _ => return Ok(false),
        }
        self.count -= 1;
        Ok(true)
    }

    fn interval_sum(&self) -> Interval {
        match self.best {
            Value::Interval(i) => i,
            _ => Interval::default(),
        }
    }

    /// Kończy grupę w `GROUP BY`, sortując wcześniej zebrane wiersze przy `ORDER BY` wewnątrz agregatu.
    pub fn finish_group(mut self, a: &Aggregate, cx: Subqueries) -> Result<Value> {
        if matches!(self.extra.as_deref(), Some(AggExtra::Ordered(_))) {
            let Some(AggExtra::Ordered(mut rows)) = self.extra.take().map(|b| *b) else { unreachable!() };
            rows.sort_by(|x, y| compare_keys(&a.order, &x.0, &y.0));
            let mut inner = Accumulator::new(a);
            for (_, v1, v2) in rows {
                if a.arg.is_none() {
                    inner.count += 1;
                } else {
                    inner.add_values(a, Cow::Owned(v1), v2.map(Cow::Owned), cx)?;
                }
            }
            return inner.finish(a, cx);
        }
        self.finish(a, cx)
    }

    /// Kończy agregat z `WITHIN GROUP`; `direct` = jego argumenty z nawiasu, policzone dla tej grupy.
    fn finish_ordered(mut self, kind: OrderedSet, a: &Aggregate, direct: &[Value]) -> Result<Value> {
        let rows = match self.extra.take().map(|b| *b) {
            Some(AggExtra::Ordered(rows)) => rows.into_iter().map(|r| r.0).collect(),
            _ => Vec::new(),
        };
        orderedset::finish(kind, &a.order, rows, direct)
    }

    pub fn finish(&self, a: &Aggregate, cx: Subqueries) -> Result<Value> {
        if let Some(u) = &a.user {
            return self.finish_user(u, cx);
        }
        let count = Numeric::from(self.count);
        Ok(match a.kind {
            AggKind::Count => Value::BigInt(self.count),
            AggKind::Grouping => Value::Integer(0), // zwykłe GROUP BY; przy zestawach wpisuje go `finish_row`
            AggKind::Sum(_)
            | AggKind::Avg(_)
            | AggKind::JsonbAgg { .. }
            | AggKind::JsonbObjectAgg { .. }
            | AggKind::JsonAgg { .. }
            | AggKind::XmlAgg
            | AggKind::JsonObjectAgg { .. }
            | AggKind::StringAggText
            | AggKind::StringAggBytes
            | AggKind::ArrayAgg { .. }
                if self.count == 0 =>
            {
                Value::Null
            }
            AggKind::Regression(what) => match self.extra.as_deref() {
                Some(AggExtra::Pairs(p)) => p.finish(what),
                _ => super::stats::Pairs::default().finish(what),
            },
            AggKind::Variance { exact, sample, root } => match self.extra.as_deref() {
                Some(AggExtra::Moments(m)) => m.finish(self.count, exact, sample, root)?,
                _ => Value::Null,
            },
            AggKind::JsonbAgg { .. } => {
                let items = match self.extra.as_deref() {
                    Some(AggExtra::Jsonb(v)) => v.iter().map(|i| i.1.clone()).collect(),
                    _ => Vec::new(),
                };
                jsonfn::agg_array(items)
            }
            AggKind::JsonbObjectAgg { .. } => {
                let pairs = match self.extra.as_deref() {
                    Some(AggExtra::Jsonb(v)) => v.clone(),
                    _ => Vec::new(),
                };
                jsonfn::agg_object(pairs)
            }
            AggKind::XmlAgg => {
                let Some(AggExtra::Json(list)) = self.extra.as_deref() else { return Ok(Value::Null) };
                let text = if let [(_, one)] = &list[..] { one.clone() } else { super::xmlfn::concat(list.iter().map(|i| i.1.as_str())) };
                Value::Xml(super::xml::Xml::trusted(text))
            }
            AggKind::JsonAgg { array, .. } => {
                let items = match self.extra.as_deref() {
                    Some(AggExtra::Json(v)) => v.iter().map(|i| i.1.clone()).collect(),
                    _ => Vec::new(),
                };
                jsonfn::agg_json_array(items, array)
            }
            AggKind::JsonObjectAgg { .. } => {
                let pairs = match self.extra.as_deref() {
                    Some(AggExtra::Json(v)) => v.clone(),
                    _ => Vec::new(),
                };
                jsonfn::agg_json_object(pairs)
            }
            AggKind::RangeAgg(kind) => match self.extra.as_deref() {
                Some(AggExtra::Ranges(list)) => super::range::Multirange::new(kind, list.clone())?.into(),
                _ => Value::Null,
            },
            AggKind::StringAggText => {
                let s = match self.extra.as_deref() {
                    Some(AggExtra::Text(s)) => s.clone(),
                    _ => String::new(),
                };
                Value::Text(s)
            }
            AggKind::StringAggBytes => {
                let b = match self.extra.as_deref() {
                    Some(AggExtra::Bytes(b)) => b.clone(),
                    _ => Vec::new(),
                };
                Value::Bytea(b)
            }
            AggKind::Sum(DataType::Vector(_) | DataType::HalfVec(_)) => self.best.clone(),
            AggKind::Avg(t @ (DataType::Vector(_) | DataType::HalfVec(_))) => vecfn::agg_avg_finish(&self.best, self.count, t)?,
            AggKind::Sum(DataType::Interval(..)) => Value::Interval(self.interval_sum()),
            AggKind::Avg(DataType::Interval(..)) => Value::Interval(self.interval_sum().div(self.count as f64)?),
            AggKind::Sum(DataType::Double) => Value::Double(self.float),
            AggKind::Sum(DataType::Real) => Value::Real(self.float as f32),
            AggKind::Avg(DataType::Double) => Value::Double(self.float / self.count as f64),
            AggKind::Sum(DataType::Money) => Value::Money(super::money::Money(self.int.try_into().map_err(|_| out_of_range(DataType::Money))?)),
            AggKind::Sum(DataType::BigInt) => {
                Value::BigInt(self.int.try_into().map_err(|_| out_of_range(DataType::BigInt))?)
            }
            AggKind::Sum(_) => Value::Numeric(self.exact.add(&self.int.into())?),
            AggKind::Avg(_) => {
                let sum = self.exact.add(&self.int.into())?;
                Value::Numeric(sum.div(&count).unwrap_or(Ok(sum))?)
            }
            AggKind::ArrayAgg { elem, array: false, distinct: true }
                if a.order.is_empty() && elem.require(true).is_ok() =>
            {
                match &self.best {
                    Value::Array(arr) => Value::from(arr.sort_with(false, false, &a.collation)),
                    v => v.clone(),
                }
            }
            _ => self.best.clone(),
        })
    }
}
