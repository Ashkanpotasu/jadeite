//! Funkcje zwracające wiersze w liście SELECT, GROUP BY i ORDER BY (0.8.0, 20e), jak węzeł `ProjectSet` w PostgreSQL.
//!
//! Wiersz wejściowy zamienia się w tyle wierszy, ile daje najdłuższa z funkcji; krótsze dopełnia NULL. Wyniki są kolumnami
//! za wierszem wejściowym, jak wyniki funkcji okna. Funkcja użyta w argumencie innej (`generate_series(1, unnest(a))`)
//! leży poziom niżej: najpierw powstają jej wiersze, a dopiero dla każdego z nich wiersze tej drugiej.
//!
//! To samo wywołanie w kilku miejscach zapytania to jedna funkcja ([`Bound::Srf`]). Moment liczenia zależy od miejsca:
//! w GROUP BY przed grupowaniem, w pozostałych na końcu (za oknami) – przed sortowaniem tylko wtedy, gdy ORDER BY od
//! niej zależy. W oknach (argumenty, PARTITION BY, ORDER BY) takich funkcji nie ma, jak w PostgreSQL.

use std::cell::RefCell;
use std::sync::Arc;

use super::ast::{Expr, ReturnType};
use super::collation::Derivation;
use super::expr::{Binder, Bound, Lookup, Ty, Typed};
use super::record::{Shape, from_row};
use super::run::Cx;
use super::srf::{self, Func, FuncScan, Scan};
use super::routine::Function;
use super::types::{DataType, Value};
use crate::error::{Error, Result, no_match, sql_err};
use crate::interrupt;

/// Powody odmowy (`Binder::srfs`).
pub const NOT_HERE: &str = "set-returning functions are not allowed here (only in the SELECT list, GROUP BY, ORDER BY and FROM)";
pub const IN_AGGREGATE: &str = "aggregate function calls cannot contain set-returning function calls";
pub const IN_WINDOW: &str = "window function calls cannot contain set-returning function calls";

fn refused(why: &str) -> Error {
    let e = sql_err("0A000", why);
    if why == NOT_HERE { e } else { e.with_hint("You might be able to move the set-returning function into a LATERAL FROM item.") }
}

impl Binder<'_> {
    /// Wywołanie funkcji zwracającej wiersze poza FROM.
    #[inline(never)]
    pub fn set_returning(&self, name: &str, args: &[Expr], variadic: bool, pos: usize) -> Result<Typed> {
        let list = self.srfs.map_err(refused)?;
        if variadic {
            return Err(no_match(format!("function {name}(VARIADIC ...) does not exist")));
        }
        if super::sqljson::is_set(name) {
            let (args, source, shape) = self.record_set(name, self.bind_all(args)?)?;
            let mut scan = FuncScan::json(name, args, false, source);
            scan.shape = Some(shape.clone());
            return Ok(add(list, self.same_srf, scan, DataType::Record, Some(Derivation::Fields(shape))));
        }
        // argumenty przed dużą ramką stosu `expansion`, jak w `Binder::call`
        let args = self.bind_all(args)?;
        if let Some(own) = self.extension_schema(name, &args)? {
            let (func, args) = self.choose(Some(&own), name, super::routine::CallArgs { args, names: Vec::new(), variadic }, pos)?;
            return self.user_rows(func, args);
        }
        expansion(list, self.same_srf, self.session, name, args)
    }

    /// Funkcja użytkownika zwracająca wiele wartości (`RETURNS SETOF typ`).
    #[inline(never)]
    pub fn user_rows(&self, func: Arc<Function>, args: Vec<Bound>) -> Result<Typed> {
        let list = self.srfs.map_err(refused)?;
        if func.native().is_some_and(|d| d.needs_columns()) {
            return Err(sql_err("0A000", "function returning record called in context that cannot accept type record")
                .with_hint("Call the function in the FROM clause using a column definition list."));
        }
        let mut scan = srf::user_scan(func.clone(), args, false);
        if func.return_type != ReturnType::Record {
            return Ok(add(list, self.same_srf, scan, func.returns, None));
        }
        let shape = func.row_shape();
        scan.shape = Some(shape.clone());
        Ok(add(list, self.same_srf, scan, shape.data_type(), Some(Derivation::Fields(shape))))
    }

    /// CASE i COALESCE liczą tylko część argumentów, więc liczba wierszy byłaby niejasna.
    pub fn no_srf(&self, e: &Bound, what: &str) -> Result<()> {
        match self.srfs {
            Ok(list) if !list.borrow().is_empty() && !used([e]).is_empty() => {
                Err(refused(&format!("set-returning functions are not allowed in {what}")))
            }
            _ => Ok(()),
        }
    }
}

