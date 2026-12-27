//! Typy wyszukiwania pełnotekstowego: `tsvector` (posortowane słowa z pozycjami i wagami) i `tsquery` (drzewo
//! warunków na słowach). Tekst wejściowy i wyjściowy, limity i komunikaty błędów jak w PostgreSQL; budowa w pamięci,
//! zapis w pliku i kolejność wartości są nasze.
//!
//! Kolejność (`ORDER BY`, `<`, indeks B+drzewa) to porównanie postaci binarnej (`encode`) – deterministyczna, ale **inna niż
//! w PostgreSQL**, gdzie wynika z rozmiaru struktury w pamięci i sum CRC (decyzja właściciela: tego nie odtwarzamy). Równość
//! jest taka jak w PostgreSQL.
//!
//! Drzewo `tsquery`: łańcuch tego samego operatora rosnący w lewo (`a & b & c` = `(a & b) & c`, tak buduje go parser
//! PostgreSQL) to jeden węzeł z listą dzieci – głębokość nie rośnie z długością tekstu w `plainto_tsquery`. Zagnieżdżenie
//! w prawo (`a & (b & c)`) zostaje osobnym węzłem, więc równość i tekst są jak w PostgreSQL.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use super::codec::{Reader, put_varint};
use crate::error::{Error, Result, sql_err};

/// Najdłuższe słowo w bajtach (`MAXSTRLEN` w PostgreSQL).
pub(crate) const MAX_LEXEME: usize = (1 << 11) - 1;
/// Limit łącznej długości słów i pozycji `tsvector` (`MAXSTRPOS`).
pub(crate) const MAX_TEXT: usize = (1 << 20) - 1;
/// Największa pozycja słowa; dalsze są do niej obcinane (`MAXENTRYPOS - 1`).
pub(crate) const MAX_POS: u16 = (1 << 14) - 1;
/// Najwięcej pozycji jednego słowa (`MAXNUMPOS`).
pub(crate) const MAX_POSITIONS: usize = 256;
/// Największy odstęp w `<N>`.
pub(crate) const MAX_DISTANCE: u16 = 1 << 14;
/// Najwyższe drzewo `tsquery` (ochrona stosu; PostgreSQL ma tu limit głębokości stosu, `54001`).
const MAX_DEPTH: usize = 500;
/// Najwyższe drzewo w pliku: do 0.13.0 powstawały takie do 1000 poziomów.
const MAX_STORED_DEPTH: usize = 1000;
/// Najwięcej operatorów czekających na jednym poziomie nawiasów (`STACKDEPTH` w PostgreSQL).
const MAX_PENDING: usize = 32;

// ---------------------------------------------------------------- tsvector

/// Pozycja słowa z wagą: bity 0–13 pozycja (1..=16383), 14–15 waga (3 = A, 2 = B, 1 = C, 0 = D).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Position(u16);

impl Position {
    pub(crate) fn new(pos: u16, weight: u8) -> Position {
        Position(pos.min(MAX_POS) | u16::from(weight & 3) << 14)
    }

    pub(crate) fn pos(self) -> u16 {
        self.0 & MAX_POS
    }

    /// 3 = A ... 0 = D
    pub(crate) fn weight(self) -> u8 {
        (self.0 >> 14) as u8
    }

    pub(crate) fn with_weight(self, weight: u8) -> Position {
        Position::new(self.pos(), weight)
    }
}

/// Słowo `tsvector`; puste `positions` = słowo bez pozycji (np. po `strip`).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Lexeme {
    pub word: Box<str>,
    pub positions: Box<[Position]>,
}

/// Wartość typu `tsvector`: słowa posortowane po bajtach, bez powtórzeń, każde z rosnącymi pozycjami.
/// Tekst jak w PostgreSQL: `'cat':3 'fat':2,4A`.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct TsVector(Arc<[Lexeme]>);

impl TsVector {
    /// Czyta `tsvector` z tekstu (składnia jak w PostgreSQL; błąd: `42601`).
    pub fn parse(text: &str) -> Result<TsVector> {
        let mut sc = Scanner::new(text, Mode::Vector);
        let mut words = Vec::new();
        let mut used = 0usize;
        while let Some((word, positions)) = sc.word()? {
            if word.len() > MAX_LEXEME {
                return Err(sql_err(
                    "54000",
                    format!("word is too long ({} bytes, max {MAX_LEXEME} bytes)", word.len()),
                ));
            }
            if used > MAX_TEXT {
                return Err(too_long(used));
            }
            used += word.len();
            words.push(Lexeme { word: word.into(), positions: positions.into() });
        }
        TsVector::build(words)
    }

    /// Sortuje słowa, łączy powtórzone (ich pozycje) i sprawdza limit rozmiaru – jak `tsvectorin`.
    pub(crate) fn build(mut words: Vec<Lexeme>) -> Result<TsVector> {
        words.sort_by(|a, b| a.word.cmp(&b.word));
        let mut out: Vec<Lexeme> = Vec::with_capacity(words.len());
        for w in words {
            match out.last_mut() {
                Some(last) if last.word == w.word => {
                    if !w.positions.is_empty() {
                        let mut all = std::mem::take(&mut last.positions).into_vec();
                        all.extend_from_slice(&w.positions);
                        last.positions = all.into();
                    }
                }
                _ => out.push(w),
            }
        }
        let mut size = 0usize;
        for l in &mut out {
            l.positions = unique_positions(std::mem::take(&mut l.positions).into_vec()).into();
            size += l.word.len();
            if !l.positions.is_empty() {
                // jak w PostgreSQL: pozycje wyrównane do 2 bajtów, przed nimi ich liczba (2 B)
                size = size.next_multiple_of(2) + 2 + 2 * l.positions.len();
            }
        }
        if size > MAX_TEXT {
            return Err(too_long(size));
        }
        Ok(TsVector(out.into()))
    }


