//! Parser ścieżek `jsonpath`: tekst → tokeny → [`Path`]. Składnia i podział na tokeny jak w PostgreSQL.

use super::super::numeric::Numeric;
use super::super::regex;
use super::{Bin, Expr, LEAVES, Lit, Method, Path, RegexFlags, Step, Un, is_predicate};
use crate::error::{Error, Result, sql_err};

/// Limit głębokości i długości łańcuchów w ścieżce (chroni przed przepełnieniem stosu także w debug i na wątkach JVM).
const MAX_DEPTH: usize = 64;

fn depth_err() -> Error {
    sql_err("54001", "stack depth limit exceeded")
}

fn near(msg: &str, text: &str) -> Error {
    sql_err("42601", format!("{msg} at or near \"{text}\" of jsonpath input"))
}

fn at_end(msg: &str) -> Error {
    sql_err("42601", format!("{msg} at end of jsonpath input"))
}

// ---------------------------------------------------------------- tokeny

#[derive(Debug, PartialEq)]
enum Token {
    /// Słowo bez cudzysłowu: klucz, słowo kluczowe albo nazwa metody.
    Word(String),
    Str(String),
    Var(String),
    Int(Numeric),
    Num(Numeric),
    Op(&'static str),
}

struct Lexer<'a> {
    chars: &'a [char],
    i: usize,
}

const OPERATORS: [&str; 30] = [
    "&&", "||", "**", "<=", "==", "<>", "!=", ">=", "?", "%", "$", ".", "[", "]", "{", "}", "(", ")", "|", "&", "!", "=", "<", ">", "@", "#", ",", "*",
    ":", "-",
];

fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}')
}

/// Znak, z którego może się składać słowo: wszystko poza znakami specjalnymi, odstępami, `\` i `"`.
fn is_other(c: char) -> bool {
    !is_blank(c) && !"?%$.[]{}()|&!=<>@#,*:-+/\\\"".contains(c)
}

