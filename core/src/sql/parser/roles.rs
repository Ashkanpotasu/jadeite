//! `CREATE`/`ALTER`/`DROP ROLE | USER | GROUP`, `GRANT rola TO rola`, `REVOKE` i `SET ROLE` (0.13.0, 25a1).

use super::super::ast::{RoleChange, RoleGrant, RoleOption, RoleSpec};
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
        if self.is_kw_at(n, "on") {
            return Err(self.unsupported(if grant { "GRANT ... ON" } else { "REVOKE ... ON" }));
        }
        self.advance();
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
                let pos = p.pos();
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
                match slot.replace(value) {
                    None => Ok(()),
                    Some(_) => Err(sql_err_at("42601", "conflicting or redundant options", pos)),
                }
            })?;
        }
        let by = if self.eat_kws(&["granted", "by"]) { Some(self.role_spec()?) } else { None };
        if grant {
            return Ok(Statement::GrantRole { roles, members, options, by });
        }
        let cascade = self.cascade();
        Ok(Statement::RevokeRole { roles, members, option, by, cascade })
    }
}
