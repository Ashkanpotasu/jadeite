//! Ścieżki SQL/JSON (`jsonpath`) jak w PostgreSQL: parser, ewaluator (tryby lax/strict) i druk kanoniczny.
//!
//! `$` korzeń, `@` bieżący element, `.klucz` / `."klucz"`, `.*`, `[n]`, `[a to b]`, `[*]`, `last`,
//! `.**` (wszyscy potomkowie), `? (filtr)`, zmienne `$nazwa`, literały, arytmetyka, porównania,
//! `&&`/`||`/`!`, `is unknown`, `starts with`, `like_regex`, metody `.type()`, `.size()`, `.double()`,
//! `.floor()`, `.ceiling()`, `.abs()`, `.boolean()`, `.string()`, `.number()`, `.keyvalue()`, `exists(...)`, daty i czas
//! (`.datetime()`, `.date()`, `.time()`... – plik `jsonpath/datetime.rs`).
//!
//! Tryb **lax** (domyślny): tablice rozwijane automatycznie, brakujące klucze i błędy typów dają pustą
//! sekwencję. **strict**: błędy. Błędy tłumione przez `silent` w funkcjach `jsonb_path_*`.

use std::cell::Cell;
use std::cmp::Ordering;

use super::format::Moment;
use super::json::{self, Jsonb, Kind, Tree};
use super::expr::Bound;
use super::numeric::Numeric;
use super::types::Value;
use super::zone;
use crate::error::{Error, Result, sql_err};

mod datetime;

#[derive(Debug, Clone)]
pub enum Expr {
    Root,
    Current,
    Var(String),
    Last,
    Lit(Lit),
    Member(Box<Expr>, String),
    AnyMember(Box<Expr>),
    Subscript(Box<Expr>, Box<Expr>),
    Range(Box<Expr>, Box<Expr>, Box<Expr>),
    AnySubscript(Box<Expr>),
    Recursive(Box<Expr>),
    Filter(Box<Expr>, Box<Expr>),
    Unary(Un, Box<Expr>),
    Binary(Bin, Box<Expr>, Box<Expr>),
    Method(Box<Expr>, Method, Vec<Expr>),
    Exists(Box<Expr>),
    IsUnknown(Box<Expr>),
    StartsWith(Box<Expr>, Box<Expr>),
    LikeRegex(Box<Expr>, String, bool),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
}

