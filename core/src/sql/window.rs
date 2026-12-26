//! Funkcje okna: `row_number() OVER (PARTITION BY ... ORDER BY ...)` i podobne.
//!
//! Zwykły agregat skleja grupę w jeden wiersz. Funkcja okna zostawia wszystkie wiersze i do
//! każdego dopisuje kolumnę policzoną z jego sąsiadów (numer w grupie, suma narastająca...).

use std::borrow::Cow;
use std::cmp::Ordering;
use std::iter::Chain;
use std::ops::Range;

use super::ast::{BinOp, Exclude, Expr, FrameEdge, FrameMode, Name, Over};
use super::collation::Derivation;
use super::expand;
use super::orderedset;
use super::expr::{Aggregate, Binder, Bound, Subqueries, Ty, Typed, coerce, common_type, output};
use super::plan::{SortKey, row_count};
use super::run::{self, Accumulator, Cx, compare_keys};
use super::types::{DataType, Value, cast, compare};
use crate::error::{Result, sql_err, sql_err_at, no_match};
use crate::interrupt;

#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    func: WindowFunc,
    pub args: Vec<Bound>,
    /// Najpierw kolumny PARTITION BY, za nimi ORDER BY.
    pub sort: Vec<SortKey>,
    partition: usize,
    frame: Frame,
}

#[derive(Debug, Clone, PartialEq)]
enum WindowFunc {
    RowNumber,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
    Ntile,
    Lag,
    Lead,
    FirstValue,
    LastValue,
    NthValue,
    /// Argument agregatu jest w środku, nie w `args`.
    Aggregate(Box<Aggregate>),
}

/// Które wiersze partycji widzi funkcja liczona dla danego wiersza.
#[derive(Debug, Clone, PartialEq)]
struct Frame {
    /// ROWS liczy wiersze; RANGE wartości ORDER BY; GROUPS grupy wierszy równych według ORDER BY.
    mode: FrameMode,
    start: Edge,
    end: Edge,
    exclude: Exclude,
}

/// Wiersze ramki po `EXCLUDE`: to, co zostaje przed wyciętym miejscem, bieżący wiersz (`TIES`) i reszta.
type Left = Chain<Chain<Range<usize>, Range<usize>>, Range<usize>>;

#[derive(Debug, Clone, PartialEq)]
enum Edge {
    First,
    Before(Bound),
    Current,
    After(Bound),
    Last,
}

impl Window {
    pub fn exprs(&mut self) -> impl Iterator<Item = &mut Bound> {
        let [arg, arg2, filter] = match &mut self.func {
            WindowFunc::Aggregate(a) => [a.arg.as_mut(), a.arg2.as_mut(), a.filter.as_mut()],
            _ => [None, None, None],
        };
        self.args
            .iter_mut()
            .chain([arg, arg2, filter].into_iter().flatten())
            .chain(self.sort.iter_mut().map(|s| &mut s.expr))
    }
}

pub fn is_window_function(name: &str) -> bool {
    function(name).is_some()
}

fn function(name: &str) -> Option<WindowFunc> {
    Some(match name {
        "row_number" => WindowFunc::RowNumber,
        "rank" => WindowFunc::Rank,
        "dense_rank" => WindowFunc::DenseRank,
        "percent_rank" => WindowFunc::PercentRank,
        "cume_dist" => WindowFunc::CumeDist,
        "ntile" => WindowFunc::Ntile,
        "lag" => WindowFunc::Lag,
        "lead" => WindowFunc::Lead,
        "first_value" => WindowFunc::FirstValue,
        "last_value" => WindowFunc::LastValue,
        "nth_value" => WindowFunc::NthValue,
        _ => return None,
    })
}

// ---------------------------------------------------------------- analiza