impl Lexer<'_> {
    fn at(&self, i: usize) -> Option<char> {
        self.chars.get(i).copied()
    }

    fn starts(&self, s: &str) -> bool {
        s.chars().enumerate().all(|(k, c)| self.at(self.i + k) == Some(c))
    }

    fn text(&self, from: usize, to: usize) -> String {
        self.chars[from..to.min(self.chars.len())].iter().collect()
    }

    /// Następny token albo `None` na końcu tekstu.
    fn next(&mut self) -> Result<Option<Token>> {
        loop {
            while self.at(self.i).is_some_and(is_blank) {
                self.i += 1;
            }
            if !self.starts("/*") {
                break;
            }
            self.i += 2;
            while !self.starts("*/") {
                if self.i >= self.chars.len() {
                    return Err(at_end("unexpected end of comment"));
                }
                self.i += 1;
            }
            self.i += 2;
        }
        let Some(c) = self.at(self.i) else { return Ok(None) };
        if c == '"' {
            return Ok(Some(Token::Str(self.quoted()?)));
        }
        if c == '$' {
            let next = self.at(self.i + 1);
            if next == Some('"') {
                self.i += 1;
                return Ok(Some(Token::Var(self.quoted()?)));
            }
            if next.is_some_and(is_other) {
                let start = self.i + 1;
                self.i = self.run(start);
                return Ok(Some(Token::Var(self.text(start, self.i))));
            }
        }
        if (c.is_ascii_digit() || c == '.')
            && let Some(number) = self.number()?
        {
            return Ok(Some(number));
        }
        if is_other(c) || c == '\\' {
            return self.word().map(Some);
        }
        if let Some(op) = OPERATORS.iter().chain(&["+", "/"]).find(|op| self.starts(op)) {
            self.i += op.len();
            return Ok(Some(Token::Op(op)));
        }
        Err(near("syntax error", &c.to_string()))
    }

    /// Koniec ciągu znaków słowa zaczynającego się w `i`.
    fn run(&self, mut i: usize) -> usize {
        while self.at(i).is_some_and(is_other) {
            i += 1;
        }
        i
    }

    /// Koniec ciągu cyfr; `_` może stać tylko między dwiema cyframi.
    fn digits(&self, mut i: usize, radix: u32) -> usize {
        let digit = |i: usize| self.at(i).is_some_and(|c| c.is_digit(radix));
        while digit(i) || (self.at(i) == Some('_') && digit(i + 1) && i > 0 && digit(i - 1)) {
            i += 1;
        }
        i
    }

    /// Liczba; `None`, gdy od tego miejsca zaczyna się kropka albo słowo. Wygrywa najdłuższe dopasowanie, jak w PostgreSQL.
    fn number(&mut self) -> Result<Option<Token>> {
        let start = self.i;
        let digit = |i: usize| self.at(i).is_some_and(|c| c.is_ascii_digit());
        let radix = match (self.at(start), self.at(start + 1)) {
            (Some('0'), Some('x' | 'X')) => 16,
            (Some('0'), Some('o' | 'O')) => 8,
            (Some('0'), Some('b' | 'B')) => 2,
            _ => 10,
        };
        if radix != 10 && self.at(start + 2).is_some_and(|c| c.is_digit(radix)) {
            let end = self.digits(start + 2, radix);
            if self.at(end).is_some_and(is_other) {
                return Ok(None);
            }
            self.i = end;
            let base = Numeric::from(i64::from(radix));
            let mut n = Numeric::from(0i64);
            for d in self.chars[start + 2..end].iter().filter_map(|c| c.to_digit(radix)) {
                n = n.mul(&base)?.add(&Numeric::from(i64::from(d)))?;
            }
            return Ok(Some(Token::Int(n)));
        }
        let mut end = match self.at(start) {
            Some('.') => start,
            Some('0') => start + 1,
            _ => self.digits(start, 10),
        };
        let mut whole = true;
        if self.at(end) == Some('.') && (end > start || digit(end + 1)) {
            whole = false;
            end = if digit(end + 1) { self.digits(end + 1, 10) } else { end + 1 };
        }
        if end == start {
            return Ok(None); // sama kropka
        }
        if matches!(self.at(end), Some('e' | 'E')) {
            let sign = usize::from(matches!(self.at(end + 1), Some('+' | '-')));
            if digit(end + 1 + sign) {
                whole = false;
                end = self.digits(end + 1 + sign, 10);
            } else if sign == 1 {
                return Err(near("invalid numeric literal", &self.text(start, end + 2)));
            }
        }
        if self.at(end).is_some_and(is_other) {
            // dłuższe słowo, np. `0755` po kropce, jest kluczem
            return if self.run(start) > end + 1 { Ok(None) } else { Err(near("trailing junk after numeric literal", &self.text(start, end + 1))) };
        }
        self.i = end;
        let n: Numeric = self.text(start, end).replace('_', "").parse()?;
        Ok(Some(if whole { Token::Int(n) } else { Token::Num(n) }))
    }

    fn word(&mut self) -> Result<Token> {
        let mut out = String::new();
        while let Some(c) = self.at(self.i) {
            if c == '\\' {
                self.escape(&mut out)?;
            } else if is_other(c) {
                out.push(c);
                self.i += 1;
            } else {
                break;
            }
        }
        Ok(Token::Word(out))
    }

    /// Napis w cudzysłowie; `i` stoi na pierwszym cudzysłowie.
    fn quoted(&mut self) -> Result<String> {
        self.i += 1;
        let mut out = String::new();
        loop {
            match self.at(self.i) {
                None => return Err(at_end("unterminated quoted string")),
                Some('"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some('\\') => self.escape(&mut out)?,
                Some(c) => {
                    out.push(c);
                    self.i += 1;
                }
            }
        }
    }

    /// Sekwencja po `\`. Nieznany znak po ukośniku oznacza sam siebie.
    fn escape(&mut self, out: &mut String) -> Result<()> {
        let start = self.i;
        self.i += 2;
        let Some(c) = self.at(start + 1) else { return Err(at_end("unexpected end after backslash")) };
        out.push(match c {
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'v' => '\u{b}',
            'x' => match (self.hex_digit(self.i), self.hex_digit(self.i + 1)) {
                (Some(a), Some(b)) => {
                    self.i += 2;
                    character(a * 16 + b)?
                }
                _ => return Err(near("invalid hexadecimal character sequence", &self.text(start, start + 2))),
            },
            'u' => self.unicode(start)?,
            c => c,
        });
        Ok(())
    }

    fn hex_digit(&self, i: usize) -> Option<u32> {
        self.at(i)?.to_digit(16)
    }

    /// `\uXXXX`, `\u{X...}` albo para zastępcza z dwóch takich sekwencji.
    fn unicode(&mut self, start: usize) -> Result<char> {
        let first = self.code_point(start)?;
        let pair = |text: &str| {
            let e = sql_err("22P02", "invalid input syntax for type jsonpath");
            Err(e.with_detail(text))
        };
        if !(0xD800..=0xDFFF).contains(&first) {
            return character(first);
        }
        if first >= 0xDC00 || !self.starts("\\u") {
            return pair("Unicode low surrogate must follow a high surrogate.");
        }
        let start = self.i;
        self.i += 2;
        match self.code_point(start)? {
            low @ 0xDC00..=0xDFFF => character(0x10000 + ((first - 0xD800) << 10) + (low - 0xDC00)),
            0xD800..=0xDBFF => pair("Unicode high surrogate must not follow a high surrogate."),
            _ => pair("Unicode low surrogate must follow a high surrogate."),
        }
    }

    fn code_point(&mut self, start: usize) -> Result<u32> {
        let braces = self.at(self.i) == Some('{');
        let from = self.i + usize::from(braces);
        let mut end = from;
        let mut code = 0;
        while end < from + if braces { 6 } else { 4 }
            && let Some(d) = self.hex_digit(end)
        {
            code = code * 16 + d;
            end += 1;
        }
        if (braces && (end == from || self.at(end) != Some('}'))) || (!braces && end != from + 4) {
            return Err(near("invalid Unicode escape sequence", &self.text(start, end)));
        }
        self.i = end + usize::from(braces);
        Ok(code)
    }
}

