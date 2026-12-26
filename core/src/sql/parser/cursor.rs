//! Składnia kursorów (0.14.0, 26d): `DECLARE`, `FETCH`, `MOVE`, `CLOSE`.

use super::super::ast::*;
use super::super::cursor::with_keys;
use super::super::lexer::Tok;
use super::Parser;
use crate::error::{Result, sql_err, sql_err_at};

impl Parser<'_> {
    /// `DECLARE nazwa [BINARY] [INSENSITIVE | ASENSITIVE] [[NO] SCROLL] CURSOR [{WITH | WITHOUT} HOLD] FOR zapytanie`
    pub(super) fn declare(&mut self) -> Result<Statement> {
        let start = self.pos();
        self.advance();
        let name = self.name()?.text;
        let (mut binary, mut scroll, mut no_scroll, mut insensitive, mut asensitive) = (false, false, false, false, false);
        while !self.eat_kw("cursor") {
            if self.eat_kws(&["no", "scroll"]) {
                no_scroll = true;
            } else if self.eat_kw("scroll") {
                scroll = true;
            } else if self.eat_kw("binary") {
                binary = true;
            } else if self.eat_kw("insensitive") {
                insensitive = true;
            } else if self.eat_kw("asensitive") {
                asensitive = true;
            } else {
                return Err(self.unexpected());
            }
        }
        let hold = self.eat_kws(&["with", "hold"]);
        if !hold {
            self.eat_kws(&["without", "hold"]);
        }
        self.expect_kw("for")?;
        for (both, what) in [(scroll && no_scroll, "SCROLL and NO SCROLL"), (insensitive && asensitive, "INSENSITIVE and ASENSITIVE")] {
            if both {
                return Err(sql_err("42P11", format!("cannot specify both {what}")));
            }
        }
        if !self.starts_query() {
            return Err(self.unexpected());
        }
        let pos = self.pos();
        let Statement::Select(mut query) = self.statement()? else {
            return Err(sql_err_at("0A000", "DECLARE CURSOR must not contain data-modifying statements in WITH", pos));
        };
        if query.with.iter().any(|c| c.dml.is_some()) {
            return Err(sql_err_at("0A000", "DECLARE CURSOR must not contain data-modifying statements in WITH", pos));
        }
        if let Some(l) = query.locks.first() {
            let clause = l.strength.clause();
            for (wrong, code, message) in [
                (hold, "0A000", format!("DECLARE CURSOR WITH HOLD ... {clause} is not supported")),
                (scroll, "0A000", format!("DECLARE SCROLL CURSOR ... {clause} is not supported")),
                (insensitive, "42P11", format!("DECLARE INSENSITIVE CURSOR ... {clause} is not valid")),
            ] {
                if wrong {
                    let e = sql_err(code, message);
                    return Err(e.with_detail(match (hold, scroll) {
                        (true, _) => "Holdable cursors must be READ ONLY.",
                        (_, true) => "Scrollable cursors must be READ ONLY.",
                        _ => "Insensitive cursors must be READ ONLY.",
                    }));
                }
            }
        }
        if !hold {
            with_keys(&mut query);
        }
        let scroll = if scroll || no_scroll { Some(scroll) } else { None };
        let source = self.sql[start..self.toks[self.i - 1].end].to_string();
        Ok(Statement::Declare(Box::new(Declare { name, binary, scroll, hold, query: Statement::Select(query), source })))
    }

    /// `FETCH` i `MOVE`: `[kierunek] [FROM | IN] nazwa`.
    pub(super) fn fetch_cursor(&mut self, moving: bool) -> Result<Statement> {
        self.advance();
        // samo słowo może być też nazwą kursora: `FETCH next`
        let last = matches!(self.peek_at(1), Tok::Eof | Tok::Op(";"));
        let (dir, count) = if last { (Direction::Forward, 1) } else { self.direction()? };
        if !self.eat_kw("from") {
            self.eat_kw("in");
        }
        Ok(Statement::Fetch(Fetch { cursor: self.name()?.text, dir, count, moving }))
    }

    fn direction(&mut self) -> Result<(Direction, i64)> {
        const ALL: i64 = i64::MAX;
        let simple = [
            ("next", Direction::Forward, 1),
            ("prior", Direction::Backward, 1),
            ("first", Direction::Absolute, 1),
            ("last", Direction::Absolute, -1),
            ("all", Direction::Forward, ALL),
        ];
        if let Some((_, dir, n)) = simple.into_iter().find(|(w, ..)| self.eat_kw(w)) {
            return Ok((dir, n));
        }
        for (word, dir) in [("absolute", Direction::Absolute), ("relative", Direction::Relative)] {
            if self.eat_kw(word) {
                return Ok((dir, self.signed_count()?));
            }
        }
        for (word, dir) in [("forward", Direction::Forward), ("backward", Direction::Backward)] {
            if self.eat_kw(word) {
                let n = match self.peek() {
                    Tok::Word(w) if w == "all" => {
                        self.advance();
                        ALL
                    },
                    Tok::Number(_) | Tok::Op("-" | "+") => self.signed_count()?,
                    _ => 1,
                };
                return Ok((dir, n));
            }
        }
        match self.peek() {
            Tok::Number(_) | Tok::Op("-" | "+") => Ok((Direction::Forward, self.signed_count()?)),
            _ => Ok((Direction::Forward, 1)),
        }
    }

    /// Liczba wierszy: w PostgreSQL to `integer`.
    fn signed_count(&mut self) -> Result<i64> {
        let pos = self.pos();
        let n = self.signed_integer()?;
        if i32::try_from(n).is_err() {
            return Err(sql_err_at("42601", "syntax error: the row count must fit in an integer", pos));
        }
        Ok(n)
    }

    pub(super) fn close(&mut self) -> Result<Statement> {
        self.advance();
        Ok(Statement::CloseCursor(if self.eat_kw("all") { None } else { Some(self.name()?.text) }))
    }

    /// Warunek `UPDATE` i `DELETE`: zwykły albo `CURRENT OF kursor`.
    pub(super) fn change_filter(&mut self) -> Result<Option<Expr>> {
        if self.is_kw("where") && self.is_kw_at(1, "current") && self.is_kw_at(2, "of") {
            self.i += 3;
            return Ok(Some(Expr::CurrentOf(self.name()?)));
        }
        self.where_clause()
    }
}
