//! Dokumenty XML (0.13.0, 25e): własny parser (XML 1.0 z przestrzeniami nazw), drzewo dla XPath i zapis z powrotem na tekst.
//!
//! Wartość typu `xml` to tekst sprawdzony przy zapisie; drzewo powstaje dopiero, gdy ktoś pyta o środek. Z DTD czytana jest tylko składnia:
//! własnych encji nie rozwijamy, więc krótki dokument nie może urosnąć w pamięci do gigabajtów.

use crate::error::{Error, Result, sql_err};
use crate::interrupt;

/// Najwięcej zagnieżdżonych elementów, tyle co domyślnie w libxml2.
const MAX_DEPTH: usize = 256;

pub const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// Validated XML document or content fragment (`xml`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Xml(std::sync::Arc<str>);

impl Xml {
    /// Validates text as XML `CONTENT` (fragment with any number of elements and text nodes).
    pub fn parse(s: &str) -> Result<Xml> {
        Doc::parse(s, Mode::Content)?;
        Ok(Xml(s.into()))
    }

    /// Tekst, o którym wiadomo, że jest poprawny.
    pub(crate) fn trusted(s: String) -> Xml {
        Xml(s.into())
    }

    /// Returns the original XML text exactly as stored, including any XML declaration.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for Xml {
    type Err = Error;
    fn from_str(s: &str) -> Result<Xml> {
        Xml::parse(s)
    }
}

/// Client display formatting: keeps the declaration only when meaningful and omits the encoding (always UTF-8).
impl std::fmt::Display for Xml {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Ok((decl, rest)) = Decl::split(&self.0) else { return f.write_str(&self.0) };
        if decl.is_plain() {
            return f.write_str(rest.strip_prefix('\n').unwrap_or(rest));
        }
        write!(f, "{decl}{rest}")
    }
}

/// `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>`
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Decl {
    pub version: Option<String>,
    pub standalone: Option<bool>,
}

impl Decl {
    /// Deklaracja i reszta tekstu.
    pub fn split(s: &str) -> std::result::Result<(Decl, &str), String> {
        let mut out = Decl::default();
        let Some(rest) = s.strip_prefix("<?xml").filter(|r| r.starts_with(is_space)) else { return Ok((out, s)) };
        let end = rest.find("?>").ok_or("Unterminated XML declaration.")?;
        let (mut body, tail) = (&rest[..end], &rest[end + 2..]);
        let mut stage = 0;
        loop {
            let trimmed = body.trim_start_matches(is_space);
            if trimmed.is_empty() {
                break;
            }
            if trimmed.len() == body.len() {
                return Err("Malformed XML declaration.".into());
            }
            let (name, value) = trimmed.split_once('=').ok_or("Malformed XML declaration.")?;
            let value = value.trim_start_matches(is_space);
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\'')).ok_or("Malformed XML declaration.")?;
            let (value, after) = value[1..].split_once(quote).ok_or("Malformed XML declaration.")?;
            let place = match name.trim_end_matches(is_space) {
                "version" if value.starts_with("1.") && value[2..].bytes().all(|b| b.is_ascii_digit()) && value.len() > 2 => {
                    out.version = Some(value.into());
                    1
                }
                "encoding" if value.starts_with(|c: char| c.is_ascii_alphabetic()) => 2,
                "standalone" if matches!(value, "yes" | "no") => {
                    out.standalone = Some(value == "yes");
                    3
                }
                _ => return Err("Malformed XML declaration.".into()),
            };
            if place <= stage {
                return Err("Malformed XML declaration.".into());
            }
            stage = place;
            body = after;
        }
        if out.version.is_none() {
            return Err("Malformed XML declaration: missing version.".into());
        }
        Ok((out, tail))
    }

    /// Czy deklaracja nic nie mówi i można ją pominąć?
    pub fn is_plain(&self) -> bool {
        self.version.as_deref().is_none_or(|v| v == "1.0") && self.standalone.is_none()
    }
}

impl std::fmt::Display for Decl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_plain() {
            return Ok(());
        }
        write!(f, "<?xml version=\"{}\"", self.version.as_deref().unwrap_or("1.0"))?;
        if let Some(yes) = self.standalone {
            write!(f, " standalone=\"{}\"", if yes { "yes" } else { "no" })?;
        }
        f.write_str("?>")
    }
}

// ---------------------------------------------------------------- znaki

pub fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

