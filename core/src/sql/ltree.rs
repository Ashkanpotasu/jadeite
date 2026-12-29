//! Typy `ltree`, `lquery` i `ltxtquery` z rozszerzenia `ltree` (0.15.0, 27e4):
//! ścieżki etykiet, wzorce ścieżek z kwantyfikatorami i zapytania logiczne na etykietach.
//!
//! Reguły znaków i limitów odpowiadają PostgreSQL 16–19: etykieta składa się ze znaków alfanumerycznych
//! Unicode, `_` oraz `-`, może mieć do 1000 znaków, a cała ścieżka do 65 535 poziomów.
//! Porządek [`Ord`] i klucz B+drzewa ([`Ltree::push_key`]) odpowiadają `ltree_compare`:
//! porównanie kolejnych etykiet leksykograficznie po bajtach UTF-8, a potem liczby etykiet.

use std::cmp::Ordering;
use std::fmt;

use super::codec::{Reader, put_varint};
use crate::error::{Result, sql_err};

pub const MAX_LABEL_CHARS: usize = 1000;
pub const MAX_LEVELS: usize = 65_535;
const MAX_LTXT_DEPTH: usize = 256;

fn is_label_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

fn validate_label(label: &str, what: &str) -> Result<()> {
    if label.is_empty() {
        return Err(sql_err("42601", format!("{what} syntax error")));
    }
    if label.chars().count() > MAX_LABEL_CHARS {
        return Err(sql_err("42622", "label is too long"));
    }
    if !label.chars().all(is_label_char) {
        return Err(sql_err("42601", format!("{what} syntax error")));
    }
    Ok(())
}

/// Hierarchical label path from the `ltree` extension (for example `Top.Science.Astronomy`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ltree {
    labels: Vec<String>,
}

impl Ltree {
    pub fn empty() -> Ltree {
        Ltree { labels: Vec::new() }
    }

    pub fn from_labels(labels: Vec<String>) -> Result<Ltree> {
        if labels.len() > MAX_LEVELS {
            return Err(sql_err("54000", "number of ltree levels exceeds maximum allowed (65535)"));
        }
        for l in &labels {
            validate_label(l, "ltree")?;
        }
        Ok(Ltree { labels })
    }

    pub fn parse(s: &str) -> Result<Ltree> {
        if s.is_empty() {
            return Ok(Ltree::empty());
        }
        let mut labels = Vec::new();
        for seg in s.split('.') {
            if labels.len() >= MAX_LEVELS {
                return Err(sql_err("54000", "number of ltree levels exceeds maximum allowed (65535)"));
            }
            validate_label(seg, "ltree")?;
            labels.push(seg.to_string());
        }
        Ok(Ltree { labels })
    }

    pub fn labels(&self) -> &[String] {
        &self.labels
    }

    pub fn nlevel(&self) -> i32 {
        self.labels.len() as i32
    }

    pub fn is_ancestor_of(&self, other: &Ltree) -> bool {
        self.labels.len() <= other.labels.len() && other.labels[..self.labels.len()] == self.labels[..]
    }

    pub fn is_descendant_of(&self, other: &Ltree) -> bool {
        other.is_ancestor_of(self)
    }

    pub fn concat(&self, other: &Ltree) -> Result<Ltree> {
        if self.labels.len() + other.labels.len() > MAX_LEVELS {
            return Err(sql_err("54000", "number of ltree levels exceeds maximum allowed (65535)"));
        }
        let mut labels = Vec::with_capacity(self.labels.len() + other.labels.len());
        labels.extend_from_slice(&self.labels);
        labels.extend_from_slice(&other.labels);
        Ok(Ltree { labels })
    }

    pub fn subltree(&self, start: i32, end: i32) -> Result<Ltree> {
        let n = self.labels.len() as i32;
        if start < 0 || end < 0 || start >= n || end > n || start > end {
            return Err(sql_err("22023", "invalid positions"));
        }
        Ok(Ltree { labels: self.labels[start as usize..end as usize].to_vec() })
    }

    pub fn subpath(&self, offset: i32, len: Option<i32>) -> Result<Ltree> {
        let n = self.labels.len() as i32;
        let start = if offset < 0 { n.saturating_add(offset) } else { offset };
        let end = match len {
            None => n,
            Some(l) if l < 0 => n.saturating_add(l),
            Some(l) => start.saturating_add(l).min(n),
        };
        if start < 0 || start >= n || end < 0 || end > n || start > end {
            return Err(sql_err("22023", "invalid positions"));
        }
        Ok(Ltree { labels: self.labels[start as usize..end as usize].to_vec() })
    }

