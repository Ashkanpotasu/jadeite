//! Składnia `COPY` (0.11.0, 23g1): opcje w nawiasie, starszy zapis bez nawiasu (`WITH CSV HEADER`) i sprawdzenie, czy do siebie pasują.

use super::super::ast::*;
use super::super::lexer::Tok;
use super::Parser;
use crate::error::{Error, Result, sql_err, sql_err_at};

/// Wartość opcji tak, jak ją zapisano.
enum Arg {
    None,
    Text(String),
    Star,
    List(Vec<Name>),
}

type Raw = (Name, Arg);

/// Słowa, po których w starszym zapisie stoi napis.
const WITH_TEXT: [&str; 5] = ["delimiter", "null", "quote", "escape", "encoding"];

impl Parser<'_> {
    pub(super) fn copy(&mut self) -> Result<Statement> {
        let mut raw: Vec<Raw> = Vec::new();
        self.advance();
        if self.is_kw("binary") {
            raw.push((Name { text: "format".into(), pos: self.pos() }, Arg::Text("binary".into())));
            self.advance();
        }
        let what = if self.eat_op("(") {
            if !self.starts_query() && !self.starts_data_change() {
                return Err(self.unexpected());
            }
            let q = self.statement()?;
            self.expect_op(")")?;
            CopyWhat::Query(Box::new(q))
        } else {
            let name = self.object_name()?;
            let columns = if self.is_op("(") { Some(self.names()?) } else { None };
            CopyWhat::Table { name, columns }
        };
        let from = self.is_kw("from");
        if !from && !self.is_kw("to") || from && matches!(what, CopyWhat::Query(_)) {
            return Err(self.unexpected());
        }
        self.advance();
        if self.is_kw("program") {
            return Err(self.unsupported("COPY with PROGRAM"));
        }
        let file = match self.peek() {
            Tok::Word(w) if w == "stdin" || w == "stdout" => {
                self.advance();
                None
            }
            Tok::String(_) | Tok::Param(_) => Some(self.primary()?.0),
            _ => return Err(self.unexpected()),
        };
        let given = self.params;
        self.copy_options(&mut raw)?;
        let options = check(from, raw)?;
        let filter = match self.is_kw("where") {
            true if !from => return Err(sql_err_at("42601", "WHERE clause not allowed with COPY TO", self.pos())),
            true => {
                self.advance();
                Some(self.without_subqueries("COPY FROM WHERE condition", Self::expr)?)
            }
            false => None,
        };
        if from && file.is_none() {
            if given > 0 || self.params > 0 {
                return Err(sql_err("0A000", "COPY FROM STDIN cannot have parameters"));
            }
            self.params = 1; // dane
        }
        Ok(Statement::Copy(Box::new(Copy { what, from, file, options, filter })))
    }

    fn copy_options(&mut self, raw: &mut Vec<Raw>) -> Result<()> {
        if self.is_kw("using") || self.is_kw("delimiters") {
            self.eat_kw("using");
            let pos = self.pos();
            self.expect_kw("delimiters")?;
            raw.push((Name { text: "delimiter".into(), pos }, Arg::Text(self.string_lit()?)));
        }
        self.eat_kw("with");
        if self.eat_op("(") {
            raw.extend(self.comma_list(Self::copy_option)?);
            return self.expect_op(")");
        }
        loop {
            let pos = self.pos();
            let Tok::Word(w) = self.peek().clone() else { return Ok(()) };
            let (name, arg) = match w.as_str() {
                "csv" | "binary" => {
                    self.advance();
                    ("format", Arg::Text(w.clone()))
                }
                "header" | "freeze" => {
                    self.advance();
                    (w.as_str(), Arg::None)
                }
                o if WITH_TEXT.contains(&o) => {
                    self.advance();
                    self.eat_kw("as");
                    (o, Arg::Text(self.string_lit()?))
                }
                "force" => {
                    self.advance();
                    let name = if self.eat_kw("quote") {
                        "force_quote"
                    } else if self.eat_kws(&["not", "null"]) {
                        "force_not_null"
                    } else {
                        self.expect_kw("null")?;
                        "force_null"
                    };
                    (name, if self.eat_op("*") { Arg::Star } else { Arg::List(self.comma_list(Self::name)?) })
                }
                _ => return Ok(()),
            };
            raw.push((Name { text: name.into(), pos }, arg));
        }
    }

    /// `nazwa [wartość]` w nawiasie.
    fn copy_option(&mut self) -> Result<Raw> {
        let pos = self.pos();
        let text = match self.peek() {
            Tok::Word(w) | Tok::Quoted(w) => w.clone(),
            _ => return Err(self.unexpected()),
        };
        self.advance();
        let arg = match self.peek().clone() {
            Tok::Word(s) | Tok::Quoted(s) | Tok::String(s) | Tok::Number(s) => {
                self.advance();
                Arg::Text(s)
            }
            Tok::Op("-") => {
                self.advance();
                let Tok::Number(n) = self.peek().clone() else { return Err(self.unexpected()) };
                self.advance();
                Arg::Text(format!("-{n}"))
            }
            Tok::Op("*") => {
                self.advance();
                Arg::Star
            }
            Tok::Op("(") => Arg::List(self.names()?),
            _ => Arg::None,
        };
        Ok((Name { text, pos }, arg))
    }
}