pub fn is_name_start(c: char) -> bool {
    matches!(c, ':' | 'A'..='Z' | '_' | 'a'..='z' | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}'
        | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

pub fn is_name_char(c: char) -> bool {
    is_name_start(c) || matches!(c, '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

fn is_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

/// Tekst wstawiany do XML-a, jak `escape_xml`.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out += "&amp;",
            '<' => out += "&lt;",
            '>' => out += "&gt;",
            '\r' => out += "&#x0d;",
            c => out.push(c),
        }
    }
    out
}

/// Wartość atrybutu między cudzysłowami.
pub fn escape_attribute(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => *out += "&amp;",
            '<' => *out += "&lt;",
            '>' => *out += "&gt;",
            '"' => *out += "&quot;",
            '\n' => *out += "&#10;",
            '\t' => *out += "&#9;",
            '\r' => *out += "&#13;",
            c => out.push(c),
        }
    }
}

// ---------------------------------------------------------------- drzewo

#[derive(Debug, Clone, PartialEq)]
pub struct Name {
    pub prefix: String,
    pub local: String,
    /// Adres przestrzeni nazw; pusty = żadna.
    pub uri: String,
}

impl Name {
    pub fn full(&self) -> String {
        if self.prefix.is_empty() { self.local.clone() } else { format!("{}:{}", self.prefix, self.local) }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    pub name: Name,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Root,
    /// `spaces` = deklaracje `xmlns` tego elementu (przedrostek, adres).
    Element { name: Name, attributes: Vec<Attribute>, spaces: Vec<(String, String)> },
    Text(String),
    CData(String),
    Comment(String),
    Pi { target: String, data: String },
    Doctype(String),
}

#[derive(Debug, Clone)]
pub struct Node {
    pub kind: Kind,
    pub parent: usize,
    pub children: Vec<usize>,
}

/// Węzły w kolejności dokumentu; pierwszy to korzeń, który nie jest elementem.
#[derive(Debug, Clone)]
pub struct Doc {
    pub nodes: Vec<Node>,
    /// Pierwszy błąd przestrzeni nazw (np. niezadeklarowany przedrostek). Jak w PostgreSQL taki dokument wolno zapisać, ale XPath go nie czyta.
    pub misnamed: Option<String>,
}

/// Czego oczekujemy: całego dokumentu z jednym elementem czy dowolnego fragmentu.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    Document,
    Content,
}

struct Parser<'s> {
    s: &'s str,
    at: usize,
    doc: Doc,
    /// Otwarte elementy.
    open: Vec<usize>,
    /// Widoczne przestrzenie nazw: przedrostek, adres, głębokość elementu z deklaracją.
    spaces: Vec<(String, String, usize)>,
    /// Czy DTD deklaruje własne encje?
    entities: bool,
}

/// Błąd składni; twarde błędy (przerwanie, brak obsługi) idą obok.
enum Bad {
    Syntax(String),
    Hard(Error),
}

type Parsed<T> = std::result::Result<T, Bad>;

fn bad<T>(why: impl Into<String>) -> Parsed<T> {
    Err(Bad::Syntax(why.into()))
}

impl Doc {
    /// Drzewo dokumentu. Fragment zaczynający się od DTD jest dokumentem, jak w PostgreSQL.
    pub fn parse(s: &str, mode: Mode) -> Result<Doc> {
        let error = |why: String| match mode {
            Mode::Document => sql_err("2200M", "invalid XML document").with_detail(why),
            Mode::Content => sql_err("2200N", "invalid XML content").with_detail(why),
        };
        let (_, body) = Decl::split(s).map_err(error)?;
        let whole = mode == Mode::Document || starts_with_doctype(body);
        let mut p = Parser {
            s,
            at: s.len() - body.len(),
            doc: Doc { nodes: vec![Node { kind: Kind::Root, parent: 0, children: Vec::new() }], misnamed: None },
            open: vec![0],
            spaces: vec![("xml".into(), XML_NS.into(), 0)],
            entities: false,
        };
        match p.run(whole) {
            Ok(()) => Ok(p.doc),
            Err(Bad::Hard(e)) => Err(e),
            Err(Bad::Syntax(why)) => {
                let line = s[..p.at.min(s.len())].matches('\n').count() + 1;
                Err(error(format!("line {line}: {why}")))
            }
        }
    }

