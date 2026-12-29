//! Role (0.13.0, 25a1): kto wykonuje instrukcje. Opis roli i członkostwa leżą w katalogu bazy, więc przechodzą z plikiem i kopią zapasową.
//!
//! Administrator ([`ADMIN`], nazwa `jadeite`) istnieje zawsze, także w plikach sprzed formatu 29, i nie da się go usunąć; w katalogu jest
//! dopiero, gdy ktoś go zmieni. Połączenie bez serwera działa zawsze jako administrator, a inną rolę przyjmuje przez `SET ROLE`.
//!
//! ```text
//! klucz [12] nazwa                                → [wersja u8 = 1][numer u32 LE][cechy varint (`SUPERUSER`...)]
//!   [limit połączeń + 1 varint, 0 = bez][0 albo 1 + ważna do (µs) i64 LE]
//!   [0 = bez hasła albo skrót: 1 = Argon2id + pamięć, przebiegi, wątki u32 LE, sól 16 B, wynik 32 B, 2 = z PostgreSQL, `PasswordHash::encode`]
//!   [liczba ustawień varint] i na każde [nazwa][liczba wartości varint][wartości...], [komentarz, pusty = brak]
//! klucz [13] rola u32 BE, członek u32 BE, nadał u32 BE → [flagi u8: 1 ADMIN, 2 INHERIT, 4 SET]
//! ```

pub mod change;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ops::Bound;

use super::ast::Name;
use super::catalog::{Comment, Objects, put_str};
use super::codec::{Reader, put_varint};
use super::expr::{Subqueries, eval};
use super::privileges::ask::{Ask, Directory};
use super::privileges::{AccessMap, CONNECT, Object};
use super::types::Value;
use crate::btree::{BTree, Iter, Root, Source, prefix_end};
use crate::crypto::PasswordHash;
use crate::error::{Error, Result, sql_err, sql_err_at};
use crate::pager::{PageRead, PageWrite};
use crate::sync::{Arc, Mutex};

pub(super) const ROLE_TAG: u8 = 12;
pub(super) const MEMBER_TAG: u8 = 13;
const ROLE_VERSION: u8 = 1;

/// Numer administratora; zwykłe role dostają numery od 1, wspólne z numerami sekwencji i typów.
pub const ADMIN: u32 = 0;
pub const ADMIN_NAME: &str = "jadeite";

// cechy roli
pub const SUPERUSER: u8 = 1;
pub const INHERIT: u8 = 2;
pub const CREATEROLE: u8 = 4;
pub const CREATEDB: u8 = 8;
pub const LOGIN: u8 = 16;
pub const REPLICATION: u8 = 32;
pub const BYPASSRLS: u8 = 64;

// ---------------------------------------------------------------- kto teraz działa

/// Role bieżącej instrukcji: `session` z `SET SESSION AUTHORIZATION`, `current` z `SET ROLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub session: u32,
    pub current: u32,
    /// `row_security = off`: zapytanie, które polityka by ograniczyła, jest błędem.
    pub rows_off: bool,
    /// Rola, która się zalogowała ([`Db::login`](crate::Db::login)).
    pub login: Option<u32>,
}

impl Identity {
    pub const ADMIN: Identity = Identity { session: ADMIN, current: ADMIN, rows_off: false, login: None };
}

/// Role wybrane w sesji, razem z nazwami podanymi przy wyborze (`SHOW role`).
#[derive(Debug, Default, PartialEq)]
pub struct Acting {
    /// Rola, która się zalogowała; `None` = sesja administratora.
    pub login: Option<(u32, String)>,
    pub session: Option<(u32, String)>,
    pub role: Option<(u32, String)>,
}

impl Acting {
    pub fn identity(&self) -> Identity {
        let login = self.login.as_ref().map(|r| r.0);
        let session = self.session.as_ref().map(|r| r.0).or(login).unwrap_or(ADMIN);
        Identity { session, current: self.role.as_ref().map_or(session, |r| r.0), rows_off: false, login }
    }

