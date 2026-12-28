//! `CREATE`, `ALTER` i `DROP EXTENSION` (0.15.0, 27d).

use super::super::ast::{CreateExtension, ExtensionAction};
use super::*;

impl Parser<'_> {
    /// `CREATE EXTENSION [IF NOT EXISTS] nazwa [WITH] [SCHEMA s] [VERSION v] [CASCADE]`.
    pub(super) fn create_extension(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_not_exists = self.eat_kws(&["if", "not", "exists"]);
        let name = self.name()?;
        self.eat_kw("with");
        let mut c = CreateExtension { name, if_not_exists, schema: None, version: None };
        let mut cascade = false;
        loop {
            let pos = self.pos();
            let again = if self.eat_kw("schema") {
                c.schema.replace(self.name()?).is_some()
            } else if self.eat_kw("version") {
                c.version.replace(self.extension_version()?).is_some()
            } else if self.eat_kw("cascade") {
                // żadne z rozszerzeń nie potrzebuje innego
                std::mem::replace(&mut cascade, true)
            } else {
                return Ok(Statement::CreateExtension(c));
            };
            if again {
                return Err(sql_err_at("42601", "conflicting or redundant options", pos));
            }
        }
    }

    /// Numer wersji: napis albo nazwa.
    fn extension_version(&mut self) -> Result<Name> {
        let pos = self.pos();
        match self.peek() {
            Tok::String(_) => Ok(Name { text: self.string_lit()?, pos }),
            _ => self.name(),
        }
    }

    pub(super) fn drop_extension(&mut self) -> Result<Statement> {
        self.i += 2;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let names = self.comma_list(Self::name)?;
        let cascade = self.cascade();
        Ok(Statement::DropExtension { names, if_exists, cascade })
    }

    /// `ALTER EXTENSION nazwa UPDATE [TO v] | SET SCHEMA s | ADD ... | DROP ...`.
    pub(super) fn alter_extension(&mut self) -> Result<Statement> {
        self.i += 2;
        let name = self.name()?;
        let action = if self.eat_kw("update") {
            ExtensionAction::Update(if self.eat_kw("to") { Some(self.extension_version()?) } else { None })
        } else if self.eat_kws(&["set", "schema"]) {
            ExtensionAction::SetSchema(self.name()?)
        } else if self.eat_kw("add") || self.eat_kw("drop") {
            // reszty nie czytamy, bo i tak będzie błąd
            while !matches!(self.peek(), Tok::Eof) && !self.is_op(";") {
                self.advance();
            }
            ExtensionAction::Member
        } else {
            return Err(self.unexpected());
        };
        Ok(Statement::AlterExtension { name, action })
    }
}