#[derive(Debug, Clone)]
pub enum Lit {
    Num(Numeric),
    Str(String),
    Bool(bool),
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Un {
    Plus,
    Minus,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bin {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Method {
    Type,
    Size,
    Double,
    Floor,
    Ceiling,
    Abs,
    Boolean,
    String,
    Number,
    KeyValue,
    Datetime,
    Date,
    Time,
    TimeTz,
    Timestamp,
    TimestampTz,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Method::Type => "type",
            Method::Size => "size",
            Method::Double => "double",
            Method::Floor => "floor",
            Method::Ceiling => "ceiling",
            Method::Abs => "abs",
            Method::Boolean => "boolean",
            Method::String => "string",
            Method::Number => "number",
            Method::KeyValue => "keyvalue",
            Method::Datetime => "datetime",
            Method::Date => "date",
            Method::Time => "time",
            Method::TimeTz => "time_tz",
            Method::Timestamp => "timestamp",
            Method::TimestampTz => "timestamp_tz",
        }
    }
}

pub struct Path {
    pub expr: Expr,
    pub strict: bool,
}

fn syntax(msg: &str) -> Error {
    sql_err("42601", format!("syntax error in jsonpath: {msg}"))
}

fn runtime(msg: String) -> Error {
    sql_err("22023", msg)
}

// ---------------------------------------------------------------- parser

/// Limit głębokości i długości łańcuchów AST `jsonpath` (chroni przed przepełnieniem stosu także w debug i na wątkach JVM).
const MAX_DEPTH: usize = 64;

fn depth_err() -> Error {
    sql_err("54001", "stack depth limit exceeded")
}

struct P {
    chars: Vec<char>,
    i: usize,
    depth: usize,
}

impl P {
    fn enter(&mut self) -> Result<()> {
        if self.depth >= MAX_DEPTH {
            return Err(depth_err());
        }
        self.depth += 1;
        Ok(())
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.i).copied()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(|c| c.is_whitespace()) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: char) -> bool {
        self.skip_ws();
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn eat_str(&mut self, s: &str) -> bool {
        self.skip_ws();
        let cs: Vec<char> = s.chars().collect();
        if self.chars[self.i..].starts_with(&cs) {
            self.i += cs.len();
            true
        } else {
            false
        }
    }

    /// Słowo kluczowe z granicą słowa (`is` nie pasuje do `isunknown`).
    fn eat_kw(&mut self, s: &str) -> bool {
        self.skip_ws();
        let cs: Vec<char> = s.chars().collect();
        if self.chars[self.i..].starts_with(&cs)
            && !self.chars.get(self.i + cs.len()).is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
        {
            self.i += cs.len();
            true
        } else {
            false
        }
    }

    /// Słowo kluczowe/identyfikator jak w PostgreSQL: `[A-Za-z_][A-Za-z0-9_$]*`.
    fn word(&mut self) -> String {
        self.skip_ws();
        let start = self.i;
        if self.peek().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') {
            self.i += 1;
        }
        while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$') {
            self.i += 1;
        }
        self.chars[start..self.i].iter().collect()
    }

    fn string(&mut self) -> Result<String> {
        // cudzysłów już zdjęty przez wołającego albo tutaj
        if !self.eat('"') {
            return Err(syntax("expected string"));
        }
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(syntax("unterminated string")),
                Some('"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some('\\') => {
                    self.i += 1;
                    match self.peek() {
                        Some('"') => out.push('"'),
                        Some('\\') => out.push('\\'),
                        Some('/') => out.push('/'),
                        Some('b') => out.push('\u{8}'),
                        Some('f') => out.push('\u{c}'),
                        Some('n') => out.push('\n'),
                        Some('r') => out.push('\r'),
                        Some('t') => out.push('\t'),
                        Some('u') => {
                            let v = self.unicode_escape()?;
                            if v == 0 {
                                return Err(sql_err("22P05", "unsupported Unicode escape sequence"));
                            }
                            let ch = if (0xD800..=0xDBFF).contains(&v) {
                                // para surogatowa UTF-16: wymagane kolejne `\uXXXX` z 0xDC00..=0xDFFF
                                if self.chars.get(self.i + 1) != Some(&'\\') || self.chars.get(self.i + 2) != Some(&'u') {
                                    return Err(syntax("invalid \\u escape"));
                                }
                                self.i += 2;
                                let low = self.unicode_escape()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(syntax("invalid \\u escape"));
                                }
                                let cp = 0x10000 + ((v - 0xD800) << 10) + (low - 0xDC00);
                                char::from_u32(cp).ok_or_else(|| syntax("invalid \\u escape"))?
                            } else {
                                char::from_u32(v).ok_or_else(|| syntax("invalid \\u escape"))?
                            };
                            out.push(ch);
                        }
                        _ => return Err(syntax("invalid escape")),
                    }
                    self.i += 1;
                }
                Some('\0') => return Err(sql_err("22P05", "unsupported Unicode escape sequence")),
                Some(c) => {
                    out.push(c);
                    self.i += 1;
                }
            }
        }
    }

    /// Czyta `XXXX` albo `{X..XXXXXX}` po `\u` (zostawia `self.i` na ostatnim znaku sekwencji).
    fn unicode_escape(&mut self) -> Result<u32> {
        if self.chars.get(self.i + 1) == Some(&'{') {
            self.i += 1; // na '{'
            let mut v = 0u32;
            let mut digits = 0usize;
            loop {
                self.i += 1;
                match self.peek() {
                    Some('}') if digits > 0 => return Ok(v),
                    Some(c) if digits < 6 => {
                        let d = c.to_digit(16).ok_or_else(|| syntax("invalid \\u escape"))?;
                        v = v * 16 + d;
                        digits += 1;
                    }
                    _ => return Err(syntax("invalid \\u escape")),
                }
            }
        }
        let mut v = 0u32;
        for _ in 0..4 {
            self.i += 1;
            let d = self.peek().and_then(|c| c.to_digit(16)).ok_or_else(|| syntax("invalid \\u escape"))?;
            v = v * 16 + d;
        }
        Ok(v)
    }

    fn number(&mut self) -> Result<Lit> {
        let start = self.i;
        if self.peek() == Some('-') {
            self.i += 1;
        }
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        if self.peek() == Some('.') {
            self.i += 1;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            self.i += 1;
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.i += 1;
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        let text: String = self.chars[start..self.i].iter().collect();
        text.parse::<Numeric>().map(Lit::Num).map_err(|_| syntax("invalid number"))
    }

    /// Liczba całkowita bez znaku (precyzja w `.time(3)`).
    fn digits(&mut self) -> Result<Numeric> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        let text: String = self.chars[start..self.i].iter().collect();
        if text.len() > 1 && text.starts_with('0') {
            return Err(syntax("trailing junk after numeric literal"));
        }
        text.parse().map_err(|_| syntax("expected an unsigned integer"))
    }

    fn expr(&mut self) -> Result<Expr> {
        self.enter()?;
        let r = self.or();
        self.depth -= 1;
        r
    }

    fn or(&mut self) -> Result<Expr> {
        let mut left = self.and()?;
        let mut chain = 0usize;
        while self.eat_str("||") {
            chain += 1;
            if self.depth + chain > MAX_DEPTH {
                return Err(depth_err());
            }
            left = Expr::Or(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Expr> {
        let mut left = self.not()?;
        let mut chain = 0usize;
        while self.eat_str("&&") {
            chain += 1;
            if self.depth + chain > MAX_DEPTH {
                return Err(depth_err());
            }
            left = Expr::And(Box::new(left), Box::new(self.not()?));
        }
        Ok(left)
    }

    /// `!` wiąże słabiej niż porównania, mocniej niż `&&` (jak w PostgreSQL: `!@ > 1` = `!(@ > 1)`).
    fn not(&mut self) -> Result<Expr> {
        self.skip_ws();
        if self.peek() == Some('!') && self.chars.get(self.i + 1) != Some(&'=') {
            self.i += 1;
            // jak w PostgreSQL: `!` dotyczy tylko predykatu w nawiasach albo `exists(...)`
            self.enter()?;
            let inner = self.delimited_predicate();
            self.depth -= 1;
            return Ok(Expr::Not(Box::new(inner?)));
        }
        self.cmp()
    }

    /// `'(' predicate ')'` albo `exists '(' expr ')'` (jak `delimited_predicate` w gramatyce PG).
    fn delimited_predicate(&mut self) -> Result<Expr> {
        self.skip_ws();
        if self.peek() == Some('(') {
            self.i += 1;
            let e = self.expr()?;
            if !self.eat(')') {
                return Err(syntax("expected )"));
            }
            if !is_predicate(&e) {
                return Err(syntax("expected predicate"));
            }
            Ok(e)
        } else if self.eat_kw("exists") {
            if !self.eat('(') {
                return Err(syntax("expected ( after exists"));
            }
            let e = self.expr()?;
            if !self.eat(')') {
                return Err(syntax("expected )"));
            }
            Ok(Expr::Exists(Box::new(e)))
        } else {
            Err(syntax("expected ( or exists after !"))
        }
    }

    fn cmp(&mut self) -> Result<Expr> {
        let mut left = self.additive()?;
        let mut chain = 0usize;
        loop {
            self.skip_ws();
            let op = if self.eat_str("==") {
                Bin::Eq
            } else if self.eat_str("!=") || self.eat_str("<>") {
                Bin::Ne
            } else if self.eat_str("<=") {
                Bin::Le
            } else if self.eat_str(">=") {
                Bin::Ge
            } else if self.eat_str("<") {
                Bin::Lt
            } else if self.eat_str(">") {
                Bin::Gt
            } else {
                if self.eat_kw("starts") {
                    let w = self.word();
                    if w != "with" {
                        return Err(syntax("expected with"));
                    }
                    return Ok(Expr::StartsWith(Box::new(left), Box::new(self.additive()?)));
                }
                if self.eat_kw("like_regex") {
                    let pattern = self.string()?;
                    let mut ci = false;
                    if self.eat_kw("flag") {
                        let f = self.string()?;
                        if f == "i" {
                            ci = true;
                        } else if !f.is_empty() {
                            return Err(syntax("only the \"i\" flag is supported"));
                        }
                    }
                    return Ok(Expr::LikeRegex(Box::new(left), pattern, ci));
                }
                return Ok(left);
            };
            chain += 1;
            if self.depth + chain > MAX_DEPTH {
                return Err(depth_err());
            }
            left = Expr::Binary(op, Box::new(left), Box::new(self.additive()?));
        }
    }

    fn additive(&mut self) -> Result<Expr> {
        let mut left = self.multiplicative()?;
        let mut chain = 0usize;
        loop {
            self.skip_ws();
            // nie mylić '-' z operatorem, gdy dalej idzie postfix
            let op = match self.peek() {
                Some('+') => Bin::Add,
                Some('-') => Bin::Sub,
                _ => break,
            };
            self.i += 1;
            chain += 1;
            if self.depth + chain > MAX_DEPTH {
                return Err(depth_err());
            }
            left = Expr::Binary(op, Box::new(left), Box::new(self.multiplicative()?));
        }
        Ok(left)
    }

    fn multiplicative(&mut self) -> Result<Expr> {
        let mut left = self.unary()?;
        let mut chain = 0usize;
        loop {
            self.skip_ws();
            let op = match self.peek() {
                Some('*') => Bin::Mul,
                Some('/') => Bin::Div,
                Some('%') => Bin::Mod,
                _ => break,
            };
            self.i += 1;
            chain += 1;
            if self.depth + chain > MAX_DEPTH {
                return Err(depth_err());
            }
            left = Expr::Binary(op, Box::new(left), Box::new(self.unary()?));
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Expr> {
        self.skip_ws();
        match self.peek() {
            Some('+') => {
                self.i += 1;
                self.enter()?;
                let r = self.unary();
                self.depth -= 1;
                Ok(Expr::Unary(Un::Plus, Box::new(r?)))
            }
            Some('-') => {
                self.i += 1;
                self.enter()?;
                let r = self.unary();
                self.depth -= 1;
                Ok(Expr::Unary(Un::Minus, Box::new(r?)))
            }
            _ => self.postfix(),
        }
    }

    fn postfix(&mut self) -> Result<Expr> {
        let mut e = self.primary()?;
        let mut chain = 0usize;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('.') => {
                    chain += 1;
                    if self.depth + chain > MAX_DEPTH {
                        return Err(depth_err());
                    }
                    self.i += 1;
                    if self.eat('*') {
                        // `**` bez spacji (`. * 2` to wildcard member razy 2, nie recursive descent)
                        if self.peek() == Some('*') {
                            self.i += 1;
                            e = Expr::Recursive(Box::new(e));
                        } else {
                            e = Expr::AnyMember(Box::new(e));
                        }
                        continue;
                    }
                    self.skip_ws();
                    let quoted = self.peek() == Some('"');
                    let key = if quoted {
                        self.string()?
                    } else {
                        let w = self.word();
                        if w.is_empty() {
                            return Err(syntax("expected key"));
                        }
                        // jak w PG: słowa `and`/`or`/`not` to operatory, nie klucze bez cudzysłowów
                        if matches!(w.as_str(), "and" | "or" | "not") {
                            return Err(syntax(&format!("unexpected word {w}")));
                        }
                        w
                    };
                    // metoda, gdy po niecytowanej nazwie idzie '('
                    if !quoted && self.eat('(') {
                        let m = match key.as_str() {
                            "type" => Method::Type,
                            "size" => Method::Size,
                            "double" => Method::Double,
                            "floor" => Method::Floor,
                            "ceiling" => Method::Ceiling,
                            "abs" => Method::Abs,
                            "boolean" => Method::Boolean,
                            "string" => Method::String,
                            "number" => Method::Number,
                            "keyvalue" => Method::KeyValue,
                            "datetime" => Method::Datetime,
                            "date" => Method::Date,
                            "time" => Method::Time,
                            "time_tz" => Method::TimeTz,
                            "timestamp" => Method::Timestamp,
                            "timestamp_tz" => Method::TimestampTz,
                            _ => return Err(syntax(&format!("unknown method {key}"))),
                        };
                        self.skip_ws();
                        let mut args = Vec::new();
                        match m {
                            Method::Datetime if self.peek() == Some('"') => args.push(Expr::Lit(Lit::Str(self.string()?))),
                            Method::Time | Method::TimeTz | Method::Timestamp | Method::TimestampTz if self.peek() != Some(')') => {
                                args.push(Expr::Lit(Lit::Num(self.digits()?)));
                            }
                            _ => {}
                        }
                        if !self.eat(')') {
                            return Err(syntax("expected )"));
                        }
                        e = Expr::Method(Box::new(e), m, args);
                    } else {
                        e = Expr::Member(Box::new(e), key);
                    }
                }
                Some('[') => {
                    chain += 1;
                    if self.depth + chain > MAX_DEPTH {
                        return Err(depth_err());
                    }
                    self.i += 1;
                    if self.eat('*') {
                        if !self.eat(']') {
                            return Err(syntax("expected ]"));
                        }
                        e = Expr::AnySubscript(Box::new(e));
                        continue;
                    }
                    let lo = self.expr()?;
                    if self.eat_kw("to") {
                        let hi = self.expr()?;
                        if !self.eat(']') {
                            return Err(syntax("expected ]"));
                        }
                        e = Expr::Range(Box::new(e), Box::new(lo), Box::new(hi));
                    } else {
                        if !self.eat(']') {
                            return Err(syntax("expected ]"));
                        }
                        e = Expr::Subscript(Box::new(e), Box::new(lo));
                    }
                }
                Some('?') => {
                    chain += 1;
                    if self.depth + chain > MAX_DEPTH {
                        return Err(depth_err());
                    }
                    self.i += 1;
                    if !self.eat('(') {
                        return Err(syntax("expected ( after ?"));
                    }
                    let pred = self.expr()?;
                    if !self.eat(')') {
                        return Err(syntax("expected )"));
                    }
                    e = Expr::Filter(Box::new(e), Box::new(pred));
                }
                _ => break,
            }
        }
        Ok(e)
    }

    fn primary(&mut self) -> Result<Expr> {
        self.skip_ws();
        match self.peek() {
            Some('$') => {
                self.i += 1;
                // zmienna może być cytowana (`$."x"` – postać kanoniczna) albo goła (`$x`)
                if self.peek() == Some('"') {
                    return Ok(Expr::Var(self.string()?));
                }
                let start = self.i;
                while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$') {
                    self.i += 1;
                }
                if self.i == start {
                    Ok(Expr::Root)
                } else {
                    Ok(Expr::Var(self.chars[start..self.i].iter().collect()))
                }
            }
            Some('@') => {
                self.i += 1;
                Ok(Expr::Current)
            }
            Some('(') => {
                self.i += 1;
                let e = self.expr()?;
                if !self.eat(')') {
                    return Err(syntax("expected )"));
                }
                // jak w PG: `is unknown` dotyczy tylko predykatu ujętego w nawiasy
                if is_predicate(&e) && self.eat_kw("is") {
                    if self.word() != "unknown" {
                        return Err(syntax("expected unknown"));
                    }
                    return Ok(Expr::IsUnknown(Box::new(e)));
                }
                Ok(e)
            }
            Some('"') => Ok(Expr::Lit(Lit::Str(self.string()?))),
            Some(c) if c.is_ascii_digit() || c == '-' => Ok(Expr::Lit(self.number()?)),
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                let w = self.word();
                match w.as_str() {
                    "true" => Ok(Expr::Lit(Lit::Bool(true))),
                    "false" => Ok(Expr::Lit(Lit::Bool(false))),
                    "null" => Ok(Expr::Lit(Lit::Null)),
                    "last" => Ok(Expr::Last),
                    "exists" => {
                        if !self.eat('(') {
                            return Err(syntax("expected ( after exists"));
                        }
                        let e = self.expr()?;
                        if !self.eat(')') {
                            return Err(syntax("expected )"));
                        }
                        Ok(Expr::Exists(Box::new(e)))
                    }
                    _ => Err(syntax(&format!("unexpected word {w}"))),
                }
            }
            _ => Err(syntax("unexpected character")),
        }
    }
}