impl Binder<'_> {
    /// Wywołanie z OVER.
    pub fn window(&self, call: &Expr, over: &Over, pos: usize) -> Result<Typed> {
        let list = self.windows.map_err(|code| sql_err(code, "window functions are not allowed here"))?;
        let Expr::Call { schema, name, args, star, distinct, variadic, agg, .. } = call else {
            return Err(sql_err("XX000", "OVER without a function"));
        };
        let foreign = schema.as_ref().filter(|s| s.text != "pg_catalog");
        let user = if foreign.is_some() || !super::routine::is_builtin(name) {
            if *distinct {
                return Err(sql_err("0A000", "DISTINCT is not implemented for window functions"));
            }
            let inner = Binder { windows: Err("42P20"), srfs: Err(expand::IN_WINDOW), ..*self };
            inner.user_aggregate(schema.as_ref(), name, args, *star, false, *variadic, agg.as_deref().filter(|s| !s.within), pos)?
        } else {
            None
        };
        if let Some(s) = foreign.filter(|_| user.is_none()) {
            let msg = format!("OVER specified, but {}.{} is not a window function nor an aggregate function", s.text, name);
            return Err(sql_err("42809", msg));
        }
        if agg.as_ref().is_some_and(|s| s.within) {
            return Err(sql_err("0A000", format!("OVER is not supported for ordered-set aggregate {name}")));
        }
        if orderedset::needs_within(name, args.len()) {
            return Err(orderedset::within_required(name));
        }
        if *variadic && user.is_none() {
            return Err(crate::error::no_match(format!("window function {name} does not support VARIADIC")));
        }
        // agregaty wolno mieszać z oknami (okno działa na wyniku GROUP BY), okna w oknie – nie
        let inner = Binder { windows: Err("42P20"), srfs: Err(expand::IN_WINDOW), ..*self };
        if *distinct {
            return Err(sql_err("0A000", "DISTINCT is not implemented for window functions"));
        }
        let has_filter = agg.as_ref().is_some_and(|s| s.filter.is_some());
        let has_order = agg.as_ref().is_some_and(|s| !s.order.is_empty());
        let (func, args, ty, deriv) = match function(name) {
            Some(_) if *star => return Err(sql_err("42809", format!("{name}(*) specified, but {name} is not an aggregate function"))),
            Some(_) if has_order => return Err(sql_err("0A000", "aggregate ORDER BY is not implemented for window functions")),
            Some(_) if has_filter => return Err(sql_err("0A000", "FILTER is not implemented for non-aggregate window functions")),
            Some(f) => inner.window_args(f, name, args)?,
            None if let Some((a, ty)) = user => {
                if has_order {
                    return Err(sql_err("0A000", "aggregate ORDER BY is not implemented for window functions"));
                }
                let deriv = a.deriv.clone();
                (WindowFunc::Aggregate(Box::new(a)), Vec::new(), Ty::Is(ty), deriv)
            }
            None if super::expr::is_aggregate(name) => {
                if has_order {
                    return Err(sql_err("0A000", "aggregate ORDER BY is not implemented for window functions"));
                }
                let (a, ty) = inner.aggregate_of(name, args, *star, false, agg.as_deref())?;
                let deriv = a.deriv.clone();
                (WindowFunc::Aggregate(Box::new(a)), Vec::new(), Ty::Is(ty), deriv)
            }
            None => {
                let msg = format!("OVER specified, but {name} is not a window function nor an aggregate function");
                return Err(sql_err("42809", msg));
            }
        };
        let over = inherited(over, self.named_windows)?;
        let (sort, partition, frame) = inner.over(&over, pos)?;
        let window = Window { func, args, sort, partition, frame };
        let mut list = list.borrow_mut();
        let i = list.iter().position(|w| *w == window).unwrap_or_else(|| {
            list.push(window);
            list.len() - 1
        });
        Ok((Bound::Window(i), ty, deriv))
    }

    /// Sprawdza definicje z klauzuli WINDOW, także nieużyte.
    pub fn check_named_windows(&self) -> Result<()> {
        let inner = Binder { windows: Err("42P20"), srfs: Err(expand::IN_WINDOW), ..*self };
        for (i, (name, over)) in self.named_windows.iter().enumerate() {
            if self.named_windows[..i].iter().any(|w| w.0.text == name.text) {
                return Err(sql_err_at("42P20", format!("window \"{}\" is already defined", name.text), name.pos));
            }
            // widać tylko okna zdefiniowane wcześniej
            inner.over(&*inherited(over, &self.named_windows[..i])?, name.pos)?;
        }
        Ok(())
    }

    fn window_args(&self, f: WindowFunc, name: &str, args: &[Expr]) -> Result<(WindowFunc, Vec<Bound>, Ty, Derivation)> {
        let mut bound = args.iter().map(|a| self.bind(a)).collect::<Result<Vec<_>>>()?;
        let types: Vec<_> = bound.iter().map(|a| a.1.name()).collect();
        let missing = format!("function {name}({}) does not exist", types.join(", "));
        let missing = || no_match(missing.clone());
        let int = |e: Typed| match coerce(e, DataType::Integer)? {
            (e, Ty::Is(DataType::SmallInt | DataType::Integer), _) => Ok(e),
            _ => Err(missing()),
        };
        let (args, ty, deriv) = match (&f, bound.len()) {
            (WindowFunc::RowNumber | WindowFunc::Rank | WindowFunc::DenseRank, 0) => (vec![], DataType::BigInt, Derivation::None),
            (WindowFunc::PercentRank | WindowFunc::CumeDist, 0) => (vec![], DataType::Double, Derivation::None),
            (WindowFunc::Ntile, 1) => (vec![int(bound.remove(0))?], DataType::Integer, Derivation::None),
            (WindowFunc::FirstValue | WindowFunc::LastValue, 1) => {
                let (e, t, d) = super::expr::output_with_derivation(bound.remove(0))?;
                (vec![e], t, d)
            }
            (WindowFunc::NthValue, 2) => {
                let n = int(bound.remove(1))?;
                let (e, t, d) = super::expr::output_with_derivation(bound.remove(0))?;
                (vec![e, n], t, d)
            }
            (WindowFunc::Lag | WindowFunc::Lead, 1..=3) => {
                let default = (bound.len() == 3).then(|| bound.remove(2));
                let offset = if bound.len() == 2 { int(bound.remove(1))? } else { Bound::Const(Value::Integer(1)) };
                let (mut values, t, d) = common_type(bound.into_iter().chain(default).collect(), name)?;
                values.insert(1, offset);
                (values, t, d)
            }
            _ => return Err(missing()),
        };
        Ok((f, args, Ty::Is(ty), deriv))
    }

    fn over(&self, o: &Over, pos: usize) -> Result<(Vec<SortKey>, usize, Frame)> {
        let mut sort = Vec::new();
        for e in &o.partition {
            let (expr, ty, d) = self.output_with_derivation(e)?;
            ty.require(false)?;
            let collation = d.resolve("PARTITION BY")?;
            sort.push(SortKey { expr, desc: false, nulls_first: false, collation });
        }
        let mut order_ty = None;
        for i in &o.order {
            let (expr, ty, d) = self.output_with_derivation(&i.expr)?;
            ty.require(true)?;
            if order_ty.is_none() {
                order_ty = Some(ty);
            }
            let collation = d.resolve("ORDER BY")?;
            sort.push(SortKey { expr, desc: i.desc, nulls_first: i.nulls_first, collation });
        }
        let Some(f) = &o.frame else {
            return Ok((sort, o.partition.len(), Frame { mode: FrameMode::Range, start: Edge::First, end: Edge::Current, exclude: Exclude::Nothing }));
        };
        let wrong = match (&f.start, &f.end) {
            (FrameEdge::Last, _) => Some("frame start cannot be UNBOUNDED FOLLOWING"),
            (_, FrameEdge::First) => Some("frame end cannot be UNBOUNDED PRECEDING"),
            (FrameEdge::Current, FrameEdge::Before(_)) => Some("frame starting from current row cannot have preceding rows"),
            (FrameEdge::After(_), FrameEdge::Before(_) | FrameEdge::Current) => {
                Some("frame starting from following row cannot have preceding rows")
            }
            _ => None,
        };
        if let Some(msg) = wrong {
            return Err(sql_err_at("42P20", msg, pos));
        }
        let has_offset = matches!(&f.start, FrameEdge::Before(_) | FrameEdge::After(_))
            || matches!(&f.end, FrameEdge::Before(_) | FrameEdge::After(_));
        if f.mode == FrameMode::Range && has_offset && sort.len() - o.partition.len() != 1 {
            return Err(sql_err_at("42P20", "RANGE with offset PRECEDING/FOLLOWING requires exactly one ORDER BY column", pos));
        }
        let counts = Binder { reusable: self.reusable, ..Binder::plain(self.params, self.now, None) };
        let offset = |n: &Expr| -> Result<Bound> {
            if f.mode == FrameMode::Range {
                let offset = counts.bind(n).map_err(|err| match err {
                    crate::error::Error::Sql(s) if s.code == "42703" => {
                        sql_err("42P10", "argument of RANGE offset must not contain variables")
                    }
                    err => err,
                })?;
                range_offset(order_ty.expect("exactly one ORDER BY column"), offset)
            } else {
                row_count(&counts, Some(n), "ROWS")?.ok_or_else(|| null_offset("frame"))
            }
        };
        let edge = |e: &FrameEdge| {
            Ok::<_, crate::error::Error>(match e {
                FrameEdge::First => Edge::First,
                FrameEdge::Before(n) => Edge::Before(offset(n)?),
                FrameEdge::Current => Edge::Current,
                FrameEdge::After(n) => Edge::After(offset(n)?),
                FrameEdge::Last => Edge::Last,
            })
        };
        Ok((sort, o.partition.len(), Frame { mode: f.mode, start: edge(&f.start)?, end: edge(&f.end)?, exclude: f.exclude }))
    }
}