fn character(code: u32) -> Result<char> {
    if code == 0 {
        return Err(sql_err("22P05", "unsupported Unicode escape sequence").with_detail("\\u0000 cannot be converted to text."));
    }
    char::from_u32(code).ok_or_else(|| sql_err("42601", "invalid Unicode code point"))
}

// ---------------------------------------------------------------- gramatyka

struct Parser<'a> {
    chars: &'a [char],
    /// Token i jego miejsce w tekście.
    tokens: Vec<(Token, usize, usize)>,
    i: usize,
    depth: usize,
    /// Jesteśmy w filtrze: wolno użyć `@`.
    filters: usize,
    /// Jesteśmy w indeksie tablicy: wolno użyć `last`.
    subscripts: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.i).map(|t| &t.0)
    }

    fn is_op(&self, op: &str) -> bool {
        matches!(self.peek(), Some(Token::Op(o)) if *o == op)
    }

    fn eat(&mut self, op: &str) -> bool {
        let found = self.is_op(op);
        self.i += usize::from(found);
        found
    }

    fn expect(&mut self, op: &str) -> Result<()> {
        if self.eat(op) { Ok(()) } else { Err(self.unexpected()) }
    }

    /// Słowo kluczowe (wielkość liter bez znaczenia).
    fn eat_word(&mut self, word: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Word(w)) if w.eq_ignore_ascii_case(word));
        self.i += usize::from(found);
        found
    }

    fn unexpected(&self) -> Error {
        match self.tokens.get(self.i) {
            Some(&(_, from, to)) => near("syntax error", &self.chars[from..to].iter().collect::<String>()),
            None => at_end("syntax error"),
        }
    }

    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth >= MAX_DEPTH {
            return Err(depth_err());
        }
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        r
    }

    /// Długość łańcucha liczy się do głębokości, bo drzewo rośnie w lewo.
    fn chain(&self, length: &mut usize) -> Result<()> {
        *length += 1;
        if self.depth + *length > MAX_DEPTH { Err(depth_err()) } else { Ok(()) }
    }

    /// Warunek albo wartość.
    fn any(&mut self) -> Result<Expr> {
        self.nested(|p| p.or())
    }

    fn predicate(&mut self) -> Result<Expr> {
        let e = self.any()?;
        self.need(e, true)
    }

    fn value(&mut self) -> Result<Expr> {
        let e = self.any()?;
        self.need(e, false)
    }

    /// Warunek i wartość to w gramatyce dwie różne rzeczy: `(@ > 1) + 1` jest błędem.
    fn need(&self, e: Expr, predicate: bool) -> Result<Expr> {
        if is_predicate(&e) == predicate { Ok(e) } else { Err(self.unexpected()) }
    }

    fn or(&mut self) -> Result<Expr> {
        let (mut left, mut length) = (self.and()?, 0);
        while self.is_op("||") {
            left = self.need(left, true)?;
            self.i += 1;
            self.chain(&mut length)?;
            let right = self.and()?;
            left = Expr::Or(Box::new(left), Box::new(self.need(right, true)?));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Expr> {
        let (mut left, mut length) = (self.not()?, 0);
        while self.is_op("&&") {
            left = self.need(left, true)?;
            self.i += 1;
            self.chain(&mut length)?;
            let right = self.not()?;
            left = Expr::And(Box::new(left), Box::new(self.need(right, true)?));
        }
        Ok(left)
    }

    /// `!` dotyczy tylko warunku w nawiasach albo `exists (...)`.
    fn not(&mut self) -> Result<Expr> {
        if !self.eat("!") {
            return self.comparison();
        }
        let e = if self.eat("(") {
            let e = self.predicate()?;
            self.expect(")")?;
            e
        } else if self.eat_word("exists") {
            self.exists()?
        } else {
            return Err(self.unexpected());
        };
        Ok(Expr::Not(Box::new(e)))
    }

    fn exists(&mut self) -> Result<Expr> {
        self.expect("(")?;
        let e = self.value()?;
        self.expect(")")?;
        Ok(Expr::Exists(Box::new(e)))
    }

    fn comparison(&mut self) -> Result<Expr> {
        let left = self.additive()?;
        let op = match self.peek() {
            Some(Token::Op("==")) => Bin::Eq,
            Some(Token::Op("!=" | "<>")) => Bin::Ne,
            Some(Token::Op("<")) => Bin::Lt,
            Some(Token::Op("<=")) => Bin::Le,
            Some(Token::Op(">")) => Bin::Gt,
            Some(Token::Op(">=")) => Bin::Ge,
            Some(Token::Word(w)) if w.eq_ignore_ascii_case("starts") => {
                let left = self.need(left, false)?;
                self.i += 1;
                if !self.eat_word("with") {
                    return Err(self.unexpected());
                }
                let right = match self.peek() {
                    Some(Token::Str(s)) => Expr::Lit(Lit::Str(s.clone())),
                    Some(Token::Var(v)) => Expr::Var(v.clone()),
                    _ => return Err(self.unexpected()),
                };
                self.i += 1;
                return Ok(Expr::StartsWith(Box::new(left), Box::new(right)));
            }
            Some(Token::Word(w)) if w.eq_ignore_ascii_case("like_regex") => {
                let left = self.need(left, false)?;
                self.i += 1;
                return self.like_regex(left);
            }
            _ => return Ok(left),
        };
        let left = self.need(left, false)?;
        self.i += 1;
        let right = self.additive()?;
        Ok(Expr::Binary(op, Box::new(left), Box::new(self.need(right, false)?)))
    }

    fn string(&mut self) -> Result<String> {
        let Some(Token::Str(s)) = self.peek() else { return Err(self.unexpected()) };
        let s = s.clone();
        self.i += 1;
        Ok(s)
    }

    fn like_regex(&mut self, text: Expr) -> Result<Expr> {
        let pattern = self.string()?;
        let mut flags = RegexFlags::default();
        if self.eat_word("flag") {
            for c in self.string()?.chars() {
                match c {
                    'i' => flags.icase = true,
                    's' => flags.dotall = true,
                    'm' => flags.lines = true,
                    'x' => flags.spaces = true,
                    'q' => flags.quoted = true,
                    _ => {
                        let e = sql_err("42601", "invalid input syntax for type jsonpath");
                        return Err(e.with_detail(format!("Unrecognized flag character \"{c}\" in LIKE_REGEX predicate.")));
                    }
                }
            }
        }
        if flags.spaces && !flags.quoted {
            return Err(sql_err("0A000", "XQuery \"x\" flag (expanded regular expressions) is not implemented"));
        }
        // zły wzorzec jest błędem już przy czytaniu ścieżki
        let regex = regex::compile_with(&pattern, flags.engine())?;
        Ok(Expr::LikeRegex(Box::new(text), pattern, flags, Box::new(regex)))
    }

    fn arithmetic(&mut self, ops: &[(&str, Bin)], operand: fn(&mut Self) -> Result<Expr>) -> Result<Expr> {
        let (mut left, mut length) = (operand(self)?, 0);
        while let Some(&(_, op)) = ops.iter().find(|(text, _)| self.is_op(text)) {
            left = self.need(left, false)?;
            self.i += 1;
            self.chain(&mut length)?;
            let right = operand(self)?;
            left = Expr::Binary(op, Box::new(left), Box::new(self.need(right, false)?));
        }
        Ok(left)
    }

    fn additive(&mut self) -> Result<Expr> {
        self.arithmetic(&[("+", Bin::Add), ("-", Bin::Sub)], Self::multiplicative)
    }

    fn multiplicative(&mut self) -> Result<Expr> {
        self.arithmetic(&[("*", Bin::Mul), ("/", Bin::Div), ("%", Bin::Mod)], Self::unary)
    }

    fn unary(&mut self) -> Result<Expr> {
        let op = if self.eat("+") {
            Un::Plus
        } else if self.eat("-") {
            Un::Minus
        } else {
            return self.accessors();
        };
        let e = self.nested(Self::unary)?;
        Ok(match (op, self.need(e, false)?) {
            // znak przy samej liczbie staje się jej częścią
            (Un::Plus, Expr::Lit(Lit::Num(n))) => Expr::Lit(Lit::Num(n)),
            (Un::Minus, Expr::Lit(Lit::Num(n))) => Expr::Lit(Lit::Num(n.neg())),
            (op, e) => Expr::Unary(op, Box::new(e)),
        })
    }

    /// Początek ścieżki i kroki po nim.
    fn accessors(&mut self) -> Result<Expr> {
        let head = match self.peek() {
            Some(Token::Op("(")) => {
                self.i += 1;
                let e = self.any()?;
                self.expect(")")?;
                if is_predicate(&e) && self.eat_word("is") {
                    return if self.eat_word("unknown") { Ok(Expr::IsUnknown(Box::new(e))) } else { Err(self.unexpected()) };
                }
                e
            }
            Some(Token::Word(w)) if w.eq_ignore_ascii_case("exists") => {
                self.i += 1;
                return self.exists();
            }
            _ => self.primary()?,
        };
        let (head, mut steps) = match head {
            Expr::Path(head, steps) => (head, steps), // `($.a).b` to to samo co `$.a.b`
            e => (Box::new(e), Vec::new()),
        };
        while let Some(step) = self.step()? {
            steps.push(step);
            if self.depth + steps.len() > MAX_DEPTH {
                return Err(depth_err());
            }
        }
        Ok(if steps.is_empty() { *head } else { Expr::Path(head, steps) })
    }

    fn primary(&mut self) -> Result<Expr> {
        let e = match self.peek() {
            Some(Token::Op("$")) => Expr::Root,
            Some(Token::Op("@")) if self.filters > 0 => Expr::Current,
            Some(Token::Op("@")) => return Err(sql_err("42601", "@ is not allowed in root expressions")),
            Some(Token::Var(v)) => Expr::Var(v.clone()),
            Some(Token::Str(s)) => Expr::Lit(Lit::Str(s.clone())),
            Some(Token::Int(n) | Token::Num(n)) => Expr::Lit(Lit::Num(n.clone())),
            Some(Token::Word(w)) => match w.as_str() {
                "true" => Expr::Lit(Lit::Bool(true)),
                "false" => Expr::Lit(Lit::Bool(false)),
                "null" => Expr::Lit(Lit::Null),
                w if w.eq_ignore_ascii_case("last") && self.subscripts > 0 => Expr::Last,
                w if w.eq_ignore_ascii_case("last") => return Err(sql_err("42601", "LAST is allowed only in array subscripts")),
                _ => return Err(self.unexpected()),
            },
            _ => return Err(self.unexpected()),
        };
        self.i += 1;
        Ok(e)
    }

    fn step(&mut self) -> Result<Option<Step>> {
        if self.eat("[") {
            if self.eat("*") {
                self.expect("]")?;
                return Ok(Some(Step::AnyIndex));
            }
            self.subscripts += 1;
            let mut list = Vec::new();
            loop {
                let from = self.value()?;
                let to = if self.eat_word("to") { Some(self.value()?) } else { None };
                list.push((from, to));
                if !self.eat(",") {
                    break;
                }
            }
            self.subscripts -= 1;
            self.expect("]")?;
            return Ok(Some(Step::Index(list)));
        }
        if self.eat("?") {
            self.expect("(")?;
            self.filters += 1;
            let e = self.predicate()?;
            self.filters -= 1;
            self.expect(")")?;
            return Ok(Some(Step::Filter(Box::new(e))));
        }
        if !self.eat(".") {
            return Ok(None);
        }
        if self.eat("*") {
            return Ok(Some(Step::AnyMember));
        }
        if self.eat("**") {
            return self.levels().map(Some);
        }
        let key = match self.peek() {
            Some(Token::Str(s)) => {
                let key = s.clone();
                self.i += 1;
                return Ok(Some(Step::Member(key)));
            }
            Some(Token::Word(w)) => w.clone(),
            _ => return Err(self.unexpected()),
        };
        self.i += 1;
        if !self.is_op("(") {
            return Ok(Some(Step::Member(key)));
        }
        let method = Method::ALL.into_iter().find(|m| m.name().eq_ignore_ascii_case(&key)).ok_or_else(|| self.unexpected())?;
        self.i += 1;
        let args = self.arguments(method)?;
        self.expect(")")?;
        Ok(Some(Step::Method(method, args)))
    }

    /// Poziomy po `.**`: `{n}`, `{n to m}`, `{last}`. Bez nich – wszystkie.
    fn levels(&mut self) -> Result<Step> {
        if !self.eat("{") {
            return Ok(Step::Recursive(0, LEAVES));
        }
        let first = self.level()?;
        let last = if self.eat_word("to") { self.level()? } else { first };
        self.expect("}")?;
        Ok(Step::Recursive(first, last))
    }

    fn level(&mut self) -> Result<u32> {
        if self.eat_word("last") {
            return Ok(LEAVES);
        }
        let Some(Token::Int(n)) = self.peek() else { return Err(self.unexpected()) };
        let level = n.to_i64().and_then(|n| i32::try_from(n).ok()).and_then(|n| u32::try_from(n).ok());
        let level = level.ok_or_else(|| sql_err("22003", format!("value \"{n}\" is out of range for type integer")))?;
        self.i += 1;
        Ok(level)
    }

    fn arguments(&mut self, method: Method) -> Result<Vec<Lit>> {
        let mut args = Vec::new();
        match method {
            Method::Datetime | Method::Ltrim | Method::Rtrim | Method::Btrim if !self.is_op(")") => args.push(Lit::Str(self.string()?)),
            Method::Time | Method::TimeTz | Method::Timestamp | Method::TimestampTz if !self.is_op(")") => args.push(self.integer(false)?),
            Method::Decimal if !self.is_op(")") => {
                args.push(self.integer(true)?);
                while self.eat(",") {
                    args.push(self.integer(true)?);
                }
                if args.len() > 2 {
                    let e = sql_err("42601", "invalid input syntax for type jsonpath");
                    return Err(e.with_detail(".decimal() can only have an optional precision[,scale]."));
                }
            }
            Method::Replace => {
                args.push(Lit::Str(self.string()?));
                self.expect(",")?;
                args.push(Lit::Str(self.string()?));
            }
            Method::SplitPart => {
                args.push(Lit::Str(self.string()?));
                self.expect(",")?;
                args.push(self.integer(true)?);
            }
            _ => {}
        }
        Ok(args)
    }

    fn integer(&mut self, signed: bool) -> Result<Lit> {
        let minus = signed && self.eat("-");
        if signed && !minus {
            self.eat("+");
        }
        let Some(Token::Int(n)) = self.peek() else { return Err(self.unexpected()) };
        let n = if minus { n.clone().neg() } else { n.clone() };
        self.i += 1;
        Ok(Lit::Num(n))
    }
}

pub fn parse(text: &str) -> Result<Path> {
    let chars: Vec<char> = text.chars().collect();
    let mut lexer = Lexer { chars: &chars, i: 0 };
    let mut tokens: Vec<(Token, usize, usize)> = Vec::new();
    while let Some(token) = lexer.next()? {
        // `Lexer::next` pomija odstępy, więc początek to najdalej koniec poprzedniego tokenu
        let from = tokens.last().map_or(0, |t| t.2);
        let blank = chars[from..lexer.i].iter().take_while(|c| is_blank(**c)).count();
        tokens.push((token, from + blank, lexer.i));
    }
    if tokens.is_empty() {
        return Err(sql_err("22P02", format!("invalid input syntax for type jsonpath: \"{text}\"")));
    }
    let mut p = Parser { chars: &chars, tokens, i: 0, depth: 0, filters: 0, subscripts: 0 };
    let strict = p.eat_word("strict");
    if !strict {
        p.eat_word("lax");
    }
    let expr = p.any()?;
    if p.i != p.tokens.len() {
        return Err(p.unexpected());
    }
    Ok(Path { expr, strict })
}