    pub fn string_value(&self, n: usize) -> String {
        match &self.nodes[n].kind {
            Kind::Text(s) | Kind::CData(s) | Kind::Comment(s) => s.clone(),
            Kind::Pi { data, .. } => data.clone(),
            Kind::Doctype(_) => String::new(),
            Kind::Root | Kind::Element { .. } => {
                let mut out = String::new();
                let mut stack = vec![n];
                while let Some(n) = stack.pop() {
                    match &self.nodes[n].kind {
                        Kind::Text(s) | Kind::CData(s) => out += s,
                        Kind::Root | Kind::Element { .. } => stack.extend(self.nodes[n].children.iter().rev()),
                        _ => {}
                    }
                }
                out
            }
        }
    }

    /// Adres przestrzeni nazw widocznej w węźle pod tym przedrostkiem.
    pub fn space(&self, mut n: usize, prefix: &str) -> Option<&str> {
        loop {
            if let Kind::Element { spaces, .. } = &self.nodes[n].kind
                && let Some((_, uri)) = spaces.iter().find(|s| s.0 == prefix)
            {
                return Some(uri);
            }
            if n == 0 {
                return (prefix == "xml").then_some(XML_NS);
            }
            n = self.nodes[n].parent;
        }
    }

    /// Węzeł jako samodzielny tekst: dochodzą deklaracje przestrzeni nazw odziedziczone po przodkach.
    pub fn text_of(&self, n: usize) -> String {
        let mut missing = Vec::new();
        if n != 0 {
            self.missing_spaces(n, &mut Vec::new(), &mut missing);
        }
        let mut out = String::new();
        self.write(n, &missing, None, &mut out);
        out
    }

    fn missing_spaces(&self, n: usize, seen: &mut Vec<(String, String)>, missing: &mut Vec<(String, String)>) {
        let Kind::Element { name, attributes, spaces } = &self.nodes[n].kind else { return };
        let before = seen.len();
        seen.extend(spaces.iter().cloned());
        for name in std::iter::once(name).chain(attributes.iter().map(|a| &a.name)) {
            let known = |list: &[(String, String)]| list.iter().rev().find(|s| s.0 == name.prefix).is_some_and(|s| s.1 == name.uri);
            if !name.uri.is_empty() && name.prefix != "xml" && !known(seen) && !known(missing) {
                missing.push((name.prefix.clone(), name.uri.clone()));
            }
        }
        for c in &self.nodes[n].children {
            self.missing_spaces(*c, seen, missing);
        }
        seen.truncate(before);
    }

    /// Dokument z wcięciami po dwie spacje. Element, który ma w środku tekst, zostaje bez zmian.
    pub fn indented(&self) -> String {
        let mut out = String::new();
        for (i, c) in self.nodes[0].children.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            self.write(*c, &[], Some(0), &mut out);
        }
        out
    }

    pub fn has_text(&self, n: usize) -> bool {
        self.nodes[n].children.iter().any(|c| matches!(self.nodes[*c].kind, Kind::Text(_) | Kind::CData(_)))
    }

    /// Usuwa teksty z samych odstępów tam, gdzie obok nie ma innego tekstu, jak `XML_PARSE_NOBLANKS`.
    pub fn drop_blanks(&mut self) {
        for n in 0..self.nodes.len() {
            let blank = |c: &usize| matches!(&self.nodes[*c].kind, Kind::Text(s) if s.chars().all(is_space));
            let children = &self.nodes[n].children;
            let elements = children.iter().any(|c| !matches!(self.nodes[*c].kind, Kind::Text(_) | Kind::CData(_)));
            let mixed = children.iter().any(|c| matches!(self.nodes[*c].kind, Kind::Text(_) | Kind::CData(_)) && !blank(c));
            if elements && !mixed {
                let kept = children.iter().copied().filter(|c| !blank(c)).collect();
                self.nodes[n].children = kept;
            }
        }
    }

    fn write(&self, n: usize, extra: &[(String, String)], indent: Option<usize>, out: &mut String) {
        let node = &self.nodes[n];
        match &node.kind {
            Kind::Root => node.children.iter().for_each(|c| self.write(*c, &[], indent, out)),
            Kind::Text(s) => s.chars().for_each(|c| match c {
                '&' => *out += "&amp;",
                '<' => *out += "&lt;",
                '>' => *out += "&gt;",
                '\r' => *out += "&#13;",
                c => out.push(c),
            }),
            Kind::CData(s) => *out += &format!("<![CDATA[{s}]]>"),
            Kind::Comment(s) => *out += &format!("<!--{s}-->"),
            Kind::Pi { target, data } if data.is_empty() => *out += &format!("<?{target}?>"),
            Kind::Pi { target, data } => *out += &format!("<?{target} {data}?>"),
            Kind::Doctype(s) => *out += s,
            Kind::Element { name, attributes, spaces } => {
                let full = name.full();
                *out += &format!("<{full}");
                for (prefix, uri) in spaces.iter().chain(extra) {
                    *out += if prefix.is_empty() { " xmlns" } else { " xmlns:" };
                    *out += prefix;
                    *out += "=\"";
                    escape_attribute(uri, out);
                    out.push('"');
                }
                for a in attributes {
                    *out += &format!(" {}=\"", a.name.full());
                    escape_attribute(&a.value, out);
                    out.push('"');
                }
                if node.children.is_empty() {
                    *out += "/>";
                    return;
                }
                out.push('>');
                let inner = indent.filter(|_| !self.has_text(n)).map(|d| d + 1);
                let line = |depth: usize, out: &mut String| {
                    out.push('\n');
                    (0..depth).for_each(|_| *out += "  ");
                };
                for c in &node.children {
                    if let Some(d) = inner {
                        line(d, out);
                    }
                    self.write(*c, &[], inner, out);
                }
                if let Some(d) = inner {
                    line(d - 1, out);
                }
                *out += &format!("</{full}>");
            }
        }
    }
}

