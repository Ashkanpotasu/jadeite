//! Krotki w warunkach: `(a, b) = (1, 2)`, `(a, b) IN ((1, 2), (3, 4))`, `(a, b) < (1, 2)`, `(a, b) IN (SELECT ...)`,
//! `ROW(a, b) IS NULL`. Hibernate szuka tak encji z kluczem złożonym.
//!
//! Porównanie krotek jest zamieniane na zwykłe porównania kolumn, więc klucze i indeksy działają bez osobnego kodu,
//! a wynik ma tę samą logikę NULL co w PostgreSQL (kolumny po kolei, NULL rozstrzyga dopiero wtedy, gdy na niego
//! trafimy). Krotka w innym miejscu to wartość typu `record` (`record.rs`), a porównanie krotki z taką wartością jest zwykłym
//! porównaniem dwóch wierszy (NULL równy NULL).

use super::ast::{BinOp, Expr, Select};
use super::collation::Collation;
use super::expr::{BOOL, Binder, Bound, InExpr, Subquery, SubqueryKind, Ty, Typed, cmp_with, test, typed};
use super::types::{DataType, Value};
use super::run::too_many_rows;
use crate::error::{Error, Result, no_match, sql_err, sql_err_at};

/// Pary odpowiadających sobie kolumn, już we wspólnych typach i z rozstrzygniętym sortowaniem.
type Pairs = Vec<(Bound, Bound, Collation)>;

/// Czy wyrażenie to porównanie samych krotek (zapisanych wprost, nie wartości typu `record`)?
pub fn involved(e: &Expr) -> bool {
    let row = |e: &Expr| matches!(e, Expr::Row(..));
    let row_or_query = |e: &Expr| matches!(e, Expr::Row(..) | Expr::Scalar(..));
    match e {
        Expr::Binary { left, right, .. } => row(left) && row_or_query(right),
        Expr::Distinct { left, right, .. } => row(left) && row(right),
        Expr::In { expr, list, .. } => row(expr) && list.iter().all(row),
        Expr::Between { expr, low, high, .. } => row(expr) && row_or_query(low) && row_or_query(high),
        Expr::IsNull { expr, .. } | Expr::Quantified { expr, named: None, .. } => row(expr),
        _ => false,
    }
}