    pub fn index(&self, sub: &Ltree, offset: i32) -> i32 {
        if sub.labels.is_empty() {
            return -1;
        }
        let start = if offset < 0 { (self.labels.len() as isize + offset as isize).max(0) as usize } else { offset as usize };
        if start > self.labels.len() || sub.labels.len() > self.labels.len() - start {
            return -1;
        }
        for i in start..=(self.labels.len() - sub.labels.len()) {
            if self.labels[i..i + sub.labels.len()] == sub.labels[..] {
                return i as i32;
            }
        }
        -1
    }

    /// Returns the longest common strict ancestor shorter than every input path.
    pub fn lca(paths: &[&Ltree]) -> Option<Ltree> {
        if paths.is_empty() {
            return None;
        }
        let min_len = paths.iter().map(|p| p.labels.len()).min().unwrap_or(0);
        if min_len <= 1 {
            return Some(Ltree::empty());
        }
        let mut common = 0;
        while common + 1 < min_len {
            let label = &paths[0].labels[common];
            if paths[1..].iter().all(|p| &p.labels[common] == label) {
                common += 1;
            } else {
                break;
            }
        }
        Some(Ltree { labels: paths[0].labels[..common].to_vec() })
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, self.labels.len() as u64);
        for l in &self.labels {
            put_varint(out, l.len() as u64);
            out.extend_from_slice(l.as_bytes());
        }
    }

    pub(crate) fn decode(data: &[u8]) -> Option<Ltree> {
        let mut r = Reader(data);
        let n = r.len().ok()?;
        if n > MAX_LEVELS {
            return None;
        }
        let mut labels = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            let s = r.string().ok()?;
            if s.is_empty() || s.chars().count() > MAX_LABEL_CHARS || !s.chars().all(is_label_char) {
                return None;
            }
            labels.push(s);
        }
        r.0.is_empty().then_some(Ltree { labels })
    }

    /// Zapis do klucza B+drzewa: etykiety zakończone bajtem `0` i końcowy `0` (etykiety nie zawierają `\0`).
    /// Zachowuje dokładnie porządek [`Ord`].
    pub(crate) fn push_key(&self, out: &mut Vec<u8>) {
        for l in &self.labels {
            out.extend_from_slice(l.as_bytes());
            out.push(0);
        }
        out.push(0);
    }

    pub(crate) fn memory_bytes(&self) -> usize {
        self.labels.iter().map(|l| 24 + l.len()).sum()
    }
}

pub(crate) fn skip_key(r: &mut Reader) -> Option<()> {
    loop {
        let pos = r.0.iter().position(|&b| b == 0)?;
        r.0 = &r.0[pos + 1..];
        if pos == 0 {
            return Some(());
        }
    }
}

impl fmt::Display for Ltree {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, l) in self.labels.iter().enumerate() {
            if i > 0 {
                f.write_str(".")?;
            }
            f.write_str(l)?;
        }
        Ok(())
    }
}

impl Ord for Ltree {
    fn cmp(&self, other: &Self) -> Ordering {
        for (a, b) in self.labels.iter().zip(&other.labels) {
            let ord = a.as_bytes().cmp(b.as_bytes());
            if ord != Ordering::Equal {
                return ord;
            }
        }
        self.labels.len().cmp(&other.labels.len())
    }
}

impl PartialOrd for Ltree {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Pojedynczy wariant słowa w `lquery` lub `ltxtquery` wraz z modyfikatorami `*`, `@`, `%`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub word: String,
    /// `*`: dopasowanie prefiksu.
    pub anyend: bool,
    /// `@`: bez rozróżniania wielkości liter.
    pub incase: bool,
    /// `%`: dopasowanie początkowych słów oddzielonych znakiem `_`.
    pub sublexeme: bool,
}

fn eq_part(p: &str, s: &str, incase: bool) -> bool {
    if incase { p.to_lowercase() == s.to_lowercase() } else { p == s }
}

fn prefix_part(p: &str, s: &str, incase: bool) -> bool {
    if incase { s.to_lowercase().starts_with(&p.to_lowercase()) } else { s.starts_with(p) }
}

