//! Zabezpieczenia na poziomie wierszy (RLS, 0.13.0, 25a4): `CREATE`/`ALTER`/`DROP POLICY` i warunki, które polityki dokładają do instrukcji.
//!
//! Polityka leży w katalogu jak zapytanie widoku nad swoją tabelą ([`Policy`]). Przy wiązaniu instrukcji [`Rules::of`] mówi, czy tabela ma
//! polityki dla roli, w której imieniu jest czytana. Jeśli tak, to:
//! - czytane wiersze muszą spełnić [`Rules::using`]: ten warunek stoi zawsze **przed** warunkami użytkownika, a `AND` kończy się na pierwszym,
//!   który nie jest prawdą, więc funkcja albo błąd z zapytania nie zdradzi ukrytego wiersza;
//! - nowe wiersze przechodzą przez [`Rules::checks`]: niespełniony warunek to 42501.
//!
//! **Nowa droga, która czyta albo zapisuje wiersze tabeli z instrukcji użytkownika, musi zapytać [`Rules::of`]** (a szybka droga oddać instrukcję
//! zwykłej, gdy [`subject`] mówi, że polityki się liczą). Klucze obce, `TRUNCATE` i praca silnika polityk nie widzą, jak w PostgreSQL.

use std::cell::RefCell;
use std::sync::Arc;

use super::ast::{AlterPolicy, CreatePolicy, Name, ObjectName, RoleSpec};
use super::catalog::{self, Policy, PolicyCommand, PolicyName, Table, View};
use super::exec::Env;
use super::expr::{Binder, Bound, Lookup, ScopeTable, Session, Subqueries, TableRow, eval_bool};
use super::lexer::{Tok, tokenize};
use super::parser::quote_ident;
use super::privileges::{self, AccessMap, Guard, Object};
use super::roles::{self, BYPASSRLS, Roles};
use super::routine::{self, Notice};
use super::types::Value;
use super::{plan, view, zone};
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::pager::WriteView;

// ---------------------------------------------------------------- instrukcje

fn notice(code: &'static str, message: String, hint: Option<&str>) {
    routine::emit_notice(Notice { code, message, detail: None, hint: hint.map(Into::into) });
}

/// Tabela polityki; `None` = nie ma jej, a instrukcja mówi `IF EXISTS`.
fn target(w: &mut WriteView, env: Env, n: &ObjectName, if_exists: bool) -> Result<Option<Arc<Table>>> {
    let found = match env.shared.objects.resolve_table(&mut *w, env.private, env.search_path(), n) {
        Err(e) if if_exists && e.sqlstate() == "3F000" => {
            let schema = n.schema_str().unwrap_or_default();
            notice("00000", format!("schema \"{schema}\" does not exist, skipping"), None);
            return Ok(None);
        }
        t => t?,
    };
    if let Some(t) = found {
        return if t.materialized.is_some() { Err(view::not_a(&n.name, "table")) } else { Ok(Some(t)) };
    }
    if n.is_system() || env.shared.objects.resolve_view(&mut *w, env.private, env.search_path(), n)?.is_some() {
        return Err(view::not_a(&n.name, "table"));
    }
    let shown = n.schema_str().map_or(n.name.text.clone(), |s| format!("{s}.{}", n.name.text));
    if if_exists {
        notice("00000", format!("relation \"{shown}\" does not exist, skipping"), None);
        return Ok(None);
    }
    Err(sql_err_at("42P01", format!("relation \"{shown}\" does not exist"), n.pos()))
}

fn required(w: &mut WriteView, env: Env, n: &ObjectName) -> Result<Arc<Table>> {
    target(w, env, n, false)?.ok_or_else(|| sql_err("XX000", "policy table disappeared"))
}

fn full_name(t: &Table, policy: &str) -> String {
    PolicyName { schema: &t.schema, table: &t.name, policy }.join()
}

fn load(w: &mut WriteView, t: &Table, name: &Name) -> Result<View> {
    let missing = || sql_err_at("42704", format!("policy \"{}\" for table \"{}\" does not exist", name.text, t.name), name.pos);
    catalog::load_view(&mut *w, "", &full_name(t, &name.text))?.ok_or_else(missing)
}

fn must_be_free(w: &mut WriteView, t: &Table, name: &Name) -> Result<()> {
    if catalog::load_view(&mut *w, "", &full_name(t, &name.text))?.is_some() {
        return Err(sql_err_at("42710", format!("policy \"{}\" for table \"{}\" already exists", name.text, t.name), name.pos));
    }
    Ok(())
}

