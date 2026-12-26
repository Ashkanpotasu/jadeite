//! Składnia SQL/JSON (0.11.0, 23f): `JSON_VALUE(...)` i pozostałe funkcje, `IS JSON`, `JSON_TABLE`, a także lista kolumn z typami
//! za funkcją w FROM (`jsonb_to_recordset(j) AS x(a int, b text)`).

use super::super::ast::*;
use super::super::lexer::Tok;
use super::super::types::DataType;
use super::{Parser, Tall, bx};
use crate::error::{Result, sql_err_at};

/// Czy to nazwa, po której w nawiasie stoi składnia SQL/JSON, a nie zwykła lista argumentów?
pub fn is_syntax(w: &str) -> bool {
    w.starts_with("json")
        && matches!(
            w,
            "json" | "json_value" | "json_query" | "json_exists" | "json_object" | "json_array" | "json_scalar" | "json_serialize" | "json_objectagg" | "json_arrayagg"
        )
}

pub(super) fn call(name: &str, args: Vec<Expr>, pos: usize) -> Expr {
    Expr::Call { schema: None, name: name.into(), args, star: false, distinct: false, variadic: false, agg: None, pos }
}

pub(super) fn node(op: JsonSyntax, args: Vec<Expr>, pos: usize) -> JsonExpr {
    JsonExpr { op, args, names: Vec::new(), returning: None, on_empty: None, on_error: None, pos }
}