pub fn parse(text: &str) -> Result<Path> {
    if text.trim().is_empty() {
        return Err(sql_err("22P02", "invalid input syntax for type jsonpath"));
    }
    let mut p = P { chars: text.chars().collect(), i: 0, depth: 0 };
    let mut strict = false;
    p.skip_ws();
    let start = p.i;
    let w = p.word();
    match w.as_str() {
        "strict" => strict = true,
        "lax" => {}
        _ => p.i = start,
    }
    let expr = p.expr()?;
    p.skip_ws();
    if p.i != p.chars.len() {
        return Err(syntax("trailing characters"));
    }
    Ok(Path { expr, strict })
}

/// Czy ścieżka ma metodę daty lub czasu? Jej wynik może zależeć od strefy sesji.
fn reads_dates(e: &Expr) -> bool {
    let is_date = |m: &Method| {
        matches!(m, Method::Datetime | Method::Date | Method::Time | Method::TimeTz | Method::Timestamp | Method::TimestampTz)
    };
    match e {
        Expr::Root | Expr::Current | Expr::Var(_) | Expr::Last | Expr::Lit(_) => false,
        Expr::Method(a, m, _) => is_date(m) || reads_dates(a),
        Expr::Member(a, _)
        | Expr::AnyMember(a)
        | Expr::AnySubscript(a)
        | Expr::Recursive(a)
        | Expr::Unary(_, a)
        | Expr::Exists(a)
        | Expr::IsUnknown(a)
        | Expr::LikeRegex(a, ..)
        | Expr::Not(a) => reads_dates(a),
        Expr::Subscript(a, b) | Expr::Filter(a, b) | Expr::Binary(_, a, b) | Expr::StartsWith(a, b) | Expr::And(a, b) | Expr::Or(a, b) => {
            reads_dates(a) || reads_dates(b)
        }
        Expr::Range(a, b, c) => reads_dates(a) || reads_dates(b) || reads_dates(c),
    }
}

/// Zgłasza zależność ścieżki od strefy sesji. Nawet bez `_tz` zależą od niej skróty stref we wzorcu i `.time_tz()` z chwili, a PostgreSQL
/// pozwala na taki indeks. Dlatego indeks jest liczony w UTC i używają go tylko sesje w UTC.
pub fn watch_zone(path: &Bound) {
    let dated = match path {
        Bound::Const(Value::Jsonpath(text)) => parse(text).is_ok_and(|p| reads_dates(&p.expr)),
        _ => true, // ścieżka z kolumny może być dowolna
    };
    if dated {
        zone::depends(zone::Dependence::Abbreviation);
    }
}

// ---------------------------------------------------------------- druk kanoniczny

fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c < '\u{20}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Czy wyrażenie jest predykatem (jak `predicate` w gramatyce PostgreSQL).
fn is_predicate(e: &Expr) -> bool {
    matches!(
        e,
        Expr::And(..)
            | Expr::Or(..)
            | Expr::Not(..)
            | Expr::Exists(..)
            | Expr::IsUnknown(..)
            | Expr::StartsWith(..)
            | Expr::LikeRegex(..)
            | Expr::Binary(Bin::Eq | Bin::Ne | Bin::Lt | Bin::Le | Bin::Gt | Bin::Ge, ..)
    )
}