    /// Nazwa bieżącej roli, gdy nie jest nią administrator (dla `"$user"` na ścieżce).
    pub fn name(&self) -> Option<&str> {
        self.role.as_ref().or(self.session.as_ref()).or(self.login.as_ref()).filter(|r| r.0 != ADMIN).map(|r| r.1.as_str())
    }
}

thread_local! {
    static ACTING: Cell<Identity> = const { Cell::new(Identity::ADMIN) };
}

pub fn acting() -> Identity {
    ACTING.get()
}

/// Przywraca poprzednie role wątku.
pub struct Entered(Identity);

impl Drop for Entered {
    fn drop(&mut self) {
        ACTING.set(self.0);
    }
}

/// Instrukcja (albo czytanie jej wyniku) działa z tymi rolami.
#[must_use]
pub fn enter(who: Identity) -> Entered {
    Entered(ACTING.replace(who))
}

// ---------------------------------------------------------------- role i członkostwo

#[derive(Debug, Clone, PartialEq)]
pub struct Role {
    pub id: u32,
    pub name: String,
    pub flags: u8,
    /// `CONNECTION LIMIT`; `None` = bez limitu.
    pub connections: Option<u32>,
    /// `VALID UNTIL`: do kiedy działa hasło (µs od 1970, UTC).
    pub valid_until: Option<i64>,
    pub password: Option<PasswordHash>,
    /// `ALTER ROLE ... SET`: ustawienia nadawane przy logowaniu.
    pub settings: Vec<(String, Vec<String>)>,
    pub comment: Comment,
}

/// `role` nadana roli `member` przez `grantor`. Tę samą rolę może nadać kilka osób, a każda odbiera tylko swoje nadanie.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Membership {
    pub role: u32,
    pub member: u32,
    pub grantor: u32,
    /// Może nadawać tę rolę dalej.
    pub admin: bool,
    /// Ma uprawnienia tej roli bez `SET ROLE`.
    pub inherit: bool,
    /// Może przyjąć tę rolę przez `SET ROLE`.
    pub set: bool,
}

/// Które członkostwa się liczą przy pytaniu o role pośrednie.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Via {
    Member,
    Usage,
    Set,
}

/// Wszystkie role bazy; administrator jest zawsze pierwszy.
#[derive(Debug, Clone, PartialEq)]
pub struct Roles {
    pub list: Vec<Role>,
    pub memberships: Vec<Membership>,
}

impl Default for Roles {
    /// Baza, w której nikt nie zmieniał ról.
    fn default() -> Roles {
        let flags = SUPERUSER | INHERIT | CREATEROLE | CREATEDB | LOGIN | REPLICATION | BYPASSRLS;
        let admin = Role { id: ADMIN, name: ADMIN_NAME.into(), flags, connections: None, valid_until: None, password: None, settings: Vec::new(), comment: None };
        Roles { list: vec![admin], memberships: Vec::new() }
    }
}

pub fn unknown(name: &str) -> Error {
    sql_err("42704", format!("role \"{name}\" does not exist"))
}

impl Roles {
    pub fn by_id(&self, id: u32) -> Option<&Role> {
        self.list.iter().find(|r| r.id == id)
    }

    pub fn by_name(&self, name: &str) -> Option<&Role> {
        self.list.iter().find(|r| r.name == name)
    }

    pub fn named(&self, name: &Name) -> Result<&Role> {
        self.by_name(&name.text).ok_or_else(|| sql_err_at("42704", format!("role \"{}\" does not exist", name.text), name.pos))
    }

    /// Nazwa roli sesji; inna sesja mogła ją w międzyczasie usunąć.
    pub fn name_of(&self, id: u32) -> Result<&str> {
        self.by_id(id).map(|r| r.name.as_str()).ok_or_else(|| sql_err("42704", "the role of this session was dropped"))
    }

    pub fn has(&self, id: u32, flag: u8) -> bool {
        self.by_id(id).is_some_and(|r| r.flags & (flag | SUPERUSER) != 0)
    }

