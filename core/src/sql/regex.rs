//! Silnik wyrażeń regularnych ARE jak w PostgreSQL (Henry Spencer), pisany od zera.
//!
//! Semantyka: dopasowanie **najdłuższe z możliwych na najwcześniejszej pozycji** (POSIX), przechwyty
//! wg kolejności preferencji (zachłanne najpierw). Obsługiwane: alternatywa, grupy (także `(?:...)`),
//! kwantyfikatory zachłanne i leniwe (`*?`, `{n,m}?`), klasy znaków z zakresami i klasami POSIX
//! (`[:alpha:]`), kotwice `^`/`$`, granice słów `\m`/`\M`/`\y`/`\Y`, `\A`/`\Z`, eskapy `\d`/`\s`/`\w`
//! i ich negacje, backreferencje `\1`–`\9`, lookahead `(?=...)`/`(?!...)` (lookbehind – PostgreSQL
//! też nie ma), opcje wstawione `(?i)`, `(?n)`, `(?q)`, `(?x)`, `(?w)`, prefiks `***:` (literał).
//!
//! Uwaga wydajnościowa: matcher jest backtrackujący (jak Perl), nie NFA jak Spencer – patologiczne
//! wzorce typu `(a*)*b` mogą być wolne; wyniki pozostają zgodne.

use crate::error::{Error, Result, sql_err};

const DUPMAX: u32 = 255;

fn err(detail: &str) -> Error {
    sql_err("2201B", format!("invalid regular expression: {detail}"))
}

#[derive(Clone, Copy, Default)]
pub struct Flags {
    pub icase: bool,
    /// `(?n)`: `.` i `[^...]` bez nowej linii, `^`/`$` na granicach linii
    pub newline: bool,
    /// `(?w)`: `^`/`$` na granicach linii, ale `.` z nową linią
    pub weird: bool,
    /// `(?x)`: białe znaki i komentarze `#` pomijane
    pub extended: bool,
    /// `(?q)`: reszta literałem
    pub quoted: bool,
}

impl Flags {
    fn line_anchors(self) -> bool {
        self.newline || self.weird
    }
    fn dot_matches_newline(self) -> bool {
        !self.newline
    }
}

#[derive(Debug, Clone)]
enum Node {
    Empty,
    Char(char),
    Any,
    Class { neg: bool, items: Vec<ClassItem> },
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat { node: Box<Node>, min: u32, max: Option<u32>, greedy: bool },
    Group { n: Option<usize>, node: Box<Node> },
    Backref(usize),
    Look { neg: bool, node: Box<Node> },
    /// `^` (start), `$` (koniec), `\A`, `\Z`
    Anchor { start: bool, string_only: bool },
    /// `\m` początek słowa, `\M` koniec, `\y` granica, `\Y` nie-granica
    Word { kind: WordKind, neg: bool },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum WordKind {
    Start,
    End,
    Both,
}

#[derive(Debug, Clone)]
enum ClassItem {
    Ch(char),
    Range(char, char),
    /// klasy POSIX i eskapy `\d`/`\s`/`\w` (negowane przez `neg` klasy albo osobno)
    Set { kind: SetKind, neg: bool },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum SetKind {
    Alpha,
    Digit,
    Alnum,
    Space,
    Upper,
    Lower,
    Punct,
    Print,
    Graph,
    Cntrl,
    Xdigit,
    Blank,
    Word,
    D,
    S,
    W,
}

impl SetKind {
    fn contains(self, c: char) -> bool {
        match self {
            SetKind::Alpha => c.is_ascii_alphabetic(),
            SetKind::Digit | SetKind::D => c.is_ascii_digit(),
            SetKind::Alnum => c.is_ascii_alphanumeric(),
            SetKind::Space => matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}'),
            SetKind::Upper => c.is_ascii_uppercase(),
            SetKind::Lower => c.is_ascii_lowercase(),
            SetKind::Punct => c.is_ascii_punctuation(),
            SetKind::Print => c.is_ascii_graphic() || c == ' ',
            SetKind::Graph => c.is_ascii_graphic(),
            SetKind::Cntrl => c.is_ascii_control(),
            SetKind::Xdigit => c.is_ascii_hexdigit(),
            SetKind::Blank => matches!(c, ' ' | '\t'),
            SetKind::Word | SetKind::W => c.is_ascii_alphanumeric() || c == '_',
            SetKind::S => matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}'),
        }
    }
}

fn fold(c: char, icase: bool) -> char {
    if icase { c.to_ascii_lowercase() } else { c }
}

