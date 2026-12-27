//! `GRANT`/`REVOKE ... ON obiekt` i `ALTER ... OWNER TO`. Kto nadaje, co dzieje się z prawami nadanymi dalej i kiedy jest ostrzeżenie zamiast
//! błędu, wyznaczają te same reguły co w PostgreSQL.

use std::collections::BTreeSet;

use super::super::ast::{CommentOn, FunctionRef, GrantOn, Name, ObjectName, Privileges, RoleSpec, RoutineKind};
use super::super::catalog::{self, UserType};
use super::super::exec::Env;
use super::super::roles::change::resolve;
use super::super::routine::{self, Function, Notice, warn};
use super::super::view;
use super::super::{comment, ddl, operator};
use super::*;
use crate::error::sql_err_at;
use crate::pager::WriteView;

pub(super) fn known(w: &mut WriteView, env: Env) -> Result<Known> {
    let objects = &env.shared.objects;
    Ok((objects.roles(w, env.private)?, objects.access(w, env.private)?))
}

// ---------------------------------------------------------------- lista nadań

/// Prawa nadawania, które rola ma według listy (właściciel zawsze wszystkie).
fn options(roles: &Roles, list: &[Grant], who: u32, owner: u32) -> u16 {
    let closure = closure(roles, who);
    if closure.contains(&owner) {
        return u16::MAX;
    }
    list.iter().filter(|g| closure.contains(&g.grantee)).fold(0, |p, g| p | g.options)
}

pub(super) struct List<'a> {
    pub roles: &'a Roles,
    pub owner: u32,
    pub list: Vec<Grant>,
}

impl List<'_> {
    pub fn add(&mut self, new: Grant) -> Result<()> {
        if new.options != 0 {
            self.check_circle(&new)?;
        }
        match self.list.iter_mut().find(|g| (g.grantee, g.grantor) == (new.grantee, new.grantor)) {
            Some(g) => {
                g.privs |= new.privs;
                g.options |= new.options;
            }
            None => self.list.push(new),
        }
        Ok(())
    }

    /// Prawa nadawania nie wolno oddać temu, od kogo samemu się je ma.
    fn check_circle(&self, new: &Grant) -> Result<()> {
        if new.grantor == self.owner {
            return Ok(());
        }
        let mut rest = List { roles: self.roles, owner: self.owner, list: self.list.clone() };
        while let Some(g) = rest.list.iter().find(|g| g.grantee == new.grantee && g.options != 0).copied() {
            rest.remove(&g, true)?;
        }
        match new.options & !options(self.roles, &rest.list, new.grantor, self.owner) {
            0 => Ok(()),
            _ => Err(sql_err("0LP01", "grant options cannot be granted back to your own grantor")),
        }
    }

    /// Odbiera rolom `ids` wszystko, kto by tego nie nadał, razem z tym, co nadały dalej.
    pub fn forget(&mut self, ids: &[u32]) -> Result<()> {
        while let Some(g) = self.list.iter().find(|g| ids.contains(&g.grantee)).copied() {
            self.remove(&g, true)?;
        }
        Ok(())
    }

    /// Odbiera `old.privs` i `old.options`; prawa nadane dalej dzięki odebranym znikają (`cascade`) albo nie pozwalają na zmianę.
    pub fn remove(&mut self, old: &Grant, cascade: bool) -> Result<()> {
        let Some(i) = self.list.iter().position(|g| (g.grantee, g.grantor) == (old.grantee, old.grantor)) else { return Ok(()) };
        let g = &mut self.list[i];
        let lost = g.options & (old.options | old.privs);
        g.privs &= !old.privs;
        g.options &= !lost;
        if g.privs == 0 {
            self.list.remove(i);
        }
        let lost = lost & !options(self.roles, &self.list, old.grantee, self.owner);
        while lost != 0
            && let Some(g) = self.list.iter().find(|g| g.grantor == old.grantee && g.privs & lost != 0).copied()
        {
            if !cascade {
                return Err(sql_err("2BP01", "dependent privileges exist").with_hint("Use CASCADE to revoke them too."));
            }
            self.remove(&Grant { privs: g.privs & lost, options: g.options & lost, ..g }, true)?;
        }
        Ok(())
    }
}