fn redundant(n: &Name) -> Error {
    sql_err_at("42601", "conflicting or redundant options", n.pos)
}

fn text(n: &Name, a: Arg) -> Result<String> {
    match a {
        Arg::Text(s) => Ok(s),
        Arg::Star => Ok("*".into()),
        _ => Err(sql_err_at("42601", format!("{} requires a parameter", n.text), n.pos)),
    }
}

fn boolean(n: &Name, a: Arg) -> Result<bool> {
    match a {
        Arg::None => Ok(true),
        Arg::Text(s) => match s.to_lowercase().as_str() {
            "true" | "on" | "1" => Ok(true),
            "false" | "off" | "0" => Ok(false),
            _ => Err(sql_err_at("42601", format!("{} requires a Boolean value", n.text), n.pos)),
        },
        _ => Err(sql_err_at("42601", format!("{} requires a Boolean value", n.text), n.pos)),
    }
}

fn header(n: &Name, a: Arg, from: bool) -> Result<CopyHeader> {
    if let Arg::Text(s) = &a {
        if s.eq_ignore_ascii_case("match") {
            return if from { Ok(CopyHeader::Match) } else { Err(sql_err("0A000", format!("cannot use \"{s}\" with HEADER in COPY TO"))) };
        }
        if let Ok(lines) = s.parse::<i64>() {
            return match u64::try_from(lines) {
                Ok(lines) if from || lines < 2 => Ok(CopyHeader::Lines(lines)),
                Ok(_) => Err(sql_err("0A000", "a HEADER value greater than 1 is not supported in COPY TO")),
                Err(_) => Err(sql_err("22023", "a negative integer value cannot be specified for HEADER")),
            };
        }
    }
    match boolean(n, a) {
        Ok(yes) => Ok(CopyHeader::Lines(yes.into())),
        Err(_) => Err(sql_err_at("42601", "HEADER requires a Boolean value, a non-negative integer, or the string \"match\"", n.pos)),
    }
}

fn force(n: &Name, a: Arg) -> Result<CopyForce> {
    match a {
        Arg::Star => Ok(CopyForce::All),
        Arg::List(l) => Ok(CopyForce::Columns(l)),
        _ => Err(sql_err_at("22023", format!("argument to option \"{}\" must be a list of column names", n.text), n.pos)),
    }
}

/// Znak będący opcją: dokładnie jeden bajt.
fn byte(what: &str, s: &str) -> Result<u8> {
    match s.as_bytes() {
        [b] => Ok(*b),
        _ => Err(sql_err("0A000", format!("COPY {what} must be a single one-byte character"))),
    }
}

