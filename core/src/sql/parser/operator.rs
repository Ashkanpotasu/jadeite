//! `CREATE`, `ALTER` i `DROP OPERATOR` (0.14.0, 26f3).

use super::super::ast::{CreateOperator, OperatorOptions};
use super::*;

impl Parser<'_> {
    /// `CREATE OPERATOR znak (cecha [= wartość], ...)`.
    pub(super) fn create_operator(&mut self) -> Result<Statement> {
        self.i += 2;
        if self.is_kw("class") || self.is_kw("family") {
            return Err(self.unsupported("CREATE OPERATOR CLASS and OPERATOR FAMILY"));
        }
        let name = self.operator_name()?;
        let mut c = CreateOperator { name, left: None, right: None, function: None, options: OperatorOptions::default() };
        self.expect_op("(")?;
        loop {
            let key = self.attribute_name()?;
            match key.text.as_str() {
                "leftarg" | "rightarg" => {
                    self.expect_op("=")?;
                    if self.is_kw("setof") {
                        return Err(sql_err_at("42P13", "SETOF type not allowed for operator argument", self.pos()));
                    }
                    let ty = Some(self.type_name()?);
                    if key.text == "leftarg" { c.left = ty } else { c.right = ty }
                }
                "function" | "procedure" => {
                    self.expect_op("=")?;
                    c.function = Some(self.step_name()?);
                }
                // stare nazwy: operatory sortowania mówiły kiedyś, że działa złączenie przez scalanie
                "sort1" | "sort2" | "ltcmp" | "gtcmp" => {
                    self.expect_op("=")?;
                    self.operator()?;
                    c.options.merges = Some(true);
                }
                other if self.operator_option(other, &mut c.options)? => {}
                other => {
                    if self.eat_op("=") {
                        self.skip_aggregate_value()?;
                    }
                    self.ignored.push(format!("operator attribute \"{other}\" not recognized"));
                }
            }
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op(")")?;
        Ok(Statement::CreateOperator(Box::new(c)))
    }

    /// Nazwa cechy; `function` i `join` są też słowami kluczowymi.
    pub(super) fn attribute_name(&mut self) -> Result<Name> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::Word(text) => {
                self.advance();
                Ok(Name { text, pos })
            }
            _ => self.name(),
        }
    }

    /// Cecha wspólna dla `CREATE` i `ALTER`; `false` = to nie jest żadna z nich.
    fn operator_option(&mut self, key: &str, o: &mut OperatorOptions) -> Result<bool> {
        match key {
            "commutator" | "negator" => {
                self.expect_op("=")?;
                let other = Some(self.operator()?);
                if key == "commutator" { o.commutator = other } else { o.negator = other }
            }
            "restrict" | "join" => {
                self.expect_op("=")?;
                let f = Some(if self.eat_kw("none") { None } else { Some(self.step_name()?) });
                if key == "restrict" { o.restrict = f } else { o.join = f }
            }
            "hashes" | "merges" => {
                let on = if self.eat_op("=") { self.switch(key)? } else { true };
                if key == "hashes" { o.hashes = Some(on) } else { o.merges = Some(on) }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn switch(&mut self, key: &str) -> Result<bool> {
        let pos = self.pos();
        match self.aggregate_value()?.to_lowercase().as_str() {
            "true" | "on" | "1" => Ok(true),
            "false" | "off" | "0" => Ok(false),
            _ => Err(sql_err_at("42601", format!("{key} requires a Boolean value"), pos)),
        }
    }

    /// `znak (typ, typ)` albo `znak (NONE, typ)`: jeden typ w wyniku znaczy operator przedrostkowy.
    pub(super) fn operator_ref(&mut self) -> Result<FunctionRef> {
        let name = self.operator_name()?;
        self.expect_op("(")?;
        let prefix = self.eat_kw("none");
        let first = if prefix { None } else { Some(self.type_name()?) };
        let pos = self.pos();
        if !prefix && self.is_op(")") {
            return Err(sql_err_at("42601", "missing argument", pos).with_hint("Use NONE to denote the missing argument of a unary operator."));
        }
        self.expect_op(",")?;
        if !prefix && self.is_kw("none") {
            return Err(sql_err_at("42601", "postfix operators are not supported", self.pos()));
        }
        let args = first.into_iter().chain([self.type_name()?]).collect();
        self.expect_op(")")?;
        Ok(FunctionRef { name, args: Some(args) })
    }

    pub(super) fn drop_operator(&mut self) -> Result<Statement> {
        self.i += 2;
        if self.is_kw("class") || self.is_kw("family") {
            return Err(self.unsupported("DROP OPERATOR CLASS and OPERATOR FAMILY"));
        }
        let if_exists = self.eat_kws(&["if", "exists"]);
        let list = self.comma_list(Self::operator_ref)?;
        let cascade = self.cascade();
        Ok(Statement::DropOperator { list, if_exists, cascade })
    }

    pub(super) fn alter_operator(&mut self) -> Result<Statement> {
        self.i += 2;
        if self.is_kw("class") || self.is_kw("family") {
            return Err(self.unsupported("ALTER OPERATOR CLASS and OPERATOR FAMILY"));
        }
        let target = self.operator_ref()?;
        if self.eat_kws(&["set", "schema"]) {
            let schema = self.name()?;
            return Ok(Statement::SetSchema { kind: SchemaObjKind::Operator, name: target.name, args: target.args, if_exists: false, schema });
        }
        if let Some(to) = self.owner_to()? {
            return Ok(Statement::Owner { on: CommentOn::Operator(target), if_exists: false, to });
        }
        self.expect_kw("set")?;
        self.expect_op("(")?;
        let mut options = OperatorOptions::default();
        loop {
            let key = self.attribute_name()?;
            if !self.operator_option(&key.text, &mut options)? {
                let fixed = matches!(key.text.as_str(), "leftarg" | "rightarg" | "function" | "procedure");
                let what = if fixed { "cannot be changed" } else { "not recognized" };
                return Err(sql_err_at("42601", format!("operator attribute \"{}\" {what}", key.text), key.pos));
            }
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op(")")?;
        Ok(Statement::AlterOperator { target, options })
    }
}