/// W czyim imieniu nadaje bieżąca rola i które prawa może nadać: dokładnie roli z `GRANTED BY`, a bez niej najbliższej ze swoich ról, która
/// może nadać najwięcej (administrator zawsze jako właściciel).
fn grantor(roles: &Roles, lists: &[&[Grant]], owner: u32, privs: u16, by: Option<u32>) -> (u32, u16) {
    let direct = |role: u32| match role == owner {
        true => privs,
        false => lists.iter().flat_map(|l| l.iter()).filter(|g| g.grantee == role).fold(0, |p, g| p | g.options) & privs,
    };
    if let Some(by) = by {
        return (by, direct(by));
    }
    let me = acting().current;
    if roles.is_superuser(me) {
        return (owner, privs);
    }
    let mut best = (me, 0u16);
    for role in closure(roles, me) {
        let may = direct(role);
        if may.count_ones() > best.1.count_ones() {
            best = (role, may);
        }
    }
    best
}

// ---------------------------------------------------------------- GRANT i REVOKE

/// Obiekt instrukcji i nazwy jego kolumn (gdy jest relacją).
struct Target {
    object: Object,
    columns: Vec<String>,
}

fn missing_relation(n: &ObjectName) -> Error {
    sql_err_at("42P01", format!("relation \"{}\" does not exist", n.name.text), n.pos())
}

fn relation(w: &mut WriteView, env: Env, n: &ObjectName) -> Result<Target> {
    let (objects, path) = (&env.shared.objects, env.search_path());
    if let Some(t) = objects.resolve_table(&mut *w, env.private, path, n)? {
        return Ok(Target { object: Object::table(&t), columns: t.columns.iter().map(|c| c.name.clone()).collect() });
    }
    if let Some(v) = objects.resolve_view(&mut *w, env.private, path, n)? {
        return Ok(Target { object: Object::view(&v), columns: v.columns.iter().map(|c| c.name.clone()).collect() });
    }
    if let Some(s) = objects.resolve_sequence(&mut *w, env.private, path, n.schema_str(), &n.name.text)? {
        return Ok(Target { object: Object::sequence(&s.schema, &s.name), columns: Vec::new() });
    }
    match ddl::resolve_index_owner(w, env, n)? {
        Some(_) => Err(sql_err_at("42809", format!("\"{}\" is an index", n.name.text), n.pos())),
        None => Err(missing_relation(n)),
    }
}

fn routine_target(w: &mut WriteView, env: Env, f: &FunctionRef, kind: RoutineKind) -> Result<Object> {
    let found = routine::resolve_target(w, env, f, kind)?.ok_or_else(|| routine::missing(f, kind))?;
    Ok(Object::function(&found))
}

fn user_type(w: &mut WriteView, env: Env, n: &ObjectName) -> Result<UserType> {
    let found = env.shared.objects.resolve_type(&mut *w, env.private, env.search_path(), n)?;
    found.ok_or_else(|| crate::error::unknown_type(n))
}

pub(super) fn existing_schema(w: &mut WriteView, n: &Name) -> Result<()> {
    match catalog::schema_exists(&mut *w, &n.text)? {
        true => Ok(()),
        false => Err(sql_err_at("3F000", format!("schema \"{}\" does not exist", n.text), n.pos)),
    }
}

