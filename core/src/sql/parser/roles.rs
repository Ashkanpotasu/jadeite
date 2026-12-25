//! `CREATE`/`ALTER`/`DROP ROLE | USER | GROUP`, `GRANT rola TO rola`, `REVOKE` i `SET ROLE` (0.13.0, 25a1).

use super::super::ast::{AlterPolicy, CreatePolicy, DefaultPrivileges, FutureKind, GrantOn, Privileges, RoleChange, RoleGrant, RoleOption, RoleSpec};
use super::super::catalog::PolicyCommand;
use super::super::roles::{BYPASSRLS, CREATEDB, CREATEROLE, INHERIT, LOGIN, REPLICATION, SUPERUSER};
use super::*;

/// Cechy, które w wersji z `NO` na początku znaczą „bez tej cechy”.
const FLAGS: &[(&str, u8)] = &[
    ("superuser", SUPERUSER),
    ("createdb", CREATEDB),
    ("createrole", CREATEROLE),
    ("inherit", INHERIT),
    ("login", LOGIN),
    ("replication", REPLICATION),
    ("bypassrls", BYPASSRLS),
];

impl Parser<'_> {
    pub(super) fn role_spec(&mut self) -> Result<RoleSpec> {
        if self.eat_kw("current_user") || self.eat_kw("current_role") {
            return Ok(RoleSpec::Current);
        }
        if self.eat_kw("session_user") {
            return Ok(RoleSpec::Session);
        }
        let name = self.name()?;
        if name.text == "none" {
            return Err(sql_err_at("42939", "role name \"none\" is reserved", name.pos));
        }
        Ok(RoleSpec::Name(name))
    }

    /// Nazwa nowej roli: słowa `CURRENT_USER` i podobne nic tu nie znaczą.
    fn new_role(&mut self) -> Result<Name> {
        let pos = self.pos();
        match ["current_user", "current_role", "session_user"].into_iter().find(|w| self.is_kw(w)) {
            Some(w) => Err(sql_err_at("42939", format!("{} cannot be used as a role name here", w.to_uppercase()), pos)),
            None => self.name(),
        }
    }

    pub(super) fn role_statement(&mut self, word: &str) -> Result<Statement> {
        self.advance();
        let (user, group) = (self.is_kw("user"), self.is_kw("group"));
        self.advance();
        match word {
            "create" => {
                let name = self.new_role()?;
                self.eat_kw("with");
                let mut options = self.role_options(true)?;
                if user && !options.iter().any(|o| matches!(o, RoleOption::Flag(LOGIN, _))) {
                    options.push(RoleOption::Flag(LOGIN, true));
                }
                Ok(Statement::CreateRole { name, options })
            }
            "drop" => {
                let if_exists = self.eat_kws(&["if", "exists"]);
                Ok(Statement::DropRole { roles: self.comma_list(Self::role_spec)?, if_exists })
            }
            _ if group && !self.is_kw_at(1, "rename") => {
                let role = self.role_spec()?;
                let add = self.eat_kw("add");
                if !add {
                    self.expect_kw("drop")?;
                }
                self.expect_kw("user")?;
                let (roles, members) = (vec![role], self.comma_list(Self::role_spec)?);
                Ok(match add {
                    true => Statement::GrantRole { roles, members, options: RoleGrant::default(), by: None },
                    false => Statement::RevokeRole { roles, members, option: None, by: None, cascade: false },
                })
            }
            _ => self.alter_role(),
        }
    }

    fn alter_role(&mut self) -> Result<Statement> {
        if self.is_kw("all") {
            return Err(self.unsupported("ALTER ROLE ALL"));
        }
        let role = self.role_spec()?;
        let change = if self.eat_kws(&["rename", "to"]) {
            RoleChange::Rename(self.new_role()?)
        } else {
            if self.eat_kws(&["in", "database"]) {
                let db = self.name()?;
                if db.text != super::super::system::CATALOG {
                    return Err(sql_err_at("3D000", format!("database \"{}\" does not exist", db.text), db.pos));
                }
                if !self.is_kw("set") && !self.is_kw("reset") {
                    return Err(self.unexpected());
                }
            }
            if self.eat_kw("reset") {
                match self.eat_kw("all") {
                    true => RoleChange::Reset(None),
                    false => RoleChange::Reset(Some(self.setting_name()?)),
                }
            } else if self.eat_kw("set") {
                self.role_setting()?
            } else {
                self.eat_kw("with");
                RoleChange::Options(self.role_options(false)?)
            }
        };
        Ok(Statement::AlterRole { role, change })
    }

    fn setting_name(&mut self) -> Result<Name> {
        let pos = self.pos();
        if self.eat_kws(&["time", "zone"]) {
            return Ok(Name { text: "TimeZone".into(), pos });
        }
        self.parameter_name()
    }

    /// `parametr {TO | =} wartość[, ...]`, `parametr TO DEFAULT` albo `parametr FROM CURRENT`.
    fn role_setting(&mut self) -> Result<RoleChange> {
        let zone = self.is_kw("time") && self.is_kw_at(1, "zone");
        let name = self.setting_name()?;
        if self.eat_kws(&["from", "current"]) {
            return Ok(RoleChange::Set(name, None));
        }
        if zone {
            let values = self.zone_value()?.into_iter().map(SetArg::String).collect();
            return Ok(RoleChange::Set(name, Some(values)));
        }
        if !self.eat_kw("to") {
            self.expect_op("=")?;
        }
        let values = if self.eat_kw("default") { Vec::new() } else { self.comma_list(Self::set_arg)? };
        Ok(RoleChange::Set(name, Some(values)))
    }

    fn role_options(&mut self, create: bool) -> Result<Vec<RoleOption>> {
        let mut out: Vec<RoleOption> = Vec::new();
        while let Tok::Word(w) = self.peek().clone() {
            let pos = self.pos();
            let flag = |w: &str| FLAGS.iter().find(|f| f.0 == w).map(|f| f.1);
            let option = if let Some(f) = flag(&w) {
                self.advance();
                RoleOption::Flag(f, true)
            } else if let Some(f) = w.strip_prefix("no").and_then(flag) {
                self.advance();
                RoleOption::Flag(f, false)
            } else {
                self.advance();
                match w.as_str() {
                    "connection" => {
                        self.expect_kw("limit")?;
                        let at = self.pos();
                        let n = self.option_value()?;
                        RoleOption::Connections(n.parse::<i32>().map_err(|_| sql_err_at("42601", format!("syntax error at or near \"{n}\""), at))?.into())
                    }
                    "encrypted" | "password" => {
                        if w == "encrypted" {
                            self.expect_kw("password")?;
                        }
                        RoleOption::Password(if w == "password" && self.eat_kw("null") { None } else { Some(self.string_lit()?) })
                    }
                    "unencrypted" => {
                        return Err(sql_err_at("0A000", "UNENCRYPTED PASSWORD is no longer supported", pos)
                            .with_hint("Remove UNENCRYPTED to store the password in encrypted form instead."));
                    }
                    "valid" => {
                        self.expect_kw("until")?;
                        RoleOption::ValidUntil(self.string_lit()?)
                    }
                    "sysid" if create => {
                        self.option_value()?;
                        self.ignore("SYSID", "roles get their numbers from Jadeite");
                        continue;
                    }
                    "in" if create && (self.eat_kw("role") || self.eat_kw("group")) => RoleOption::In(self.comma_list(Self::role_spec)?),
                    "role" | "user" if create => RoleOption::Members(self.comma_list(Self::role_spec)?),
                    "admin" if create => RoleOption::Admins(self.comma_list(Self::role_spec)?),
                    _ => {
                        return Err(sql_err_at("42601", format!("unrecognized role option \"{w}\""), pos));
                    }
                }
            };
            let same = |o: &RoleOption| match (o, &option) {
                (RoleOption::Flag(a, _), RoleOption::Flag(b, _)) => a == b,
                (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
            };
            if out.iter().any(same) {
                return Err(sql_err_at("42601", "conflicting or redundant options", pos));
            }
            out.push(option);
        }
        Ok(out)
    }

    /// `SET [LOCAL] ROLE` i `SET [LOCAL] SESSION AUTHORIZATION` (`authorization`: te dwa słowa są już przeczytane), a także `SET role = ...`.
    pub(super) fn set_role(&mut self, authorization: bool, local: bool) -> Result<Statement> {
        let session = authorization || self.is_kw("session_authorization");
        if !authorization {
            self.advance();
            if !self.eat_kw("to") {
                self.eat_op("=");
            }
        }
        let pos = self.pos();
        let role = match self.peek().clone() {
            Tok::String(text) => {
                self.advance();
                Some(Name { text, pos })
            }
            _ if self.eat_kw("default") => None,
            _ => Some(self.name()?),
        };
        Ok(Statement::SetRole { session, role: role.filter(|r| session || r.text != "none"), local })
    }

    pub(super) fn grant_or_revoke(&mut self, grant: bool) -> Result<Statement> {
        let end = |t: &Tok| matches!(t, Tok::Eof) || matches!(t, Tok::Word(w) if ["on", "to", "from"].contains(&w.as_str()));
        let n = (1..).find(|&n| end(self.peek_at(n))).unwrap_or(1);
        self.advance();
        if self.is_kw_at(n - 1, "on") {
            return self.privileges(grant);
        }
        let mut option = None;
        if !grant && self.is_kw_at(1, "option") && self.is_kw_at(2, "for") {
            let on = Some(true);
            option = Some(match self.peek() {
                Tok::Word(w) if w == "admin" => RoleGrant { admin: on, ..RoleGrant::default() },
                Tok::Word(w) if w == "inherit" => RoleGrant { inherit: on, ..RoleGrant::default() },
                Tok::Word(w) if w == "set" => RoleGrant { set: on, ..RoleGrant::default() },
                _ => return Err(self.unexpected()),
            });
            self.i += 3;
        }
        let roles = self.comma_list(Self::role_spec)?;
        self.expect_kw(if grant { "to" } else { "from" })?;
        let members = self.comma_list(Self::role_spec)?;
        let mut options = RoleGrant::default();
        if grant && self.eat_kw("with") {
            self.comma_list(|p| {
                let name = p.name()?;
                let value = match p.peek().clone() {
                    Tok::Word(w) if w == "option" || w == "true" => true,
                    Tok::Word(w) if w == "false" => false,
                    _ => return Err(p.unexpected()),
                };
                p.advance();
                let slot = match name.text.as_str() {
                    "admin" => &mut options.admin,
                    "inherit" => &mut options.inherit,
                    "set" => &mut options.set,
                    other => return Err(sql_err_at("42601", format!("unrecognized role option \"{other}\""), name.pos)),
                };
                *slot = Some(value); // powtórzona opcja: liczy się ostatnia, jak w PostgreSQL
                Ok(())
            })?;
        }
        let by = if self.eat_kws(&["granted", "by"]) { Some(self.role_spec()?) } else { None };
        if grant {
            return Ok(Statement::GrantRole { roles, members, options, by });
        }
        let cascade = self.cascade();
        Ok(Statement::RevokeRole { roles, members, option, by, cascade })
    }

    /// `GRANT`/`REVOKE` na obiektach; pierwsze słowo jest już przeczytane.
    fn privileges(&mut self, grant: bool) -> Result<Statement> {
        let mut option = !grant && self.eat_kws(&["grant", "option", "for"]);
        let list = self.right_list()?;
        self.expect_kw("on")?;
        let on = self.grant_on()?;
        self.expect_kw(if grant { "to" } else { "from" })?;
        let roles = self.grantees()?;
        option |= grant && self.eat_kws(&["with", "grant", "option"]);
        let by = if self.eat_kws(&["granted", "by"]) { Some(self.role_spec()?) } else { None };
        let cascade = !grant && self.cascade();
        Ok(Statement::Privileges(Box::new(Privileges { grant, list, on, roles, option, by, cascade })))
    }

    /// `SELECT, UPDATE (a, b), ...` albo `ALL [PRIVILEGES]`.
    fn right_list(&mut self) -> Result<Vec<(Option<Name>, Vec<Name>)>> {
        self.comma_list(|p| {
            let pos = p.pos();
            let Tok::Word(w) = p.peek().clone() else { return Err(p.unexpected()) };
            p.advance();
            let name = if w == "all" {
                p.eat_kw("privileges");
                None
            } else {
                Some(Name { text: w, pos })
            };
            let mut columns = Vec::new();
            if p.eat_op("(") {
                columns = p.comma_list(Self::name)?;
                p.expect_op(")")?;
            }
            Ok((name, columns))
        })
    }

    /// Role po `TO` i `FROM`; `None` = PUBLIC.
    fn grantees(&mut self) -> Result<Vec<Option<RoleSpec>>> {
        self.comma_list(|p| {
            if p.is_kw("group") && matches!(p.peek_at(1), Tok::Word(_)) {
                p.advance();
            }
            match p.eat_kw("public") {
                true => Ok(None),
                false => p.role_spec().map(Some),
            }
        })
    }

    /// `CREATE POLICY nazwa ON tabela [AS ...] [FOR ...] [TO role] [USING (...)] [WITH CHECK (...)]`.
    pub(super) fn create_policy(&mut self) -> Result<Statement> {
        self.i += 2;
        let name = self.name()?;
        self.expect_kw("on")?;
        let table = self.object_name()?;
        let permissive = if self.eat_kw("as") {
            let kind = self.name()?;
            match kind.text.as_str() {
                "permissive" => true,
                "restrictive" => false,
                other => {
                    let e = sql_err_at("42601", format!("unrecognized row security option \"{other}\""), kind.pos);
                    return Err(e.with_hint("Only PERMISSIVE or RESTRICTIVE policies are supported currently."));
                }
            }
        } else {
            true
        };
        let mut command = PolicyCommand::All;
        if self.eat_kw("for") {
            let words = [("all", PolicyCommand::All), ("select", PolicyCommand::Select), ("insert", PolicyCommand::Insert), ("update", PolicyCommand::Update), ("delete", PolicyCommand::Delete)];
            command = words.into_iter().find(|w| self.eat_kw(w.0)).ok_or_else(|| self.unexpected())?.1;
        }
        let roles = if self.eat_kw("to") { self.grantees()? } else { vec![None] };
        let (using, check) = self.policy_conditions()?;
        Ok(Statement::CreatePolicy(Box::new(CreatePolicy { name, table, permissive, command, roles, using, check })))
    }

    pub(super) fn alter_policy(&mut self) -> Result<Statement> {
        self.i += 2;
        let name = self.name()?;
        self.expect_kw("on")?;
        let table = self.object_name()?;
        if self.eat_kws(&["rename", "to"]) {
            return Ok(Statement::RenamePolicy { name, table, to: self.name()? });
        }
        let roles = if self.eat_kw("to") { Some(self.grantees()?) } else { None };
        let (using, check) = self.policy_conditions()?;
        Ok(Statement::AlterPolicy(Box::new(AlterPolicy { name, table, roles, using, check })))
    }

    pub(super) fn drop_policy(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let name = self.name()?;
        self.expect_kw("on")?;
        let table = self.object_name()?;
        self.cascade(); // od polityki nic nie zależy
        Ok(Statement::DropPolicy { name, table, if_exists })
    }

    fn policy_conditions(&mut self) -> Result<(Option<String>, Option<String>)> {
        let using = if self.eat_kw("using") { Some(self.condition_text()?) } else { None };
        let check = if self.eat_kws(&["with", "check"]) { Some(self.condition_text()?) } else { None };
        Ok((using, check))
    }

    /// Tekst wyrażenia w nawiasach (bez nich); składnię sprawdza od razu zwykły parser.
    fn condition_text(&mut self) -> Result<String> {
        self.expect_op("(")?;
        let start = self.pos();
        self.expr()?;
        let end = self.toks[self.i - 1].end;
        self.expect_op(")")?;
        Ok(self.sql[start..end].to_string())
    }

    /// `ALTER DEFAULT PRIVILEGES [FOR ROLE ...] [IN SCHEMA ...] GRANT | REVOKE ...`.
    pub(super) fn default_privileges(&mut self) -> Result<Statement> {
        self.i += 3;
        let (mut owners, mut schemas) = (Vec::new(), Vec::new());
        loop {
            let pos = self.pos();
            let given = if self.eat_kw("for") {
                if !self.eat_kw("role") {
                    self.expect_kw("user")?;
                }
                !std::mem::replace(&mut owners, self.comma_list(Self::role_spec)?).is_empty()
            } else if self.eat_kws(&["in", "schema"]) {
                !std::mem::replace(&mut schemas, self.comma_list(Self::name)?).is_empty()
            } else {
                break;
            };
            if given {
                return Err(sql_err_at("42601", "conflicting or redundant options", pos));
            }
        }
        let grant = self.eat_kw("grant");
        if !grant {
            self.expect_kw("revoke")?;
        }
        let mut option = !grant && self.eat_kws(&["grant", "option", "for"]);
        let list = self.right_list()?;
        self.expect_kw("on")?;
        if self.is_kw("large") {
            return Err(self.unsupported("ALTER DEFAULT PRIVILEGES ... ON LARGE OBJECTS"));
        }
        let on = match self.peek() {
            Tok::Word(w) if w == "tables" => FutureKind::Tables,
            Tok::Word(w) if w == "sequences" => FutureKind::Sequences,
            Tok::Word(w) if w == "functions" || w == "routines" => FutureKind::Functions,
            Tok::Word(w) if w == "types" => FutureKind::Types,
            Tok::Word(w) if w == "schemas" => FutureKind::Schemas,
            _ => return Err(self.unexpected()),
        };
        self.advance();
        self.expect_kw(if grant { "to" } else { "from" })?;
        let roles = self.grantees()?;
        option |= grant && self.eat_kws(&["with", "grant", "option"]);
        let cascade = !grant && self.cascade();
        Ok(Statement::DefaultPrivileges(Box::new(DefaultPrivileges { owners, schemas, grant, list, on, roles, option, cascade })))
    }

    /// `REASSIGN OWNED BY rola[, ...] TO rola`.
    pub(super) fn reassign_owned(&mut self) -> Result<Statement> {
        self.i += 2;
        self.expect_kw("by")?;
        let roles = self.comma_list(Self::role_spec)?;
        self.expect_kw("to")?;
        Ok(Statement::ReassignOwned { roles, to: self.role_spec()? })
    }

    /// `DROP OWNED BY rola[, ...] [CASCADE | RESTRICT]`.
    pub(super) fn drop_owned(&mut self) -> Result<Statement> {
        self.i += 2;
        self.expect_kw("by")?;
        let roles = self.comma_list(Self::role_spec)?;
        Ok(Statement::DropOwned { roles, cascade: self.cascade() })
    }

    fn grant_on(&mut self) -> Result<GrantOn> {
        // samo słowo może też być nazwą tabeli: `GRANT SELECT ON type TO anna`
        let word = match (self.peek(), self.peek_at(1)) {
            (Tok::Word(w), Tok::Word(next)) if next != "to" && next != "from" => w.clone(),
            (Tok::Word(w), Tok::Quoted(_)) => w.clone(),
            _ => String::new(),
        };
        let routine = |w: &str| match w {
            "function" | "functions" => Some(RoutineKind::Function),
            "procedure" | "procedures" => Some(RoutineKind::Procedure),
            "routine" | "routines" => Some(RoutineKind::Any),
            _ => None,
        };
        if word == "all" {
            self.advance();
            let Tok::Word(what) = self.peek().clone() else { return Err(self.unexpected()) };
            if what != "tables" && what != "sequences" && routine(&what).is_none() {
                return Err(self.unexpected());
            }
            self.advance();
            self.expect_kw("in")?;
            self.expect_kw("schema")?;
            let schemas = self.comma_list(Self::name)?;
            return Ok(match what.as_str() {
                "tables" => GrantOn::AllTables(schemas),
                "sequences" => GrantOn::AllSequences(schemas),
                w => GrantOn::AllRoutines(schemas, routine(w).unwrap_or(RoutineKind::Any)),
            });
        }
        if let Some(kind) = routine(&word) {
            self.advance();
            let list = self.comma_list(|p| {
                let name = p.object_name()?;
                let args = match p.is_op("(") {
                    true => Some(p.drop_args()?.into_iter().filter(|a| a.mode.is_input()).map(|a| a.ty).collect()),
                    false => None,
                };
                Ok(FunctionRef { name, args })
            })?;
            return Ok(GrantOn::Routines(list, kind));
        }
        match word.as_str() {
            "foreign" | "language" | "large" | "parameter" | "tablespace" | "property" => {
                return Err(self.unsupported(&format!("GRANT ... ON {}", word.to_uppercase())));
            }
            "table" | "sequence" | "type" | "domain" | "schema" | "database" => self.advance(),
            _ => {}
        }
        Ok(match word.as_str() {
            "sequence" => GrantOn::Sequences(self.comma_list(Self::object_name)?),
            "type" => GrantOn::Types(self.comma_list(Self::object_name)?),
            "domain" => GrantOn::Domains(self.comma_list(Self::object_name)?),
            "schema" => GrantOn::Schemas(self.comma_list(Self::name)?),
            "database" => GrantOn::Databases(self.comma_list(Self::name)?),
            _ => GrantOn::Relations(self.comma_list(Self::object_name)?),
        })
    }
}
