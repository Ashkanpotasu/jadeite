//! Lexer: dzieli tekst SQL na tokeny (słowa, liczby, napisy, operatory).

use crate::error::{Result, sql_err_at};

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    /// Słowo bez cudzysłowów, zamienione na małe litery (nazwa albo słowo kluczowe).
    Word(String),
    /// Nazwa w cudzysłowach – wielkość liter zachowana, nigdy nie jest słowem kluczowym.
    Quoted(String),
    Number(String),
    String(String),
    /// Stała bitowa `B'101'` / `X'1F'`: tekst z przedrostkiem `b`/`x` (tak czyta go `bit_in`).
    BitString(String),
    /// `$1` → 1
    Param(usize),
    Op(&'static str),
    /// Operator, którego nie znamy, czyli może być tylko operatorem użytkownika.
    Symbol(String),
    Eof,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    /// Zakres bajtów w tekście SQL.
    pub pos: usize,
    pub end: usize,
}

/// Znaki, z których PostgreSQL buduje operatory.
const OP_CHARS: &[u8] = b"+-*/<>=~!@#%^&|`?";
const KNOWN_OPS: &[&str] = &[
    "+", "-", "*", "/", "%", "=", "<", ">", "<=", ">=", "<>", "!=", "||", "->", "->>", "#>", "#>>", "@>", "<@", "?", "?|",
    "?&", "#-", "@@", "@?", "&&", "<->", "!!", "&", "|", "#", "<<", ">>", "<#>", "<=>", "<+>", "<~>", "<%>", "~*", "!~", "!~*", "~",
    "^", "|/", "||/", "=>", "^@", "&<", "&>", "-|-", "<<=", ">>=", "~~", "~~*", "!~~", "!~~*",
];
const PUNCT: &[(u8, &str)] = &[(b'(', "("), (b')', ")"), (b',', ","), (b';', ";"), (b'.', "."), (b'[', "["), (b']', "]")];

/// Najdłuższa nazwa w bajtach; dłuższe są obcinane (jak w PostgreSQL).
const MAX_NAME: usize = 63;
const MAX_PARAMS: usize = 65_535;

pub fn tokenize(sql: &str) -> Result<Vec<Token>> {
    if let Some(i) = sql.find('\0') {
        return Err(sql_err_at("22021", "invalid byte sequence for encoding \"UTF8\": 0x00", i));
    }
    let mut lx = Lexer { sql, b: sql.as_bytes(), i: 0 };
    let mut out = Vec::new();
    loop {
        lx.skip_blank()?;
        let pos = lx.i;
        let tok = lx.next()?;
        let done = tok == Tok::Eof;
        out.push(Token { tok, pos, end: lx.i });
        if done {
            return Ok(out);
        }
    }
}

/// Podstawa liczby zapisanej jako `0x...`, `0o...` albo `0b...`.
fn radix(c: u8) -> Option<u32> {
    match c | 0x20 {
        b'x' => Some(16),
        b'o' => Some(8),
        b'b' => Some(2),
        _ => None,
    }
}

/// `0x1F`, `0o17`, `0b101` (też z `_` między cyframi) i `1_000` jako zwykłe cyfry dziesiętne; `None` = to nie jest taki zapis.
pub fn plain_number(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let base = if b.first() == Some(&b'0') { b.get(1).and_then(|c| radix(*c)) } else { None };
    let digits = if base.is_some() { &b[2..] } else { b };
    // `_` musi stać przed cyfrą, a w zapisie dziesiętnym także za cyfrą
    let digit = |c: u8| (c as char).to_digit(base.unwrap_or(10));
    let valid = digits.iter().enumerate().all(|(i, &c)| match c {
        b'_' => digits.get(i + 1).is_some_and(|n| digit(*n).is_some()) && (i > 0 || base.is_some()),
        c => digit(c).is_some(),
    });
    // więcej cyfr nie zmieści się w `numeric`, a przeliczanie trwa kwadratowo
    if digits.is_empty() || digits.len() > 1 << 19 || !valid {
        return None;
    }
    let Some(base) = base else { return Some(s.replace('_', "")) };
    // liczba dowolnej długości: grupy po 9 cyfr dziesiętnych, od najmłodszej
    let mut groups = vec![0u32];
    let digits: Vec<u32> = digits.iter().filter_map(|c| digit(*c)).collect();
    // po 7 cyfr naraz: mnożnik i reszta mieszczą się w 28 bitach
    for part in digits.chunks(7) {
        let (mut carry, power) = part.iter().fold((0, 1), |(n, p), d| (n * u64::from(base) + u64::from(*d), p * u64::from(base)));
        for g in &mut groups {
            let n = u64::from(*g) * power + carry;
            (*g, carry) = ((n % 1_000_000_000) as u32, n / 1_000_000_000);
        }
        if carry > 0 {
            groups.push(carry as u32);
        }
    }
    let mut out = groups.pop().unwrap_or(0).to_string();
    groups.iter().rev().for_each(|g| out.push_str(&format!("{g:09}")));
    Some(out)
}

