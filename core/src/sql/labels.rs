//! Etykiety `ENUM` w zapisanych wyrażeniach (0.10.0, 22j): `ALTER TYPE ... RENAME VALUE 'stara' TO 'nowa'`.
//!
//! PostgreSQL trzyma w tych miejscach numer etykiety, my tekst (`CHECK (stan <> 'nowe')`), więc zmiana nazwy musi go poprawić; inaczej
//! wyrażenia nie dałoby się już związać, a z nim całej tabeli. Sam napis nie mówi, czy jest etykietą (`WHEN 'nowe' THEN 'nowe'`), dlatego
//! w miejsce każdego podejrzanego wstawiamy znacznik i patrzymy, czy wiązanie czyta go jako etykietę tego typu ([`enum_type::probe`]).
//! Treści funkcji nie ruszamy, tak jak PostgreSQL.

use crate::error::{Error, Result, sql_err};
use crate::pager::WriteView;

use super::ast::Expr;
use super::catalog::{self, CatalogCollations, Part, Table, View};
use super::composite;
use super::domain;
use super::enum_type::{self, EnumDef};
use super::exec::Env;
use super::expr::{Binder, Lookup, ScopeTable, TableRow, Session};
use super::lexer::{Tok, tokenize};
use super::parser::{parse_expr, quote_ident};
use super::privileges;
use super::record::Record;
use super::routine::Param;
use super::types::{Value, parse_text};
use super::{plan, trigger, zone};
use crate::sync::Arc;