    pub fn is_superuser(&self, id: u32) -> bool {
        self.has(id, SUPERUSER)
    }

    /// `member` i wszystkie role, do których należy bezpośrednio albo pośrednio, od najbliższych.
    pub fn closure(&self, member: u32, via: Via) -> Vec<u32> {
        let mut out = vec![member];
        let mut next = 0;
        while let Some(&m) = out.get(next) {
            next += 1;
            for g in self.memberships.iter().filter(|g| g.member == m) {
                let counts = match via {
                    Via::Member => true,
                    Via::Usage => g.inherit,
                    Via::Set => g.set,
                };
                if counts && !out.contains(&g.role) {
                    out.push(g.role);
                }
            }
        }
        out
    }

    /// Czy `member` ma uprawnienia roli (`Usage`), może ją przyjąć (`Set`) albo do niej należy? Administrator zawsze.
    pub fn can(&self, member: u32, role: u32, via: Via) -> bool {
        member == role || self.is_superuser(member) || self.closure(member, via).contains(&role)
    }

    fn direct_admin(&self, member: u32, role: u32) -> bool {
        self.memberships.iter().any(|g| g.member == member && g.role == role && g.admin)
    }

    /// Czy `member` może nadawać rolę innym?
    pub fn is_admin_of(&self, member: u32, role: u32) -> bool {
        self.is_superuser(member) || member != role && self.closure(member, Via::Member).iter().any(|&m| self.direct_admin(m, role))
    }

    /// Najbliższa rola, w której imieniu `member` może nadać `role`.
    fn best_admin(&self, member: u32, role: u32) -> Option<u32> {
        self.closure(member, Via::Usage).into_iter().find(|&m| member != role && self.direct_admin(m, role))
    }

