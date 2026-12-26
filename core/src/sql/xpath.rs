//! XPath 1.0 (0.13.0, 25e) dla `xpath()`, `xpath_exists()`, `xmlexists` i `XMLTABLE`: pełna składnia, wszystkie osie i funkcje ze standardu.

use std::cmp::Ordering;

use super::xml::{Doc, Kind, Name, is_name_char, is_name_start, is_space};
use crate::error::{Error, Result, sql_err};
use crate::interrupt;

/// Najgłębiej zagnieżdżone wyrażenie (ochrona stosu).
const MAX_DEPTH: usize = 60;

fn invalid(why: impl Into<String>) -> Error {
    sql_err("10608", "invalid XPath expression").with_detail(why)
}

fn failed(why: impl Into<String>) -> Error {
    sql_err("10608", "could not create XPath object").with_detail(why)
}

// ---------------------------------------------------------------- wyrażenie

#[derive(Debug, Clone, Copy, PartialEq)]
enum Axis {
    Ancestor, AncestorOrSelf, Attribute, Child, Descendant, DescendantOrSelf, Following, FollowingSibling, Namespace, Parent, Preceding,
    PrecedingSibling, This,
}

const AXES: &[(&str, Axis)] = &[
    ("ancestor", Axis::Ancestor), ("ancestor-or-self", Axis::AncestorOrSelf), ("attribute", Axis::Attribute), ("child", Axis::Child),
    ("descendant", Axis::Descendant), ("descendant-or-self", Axis::DescendantOrSelf), ("following", Axis::Following),
    ("following-sibling", Axis::FollowingSibling), ("namespace", Axis::Namespace), ("parent", Axis::Parent), ("preceding", Axis::Preceding),
    ("preceding-sibling", Axis::PrecedingSibling), ("self", Axis::This),
];

#[derive(Debug, Clone, PartialEq)]
enum Test {
    Any,
    Text,
    Comment,
    Pi(Option<String>),
    /// `*` albo `p:*`; `None` = dowolna przestrzeń nazw.
    Wild(Option<String>),
    /// Nazwa: przestrzeń (adres) i część lokalna.
    Name(String, String),
}

#[derive(Debug, Clone, PartialEq)]
struct Step {
    axis: Axis,
    test: Test,
    filters: Vec<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Or, And, Equal, NotEqual, Less, LessEqual, Greater, GreaterEqual, Add, Sub, Mul, Div, Mod, Union,
}

#[derive(Debug, Clone, PartialEq)]
enum Expr {
    Number(f64),
    String(String),
    Binary(Op, Box<Expr>, Box<Expr>),
    Negate(Box<Expr>),
    Call(Func, Vec<Expr>),
    /// Ścieżka od korzenia dokumentu, od wyniku innego wyrażenia (`start`) albo od bieżącego węzła.
    Path { root: bool, start: Option<Box<Expr>>, filters: Vec<Expr>, steps: Vec<Step> },
}

