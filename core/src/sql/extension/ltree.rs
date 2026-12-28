//! Rozszerzenie `ltree` (0.15.0, 27e4): ścieżki etykiet (`ltree`), wzorce (`lquery`),
//! zapytania logiczne (`ltxtquery`), ich funkcje, operatory i wyszukiwanie z indeksu `gist_ltree_ops` / `gist__ltree_ops`.
//!
//! Równość i porządek `ltree` (`=`, `<>`, `<`, `<=`, `>`, `>=`) są wbudowane w `types.rs` (`ltree_ops`),
//! natomiast `lquery` i `ltxtquery` nie mają porównań porządkowych ani równości (42883 jak w PostgreSQL).

use super::super::base_type::BaseKind;
use super::super::ltree::{Lquery, Ltree, Ltxtquery};
use super::super::types::{ArrayType, DataType, Value};
use super::{Def, Sign};
use crate::error::{Result, sql_err};

pub const NAME: &str = "ltree";

const L: DataType = DataType::Base(BaseKind::Ltree);
const LQ: DataType = DataType::Base(BaseKind::Lquery);
const LTQ: DataType = DataType::Base(BaseKind::Ltxtquery);
const LA: DataType = DataType::Array(ArrayType::LTREE);
const LQA: DataType = DataType::Array(ArrayType::LQUERY);
const I: DataType = DataType::Integer;
const T: DataType = DataType::Text;
const B: DataType = DataType::Boolean;

const LL: &[(&str, DataType)] = &[("", L), ("", L)];
const LLL: &[(&str, DataType)] = &[("", L), ("", L), ("", L)];
const LLLL: &[(&str, DataType)] = &[("", L), ("", L), ("", L), ("", L)];
const L5: &[(&str, DataType)] = &[("", L), ("", L), ("", L), ("", L), ("", L)];
const L6: &[(&str, DataType)] = &[("", L), ("", L), ("", L), ("", L), ("", L), ("", L)];
const L7: &[(&str, DataType)] = &[("", L), ("", L), ("", L), ("", L), ("", L), ("", L), ("", L)];
const L8: &[(&str, DataType)] = &[("", L), ("", L), ("", L), ("", L), ("", L), ("", L), ("", L), ("", L)];

const fn op(name: &'static str, left: DataType, right: DataType, function: &'static str, commutator: Option<&'static str>) -> Sign {
    Sign { name, left: Some(left), right, function, commutator, negator: None, restrict: None, join: None }
}

const fn est_op(name: &'static str, left: DataType, right: DataType, function: &'static str, commutator: Option<&'static str>) -> Sign {
    Sign { name, left: Some(left), right, function, commutator, negator: None, restrict: Some("contsel"), join: Some("contjoinsel") }
}

fn ltree_arg(v: &[Value], i: usize) -> &Ltree {
    if let Value::Ltree(l) = &v[i] { l } else { unreachable!("bound as ltree") }
}

fn lquery_arg(v: &[Value], i: usize) -> &Lquery {
    if let Value::Lquery(q) = &v[i] { q } else { unreachable!("bound as lquery") }
}

fn ltxtquery_arg(v: &[Value], i: usize) -> &Ltxtquery {
    if let Value::Ltxtquery(q) = &v[i] { q } else { unreachable!("bound as ltxtquery") }
}

fn array_elems(v: &[Value], i: usize) -> &[Value] {
    if let Value::Array(a) = &v[i] { a.elements() } else { unreachable!("bound as array") }
}

fn int_arg(v: &[Value], i: usize) -> i32 {
    if let Value::Integer(n) = v[i] { n } else { unreachable!("bound as int4") }
}

fn text_arg(v: &[Value], i: usize) -> &str {
    v[i].as_str().unwrap_or_default()
}

fn no_nulls(elems: &[Value]) -> Result<&[Value]> {
    if elems.iter().any(Value::is_null) {
        return Err(sql_err("22004", "array must not contain nulls"));
    }
    Ok(elems)
}

fn lca_slice(v: &[Value]) -> Result<Value> {
    let refs: Vec<&Ltree> = v.iter().map(|x| if let Value::Ltree(l) = x { &**l } else { unreachable!("bound as ltree") }).collect();
    Ok(Ltree::lca(&refs).map_or(Value::Null, Value::from))
}

