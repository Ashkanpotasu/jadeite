//! Silnik wyrażeń regularnych ARE jak w PostgreSQL (Henry Spencer), pisany od zera.
//!
//! Semantyka: dopasowanie **najdłuższe z możliwych na najwcześniejszej pozycji** (POSIX), przechwyty
//! wg kolejności preferencji (zachłanne najpierw). Obsługiwane: alternatywa, grupy (także `(?:...)`),
//! kwantyfikatory zachłanne i leniwe (`*?`, `{n,m}?`), klasy znaków z zakresami i klasami POSIX
//! (`[:alpha:]`), kotwice `^`/`$`, granice słów `\m`/`\M`/`\y`/`\Y`, `\A`/`\Z`, eskapy `\d`/`\s`/`\w`
//! i ich negacje, backreferencje `\1`–`\9`, lookahead `(?=...)`/`(?!...)`, lookbehind `(?<=...)`/`(?<!...)`,
//! komentarze `(?#...)`, opcje wstawione `(?i)`, `(?n)`, `(?q)`, `(?x)`, `(?w)`, prefiksy `***:` (ARE) i `***=` (literał).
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
    /// `(?p)`: `.` i `[^...]` bez nowej linii, ale `^`/`$` tylko na końcach tekstu
    pub partial: bool,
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
        !self.newline && !self.partial
    }

    /// Ustawia flagę z jej litery (te same w `(?...)` i w funkcjach `regexp_*`); `false`, gdy nieznana.
    fn set(&mut self, c: char) -> bool {
        // tryby końca linii wykluczają się: wygrywa ostatnia litera
        let mut lines = |newline, partial, weird| (self.newline, self.partial, self.weird) = (newline, partial, weird);
        match c {
            'n' | 'm' => lines(true, false, false),
            'p' => lines(false, true, false),
            'w' => lines(false, false, true),
            's' => lines(false, false, false),
            'i' => self.icase = true,
            'c' => self.icase = false,
            'x' => self.extended = true,
            't' => self.extended = false,
            'q' => self.quoted = true,
            _ => return false,
        }
        true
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
    Look { neg: bool, behind: bool, node: Box<Node> },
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
    /// Klasy znaków jak w PostgreSQL z `C.UTF-8`: litery i odstępy całego Unicode, cyfry tylko ASCII.
    fn contains(self, c: char, icase: bool) -> bool {
        match self {
            // bez rozróżniania wielkości liter `[[:upper:]]` i `[[:lower:]]` to wszystkie litery
            SetKind::Upper | SetKind::Lower if icase => c.is_alphabetic(),
            SetKind::Alpha => c.is_alphabetic(),
            SetKind::Digit | SetKind::D => c.is_ascii_digit(),
            SetKind::Alnum => is_alnum(c),
            SetKind::Space | SetKind::S => is_space(c),
            SetKind::Upper => c.is_uppercase(),
            SetKind::Lower => c.is_lowercase(),
            SetKind::Punct => is_graph(c) && !is_alnum(c),
            SetKind::Print => is_graph(c) || (is_space(c) && !c.is_control()),
            SetKind::Graph => is_graph(c),
            SetKind::Cntrl => c.is_control(),
            SetKind::Xdigit => c.is_ascii_hexdigit(),
            SetKind::Blank => matches!(c, ' ' | '\t'),
            SetKind::Word | SetKind::W => is_word(c),
        }
    }
}

pub(super) fn is_alnum(c: char) -> bool {
    c.is_alphabetic() || c.is_ascii_digit()
}

fn is_word(c: char) -> bool {
    is_alnum(c) || c == '_'
}

/// Odstęp; twarde spacje nim nie są (`iswspace` z glibc).
fn is_space(c: char) -> bool {
    c.is_whitespace() && !matches!(c, '\u{85}' | '\u{a0}' | '\u{2007}' | '\u{202f}')
}

fn is_graph(c: char) -> bool {
    if c.is_ascii() { c.is_ascii_graphic() } else { !c.is_control() && !is_space(c) }
}