fn targets(w: &mut WriteView, env: Env, on: &GrantOn) -> Result<Vec<Target>> {
    let plain = |object: Object| Target { object, columns: Vec::new() };
    let mut out = Vec::new();
    match on {
        GrantOn::Relations(list) => {
            for n in list {
                out.push(relation(w, env, n)?);
            }
        }
        GrantOn::Sequences(list) => {
            for n in list {
                let t = relation(w, env, n)?;
                if t.object.kind != Kind::Sequence {
                    return Err(view::not_a(&n.name, "sequence"));
                }
                out.push(t);
            }
        }
        GrantOn::Routines(list, kind) => {
            for f in list {
                out.push(plain(routine_target(w, env, f, *kind)?));
            }
        }
        GrantOn::Types(list) => {
            for n in list {
                let t = user_type(w, env, n)?;
                if let UserType::Multirange(_) = t {
                    let e = sql_err_at("0LP01", "cannot set privileges of multirange types", n.pos());
                    return Err(e.with_hint("Set the privileges of the range type instead."));
                }
                out.push(plain(Object::user_type(&t)));
            }
        }
        GrantOn::Domains(list) => {
            for n in list {
                let o = Object::user_type(&user_type(w, env, n)?);
                if o.kind != Kind::Domain {
                    return Err(sql_err_at("42809", format!("\"{}\" is not a domain", n.name.text), n.pos()));
                }
                out.push(plain(o));
            }
        }
        GrantOn::Schemas(list) => {
            for n in list {
                existing_schema(w, n)?;
                out.push(plain(Object::schema(&n.text)));
            }
        }
        GrantOn::Databases(list) => {
            for n in list {
                let db = Object::database();
                if n.text != db.name {
                    return Err(sql_err_at("3D000", format!("database \"{}\" does not exist", n.text), n.pos));
                }
                out.push(plain(db));
            }
        }
        GrantOn::AllTables(list) | GrantOn::AllSequences(list) | GrantOn::AllRoutines(list, _) => {
            for n in list {
                existing_schema(w, n)?;
                if !env.shared.objects.usable(&mut *w, env.private, &n.text)? {
                    return Err(denied(&Object::schema(&n.text)));
                }
                all_in(w, on, &n.text, &mut out)?;
            }
        }
    }
    Ok(out)
}

fn all_in(w: &mut WriteView, on: &GrantOn, schema: &str, out: &mut Vec<Target>) -> Result<()> {
    let mut add = |object: Object, columns: Vec<String>| out.push(Target { object, columns });
    match on {
        GrantOn::AllTables(_) => {
            for t in catalog::load_tables_in(&mut *w, schema)? {
                add(Object::table(&t), t.columns.iter().map(|c| c.name.clone()).collect());
            }
            for v in catalog::load_views_in(&mut *w, schema)?.iter().filter(|v| !v.materialized) {
                add(Object::view(v), v.columns.iter().map(|c| c.name.clone()).collect());
            }
        }
        GrantOn::AllSequences(_) => {
            for s in catalog::load_sequences_in(&mut *w, schema)? {
                add(Object::sequence(schema, &s.name), Vec::new());
            }
        }
        GrantOn::AllRoutines(_, kind) => {
            let wanted = |f: &&Function| match kind {
                RoutineKind::Function => !f.is_procedure(),
                RoutineKind::Procedure => f.is_procedure(),
                _ => true,
            };
            for f in catalog::load_functions_in(&mut *w, schema)?.iter().filter(wanted) {
                add(Object::function(f), Vec::new());
            }
        }
        _ => {}
    }
    Ok(())
}

