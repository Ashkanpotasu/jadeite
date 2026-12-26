//! Parser PL/pgSQL (0.9.0, 21d): treść funkcji → [`Code`].
//!
//! Działa jak w PostgreSQL: sam rozumie tylko instrukcje sterujące, a wyrażenie to po prostu tekst do najbliższego `;`, `THEN`
//! albo `LOOP`, który trafia do parsera SQL jako `SELECT wyrażenie`. Składnia, której jeszcze nie ma, daje `0A000` już przy
//! `CREATE FUNCTION`, więc migracja zatrzyma się od razu, a nie przy pierwszym wywołaniu funkcji.

use super::super::ast::{ObjectName, ReturnType};
use super::super::plpgsql::conditions;
use super::super::plpgsql::{
    Block, CallStmt, Code, Condition, CursorDecl, Dir, ExecuteStmt, FetchCursor, Handler, Kind, Level, Line, Loop, LoopKind, MoveCursor, NextRow,
    OpenCursor, Place, Raise, RaiseLevel, RaiseOption, Scope, Snippet, StackedItem, Stmt, Target, Var, lookup,
};
use super::super::routine::{Conflict, Header, check_depth, check_query};
use super::*;

/// Ile bloków, pętli i `IF`-ów może być jeden w drugim. Chroni stos przy parsowaniu i usuwaniu drzewa.
const MAX_BLOCKS: usize = 50;

/// Od tych słów zaczyna się zapytanie w `FOR ... IN`.
const QUERY_START: [&str; 4] = ["select", "with", "values", "table"];

/// Słowa zastrzeżone samego PL/pgSQL: nie mogą być etykietą.
const LANGUAGE_WORDS: &[&str] = &[
    "all", "begin", "by", "case", "declare", "else", "end", "execute", "for", "foreach", "from", "if", "in", "into", "loop", "not", "null",
    "or", "strict", "then", "to", "using", "when", "while",
];

/// Blok albo pętla, w której właśnie jesteśmy.
struct Enclosing {
    id: usize,
    label: Option<String>,
    is_loop: bool,
}

struct Pl<'a> {
    p: Parser<'a>,
    vars: Vec<Var>,
    levels: Vec<Level>,
    /// Bieżący poziom nazw.
    level: usize,
    enclosing: Vec<Enclosing>,
    ids: usize,
    snippets: usize,
    args: usize,
    void: bool,
    return_type: ReturnType,
    set: bool,
    /// Wynik jest w parametrach `OUT` albo kolumnach `TABLE`.
    outputs: Vec<usize>,
    conflict: Conflict,
    has_writes: bool,
    calls: Vec<String>,
    tables: Vec<String>,
    /// Pozycje bajtowe znaków `\n` w treści (dla szybkiego liczenia numerów linii).
    newlines: Vec<usize>,
}

pub fn parse(body: &str, head: &Header) -> Result<Code> {
    let return_type = head.returns;
    let void = matches!(return_type, ReturnType::Void | ReturnType::Procedure);
    let mut vars = Vec::new();
    let mut names = Vec::new();
    let mut add = |name: &str, kind| {
        if !name.is_empty() {
            names.push((name.to_string(), vars.len()));
        }
        vars.push(Var { name: name.to_string(), kind, constant: false, not_null: false });
    };
    head.params.iter().for_each(|p| add(&p.name, Kind::Is(p.ty)));
    add("found", Kind::Is(DataType::Boolean));
    if return_type == ReturnType::Trigger {
        // stała kolejność zgodna z `plpgsql::call_trigger`
        add("new", Kind::Record);
        add("old", Kind::Record);
        add("tg_name", Kind::Is(DataType::Text));
        add("tg_when", Kind::Is(DataType::Text));
        add("tg_level", Kind::Is(DataType::Text));
        add("tg_op", Kind::Is(DataType::Text));
        add("tg_relid", Kind::Is(DataType::Oid));
        add("tg_relname", Kind::Is(DataType::Text));
        add("tg_table_name", Kind::Is(DataType::Text));
        add("tg_table_schema", Kind::Is(DataType::Text));
        add("tg_nargs", Kind::Is(DataType::Integer));
        add("tg_argv", Kind::Is(DataType::Text.array_of()));
    }
    let newlines: Vec<usize> = body.bytes().enumerate().filter_map(|(i, b)| (b == b'\n').then_some(i)).collect();
    let wrap_compile_err = |mut e: Error| {
        let ctx = match &mut e {
            Error::Sql(s) => {
                let pos = s.position.take();
                match pos {
                    Some(pos) => format!("compilation of PL/pgSQL function \"{}\" near line {}", head.name, newlines.partition_point(|&nl| nl < pos) as u32 + 1),
                    None => format!("compilation of PL/pgSQL function \"{}\"", head.name),
                }
            }
            _ => return e,
        };
        e.add_context(ctx)
    };
    let relid = body.to_ascii_lowercase().contains("tg_relid");
    let parser = Parser::new(body).map_err(wrap_compile_err)?;
    let levels = vec![Level { parent: None, label: Some(head.name.clone()), names }];
    let mut pl = Pl {
        p: parser,
        vars,
        levels,
        level: 0,
        enclosing: Vec::new(),
        ids: 0,
        snippets: 0,
        args: head.params.len(),
        void,
        return_type,
        set: head.set,
        outputs: (0..head.params.len()).filter(|&i| head.params[i].mode.is_output()).collect(),
        conflict: Conflict::Error,
        has_writes: false,
        calls: Vec::new(),
        tables: Vec::new(),
        newlines,
    };
    let parsed = (|| -> Result<Block> {
        pl.options()?;
        let label = pl.label()?;
        let body = pl.block(label)?;
        pl.p.eat_op(";");
        if pl.p.peek() != &Tok::Eof {
            return Err(pl.p.unexpected());
        }
        Ok(body)
    })();
    let body = parsed.map_err(|mut e| {
        let ctx = match &mut e {
            Error::Sql(s) => {
                let pos = s.position.take();
                match pos {
                    Some(pos) => format!("compilation of PL/pgSQL function \"{}\" near line {}", head.name, pl.line_at(pos)),
                    None => format!("compilation of PL/pgSQL function \"{}\"", head.name),
                }
            }
            _ => return e,
        };
        e.add_context(ctx)
    })?;
    let inputs = (0..head.params.len()).filter(|&i| head.params[i].mode.is_input()).collect();
    let mut code = Code::new(pl.vars, pl.levels, pl.conflict, pl.snippets, pl.args, void, pl.has_writes, pl.calls, pl.tables, body);
    (code.inputs, code.outputs) = (inputs, pl.outputs);
    code.relid = relid;
    Ok(code)
}

fn syntax(message: impl Into<String>, pos: usize) -> Error {
    sql_err_at("42601", message, pos)
}