fn class_contains(items: &[ClassItem], neg: bool, c: char, flags: Flags) -> bool {
    let hit = items.iter().any(|it| match it {
        ClassItem::Ch(x) => fold(*x, flags.icase) == fold(c, flags.icase),
        ClassItem::Range(a, b) => {
            let c = fold(c, flags.icase);
            let (a, b) = (fold(*a, flags.icase), fold(*b, flags.icase));
            // zakres przy (?i): wystarczy trafienie w którykolwiek wariant wielkości
            (a..=b).contains(&c) || (a.to_ascii_uppercase()..=b.to_ascii_uppercase()).contains(&c.to_ascii_uppercase())
        }
        ClassItem::Set { kind, neg: n } => kind.contains(c) != *n,
    });
    hit != neg
}

// ---------------------------------------------------------------- parser

struct P {
    chars: Vec<char>,
    i: usize,
    flags: Flags,
    ncap: usize,
}

impl P {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.i).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    /// Pomija białe znaki i komentarze przy `(?x)` (poza klasami).
    fn skip_x(&mut self) {
        if !self.flags.extended {
            return;
        }
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => self.i += 1,
                Some('#') => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.i += 1;
                    }
                }
                _ => break,
            }
        }
    }

    fn alt(&mut self) -> Result<Node> {
        let mut branches = vec![self.concat()?];
        while !self.flags.quoted && self.eat('|') {
            branches.push(self.concat()?);
        }
        Ok(if branches.len() == 1 { branches.pop().unwrap() } else { Node::Alt(branches) })
    }

    fn concat(&mut self) -> Result<Node> {
        let mut parts = Vec::new();
        loop {
            self.skip_x();
            match self.peek() {
                None => break,
                Some(')') => break,
                Some('|') if !self.flags.quoted => break,
                _ => parts.push(self.repeat()?),
            }
        }
        Ok(match parts.len() {
            0 => Node::Empty,
            1 => parts.pop().unwrap(),
            _ => Node::Concat(parts),
        })
    }

    fn repeat(&mut self) -> Result<Node> {
        let atom = self.atom()?;
        self.skip_x();
        let (min, max) = match self.peek() {
            Some('*') => {
                self.i += 1;
                (0, None)
            }
            Some('+') => {
                self.i += 1;
                (1, None)
            }
            Some('?') => {
                self.i += 1;
                (0, Some(1))
            }
            Some('{') => {
                // {n}, {n,}, {n,m}; inaczej literał (jak w PostgreSQL)
                let save = self.i;
                self.i += 1;
                let n = self.number();
                match (n, self.peek()) {
                    (Some(n), Some('}')) => {
                        self.i += 1;
                        (n, Some(n))
                    }
                    (Some(n), Some(',')) => {
                        self.i += 1;
                        let m = self.number();
                        if self.eat('}') {
                            if let Some(m) = m
                                && m < n
                            {
                                return Err(err("invalid repetition count(s)"));
                            }
                            (n, m)
                        } else {
                            self.i = save;
                            return Ok(atom);
                        }
                    }
                    _ => {
                        self.i = save;
                        return Ok(atom);
                    }
                }
            }
            _ => return Ok(atom),
        };
        if max.is_some_and(|m| m > DUPMAX) || min > DUPMAX {
            return Err(err("invalid repetition count(s)"));
        }
        if matches!(atom, Node::Empty) {
            return Err(err("quantifier operand invalid"));
        }
        let greedy = !self.eat('?');
        Ok(Node::Repeat { node: Box::new(atom), min, max, greedy })
    }

    fn number(&mut self) -> Option<u32> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        if self.i == start {
            return None;
        }
        self.chars[start..self.i].iter().collect::<String>().parse().ok()
    }

    fn atom(&mut self) -> Result<Node> {
        self.skip_x();
        let c = self.peek().ok_or_else(|| err("unexpected end"))?;
        if self.flags.quoted {
            self.i += 1;
            return Ok(Node::Char(c));
        }
        match c {
            '(' => {
                self.i += 1;
                self.group()
            }
            '[' => {
                self.i += 1;
                self.class()
            }
            '.' => {
                self.i += 1;
                Ok(Node::Any)
            }
            '^' => {
                self.i += 1;
                Ok(Node::Anchor { start: true, string_only: !self.flags.line_anchors() })
            }
            '$' => {
                self.i += 1;
                Ok(Node::Anchor { start: false, string_only: !self.flags.line_anchors() })
            }
            '*' | '+' | '?' => Err(err("quantifier operand invalid")),
            '\\' => {
                self.i += 1;
                self.escape(false)
            }
            _ => {
                self.i += 1;
                Ok(Node::Char(c))
            }
        }
    }

    fn group(&mut self) -> Result<Node> {
        if self.eat('?') {
            match self.peek() {
                Some(':') => {
                    self.i += 1;
                    let node = self.alt()?;
                    if !self.eat(')') {
                        return Err(err("missing )"));
                    }
                    return Ok(Node::Group { n: None, node: Box::new(node) });
                }
                Some('=') | Some('!') => {
                    let neg = self.peek() == Some('!');
                    self.i += 1;
                    let node = self.alt()?;
                    if !self.eat(')') {
                        return Err(err("missing )"));
                    }
                    return Ok(Node::Look { neg, node: Box::new(node) });
                }
                Some('<') => return Err(err("lookbehind constraints are not supported")),
                Some('>') => return Err(err("atomic groups are not supported")),
                Some('#') => return Err(err("comments are not supported")),
                _ => {
                    // opcje wstawione: (?inwxqc)
                    let mut flags = self.flags;
                    let mut any = false;
                    while let Some(c) = self.peek() {
                        match c {
                            'i' => flags.icase = true,
                            'n' => flags.newline = true,
                            'w' => flags.weird = true,
                            'x' => flags.extended = true,
                            'q' => flags.quoted = true,
                            'c' => {} // locale C: bez zmian
                            ')' => break,
                            _ => return Err(err("invalid embedded options")),
                        }
                        any = true;
                        self.i += 1;
                    }
                    if !any || !self.eat(')') {
                        return Err(err("invalid embedded options"));
                    }
                    self.flags = flags;
                    return Ok(Node::Empty);
                }
            }
        }
        self.ncap += 1;
        let n = self.ncap;
        let node = self.alt()?;
        if !self.eat(')') {
            return Err(err("missing )"));
        }
        Ok(Node::Group { n: Some(n), node: Box::new(node) })
    }

    /// Eskap poza klasą (`in_class`: `\b` to backspace, klasy POSIX niedostępne).
    fn escape(&mut self, in_class: bool) -> Result<Node> {
        let c = self.peek().ok_or_else(|| err("\\ at end of pattern"))?;
        self.i += 1;
        let ch = |c: char| Ok(Node::Char(c));
        match c {
            'a' => ch('\u{7}'),
            'b' => ch('\u{8}'),
            'f' => ch('\u{c}'),
            'n' => ch('\n'),
            'r' => ch('\r'),
            't' => ch('\t'),
            'v' => ch('\u{b}'),
            'd' | 's' | 'w' | 'D' | 'S' | 'W' => {
                let (kind, neg) = match c {
                    'd' => (SetKind::D, false),
                    'D' => (SetKind::D, true),
                    's' => (SetKind::S, false),
                    'S' => (SetKind::S, true),
                    'w' => (SetKind::W, false),
                    _ => (SetKind::W, true),
                };
                Ok(Node::Class { neg: false, items: vec![ClassItem::Set { kind, neg }] })
            }
            'm' if !in_class => Ok(Node::Word { kind: WordKind::Start, neg: false }),
            'M' if !in_class => Ok(Node::Word { kind: WordKind::End, neg: false }),
            'y' if !in_class => Ok(Node::Word { kind: WordKind::Both, neg: false }),
            'Y' if !in_class => Ok(Node::Word { kind: WordKind::Both, neg: true }),
            'A' if !in_class => Ok(Node::Anchor { start: true, string_only: true }),
            'Z' if !in_class => Ok(Node::Anchor { start: false, string_only: true }),
            '1'..='9' if !in_class => {
                // backreferencja: wszystkie cyfry (\10 = grupa 10, nie \1 + „0”); numer sprawdza check_backrefs
                let mut n = c as usize - '0' as usize;
                for _ in 0..2 {
                    match self.peek() {
                        Some(d @ '0'..='9') => {
                            n = n * 10 + (d as usize - '0' as usize);
                            self.i += 1;
                        }
                        _ => break,
                    }
                }
                Ok(Node::Backref(n))
            }
            'x' => {
                let h = self.hex(2)?;
                ch(char::from_u32(h).ok_or_else(|| err("invalid hexadecimal escape"))?)
            }
            'u' => {
                let h = self.hex(4)?;
                ch(char::from_u32(h).ok_or_else(|| err("invalid Unicode escape"))?)
            }
            '0' => {
                let mut v = 0u32;
                for _ in 0..3 {
                    match self.peek() {
                        Some(d @ '0'..='7') => {
                            v = v * 8 + (d as u32 - '0' as u32);
                            self.i += 1;
                        }
                        _ => break,
                    }
                }
                ch(char::from_u32(v).ok_or_else(|| err("invalid octal escape"))?)
            }
            'c' => {
                let x = self.peek().ok_or_else(|| err("\\c at end of pattern"))?;
                self.i += 1;
                ch(((x.to_ascii_uppercase() as u8) ^ 0x40) as char)
            }
            _ if c.is_ascii_alphanumeric() => Err(err(&format!("invalid escape \\{c}"))),
            _ => ch(c),
        }
    }

    fn hex(&mut self, n: usize) -> Result<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let c = self.peek().ok_or_else(|| err("invalid hexadecimal escape"))?;
            let d = c.to_digit(16).ok_or_else(|| err("invalid hexadecimal escape"))?;
            v = v * 16 + d;
            self.i += 1;
        }
        Ok(v)
    }

    fn class(&mut self) -> Result<Node> {
        let neg = self.eat('^');
        let mut items: Vec<ClassItem> = Vec::new();
        let mut first = true;
        loop {
            let c = self.peek().ok_or_else(|| err("missing ]"))?;
            if c == ']' && !first {
                self.i += 1;
                break;
            }
            first = false;
            // klasy POSIX [:alpha:], collating [[.x.]], equivalence [[=x=]]
            if c == '[' && let Some(item) = self.bracket_class()? {
                items.push(item);
                continue;
            }
            let lo = self.class_char()?;
            if self.peek() == Some('-')
                && self.chars.get(self.i + 1).is_some_and(|c| *c != ']')
            {
                self.i += 1;
                let hi = self.class_char()?;
                match (lo, hi) {
                    (ClassChar::Ch(a), ClassChar::Ch(b)) => {
                        if b < a {
                            return Err(err("invalid character range"));
                        }
                        items.push(ClassItem::Range(a, b));
                    }
                    _ => return Err(err("invalid character range")),
                }
            } else {
                match lo {
                    ClassChar::Ch(c) => items.push(ClassItem::Ch(c)),
                    ClassChar::Set(kind, neg) => items.push(ClassItem::Set { kind, neg }),
                }
            }
        }
        Ok(Node::Class { neg, items })
    }

    /// `[:name:]`, `[[.x.]]`, `[[=x=]]`; `None` = zwykły `[` (literał).
    fn bracket_class(&mut self) -> Result<Option<ClassItem>> {
        let save = self.i;
        self.i += 1; // [
        match self.peek() {
            Some(':') => {
                self.i += 1;
                let start = self.i;
                while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
                    self.i += 1;
                }
                let name: String = self.chars[start..self.i].iter().collect();
                if self.peek() == Some(':') && self.chars.get(self.i + 1) == Some(&']') {
                    self.i += 2;
                    let kind = match name.as_str() {
                        "alpha" => SetKind::Alpha,
                        "digit" => SetKind::Digit,
                        "alnum" => SetKind::Alnum,
                        "space" => SetKind::Space,
                        "upper" => SetKind::Upper,
                        "lower" => SetKind::Lower,
                        "punct" => SetKind::Punct,
                        "print" => SetKind::Print,
                        "graph" => SetKind::Graph,
                        "cntrl" => SetKind::Cntrl,
                        "xdigit" => SetKind::Xdigit,
                        "blank" => SetKind::Blank,
                        "word" => SetKind::Word,
                        _ => return Err(err(&format!("invalid character class [:{}:]", name))),
                    };
                    return Ok(Some(ClassItem::Set { kind, neg: false }));
                }
                self.i = save;
                Ok(None)
            }
            Some('.') | Some('=') => {
                let close = self.peek().unwrap();
                self.i += 1;
                let start = self.i;
                while self.peek().is_some_and(|c| c != close) {
                    self.i += 1;
                }
                let text: String = self.chars[start..self.i].iter().collect();
                if self.peek() == Some(close) && self.chars.get(self.i + 1) == Some(&']') {
                    self.i += 2;
                    let mut cs = text.chars();
                    let c = cs.next().ok_or_else(|| err("empty collating element"))?;
                    if cs.next().is_some() {
                        return Err(err("multi-character collating elements are not supported"));
                    }
                    return Ok(Some(ClassItem::Ch(c)));
                }
                self.i = save;
                Ok(None)
            }
            _ => {
                self.i = save;
                Ok(None)
            }
        }
    }

    fn class_char(&mut self) -> Result<ClassChar> {
        let c = self.peek().ok_or_else(|| err("missing ]"))?;
        self.i += 1;
        if c != '\\' {
            return Ok(ClassChar::Ch(c));
        }
        let e = self.peek().ok_or_else(|| err("\\ at end of pattern"))?;
        self.i += 1;
        Ok(match e {
            'a' => ClassChar::Ch('\u{7}'),
            'b' => ClassChar::Ch('\u{8}'),
            'f' => ClassChar::Ch('\u{c}'),
            'n' => ClassChar::Ch('\n'),
            'r' => ClassChar::Ch('\r'),
            't' => ClassChar::Ch('\t'),
            'v' => ClassChar::Ch('\u{b}'),
            'd' => ClassChar::Set(SetKind::D, false),
            'D' => ClassChar::Set(SetKind::D, true),
            's' => ClassChar::Set(SetKind::S, false),
            'S' => ClassChar::Set(SetKind::S, true),
            'w' => ClassChar::Set(SetKind::W, false),
            'W' => ClassChar::Set(SetKind::W, true),
            'x' => ClassChar::Ch(char::from_u32(self.hex(2)?).ok_or_else(|| err("invalid hexadecimal escape"))?),
            '0' => {
                let mut v = 0u32;
                for _ in 0..3 {
                    match self.peek() {
                        Some(d @ '0'..='7') => {
                            v = v * 8 + (d as u32 - '0' as u32);
                            self.i += 1;
                        }
                        _ => break,
                    }
                }
                ClassChar::Ch(char::from_u32(v).ok_or_else(|| err("invalid octal escape"))?)
            }
            _ if e.is_ascii_alphanumeric() => return Err(err(&format!("invalid escape \\{e}"))),
            _ => ClassChar::Ch(e),
        })
    }
}

