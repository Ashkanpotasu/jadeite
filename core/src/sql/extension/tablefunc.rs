//! `tablefunc` (27d2): `crosstab` (tabela przestawna), `connectby` (drzewo z tabeli z rodzicami) i `normal_rand`.
//!
//! Funkcje dostają zapytania jako tekst i wykonują je w roli wołającego, tylko do odczytu. Kolumny wyniku podaje zapytanie, które je woła.

use std::collections::HashMap;

use super::super::array::element_text;
use super::super::ast::Volatility;
use super::super::exec::set_detail;
use super::super::format::quote_literal;
use super::super::types::{DataType, Value, cast};
use super::super::{domain, func};
use super::{Call, Def, Eval, Output, Rows, RowsFn, int, text};
use crate::error::{Error, Result, sql_err};
use crate::interrupt;

const TEXT: DataType = DataType::Text;
const INT: DataType = DataType::Integer;
const FLOAT: DataType = DataType::Double;

pub const TYPES: &[(&str, &[(&str, DataType)])] = &[
    ("tablefunc_crosstab_2", &[("row_name", TEXT), ("category_1", TEXT), ("category_2", TEXT)]),
    ("tablefunc_crosstab_3", &[("row_name", TEXT), ("category_1", TEXT), ("category_2", TEXT), ("category_3", TEXT)]),
    ("tablefunc_crosstab_4", &[("row_name", TEXT), ("category_1", TEXT), ("category_2", TEXT), ("category_3", TEXT), ("category_4", TEXT)]),
];

pub const FUNCTIONS: &[Def] = &[
    Def {
        volatility: Volatility::Volatile,
        ..function("normal_rand", "normal_rand", "normal_rand", &[("", INT), ("", FLOAT), ("", FLOAT)], Output::Set(FLOAT), normal_rand)
    },
    function("crosstab", "crosstab", "crosstab", &[("", TEXT)], Output::Records, crosstab),
    function("crosstab_n", "crosstab", "crosstab", &[("", TEXT), ("", INT)], Output::Records, crosstab),
    function("crosstab_hash", "crosstab", "crosstab_hash", &[("", TEXT), ("", TEXT)], Output::Records, crosstab_by_category),
    function("crosstab2", "crosstab2", "crosstab", &[("", TEXT)], Output::Rows("tablefunc_crosstab_2"), crosstab),
    function("crosstab3", "crosstab3", "crosstab", &[("", TEXT)], Output::Rows("tablefunc_crosstab_3"), crosstab),
    function("crosstab4", "crosstab4", "crosstab", &[("", TEXT)], Output::Rows("tablefunc_crosstab_4"), crosstab),
    connect("connectby", "connectby_text", &[("", TEXT), ("", TEXT), ("", TEXT), ("", TEXT), ("", INT)], |c, v| connectby(c, v, false)),
    connect("connectby_branch", "connectby_text", &[("", TEXT), ("", TEXT), ("", TEXT), ("", TEXT), ("", INT), ("", TEXT)], |c, v| connectby(c, v, false)),
    connect("connectby_serial", "connectby_text_serial", &[("", TEXT), ("", TEXT), ("", TEXT), ("", TEXT), ("", TEXT), ("", INT)], |c, v| connectby(c, v, true)),
    connect(
        "connectby_serial_branch",
        "connectby_text_serial",
        &[("", TEXT), ("", TEXT), ("", TEXT), ("", TEXT), ("", TEXT), ("", INT), ("", TEXT)],
        |c, v| connectby(c, v, true),
    ),
];

const fn function(id: &'static str, name: &'static str, symbol: &'static str, args: &'static [(&'static str, DataType)], result: Output, eval: RowsFn) -> Def {
    Def { id, name, args, result, volatility: Volatility::Stable, symbol, strict: true, eval: Eval::Rows(eval) }
}

const fn connect(id: &'static str, symbol: &'static str, args: &'static [(&'static str, DataType)], eval: RowsFn) -> Def {
    function(id, "connectby", symbol, args, Output::Records, eval)
}

fn bad(code: &'static str, message: &str, detail: String) -> Error {
    let mut e = sql_err(code, message);
    set_detail(&mut e, detail);
    e
}

/// Czy kolumna zapytania pasuje do kolumny wyniku: ten sam typ, a długość tylko, gdy podał ją wynik.
fn same_type(result: DataType, source: DataType) -> bool {
    result == source || result == result.general() && result == source.general()
}

/// Tekst wartości, jak przy wysyłaniu jej do klienta; `None` = NULL.
fn shown(v: &Value) -> Option<String> {
    (!v.is_null()).then(|| element_text(v).into_owned())
}

/// Wartość typu kolumny wyniku z tekstu.
fn read(v: Option<String>, to: DataType) -> Result<Value> {
    let v = v.map_or(Ok(Value::Null), |s| cast(Value::Text(s), to, false))?;
    domain::check_value_for_type(None, &v, to, None)?;
    Ok(v)
}