/// Rodzaj obiektu w błędzie o niepasującym uprawnieniu i to, co wolno nadać.
fn allowed(on: &GrantOn) -> (&'static str, u16) {
    match on {
        GrantOn::Relations(_) | GrantOn::AllTables(_) => ("relation", Kind::Table.all() | Kind::Sequence.all()),
        GrantOn::Sequences(_) | GrantOn::AllSequences(_) => ("sequence", Kind::Sequence.all()),
        GrantOn::Routines(_, RoutineKind::Procedure) | GrantOn::AllRoutines(_, RoutineKind::Procedure) => ("procedure", EXECUTE),
        GrantOn::Routines(_, RoutineKind::Any) | GrantOn::AllRoutines(_, RoutineKind::Any) => ("routine", EXECUTE),
        GrantOn::Routines(..) | GrantOn::AllRoutines(..) => ("function", EXECUTE),
        GrantOn::Types(_) => ("type", USAGE),
        GrantOn::Domains(_) => ("domain", USAGE),
        GrantOn::Schemas(_) => ("schema", Kind::Schema.all()),
        GrantOn::Databases(_) => ("database", Kind::Database.all()),
    }
}

pub fn right_name(right: u16) -> &'static str {
    NAMES.iter().find(|n| n.1 & right != 0).map_or("", |n| n.0)
}

pub(super) fn right(name: &Name) -> Result<u16> {
    let found = NAMES.iter().find(|n| n.0.eq_ignore_ascii_case(&name.text)).map(|n| n.1).or((name.text == "temp").then_some(TEMP));
    found.ok_or_else(|| sql_err_at("42601", format!("unrecognized privilege type \"{}\"", name.text), name.pos))
}

/// Jedna lista nadań do zmiany: całego obiektu albo jednej kolumny.
struct Change<'a> {
    s: &'a Privileges,
    grantees: &'a [u32],
    object: &'a Object,
    column: Option<&'a str>,
    /// Rola z `GRANTED BY`.
    by: Option<u32>,
    /// `ALL`: brak części praw nie jest wart ostrzeżenia.
    all: bool,
    privs: u16,
    /// Kolumna dopisana przez `REVOKE` na całej tabeli: gdy nie ma czego odebrać, cisza.
    implied: bool,
}

impl Change<'_> {
    fn label(&self) -> String {
        match self.column {
            Some(c) => format!("column \"{c}\" of relation \"{}\"", self.object.name),
            None => format!("\"{}\"", self.object.name),
        }
    }

    fn apply(&self, (roles, map): &Known, access: &mut Access) -> Result<()> {
        let whole = access.grants(self.object);
        let own = self.column.map(|c| access.columns.get(c).cloned().unwrap_or_default());
        let lists: Vec<&[Grant]> = own.iter().map(Vec::as_slice).chain([whole.as_slice()]).collect();
        let (grantor, may) = grantor(roles, &lists, access.owner, self.privs, self.by);
        if may == 0 {
            let rights = self.column.map_or_else(|| map.rights(roles, grantor, self.object), |c| map.column_rights(roles, grantor, self.object, c));
            let options = lists.iter().flat_map(|l| l.iter()).any(|g| closure(roles, grantor).contains(&g.grantee) && g.options != 0);
            if rights == 0 && !options {
                return Err(match self.column {
                    _ if self.implied => return Ok(()),
                    Some(c) => sql_err("42501", format!("permission denied for column \"{c}\" of relation \"{}\"", self.object.name)),
                    None => denied(self.object),
                });
            }
        }
        let (code, verb) = if self.s.grant { ("01007", "were granted") } else { ("01006", "could be revoked") };
        let warning = match may {
            _ if self.implied => None,
            0 => Some("no privileges"),
            m if !self.all && m != self.privs => Some("not all privileges"),
            _ => None,
        };
        if let Some(what) = warning {
            routine::emit_notice(Notice { code, message: format!("{what} {verb} for {}", self.label()), detail: None, hint: None });
        }
        if may == 0 {
            return Ok(());
        }
        let mut list = List { roles, owner: access.owner, list: own.unwrap_or(whole) };
        for &grantee in self.grantees {
            let options = if self.s.option || !self.s.grant { may } else { 0 };
            if self.s.grant {
                list.add(Grant { grantee, grantor, privs: may, options })?;
            } else {
                list.remove(&Grant { grantee, grantor, privs: if self.s.option { 0 } else { may }, options }, self.s.cascade)?;
            }
        }
        let list = list.list;
        match self.column {
            Some(c) if list.is_empty() => {
                access.columns.remove(c);
            }
            Some(c) => {
                access.columns.insert(c.to_string(), list);
            }
            None => access.acl = Some(list),
        }
        Ok(())
    }
}

