//! Silnik wyrażeń regularnych ARE jak w PostgreSQL (Henry Spencer), pisany od zera.
//!
//! Semantyka: dopasowanie na najwcześniejszej pozycji, najdłuższe albo najkrótsze według pierwszego kwantyfikatora ([`matcher`]). Obsługiwane: alternatywa, grupy (także `(?:...)`),
//! kwantyfikatory zachłanne i leniwe (`*?`, `{n,m}?`), klasy znaków z zakresami i klasami POSIX
//! (`[:alpha:]`), kotwice `^`/`$`, granice słów `\m`/`\M`/`\y`/`\Y`, `\A`/`\Z`, eskapy `\d`/`\s`/`\w`
//! i ich negacje, backreferencje `\1`–`\9`, lookahead `(?=...)`/`(?!...)`, lookbehind `(?<=...)`/`(?<!...)`,
//! komentarze `(?#...)`, opcje wstawione `(?i)`, `(?n)`, `(?q)`, `(?x)`, `(?w)`, prefiksy `***:` (ARE) i `***=` (literał).

use crate::error::{Error, Result, sql_err};

mod matcher;

pub use matcher::Match;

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
    /// `greedy`: `None` = `{n}`, które nie ma własnej chęci i przejmuje ją od powtarzanej części
    Repeat { node: Box<Node>, min: u32, max: Option<u32>, greedy: Option<bool> },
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

