//! Funkcje okna: `row_number() OVER (PARTITION BY ... ORDER BY ...)` i podobne.
//!
//! Zwykły agregat skleja grupę w jeden wiersz. Funkcja okna zostawia wszystkie wiersze i do
//! każdego dopisuje kolumnę policzoną z jego sąsiadów (numer w grupie, suma narastająca...).

use std::cmp::Ordering;
use std::ops::Range;

use super::ast::{Expr, FrameEdge, Over};
use super::expr::{Aggregate, Binder, Bound, Subqueries, Ty, Typed, coerce, common_type, output};
use super::plan::{SortKey, row_count};
use super::run::{self, Accumulator, Cx, compare_keys};
use super::types::{DataType, Value};
use crate::error::{Result, sql_err, sql_err_at, no_match};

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
    Aggregate(Aggregate),
}

/// Które wiersze partycji widzi funkcja liczona dla danego wiersza.
#[derive(Debug, Clone, PartialEq)]
struct Frame {
    /// ROWS liczy wiersze; RANGE traktuje wiersze równe według ORDER BY jak jeden.
    rows: bool,
    start: Edge,
    end: Edge,
}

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
        let arg = match &mut self.func {
            WindowFunc::Aggregate(a) => a.arg.as_mut(),
            _ => None,
        };
        self.args.iter_mut().chain(arg).chain(self.sort.iter_mut().map(|s| &mut s.expr))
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
        let Expr::Call { name, args, star, distinct, variadic, .. } = call else {
            return Err(sql_err("XX000", "OVER without a function"));
        };
        if *variadic {
            return Err(crate::error::no_match(format!("window function {name} does not support VARIADIC")));
        }
        // agregaty wolno mieszać z oknami (okno działa na wyniku GROUP BY), okna w oknie – nie
        let inner = Binder { windows: Err("42P20"), ..*self };
        if *distinct {
            return Err(sql_err("0A000", "DISTINCT is not implemented for window functions"));
        }
        let (func, args, ty) = match function(name) {
            Some(_) if *star => return Err(sql_err("42809", format!("{name}(*) specified, but {name} is not an aggregate function"))),
            Some(f) => inner.window_args(f, name, args)?,
            None if super::expr::is_aggregate(name) => {
                let (a, ty) = inner.aggregate_of(name, args, *star, false)?;
                (WindowFunc::Aggregate(a), Vec::new(), Ty::Is(ty))
            }
            None => {
                let msg = format!("OVER specified, but {name} is not a window function nor an aggregate function");
                return Err(sql_err("42809", msg));
            }
        };
        let over = match &over.name {
            None => over,
            Some(n) => match self.named_windows.iter().find(|w| w.0.text == n.text) {
                Some((_, o)) => o,
                None => return Err(sql_err_at("42704", format!("window \"{}\" does not exist", n.text), n.pos)),
            },
        };
        let (sort, partition, frame) = inner.over(over, pos)?;
        let window = Window { func, args, sort, partition, frame };
        let mut list = list.borrow_mut();
        let i = list.iter().position(|w| *w == window).unwrap_or_else(|| {
            list.push(window);
            list.len() - 1
        });
        Ok((Bound::Window(i), ty))
    }

    /// Sprawdza definicje z klauzuli WINDOW, także nieużyte.
    pub fn check_named_windows(&self) -> Result<()> {
        let inner = Binder { windows: Err("42P20"), ..*self };
        for (i, (name, over)) in self.named_windows.iter().enumerate() {
            if self.named_windows[..i].iter().any(|w| w.0.text == name.text) {
                return Err(sql_err_at("42P20", format!("window \"{}\" is already defined", name.text), name.pos));
            }
            inner.over(over, name.pos)?;
        }
        Ok(())
    }

    fn window_args(&self, f: WindowFunc, name: &str, args: &[Expr]) -> Result<(WindowFunc, Vec<Bound>, Ty)> {
        let mut bound = args.iter().map(|a| self.bind(a)).collect::<Result<Vec<_>>>()?;
        let types: Vec<&str> = bound.iter().map(|a| a.1.name()).collect();
        let missing = format!("function {name}({}) does not exist", types.join(", "));
        let missing = || no_match(missing.clone());
        let int = |e: Typed| match coerce(e, DataType::Integer)? {
            (e, Ty::Is(DataType::SmallInt | DataType::Integer)) => Ok(e),
            _ => Err(missing()),
        };
        let (args, ty) = match (&f, bound.len()) {
            (WindowFunc::RowNumber | WindowFunc::Rank | WindowFunc::DenseRank, 0) => (vec![], DataType::BigInt),
            (WindowFunc::PercentRank | WindowFunc::CumeDist, 0) => (vec![], DataType::Double),
            (WindowFunc::Ntile, 1) => (vec![int(bound.remove(0))?], DataType::Integer),
            (WindowFunc::FirstValue | WindowFunc::LastValue, 1) => {
                let (e, t) = output(bound.remove(0))?;
                (vec![e], t)
            }
            (WindowFunc::NthValue, 2) => {
                let n = int(bound.remove(1))?;
                let (e, t) = output(bound.remove(0))?;
                (vec![e, n], t)
            }
            (WindowFunc::Lag | WindowFunc::Lead, 1..=3) => {
                let default = (bound.len() == 3).then(|| bound.remove(2));
                let offset = if bound.len() == 2 { int(bound.remove(1))? } else { Bound::Const(Value::Integer(1)) };
                let (mut values, t) = common_type(bound.into_iter().chain(default).collect(), name)?;
                values.insert(1, offset);
                (values, t)
            }
            _ => return Err(missing()),
        };
        Ok((f, args, Ty::Is(ty)))
    }

    fn over(&self, o: &Over, pos: usize) -> Result<(Vec<SortKey>, usize, Frame)> {
        let mut sort = Vec::new();
        for e in &o.partition {
            let (expr, ty) = self.output(e)?;
            ty.require(false)?;
            sort.push(SortKey { expr, desc: false, nulls_first: false });
        }
        for i in &o.order {
            let (expr, ty) = self.output(&i.expr)?;
            ty.require(true)?;
            sort.push(SortKey { expr, desc: i.desc, nulls_first: i.nulls_first });
        }
        let Some(f) = &o.frame else {
            return Ok((sort, o.partition.len(), Frame { rows: false, start: Edge::First, end: Edge::Current }));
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
        let counts = Binder { reusable: self.reusable, ..Binder::plain(self.params, self.now, None) };
        let edge = |e: &FrameEdge| {
            let count = |e| row_count(&counts, Some(e), "ROWS")?.ok_or_else(|| null_offset("frame"));
            Ok::<_, crate::error::Error>(match e {
                FrameEdge::First => Edge::First,
                FrameEdge::Before(n) => Edge::Before(count(n)?),
                FrameEdge::Current => Edge::Current,
                FrameEdge::After(n) => Edge::After(count(n)?),
                FrameEdge::Last => Edge::Last,
            })
        };
        Ok((sort, o.partition.len(), Frame { rows: f.rows, start: edge(&f.start)?, end: edge(&f.end)? }))
    }
}