enum ClassChar {
    Ch(char),
    Set(SetKind, bool),
}

// ---------------------------------------------------------------- matcher

type Caps = Vec<Option<(usize, usize)>>;

/// Kontynuacja: co robić po dopasowaniu fragmentu. Zwraca `false`, żeby szukać dalej (najdłuższe dopasowanie).
trait Cont {
    fn run(&mut self, pos: usize, caps: &mut Caps) -> bool;
}

impl<F: FnMut(usize, &mut Caps) -> bool> Cont for F {
    fn run(&mut self, pos: usize, caps: &mut Caps) -> bool {
        self(pos, caps)
    }
}

pub struct Match {
    /// pozycje w bajtach
    pub start: usize,
    pub end: usize,
    pub caps: Caps,
}

impl Match {
    pub fn whole<'a>(&self, s: &'a str) -> &'a str {
        &s[self.start..self.end]
    }

    pub fn cap<'a>(&self, s: &'a str, n: usize) -> Option<&'a str> {
        self.caps.get(n).copied().flatten().map(|(a, b)| &s[a..b])
    }

    /// Przechwyty jako tekst: brak grup → całe dopasowanie; nieustawiona grupa → `None` (NULL).
    pub fn captures(&self, s: &str, ncap: usize) -> Vec<Option<String>> {
        if ncap == 0 {
            return vec![Some(self.whole(s).to_string())];
        }
        (1..=ncap).map(|n| self.cap(s, n).map(str::to_string)).collect()
    }
}

