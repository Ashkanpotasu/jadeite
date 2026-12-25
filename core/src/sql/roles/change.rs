//! Instrukcje zmieniające role: `CREATE`/`ALTER`/`DROP ROLE`, `GRANT rola TO rola`, `REVOKE`. Kto może co zrobić, mówią reguły PostgreSQL 16+:
//! sama cecha `CREATEROLE` nie wystarcza, trzeba jeszcze mieć daną rolę z prawem nadawania (`ADMIN`).

use std::cell::Cell;
use super::super::ast::{Name, RoleChange, RoleGrant, RoleOption, RoleSpec, SetArg};
use super::super::catalog::{self, Comment};
use super::super::exec::Env;
use super::super::routine::{self, Notice};
use super::super::types::{DataType, Value, parse_text};
use super::*;
use crate::pager::WriteView;

fn denied(what: &str, detail: String) -> Error {
    sql_err("42501", format!("permission denied to {what}")).with_detail(detail)
}

fn notice(message: String) {
    routine::emit_notice(Notice { code: "00000", message, detail: None, hint: None });
}

fn flag_name(flag: u8) -> &'static str {
    match flag {
        SUPERUSER => "SUPERUSER",
        CREATEDB => "CREATEDB",
        REPLICATION => "REPLICATION",
        BYPASSRLS => "BYPASSRLS",
        _ => "CREATEROLE",
    }
}

fn roles(w: &mut WriteView, env: Env) -> Result<Arc<Roles>> {
    env.shared.objects.roles(w, env.private)
}

/// Rola wskazana nazwą albo słowem `CURRENT_USER`.
pub fn resolve<'r>(roles: &'r Roles, spec: &RoleSpec) -> Result<&'r Role> {
    let id = match spec {
        RoleSpec::Name(n) => return roles.named(n),
        RoleSpec::Current => acting().current,
        RoleSpec::Session => acting().session,
    };
    roles.by_id(id).ok_or_else(|| sql_err("42704", "the role of this session was dropped"))
}

/// Nazwa dla nowej roli.
fn check_name(name: &Name) -> Result<()> {
    let reserved = || sql_err_at("42939", format!("role name \"{}\" is reserved", name.text), name.pos);
    if name.text == "public" || name.text == "none" {
        return Err(reserved());
    }
    if name.text.starts_with("pg_") {
        return Err(reserved().with_detail("Role names starting with \"pg_\" are reserved."));
    }
    Ok(())
}

/// Wpisuje opcje do opisu roli.
fn apply(r: &mut Role, options: &[RoleOption]) -> Result<()> {
    for o in options {
        match o {
            RoleOption::Flag(flag, on) => r.flags = if *on { r.flags | flag } else { r.flags & !flag },
            RoleOption::Connections(n) => {
                if *n < -1 {
                    return Err(sql_err("22023", format!("invalid connection limit: {n}")));
                }
                r.connections = u32::try_from(*n).ok();
            }
            RoleOption::Password(None) => r.password = None,
            RoleOption::Password(Some(p)) if p.is_empty() => {
                notice("empty string is not a valid password, clearing password".into());
                r.password = None;
            }
            RoleOption::Password(Some(p)) => {
                let digest = p.strip_prefix("md5").is_some_and(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()));
                if digest {
                    return Err(sql_err("0A000", "a password hashed with MD5 cannot be used").with_hint("Set the password again as plain text."));
                }
                r.password = Some(PasswordHash::from_postgres(p).map_or_else(|| PasswordHash::new(p), Ok)?);
            }
            RoleOption::ValidUntil(t) if t.trim().eq_ignore_ascii_case("infinity") => r.valid_until = None,
            RoleOption::ValidUntil(t) => {
                let Value::Timestamptz(t) = parse_text(t, DataType::Timestamptz(6))? else { return Err(sql_err("XX000", "not a timestamp")) };
                r.valid_until = Some(t);
            }
            RoleOption::In(_) | RoleOption::Members(_) | RoleOption::Admins(_) => {} // członkostwo nadaje `create`
        }
    }
    Ok(())
}