/// Okno z podziałem i porządkiem przejętymi z okna o podanej nazwie (`OVER w`, `OVER (w ORDER BY ...)`, `WINDOW b AS (a ...)`).
/// `known` = okna, do których wolno się odwołać; zasady i komunikaty jak w PostgreSQL.
fn inherited<'o>(over: &'o Over, known: &'o [(Name, Over)]) -> Result<Cow<'o, Over>> {
    let find = |n: &Name| {
        let i = known.iter().position(|w| w.0.text == n.text);
        let i = i.ok_or_else(|| sql_err_at("42704", format!("window \"{}\" does not exist", n.text), n.pos))?;
        inherited(&known[i].1, &known[..i])
    };
    if let Some(n) = &over.name {
        return find(n);
    }
    let Some(n) = &over.base else { return Ok(Cow::Borrowed(over)) };
    let base = find(n)?;
    let wrong = |what: &str| Err(sql_err_at("42P20", format!("cannot override {what} clause of window \"{}\"", n.text), n.pos));
    if !over.partition.is_empty() {
        return wrong("PARTITION BY");
    }
    if !over.order.is_empty() && !base.order.is_empty() {
        return wrong("ORDER BY");
    }
    if base.frame.is_some() {
        let e = sql_err_at("42P20", format!("cannot copy window \"{}\" because it has a frame clause", n.text), n.pos);
        return Err(match over.order.is_empty() && over.frame.is_none() {
            true => e.with_hint("Omit the parentheses in this OVER clause."),
            false => e,
        });
    }
    let base = base.into_owned();
    let order = if over.order.is_empty() { base.order } else { over.order.clone() };
    Ok(Cow::Owned(Over { name: None, base: None, partition: base.partition, order, frame: over.frame.clone() }))
}

