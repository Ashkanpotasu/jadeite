//! Ścieżki SQL/JSON (`jsonpath`) jak w PostgreSQL 19: budowa ścieżki i druk kanoniczny. Parser jest w `jsonpath/parser.rs`, wykonanie
//! w `jsonpath/run.rs`, daty i czas w `jsonpath/datetime.rs`.
//!
//! Tryb **lax** (domyślny): tablice rozwijane automatycznie o jeden poziom, brakujące klucze i złe indeksy dają pusty wynik. **strict**: błędy.
//! Błędy tłumi `silent` w funkcjach `jsonb_path_*`.

use std::cell::RefCell;
use std::rc::Rc;

use super::expr::Bound;
use super::json::{Jsonb, Kind, Tree};
use super::numeric::Numeric;
use super::regex::{Flags, Regex};
use super::types::Value;
use super::zone;
use crate::error::{Result, sql_err};

mod datetime;
mod parser;
mod run;

use run::Ctx;

pub use parser::parse;
pub use run::{Item, Vars, eval, item_jsonb, path_exists, try_eval, try_exists};

pub struct Path {
    expr: Expr,
    strict: bool,
}

enum Expr {
    Root,
    Current,
    Var(String),
    Last,
    Lit(Lit),
    /// Początek i kroki po nim: `$.a[0]`.
    Path(Box<Expr>, Vec<Step>),
    Unary(Un, Box<Expr>),
    Binary(Bin, Box<Expr>, Box<Expr>),
    Exists(Box<Expr>),
    IsUnknown(Box<Expr>),
    StartsWith(Box<Expr>, Box<Expr>),
    LikeRegex(Box<Expr>, String, RegexFlags, Box<Regex>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
}

enum Step {
    Member(String),
    AnyMember,
    /// `[1, 3 to last]`
    Index(Vec<(Expr, Option<Expr>)>),
    AnyIndex,
    /// `.**{n to m}`: poziomy potomków, 0 = sam element, [`LEAVES`] = `last`.
    Recursive(u32, u32),
    Filter(Box<Expr>),
    Method(Method, Vec<Lit>),
}

/// `last` w `.**{...}`: najgłębszy poziom.
const LEAVES: u32 = u32::MAX;

enum Lit {
    Num(Numeric),
    Str(String),
    Bool(bool),
    Null,
}

#[derive(Clone, Copy, PartialEq)]
enum Un {
    Plus,
    Minus,
}

#[derive(Clone, Copy, PartialEq)]
enum Bin {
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

/// Flagi `like_regex` (XQuery): `i`, `s`, `m`, `x`, `q`.
#[derive(Clone, Copy, Default)]
struct RegexFlags {
    icase: bool,
    dotall: bool,
    lines: bool,
    spaces: bool,
    quoted: bool,
}

impl RegexFlags {
    /// Flagi naszego silnika. Bez `s` kropka nie pasuje do końca linii, inaczej niż w operatorze `~`; `q` wyłącza pozostałe.
    fn engine(self) -> Flags {
        Flags {
            icase: self.icase,
            partial: !self.dotall && !self.quoted,
            weird: self.lines && !self.quoted,
            quoted: self.quoted,
            ..Flags::default()
        }
    }
}

macro_rules! methods {
    ($($name:ident $text:literal),* $(,)?) => {
        #[derive(Clone, Copy, PartialEq)]
        enum Method {
            $($name),*
        }

        impl Method {
            const ALL: [Method; [$($text),*].len()] = [$(Method::$name),*];

            fn name(self) -> &'static str {
                match self {
                    $(Method::$name => $text),*
                }
            }
        }
    };
}

methods! {
    Type "type", Size "size", Double "double", Floor "floor", Ceiling "ceiling", Abs "abs", Boolean "boolean", String "string", Number "number",
    Decimal "decimal", Integer "integer", Bigint "bigint", KeyValue "keyvalue", Datetime "datetime", Date "date", Time "time", TimeTz "time_tz",
    Timestamp "timestamp", TimestampTz "timestamp_tz", Lower "lower", Upper "upper", Initcap "initcap", Ltrim "ltrim", Rtrim "rtrim",
    Btrim "btrim", Replace "replace", SplitPart "split_part",
}

/// Czy wyrażenie jest warunkiem (jak `predicate` w gramatyce PostgreSQL)?
fn is_predicate(e: &Expr) -> bool {
    match e {
        Expr::Binary(op, ..) => !matches!(op, Bin::Add | Bin::Sub | Bin::Mul | Bin::Div | Bin::Mod),
        Expr::And(..) | Expr::Or(..) | Expr::Not(_) | Expr::Exists(_) | Expr::IsUnknown(_) | Expr::StartsWith(..) | Expr::LikeRegex(..) => true,
        _ => false,
    }
}

/// Czy ścieżka ma metodę daty lub czasu? Jej wynik może zależeć od strefy sesji.
fn reads_dates(e: &Expr) -> bool {
    match e {
        Expr::Root | Expr::Current | Expr::Var(_) | Expr::Last | Expr::Lit(_) => false,
        Expr::Path(head, steps) => {
            reads_dates(head)
                || steps.iter().any(|s| match s {
                    Step::Method(m, _) => {
                        matches!(m, Method::Datetime | Method::Date | Method::Time | Method::TimeTz | Method::Timestamp | Method::TimestampTz)
                    }
                    Step::Filter(e) => reads_dates(e),
                    Step::Index(list) => list.iter().any(|(from, to)| reads_dates(from) || to.as_ref().is_some_and(reads_dates)),
                    _ => false,
                })
        }
        Expr::Unary(_, a) | Expr::Exists(a) | Expr::IsUnknown(a) | Expr::LikeRegex(a, ..) | Expr::Not(a) => reads_dates(a),
        Expr::Binary(_, a, b) | Expr::StartsWith(a, b) | Expr::And(a, b) | Expr::Or(a, b) => reads_dates(a) || reads_dates(b),
    }
}

/// Jak [`parse`], ale pamięta ostatnią ścieżkę: `JSON_VALUE(j, '$.a')` ma tę samą w każdym wierszu.
pub fn parse_cached(text: &str) -> Result<Rc<Path>> {
    thread_local!(static LAST: RefCell<Option<(String, Rc<Path>)>> = const { RefCell::new(None) });
    if let Some(p) = LAST.with_borrow(|l| l.as_ref().filter(|l| l.0 == text).map(|l| l.1.clone())) {
        return Ok(p);
    }
    let path = Rc::new(parse(text)?);
    LAST.set(Some((text.to_string(), path.clone())));
    Ok(path)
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

pub fn quote(s: &str) -> String {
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

/// Priorytet jak `operationPriority` w PostgreSQL.
fn priority(e: &Expr) -> u8 {
    match e {
        Expr::Or(..) => 0,
        Expr::And(..) => 1,
        Expr::Binary(Bin::Add | Bin::Sub, ..) => 3,
        Expr::Binary(Bin::Mul | Bin::Div | Bin::Mod, ..) => 4,
        Expr::Binary(..) | Expr::StartsWith(..) => 2,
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

/// Druk kanoniczny. `brackets` otacza nawiasami działania i porównania; wołający prosi o nie tam, gdzie są potrzebne.
fn print(e: &Expr, out: &mut String, brackets: bool) {
    let operand = |a: &Expr, out: &mut String| print(a, out, priority(a) <= priority(e));
    let two = |a: &Expr, op: &str, b: &Expr, out: &mut String| {
        operand(a, out);
        out.push(' ');
        out.push_str(op);
        out.push(' ');
        operand(b, out);
    };
    let brackets = brackets && matches!(e, Expr::And(..) | Expr::Or(..) | Expr::StartsWith(..) | Expr::Binary(..) | Expr::Unary(..) | Expr::LikeRegex(..));
    if brackets {
        out.push('(');
    }
    match e {
        Expr::Root => out.push('$'),
        Expr::Current => out.push('@'),
        Expr::Var(v) => {
            out.push('$');
            out.push_str(&quote(v));
        }
        Expr::Last => out.push_str("last"),
        Expr::Lit(l) => print_literal(l, out),
        Expr::Path(head, steps) => {
            // Liczba potrzebuje nawiasów, żeby kropka nie stała się jej częścią. `!(...)`, `exists (...)` i `is unknown` – żeby tekst dało się
            // przeczytać z powrotem (PostgreSQL ich tu nie pisze i własnego wyniku już nie przyjmuje).
            let closed = matches!(**head, Expr::Lit(Lit::Num(_)) | Expr::Not(_) | Expr::Exists(_) | Expr::IsUnknown(_));
            if closed {
                out.push('(');
            }
            print(head, out, true);
            if closed {
                out.push(')');
            }
            steps.iter().for_each(|s| print_step(s, out));
        }
        Expr::Unary(op, a) => {
            out.push(if *op == Un::Plus { '+' } else { '-' });
            operand(a, out);
        }
        Expr::And(a, b) => two(a, "&&", b, out),
        Expr::Or(a, b) => two(a, "||", b, out),
        Expr::StartsWith(a, b) => two(a, "starts with", b, out),
        Expr::Binary(op, a, b) => two(a, bin_name(*op), b, out),
        Expr::LikeRegex(a, pattern, flags, _) => {
            operand(a, out);
            out.push_str(" like_regex ");
            out.push_str(&quote(pattern));
            let set = [(flags.icase, 'i'), (flags.dotall, 's'), (flags.lines, 'm'), (flags.spaces, 'x'), (flags.quoted, 'q')];
            let letters: String = set.iter().filter(|f| f.0).map(|f| f.1).collect();
            if !letters.is_empty() {
                out.push_str(&format!(" flag \"{letters}\""));
            }
        }
        Expr::Not(a) => {
            out.push_str("!(");
            print(a, out, false);
            out.push(')');
        }
        Expr::IsUnknown(a) => {
            out.push('(');
            print(a, out, false);
            out.push_str(") is unknown");
        }
        Expr::Exists(a) => {
            out.push_str("exists (");
            print(a, out, false);
            out.push(')');
        }
    }
    if brackets {
        out.push(')');
    }
}

fn print_literal(l: &Lit, out: &mut String) {
    match l {
        Lit::Num(n) => out.push_str(&n.to_string()),
        Lit::Str(s) => out.push_str(&quote(s)),
        Lit::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Lit::Null => out.push_str("null"),
    }
}

fn print_step(s: &Step, out: &mut String) {
    let level = |n: u32| if n == LEAVES { "last".to_string() } else { n.to_string() };
    match s {
        Step::Member(key) => {
            out.push('.');
            out.push_str(&quote(key));
        }
        Step::AnyMember => out.push_str(".*"),
        Step::AnyIndex => out.push_str("[*]"),
        Step::Index(list) => {
            out.push('[');
            for (i, (from, to)) in list.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                print(from, out, false);
                if let Some(to) = to {
                    out.push_str(" to ");
                    print(to, out, false);
                }
            }
            out.push(']');
        }
        Step::Recursive(0, LEAVES) => out.push_str(".**"),
        Step::Recursive(first, last) if first == last => out.push_str(&format!(".**{{{}}}", level(*first))),
        Step::Recursive(first, last) => out.push_str(&format!(".**{{{} to {}}}", level(*first), level(*last))),
        Step::Filter(e) => {
            out.push_str("?(");
            print(e, out, false);
            out.push(')');
        }
        Step::Method(m, args) => {
            out.push('.');
            out.push_str(m.name());
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                print_literal(a, out);
            }
            out.push(')');
        }
    }
}

pub fn to_string(path: &Path) -> String {
    let mut out = String::from(if path.strict { "strict " } else { "" });
    print(&path.expr, &mut out, true);
    out
}

// ---------------------------------------------------------------- funkcje `jsonb_path_*`

/// `@@` / `jsonb_path_match`: pojedynczy boolean → wynik; pojedynczy `null` → NULL; w przeciwnym
/// razie błąd `22038` (albo NULL przy `silent`). `None` = NULL.
pub fn path_match(path: &Path, root: Jsonb, vars: Option<&Jsonb>, silent: bool, tz: bool) -> Result<Option<bool>> {
    match eval(path, root, vars, silent, tz)?.as_slice() {
        [Item::Boolean(b)] => return Ok(Some(*b)),
        [Item::Jsonb(j)] => match j.root().kind() {
            Kind::Bool(b) => return Ok(Some(b)),
            Kind::Null => return Ok(None),
            _ => {}
        },
        _ => {}
    }
    if silent { Ok(None) } else { Err(sql_err("22038", "single boolean result is expected")) }
}

pub fn path_first(path: &Path, root: Jsonb, vars: Option<&Jsonb>, silent: bool, tz: bool) -> Result<Option<Jsonb>> {
    Ok(eval(path, root, vars, silent, tz)?.into_iter().next().map(item_jsonb))
}

pub fn path_array(path: &Path, root: Jsonb, vars: Option<&Jsonb>, silent: bool, tz: bool) -> Result<Jsonb> {
    let items: Vec<Tree> = eval(path, root, vars, silent, tz)?.into_iter().map(|v| item_jsonb(v).root().to_tree()).collect();
    Ok(Tree::Array(items).encode())
}

/// `vars` musi być obiektem.
pub fn check_vars(vars: Option<&Jsonb>) -> Result<()> {
    if vars.is_some_and(|j| !matches!(j.root().kind(), Kind::Object(_))) {
        let e = sql_err("22023", "\"vars\" argument is not an object");
        return Err(e.with_detail("Jsonpath parameters should be encoded as key-value pairs of \"vars\" object."));
    }
    Ok(())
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
        for bad in ["$.", "$.a[", "$.a ? (@ >)", "strict", "$.a ? (@ > 1", "", "@ is unknown", "!@", "@", "last", "1 < 2 < 3", "$.**{-1}"] {
            assert!(parse(bad).is_err(), "{bad} powinno być błędem składni");
        }
        // klucze będące słowami kluczowymi są dozwolone (jak w PG)
        for ok in ["$.true", "$.last", "$.strict", "$1", "$.\"x\""] {
            assert!(parse(ok).is_ok(), "{ok} powinno być poprawne");
        }
    }

    /// Losowe ścieżki: postać kanoniczna czyta się z powrotem jako ta sama ścieżka i daje ten sam wynik.
    #[test]
    fn random_paths_round_trip() {
        struct Gen(u64);
        impl Gen {
            fn below(&mut self, n: u64) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0 % n
            }
            fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
                list[self.below(list.len() as u64) as usize]
            }
            fn value(&mut self, depth: u32, filter: bool, index: bool) -> String {
                let mut s = match self.below(if depth == 0 { 4 } else { 8 }) {
                    0 if filter => "@".to_string(),
                    1 if index => "last".to_string(),
                    0..=2 => "$".to_string(),
                    3 => self.pick(&["1", "(2.5)", "0x1F", "\"a\\n\"", "true", "null", "$v", ".5"]).to_string(),
                    4 => format!("{}{}", self.pick(&["-", "+", "- -"]), self.value(depth - 1, filter, index)),
                    5 => {
                        let (a, b) = (self.value(depth - 1, filter, index), self.value(depth - 1, filter, index));
                        format!("{a} {} {b}", self.pick(&["+", "-", "*", "/", "%"]))
                    }
                    6 => format!("({})", self.value(depth - 1, filter, index)),
                    _ => format!("({}).type()", self.condition(depth - 1, filter, index)),
                };
                for _ in 0..self.below(3) {
                    s += &match self.below(if depth == 0 { 4 } else { 6 }) {
                        0 | 1 => self.pick(&[" .a", " .\"b c\"", " .*", " [*]", " .**", " .**{1 to last}", " .**{last}", " .żółć"]).to_string(),
                        2 | 3 => {
                            let m = [".size()", ".abs()", ".decimal(5,-2)", ".bigint()", ".upper()", ".replace(\"a\",\"b\")", ".keyvalue()", ".string()"];
                            format!(" {}", self.pick(&m))
                        }
                        4 => format!(" ? ({})", self.condition(depth - 1, true, index)),
                        _ => {
                            let (a, b) = (self.value(depth - 1, filter, true), self.value(depth - 1, filter, true));
                            format!("[{a}{}{b}]", self.pick(&[",", " to "]))
                        }
                    };
                }
                s
            }
            fn condition(&mut self, depth: u32, filter: bool, index: bool) -> String {
                let depth = depth.max(1) - 1;
                match self.below(if depth == 0 { 3 } else { 7 }) {
                    0 => format!("{} starts with \"a\"", self.value(depth, filter, index)),
                    1 => format!("{} like_regex \"^a\" flag \"{}\"", self.value(depth, filter, index), self.pick(&["", "i", "qm", "s"])),
                    2 => {
                        let (a, b) = (self.value(depth, filter, index), self.value(depth, filter, index));
                        format!("{a} {} {b}", self.pick(&["==", "!=", "<", ">="]))
                    }
                    3 => format!("!({})", self.condition(depth, filter, index)),
                    4 => format!("({}) is unknown", self.condition(depth, filter, index)),
                    5 => format!("exists ({})", self.value(depth, filter, index)),
                    _ => {
                        let (a, b) = (self.condition(depth, filter, index), self.condition(depth, filter, index));
                        format!("({a}) {} {b}", self.pick(&["&&", "||"]))
                    }
                }
            }
        }
        let doc = Jsonb::parse(r#"{"a": [1, "a", {"a": null, "b c": [2.5, -3]}], "b c": {"a": true}, "żółć": [[4]]}"#).unwrap();
        let vars = Jsonb::parse(r#"{"v": [1, "x"]}"#).unwrap();
        let mut random = Gen(0x9E37_79B9_7F4A_7C15);
        let (mut parsed, mut found) = (0, 0);
        for _ in 0..20_000 {
            let mode = random.pick(&["", "strict ", "lax "]);
            // liczba bez nawiasów nie może mieć kroków po kropce, więc część tekstów jest błędna
            let text = if random.below(3) == 0 { random.condition(3, false, false) } else { random.value(3, false, false) };
            let Ok(path) = parse(&format!("{mode}{text}")) else { continue };
            parsed += 1;
            let canonical = to_string(&path);
            let again = parse(&canonical).unwrap_or_else(|e| panic!("{text} → {canonical}: {e}"));
            assert_eq!(to_string(&again), canonical, "{text}");
            let run = |p: &Path, silent| match path_array(p, doc.clone(), Some(&vars), silent, false) {
                Ok(j) => j.to_string(),
                Err(e) => e.sqlstate().to_string(),
            };
            assert_eq!(run(&path, false), run(&again, false), "{text} → {canonical}");
            let result = run(&path, true);
            found += usize::from(result.len() > 2);
            // w strict istnienie to niepusty wynik bez błędu; w lax może skończyć wcześniej, ale nie może przeczyć wynikowi
            let exists = path_exists(&path, doc.clone(), Some(&vars), true, false).ok().flatten();
            if result.starts_with('[') && exists == Some(false) {
                assert_eq!(result, "[]", "{text}");
            }
        }
        assert!(parsed > 10_000 && found > 4_000, "{parsed} {found}");
    }
}