struct P {
    chars: Vec<char>,
    i: usize,
    flags: Flags,
    ncap: usize,
    depth: usize,
    /// W ilu `(?=...)` i podobnych jesteśmy: nawiasy w środku nie są grupami, a odwołania są błędem (jak w PostgreSQL).
    looks: usize,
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
        // warunku, który nie zabiera znaków, nie da się powtarzać (jak w PostgreSQL)
        if matches!(atom, Node::Anchor { .. } | Node::Word { .. } | Node::Look { .. }) {
            return Ok(atom);
        }
        let mut fixed = false;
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
            Some('{') if self.opens_count() => {
                // {n}, {n,}, {n,m}; zaczęte cyfrą musi być poprawne (PostgreSQL: błąd, nie literał)
                self.i += 1;
                self.skip_x();
                let n = self.number()?.ok_or_else(|| err("braces not balanced"))?;
                self.skip_x();
                match self.peek() {
                    Some('}') => {
                        self.i += 1;
                        fixed = true;
                        (n, Some(n))
                    }
                    Some(',') => {
                        self.i += 1;
                        self.skip_x();
                        let m = self.number()?;
                        self.skip_x();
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
        let greedy = (!fixed).then_some(greedy);
        Ok(Node::Repeat { node: Box::new(atom), min, max, greedy })
    }

    /// Czy `{` zaczyna liczbę powtórzeń, a nie jest zwykłym znakiem.
    fn opens_count(&mut self) -> bool {
        let before = self.i;
        self.i += 1;
        self.skip_x();
        let digit = self.peek().is_some_and(|c| c.is_ascii_digit());
        self.i = before;
        digit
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
                self.escape()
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
                    self.looks += 1;
                    let node = self.alt()?;
                    self.looks -= 1;
                    if !self.eat(')') {
                        return Err(err("parentheses () not balanced"));
                    }
                    return Ok(Node::Look { neg, behind: false, node: Box::new(node) });
                }
                Some('<') if matches!(self.chars.get(self.i + 1), Some('=') | Some('!')) => {
                    let neg = self.chars[self.i + 1] == '!';
                    self.i += 2;
                    self.looks += 1;
                    let node = self.alt()?;
                    self.looks -= 1;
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
        let n = (self.looks == 0).then(|| {
            self.ncap += 1;
            self.ncap
        });
        let node = self.alt()?;
        if !self.eat(')') {
            return Err(err("parentheses () not balanced"));
        }
        Ok(Node::Group { n, node: Box::new(node) })
    }

    /// Eskap poza nawiasami kwadratowymi.
    fn escape(&mut self) -> Result<Node> {
        let c = self.peek().ok_or_else(|| err("\\ at end of pattern"))?;
        self.i += 1;
        if let Some((kind, neg)) = set_escape(c) {
            return Ok(Node::Class { neg: false, items: vec![ClassItem::Set { kind, neg }] });
        }
        match c {
            'm' => Ok(Node::Word { kind: WordKind::Start, neg: false }),
            'M' => Ok(Node::Word { kind: WordKind::End, neg: false }),
            'y' => Ok(Node::Word { kind: WordKind::Both, neg: false }),
            'Y' => Ok(Node::Word { kind: WordKind::Both, neg: true }),
            'A' => Ok(Node::Anchor { start: true, string_only: true }),
            'Z' => Ok(Node::Anchor { start: false, string_only: true }),
            '1'..='9' if let Some(n) = self.backref(c) => {
                if self.looks > 0 {
                    return Err(err("invalid backreference number"));
                }
                Ok(Node::Backref(n))
            }
            _ => self.char_escape(c).map(Node::Char),
        }
    }

    /// Numer grupy po `\`, którego pierwsza cyfra jest już przeczytana. Jedna cyfra to zawsze odwołanie, kilka tylko wtedy, gdy taka grupa
    /// już jest; inaczej to kod ósemkowy znaku (jak w PostgreSQL).
    fn backref(&mut self, first: char) -> Option<usize> {
        let before = self.i;
        let mut n = first as usize - '0' as usize;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            n = n.saturating_mul(10).saturating_add(d as usize);
            self.i += 1;
        }
        if self.i == before || n <= self.ncap {
            return Some(n);
        }
        self.i = before;
        None
    }

    /// Eskap, który oznacza jeden znak; `c` stoi zaraz za `\`.
    fn char_escape(&mut self, c: char) -> Result<char> {
        Ok(match c {
            'a' => '\u{7}',
            'b' => '\u{8}',
            'B' => '\\',
            'e' => '\u{1b}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'v' => '\u{b}',
            'c' => {
                let x = self.peek().ok_or_else(|| err("\\c at end of pattern"))?;
                self.i += 1;
                char::from(x as u8 & 0x1f)
            }
            'x' => {
                // dowolnie wiele cyfr, ale zawsze jeden znak
                let mut v = self.hex(1)?;
                while let Some(d) = self.peek().and_then(|c| c.to_digit(16)) {
                    v = v.saturating_mul(16).saturating_add(d);
                    self.i += 1;
                }
                char::from_u32(v).ok_or_else(|| err("invalid hexadecimal escape"))?
            }
            'u' | 'U' => char::from_u32(self.hex(if c == 'u' { 4 } else { 8 })?).ok_or_else(|| err("invalid Unicode escape"))?,
            '0'..='7' => {
                let mut v = c as u32 - '0' as u32;
                for _ in 0..2 {
                    let Some(d) = self.peek().and_then(|c| c.to_digit(8)) else { break };
                    if v * 8 + d > 0xff {
                        break;
                    }
                    v = v * 8 + d;
                    self.i += 1;
                }
                char::from(v as u8)
            }
            _ if c.is_ascii_alphanumeric() => return Err(err(&format!("invalid escape \\{c}"))),
            _ => c,
        })
    }

    fn hex(&mut self, n: usize) -> Result<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let c = self.peek().ok_or_else(|| err("invalid hexadecimal escape"))?;
            let d = c.to_digit(16).ok_or_else(|| err("invalid hexadecimal escape"))?;
            v = v.saturating_mul(16).saturating_add(d);
            self.i += 1;
        }
        Ok(v)
    }

    fn class(&mut self) -> Result<Node> {
        // granice słów w zapisie POSIX
        for (text, kind) in [("[:<:]]", WordKind::Start), ("[:>:]]", WordKind::End)] {
            if self.chars[self.i..].iter().copied().take(6).eq(text.chars()) {
                self.i += 6;
                return Ok(Node::Word { kind, neg: false });
            }
        }
        let neg = self.eat('^');
        let mut items: Vec<ClassItem> = Vec::new();
        let mut first = true;
        loop {
            let c = self.peek().ok_or_else(|| err("missing ]"))?;
            if c == ']' && !first {
                self.i += 1;
                break;
            }
            let lo = self.class_char()?;
            // `-` na początku albo na końcu jest zwykłym znakiem, a między znakami robi zakres
            let dashed = self.peek() == Some('-') && self.chars.get(self.i + 1).is_some_and(|c| *c != ']');
            let after_range = !first && c == '-' && self.chars.get(self.i).is_some_and(|c| *c != ']') && !dashed;
            first = false;
            if after_range {
                return Err(err("invalid character range"));
            }
            if !dashed {
                items.push(match lo {
                    ClassChar::Ch(c) => ClassItem::Ch(c),
                    ClassChar::Set(kind, neg) => ClassItem::Set { kind, neg },
                    ClassChar::Same(c) => ClassItem::Ch(c),
                });
                continue;
            }
            self.i += 1;
            match (lo, self.class_char()?) {
                (ClassChar::Ch(a), ClassChar::Ch(b)) if a <= b => items.push(ClassItem::Range(a, b)),
                _ => return Err(err("invalid character range")),
            }
        }
        Ok(Node::Class { neg, items })
    }

    /// `[:name:]`, `[[.x.]]`, `[[=x=]]`; `None` = zwykły `[` (literał).
    fn bracket_class(&mut self) -> Result<Option<ClassChar>> {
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
                    return Ok(Some(ClassChar::Set(kind, false)));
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
                    return Ok(Some(if close == '.' { ClassChar::Ch(c) } else { ClassChar::Same(c) }));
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
        // klasy POSIX [:alpha:], znaki [.x.] i klasy równoważności [=x=]
        if c == '['
            && let Some(found) = self.bracket_class()?
        {
            return Ok(found);
        }
        self.i += 1;
        if c != '\\' {
            return Ok(ClassChar::Ch(c));
        }
        let e = self.peek().ok_or_else(|| err("\\ at end of pattern"))?;
        self.i += 1;
        if let Some((kind, neg)) = set_escape(e) {
            return Ok(ClassChar::Set(kind, neg));
        }
        if matches!(e, '1'..='9') && self.backref(e).is_some() {
            return Err(err("invalid escape \\ sequence"));
        }
        self.char_escape(e).map(ClassChar::Ch)
    }
}