    pub(crate) fn lexemes(&self) -> &[Lexeme] {
        &self.0
    }



    /// Postać binarna (w wierszu i w kluczu): `[n varint]`, każde słowo `[długość varint][UTF-8][liczba pozycji varint]
    /// [pozycje u16 LE]`. Porównanie tych bajtów to kolejność `tsvector` w Jadeite.
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, self.0.len() as u64);
        for l in self.0.iter() {
            put_varint(out, l.word.len() as u64);
            out.extend(l.word.as_bytes());
            put_varint(out, l.positions.len() as u64);
            for p in l.positions.iter() {
                out.extend(p.0.to_le_bytes());
            }
        }
    }

    /// Odczyt z pliku: wszystko sprawdzone (kolejność, limity, UTF-8); `None` = uszkodzone dane.
    pub(crate) fn decode(r: &mut Reader<'_>) -> Option<TsVector> {
        let n = r.len().ok()?;
        if n > r.0.len() {
            return None;
        }
        let mut words: Vec<Lexeme> = Vec::with_capacity(n);
        for _ in 0..n {
            let len = r.len().ok()?;
            if len == 0 || len > MAX_LEXEME {
                return None;
            }
            let word = std::str::from_utf8(r.bytes(len).ok()?).ok()?;
            if words.last().is_some_and(|l| *l.word >= *word) {
                return None;
            }
            let count = r.len().ok()?;
            if count > MAX_POSITIONS {
                return None;
            }
            let mut positions = Vec::with_capacity(count);
            for _ in 0..count {
                let p = Position(u16::from_le_bytes(r.array().ok()?));
                if p.pos() == 0 || positions.last().is_some_and(|q: &Position| q.pos() >= p.pos()) {
                    return None;
                }
                positions.push(p);
            }
            words.push(Lexeme { word: word.into(), positions: positions.into() });
        }
        Some(TsVector(words.into()))
    }
}

fn too_long(size: usize) -> Error {
    sql_err("54000", format!("string is too long for tsvector ({size} bytes, max {MAX_TEXT} bytes)"))
}

/// Pozycje rosnąco, bez powtórzeń (przy tej samej pozycji zostaje wyższa waga), najwyżej [`MAX_POSITIONS`]
/// i nic za [`MAX_POS`] – jak `uniquePos` w PostgreSQL.
pub(crate) fn unique_positions(mut all: Vec<Position>) -> Vec<Position> {
    if all.len() <= 1 {
        return all;
    }
    all.sort_by_key(|p| p.pos());
    let mut out: Vec<Position> = Vec::with_capacity(all.len().min(MAX_POSITIONS));
    for p in all {
        let full = out.len() >= MAX_POSITIONS;
        match out.last_mut() {
            Some(last) if last.pos() == p.pos() => {
                if p.weight() > last.weight() {
                    *last = p;
                }
            }
            Some(last) if full || last.pos() == MAX_POS => break,
            _ => out.push(p),
        }
    }
    out
}

impl fmt::Display for TsVector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, l) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            write_quoted(f, &l.word)?;
            for (j, p) in l.positions.iter().enumerate() {
                f.write_str(if j == 0 { ":" } else { "," })?;
                write!(f, "{}", p.pos())?;
                match p.weight() {
                    3 => f.write_str("A")?,
                    2 => f.write_str("B")?,
                    1 => f.write_str("C")?,
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

impl fmt::Debug for TsVector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("TsVector").field(&self.to_string()).finish()
    }
}

impl FromStr for TsVector {
    type Err = Error;
    fn from_str(s: &str) -> Result<TsVector> {
        TsVector::parse(s)
    }
}

/// `'słowo'` z podwojonymi `'` i `\`.
fn write_quoted(f: &mut fmt::Formatter<'_>, word: &str) -> fmt::Result {
    f.write_str("'")?;
    for c in word.chars() {
        if c == '\'' || c == '\\' {
            write!(f, "{c}")?;
        }
        write!(f, "{c}")?;
    }
    f.write_str("'")
}

// ---------------------------------------------------------------- tsquery

/// Słowo w zapytaniu: `weights` – maska wag (8 = A, 4 = B, 2 = C, 1 = D; 0 = dowolna), `prefix` – `słowo:*`.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Operand {
    pub word: Box<str>,
    pub weights: u8,
    pub prefix: bool,
}

/// Węzeł zapytania. `And`, `Or` i `Phrase` mają co najmniej dwoje dzieci; pierwsze dziecko nigdy nie jest węzłem tego
/// samego rodzaju (łańcuch w lewo jest spłaszczony). `Phrase`: `distances[i]` to odstęp między dzieckiem `i` a `i + 1`.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Node {
    Word(Operand),
    Not(Box<Node>),
    And(Vec<Node>),
    Or(Vec<Node>),
    Phrase(Vec<Node>, Vec<u16>),
}

/// Operator dwuargumentowy (do budowy drzewa).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Op {
    And,
    Or,
    /// odstęp `<N>`
    Phrase(u16),
}

impl Op {
    /// Siła wiązania jak w PostgreSQL: `!` 4, `<->` 3, `&` 2, `|` 1.
    fn priority(self) -> u8 {
        match self {
            Op::Or => 1,
            Op::And => 2,
            Op::Phrase(_) => 3,
        }
    }
}

