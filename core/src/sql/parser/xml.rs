//! Składnia SQL/XML (0.13.0, 25e): `XMLELEMENT(NAME ...)`, `XMLPARSE(DOCUMENT ...)` i pozostałe oraz `XMLTABLE`.
//! W drzewie to ten sam rodzaj wyrażenia co SQL/JSON ([`JsonExpr`]), więc przejścia po wyrażeniach nie mają osobnych przypadków.

use super::super::ast::*;
use super::super::types::DataType;
use super::super::xmlfn::xml_name;
use super::{Parser, Tall};
use super::json::{call, node};
use crate::error::{Result, sql_err_at};

/// Czy to nazwa, po której w nawiasie stoi składnia SQL/XML?
pub fn is_syntax(w: &str) -> bool {
    w.starts_with("xml") && matches!(w, "xmlconcat" | "xmlelement" | "xmlexists" | "xmlforest" | "xmlparse" | "xmlpi" | "xmlroot" | "xmlserialize")
}

impl Parser<'_> {
    /// Bieżące słowo to nazwa funkcji, za nim nawias.
    #[inline(never)]
    pub(super) fn xml_call(&mut self, w: &str, pos: usize) -> Result<Tall> {
        self.i += 2;
        let mut height = 0;
        let h = &mut height;
        let e = match w {
            "xmlelement" => self.xml_element(h, pos)?,
            "xmlforest" => {
                let mut j = node(JsonSyntax::Xml(XmlSyntax::Forest), Vec::new(), pos);
                self.xml_named(&mut j, h, "unnamed XML element value must be a column reference")?;
                j.into()
            }
            "xmlconcat" => node(JsonSyntax::Xml(XmlSyntax::Concat), self.comma_list(|p| p.json_expr(h))?, pos).into(),
            "xmlexists" => {
                let path = self.json_expr(h)?;
                let doc = self.xml_passing(h)?;
                call("xmlexists", vec![path, doc], pos)
            }
            "xmlpi" => {
                self.expect_kw("name")?;
                let name = self.label()?;
                let args = if self.eat_op(",") { vec![self.json_expr(h)?] } else { Vec::new() };
                let mut j = node(JsonSyntax::Xml(XmlSyntax::Pi), args, pos);
                j.names.push(Name { text: xml_name(&name.text, false), pos: name.pos });
                j.into()
            }
            "xmlroot" => self.xml_root(h, pos)?,
            _ => self.xml_text(w == "xmlserialize", h, pos)?,
        };
        self.expect_op(")")?;
        Ok((e, self.check_height(height + 1)?))
    }

    /// `wyrażenie [AS nazwa], ...`. Kolumna bez nazwy daje swoją; pozycją takiej nazwy jest koniec wyrażenia (tam widok dopisze `AS`).
    #[inline(never)]
    fn xml_named(&mut self, j: &mut JsonExpr, h: &mut usize, unnamed: &str) -> Result<()> {
        loop {
            let start = self.pos();
            let e = self.json_expr(h)?;
            let end = self.toks[self.i - 1].end;
            let name = match (self.eat_kw("as"), &e) {
                (true, _) => {
                    let n = self.label()?;
                    Name { text: xml_name(&n.text, false), pos: n.pos }
                }
                (false, Expr::Column { name, .. }) => Name { text: xml_name(&name.text, true), pos: end },
                _ => return Err(sql_err_at("42601", unnamed, start)),
            };
            j.names.push(name);
            j.args.push(e);
            if !self.eat_op(",") {
                return Ok(());
            }
        }
    }

    /// `XMLELEMENT(NAME n [, XMLATTRIBUTES(...)] [, zawartość...])`.
    #[inline(never)]
    fn xml_element(&mut self, h: &mut usize, pos: usize) -> Result<Expr> {
        self.expect_kw("name")?;
        let name = self.label()?;
        let mut j = node(JsonSyntax::Xml(XmlSyntax::Concat), Vec::new(), pos);
        j.names.push(Name { text: xml_name(&name.text, false), pos: name.pos });
        let mut more = self.eat_op(",");
        if more && self.eat_kw("xmlattributes") {
            self.expect_op("(")?;
            self.xml_named(&mut j, h, "unnamed XML attribute value must be a column reference")?;
            self.expect_op(")")?;
            for (i, n) in j.names.iter().enumerate().skip(2) {
                if j.names[1..i].iter().any(|m| m.text == n.text) {
                    return Err(sql_err_at("42601", format!("XML attribute name \"{}\" appears more than once", n.text), n.pos));
                }
            }
            more = self.eat_op(",");
        }
        j.op = JsonSyntax::Xml(XmlSyntax::Element { attributes: j.args.len() });
        if more {
            j.args.extend(self.comma_list(|p| p.json_expr(h))?);
        }
        Ok(j.into())
    }

    /// `XMLROOT(x, VERSION v | NO VALUE [, STANDALONE YES | NO | NO VALUE])`.
    #[inline(never)]
    fn xml_root(&mut self, h: &mut usize, pos: usize) -> Result<Expr> {
        let mut args = vec![self.json_expr(h)?];
        self.expect_op(",")?;
        self.expect_kw("version")?;
        if !self.eat_kws(&["no", "value"]) {
            args.push(self.json_expr(h)?);
        }
        let mut standalone = Standalone::Kept;
        if self.eat_op(",") {
            self.expect_kw("standalone")?;
            standalone = if self.eat_kw("yes") {
                Standalone::Yes
            } else if self.eat_kws(&["no", "value"]) {
                Standalone::None
            } else {
                self.expect_kw("no")?;
                Standalone::No
            };
        }
        Ok(node(JsonSyntax::Xml(XmlSyntax::Root(standalone)), args, pos).into())
    }

    /// `XMLPARSE(DOCUMENT | CONTENT tekst ...)`, `XMLSERIALIZE(DOCUMENT | CONTENT x AS typ ...)`.
    #[inline(never)]
    fn xml_text(&mut self, serialize: bool, h: &mut usize, pos: usize) -> Result<Expr> {
        let document = self.eat_kw("document");
        if !document {
            self.expect_kw("content")?;
        }
        let mut j = node(JsonSyntax::Xml(XmlSyntax::Parse { document }), vec![self.json_expr(h)?], pos);
        if serialize {
            self.expect_kw("as")?;
            j.returning = Some(self.type_name()?);
            let indent = self.eat_kw("indent");
            if !indent && self.eat_kw("no") {
                self.expect_kw("indent")?;
            }
            j.op = JsonSyntax::Xml(XmlSyntax::Serialize { document, indent });
        } else if self.eat_kw("preserve") || self.eat_kw("strip") {
            // zapisany tekst jest w obu przypadkach taki sam, jak w PostgreSQL
            self.expect_kw("whitespace")?;
        }
        Ok(j.into())
    }

    /// `PASSING [BY REF | BY VALUE] dokument [BY REF | BY VALUE]`; sposób przekazania nic nie zmienia.
    fn xml_passing(&mut self, h: &mut usize) -> Result<Expr> {
        self.expect_kw("passing")?;
        self.xml_mechanism()?;
        let e = self.json_expr(h)?;
        self.xml_mechanism()?;
        Ok(e)
    }

    fn xml_mechanism(&mut self) -> Result<()> {
        if self.eat_kw("by") && !self.eat_kw("ref") {
            self.expect_kw("value")?;
        }
        Ok(())
    }

    /// `XMLTABLE(...)` (nazwa już przeczytana, nawias nie). Argumenty: dokument, ścieżka wierszy, adresy przestrzeni nazw.
    #[inline(never)]
    pub(super) fn xml_table(&mut self, name: ObjectName) -> Result<(FuncRef, usize)> {
        self.expect_op("(")?;
        let mut height = 0;
        let h = &mut height;
        let (mut uris, mut names) = (Vec::new(), Vec::<Name>::new());
        if self.is_kw("xmlnamespaces") {
            self.advance();
            self.expect_op("(")?;
            loop {
                if self.is_kw("default") {
                    return Err(sql_err_at("0A000", "DEFAULT namespace is not supported", self.pos()));
                }
                uris.push(self.json_expr(h)?);
                self.expect_kw("as")?;
                let n = self.label()?;
                if names.iter().any(|m| m.text == n.text) {
                    return Err(sql_err_at("42601", format!("namespace name \"{}\" is not unique", n.text), n.pos));
                }
                names.push(n);
                if !self.eat_op(",") {
                    break;
                }
            }
            self.expect_op(")")?;
            self.expect_op(",")?;
        }
        let path = self.json_expr(h)?;
        let mut args = vec![self.xml_passing(h)?, path];
        args.extend(uris);
        self.expect_kw("columns")?;
        let columns = self.comma_list(|p| p.xml_column(h))?;
        self.expect_op(")")?;
        let root = JsonLevel { path: String::new(), name: None, columns, nested: Vec::new() };
        let table = JsonTable { xml: true, names, root, on_error: None, pos: name.pos() };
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

    /// `nazwa FOR ORDINALITY` albo `nazwa typ [PATH w] [DEFAULT w] [NOT NULL | NULL]` w dowolnej kolejności.
    fn xml_column(&mut self, h: &mut usize) -> Result<JsonColumn> {
        let name = self.name()?;
        if self.eat_kws(&["for", "ordinality"]) {
            return Ok(JsonColumn { name, value: None, path: None });
        }
        let ty = match self.type_name()? {
            TypeName::Builtin(DataType::Record) => return Err(sql_err_at("0A000", "XMLTABLE column cannot be a record", name.pos)),
            t => t,
        };
        let (mut path, mut default, mut null) = (None, None, None);
        loop {
            let pos = self.pos();
            let repeated = |what: &str| Err(sql_err_at("42601", format!("only one {what} value is allowed"), pos));
            if self.eat_kw("path") {
                if path.replace(self.json_expr(h)?).is_some() {
                    return repeated("PATH");
                }
            } else if self.eat_kw("default") {
                if default.replace(self.json_expr(h)?).is_some() {
                    return repeated("DEFAULT");
                }
            } else {
                let not = self.eat_kws(&["not", "null"]);
                if !not && !self.eat_kw("null") {
                    break;
                }
                if null.replace(!not).is_some() {
                    let msg = format!("conflicting or redundant NULL / NOT NULL declarations for column \"{}\"", name.text);
                    return Err(sql_err_at("42601", msg, pos));
                }
            }
        }
        let op = XmlSyntax::Column { path: path.is_some(), default: default.is_some(), not_null: null == Some(false) };
        let mut j = node(JsonSyntax::Xml(op), path.into_iter().chain(default).collect(), name.pos);
        j.returning = Some(ty);
        Ok(JsonColumn { name, value: Some(j), path: None })
    }
}