/// Priorytet jak `operationPriority` w PostgreSQL.
fn priority(e: &Expr) -> u8 {
    match e {
        Expr::Or(..) => 0,
        Expr::And(..) => 1,
        Expr::Binary(op, ..) => match op {
            Bin::Eq | Bin::Ne | Bin::Lt | Bin::Gt | Bin::Le | Bin::Ge => 2,
            Bin::Add | Bin::Sub => 3,
            Bin::Mul | Bin::Div | Bin::Mod => 4,
        },
        Expr::StartsWith(..) | Expr::LikeRegex(..) | Expr::Not(..) => 2,
        Expr::Unary(..) => 5,
        _ => 6,
    }
}

fn bin_name(op: Bin) -> &'static str {
    match op {
        Bin::Add => "+",
        Bin::Sub => "-",
        Bin::Mul => "*",
        Bin::Div => "/",
        Bin::Mod => "%",
        Bin::Eq => "==",
        Bin::Ne => "!=",
        Bin::Lt => "<",
        Bin::Le => "<=",
        Bin::Gt => ">",
        Bin::Ge => ">=",
    }
}

/// Druk jak `printJsonPathItem(buf, v, inKey, printBracketes)`: `brackets` otacza nawiasami
/// węzły wyrażeń (arytmetyka, porównania, `&&`/`||`, `starts with`, `like_regex`, unary `±`).
fn print(e: &Expr, out: &mut String, brackets: bool) {
    match e {
        Expr::Root => out.push('$'),
        Expr::Current => out.push('@'),
        Expr::Var(v) => {
            out.push('$');
            out.push_str(&quote(v));
        }
        Expr::Last => out.push_str("last"),
        Expr::Lit(Lit::Num(n)) => out.push_str(&n.to_string()),
        Expr::Lit(Lit::Str(s)) => out.push_str(&quote(s)),
        Expr::Lit(Lit::Bool(b)) => out.push_str(if *b { "true" } else { "false" }),
        Expr::Lit(Lit::Null) => out.push_str("null"),
        Expr::Member(b, k) => {
            print_base(b, out);
            out.push('.');
            out.push_str(&quote(k));
        }
        Expr::AnyMember(b) => {
            print_base(b, out);
            out.push_str(".*");
        }
        Expr::Subscript(b, i) => {
            print_base(b, out);
            out.push('[');
            print(i, out, false);
            out.push(']');
        }
        Expr::Range(b, lo, hi) => {
            print_base(b, out);
            out.push('[');
            print(lo, out, false);
            out.push_str(" to ");
            print(hi, out, false);
            out.push(']');
        }
        Expr::AnySubscript(b) => {
            print_base(b, out);
            out.push_str("[*]");
        }
        Expr::Recursive(b) => {
            print_base(b, out);
            out.push_str(".**");
        }
        Expr::Filter(b, p) => {
            print_base(b, out);
            out.push_str("?(");
            print(p, out, false);
            out.push(')');
        }
        Expr::Method(b, m, args) => {
            print_base(b, out);
            out.push('.');
            out.push_str(m.name());
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                print(a, out, true);
            }
            out.push(')');
        }
        Expr::Unary(op, e) => {
            if brackets {
                out.push('(');
            }
            out.push(if *op == Un::Plus { '+' } else { '-' });
            print(e, out, priority(e) <= 5);
            if brackets {
                out.push(')');
            }
        }
        Expr::And(a, b) | Expr::Or(a, b) | Expr::StartsWith(a, b) | Expr::Binary(_, a, b) => {
            if brackets {
                out.push('(');
            }
            let p = priority(e);
            print(a, out, priority(a) <= p);
            out.push(' ');
            out.push_str(match e {
                Expr::And(..) => "&&",
                Expr::Or(..) => "||",
                Expr::StartsWith(..) => "starts with",
                Expr::Binary(op, ..) => bin_name(*op),
                _ => unreachable!(),
            });
            out.push(' ');
            print(b, out, priority(b) <= p);
            if brackets {
                out.push(')');
            }
        }
        Expr::LikeRegex(a, p, ci) => {
            if brackets {
                out.push('(');
            }
            print(a, out, priority(a) <= 6);
            out.push_str(" like_regex ");
            out.push_str(&quote(p));
            if *ci {
                out.push_str(" flag \"i\"");
            }
            if brackets {
                out.push(')');
            }
        }
        Expr::Not(e) => {
            if brackets {
                out.push('(');
            }
            out.push_str("!(");
            print(e, out, false);
            out.push(')');
            if brackets {
                out.push(')');
            }
        }
        Expr::IsUnknown(e) => {
            out.push('(');
            print(e, out, false);
            out.push_str(") is unknown");
        }
        Expr::Exists(e) => {
            out.push_str("exists (");
            print(e, out, false);
            out.push(')');
        }
    }
}

/// Prefiks łańcucha dostępu: wyrażenia dostają nawiasy; literał liczbowy też (`(1).abs()`).
fn print_base(b: &Expr, out: &mut String) {
    if let Expr::Lit(Lit::Num(n)) = b {
        out.push('(');
        out.push_str(&n.to_string());
        out.push(')');
    } else {
        print(b, out, true);
    }
}

pub fn to_string(path: &Path) -> String {
    let mut out = String::new();
    if path.strict {
        out.push_str("strict ");
    }
    // jak `printJsonPathItem(..., inKey=false, printBracketes=true)`: top-level `!(...)` bez dodatkowych nawiasów
    print(&path.expr, &mut out, !matches!(path.expr, Expr::Not(_)));
    out
}

// ---------------------------------------------------------------- ewaluator

pub struct Ctx<'a> {
    pub root: Jsonb,
    pub vars: Option<&'a Jsonb>,
    pub strict: bool,
    pub silent: bool,
    /// Funkcje `jsonb_path_*_tz`: wolno zamieniać i porównywać daty z użyciem strefy sesji.
    pub tz: bool,
    last: Option<i64>,
    next_id: &'a Cell<i64>,
    /// Zgłoszono błąd, którego nie tłumi ani predykat, ani `silent`.
    failed: &'a Cell<bool>,
}

impl Ctx<'_> {
    fn err(&self, msg: String) -> Error {
        runtime(msg)
    }

    /// Oznacza błąd jako twardy.
    fn hard(&self, e: Error) -> Error {
        self.failed.set(true);
        e
    }

    /// Twarde błędy (brak zmiennej, zły regex, limity zasobów, zły wzorzec daty, przerwanie) nie są tłumione ani w predykatach, ani przy `silent`.
    fn is_hard(&self, e: &Error) -> bool {
        self.failed.get() || matches!(e.sqlstate(), "42704" | "2201B" | "54000" | "54001" | "57014")
    }
}

type Seq = Vec<Item>;

/// Element sekwencji SQL/JSON.
#[derive(Debug, Clone)]
pub enum Item {
    Jsonb(Jsonb),
    Boolean(bool),
    /// Data albo czas z metody `.datetime()` i podobnych; w wyniku staje się napisem.
    Moment(Moment),
}

/// Element jako dokument; data i czas nim nie są, dopóki nie trafią do wyniku.
fn as_jsonb(v: &Item) -> Option<Jsonb> {
    match v {
        Item::Moment(_) => None,
        v => Some(item_jsonb(v.clone())),
    }
}

fn num(v: &Item) -> Option<Numeric> {
    match v {
        Item::Jsonb(j) => match j.root().kind() {
            Kind::Number(b) => Some(json::number(b)),
            _ => None,
        },
        _ => None,
    }
}