pub fn run(w: &mut WriteView, env: Env, s: &Privileges) -> Result<()> {
    let (roles, _) = known(w, env)?;
    let targets = targets(w, env, &s.on)?;
    let mut grantees = Vec::new();
    for r in &s.roles {
        grantees.push(r.as_ref().map_or(Ok(PUBLIC), |r| resolve(&roles, r).map(|r| r.id))?);
    }
    let (what, allowed) = allowed(&s.on);
    let is_relation = matches!(s.on, GrantOn::Relations(_));
    // prawa do całego obiektu (`None` = wszystkie) i do kolumn
    let mut whole: Option<u16> = Some(0);
    let mut columns: Vec<(u16, bool, &[Name])> = Vec::new();
    for (name, on_columns) in &s.list {
        let privs = name.as_ref().map(right).transpose()?;
        if let Some(p) = privs
            && p & !allowed != 0
        {
            return Err(sql_err("0LP01", format!("invalid privilege type {} for {what}", right_name(p))));
        }
        if on_columns.is_empty() {
            whole = whole.zip(privs).map(|(a, b)| a | b);
            continue;
        }
        if !is_relation {
            return Err(sql_err("0LP01", "column privileges are only valid for relations"));
        }
        if let Some(p) = privs.filter(|p| p & !COLUMN != 0) {
            return Err(sql_err("0LP01", format!("invalid privilege type {} for column", right_name(p))));
        }
        columns.push((privs.unwrap_or(COLUMN), privs.is_none(), on_columns));
    }
    if s.grant && s.option && grantees.contains(&PUBLIC) {
        return Err(sql_err("0LP01", "grant options can only be granted to roles"));
    }
    for t in &targets {
        change(w, env, s, t, whole, &columns, &grantees)?;
    }
    Ok(())
}

fn change(w: &mut WriteView, env: Env, s: &Privileges, t: &Target, whole: Option<u16>, columns: &[(u16, bool, &[Name])], grantees: &[u32]) -> Result<()> {
    let o = &t.object;
    let known = known(w, env)?;
    let by = s.by.as_ref().map(|r| resolve(&known.0, r)).transpose()?;
    if let Some(r) = by
        && !known.0.can(acting().current, r.id, Via::Usage)
    {
        return Err(sql_err("42501", format!("must inherit privileges of role \"{}\"", r.name)));
    }
    let by = by.map(|r| r.id);
    let before = known.1.of(o);
    let mut access = before.clone();
    let mut privs = whole.unwrap_or(o.kind.all());
    if privs & !o.kind.all() != 0 {
        if o.kind != Kind::Sequence {
            return Err(sql_err("0LP01", format!("invalid privilege type {} for table", right_name(privs & !o.kind.all()))));
        }
        warn(format!("sequence \"{}\" only supports USAGE, SELECT, and UPDATE privileges", o.name));
        privs &= o.kind.all();
    }
    let change = |column, all, privs, implied| Change { s, grantees, object: o, column, by, all, privs, implied };
    if privs != 0 {
        change(None, whole.is_none(), privs, false).apply(&known, &mut access)?;
    }
    // odebranie prawa do tabeli odbiera je też na jej kolumnach
    if !s.grant && privs & COLUMN != 0 {
        for c in before.columns.keys() {
            change(Some(c), true, privs & COLUMN, true).apply(&known, &mut access)?;
        }
    }
    let mut done = BTreeSet::new();
    for (privs, all, names) in columns {
        for n in *names {
            if o.kind == Kind::Sequence || !t.columns.contains(&n.text) {
                return Err(sql_err_at("42703", format!("column \"{}\" of relation \"{}\" does not exist", n.text, o.name), n.pos));
            }
            if done.insert((n.text.as_str(), *privs)) {
                change(Some(&n.text), *all, *privs, false).apply(&known, &mut access)?;
            }
        }
    }
    if access != before { save(w, &o.key, &access) } else { Ok(()) }
}