/// Czy przed pierwszym elementem stoi `<!DOCTYPE`? Wcześniej mogą być tylko odstępy, komentarze i instrukcje.
fn starts_with_doctype(mut s: &str) -> bool {
    loop {
        s = s.trim_start_matches(is_space);
        let end = match () {
            _ if s.starts_with("<!DOCTYPE") => return true,
            _ if s.starts_with("<!--") => s[4..].find("-->").map(|n| n + 7),
            _ if s.starts_with("<?") => s.find("?>").map(|n| n + 2),
            _ => None,
        };
        let Some(end) = end else { return false };
        s = &s[end..];
    }
}

// ---------------------------------------------------------------- parser

impl<'s> Parser<'s> {
    fn rest(&self) -> &'s str {
        &self.s[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn eat(&mut self, what: &str) -> bool {
        let found = self.rest().starts_with(what);
        if found {
            self.at += what.len();
        }
        found
    }

    fn spaces(&mut self) -> bool {
        let before = self.at;
        self.at += self.rest().len() - self.rest().trim_start_matches(is_space).len();
        self.at > before
    }

    /// Tekst do `end`, które też jest zjadane.
    fn until(&mut self, end: &str, what: &str) -> Parsed<&'s str> {
        let rest = self.rest();
        let Some(n) = rest.find(end) else { return bad(format!("{what} not terminated")) };
        if let Some(c) = rest[..n].chars().find(|c| !is_char(*c)) {
            return bad(format!("invalid character U+{:04X}", c as u32));
        }
        self.at += n + end.len();
        Ok(&rest[..n])
    }