impl Binder<'_> {
    /// Wiąże wyrażenie, dla którego [`involved`] jest prawdą.
    #[inline(never)]
    pub fn bind_rows(&self, e: &Expr) -> Result<Typed> {
        let bound = match e {
            Expr::Binary { op, left, right, pos, .. } => self.row_compare(*op, left, right, *pos)?,
            Expr::Distinct { left, right, not, pos } => {
                let parts = self.pairs("=", left, right, *pos)?.into_iter();
                let parts = parts
                    .map(|(l, r, collation)| Bound::Distinct { left: Box::new(l), right: Box::new(r), not: *not, collation })
                    .collect();
                if *not { Bound::And(parts) } else { Bound::Or(parts) }
            }
            Expr::In { expr, list, not, pos } => self.row_in(expr, list, *not, *pos)?,
            Expr::Between { expr, low, high, not, symmetric, pos } => {
                let within = |low, high| Ok::<_, Error>(Bound::And(vec![self.row_compare(BinOp::Ge, expr, low, *pos)?, self.row_compare(BinOp::Le, expr, high, *pos)?]));
                let between = if *symmetric { Bound::Or(vec![within(low, high)?, within(high, low)?]) } else { within(low, high)? };
                if *not { Bound::Not(Box::new(between)) } else { between }
            }
            // `IS NOT NULL` = każda kolumna różna od NULL, więc to nie jest zaprzeczenie `IS NULL`
            Expr::IsNull { expr, not } => {
                let Expr::Row(items, _) = &**expr else { return Err(unexpected()) };
                let items = self.expanded(items)?;
                let parts = items.iter().map(|e| self.bind(e)).collect::<Result<Vec<_>>>()?;
                // wiersz w polu liczy się jako całość: `ROW(ROW(NULL)) IS NULL` to fałsz
                if parts.is_empty() || parts.iter().any(|p| matches!(p.1, Ty::Is(t) if t.is_row())) {
                    Bound::IsNull { expr: Box::new(self.row_constructor(&items)?.0), not: *not }
                } else {
                    Bound::And(parts.into_iter().map(|p| Bound::IsNull { expr: Box::new(p.0), not: *not }).collect())
                }
            }
            Expr::Quantified { expr, op, named: None, all, select, pos } => self.row_subquery(expr, *op, *all, false, select, *pos)?,
            _ => return Err(unexpected()),
        };
        Ok(typed(bound, BOOL))
    }

    /// `krotka op krotka` albo `krotka op (SELECT ...)`.
    fn row_compare(&self, op: BinOp, left: &Expr, right: &Expr, pos: usize) -> Result<Bound> {
        match (left, right) {
            (Expr::Row(..), Expr::Scalar(select, _)) => self.row_subquery(left, op, false, true, select, pos),
            _ => compare(op, self.pairs(op.symbol(), left, right, pos)?, pos),
        }
    }

    /// Kolumny obu krotek parami.
    fn pairs(&self, op: &str, left: &Expr, right: &Expr, pos: usize) -> Result<Pairs> {
        let (Expr::Row(l, _), Expr::Row(r, _)) = (left, right) else { return Err(unexpected()) };
        let (l, r) = (self.expanded(l)?, self.expanded(r)?);
        if l.len() != r.len() {
            return Err(sql_err_at("42601", "unequal number of entries in row expressions", pos));
        }
        if l.is_empty() {
            return Err(sql_err_at("0A000", "cannot compare rows of zero length", pos));
        }
        let pair = |(l, r)| {
            let (l, r) = self.comparable(op, self.bind(l)?, self.bind(r)?).map_err(|e| e.or_at(pos))?;
            let coll = l.2.combine(&r.2).and_then(|d| d.resolve(op)).map_err(|e| e.or_at(pos))?;
            can_be_row_part(op, &l.1, pos)?;
            Ok((l.0, r.0, coll))
        };
        l.iter().zip(r.iter()).map(pair).collect()
    }

    fn row_in(&self, expr: &Expr, list: &[Expr], not: bool, pos: usize) -> Result<Bound> {
        let op = if not { BinOp::Ne } else { BinOp::Eq };
        let items = list.iter().map(|item| self.pairs(op.symbol(), expr, item, pos)).collect::<Result<Vec<_>>>()?;
        // `a IN (...)` wynika z całego warunku, więc nie zmienia wyniku, a pozwala użyć indeksu zaczynającego się od `a`
        let first = match &items[..] {
            [one, _, ..]
                if !not
                    && items.iter().all(|i| i[0].0 == one[0].0 && i[0].2 == one[0].2)
                    && !one[0].0.is_volatile() =>
            {
                let list = items.iter().map(|i| i[0].1.clone()).collect();
                Some(Bound::In(Box::new(InExpr {
                    expr: one[0].0.clone(),
                    list,
                    not: false,
                    collation: one[0].2.clone(),
                })))
            }
            _ => None,
        };
        let mut parts = items.into_iter().map(|i| compare(op, i, pos)).collect::<Result<Vec<_>>>()?;
        Ok(match (not, first) {
            (true, _) => Bound::And(parts),
            (false, Some(first)) => Bound::And(vec![first, Bound::Or(parts)]),
            (false, None) if parts.len() == 1 => parts.remove(0),
            (false, None) => Bound::Or(parts),
        })
    }

    /// `krotka op ANY/ALL (SELECT ...)` albo (`single`) `krotka op (SELECT ...)`.
    fn row_subquery(&self, expr: &Expr, op: BinOp, all: bool, single: bool, select: &Select, pos: usize) -> Result<Bound> {
        let Expr::Row(items, _) = expr else { return Err(unexpected()) };
        let items = self.expanded(items)?;
        let (plan, types) = self.subquery_columns(select).map_err(|e| e.or_at(pos))?;
        if types.len() != items.len() {
            let what = if types.len() < items.len() { "few" } else { "many" };
            return Err(sql_err_at("42601", format!("subquery has too {what} columns"), pos));
        }
        if !op.compares() {
            return compare(op, Vec::new(), pos); // zawsze błąd: wynik takiego operatora nie jest warunkiem
        }
        let mut exprs = Vec::with_capacity(items.len());
        let mut collations = Vec::with_capacity(items.len());
        for (e, (ty, rd)) in items.iter().zip(&types) {
            let (l, r) = self.comparable(op.symbol(), self.bind(e)?, (Bound::Agg(0), Ty::Is(*ty), rd.clone()))
                .map_err(|err| err.or_at(pos))?;
            let coll = l.2.combine(&r.2).and_then(|d| d.resolve(op.symbol())).map_err(|err| err.or_at(pos))?;
            can_be_row_part(op.symbol(), &l.1, pos)?;
            exprs.push(l.0);
            collations.push(coll);
        }
        Ok(Bound::Subquery(Box::new(Subquery::new(SubqueryKind::CompareRow { exprs, op, all, single, collations }, plan))))
    }
}

