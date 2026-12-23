//! Etykiety `ENUM` w zapisanych wyrażeniach (0.10.0, 22j): `ALTER TYPE ... RENAME VALUE 'stara' TO 'nowa'`.
//!
//! PostgreSQL trzyma w tych miejscach numer etykiety, my tekst (`CHECK (stan <> 'nowe')`), więc zmiana nazwy musi go poprawić; inaczej
//! wyrażenia nie dałoby się już związać, a z nim całej tabeli. Sam napis nie mówi, czy jest etykietą (`WHEN 'nowe' THEN 'nowe'`), dlatego
//! w miejsce każdego podejrzanego wstawiamy znacznik i patrzymy, czy wiązanie czyta go jako etykietę tego typu ([`enum_type::probe`]).
//! Treści funkcji nie ruszamy, tak jak PostgreSQL.

use crate::error::{Result, sql_err};
use crate::pager::WriteView;

use super::ast::Expr;
use super::catalog::{self, CatalogCollations, Part, Table, View};
use super::domain::{self, DomainMap};
use super::enum_type::{self, EnumDef};
use super::exec::Env;
use super::expr::{Binder, Lookup, ScopeTable, Session};
use super::lexer::{Tok, tokenize};
use super::parser::parse_expr;
use super::routine::Param;
use super::types::{DataType, Value, parse_text};
use super::{plan, trigger, zone};
use crate::sync::Arc;

struct Rename<'a> {
    def: &'a EnumDef,
    old: &'a str,
    new: &'a str,
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

impl Rename<'_> {
    /// Tekst z nową etykietą; `None` = bez zmian. `bind` wiąże podany tekst tak, jak przy zwykłym użyciu.
    fn text(&self, text: &str, bind: &mut dyn FnMut(&str) -> Result<()>) -> Result<Option<String>> {
        let mut edits = Vec::new();
        for t in tokenize(text)? {
            let Tok::String(s) = &t.tok else { continue };
            if !s.contains(self.old) {
                continue;
            }
            let mut is_label = |marked: &str| {
                let with = |new: &str| format!("{}{new}{}", &text[..t.pos], &text[t.end..]);
                // błąd jest tu zwykłym wynikiem: znacznik nie jest żadną wartością
                enum_type::probe(self.def.id, || drop(bind(&with(&quote(marked)))))
            };
            if s == self.old && is_label(enum_type::MARK) {
                edits.push((t.pos, t.end, quote(self.new)));
            } else if s.contains('{')
                && let Some(new) = self.array(s)
                && is_label(&format!("{{{}}}", enum_type::MARK))
            {
                edits.push((t.pos, t.end, quote(&new)));
            }
        }
        if edits.is_empty() {
            return Ok(None);
        }
        let mut out = text.to_string();
        for (start, end, new) in edits.into_iter().rev() {
            out.replace_range(start..end, &new);
        }
        Ok(Some(out))
    }

    /// Literał tablicy (`'{a,b}'`) z nową etykietą; `None`, gdy starej w nim nie ma.
    fn array(&self, s: &str) -> Option<String> {
        let Ok(Value::Array(a)) = parse_text(s, DataType::Enum(self.def.id).array_of()) else { return None };
        let is_old = |v: &Value| matches!(v, Value::Enum(l) if l.label == self.old);
        if !a.elements().iter().any(is_old) {
            return None;
        }
        let renamed = |v: Value| match &v {
            Value::Enum(l) if l.label == self.old => {
                let mut l = (**l).clone();
                l.label = self.new.to_string();
                Ok(Value::Enum(Arc::new(l)))
            }
            _ => Ok(v),
        };
        Some(Value::from(a.map(DataType::Enum(self.def.id), renamed).ok()?).to_string())
    }

    fn expr(&self, (e, text): (&mut Expr, &mut String), bind: &mut dyn FnMut(&Expr) -> Result<()>) -> Result<bool> {
        let Some(new) = self.text(text, &mut |t| bind(&parse_expr(t)?))? else { return Ok(false) };
        (*e, *text) = (parse_expr(&new)?, new);
        Ok(true)
    }

    fn table(&self, w: &mut WriteView, env: Env, old: &Table) -> Result<Option<Table>> {
        let mut t = old.clone();
        let mut changed = false;
        {
            let session = Session::new(&mut *w, &env.shared.objects, true, true).with_stored_path(&t.schema);
            let _literals = zone::literals(zone::Literals::Utc);
            let plain = Binder::plain(&[], env.now, Some(&session));
            for (i, c) in t.columns.iter_mut().enumerate() {
                let (generated, name, ty) = (c.generated, c.name.clone(), c.ty);
                let Some((e, text)) = &mut c.default else { continue };
                changed |= self.expr((e, text), &mut |e| {
                    if !generated {
                        return plain.assign(e, &name, ty).map(drop);
                    }
                    let mut tried = old.clone();
                    tried.columns[i].default = Some((e.clone(), String::new()));
                    catalog::bind_generated(&tried, i, true, Some(&session)).map(drop)
                })?;
            }
            let scope = [ScopeTable { schema: Some(&old.schema), visible: &old.name, table: old, offset: 0 }];
            let b = Binder { tables: &scope, ..plain };
            for c in &mut t.checks {
                changed |= self.expr((&mut c.expr, &mut c.text), &mut |e| b.boolean(e, "CHECK").map(drop))?;
            }
            changed |= self.triggers(&mut t.triggers, old, env, &session)?;
        }
        let lookup = CatalogCollations::with_schema(w, &old.schema);
        for ix in &mut t.indexes {
            for p in &mut ix.parts {
                if let Part::Expr(p) = p {
                    changed |= self.expr((&mut p.expr, &mut p.text), &mut |e| catalog::bind_index_expr(old, e, false, true, Some(&lookup)).map(drop))?;
                }
            }
            if let Some(p) = &mut ix.predicate {
                changed |= self.expr((&mut p.expr, &mut p.text), &mut |e| catalog::bind_index_expr(old, e, true, true, Some(&lookup)).map(drop))?;
            }
        }
        Ok(changed.then_some(t))
    }

    fn triggers(&self, list: &mut [catalog::Trigger], shape: &Table, env: Env, lookup: &dyn Lookup) -> Result<bool> {
        let mut changed = false;
        for tr in list {
            let (level, events) = (tr.level, tr.events);
            if let Some((e, text)) = &mut tr.when {
                changed |= self.expr((e, text), &mut |e| trigger::bind_when(shape, level, events, e, env.now, lookup).map(drop))?;
            }
        }
        Ok(changed)
    }

    fn view(&self, w: &mut WriteView, env: Env, old: &View) -> Result<Option<View>> {
        let text = self.text(&old.text, &mut |t| {
            let query = super::view::parse_query(t)?;
            let session = Session::new(&mut *w, &env.shared.objects, true, false).with_search_path(env.search_path());
            let _literals = zone::literals(zone::Literals::Utc);
            plan::select(plan::Context { level: 1, ..env.context(&session) }, &query, &[]).map(drop)
        })?;
        let mut v = old.clone();
        let mut changed = false;
        if let Some(text) = text {
            v = View::new(v.schema, v.name, text, v.columns, v.deps, v.check, v.materialized)
                .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?
                .replacing(old);
            changed = true;
        }
        if !v.triggers.is_empty() {
            let shape = trigger::view_shape(old)?;
            let session = Session::new(&mut *w, &env.shared.objects, true, true).with_stored_path(&old.schema);
            changed |= self.triggers(&mut v.triggers, &shape, env, &session)?;
        }
        Ok(changed.then_some(v))
    }
}