/// Wartość tekstowa elementu (string bez cudzysłowu; skalary jak w PostgreSQL).
fn text_of(v: &Item) -> Option<String> {
    match v {
        Item::Jsonb(j) => match j.root().kind() {
            Kind::String(_) => j.root().as_text(),
            _ => None,
        },
        _ => None,
    }
}

fn descendants(j: Jsonb, out: &mut Seq) {
    let mut stack = vec![j];
    while let Some(cur) = stack.pop() {
        out.push(Item::Jsonb(cur.clone()));
        match cur.root().kind() {
            Kind::Object(o) => {
                for i in (0..o.n).rev() {
                    stack.push(o.value(i).to_jsonb());
                }
            }
            Kind::Array(a) => {
                for i in (0..a.n).rev() {
                    stack.push(a.get(i).to_jsonb());
                }
            }
            _ => {}
        }
    }
}

/// Wynik wykonania jak w PostgreSQL: zebrane elementy i flaga błędu tłumionego
/// (`silent`). Gdy `silent = false`, błąd jest zgłaszany (`Err`).
pub struct Outcome {
    pub items: Seq,
    pub error: bool,
}

pub fn run(path: &Path, root: Jsonb, vars: Option<&Jsonb>, silent: bool, tz: bool) -> Result<Outcome> {
    let (next_id, failed) = (Cell::new(0), Cell::new(false));
    let ctx = Ctx { root, vars, strict: path.strict, silent, tz, last: None, next_id: &next_id, failed: &failed };
    let mut items = Vec::new();
    match eval_expr(&path.expr, &[Item::Jsonb(ctx.root.clone())], &ctx, &mut items) {
        Ok(()) => Ok(Outcome { items, error: false }),
        Err(e) if !silent || ctx.is_hard(&e) => Err(e),
        // PostgreSQL zbiera elementy znalezione przed błędem i kontynuuje z częściowym wynikiem
        Err(_) => Ok(Outcome { items, error: true }),
    }
}

pub fn eval(path: &Path, root: Jsonb, vars: Option<&Jsonb>, silent: bool, tz: bool) -> Result<Seq> {
    Ok(run(path, root, vars, silent, tz)?.items)
}

/// Element wyniku jako `jsonb` (boolean → `true`/`false`).
pub fn item_jsonb(v: Item) -> Jsonb {
    match v {
        Item::Jsonb(j) => j,
        Item::Boolean(b) => Jsonb::parse(if b { "true" } else { "false" }).unwrap(),
        Item::Moment(m) => Tree::String(datetime::text(m)).encode(),
    }
}

/// `@?` / `jsonb_path_exists`: czy ścieżka zwraca jakikolwiek element. Błąd tłumiony przed
/// pierwszym elementem daje NULL (jak `jsonb_path_exists_internal`); `None` = NULL.
pub fn path_exists(path: &Path, root: Jsonb, vars: Option<&Jsonb>, silent: bool, tz: bool) -> Result<Option<bool>> {
    let o = run(path, root, vars, silent, tz)?;
    if o.error && (path.strict || o.items.is_empty()) {
        return Ok(None);
    }
    Ok(Some(!o.items.is_empty()))
}

/// `@@` / `jsonb_path_match`: pojedynczy boolean → wynik; pojedynczy `null` → NULL; w przeciwnym
/// razie błąd `22038` (albo NULL przy `silent`). `None` = NULL.
pub fn path_match(path: &Path, root: Jsonb, vars: Option<&Jsonb>, silent: bool, tz: bool) -> Result<Option<bool>> {
    let o = run(path, root, vars, silent, tz)?;
    if let [v] = o.items.as_slice() {
        match v {
            Item::Boolean(b) => return Ok(Some(*b)),
            Item::Jsonb(j) => match j.root().kind() {
                Kind::Bool(b) => return Ok(Some(b)),
                Kind::Null => return Ok(None),
                _ => {}
            },
            _ => {}
        }
    }
    if !silent {
        return Err(sql_err("22038", "single boolean result is expected"));
    }
    Ok(None)
}

pub fn path_first(path: &Path, root: Jsonb, vars: Option<&Jsonb>, silent: bool, tz: bool) -> Result<Option<Jsonb>> {
    Ok(run(path, root, vars, silent, tz)?.items.into_iter().next().map(item_jsonb))
}

pub fn path_array(path: &Path, root: Jsonb, vars: Option<&Jsonb>, silent: bool, tz: bool) -> Result<Jsonb> {
    let items: Vec<Tree> = run(path, root, vars, silent, tz)?.items.into_iter().map(|v| item_jsonb(v).root().to_tree()).collect();
    Ok(Tree::Array(items).encode())
}

/// `vars` musi być obiektem (jak w PostgreSQL).
pub fn check_vars(vars: Option<&Jsonb>) -> Result<()> {
    if let Some(j) = vars
        && !matches!(j.root().kind(), Kind::Object(_))
    {
        return Err(sql_err("22023", "\"vars\" argument must be an object"));
    }
    Ok(())
}

fn one(seq: Seq, ctx: &Ctx) -> Result<Item> {
    match seq.len() {
        1 => Ok(seq.into_iter().next().unwrap()),
        0 => Err(ctx.err("no SQL/JSON item".into())),
        _ => Err(ctx.err("more than one SQL/JSON item".into())),
    }
}

/// Trójwartościowy wynik predykatu (jak `JsonPathBool`: false/true/unknown).
#[derive(Clone, Copy, PartialEq)]
enum B3 {
    F,
    T,
    U,
}

fn jsonb_num(n: Numeric) -> Item {
    Item::Jsonb(Jsonb::parse(&n.to_string()).unwrap())
}

fn push_bool(out: &mut Seq, b: B3) {
    out.push(match b {
        B3::T => Item::Boolean(true),
        B3::F => Item::Boolean(false),
        B3::U => Item::Jsonb(Jsonb::parse("null").unwrap()),
    });
}