macro_rules! functions {
    ($($name:literal $f:ident $min:literal $max:literal,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Func { $($f,)* }

        /// Nazwa, funkcja, najmniej i najwięcej argumentów.
        const FUNCTIONS: &[(&str, Func, usize, usize)] = &[$(($name, Func::$f, $min, $max),)*];
    };
}

functions! {
    "last" Last 0 0, "position" Position 0 0, "count" Count 1 1, "id" Id 1 1, "local-name" LocalName 0 1, "namespace-uri" NamespaceUri 0 1,
    "name" FullName 0 1, "string" Text 0 1, "concat" Concat 2 1000, "starts-with" StartsWith 2 2, "contains" Contains 2 2,
    "substring-before" Before 2 2, "substring-after" After 2 2, "substring" Substring 2 3, "string-length" Length 0 1,
    "normalize-space" Normalize 0 1, "translate" Translate 3 3, "boolean" Boolean 1 1, "not" Not 1 1, "true" True 0 0, "false" False 0 0,
    "lang" Lang 1 1, "number" Number 0 1, "sum" Sum 1 1, "floor" Floor 1 1, "ceiling" Ceiling 1 1, "round" Round 1 1,
}

// ---------------------------------------------------------------- tekst na wyrażenie

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Number(f64),
    String(String),
    /// Nazwa bez dwukropka, z `p:n` albo `p:*`.
    Name(String),
    Op(&'static str),
    End,
}

const SYMBOLS: [&str; 22] =
    ["::", "//", "..", "!=", "<=", ">=", "/", ".", "(", ")", "[", "]", "@", ",", "|", "+", "-", "=", "<", ">", "*", "$"];

fn tokens(s: &str) -> Result<Vec<Tok>> {
    let mut out: Vec<Tok> = Vec::new();
    let mut rest = s.trim_start_matches(is_space);
    while let Some(c) = rest.chars().next() {
        let digits = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        let mut end;
        if c.is_ascii_digit() || c == '.' && rest[1..].starts_with(|c: char| c.is_ascii_digit()) {
            let whole = digits(rest);
            end = if rest[whole..].starts_with('.') { whole + 1 + digits(&rest[whole + 1..]) } else { whole };
            // wykładnika (`1e20`) nie ma w standardzie, ale przyjmuje go libxml2, a więc i PostgreSQL
            if rest[end..].starts_with(['e', 'E']) {
                let sign = usize::from(rest[end + 1..].starts_with(['+', '-']));
                let power = digits(&rest[end + 1 + sign..]);
                if power > 0 {
                    end += 1 + sign + power;
                }
            }
            out.push(Tok::Number(rest[..end].parse().map_err(|_| invalid(format!("invalid number: {}", &rest[..end])))?));
        } else if c == '"' || c == '\'' {
            let n = rest[1..].find(c).ok_or_else(|| invalid("unfinished literal"))?;
            out.push(Tok::String(rest[1..=n].into()));
            end = n + 2;
        } else if is_name_start(c) && c != ':' {
            let part = |s: &str| s.find(|c| !is_name_char(c) || c == ':').unwrap_or(s.len());
            let mut n = part(rest);
            let tail = &rest[n..];
            if tail.starts_with(':') && !tail.starts_with("::") {
                n += 1;
                if rest[n..].starts_with('*') {
                    n += 1;
                } else if rest[n..].starts_with(is_name_start) && !rest[n..].starts_with(':') {
                    n += part(&rest[n..]);
                } else {
                    return Err(invalid(format!("unexpected end of name: {}", &rest[..n])));
                }
            }
            out.push(Tok::Name(rest[..n].into()));
            end = n;
        } else {
            let symbol = SYMBOLS.into_iter().find(|s| rest.starts_with(s)).ok_or_else(|| invalid(format!("unexpected character: {c}")))?;
            out.push(Tok::Op(symbol));
            end = symbol.len();
        }
        rest = rest[end..].trim_start_matches(is_space);
    }
    out.push(Tok::End);
    Ok(out)
}

struct Parser<'a> {
    toks: Vec<Tok>,
    i: usize,
    depth: usize,
    /// Przestrzenie nazw podane przez użytkownika: przedrostek i adres.
    spaces: &'a [(String, String)],
}

/// Gotowe wyrażenie.
#[derive(Debug, Clone, PartialEq)]
pub struct XPath(Expr);

impl XPath {
    pub fn parse(s: &str, spaces: &[(String, String)]) -> Result<XPath> {
        if s.is_empty() {
            return Err(sql_err("10608", "empty XPath expression"));
        }
        let mut p = Parser { toks: tokens(s)?, i: 0, depth: 0, spaces };
        let e = p.expr(0)?;
        match p.peek() {
            Tok::End => Ok(XPath(e)),
            t => Err(invalid(format!("unexpected {t:?}"))),
        }
    }

    pub fn eval_at(&self, doc: &Doc, at: &At) -> Result<Value> {
        Eval { doc }.expr(&self.0, Context { node: at.clone(), position: 1, size: 1 })
    }

    /// Wynik dla węzła; `position` = który to węzeł z kolei.
    pub fn eval(&self, doc: &Doc, node: usize, position: usize) -> Result<Value> {
        Eval { doc }.expr(&self.0, Context { node: At::Node(node), position, size: position })
    }
}