pub struct Regex {
    root: Node,
    ncap: usize,
    flags: Flags,
}

pub fn compile(pattern: &str, icase: bool) -> Result<Regex> {
    compile_with(pattern, Flags { icase, ..Flags::default() })
}

/// Flagi funkcji `regexp_*`: `i`, `g` (globalnie), `c`, `n`, `x`, `w`, `q`; zwraca też `global`.
pub fn parse_flags(flags: &str) -> Result<(Flags, bool)> {
    let mut f = Flags::default();
    let mut g = false;
    for c in flags.chars() {
        match c {
            'i' => f.icase = true,
            'c' => f.icase = false,
            'g' => g = true,
            'n' => f.newline = true,
            'x' => f.extended = true,
            'w' => f.weird = true,
            'q' => f.quoted = true,
            _ => return Err(sql_err("22023", format!("invalid regexp option: \"{c}\""))),
        }
    }
    Ok((f, g))
}

pub fn compile_with(pattern: &str, flags: Flags) -> Result<Regex> {
    let mut chars: Vec<char> = pattern.chars().collect();
    let mut flags = flags;
    // prefiks ***: (literał) albo ***= (ARE, domyślne)
    if chars.starts_with(&['*', '*', '*']) {
        match chars.get(3) {
            Some(':') => {
                flags.quoted = true;
                chars.drain(..4);
            }
            Some('=') => {
                chars.drain(..4);
            }
            _ => return Err(err("invalid regular expression: invalid prefix")),
        }
    }
    let mut p = P { chars, i: 0, flags, ncap: 0 };
    let root = p.alt()?;
    if p.i != p.chars.len() {
        return Err(err("missing ("));
    }
    let ncap = p.ncap;
    // backreferencje muszą wskazywać istniejące grupy
    check_backrefs(&root, ncap)?;
    Ok(Regex { root, ncap, flags: p.flags })
}