fn eval_expr(e: &Expr, cur: &[Item], ctx: &Ctx, out: &mut Seq) -> Result<()> {
    // predykaty dają pojedynczy element boolean/null (jak `appendBoolResult`)
    match e {
        Expr::And(..) | Expr::Or(..) | Expr::Not(..) | Expr::IsUnknown(..) | Expr::Exists(..) | Expr::StartsWith(..) | Expr::LikeRegex(..) => {
            push_bool(out, eval_bool(e, cur, ctx)?);
            return Ok(());
        }
        Expr::Binary(Bin::Eq | Bin::Ne | Bin::Lt | Bin::Le | Bin::Gt | Bin::Ge, ..) => {
            push_bool(out, eval_bool(e, cur, ctx)?);
            return Ok(());
        }
        _ => {}
    }
    match e {
        Expr::Root => out.push(Item::Jsonb(ctx.root.clone())),
        Expr::Current => out.extend(cur.iter().cloned()),
        Expr::Last => match ctx.last {
            Some(n) => out.push(jsonb_num(Numeric::from(n))),
            None => return Err(ctx.err("evaluating jsonpath LAST outside of array subscript".into())),
        },
        Expr::Var(name) => {
            let vars = ctx.vars.ok_or_else(|| missing_var(name))?;
            match vars.root().field(name) {
                Some(n) => out.push(Item::Jsonb(n.to_jsonb())),
                None => return Err(missing_var(name)),
            }
        }
        Expr::Lit(l) => out.push(match l {
            Lit::Num(n) => jsonb_num(n.clone()),
            Lit::Str(s) => Item::Jsonb(Tree::String(s.clone()).encode()),
            Lit::Bool(b) => Item::Boolean(*b),
            Lit::Null => Item::Jsonb(Jsonb::parse("null").unwrap()),
        }),
        Expr::Member(b, key) => {
            let mut base = Vec::new();
            eval_expr(b, cur, ctx, &mut base)?;
            for v in base {
                member(&v, key, ctx, out)?;
            }
        }
        Expr::AnyMember(b) => {
            let mut base = Vec::new();
            eval_expr(b, cur, ctx, &mut base)?;
            for v in base {
                any_member(&v, ctx, out)?;
            }
        }
        Expr::Subscript(b, idx) => {
            let mut base = Vec::new();
            eval_expr(b, cur, ctx, &mut base)?;
            for v in base {
                subscript(&v, idx, cur, ctx, out)?;
            }
        }
        Expr::Range(b, lo, hi) => {
            let mut base = Vec::new();
            eval_expr(b, cur, ctx, &mut base)?;
            for v in base {
                range(&v, lo, hi, cur, ctx, out)?;
            }
        }
        Expr::AnySubscript(b) => {
            let mut base = Vec::new();
            eval_expr(b, cur, ctx, &mut base)?;
            for v in base {
                any_subscript(&v, ctx, out)?;
            }
        }
        Expr::Recursive(b) => {
            let mut base = Vec::new();
            eval_expr(b, cur, ctx, &mut base)?;
            for v in base {
                match as_jsonb(&v) {
                    Some(j) => descendants(j, out),
                    None => out.push(v), // data i czas nie mają nic w środku
                }
            }
        }
        Expr::Filter(b, pred) => {
            let mut base = Vec::new();
            eval_expr(b, cur, ctx, &mut base)?;
            for v in base {
                // lax: filtr na tablicy rozwija ją i filtruje elementy
                if !ctx.strict
                    && let Item::Jsonb(j) = &v
                    && let Kind::Array(a) = j.root().kind()
                {
                    for i in 0..a.n {
                        let el = Item::Jsonb(a.get(i).to_jsonb());
                        if eval_bool(pred, std::slice::from_ref(&el), ctx)? == B3::T {
                            out.push(el);
                        }
                    }
                    continue;
                }
                if eval_bool(pred, std::slice::from_ref(&v), ctx)? == B3::T {
                    out.push(v);
                }
            }
        }
        Expr::Unary(op, e) => {
            let mut seq = Vec::new();
            operand_into(e, cur, ctx, true, &mut seq)?;
            let name = if *op == Un::Minus { "-" } else { "+" };
            for v in seq {
                let n = num(&v).ok_or_else(|| sql_err("22036", format!("operand of unary jsonpath operator {name} is not a numeric value")))?;
                out.push(jsonb_num(if *op == Un::Minus { n.neg() } else { n }));
            }
        }
        Expr::Binary(op, a, b) => {
            let mut lseq = Vec::new();
            operand_into(a, cur, ctx, true, &mut lseq)?;
            let mut rseq = Vec::new();
            operand_into(b, cur, ctx, true, &mut rseq)?;
            let x = single_numeric(&lseq, "left", *op)?;
            let y = single_numeric(&rseq, "right", *op)?;
            out.push(jsonb_num(arith(*op, &x, &y)?));
        }
        Expr::Method(b, m, args) => {
            let mut base = Vec::new();
            // w lax wszystkie metody poza `.type()` i `.size()` rozwijają tablice (jak w PG)
            let unwrap = !matches!(m, Method::Type | Method::Size);
            operand_into(b, cur, ctx, unwrap, &mut base)?;
            for v in base {
                method(&v, *m, args, ctx, out)?;
            }
        }
        _ => unreachable!("predicates handled above"),
    }
    Ok(())
}

fn missing_var(name: &str) -> Error {
    sql_err("42704", format!("could not find jsonpath variable \"{name}\""))
}

/// Operand z rozwijaniem tablic w lax (jak `executeItemOptUnwrapResult`).
fn operand_into(e: &Expr, cur: &[Item], ctx: &Ctx, unwrap: bool, out: &mut Seq) -> Result<()> {
    let mut seq = Vec::new();
    eval_expr(e, cur, ctx, &mut seq)?;
    if unwrap && !ctx.strict {
        for v in seq {
            if let Item::Jsonb(j) = &v
                && let Kind::Array(a) = j.root().kind()
            {
                for i in 0..a.n {
                    out.push(Item::Jsonb(a.get(i).to_jsonb()));
                }
            } else {
                out.push(v);
            }
        }
    } else {
        out.extend(seq);
    }
    Ok(())
}

fn single_numeric(seq: &[Item], side: &str, op: Bin) -> Result<Numeric> {
    let name = arith_name(op);
    if seq.len() != 1 {
        return Err(sql_err("22038", format!("{side} operand of jsonpath operator {name} is not a single numeric value")));
    }
    num(&seq[0]).ok_or_else(|| sql_err("22038", format!("{side} operand of jsonpath operator {name} is not a single numeric value")))
}

fn arith_name(op: Bin) -> &'static str {
    match op {
        Bin::Add => "+",
        Bin::Sub => "-",
        Bin::Mul => "*",
        Bin::Div => "/",
        Bin::Mod => "%",
        _ => "?",
    }
}

fn arith(op: Bin, a: &Numeric, b: &Numeric) -> Result<Numeric> {
    match op {
        Bin::Add => a.add(b),
        Bin::Sub => a.sub(b),
        Bin::Mul => a.mul(b),
        Bin::Div => a.div(b).ok_or_else(|| sql_err("22012", "division by zero"))?,
        Bin::Mod => a.rem(b).ok_or_else(|| sql_err("22012", "division by zero"))?,
        _ => unreachable!(),
    }
}

/// Predykaty: semantyka istnienia na parach elementów sekwencji (jak `executePredicate`).
/// Miękkie błędy operandów są tłumione do `unknown`, ale twarde (brak zmiennej 42704, zły regex 2201B) propagują się.
fn eval_bool(e: &Expr, cur: &[Item], ctx: &Ctx) -> Result<B3> {
    Ok(match e {
        Expr::And(a, b) => {
            let x = eval_bool(a, cur, ctx)?;
            if x == B3::F {
                return Ok(B3::F);
            }
            let y = eval_bool(b, cur, ctx)?;
            if y == B3::T { x } else { y }
        }
        Expr::Or(a, b) => {
            let x = eval_bool(a, cur, ctx)?;
            if x == B3::T {
                return Ok(B3::T);
            }
            let y = eval_bool(b, cur, ctx)?;
            if y == B3::F { x } else { y }
        }
        Expr::Not(a) => match eval_bool(a, cur, ctx)? {
            B3::U => B3::U,
            B3::T => B3::F,
            B3::F => B3::T,
        },
        Expr::IsUnknown(a) => {
            if eval_bool(a, cur, ctx)? == B3::U { B3::T } else { B3::F }
        }
        Expr::Exists(a) => {
            let mut seq = Vec::new();
            match eval_expr(a, cur, ctx, &mut seq) {
                Err(e) if ctx.is_hard(&e) => return Err(e),
                Err(_) => B3::U,
                Ok(()) if seq.is_empty() => B3::F,
                Ok(()) => B3::T,
            }
        }
        Expr::Binary(op, a, b) => {
            let op = *op;
            predicate(cur, ctx, a, Some(b), true, &mut |l, r| cmp_pair(op, l, r.unwrap(), ctx))?
        }
        Expr::StartsWith(a, b) => predicate(cur, ctx, a, Some(b), false, &mut |l, r| Ok(starts_pair(l, r.unwrap())))?,
        Expr::LikeRegex(a, pattern, ci) => {
            let re = super::regex::compile(pattern, *ci)?;
            predicate(cur, ctx, a, None, false, &mut |l, _| match text_of(l) {
                Some(s) => Ok(if re.is_match(&s)? { B3::T } else { B3::F }),
                None => Ok(B3::U),
            })?
        }
        _ => B3::U,
    })
}