pub fn create(w: &mut WriteView, env: Env, name: &Name, options: &[RoleOption]) -> Result<()> {
    let all = roles(w, env)?;
    let me = acting().current;
    let may = |flag: u8, what: String| if all.has(me, flag) { Ok(()) } else { Err(denied("create role", format!("Only roles with the \"{}\" attribute may create {what}.", flag_name(flag)))) };
    may(CREATEROLE, "roles".into())?;
    for o in options {
        if let RoleOption::Flag(flag @ (SUPERUSER | CREATEDB | REPLICATION | BYPASSRLS), true) = o {
            may(*flag, format!("roles with the \"{}\" attribute", flag_name(*flag)))?;
        }
    }
    check_name(name)?;
    if all.by_name(&name.text).is_some() {
        return Err(sql_err_at("42710", format!("role \"{}\" already exists", name.text), name.pos));
    }
    let mut role = Role { flags: INHERIT, name: name.text.clone(), ..Roles::default().list.remove(0) };
    apply(&mut role, options)?;
    role.id = catalog::new_id(w, &env.shared.objects)?;
    save(w, &role)?;
    let new = RoleSpec::Name(name.clone());
    let list = |want: fn(&RoleOption) -> Option<&Vec<RoleSpec>>| options.iter().filter_map(want).flatten().cloned().collect::<Vec<_>>();
    for parent in list(|o| if let RoleOption::In(l) = o { Some(l) } else { None }) {
        let all = roles(w, env)?;
        let parent = resolve(&all, &parent)?.id;
        may_grant(&all, me, parent, true)?;
        add(w, env, parent, &[role.id], RoleGrant::default(), None)?;
    }
    if !all.is_superuser(me) {
        // twórca zarządza swoją rolą, ale nie dostaje jej uprawnień
        save_membership(w, &Membership { role: role.id, member: me, grantor: ADMIN, admin: true, inherit: false, set: false })?;
    }
    let members = list(|o| if let RoleOption::Members(l) = o { Some(l) } else { None });
    let admins = list(|o| if let RoleOption::Admins(l) = o { Some(l) } else { None });
    for (members, admin) in [(members, None), (admins, Some(true))] {
        if !members.is_empty() {
            grant(w, env, std::slice::from_ref(&new), &members, RoleGrant { admin, ..RoleGrant::default() }, None)?;
        }
    }
    Ok(())
}

/// Czy bieżąca rola może zmieniać `role`? Własną także bez tego prawa, gdy `own`.
fn may_alter(all: &Roles, role: &Role, own: bool, what: &str) -> Result<()> {
    let me = acting().current;
    if all.is_superuser(me) || own && role.id == me {
        return Ok(());
    }
    if role.flags & SUPERUSER != 0 {
        return Err(denied(what, format!("Only roles with the \"SUPERUSER\" attribute may {} roles with the \"SUPERUSER\" attribute.", verb(what))));
    }
    if all.has(me, CREATEROLE) && all.is_admin_of(me, role.id) {
        return Ok(());
    }
    let detail = format!("Only roles with the \"CREATEROLE\" attribute and the \"ADMIN\" option on role \"{}\" may {} this role.", role.name, verb(what));
    Err(denied(what, detail))
}

fn verb(what: &str) -> &str {
    what.split(' ').next().unwrap_or(what)
}

pub fn alter(w: &mut WriteView, env: Env, spec: &RoleSpec, change: &RoleChange) -> Result<()> {
    let all = roles(w, env)?;
    let mut role = resolve(&all, spec)?.clone();
    let me = acting().current;
    match change {
        RoleChange::Options(options) => {
            let sets = |flag: u8| options.iter().any(|o| matches!(o, RoleOption::Flag(f, _) if *f == flag));
            let only_password = options.iter().all(|o| matches!(o, RoleOption::Password(_)));
            let may_set = |flag: u8| match all.has(me, flag) || !sets(flag) {
                true => Ok(()),
                false => Err(denied("alter role", format!("Only roles with the \"{0}\" attribute may change the \"{0}\" attribute.", flag_name(flag)))),
            };
            may_set(SUPERUSER)?;
            may_alter(&all, &role, only_password, "alter role")?;
            [CREATEDB, REPLICATION, BYPASSRLS].into_iter().try_for_each(may_set)?;
            apply(&mut role, options)?;
            if role.id == ADMIN && role.flags & SUPERUSER == 0 {
                return Err(sql_err("0A000", "permission denied to alter role").with_detail("The bootstrap superuser must have the \"SUPERUSER\" attribute."));
            }
            save(w, &role)
        }
        RoleChange::Rename(new) => {
            for (id, who) in [(acting().session, "session"), (me, "current")] {
                if role.id == id {
                    return Err(sql_err("0A000", format!("{who} user cannot be renamed")));
                }
            }
            check_name(new)?;
            if all.by_name(&new.text).is_some() {
                return Err(sql_err_at("42710", format!("role \"{}\" already exists", new.text), new.pos));
            }
            may_alter(&all, &role, false, "rename role")?;
            remove(w, &role.name)?;
            role.name.clone_from(&new.text);
            save(w, &role)
        }
        RoleChange::Set(name, values) => {
            may_alter(&all, &role, true, "alter role")?;
            let mut settings = env.settings.clone();
            let values = match values {
                Some(v) => v.iter().map(|v| v.as_str().to_string()).collect(),
                None => settings.current_values(&name.text)?,
            };
            // sprawdza nazwę i wartość; sesja się nie zmienia
            let args: Vec<SetArg> = values.iter().cloned().map(SetArg::String).collect();
            settings.set(&name.text, &args).map_err(|e| e.or_at(name.pos))?;
            role.settings.retain(|(n, _)| !n.eq_ignore_ascii_case(&name.text));
            if !values.is_empty() {
                role.settings.push((name.text.clone(), values));
            }
            save(w, &role)
        }
        RoleChange::Reset(name) => {
            may_alter(&all, &role, true, "alter role")?;
            role.settings.retain(|(n, _)| name.as_ref().is_some_and(|name| !n.eq_ignore_ascii_case(&name.text)));
            save(w, &role)
        }
    }
}