fn lca_array(v: &[Value]) -> Result<Value> {
    let elems = no_nulls(array_elems(v, 0))?;
    if elems.is_empty() {
        return Ok(Value::Null);
    }
    let refs: Vec<&Ltree> = elems.iter().map(|e| if let Value::Ltree(l) = e { &**l } else { unreachable!("bound as ltree[]") }).collect();
    Ok(Ltree::lca(&refs).map_or(Value::Null, Value::from))
}

fn any_lquery(path: &Ltree, queries: &[Value]) -> Result<bool> {
    Ok(no_nulls(queries)?.iter().any(|q| matches!(q, Value::Lquery(lq) if lq.matches(path))))
}

fn extract_first(arr: &[Value], pred: impl Fn(&Ltree) -> bool) -> Result<Value> {
    for e in no_nulls(arr)? {
        if let Value::Ltree(l) = e
            && pred(l)
        {
            return Ok(Value::Ltree(l.clone()));
        }
    }
    Ok(Value::Null)
}

pub const FUNCTIONS: &[Def] = &[
    Def::new("subltree", "subltree", &[("", L), ("", I), ("", I)], L, |v| ltree_arg(v, 0).subltree(int_arg(v, 1), int_arg(v, 2)).map(Value::from)),
    Def::new("subpath_len", "subpath", &[("", L), ("", I), ("", I)], L, |v| ltree_arg(v, 0).subpath(int_arg(v, 1), Some(int_arg(v, 2))).map(Value::from)),
    Def::new("subpath_from", "subpath", &[("", L), ("", I)], L, |v| ltree_arg(v, 0).subpath(int_arg(v, 1), None).map(Value::from)),
    Def::new("index_start", "index", LL, I, |v| Ok(Value::Integer(ltree_arg(v, 0).index(ltree_arg(v, 1), 0)))),
    Def::new("index_offset", "index", &[("", L), ("", L), ("", I)], I, |v| Ok(Value::Integer(ltree_arg(v, 0).index(ltree_arg(v, 1), int_arg(v, 2))))),
    Def::new("nlevel", "nlevel", &[("", L)], I, |v| Ok(Value::Integer(ltree_arg(v, 0).nlevel()))),
    Def::new("lca_array", "lca", &[("", LA)], L, lca_array),
    Def::new("lca_2", "lca", LL, L, lca_slice),
    Def::new("lca_3", "lca", LLL, L, lca_slice),
    Def::new("lca_4", "lca", LLLL, L, lca_slice),
    Def::new("lca_5", "lca", L5, L, lca_slice),
    Def::new("lca_6", "lca", L6, L, lca_slice),
    Def::new("lca_7", "lca", L7, L, lca_slice),
    Def::new("lca_8", "lca", L8, L, lca_slice),
    Def::new("text2ltree", "text2ltree", &[("", T)], L, |v| Ltree::parse(text_arg(v, 0)).map(Value::from)),
    Def::new("ltree2text", "ltree2text", &[("", L)], T, |v| Ok(Value::Text(ltree_arg(v, 0).to_string()))),
    Def::new("ltree_isparent", "ltree_isparent", LL, B, |v| Ok(Value::Boolean(ltree_arg(v, 0).is_ancestor_of(ltree_arg(v, 1))))),
    Def::new("ltree_risparent", "ltree_risparent", LL, B, |v| Ok(Value::Boolean(ltree_arg(v, 0).is_descendant_of(ltree_arg(v, 1))))),
    Def::new("ltq_regex", "ltq_regex", &[("", L), ("", LQ)], B, |v| Ok(Value::Boolean(lquery_arg(v, 1).matches(ltree_arg(v, 0))))),
    Def::new("ltq_rregex", "ltq_rregex", &[("", LQ), ("", L)], B, |v| Ok(Value::Boolean(lquery_arg(v, 0).matches(ltree_arg(v, 1))))),
    Def::new("lt_q_regex", "lt_q_regex", &[("", L), ("", LQA)], B, |v| any_lquery(ltree_arg(v, 0), array_elems(v, 1)).map(Value::Boolean)),
    Def::new("lt_q_rregex", "lt_q_rregex", &[("", LQA), ("", L)], B, |v| any_lquery(ltree_arg(v, 1), array_elems(v, 0)).map(Value::Boolean)),
    Def::new("ltxtq_exec", "ltxtq_exec", &[("", L), ("", LTQ)], B, |v| Ok(Value::Boolean(ltxtquery_arg(v, 1).matches(ltree_arg(v, 0))))),
    Def::new("ltxtq_rexec", "ltxtq_rexec", &[("", LTQ), ("", L)], B, |v| Ok(Value::Boolean(ltxtquery_arg(v, 0).matches(ltree_arg(v, 1))))),
    Def::new("ltree_addltree", "ltree_addltree", LL, L, |v| ltree_arg(v, 0).concat(ltree_arg(v, 1)).map(Value::from)),
    Def::new("ltree_addtext", "ltree_addtext", &[("", L), ("", T)], L, |v| ltree_arg(v, 0).concat(&Ltree::parse(text_arg(v, 1))?).map(Value::from)),
    Def::new("ltree_textadd", "ltree_textadd", &[("", T), ("", L)], L, |v| Ltree::parse(text_arg(v, 0))?.concat(ltree_arg(v, 1)).map(Value::from)),
    Def::new("_ltree_isparent", "_ltree_isparent", &[("", LA), ("", L)], B, |v| {
        let target = ltree_arg(v, 1);
        Ok(Value::Boolean(no_nulls(array_elems(v, 0))?.iter().any(|e| matches!(e, Value::Ltree(l) if l.is_ancestor_of(target)))))
    }),
    Def::new("_ltree_r_isparent", "_ltree_r_isparent", &[("", L), ("", LA)], B, |v| {
        let target = ltree_arg(v, 0);
        Ok(Value::Boolean(no_nulls(array_elems(v, 1))?.iter().any(|e| matches!(e, Value::Ltree(l) if l.is_ancestor_of(target)))))
    }),
    Def::new("_ltree_risparent", "_ltree_risparent", &[("", LA), ("", L)], B, |v| {
        let target = ltree_arg(v, 1);
        Ok(Value::Boolean(no_nulls(array_elems(v, 0))?.iter().any(|e| matches!(e, Value::Ltree(l) if l.is_descendant_of(target)))))
    }),
    Def::new("_ltree_r_risparent", "_ltree_r_risparent", &[("", L), ("", LA)], B, |v| {
        let target = ltree_arg(v, 0);
        Ok(Value::Boolean(no_nulls(array_elems(v, 1))?.iter().any(|e| matches!(e, Value::Ltree(l) if l.is_descendant_of(target)))))
    }),
    Def::new("_ltq_regex", "_ltq_regex", &[("", LA), ("", LQ)], B, |v| {
        let q = lquery_arg(v, 1);
        Ok(Value::Boolean(no_nulls(array_elems(v, 0))?.iter().any(|e| matches!(e, Value::Ltree(l) if q.matches(l)))))
    }),
    Def::new("_ltq_rregex", "_ltq_rregex", &[("", LQ), ("", LA)], B, |v| {
        let q = lquery_arg(v, 0);
        Ok(Value::Boolean(no_nulls(array_elems(v, 1))?.iter().any(|e| matches!(e, Value::Ltree(l) if q.matches(l)))))
    }),
    Def::new("_lt_q_regex", "_lt_q_regex", &[("", LA), ("", LQA)], B, |v| {
        let qs = no_nulls(array_elems(v, 1))?;
        let mut found = false;
        for e in no_nulls(array_elems(v, 0))? {
            if let Value::Ltree(l) = e
                && any_lquery(l, qs)?
            {
                found = true;
                break;
            }
        }
        Ok(Value::Boolean(found))
    }),
    Def::new("_lt_q_rregex", "_lt_q_rregex", &[("", LQA), ("", LA)], B, |v| {
        let qs = no_nulls(array_elems(v, 0))?;
        let mut found = false;
        for e in no_nulls(array_elems(v, 1))? {
            if let Value::Ltree(l) = e
                && any_lquery(l, qs)?
            {
                found = true;
                break;
            }
        }
        Ok(Value::Boolean(found))
    }),
    Def::new("_ltxtq_exec", "_ltxtq_exec", &[("", LA), ("", LTQ)], B, |v| {
        let q = ltxtquery_arg(v, 1);
        Ok(Value::Boolean(no_nulls(array_elems(v, 0))?.iter().any(|e| matches!(e, Value::Ltree(l) if q.matches(l)))))
    }),
    Def::new("_ltxtq_rexec", "_ltxtq_rexec", &[("", LTQ), ("", LA)], B, |v| {
        let q = ltxtquery_arg(v, 0);
        Ok(Value::Boolean(no_nulls(array_elems(v, 1))?.iter().any(|e| matches!(e, Value::Ltree(l) if q.matches(l)))))
    }),
    Def::new("_ltree_extract_isparent", "_ltree_extract_isparent", &[("", LA), ("", L)], L, |v| {
        let target = ltree_arg(v, 1);
        extract_first(array_elems(v, 0), |l| l.is_ancestor_of(target))
    }),
    Def::new("_ltree_extract_risparent", "_ltree_extract_risparent", &[("", LA), ("", L)], L, |v| {
        let target = ltree_arg(v, 1);
        extract_first(array_elems(v, 0), |l| l.is_descendant_of(target))
    }),
    Def::new("_ltq_extract_regex", "_ltq_extract_regex", &[("", LA), ("", LQ)], L, |v| {
        let q = lquery_arg(v, 1);
        extract_first(array_elems(v, 0), |l| q.matches(l))
    }),
    Def::new("_ltxtq_extract_exec", "_ltxtq_extract_exec", &[("", LA), ("", LTQ)], L, |v| {
        let q = ltxtquery_arg(v, 1);
        extract_first(array_elems(v, 0), |l| q.matches(l))
    }),
];