    /// Spójność ról w pliku: niepowtarzalne numery, członkostwa istniejących ról i brak cykli.
    pub fn check(&self) -> Result<()> {
        let bad = |what: String| Err(Error::Corruption(what));
        for (i, r) in self.list.iter().enumerate() {
            if self.list[..i].iter().any(|o| o.id == r.id) {
                return bad(format!("role \"{}\" repeats the number of another role", r.name));
            }
        }
        for g in &self.memberships {
            if [g.role, g.member, g.grantor].iter().any(|&id| self.by_id(id).is_none()) {
                return bad("a role membership references a missing role".into());
            }
            if g.role == g.member || self.closure(g.role, Via::Member).contains(&g.member) {
                return bad(format!("role {} is a member of itself", self.name_of(g.role)?));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- zapis w katalogu

fn malformed(name: &str) -> Error {
    Error::Corruption(format!("malformed catalog entry of role \"{name}\""))
}

fn encode(r: &Role) -> Vec<u8> {
    let mut out = vec![ROLE_VERSION];
    out.extend(r.id.to_le_bytes());
    put_varint(&mut out, r.flags.into());
    put_varint(&mut out, r.connections.map_or(0, |n| u64::from(n) + 1));
    match r.valid_until {
        Some(t) => {
            out.push(1);
            out.extend(t.to_le_bytes());
        }
        None => out.push(0),
    }
    match &r.password {
        Some(p) => p.encode(&mut out),
        None => out.push(0),
    }
    put_varint(&mut out, r.settings.len() as u64);
    for (name, values) in &r.settings {
        put_str(&mut out, name);
        put_varint(&mut out, values.len() as u64);
        values.iter().for_each(|v| put_str(&mut out, v));
    }
    put_str(&mut out, r.comment.as_deref().unwrap_or_default());
    out
}

pub(super) fn decode(name: &str, data: &[u8]) -> Result<Role> {
    let mut r = Reader(data);
    if r.u8()? != ROLE_VERSION {
        return Err(malformed(name));
    }
    let id = u32::from_le_bytes(r.array()?);
    let flags = u8::try_from(r.varint()?).ok().filter(|f| f & 0x80 == 0).ok_or_else(|| malformed(name))?;
    let connections = r.varint()?.checked_sub(1).map(u32::try_from).transpose().map_err(|_| malformed(name))?;
    let valid_until = if r.bool()? { Some(i64::from_le_bytes(r.array()?)) } else { None };
    let password = match r.u8()? {
        0 => None,
        kind => Some(PasswordHash::decode(kind, |n| r.bytes(n))?),
    };
    let mut settings = Vec::new();
    for _ in 0..r.len()? {
        let key = r.string()?;
        let count = r.len()?;
        settings.push((key, (0..count).map(|_| r.string()).collect::<Result<Vec<_>>>()?));
    }
    let comment = Some(r.string()?).filter(|c| !c.is_empty()).map(Into::into);
    r.finish()?;
    if name.is_empty() || id == ADMIN && flags & SUPERUSER == 0 {
        return Err(malformed(name));
    }
    Ok(Role { id, name: name.into(), flags, connections, valid_until, password, settings, comment })
}

fn role_key(name: &str) -> Vec<u8> {
    [&[ROLE_TAG], name.as_bytes()].concat()
}

fn member_key(g: &Membership) -> Vec<u8> {
    let mut k = vec![MEMBER_TAG];
    [g.role, g.member, g.grantor].iter().for_each(|id| k.extend(id.to_be_bytes()));
    k
}

fn entries(p: &mut dyn PageRead, tag: u8) -> Iter<'_> {
    let prefix = &[tag];
    let mut it = Iter::new(Source::Borrowed(p), Root::Catalog, Bound::Included(prefix), Bound::Unbounded);
    it.set_end(prefix_end(prefix));
    it
}

pub fn load(p: &mut dyn PageRead) -> Result<Roles> {
    let mut out = Roles::default();
    for entry in entries(p, ROLE_TAG) {
        let (k, v) = entry?;
        let name = k.strip_prefix(&[ROLE_TAG]).and_then(|k| std::str::from_utf8(k).ok()).ok_or_else(|| Error::Corruption("invalid role name in the catalog".into()))?;
        let role = decode(name, &v)?;
        if role.id == ADMIN { out.list[0] = role } else { out.list.push(role) }
    }
    for entry in entries(p, MEMBER_TAG) {
        let (k, v) = entry?;
        let mut r = Reader(k.strip_prefix(&[MEMBER_TAG]).ok_or_else(|| Error::Corruption("malformed role membership in the catalog".into()))?);
        let mut id = || r.array().map(u32::from_be_bytes);
        let (role, member, grantor) = (id()?, id()?, id()?);
        r.finish()?;
        let [flags @ 0..=7] = v[..] else { return Err(Error::Corruption("malformed role membership in the catalog".into())) };
        out.memberships.push(Membership { role, member, grantor, admin: flags & 1 != 0, inherit: flags & 2 != 0, set: flags & 4 != 0 });
    }
    Ok(out)
}

fn save<P: PageWrite>(p: &mut P, r: &Role) -> Result<()> {
    BTree::new(&mut *p, Root::Catalog).insert(&role_key(&r.name), &encode(r))?;
    p.header_mut().schema_version += 1; // role siedzą w pamięci schematu
    Ok(())
}

fn remove<P: PageWrite>(p: &mut P, name: &str) -> Result<()> {
    BTree::new(&mut *p, Root::Catalog).delete(&role_key(name))?;
    p.header_mut().schema_version += 1;
    Ok(())
}

fn save_membership<P: PageWrite>(p: &mut P, g: &Membership) -> Result<()> {
    let flags = u8::from(g.admin) | u8::from(g.inherit) << 1 | u8::from(g.set) << 2;
    BTree::new(&mut *p, Root::Catalog).insert(&member_key(g), &[flags])?;
    p.header_mut().schema_version += 1;
    Ok(())
}

fn remove_membership<P: PageWrite>(p: &mut P, g: &Membership) -> Result<()> {
    BTree::new(&mut *p, Root::Catalog).delete(&member_key(g))?;
    p.header_mut().schema_version += 1;
    Ok(())
}

// ---------------------------------------------------------------- wybór roli w sesji

/// Role bazy dla `SET ROLE` i `SHOW`, czytane dopiero, gdy są potrzebne.
pub(crate) struct RoleSource<'a> {
    pub(crate) objects: &'a Objects,
    pub(crate) pager: &'a mut dyn PageRead,
}

impl RoleSource<'_> {
    pub fn roles(&mut self) -> Result<Arc<Roles>> {
        self.objects.roles(&mut *self.pager, false)
    }

    /// Ustawia typy i konfiguracje użytkownika na czas życia wyniku.
    pub fn types(&mut self) -> Result<impl Drop + use<>> {
        let (enums, domains) = self.objects.type_maps(&mut *self.pager, false)?;
        Ok(Types(super::domain::enter(domains), super::enum_type::enter(enums)))
    }
}

/// Mapy typów na czas zmiany ustawień.
struct Types<A, B>(#[allow(dead_code)] A, #[allow(dead_code)] B);

impl<A, B> Drop for Types<A, B> {
    fn drop(&mut self) {}
}

/// `SET ROLE nazwa` albo `SET SESSION AUTHORIZATION nazwa` (`session`); `None` = powrót do roli sprzed zmiany.
pub fn choose(roles: &Roles, now: Option<&Acting>, session: bool, name: Option<&Name>) -> Result<Option<Acting>> {
    let missing = |n: &Name| sql_err_at("22023", format!("role \"{}\" does not exist", n.text), n.pos);
    let chosen = name.map(|n| roles.by_name(&n.text).ok_or_else(|| missing(n))).transpose()?;
    let kept = now.and_then(|a| a.session.clone());
    let login = now.and_then(|a| a.login.clone());
    let new = if session {
        // liczy się to, kto się zalogował, a nie obecna rola; połączenie bez serwera należy zawsze do administratora
        let who = login.as_ref().map_or(ADMIN, |r| r.0);
        if let Some(r) = chosen
            && r.id != who
            && !roles.is_superuser(who)
        {
            return Err(sql_err("42501", format!("permission denied to set session authorization \"{}\"", r.name)));
        }
        Acting { login, session: chosen.map(|r| (r.id, r.name.clone())), role: None }
    } else {
        let who = kept.as_ref().or(login.as_ref()).map_or(ADMIN, |r| r.0);
        if let Some(r) = chosen
            && !roles.can(who, r.id, Via::Set)
        {
            return Err(sql_err("42501", format!("permission denied to set role \"{}\"", r.name)));
        }
        Acting { login, session: kept, role: chosen.map(|r| (r.id, r.name.clone())) }
    };
    Ok((new != Acting::default()).then_some(new))
}

// ---------------------------------------------------------------- logowanie

/// Ile sesji ma teraz każda rola (`CONNECTION LIMIT`).
#[derive(Debug, Default)]
pub(crate) struct Logins(Mutex<BTreeMap<u32, u32>>);

/// Miejsce zajęte przez zalogowaną sesję.
#[derive(Debug)]
pub(crate) struct Seat(Arc<Logins>, u32);

impl Drop for Seat {
    fn drop(&mut self) {
        let mut open = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = open.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                open.remove(&self.1);
            }
        }
    }
}