/// Wywołanie dla wyrażenia, którego [`involved`] nie wskazało – błąd w kodzie, nie w zapytaniu.
fn unexpected() -> Error {
    sql_err("XX000", "unexpected row expression")
}

/// Warunek `(l1, l2, ...) op (r1, r2, ...)`.
fn compare(op: BinOp, mut pairs: Pairs, pos: usize) -> Result<Bound> {
    let one = |op, (l, r, c): (Bound, Bound, Collation)| Bound::Compare(op, c, Box::new(l), Box::new(r));
    let (strict, loose) = match op {
        BinOp::Eq => return Ok(Bound::And(pairs.into_iter().map(|p| one(op, p)).collect())),
        BinOp::Ne => return Ok(Bound::Or(pairs.into_iter().map(|p| one(op, p)).collect())),
        BinOp::Lt | BinOp::Le => (BinOp::Lt, BinOp::Le),
        BinOp::Gt | BinOp::Ge => (BinOp::Gt, BinOp::Ge),
        // PostgreSQL szuka operatora dla każdej pary kolumn i dopiero potem widzi, że wynik nie jest warunkiem
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
            return Err(sql_err_at("42804", "row comparison operator must yield type boolean", pos));
        }
        _ => return Err(no_match(format!("operator does not exist: record {} record", op.symbol())).or_at(pos)),
    };
    // Od końca: `a < x OR (a = x AND reszta)` zapisane jako `a <= x AND (a < x OR reszta)` – to samo także dla NULL,
    // a pierwszy człon wyznacza zakres na kluczu (stronicowanie `WHERE (a, b) > ($1, $2) ORDER BY a, b`).
    let last = pairs.pop().ok_or_else(unexpected)?;
    let rest = pairs.into_iter().rev().fold(one(op, last), |rest, p| {
        Bound::And(vec![one(loose, p.clone()), Bound::Or(vec![one(strict, p), rest])])
    });
    Ok(rest)
}

/// Figury mają `=`, ale nie kolejność, więc PostgreSQL nie wie, jak porównać wiersz, w którym stoją.
fn can_be_row_part(op: &str, ty: &Ty, pos: usize) -> Result<()> {
    if !matches!(ty, Ty::Is(t) if matches!(t.storage_type(), DataType::Geo(_))) {
        return Ok(());
    }
    let e = sql_err_at("0A000", format!("could not determine interpretation of row comparison operator {op}"), pos);
    Err(e.with_hint("Row comparison operators must be associated with btree operator families."))
}

/// Porównanie policzonych krotek; `None` = NULL.
pub fn compare_values_with(op: BinOp, collations: &[Collation], left: &[Value], right: &[Value]) -> Option<bool> {
    let def = Collation::default();
    let mut pairs = left
        .iter()
        .zip(right)
        .enumerate()
        .map(|(i, (l, r))| cmp_with(collations.get(i).unwrap_or(&def), l, r));
    match op {
        BinOp::Eq | BinOp::Ne => {
            let mut unknown = false;
            for o in pairs {
                match o {
                    None => unknown = true,
                    Some(o) if o.is_ne() => return Some(op == BinOp::Ne),
                    Some(_) => {}
                }
            }
            if unknown { None } else { Some(op == BinOp::Eq) }
        }
        _ => match pairs.find(|o| o.is_none_or(|o| o.is_ne())) {
            Some(o) => Some(test(op, o?)),
            None => Some(test(op, std::cmp::Ordering::Equal)),
        },
    }
}

pub fn single_with(left: &[Value], op: BinOp, collations: &[Collation], rows: &[Vec<Value>]) -> Result<Value> {
    match rows {
        [] => Ok(Value::Null),
        [row] => Ok(compare_values_with(op, collations, left, row).map_or(Value::Null, Value::Boolean)),
        _ => Err(too_many_rows()),
    }
}

pub fn quantified_with<'v>(
    left: &[Value],
    op: BinOp,
    collations: &[Collation],
    all: bool,
    rows: impl Iterator<Item = &'v Vec<Value>>,
) -> Value {
    let mut result = Some(all);
    for row in rows {
        match compare_values_with(op, collations, left, row) {
            Some(r) if r != all => return Value::Boolean(!all),
            None => result = None,
            _ => {}
        }
    }
    result.map_or(Value::Null, Value::Boolean)
}