fn normal_rand(_: &mut Call, v: &[Value]) -> Result<Rows> {
    let number = |i: usize| if let Value::Double(x) = v[i] { x } else { 0.0 };
    let count = int(v, 0);
    if count < 0 {
        return Err(sql_err("22023", "number of rows cannot be negative"));
    }
    if count > 1_000_000 {
        return Err(sql_err("54000", "normal_rand row count exceeds limit"));
    }
    let one = |i: i32| {
        if i % 1024 == 0 {
            interrupt::check()?;
        }
        // metoda Boxa i Mullera
        let (a, b) = (1.0 - func::random()?, func::random()?);
        Ok(vec![Value::Double(number(1) + number(2) * (-2.0 * a.ln()).sqrt() * (std::f64::consts::TAU * b).cos())])
    };
    (0..count).map(one).collect()
}

/// Kolejne wiersze o tej samej nazwie dają jeden wiersz: wartości trafiają do kolumn po kolei, a nadmiarowe przepadają.
fn crosstab(call: &mut Call, v: &[Value]) -> Result<Rows> {
    let (columns, rows) = (call.query)(text(v, 0))?;
    if rows.is_empty() {
        return Ok(rows);
    }
    let [name, _, value] = columns.as_slice() else {
        return Err(bad("22023", "invalid crosstab source data query", "The query must return 3 columns: row_name, category, and value.".into()));
    };
    let wrong = |detail: String| Err(bad("42804", "invalid crosstab return type", detail));
    let result = &call.function.outs;
    if result.len() < 2 {
        return wrong("Return row must have at least two columns.".into());
    }
    if !same_type(result[0].1, name.1) {
        return wrong(format!("Source row_name datatype {} does not match return row_name datatype {}.", name.1, result[0].1));
    }
    if let Some(i) = (1..result.len()).find(|i| !same_type(result[*i].1, value.1)) {
        return wrong(format!("Source value datatype {} does not match return value datatype {} in column {}.", value.1, result[i].1, i + 1));
    }
    let mut out: Rows = Vec::new();
    // tekst nazwy z ostatniego wiersza wyniku: PostgreSQL porównuje teksty, a NULL jest równy NULL-owi
    let mut last: Option<Option<String>> = None;
    for mut row in rows {
        interrupt::check()?;
        let id = shown(&row[0]);
        let value = row.pop().unwrap_or(Value::Null);
        if last.as_ref() != Some(&id) {
            out.push(Vec::with_capacity(result.len()));
            out.last_mut().into_iter().for_each(|o| o.push(row.swap_remove(0)));
            last = Some(id);
        }
        if let Some(o) = out.last_mut().filter(|o| o.len() < result.len()) {
            o.push(value);
        }
    }
    out.iter_mut().for_each(|o| o.resize(result.len(), Value::Null));
    Ok(out)
}

/// PostgreSQL trzyma nazwy kategorii w tablicy z miejscem na 62 bajty i tylko tyle z nich porównuje.
fn category(name: &str) -> &[u8] {
    &name.as_bytes()[..name.len().min(62)]
}

/// `crosstab(źródło, kategorie)`: wartość trafia do kolumny swojej kategorii.
fn crosstab_by_category(call: &mut Call, v: &[Value]) -> Result<Rows> {
    let wrong = |detail: String| Err(bad("42804", "invalid crosstab return type", detail));
    let result = call.function.outs.clone();
    if result.len() < 2 {
        return wrong("Return row must have at least two columns.".into());
    }
    let (columns, rows) = (call.query)(text(v, 1))?;
    if !rows.is_empty() && columns.len() != 1 {
        return Err(bad("22023", "invalid crosstab categories query", "The query must return one column.".into()));
    }
    let mut categories = HashMap::new();
    for row in &rows {
        let name = shown(&row[0]).ok_or_else(|| sql_err("22004", "crosstab category value must not be null"))?;
        if categories.insert(category(&name).to_vec(), categories.len()).is_some() {
            return Err(sql_err("42710", "duplicate category name"));
        }
    }
    let (columns, rows) = (call.query)(text(v, 0))?;
    if rows.is_empty() {
        return Ok(rows);
    }
    if categories.is_empty() {
        return Err(sql_err("21000", "crosstab categories query must return at least one row"));
    }
    let n = columns.len();
    if n < 3 {
        return Err(bad("22023", "invalid crosstab source data query", "The query must return at least 3 columns: row_name, category, and value.".into()));
    }
    let width = n - 2 + categories.len();
    if result.len() != width {
        return wrong(format!("Return row must have {width} columns, not {}.", result.len()));
    }
    let mut out: Vec<Vec<Option<String>>> = Vec::new();
    for row in &rows {
        interrupt::check()?;
        let id = shown(&row[0]);
        if out.last().is_none_or(|o| o[0] != id) {
            let mut o: Vec<_> = std::iter::once(id).chain(row[1..n - 2].iter().map(shown)).collect();
            o.resize(width, None);
            out.push(o);
        }
        let place = shown(&row[n - 2]).and_then(|c| categories.get(category(&c)));
        if let (Some(i), Some(o)) = (place, out.last_mut()) {
            o[n - 2 + i] = shown(&row[n - 1]);
        }
    }
    let typed = |o: Vec<Option<String>>| o.into_iter().zip(result.iter()).map(|(v, c)| read(v, c.1)).collect();
    out.into_iter().map(typed).collect()
}