enum ClassChar {
    Ch(char),
    Set(SetKind, bool),
    /// `[=x=]`: ten sam znak, ale nie może być końcem zakresu.
    Same(char),
}

/// `\d`, `\s`, `\w` i ich przeczenia.
fn set_escape(c: char) -> Option<(SetKind, bool)> {
    Some(match c {
        'd' => (SetKind::D, false),
        'D' => (SetKind::D, true),
        's' => (SetKind::S, false),
        'S' => (SetKind::S, true),
        'w' => (SetKind::W, false),
        'W' => (SetKind::W, true),
        _ => return None,
    })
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
            _ => return Err(sql_err("22023", format!("invalid regular expression option: \"{c}\""))),
        }
    }
    Ok((f, g))
}

pub fn compile_with(pattern: &str, mut flags: Flags) -> Result<Regex> {
    if flags.quoted && (flags.extended || flags.newline || flags.partial || flags.weird) {
        return Err(err("invalid argument to regex function"));
    }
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
            _ => return Err(err("quantifier operand invalid")),
        }
    }
    let mut p = P { chars, i: 0, flags, ncap: 0, depth: 0, looks: 0 };
    let root = p.alt()?;
    if p.i != p.chars.len() {
        return Err(err("parentheses () not balanced"));
    }
    let ncap = p.ncap;
    // backreferencje muszą wskazywać grupy zamknięte wcześniej
    matcher::check_backrefs(&root, &mut Vec::new())?;
    Ok(Regex { root, ncap, flags: p.flags })
}