impl Variant {
    pub fn matches(&self, label: &str) -> bool {
        if self.sublexeme {
            let pw: Vec<&str> = self.word.split('_').collect();
            let lw: Vec<&str> = label.split('_').collect();
            lw.len() >= pw.len()
                && pw.iter().zip(lw.iter()).all(|(p, l)| {
                    if self.anyend { prefix_part(p, l, self.incase) } else { eq_part(p, l, self.incase) }
                })
        } else if self.anyend {
            prefix_part(&self.word, label, self.incase)
        } else {
            eq_part(&self.word, label, self.incase)
        }
    }
}

impl fmt::Display for Variant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.word)?;
        if self.sublexeme {
            f.write_str("%")?;
        }
        if self.incase {
            f.write_str("@")?;
        }
        if self.anyend {
            f.write_str("*")?;
        }
        Ok(())
    }
}

fn parse_variant(s: &str, what: &str) -> Result<Variant> {
    let split = s.find(|c: char| !is_label_char(c)).unwrap_or(s.len());
    let (word, mods) = s.split_at(split);
    validate_label(word, what)?;
    let (mut anyend, mut incase, mut sublexeme) = (false, false, false);
    for c in mods.chars() {
        match c {
            '*' => anyend = true,
            '@' => incase = true,
            '%' => sublexeme = true,
            _ => return Err(sql_err("42601", format!("{what} syntax error"))),
        }
    }
    Ok(Variant { word: word.to_string(), anyend, incase, sublexeme })
}

fn write_quantifier(low: u16, high: u16, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match (low, high) {
        (l, h) if l == h => write!(f, "{{{l}}}"),
        (0, u16::MAX) => f.write_str("{,}"),
        (0, h) => write!(f, "{{,{h}}}"),
        (l, u16::MAX) => write!(f, "{{{l},}}"),
        (l, h) => write!(f, "{{{l},{h}}}"),
    }
}