impl Node {
    fn priority(&self) -> u8 {
        match self {
            Node::Word(_) => 5,
            Node::Not(_) => 4,
            Node::Phrase(..) => 3,
            Node::And(_) => 2,
            Node::Or(_) => 1,
        }
    }

    /// `left op right` z dopisaniem do łańcucha, gdy `left` to ten sam operator (lewostronne łączenie).
    pub(crate) fn binary(op: Op, left: Node, right: Node) -> Node {
        match (op, left) {
            (Op::And, Node::And(mut c)) | (Op::Or, Node::Or(mut c)) => {
                c.push(right);
                if op == Op::And { Node::And(c) } else { Node::Or(c) }
            }
            (Op::Phrase(d), Node::Phrase(mut c, mut ds)) => {
                c.push(right);
                ds.push(d);
                Node::Phrase(c, ds)
            }
            (Op::And, left) => Node::And(vec![left, right]),
            (Op::Or, left) => Node::Or(vec![left, right]),
            (Op::Phrase(d), left) => Node::Phrase(vec![left, right], vec![d]),
        }
    }

    /// Liczba elementów jak w postaci PostgreSQL (słowa i operatory; `numnode`).
    pub(crate) fn count(&self) -> usize {
        match self {
            Node::Word(_) => 1,
            Node::Not(c) => 1 + c.count(),
            Node::And(c) | Node::Or(c) | Node::Phrase(c, _) => c.len() - 1 + c.iter().map(Node::count).sum::<usize>(),
        }
    }

    fn depth(&self) -> usize {
        match self {
            Node::Word(_) => 1,
            Node::Not(c) => 1 + c.depth(),
            Node::And(c) | Node::Or(c) | Node::Phrase(c, _) => 1 + c.iter().map(Node::depth).max().unwrap_or(0),
        }
    }

    /// Wypisanie jak `infix` w PostgreSQL: nawias `( ... )`, gdy dziecko wiąże słabiej niż rodzic, oraz wokół frazy
    /// po prawej stronie frazy.
    fn write(&self, f: &mut fmt::Formatter<'_>, parent: u8, right_of_phrase: bool) -> fmt::Result {
        match self {
            Node::Word(o) => {
                write_quoted(f, &o.word)?;
                if o.weights != 0 || o.prefix {
                    f.write_str(":")?;
                    if o.prefix {
                        f.write_str("*")?;
                    }
                    for (bit, c) in [(8, "A"), (4, "B"), (2, "C"), (1, "D")] {
                        if o.weights & bit != 0 {
                            f.write_str(c)?;
                        }
                    }
                }
                Ok(())
            }
            Node::Not(c) => {
                let paren = 4 < parent;
                if paren {
                    f.write_str("( ")?;
                }
                f.write_str("!")?;
                c.write(f, 4, false)?;
                if paren {
                    f.write_str(" )")?;
                }
                Ok(())
            }
            Node::And(c) | Node::Or(c) | Node::Phrase(c, _) => {
                let p = self.priority();
                let phrase = matches!(self, Node::Phrase(..));
                let paren = p < parent || (phrase && right_of_phrase);
                if paren {
                    f.write_str("( ")?;
                }
                for (i, child) in c.iter().enumerate() {
                    if i > 0 {
                        match self {
                            Node::And(_) => f.write_str(" & ")?,
                            Node::Or(_) => f.write_str(" | ")?,
                            Node::Phrase(_, d) if d[i - 1] == 1 => f.write_str(" <-> ")?,
                            Node::Phrase(_, d) => write!(f, " <{}> ", d[i - 1])?,
                            _ => {}
                        }
                    }
                    child.write(f, p, i > 0 && phrase)?;
                }
                if paren {
                    f.write_str(" )")?;
                }
                Ok(())
            }
        }
    }

    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Node::Word(o) => {
                out.push(1);
                out.push(o.weights | u8::from(o.prefix) << 4);
                put_varint(out, o.word.len() as u64);
                out.extend(o.word.as_bytes());
            }
            Node::Not(c) => {
                out.push(2);
                c.encode(out);
            }
            Node::And(c) | Node::Or(c) => {
                out.push(if matches!(self, Node::And(_)) { 3 } else { 4 });
                put_varint(out, c.len() as u64);
                for child in c {
                    child.encode(out);
                }
            }
            Node::Phrase(c, d) => {
                out.push(5);
                put_varint(out, c.len() as u64);
                for &d in d {
                    out.extend(d.to_le_bytes());
                }
                for child in c {
                    child.encode(out);
                }
            }
        }
    }

    /// Drzewo z zapisu, bez rekurencji: drzewo ma do [`MAX_STORED_DEPTH`] poziomów, a wątek Javy ma mały stos.
    fn decode(r: &mut Reader<'_>) -> Option<Node> {
        struct Open {
            tag: u8,
            left: usize,
            children: Vec<Node>,
            distances: Vec<u16>,
        }
        let mut open: Vec<Open> = Vec::new();
        loop {
            if open.len() >= MAX_STORED_DEPTH {
                return None;
            }
            let mut done = match r.u8().ok()? {
                1 => {
                    let flags = r.u8().ok()?;
                    if flags > 0x1F {
                        return None;
                    }
                    let len = r.len().ok()?;
                    if len > MAX_LEXEME {
                        return None;
                    }
                    let word = std::str::from_utf8(r.bytes(len).ok()?).ok()?;
                    Node::Word(Operand { word: word.into(), weights: flags & 0xF, prefix: flags & 0x10 != 0 })
                }
                2 => {
                    open.push(Open { tag: 2, left: 1, children: Vec::new(), distances: Vec::new() });
                    continue;
                }
                tag @ (3..=5) => {
                    let n = r.len().ok()?;
                    if n < 2 || n > r.0.len() {
                        return None;
                    }
                    let mut distances = Vec::new();
                    if tag == 5 {
                        for _ in 1..n {
                            let d = u16::from_le_bytes(r.array().ok()?);
                            if d > MAX_DISTANCE {
                                return None;
                            }
                            distances.push(d);
                        }
                    }
                    open.push(Open { tag, left: n, children: Vec::new(), distances });
                    continue;
                }
                _ => return None,
            };
            // gotowy węzeł domyka każdy operator, któremu brakowało już tylko jego
            loop {
                let Some(top) = open.last_mut() else { return Some(done) };
                top.children.push(done);
                top.left -= 1;
                if top.left > 0 {
                    break;
                }
                let mut top = open.pop()?;
                done = match top.tag {
                    2 => Node::Not(Box::new(top.children.pop()?)),
                    3 => Node::And(top.children),
                    4 => Node::Or(top.children),
                    _ => Node::Phrase(top.children, top.distances),
                };
                // pierwsze dziecko nie może być tym samym operatorem (postać kanoniczna – inaczej równość by kłamała)
                if let Node::And(c) | Node::Or(c) | Node::Phrase(c, _) = &done
                    && std::mem::discriminant(&c[0]) == std::mem::discriminant(&done)
                {
                    return None;
                }
            }
        }
    }
}

