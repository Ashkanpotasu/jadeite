//! `CREATE TABLE (LIKE wzór [INCLUDING ...])` (0.11.0, 23d): opis kolumn, warunków i indeksów skopiowany z innej tabeli albo widoku.
//!
//! Kopia jest jednorazowa: późniejsze zmiany wzoru nic tu nie zmieniają. Zawsze przechodzą nazwy, typy, sortowania i NOT NULL, reszta tylko
//! na życzenie, a klucze obce i wyzwalacze nigdy (jak w PostgreSQL). Teksty wyrażeń są zapisane ze ścieżką schematu wzoru, więc przy innym
//! schemacie nowej tabeli dostają brakujące schematy (`names::reanchored`).

use crate::error::{Result, sql_err, sql_err_at};
use crate::pager::WriteView;

use super::ast::{Deferral, Expr, Like};
use super::catalog::{self, Check, Column, Comment, Index, IndexExpr, Part, Table};
use super::exec::Env;
use super::expr::Session;
use super::parser::{parse_expr, rename_in_expr};
use super::plan::{self, output_name};
use super::{ddl, names, sets};

/// Klucz główny wzoru: nazwy kolumn i komentarze (indeksu, ograniczenia).
pub struct Key {
    pub columns: Vec<String>,
    /// Klucz z `WITHOUT OVERLAPS`.
    pub period: bool,
    pub defer: Deferral,
    pub comments: [Comment; 2],
}

/// To, co nowa tabela dostaje z jednego `LIKE`.
pub struct Copied {
    pub columns: Vec<Column>,
    pub checks: Vec<Check>,
    pub key: Option<Key>,
    /// Indeksy bez nazw i drzew, z numerami kolumn nowej tabeli.
    pub indexes: Vec<Index>,
}

/// Miejsce, do którego trafiają wyrażenia wzoru.
pub struct Move<'a> {
    pub from: &'a Table,
    pub schema: &'a str,
    pub table: &'a str,
}

impl Move<'_> {
    pub fn expr(&self, w: &mut WriteView, text: &str) -> Result<(Expr, String)> {
        let text = rename_in_expr(text, &self.from.name, self.table, true)?;
        let text = names::reanchored(w, &self.from.schema, self.schema, &text)?.unwrap_or(text);
        Ok((parse_expr(&text)?, text))
    }

    pub fn index_expr(&self, w: &mut WriteView, e: &IndexExpr) -> Result<Box<IndexExpr>> {
        let (expr, text) = self.expr(w, &e.text)?;
        Ok(IndexExpr::new(text, expr))
    }
}

/// Kolumny widoku jako zwykła tabela (z sortowaniami, które wynikają z jego zapytania).
fn view_as_table(w: &mut WriteView, env: Env, like: &Like) -> Result<Option<Table>> {
    let Some(v) = env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), &like.source)? else { return Ok(None) };
    let session = Session::new(w, &env.shared.objects, env.private, true).with_search_path(env.search_path());
    let derivs = plan::select(env.context(&session), &v.query, &[])?.0.item_derivations;
    let mut t = (*sets::derived_with(&v.name, &[], v.columns.clone(), &derivs, 0)?).clone();
    t.schema = v.schema.clone();
    for (c, comment) in t.columns.iter_mut().zip(&v.column_comments) {
        c.comment = comment.clone();
    }
    t.columns.iter_mut().zip(&v.defaults).for_each(|(c, d)| c.default = d.clone());
    Ok(Some(t))
}