pub fn drop(w: &mut WriteView, env: Env, specs: &[RoleSpec], if_exists: bool) -> Result<()> {
    let all = roles(w, env)?;
    let who = acting();
    if !all.has(who.current, CREATEROLE) {
        return Err(denied("drop role", "Only roles with the \"CREATEROLE\" attribute and the \"ADMIN\" option on the target roles may drop roles.".into()));
    }
    let mut gone: Vec<&Role> = Vec::new();
    for spec in specs {
        if !matches!(spec, RoleSpec::Name(_)) {
            return Err(sql_err("22023", "cannot use special role specifier in DROP ROLE"));
        }
        let role = match (spec, resolve(&all, spec)) {
            (RoleSpec::Name(n), Err(_)) if if_exists => {
                notice(format!("role \"{}\" does not exist, skipping", n.text));
                continue;
            }
            (_, role) => role?,
        };
        for (id, what) in [(who.current, "current"), (who.session, "session")] {
            if role.id == id {
                return Err(sql_err("55006", format!("{what} user cannot be dropped")));
            }
        }
        may_alter(&all, role, false, "drop role")?;
        if role.id == ADMIN {
            return Err(sql_err("2BP01", format!("cannot drop role {} because it is required by the database system", role.name)));
        }
        if !gone.iter().any(|g| g.id == role.id) {
            gone.push(role);
        }
    }
    let is_gone = |id: u32| gone.iter().any(|g| g.id == id);
    for g in &gone {
        let mut uses = Vec::new();
        let named = |list: &[super::super::privileges::Grant]| list.iter().any(|x| x.grantee == g.id || x.grantor == g.id);
        for (key, a) in &env.shared.objects.access(w, env.private)?.0 {
            let what = catalog::describe_key(&mut *w, key)?;
            if a.owner == g.id {
                uses.push(format!("owner of {what}"));
            } else if a.acl.as_deref().is_some_and(named) {
                uses.push(format!("privileges for {what}"));
            }
            if a.owner != g.id {
                uses.extend(a.columns.iter().filter(|c| named(c.1)).map(|c| format!("privileges for column {} of {what}", c.0)));
            }
        }
        for v in catalog::load_all_policies(&mut *w)? {
            if let (Some(n), Some(p)) = (v.policy_name(), &v.policy)
                && p.roles.contains(&g.id)
            {
                uses.push(format!("target of policy {} on table {}", n.policy, catalog::display_object(n.schema, n.table)));
            }
        }
        for d in super::super::privileges::defaults::load(&mut *w)? {
            if d.owner == g.id {
                uses.push(format!("owner of {}", d.describe(&all)?));
            } else if named(&d.list) {
                uses.push(format!("privileges for {}", d.describe(&all)?));
            }
        }
        if !uses.is_empty() {
            let message = format!("role \"{}\" cannot be dropped because some objects depend on it", g.name);
            return Err(sql_err("2BP01", message).with_detail(uses.join("\n")));
        }
    }
    for g in &all.memberships {
        if is_gone(g.role) || is_gone(g.member) {
            remove_membership(w, g)?;
        } else if is_gone(g.grantor) {
            let detail = format!("privileges for membership of role {} in role {}", all.name_of(g.member)?, all.name_of(g.role)?);
            return Err(sql_err("2BP01", format!("role \"{}\" cannot be dropped because some objects depend on it", all.name_of(g.grantor)?)).with_detail(detail));
        }
    }
    gone.iter().try_for_each(|r| remove(w, &r.name))
}