fn null_offset(which: &str) -> crate::error::Error {
    sql_err("22004", format!("{which} offset must not be null"))
}

/// Przesunięcie ramki RANGE dla kolumny ORDER BY typu `column`: te same pary typów co funkcje `in_range` w PostgreSQL.
/// Liczby zostają w swoim typie, zamienia je dopiero [`Limit::new`].
fn range_offset(column: DataType, (offset, ty, _): Typed) -> Result<Bound> {
    let message = "RANGE with offset PRECEDING/FOLLOWING is not supported for column type";
    let target = match column {
        DataType::SmallInt | DataType::Integer | DataType::BigInt => column,
        DataType::Real | DataType::Double => DataType::Double,
        DataType::Numeric(_) => DataType::Numeric(None),
        DataType::Date | DataType::Time(_) | DataType::TimeTz(_) | DataType::Timestamp(_) | DataType::Timestamptz(_) | DataType::Interval(..) => {
            DataType::Interval(super::interval::IntervalFields::All, None)
        }
        t => {
            let name = if t.is_string() && !matches!(t, DataType::Char(_)) { "text" } else { t.base_name() };
            return Err(sql_err("0A000", format!("{message} {name}")));
        }
    };
    let (e, t) = output(coerce(super::expr::typed(offset, ty), target)?)?;
    let fits = match target {
        DataType::Double => t.is_number(),
        DataType::Numeric(_) => t.is_int() || matches!(t, DataType::Numeric(_)),
        DataType::Interval(..) => matches!(t, DataType::Interval(..)),
        _ => t.is_int(),
    };
    if !fits {
        let msg = format!("{message} {} and offset type {}", column.shown(), t.shown());
        return Err(sql_err("0A000", msg).with_hint("Cast the offset value to an appropriate type."));
    }
    Ok(e)
}

/// Wartość ORDER BY w postaci, w której liczy się granice RANGE.
enum Limit {
    /// Liczby całkowite i `time` (mikrosekundy): w i128 suma nigdy się nie przepełnia ani nie zawija o północy.
    Int(i128),
    Float(f64),
    /// `timetz`: chwila doby w UTC i strefa.
    Clock(i128, i32),
    /// `numeric`, interwały i chwile (`date` jako `timestamp`).
    Value(Value),
}

impl Limit {
    fn new(v: &Value) -> Result<Limit> {
        Ok(match v {
            Value::Time(us) => Limit::Int((*us).into()),
            Value::TimeTz(t) => {
                let (utc, west) = t.order();
                Limit::Clock(utc.into(), west)
            }
            Value::Real(_) | Value::Double(_) => Limit::Float(v.as_f64().unwrap_or(f64::NAN)),
            Value::Date(_) => Limit::Value(cast(v.clone(), DataType::Timestamp(6), false)?),
            _ => match v.as_i64() {
                Some(n) => Limit::Int(n.into()),
                None => Limit::Value(v.clone()),
            },
        })
    }