/// Wartość typu `tsquery`; pusta (`''::tsquery`) nie ma drzewa. Tekst jak w PostgreSQL: `'fat' & ( 'rat' | 'cat' )`.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct TsQuery(Option<Arc<Node>>);

impl TsQuery {
    /// Czyta `tsquery` z tekstu (składnia jak w PostgreSQL; błąd: `42601`).
    pub fn parse(text: &str) -> Result<TsQuery> {
        parse_query(text, Mode::Query, &mut |o| Ok(Part::node(Node::Word(o))))
    }


    pub(crate) fn new(root: Option<Node>) -> Result<TsQuery> {
        if root.as_ref().is_some_and(|n| n.depth() > MAX_DEPTH) {
            return Err(too_deep());
        }
        Ok(TsQuery(root.map(Arc::new)))
    }

    pub(crate) fn root(&self) -> Option<&Node> {
        self.0.as_deref()
    }

    /// Postać binarna: pusty bajt `0` albo drzewo w kolejności prefiksowej (`1` słowo `[flagi][długość varint][UTF-8]`,
    /// `2` NOT, `3` AND / `4` OR `[n varint][dzieci]`, `5` fraza `[n varint][n − 1 odstępów u16 LE][dzieci]`).
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        match &self.0 {
            None => out.push(0),
            Some(n) => n.encode(out),
        }
    }

    pub(crate) fn decode(r: &mut Reader<'_>) -> Option<TsQuery> {
        if r.0.first() == Some(&0) {
            r.u8().ok()?;
            return Some(TsQuery(None));
        }
        Some(TsQuery(Some(Arc::new(Node::decode(r)?))))
    }
}

fn too_deep() -> Error {
    sql_err("54001", "stack depth limit exceeded")
}

impl fmt::Display for TsQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            None => Ok(()),
            Some(n) => n.write(f, 0, false),
        }
    }
}

impl fmt::Debug for TsQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("TsQuery").field(&self.to_string()).finish()
    }
}

impl FromStr for TsQuery {
    type Err = Error;
    fn from_str(s: &str) -> Result<TsQuery> {
        TsQuery::parse(s)
    }
}

// ---------------------------------------------------------------- parser tekstu wejściowego

/// Co czytamy: `tsvector` (słowa z pozycjami), `tsquery` (operatory kończą słowo, po `:` modyfikatory)
/// albo słowo w `websearch_to_tsquery` (bez cudzysłowów `'` i `\`, `"` kończy słowo).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Vector,
    Query,
    Web,
}

pub(crate) struct Scanner<'a> {
    text: &'a str,
    pub(crate) at: usize,
    mode: Mode,
}

/// Znaki kończące słowo w zapytaniu (`ISOPERATOR`).
fn is_operator(c: char) -> bool {
    matches!(c, '!' | '&' | '|' | '(' | ')' | '<')
}