/// Dopisuje funkcję do listy zapytania (albo znajduje w niej taką samą).
#[inline(never)]
fn expansion(list: &RefCell<Vec<FuncScan>>, same: bool, session: Option<&dyn Lookup>, name: &str, args: Vec<Typed>) -> Result<Typed> {
    let (mut scan, columns, mut derivs) = srf::bind_with(session, name, args, false)?;
    let [column] = &columns[..] else {
        return Err(match scan.func {
            // w PostgreSQL `unnest` z kilkoma tablicami istnieje tylko w FROM
            Func::Unnest if !super::pg::is_set(name) => no_match("function unnest with several arrays exists only in FROM"),
            _ => {
                let shape = Shape::of(&columns.into_iter().map(|c| (c.name, c.data_type)).collect::<Vec<_>>());
                scan.shape = Some(shape.clone());
                return Ok(add(list, same, scan, DataType::Record, Some(Derivation::Fields(shape))));
            }
        });
    };
    Ok(add(list, same, scan, column.data_type, derivs.pop()))
}

#[inline(never)]
fn add(list: &RefCell<Vec<FuncScan>>, same: bool, scan: FuncScan, ty: DataType, deriv: Option<Derivation>) -> Typed {
    let deriv = deriv.unwrap_or_else(|| Derivation::None.fit(ty));
    let mut list = list.borrow_mut();
    // dwa wywołania z losowością w liście SELECT to dwie różne funkcje
    let known = match !same && scan.args.iter().any(Bound::is_volatile) {
        true => None,
        false => list.iter().position(|s| *s == scan),
    };
    let i = known.unwrap_or_else(|| {
        list.push(scan);
        list.len() - 1
    });
    (Bound::Srf(i), Ty::Is(ty), deriv)
}

// ---------------------------------------------------------------- plan

/// Funkcje jednego etapu: kolejne poziomy zagnieżdżenia.
pub type Levels = Vec<Vec<FuncScan>>;

#[derive(Debug, Clone, Default)]
pub struct Expansion {
    /// Etapy [`GROUP`] i [`LAST`].
    pub stages: [Levels; 2],
    /// ORDER BY zależy od funkcji etapu [`LAST`], więc sortowane są dopiero gotowe wiersze.
    pub before_sort: bool,
}

/// Przed grupowaniem.
pub const GROUP: usize = 0;
/// Po funkcjach okna.
pub const LAST: usize = 1;

impl Expansion {
    pub fn exprs(&self) -> impl Iterator<Item = &Bound> {
        self.stages.iter().flatten().flatten().flat_map(|f| &f.args)
    }

    pub fn exprs_mut(&mut self) -> impl Iterator<Item = &mut Bound> {
        self.stages.iter_mut().flatten().flatten().flat_map(|f| &mut f.args)
    }
}

/// Numery funkcji użytych wprost w wyrażeniach.
pub fn used<'e>(exprs: impl IntoIterator<Item = &'e Bound>) -> Vec<usize> {
    let found = RefCell::new(Vec::new());
    for e in exprs {
        e.any(&|e| {
            if let Bound::Srf(i) = e {
                found.borrow_mut().push(*i);
            }
            false
        });
    }
    found.into_inner()
}

