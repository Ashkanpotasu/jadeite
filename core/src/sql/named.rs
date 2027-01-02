//! Argumenty z nazwą: `make_interval(days => 3)` (0.8.0, krok 20d). Przy funkcji wbudowanej parser od razu ustawia argumenty
//! na ich miejscach, a pominięte zastępuje wartością domyślną – reszta kodu widzi zwykłe wywołanie. Funkcji użytkownika parser
//! nie zna, więc jej argumenty zachowują nazwy ([`Expr::Named`], 0.9.0).

use super::ast::{Expr, Name};
use crate::error::{Result, no_match};

/// Warianty funkcji: nazwy argumentów i wartości domyślne ostatnich z nich (jak `proargnames` w PostgreSQL).
fn variants(function: &str) -> &'static [(&'static [&'static str], &'static [Omitted])] {
    use Omitted::*;
    match function {
        "make_interval" => &[(&["years", "months", "weeks", "days", "hours", "mins", "secs"], &[Zero; 7])],
        "jsonb_set" => &[(&["jsonb_in", "path", "replacement", "create_if_missing"], &[Yes])],
        "jsonb_set_lax" => &[(&["jsonb_in", "path", "replacement", "create_if_missing", "null_value_treatment"], &[Yes, JsonNull])],
        "jsonb_insert" => &[(&["jsonb_in", "path", "replacement", "insert_after"], &[No])],
        "jsonb_path_exists" | "jsonb_path_match" | "jsonb_path_query" | "jsonb_path_query_array" | "jsonb_path_query_first"
        | "jsonb_path_exists_tz" | "jsonb_path_match_tz" | "jsonb_path_query_tz" | "jsonb_path_query_array_tz"
        | "jsonb_path_query_first_tz" => &[(&["target", "path", "vars", "silent"], &[EmptyObject, No])],
        "jsonb_array_elements" | "jsonb_array_elements_text" | "json_array_elements" | "json_array_elements_text" | "jsonb_each"
        | "jsonb_each_text" | "json_each" | "json_each_text" => &[(&["from_json"], &[])],
        "jsonb_strip_nulls" | "json_strip_nulls" => &[(&["target", "strip_in_arrays"], &[No])],
        "json_populate_record" | "json_populate_recordset" => &[(&["base", "from_json", "use_json_as_text"], &[No])],
        "jsonb_populate_record" | "jsonb_populate_recordset" | "jsonb_populate_record_valid" => &[(&["base", "from_json"], &[])],
        "regexp_match" | "regexp_matches" | "regexp_like" | "regexp_split_to_array" | "regexp_split_to_table" => {
            &[(&["string", "pattern"], &[]), (&["string", "pattern", "flags"], &[])]
        }
        "regexp_replace" => &[
            (&["string", "pattern", "replacement"], &[]),
            (&["string", "pattern", "replacement", "flags"], &[]),
            (&["string", "pattern", "replacement", "start"], &[]),
            (&["string", "pattern", "replacement", "start", "N"], &[]),
            (&["string", "pattern", "replacement", "start", "N", "flags"], &[]),
        ],
        "regexp_count" => &[
            (&["string", "pattern"], &[]),
            (&["string", "pattern", "start"], &[]),
            (&["string", "pattern", "start", "flags"], &[]),
        ],
        "regexp_instr" => &[
            (&["string", "pattern"], &[]),
            (&["string", "pattern", "start"], &[]),
            (&["string", "pattern", "start", "N"], &[]),
            (&["string", "pattern", "start", "N", "endoption"], &[]),
            (&["string", "pattern", "start", "N", "endoption", "flags"], &[]),
            (&["string", "pattern", "start", "N", "endoption", "flags", "subexpr"], &[]),
        ],
        "regexp_substr" => &[
            (&["string", "pattern"], &[]),
            (&["string", "pattern", "start"], &[]),
            (&["string", "pattern", "start", "N"], &[]),
            (&["string", "pattern", "start", "N", "flags"], &[]),
            (&["string", "pattern", "start", "N", "flags", "subexpr"], &[]),
        ],
        "table_to_xml" | "table_to_xmlschema" | "table_to_xml_and_xmlschema" => &[(&["tbl", "nulls", "tableforest", "targetns"], &[])],
        "query_to_xml" | "query_to_xmlschema" | "query_to_xml_and_xmlschema" => &[(&["query", "nulls", "tableforest", "targetns"], &[])],
        "schema_to_xml" | "schema_to_xmlschema" | "schema_to_xml_and_xmlschema" => &[(&["schema", "nulls", "tableforest", "targetns"], &[])],
        "database_to_xml" | "database_to_xmlschema" | "database_to_xml_and_xmlschema" => &[(&["nulls", "tableforest", "targetns"], &[])],
        "ts_debug" => &[(&["document"], &[]), (&["config", "document"], &[])],
        "ts_stat" => &[(&["query"], &[]), (&["query", "weights"], &[])],
        "ts_parse" => &[(&["parser_name", "txt"], &[]), (&["parser_oid", "txt"], &[])],
        "ts_token_type" => &[(&["parser_name"], &[]), (&["parser_oid"], &[])],
        "make_date" => &[(&["year", "month", "day"], &[])],
        "make_time" => &[(&["hour", "min", "sec"], &[])],
        "make_timestamp" => &[(&["year", "month", "mday", "hour", "min", "sec"], &[])],
        "make_timestamptz" => &[
            (&["year", "month", "mday", "hour", "min", "sec"], &[]),
            (&["year", "month", "mday", "hour", "min", "sec", "timezone"], &[]),
        ],
        "random" => &[(&["min", "max"], &[])],
        "random_normal" => &[(&["mean", "stddev"], &[Zero, One])],
        "parse_ident" => &[(&["str", "strict"], &[Yes])],
        _ => &[],
    }
}