/// Wiersze drzewa: `connectby(tabela, klucz, rodzic [, kolejność], początek, głębokość [, separator gałęzi])`.
fn connectby(call: &mut Call, v: &[Value], ordered: bool) -> Result<Rows> {
    let wrong = |detail: String| Err(bad("42804", "invalid connectby return type", detail));
    let rest = 3 + usize::from(ordered);
    let (table, key, parent, start, max_depth) = (text(v, 0), text(v, 1), text(v, 2), text(v, rest), int(v, rest + 1));
    let (branches, separator) = (v.len() > rest + 2, v.get(rest + 2).and_then(Value::as_str).unwrap_or("~"));
    let result = call.function.outs.clone();
    let width = 3 + usize::from(branches) + usize::from(ordered);
    if result.len() != width {
        return wrong(format!("Return row must have {width} columns, not {}.", result.len()));
    }
    let mut expected = vec![(2, "Third", "depth", INT)];
    if branches {
        expected.push((3, "Fourth", "branch", TEXT));
    }
    if ordered {
        expected.push((width - 1, if branches { "Fifth" } else { "Fourth" }, "serial", INT));
    }
    if let Some((_, place, what, ty)) = expected.into_iter().find(|e| result[e.0].1 != e.3) {
        return wrong(format!("{place} return column ({what}) must be type {ty}."));
    }

    let mut out = Rows::new();
    let mut add = |key: Option<String>, parent: Option<String>, level: i32, branch: &str| -> Result<()> {
        let mut row = vec![read(key, result[0].1)?, read(parent, result[1].1)?, Value::Integer(level)];
        if branches {
            row.push(Value::Text(branch.into()));
        }
        if ordered {
            row.push(Value::Integer(i32::try_from(out.len() + 1).map_err(|_| sql_err("22003", "integer out of range"))?));
        }
        out.push(row);
        Ok(())
    };
    add(Some(start.into()), None, 0, start)?;
    let order = if ordered { format!(" ORDER BY {}", text(v, 3)) } else { String::new() };
    // własny stos zamiast rekurencji: dzieci wierszy z kolejnych poziomów, od ostatniego
    let mut children = |of: &str, level: i32| -> Result<std::vec::IntoIter<Vec<Value>>> {
        if max_depth > 0 && level > max_depth {
            return Ok(Vec::new().into_iter());
        }
        // nazwy są wstawiane bez cudzysłowów, jak w PostgreSQL: wołający sam pisze je tak, jak w SQL
        let of = quote_literal(of);
        let sql = format!("SELECT {key}, {parent} FROM {table} WHERE {parent} = {of} AND {key} IS NOT NULL AND {key} <> {parent}{order}");
        let (columns, rows) = (call.query)(&sql)?;
        if !rows.is_empty() {
            let [k, p, ..] = columns.as_slice() else {
                return Err(bad("22023", "invalid connectby source data query", "The query must return at least two columns.".into()));
            };
            let differs = |what: &str, returned: &str, a: DataType, b: DataType| wrong(format!("Source {what} type {a} does not match return {returned} type {b}."));
            if !same_type(result[0].1, k.1) {
                differs("key", "key", k.1, result[0].1)?;
            }
            if !same_type(result[1].1, p.1) {
                differs("parent key", "parent key", p.1, result[1].1)?;
            }
        }
        Ok(rows.into_iter())
    };
    // gałąź jest jedna, a każdy poziom pamięta tylko, jak długa była na jego początku
    let mut branch = start.to_string();
    let mut stack = vec![(branch.len(), children(start, 1)?)];
    while let Some((length, rows)) = stack.last_mut() {
        branch.truncate(*length);
        let Some(row) = rows.next() else {
            stack.pop();
            continue;
        };
        interrupt::check()?;
        let level = stack.len() as i32;
        if stack.len() > MAX_LEVELS {
            return Err(sql_err("54001", "stack depth limit exceeded"));
        }
        let (Some(k), p) = (shown(&row[0]), shown(&row[1])) else {
            add(None, shown(&row[1]), level, &branch)?;
            continue;
        };
        if format!("{separator}{branch}{separator}").contains(&format!("{separator}{k}{separator}")) {
            return Err(sql_err("42P19", "infinite recursion detected"));
        }
        branch.push_str(separator);
        branch.push_str(&k);
        add(Some(k.clone()), p, level, &branch)?;
        let next = children(&k, level + 1)?;
        stack.push((branch.len(), next));
    }
    Ok(out)
}

/// Najgłębsze drzewo. Cykl jest wykrywany wcześniej, ale tabelą może być widok, który za każdym razem daje inne klucze.
const MAX_LEVELS: usize = 100_000;