impl<'a> Scanner<'a> {
    pub(crate) fn new(text: &'a str, mode: Mode) -> Scanner<'a> {
        Scanner { text, at: 0, mode }
    }

    pub(crate) fn peek(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }

    pub(crate) fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    pub(crate) fn bump(&mut self) {
        if let Some(c) = self.peek() {
            self.at += c.len_utf8();
        }
    }

    fn syntax(&self) -> Error {
        let what = if self.mode == Mode::Vector { "tsvector" } else { "tsquery" };
        sql_err("42601", format!("syntax error in {what}: \"{}\"", self.text))
    }

    /// Znak po `\`.
    fn escaped(&mut self, word: &mut String) -> Result<()> {
        self.bump();
        let Some(c) = self.peek() else {
            return Err(sql_err("42601", format!("there is no escaped character: \"{}\"", self.text)));
        };
        word.push(c);
        self.bump();
        Ok(())
    }

    /// Następne słowo (`gettoken_tsvector`): bez cudzysłowu do odstępu (w zapytaniu też do operatora i `:`),
    /// albo w `'...'` z podwojonym `''`; `\` bierze następny znak dosłownie. W `tsvector` po `:` pozycje.
    /// `None` = koniec tekstu.
    pub(crate) fn word(&mut self) -> Result<Option<(String, Vec<Position>)>> {
        let special = self.mode != Mode::Web;
        let delim = self.mode != Mode::Vector;
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump();
        }
        let Some(first) = self.peek() else {
            return Ok(None);
        };
        let mut word = String::new();
        if special && first == '\'' {
            self.bump();
            loop {
                match self.peek() {
                    None => return Err(self.syntax()),
                    Some('\\') => self.escaped(&mut word)?,
                    Some('\'') => {
                        self.bump();
                        if self.peek() == Some('\'') {
                            word.push('\'');
                            self.bump();
                        } else {
                            break;
                        }
                    }
                    Some(c) => {
                        word.push(c);
                        self.bump();
                    }
                }
            }
            if word.is_empty() {
                return Err(self.syntax());
            }
            if delim || self.peek() != Some(':') {
                return Ok(Some((word, Vec::new())));
            }
        } else {
            if (delim && is_operator(first)) || (self.mode == Mode::Web && first == '"') {
                return Err(self.syntax());
            }
            loop {
                match self.peek() {
                    Some('\\') if special => self.escaped(&mut word)?,
                    None => break,
                    Some(c) if c.is_whitespace() || (delim && is_operator(c)) || (self.mode == Mode::Web && c == '"') => break,
                    Some(':') => {
                        if word.is_empty() {
                            return Err(self.syntax());
                        }
                        if delim {
                            return Ok(Some((word, Vec::new())));
                        }
                        break;
                    }
                    Some(c) => {
                        word.push(c);
                        self.bump();
                    }
                }
            }
            if word.is_empty() {
                return Err(self.syntax());
            }
            if self.peek() != Some(':') {
                return Ok(Some((word, Vec::new())));
            }
        }
        // pozycje: `:1A,2,3B` (po wadze cyfry są pomijane, jak w PostgreSQL)
        self.bump();
        let mut positions = Vec::new();
        loop {
            let digits = self.rest().bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return Err(self.syntax());
            }
            let n = self.rest()[..digits].bytes().fold(0u32, |n, d| n.saturating_mul(10).saturating_add(u32::from(d - b'0')));
            if n == 0 {
                return Err(sql_err("42601", format!("wrong position info in tsvector: \"{}\"", self.text)));
            }
            self.at += digits;
            let mut weight = 0u8;
            loop {
                match self.peek() {
                    Some(',') => {
                        self.bump();
                        break;
                    }
                    Some(c @ ('a' | 'A' | '*' | 'b' | 'B' | 'c' | 'C' | 'd' | 'D')) => {
                        if weight != 0 {
                            return Err(self.syntax());
                        }
                        weight = match c {
                            'a' | 'A' | '*' => 3,
                            'b' | 'B' => 2,
                            'c' | 'C' => 1,
                            _ => 0,
                        };
                        self.bump();
                    }
                    None => {
                        positions.push(Position::new(n.min(u32::from(MAX_POS)) as u16, weight));
                        return Ok(Some((word, positions)));
                    }
                    Some(c) if c.is_whitespace() => {
                        positions.push(Position::new(n.min(u32::from(MAX_POS)) as u16, weight));
                        return Ok(Some((word, positions)));
                    }
                    Some(c) if c.is_ascii_digit() => self.bump(),
                    Some(_) => return Err(self.syntax()),
                }
            }
            positions.push(Position::new(n.min(u32::from(MAX_POS)) as u16, weight));
        }
    }

    /// `:AB*` po słowie w zapytaniu (`get_modifiers`).
    pub(crate) fn modifiers(&mut self) -> (u8, bool) {
        let (mut weights, mut prefix) = (0u8, false);
        if self.peek() != Some(':') {
            return (0, false);
        }
        self.bump();
        while let Some(c) = self.peek() {
            match c {
                'a' | 'A' => weights |= 8,
                'b' | 'B' => weights |= 4,
                'c' | 'C' => weights |= 2,
                'd' | 'D' => weights |= 1,
                '*' => prefix = true,
                _ => break,
            }
            self.bump();
        }
        (weights, prefix)
    }

    /// `<->` albo `<N>` (`parse_phrase_operator`); `None`, gdy to nie operator frazy.
    fn phrase(&mut self) -> Result<Option<u16>> {
        let rest = self.rest().as_bytes();
        if rest.first() != Some(&b'<') {
            return Ok(None);
        }
        if rest.get(1) == Some(&b'-') {
            if rest.get(2) == Some(&b'>') {
                self.at += 3;
                return Ok(Some(1));
            }
            return Ok(None);
        }
        let digits = rest[1..].iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return Ok(None);
        }
        let n = rest[1..=digits].iter().fold(0u64, |n, d| n.saturating_mul(10).saturating_add(u64::from(d - b'0')));
        if n > u64::from(MAX_DISTANCE) {
            return Err(sql_err(
                "22023",
                format!("distance in phrase operator must be an integer value between zero and {MAX_DISTANCE} inclusive"),
            ));
        }
        if rest.get(1 + digits) != Some(&b'>') {
            return Ok(None);
        }
        self.at += 2 + digits;
        Ok(Some(n as u16))
    }
}

/// Słowo zapytania po przejściu przez `operand`: `Some` = węzeł, `None` = stop-słowo (do usunięcia z drzewa).
/// Zamienia słowo zapytania na część drzewa (słownik może dać kilka leksemów albo samo stop-słowo).
pub(crate) type OperandFn<'a> = dyn FnMut(Operand) -> Result<Part> + 'a;

/// Zapytanie z tekstu w składni `tsquery` (`to_tsquery`, `::tsquery`); `operand` zamienia słowa (np. przez słownik).
pub(crate) fn parse_query(text: &str, mode: Mode, operand: &mut OperandFn<'_>) -> Result<TsQuery> {
    let mut sc = Scanner::new(text, mode);
    let mut first = true;
    let part = level(&mut sc, operand, &mut first, 0)?;
    TsQuery::new(part.and_then(|p| p.node))
}