fn parse_quantifier(s: &str) -> Result<(u16, u16)> {
    let inner = s.strip_prefix('{').and_then(|x| x.strip_suffix('}')).ok_or_else(|| sql_err("42601", "syntax error in quantifier"))?;
    if inner.is_empty() || inner.contains('{') || inner.contains('}') {
        return Err(sql_err("42601", "syntax error in quantifier"));
    }
    let parse_num = |p: &str| -> Result<u16> {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err(sql_err("42601", "syntax error in quantifier"));
        }
        p.parse::<u16>().map_err(|_| sql_err("54000", "quantifier value out of range"))
    };
    let (low, high) = match inner.split_once(',') {
        None => {
            let n = parse_num(inner)?;
            (n, n)
        }
        Some((a, b)) => {
            if b.contains(',') {
                return Err(sql_err("42601", "syntax error in quantifier"));
            }
            let l = if a.is_empty() { 0 } else { parse_num(a)? };
            let h = if b.is_empty() { u16::MAX } else { parse_num(b)? };
            (l, h)
        }
    };
    if low > high {
        return Err(sql_err("42601", "invalid quantifier range"));
    }
    Ok((low, high))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LqueryKind {
    Star,
    Labels { not: bool, variants: Vec<Variant> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LqueryItem {
    pub kind: LqueryKind,
    pub low: u16,
    pub high: u16,
    pub explicit_quant: bool,
}

impl LqueryItem {
    fn matches_label(&self, label: &str) -> bool {
        match &self.kind {
            LqueryKind::Star => true,
            LqueryKind::Labels { not, variants } => {
                let hit = variants.iter().any(|v| v.matches(label));
                if *not { !hit } else { hit }
            }
        }
    }
}

/// Label path pattern from the `ltree` extension (for example `Top.*{1,2}.sport*@`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Lquery {
    items: Vec<LqueryItem>,
}

impl Lquery {
    pub(crate) fn items(&self) -> &[LqueryItem] {
        &self.items
    }

    pub fn parse(s: &str) -> Result<Lquery> {
        if s.is_empty() {
            return Ok(Lquery { items: Vec::new() });
        }
        let mut items = Vec::new();
        for seg in s.split('.') {
            if seg.is_empty() {
                return Err(sql_err("42601", "lquery syntax error"));
            }
            if items.len() >= MAX_LEVELS {
                return Err(sql_err("54000", "number of lquery levels exceeds maximum allowed (65535)"));
            }
            let (body, quant) = match seg.find('{') {
                Some(idx) => {
                    let (b, q) = seg.split_at(idx);
                    (b, Some(parse_quantifier(q)?))
                }
                None => {
                    if seg.contains('}') {
                        return Err(sql_err("42601", "lquery syntax error"));
                    }
                    (seg, None)
                }
            };
            let explicit_quant = quant.is_some();
            let (kind, (low, high)) = if body == "*" {
                (LqueryKind::Star, quant.unwrap_or((0, u16::MAX)))
            } else {
                let (not, rest) = match body.strip_prefix('!') {
                    Some(r) => (true, r),
                    None => (false, body),
                };
                if rest.is_empty() {
                    return Err(sql_err("42601", "lquery syntax error"));
                }
                let mut variants = Vec::new();
                for part in rest.split('|') {
                    variants.push(parse_variant(part, "lquery")?);
                }
                (LqueryKind::Labels { not, variants }, quant.unwrap_or((1, 1)))
            };
            items.push(LqueryItem { kind, low, high, explicit_quant });
        }
        Ok(Lquery { items })
    }

    /// Matches this pattern against `path` using iterative dynamic programming.
    pub fn matches(&self, path: &Ltree) -> bool {
        let labels = path.labels();
        let n = labels.len();
        let mut cur = vec![false; n + 1];
        cur[0] = true;
        for item in &self.items {
            let mut next = vec![false; n + 1];
            let lo = item.low as usize;
            let hi = if item.high == u16::MAX { n } else { (item.high as usize).min(n) };
            for start in 0..=n {
                if !cur[start] {
                    continue;
                }
                if lo == 0 {
                    next[start] = true;
                }
                let mut run = 0usize;
                while start + run < n && run < hi {
                    if !item.matches_label(&labels[start + run]) {
                        break;
                    }
                    run += 1;
                    if run >= lo {
                        next[start + run] = true;
                    }
                }
            }
            if !next.iter().any(|&b| b) {
                return false;
            }
            cur = next;
        }
        cur[n]
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        let s = self.to_string();
        put_varint(out, s.len() as u64);
        out.extend_from_slice(s.as_bytes());
    }

    pub(crate) fn decode(data: &[u8]) -> Option<Lquery> {
        let mut r = Reader(data);
        let s = r.string().ok()?;
        if !r.0.is_empty() {
            return None;
        }
        Lquery::parse(&s).ok()
    }

    pub(crate) fn memory_bytes(&self) -> usize {
        self.items
            .iter()
            .map(|it| {
                32 + match &it.kind {
                    LqueryKind::Star => 0,
                    LqueryKind::Labels { variants, .. } => variants.iter().map(|v| 32 + v.word.len()).sum(),
                }
            })
            .sum()
    }
}

impl fmt::Display for Lquery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, it) in self.items.iter().enumerate() {
            if i > 0 {
                f.write_str(".")?;
            }
            match &it.kind {
                LqueryKind::Star => {
                    f.write_str("*")?;
                    if (it.low, it.high) != (0, u16::MAX) {
                        write_quantifier(it.low, it.high, f)?;
                    }
                }
                LqueryKind::Labels { not, variants } => {
                    if *not {
                        f.write_str("!")?;
                    }
                    for (j, v) in variants.iter().enumerate() {
                        if j > 0 {
                            f.write_str("|")?;
                        }
                        write!(f, "{v}")?;
                    }
                    if it.explicit_quant || (it.low, it.high) != (1, 1) {
                        write_quantifier(it.low, it.high, f)?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LtxtNode {
    Word(Variant),
    Not(Box<LtxtNode>),
    And(Box<LtxtNode>, Box<LtxtNode>),
    Or(Box<LtxtNode>, Box<LtxtNode>),
}

impl LtxtNode {
    fn matches(&self, path: &Ltree) -> bool {
        match self {
            LtxtNode::Word(v) => path.labels.iter().any(|l| v.matches(l)),
            LtxtNode::Not(x) => !x.matches(path),
            LtxtNode::And(a, b) => a.matches(path) && b.matches(path),
            LtxtNode::Or(a, b) => a.matches(path) || b.matches(path),
        }
    }

    fn memory_bytes(&self) -> usize {
        match self {
            LtxtNode::Word(v) => 32 + v.word.len(),
            LtxtNode::Not(x) => 16 + x.memory_bytes(),
            LtxtNode::And(a, b) | LtxtNode::Or(a, b) => 24 + a.memory_bytes() + b.memory_bytes(),
        }
    }
}

/// Zapytanie logiczne na etykietach `ltxtquery` (np. `Europe & Russia* & !Transportation`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ltxtquery {
    root: LtxtNode,
}

impl Ltxtquery {
    pub(crate) fn root(&self) -> &LtxtNode {
        &self.root
    }

    pub fn parse(s: &str) -> Result<Ltxtquery> {
        let mut p = LtxtParser { s, pos: 0 };
        p.skip_ws();
        if p.eof() {
            return Err(sql_err("42601", "syntax error").with_detail("Empty query."));
        }
        let root = p.parse_or(0)?;
        p.skip_ws();
        if !p.eof() {
            return Err(sql_err("42601", "syntax error in ltxtquery"));
        }
        Ok(Ltxtquery { root })
    }

    pub fn matches(&self, path: &Ltree) -> bool {
        self.root.matches(path)
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        let s = self.to_string();
        put_varint(out, s.len() as u64);
        out.extend_from_slice(s.as_bytes());
    }

    pub(crate) fn decode(data: &[u8]) -> Option<Ltxtquery> {
        let mut r = Reader(data);
        let s = r.string().ok()?;
        if !r.0.is_empty() {
            return None;
        }
        Ltxtquery::parse(&s).ok()
    }

    pub(crate) fn memory_bytes(&self) -> usize {
        16 + self.root.memory_bytes()
    }
}

struct LtxtParser<'a> {
    s: &'a str,
    pos: usize,
}

impl LtxtParser<'_> {
    fn rest(&self) -> &str {
        &self.s[self.pos..]
    }

    fn eof(&self) -> bool {
        self.pos >= self.s.len()
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(is_ws) {
            self.bump();
        }
    }

    fn parse_or(&mut self, depth: usize) -> Result<LtxtNode> {
        if depth > MAX_LTXT_DEPTH {
            return Err(sql_err("54000", "ltxtquery nesting too deep"));
        }
        let mut left = self.parse_and(depth + 1)?;
        loop {
            self.skip_ws();
            if self.peek() == Some('|') {
                self.bump();
                let right = self.parse_and(depth + 1)?;
                left = LtxtNode::Or(Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_and(&mut self, depth: usize) -> Result<LtxtNode> {
        if depth > MAX_LTXT_DEPTH {
            return Err(sql_err("54000", "ltxtquery nesting too deep"));
        }
        let mut left = self.parse_not(depth + 1)?;
        loop {
            self.skip_ws();
            if self.peek() == Some('&') {
                self.bump();
                let right = self.parse_not(depth + 1)?;
                left = LtxtNode::And(Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_not(&mut self, depth: usize) -> Result<LtxtNode> {
        if depth > MAX_LTXT_DEPTH {
            return Err(sql_err("54000", "ltxtquery nesting too deep"));
        }
        self.skip_ws();
        match self.peek() {
            Some('!') => {
                self.bump();
                Ok(LtxtNode::Not(Box::new(self.parse_not(depth + 1)?)))
            }
            Some('(') => {
                self.bump();
                let inner = self.parse_or(depth + 1)?;
                self.skip_ws();
                if self.bump() != Some(')') {
                    return Err(sql_err("42601", "syntax error in ltxtquery"));
                }
                Ok(inner)
            }
            Some(c) if is_label_char(c) => {
                let start = self.pos;
                while self.peek().is_some_and(is_label_char) {
                    self.bump();
                }
                let word_end = self.pos;
                while matches!(self.peek(), Some('*' | '@' | '%')) {
                    self.bump();
                }
                let raw = &self.s[start..self.pos];
                let v = parse_variant(raw, "ltxtquery")?;
                debug_assert!(word_end > start);
                Ok(LtxtNode::Word(v))
            }
            _ => Err(sql_err("42601", "syntax error in ltxtquery")),
        }
    }
}

fn write_ltxt(node: &LtxtNode, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match node {
        LtxtNode::Word(v) => write!(f, "{v}"),
        LtxtNode::Not(x) => match x.as_ref() {
            LtxtNode::And(..) | LtxtNode::Or(..) => {
                f.write_str("!( ")?;
                write_ltxt(x, f)?;
                f.write_str(" )")
            }
            _ => {
                f.write_str("!")?;
                write_ltxt(x, f)
            }
        },
        LtxtNode::And(a, b) => {
            if matches!(a.as_ref(), LtxtNode::Or(..)) {
                f.write_str("( ")?;
                write_ltxt(a, f)?;
                f.write_str(" )")?;
            } else {
                write_ltxt(a, f)?;
            }
            f.write_str(" & ")?;
            if matches!(b.as_ref(), LtxtNode::Or(..)) {
                f.write_str("( ")?;
                write_ltxt(b, f)?;
                f.write_str(" )")
            } else {
                write_ltxt(b, f)
            }
        }
        LtxtNode::Or(a, b) => {
            write_ltxt(a, f)?;
            f.write_str(" | ")?;
            write_ltxt(b, f)
        }
    }
}

impl fmt::Display for Ltxtquery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_ltxt(&self.root, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_and_keys_match() {
        let samples = ["", "a", "a.b", "a.b.c", "a.c", "ab", "b", "foo-bar", "foo_bar", "ą.ć"];
        let parsed: Vec<Ltree> = samples.iter().map(|s| Ltree::parse(s).unwrap()).collect();
        for a in &parsed {
            let mut enc = Vec::new();
            a.encode(&mut enc);
            assert_eq!(Ltree::decode(&enc).as_ref(), Some(a));

            let mut ka = Vec::new();
            a.push_key(&mut ka);
            let mut r = Reader(&ka);
            skip_key(&mut r).unwrap();
            assert!(r.0.is_empty());

            for b in &parsed {
                let mut kb = Vec::new();
                b.push_key(&mut kb);
                assert_eq!(ka.cmp(&kb), a.cmp(b), "{a} vs {b}");
            }
        }
    }

    #[test]
    fn lquery_and_ltxtquery_match() {
        let p = Ltree::parse("Top.Science.Astronomy.foo1_bar2_baz").unwrap();
        assert!(Lquery::parse("Top.*{1,2}.foo_bar%*").unwrap().matches(&p));
        assert!(!Lquery::parse("Top.*{3,}.foo_bar%*").unwrap().matches(&p));
        assert!(Lquery::parse("top@.!sport.Astronomy.foo1_bar2%").unwrap().matches(&p));
        assert!(!Lquery::parse("Top.*.foo1_bar").unwrap().matches(&p));
        assert!(!Lquery::parse("Top.*.foo_bar%").unwrap().matches(&Ltree::parse("Top.X.foo_barbaz").unwrap()));
        assert!(Lquery::parse("*.foo_bar%*").unwrap().matches(&Ltree::parse("foo1_bar2_baz").unwrap()));
        assert!(!Lquery::parse("*.foo_bar%*").unwrap().matches(&Ltree::parse("foo1_br2_baz").unwrap()));

        let q = Ltxtquery::parse("science@ & (foo_bar%* | missing) & !pictures").unwrap();
        assert!(q.matches(&p));
        assert_eq!(Ltxtquery::parse(&q.to_string()).unwrap(), q);
        assert_eq!(Ltxtquery::parse("   ").unwrap_err().sqlstate(), "42601");
    }

    #[test]
    fn tree_operations() {
        let a = Ltree::parse("0.1.2.3.5.4.5.6.8.5.6.8").unwrap();
        let b = Ltree::parse("5.6").unwrap();
        assert_eq!(a.index(&b, 0), 6);
        assert_eq!(a.index(&b, 7), 9);
        assert_eq!(a.index(&b, -3), 9);
        assert_eq!(a.index(&Ltree::empty(), 0), -1);

        let p = Ltree::parse("Top.Child1.Child2").unwrap();
        assert_eq!(p.subltree(1, 2).unwrap().to_string(), "Child1");
        assert_eq!(p.subpath(0, Some(2)).unwrap().to_string(), "Top.Child1");
        assert_eq!(p.subpath(1, None).unwrap().to_string(), "Child1.Child2");
        assert_eq!(p.subpath(-2, Some(1)).unwrap().to_string(), "Child1");
        assert_eq!(p.subpath(0, Some(-1)).unwrap().to_string(), "Top.Child1");

        let x = Ltree::parse("1.2.3").unwrap();
        let y = Ltree::parse("1.2.3.4").unwrap();
        let z = Ltree::parse("1.2.5").unwrap();
        assert_eq!(Ltree::lca(&[&x, &y]).unwrap().to_string(), "1.2");
        assert_eq!(Ltree::lca(&[&x, &z]).unwrap().to_string(), "1.2");
        assert_eq!(Ltree::lca(&[&Ltree::parse("1").unwrap(), &x]).unwrap().to_string(), "");
    }
}