pub const OPERATORS: &[Sign] = &[
    est_op("@>", L, L, "ltree_isparent", Some("<@")),
    est_op("<@", L, L, "ltree_risparent", Some("@>")),
    est_op("~", L, LQ, "ltq_regex", Some("~")),
    est_op("~", LQ, L, "ltq_rregex", Some("~")),
    est_op("?", L, LQA, "lt_q_regex", Some("?")),
    est_op("?", LQA, L, "lt_q_rregex", Some("?")),
    est_op("@", L, LTQ, "ltxtq_exec", Some("@")),
    est_op("@", LTQ, L, "ltxtq_rexec", Some("@")),
    op("||", L, L, "ltree_addltree", None),
    op("||", L, T, "ltree_addtext", None),
    op("||", T, L, "ltree_textadd", None),
    est_op("@>", LA, L, "_ltree_isparent", Some("<@")),
    est_op("<@", L, LA, "_ltree_r_isparent", Some("@>")),
    est_op("<@", LA, L, "_ltree_risparent", Some("@>")),
    est_op("@>", L, LA, "_ltree_r_risparent", Some("<@")),
    est_op("~", LA, LQ, "_ltq_regex", Some("~")),
    est_op("~", LQ, LA, "_ltq_rregex", Some("~")),
    est_op("?", LA, LQA, "_lt_q_regex", Some("?")),
    est_op("?", LQA, LA, "_lt_q_rregex", Some("?")),
    est_op("@", LA, LTQ, "_ltxtq_exec", Some("@")),
    est_op("@", LTQ, LA, "_ltxtq_rexec", Some("@")),
    op("?@>", LA, L, "_ltree_extract_isparent", None),
    op("?<@", LA, L, "_ltree_extract_risparent", None),
    op("?~", LA, LQ, "_ltq_extract_regex", None),
    op("?@", LA, LTQ, "_ltxtq_extract_exec", None),
];