/// Kopiuje opis dla tabeli `schema.table`; jej kolumny z tego `LIKE` będą miały numery od `base`.
pub fn copy(w: &mut WriteView, env: Env, like: &Like, schema: &str, table: &str, base: usize) -> Result<Copied> {
    let source = &like.source;
    let from = match env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), source)? {
        Some(t) => (*t).clone(),
        None => match view_as_table(w, env, like)? {
            Some(t) => t,
            None => return Err(sql_err_at("42P01", format!("relation \"{}\" does not exist", source.name.text), source.pos())),
        },
    };
    let to = Move { from: &from, schema, table };
    let keep = |c: &Comment| if like.comments { c.clone() } else { None };
    let mut columns = Vec::with_capacity(from.columns.len());
    for old in &from.columns {
        let mut c = Column { default: None, generated: false, is_virtual: false, identity: None, sequence: None, comment: keep(&old.comment), inherited: false, null_inherited: false, null_no_inherit: false, ..old.clone() };
        if let Some((_, text)) = old.default.as_ref().filter(|_| if old.generated { like.generated } else { like.defaults }) {
            c.default = Some(to.expr(w, text)?);
            (c.generated, c.is_virtual) = (old.generated, old.is_virtual);
        }
        if let Some(name) = &old.sequence {
            if old.identity.is_some() && like.identity {
                let seq = catalog::load_sequence(&mut *w, &from.schema, name)?.ok_or_else(|| sql_err("XX000", "sequence of an identity column is missing"))?;
                c.sequence = Some(ddl::own_sequence(w, env, schema, table, &c.name, seq.options)?);
                c.identity = old.identity;
            } else if old.identity.is_none() && old.default.is_none() && like.defaults {
                // SERIAL: DEFAULT wzoru to `nextval` jego sekwencji, więc obie tabele biorą numery z tej samej (jak w PostgreSQL)
                c.default = Some(to.expr(w, &format!("nextval({})", names::sequence_literal(name)))?);
            }
        }
        if let Some((e, _)) = c.default.as_ref().filter(|_| !c.generated) {
            ddl::check_default(w, env, e, &c.name, c.ty, false, schema)?;
        }
        columns.push(c);
    }
    let mut checks = Vec::new();
    for c in from.checks.iter().filter(|_| like.constraints) {
        let (expr, text) = to.expr(w, &c.text)?;
        checks.push(Check { name: c.name.clone(), expr, text, not_valid: false, comment: keep(&c.comment), oid: 0, origin: super::catalog::Origin::Own, no_inherit: c.no_inherit });
    }
    let (mut key, mut indexes) = (None, Vec::new());
    if like.indexes {
        if !from.primary_key.is_empty() {
            let names = from.primary_key.iter().map(|&c| from.columns[c].name.clone()).collect();
            let comments = [0, 1].map(|i| keep(&from.pk_comments[i]));
            key = Some(Key { columns: names, period: false, defer: Deferral::Never, comments });
        }
        for old in &from.indexes {
            if old.primary {
                let names = old.key_columns().iter().map(|&c| from.columns[c].name.clone()).collect();
                key = Some(Key { columns: names, period: old.period, defer: old.defer, comments: [keep(&old.comment), keep(&old.constraint_comment)] });
                continue;
            }
            let mut ix = Index { root: 0, compact: old.is_btree() || !old.gin.is_empty(), comment: keep(&old.comment), constraint_comment: keep(&old.constraint_comment), oid: 0, constraint_oid: 0, ..old.clone() };
            for p in &mut ix.parts {
                match p {
                    Part::Column(c) => *c += base,
                    Part::Expr(e) => *e = to.index_expr(w, e)?,
                }
            }
            ix.predicate = ix.predicate.as_ref().map(|p| to.index_expr(w, p)).transpose()?;
            ix.include.iter_mut().chain(&mut ix.columns).for_each(|c| *c += base);
            indexes.push(ix);
        }
    }
    Ok(Copied { columns, checks, key, indexes })
}

/// Nazwy części indeksu do wymyślonej nazwy (jak przy `CREATE INDEX` bez nazwy).
pub fn labels(t: &Table, ix: &Index) -> String {
    let label = |p: &Part| match p {
        Part::Column(c) => t.columns[*c].name.clone(),
        Part::Expr(e) => match output_name(&e.expr) {
            n if n == "?column?" => "expr".into(),
            n => n,
        },
    };
    ix.parts.iter().map(label).chain(ix.include.iter().map(|c| t.columns[*c].name.clone())).collect::<Vec<_>>().join("_")
}