    /// Wartość przesunięta o `offset`. Granicę spełniają wartości nie większe (`less`) albo nie mniejsze od niej.
    fn shift(&self, offset: &Value, add: bool, less: bool) -> Result<Limit> {
        Ok(match self {
            Limit::Int(n) => {
                let by = match offset {
                    Value::Interval(i) => i.micros(), // `time` pomija miesiące i dni
                    o => o.as_i64().unwrap_or_default(),
                };
                Limit::Int(if add { n + i128::from(by) } else { n - i128::from(by) })
            }
            Limit::Clock(utc, west) => {
                let by = if let Value::Interval(i) = offset { i.micros().into() } else { 0 };
                Limit::Clock(if add { utc + by } else { utc - by }, *west)
            }
            Limit::Float(x) => {
                let by = offset.as_f64().unwrap_or(f64::NAN);
                // `-Infinity + Infinity`: w zasięgu jest wszystko, jak w PostgreSQL (NaN jest największe)
                Limit::Float(match if add { x + by } else { x - by } {
                    _ if by.is_infinite() && x.is_infinite() && (*x > 0.0) != add => if less { f64::INFINITY } else { f64::NEG_INFINITY },
                    sum => sum,
                })
            }
            Limit::Value(v) => {
                let up = |v: &Value| match v {
                    Value::Numeric(n) if n.is_infinite() => Some(!n.is_negative()),
                    Value::Interval(i) if !i.is_finite() => Some(i.months() > 0),
                    v => v.as_moment().filter(|us| !super::datetime::is_finite(*us)).map(|us| us > 0),
                };
                // przeciwne nieskończoności: w zasięgu jest wszystko, jak przy liczbach zmiennoprzecinkowych
                if let (Some(from), Some(_)) = (up(v), up(offset))
                    && from != add
                {
                    return Ok(Limit::Value(match v {
                        Value::Timestamptz(_) => Value::Timestamptz(super::datetime::infinity(!less)),
                        Value::Timestamp(_) => Value::Timestamp(super::datetime::infinity(!less)),
                        _ => Value::Numeric(super::numeric::Numeric::infinity(!less)),
                    }));
                }
                let t = match v {
                    Value::Timestamptz(_) => DataType::Timestamptz(6),
                    Value::Timestamp(_) => DataType::Timestamp(6),
                    _ => DataType::Numeric(None),
                };
                Limit::Value(super::expr::exact_math(if add { BinOp::Add } else { BinOp::Sub }, t, v, offset)?)
            }
        })
    }

    fn cmp(&self, other: &Limit) -> Ordering {
        match (self, other) {
            (Limit::Int(a), Limit::Int(b)) => a.cmp(b),
            (Limit::Clock(a, za), Limit::Clock(b, zb)) => (a, za).cmp(&(b, zb)),
            (Limit::Float(a), Limit::Float(b)) => compare(&Value::Double(*a), &Value::Double(*b)),
            (Limit::Value(a), Limit::Value(b)) => compare(a, b),
            _ => unreachable!("one column has one type"),
        }
    }
}

/// Pierwszy wiersz, od którego zaczyna się (`is_from`) albo przed którym kończy się ramka RANGE z granicą `bound`.
/// Wartości są posortowane rosnąco (desc=false) albo malejąco (desc=true).
fn range_search(vals: &[Limit], bound: &Limit, desc: bool, is_from: bool) -> usize {
    let order = |x: &Limit| if desc { bound.cmp(x) } else { x.cmp(bound) };
    vals.partition_point(|x| if is_from { order(x) == Ordering::Less } else { order(x) != Ordering::Greater })
}

// ---------------------------------------------------------------- wykonanie

/// Rodzaj brzegu ramki (przesunięcie liczone osobno, zależnie od trybu).
#[derive(Clone, Copy, PartialEq)]
enum At {
    First,
    Before,
    Current,
    After,
    Last,
}

fn edge(e: &Edge) -> At {
    match e {
        Edge::First => At::First,
        Edge::Before(_) => At::Before,
        Edge::Current => At::Current,
        Edge::After(_) => At::After,
        Edge::Last => At::Last,
    }
}

/// Dopisuje do wierszy (o szerokości `width`) po jednej kolumnie na każdą funkcję okna.
pub fn run(windows: &[Window], width: usize, mut rows: Vec<Vec<Value>>, cx: &Cx) -> Result<Vec<Vec<Value>>> {
    rows.iter_mut().for_each(|r| r.resize(width + windows.len(), Value::Null));
    let mut done = vec![false; windows.len()];
    for first in 0..windows.len() {
        if done[first] {
            continue;
        }
        // funkcje o tym samym podziale i porządku korzystają z jednego sortowania
        let (sort, partition) = (&windows[first].sort, windows[first].partition);
        let mut keyed = Vec::with_capacity(rows.len());
        for row in rows {
            keyed.push((run::project(sort.iter().map(|s| &s.expr), &row, Some(cx))?, row));
        }
        keyed.sort_by(|a, b| compare_keys(sort, &a.0, &b.0));
        let (keys, sorted): (Vec<_>, Vec<_>) = keyed.into_iter().unzip();
        rows = sorted;
        let same = |a: usize, b: usize, n: usize| compare_keys(&sort[..n], &keys[a], &keys[b]) == Ordering::Equal;
        let mut start = 0;
        while start < rows.len() {
            let end = (start + 1..rows.len()).find(|i| !same(start, *i, partition)).unwrap_or(rows.len());
            // dla każdego wiersza: zakres wierszy równych mu według ORDER BY
            let mut peers: Vec<Range<usize>> = Vec::with_capacity(end - start);
            while peers.len() < end - start {
                let from = peers.len();
                let to = (from + 1..end - start).find(|i| !same(start + from, start + i, sort.len())).unwrap_or(end - start);
                peers.resize(to, from..to);
            }
            for (i, w) in windows.iter().enumerate().skip(first) {
                if w.sort == *sort && w.partition == partition {
                    done[i] = true;
                    let part = Partition { rows: &rows[start..end], peers: &peers, cx, sort, partition };
                    let values = part.values(w)?;
                    rows[start..end].iter_mut().zip(values).for_each(|(r, v)| r[width + i] = v);
                }
            }
            start = end;
        }
    }
    Ok(rows)
}