/// Poprawia wszystkie zapisane wyrażenia i widoki **przed** zmianą etykiety w definicji typu. Nowe opisy zapisuje dopiero na końcu:
/// do tego czasu wiązanie innych obiektów czyta stare teksty, zgodne ze starą etykietą.
pub fn renamed(w: &mut WriteView, env: Env, def: &EnumDef, old: &str, new: &str) -> Result<()> {
    let env = Env { private: true, ctes: None, params: &[], ..env };
    let r = Rename { def, old, new };
    let mut tables = Vec::new();
    for t in catalog::load_all_unbound(&mut *w)? {
        tables.extend(r.table(w, env, &t)?);
    }
    let mut views = Vec::new();
    for v in catalog::load_all_views(&mut *w)? {
        views.extend(r.view(w, env, &v)?);
    }
    let mut domains = catalog::load_all_types(&mut *w)?.1;
    let map: DomainMap = domains.iter().cloned().map(|d| (d.id, Arc::new(d))).collect();
    let mut changed_domains = Vec::new();
    for d in &mut domains {
        let before = d.clone();
        let session = Session::new(&mut *w, &env.shared.objects, true, true).with_stored_path(&d.schema);
        let _literals = zone::literals(zone::Literals::Utc);
        let plain = Binder::plain(&[], env.now, Some(&session));
        let mut changed = false;
        if let Some(text) = &mut d.default
            && let Some(new) = r.text(text, &mut |t| plain.assign(&parse_expr(t)?, &before.name, before.root_type).map(drop))?
        {
            *text = new;
            changed = true;
        }
        let collation = domain::effective_collation(&map, d.id).2;
        for c in &mut d.checks {
            let mut bind = |t: &str| domain::bind_check_expr(Some(&session), &before, collation.clone(), t, zone::Literals::Utc).map(drop);
            if let Some(new) = r.text(&c.expr, &mut bind)? {
                c.expr = new;
                changed = true;
            }
        }
        if changed {
            changed_domains.push(d.clone());
        }
    }
    let mut functions = Vec::new();
    for mut f in catalog::load_all_functions(&mut *w)? {
        let session = Session::new(&mut *w, &env.shared.objects, true, true).with_stored_path(&f.schema);
        let _literals = zone::literals(zone::Literals::Utc);
        let plain = Binder::plain(&[], env.now, Some(&session));
        let mut changed = false;
        for p in &mut f.params {
            if let Some((_, text)) = &p.default
                && let Some(new) = r.text(text, &mut |t| plain.assign(&parse_expr(t)?, &p.name, p.ty).map(drop))?
            {
                *p = Param::new(p.name.clone(), p.ty, p.mode, Some(new))?;
                changed = true;
            }
        }
        if changed {
            functions.push(f);
        }
    }
    tables.iter().try_for_each(|t| catalog::save_table(w, t))?;
    views.iter().try_for_each(|v| catalog::save_view(w, v))?;
    changed_domains.iter().try_for_each(|d| catalog::save_domain(w, d))?;
    functions.iter().try_for_each(|f| catalog::save_function(w, f))
}