impl Parser<'_> {
    /// `[VALUE | SCALAR | ARRAY | OBJECT] [WITH | WITHOUT UNIQUE [KEYS]]` za `IS [NOT] JSON`.
    #[inline(never)]
    pub(super) fn is_json(&mut self, expr: Expr, pos: usize) -> Result<Expr> {
        let what = if self.eat_kw("scalar") {
            JsonWhat::Scalar
        } else if self.eat_kw("array") {
            JsonWhat::Array
        } else if self.eat_kw("object") {
            JsonWhat::Object
        } else {
            self.eat_kw("value");
            JsonWhat::Any
        };
        let unique = self.unique_keys();
        Ok(Expr::Json(Box::new(node(JsonSyntax::Is { what, unique }, vec![expr], pos))))
    }

    /// `WITH UNIQUE [KEYS]` (prawda), `WITHOUT UNIQUE [KEYS]` albo nic.
    fn unique_keys(&mut self) -> bool {
        let with = self.eat_kws(&["with", "unique"]);
        if with || self.eat_kws(&["without", "unique"]) {
            self.eat_kw("keys");
        }
        with
    }

    /// Wyrażenie w środku funkcji; `height` pamięta najwyższe.
    #[inline(never)]
    pub(super) fn json_expr(&mut self, height: &mut usize) -> Result<Expr> {
        let (e, h) = self.expr_bp(0)?;
        *height = (*height).max(h);
        Ok(e)
    }

    /// `FORMAT JSON [ENCODING UTF8]`.
    fn format_json(&mut self) -> Result<bool> {
        if !self.eat_kws(&["format", "json"]) {
            return Ok(false);
        }
        if self.eat_kw("encoding") {
            let pos = self.pos();
            let name = self.name()?;
            if name.text != "utf8" {
                return Err(match name.text.as_str() {
                    "utf16" | "utf32" => sql_err_at("0A000", "unsupported JSON encoding", pos).with_hint("Only UTF8 JSON encoding is supported."),
                    _ => sql_err_at("22023", format!("unrecognized JSON encoding: {}", name.text), pos),
                });
            }
        }
        Ok(true)
    }

    /// Wartość z ewentualnym `FORMAT JSON`: tekst staje się wtedy dokumentem typu `to`.
    fn json_value(&mut self, height: &mut usize, to: DataType) -> Result<Expr> {
        let pos = self.pos();
        let e = self.json_expr(height)?;
        Ok(if self.format_json()? {
            *height += 1;
            Expr::Cast { expr: bx(e), to: TypeName::Builtin(to), pos }
        } else {
            e
        })
    }

    #[inline(never)]
    fn json_passing(&mut self, height: &mut usize) -> Result<(Vec<Expr>, Vec<Name>)> {
        if !self.eat_kw("passing") {
            return Ok(Default::default());
        }
        let mut names = Vec::new();
        let values = self.comma_list(|p| {
            let e = p.json_value(height, DataType::Jsonb)?;
            p.expect_kw("as")?;
            names.push(p.label()?);
            Ok(e)
        })?;
        Ok((values, names))
    }

    /// Nazwa, którą może być każde słowo.
    pub(super) fn label(&mut self) -> Result<Name> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::Word(text) | Tok::Quoted(text) => {
                self.advance();
                Ok(Name { text, pos })
            }
            _ => Err(self.unexpected()),
        }
    }

    /// `RETURNING typ [FORMAT JSON]`; `format` = funkcja, w której `FORMAT JSON` jest bez sensu.
    #[inline(never)]
    fn json_returning(&mut self, no_format: Option<&str>) -> Result<Option<TypeName>> {
        if !self.eat_kw("returning") {
            return Ok(None);
        }
        let ty = self.type_name()?;
        let pos = self.pos();
        match (self.format_json()?, no_format) {
            (true, Some(name)) => Err(sql_err_at("42601", format!("cannot specify FORMAT JSON in RETURNING clause of {name}()"), pos)),
            _ => Ok(Some(ty)),
        }
    }

    fn json_behavior(&mut self, height: &mut usize) -> Result<Option<OnJson>> {
        Ok(Some(if self.eat_kw("error") {
            OnJson::Error
        } else if self.eat_kw("null") {
            OnJson::Null
        } else if self.eat_kw("true") {
            OnJson::True
        } else if self.eat_kw("false") {
            OnJson::False
        } else if self.eat_kw("unknown") {
            OnJson::Unknown
        } else if self.eat_kws(&["empty", "object"]) {
            OnJson::EmptyObject
        } else if self.eat_kw("empty") {
            self.eat_kw("array");
            OnJson::EmptyArray
        } else if self.eat_kw("default") {
            OnJson::Default(bx(self.json_expr(height)?))
        } else {
            return Ok(None);
        }))
    }

    /// `[... ON EMPTY] [... ON ERROR]`.
    #[inline(never)]
    fn json_behaviors(&mut self, j: &mut JsonExpr, height: &mut usize) -> Result<()> {
        let only_error = j.op == JsonSyntax::Exists;
        while let Some(b) = self.json_behavior(height)? {
            self.expect_kw("on")?;
            if self.eat_kw("error") {
                j.on_error = Some(b);
                break;
            }
            if only_error || j.on_empty.is_some() || !self.eat_kw("empty") {
                return Err(self.unexpected());
            }
            j.on_empty = Some(b);
        }
        Ok(())
    }

    /// `[WITH | WITHOUT ... WRAPPER] [KEEP | OMIT QUOTES]`; `None` = nic nie podano.
    #[inline(never)]
    fn json_wrapper(&mut self) -> Result<Option<JsonSyntax>> {
        let pos = self.pos();
        let mut wrapper = None;
        if self.eat_kw("without") {
            wrapper = Some(Wrapper::Without);
        } else if self.eat_kw("with") {
            let conditional = self.eat_kw("conditional");
            if !conditional {
                self.eat_kw("unconditional");
            }
            wrapper = Some(if conditional { Wrapper::Conditional } else { Wrapper::Unconditional });
        }
        if wrapper.is_some() {
            self.eat_kw("array");
            self.expect_kw("wrapper")?;
        }
        let omit = self.eat_kw("omit");
        let quotes = omit || self.eat_kw("keep");
        if quotes {
            self.expect_kw("quotes")?;
            if self.eat_kw("on") {
                self.expect_kw("scalar")?;
                self.expect_kw("string")?;
            }
        }
        if omit && wrapper.is_some_and(|w| w != Wrapper::Without) {
            return Err(sql_err_at("42601", "SQL/JSON QUOTES behavior must not be specified when WITH WRAPPER is used", pos));
        }
        Ok((quotes || wrapper.is_some()).then_some(JsonSyntax::Query { wrapper: wrapper.unwrap_or(Wrapper::Without), omit_quotes: omit }))
    }

    /// Funkcja ze składnią SQL/JSON (bieżące słowo to jej nazwa, za nim nawias). Każdy rodzaj ma osobną funkcję, bo razem zajmowałyby
    /// ponad 2 KB stosu na każdy poziom zagnieżdżenia.
    #[inline(never)]
    pub(super) fn json_call(&mut self, w: &str, pos: usize) -> Result<Tall> {
        self.i += 2;
        let mut height = 0;
        let h = &mut height;
        let e = match w {
            "json_value" => self.json_query(JsonSyntax::Value, Some("JSON_VALUE"), h, pos)?,
            "json_exists" => self.json_query(JsonSyntax::Exists, Some("JSON_EXISTS"), h, pos)?,
            "json_query" => self.json_query(JsonSyntax::Query { wrapper: Wrapper::Without, omit_quotes: false }, None, h, pos)?,
            "json_object" => {
                let (e, legacy) = self.json_object(h, pos)?;
                if legacy {
                    self.expect_op(")")?;
                    return Ok((e, self.check_height(height + 1)?));
                }
                e
            }
            "json_array" => self.json_array(h, pos)?,
            "json_arrayagg" | "json_objectagg" => return self.json_aggregate(w == "json_objectagg", pos),
            _ => self.json_simple(w, h, pos)?,
        };
        self.expect_op(")")?;
        Ok((e, self.check_height(height + 1)?))
    }

    /// `JSON(x)`, `JSON_SCALAR(x)`, `JSON_SERIALIZE(x)`.
    #[inline(never)]
    fn json_simple(&mut self, w: &str, h: &mut usize, pos: usize) -> Result<Expr> {
        let arg = if w == "json_scalar" { self.json_expr(h)? } else { self.json_value(h, DataType::Json)? };
        let mut j = node(JsonSyntax::Scalar, vec![arg], pos);
        if w == "json" {
            j.op = JsonSyntax::Parse { unique: self.unique_keys() };
        } else if w == "json_serialize" {
            j.op = JsonSyntax::Serialize;
            j.returning = self.json_returning(None)?;
        }
        Ok(j.into())
    }

    #[inline(never)]
    fn json_query(&mut self, op: JsonSyntax, no_format: Option<&str>, h: &mut usize, pos: usize) -> Result<Expr> {
        let doc = self.json_value(h, DataType::Jsonb)?;
        self.expect_op(",")?;
        let path = self.json_expr(h)?;
        let (values, names) = self.json_passing(h)?;
        let mut j = node(op, vec![doc, path], pos);
        j.args.extend(values);
        j.names = names;
        if op != JsonSyntax::Exists {
            j.returning = self.json_returning(no_format)?;
        }
        if no_format.is_none()
            && let Some(op) = self.json_wrapper()?
        {
            j.op = op;
        }
        self.json_behaviors(&mut j, h)?;
        Ok(j.into())
    }

    /// `NULL ON NULL` (fałsz), `ABSENT ON NULL` (prawda) albo wartość domyślna.
    fn absent_on_null(&mut self, default: bool) -> bool {
        if self.eat_kws(&["absent", "on", "null"]) {
            return true;
        }
        !self.eat_kws(&["null", "on", "null"]) && default
    }

    /// `klucz VALUE wartość` albo `klucz : wartość`. `None` = to nie para (zwykłe `json_object(text[])`), klucz jest wtedy w `plain`.
    #[inline(never)]
    fn json_pair(&mut self, h: &mut usize, plain: Option<&mut Expr>) -> Result<Option<[Expr; 2]>> {
        let key = self.json_expr(h)?;
        if !self.eat_op(":") && !self.eat_kw("value") {
            return match plain {
                Some(p) if self.is_op(",") || self.is_op(")") => {
                    *p = key;
                    Ok(None)
                }
                _ => Err(self.unexpected()),
            };
        }
        Ok(Some([key, self.json_value(h, DataType::Json)?]))
    }

    /// Drugi wynik: zwykła funkcja `json_object(text[] [, text[]])`.
    #[inline(never)]
    fn json_object(&mut self, h: &mut usize, pos: usize) -> Result<(Expr, bool)> {
        let mut args = Vec::new();
        let options = ["returning", "null", "absent", "with", "without"].iter().any(|w| self.is_kw(w)) && !matches!(self.peek_at(1), Tok::Op(_));
        if !self.is_op(")") && !options {
            let mut first = Expr::Null;
            let Some(pair) = self.json_pair(h, Some(&mut first))? else {
                let mut args = vec![first];
                while self.eat_op(",") {
                    args.push(self.json_expr(h)?);
                }
                return Ok((call("json_object", args, pos), true));
            };
            args.extend(pair);
            while self.eat_op(",") {
                args.extend(self.json_pair(h, None)?.into_iter().flatten());
            }
        }
        let absent = self.absent_on_null(false);
        let unique = self.unique_keys();
        let mut j = node(JsonSyntax::Object { absent, unique }, args, pos);
        j.returning = self.json_returning(None)?;
        Ok((j.into(), false))
    }

    #[inline(never)]
    fn json_array(&mut self, h: &mut usize, pos: usize) -> Result<Expr> {
        let mut j = node(JsonSyntax::Array { absent: true }, Vec::new(), pos);
        if self.inner_query() {
            // `subquery` zjada też nawias zamykający, a tu mogą przed nim stać opcje
            let (select, height) = self.open_subquery()?;
            *h = height;
            self.format_json()?;
            j.op = JsonSyntax::ArrayOf;
            j.args.push(Expr::ArraySelect(select, pos));
        } else if !self.is_op(")") && !self.is_kw("returning") {
            j.args = self.comma_list(|p| p.json_value(h, DataType::Json))?;
            j.op = JsonSyntax::Array { absent: self.absent_on_null(true) };
        }
        j.returning = self.json_returning(None)?;
        Ok(j.into())
    }

    /// `JSON_ARRAYAGG(x [ORDER BY ...] ...)`, `JSON_OBJECTAGG(k : v ...)`: zwykły agregat i ewentualna zamiana jego wyniku na inny typ.
    #[inline(never)]
    fn json_aggregate(&mut self, object: bool, pos: usize) -> Result<Tall> {
        let mut height = 0;
        let h = &mut height;
        let args = match object {
            true => self.json_pair(h, None)?.into_iter().flatten().collect(),
            false => vec![self.json_value(h, DataType::Json)?],
        };
        let mut order = Vec::new();
        if !object && self.eat_kws(&["order", "by"]) {
            let outer = std::mem::take(&mut self.tallest);
            order = self.comma_list(Self::order_item)?;
            height = self.check_height(height.max(self.tallest))?;
            self.tallest = outer;
        }
        let absent = self.absent_on_null(!object);
        let unique = object && self.unique_keys();
        let returning = self.json_returning(None)?;
        // `jsonb` buduje własny agregat, bo inaczej liczy powtórzone klucze
        let binary = matches!(returning, Some(TypeName::Builtin(DataType::Jsonb)));
        let name = format!(
            "json{}_{}agg{}{}",
            if binary { "b" } else { "" },
            if object { "object_" } else { "" },
            if unique { "_unique" } else { "" },
            if absent { "_strict" } else { "" }
        );
        let (call, height) = self.call_end(None, Name { text: name, pos }, args, height, [false; 3], order)?;
        let mut j = node(JsonSyntax::Aggregate(if object { "json_objectagg" } else { "json_arrayagg" }), vec![call], pos);
        j.returning = returning;
        Ok((j.into(), self.check_height(height + 1)?))
    }

    // ------------------------------------------------------------ FROM

    /// `(nazwa typ [COLLATE sortowanie], ...)`.
    pub(super) fn field_defs(&mut self) -> Result<Vec<FieldDef>> {
        self.expect_op("(")?;
        let list = self.comma_list(|p| {
            let name = p.name()?;
            let ty = p.type_name()?;
            let collation = if p.eat_kw("collate") { Some(p.collation_name(false)?) } else { None };
            Ok(FieldDef { name, ty, collation })
        })?;
        self.expect_op(")")?;
        Ok(list)
    }

    /// `JSON_TABLE(...)` (nazwa już przeczytana, nawias nie).
    #[inline(never)]
    pub(super) fn json_table(&mut self, name: ObjectName) -> Result<(FuncRef, usize)> {
        self.expect_op("(")?;
        let mut height = 0;
        let h = &mut height;
        let mut args = vec![self.json_value(h, DataType::Jsonb)?];
        self.expect_op(",")?;
        let pos = self.pos();
        let path = match self.json_expr(h)? {
            Expr::String(s) => s,
            _ => return Err(sql_err_at("0A000", "only string constants are supported in JSON_TABLE path specification", pos)),
        };
        let path_name = if self.eat_kw("as") { Some(self.name()?) } else { None };
        let (values, names) = self.json_passing(h)?;
        args.extend(values);
        let root = self.json_level(path, path_name, h, 1)?;
        let on_error = self.json_behavior(h)?;
        if on_error.is_some() {
            self.expect_kw("on")?;
            self.expect_kw("error")?;
        }
        self.expect_op(")")?;
        let table = JsonTable { xml: false, names, root, on_error, pos: name.pos() };
        let f = FuncRef {
            name,
            args,
            variadic: false,
            ordinality: false,
            alias: None,
            columns: Vec::new(),
            others: Vec::new(),
            fields: Vec::new(),
            json_table: Some(Box::new(table)),
        };
        Ok((f, height + 1))
    }

    fn json_path_text(&mut self) -> Result<String> {
        let Tok::String(s) = self.peek().clone() else { return Err(self.unexpected()) };
        self.advance();
        Ok(s)
    }

    /// `COLUMNS (...)`.
    fn json_level(&mut self, path: String, name: Option<Name>, h: &mut usize, depth: usize) -> Result<JsonLevel> {
        self.check_height(depth)?;
        self.expect_kw("columns")?;
        self.expect_op("(")?;
        let mut level = JsonLevel { path, name, columns: Vec::new(), nested: Vec::new() };
        loop {
            let nested = self.is_kw("nested") && (matches!(self.peek_at(1), Tok::String(_)) || self.is_kw_at(1, "path") && matches!(self.peek_at(2), Tok::String(_)));
            if nested {
                self.advance();
                self.eat_kw("path");
                let path = self.json_path_text()?;
                let name = if self.eat_kw("as") { Some(self.name()?) } else { None };
                let inner = self.json_level(path, name, h, depth + 1)?;
                level.nested.push(inner);
            } else {
                let column = self.json_column(h)?;
                level.columns.push(column);
            }
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op(")")?;
        Ok(level)
    }

    fn json_column(&mut self, h: &mut usize) -> Result<JsonColumn> {
        let name = self.name()?;
        if self.eat_kws(&["for", "ordinality"]) {
            return Ok(JsonColumn { name, value: None, path: None });
        }
        let ty = self.type_name()?;
        let pos = name.pos;
        let mut j = node(JsonSyntax::Value, Vec::new(), pos);
        j.returning = Some(ty);
        let query = JsonSyntax::Query { wrapper: Wrapper::Without, omit_quotes: false };
        if self.eat_kw("exists") {
            j.op = JsonSyntax::Exists;
        } else if self.format_json()? {
            j.op = query;
        }
        let path = if self.eat_kw("path") { Some(self.json_path_text()?) } else { None };
        if j.op != JsonSyntax::Exists
            && let Some(op) = self.json_wrapper()?
        {
            j.op = op;
        }
        self.json_behaviors(&mut j, h)?;
        Ok(JsonColumn { name, value: Some(j), path })
    }
}

impl std::convert::From<JsonExpr> for Expr {
    fn from(j: JsonExpr) -> Expr {
        Expr::Json(Box::new(j))
    }
}