    fn name(&mut self) -> Parsed<&'s str> {
        let rest = self.rest();
        if !rest.starts_with(is_name_start) {
            return bad("name expected");
        }
        let end = rest.find(|c| !is_name_char(c)).unwrap_or(rest.len());
        self.at += end;
        Ok(&rest[..end])
    }

    fn add(&mut self, kind: Kind) -> usize {
        let parent = self.open.last().copied().unwrap_or(0);
        let n = self.doc.nodes.len();
        self.doc.nodes.push(Node { kind, parent, children: Vec::new() });
        self.doc.nodes[parent].children.push(n);
        n
    }

    fn run(&mut self, whole: bool) -> Parsed<()> {
        let mut doctype = false;
        let mut elements = 0;
        let mut steps = 0u32;
        while !self.rest().is_empty() {
            steps += 1;
            if steps.is_multiple_of(1024) {
                interrupt::check().map_err(Bad::Hard)?;
            }
            let top = self.open.len() == 1;
            if self.eat("<!--") {
                let text = self.until("--", "comment")?;
                if !self.eat(">") {
                    return bad("double hyphen within comment");
                }
                let text = lines(text);
                self.add(Kind::Comment(text));
            } else if self.eat("<![CDATA[") {
                if top && whole {
                    return bad("start tag expected, '<' not found");
                }
                let text = lines(self.until("]]>", "CDATA section")?);
                self.add(Kind::CData(text));
            } else if self.rest().starts_with("<!DOCTYPE") {
                if !whole || !top || doctype || elements > 0 {
                    return bad("misplaced DOCTYPE declaration");
                }
                doctype = true;
                let text = self.doctype()?.to_string();
                self.add(Kind::Doctype(text));
            } else if self.eat("<?") {
                let target = self.name()?;
                if target.eq_ignore_ascii_case("xml") {
                    return bad("XML declaration allowed only at the start of the document");
                }
                let spaced = self.spaces();
                let data = self.until("?>", "processing instruction")?;
                if !spaced && !data.is_empty() {
                    return bad("space expected after processing instruction target");
                }
                let (target, data) = (target.to_string(), lines(data));
                self.add(Kind::Pi { target, data });
            } else if self.eat("</") {
                let name = self.name()?;
                self.spaces();
                if !self.eat(">") {
                    return bad("expected '>'");
                }
                let n = if top { None } else { self.open.pop() };
                match n.map(|n| &self.doc.nodes[n].kind) {
                    Some(Kind::Element { name: open, .. }) if open.full() == name => {}
                    Some(Kind::Element { name: open, .. }) => return bad(format!("opening and ending tag mismatch: {} and {name}", open.full())),
                    _ => return bad(format!("unexpected end tag {name}")),
                }
                let depth = self.open.len();
                self.spaces.retain(|s| s.2 < depth);
            } else if self.eat("<") {
                elements += usize::from(top);
                if whole && elements > 1 {
                    return bad("extra content at the end of the document");
                }
                self.element()?;
            } else {
                self.text(top && whole)?;
            }
        }
        if let [_, .., n] = self.open.as_slice() {
            let Kind::Element { name, .. } = &self.doc.nodes[*n].kind else { return bad("premature end of data") };
            return bad(format!("premature end of data in tag {}", name.full()));
        }
        if whole && elements == 0 {
            return bad("start tag expected, '<' not found");
        }
        Ok(())
    }

    fn text(&mut self, only_spaces: bool) -> Parsed<()> {
        let mut out = String::new();
        while let Some(c) = self.peek().filter(|c| *c != '<') {
            if only_spaces && !is_space(c) {
                return bad("text outside of the root element");
            }
            if c == '&' {
                out.push(self.reference()?);
                continue;
            }
            if self.rest().starts_with("]]>") {
                return bad("sequence ']]>' not allowed in content");
            }
            if !is_char(c) {
                return bad(format!("invalid character U+{:04X}", c as u32));
            }
            self.at += c.len_utf8();
            if c != '\r' {
                out.push(c);
            } else if self.peek() != Some('\n') {
                out.push('\n');
            }
        }
        if !only_spaces {
            self.add(Kind::Text(out));
        }
        Ok(())
    }

    /// `&lt;`, `&#65;`, `&#x41;`
    fn reference(&mut self) -> Parsed<char> {
        self.at += 1;
        let found = if self.eat("#") {
            let (radix, digits) = if self.eat("x") { (16, self.until(";", "character reference")?) } else { (10, self.until(";", "character reference")?) };
            let plain = digits.bytes().all(|b| (b as char).is_digit(radix));
            u32::from_str_radix(digits, radix).ok().filter(|_| plain).and_then(char::from_u32).filter(|c| is_char(*c))
        } else {
            let name = self.name()?;
            if !self.eat(";") {
                return bad("entity reference must end with ';'");
            }
            match name {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if self.entities => {
                    return Err(Bad::Hard(sql_err("0A000", format!("XML entity \"{name}\" declared in a DTD is not supported"))));
                }
                _ => return bad(format!("entity '{name}' not defined")),
            }
        };
        found.map_or_else(|| bad("invalid character reference"), Ok)
    }

    /// Pomija `<!DOCTYPE ...>`, pilnując nawiasów, cudzysłowów i komentarzy.
    fn doctype(&mut self) -> Parsed<&'s str> {
        let start = self.at;
        self.at += "<!DOCTYPE".len();
        if !self.spaces() {
            return bad("space expected after DOCTYPE");
        }
        self.name()?;
        let mut inside = false;
        loop {
            if self.eat("<!--") {
                self.until("-->", "comment")?;
                continue;
            }
            self.entities |= self.rest().starts_with("<!ENTITY");
            let Some(c) = self.peek() else { return bad("DOCTYPE improperly terminated") };
            self.at += c.len_utf8();
            match c {
                '"' => {
                    self.until("\"", "literal")?;
                }
                '\'' => {
                    self.until("'", "literal")?;
                }
                '[' if !inside => inside = true,
                ']' if inside => inside = false,
                '<' if !inside => return bad("DOCTYPE improperly terminated"),
                '>' if !inside => return Ok(&self.s[start..self.at]),
                _ => {}
            }
        }
    }

    fn attribute_value(&mut self) -> Parsed<String> {
        let Some(quote) = self.peek().filter(|c| matches!(c, '"' | '\'')) else { return bad("attribute value: \" or ' expected") };
        self.at += 1;
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return bad("attribute value not terminated"),
                Some('<') => return bad("unescaped '<' not allowed in attribute values"),
                Some('&') => out.push(self.reference()?),
                Some(c) => {
                    self.at += c.len_utf8();
                    match c {
                        c if c == quote => return Ok(out),
                        '\r' if self.peek() == Some('\n') => {}
                        c if is_space(c) => out.push(' '),
                        c if !is_char(c) => return bad(format!("invalid character U+{:04X}", c as u32)),
                        c => out.push(c),
                    }
                }
            }
        }
    }

    fn misnamed(&mut self, why: String) {
        self.doc.misnamed.get_or_insert(why);
    }

    fn resolve(&mut self, full: &str, attribute: bool) -> Parsed<Name> {
        let (prefix, local) = full.split_once(':').unwrap_or(("", full));
        if full.contains(':') && (prefix.is_empty() || !local.starts_with(is_name_start) || local.contains(':')) {
            self.misnamed(format!("failed to parse QName '{full}'"));
            return Ok(Name { prefix: String::new(), local: full.into(), uri: String::new() });
        }
        let found = self.spaces.iter().rev().find(|s| s.0 == prefix).map(|s| s.1.clone());
        let uri = match found {
            _ if attribute && prefix.is_empty() => String::new(),
            Some(uri) => uri,
            None if prefix.is_empty() => String::new(),
            None => {
                self.misnamed(format!("namespace prefix {prefix} on {local} is not defined"));
                String::new()
            }
        };
        Ok(Name { prefix: prefix.into(), local: local.into(), uri })
    }

    /// Element od nazwy; `<` już zjedzone.
    fn element(&mut self) -> Parsed<()> {
        if self.open.len() > MAX_DEPTH {
            return bad(format!("excessive depth in document: {MAX_DEPTH}"));
        }
        let full = self.name()?;
        let mut raw: Vec<(&str, String)> = Vec::new();
        let mut spaces: Vec<(String, String)> = Vec::new();
        let mut names = std::collections::HashSet::new();
        let empty = loop {
            let spaced = self.spaces();
            if self.eat("/>") {
                break true;
            }
            if self.eat(">") {
                break false;
            }
            if !spaced {
                return bad(format!("couldn't find end of start tag {full}"));
            }
            let name = self.name()?;
            self.spaces();
            if !self.eat("=") {
                return bad(format!("specification mandates value for attribute {name}"));
            }
            self.spaces();
            let value = self.attribute_value()?;
            if !names.insert(name) {
                return bad(format!("attribute {name} redefined"));
            }
            if name == "xmlns" {
                spaces.push((String::new(), value));
            } else if let Some(prefix) = name.strip_prefix("xmlns:") {
                if value.is_empty() || prefix == "xmlns" || (prefix == "xml") != (value == XML_NS) {
                    self.misnamed(format!("invalid namespace declaration xmlns:{prefix}"));
                }
                spaces.push((prefix.into(), value));
            } else {
                raw.push((name, value));
            }
        };
        let depth = self.open.len();
        self.spaces.extend(spaces.iter().map(|(p, u)| (p.clone(), u.clone(), depth)));
        let name = self.resolve(full, false)?;
        let mut attributes: Vec<Attribute> = Vec::with_capacity(raw.len());
        let mut seen = std::collections::HashSet::new();
        for (n, value) in raw {
            let name = self.resolve(n, true)?;
            if !name.uri.is_empty() && !seen.insert((name.uri.clone(), name.local.clone())) {
                self.misnamed(format!("namespaced attribute {} in '{}' redefined", name.local, name.uri));
            }
            attributes.push(Attribute { name, value });
        }
        let n = self.add(Kind::Element { name, attributes, spaces });
        if empty {
            self.spaces.retain(|s| s.2 < depth);
        } else {
            self.open.push(n);
        }
        Ok(())
    }
}

/// Końce linii zamienione na `\n`.
fn lines(s: &str) -> String {
    if s.contains('\r') { s.replace("\r\n", "\n").replace('\r', "\n") } else { s.into() }
}