fn predicate(
    cur: &[Item],
    ctx: &Ctx,
    left: &Expr,
    right: Option<&Expr>,
    unwrap_right: bool,
    f: &mut dyn FnMut(&Item, Option<&Item>) -> Result<B3>,
) -> Result<B3> {
    let mut lseq = Vec::new();
    match operand_into(left, cur, ctx, true, &mut lseq) {
        Err(e) if ctx.is_hard(&e) => return Err(e),
        Err(_) => return Ok(B3::U),
        Ok(()) => {}
    }
    let mut rseq = Vec::new();
    if let Some(r) = right {
        match operand_into(r, cur, ctx, unwrap_right, &mut rseq) {
            Err(e) if ctx.is_hard(&e) => return Err(e),
            Err(_) => return Ok(B3::U),
            Ok(()) => {}
        }
    }
    let strict_absence = ctx.strict && ctx.silent;
    let mut found = false;
    let mut error = false;
    'outer: for l in &lseq {
        if right.is_none() {
            match f(l, None)? {
                B3::U => {
                    error = true;
                    if strict_absence {
                        found = false;
                        break 'outer;
                    }
                }
                B3::T => {
                    found = true;
                    if !strict_absence {
                        break 'outer;
                    }
                }
                B3::F => {}
            }
            continue;
        }
        for r in &rseq {
            match f(l, Some(r))? {
                B3::U => {
                    error = true;
                    if strict_absence {
                        found = false;
                        break 'outer;
                    }
                }
                B3::T => {
                    found = true;
                    if !strict_absence {
                        break 'outer;
                    }
                }
                B3::F => {}
            }
        }
    }
    Ok(if found {
        B3::T
    } else if error {
        B3::U
    } else {
        B3::F
    })
}

fn starts_pair(l: &Item, r: &Item) -> B3 {
    match (text_of(l), text_of(r)) {
        (Some(l), Some(r)) => if l.starts_with(&r) { B3::T } else { B3::F },
        _ => B3::U,
    }
}

/// Porównanie elementów SQL/JSON (jak `compareItems`); nieporównywalne → `unknown`.
fn cmp_pair(op: Bin, x: &Item, y: &Item, ctx: &Ctx) -> Result<B3> {
    if let (Item::Moment(a), Item::Moment(b)) = (x, y) {
        return Ok(datetime::compare(*a, *b, ctx)?.map_or(B3::U, |ord| cmp_result(op, ord)));
    }
    let (jx, jy) = (item_jsonb(x.clone()), item_jsonb(y.clone()));
    Ok(match (jx.root().kind(), jy.root().kind()) {
        (Kind::Null, Kind::Null) => match op {
            Bin::Eq => B3::T,
            Bin::Ne => B3::F,
            _ => B3::U,
        },
        (Kind::Null, _) | (_, Kind::Null) => if op == Bin::Ne { B3::T } else { B3::F },
        // data to w wyniku napis, ale z napisem się nie porównuje
        _ if matches!((x, y), (Item::Moment(_), _) | (_, Item::Moment(_))) => B3::U,
        (Kind::Bool(a), Kind::Bool(b)) => cmp_result(op, a.cmp(&b)),
        (Kind::Number(a), Kind::Number(b)) => cmp_result(op, json::number(a).cmp(&json::number(b))),
        (Kind::String(a), Kind::String(b)) => cmp_result(op, a.cmp(b)),
        _ => B3::U,
    })
}

fn cmp_result(op: Bin, ord: Ordering) -> B3 {
    let res = match op {
        Bin::Eq => ord.is_eq(),
        Bin::Ne => ord.is_ne(),
        Bin::Lt => ord.is_lt(),
        Bin::Le => ord.is_le(),
        Bin::Gt => ord.is_gt(),
        Bin::Ge => ord.is_ge(),
        _ => unreachable!(),
    };
    if res { B3::T } else { B3::F }
}

/// Dostęp do klucza; lax rozwija tablice i pomija brakujące klucze/puste wyniki.
fn member(v: &Item, key: &str, ctx: &Ctx, out: &mut Seq) -> Result<()> {
    let Some(j) = as_jsonb(v) else {
        if ctx.strict {
            return Err(sql_err("2203A", "jsonpath member accessor can only be applied to an object"));
        }
        return Ok(());
    };
    match j.root().kind() {
        Kind::Object(o) => match o.find(key) {
            Some(n) => out.push(Item::Jsonb(n.to_jsonb())),
            None => {
                if ctx.strict {
                    return Err(sql_err("2203A", format!("JSON object does not contain key \"{key}\"")));
                }
            }
        },
        Kind::Array(a) => {
            if ctx.strict {
                return Err(sql_err("2203A", "jsonpath member accessor can only be applied to an object"));
            }
            for i in 0..a.n {
                member(&Item::Jsonb(a.get(i).to_jsonb()), key, ctx, out)?;
            }
        }
        _ => {
            if ctx.strict {
                return Err(sql_err("2203A", "jsonpath member accessor can only be applied to an object"));
            }
        }
    }
    Ok(())
}

fn any_member(v: &Item, ctx: &Ctx, out: &mut Seq) -> Result<()> {
    let Some(j) = as_jsonb(v) else {
        if ctx.strict {
            return Err(sql_err("2203C", "jsonpath wildcard member accessor can only be applied to an object"));
        }
        return Ok(());
    };
    match j.root().kind() {
        Kind::Object(o) => {
            for i in 0..o.n {
                out.push(Item::Jsonb(o.value(i).to_jsonb()));
            }
        }
        Kind::Array(a) => {
            if ctx.strict {
                return Err(sql_err("2203C", "jsonpath wildcard member accessor can only be applied to an object"));
            }
            for i in 0..a.n {
                any_member(&Item::Jsonb(a.get(i).to_jsonb()), ctx, out)?;
            }
        }
        _ => {
            if ctx.strict {
                return Err(sql_err("2203C", "jsonpath wildcard member accessor can only be applied to an object"));
            }
        }
    }
    Ok(())
}

fn index_of(idx: &Expr, cur: &[Item], len: i64, ctx: &Ctx) -> Result<i64> {
    let sub = Ctx {
        root: ctx.root.clone(),
        vars: ctx.vars,
        strict: ctx.strict,
        silent: ctx.silent,
        tz: ctx.tz,
        last: Some(len - 1),
        next_id: ctx.next_id,
        failed: ctx.failed,
    };
    let mut seq = Vec::new();
    eval_expr(idx, cur, &sub, &mut seq)?;
    let v = one(seq, &sub)?;
    let n = num(&v).ok_or_else(|| sql_err("22033", "jsonpath array subscript is not a single numeric value"))?;
    // PostgreSQL obcina część ułamkową (w stronę zera)
    let t = if n.is_negative() { ceiling(n) } else { floor(n) };
    t.to_i64().ok_or_else(|| sql_err("22033", "jsonpath array subscript is out of bounds"))
}

/// Elementy tablicy; w lax skalar jest traktowany jak tablica jednoelementowa (`jspAutoWrap`).
fn array_elems(v: &Item, ctx: &Ctx, wildcard: bool) -> Result<Vec<Item>> {
    if let Some(j) = as_jsonb(v)
        && let Kind::Array(a) = j.root().kind()
    {
        return Ok((0..a.n).map(|i| Item::Jsonb(a.get(i).to_jsonb())).collect());
    }
    if ctx.strict {
        let msg = if wildcard {
            "jsonpath wildcard array accessor can only be applied to an array"
        } else {
            "jsonpath array accessor can only be applied to an array"
        };
        return Err(sql_err("22039", msg));
    }
    Ok(vec![v.clone()])
}

fn subscript(v: &Item, idx: &Expr, cur: &[Item], ctx: &Ctx, out: &mut Seq) -> Result<()> {
    let elems = array_elems(v, ctx, false)?;
    let size = elems.len() as i64;
    let i = index_of(idx, cur, size, ctx)?;
    if i < 0 || i >= size {
        if ctx.strict {
            return Err(sql_err("22033", "jsonpath array subscript is out of bounds"));
        }
        return Ok(());
    }
    out.push(elems[i as usize].clone());
    Ok(())
}