/// Dokłada funkcje z argumentów już wybranych. Argument ma zawsze mniejszy numer niż funkcja, więc wystarczy jedno przejście.
pub fn with_arguments(list: &[FuncScan], chosen: Vec<usize>) -> Vec<bool> {
    let mut out = vec![false; list.len()];
    chosen.into_iter().for_each(|i| out[i] = true);
    for i in (0..list.len()).rev() {
        if out[i] {
            used(&list[i].args).into_iter().for_each(|j| out[j] = true);
        }
    }
    out
}

/// Ustawia wybrane funkcje na poziomach i nadaje im kolumny od `width`. `columns` pamięta kolumny funkcji z tego
/// i wcześniejszych etapów; te wcześniejsze nie są liczone drugi raz.
pub fn place(list: &[FuncScan], chosen: Vec<usize>, width: usize, columns: &mut [Option<usize>]) -> Levels {
    let chosen = with_arguments(list, chosen);
    let mut depth = vec![0; list.len()];
    let mut levels: Vec<Vec<usize>> = Vec::new();
    for i in (0..list.len()).filter(|i| chosen[*i]) {
        if columns[i].is_some() {
            continue;
        }
        let below = used(&list[i].args).into_iter().filter(|j| columns[*j].is_none());
        depth[i] = below.map(|j| depth[j] + 1).max().unwrap_or(0);
        if levels.len() <= depth[i] {
            levels.resize(depth[i] + 1, Vec::new());
        }
        levels[depth[i]].push(i);
    }
    levels.iter().flatten().enumerate().for_each(|(n, i)| columns[*i] = Some(width + n));
    let scan = |i: &usize| {
        let mut f = list[*i].clone();
        f.args.iter_mut().for_each(|a| a.over_srfs(columns));
        f
    };
    levels.iter().map(|l| l.iter().map(scan).collect()).collect()
}

// ---------------------------------------------------------------- wykonanie

/// Stan jednego poziomu: wiersz wejściowy i funkcje, które jeszcze dają dla niego wyniki.
#[derive(Default)]
struct Level {
    row: Option<Vec<Value>>,
    scans: Vec<Option<Scan>>,
}

pub struct Expanding([Vec<Level>; 2]);

impl Expanding {
    pub fn new(e: &Expansion) -> Expanding {
        Expanding(std::array::from_fn(|i| e.stages[i].iter().map(|_| Level::default()).collect()))
    }

    /// Następny wiersz etapu; `input` daje wiersze wejściowe.
    pub fn next(&mut self, e: &Expansion, stage: usize, cx: &Cx, input: &mut dyn FnMut() -> Result<Option<Vec<Value>>>) -> Result<Option<Vec<Value>>> {
        next(&mut self.0[stage], &e.stages[stage], cx, input)
    }
}

fn next(levels: &mut [Level], plan: &[Vec<FuncScan>], cx: &Cx, input: &mut dyn FnMut() -> Result<Option<Vec<Value>>>) -> Result<Option<Vec<Value>>> {
    let (Some((level, below)), Some((funcs, plan_below))) = (levels.split_last_mut(), plan.split_last()) else { return input() };
    loop {
        if let Some(row) = &level.row {
            interrupt::check()?;
            let mut out = Vec::with_capacity(row.len() + funcs.len());
            for (scan, f) in level.scans.iter_mut().zip(funcs) {
                let value = match scan {
                    Some(s) => match (s.next(f)?, &f.shape) {
                        (Some(row), Some(shape)) => Some(from_row(shape, row)?),
                        (row, _) => row.and_then(|mut v| v.pop()),
                    },
                    None => None,
                };
                if value.is_none() {
                    *scan = None;
                }
                out.push(value.unwrap_or(Value::Null));
            }
            if level.scans.iter().any(Option::is_some) {
                out.splice(0..0, row.iter().cloned());
                return Ok(Some(out));
            }
            level.row = None;
        }
        let Some(row) = next(below, plan_below, cx, input)? else { return Ok(None) };
        level.scans.clear();
        for f in funcs {
            level.scans.push(Some(Scan::start(f, &row, Some(cx))?));
        }
        level.row = Some(row);
    }
}