fn check_backrefs(node: &Node, ncap: usize) -> Result<()> {
    match node {
        Node::Backref(n) if *n > ncap => Err(err("invalid backreference number")),
        Node::Concat(parts) | Node::Alt(parts) => parts.iter().try_for_each(|p| check_backrefs(p, ncap)),
        Node::Repeat { node, .. } | Node::Group { node, .. } | Node::Look { node, .. } => check_backrefs(node, ncap),
        _ => Ok(()),
    }
}

impl Regex {
    pub fn ncap(&self) -> usize {
        self.ncap
    }

    pub fn is_match(&self, s: &str) -> bool {
        self.find(s).is_some()
    }

    /// Najdłuższe dopasowanie na najwcześniejszej pozycji; przechwyty wg preferencji.
    pub fn find(&self, s: &str) -> Option<Match> {
        self.find_from(s, 0)
    }

    /// Dopasowanie od pozycji `start` (w znakach).
    pub fn find_from(&self, s: &str, start: usize) -> Option<Match> {
        let chars: Vec<char> = s.chars().collect();
        let offs = byte_offsets(s);
        let (a, b, caps) = self.find_at(&chars, start.min(chars.len()))?;
        Some(Match { start: offs[a], end: offs[b], caps: caps.iter().map(|c| c.map(|(x, y)| (offs[x], offs[y]))).collect() })
    }