// ---------------------------------------------------------------- właściciele

/// Obiekt `ALTER ... OWNER TO`; `None` = nie ma go, a `if_exists` na to pozwala.
fn owned(w: &mut WriteView, env: Env, on: &CommentOn, if_exists: bool) -> Result<Option<Object>> {
    if !comment::require(w, env, on, if_exists)? {
        return Ok(None);
    }
    Ok(Some(match on {
        CommentOn::Table(n) | CommentOn::View(n) | CommentOn::MatView(n) | CommentOn::Sequence(n) => relation(w, env, n)?.object,
        CommentOn::Type(n) | CommentOn::Domain(n) => {
            let t = user_type(w, env, n)?;
            if let UserType::Multirange(r) = &t {
                let e = sql_err_at("42809", format!("cannot alter multirange type {}", r.display_name(true)), n.pos());
                return Err(e.with_hint(format!("You can alter type {}, which will alter the multirange type as well.", r.display_name(false))));
            }
            Object::user_type(&t)
        }
        CommentOn::Routine(f, kind) => routine_target(w, env, f, *kind)?,
        CommentOn::Operator(f) => Object::operator(&operator::required(w, env, f)?),
        CommentOn::Text(what, n) => tsobject::privilege_object(&tsobject::required(w, env, *what, n)?),
        CommentOn::Schema(n) => Object::schema(&n.text),
        CommentOn::Collation(n) => {
            let c = env.shared.objects.resolve_collation(&mut *w, true, env.search_path(), n)?;
            let c = c.ok_or_else(|| super::super::collation::unknown(&n.name))?;
            if c.schema == "pg_catalog" {
                return Err(sql_err_at("0A000", format!("cannot alter built-in collation \"{}\"", n.name.text), n.pos()));
            }
            Object::collation(&c.schema, &c.name)
        }
        _ => return Err(sql_err("XX000", "this object has no owner")),
    }))
}

/// Rola z `OWNER TO` albo `AUTHORIZATION`. Dopóki nikt nie utworzył żadnej roli, nieznana nazwa jest tylko ostrzeżeniem: tak wygląda schemat
/// przeniesiony z PostgreSQL do bazy, w której ról się nie używa.
pub fn new_owner(w: &mut WriteView, env: Env, clause: &str, to: &RoleSpec) -> Result<Option<u32>> {
    let (roles, _) = known(w, env)?;
    match to {
        RoleSpec::Name(n) if roles.list.len() == 1 && roles.by_name(&n.text).is_none() => {
            warn(format!("{clause} is ignored: role \"{}\" does not exist", n.text));
            Ok(None)
        }
        _ => resolve(&roles, to).map(|r| Some(r.id)),
    }
}

/// Bieżąca rola musi móc wcielić się w nowego właściciela.
pub fn check_set_role(roles: &Roles, new: u32) -> Result<()> {
    match roles.can(acting().current, new, Via::Set) {
        true => Ok(()),
        false => Err(sql_err("42501", format!("must be able to SET ROLE \"{}\"", roles.name_of(new)?))),
    }
}

pub fn set_owner(w: &mut WriteView, env: Env, on: &CommentOn, if_exists: bool, to: &RoleSpec) -> Result<()> {
    let Some(o) = owned(w, env, on, if_exists)? else { return Ok(()) };
    let Some(new) = new_owner(w, env, "OWNER TO", to)? else { return Ok(()) };
    change_owner(w, env, &o, new)
}

