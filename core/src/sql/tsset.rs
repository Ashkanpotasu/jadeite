//! Funkcje pełnego tekstu zwracające wiersze: `ts_debug`, `ts_parse`, `ts_token_type`, `ts_stat`, `unnest(tsvector)`. Tu jest też `ts_rewrite`.

use std::collections::BTreeMap;

use super::array::Array;
use super::expr::{Bound, Subqueries, Ty, Typed, coerce};
use super::oid::RegKind;
use super::tsearch::{Node, Op, Operand, Position, TsQuery};
use super::tsfn;
use super::tsobject::{self, What};
use super::tsparse::{self, Kind};
use super::types::{DataType, Value};
use crate::error::{Error, Result, no_match, sql_err};
use crate::interrupt;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextSet {
    /// `[konfiguracja, tekst]`
    Debug,
    /// `[parser, tekst]`
    Parse,
    /// `[parser]`
    TokenType,
    /// `[zapytanie]` albo `[zapytanie, wagi]`
    Stat,
    /// `[tsvector]`
    Unnest,
}

type Column = (&'static str, DataType);

/// Numer jedynego parsera (`default`) z `pg_ts_parser`.
const PARSER: u32 = 3722;

pub fn named(name: &str) -> Option<TextSet> {
    Some(match name {
        "ts_debug" => TextSet::Debug,
        "ts_parse" => TextSet::Parse,
        "ts_token_type" => TextSet::TokenType,
        "ts_stat" => TextSet::Stat,
        _ => return None,
    })
}

/// Argumenty i kolumny wyniku.
pub fn bind(set: TextSet, name: &str, args: Vec<Typed>) -> Result<(Vec<Bound>, Vec<Column>)> {
    let types: Vec<_> = args.iter().map(|a| a.1.name()).collect();
    let missing = || no_match(format!("function {name}({}) does not exist", types.join(", ")));
    let n = args.len();
    let mut args = args.into_iter();
    let mut next = || args.next().ok_or_else(missing);
    let text = |a: Typed| -> Result<Bound> {
        match coerce(a, DataType::Text)? {
            (e, Ty::Is(t), _) if t.is_string() => Ok(e),
            _ => Err(missing()),
        }
    };
    // parser podaje się nazwą albo numerem
    let parser = |a: Typed| -> Result<Bound> {
        match a.1 {
            Ty::Is(DataType::Oid | DataType::SmallInt | DataType::Integer | DataType::BigInt) => Ok(a.0),
            _ => text(a),
        }
    };
    let dictionary = DataType::Reg(RegKind::Dictionary);
    Ok(match (set, n) {
        (TextSet::Debug, 1 | 2) => {
            let config = match n {
                2 => tsfn::config_argument(next()?)?.ok_or_else(missing)?,
                _ => tsfn::default_config(),
            };
            let columns = vec![
                ("alias", DataType::Text), ("description", DataType::Text), ("token", DataType::Text), ("dictionaries", dictionary.array_of()),
                ("dictionary", dictionary), ("lexemes", DataType::Text.array_of()),
            ];
            (vec![config, text(next()?)?], columns)
        }
        (TextSet::Parse, 2) => (vec![parser(next()?)?, text(next()?)?], vec![("tokid", DataType::Integer), ("token", DataType::Text)]),
        (TextSet::TokenType, 1) => {
            (vec![parser(next()?)?], vec![("tokid", DataType::Integer), ("alias", DataType::Text), ("description", DataType::Text)])
        }
        (TextSet::Stat, 1 | 2) => {
            let mut out = vec![text(next()?)?];
            if n == 2 {
                out.push(text(next()?)?);
            }
            (out, vec![("word", DataType::Text), ("ndoc", DataType::Integer), ("nentry", DataType::Integer)])
        }
        (TextSet::Unnest, 1) => {
            let columns = vec![("lexeme", DataType::Text), ("positions", DataType::SmallInt.array_of()), ("weights", DataType::Text.array_of())];
            (vec![next()?.0], columns)
        }
        _ => return Err(missing()),
    })
}

fn string(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(|| Error::Corruption("text argument expected".into()))
}

/// Sprawdza, że podano jedyny parser, jaki jest.
fn check_parser(v: &Value) -> Result<()> {
    let missing = |shown: String| Err(sql_err("42704", format!("text search parser {shown} does not exist")));
    if let Some(name) = v.as_str() {
        let plain = super::parser::parse_name(name)?;
        let known = plain.name.text == "default" && matches!(plain.schema_str(), None | Some("pg_catalog"));
        return if known { Ok(()) } else { missing(format!("\"{name}\"")) };
    }
    match v.as_i64() {
        Some(n) if n == i64::from(PARSER) => Ok(()),
        n => Err(sql_err("XX000", format!("cache lookup failed for text search parser {}", n.unwrap_or_default()))),
    }
}

/// Numer rodzaju tokenu w PostgreSQL.
fn number(kind: Kind) -> Value {
    Value::Integer(kind.index() as i32 + 1)
}

fn texts(list: impl Iterator<Item = String>) -> Value {
    Array::new(DataType::Text, list.map(Value::Text).collect()).into()
}

fn name(s: &str) -> Value {
    Value::Text(s.into())
}

/// Wiersze funkcji; żaden argument nie jest NULL-em.
pub fn rows(set: TextSet, args: &[Value], cx: Subqueries) -> Result<Vec<Vec<Value>>> {
    match set {
        TextSet::Debug => debug(&args[0], string(&args[1])?),
        TextSet::Parse => {
            check_parser(&args[0])?;
            Ok(tsparse::tokenize(string(&args[1])?).iter().map(|t| vec![number(t.kind), name(t.text)]).collect())
        }
        TextSet::TokenType => {
            check_parser(&args[0])?;
            Ok(Kind::ALL.iter().map(|k| vec![number(*k), name(k.names().0), name(k.names().1)]).collect())
        }
        TextSet::Stat => stat(string(&args[0])?, args.get(1).map(string).transpose()?, cx),
        TextSet::Unnest => {
            let Value::TsVector(v) = &args[0] else { return Err(Error::Corruption("tsvector argument expected".into())) };
            Ok(v.lexemes().iter().map(|l| {
                let list = |ty: DataType, f: &dyn Fn(&Position) -> Value| match l.positions.is_empty() {
                    true => Value::Null,
                    false => Array::new(ty, l.positions.iter().map(f).collect()).into(),
                };
                let weight = |p: &Position| name(["D", "C", "B", "A"][usize::from(p.weight())]);
                vec![name(&l.word), list(DataType::SmallInt, &|p| Value::SmallInt(p.pos() as i16)), list(DataType::Text, &weight)]
            }).collect())
        }
    }
}

/// `ts_debug`: słownik i leksemy bierze od pierwszego słownika, który zna słowo, a gdy żaden go nie zna, od pierwszego z listy.
fn debug(config: &Value, text: &str) -> Result<Vec<Vec<Value>>> {
    let config = tsfn::configuration(config)?;
    let mut out = Vec::new();
    for t in tsparse::tokenize(text) {
        interrupt::check()?;
        let list = config.dictionaries(t.kind);
        let (mut used, mut lexemes) = (None, None);
        for (oid, engine) in &list {
            let engine = engine.as_ref().map_err(|e| Error::Sql(Box::new(e.clone())))?;
            lexemes = engine.answer(t.text);
            if lexemes.is_some() {
                used = Some(*oid);
                break;
            }
        }
        let dictionary = |oid: u32| tsobject::value(What::Dictionary, oid);
        let names = list.iter().map(|d| dictionary(d.0)).collect();
        out.push(vec![
            name(t.kind.names().0),
            name(t.kind.names().1),
            name(t.text),
            Array::new(DataType::Reg(RegKind::Dictionary), names).into(),
            used.or(list.first().map(|d| d.0)).map_or(Value::Null, dictionary),
            lexemes.map_or(Value::Null, |l| texts(l.into_iter().map(|l| l.word))),
        ]);
    }
    Ok(out)
}

/// `ts_stat`: ile dokumentów zawiera każde słowo i ile razy w nich stoi. `weights` = licz tylko pozycje z tymi wagami.
fn stat(sql: &str, weights: Option<&str>, cx: Subqueries) -> Result<Vec<Vec<Value>>> {
    let mask = weights.unwrap_or_default().chars().fold(0u8, |m, c| match c.to_ascii_uppercase() {
        'A' => m | 8,
        'B' => m | 4,
        'C' => m | 2,
        'D' => m | 1,
        _ => m,
    });
    let cx = cx.ok_or_else(|| sql_err("0A000", "cannot run a query given as text here"))?;
    let (columns, rows) = cx.query(sql, true)?;
    if !matches!(&columns[..], [c] if c.1.storage_type() == DataType::TsVector) {
        return Err(sql_err("22023", "ts_stat query must return one tsvector column"));
    }
    let mut words: BTreeMap<Box<str>, (i32, i32)> = BTreeMap::new();
    for row in rows {
        interrupt::check()?;
        let [Value::TsVector(v)] = &row[..] else { continue };
        for l in v.lexemes() {
            let n = match (mask, l.positions.is_empty()) {
                (0, true) => 1,
                (0, false) => l.positions.len(),
                _ => l.positions.iter().filter(|p| mask & (1 << p.weight()) != 0).count(),
            };
            if n == 0 {
                continue;
            }
            match words.get_mut(&l.word) {
                Some(w) => *w = (w.0.saturating_add(1), w.1.saturating_add(n as i32)),
                None => _ = words.insert(l.word.clone(), (1, n as i32)),
            }
        }
    }
    Ok(words.into_iter().map(|(w, (docs, n))| vec![Value::Text(w.into()), Value::Integer(docs), Value::Integer(n)]).collect())
}

pub fn vector_type(args: &[Typed]) -> bool {
    matches!(args, [(_, Ty::Is(t), _)] if t.storage_type() == DataType::TsVector)
}

// ---------------------------------------------------------------- ts_rewrite

/// Drzewo zapytania do porównywania: AND i OR nie mają w dzieciach tego samego operatora, a fraza ma zawsze dwie strony.
#[derive(Clone)]
enum Tree {
    Word(Operand),
    Not(Box<Tree>),
    /// `true` = AND, `false` = OR
    Many(bool, Vec<Tree>),
    Phrase(u16, Box<(Tree, Tree)>),
    /// Wstawiony zamiennik: w tej samej zamianie już go nie ruszamy.
    Done(Box<Tree>),
}

impl Tree {
    fn of(n: &Node) -> Tree {
        match n {
            Node::Word(o) => Tree::Word(o.clone()),
            Node::Not(c) => Tree::Not(Box::new(Tree::of(c))),
            Node::And(c) => Tree::many(true, c.iter().map(Tree::of)),
            Node::Or(c) => Tree::many(false, c.iter().map(Tree::of)),
            Node::Phrase(c, d) => {
                let mut parts = c.iter().map(Tree::of);
                let first = parts.next().unwrap_or(Tree::Many(true, Vec::new()));
                parts.zip(d).fold(first, |a, (b, d)| Tree::Phrase(*d, Box::new((a, b))))
            }
        }
    }

    fn many(and: bool, parts: impl Iterator<Item = Tree>) -> Tree {
        let mut out = Vec::new();
        for p in parts {
            match p {
                Tree::Many(a, c) if a == and => out.extend(c),
                p => out.push(p),
            }
        }
        Tree::Many(and, out)
    }

    /// Zdejmuje znaczniki [`Tree::Done`] i spłaszcza to, co się przez zamianę zagnieździło.
    fn settled(self) -> Tree {
        match self {
            Tree::Done(t) => t.settled(),
            Tree::Not(t) => Tree::Not(Box::new(t.settled())),
            Tree::Many(and, c) => Tree::many(and, c.into_iter().map(Tree::settled)),
            Tree::Phrase(d, p) => Tree::Phrase(d, Box::new((p.0.settled(), p.1.settled()))),
            t => t,
        }
    }

    fn node(self) -> Node {
        match self {
            Tree::Word(o) => Node::Word(o),
            Tree::Not(t) => Node::Not(Box::new(t.node())),
            Tree::Many(and, c) => {
                let op = if and { Op::And } else { Op::Or };
                let mut c = c.into_iter().map(Tree::node);
                let first = c.next().expect("an operator has at least two parts");
                c.fold(first, |a, b| Node::binary(op, a, b))
            }
            Tree::Phrase(d, p) => Node::binary(Op::Phrase(d), p.0.node(), p.1.node()),
            Tree::Done(t) => t.node(),
        }
    }

    /// Czy to samo zapytanie? Kolejność w AND i OR nie ma znaczenia, a wagi i `:*` są pomijane, jak w PostgreSQL.
    fn same(&self, other: &Tree) -> bool {
        match (self, other) {
            (Tree::Word(a), Tree::Word(b)) => a.word == b.word,
            (Tree::Not(a), Tree::Not(b)) => a.same(b),
            (Tree::Phrase(d, a), Tree::Phrase(e, b)) => d == e && a.0.same(&b.0) && a.1.same(&b.1),
            (Tree::Many(x, a), Tree::Many(y, b)) => x == y && a.len() == b.len() && chosen(a, b).is_some(),
            _ => false,
        }
    }

    /// Zamienia każde wystąpienie `from` na `to`; `None` = nic nie zostało.
    fn replace(self, from: &Tree, to: Option<&Tree>) -> Option<Tree> {
        let new = || to.map(|t| Tree::Done(Box::new(t.clone())));
        if self.same(from) {
            return new();
        }
        match self {
            Tree::Many(and, mut parts) => {
                // część składników: `a & c` w `a & b & c`
                if let Tree::Many(x, wanted) = from
                    && *x == and
                    && parts.len() > wanted.len()
                    && let Some(taken) = chosen(&parts, wanted)
                {
                    let mut i = 0;
                    parts.retain(|_| {
                        i += 1;
                        !taken.contains(&(i - 1))
                    });
                    parts.extend(new());
                }
                let mut left: Vec<Tree> = parts.into_iter().filter_map(|p| p.replace(from, to)).collect();
                if left.len() > 1 { Some(Tree::Many(and, left)) } else { left.pop() }
            }
            Tree::Not(t) => t.replace(from, to).map(|t| Tree::Not(Box::new(t))),
            Tree::Phrase(d, p) => match (p.0.replace(from, to), p.1.replace(from, to)) {
                (Some(a), Some(b)) => Some(Tree::Phrase(d, Box::new((a, b)))),
                (a, b) => a.or(b),
            },
            t => Some(t),
        }
    }
}

/// Miejsca w `parts`, w których są wszystkie `wanted`, każde na innym.
fn chosen(parts: &[Tree], wanted: &[Tree]) -> Option<Vec<usize>> {
    let mut taken = Vec::with_capacity(wanted.len());
    for w in wanted {
        let i = (0..parts.len()).find(|i| !taken.contains(i) && parts[*i].same(w))?;
        taken.push(i);
    }
    Some(taken)
}

/// Kolejne zamiany w zapytaniu.
pub fn rewrite<'a>(query: &TsQuery, changes: impl Iterator<Item = (&'a TsQuery, &'a TsQuery)>) -> Result<TsQuery> {
    let Some(root) = query.root() else { return Ok(query.clone()) };
    let mut tree = Tree::of(root);
    for (from, to) in changes {
        interrupt::check()?;
        let Some(from) = from.root() else { continue };
        let to = to.root().map(Tree::of);
        match tree.replace(&Tree::of(from), to.as_ref()) {
            Some(t) => tree = t.settled(),
            None => return TsQuery::new(None),
        }
    }
    TsQuery::new(Some(tree.node()))
}

/// `ts_rewrite(zapytanie, 'SELECT co, na_co ...')`.
pub fn rewrite_by_query(query: &TsQuery, sql: &str, cx: Subqueries) -> Result<TsQuery> {
    if query.root().is_none() {
        return Ok(query.clone());
    }
    let cx = cx.ok_or_else(|| sql_err("0A000", "cannot run a query given as text here"))?;
    let (columns, rows) = cx.query(sql, true)?;
    if !matches!(&columns[..], [a, b] if a.1.storage_type() == DataType::TsQuery && b.1.storage_type() == DataType::TsQuery) {
        return Err(sql_err("22023", "ts_rewrite query must return two tsquery columns"));
    }
    let pairs = rows.iter().filter_map(|r| match &r[..] {
        [Value::TsQuery(a), Value::TsQuery(b)] => Some((a, b)),
        _ => None,
    });
    rewrite(query, pairs)
}