impl Regex {
    pub fn ncap(&self) -> usize {
        self.ncap
    }

    pub fn needs(&self) -> Need {
        Needs::of(&self.root, self.flags.icase)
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
    replace_from(source, &re, repl, 0, if g { 0 } else { 1 })
}

/// `regexp_replace` z początkiem i numerem dopasowania (`n`: 0 = wszystkie, brak = pierwsze).
pub fn replace_nth(source: &str, pattern: &str, repl: &str, start: i64, n: Option<i64>, flags: &str) -> Result<String> {
    let start = start_param(start)?;
    let n = n.unwrap_or(1);
    let n = usize::try_from(n).map_err(|_| bad_param("n", n))?;
    let (f, _) = parse_flags(flags)?;
    replace_from(source, &compile_with(pattern, f)?, repl, start, n)
}

fn replace_from(source: &str, re: &Regex, repl: &str, start: usize, n: usize) -> Result<String> {
    let mut matches = if n == 1 { re.find_from(source, start)?.into_iter().collect() } else { re.find_all_from(source, start)? };
    if n > 1 {
        matches = matches.into_iter().skip(n - 1).take(1).collect();
    }
    let mut out = String::new();
    let mut last = 0;
    for m in &matches {
        out.push_str(&source[last..m.start]);
        out.push_str(&expand_replacement(re, m, source, repl)?);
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
        return Err(sql_err("22023", "invalid regular expression option: \"g\""));
    }
    let re = compile_with(pattern, f)?;
    let matches = re.find_all_from(source, 0)?;
    let mut out = Vec::new();
    let (mut last, mut previous) = (0, 0);
    for m in &matches {
        // jak w PostgreSQL: dopasowanie na końcu tekstu albo puste zaraz za poprzednim (i na początku) nie dzieli
        if m.start < source.len() && m.end > previous {
            out.push(source[last..m.start].to_string());
            last = m.end;
        }
        previous = m.end;
    }
    out.push(source[last..].to_string());
    Ok(out)
}

fn bad_param(name: &str, value: i64) -> Error {
    sql_err("22023", format!("invalid value for parameter \"{name}\": {value}"))
}

fn start_param(start: i64) -> Result<usize> {
    if start < 1 {
        return Err(bad_param("start", start));
    }
    Ok((start - 1) as usize)
}

/// Flagi bez `g` (podział/liczenie/pozycja/match nie są globalne – PostgreSQL odrzuca `g`).
pub fn parse_flags_no_g(flags: &str) -> Result<Flags> {
    let (f, g) = parse_flags(flags)?;
    if g {
        return Err(sql_err("22023", "invalid regular expression option: \"g\""));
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
        return Err(bad_param("n", occurrence));
    }
    if endoption != 0 && endoption != 1 {
        return Err(bad_param("endoption", endoption));
    }
    if subexpr < 0 {
        return Err(bad_param("subexpr", subexpr));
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

pub fn substr(source: &str, pattern: &str, start: i64, occurrence: i64, flags: &str, subexpr: i64) -> Result<Option<String>> {
    if occurrence < 1 {
        return Err(bad_param("n", occurrence));
    }
    if subexpr < 0 {
        return Err(bad_param("subexpr", subexpr));
    }
    let f = parse_flags_no_g(flags)?;
    let re = compile_with(pattern, f)?;
    let matches = re.find_all_from(source, start_param(start)?)?;
    let Some(m) = matches.get(occurrence as usize - 1) else { return Ok(None) };
    Ok(if subexpr == 0 { Some(m.whole(source)) } else { m.cap(source, subexpr as usize) }.map(str::to_string))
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
        assert!(m(r"\101", "A"));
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