struct Partition<'a, 'c> {
    rows: &'a [Vec<Value>],
    peers: &'a [Range<usize>],
    cx: &'a Cx<'c>,
    sort: &'a [SortKey],
    partition: usize,
}

impl Partition<'_, '_> {
    fn eval(&self, e: &Bound, row: usize) -> Result<Value> {
        Ok(super::expr::eval(e, &self.rows[row], Some(self.cx))?.into_owned())
    }

    /// Zakres wierszy ramki dla wiersza `i`, zależnie od trybu (ROWS/RANGE/GROUPS).
    fn frame_fn(&self, w: &Window, start: At, end: At) -> Result<Box<dyn Fn(usize) -> Range<usize> + '_>> {
        let len = self.rows.len();
        match w.frame.mode {
            FrameMode::Rows => {
                let s = self.count_offset(&w.frame.start, "frame starting")?;
                let e = self.count_offset(&w.frame.end, "frame ending")?;
                Ok(Box::new(move |i| {
                    let from = match start {
                        At::First => 0,
                        At::Before => i.saturating_sub(s),
                        At::Current => i,
                        At::After => i.saturating_add(s).min(len),
                        At::Last => len,
                    };
                    let to = match end {
                        At::First => 0,
                        At::Before => (i + 1).saturating_sub(e),
                        At::Current => i + 1,
                        At::After => (i + 1).saturating_add(e).min(len),
                        At::Last => len,
                    };
                    from..to.max(from)
                }))
            }
            FrameMode::Groups => {
                let s = self.count_offset(&w.frame.start, "frame starting")?;
                let e = self.count_offset(&w.frame.end, "frame ending")?;
                let (groups, group_of) = self.groups();
                let ng = groups.len();
                Ok(Box::new(move |i| {
                    let g = group_of[i];
                    let from = match start {
                        At::First => 0,
                        At::Before => g.checked_sub(s).map_or(0, |x| groups[x].start),
                        At::Current => groups[g].start,
                        At::After => if g + s < ng { groups[g + s].start } else { len },
                        At::Last => len,
                    };
                    let to = match end {
                        At::First => 0,
                        At::Before => g.checked_sub(e).map_or(0, |x| groups[x].end),
                        At::Current => groups[g].end,
                        At::After => if g + e < ng { groups[g + e].end } else { len },
                        At::Last => len,
                    };
                    from..to.max(from)
                }))
            }
            FrameMode::Range => {
                let has_offset = matches!(start, At::Before | At::After) || matches!(end, At::Before | At::After);
                if has_offset {
                    return self.range_frame(w, start, end);
                }
                // tylko UNBOUNDED/CURRENT ROW: zakresy grup równych według ORDER BY
                let peers = self.peers;
                Ok(Box::new(move |i| {
                    let p = &peers[i];
                    let from = match start {
                        At::First => 0,
                        At::Current => p.start,
                        At::Last => len,
                        _ => unreachable!("RANGE without offset"),
                    };
                    let to = match end {
                        At::First => 0,
                        At::Current => p.end,
                        At::Last => len,
                        _ => unreachable!("RANGE without offset"),
                    };
                    from..to.max(from)
                }))
            }
        }
    }

    /// Wiersze ramki `f` wiersza `i` bez tych, które wyłącza `EXCLUDE`.
    fn left(&self, exclude: Exclude, i: usize, f: Range<usize>) -> Left {
        let peers = self.peers[i].clone();
        let (gone, own) = match exclude {
            Exclude::Nothing => return f.chain(0..0).chain(0..0),
            Exclude::CurrentRow => (i..i + 1, 0..0),
            Exclude::Group => (peers, 0..0),
            Exclude::Ties => (peers, if f.contains(&i) { i..i + 1 } else { 0..0 }),
        };
        (f.start..gone.start.min(f.end)).chain(own).chain(gone.end.max(f.start)..f.end)
    }

    /// Przesunięcie całkowite (ROWS/GROUPS): nieujemna liczba wierszy/grup.
    fn count_offset(&self, e: &Edge, which: &str) -> Result<usize> {
        match e {
            Edge::Before(b) | Edge::After(b) => {
                let n = run::row_count(Some(b), self.cx, &format!("{which} offset"), "22013")?
                    .ok_or_else(|| null_offset(which))?;
                Ok(usize::try_from(n).unwrap_or(usize::MAX))
            }
            _ => Ok(0),
        }
    }

    /// Przesunięcie wartościowe (RANGE): nieujemna liczba albo interwał.
    fn value_offset(&self, e: &Edge, which: &str, time: bool) -> Result<Option<Value>> {
        match e {
            Edge::Before(b) | Edge::After(b) => {
                let v = super::expr::eval(b, &[], Some(self.cx))?.into_owned();
                if v.is_null() {
                    return Err(null_offset(which));
                }
                let wrong = match &v {
                    Value::Interval(i) if time => i.micros() < 0,
                    Value::Interval(i) => i.span() < 0,
                    Value::Real(_) | Value::Double(_) => v.as_f64().is_some_and(|x| x < 0.0 || x.is_nan()),
                    _ => v.as_numeric().is_some_and(|n| n.is_negative() || n.is_nan()),
                };
                if wrong {
                    return Err(sql_err("22013", "invalid preceding or following size in window function"));
                }
                Ok(Some(v))
            }
            _ => Ok(None),
        }
    }

    /// Grupy wierszy równych według ORDER BY i indeks grupy każdego wiersza.
    fn groups(&self) -> (Vec<Range<usize>>, Vec<usize>) {
        let mut groups: Vec<Range<usize>> = Vec::new();
        let mut group_of = vec![0; self.rows.len()];
        for (i, p) in self.peers.iter().enumerate() {
            if groups.last() != Some(p) {
                groups.push(p.clone());
            }
            group_of[i] = groups.len() - 1;
        }
        (groups, group_of)
    }

    /// Ramka wartościowa RANGE: wiersze, których wartość ORDER BY mieści się w granicach
    /// wyznaczonych przez przesunięcia od wartości bieżącego wiersza.
    fn range_frame(&self, w: &Window, start: At, end: At) -> Result<Box<dyn Fn(usize) -> Range<usize> + '_>> {
        let len = self.rows.len();
        let key = &self.sort[self.partition];
        let desc = key.desc;
        let vals: Vec<Value> = (0..len).map(|j| self.eval(&key.expr, j)).collect::<Result<_>>()?;
        let time = vals.iter().any(|v| matches!(v, Value::Time(_) | Value::TimeTz(_)));
        let so = self.value_offset(&w.frame.start, "frame starting", time)?;
        let eo = self.value_offset(&w.frame.end, "frame ending", time)?;
        let nn_start = vals.iter().position(|v| !v.is_null()).unwrap_or(len);
        let nn_end = vals.iter().rposition(|v| !v.is_null()).map_or(nn_start, |p| p + 1);
        let limits = vals[nn_start..nn_end].iter().map(Limit::new).collect::<Result<Vec<_>>>()?;
        let mut ranges = Vec::with_capacity(len);
        for i in 0..len {
            interrupt::check()?;
            let v = &vals[i];
            let peers = &self.peers[i];
            let boundary = |at: At, off: &Option<Value>, is_from: bool| -> Result<usize> {
                Ok(match at {
                    At::First => 0,
                    At::Last => len,
                    At::Current => if is_from { peers.start } else { peers.end },
                    At::Before | At::After => {
                        // NULL nie porównuje się z przesunięciem: zostaje grupa równych (jak CURRENT ROW)
                        if v.is_null() {
                            if is_from { peers.start } else { peers.end }
                        } else {
                            let off = off.as_ref().ok_or_else(|| sql_err("XX000", "missing RANGE offset"))?;
                            let add = (at == At::After) != desc;
                            let bound = limits[i - nn_start].shift(off, add, is_from == desc)?;
                            nn_start + range_search(&limits, &bound, desc, is_from)
                        }
                    }
                })
            };
            let from = boundary(start, &so, true)?;
            let to = boundary(end, &eo, false)?;
            ranges.push(from..to.max(from));
        }
        Ok(Box::new(move |i| ranges[i].clone()))
    }

    fn values(&self, w: &Window) -> Result<Vec<Value>> {
        let len = self.rows.len();
        let (start, end) = (edge(&w.frame.start), edge(&w.frame.end));
        let frame = self.frame_fn(w, start, end)?;
        if let WindowFunc::Aggregate(a) = &w.func {
            if w.frame.exclude != Exclude::Nothing {
                return self.aggregate_left(a, w.frame.exclude, frame);
            }
            return self.aggregate(a, start, end, frame);
        }
        let mut dense = 0;
        let mut tiles = None;
        let frame = |i| self.left(w.frame.exclude, i, frame(i));
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            interrupt::check()?;
            let peers = &self.peers[i];
            let value_at = |row: Option<usize>| row.map_or(Ok(Value::Null), |r| self.eval(&w.args[0], r));
            out.push(match &w.func {
                WindowFunc::RowNumber => Value::BigInt(i as i64 + 1),
                WindowFunc::Rank => Value::BigInt(peers.start as i64 + 1),
                WindowFunc::DenseRank => {
                    dense += i64::from(peers.start == i);
                    Value::BigInt(dense)
                }
                WindowFunc::PercentRank => Value::Double(if len > 1 { peers.start as f64 / (len - 1) as f64 } else { 0.0 }),
                WindowFunc::CumeDist => Value::Double(peers.end as f64 / len as f64),
                WindowFunc::Ntile => {
                    // liczba części jest brana z pierwszego wiersza partycji
                    let n = match tiles {
                        Some(n) => n,
                        None => *tiles.insert(self.eval(&w.args[0], 0)?.as_i64()),
                    };
                    match n.map(usize::try_from) {
                        None => Value::Null,
                        Some(Err(_) | Ok(0)) => return Err(sql_err("22014", "argument of ntile must be greater than zero")),
                        Some(Ok(n)) => {
                            // pierwsze `extra` części ma o jeden wiersz więcej
                            let (size, extra) = (len / n, len % n);
                            let big = extra * (size + 1);
                            let tile = if i < big { i / (size + 1) } else { extra + (i - big) / size };
                            Value::Integer(tile as i32 + 1)
                        }
                    }
                }
                WindowFunc::Lag | WindowFunc::Lead => match self.eval(&w.args[1], i)?.as_i64() {
                    None => Value::Null,
                    Some(n) => {
                        let target = i as i64 + if w.func == WindowFunc::Lag { -n } else { n };
                        match (usize::try_from(target).ok().filter(|t| *t < len), w.args.get(2)) {
                            (None, Some(default)) => self.eval(default, i)?,
                            (target, _) => value_at(target)?,
                        }
                    }
                },
                WindowFunc::FirstValue => value_at(frame(i).next())?,
                WindowFunc::LastValue => value_at(frame(i).next_back())?,
                WindowFunc::NthValue => match self.eval(&w.args[1], i)?.as_i64() {
                    None => Value::Null,
                    Some(n @ 1..) => value_at(frame(i).nth(n as usize - 1))?,
                    Some(_) => return Err(sql_err("22016", "argument of nth_value must be greater than zero")),
                },
                WindowFunc::Aggregate(_) => unreachable!("handled above"),
            });
        }
        Ok(out)
    }

    /// Agregat przy `EXCLUDE`: ramki sąsiednich wierszy różnią się w środku, więc każda jest liczona od nowa (jak w PostgreSQL).
    fn aggregate_left(&self, a: &Aggregate, exclude: Exclude, frame: impl Fn(usize) -> Range<usize>) -> Result<Vec<Value>> {
        let mut out = Vec::with_capacity(self.rows.len());
        for i in 0..self.rows.len() {
            let mut acc = Accumulator::new(a);
            for r in self.left(exclude, i, frame(i)) {
                interrupt::check()?;
                acc.add(a, &self.rows[r], Some(self.cx))?;
            }
            out.push(acc.finish(a, Some(self.cx))?);
        }
        Ok(out)
    }

    /// Ramki kolejnych wierszy prawie się pokrywają, więc agregat jest przesuwany, a nie liczony
    /// od nowa: dokładamy nowe wiersze i odejmujemy te, które wypadły (gdy się da).
    fn aggregate(&self, a: &Aggregate, start: At, end: At, frame: impl Fn(usize) -> Range<usize>) -> Result<Vec<Value>> {
        let len = self.rows.len();
        let mut out = vec![Value::Null; len];
        let mut acc = Accumulator::new(a);
        let mut seen = 0..0;
        let cx: Subqueries = Some(self.cx);
        // od końca: ramka tylko rośnie. Agregaty zależne od kolejności (DOUBLE, array_agg, jsonb_agg...) idą zwykłą drogą.
        if end == At::Last && start != At::First && !a.order_sensitive() {
            seen = len..len;
            for i in (0..len).rev() {
                interrupt::check()?;
                for r in (frame(i).start..seen.start).rev() {
                    acc.add(a, &self.rows[r], cx)?;
                }
                seen.start = frame(i).start;
                out[i] = acc.finish(a, cx)?;
            }
            return Ok(out);
        }
        for i in 0..len {
            interrupt::check()?;
            let f = frame(i);
            if i > 0 && f == seen {
                out[i] = out[i - 1].clone();
                continue;
            }
            let mut keep = f.start < seen.end || f.start == seen.start;
            let gone = seen.start..f.start.min(seen.end).max(seen.start);
            for row in &self.rows[gone] {
                keep = keep && acc.remove(a, row, cx)?;
            }
            if !keep {
                acc = Accumulator::new(a);
                seen = f.start..f.start;
            }
            for row in &self.rows[seen.end..f.end.max(seen.end)] {
                acc.add(a, row, cx)?;
            }
            seen = f;
            out[i] = acc.finish(a, cx)?;
        }
        Ok(out)
    }
}