pub(crate) fn wrong_login(name: &str) -> Error {
    sql_err("28P01", format!("password authentication failed for user \"{name}\""))
}

/// Sprawdza, czy ta osoba może się zalogować, w kolejności PostgreSQL: hasło, `LOGIN`, `CONNECTION LIMIT`, `CONNECT`. Kto nie zna hasła, nie
/// dowie się niczego więcej.
pub(crate) fn log_in<'r>(roles: &'r Roles, access: &AccessMap, logins: &Arc<Logins>, name: &str, password: &str, now: i64) -> Result<(&'r Role, Seat)> {
    let role = roles.by_name(name);
    let known = PasswordHash::verify(role.and_then(|r| r.password.as_ref()), password)?;
    let Some(role) = role.filter(|r| known && r.valid_until.is_none_or(|t| now < t)) else {
        return Err(wrong_login(name));
    };
    if role.flags & LOGIN == 0 {
        return Err(sql_err("28000", format!("role \"{name}\" is not permitted to log in")));
    }
    {
        let mut open = logins.0.lock().unwrap_or_else(|e| e.into_inner());
        let used = open.entry(role.id).or_default();
        if role.flags & SUPERUSER == 0 && role.connections.is_some_and(|limit| *used >= limit) {
            if *used == 0 {
                open.remove(&role.id); // limit 0
            }
            return Err(sql_err("53300", format!("too many connections for role \"{name}\"")));
        }
        *used += 1;
    }
    let seat = Seat(logins.clone(), role.id);
    let database = Object::database();
    if access.rights(roles, role.id, &database) & CONNECT == 0 {
        return Err(sql_err("42501", format!("permission denied for database \"{}\"", database.name)).with_detail("User does not have CONNECT privilege."));
    }
    Ok((role, seat))
}