/// Część drzewa w budowie: węzeł (`None` = same stop-słowa) i odstępy do dodania we frazie po lewej i prawej stronie
/// (stop-słowo we frazie zajmuje pozycję: `a <-> stop <-> b` = `a <2> b`). Część bez węzła ma oba odstępy równe.
pub(crate) struct Part {
    pub node: Option<Node>,
    left: u32,
    right: u32,
}

impl Part {
    pub(crate) fn node(node: Node) -> Part {
        Part { node: Some(node), left: 0, right: 0 }
    }

    pub(crate) fn stop() -> Part {
        Part { node: None, left: 0, right: 0 }
    }

    pub(crate) fn not(self) -> Part {
        Part { node: self.node.map(|n| Node::Not(Box::new(n))), ..self }
    }

    /// Łączy dwie części jak `clean_stopword_intree` w PostgreSQL: brakująca strona znika razem z operatorem,
    /// a we frazie jej szerokość przechodzi na sąsiedni odstęp.
    pub(crate) fn join(op: Op, l: Part, r: Part) -> Part {
        let (phrase, d) = match op {
            Op::Phrase(d) => (true, u32::from(d)),
            _ => (false, 0),
        };
        let (left, right) = (l.left, r.right);
        match (l.node, r.node) {
            (None, None) => {
                let w = if phrase { l.left + d + r.left } else { l.left.max(r.left) };
                Part { node: None, left: w, right: w }
            }
            (None, Some(n)) if phrase => Part { node: Some(n), left: l.left + d + r.left, right },
            (None, Some(n)) => Part { node: Some(n), left: r.left, right },
            (Some(n), None) if phrase => Part { node: Some(n), left, right: l.right + d + r.right },
            (Some(n), None) => Part { node: Some(n), left, right: l.right },
            (Some(a), Some(b)) if phrase => {
                let dist = (d + l.right + r.left).min(u32::from(MAX_DISTANCE)) as u16;
                Part { node: Some(Node::binary(Op::Phrase(dist), a, b)), left, right }
            }
            (Some(a), Some(b)) => Part::node(Node::binary(op, a, b)),
        }
    }
}

/// Dołącza część do łańcucha (pierwsza część zaczyna łańcuch).
pub(crate) fn chain(op: Op, acc: Option<Part>, p: Part) -> Part {
    match acc {
        None => p,
        Some(acc) => Part::join(op, acc, p),
    }
}

/// Znaki operatorów `tsquery`; w `websearch_to_tsquery` pomijane.
fn is_web_ignored(c: char) -> bool {
    matches!(c, '!' | '&' | '|' | '(' | ')' | '<')
}

/// Zapytanie w składni wyszukiwarki (`websearch_to_tsquery`): słowa łączy AND, `"..."` to fraza, `-` przed słowem
/// to NOT, `or` między słowami to OR; inne operatory są pomijane, a błędów składni nie ma. `operand` zamienia tekst
/// słowa na część drzewa.
pub(crate) fn parse_web(text: &str, operand: &mut dyn FnMut(&str) -> Result<Part>) -> Result<TsQuery> {
    let mut sc = Scanner::new(text, Mode::Web);
    let (mut any, mut group): (Option<Part>, Option<Part>) = (None, None);
    let mut negate = false;
    let word_end = |c: char| c.is_whitespace() || c == '"' || is_web_ignored(c);
    while let Some(c) = sc.peek() {
        if c.is_whitespace() || is_web_ignored(c) {
            sc.bump();
            continue;
        }
        if c == '-' {
            sc.bump();
            negate = sc.peek().is_some_and(|c| !c.is_whitespace());
            continue;
        }
        let part = if c == '"' {
            sc.bump();
            let mut phrase: Option<Part> = None;
            loop {
                match sc.peek() {
                    None => break,
                    Some('"') => {
                        sc.bump();
                        break;
                    }
                    Some(c) if word_end(c) => sc.bump(),
                    Some(_) => {
                        let start = sc.at;
                        while sc.peek().is_some_and(|c| !word_end(c)) {
                            sc.bump();
                        }
                        let p = operand(&text[start..sc.at])?;
                        phrase = Some(chain(Op::Phrase(1), phrase, p));
                    }
                }
            }
            match phrase {
                Some(p) => p,
                None => continue,
            }
        } else {
            let start = sc.at;
            while sc.peek().is_some_and(|c| !word_end(c)) {
                sc.bump();
            }
            let word = &text[start..sc.at];
            // `or` po słowie to operator; na początku albo po innym `or` – zwykłe słowo
            if word.eq_ignore_ascii_case("or") && group.is_some() {
                any = Some(chain(Op::Or, any, group.take().unwrap_or_else(Part::stop)));
                negate = false;
                continue;
            }
            operand(word)?
        };
        let part = if std::mem::take(&mut negate) { part.not() } else { part };
        group = Some(chain(Op::And, group, part));
    }
    if let Some(g) = group {
        any = Some(chain(Op::Or, any, g));
    }
    TsQuery::new(any.and_then(|p| p.node))
}

/// Najgłębsze zagnieżdżenie nawiasów i `!` razem.
const MAX_NESTING: usize = 200;