/// Zamiana jeden znak na jeden znak, jak `towlower`; litera, której odpowiednik ma kilka znaków, zostaje bez zmian.
fn single(c: char, mut mapped: impl Iterator<Item = char>) -> char {
    match (mapped.next(), mapped.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

pub(super) fn lower(c: char) -> char {
    if c.is_ascii() { c.to_ascii_lowercase() } else { single(c, c.to_lowercase()) }
}

fn upper(c: char) -> char {
    if c.is_ascii() { c.to_ascii_uppercase() } else { single(c, c.to_uppercase()) }
}

/// Czy znak `c` pasuje do znaku `x` ze wzorca: do niego samego, a przy `icase` także do jego małej i wielkiej litery.
#[inline]
fn same(x: char, c: char, icase: bool) -> bool {
    x == c || (icase && (c == lower(x) || c == upper(x)))
}

/// To samo dla dwóch znaków z tekstu (odwołania wsteczne).
fn same_text(a: char, b: char, icase: bool) -> bool {
    a == b || (icase && lower(a) == lower(b))
}

fn class_contains(items: &[ClassItem], neg: bool, c: char, flags: Flags) -> bool {
    let hit = items.iter().any(|it| match it {
        ClassItem::Ch(x) => same(*x, c, flags.icase),
        ClassItem::Range(a, b) => (*a..=*b).contains(&c) || (flags.icase && ((*a..=*b).contains(&lower(c)) || (*a..=*b).contains(&upper(c)))),
        ClassItem::Set { kind, neg: n } => kind.contains(c, flags.icase) != *n,
    });
    hit != neg
}

// ---------------------------------------------------------------- parser

/// Maksymalna głębokość zagnieżdżenia nawiasów w parserze (chroni przed przepełnieniem stosu także w debug i na JVM).
const MAX_PARSE_DEPTH: usize = 64;
/// Limit kroków i głębokości dopasowania (chroni przed zawieszeniem i przepełnieniem stosu).
const MAX_MATCH_STEPS: usize = 2_000_000;
const MAX_MATCH_DEPTH: usize = 512;

struct P {
    chars: Vec<char>,
    i: usize,
    flags: Flags,
    ncap: usize,
    depth: usize,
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

    /// Pomija komentarze `(?#...)` oraz białe znaki i komentarze `#` przy `(?x)` (poza klasami i trybem `(?q)`).
    fn skip_x(&mut self) {
        if self.flags.quoted {
            return;
        }
        loop {
            if self.chars.get(self.i..self.i + 3) == Some(&['(', '?', '#']) {
                // komentarz (?#...) – w Spencer ARE / PostgreSQL niedomknięty biegnie do końca wzorca bez błędu
                self.i += 3;
                while let Some(c) = self.peek() {
                    self.i += 1;
                    if c == ')' {
                        break;
                    }
                }
                continue;
            }
            if !self.flags.extended {
                break;
            }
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
                Some(')') if !self.flags.quoted => break,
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
        if self.flags.quoted {
            return Ok(atom);
        }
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
            Some('{') if self.chars.get(self.i + 1).is_some_and(|c| c.is_ascii_digit()) => {
                // {n}, {n,}, {n,m}; zaczęte cyfrą musi być poprawne (PostgreSQL: błąd, nie literał)
                self.i += 1;
                let n = self.number()?.ok_or_else(|| err("braces not balanced"))?;
                match self.peek() {
                    Some('}') => {
                        self.i += 1;
                        (n, Some(n))
                    }
                    Some(',') => {
                        self.i += 1;
                        let m = self.number()?;
                        if !self.eat('}') {
                            return Err(err("braces not balanced"));
                        }
                        if let Some(m) = m
                            && m < n
                        {
                            return Err(err("invalid repetition count(s)"));
                        }
                        (n, m)
                    }
                    _ => return Err(err("braces not balanced")),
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

    fn number(&mut self) -> Result<Option<u32>> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        if self.i == start {
            return Ok(None);
        }
        self.chars[start..self.i]
            .iter()
            .collect::<String>()
            .parse()
            .map(Some)
            .map_err(|_| err("invalid repetition count(s)"))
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
        if self.depth >= MAX_PARSE_DEPTH {
            return Err(err("regular expression too complex"));
        }
        self.depth += 1;
        let r = self.group_inner();
        self.depth -= 1;
        r
    }

    fn group_inner(&mut self) -> Result<Node> {
        if self.eat('?') {
            match self.peek() {
                Some(':') => {
                    self.i += 1;
                    let node = self.alt()?;
                    if !self.eat(')') {
                        return Err(err("parentheses () not balanced"));
                    }
                    return Ok(Node::Group { n: None, node: Box::new(node) });
                }
                Some('=') | Some('!') => {
                    let neg = self.peek() == Some('!');
                    self.i += 1;
                    let node = self.alt()?;
                    if !self.eat(')') {
                        return Err(err("parentheses () not balanced"));
                    }
                    return Ok(Node::Look { neg, behind: false, node: Box::new(node) });
                }
                Some('<') if matches!(self.chars.get(self.i + 1), Some('=') | Some('!')) => {
                    let neg = self.chars[self.i + 1] == '!';
                    self.i += 2;
                    let node = self.alt()?;
                    if !self.eat(')') {
                        return Err(err("parentheses () not balanced"));
                    }
                    return Ok(Node::Look { neg, behind: true, node: Box::new(node) });
                }
                Some('<') => return Err(err("invalid lookahead constraint")),
                Some('>') => return Err(err("atomic groups are not supported")),
                Some('#') => {
                    // komentarz (?#...) – w Spencer ARE / PostgreSQL niedomknięty biegnie do końca wzorca bez błędu
                    while let Some(c) = self.peek() {
                        self.i += 1;
                        if c == ')' {
                            break;
                        }
                    }
                    return Ok(Node::Empty);
                }
                _ => {
                    // opcje wstawione: (?inwxqc)
                    let mut flags = self.flags;
                    let mut any = false;
                    while let Some(c) = self.peek() {
                        if c == ')' {
                            break;
                        }
                        if !flags.set(c) {
                            return Err(err("invalid embedded options"));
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
            return Err(err("parentheses () not balanced"));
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

/// Liczniki bezpieczeństwa dopasowania (chronią przed zawieszeniem i przepełnieniem stosu).
struct MatchState {
    steps: usize,
    depth: usize,
    failed: bool,
}

impl MatchState {
    fn new() -> Self {
        MatchState { steps: 0, depth: 0, failed: false }
    }

    #[inline]
    fn tick(&mut self) -> bool {
        if self.failed {
            return false;
        }
        self.steps += 1;
        if self.steps > MAX_MATCH_STEPS {
            self.failed = true;
            return false;
        }
        true
    }
}

/// Kontynuacja: co robić po dopasowaniu fragmentu. Zwraca `false`, żeby szukać dalej (najdłuższe dopasowanie).
trait Cont {
    fn run(&mut self, pos: usize, caps: &mut Caps, state: &mut MatchState) -> bool;
}

impl<F: FnMut(usize, &mut Caps, &mut MatchState) -> bool> Cont for F {
    fn run(&mut self, pos: usize, caps: &mut Caps, state: &mut MatchState) -> bool {
        self(pos, caps, state)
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
            'g' => g = true,
            _ if f.set(c) => {}
            _ => return Err(sql_err("22023", format!("invalid regexp option: \"{c}\""))),
        }
    }
    Ok((f, g))
}

pub fn compile_with(pattern: &str, mut flags: Flags) -> Result<Regex> {
    let mut chars: Vec<char> = pattern.chars().collect();
    // prefiks ***: (ARE) albo ***= (dosłowny napis, jak w PostgreSQL)
    if !flags.quoted && chars.starts_with(&['*', '*', '*']) {
        match chars.get(3) {
            Some(':') => {
                chars.drain(..4);
            }
            Some('=') => {
                chars.drain(..4);
                flags.quoted = true;
            }
            _ => return Err(err("invalid regular expression: invalid prefix")),
        }
    }
    let mut p = P { chars, i: 0, flags, ncap: 0, depth: 0 };
    let root = p.alt()?;
    if p.i != p.chars.len() {
        return Err(err("parentheses () not balanced"));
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

    pub fn is_match(&self, s: &str) -> Result<bool> {
        Ok(self.find(s)?.is_some())
    }

    /// Najdłuższe dopasowanie na najwcześniejszej pozycji; przechwyty wg preferencji.
    pub fn find(&self, s: &str) -> Result<Option<Match>> {
        self.find_from(s, 0)
    }

    /// Dopasowanie od pozycji `start` (w znakach).
    pub fn find_from(&self, s: &str, start: usize) -> Result<Option<Match>> {
        let chars: Vec<char> = s.chars().collect();
        if start > chars.len() {
            return Ok(None);
        }
        let offs = byte_offsets(s);
        let Some((a, b, caps)) = self.find_at(&chars, start)? else { return Ok(None) };
        Ok(Some(Match {
            start: offs[a],
            end: offs[b],
            caps: caps.iter().map(|c| c.map(|(x, y)| (offs[x], offs[y]))).collect(),
        }))
    }

    /// Wszystkie dopasowania od `start` (w znakach); puste dopasowanie przesuwa o jeden znak.
    pub fn find_all_from(&self, s: &str, start: usize) -> Result<Vec<Match>> {
        let chars: Vec<char> = s.chars().collect();
        if start > chars.len() {
            return Ok(Vec::new());
        }
        let offs = byte_offsets(s);
        let mut out = Vec::new();
        let mut at = start;
        while at <= chars.len() {
            let Some((a, b, caps)) = self.find_at(&chars, at)? else { break };
            out.push(Match {
                start: offs[a],
                end: offs[b],
                caps: caps.iter().map(|c| c.map(|(x, y)| (offs[x], offs[y]))).collect(),
            });
            at = if a == b { b + 1 } else { b };
        }
        Ok(out)
    }

    pub fn needs(&self) -> Need {
        Needs::of(&self.root, self.flags.icase)
    }

    fn find_at(&self, chars: &[char], start: usize) -> Result<Option<(usize, usize, Caps)>> {
        let mut state = MatchState::new();
        for st in start..=chars.len() {
            let mut best: Option<(usize, Caps)> = None;
            let mut caps = vec![None; self.ncap + 1];
            self.seq(std::slice::from_ref(&self.root), chars, st, &mut caps, &mut state, &mut |end: usize, c: &mut Caps, _: &mut MatchState| {
                if best.as_ref().is_none_or(|(e, _)| end > *e) {
                    best = Some((end, c.clone()));
                }
                false // szukamy wszystkich możliwości, żeby wybrać najdłuższą
            });
            if state.failed {
                return Err(sql_err("54000", "regular expression too complex"));
            }
            if let Some((end, caps)) = best {
                return Ok(Some((st, end, caps)));
            }
        }
        Ok(None)
    }

    #[inline]
    fn match_char_atom(&self, node: &Node, c: char) -> Option<bool> {
        match node {
            Node::Char(ch) => Some(same(*ch, c, self.flags.icase)),
            Node::Any => Some(c != '\n' || self.flags.dot_matches_newline()),
            Node::Class { neg, items } => {
                Some(class_contains(items, *neg, c, self.flags) && (c != '\n' || self.flags.dot_matches_newline() || !*neg))
            }
            _ => None,
        }
    }

    /// Przechodzi iteracyjnie po nierozgałęziających się węzłach sekwencji (brak rekursji na długich literałach).
    fn seq(&self, nodes: &[Node], s: &[char], mut pos: usize, caps: &mut Caps, state: &mut MatchState, k: &mut dyn Cont) -> bool {
        let mut idx = 0;
        while idx < nodes.len() {
            if !state.tick() {
                return false;
            }
            match &nodes[idx] {
                Node::Empty => {}
                node @ (Node::Char(_) | Node::Any | Node::Class { .. }) => {
                    if !s.get(pos).is_some_and(|&x| self.match_char_atom(node, x) == Some(true)) {
                        return false;
                    }
                    pos += 1;
                }
                Node::Anchor { start, string_only } => {
                    let ok = if *start {
                        pos == 0 || (!string_only && s[pos - 1] == '\n')
                    } else {
                        pos == s.len() || (!string_only && s[pos] == '\n')
                    };
                    if !ok {
                        return false;
                    }
                }
                Node::Word { kind, neg } => {
                    let before = pos > 0 && is_word(s[pos - 1]);
                    let after = pos < s.len() && is_word(s[pos]);
                    let boundary = match kind {
                        WordKind::Start => !before && after,
                        WordKind::End => before && !after,
                        WordKind::Both => before != after,
                    };
                    if boundary == *neg {
                        return false;
                    }
                }
                Node::Backref(n) => {
                    let Some((a, b)) = caps[*n] else { return false };
                    let len = b - a;
                    if pos + len > s.len() {
                        return false;
                    }
                    for i in 0..len {
                        if !same_text(s[a + i], s[pos + i], self.flags.icase) {
                            return false;
                        }
                    }
                    pos += len;
                }
                branch => {
                    let rest = &nodes[idx + 1..];
                    if rest.is_empty() {
                        return self.one(branch, s, pos, caps, state, k);
                    }
                    return self.one(branch, s, pos, caps, state, &mut |p: usize, c: &mut Caps, st: &mut MatchState| {
                        self.seq(rest, s, p, c, st, k)
                    });
                }
            }
            idx += 1;
        }
        k.run(pos, caps, state)
    }

    fn one(&self, node: &Node, s: &[char], pos: usize, caps: &mut Caps, state: &mut MatchState, k: &mut dyn Cont) -> bool {
        if !state.tick() {
            return false;
        }
        if state.depth >= MAX_MATCH_DEPTH {
            state.failed = true;
            return false;
        }
        state.depth += 1;
        let out = self.one_inner(node, s, pos, caps, state, k);
        state.depth -= 1;
        out
    }

    fn one_inner(&self, node: &Node, s: &[char], pos: usize, caps: &mut Caps, state: &mut MatchState, k: &mut dyn Cont) -> bool {
        match node {
            Node::Empty => k.run(pos, caps, state),
            node @ (Node::Char(_) | Node::Any | Node::Class { .. }) => {
                if s.get(pos).is_some_and(|&x| self.match_char_atom(node, x) == Some(true)) {
                    k.run(pos + 1, caps, state)
                } else {
                    false
                }
            }
            Node::Concat(parts) => self.seq(parts, s, pos, caps, state, k),
            Node::Alt(branches) => branches.iter().any(|b| !state.failed && self.one(b, s, pos, caps, state, k)),
            Node::Repeat { node, min, max, greedy } => self.rep(node, 0, *min, *max, *greedy, s, pos, caps, state, k),
            Node::Group { n, node } => {
                let Some(i) = n else { return self.one(node, s, pos, caps, state, k) };
                let old = caps[*i];
                let ok = self.one(node, s, pos, caps, state, &mut |p: usize, c: &mut Caps, st: &mut MatchState| {
                    let prev = c[*i];
                    c[*i] = Some((pos, p));
                    let ok = k.run(p, c, st);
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
                    if !same_text(s[a + i], s[pos + i], self.flags.icase) {
                        return false;
                    }
                }
                k.run(pos + len, caps, state)
            }
            Node::Look { neg, behind, node } => {
                let mut inner = caps.clone();
                let mut found = false;
                if *behind {
                    // lookbehind: fragment musi kończyć się dokładnie na bieżącej pozycji
                    for st in 0..=pos {
                        if state.failed {
                            return false;
                        }
                        let mut c2 = caps.clone();
                        if self.one(node, s, st, &mut c2, state, &mut |end: usize, _: &mut Caps, _: &mut MatchState| end == pos) {
                            inner = c2;
                            found = true;
                            break;
                        }
                    }
                } else {
                    let mut c2 = caps.clone();
                    if self.one(node, s, pos, &mut c2, state, &mut |_: usize, _: &mut Caps, _: &mut MatchState| true) {
                        inner = c2;
                        found = true;
                    }
                }
                if state.failed {
                    return false;
                }
                if found != *neg {
                    let saved = if found { Some(std::mem::replace(caps, inner)) } else { None };
                    let ok = k.run(pos, caps, state);
                    if !ok
                        && let Some(old) = saved
                    {
                        *caps = old;
                    }
                    ok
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
                if ok { k.run(pos, caps, state) } else { false }
            }
            Node::Word { kind, neg } => {
                let before = pos > 0 && is_word(s[pos - 1]);
                let after = pos < s.len() && is_word(s[pos]);
                let boundary = match kind {
                    WordKind::Start => !before && after,
                    WordKind::End => before && !after,
                    WordKind::Both => before != after,
                };
                if boundary != *neg { k.run(pos, caps, state) } else { false }
            }
        }
    }

    #[allow(clippy::too_many_arguments)] // rekurencyjny matcher: stan powtórzenia + kontynuacja
    fn rep(
        &self,
        node: &Node,
        count: u32,
        min: u32,
        max: Option<u32>,
        greedy: bool,
        s: &[char],
        pos: usize,
        caps: &mut Caps,
        state: &mut MatchState,
        k: &mut dyn Cont,
    ) -> bool {
        // Szybka ścieżka iteracyjna dla prostych atomów jednoznakowych (`a+`, `.*`, `[a-z]+`, `\d+`):
        // zero rekursji na długich napisach i znacznie szybsze dopasowanie.
        if count == 0 && matches!(node, Node::Char(_) | Node::Any | Node::Class { .. }) {
            let cap = max.map_or(s.len() - pos, |m| (m as usize).min(s.len() - pos));
            let mut n = 0usize;
            while n < cap && self.match_char_atom(node, s[pos + n]) == Some(true) {
                n += 1;
            }
            let min = min as usize;
            if n < min {
                return false;
            }
            if greedy {
                for take in (min..=n).rev() {
                    if !state.tick() {
                        return false;
                    }
                    if k.run(pos + take, caps, state) {
                        return true;
                    }
                }
            } else {
                for take in min..=n {
                    if !state.tick() {
                        return false;
                    }
                    if k.run(pos + take, caps, state) {
                        return true;
                    }
                }
            }
            return false;
        }
        let can_more = max.is_none_or(|m| count < m);
        let try_more = |caps: &mut Caps, state: &mut MatchState, k: &mut dyn Cont| {
            can_more
                && !state.failed
                && self.one(node, s, pos, caps, state, &mut |p: usize, c: &mut Caps, st: &mut MatchState| {
                    // Pusty fragment nie może powtarzać się w nieskończoność ponad `min`,
                    // ale wolno go dopasować przy `count < min`, ograniczonym `max` albo raz (dla przechwytów).
                    if p == pos && count >= min && max.is_none() && count > 0 {
                        return false;
                    }
                    self.rep(node, count + 1, min, max, greedy, s, p, c, st, k)
                })
        };
        // kolejność ma znaczenie: zachłanne najpierw próbuje więcej, leniwe najpierw kończy
        if greedy && try_more(caps, state, k) {
            return true;
        }
        if !state.failed && count >= min && k.run(pos, caps, state) {
            return true;
        }
        !greedy && try_more(caps, state, k)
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
            Some(d @ '1'..='9') => {
                let n = d as usize - '0' as usize;
                // nieistniejąca grupa → pusty tekst (jak PostgreSQL; w PG tylko pojedyncza cyfra \1–\9)
                if n <= re.ncap() {
                    out.push_str(m.cap(s, n).unwrap_or(""));
                }
            }
            // nierozpoznany eskap zostaje dosłownie (backslash + znak), jak w PostgreSQL
            Some(x) => {
                out.push('\\');
                out.push(x);
            }
            None => out.push('\\'),
        }
    }
    Ok(out)
}

pub fn replace(source: &str, pattern: &str, repl: &str, flags: &str) -> Result<String> {
    let (f, g) = parse_flags(flags)?;
    let re = compile_with(pattern, f)?;
    let matches = if g { re.find_all_from(source, 0)? } else { re.find_from(source, 0)?.into_iter().collect() };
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
    let (f, g) = parse_flags(flags)?;
    if g {
        return Err(sql_err("22023", "invalid regexp option: \"g\""));
    }
    let re = compile_with(pattern, f)?;
    if pattern.is_empty() {
        return Ok(if source.is_empty() {
            vec![String::new()]
        } else {
            source.chars().map(|c| c.to_string()).collect()
        });
    }
    let matches = re.find_all_from(source, 0)?;
    let mut out = Vec::new();
    let mut last = 0;
    for m in &matches {
        // puste dopasowania nie są punktami podziału (jak w PostgreSQL)
        if m.start == m.end {
            continue;
        }
        out.push(source[last..m.start].to_string());
        last = m.end;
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

/// Flagi bez `g` (podział/liczenie/pozycja/match nie są globalne – PostgreSQL odrzuca `g`).
pub fn parse_flags_no_g(flags: &str) -> Result<Flags> {
    let (f, g) = parse_flags(flags)?;
    if g {
        return Err(sql_err("22023", "invalid regexp option: \"g\""));
    }
    Ok(f)
}

pub fn count(source: &str, pattern: &str, start: i64, flags: &str) -> Result<i64> {
    let f = parse_flags_no_g(flags)?;
    let re = compile_with(pattern, f)?;
    Ok(re.find_all_from(source, start_param(start)?)?.len() as i64)
}

/// Pozycja (w znakach, 1-based) początku (`endoption = 0`) lub końca za (`endoption = 1`)
/// `occurrence`-tego dopasowania lub jego grupy `subexpr`; 0 = brak.
pub fn instr(source: &str, pattern: &str, start: i64, occurrence: i64, endoption: i64, flags: &str, subexpr: i64) -> Result<i64> {
    if occurrence < 1 {
        return Err(sql_err("22023", format!("invalid value for parameter occurrence: {occurrence}")));
    }
    if endoption != 0 && endoption != 1 {
        return Err(sql_err("22023", format!("invalid value for parameter endoption: {endoption}")));
    }
    if subexpr < 0 {
        return Err(sql_err("22023", format!("invalid value for parameter subexpr: {subexpr}")));
    }
    let f = parse_flags_no_g(flags)?;
    let re = compile_with(pattern, f)?;
    let matches = re.find_all_from(source, start_param(start)?)?;
    let Some(m) = matches.get(occurrence as usize - 1) else { return Ok(0) };
    let span = if subexpr == 0 {
        Some((m.start, m.end))
    } else {
        m.caps.get(subexpr as usize).copied().flatten()
    };
    Ok(match span {
        Some((a, b)) => {
            let byte_pos = if endoption == 0 { a } else { b };
            source[..byte_pos].chars().count() as i64 + 1
        }
        None => 0,
    })
}

pub fn like(source: &str, pattern: &str, flags: &str) -> Result<bool> {
    let f = parse_flags_no_g(flags)?;
    compile_with(pattern, f)?.is_match(source)
}

pub fn substr(source: &str, pattern: &str, start: i64, occurrence: i64, flags: &str) -> Result<Option<String>> {
    if occurrence < 1 {
        return Err(sql_err("22023", format!("invalid value for parameter occurrence: {occurrence}")));
    }
    let f = parse_flags_no_g(flags)?;
    let re = compile_with(pattern, f)?;
    let matches = re.find_all_from(source, start_param(start)?)?;
    Ok(matches.get(occurrence as usize - 1).map(|m| m.whole(source).to_string()))
}

/// `substring(x FROM wzorzec)`: pierwsze dopasowanie; z grupami – pierwszy przechwyt.
pub fn substring_regex(source: &str, pattern: &str) -> Result<Option<String>> {
    let re = compile(pattern, false)?;
    Ok(match re.find_from(source, 0)? {
        Some(m) if re.ncap() > 0 => m.cap(source, 1).map(str::to_string),
        Some(m) => Some(m.whole(source).to_string()),
        None => None,
    })
}

/// Co musi zawierać każdy tekst pasujący do wzorca (dla indeksu `gin_trgm_ops`).
#[derive(Debug, Clone, PartialEq)]
pub enum Need {
    /// Taki kawałek tekstu: litery małe, a odstęp znaczy „cokolwiek poza literą i cyfrą albo brzeg tekstu”.
    Piece(String),
    All(Vec<Need>),
    /// Wystarczy jedno z nich.
    Any(Vec<Need>),
}

/// Najwięcej wariantów jednego kawałka (`[ab][cd]` ma 4) i znaków w kawałku. Dłuższe są dzielone, więc wymagają trochę mniej.
const MAX_VARIANTS: usize = 32;
const MAX_PIECE: usize = 200;

/// Zbiera kawałki, idąc po wzorcu od lewej.
struct Needs {
    icase: bool,
    /// Warianty tego, co stoi bezpośrednio przed bieżącym miejscem.
    run: Vec<String>,
    found: Vec<Need>,
}

/// Każdy tekst z `a` połączony z każdym z `b`; `None` = za dużo.
fn joined(a: &[String], b: &[String]) -> Option<Vec<String>> {
    let longest = |l: &[String]| l.iter().map(String::len).max().unwrap_or(0);
    if a.len() * b.len() > MAX_VARIANTS || longest(a) + longest(b) > MAX_PIECE {
        return None;
    }
    let mut out: Vec<String> = a.iter().flat_map(|x| b.iter().map(move |y| format!("{x}{y}"))).collect();
    out.sort_unstable();
    out.dedup();
    Some(out)
}

impl Needs {
    fn of(node: &Node, icase: bool) -> Need {
        let mut n = Needs { icase, run: vec![String::new()], found: Vec::new() };
        n.walk(node);
        n.flush();
        Need::All(n.found)
    }

    /// Kończy bieżący kawałek: dalej stoi coś, czego nie znamy.
    fn flush(&mut self) {
        let run = std::mem::replace(&mut self.run, vec![String::new()]);
        if !run.iter().any(String::is_empty) {
            self.found.push(Need::Any(run.into_iter().map(Need::Piece).collect()));
        }
    }

    fn append(&mut self, next: Vec<String>) {
        match joined(&self.run, &next) {
            Some(run) => self.run = run,
            None => {
                self.flush();
                self.run = next;
            }
        }
    }

    fn walk(&mut self, node: &Node) {
        if let Some(all) = self.variants(node) {
            return self.append(all);
        }
        match node {
            Node::Concat(parts) => parts.iter().for_each(|p| self.walk(p)),
            Node::Group { node, .. } => self.walk(node),
            Node::Alt(list) => {
                self.flush();
                self.found.push(Need::Any(list.iter().map(|n| Needs::of(n, self.icase)).collect()));
            }
            Node::Repeat { node, min: 1.., .. } => {
                self.walk(node);
                self.flush();
                // za ostatnim powtórzeniem stoi reszta wzorca
                if let Some(all) = self.variants(node) {
                    self.run = all;
                }
            }
            _ => self.flush(),
        }
    }

    /// Wszystkie teksty, do których pasuje `node`; `None` = za dużo albo nie wiadomo.
    fn variants(&self, node: &Node) -> Option<Vec<String>> {
        let one = |s: &str| Some(vec![s.to_string()]);
        match node {
            // sprawdzenia bez własnej treści, z których nic nie wynika dla liter obok
            Node::Empty | Node::Look { .. } | Node::Word { neg: true, .. } => one(""),
            // tu kończy się albo zaczyna słowo
            Node::Anchor { .. } | Node::Word { .. } => one(" "),
            Node::Char(c) => Some(vec![self.letter(*c)?]),
            Node::Class { neg, items } => self.class(*neg, items),
            Node::Concat(parts) => parts.iter().try_fold(vec![String::new()], |all, p| joined(&all, &self.variants(p)?)),
            Node::Alt(list) => {
                let mut out = Vec::new();
                for n in list {
                    out.extend(self.variants(n)?);
                    if out.len() > MAX_VARIANTS {
                        return None;
                    }
                }
                Some(out)
            }
            Node::Group { node, .. } => self.variants(node),
            Node::Repeat { node, min, max, .. } => {
                let each = self.variants(node)?;
                if each == [" "] {
                    // ile odstępów, nie ma znaczenia
                    return Some(if *min == 0 { vec![String::new(), " ".into()] } else { each });
                }
                let max = max.filter(|m| *m <= 16)?;
                let mut out = Vec::new();
                let mut power = vec![String::new()];
                for n in 0..=max {
                    if n >= *min {
                        out.extend(power.iter().cloned());
                    }
                    if out.len() > MAX_VARIANTS {
                        return None;
                    }
                    if n < max {
                        power = joined(&power, &each)?;
                    }
                }
                Some(out)
            }
            Node::Any | Node::Backref(_) => None,
        }
    }

    /// Znak wzorca: mała litera albo odstęp. `None`, gdy bez rozróżniania wielkości pasuje też litera o innej małej (`ſ` i `S`).
    fn letter(&self, c: char) -> Option<String> {
        let small = lower(c);
        if self.icase && (lower(upper(c)) != small || lower(small) != small) {
            return None;
        }
        Some(if is_alnum(c) { small } else { ' ' }.to_string())
    }

    fn class(&self, neg: bool, items: &[ClassItem]) -> Option<Vec<String>> {
        let word = |k: &SetKind| matches!(k, SetKind::W | SetKind::Word | SetKind::Alnum);
        if neg {
            // `[^\w]`
            return items.iter().any(|i| matches!(i, ClassItem::Set { kind, neg: false } if word(kind))).then(|| vec![" ".into()]);
        }
        let mut out = Vec::new();
        for i in items {
            match i {
                ClassItem::Ch(c) => out.push(self.letter(*c)?),
                ClassItem::Range(a, b) => {
                    let list: Vec<char> = (*a..=*b).take(MAX_VARIANTS + 1).collect();
                    // bez rozróżniania wielkości do zakresu należą też litery, których w nim nie widać
                    if list.len() > MAX_VARIANTS || self.icase && list.iter().any(|c| c.is_alphabetic()) {
                        return None;
                    }
                    for c in list {
                        out.push(self.letter(c)?);
                    }
                }
                ClassItem::Set { kind, neg: true } if word(kind) => out.push(" ".into()),
                ClassItem::Set { kind: SetKind::Space | SetKind::S | SetKind::Punct | SetKind::Cntrl | SetKind::Blank, neg: false } => out.push(" ".into()),
                ClassItem::Set { .. } => return None,
            }
        }
        out.sort_unstable();
        out.dedup();
        (out.len() <= MAX_VARIANTS).then_some(out)
    }
}

/// Tłumaczy wyrażenie SQL:2003 (`SIMILAR TO`, `substring ... FOR escape`) na zakotwiczone ARE:
/// `%` → `.*`, `_` → `.`, znaki specjalne ARE dosłownie, grupy SQL → `(?:...)`.
/// `extract`: pary `escape"` wyznaczają fragment do wyciągnięcia (grupa 1).
pub fn sql_regex(pattern: &str, escape: Option<char>, extract: bool) -> Result<String> {
    let meta = |c: char| matches!(c, '.' | '^' | '$' | '\\' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|');
    let mut out = String::from("^(?:");
    let mut open = false;
    let mut in_class = false;
    let mut class_start = false;
    let mut cs = pattern.chars().peekable();
    while let Some(c) = cs.next() {
        if in_class {
            if Some(c) == escape {
                let c2 = cs.next().ok_or_else(|| sql_err("22025", "invalid escape string"))?;
                if matches!(c2, '\\' | ']' | '^' | '-') {
                    out.push('\\');
                }
                out.push(c2);
                class_start = false;
                continue;
            }
            if c == '^' && class_start {
                out.push('^');
                // po `[^` pierwszy znak `]` nadal jest dosłowny
                continue;
            }
            if c == ']' && !class_start {
                in_class = false;
                out.push(']');
                continue;
            }
            class_start = false;
            if c == '[' && matches!(cs.peek(), Some(':' | '.' | '=')) {
                let delim = cs.next().unwrap();
                out.push('[');
                out.push(delim);
                while let Some(nc) = cs.next() {
                    out.push(nc);
                    if nc == delim && cs.peek() == Some(&']') {
                        out.push(cs.next().unwrap());
                        break;
                    }
                }
                continue;
            }
            if c == '\\' {
                // `\` wewnątrz klasy w SQL:2003 (gdy escape != '\') to zwykły znak, nie eskap ARE
                out.push_str("\\\\");
                continue;
            }
            out.push(c);
            continue;
        }
        if Some(c) == escape {
            match cs.next() {
                Some('"') if extract => {
                    out.push(if open { ')' } else { '(' });
                    open = !open;
                }
                Some(c2) => {
                    if meta(c2) {
                        out.push('\\');
                    }
                    out.push(c2);
                }
                None => return Err(sql_err("22025", "invalid escape string")),
            }
            continue;
        }
        match c {
            '%' => out.push_str(".*"),
            '_' => out.push('.'),
            '[' => {
                in_class = true;
                class_start = true;
                out.push('[');
            }
            '(' => out.push_str("(?:"),
            '.' | '^' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    if open {
        out.push(')');
    }
    out.push_str(")$");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pattern: &str, s: &str) -> bool {
        compile(pattern, false).unwrap().is_match(s).unwrap()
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
        let mt = re.find("abc").unwrap().unwrap();
        assert_eq!((mt.start, mt.end), (0, 2)); // najdłuższe, nie pierwsze
        let re = compile("(a|ab)(c|bcd)", false).unwrap();
        let mt = re.find("abcd").unwrap().unwrap();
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
        assert!(compile("(?i)abc", false).unwrap().is_match("ABC").unwrap());
        assert!(compile("abc", true).unwrap().is_match("ABC").unwrap());
        assert!(m("(?n)^b", "a\nb"));
        assert!(!m("(?n)a.b", "a\nb"));
        assert!(m("(?x)a b c # komentarz\n", "abc"));
        assert!(m("(?q)a.b", "a.b"));
        assert!(!m("(?q)a.b", "axb"));
        assert!(m("***:a.b", "a.b"));
    }

    #[test]
    fn errors() {
        for p in ["[", "(", "a)", "*", "a{2,1}", r"\q", "a{1", "(a"] {
            assert!(compile(p, false).is_err(), "{p}");
        }
        assert!(compile(r"\1", false).is_err()); // brak grupy 1
        assert!(compile("a{256}", false).is_err());
    }

    #[test]
    fn lookbehind_and_comments() {
        assert!(m(r"(?<=a)b", "ab"));
        assert!(!m(r"(?<=a)b", "cb"));
        assert!(m(r"(?<!a)b", "cb"));
        assert!(!m(r"(?<!a)b", "ab"));
        assert!(m("a(?#komentarz)b", "ab"));
        assert!(m("(?i)abc", "ABC"));
    }

    #[test]
    fn letters_outside_ascii() {
        let is = |text: &str, pattern: &str, flags: &str| compile_with(pattern, parse_flags(flags).unwrap().0).unwrap().is_match(text).unwrap();
        for (text, pattern) in [("ŻÓŁW", "żółw"), ("żółw", "ŻÓŁW"), ("żŻ", r"^(.)\1$"), ("Ą", "[ą-ć]"), ("żółw", "^[[:upper:]]+$"), ("Σ", "ς")] {
            assert!(is(text, pattern, "i"), "{text} ~* {pattern}");
            assert!(!is(text, pattern, ""), "{text} ~ {pattern}");
        }
        for (text, pattern) in [("zażółć", r"^\w+$"), ("a ż b", r"\mż\M"), ("ŻÓŁW", "^[[:upper:]]+$"), ("„", "[[:punct:]]"), ("a\u{2003}b", r"\s")] {
            assert!(is(text, pattern, ""), "{text} ~ {pattern}");
        }
        assert!(!is("a\u{a0}b", r"\s", "") && !is("٣", r"\d", "") && !is("ż", r"\W", ""));
    }
}