/// Co zrobić z każdym zapisanym tekstem.
enum Rename<'a> {
    Label { def: &'a EnumDef, old: &'a str, new: &'a str },
    /// Atrybut typu złożonego o tym numerze: `(kolumna).stary` → `(kolumna).nowy` (0.12.0, 24b).
    Attribute { id: u32, old: &'a str, new: &'a str },
    /// Tylko sprawdza, że tekst dalej da się związać.
    Verify,
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn edited(text: &str, edits: Vec<(usize, usize, String)>) -> Option<String> {
    if edits.is_empty() {
        return None;
    }
    let mut out = text.to_string();
    for (start, end, new) in edits.into_iter().rev() {
        out.replace_range(start..end, &new);
    }
    Some(out)
}

/// Wartość z nową etykietą w środku tablic, zakresów i typów złożonych; `None`, gdy starej w niej nie ma.
fn relabel(def: &EnumDef, old: &str, new: &str, v: &Value) -> Option<Value> {
    let mut found = false;
    let mut item = |v: &Value| match relabel(def, old, new, v) {
        Some(v) => {
            found = true;
            v
        }
        None => v.clone(),
    };
    let out = match v {
        Value::Enum(l) if l.type_id == def.id && l.label == old => {
            let mut l = (**l).clone();
            l.label = new.to_string();
            return Some(Value::Enum(Arc::new(l)));
        }
        Value::Array(a) => Value::from((**a).clone().map(a.element_type(), |v| Ok(item(&v))).ok()?),
        Value::Record(r) => Value::Record(Box::new(Record::new(r.shape().clone(), r.values().iter().map(item).collect()).ok()?)),
        Value::Range(r) => r.relabeled(item).into(),
        Value::Multirange(m) => m.relabeled(item).into(),
        _ => return None,
    };
    found.then_some(out)
}

/// Każde `.stary`, które przy wiązaniu okazuje się atrybutem typu `id` (tak samo znacznikiem jak przy etykietach).
/// `items` = elementy listy SELECT nazwane od pola: (miejsce nazwy, koniec elementu); zachowują starą nazwę (`(k).nowy AS stary`).
fn attribute(id: u32, old: &str, new: &str, text: &str, items: &[(usize, usize)], bind: &mut dyn FnMut(&str) -> Result<()>) -> Result<Option<String>> {
    let mut edits = Vec::new();
    let mut after_dot = false;
    for t in tokenize(text)? {
        let named = matches!(&t.tok, Tok::Word(s) | Tok::Quoted(s) if s == old);
        if named && after_dot {
            let marked = format!("{}\"{}\"{}", &text[..t.pos], composite::MARK, &text[t.end..]);
            if composite::probe(id, || drop(bind(&marked))) {
                edits.push((t.pos, t.end, quote_ident(new)));
                if let Some(&(_, end)) = items.iter().find(|(name, _)| *name == t.pos) {
                    edits.push((end, end, format!(" AS {}", quote_ident(old))));
                }
            }
        }
        after_dot = matches!(t.tok, Tok::Op("."));
    }
    edits.sort_by_key(|e| e.0);
    Ok(edited(text, edits))
}

impl Rename<'_> {
    /// Przy sprawdzaniu ([`Rename::Verify`]) błąd ma mówić, który obiekt przestałby działać.
    fn at(&self, e: Error, kind: &str, schema: &str, name: &str) -> Error {
        match e {
            Error::Sql(s) if matches!(self, Rename::Verify) => sql_err("2BP01", format!("{kind} {}: {}", catalog::display_object(schema, name), s.message)),
            e => e,
        }
    }

    /// Tekst z nową etykietą; `None` = bez zmian. `bind` wiąże podany tekst tak, jak przy zwykłym użyciu.
    fn text(&self, text: &str, bind: &mut dyn FnMut(&str) -> Result<()>) -> Result<Option<String>> {
        let (def, old, new) = match *self {
            Rename::Label { def, old, new } => (def, old, new),
            Rename::Attribute { id, old, new } => return attribute(id, old, new, text, &[], bind),
            Rename::Verify => return bind(text).map(|()| None),
        };
        let mut edits = Vec::new();
        // typy literałów tablic, zakresów i typów złożonych (`'{a,b}'`, `'[a,b)'`, `'(1,a)'`); potrzebne tylko, gdy etykieta jest w środku dłuższego napisu
        let mut read = None;
        for t in tokenize(text)? {
            let Tok::String(s) = &t.tok else { continue };
            if !s.contains(old) {
                continue;
            }
            let with = |new: &str| format!("{}{new}{}", &text[..t.pos], &text[t.end..]);
            // błąd jest tu zwykłym wynikiem: znacznik nie jest żadną wartością
            if s == old && enum_type::probe(def.id, || drop(bind(&with(&quote(enum_type::MARK))))) {
                edits.push((t.pos, t.end, quote(new)));
                continue;
            }
            let read = read.get_or_insert_with(|| enum_type::literals(|| drop(bind(text))));
            // ten sam napis może być w innym miejscu zwykłym tekstem, więc i tu decyduje znacznik
            let new = read.iter().filter(|(literal, _)| literal == s).find_map(|&(_, ty)| {
                let v = parse_text(s, ty).ok()?;
                let marked = relabel(def, old, enum_type::MARK, &v)?.to_string();
                enum_type::probe(def.id, || drop(bind(&with(&quote(&marked))))).then(|| relabel(def, old, new, &v)).flatten()
            });
            if let Some(new) = new {
                edits.push((t.pos, t.end, quote(&new.to_string())));
            }
        }
        Ok(edited(text, edits))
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
            let scope = [ScopeTable { schema: Some(&old.schema), visible: &old.name, table: old, offset: 0, row: TableRow::Stored }];
            let b = Binder { tables: &scope, ..plain };
            for c in &mut t.checks {
                changed |= self.expr((&mut c.expr, &mut c.text), &mut |e| b.boolean(e, "CHECK").map(drop))?;
            }
            changed |= self.triggers(&mut t.triggers, old, env, &session)?;
        }
        let lookup = CatalogCollations::with_schema(w, &old.schema);
        for k in t.scheme.iter_mut().flat_map(|s| &mut Arc::make_mut(s).keys) {
            if let Part::Expr(p) = &mut k.part {
                changed |= self.expr((&mut p.expr, &mut p.text), &mut |e| catalog::bind_index_expr(old, e, false, true, Some(&lookup)).map(drop))?;
            }
        }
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
        let mut items = Vec::new();
        if let Rename::Attribute { .. } = self {
            let session = Session::new(&mut *w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_plain_operators().with_recorder();
            let _literals = zone::literals(zone::Literals::Utc);
            plan::select(plan::Context { level: 1, ..env.context(&session) }, &old.query, &[])?;
            items = session.into_recorder().into_items();
        }
        let mut bind = |t: &str| {
            let query = super::view::parse_query(t)?;
            let session = Session::new(&mut *w, &env.shared.objects, true, false).with_search_path(env.search_path()).with_plain_operators();
            let _literals = zone::literals(zone::Literals::Utc);
            let (_, columns) = plan::select(plan::Context { level: 1, ..env.context(&session) }, &query, &[])?;
            // `(kolumna).*` po zmianie atrybutów daje inne kolumny niż zapisane w opisie widoku
            if matches!(self, Rename::Verify) && !columns.iter().map(|c| c.data_type).eq(old.columns.iter().map(|c| c.data_type)) {
                return Err(sql_err("0A000", "the columns of the view would change"));
            }
            Ok(())
        };
        let text = match *self {
            Rename::Attribute { id, old: from, new } => attribute(id, from, new, &old.text, &items, &mut bind)?,
            _ => self.text(&old.text, &mut bind)?,
        };
        let mut v = old.clone();
        let mut changed = false;
        if let Some(text) = text {
            v = View::new(v.schema, v.name, text, v.columns, v.deps, v.options, v.materialized)
                .ok_or_else(|| sql_err("XX000", "view text cannot be parsed"))?
                .replacing(old);
            changed = true;
        }
        if v.defaults.iter().any(Option::is_some) {
            let session = Session::new(&mut *w, &env.shared.objects, true, true).with_stored_path(&old.schema);
            let _literals = zone::literals(zone::Literals::Utc);
            let plain = Binder::plain(&[], env.now, Some(&session));
            for (d, c) in v.defaults.iter_mut().zip(&old.columns) {
                if let Some((e, text)) = d {
                    changed |= self.expr((e, text), &mut |e| plain.assign(e, &c.name, c.data_type).map(drop))?;
                }
            }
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
    apply(w, env, &Rename::Label { def, old, new })
}

/// To samo przed zmianą nazwy atrybutu typu złożonego.
pub fn attribute_renamed(w: &mut WriteView, env: Env, id: u32, old: &str, new: &str) -> Result<()> {
    apply(w, env, &Rename::Attribute { id, old, new })
}

/// Czy po zmianie definicji typu da się dalej związać wszystkie zapisane wyrażenia i widoki?
pub fn verify(w: &mut WriteView, env: Env) -> Result<()> {
    apply(w, env, &Rename::Verify)
}

fn apply(w: &mut WriteView, env: Env, r: &Rename) -> Result<()> {
    let env = Env { private: true, ctes: None, params: &[], ..env };
    let mut tables = Vec::new();
    let _guard = privileges::trusted();
    for t in catalog::load_all_unbound(&mut *w)? {
        tables.extend(r.table(w, env, &t).map_err(|e| r.at(e, "table", &t.schema, &t.name))?);
    }
    let mut views = Vec::new();
    for v in catalog::load_queries(&mut *w)? {
        let what = if v.policy.is_some() { "policy" } else { "view" };
        views.extend(r.view(w, env, &v).map_err(|e| r.at(e, what, &v.schema, &v.name))?);
    }
    let mut domains = catalog::load_all_types(&mut *w)?.domains;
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
        for c in &mut d.checks {
            let mut bind = |t: &str| domain::bind_check_expr(Some(&session), &before, t, zone::Literals::Utc).map(drop);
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