/// Jeden poziom nawiasów (`makepol`): algorytm stacji rozrządowej z priorytetami PostgreSQL. `nesting` – nawiasy
/// i `!` nad tym poziomem.
fn level(sc: &mut Scanner<'_>, operand: &mut OperandFn<'_>, first: &mut bool, nesting: usize) -> Result<Option<Part>> {
    if nesting > MAX_NESTING {
        return Err(too_deep());
    }
    let mut out: Vec<Part> = Vec::new();
    // operatory czekające: None = NOT
    let mut ops: Vec<Option<Op>> = Vec::new();
    let mut waiting_operand = true;
    loop {
        if waiting_operand {
            let nots = ops.iter().filter(|o| o.is_none()).count();
            match sc.peek() {
                Some(c) if c.is_whitespace() => sc.bump(),
                Some('!') => {
                    sc.bump();
                    *first = false;
                    if nesting + nots + 1 > MAX_NESTING {
                        return Err(too_deep());
                    }
                    push_op(&mut ops, None)?;
                }
                Some('(') => {
                    sc.bump();
                    *first = false;
                    match level(sc, operand, first, nesting + nots + 1)? {
                        Some(p) => out.push(p),
                        None => return Err(sc.syntax()),
                    }
                    waiting_operand = false;
                }
                Some(':') => return Err(sc.syntax()),
                None if *first => return Ok(None),
                None => return Err(sql_err("42601", format!("no operand in tsquery: \"{}\"", sc.text))),
                Some(_) => {
                    let Some((word, _)) = sc.word()? else {
                        return Err(sql_err("42601", format!("no operand in tsquery: \"{}\"", sc.text)));
                    };
                    let (weights, prefix) = sc.modifiers();
                    *first = false;
                    if word.len() > MAX_LEXEME {
                        return Err(sql_err("54000", format!("word is too long in tsquery: \"{}\"", sc.text)));
                    }
                    out.push(operand(Operand { word: word.into(), weights, prefix })?);
                    waiting_operand = false;
                }
            }
        } else {
            let op = match sc.peek() {
                Some('&') => {
                    sc.bump();
                    Some(Op::And)
                }
                Some('|') => {
                    sc.bump();
                    Some(Op::Or)
                }
                Some('<') => sc.phrase()?.map(Op::Phrase),
                _ => None,
            };
            if let Some(op) = op {
                while let Some(&top) = ops.last() {
                    if op.priority() > top.map_or(4, Op::priority) {
                        break;
                    }
                    ops.pop();
                    apply(&mut out, top)?;
                }
                push_op(&mut ops, Some(op))?;
                waiting_operand = true;
                continue;
            }
            match sc.peek() {
                Some(')') if nesting > 0 => {
                    sc.bump();
                    break;
                }
                None if nesting == 0 => break,
                Some(c) if c.is_whitespace() => sc.bump(),
                _ => return Err(sc.syntax()),
            }
        }
    }
    while let Some(top) = ops.pop() {
        apply(&mut out, top)?;
    }
    let part = out.pop();
    if !out.is_empty() {
        return Err(sc.syntax());
    }
    Ok(part)
}

/// Zdejmuje argumenty operatora ze stosu i odkłada wynik.
fn apply(out: &mut Vec<Part>, op: Option<Op>) -> Result<()> {
    let malformed = || Error::Corruption("malformed tsquery stack".into());
    let right = out.pop().ok_or_else(malformed)?;
    let part = match op {
        None => right.not(),
        Some(op) => Part::join(op, out.pop().ok_or_else(malformed)?, right),
    };
    out.push(part);
    Ok(())
}