fn null_offset(which: &str) -> crate::error::Error {
    sql_err("22004", format!("{which} offset must not be null"))
}

// ---------------------------------------------------------------- wykonanie

/// Brzeg ramki z policzonym przesunięciem.
#[derive(Clone, Copy, PartialEq)]
enum At {
    First,
    Before(usize),
    Current,
    After(usize),
    Last,
}

fn edge(e: &Edge, which: &str, cx: &Cx) -> Result<At> {
    let count = |e| {
        let n = run::row_count(Some(e), cx, &format!("{which} offset"), "22013")?.ok_or_else(|| null_offset(which))?;
        Ok::<_, crate::error::Error>(usize::try_from(n).unwrap_or(usize::MAX))
    };
    Ok(match e {
        Edge::First => At::First,
        Edge::Before(n) => At::Before(count(n)?),
        Edge::Current => At::Current,
        Edge::After(n) => At::After(count(n)?),
        Edge::Last => At::Last,
    })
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
                    let part = Partition { rows: &rows[start..end], peers: &peers, cx };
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
}

impl Partition<'_, '_> {
    fn eval(&self, e: &Bound, row: usize) -> Result<Value> {
        Ok(super::expr::eval(e, &self.rows[row], Some(self.cx))?.into_owned())
    }

    fn values(&self, w: &Window) -> Result<Vec<Value>> {
        let len = self.rows.len();
        let (start, end) = (edge(&w.frame.start, "frame starting", self.cx)?, edge(&w.frame.end, "frame ending", self.cx)?);
        let frame = |i: usize| {
            let peers = if w.frame.rows { i..i + 1 } else { self.peers[i].clone() };
            let from = match start {
                At::First => 0,
                At::Before(n) => i.saturating_sub(n),
                At::Current => peers.start,
                At::After(n) => i.saturating_add(n).min(len),
                At::Last => len,
            };
            let to = match end {
                At::First => 0,
                At::Before(n) => (i + 1).saturating_sub(n),
                At::Current => peers.end,
                At::After(n) => (i + 1).saturating_add(n).min(len),
                At::Last => len,
            };
            from..to.max(from)
        };
        if let WindowFunc::Aggregate(a) = &w.func {
            return self.aggregate(a, start, end, frame);
        }
        let mut dense = 0;
        let mut tiles = None;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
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
                for r in (frame(i).start..seen.start).rev() {
                    acc.add(a, &self.rows[r], cx)?;
                }
                seen.start = frame(i).start;
                out[i] = acc.finish(a.kind)?;
            }
            return Ok(out);
        }
        for i in 0..len {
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
            out[i] = acc.finish(a.kind)?;
        }
        Ok(out)
    }
}