    /// Wszystkie dopasowania od `start` (w znakach); puste dopasowanie przesuwa o jeden znak.
    pub fn find_all_from(&self, s: &str, start: usize) -> Vec<Match> {
        let chars: Vec<char> = s.chars().collect();
        let offs = byte_offsets(s);
        let mut out = Vec::new();
        let mut at = start.min(chars.len());
        while at <= chars.len() {
            let Some((a, b, caps)) = self.find_at(&chars, at) else { break };
            out.push(Match { start: offs[a], end: offs[b], caps: caps.iter().map(|c| c.map(|(x, y)| (offs[x], offs[y]))).collect() });
            at = if a == b { b + 1 } else { b };
        }
        out
    }

    fn find_at(&self, chars: &[char], start: usize) -> Option<(usize, usize, Caps)> {
        for st in start..=chars.len() {
            let mut best: Option<(usize, Caps)> = None;
            let mut caps = vec![None; self.ncap + 1];
            self.seq(std::slice::from_ref(&self.root), chars, st, &mut caps, &mut |end: usize, c: &mut Caps| {
                if best.as_ref().is_none_or(|(e, _)| end > *e) {
                    best = Some((end, c.clone()));
                }
                false // szukamy wszystkich możliwości, żeby wybrać najdłuższą
            });
            if let Some((end, caps)) = best {
                return Some((st, end, caps));
            }
        }
        None
    }

    fn seq(&self, nodes: &[Node], s: &[char], pos: usize, caps: &mut Caps, k: &mut dyn Cont) -> bool {
        match nodes.split_first() {
            None => k.run(pos, caps),
            Some((first, rest)) => self.one(first, s, pos, caps, &mut |p: usize, c: &mut Caps| self.seq(rest, s, p, c, k)),
        }
    }

    fn one(&self, node: &Node, s: &[char], pos: usize, caps: &mut Caps, k: &mut dyn Cont) -> bool {
        match node {
            Node::Empty => k.run(pos, caps),
            Node::Char(c) => {
                if s.get(pos).is_some_and(|x| fold(*x, self.flags.icase) == fold(*c, self.flags.icase)) {
                    k.run(pos + 1, caps)
                } else {
                    false
                }
            }
            Node::Any => {
                if s.get(pos).is_some_and(|x| *x != '\n' || self.flags.dot_matches_newline()) {
                    k.run(pos + 1, caps)
                } else {
                    false
                }
            }
            Node::Class { neg, items } => {
                if s.get(pos).is_some_and(|x| class_contains(items, *neg, *x, self.flags)
                    && (*x != '\n' || !self.flags.newline || *neg))
                {
                    k.run(pos + 1, caps)
                } else {
                    false
                }
            }
            Node::Concat(parts) => self.seq(parts, s, pos, caps, k),
            Node::Alt(branches) => branches.iter().any(|b| self.one(b, s, pos, caps, k)),
            Node::Repeat { node, min, max, greedy } => self.rep(node, 0, *min, *max, *greedy, s, pos, caps, k),
            Node::Group { n, node } => {
                let Some(i) = n else { return self.one(node, s, pos, caps, k) };
                let old = caps[*i];
                caps[*i] = Some((pos, pos));
                let ok = self.one(node, s, pos, caps, &mut |p: usize, c: &mut Caps| {
                    let prev = c[*i];
                    c[*i] = Some((pos, p));
                    let ok = k.run(p, c);
                    if !ok {
                        c[*i] = prev;
                    }
                    ok
                });
                if !ok {
                    caps[*i] = old;
                }
                ok
            }
            Node::Backref(n) => {
                let Some((a, b)) = caps[*n] else { return false };
                let len = b - a;
                if pos + len > s.len() {
                    return false;
                }
                for i in 0..len {
                    if fold(s[a + i], self.flags.icase) != fold(s[pos + i], self.flags.icase) {
                        return false;
                    }
                }
                k.run(pos + len, caps)
            }
            Node::Look { neg, node } => {
                let mut inner = caps.clone();
                let mut found = false;
                self.one(node, s, pos, &mut inner, &mut |_: usize, _: &mut Caps| {
                    found = true;
                    false
                });
                if found != *neg {
                    if found {
                        *caps = inner;
                    }
                    k.run(pos, caps)
                } else {
                    false
                }
            }
            Node::Anchor { start, string_only } => {
                let ok = if *start {
                    pos == 0 || (!string_only && s[pos - 1] == '\n')
                } else {
                    pos == s.len() || (!string_only && s[pos] == '\n')
                };
                if ok { k.run(pos, caps) } else { false }
            }
            Node::Word { kind, neg } => {
                let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
                let before = pos > 0 && word(s[pos - 1]);
                let after = pos < s.len() && word(s[pos]);
                let boundary = match kind {
                    WordKind::Start => !before && after,
                    WordKind::End => before && !after,
                    WordKind::Both => before != after,
                };
                if boundary != *neg { k.run(pos, caps) } else { false }
            }
        }
    }