/// Wartość pominiętego argumentu.
#[derive(Clone, Copy)]
enum Omitted {
    Zero,
    One,
    Yes,
    No,
    EmptyObject,
    JsonNull,
}

impl Omitted {
    fn expr(self) -> Expr {
        match self {
            Omitted::Zero => Expr::Number("0".into()),
            Omitted::One => Expr::Number("1".into()),
            Omitted::Yes => Expr::Boolean(true),
            Omitted::No => Expr::Boolean(false),
            Omitted::EmptyObject => Expr::String("{}".into()),
            Omitted::JsonNull => Expr::String("use_json_null".into()),
        }
    }
}

/// Wywołanie funkcji, której parser nie zna: nazwy zostają przy argumentach, a miejsca znajdzie `routine::choose`.
pub fn keep(args: Vec<Expr>, names: Vec<Name>) -> Vec<Expr> {
    let positional = args.len() - names.len();
    let mut names = names.into_iter();
    args.into_iter().enumerate().map(|(i, e)| if i < positional { e } else { named(names.next(), e) }).collect()
}

fn named(name: Option<Name>, e: Expr) -> Expr {
    match name {
        Some(n) => Expr::Named(n, Box::new(e)),
        None => e,
    }
}

/// Ustawia argumenty wywołania w kolejności z definicji funkcji. Ostatnie `names.len()` argumentów ma nazwy (różne).
pub fn arrange(schema: Option<&str>, function: &Name, args: Vec<Expr>, names: Vec<Name>) -> Result<Vec<Expr>> {
    let table = super::builtin::is_function(&function.text);
    if schema.is_some_and(|s| s != "pg_catalog") || !table && !super::routine::is_builtin(&function.text) {
        return Ok(keep(args, names));
    }
    let positional = args.len() - names.len();
    let place = |params: &[&str], defaults: &[Omitted]| -> Option<Vec<Option<usize>>> {
        let mut at: Vec<Option<usize>> = (0..params.len()).map(|i| (i < positional).then_some(i)).collect();
        if positional > params.len() {
            return None;
        }
        for (i, n) in names.iter().enumerate() {
            let p = params.iter().position(|p| *p == n.text).filter(|p| *p >= positional)?;
            at[p] = Some(positional + i);
        }
        let required = params.len() - defaults.len();
        at[..required].iter().all(Option::is_some).then_some(at)
    };
    for (params, defaults) in variants(&function.text) {
        let Some(at) = place(params, defaults) else { continue };
        let mut args: Vec<Option<Expr>> = args.into_iter().map(Some).collect();
        let required = params.len() - defaults.len();
        let fill = |(i, from): (usize, Option<usize>)| from.and_then(|f| args[f].take()).unwrap_or_else(|| defaults[i.saturating_sub(required)].expr());
        return Ok(at.into_iter().enumerate().map(fill).collect());
    }
    if table {
        return Ok(keep(args, names)); // może to funkcja użytkownika o tej samej nazwie
    }
    let list: Vec<String> = (0..positional).map(|_| "...".to_string()).chain(names.iter().map(|n| format!("{} => ...", n.text))).collect();
    Err(no_match(format!("function {}({}) does not exist", function.text, list.join(", "))).or_at(function.pos))
}