// ---------------------------------------------------------------- funkcje

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RoleFn {
    CurrentUser,
    SessionUser,
    /// `system_user`: jak ktoś się zalogował; bez logowania NULL.
    SystemUser,
    /// `pg_has_role([kto,] rola, co)`.
    HasRole,
    /// `has_table_privilege([kto,] tabela, co)` i podobne.
    HasPrivilege(Ask),
}

/// Wywołanie, które pyta o role. Role pochodzą z tej samej wersji schematu co plan; kto działa, wiadomo dopiero przy wykonaniu.
#[derive(Debug, Clone)]
pub struct RoleCall {
    pub f: RoleFn,
    pub args: Vec<super::expr::Bound>,
    pub roles: Arc<Roles>,
    /// Tylko dla [`RoleFn::HasPrivilege`].
    pub directory: Option<Arc<Directory>>,
}

impl PartialEq for RoleCall {
    fn eq(&self, o: &RoleCall) -> bool {
        self.f == o.f && self.args == o.args
    }
}

impl RoleCall {
    pub fn run(&self, row: &[Value], cx: Subqueries) -> Result<Value> {
        let name = |id| self.roles.name_of(id).map(|n| Value::Text(n.into()));
        match self.f {
            RoleFn::CurrentUser => return name(acting().current),
            RoleFn::SessionUser => return name(acting().session),
            RoleFn::SystemUser => {
                let who = acting().login.map(|id| self.roles.name_of(id)).transpose()?;
                return Ok(who.map_or(Value::Null, |n| Value::Text(format!("password:{n}"))));
            }
            RoleFn::HasRole | RoleFn::HasPrivilege(_) => {}
        }
        let mut args = Vec::with_capacity(3);
        for a in &self.args {
            match eval(a, row, cx)?.as_str() {
                Some(s) => args.push(s.to_string()),
                None => return Ok(Value::Null),
            }
        }
        if let (RoleFn::HasPrivilege(ask), Some(d)) = (self.f, &self.directory) {
            let (who, rest) = args.split_at(args.len() - ask.arguments());
            return d.answer(ask, who.first().map(String::as_str), rest).map(Value::Boolean);
        }
        let find = |n: &str| self.roles.by_name(n).map(|r| r.id).ok_or_else(|| unknown(n));
        let who = if args.len() == 3 { find(&args[0])? } else { acting().current };
        let (role, wanted) = (find(&args[args.len() - 2])?, &args[args.len() - 1]);
        let mut any = false;
        for w in wanted.split(',') {
            let w = w.trim().to_uppercase();
            let base = w.strip_suffix(" WITH GRANT OPTION").or_else(|| w.strip_suffix(" WITH ADMIN OPTION"));
            let via = match base.unwrap_or(&w) {
                "MEMBER" => Via::Member,
                "USAGE" => Via::Usage,
                "SET" => Via::Set,
                _ => return Err(sql_err("22023", format!("unrecognized privilege type: \"{}\"", w.to_lowercase()))),
            };
            any |= if base.is_some() { self.roles.is_admin_of(who, role) } else { self.roles.can(who, role, via) };
        }
        Ok(Value::Boolean(any))
    }
}