struct Lexer<'a> {
    sql: &'a str,
    b: &'a [u8],
    i: usize,
}

fn is_word_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}

fn is_word(c: u8) -> bool {
    is_word_start(c) || c.is_ascii_digit() || c == b'$'
}

fn truncate_name(mut s: String) -> String {
    s.truncate(s.floor_char_boundary(MAX_NAME));
    s
}

/// Czy napis jest poprawną nazwą operatora?
pub fn is_operator(s: &str) -> bool {
    s != "=>" && matches!(tokenize(s).as_deref(), Ok([Token { tok: Tok::Op(_) | Tok::Symbol(_), pos: 0, end }, _]) if *end == s.len() && s.bytes().all(|c| OP_CHARS.contains(&c)))
}

impl Lexer<'_> {
    fn peek(&self, n: usize) -> u8 {
        self.b.get(self.i + n).copied().unwrap_or(0)
    }

    fn take_while(&mut self, f: impl Fn(u8) -> bool) {
        while self.i < self.b.len() && f(self.b[self.i]) {
            self.i += 1;
        }
    }

    /// Białe znaki i komentarze (`--` oraz zagnieżdżalne `/* */`).
    fn skip_blank(&mut self) -> Result<()> {
        loop {
            self.take_while(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C));
            if self.peek(0) == b'-' && self.peek(1) == b'-' {
                self.take_while(|c| c != b'\n' && c != b'\r');
            } else if self.peek(0) == b'/' && self.peek(1) == b'*' {
                let start = self.i;
                let mut depth = 0usize;
                loop {
                    match (self.peek(0), self.peek(1)) {
                        (b'/', b'*') => (depth, self.i) = (depth + 1, self.i + 2),
                        (b'*', b'/') => (depth, self.i) = (depth - 1, self.i + 2),
                        _ if self.i >= self.b.len() => {
                            return Err(sql_err_at("42601", "unterminated /* comment", start));
                        }
                        _ => self.i += 1,
                    }
                    if depth == 0 {
                        break;
                    }
                }
            } else {
                return Ok(());
            }
        }
    }

    fn next(&mut self) -> Result<Tok> {
        let pos = self.i;
        let c = self.peek(0);
        if self.i >= self.b.len() {
            return Ok(Tok::Eof);
        }
        if matches!(c, b'e' | b'E') && self.peek(1) == b'\'' {
            self.i += 1;
            return self.string(pos, true);
        }
        if matches!(c, b'b' | b'B' | b'x' | b'X') && self.peek(1) == b'\'' {
            self.i += 1;
            let Tok::String(s) = self.string(pos, false)? else { unreachable!("string token") };
            return Ok(Tok::BitString(format!("{}{s}", (c as char).to_ascii_lowercase())));
        }
        if is_word_start(c) {
            self.take_while(is_word);
            return Ok(Tok::Word(truncate_name(self.sql[pos..self.i].to_ascii_lowercase())));
        }
        if c == b'.' && self.peek(1) == b'.' {
            // zakres w pętli PL/pgSQL: `1..10`
            self.i += 2;
            return Ok(Tok::Op(".."));
        }
        if c.is_ascii_digit() || (c == b'.' && self.peek(1).is_ascii_digit()) {
            return self.number(pos);
        }
        if c == b'\'' {
            return self.string(pos, false);
        }
        if c == b'"' {
            let name = self.delimited(b'"', "unterminated quoted identifier")?;
            if name.is_empty() {
                return Err(sql_err_at("42601", "zero-length delimited identifier", pos));
            }
            return Ok(Tok::Quoted(truncate_name(name)));
        }
        if c == b'$' && self.peek(1).is_ascii_digit() {
            self.i += 1;
            self.take_while(|c| c.is_ascii_digit());
            return match self.sql[pos + 1..self.i].parse() {
                Ok(n @ 1..=MAX_PARAMS) if !is_word(self.peek(0)) => Ok(Tok::Param(n)),
                _ => Err(sql_err_at("42P02", format!("there is no parameter {}", &self.sql[pos..self.i]), pos)),
            };
        }
        if c == b'$'
            && let Some(end) = self.dollar_tag()
        {
            return self.dollar_string(pos, end);
        }
        if let Some(&(_, op)) = PUNCT.iter().find(|p| p.0 == c) {
            self.i += 1;
            return Ok(Tok::Op(op));
        }
        if c == b':' && self.peek(1) == b':' {
            self.i += 2;
            return Ok(Tok::Op("::"));
        }
        if c == b':' && self.peek(1) == b'=' {
            // starszy zapis argumentu z nazwą: `f(x := 1)`
            self.i += 2;
            return Ok(Tok::Op("=>"));
        }
        if c == b':' {
            // granica wycinka tablicy: `a[1:2]`
            self.i += 1;
            return Ok(Tok::Op(":"));
        }
        if OP_CHARS.contains(&c) {
            return self.operator(pos);
        }
        let ch = self.sql[pos..].chars().next().unwrap_or(' ');
        Err(sql_err_at("42601", format!("syntax error at or near \"{ch}\""), pos))
    }

    fn operator(&mut self, pos: usize) -> Result<Tok> {
        while OP_CHARS.contains(&self.peek(0)) {
            // komentarz kończy operator
            if self.i > pos && matches!((self.peek(0), self.peek(1)), (b'-', b'-') | (b'/', b'*')) {
                break;
            }
            self.i += 1;
        }
        // Reguła PostgreSQL: `a=-1` to `=` i `-`, bo operator bez znaków ~!@#%^&|`? nie kończy się +/-.
        while self.i - pos > 1
            && matches!(self.b[self.i - 1], b'+' | b'-')
            && !self.b[pos..self.i].iter().any(|c| b"~!@#%^&|`?".contains(c))
        {
            self.i -= 1;
        }
        let text = &self.sql[pos..self.i];
        match KNOWN_OPS.iter().find(|o| **o == text) {
            Some(&"!=") => Ok(Tok::Op("<>")),
            Some(op) => Ok(Tok::Op(op)),
            None if text.len() > MAX_NAME => Err(sql_err_at("42601", "operator too long", pos)),
            None => Ok(Tok::Symbol(text.to_string())),
        }
    }

    fn number(&mut self, pos: usize) -> Result<Tok> {
        if self.peek(0) == b'0' && radix(self.peek(1)).is_some() {
            self.take_while(is_word);
            let text = &self.sql[pos..self.i];
            let what = match self.b[pos + 1] | 0x20 {
                b'x' => "hexadecimal",
                b'o' => "octal",
                _ => "binary",
            };
            return plain_number(text).map(Tok::Number).ok_or_else(|| {
                let bare = !text[2..].bytes().any(|c| c.is_ascii_digit() || c.is_ascii_hexdigit());
                let msg = match bare {
                    true => format!("invalid {what} integer at or near \"{text}\""),
                    false => format!("trailing junk after numeric literal at or near \"{text}\""),
                };
                sql_err_at("42601", msg, pos)
            });
        }
        self.decimal_digits();
        if self.peek(0) == b'.' && self.peek(1) != b'.' {
            self.i += 1;
            self.decimal_digits();
        }
        if matches!(self.peek(0), b'e' | b'E') {
            let sign = usize::from(matches!(self.peek(1), b'+' | b'-'));
            if self.peek(1 + sign).is_ascii_digit() {
                self.i += 1 + sign;
                self.decimal_digits();
            }
        }
        if is_word(self.peek(0)) {
            self.take_while(is_word);
            let text = &self.sql[pos..self.i];
            return Err(sql_err_at("42601", format!("trailing junk after numeric literal at or near \"{text}\""), pos));
        }
        Ok(Tok::Number(self.sql[pos..self.i].replace('_', "")))
    }

    /// Cyfry, między którymi może stać pojedyncze `_` (`1_000`).
    fn decimal_digits(&mut self) {
        while self.peek(0).is_ascii_digit() || self.peek(0) == b'_' && self.b[self.i - 1].is_ascii_digit() && self.peek(1).is_ascii_digit() {
            self.i += 1;
        }
    }

    /// Koniec znacznika `$$` albo `$nazwa$` zaczynającego się w tym miejscu.
    fn dollar_tag(&self) -> Option<usize> {
        let tag = self.b[self.i + 1..].iter().take_while(|&&c| is_word(c) && c != b'$').count();
        let end = self.i + 1 + tag;
        let valid = tag == 0 || is_word_start(self.b[self.i + 1]);
        (valid && self.b.get(end) == Some(&b'$')).then_some(end + 1)
    }

    /// Napis w dolarach: wszystko do takiego samego znacznika, bez żadnych sekwencji specjalnych.
    fn dollar_string(&mut self, pos: usize, start: usize) -> Result<Tok> {
        let tag = &self.sql[pos..start];
        let Some(len) = self.sql[start..].find(tag) else {
            return Err(sql_err_at("42601", "unterminated dollar-quoted string", pos));
        };
        self.i = start + len + tag.len();
        Ok(Tok::String(self.sql[start..start + len].to_string()))
    }

    /// Tekst między znakami `q`; podwojony znak oznacza jeden.
    fn delimited(&mut self, q: u8, unterminated: &str) -> Result<String> {
        let start = self.i;
        self.i += 1;
        let mut out = String::new();
        loop {
            let from = self.i;
            self.take_while(|c| c != q);
            out.push_str(&self.sql[from..self.i]);
            if self.i >= self.b.len() {
                return Err(sql_err_at("42601", unterminated, start));
            }
            self.i += 1;
            if self.peek(0) == q {
                out.push(q as char);
                self.i += 1;
            } else if q != b'\'' || !self.is_continued() {
                return Ok(out);
            }
        }
    }

    /// Czy napis ma dalszy ciąg w następnej linii (`'abc'`, nowa linia, `'def'`)? Tak każe standard SQL. Staje za apostrofem, który go zaczyna.
    fn is_continued(&mut self) -> bool {
        let (mut at, mut new_line) = (self.i, false);
        loop {
            match self.b.get(at) {
                Some(b'\n' | b'\r') => new_line = true,
                Some(b' ' | b'\t' | b'\x0B' | b'\x0C') => {}
                Some(b'-') if self.b.get(at + 1) == Some(&b'-') => {
                    at = self.b[at..].iter().position(|b| matches!(b, b'\n' | b'\r')).map_or(self.b.len(), |n| at + n);
                    continue;
                }
                Some(b'\'') if new_line => {
                    self.i = at + 1;
                    return true;
                }
                _ => return false,
            }
            at += 1;
        }
    }

    /// `'...'` albo `E'...'` (z sekwencjami `\n`, `\t`, `\\`, `\'`, `\xHH` < 80, `\uXXXX`).
    fn string(&mut self, pos: usize, escapes: bool) -> Result<Tok> {
        if !escapes {
            return self.delimited(b'\'', "unterminated quoted string").map(Tok::String);
        }
        self.i += 1;
        let mut out = String::new();
        loop {
            let from = self.i;
            self.take_while(|c| c != b'\'' && c != b'\\');
            out.push_str(&self.sql[from..self.i]);
            match (self.peek(0), self.peek(1)) {
                (b'\'', b'\'') => {
                    out.push('\'');
                    self.i += 2;
                }
                (b'\'', _) => {
                    self.i += 1;
                    if !self.is_continued() {
                        return Ok(Tok::String(out));
                    }
                }
                (b'\\', _) if self.i + 1 < self.b.len() => {
                    self.i += 1;
                    out.push(self.escape()?);
                }
                _ => return Err(sql_err_at("42601", "unterminated quoted string", pos)),
            }
        }
    }

    /// Znak po `\`.
    fn escape(&mut self) -> Result<char> {
        let at = self.i;
        let c = self.sql[at..].chars().next().unwrap_or('\\');
        self.i += c.len_utf8();
        let code = match c {
            'n' => return Ok('\n'),
            't' => return Ok('\t'),
            'r' => return Ok('\r'),
            'b' => return Ok('\x08'),
            'f' => return Ok('\x0C'),
            'x' if self.peek(0).is_ascii_hexdigit() => self.digits(16, 2),
            'u' => self.fixed_hex(4),
            'U' => self.fixed_hex(8),
            '0'..='7' => {
                self.i = at;
                self.digits(8, 3)
            }
            other => return Ok(other),
        };
        // \x80 i wyżej to surowe bajty UTF-8 – tu tylko pełne znaki przez \u
        let limit = if matches!(c, 'u' | 'U') { u32::MAX } else { 0x7F };
        code.filter(|&n| n != 0 && n <= limit)
            .and_then(char::from_u32)
            .ok_or_else(|| sql_err_at("22025", "invalid escape value in string literal", at - 1))
    }

    fn digits(&mut self, radix: u32, max: usize) -> Option<u32> {
        let start = self.i;
        while self.i - start < max && (self.peek(0) as char).is_digit(radix) {
            self.i += 1;
        }
        u32::from_str_radix(&self.sql[start..self.i], radix).ok()
    }

    fn fixed_hex(&mut self, n: usize) -> Option<u32> {
        let start = self.i;
        self.digits(16, n).filter(|_| self.i - start == n)
    }
}