pub fn comment(w: &mut WriteView, env: Env, spec: &RoleSpec, text: Comment) -> Result<()> {
    let all = roles(w, env)?;
    let mut role = resolve(&all, spec)?.clone();
    may_alter(&all, &role, false, "comment on role")?;
    role.comment = text;
    save(w, &role)
}

// ---------------------------------------------------------------- członkostwo

/// Czy bieżąca rola może nadać albo odebrać `role`?
fn may_grant(all: &Roles, me: u32, role: u32, grant: bool) -> Result<()> {
    let verb = if grant { "grant" } else { "revoke" };
    let name = all.name_of(role)?;
    if all.is_superuser(role) {
        if !all.is_superuser(me) {
            return Err(denied(&format!("{verb} role \"{name}\""), format!("Only roles with the \"SUPERUSER\" attribute may {verb} roles with the \"SUPERUSER\" attribute.")));
        }
    } else if !all.is_admin_of(me, role) {
        return Err(denied(&format!("{verb} role \"{name}\""), format!("Only roles with the \"ADMIN\" option on role \"{name}\" may {verb} this role.")));
    }
    Ok(())
}

thread_local! {
    static IN_SCRIPT: Cell<bool> = const { Cell::new(false) };
}

/// Koniec wczytywania kawałka skryptu.
pub struct Script(bool);

impl Drop for Script {
    fn drop(&mut self) {
        IN_SCRIPT.set(self.0);
    }
}

/// W skrypcie `GRANTED BY` administratora spoza tej bazy znaczy naszego: `pg_dumpall` zapisuje tak role nadane przez `postgres`, który u nas jest
/// zwykłą rolą z `SUPERUSER`.
#[must_use]
pub fn in_script() -> Script {
    Script(IN_SCRIPT.replace(true))
}

/// Rola wpisana jako nadająca. Administrator nadaje zawsze w imieniu [`ADMIN`], więc jego nadania nie znikają razem z nim.
fn grantor(all: &Roles, me: u32, role: u32, by: Option<&RoleSpec>, grant: bool) -> Result<u32> {
    let Some(by) = by else {
        if all.is_superuser(me) {
            return Ok(ADMIN);
        }
        let found = all.best_admin(me, role);
        return found.ok_or_else(|| sql_err("42501", format!("no possible grantors for role \"{}\"", all.name_of(role).unwrap_or_default())));
    };
    let by = resolve(all, by)?;
    if !grant {
        if !all.can(me, by.id, Via::Usage) {
            let detail = format!("Only roles with privileges of role \"{}\" may revoke privileges granted by this role.", by.name);
            return Err(denied(&format!("revoke privileges granted by role \"{}\"", by.name), detail));
        }
        return Ok(by.id);
    }
    let what = format!("grant privileges as role \"{}\"", by.name);
    if !all.can(me, by.id, Via::Usage) {
        return Err(denied(&what, format!("Only roles with privileges of role \"{}\" may grant privileges as this role.", by.name)));
    }
    if IN_SCRIPT.get() && all.is_superuser(by.id) {
        return Ok(ADMIN);
    }
    if by.id != ADMIN && all.best_admin(by.id, role) != Some(by.id) {
        return Err(denied(&what, format!("The grantor must have the \"ADMIN\" option on role \"{}\".", all.name_of(role)?)));
    }
    Ok(by.id)
}

pub fn grant(w: &mut WriteView, env: Env, granted: &[RoleSpec], members: &[RoleSpec], options: RoleGrant, by: Option<&RoleSpec>) -> Result<()> {
    let all = roles(w, env)?;
    let members = members.iter().map(|m| resolve(&all, m).map(|r| r.id)).collect::<Result<Vec<_>>>()?;
    for spec in granted {
        let role = resolve(&all, spec)?.id;
        may_grant(&all, acting().current, role, true)?;
        add(w, env, role, &members, options, by)?;
    }
    Ok(())
}