/// Rodzaj warunku `ltree`, który może przyspieszyć indeks `gist_ltree_ops` / `gist__ltree_ops`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Search {
    Ancestor,
    Descendant,
    RevAncestor,
    RevDescendant,
    Lquery,
    RevLquery,
    LqueryAny,
    RevLqueryAny,
    Ltxtquery,
    RevLtxtquery,
}

pub fn search(def: &Def) -> Option<Search> {
    Some(match def.id {
        "ltree_isparent" | "_ltree_isparent" => Search::Ancestor,
        "ltree_risparent" | "_ltree_risparent" => Search::Descendant,
        "_ltree_r_isparent" => Search::RevAncestor,
        "_ltree_r_risparent" => Search::RevDescendant,
        "ltq_regex" | "_ltq_regex" => Search::Lquery,
        "ltq_rregex" | "_ltq_rregex" => Search::RevLquery,
        "lt_q_regex" | "_lt_q_regex" => Search::LqueryAny,
        "lt_q_rregex" | "_lt_q_rregex" => Search::RevLqueryAny,
        "ltxtq_exec" | "_ltxtq_exec" => Search::Ltxtquery,
        "ltxtq_rexec" | "_ltxtq_rexec" => Search::RevLtxtquery,
        _ => return None,
    })
}