/// `ALTER TABLE nazwa OWNER TO`: `nazwa` może też być widokiem, sekwencją albo indeksem.
pub fn set_relation_owner(w: &mut WriteView, env: Env, n: &ObjectName, if_exists: bool, to: &RoleSpec) -> Result<()> {
    if !comment::require_relation(w, env, n, if_exists)? {
        return Ok(());
    }
    if let Some((schema, table)) = ddl::resolve_index_owner(w, env, n)? {
        let (_, access) = known(w, env)?;
        let table = catalog::load(&mut *w, &schema, &table)?.ok_or_else(|| missing_relation(n))?;
        if new_owner(w, env, "OWNER TO", to)?.is_some_and(|new| new != access.owner(&Object::table(&table))) {
            let hint = Some("Change the ownership of the index's table instead.".into());
            routine::emit_notice(Notice { code: "42809", message: format!("cannot change owner of index \"{}\"", n.name.text), detail: None, hint });
        }
        return Ok(());
    }
    let o = relation(w, env, n)?.object;
    let Some(new) = new_owner(w, env, "OWNER TO", to)? else { return Ok(()) };
    change_owner(w, env, &o, new)
}

fn change_owner(w: &mut WriteView, env: Env, o: &Object, new: u32) -> Result<()> {
    let (roles, access) = known(w, env)?;
    let me = acting().current;
    let old = access.owner(o);
    let schema = catalog::schema_of_key(&o.key);
    if old == new {
        return Ok(());
    }
    if !roles.is_superuser(me) {
        if !access.owns(&roles, me, o) {
            return Err(not_owner(o));
        }
        check_set_role(&roles, new)?;
        match schema {
            // nowy właściciel musi móc sam utworzyć taki obiekt; przy schemacie liczy się ten, kto go oddaje
            Some(s) if access.rights(&roles, new, &Object::schema(s)) & CREATE == 0 => return Err(denied(&Object::schema(s))),
            None if access.rights(&roles, me, &Object::database()) & CREATE == 0 => return Err(denied(&Object::database())),
            _ => {}
        }
    }
    let mut moved = vec![o.clone()];
    if let Some(s) = schema
        && matches!(o.kind, Kind::Table | Kind::Sequence)
    {
        for t in catalog::load_tables_in(&mut *w, s)? {
            for seq in t.columns.iter().filter_map(|c| c.sequence.as_deref()) {
                if o.kind == Kind::Table && t.name == o.name {
                    moved.push(Object::sequence(s, seq));
                } else if o.kind == Kind::Sequence && seq == o.name {
                    let detail = format!("Sequence \"{seq}\" is linked to table \"{}\".", t.name);
                    return Err(sql_err("0A000", format!("cannot change owner of sequence \"{seq}\"")).with_detail(detail));
                }
            }
        }
    }
    for o in &moved {
        let mut a = access.of(o);
        hand_over(&mut a, new);
        save(w, &o.key, &a)?;
    }
    Ok(())
}

/// Nowy właściciel przejmuje też to, co stary nadał i dostał.
pub fn hand_over(a: &mut Access, new: u32) {
    let old = std::mem::replace(&mut a.owner, new);
    for list in a.acl.iter_mut().chain(a.columns.values_mut()) {
        let swap = |id: u32| if id == old { new } else { id };
        *list = merge(std::mem::take(list).into_iter().map(|g| Grant { grantee: swap(g.grantee), grantor: swap(g.grantor), ..g }));
    }
}

/// Nadania od tej samej roli dla tej samej roli stają się jednym.
pub(super) fn merge(list: impl Iterator<Item = Grant>) -> Vec<Grant> {
    let mut merged: Vec<Grant> = Vec::new();
    for g in list {
        match merged.iter_mut().find(|m| (m.grantee, m.grantor) == (g.grantee, g.grantor)) {
            Some(m) => {
                m.privs |= g.privs;
                m.options |= g.options;
            }
            None => merged.push(g),
        }
    }
    merged
}