/// Jak `ProcessCopyOptions` w PostgreSQL: najpierw każda opcja osobno, potem razem.
fn check(from: bool, raw: Vec<Raw>) -> Result<CopyOptions> {
    let mut format = None;
    let (mut delimiter, mut null, mut default, mut quote, mut escape) = (None, None, None, None, None);
    let (mut head, mut on_error, mut freeze, mut encoding, mut verbosity) = (None, None, None, None, None);
    let (mut force_quote, mut force_not_null, mut force_null, mut force_array, mut reject_limit) = (None, None, None, None, None);
    fn put<T>(slot: &mut Option<T>, n: &Name, v: T) -> Result<()> {
        if slot.is_some() {
            return Err(redundant(n));
        }
        *slot = Some(v);
        Ok(())
    }
    for (n, a) in raw {
        match n.text.as_str() {
            "format" => {
                let s = text(&n, a)?;
                let f = match s.as_str() {
                    "text" => CopyFormat::Text,
                    "csv" => CopyFormat::Csv,
                    "json" if from => return Err(sql_err("22023", "COPY FORMAT JSON cannot be used with COPY FROM")),
                    "json" => CopyFormat::Json,
                    "binary" => return Err(sql_err_at("0A000", "COPY format \"binary\" is not supported yet", n.pos)),
                    _ => return Err(sql_err_at("22023", format!("COPY format \"{s}\" not recognized"), n.pos)),
                };
                put(&mut format, &n, f)?;
            }
            "freeze" => put(&mut freeze, &n, boolean(&n, a)?)?,
            "delimiter" => put(&mut delimiter, &n, text(&n, a)?)?,
            "null" => put(&mut null, &n, text(&n, a)?)?,
            "default" => put(&mut default, &n, text(&n, a)?)?,
            "header" => put(&mut head, &n, header(&n, a, from)?)?,
            "quote" => put(&mut quote, &n, text(&n, a)?)?,
            "escape" => put(&mut escape, &n, text(&n, a)?)?,
            "force_quote" => put(&mut force_quote, &n, force(&n, a)?)?,
            "force_not_null" => put(&mut force_not_null, &n, force(&n, a)?)?,
            "force_null" => put(&mut force_null, &n, force(&n, a)?)?,
            "force_array" => put(&mut force_array, &n, boolean(&n, a)?)?,
            "encoding" => {
                let s = text(&n, a)?;
                let plain: String = s.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_lowercase();
                if !matches!(plain.as_str(), "utf8" | "unicode") {
                    let known = ["latin", "iso8859", "win", "koi8", "euc", "sqlascii", "sjis", "shiftjis", "big5", "gb", "uhc", "johab", "mule"];
                    if !known.iter().any(|k| plain.starts_with(k)) {
                        return Err(sql_err_at("22023", "argument to option \"encoding\" must be a valid encoding name", n.pos));
                    }
                    return Err(sql_err_at("0A000", format!("encoding \"{s}\" is not supported yet; only UTF8 is"), n.pos));
                }
                put(&mut encoding, &n, ())?;
            }
            "on_error" => {
                let s = text(&n, a)?;
                if !from {
                    return Err(sql_err_at("22023", "COPY ON_ERROR cannot be used with COPY TO", n.pos));
                }
                let v = match s.to_lowercase().as_str() {
                    "stop" => CopyOnError::Stop,
                    "ignore" => CopyOnError::Ignore,
                    "set_null" => CopyOnError::SetNull,
                    _ => return Err(sql_err_at("22023", format!("COPY ON_ERROR \"{s}\" not recognized"), n.pos)),
                };
                put(&mut on_error, &n, v)?;
            }
            "reject_limit" => {
                let s = text(&n, a)?;
                let limit = s.parse::<i64>().map_err(|_| sql_err_at("42601", "reject_limit requires a numeric value", n.pos))?;
                let limit = u64::try_from(limit).ok().filter(|l| *l > 0);
                put(&mut reject_limit, &n, limit.ok_or_else(|| sql_err("22023", format!("REJECT_LIMIT ({s}) must be greater than zero")))?)?;
            }
            "log_verbosity" => {
                let s = text(&n, a)?;
                let v = match s.to_lowercase().as_str() {
                    "silent" => -1,
                    "default" => 0,
                    "verbose" => 1,
                    _ => return Err(sql_err_at("22023", format!("COPY LOG_VERBOSITY \"{s}\" not recognized"), n.pos)),
                };
                put(&mut verbosity, &n, v)?;
            }
            o => return Err(sql_err_at("42601", format!("option \"{o}\" not recognized"), n.pos)),
        }
    }

    let format = format.unwrap_or(CopyFormat::Text);
    let csv = format == CopyFormat::Csv;
    if format == CopyFormat::Json {
        let given = [("DELIMITER", delimiter.is_some()), ("NULL", null.is_some()), ("DEFAULT", default.is_some()), ("HEADER", head.is_some())];
        if let Some((o, _)) = given.iter().find(|(_, g)| *g) {
            return Err(sql_err(if o == &"HEADER" { "0A000" } else { "42601" }, format!("cannot specify {o} in JSON mode")));
        }
    } else if force_array.is_some() {
        return Err(sql_err("22023", "COPY FORCE_ARRAY can only be used with JSON mode"));
    }
    let delimiter = byte("delimiter", delimiter.as_deref().unwrap_or(if csv { "," } else { "\t" }))?;
    if matches!(delimiter, b'\r' | b'\n') {
        return Err(sql_err("22023", "COPY delimiter cannot be newline or carriage return"));
    }
    let null = null.unwrap_or_else(|| if csv { String::new() } else { "\\N".into() });
    if null.contains(['\r', '\n']) {
        return Err(sql_err("22023", "COPY null representation cannot use newline or carriage return"));
    }
    if default.as_ref().is_some_and(|d| d.contains(['\r', '\n'])) {
        return Err(sql_err("22023", "COPY default representation cannot use newline or carriage return"));
    }
    if !csv && b"\\.abcdefghijklmnopqrstuvwxyz0123456789".contains(&delimiter) {
        return Err(sql_err("22023", format!("COPY delimiter cannot be \"{}\"", char::from(delimiter))));
    }
    let csv_only = [
        ("QUOTE", quote.is_some()),
        ("ESCAPE", escape.is_some()),
        ("FORCE_QUOTE", force_quote.is_some()),
        ("FORCE_NOT_NULL", force_not_null.is_some()),
        ("FORCE_NULL", force_null.is_some()),
    ];
    if !csv && let Some((o, _)) = csv_only.iter().find(|(_, g)| *g) {
        return Err(sql_err("0A000", format!("COPY {o} requires CSV mode")));
    }
    let quote = byte("quote", quote.as_deref().unwrap_or("\""))?;
    if csv && delimiter == quote {
        return Err(sql_err("22023", "COPY delimiter and quote must be different"));
    }
    let escape = escape.map_or(Ok(quote), |e| byte("escape", &e))?;
    let one_way = [
        ("FORCE_QUOTE", force_quote.is_some() && from),
        ("FORCE_NOT_NULL", force_not_null.is_some() && !from),
        ("FORCE_NULL", force_null.is_some() && !from),
    ];
    if let Some((o, _)) = one_way.iter().find(|(_, wrong)| *wrong) {
        let code = if from { "0A000" } else { "22023" }; // tak samo niekonsekwentnie jak w PostgreSQL
        return Err(sql_err(code, format!("COPY {o} cannot be used with COPY {}", if from { "FROM" } else { "TO" })));
    }
    let clash = |name: &str, s: &str| {
        if s.as_bytes().contains(&delimiter) {
            return Err(sql_err("22023", format!("COPY delimiter character must not appear in the {name} specification")));
        }
        if csv && s.as_bytes().contains(&quote) {
            return Err(sql_err("22023", format!("CSV quote character must not appear in the {name} specification")));
        }
        Ok(())
    };
    clash("NULL", &null)?;
    if freeze == Some(true) && !from {
        return Err(sql_err("0A000", "COPY FREEZE cannot be used with COPY TO"));
    }
    if let Some(d) = &default {
        if !from {
            return Err(sql_err("0A000", "COPY DEFAULT cannot be used with COPY TO"));
        }
        clash("DEFAULT", d)?;
        if *d == null {
            return Err(sql_err("0A000", "NULL specification and DEFAULT specification cannot be the same"));
        }
    }
    let on_error = on_error.unwrap_or(CopyOnError::Stop);
    if reject_limit.is_some() && on_error != CopyOnError::Ignore {
        return Err(sql_err("22023", "COPY REJECT_LIMIT requires ON_ERROR to be set to IGNORE"));
    }
    Ok(CopyOptions {
        format,
        delimiter,
        null,
        default,
        header: head.unwrap_or(CopyHeader::Lines(0)),
        quote,
        escape,
        force_quote,
        force_not_null,
        force_null,
        force_array: force_array.unwrap_or(false),
        on_error,
        reject_limit,
        verbosity: verbosity.unwrap_or(0),
    })
}