impl Pl<'_> {
    fn line_at(&self, pos: usize) -> u32 {
        self.newlines.partition_point(|&nl| nl < pos) as u32 + 1
    }

    /// `#variable_conflict use_column` na początku treści.
    fn options(&mut self) -> Result<()> {
        while self.p.eat_op("#") {
            let pos = self.p.pos();
            let name = self.p.name()?;
            let value = self.p.name()?;
            self.conflict = match (name.text.as_str(), value.text.as_str()) {
                ("variable_conflict", "error") => Conflict::Error,
                ("variable_conflict", "use_variable") => Conflict::Variable,
                ("variable_conflict", "use_column") => Conflict::Column,
                // to tylko wskazówki dla programisty: druk planu i dodatkowe kontrole
                ("print_strict_params", "on" | "off") => self.conflict,
                _ => return Err(syntax(format!("unrecognized option \"#{}\"", name.text), pos)),
            };
        }
        Ok(())
    }

    // ------------------------------------------------------------ nazwy

    fn scope(&self) -> Scope {
        Scope { level: self.level, names: self.levels[self.level].names.len() }
    }

    fn find(&self, table: Option<&str>, name: &str) -> Option<Place> {
        lookup(&self.levels, &self.vars, self.scope(), table, name)
    }

    fn enter(&mut self, label: Option<String>) -> usize {
        self.levels.push(Level { parent: Some(self.scope()), label, names: Vec::new() });
        std::mem::replace(&mut self.level, self.levels.len() - 1)
    }

    fn add(&mut self, name: &str, kind: Kind) -> usize {
        self.vars.push(Var { name: name.to_string(), kind, constant: false, not_null: false });
        self.levels[self.level].names.push((name.to_string(), self.vars.len() - 1));
        self.vars.len() - 1
    }

    /// Dopisuje blok albo pętlę do tych, w których jesteśmy.
    fn start(&mut self, label: Option<String>, is_loop: bool) -> Result<usize> {
        if self.enclosing.len() >= MAX_BLOCKS {
            return Err(sql_err_at("54001", format!("PL/pgSQL statements are nested too deeply (limit {MAX_BLOCKS})"), self.p.pos()));
        }
        self.ids += 1;
        self.enclosing.push(Enclosing { id: self.ids, label, is_loop });
        Ok(self.ids)
    }

    /// `<<etykieta>>`
    fn label(&mut self) -> Result<Option<String>> {
        if !self.p.eat_op("<<") {
            return Ok(None);
        }
        let name = self.label_name()?;
        self.p.expect_op(">>")?;
        Ok(Some(name.text))
    }

    /// Etykietą może być też słowo zastrzeżone w SQL (`<<outer>>`), byle nie w PL/pgSQL.
    fn label_name(&mut self) -> Result<Name> {
        let pos = self.p.pos();
        match self.p.peek().clone() {
            Tok::Word(text) if !LANGUAGE_WORDS.contains(&text.as_str()) => {
                self.p.advance();
                Ok(Name { text, pos })
            }
            _ => self.p.name(),
        }
    }

    /// Nazwa po `END` i `END LOOP`: musi być etykietą tego samego bloku.
    fn end_label(&mut self) -> Result<()> {
        let label = self.enclosing.pop().and_then(|e| e.label);
        if self.p.is_op(";") || self.p.peek() == &Tok::Eof {
            return Ok(());
        }
        let name = self.label_name()?;
        match label {
            Some(l) if l == name.text => Ok(()),
            Some(l) => Err(syntax(format!("end label \"{}\" differs from block's label \"{l}\"", name.text), name.pos)),
            None => Err(syntax(format!("end label \"{}\" specified for unlabeled block", name.text), name.pos)),
        }
    }

    /// Zmienna, pole rekordu (`r.pole`) albo zmienna z etykietą (`blok.zmienna`), do której wolno przypisać.
    fn place(&mut self) -> Result<Place> {
        let pos = self.p.pos();
        let place = self.any_place()?;
        let var = &self.vars[place.var];
        if var.constant {
            return Err(sql_err_at("22005", format!("variable \"{}\" is declared CONSTANT", var.name), pos));
        }
        Ok(place)
    }

    fn any_place(&mut self) -> Result<Place> {
        let pos = self.p.pos();
        if let Tok::Param(n) = *self.p.peek() {
            self.p.advance();
            return if n <= self.args { Ok(Place { var: n - 1, field: None }) } else { Err(sql_err_at("42P02", format!("there is no parameter ${n}"), pos)) };
        }
        let first = self.p.name()?;
        let (found, shown) = if self.p.eat_op(".") {
            let name = self.p.name()?;
            (self.find(Some(&first.text), &name.text), format!("{}.{}", first.text, name.text))
        } else {
            (self.find(None, &first.text), first.text)
        };
        found.ok_or_else(|| syntax(format!("\"{shown}\" is not a known variable"), pos))
    }

    /// Zmienne po `INTO` i w pętli po zapytaniu.
    fn target(&mut self) -> Result<Target> {
        let pos = self.p.pos();
        let mut list = vec![self.place()?];
        while self.p.eat_op(",") {
            list.push(self.place()?);
        }
        self.row_or_list(list, pos)
    }

    fn row_or_list(&self, list: Vec<Place>, pos: usize) -> Result<Target> {
        let is_row = |p: &Place| p.field.is_none() && self.vars[p.var].kind.is_record();
        match list.as_slice() {
            [p] if is_row(p) => Ok(Target::Record(p.var)),
            list if list.iter().any(is_row) => Err(syntax("record variable cannot be part of multiple-item INTO list", pos)),
            _ => Ok(Target::List(list)),
        }
    }

    // ------------------------------------------------------------ wyrażenia i zapytania

    /// Przechodzi do najbliższego z `stops` poza nawiasami i zwraca pominięty tekst.
    fn text_until(&mut self, stops: &[&str]) -> Result<&str> {
        let (first, start) = (self.p.i, self.p.pos());
        let (mut depth, mut cases) = (0usize, 0usize);
        loop {
            match self.p.peek() {
                t if depth == 0 && cases == 0 && stops.iter().any(|s| matches!(t, Tok::Op(o) if o == s) || matches!(t, Tok::Word(w) if w == s)) => break,
                Tok::Eof => return Err(self.p.unexpected()),
                Tok::Op(";") => return Err(syntax(format!("missing \"{}\" at end of SQL expression", stops[0].to_uppercase()), self.p.pos())),
                Tok::Op("(" | "[") => depth += 1,
                Tok::Op(")" | "]") if depth == 0 => return Err(syntax("mismatched parentheses", self.p.pos())),
                Tok::Op(")" | "]") => depth -= 1,
                Tok::Word(w) if w == "case" => cases += 1,
                Tok::Word(w) if w == "end" => cases = cases.saturating_sub(1),
                _ => {}
            }
            self.p.advance();
        }
        if self.p.i == first {
            return Err(syntax("missing expression", start));
        }
        Ok(&self.p.sql[start..self.p.toks[self.p.i - 1].end])
    }

    #[inline(never)]
    fn expr(&mut self, stops: &[&str]) -> Result<Snippet> {
        let text = format!("SELECT {}", self.text_until(stops)?);
        self.snippet(&text)
    }

    fn query(&mut self, stops: &[&str]) -> Result<Snippet> {
        let text = self.text_until(stops)?.to_string();
        self.snippet(&text)
    }

    #[inline(never)]
    fn snippet(&mut self, sql: &str) -> Result<Snippet> {
        let parsed = super::parse_within(sql, self.enclosing.len())?;
        let modifying = match &parsed.stmt {
            Statement::Select(s) => s.with.iter().any(|c| c.dml.is_some()),
            Statement::Insert(_) | Statement::Update(_) | Statement::Delete { .. } | Statement::Merge(_) | Statement::With { .. } => true,
            _ => return Err(sql_err("0A000", "this statement is not supported in a function")),
        };
        if modifying || parsed.sequences {
            self.has_writes = true;
        }
        super::collect_calls(&parsed.stmt, &mut self.calls, &mut self.tables);
        check_query(&parsed, self.args)?;
        self.snippets += 1;
        Ok(Snippet::new(self.snippets - 1, parsed, self.scope()))
    }

    // ------------------------------------------------------------ deklaracje

    fn block(&mut self, label: Option<String>) -> Result<Block> {
        let id = self.start(label.clone(), false)?;
        let outer = self.enter(label);
        let declared = self.declarations()?;
        self.p.expect_kw("begin")?;
        let body = self.body(&["end", "exception"])?;
        let mut handlers = Vec::new();
        if self.p.eat_kw("exception") {
            while self.p.eat_kw("when") {
                let mut conds = Vec::new();
                loop {
                    let cond = if self.p.eat_kw("others") {
                        Condition::Others
                    } else if self.p.eat_kw("sqlstate") {
                        let Tok::String(code) = self.p.peek().clone() else { return Err(self.p.unexpected()) };
                        if !conditions::is_code(&code) {
                            return Err(syntax("invalid SQLSTATE code", self.p.pos()));
                        }
                        self.p.advance();
                        Condition::Code(conditions::intern(&code))
                    } else {
                        let name = self.p.name()?;
                        let code = conditions::code_of(&name.text)
                            .ok_or_else(|| sql_err_at("42704", format!("unrecognized exception condition \"{}\"", name.text), name.pos))?;
                        Condition::Code(code)
                    };
                    conds.push(cond);
                    if !self.p.eat_kw("or") {
                        break;
                    }
                }
                self.p.expect_kw("then")?;
                let exc_outer = self.enter(None);
                let sqlstate_var = self.add("sqlstate", Kind::Is(DataType::Text));
                self.vars[sqlstate_var].constant = true;
                let sqlerrm_var = self.add("sqlerrm", Kind::Is(DataType::Text));
                self.vars[sqlerrm_var].constant = true;
                let hbody = self.body(&["when", "end"])?;
                self.level = exc_outer;
                handlers.push(Handler { conditions: conds, body: hbody, sqlstate_var, sqlerrm_var });
            }
            if handlers.is_empty() {
                return Err(self.p.unexpected());
            }
        }
        self.p.expect_kw("end")?;
        self.end_label()?;
        self.level = outer;
        Ok(Block { id, declared, body, handlers })
    }

    #[inline(never)]
    fn declarations(&mut self) -> Result<Vec<(usize, Option<Snippet>, u32)>> {
        let mut declared = Vec::new();
        while self.p.eat_kw("declare") {
            while !self.p.is_kw("begin") && !self.p.is_kw("declare") {
                declared.extend(self.declaration()?);
            }
        }
        Ok(declared)
    }

    #[inline(never)]
    fn declaration(&mut self) -> Result<Option<(usize, Option<Snippet>, u32)>> {
        let name = self.p.name()?;
        let line = self.line_at(name.pos);
        if self.levels[self.level].names.iter().any(|n| n.0 == name.text) {
            return Err(syntax(format!("duplicate declaration at or near \"{}\"", name.text), name.pos));
        }
        if self.p.eat_kws(&["alias", "for"]) {
            let place = if let Tok::Param(_) = self.p.peek() {
                self.place()?
            } else {
                let old = self.p.name()?;
                self.find(None, &old.text).ok_or_else(|| syntax(format!("variable \"{}\" does not exist", old.text), old.pos))?
            };
            self.levels[self.level].names.push((name.text, place.var));
            self.p.expect_op(";")?;
            return Ok(None);
        }
        let scroll = if self.p.eat_kw("scroll") {
            Some(true)
        } else if self.p.eat_kws(&["no", "scroll"]) {
            Some(false)
        } else {
            None
        };
        if self.p.eat_kw("cursor") {
            let outer = self.enter(None);
            let mut param_vars = Vec::new();
            if self.p.eat_op("(")
                && !self.p.eat_op(")")
            {
                loop {
                    let pname = self.p.name()?;
                    let ppos = self.p.pos();
                    let pkind = self.kind()?;
                    if !matches!(pkind, Kind::Is(_) | Kind::Type(_)) {
                        return Err(sql_err_at("0A000", "composite or cursor cursor parameters are not supported yet", ppos));
                    }
                    param_vars.push(self.add(&pname.text, pkind));
                    if !self.p.eat_op(",") {
                        break;
                    }
                }
                self.p.expect_op(")")?;
            }
            if !self.p.eat_kw("for") {
                self.p.expect_kw("is")?;
            }
            let (query, text) = self.cursor_query()?;
            self.level = outer;
            self.p.expect_op(";")?;
            let var = self.add(&name.text, Kind::Cursor(Box::new(CursorDecl { scroll, param_vars, query, text })));
            return Ok(Some((var, None, line)));
        }
        if scroll.is_some() {
            return Err(self.p.unexpected());
        }
        let constant = self.p.eat_kw("constant");
        let kind = self.kind()?;
        if self.p.is_kw("collate") {
            return Err(self.p.unsupported("COLLATE in a variable declaration"));
        }
        let not_null = self.p.eat_kws(&["not", "null"]);
        let default = if self.p.eat_kw("default") || self.assignment() {
            Some(self.expr(&[";"])?)
        } else {
            None
        };
        if not_null && default.is_none() {
            return Err(syntax(format!("variable \"{}\" must have a default value, since it's declared NOT NULL", name.text), name.pos));
        }
        self.p.expect_op(";")?;
        // nazwa jest widoczna dopiero za swoją deklaracją, więc `x int := x` czyta zmienną z bloku wyżej
        let var = self.add(&name.text, kind);
        (self.vars[var].constant, self.vars[var].not_null) = (constant, not_null);
        Ok(Some((var, default, line)))
    }

    /// `:=` albo `=`
    fn assignment(&mut self) -> bool {
        self.is_assignment(0) && {
            self.p.advance();
            true
        }
    }

    fn is_assignment(&self, n: usize) -> bool {
        let t = &self.p.toks[(self.p.i + n).min(self.p.toks.len() - 1)];
        matches!(t.tok, Tok::Op("=")) || (matches!(t.tok, Tok::Op("=>")) && &self.p.sql[t.pos..t.end] == ":=")
    }

    /// Typ zmiennej, także `tabela.kolumna%TYPE`, `zmienna%TYPE`, `tabela%ROWTYPE` i `RECORD`.
    fn kind(&mut self) -> Result<Kind> {
        if self.p.eat_kw("record") {
            return Ok(Kind::Record);
        }
        let is_name = |t: &Tok| matches!(t, Tok::Word(_) | Tok::Quoted(_));
        let mut end = 1;
        while is_name(self.p.peek_at(end - 1)) && matches!(self.p.peek_at(end), Tok::Op(".")) {
            end += 2;
        }
        let by_example = is_name(self.p.peek_at(end - 1)) && matches!(self.p.peek_at(end), Tok::Op("%"));
        if !by_example {
            return self.p.type_name().map(Kind::Type);
        }
        let mut names = vec![self.p.name()?];
        while self.p.eat_op(".") {
            names.push(self.p.name()?);
        }
        let pos = names[0].pos;
        self.p.expect_op("%")?;
        let kind = if self.p.eat_kw("rowtype") {
            match names.as_slice() {
                [table] => Kind::Row(ObjectName::unqualified(table.clone()), false),
                [schema, table] => Kind::Row(ObjectName::qualified(schema.clone(), table.clone()), false),
                _ => return Err(self.p.unexpected()),
            }
        } else {
            self.p.expect_kw("type")?;
            match names.as_slice() {
                [name] => match self.find(None, &name.text) {
                    Some(v) => match &self.vars[v.var].kind {
                        Kind::Is(t) => Kind::Is(*t),
                        Kind::Type(t) => Kind::Type(t.clone()),
                        Kind::Cursor(_) => Kind::Is(DataType::RefCursor),
                        Kind::Column(t, c) => Kind::Column(t.clone(), c.clone()),
                        _ => return Err(syntax(format!("variable \"{}\" does not exist", name.text), pos)),
                    },
                    None => return Err(syntax(format!("variable \"{}\" does not exist", name.text), pos)),
                },
                [table, column] => Kind::Column(ObjectName::unqualified(table.clone()), column.clone()),
                [schema, table, column] => Kind::Column(ObjectName::qualified(schema.clone(), table.clone()), column.clone()),
                _ => return Err(self.p.unexpected()),
            }
        };
        if self.p.is_op("[") {
            return Err(self.p.unsupported("an array of %TYPE"));
        }
        Ok(kind)
    }

    // ------------------------------------------------------------ instrukcje

    /// Instrukcje aż do jednego z tych słów.
    fn body(&mut self, ends: &[&str]) -> Result<Vec<Line>> {
        check_depth()?;
        let mut out = Vec::new();
        while !ends.iter().any(|w| self.p.is_kw(w)) {
            let line = self.line_at(self.p.pos());
            let stmt = self.statement()?;
            out.push(Line { line, stmt });
            self.p.expect_op(";")?;
        }
        Ok(out)
    }

    fn statement(&mut self) -> Result<Stmt> {
        let label = self.label()?;
        let starts_block = ["declare", "begin", "loop", "while", "for", "foreach"].iter().any(|w| self.p.is_kw(w));
        if label.is_some() && !starts_block {
            return Err(self.p.unexpected());
        }
        match self.p.peek() {
            Tok::Word(_) if starts_block => {}
            Tok::Word(w) if (w == "if" || w == "case") && !self.is_place() => {}
            _ => return self.simple(),
        }
        if self.p.is_kw("if") {
            self.branches()
        } else if self.p.is_kw("case") {
            self.case()
        } else if self.p.is_kw("declare") || self.p.is_kw("begin") {
            self.block(label).map(Stmt::Block)
        } else {
            self.looped(label)
        }
    }

    /// Czy instrukcja zaczyna się od nazwy zmiennej: `x :=`, `r.pole :=`, `a[1] :=`?
    fn is_place(&self) -> bool {
        match self.p.peek() {
            Tok::Param(_) => true,
            Tok::Word(_) | Tok::Quoted(_) => self.is_assignment(1) || matches!(self.p.peek_at(1), Tok::Op("." | "[")),
            _ => false,
        }
    }

    /// Instrukcja, która nie zawiera innych. Osobno, żeby nie powiększała ramki stosu przy zagnieżdżeniu.
    #[inline(never)]
    fn simple(&mut self) -> Result<Stmt> {
        if self.is_place() {
            return self.assign();
        }
        let word = match self.p.peek() {
            Tok::Word(w) => w.clone(),
            Tok::Op("(") => return self.select(),
            _ => return Err(self.p.unexpected()),
        };
        if DATA_CHANGES.contains(&word.as_str()) {
            return self.dml();
        }
        if word == "with" && self.with_is_dml() {
            return self.dml();
        }
        match word.as_str() {
            "exit" | "continue" => self.jump(word == "continue"),
            "return" => self.returns(),
            "raise" => self.raise(),
            "assert" => {
                self.p.advance();
                let condition = self.expr(&[";", ","])?;
                let message = if self.p.eat_op(",") { Some(self.expr(&[";"])?) } else { None };
                Ok(Stmt::Assert(condition, message))
            }
            "perform" => {
                self.p.advance();
                self.expr(&[";"]).map(Stmt::Perform)
            }
            "null" => {
                self.p.advance();
                Ok(Stmt::Null)
            }
            "get" => self.diagnostics(),
            "execute" => self.execute_stmt(),
            "open" => self.open_stmt(),
            "fetch" => self.fetch_stmt(),
            "move" => self.move_stmt(),
            "close" => self.close_stmt(),
            "call" => self.call_stmt(),
            "do" => self.do_stmt(),
            "commit" | "rollback" => {
                let is_commit = word == "commit";
                self.p.advance();
                if !self.p.eat_kw("work") {
                    self.p.eat_kw("transaction");
                }
                if self.p.eat_kw("and") {
                    self.p.eat_kw("no");
                    self.p.expect_kw("chain")?;
                }
                self.has_writes = true;
                Ok(if is_commit { Stmt::Commit } else { Stmt::Rollback })
            }
            w if QUERY_START.contains(&w) => self.select(),
            "create" | "alter" | "drop" | "truncate" | "refresh" | "reindex" | "comment" | "listen" | "unlisten" | "notify" | "lock" | "analyze" => {
                // zmiana schematu: zmiennych nie widzi (jak w PostgreSQL), składnię sprawdzamy od razu
                let text = self.text_until(&[";"])?.to_string();
                super::parse(&text)?;
                self.has_writes = true;
                Ok(Stmt::Command(text))
            }
            "set" | "reset" | "copy" | "grant" | "revoke" | "prepare" | "deallocate" | "discard" => {
                Err(self.p.unsupported(&format!("{} in a function", word.to_uppercase())))
            }
            _ => Err(self.p.unexpected()),
        }
    }

    #[inline(never)]
    fn assign(&mut self) -> Result<Stmt> {
        let pos = self.p.pos();
        let place = self.place()?;
        let mut sub_seq = false;
        let mut sub_reusable = true;
        let mut place = place;
        if place.field.is_none() && self.vars[place.var].kind.may_be_record() && self.p.eat_op(".") {
            place.field = Some(self.p.name()?.text); // `blok.rekord.pole`
        }
        let mut path = Vec::new();
        loop {
            if self.p.eat_op(".") {
                path.push(Subscript::Field(self.p.name()?));
                continue;
            }
            if !self.p.is_op("[") {
                break;
            }
            let sub_start = self.p.pos();
            match self.p.subscripts((Expr::Null, 0), pos)?.0 {
                Expr::Subscript { subs, .. } => {
                    let sub_text = &self.p.sql[sub_start..self.p.toks[self.p.i - 1].end];
                    let probe = format!("SELECT NULL{sub_text}");
                    if let Ok(sub_parsed) = super::parse_within(&probe, self.enclosing.len()) {
                        if sub_parsed.sequences {
                            sub_seq = true;
                            self.has_writes = true;
                        }
                        super::collect_calls(&sub_parsed.stmt, &mut self.calls, &mut self.tables);
                        if !sub_parsed.reusable {
                            sub_reusable = false;
                        }
                    } else {
                        sub_reusable = false;
                    }
                    path.extend(subs);
                }
                _ => unreachable!("subscripts() returns a subscript"),
            }
        }
        if !self.assignment() {
            return Err(self.p.unexpected());
        }
        let mut value = self.expr(&[";"])?;
        if !path.is_empty() {
            if sub_seq {
                value.parsed.sequences = true;
            }
            if !sub_reusable {
                value.parsed.reusable = false;
            }
            value.element = Some(Box::new((place.clone(), path)));
        } else if place.field.is_none() && self.vars[place.var].kind.is_record() {
            return match value.expression() {
                Some(Expr::Null) => Ok(Stmt::CopyRecord(place.var, None)),
                Some(Expr::Column { schema: None, table: None, name })
                    if let Some(from) = self.find(None, &name.text).filter(|p| self.vars[p.var].kind.is_record()) =>
                {
                    Ok(Stmt::CopyRecord(place.var, Some(from.var)))
                }
                // coś, co wierszem nie jest, PostgreSQL zgłasza dopiero przy wykonaniu
                _ => Ok(Stmt::Assign(place, value)),
            };
        }
        Ok(Stmt::Assign(place, value))
    }

    fn branches(&mut self) -> Result<Stmt> {
        self.start(None, false)?;
        let mut line = self.line_at(self.p.pos());
        self.p.advance();
        let mut list = Vec::new();
        let mut otherwise = Vec::new();
        loop {
            let when = self.expr(&["then"])?;
            self.p.expect_kw("then")?;
            list.push((line, when, self.body(&["elsif", "elseif", "else", "end"])?));
            if self.p.is_kw("elsif") || self.p.is_kw("elseif") {
                line = self.line_at(self.p.pos());
                self.p.advance();
                continue;
            }
            if self.p.eat_kw("else") {
                otherwise = self.body(&["end"])?;
            }
            self.p.expect_kw("end")?;
            self.p.expect_kw("if")?;
            self.enclosing.pop();
            return Ok(Stmt::If(list, otherwise));
        }
    }

    fn case(&mut self) -> Result<Stmt> {
        self.start(None, false)?;
        self.p.advance();
        let outer = self.enter(None);
        let operand = if self.p.is_kw("when") {
            None
        } else {
            let s = self.expr(&["when"])?;
            let name = format!("__Case__Variable_{}__", self.vars.len());
            Some((self.add(&name, Kind::Computed), name, s))
        };
        let mut whens = Vec::new();
        while self.p.is_kw("when") {
            let line = self.line_at(self.p.pos());
            self.p.advance();
            let when = match &operand {
                Some((_, name, _)) => {
                    let sql = format!("SELECT \"{name}\" IN ({})", self.text_until(&["then"])?);
                    self.snippet(&sql)?
                }
                None => self.expr(&["then"])?,
            };
            self.p.expect_kw("then")?;
            whens.push((line, when, self.body(&["when", "else", "end"])?));
        }
        if whens.is_empty() {
            return Err(self.p.unexpected());
        }
        let otherwise = if self.p.eat_kw("else") { Some(self.body(&["end"])?) } else { None };
        self.p.expect_kw("end")?;
        self.p.expect_kw("case")?;
        self.level = outer;
        self.enclosing.pop();
        Ok(Stmt::Case { operand: operand.map(|(var, _, s)| (var, s)), whens, otherwise })
    }

    fn looped(&mut self, label: Option<String>) -> Result<Stmt> {
        let outer = self.level;
        let (id, kind) = self.loop_head(label)?;
        let body = self.body(&["end"])?;
        self.p.expect_kw("end")?;
        self.p.expect_kw("loop")?;
        self.end_label()?;
        self.level = outer;
        Ok(Stmt::Loop(Box::new(Loop { id, kind, body })))
    }

    /// Wszystko do słowa `LOOP` włącznie.
    #[inline(never)]
    fn loop_head(&mut self, label: Option<String>) -> Result<(usize, LoopKind)> {
        let id = self.start(label.clone(), true)?;
        if self.p.eat_kw("loop") {
            return Ok((id, LoopKind::Forever));
        }
        let kind = if self.p.eat_kw("while") {
            LoopKind::While(self.expr(&["loop"])?)
        } else if self.p.eat_kw("for") {
            self.for_loop(label)?
        } else {
            self.p.expect_kw("foreach")?;
            let target = self.place()?;
            let slice = if self.p.eat_kw("slice") {
                let pos = self.p.pos();
                let n = self.p.signed_integer()?;
                usize::try_from(n).map_err(|_| sql_err_at("2202E", format!("slice dimension ({n}) is out of the valid range 0..6"), pos))?
            } else {
                0
            };
            self.p.expect_kw("in")?;
            self.p.expect_kw("array")?;
            LoopKind::Array { target, slice, array: self.expr(&["loop"])? }
        };
        self.p.expect_kw("loop")?;
        Ok((id, kind))
    }

    #[inline(never)]
    fn for_loop(&mut self, label: Option<String>) -> Result<LoopKind> {
        let (start, pos) = (self.p.i, self.p.pos());
        // najpierw samo przejście do IN: w pętli po liczbach zmiennej jeszcze nie ma
        let name = self.p.name()?;
        while !self.p.is_kw("in") {
            if !matches!(self.p.peek(), Tok::Op("." | ",") | Tok::Word(_) | Tok::Quoted(_)) {
                return Err(self.p.unexpected());
            }
            self.p.advance();
        }
        let single = self.p.i == start + 1;
        self.p.advance();
        if self.p.eat_kw("execute") {
            let query = self.expr(&["loop", "using"])?;
            let using = if self.p.eat_kw("using") { self.using_list(&["loop"])? } else { Vec::new() };
            self.has_writes = true;
            let end_query = self.p.i;
            self.p.i = start;
            let target = match self.find(None, &name.text) {
                None if single => {
                    return Err(sql_err_at("42804", "loop variable of loop over rows must be a record variable or list of scalar variables", pos));
                }
                _ => self.target()?,
            };
            self.p.i = end_query;
            self.enter(label);
            return Ok(LoopKind::Execute { target, query, using });
        }
        let reverse = self.p.eat_kw("reverse");
        if self.is_range() {
            if !single {
                return Err(syntax("integer FOR loop must have only one target variable", pos));
            }
            let from = self.expr(&[".."])?;
            self.p.expect_op("..")?;
            let to = self.expr(&["loop", "by"])?;
            let by = if self.p.eat_kw("by") { Some(self.expr(&["loop"])?) } else { None };
            self.enter(label);
            let var = self.add(&name.text, Kind::Is(DataType::Integer));
            return Ok(LoopKind::Numbers { var, from, to, by, reverse });
        }
        if reverse {
            return Err(syntax("cannot specify REVERSE in query FOR loop", pos));
        }
        if !DATA_CHANGES.iter().any(|w| self.p.is_kw(w)) && !QUERY_START.iter().any(|w| self.p.is_kw(w)) && !self.p.is_op("(") {
            let cpos = self.p.pos();
            let cname = self.p.name()?;
            let cplace = self.find(None, &cname.text).ok_or_else(|| syntax(format!("cursor \"{}\" does not exist", cname.text), cpos))?;
            let expected = match &self.vars[cplace.var].kind {
                Kind::Cursor(decl) => decl.param_vars.len(),
                _ => return Err(sql_err_at("42804", format!("\"{}\" is not a bound cursor", cname.text), cpos)),
            };
            let args = self.cursor_args(expected, cpos)?;
            if !single {
                return Err(syntax("cursor FOR loop must have only one target variable", pos));
            }
            // jak w PostgreSQL: zawsze nowa zmienna RECORD, widoczna tylko w pętli
            self.enter(label);
            let target = Target::Record(self.add(&name.text, Kind::Record));
            return Ok(LoopKind::Cursor { target, cursor: cplace.var, args });
        }
        let query = self.p.i;
        self.p.i = start;
        let target = match self.find(None, &name.text) {
            None if single => {
                return Err(sql_err_at("42804", "loop variable of loop over rows must be a record variable or list of scalar variables", pos));
            }
            _ => self.target()?,
        };
        self.p.i = query;
        let query = self.query(&["loop"])?;
        self.enter(label);
        Ok(LoopKind::Query(target, query))
    }

    /// Czy przed `LOOP` stoi zakres `a..b`?
    fn is_range(&self) -> bool {
        let mut depth = 0i32;
        for t in &self.p.toks[self.p.i..] {
            match &t.tok {
                Tok::Op("(" | "[") => depth += 1,
                Tok::Op(")" | "]") => depth -= 1,
                Tok::Op("..") if depth == 0 => return true,
                Tok::Op(";") => return false,
                Tok::Word(w) if w == "loop" && depth == 0 => return false,
                _ => {}
            }
        }
        false
    }

    #[inline(never)]
    fn jump(&mut self, again: bool) -> Result<Stmt> {
        let pos = self.p.pos();
        self.p.advance();
        let id = if self.p.is_op(";") || self.p.is_kw("when") {
            let inner = self.enclosing.iter().rev().find(|e| e.is_loop);
            inner.map(|e| e.id).ok_or_else(|| {
                syntax(if again { "CONTINUE cannot be used outside a loop" } else { "EXIT cannot be used outside a loop, unless it has a label" }, pos)
            })?
        } else {
            let name = self.label_name()?;
            let found = self.enclosing.iter().rev().find(|e| e.label.as_ref() == Some(&name.text));
            let missing = || syntax(format!("there is no label \"{}\" attached to any block or loop enclosing this statement", name.text), name.pos);
            let found = found.ok_or_else(missing)?;
            if again && !found.is_loop {
                return Err(syntax(format!("block label \"{}\" cannot be used in CONTINUE", name.text), name.pos));
            }
            found.id
        };
        let when = if self.p.eat_kw("when") { Some(self.expr(&[";"])?) } else { None };
        Ok(if again { Stmt::Continue { id, when } } else { Stmt::Exit { id, when } })
    }

    #[inline(never)]
    fn returns(&mut self) -> Result<Stmt> {
        self.p.advance();
        if self.p.is_kw("next") || self.p.is_kw("query") {
            return self.return_more();
        }
        if self.return_type == ReturnType::Trigger {
            if self.p.is_op(";") {
                return Err(sql_err_at("42601", "RETURN cannot be empty in a trigger function", self.p.pos()));
            }
            let pos = self.p.pos();
            let e = self.expr(&[";"])?;
            return match e.expression() {
                Some(Expr::Null) => Ok(Stmt::ReturnRecord(None)),
                Some(Expr::Column { schema: None, table, name }) => match self.find(table.as_ref().map(|t| t.text.as_str()), &name.text) {
                    Some(p) if p.field.is_none() && self.vars[p.var].kind.may_be_record() => Ok(Stmt::ReturnRecord(Some(p.var))),
                    _ => Err(sql_err_at("42804", "RETURN in a trigger function must return a record variable or NULL", pos)),
                },
                Some(e) if is_constant(e) => Err(sql_err_at("42804", "RETURN in a trigger function must return a record variable or NULL", pos)),
                _ => Ok(Stmt::Return(Some(e))),
            };
        }
        if self.return_type == ReturnType::Procedure {
            return if self.p.is_op(";") {
                Ok(Stmt::Return(None))
            } else {
                Err(sql_err_at("42804", "RETURN cannot have a parameter in a procedure", self.p.pos()))
            };
        }
        if self.set || !self.outputs.is_empty() {
            if self.p.is_op(";") {
                return Ok(Stmt::Return(None));
            }
            return Err(match self.set {
                true => sql_err_at("42804", "RETURN cannot have a parameter in function returning set", self.p.pos())
                    .with_hint("Use RETURN NEXT or RETURN QUERY."),
                false => sql_err_at("42804", "RETURN cannot have a parameter in function with OUT parameters", self.p.pos()),
            });
        }
        if self.return_type == ReturnType::Record {
            let e = self.expr(&[";"])?;
            if e.expression() == Some(&Expr::Null) {
                return Ok(Stmt::ReturnRecord(None));
            }
            return Ok(match self.whole_row(&e) {
                Some(var) => Stmt::ReturnRecord(Some(var)),
                None => Stmt::Return(Some(e)),
            });
        }
        match (self.void, self.p.is_op(";")) {
            (true, true) => Ok(Stmt::Return(None)),
            (true, false) => Err(sql_err_at("42804", "RETURN cannot have a parameter in function returning void", self.p.pos())),
            _ => self.expr(&[";"]).map(|e| Stmt::Return(Some(e))),
        }
    }

    /// Zmienna z całym wierszem; `None` = wyrażenie, które trzeba policzyć (czy daje wiersz, okaże się przy wykonaniu).
    fn whole_row(&self, e: &Snippet) -> Option<usize> {
        if let Some(Expr::Column { schema: None, table, name }) = e.expression()
            && let Some(p) = self.find(table.as_ref().map(|t| t.text.as_str()), &name.text)
        {
            return (p.field.is_none() && self.vars[p.var].kind.may_be_record()).then_some(p.var);
        }
        None
    }

    /// `RETURN NEXT` i `RETURN QUERY`: dopisują wiersze do wyniku, a funkcja działa dalej.
    #[inline(never)]
    fn return_more(&mut self) -> Result<Stmt> {
        let pos = self.p.pos();
        let is_next = self.p.is_kw("next");
        if !self.set {
            let what = if is_next { "NEXT" } else { "QUERY" };
            return Err(sql_err_at("42804", format!("cannot use RETURN {what} in a non-SETOF function"), pos));
        }
        self.p.advance();
        if !is_next {
            if self.p.eat_kw("execute") {
                let query = self.expr(&[";", "using"])?;
                let using = if self.p.eat_kw("using") { self.using_list(&[";"])? } else { Vec::new() };
                self.has_writes = true;
                return Ok(Stmt::ReturnExecute(Box::new((query, using))));
            }
            return Ok(Stmt::ReturnQuery(self.query(&[";"])?));
        }
        if !self.outputs.is_empty() {
            return match self.p.is_op(";") {
                true => Ok(Stmt::ReturnNext(NextRow::Outputs)),
                false => Err(sql_err_at("42804", "RETURN NEXT cannot have a parameter in function with OUT parameters", self.p.pos())),
            };
        }
        let e = self.expr(&[";"])?;
        Ok(Stmt::ReturnNext(match self.return_type {
            ReturnType::Record if e.expression() == Some(&Expr::Null) => NextRow::Record(None),
            ReturnType::Record => match self.whole_row(&e) {
                Some(var) => NextRow::Record(Some(var)),
                None => NextRow::Row(e),
            },
            _ => NextRow::Value(e),
        }))
    }

    #[inline(never)]
    fn raise(&mut self) -> Result<Stmt> {
        let pos = self.p.pos();
        self.p.advance();
        if self.p.is_op(";") {
            return Ok(Stmt::Reraise);
        }
        let mut r = Raise { level: RaiseLevel::Exception, condition: None, format: None, args: Vec::new(), options: Vec::new() };
        for (word, level) in [
            ("exception", RaiseLevel::Exception),
            ("warning", RaiseLevel::Warning),
            ("notice", RaiseLevel::Notice),
            ("info", RaiseLevel::Info),
            ("log", RaiseLevel::Log),
            ("debug", RaiseLevel::Debug),
        ] {
            if self.p.eat_kw(word) {
                r.level = level;
                break;
            }
        }
        if self.p.is_op(";") {
            return Err(syntax("RAISE statement requires a message or condition", pos));
        }
        if let Tok::String(format) = self.p.peek().clone() {
            self.p.advance();
            // `%%` to jeden znak `%`, a `%` to miejsce na argument
            let mut parts = vec![String::new()];
            let mut chars = format.chars().peekable();
            while let Some(c) = chars.next() {
                match c {
                    '%' if chars.next_if_eq(&'%').is_none() => parts.push(String::new()),
                    c => parts.last_mut().unwrap_or(&mut String::new()).push(c),
                }
            }
            while self.p.eat_op(",") {
                r.args.push(self.expr(&[";", ",", "using"])?);
            }
            if r.args.len() + 1 != parts.len() {
                let what = if r.args.len() + 1 > parts.len() { "many" } else { "few" };
                return Err(syntax(format!("too {what} parameters specified for RAISE"), pos));
            }
            r.format = Some(parts);
        } else if self.p.eat_kw("sqlstate") {
            let Tok::String(code) = self.p.peek().clone() else { return Err(self.p.unexpected()) };
            if !conditions::is_code(&code) {
                return Err(syntax("invalid SQLSTATE code", self.p.pos()));
            }
            self.p.advance();
            r.condition = Some((code.clone(), conditions::intern(&code)));
        } else if !self.p.is_kw("using") {
            let name = self.p.name()?;
            let code = conditions::code_of(&name.text);
            let code = code.ok_or_else(|| sql_err_at("42704", format!("unrecognized exception condition \"{}\"", name.text), name.pos))?;
            r.condition = Some((name.text, code));
        }
        if self.p.eat_kw("using") {
            loop {
                let pos = self.p.pos();
                let Tok::Word(name) = self.p.peek().clone() else { return Err(self.p.unexpected()) };
                let (option, shown) = match name.as_str() {
                    "message" => (RaiseOption::Message, "MESSAGE"),
                    "detail" => (RaiseOption::Detail, "DETAIL"),
                    "hint" => (RaiseOption::Hint, "HINT"),
                    "errcode" => (RaiseOption::Code, "ERRCODE"),
                    "column" | "constraint" | "datatype" | "table" | "schema" => (RaiseOption::Other, ""),
                    _ => return Err(syntax("unrecognized RAISE statement option", pos)),
                };
                self.p.advance();
                if !self.assignment() {
                    return Err(self.p.unexpected());
                }
                r.options.push((option, shown, self.expr(&[";", ","])?));
                if !self.p.eat_op(",") {
                    break;
                }
            }
        }
        Ok(Stmt::Raise(Box::new(r)))
    }

    /// `GET [CURRENT | STACKED] DIAGNOSTICS n = ...`
    #[inline(never)]
    fn diagnostics(&mut self) -> Result<Stmt> {
        self.p.advance();
        if self.p.eat_kw("stacked") {
            self.p.expect_kw("diagnostics")?;
            let mut items = Vec::new();
            loop {
                let place = self.place()?;
                if !self.assignment() {
                    return Err(self.p.unexpected());
                }
                let ipos = self.p.pos();
                let Tok::Word(name) = self.p.peek().clone() else { return Err(self.p.unexpected()) };
                let item = match name.as_str() {
                    "returned_sqlstate" => StackedItem::ReturnedSqlstate,
                    "message_text" => StackedItem::MessageText,
                    "pg_exception_detail" => StackedItem::PgExceptionDetail,
                    "pg_exception_hint" => StackedItem::PgExceptionHint,
                    "pg_exception_context" => StackedItem::PgExceptionContext,
                    _ => return Err(sql_err_at("0A000", format!("GET STACKED DIAGNOSTICS item \"{name}\" is not supported yet"), ipos)),
                };
                self.p.advance();
                items.push((place, item));
                if !self.p.eat_op(",") {
                    return Ok(Stmt::StackedDiagnostics(items));
                }
            }
        }
        self.p.eat_kw("current");
        self.p.expect_kw("diagnostics")?;
        let mut places = Vec::new();
        loop {
            places.push(self.place()?);
            if !self.assignment() {
                return Err(self.p.unexpected());
            }
            if !self.p.eat_kw("row_count") {
                return Err(self.p.unsupported("GET DIAGNOSTICS of anything but ROW_COUNT"));
            }
            if !self.p.eat_op(",") {
                return Ok(Stmt::RowCount(places));
            }
        }
    }

    /// Zapytanie z `INTO [STRICT] zmienne` w dowolnym miejscu poza nawiasami.
    #[inline(never)]
    fn select(&mut self) -> Result<Stmt> {
        let start = self.p.i;
        let mut depth = 0usize;
        loop {
            match self.p.peek() {
                Tok::Eof => return Err(self.p.unexpected()),
                Tok::Op(";") => break,
                Tok::Op("(") => depth += 1,
                Tok::Op(")") => depth = depth.saturating_sub(1),
                Tok::Word(w) if w == "into" && depth == 0 => break,
                _ => {}
            }
            self.p.advance();
        }
        if !self.p.is_kw("into") {
            self.p.i = start;
            self.query(&[";"])?;
            return Ok(Stmt::NoDestination);
        }
        let head = &self.p.sql[self.p.toks[start].pos..self.p.pos()];
        self.p.advance();
        let strict = self.p.eat_kw("strict");
        let into = self.target()?;
        let tail = if self.p.is_op(";") { "" } else { self.text_until(&[";"])? };
        let sql = format!("{head} {tail}");
        Ok(Stmt::Select { query: self.snippet(&sql)?, into, strict })
    }

    /// Czy bieżące `WITH ...` kończy się instrukcją zmieniającą dane (`INSERT`/`UPDATE`/`DELETE`/`MERGE`)?
    fn with_is_dml(&self) -> bool {
        let mut i = self.p.i + 1;
        let len = self.p.toks.len();
        let word_at = |idx: usize| -> Option<&str> {
            match self.p.toks.get(idx).map(|t| &t.tok) {
                Some(Tok::Word(w)) => Some(w.as_str()),
                _ => None,
            }
        };
        if word_at(i) == Some("recursive") {
            i += 1;
        }
        while i < len {
            // nazwa CTE
            i += 1;
            // opcjonalna lista kolumn `(c1, c2)`
            if matches!(self.p.toks.get(i).map(|t| &t.tok), Some(Tok::Op("("))) {
                let mut depth = 0usize;
                while i < len {
                    match self.p.toks[i].tok {
                        Tok::Op("(") => depth += 1,
                        Tok::Op(")") => {
                            depth -= 1;
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
            }
            if word_at(i) != Some("as") {
                return false;
            }
            i += 1;
            if word_at(i) == Some("not") {
                i += 1;
            }
            if word_at(i) == Some("materialized") {
                i += 1;
            }
            if !matches!(self.p.toks.get(i).map(|t| &t.tok), Some(Tok::Op("("))) {
                return false;
            }
            let mut depth = 0usize;
            while i < len {
                match self.p.toks[i].tok {
                    Tok::Op("(") => depth += 1,
                    Tok::Op(")") => {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            if matches!(self.p.toks.get(i).map(|t| &t.tok), Some(Tok::Op(","))) {
                i += 1;
                continue;
            }
            return matches!(word_at(i), Some(w) if DATA_CHANGES.contains(&w));
        }
        false
    }

    /// `INSERT`/`UPDATE`/`DELETE`/`MERGE` (i `WITH ...` kończące się nimi), z opcjonalnym `RETURNING ... INTO [STRICT] cel`.
    #[inline(never)]
    fn dml(&mut self) -> Result<Stmt> {
        let start = self.p.i;
        let mut depth = 0usize;
        let mut saw_returning = false;
        let mut into_at = None;
        loop {
            match self.p.peek() {
                Tok::Eof => return Err(self.p.unexpected()),
                Tok::Op(";") if depth == 0 => break,
                Tok::Op("(") => depth += 1,
                Tok::Op(")") => depth = depth.saturating_sub(1),
                Tok::Word(w) if depth == 0 && w == "returning" => saw_returning = true,
                Tok::Word(w) if depth == 0 && saw_returning && w == "into" => {
                    into_at = Some(self.p.i);
                    break;
                }
                _ => {}
            }
            self.p.advance();
        }
        let Some(into_idx) = into_at else {
            let text = self.p.sql[self.p.toks[start].pos..self.p.toks[self.p.i - 1].end].to_string();
            return Ok(Stmt::Dml { query: self.snippet(&text)?, into: None });
        };
        let head = &self.p.sql[self.p.toks[start].pos..self.p.toks[into_idx].pos];
        self.p.advance(); // INTO
        let strict = self.p.eat_kw("strict");
        let target = self.target()?;
        let tail = if self.p.is_op(";") { "" } else { self.text_until(&[";"])? };
        let sql = format!("{head} {tail}");
        Ok(Stmt::Dml { query: self.snippet(&sql)?, into: Some((target, strict)) })
    }

    fn using_list(&mut self, stops: &[&str]) -> Result<Vec<Snippet>> {
        let mut all_stops = Vec::with_capacity(stops.len() + 1);
        all_stops.push(",");
        all_stops.extend_from_slice(stops);
        let mut out = Vec::new();
        loop {
            out.push(self.expr(&all_stops)?);
            if !self.p.eat_op(",") {
                return Ok(out);
            }
        }
    }

    #[inline(never)]
    fn execute_stmt(&mut self) -> Result<Stmt> {
        self.p.advance();
        let query = self.expr(&[";", "into", "using"])?;
        let mut into = None;
        let mut using = Vec::new();
        loop {
            if self.p.eat_kw("into") {
                if into.is_some() {
                    return Err(syntax("duplicate INTO clause in EXECUTE", self.p.pos()));
                }
                let strict = self.p.eat_kw("strict");
                into = Some((self.target()?, strict));
            } else if self.p.eat_kw("using") {
                if !using.is_empty() {
                    return Err(syntax("duplicate USING clause in EXECUTE", self.p.pos()));
                }
                using = self.using_list(&[";", "into"])?;
            } else {
                break;
            }
        }
        self.has_writes = true;
        Ok(Stmt::Execute(Box::new(ExecuteStmt { query, into, using })))
    }

    /// Zapytanie kursora. Klucze wierszy są potrzebne tylko, gdy treść używa `WHERE CURRENT OF`.
    fn cursor_query(&mut self) -> Result<(Snippet, String)> {
        let text = self.text_until(&[";"])?.to_string();
        let mut s = self.snippet(&text)?;
        let word = |t: &Token, w: &str| matches!(&t.tok, Tok::Word(x) if x == w);
        if self.p.toks.windows(2).any(|t| word(&t[0], "current") && word(&t[1], "of"))
            && let Statement::Select(q) = &mut s.parsed.stmt
        {
            super::super::cursor::with_keys(q);
        }
        Ok((s, text))
    }

    fn cursor_var(&mut self) -> Result<usize> {
        let pos = self.p.pos();
        let place = self.any_place()?;
        if place.field.is_some() || !self.vars[place.var].kind.is_cursor() {
            return Err(sql_err_at("42804", "cursor variable must be of type refcursor", pos));
        }
        Ok(place.var)
    }

    fn cursor_args(&mut self, expected: usize, pos: usize) -> Result<Vec<Snippet>> {
        let mut args = Vec::new();
        if self.p.eat_op("(")
            && !self.p.eat_op(")")
        {
            loop {
                args.push(self.expr(&[",", ")"])?);
                if !self.p.eat_op(",") {
                    break;
                }
            }
            self.p.expect_op(")")?;
        }
        if args.len() != expected {
            return Err(sql_err_at("42601", format!("cursor expects {expected} arguments, got {}", args.len()), pos));
        }
        Ok(args)
    }

    #[inline(never)]
    fn open_stmt(&mut self) -> Result<Stmt> {
        self.p.advance();
        let pos = self.p.pos();
        let var = self.cursor_var()?;
        if let Kind::Cursor(decl) = &self.vars[var].kind {
            let expected = decl.param_vars.len();
            let args = self.cursor_args(expected, pos)?;
            return Ok(Stmt::Open(Box::new(OpenCursor::Bound { var, args })));
        }
        let scroll = if self.p.eat_kw("scroll") {
            Some(true)
        } else if self.p.eat_kws(&["no", "scroll"]) {
            Some(false)
        } else {
            None
        };
        self.p.expect_kw("for")?;
        if self.p.eat_kw("execute") {
            let query = self.expr(&[";", "using"])?;
            let using = if self.p.eat_kw("using") { self.using_list(&[";"])? } else { Vec::new() };
            self.has_writes = true;
            Ok(Stmt::Open(Box::new(OpenCursor::Dynamic { var, scroll, query, using })))
        } else {
            let (query, text) = self.cursor_query()?;
            Ok(Stmt::Open(Box::new(OpenCursor::Query { var, scroll, query, text })))
        }
    }

    fn cursor_count(&mut self) -> Result<Option<Snippet>> {
        let (first, start) = (self.p.i, self.p.pos());
        let (mut depth, mut cases) = (0usize, 0usize);
        loop {
            let cur = self.p.peek();
            let next = &self.p.toks[(self.p.i + 1).min(self.p.toks.len() - 1)].tok;
            if depth == 0 && cases == 0 {
                if matches!(cur, Tok::Word(w) if w == "from" || w == "in") {
                    break;
                }
                if matches!(cur, Tok::Word(_) | Tok::Quoted(_))
                    && (matches!(next, Tok::Op(";")) || matches!(next, Tok::Word(w) if w == "into"))
                {
                    break;
                }
            }
            match cur {
                Tok::Eof => return Err(self.p.unexpected()),
                Tok::Op(";") => return Err(syntax("missing \"FROM\" at end of SQL expression", self.p.pos())),
                Tok::Op("(" | "[") => depth += 1,
                Tok::Op(")" | "]") if depth == 0 => return Err(syntax("mismatched parentheses", self.p.pos())),
                Tok::Op(")" | "]") => depth -= 1,
                Tok::Word(w) if w == "case" => cases += 1,
                Tok::Word(w) if w == "end" => cases = cases.saturating_sub(1),
                _ => {}
            }
            self.p.advance();
        }
        if self.p.i == first {
            return Ok(None);
        }
        let text = format!("SELECT {}", &self.p.sql[start..self.p.toks[self.p.i - 1].end]);
        self.snippet(&text).map(Some)
    }

    fn cursor_dir(&mut self) -> Result<Dir> {
        if self.p.eat_kw("next") {
            Ok(Dir::Next)
        } else if self.p.eat_kw("prior") {
            Ok(Dir::Prior)
        } else if self.p.eat_kw("first") {
            Ok(Dir::First)
        } else if self.p.eat_kw("last") {
            Ok(Dir::Last)
        } else if self.p.eat_kw("absolute") {
            let e = self.cursor_count()?.ok_or_else(|| syntax("missing expression", self.p.pos()))?;
            Ok(Dir::Absolute(e))
        } else if self.p.eat_kw("relative") {
            let e = self.cursor_count()?.ok_or_else(|| syntax("missing expression", self.p.pos()))?;
            Ok(Dir::Relative(e))
        } else if self.p.eat_kw("forward") {
            if self.p.eat_kw("all") {
                Ok(Dir::ForwardAll)
            } else {
                Ok(Dir::Forward(self.cursor_count()?))
            }
        } else if self.p.eat_kw("backward") {
            if self.p.eat_kw("all") {
                Ok(Dir::BackwardAll)
            } else {
                Ok(Dir::Backward(self.cursor_count()?))
            }
        } else {
            Ok(Dir::Next)
        }
    }

    #[inline(never)]
    fn fetch_stmt(&mut self) -> Result<Stmt> {
        self.p.advance();
        let pos = self.p.pos();
        let dir = self.cursor_dir()?;
        if matches!(dir, Dir::Forward(Some(_)) | Dir::ForwardAll | Dir::Backward(Some(_)) | Dir::BackwardAll) {
            return Err(sql_err_at("0A000", "FETCH statement cannot return multiple rows", pos));
        }
        if !self.p.eat_kw("from") {
            self.p.eat_kw("in");
        }
        let var = self.cursor_var()?;
        self.p.expect_kw("into")?;
        let target = self.target()?;
        Ok(Stmt::Fetch(Box::new(FetchCursor { var, dir, target })))
    }

    #[inline(never)]
    fn move_stmt(&mut self) -> Result<Stmt> {
        self.p.advance();
        let dir = self.cursor_dir()?;
        if !self.p.eat_kw("from") {
            self.p.eat_kw("in");
        }
        let var = self.cursor_var()?;
        Ok(Stmt::Move(Box::new(MoveCursor { var, dir })))
    }

    #[inline(never)]
    fn close_stmt(&mut self) -> Result<Stmt> {
        self.p.advance();
        let var = self.cursor_var()?;
        Ok(Stmt::Close(var))
    }

    #[inline(never)]
    fn call_stmt(&mut self) -> Result<Stmt> {
        self.p.advance();
        let name = self.p.object_name()?;
        self.p.expect_op("(")?;
        let (mut args, mut names, mut variadic) = (Vec::new(), Vec::new(), false);
        if !self.p.eat_op(")") {
            loop {
                if variadic {
                    return Err(syntax("VARIADIC parameter must be the last input parameter", self.p.pos()));
                }
                variadic = self.p.eat_kw("variadic");
                let next = &self.p.toks[(self.p.i + 1).min(self.p.toks.len() - 1)].tok;
                if matches!(next, Tok::Op("=>" | ":=")) {
                    let name = self.p.name()?;
                    if names.iter().any(|n: &Name| n.text == name.text) {
                        return Err(syntax(format!("argument name \"{}\" used more than once", name.text), name.pos));
                    }
                    names.push(name);
                    self.p.advance();
                } else if !names.is_empty() {
                    return Err(syntax("positional argument cannot follow named argument", self.p.pos()));
                }
                let value = self.expr(&[",", ")"])?;
                // zmienna może przyjąć wartość parametru `OUT`
                let place = match value.expression() {
                    Some(Expr::Column { schema: None, table, name }) => self.find(table.as_ref().map(|t| t.text.as_str()), &name.text),
                    Some(Expr::Param(n)) if *n < self.args => Some(Place { var: *n, field: None }),
                    _ => None,
                };
                args.push((value, place.filter(|p| !self.vars[p.var].constant)));
                if !self.p.eat_op(",") {
                    break;
                }
            }
            self.p.expect_op(")")?;
        }
        self.has_writes = true;
        if !self.calls.iter().any(|c| c == &name.name.text) {
            self.calls.push(name.name.text.clone());
        }
        Ok(Stmt::Call(Box::new(CallStmt { name, args, names, variadic })))
    }

    #[inline(never)]
    fn do_stmt(&mut self) -> Result<Stmt> {
        let Statement::Do { body, .. } = self.p.do_block()? else { unreachable!("parsed as DO") };
        self.has_writes = true;
        Ok(Stmt::Do(body))
    }
}

/// Stała, czyli na pewno nie wiersz.
fn is_constant(e: &Expr) -> bool {
    matches!(e, Expr::String(_) | Expr::Number(_) | Expr::Boolean(_))
}