    #[allow(clippy::too_many_arguments)] // rekurencyjny matcher: stan powtórzenia + kontynuacja
    fn rep(&self, node: &Node, count: u32, min: u32, max: Option<u32>, greedy: bool, s: &[char], pos: usize, caps: &mut Caps, k: &mut dyn Cont) -> bool {
        let can_more = max.is_none_or(|m| count < m);
        let try_more = |caps: &mut Caps, k: &mut dyn Cont| {
            can_more
                && self.one(node, s, pos, caps, &mut |p: usize, c: &mut Caps| {
                    // pusty fragment nie może się zapętlić
                    p > pos && self.rep(node, count + 1, min, max, greedy, s, p, c, k)
                })
        };
        // kolejność ma znaczenie: zachłanne najpierw próbuje więcej, leniwe najpierw kończy
        if greedy && try_more(caps, k) {
            return true;
        }
        if count >= min && k.run(pos, caps) {
            return true;
        }
        !greedy && try_more(caps, k)
    }
}

// ---------------------------------------------------------------- funkcje SQL

/// Pozycje bajtowe początku każdego znaku (+ koniec tekstu).
fn byte_offsets(s: &str) -> Vec<usize> {
    let mut offs: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
    offs.push(s.len());
    offs
}

/// Rozwinięcie ciągu zastępującego: `\1`–`\9` (także wielocyfrowe) = przechwyt, `\&` = całość, `\\` = backslash.
fn expand_replacement(re: &Regex, m: &Match, s: &str, repl: &str) -> Result<String> {
    let mut out = String::new();
    let mut cs = repl.chars().peekable();
    while let Some(c) = cs.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match cs.next() {
            Some('&') => out.push_str(m.whole(s)),
            Some('\\') => out.push('\\'),
            Some(d @ '0'..='9') => {
                let mut n = d as usize - '0' as usize;
                while let Some(d2 @ '0'..='9') = cs.peek().copied() {
                    n = n * 10 + (d2 as usize - '0' as usize);
                    cs.next();
                }
                if n == 0 || n > re.ncap() {
                    return Err(err("invalid backreference number"));
                }
                out.push_str(m.cap(s, n).unwrap_or(""));
            }
            Some(x) => return Err(err(&format!("invalid escape \\{x}"))),
            None => return Err(err("\\ at end of replacement")),
        }
    }
    Ok(out)
}

pub fn replace(source: &str, pattern: &str, repl: &str, flags: &str) -> Result<String> {
    let (f, g) = parse_flags(flags)?;
    let re = compile_with(pattern, f)?;
    let matches = if g { re.find_all_from(source, 0) } else { re.find_from(source, 0).into_iter().collect() };
    let mut out = String::new();
    let mut last = 0;
    for m in &matches {
        out.push_str(&source[last..m.start]);
        out.push_str(&expand_replacement(&re, m, source, repl)?);
        last = m.end;
        if m.start == m.end
            && let Some(c) = source[m.end..].chars().next()
        {
            // puste dopasowanie: znak za nim przechodzi dosłownie (jak w PostgreSQL)
            out.push(c);
            last = m.end + c.len_utf8();
        }
    }
    out.push_str(&source[last..]);
    Ok(out)
}

pub fn split(source: &str, pattern: &str, flags: &str) -> Result<Vec<String>> {
    let (f, _) = parse_flags(flags)?;
    let re = compile_with(pattern, f)?;
    if pattern.is_empty() {
        return Ok(source.chars().map(|c| c.to_string()).collect());
    }
    let matches = re.find_all_from(source, 0);
    let mut out = Vec::new();
    let mut last = 0;
    for m in &matches {
        out.push(source[last..m.start].to_string());
        last = m.end;
        if m.start == m.end
            && let Some(c) = source[m.end..].chars().next()
        {
            out.push(c.to_string());
            last = m.end + c.len_utf8();
        }
    }
    out.push(source[last..].to_string());
    Ok(out)
}

fn start_param(start: i64) -> Result<usize> {
    if start < 1 {
        return Err(sql_err("22023", format!("invalid value for parameter start: {start}")));
    }
    Ok((start - 1) as usize)
}

pub fn count(source: &str, pattern: &str, start: i64, flags: &str) -> Result<i64> {
    let (f, _) = parse_flags(flags)?;
    let re = compile_with(pattern, f)?;
    Ok(re.find_all_from(source, start_param(start)?).len() as i64)
}

pub fn instr(source: &str, pattern: &str, start: i64, end: i64, flags: &str) -> Result<i64> {
    if !(0..=1).contains(&end) {
        return Err(sql_err("22023", format!("invalid value for parameter end: {end}")));
    }
    let (f, _) = parse_flags(flags)?;
    let re = compile_with(pattern, f)?;
    Ok(match re.find_from(source, start_param(start)?) {
        Some(m) => {
            let byte = if end == 0 { m.start } else { m.end };
            source[..byte].chars().count() as i64 + 1
        }
        None => 0,
    })
}