fn add(w: &mut WriteView, env: Env, role: u32, members: &[u32], options: RoleGrant, by: Option<&RoleSpec>) -> Result<()> {
    let grantor = grantor(&*roles(w, env)?, acting().current, role, by, true)?;
    for &member in members {
        let all = roles(w, env)?; // z członkami dodanymi przed chwilą
        let (role_name, member_name) = (all.name_of(role)?, all.name_of(member)?);
        if all.closure(role, Via::Member).contains(&member) {
            return Err(sql_err("0LP01", format!("role \"{role_name}\" is a member of role \"{member_name}\"")));
        }
        if options.admin == Some(true) && grantor != ADMIN && !admins_without(&all, role, member).contains(&grantor) {
            return Err(sql_err("0LP01", "ADMIN option cannot be granted back to your own grantor"));
        }
        let old = all.memberships.iter().find(|g| (g.role, g.member, g.grantor) == (role, member, grantor));
        let inherits = all.by_id(member).is_some_and(|r| r.flags & INHERIT != 0);
        let base = old.copied().unwrap_or(Membership { role, member, grantor, admin: false, inherit: inherits, set: true });
        let new = Membership {
            admin: options.admin.unwrap_or(base.admin),
            inherit: options.inherit.unwrap_or(base.inherit),
            set: options.set.unwrap_or(base.set),
            ..base
        };
        if old == Some(&new) {
            notice(format!("role \"{member_name}\" has already been granted membership in role \"{role_name}\" by role \"{}\"", all.name_of(grantor)?));
            continue;
        }
        save_membership(w, &new)?;
        if base.admin && !new.admin {
            orphans(w, env, role, member, false)?;
        }
    }
    Ok(())
}

/// Kto mógłby nadawać `role`, gdyby `skipped` nikomu jej nie nadał?
fn admins_without(all: &Roles, role: u32, skipped: u32) -> Vec<u32> {
    let mut out = vec![ADMIN];
    loop {
        let more = all.memberships.iter().find(|g| {
            g.role == role && g.admin && g.grantor != skipped && out.contains(&g.grantor) && !out.contains(&g.member)
        });
        match more {
            Some(g) => out.push(g.member),
            None => return out,
        }
    }
}

pub fn revoke(w: &mut WriteView, env: Env, revoked: &[RoleSpec], members: &[RoleSpec], option: Option<RoleGrant>, by: Option<&RoleSpec>, cascade: bool) -> Result<()> {
    let all = roles(w, env)?;
    let me = acting().current;
    let members = members.iter().map(|m| resolve(&all, m).map(|r| r.id)).collect::<Result<Vec<_>>>()?;
    for spec in revoked {
        let role = resolve(&all, spec)?.id;
        may_grant(&all, me, role, false)?;
        let grantor = grantor(&all, me, role, by, false)?;
        for &member in &members {
            let all = roles(w, env)?;
            let Some(g) = all.memberships.iter().find(|g| (g.role, g.member, g.grantor) == (role, member, grantor)) else {
                let (member, role, grantor) = (all.name_of(member)?, all.name_of(role)?, all.name_of(grantor)?);
                routine::warn(format!("role \"{member}\" has not been granted membership in role \"{role}\" by role \"{grantor}\""));
                continue;
            };
            match option {
                None => remove_membership(w, g)?,
                // odbierana opcja ma `Some`
                Some(o) => save_membership(w, &Membership { admin: g.admin && o.admin.is_none(), inherit: g.inherit && o.inherit.is_none(), set: g.set && o.set.is_none(), ..*g })?,
            }
            if g.admin {
                orphans(w, env, role, member, cascade)?;
            }
        }
    }
    Ok(())
}

/// `DROP OWNED`: członkostwa nadane przez te role znikają.
pub fn forget_grantor(w: &mut WriteView, env: Env, ids: &[u32]) -> Result<()> {
    while let Some(g) = roles(w, env)?.memberships.iter().find(|g| ids.contains(&g.grantor)).copied() {
        remove_membership(w, &g)?;
        if g.admin {
            orphans(w, env, g.role, g.member, true)?;
        }
    }
    Ok(())
}

/// Rola `member` mogła przed chwilą stracić prawo nadawania `role`: jej nadania znikają (`cascade`) albo nie pozwalają na zmianę.
fn orphans(w: &mut WriteView, env: Env, role: u32, member: u32, cascade: bool) -> Result<()> {
    let mut lost = vec![member];
    while let Some(m) = lost.pop() {
        let all = roles(w, env)?;
        if all.direct_admin(m, role) {
            continue; // ma je jeszcze od kogoś innego
        }
        for g in all.memberships.iter().filter(|g| g.role == role && g.grantor == m) {
            if !cascade {
                return Err(sql_err("2BP01", "dependent privileges exist").with_hint("Use CASCADE to revoke them too."));
            }
            remove_membership(w, g)?;
            if g.admin {
                lost.push(g.member);
            }
        }
    }
    Ok(())
}