impl Parser<'_> {
    fn peek(&self) -> &Tok {
        &self.toks[self.i]
    }

    fn next(&self) -> &Tok {
        self.toks.get(self.i + 1).unwrap_or(&Tok::End)
    }

    fn eat(&mut self, op: &'static str) -> bool {
        let found = *self.peek() == Tok::Op(op);
        self.i += usize::from(found);
        found
    }

    fn expect(&mut self, op: &'static str) -> Result<()> {
        if self.eat(op) { Ok(()) } else { Err(invalid(format!("expected {op}"))) }
    }

    /// Operator dwuargumentowy i jego moc. Nazwa jest tu operatorem, bo stoi za wyrażeniem.
    fn operator(&self) -> Option<(Op, u8)> {
        Some(match self.peek() {
            Tok::Name(n) => match n.as_str() {
                "or" => (Op::Or, 1),
                "and" => (Op::And, 2),
                "div" => (Op::Div, 6),
                "mod" => (Op::Mod, 6),
                _ => return None,
            },
            Tok::Op(o) => match *o {
                "=" => (Op::Equal, 3),
                "!=" => (Op::NotEqual, 3),
                "<" => (Op::Less, 4),
                "<=" => (Op::LessEqual, 4),
                ">" => (Op::Greater, 4),
                ">=" => (Op::GreaterEqual, 4),
                "+" => (Op::Add, 5),
                "-" => (Op::Sub, 5),
                "*" => (Op::Mul, 6),
                "|" => (Op::Union, 8),
                _ => return None,
            },
            _ => return None,
        })
    }

    fn expr(&mut self, min: u8) -> Result<Expr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(sql_err("54001", "XPath expression is nested too deeply"));
        }
        let mut left = if self.eat("-") { Expr::Negate(Box::new(self.expr(7)?)) } else { self.path()? };
        let mut chain = 0;
        while let Some((op, power)) = self.operator().filter(|o| o.1 >= min.max(1)) {
            chain += 1;
            if chain > MAX_DEPTH {
                return Err(sql_err("54001", "XPath expression is too long"));
            }
            if op == Op::Union && !(is_path(&left)) {
                return Err(invalid("| needs node sets"));
            }
            self.i += 1;
            let right = self.expr(power + 1)?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        self.depth -= 1;
        Ok(left)
    }

    /// Czy w tym miejscu zaczyna się krok ścieżki?
    fn at_step(&self) -> bool {
        match self.peek() {
            Tok::Op(o) => matches!(*o, "." | ".." | "@" | "*"),
            Tok::Name(n) => *self.next() != Tok::Op("(") || is_node_type(n),
            _ => false,
        }
    }

    fn path(&mut self) -> Result<Expr> {
        let mut steps = Vec::new();
        let (mut root, mut start, mut filters) = (false, None, Vec::new());
        if self.eat("/") {
            root = true;
            if self.at_step() {
                steps.push(self.step()?);
            } else {
                return Ok(Expr::Path { root, start, filters, steps });
            }
        } else if self.eat("//") {
            root = true;
            steps.push(DESCENDANTS);
            steps.push(self.step()?);
        } else if self.at_step() {
            steps.push(self.step()?);
        } else {
            let e = self.primary()?;
            filters = self.filters()?;
            if filters.is_empty() && !matches!(self.peek(), Tok::Op("/" | "//")) {
                return Ok(e);
            }
            start = Some(Box::new(e));
        }
        loop {
            if self.eat("//") {
                steps.push(DESCENDANTS);
            } else if !self.eat("/") {
                return Ok(Expr::Path { root, start, filters, steps });
            }
            steps.push(self.step()?);
        }
    }

    fn filters(&mut self) -> Result<Vec<Expr>> {
        let mut out = Vec::new();
        while self.eat("[") {
            out.push(self.expr(0)?);
            self.expect("]")?;
        }
        Ok(out)
    }

    fn step(&mut self) -> Result<Step> {
        if self.eat("..") {
            return Ok(Step { axis: Axis::Parent, test: Test::Any, filters: Vec::new() });
        }
        if self.eat(".") {
            return Ok(Step { axis: Axis::This, test: Test::Any, filters: Vec::new() });
        }
        let mut axis = Axis::Child;
        if self.eat("@") {
            axis = Axis::Attribute;
        } else if let (Tok::Name(n), Tok::Op("::")) = (self.peek(), self.next()) {
            axis = AXES.iter().find(|a| a.0 == n).ok_or_else(|| invalid(format!("unknown axis: {n}")))?.1;
            self.i += 2;
        }
        let test = self.test()?;
        Ok(Step { axis, test, filters: self.filters()? })
    }

    fn uri(&self, prefix: &str) -> Result<String> {
        if prefix == "xml" {
            return Ok(super::xml::XML_NS.into());
        }
        let found = self.spaces.iter().rev().find(|s| s.0 == prefix);
        found.map(|s| s.1.clone()).ok_or_else(|| failed(format!("undefined namespace prefix: {prefix}")))
    }

    fn test(&mut self) -> Result<Test> {
        if self.eat("*") {
            return Ok(Test::Wild(None));
        }
        let Tok::Name(name) = self.peek().clone() else { return Err(invalid("node test expected")) };
        self.i += 1;
        if is_node_type(&name) && self.eat("(") {
            let test = match (name.as_str(), self.peek().clone()) {
                ("processing-instruction", Tok::String(s)) => {
                    self.i += 1;
                    Test::Pi(Some(s))
                }
                ("processing-instruction", _) => Test::Pi(None),
                ("text", _) => Test::Text,
                ("comment", _) => Test::Comment,
                _ => Test::Any,
            };
            self.expect(")")?;
            return Ok(test);
        }
        Ok(match name.split_once(':') {
            Some((p, "*")) => Test::Wild(Some(self.uri(p)?)),
            Some((p, local)) => Test::Name(self.uri(p)?, local.into()),
            None => Test::Name(String::new(), name),
        })
    }

    fn primary(&mut self) -> Result<Expr> {
        let tok = self.peek().clone();
        self.i += 1;
        match tok {
            Tok::Number(n) => Ok(Expr::Number(n)),
            Tok::String(s) => Ok(Expr::String(s)),
            Tok::Op("(") => {
                let e = self.expr(0)?;
                self.expect(")")?;
                Ok(e)
            }
            Tok::Op("$") => match self.peek() {
                Tok::Name(n) => Err(failed(format!("undefined variable: {n}"))),
                _ => Err(invalid("variable name expected")),
            },
            Tok::Name(name) if *self.peek() == Tok::Op("(") => {
                self.i += 1;
                let mut args = Vec::new();
                if !self.eat(")") {
                    loop {
                        args.push(self.expr(0)?);
                        if !self.eat(",") {
                            break;
                        }
                    }
                    self.expect(")")?;
                }
                let (_, f, min, max) = FUNCTIONS.iter().find(|f| f.0 == name).ok_or_else(|| failed(format!("unregistered function: {name}")))?;
                if !(*min..=*max).contains(&args.len()) {
                    return Err(failed(format!("invalid number of arguments: {name}")));
                }
                Ok(Expr::Call(*f, args))
            }
            t => Err(invalid(if t == Tok::End { "unexpected end".to_string() } else { format!("unexpected {t:?}") })),
        }
    }
}