fn push_op(ops: &mut Vec<Option<Op>>, op: Option<Op>) -> Result<()> {
    if ops.len() >= MAX_PENDING {
        return Err(sql_err("54000", "tsquery is too complex"));
    }
    ops.push(op);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> String {
        TsVector::parse(s).map(|v| v.to_string()).unwrap_or_else(|e| format!("ERROR {}", e.sqlstate()))
    }

    fn q(s: &str) -> String {
        TsQuery::parse(s).map(|v| v.to_string()).unwrap_or_else(|e| format!("ERROR {}", e.sqlstate()))
    }

    #[test]
    fn tsvector_text_like_postgres() {
        assert_eq!(v("a fat cat sat on a mat and ate a fat rat"), "'a' 'and' 'ate' 'cat' 'fat' 'mat' 'on' 'rat' 'sat'");
        assert_eq!(v("a:1 fat:2 cat:3A,4B,5C,6D"), "'a':1 'cat':3A,4B,5C,6 'fat':2");
        assert_eq!(v("'supernovae stars':1 sn"), "'sn' 'supernovae stars':1");
        assert_eq!(v("b:2 a:1 b:3 a:1"), "'a':1 'b':2,3");
        assert_eq!(v("a:1A a:1B a:1"), "'a':1A");
        assert_eq!(v("a b:1 a:5"), "'a':5 'b':1");
        assert_eq!(v("a:0"), "ERROR 42601");
        assert_eq!(v("a:16384,99999999999"), "'a':16383");
        assert_eq!(v("a:1,1,1"), "'a':1");
        assert_eq!(v(r"'with space' 'quote''s' 'back\\slash'"), r"'back\\slash' 'quote''s' 'with space'");
        assert_eq!(v(r"a\ b c\:d"), r"'a b' 'c:d'");
        assert_eq!(v(""), "");
        assert_eq!(v("''"), "ERROR 42601");
        assert_eq!(v("'a"), "ERROR 42601");
        assert_eq!(v("a\\"), "ERROR 42601");
        assert_eq!(v(":1"), "ERROR 42601");
        assert_eq!(v("a:1AB"), "ERROR 42601");
        assert_eq!(v("a:1A2"), "'a':1A");
        assert_eq!(v("a:1x"), "ERROR 42601");
        assert_eq!(v("a:"), "ERROR 42601");
        assert_eq!(v("'a'b"), "'a' 'b'");
        assert_eq!(v("'a':2 'a'"), "'a':2");
        let many: String = (1..=300).map(|i| format!("a:{i} ")).collect();
        assert_eq!(TsVector::parse(&many).unwrap().lexemes()[0].positions.len(), 256);
        assert_eq!(v(&"x".repeat(2048)), "ERROR 54000");
    }

    #[test]
    fn tsquery_text_like_postgres() {
        assert_eq!(q("fat & rat"), "'fat' & 'rat'");
        assert_eq!(q("fat & (rat | cat)"), "'fat' & ( 'rat' | 'cat' )");
        assert_eq!(q("!fat & !(rat | cat)"), "!'fat' & !( 'rat' | 'cat' )");
        assert_eq!(q("fat <-> rat"), "'fat' <-> 'rat'");
        assert_eq!(q("fat <2> rat"), "'fat' <2> 'rat'");
        assert_eq!(q("fat <0> rat"), "'fat' <0> 'rat'");
        assert_eq!(q("fat:ab & rat:*"), "'fat':AB & 'rat':*");
        assert_eq!(q("super:*A"), "'super':*A");
        assert_eq!(q("a & b | c & d"), "'a' & 'b' | 'c' & 'd'");
        assert_eq!(q("a | b & c"), "'a' | 'b' & 'c'");
        assert_eq!(q("(a | b) & c"), "( 'a' | 'b' ) & 'c'");
        assert_eq!(q("a <-> (b | c)"), "'a' <-> ( 'b' | 'c' )");
        assert_eq!(q("a <-> b <-> c"), "'a' <-> 'b' <-> 'c'");
        assert_eq!(q("a <-> (b <-> c)"), "'a' <-> ( 'b' <-> 'c' )");
        assert_eq!(q("a & (b & c)"), "'a' & 'b' & 'c'");
        assert_eq!(q("!a <-> b"), "!'a' <-> 'b'");
        assert_eq!(q("!!a"), "!!'a'");
        assert_eq!(q("!(a & b)"), "!( 'a' & 'b' )");
        assert_eq!(q("'a b' & c\\&d"), "'a b' & 'c&d'");
        assert_eq!(q(""), "");
        assert_eq!(q("   "), "");
        assert_eq!(q("&"), "ERROR 42601");
        assert_eq!(q("a &"), "ERROR 42601");
        assert_eq!(q("a b"), "ERROR 42601");
        assert_eq!(q("(a"), "ERROR 42601");
        assert_eq!(q("a)"), "ERROR 42601");
        assert_eq!(q("()"), "ERROR 42601");
        assert_eq!(q("!"), "ERROR 42601");
        assert_eq!(q("a:x"), "ERROR 42601");
        assert_eq!(q("a <16385> b"), "ERROR 22023");
        assert_eq!(q("a <x> b"), "ERROR 42601");
        assert_eq!(q(&format!("{}a", "!".repeat(40))), "ERROR 54000");
        // równość jak w PostgreSQL: łańcuch w lewo ≠ zagnieżdżenie w prawo, choć tekst ten sam
        assert_ne!(TsQuery::parse("a & (b & c)").unwrap(), TsQuery::parse("a & b & c").unwrap());
        assert_eq!(TsQuery::parse("(a & b) & c").unwrap(), TsQuery::parse("a & b & c").unwrap());
        let long: String = (0..5000).map(|i| format!("w{i}")).collect::<Vec<_>>().join(" & ");
        assert_eq!(TsQuery::parse(&long).unwrap().root().unwrap().count(), 9999);
        assert_eq!(q(&format!("{}a{}", "(".repeat(2000), ")".repeat(2000))), "ERROR 54001");
    }

    #[test]
    fn binary_form_round_trips_and_rejects_garbage() {
        let mut next = {
            let mut x = 0x9E37_79B9_7F4A_7C15u64;
            move || {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x
            }
        };
        for s in ["", "a:1A b c:3,4,5B", "'x y':16383"] {
            let t = TsVector::parse(s).unwrap();
            let mut b = Vec::new();
            t.encode(&mut b);
            assert_eq!(TsVector::decode(&mut Reader(&b)), Some(t));
        }
        for s in ["", "a", "!a & (b | c:*AB) <3> d <-> e", "a & (b & c)"] {
            let t = TsQuery::parse(s).unwrap();
            let mut b = Vec::new();
            t.encode(&mut b);
            assert_eq!(TsQuery::decode(&mut Reader(&b)), Some(t));
        }
        // losowe bajty: błąd albo wartość, nigdy panika
        for _ in 0..20_000 {
            let len = (next() % 40) as usize;
            let b: Vec<u8> = (0..len).map(|_| (next() % 8) as u8).collect();
            let _ = TsVector::decode(&mut Reader(&b));
            let _ = TsQuery::decode(&mut Reader(&b));
        }
        // losowy tekst: błąd albo wartość, a wartość wypisana i wczytana ponownie się nie zmienia
        let alphabet: Vec<char> = "ab '\\:,1209AB*&|!()<->\" ą".chars().collect();
        for _ in 0..20_000 {
            let len = (next() % 16) as usize;
            let s: String = (0..len).map(|_| alphabet[(next() % alphabet.len() as u64) as usize]).collect();
            if let Ok(t) = TsVector::parse(&s) {
                assert_eq!(TsVector::parse(&t.to_string()).unwrap(), t, "{s}");
            }
            if let Ok(t) = TsQuery::parse(&s) {
                assert_eq!(TsQuery::parse(&t.to_string()).unwrap(), t, "{s}");
            }
        }
    }
}