/// Numery ról; `PUBLIC` wśród nich znaczy, że reszty nie trzeba.
fn role_ids(w: &mut WriteView, env: Env, list: &[Option<RoleSpec>]) -> Result<Vec<u32>> {
    if list.iter().any(Option::is_none) {
        if list.len() > 1 {
            notice("01000", "ignoring specified roles other than PUBLIC".into(), Some("All roles are members of the PUBLIC role."));
        }
        return Ok(Vec::new());
    }
    let all = env.shared.objects.roles(&mut *w, env.private)?;
    let mut ids = Vec::with_capacity(list.len());
    for r in list.iter().flatten() {
        let id = roles::change::resolve(&all, r)?.id;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Ok(ids)
}

/// Zapisuje politykę z tymi wyrażeniami (`None` = nie ma). `old` = zmieniana polityka.
fn store(w: &mut WriteView, env: Env, t: &Table, name: &str, mut policy: Policy, [using, check]: [Option<&str>; 2], old: Option<&View>) -> Result<()> {
    policy.using = using.is_some();
    policy.check = check.is_some();
    // koniec linii: wyrażenie może kończyć się komentarzem
    let part = |e: Option<&str>| e.map_or("(true)".into(), |e| format!("({e}\n)"));
    let text = format!("SELECT {} AS \"using\", {} AS \"check\" FROM {}.{}", part(using), part(check), quote_ident(&t.schema), quote_ident(&t.name));
    validate(w, env, t, &text)?;
    let (_, _, rec) = view::plan_recorded(w, env, &view::parse_query(&text)?, false)?;
    // zapisany tekst planujemy jeszcze raz, jak w widokach: z niego biorą się zależności
    let text = view::settled_text(w, env, &text, &rec)?;
    let (_, _, rec) = view::plan_recorded(w, env, &view::parse_query(&text)?, true)?;
    let made = View::new(String::new(), full_name(t, name), text, catalog::policy_columns(), rec.deps(), Default::default(), false);
    let mut made = made.ok_or_else(|| sql_err("XX000", "policy text cannot be parsed"))?;
    made.policy = Some(policy);
    made.oid = old.map_or(0, |o| o.oid);
    made.comment = old.and_then(|o| o.comment.clone());
    catalog::save_view(w, &made)
}

/// Reguły wyrażeń, których zwykłe zapytanie nie ma: wartość logiczna, bez agregatów, okien i funkcji zwracających wiersze.
fn validate(w: &mut WriteView, env: Env, t: &Table, text: &str) -> Result<()> {
    let query = view::parse_query(text)?;
    let _guard = privileges::names();
    let _literals = zone::literals(zone::Literals::Stored);
    let session = Session::new(w, &env.shared.objects, env.private, false).with_search_path(env.search_path());
    let (aggregates, windows, srfs) = (RefCell::default(), RefCell::default(), RefCell::default());
    let tables = own_scope(t);
    let b = Binder { tables: &tables, aggregates: Some(&aggregates), windows: Ok(&windows), srfs: Ok(&srfs), ..Binder::plain(&[], env.now, Some(&session)) };
    let kinds = plan::item_exprs(&query).map(|e| b.boolean(e, "POLICY").map(drop)).collect::<Result<Vec<_>>>();
    let refused = |code, what: &str| Err(sql_err(code, format!("{what} are not allowed in policy expressions")));
    if !aggregates.borrow().is_empty() {
        return refused("42803", "aggregate functions");
    }
    if !windows.borrow().is_empty() {
        return refused("42P20", "window functions");
    }
    if !srfs.borrow().is_empty() {
        return refused("0A000", "set-returning functions");
    }
    kinds.map(drop)
}

fn own_scope(t: &Table) -> [ScopeTable<'_>; 1] {
    [ScopeTable { schema: Some(&t.schema), visible: &t.name, table: t, offset: 0, row: TableRow::Rows }]
}

pub fn create(w: &mut WriteView, env: Env, c: &CreatePolicy) -> Result<()> {
    let bad = |m: &str| Err(sql_err("42601", m));
    if matches!(c.command, PolicyCommand::Select | PolicyCommand::Delete) && c.check.is_some() {
        return bad("WITH CHECK cannot be applied to SELECT or DELETE");
    }
    if c.command == PolicyCommand::Insert && c.using.is_some() {
        return bad("only WITH CHECK expression allowed for INSERT");
    }
    let roles = role_ids(w, env, &c.roles)?;
    let t = required(w, env, &c.table)?;
    env.check_unused(w, &t.schema, &t.name, "CREATE POLICY")?;
    must_be_free(w, &t, &c.name)?;
    let policy = Policy { command: c.command, permissive: c.permissive, roles, using: false, check: false };
    store(w, env, &t, &c.name.text, policy, [c.using.as_deref(), c.check.as_deref()], None)
}

pub fn alter(w: &mut WriteView, env: Env, c: &AlterPolicy) -> Result<()> {
    let ids = c.roles.as_ref().map(|r| role_ids(w, env, r)).transpose()?;
    let t = required(w, env, &c.table)?;
    env.check_unused(w, &t.schema, &t.name, "ALTER POLICY")?;
    let old = load(w, &t, &c.name)?;
    let Some(mut policy) = old.policy.clone() else { return Err(sql_err("XX000", "not a policy")) };
    let bad = |m: &str| Err(sql_err("42601", m));
    if matches!(policy.command, PolicyCommand::Select | PolicyCommand::Delete) && c.check.is_some() {
        return bad("only USING expression allowed for SELECT, DELETE");
    }
    if policy.command == PolicyCommand::Insert && c.using.is_some() {
        return bad("only WITH CHECK expression allowed for INSERT");
    }
    policy.roles = ids.unwrap_or(policy.roles);
    let [using, check] = expressions(&old)?;
    let using = c.using.clone().or(using);
    let check = c.check.clone().or(check);
    store(w, env, &t, &c.name.text, policy, [using.as_deref(), check.as_deref()], Some(&old))
}

/// Teksty `USING` i `WITH CHECK` wycięte z zapisanego zapytania; `None` = polityka nie ma tej części.
pub fn expressions(v: &View) -> Result<[Option<String>; 2]> {
    let broken = || sql_err("XX000", "policy text has an unexpected form");
    let Some(p) = &v.policy else { return Err(broken()) };
    let tokens = tokenize(&v.text)?;
    let mut out = [None, None];
    let (mut depth, mut start, mut found) = (0usize, 0, 0);
    for t in &tokens {
        match t.tok {
            Tok::Op("(") => {
                depth += 1;
                if depth == 1 {
                    start = t.end;
                }
            }
            Tok::Op(")") => {
                depth = depth.checked_sub(1).ok_or_else(broken)?;
                if depth == 0 && found < 2 {
                    out[found] = Some(v.text[start..t.pos].trim().to_string());
                    found += 1;
                }
            }
            _ => {}
        }
    }
    if found < 2 {
        return Err(broken());
    }
    let [using, check] = out;
    Ok([using.filter(|_| p.using), check.filter(|_| p.check)])
}

pub fn rename(w: &mut WriteView, env: Env, name: &Name, table: &ObjectName, to: &Name) -> Result<()> {
    let t = required(w, env, table)?;
    env.check_unused(w, &t.schema, &t.name, "ALTER POLICY")?;
    must_be_free(w, &t, to)?;
    let mut v = load(w, &t, name)?;
    catalog::drop_view(w, "", &v.name)?;
    v.name = full_name(&t, &to.text);
    catalog::save_view(w, &v)
}

pub fn drop_policy(w: &mut WriteView, env: Env, name: &Name, table: &ObjectName, if_exists: bool) -> Result<()> {
    let Some(t) = target(w, env, table, if_exists)? else { return Ok(()) };
    env.check_unused(w, &t.schema, &t.name, "DROP POLICY")?;
    match load(w, &t, name) {
        Ok(v) => catalog::drop_view(w, "", &v.name),
        Err(e) if if_exists && e.sqlstate() == "42704" => {
            notice("00000", format!("policy \"{}\" for relation \"{}\" does not exist, skipping", name.text, t.name), None);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

pub fn comment(w: &mut WriteView, env: Env, name: &Name, table: &ObjectName, text: catalog::Comment) -> Result<()> {
    let t = required(w, env, table)?;
    let mut v = load(w, &t, name)?;
    v.comment = text;
    catalog::save_view(w, &v)
}

/// `DROP OWNED`: polityki przestają dotyczyć tych ról, a gdy żadna inna nie zostaje, znikają. Cudzych tabel to nie rusza.
pub fn forget(w: &mut WriteView, roles: &Roles, access: &AccessMap, ids: &[u32]) -> Result<()> {
    for mut v in catalog::load_all_policies(&mut *w)? {
        let Some(n) = PolicyName::of("", &v.name) else { continue };
        let Some(&id) = v.policy.as_ref().and_then(|p| p.roles.iter().find(|r| ids.contains(r))) else { continue };
        if !access.owns(roles, roles::acting().current, &Object::table_named(n.schema, n.table)) {
            let message = format!("role \"{}\" could not be removed from policy \"{}\" for table \"{}\"", roles.name_of(id)?, n.policy, n.table);
            notice("01006", message, None);
            continue;
        }
        if let Some(p) = &mut v.policy {
            p.roles.retain(|r| !ids.contains(r));
            match p.roles.is_empty() {
                true => catalog::drop_view(w, "", &v.name)?,
                false => catalog::save_view(w, &v)?,
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- egzekwowanie

/// Czy polityki tabeli ograniczają tę rolę? `Some(true)` = tak, choć ma prawa właściciela (`FORCE ROW LEVEL SECURITY`).
pub fn subject(roles: &Roles, access: &AccessMap, who: u32, t: &Table) -> Option<bool> {
    if !t.row_security || roles.has(who, BYPASSRLS) {
        return None;
    }
    let owner = access.owns(roles, who, &Object::table(t));
    (!owner || t.force_security).then_some(owner)
}

/// Polityki tabeli, które dotyczą roli czytającej ją w tej instrukcji.
#[derive(Debug)]
pub struct Rules {
    table: Arc<Table>,
    all: Arc<[View]>,
    /// Numery w `all`.
    mine: Vec<usize>,
    /// W czyim imieniu czytać tabele z podzapytań w politykach.
    guard: Guard,
}

/// Warunek na nowy albo zmieniany wiersz tabeli.
#[derive(Debug)]
pub struct Check {
    /// Nazwa polityki `RESTRICTIVE`.
    policy: Option<String>,
    pub expr: Bound,
}

/// Czego dotyczy niespełniony warunek (treść błędu).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Subject {
    /// Nowy wiersz, `WITH CHECK`.
    New,
    /// Wiersz, na który trafił `ON CONFLICT DO UPDATE`.
    Conflict,
    /// Wiersz celu `MERGE`.
    Target,
}

thread_local! {
    /// Tabele, których polityki właśnie wiążemy.
    static BINDING: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

/// Polityka może czytać własną tabelę, ale tylko gdy polityki, które obowiązują przy tym odczycie, same nie mają podzapytań (jak w PostgreSQL):
/// inaczej warunki rozwijałyby się bez końca.
struct Binding {
    nested: bool,
}

fn endless(t: &Table) -> Error {
    sql_err("42P17", format!("infinite recursion detected in policy for relation \"{}\"", t.name))
}

impl Binding {
    fn begin(t: &Table) -> Result<Binding> {
        BINDING.with_borrow_mut(|b| {
            let nested = match b.iter().filter(|&&id| id == t.id).count() {
                0 => false,
                1 => true,
                _ => return Err(endless(t)),
            };
            b.push(t.id);
            Ok(Binding { nested })
        })
    }

    fn check(&self, t: &Table, e: &Bound) -> Result<()> {
        if self.nested && e.any(&|b| matches!(b, Bound::Subquery(_))) { Err(endless(t)) } else { Ok(()) }
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        BINDING.with_borrow_mut(|b| {
            b.pop();
        });
    }
}

impl Rules {
    /// `None` = ta rola widzi wszystkie wiersze.
    pub fn of(session: &dyn Lookup, t: &Arc<Table>) -> Result<Option<Rules>> {
        if !t.row_security {
            return Ok(None);
        }
        let Some(who) = privileges::reader() else { return Ok(None) };
        let Some((roles, access)) = session.access()? else { return Ok(None) };
        let Some(owner) = subject(&roles, &access, who, t) else { return Ok(None) };
        if roles::acting().rows_off {
            let e = sql_err("42501", format!("query would be affected by row-level security policy for table \"{}\"", t.name));
            return Err(match owner {
                true => e.with_hint("To disable the policy for the table's owner, use ALTER TABLE NO FORCE ROW LEVEL SECURITY."),
                false => e,
            });
        }
        let all = session.policies(t)?;
        let applies = |v: &View| v.policy.as_ref().is_some_and(|p| p.roles.is_empty() || p.roles.iter().any(|&r| roles.can(who, r, roles::Via::Usage)));
        let mine: Vec<usize> = (0..all.len()).filter(|&i| applies(&all[i])).collect();
        if mine.iter().any(|&i| !all[i].reusable) {
            session.not_reusable();
        }
        let guard = match privileges::current() {
            Guard::Acting => Guard::Invoker, // nazwy wybrał twórca polityki, więc o schematy nie pytamy
            g => g,
        };
        Ok(Some(Rules { table: t.clone(), all, mine, guard }))
    }

    /// Warunki polityk dla polecenia: najpierw zwykłe połączone przez OR (`None`, gdy żadnej nie ma: wtedy nic nie wolno), potem
    /// `RESTRICTIVE` z nazwami. `new` = liczy się `WITH CHECK`, a gdy go nie ma, `USING`.
    fn conditions(&self, b: &Binder, command: PolicyCommand, new: bool) -> Result<(Option<Bound>, Vec<Check>)> {
        if b.level >= view::MAX_DEPTH {
            return Err(sql_err("54001", "row-level security policies are nested too deeply"));
        }
        let binding = Binding::begin(&self.table)?;
        let _guard = privileges::guard(self.guard);
        let _literals = zone::literals(zone::Literals::View);
        let tables = own_scope(&self.table);
        // polityka nie widzi parametrów, zmiennych ani WITH instrukcji
        let b = Binder { tables: &tables, level: b.level + 1, ..Binder::plain(&[], b.now, b.session) };
        let (mut any, mut restrictive) = (Vec::new(), Vec::new());
        for v in self.mine.iter().map(|&i| &self.all[i]) {
            let Some(p) = v.policy.as_ref().filter(|p| p.command == PolicyCommand::All || p.command == command) else { continue };
            let i = match (new && p.check, p.using) {
                (true, _) => 1,
                (false, true) => 0,
                (false, false) => continue,
            };
            let e = plan::item_exprs(&v.query).nth(i).ok_or_else(|| sql_err("XX000", "policy text has an unexpected form"))?;
            let expr = b.boolean(e, "POLICY")?;
            binding.check(&self.table, &expr)?;
            if p.permissive {
                any.push(expr);
            } else {
                restrictive.push(Check { policy: v.policy_name().map(|n| n.policy.to_string()), expr });
            }
        }
        let any = match any.len() {
            0 => None,
            1 => any.pop(),
            _ => Some(Bound::Or(any)),
        };
        Ok((any, restrictive))
    }

    /// Które istniejące wiersze widzi to polecenie: części warunku w kolejności sprawdzania.
    pub fn using(&self, b: &Binder, command: PolicyCommand) -> Result<Vec<Bound>> {
        let (any, restrictive) = self.conditions(b, command, false)?;
        // jak w PostgreSQL bez żadnej zwykłej polityki reszta nie ma znaczenia
        let Some(any) = any else { return Ok(vec![Bound::Const(Value::Boolean(false))]) };
        Ok(restrictive.into_iter().map(|c| c.expr).chain([any]).filter(|e| !always(e)).collect())
    }

    /// Dopisuje warunki, które musi spełnić wiersz. `using` = sprawdzamy istniejący wiersz albo widoczność nowego, więc liczy się `USING`.
    pub fn checks(&self, b: &Binder, command: PolicyCommand, using: bool, out: &mut Vec<Check>) -> Result<()> {
        let (any, restrictive) = self.conditions(b, command, !using)?;
        match any {
            None => out.push(Check { policy: None, expr: Bound::Const(Value::Boolean(false)) }),
            Some(expr) => out.extend(std::iter::once(Check { policy: None, expr }).chain(restrictive).filter(|c| !always(&c.expr))),
        }
        Ok(())
    }
}

fn always(e: &Bound) -> bool {
    matches!(e, Bound::Const(Value::Boolean(true)))
}

/// Sprawdza wiersz tabeli `t`.
pub fn enforce(checks: &[Check], subject: Subject, t: &Table, row: &[Value], cx: Subqueries) -> Result<()> {
    for c in checks {
        if eval_bool(&c.expr, row, cx)? != Some(true) {
            let policy = c.policy.as_ref().map_or(String::new(), |p| format!(" \"{p}\""));
            let (what, clause) = match subject {
                Subject::New => ("new", ""),
                Subject::Conflict => ("new", " (USING expression)"),
                Subject::Target => ("target", " (USING expression)"),
            };
            return Err(sql_err("42501", format!("{what} row violates row-level security policy{policy}{clause} for table \"{}\"", t.name)));
        }
    }
    Ok(())
}

/// Dokłada warunki polityk przed warunek użytkownika.
pub fn before(parts: Vec<Bound>, user: Option<Bound>) -> Option<Bound> {
    if parts.is_empty() {
        return user;
    }
    let mut out = None;
    parts.into_iter().chain(user.into_iter().flat_map(plan::split)).for_each(|e| plan::add(&mut out, e));
    out
}