const DESCENDANTS: Step = Step { axis: Axis::DescendantOrSelf, test: Test::Any, filters: Vec::new() };

fn is_node_type(n: &str) -> bool {
    matches!(n, "node" | "text" | "comment" | "processing-instruction")
}

fn is_path(e: &Expr) -> bool {
    matches!(e, Expr::Path { .. } | Expr::Binary(Op::Union, ..) | Expr::Call(Func::Id, _))
}

// ---------------------------------------------------------------- liczenie

/// Węzeł drzewa, atrybut elementu albo widoczna w nim przestrzeń nazw. Kolejność = kolejność w dokumencie.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum At {
    Node(usize),
    Space(usize, String),
    Attribute(usize, usize),
}

impl At {
    fn key(&self) -> (usize, u8, usize, &str) {
        match self {
            At::Node(n) => (*n, 0, 0, ""),
            At::Space(n, p) => (*n, 1, 0, p),
            At::Attribute(n, i) => (*n, 2, *i, ""),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Nodes(Vec<At>),
    Boolean(bool),
    Number(f64),
    Text(String),
}

#[derive(Clone)]
struct Context {
    node: At,
    position: usize,
    size: usize,
}

struct Eval<'d> {
    doc: &'d Doc,
}

/// Liczba z tekstu: tylko cyfry, kropka i minus, inaczej NaN.
fn number(s: &str) -> f64 {
    let s = s.trim_matches(is_space);
    let digits = s.strip_prefix('-').unwrap_or(s);
    let plain = digits.bytes().all(|b| b.is_ascii_digit() || b == b'.') && digits.bytes().any(|b| b.is_ascii_digit());
    if plain { s.parse().unwrap_or(f64::NAN) } else { f64::NAN }
}

/// Liczba jako tekst z 15 cyframi znaczącymi, jak w libxml2.
pub fn number_text(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if x == x.trunc() && x.abs() < 2_147_483_648.0 {
        return (x as i64).to_string();
    }
    let trim = |s: &str| if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s.to_string() };
    if (1e-5..=1e9).contains(&x.abs()) {
        let places = (14 - x.abs().log10().floor() as i64).max(0) as usize;
        return trim(&format!("{x:.places$}"));
    }
    let text = format!("{x:.14e}");
    let (digits, power) = text.split_once('e').unwrap_or((&text, "0"));
    let power: i32 = power.parse().unwrap_or(0);
    format!("{}e{}{:02}", trim(digits), if power < 0 { '-' } else { '+' }, power.abs())
}

impl Value {
    pub fn boolean(&self) -> bool {
        match self {
            Value::Nodes(n) => !n.is_empty(),
            Value::Boolean(b) => *b,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::Text(s) => !s.is_empty(),
        }
    }

    pub fn text(&self, doc: &Doc) -> String {
        match self {
            Value::Nodes(n) => n.first().map_or(String::new(), |n| string_value(doc, n)),
            Value::Boolean(b) => b.to_string(),
            Value::Number(n) => number_text(*n),
            Value::Text(s) => s.clone(),
        }
    }

