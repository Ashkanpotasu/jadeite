//! `CREATE`, `ALTER` i `DROP TEXT SEARCH CONFIGURATION | DICTIONARY` (0.14.0, 26g).

use super::super::ast::ConfigChange;
use super::super::tsobject::What;
use super::*;

impl Parser<'_> {
    /// Rodzaj obiektu za `TEXT SEARCH`; `command` = instrukcja do komunikatu.
    pub(super) fn text_object(&mut self, command: &str) -> Result<What> {
        self.expect_kw("search")?;
        for (word, what) in [("configuration", What::Configuration), ("dictionary", What::Dictionary)] {
            if self.eat_kw(word) {
                return Ok(what);
            }
        }
        for (word, shown) in [("parser", "PARSER"), ("template", "TEMPLATE")] {
            if self.is_kw(word) {
                return Err(self.unsupported(&format!("{command} TEXT SEARCH {shown}")));
            }
        }
        Err(self.unexpected())
    }

    /// `(nazwa [= wartość], ...)`; w cudzysłowie wielkość liter zostaje, więc `"DictFile"` nie jest znaną opcją, jak w PostgreSQL.
    fn text_options(&mut self) -> Result<Vec<(Name, Option<ObjectName>)>> {
        self.expect_op("(")?;
        let list = self.comma_list(|p| {
            let name = p.attribute_name()?;
            let value = if p.eat_op("=") { Some(p.text_option_value()?) } else { None };
            Ok((name, value))
        })?;
        self.expect_op(")")?;
        Ok(list)
    }

    /// Wartość opcji: napis, liczba, słowo albo nazwa ze schematem. Napis zostaje w całości w `name`.
    fn text_option_value(&mut self) -> Result<ObjectName> {
        let pos = self.pos();
        if matches!(self.peek(), Tok::Word(_) | Tok::Quoted(_)) && matches!(self.peek_at(1), Tok::Op(".")) {
            return self.object_name();
        }
        Ok(ObjectName::unqualified(Name { text: self.aggregate_value()?, pos }))
    }

    pub(super) fn create_text_object(&mut self) -> Result<Statement> {
        self.i += 2;
        let what = self.text_object("CREATE")?;
        let name = self.object_name()?;
        let options = self.text_options()?;
        match what {
            What::Configuration => {
                let (mut parser, mut copy) = (false, None);
                for (n, value) in options {
                    let missing = || sql_err_at("42601", format!("{} requires a parameter", n.text), n.pos);
                    match n.text.as_str() {
                        "parser" => {
                            let v = value.ok_or_else(missing)?;
                            if !(v.name.text == "default" && matches!(v.schema_str(), None | Some("pg_catalog"))) {
                                return Err(sql_err_at("42704", format!("text search parser \"{}\" does not exist", v.name.text), v.pos()));
                            }
                            parser = true;
                        }
                        "copy" => copy = Some(value.ok_or_else(missing)?),
                        other => return Err(sql_err_at("42601", format!("text search configuration parameter \"{other}\" not recognized"), n.pos)),
                    }
                }
                match (parser, &copy) {
                    (true, Some(_)) => Err(sql_err("42601", "cannot specify both PARSER and COPY options")),
                    (false, None) => Err(sql_err("42P17", "text search parser is required")),
                    _ => Ok(Statement::CreateTextConfig { name, copy }),
                }
            }
            What::Dictionary => {
                let mut template = None;
                let mut rest = Vec::new();
                for (n, value) in options {
                    if n.text == "template" {
                        template = Some(value.ok_or_else(|| sql_err_at("42601", "template requires a parameter", n.pos))?);
                    } else {
                        rest.push((n.text, value.map(|v| option_text(&v))));
                    }
                }
                let template = template.ok_or_else(|| sql_err("42P17", "text search template is required"))?;
                Ok(Statement::CreateTextDictionary { name, template, options: rest })
            }
        }
    }

    pub(super) fn alter_text_object(&mut self) -> Result<Statement> {
        self.i += 2;
        let what = self.text_object("ALTER")?;
        let name = self.object_name()?;
        if self.eat_kws(&["rename", "to"]) {
            return Ok(Statement::RenameTextObject { what, name, to: self.name()? });
        }
        if self.eat_kws(&["set", "schema"]) {
            let schema = self.name()?;
            return Ok(Statement::SetSchema { kind: SchemaObjKind::Text(what), name, args: None, if_exists: false, schema });
        }
        if let Some(to) = self.owner_to()? {
            return Ok(Statement::Owner { on: CommentOn::Text(what, name), if_exists: false, to });
        }
        if what == What::Dictionary {
            let options = self.text_options()?.into_iter().map(|(n, v)| (n.text, v.map(|v| option_text(&v)))).collect();
            return Ok(Statement::AlterTextDictionary { name, options });
        }
        let change = if self.eat_kws(&["drop", "mapping"]) {
            let if_exists = self.eat_kws(&["if", "exists"]);
            self.expect_kw("for")?;
            ConfigChange::Drop { tokens: self.comma_list(Self::name)?, if_exists }
        } else {
            let add = self.eat_kw("add");
            if !add {
                self.expect_kw("alter")?;
            }
            self.expect_kw("mapping")?;
            let tokens = if add || self.is_kw("for") {
                self.expect_kw("for")?;
                Some(self.comma_list(Self::name)?)
            } else {
                None
            };
            match tokens {
                Some(tokens) if add || !self.is_kw("replace") => {
                    self.expect_kw("with")?;
                    ConfigChange::Set { tokens, dictionaries: self.comma_list(Self::object_name)?, add }
                }
                tokens => {
                    self.expect_kw("replace")?;
                    let old = self.object_name()?;
                    self.expect_kw("with")?;
                    ConfigChange::Replace { tokens, old, new: self.object_name()? }
                }
            }
        };
        Ok(Statement::AlterTextConfig { name, change })
    }

    pub(super) fn drop_text_object(&mut self) -> Result<Statement> {
        self.i += 2;
        let what = self.text_object("DROP")?;
        let if_exists = self.eat_kws(&["if", "exists"]);
        let list = self.comma_list(Self::object_name)?;
        let cascade = self.cascade();
        Ok(Statement::DropTextObject { what, list, if_exists, cascade })
    }
}

/// Nazwa ze schematem jako tekst opcji, w takiej postaci, w jakiej czyta ją `parse_name`.
fn option_text(v: &ObjectName) -> String {
    match &v.schema {
        Some(s) => format!("{}.{}", quote_ident(&s.text), quote_ident(&v.name.text)),
        None => v.name.text.clone(),
    }
}