pub fn like(source: &str, pattern: &str, flags: &str) -> Result<bool> {
    let (f, _) = parse_flags(flags)?;
    Ok(compile_with(pattern, f)?.is_match(source))
}

pub fn substr(source: &str, pattern: &str, start: i64, occurrence: i64, flags: &str) -> Result<Option<String>> {
    if occurrence < 1 {
        return Err(sql_err("22023", format!("invalid value for parameter occurrence: {occurrence}")));
    }
    let (f, _) = parse_flags(flags)?;
    let re = compile_with(pattern, f)?;
    let matches = re.find_all_from(source, start_param(start)?);
    Ok(matches.get(occurrence as usize - 1).map(|m| m.whole(source).to_string()))
}

/// `substring(x FROM wzorzec)`: pierwsze dopasowanie; z grupami – pierwszy przechwyt.
pub fn substring_regex(source: &str, pattern: &str) -> Result<Option<String>> {
    let re = compile(pattern, false)?;
    Ok(match re.find_from(source, 0) {
        Some(m) if re.ncap() > 0 => m.cap(source, 1).map(str::to_string),
        Some(m) => Some(m.whole(source).to_string()),
        None => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pattern: &str, s: &str) -> bool {
        compile(pattern, false).unwrap().is_match(s)
    }

    #[test]
    fn basics() {
        assert!(m("a.c", "abc"));
        assert!(!m("a.c", "ac"));
        assert!(m("a*", "aaa"));
        assert!(m("a*", ""));
        assert!(m("a+", "a"));
        assert!(!m("a+", ""));
        assert!(m("a?b", "b"));
        assert!(m("a{2,3}", "aaa"));
        assert!(!m("^a{2,3}$", "aaaa"));
        assert!(m("^(ab|cd)+$", "abcdab"));
        assert!(m("[a-c0-9]+", "x9b"));
        assert!(m("[^a-c]+", "xyz"));
        assert!(m("[[:digit:]]+", "a12"));
        assert!(m("^abc$", "abc"));
        assert!(!m("^abc$", "xabc"));
        assert!(m("a|", "b"));
    }

    #[test]
    fn leftmost_longest() {
        let re = compile("a|ab", false).unwrap();
        let mt = re.find("abc").unwrap();
        assert_eq!((mt.start, mt.end), (0, 2)); // najdłuższe, nie pierwsze
        let re = compile("(a|ab)(c|bcd)", false).unwrap();
        let mt = re.find("abcd").unwrap();
        assert_eq!((mt.start, mt.end), (0, 4));
    }

    #[test]
    fn backrefs_and_lookahead() {
        assert!(m(r"(a|b)\1", "aa"));
        assert!(m(r"(a|b)\1", "bb"));
        assert!(!m(r"(a|b)\1", "ab"));
        assert!(m(r"a(?=b)", "ab"));
        assert!(!m(r"a(?=b)", "ac"));
        assert!(m(r"a(?!b)", "ac"));
        assert!(!m(r"a(?!b)", "ab"));
        assert!(m(r"(\w+) \1", "abc abc"));
    }

    #[test]
    fn classes_and_escapes() {
        assert!(m(r"\d+", "a12"));
        assert!(m(r"\w+", "_x9"));
        assert!(m(r"\s", " "));
        assert!(m(r"[\d\s]+", "1 2"));
        assert!(m(r"\yabc\y", "x abc y"));
        assert!(!m(r"\yabc\y", "xabc y"));
        assert!(m(r"\mabc", " abc"));
        assert!(m(r"abc\M", "abc "));
        assert!(m(r"\x41", "A"));
        assert!(m(r"\0101", "A"));
        assert!(m("[a-]", "-"));
        assert!(m("[]a]", "]"));
    }

    #[test]
    fn options() {
        assert!(compile("(?i)abc", false).unwrap().is_match("ABC"));
        assert!(compile("abc", true).unwrap().is_match("ABC"));
        assert!(m("(?n)^b", "a\nb"));
        assert!(!m("(?n)a.b", "a\nb"));
        assert!(m("(?x)a b c # komentarz\n", "abc"));
        assert!(m("(?q)a.b", "a.b"));
        assert!(!m("(?q)a.b", "axb"));
        assert!(m("***:a.b", "a.b"));
    }

    #[test]
    fn errors() {
        for p in ["[", "(", "a)", "*", "a{2,1}", r"\q", r"(?<=a)b", "(a"] {
            assert!(compile(p, false).is_err(), "{p}");
        }
        assert!(compile(r"\1", false).is_err()); // brak grupy 1
        assert!(compile("a{256}", false).is_err());
    }
}