    pub fn number(&self, doc: &Doc) -> f64 {
        match self {
            Value::Number(n) => *n,
            Value::Boolean(b) => f64::from(u8::from(*b)),
            v => number(&v.text(doc)),
        }
    }
}

pub fn string_value(doc: &Doc, at: &At) -> String {
    match at {
        At::Node(n) => doc.string_value(*n),
        At::Attribute(n, i) => match &doc.nodes[*n].kind {
            Kind::Element { attributes, .. } => attributes[*i].value.clone(),
            _ => String::new(),
        },
        At::Space(n, prefix) => doc.space(*n, prefix).unwrap_or_default().into(),
    }
}

impl Eval<'_> {
    fn expr(&self, e: &Expr, c: Context) -> Result<Value> {
        Ok(match e {
            Expr::Number(n) => Value::Number(*n),
            Expr::String(s) => Value::Text(s.clone()),
            Expr::Negate(e) => Value::Number(-self.expr(e, c)?.number(self.doc)),
            Expr::Binary(op, l, r) => self.binary(*op, l, r, c)?,
            Expr::Call(f, args) => self.call(*f, args, c)?,
            Expr::Path { root, start, filters, steps } => self.path(*root, start.as_deref(), filters, steps, c)?,
        })
    }

    fn binary(&self, op: Op, l: &Expr, r: &Expr, c: Context) -> Result<Value> {
        let left = self.expr(l, c.clone())?;
        match (op, left.boolean()) {
            (Op::Or, true) => return Ok(Value::Boolean(true)),
            (Op::And, false) => return Ok(Value::Boolean(false)),
            _ => {}
        }
        let right = self.expr(r, c)?;
        let (a, b) = (|| left.number(self.doc), || right.number(self.doc));
        Ok(match op {
            Op::Or | Op::And => Value::Boolean(right.boolean()),
            Op::Add => Value::Number(a() + b()),
            Op::Sub => Value::Number(a() - b()),
            Op::Mul => Value::Number(a() * b()),
            Op::Div => Value::Number(a() / b()),
            Op::Mod => Value::Number(a() % b()),
            Op::Union => {
                let (Value::Nodes(mut a), Value::Nodes(b)) = (left, right) else { return Err(failed("invalid type")) };
                a.extend(b);
                Value::Nodes(sorted(a))
            }
            _ => Value::Boolean(self.compare(op, &left, &right)?),
        })
    }

    /// Porównanie: zbiór węzłów pasuje, gdy pasuje choć jeden z nich.
    fn compare(&self, op: Op, l: &Value, r: &Value) -> Result<bool> {
        let ordered = |a: f64, b: f64| match op {
            Op::Equal => a == b,
            Op::NotEqual => a != b,
            Op::Less => a < b,
            Op::LessEqual => a <= b,
            Op::Greater => a > b,
            _ => a >= b,
        };
        let equality = matches!(op, Op::Equal | Op::NotEqual);
        let same = |b: bool| b == (op == Op::Equal);
        let values = |n: &[At]| n.iter().map(|n| string_value(self.doc, n)).collect::<Vec<_>>();
        Ok(match (l, r) {
            (Value::Nodes(a), Value::Nodes(b)) => {
                let (a, b) = (values(a), values(b));
                if op == Op::Equal {
                    let known: std::collections::HashSet<_> = a.iter().collect();
                    return Ok(b.iter().any(|b| known.contains(b)));
                }
                if op == Op::NotEqual {
                    return Ok(a.iter().any(|x| b.iter().any(|y| x != y)));
                }
                // wystarczy najmniejsza i największa z każdej strony
                let range = |v: &[String]| {
                    let numbers = || v.iter().map(|s| number(s)).filter(|n| !n.is_nan());
                    [numbers().fold(f64::NAN, f64::min), numbers().fold(f64::NAN, f64::max)]
                };
                let (a, b) = (range(&a), range(&b));
                a.iter().any(|x| b.iter().any(|y| ordered(*x, *y)))
            }
            (Value::Nodes(_), Value::Boolean(_)) | (Value::Boolean(_), Value::Nodes(_)) => {
                if equality { same(l.boolean() == r.boolean()) } else { ordered(f64::from(u8::from(l.boolean())), f64::from(u8::from(r.boolean()))) }
            }
            (Value::Nodes(a), Value::Text(s)) if equality => values(a).iter().any(|a| same(a == s)),
            (Value::Text(s), Value::Nodes(b)) if equality => values(b).iter().any(|b| same(b == s)),
            (Value::Nodes(a), other) => values(a).iter().any(|a| ordered(number(a), other.number(self.doc))),
            (other, Value::Nodes(b)) => values(b).iter().any(|b| ordered(other.number(self.doc), number(b))),
            _ if !equality => ordered(l.number(self.doc), r.number(self.doc)),
            (Value::Boolean(_), _) | (_, Value::Boolean(_)) => same(l.boolean() == r.boolean()),
            (Value::Number(_), _) | (_, Value::Number(_)) => ordered(l.number(self.doc), r.number(self.doc)),
            (a, b) => same(a.text(self.doc) == b.text(self.doc)),
        })
    }

    fn path(&self, root: bool, start: Option<&Expr>, filters: &[Expr], steps: &[Step], c: Context) -> Result<Value> {
        let mut nodes = match start {
            Some(e) => match self.expr(e, c)? {
                Value::Nodes(n) => n,
                _ => return Err(failed("invalid type")),
            },
            None if root => vec![At::Node(0)],
            None => vec![c.node],
        };
        for f in filters {
            nodes = self.filter(nodes, f)?;
        }
        let mut i = 0;
        while let Some(step) = steps.get(i) {
            i += 1;
            // `//x` bez warunków to po prostu potomkowie o tej nazwie
            let joined = match steps.get(i) {
                Some(next) if *step == DESCENDANTS && next.axis == Axis::Child && next.filters.is_empty() => {
                    i += 1;
                    Some(Step { axis: Axis::Descendant, ..next.clone() })
                }
                _ => None,
            };
            let step = joined.as_ref().unwrap_or(step);
            let mut out = Vec::new();
            // potomkowie potomka należą już do wyniku jego przodka
            let mut covered = 0;
            for n in &nodes {
                interrupt::check()?;
                if step.filters.is_empty() && matches!(step.axis, Axis::Descendant | Axis::DescendantOrSelf)
                    && let At::Node(id) = n
                {
                    if *id < covered {
                        continue;
                    }
                    covered = self.end(*id);
                }
                let mut found = self.axis(step.axis, n)?;
                found.retain(|x| self.fits(x, &step.test, step.axis));
                for f in &step.filters {
                    found = self.filter(found, f)?;
                }
                out.append(&mut found);
            }
            nodes = sorted(out);
        }
        Ok(Value::Nodes(nodes))
    }

    fn filter(&self, nodes: Vec<At>, f: &Expr) -> Result<Vec<At>> {
        let size = nodes.len();
        if let Expr::Number(n) = f {
            return Ok(nodes.into_iter().enumerate().filter(|(i, _)| (i + 1) as f64 == *n).map(|n| n.1).collect());
        }
        let mut out = Vec::new();
        for (i, node) in nodes.into_iter().enumerate() {
            interrupt::check()?;
            let keep = match self.expr(f, Context { node: node.clone(), position: i + 1, size })? {
                Value::Number(n) => n == (i + 1) as f64,
                v => v.boolean(),
            };
            if keep {
                out.push(node);
            }
        }
        Ok(out)
    }

    /// Pierwszy numer za węzłem i jego potomkami (numery idą w kolejności dokumentu).
    fn end(&self, mut n: usize) -> usize {
        while let Some(last) = self.doc.nodes[n].children.last() {
            n = *last;
        }
        n + 1
    }

    /// Węzły na osi, od najbliższego.
    fn axis(&self, axis: Axis, at: &At) -> Result<Vec<At>> {
        let doc = self.doc;
        let (n, inner) = match at {
            At::Node(n) => (*n, false),
            At::Attribute(n, _) | At::Space(n, _) => (*n, true),
        };
        let nodes = |range: std::ops::Range<usize>| range.map(At::Node).collect::<Vec<_>>();
        let ancestors = |mut n: usize| {
            let mut out = Vec::new();
            while n != 0 {
                n = doc.nodes[n].parent;
                out.push(At::Node(n));
            }
            out
        };
        let siblings = || {
            let all = &doc.nodes[doc.nodes[n].parent].children;
            // dzieci są uporządkowane, a korzeń nie jest niczyim dzieckiem
            all.binary_search(&n).ok().map(|i| (&all[..i], &all[i + 1..]))
        };
        Ok(match axis {
            Axis::This => vec![at.clone()],
            Axis::Parent if inner => vec![At::Node(n)],
            Axis::Parent if n == 0 => Vec::new(),
            Axis::Parent => vec![At::Node(doc.nodes[n].parent)],
            Axis::Ancestor | Axis::AncestorOrSelf => {
                let mut out = Vec::new();
                if axis == Axis::AncestorOrSelf {
                    out.push(at.clone());
                }
                if inner {
                    out.push(At::Node(n));
                }
                out.extend(ancestors(n));
                out
            }
            Axis::DescendantOrSelf if inner => vec![at.clone()],
            Axis::Following if inner => nodes(n + 1..doc.nodes.len()),
            Axis::Preceding => {
                let above = ancestors(n);
                (1..n).rev().map(At::Node).filter(|x| !above.contains(x)).collect()
            }
            _ if inner => Vec::new(),
            Axis::Child => doc.nodes[n].children.iter().copied().map(At::Node).collect(),
            Axis::Descendant => nodes(n + 1..self.end(n)),
            Axis::DescendantOrSelf => nodes(n..self.end(n)),
            Axis::Following => nodes(self.end(n)..doc.nodes.len()),
            Axis::FollowingSibling => siblings().map_or_else(Vec::new, |s| s.1.iter().copied().map(At::Node).collect()),
            Axis::PrecedingSibling => siblings().map_or_else(Vec::new, |s| s.0.iter().rev().copied().map(At::Node).collect()),
            Axis::Attribute => match &doc.nodes[n].kind {
                Kind::Element { attributes, .. } => (0..attributes.len()).map(|i| At::Attribute(n, i)).collect(),
                _ => Vec::new(),
            },
            Axis::Namespace => {
                if !matches!(doc.nodes[n].kind, Kind::Element { .. }) {
                    return Ok(Vec::new());
                }
                let mut out: Vec<String> = Vec::new();
                for x in std::iter::once(At::Node(n)).chain(ancestors(n)) {
                    if let At::Node(x) = x
                        && let Kind::Element { spaces, .. } = &doc.nodes[x].kind
                    {
                        spaces.iter().for_each(|s| if !out.contains(&s.0) { out.push(s.0.clone()) });
                    }
                }
                out.push("xml".into());
                out.into_iter().filter(|p| doc.space(n, p).is_some_and(|u| !u.is_empty())).map(|p| At::Space(n, p)).collect()
            }
        })
    }

    fn fits(&self, at: &At, test: &Test, axis: Axis) -> bool {
        let name = match at {
            At::Node(n) => match &self.doc.nodes[*n].kind {
                Kind::Doctype(_) => return false,
                Kind::Element { name, .. } if !matches!(axis, Axis::Attribute | Axis::Namespace) => Some(name),
                kind => {
                    return match test {
                        Test::Any => true,
                        Test::Text => matches!(kind, Kind::Text(_) | Kind::CData(_)),
                        Test::Comment => matches!(kind, Kind::Comment(_)),
                        Test::Pi(None) => matches!(kind, Kind::Pi { .. }),
                        Test::Pi(Some(t)) => matches!(kind, Kind::Pi { target, .. } if target == t),
                        _ => false,
                    };
                }
            },
            At::Attribute(n, i) if axis == Axis::Attribute => match &self.doc.nodes[*n].kind {
                Kind::Element { attributes, .. } => Some(&attributes[*i].name),
                _ => None,
            },
            At::Space(_, p) if axis == Axis::Namespace => {
                return match test {
                    Test::Any | Test::Wild(None) => true,
                    Test::Name(uri, local) => uri.is_empty() && local == p,
                    _ => false,
                };
            }
            _ => None,
        };
        match (test, name) {
            (Test::Any, _) => true,
            (Test::Wild(None), n) => n.is_some(),
            (Test::Wild(Some(uri)), Some(n)) => n.uri == *uri,
            (Test::Name(uri, local), Some(n)) => n.uri == *uri && n.local == *local,
            _ => false,
        }
    }

    fn name_of(&self, at: &At) -> Option<Name> {
        let plain = |s: &str| Some(Name { prefix: String::new(), local: s.into(), uri: String::new() });
        match at {
            At::Space(_, p) => plain(p),
            At::Node(n) => match &self.doc.nodes[*n].kind {
                Kind::Element { name, .. } => Some(name.clone()),
                Kind::Pi { target, .. } => plain(target),
                _ => None,
            },
            At::Attribute(n, i) => match &self.doc.nodes[*n].kind {
                Kind::Element { attributes, .. } => Some(attributes[*i].name.clone()),
                _ => None,
            },
        }
    }

    #[inline(never)]
    fn call(&self, f: Func, args: &[Expr], c: Context) -> Result<Value> {
        let doc = self.doc;
        let mut values = Vec::with_capacity(args.len());
        for a in args {
            values.push(self.expr(a, c.clone())?);
        }
        let text = |i: usize| values.get(i).map_or_else(|| string_value(doc, &c.node), |v: &Value| v.text(doc));
        let num = |i: usize| values.get(i).map_or_else(|| number(&string_value(doc, &c.node)), |v| v.number(doc));
        let nodes = |i: usize| match values.get(i) {
            Some(Value::Nodes(n)) => Ok(n.clone()),
            Some(_) => Err(failed("invalid type")),
            None => Ok(vec![c.node.clone()]),
        };
        let named = |pick: fn(Name) -> String| -> Result<Value> {
            Ok(Value::Text(nodes(0)?.first().and_then(|n| self.name_of(n)).map_or(String::new(), pick)))
        };
        Ok(match f {
            Func::Last => Value::Number(c.size as f64),
            Func::Position => Value::Number(c.position as f64),
            Func::Count => Value::Number(nodes(0)?.len() as f64),
            // identyfikatory zna tylko DTD, a jej nie czytamy; `xml:id` działa zawsze
            Func::Id => {
                let wanted: Vec<String> = match &values[0] {
                    Value::Nodes(n) => n.iter().flat_map(|n| words(&string_value(doc, n))).collect(),
                    v => words(&v.text(doc)),
                };
                let has = |k: &Kind| {
                    let Kind::Element { attributes, .. } = k else { return false };
                    attributes.iter().any(|a| a.name.prefix == "xml" && a.name.local == "id" && wanted.contains(&a.value))
                };
                Value::Nodes((0..doc.nodes.len()).filter(|n| has(&doc.nodes[*n].kind)).map(At::Node).collect())
            }
            Func::LocalName => named(|n| n.local)?,
            Func::NamespaceUri => named(|n| n.uri)?,
            Func::FullName => named(|n| n.full())?,
            Func::Text => Value::Text(text(0)),
            Func::Concat => Value::Text((0..values.len()).map(text).collect()),
            Func::StartsWith => Value::Boolean(text(0).starts_with(&text(1))),
            Func::Contains => Value::Boolean(text(0).contains(&text(1))),
            Func::Before => Value::Text(text(0).split_once(&text(1)).map_or("", |p| p.0).into()),
            Func::After => Value::Text(text(0).split_once(&text(1)).map_or("", |p| p.1).into()),
            Func::Substring => {
                let from = round(num(1));
                let to = if values.len() > 2 { from + round(num(2)) } else { f64::INFINITY };
                let inside = |i: usize| (i + 1) as f64 >= from && ((i + 1) as f64) < to;
                Value::Text(text(0).chars().enumerate().filter(|(i, _)| inside(*i)).map(|c| c.1).collect())
            }
            Func::Length => Value::Number(text(0).chars().count() as f64),
            Func::Normalize => Value::Text(words(&text(0)).join(" ")),
            Func::Translate => {
                let (from, to): (Vec<char>, Vec<char>) = (text(1).chars().collect(), text(2).chars().collect());
                let change = |c: char| from.iter().position(|f| *f == c).map_or(Some(c), |i| to.get(i).copied());
                Value::Text(text(0).chars().filter_map(change).collect())
            }
            Func::Boolean => Value::Boolean(values[0].boolean()),
            Func::Not => Value::Boolean(!values[0].boolean()),
            Func::True => Value::Boolean(true),
            Func::False => Value::Boolean(false),
            Func::Lang => {
                let wanted = text(0).to_lowercase();
                let (At::Node(mut n) | At::Attribute(mut n, _) | At::Space(mut n, _)) = c.node;
                let found = loop {
                    if let Kind::Element { attributes, .. } = &doc.nodes[n].kind
                        && let Some(a) = attributes.iter().find(|a| a.name.prefix == "xml" && a.name.local == "lang")
                    {
                        break Some(a.value.to_lowercase());
                    }
                    if n == 0 {
                        break None;
                    }
                    n = doc.nodes[n].parent;
                };
                Value::Boolean(found.is_some_and(|l| l.strip_prefix(&wanted).is_some_and(|r| r.is_empty() || r.starts_with('-'))))
            }
            Func::Number => Value::Number(num(0)),
            Func::Sum => Value::Number(nodes(0)?.iter().map(|n| number(&string_value(doc, n))).sum::<f64>() + 0.0),
            Func::Floor => Value::Number(num(0).floor()),
            Func::Ceiling => Value::Number(num(0).ceil()),
            Func::Round => Value::Number(round(num(0))),
        })
    }
}

fn words(s: &str) -> Vec<String> {
    s.split(is_space).filter(|w| !w.is_empty()).map(String::from).collect()
}

/// Zaokrąglenie do najbliższej, a połówki w górę.
fn round(x: f64) -> f64 {
    if x.is_finite() { (x + 0.5).floor() } else { x }
}

/// Kolejność dokumentu, bez powtórzeń.
fn sorted(mut v: Vec<At>) -> Vec<At> {
    if !v.is_sorted_by(|a, b| a.key().cmp(&b.key()) == Ordering::Less) {
        v.sort_unstable_by(|a, b| a.key().cmp(&b.key()));
        v.dedup();
    }
    v
}