fn range(v: &Item, lo: &Expr, hi: &Expr, cur: &[Item], ctx: &Ctx, out: &mut Seq) -> Result<()> {
    let elems = array_elems(v, ctx, false)?;
    let size = elems.len() as i64;
    let l = index_of(lo, cur, size, ctx)?;
    let h = index_of(hi, cur, size, ctx)?;
    if ctx.strict && (l < 0 || l > h || h >= size) {
        return Err(sql_err("22033", "jsonpath array subscript is out of bounds"));
    }
    // lax: zakres jest przycinany do granic tablicy
    let l = l.max(0);
    let h = h.min(size - 1);
    for i in l..=h {
        out.push(elems[i as usize].clone());
    }
    Ok(())
}

fn any_subscript(v: &Item, ctx: &Ctx, out: &mut Seq) -> Result<()> {
    out.extend(array_elems(v, ctx, true)?);
    Ok(())
}

fn method(v: &Item, m: Method, args: &[Expr], ctx: &Ctx, out: &mut Seq) -> Result<()> {
    let j = as_jsonb(v);
    match m {
        Method::Type => {
            let name = match (v, &j) {
                (Item::Moment(m), _) => datetime::type_name(*m),
                (_, Some(j)) => j.root().type_name(),
                _ => "unknown",
            };
            out.push(Item::Jsonb(Tree::String(name.into()).encode()));
        }
        Method::Size => match j.as_ref().map(|j| j.root().kind()) {
            Some(Kind::Array(a)) => out.push(Item::Jsonb(Jsonb::parse(&a.n.to_string()).unwrap())),
            _ if !ctx.strict => out.push(Item::Jsonb(Jsonb::parse("1").unwrap())),
            _ => return Err(ctx.err("size requires array".into())),
        },
        Method::Floor | Method::Ceiling | Method::Abs => {
            let n = num(v).ok_or_else(|| ctx.err("method requires a numeric value".into()))?;
            let n = match m {
                Method::Floor => floor(n),
                Method::Ceiling => ceiling(n),
                Method::Abs => n.abs(),
                _ => unreachable!(),
            };
            out.push(jsonb_num(n));
        }
        Method::Number => {
            let n = num(v).or_else(|| text_of(v).and_then(|s| s.trim().parse::<Numeric>().ok()));
            let n = n.ok_or_else(|| ctx.err("method requires a numeric value".into()))?;
            out.push(jsonb_num(n));
        }
        Method::Double => {
            let d = match num(v) {
                Some(n) => n.to_f64(),
                None => text_of(v)
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .ok_or_else(|| ctx.err("method requires a numeric value".into()))?,
            };
            if !d.is_finite() {
                return Err(sql_err("22003", "numeric value out of range for double precision"));
            }
            let n = Numeric::from_f64(d).map_err(|_| sql_err("22003", "numeric value out of range for double precision"))?;
            out.push(jsonb_num(n));
        }
        Method::String => match text_of(v) {
            Some(s) => out.push(Item::Jsonb(Tree::String(s).encode())),
            None => match (v, j.as_ref().map(|j| j.root())) {
                (Item::Moment(_), _) => out.push(Item::Jsonb(item_jsonb(v.clone()))),
                (_, Some(node)) if matches!(node.kind(), Kind::Number(_) | Kind::Bool(_)) => out.push(Item::Jsonb(Tree::String(node.text()).encode())),
                _ => return Err(ctx.err("string method requires a scalar".into())),
            },
        },
        Method::Boolean => {
            let b = match v {
                Item::Boolean(b) => Some(*b),
                Item::Jsonb(j) => match j.root().kind() {
                    Kind::Bool(b) => Some(b),
                    _ => None,
                },
                _ => None,
            };
            let b = b.or_else(|| {
                text_of(v).and_then(|s| match s.to_ascii_lowercase().as_str() {
                    "true" | "yes" | "on" | "1" => Some(true),
                    "false" | "no" | "off" | "0" => Some(false),
                    _ => None,
                })
            });
            match b {
                Some(b) => out.push(Item::Boolean(b)),
                None => return Err(ctx.err("boolean method requires a boolean or string".into())),
            }
        }
        Method::KeyValue => match j.as_ref().map(|j| j.root().kind()) {
            Some(Kind::Object(o)) => {
                let obj_id = ctx.next_id.get();
                ctx.next_id.set(obj_id + 1);
                for i in 0..o.n {
                    let pairs = vec![
                        ("key".to_string(), Tree::String(o.key(i).into())),
                        ("value".to_string(), o.value(i).to_tree()),
                        ("id".to_string(), Tree::Number(Numeric::from(obj_id))),
                    ];
                    out.push(Item::Jsonb(Tree::object(pairs).encode()));
                }
            }
            _ => return Err(ctx.err("keyvalue requires object".into())),
        },
        Method::Datetime | Method::Date | Method::Time | Method::TimeTz | Method::Timestamp | Method::TimestampTz => {
            let text = text_of(v).ok_or_else(|| {
                sql_err("22031", format!("jsonpath item method .{}() can only be applied to a string", m.name()))
            })?;
            let arg = args.first().and_then(|a| if let Expr::Lit(l) = a { Some(l) } else { None });
            out.push(Item::Moment(datetime::convert(&text, m, arg, ctx)?));
        }
    }
    Ok(())
}

/// floor/ceiling dokładnie na numeric: round(0) i korekta o 1 (jak PostgreSQL).
fn floor(n: Numeric) -> Numeric {
    if n.scale() == 0 {
        return n;
    }
    let r = n.round(0).unwrap_or_else(|_| n.clone());
    if r.cmp(&n) == std::cmp::Ordering::Greater { r.add(&Numeric::from(-1i64)).unwrap_or(r) } else { r }
}

fn ceiling(n: Numeric) -> Numeric {
    if n.scale() == 0 {
        return n;
    }
    let r = n.round(0).unwrap_or_else(|_| n.clone());
    if r.cmp(&n) == std::cmp::Ordering::Less { r.add(&Numeric::from(1i64)).unwrap_or(r) } else { r }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Postać kanoniczna jak `jsonpath_out` w PostgreSQL (klucze i zmienne zawsze cytowane).
    #[test]
    fn canonical_output() {
        for (input, want) in [
            ("$.a[*]", "$.\"a\"[*]"),
            ("lax $.a", "$.\"a\""),
            ("strict $.a", "strict $.\"a\""),
            (r#"$."a b""#, r#"$."a b""#),
            ("$.a ? (@ > 1 && @ < 3)", "$.\"a\"?(@ > 1 && @ < 3)"),
            ("$ ? (!(@ > 1 && @ < 3))", "$?(!(@ > 1 && @ < 3))"),
            ("$.a[1 to last]", "$.\"a\"[1 to last]"),
            ("$.a ? (@ like_regex \"^x\" flag \"i\")", "$.\"a\"?(@ like_regex \"^x\" flag \"i\")"),
            ("$.a ? (exists (@.b))", "$.\"a\"?(exists (@.\"b\"))"),
            ("$.*[*]", "$.*[*]"),
            ("$.a.**", "$.\"a\".**"),
            ("$ + 1", "($ + 1)"),
            ("-$[0]", "(-$[0])"),
            ("$x", "$\"x\""),
            ("($.a > 1) is unknown", "($.\"a\" > 1) is unknown"),
        ] {
            let p = parse(input).unwrap_or_else(|e| panic!("{input}: {e}"));
            assert_eq!(to_string(&p), want, "{input}");
        }
    }

    #[test]
    fn syntax_errors() {
        for bad in ["$.", "$.a[", "$.a ? (@ >)", "strict", "$.a ? (@ > 1", "", "@ is unknown", "!@"] {
            assert!(parse(bad).is_err(), "{bad} powinno być błędem składni");
        }
        // klucze będące słowami kluczowymi są dozwolone (jak w PG)
        for ok in ["$.true", "$.last", "$.strict", "$1", "$.\"x\""] {
            assert!(parse(ok).is_ok(), "{ok} powinno być poprawne");
        }
    }
}
