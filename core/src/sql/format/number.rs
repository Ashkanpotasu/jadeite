//! `to_char` liczb według wzorca: podział wzorca, jego reguły (`Spec`) i zapis cyfra po cyfrze (`Writer`).
//! Wzorzec i liczba idą równolegle: `out_pre_spaces` pozycji wzorca przed pierwszą cyfrą to spacje albo zera, potem kolejne znaki liczby.

use super::{moment::ordinal, roman};
use crate::error::{Error, Result, sql_err};
use crate::sql::numeric::Numeric;
use crate::sql::types::Value;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Key {
    Comma, Dot, Zero, Nine, Blank, D, Eeee, Fm, G, Currency, Mi, Pl, Pr, Rn, RnLower, Sg, Skip, S, Th, ThLower, V,
}

/// Tylko całe wielkie albo całe małe litery (`Fm` to zwykły tekst). Dłuższe słowa przed krótszymi.
const KEYS: &[(&str, Key)] = &[
    (",", Key::Comma), (".", Key::Dot), ("0", Key::Zero), ("9", Key::Nine), ("EEEE", Key::Eeee), ("FM", Key::Fm), ("MI", Key::Mi),
    ("PL", Key::Pl), ("PR", Key::Pr), ("RN", Key::Rn), ("SG", Key::Sg), ("SP", Key::Skip), ("TH", Key::Th), ("B", Key::Blank),
    ("C", Key::Skip),     ("D", Key::D), ("G", Key::G), ("L", Key::Currency), ("S", Key::S), ("V", Key::V),
];

enum Node {
    Key(Key),
    Lit(char),
}

fn tokenize(pattern: &str) -> Vec<Node> {
    let mut out = Vec::new();
    let mut rest = pattern;
    while let Some(c) = rest.chars().next() {
        if let Some((word, key)) = KEYS.iter().find(|(w, _)| rest.starts_with(w)) {
            out.push(Node::Key(*key));
            rest = &rest[word.len()..];
            continue;
        }
        if let Some((word, key)) = KEYS.iter().find(|(w, _)| rest.starts_with(&w.to_ascii_lowercase())) {
            out.push(Node::Key(match key {
                Key::Rn => Key::RnLower,
                Key::Th => Key::ThLower,
                k => *k,
            }));
            rest = &rest[word.len()..];
            continue;
        }
        rest = &rest[c.len_utf8()..];
        if c == '"' {
            let mut chars = rest.chars();
            while let Some(c) = chars.next().filter(|c| *c != '"') {
                // w cudzysłowie `\` chroni następny znak
                out.push(Node::Lit(if c == '\\' { chars.next().unwrap_or(c) } else { c }));
            }
            rest = chars.as_str();
        } else if c == '\\' && rest.starts_with('"') {
            out.push(Node::Lit('"'));
            rest = &rest[1..];
        } else {
            out.push(Node::Lit(c));
        }
    }
    out
}

fn bad(message: &str) -> Error {
    sql_err("42601", message)
}

#[derive(Clone, Copy, PartialEq, Default)]
enum LeadSign { #[default] None, Before, After }

/// Co wynika z całego wzorca, zanim zacznie się zapis.
#[derive(Default)]
struct Spec {
    /// Pozycje cyfr przed kropką, po kropce i za `V`.
    pre: usize,
    post: usize,
    multi: usize,
    /// Pierwsze `0` przed kropką (numer pozycji od 1; 0 = brak) i ostatnie `0` w całym wzorcu.
    zero_start: usize,
    zero_end: usize,
    /// Ile cyfr stało przed `S`.
    pre_sign: usize,
    sign: LeadSign,
    zero: bool,
    decimal: bool,
    fill: bool,
    minus: bool,
    plus: bool,
    bracket: bool,
    roman: bool,
    /// `B` przed pierwszą cyfrą wzorca.
    blank: bool,
    shift: bool,
    science: bool,
}

impl Spec {
    fn new(nodes: &[Node]) -> Result<Spec> {
        let mut s = Spec::default();
        for node in nodes {
            let Node::Key(key) = node else { continue };
            if s.science && *key != Key::Eeee {
                return Err(bad("\"EEEE\" must be the last pattern used"));
            }
            s.add(*key)?;
        }
        if s.roman && (s.zero || s.blank || s.decimal || s.minus || s.plus || s.bracket || s.shift || s.science || s.sign != LeadSign::None) {
            return Err(bad("\"RN\" is incompatible with other formats"));
        }
        Ok(s)
    }

    fn add(&mut self, key: Key) -> Result<()> {
        match key {
            Key::Nine | Key::Zero if self.bracket => {
                return Err(bad(if key == Key::Nine { "\"9\" must be ahead of \"PR\"" } else { "\"0\" must be ahead of \"PR\"" }));
            }
            Key::Nine if self.shift => self.multi += 1,
            Key::Nine if self.decimal => self.post += 1,
            Key::Nine => self.pre += 1,
            Key::Zero => {
                if !self.zero && !self.decimal {
                    self.zero = true;
                    self.zero_start = self.pre + 1;
                }
                if self.decimal { self.post += 1 } else { self.pre += 1 }
                self.zero_end = self.pre + self.post;
            }
            Key::Dot | Key::D => {
                if self.decimal {
                    return Err(bad("multiple decimal points"));
                }
                if self.shift {
                    return Err(bad("cannot use \"V\" and decimal point together"));
                }
                self.decimal = true;
            }
            Key::Fm => self.fill = true,
            Key::Blank => self.blank |= self.pre + self.post == 0,
            Key::S => {
                if self.sign != LeadSign::None {
                    return Err(bad("cannot use \"S\" twice"));
                }
                if self.plus || self.minus || self.bracket {
                    return Err(bad("cannot use \"S\" and \"PL\"/\"MI\"/\"SG\"/\"PR\" together"));
                }
                self.sign = if self.decimal { LeadSign::After } else { LeadSign::Before };
                self.pre_sign = self.pre;
            }
            Key::Mi | Key::Pl | Key::Sg => {
                if self.sign != LeadSign::None {
                    return Err(bad(match key {
                        Key::Mi => "cannot use \"S\" and \"MI\" together",
                        Key::Pl => "cannot use \"S\" and \"PL\" together",
                        _ => "cannot use \"S\" and \"SG\" together",
                    }));
                }
                self.minus |= key != Key::Pl;
                self.plus |= key != Key::Mi;
            }
            Key::Pr => {
                if self.sign != LeadSign::None || self.plus || self.minus {
                    return Err(bad("cannot use \"PR\" and \"S\"/\"PL\"/\"MI\"/\"SG\" together"));
                }
                self.bracket = true;
            }
            Key::Rn | Key::RnLower => {
                if self.roman {
                    return Err(bad("cannot use \"RN\" twice"));
                }
                self.roman = true;
            }
            Key::V => {
                if self.decimal {
                    return Err(bad("cannot use \"V\" and decimal point together"));
                }
                self.shift = true;
            }
            Key::Eeee => {
                if self.science {
                    return Err(bad("cannot use \"EEEE\" twice"));
                }
                if self.blank || self.fill || self.sign != LeadSign::None || self.bracket || self.minus || self.plus || self.roman || self.shift {
                    return Err(bad("\"EEEE\" is incompatible with other formats"));
                }
                self.science = true;
            }
            _ => {}
        }
        Ok(())
    }
}

pub fn to_char_number(v: &Value, pattern: &str) -> Result<String> {
    let nodes = tokenize(pattern);
    let mut spec = Spec::new(&nodes)?;
    if spec.science {
        return Ok(scientific(v, &spec));
    }
    if spec.roman {
        return Ok(write_roman(&digits(v, 0, 0), &nodes, spec.fill));
    }
    spec.pre += spec.multi;
    if let Value::Double(_) | Value::Real(_) = v {
        // liczba zmiennoprzecinkowa nie pokazuje więcej cyfr, niż naprawdę ma
        let limit = if matches!(v, Value::Real(_)) { 6 } else { 15 };
        let before = digits(v, spec.multi, 0).trim_start_matches('-').len();
        spec.post = if before >= limit { 0 } else { spec.post.min(limit - before) };
    }
    let text = digits(v, spec.multi, spec.post);
    let (negative, mut number) = match text.strip_prefix('-') {
        Some(rest) => (true, rest.to_string()),
        None => (false, text),
    };
    let before = number.find('.').unwrap_or(number.len());
    if before > spec.pre {
        number = format!("{}.{}", "#".repeat(spec.pre), "#".repeat(spec.post));
    }
    let spaces = spec.pre.saturating_sub(before);
    Ok(Writer::new(&spec, number.into_bytes(), spaces, negative).write(&nodes))
}

/// `to_number`: czyta liczbę z tekstu według wzorca. Jak w PostgreSQL wzorzec tylko mówi, co pominąć, więc `12,454.8-` przejdzie
/// przez `99G999D9S`, a litera we wzorcu przeskakuje jeden dowolny znak tekstu. Pusty wzorzec daje NULL.
pub fn to_number(text: &str, pattern: &str) -> Result<Value> {
    if pattern.is_empty() {
        return Ok(Value::Null);
    }
    let nodes = tokenize(pattern);
    let spec = Spec::new(&nodes)?;
    if spec.science {
        return Err(sql_err("0A000", "\"EEEE\" not supported for input"));
    }
    let mut r = Reader { spec: &spec, text: text.chars().collect(), at: 0, sign: ' ', number: String::new(), before: 0, after: 0, dot: false };
    for node in &nodes {
        if r.at >= r.text.len() {
            break;
        }
        r.node(node)?;
    }
    let number = r.number.strip_suffix('.').unwrap_or(&r.number);
    let shown = format!("{}{number}", r.sign);
    let n: Numeric = shown.trim_start().parse().map_err(|_| sql_err("22P02", format!("invalid input syntax for type numeric: \"{shown}\"")))?;
    if spec.shift && spec.multi > 0 {
        let scale = Numeric::from(10i64).power(&Numeric::from(-(spec.multi as i64)))?;
        return Ok(Value::Numeric(n.mul(&scale)?));
    }
    Ok(Value::Numeric(n))
}

struct Reader<'a> {
    spec: &'a Spec,
    text: Vec<char>,
    at: usize,
    /// Spacja, dopóki znaku nie było.
    sign: char,
    number: String,
    before: usize,
    after: usize,
    dot: bool,
}

impl Reader<'_> {
    fn peek(&self) -> char {
        self.text.get(self.at).copied().unwrap_or('\0')
    }

    /// Pomija znaki, które na pewno nie są częścią liczby.
    fn skip(&mut self, n: usize) {
        for _ in 0..n {
            if self.at < self.text.len() && !"0123456789.,+-".contains(self.peek()) {
                self.at += 1;
            }
        }
    }

    fn node(&mut self, node: &Node) -> Result<()> {
        let Node::Key(key) = node else {
            self.at += 1;
            return Ok(());
        };
        match key {
            Key::Nine | Key::Zero | Key::Dot | Key::D => {
                self.digit(matches!(key, Key::Nine | Key::Zero));
                self.at += 1;
            }
            // `num_in` w PostgreSQL przy czytaniu nigdy się nie włącza, więc z FM przecinki we wzorcu nic nie znaczą
            Key::Comma | Key::G => {
                if !self.spec.fill && self.peek() == ',' {
                    self.at += 1;
                }
            }
            Key::Currency => self.skip(1),
            Key::Th | Key::ThLower if self.sign != '-' && !self.spec.decimal => self.skip(2),
            Key::Mi | Key::Pl | Key::Sg => match self.peek() {
                c @ '-' if *key != Key::Pl => self.signed(c),
                c @ '+' if *key != Key::Mi => self.signed(c),
                _ => self.skip(1),
            },
            Key::Rn | Key::RnLower => self.roman()?,
            _ => {}
        }
        Ok(())
    }

    fn signed(&mut self, c: char) {
        self.sign = c;
        self.at += 1;
    }

    fn roman(&mut self) -> Result<()> {
        while self.peek().is_whitespace() {
            self.at += 1;
        }
        let word: String = self.text[self.at..].iter().take_while(|c| "IVXLCDM".contains(c.to_ascii_uppercase())).collect::<String>().to_uppercase();
        let n = (1..=3999).find(|n| roman(*n) == word).ok_or_else(|| sql_err("22P02", "invalid Roman numeral"))?;
        self.at += word.len();
        self.number = n.to_string();
        Ok(())
    }

    fn digit(&mut self, place: bool) {
        if self.peek() == ' ' {
            self.at += 1;
        }
        if self.sign == ' ' && place && self.before + self.after == 0 {
            match self.peek() {
                '-' => self.signed('-'),
                '+' => self.signed('+'),
                '<' if self.spec.bracket => self.signed('-'),
                _ => {}
            }
        }
        let c = self.peek();
        let mut read = false;
        if c.is_ascii_digit() {
            if self.dot && self.after == self.spec.post {
                return;
            }
            self.number.push(c);
            *(if self.dot { &mut self.after } else { &mut self.before }) += 1;
            read = true;
        } else if c == '.' && self.spec.decimal && !self.dot {
            self.number.push('.');
            self.dot = true;
            read = true;
        }
        if self.sign != ' ' || self.before + self.after == 0 || self.at >= self.text.len() {
            return;
        }
        // znak za ostatnią cyfrą
        if self.spec.sign != LeadSign::None {
            if read && let Some(c @ ('-' | '+')) = self.text.get(self.at + 1) {
                self.sign = *c;
                self.at += 1;
            }
        } else if !read && (self.spec.plus || self.spec.minus) && matches!(c, '-' | '+') {
            self.sign = c;
        }
    }
}

/// Liczba przesunięta o `shift` miejsc w lewo i zaokrąglona do `post` miejsc po kropce, jako tekst. `-0` traci minus tylko jako `numeric`.
fn digits(v: &Value, shift: usize, post: usize) -> String {
    let float = |x: f64| {
        let x = x * 10f64.powi(shift as i32);
        match x {
            x if x.is_nan() => "NaN".to_string(),
            x if x.is_infinite() => if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string(),
            x => format!("{x:.post$}"),
        }
    };
    let text = match v {
        Value::Double(x) => return float(*x),
        Value::Real(x) => return float(f64::from(*x)),
        Value::Numeric(n) if n.is_special() => return n.to_string(),
        v => v.to_string(),
    };
    let (negative, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, &text[..]),
    };
    let (int, frac) = text.split_once('.').unwrap_or((text, ""));
    let (int, frac) = if shift == 0 {
        (int.to_string(), frac)
    } else {
        let (moved, rest) = frac.split_at(shift.min(frac.len()));
        (format!("{int}{moved}{}", "0".repeat(shift - moved.len())), rest)
    };
    let (int, frac) = round(int.trim_start_matches('0'), frac, post);
    let zero = int.is_empty() && frac.bytes().all(|b| b == b'0');
    format!("{}{}{}{frac}", if negative && !zero { "-" } else { "" }, if int.is_empty() { "0" } else { &int }, if post > 0 { "." } else { "" })
}

/// Zaokrągla do `post` cyfr po kropce, połówki od zera (jak `numeric`).
fn round(int: &str, frac: &str, post: usize) -> (String, String) {
    let mut all: Vec<u8> = int.bytes().chain(frac.bytes().chain(std::iter::repeat(b'0')).take(post)).collect();
    if frac.as_bytes().get(post).is_some_and(|d| *d >= b'5') {
        let mut at = all.len();
        loop {
            if at == 0 {
                all.insert(0, b'1');
                break;
            }
            at -= 1;
            if all[at] != b'9' {
                all[at] += 1;
                break;
            }
            all[at] = b'0';
        }
    }
    let text: String = all.into_iter().map(char::from).collect();
    let (int, frac) = text.split_at(text.len() - post);
    (int.to_string(), frac.to_string())
}

/// `EEEE`: jedna cyfra przed kropką i wykładnik; reszta wzorca się nie liczy.
fn scientific(v: &Value, spec: &Spec) -> String {
    let post = spec.post;
    let float = match v {
        Value::Double(x) => Some(*x),
        Value::Real(x) => Some(f64::from(*x)),
        Value::Numeric(n) if n.is_special() => Some(n.to_f64()),
        _ => None,
    };
    let text = match float {
        Some(x) if !x.is_finite() => {
            // wzór ma o 6 znaków więcej niż cyfr: miejsce na znak, kropkę i wykładnik
            let mut out = "#".repeat(spec.pre + post + 6).into_bytes();
            out[0] = b' ';
            out[spec.pre + 1] = b'.';
            return out.into_iter().map(char::from).collect();
        }
        Some(x) => {
            let text = format!("{x:.post$e}");
            let (mantissa, exp) = text.split_once('e').unwrap_or((&text, "0"));
            exponent(mantissa, exp.parse().unwrap_or(0))
        }
        None => {
            let text = v.to_string();
            let (negative, text) = match text.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, &text[..]),
            };
            let (int, frac) = text.split_once('.').unwrap_or((text, ""));
            let all = format!("{int}{frac}");
            let significant = all.trim_start_matches('0');
            let mut exp = if significant.is_empty() { 0 } else { int.len() as i64 - 1 - (all.len() - significant.len()) as i64 };
            let (first, rest) = if significant.is_empty() { ("0", "") } else { significant.split_at(1) };
            let (mut int, mut frac) = round(first, rest, post);
            if int.len() > 1 {
                // 9.99 → 10.0 → 1.00 z większym wykładnikiem
                frac.insert(0, '0');
                frac.truncate(post);
                int.truncate(1);
                exp += 1;
            }
            let dot = if post > 0 { "." } else { "" };
            exponent(&format!("{}{int}{dot}{frac}", if negative { "-" } else { "" }), exp)
        }
    };
    if text.starts_with('-') { text } else { format!(" {text}") }
}

fn exponent(mantissa: &str, exp: i64) -> String {
    format!("{mantissa}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
}

fn write_roman(number: &str, nodes: &[Node], fill: bool) -> String {
    let n: i64 = number.parse().unwrap_or(0);
    let text = if (1..=3999).contains(&n) { roman(n) } else { "#".repeat(15) };
    let mut out = String::new();
    for node in nodes {
        match node {
            Node::Lit(c) => out.push(*c),
            Node::Key(k @ (Key::Rn | Key::RnLower)) => {
                let text = if *k == Key::Rn { text.clone() } else { text.to_lowercase() };
                out += &if fill { text } else { format!("{text:>15}") };
            }
            Node::Key(Key::Comma | Key::G) if !fill => out.push(' '),
            Node::Key(Key::Currency) => out.push(' '),
            Node::Key(_) => {}
        }
    }
    out
}

/// Stan zapisu: gdzie jesteśmy we wzorcu (`at`) i w liczbie (`next`).
struct Writer<'a> {
    spec: &'a Spec,
    number: Vec<u8>,
    spaces: usize,
    negative: bool,
    /// Wzorzec z `S` za wszystkimi cyframi przed kropką pisze znak na końcu.
    sign: LeadSign,
    bracket: bool,
    /// Przy `FM`: ostatni znak liczby, który ma się pokazać (sama kropka, gdy po niej są tylko zera).
    last: Option<usize>,
    count: usize,
    /// Pierwsza pozycja wzorca, od której braki to zera, a nie spacje.
    zero_from: Option<usize>,
    signed: bool,
    in_number: bool,
    at: usize,
    next: usize,
    out: String,
}

impl<'a> Writer<'a> {
    fn new(spec: &'a Spec, number: Vec<u8>, spaces: usize, negative: bool) -> Writer<'a> {
        let last = if spec.fill && spec.decimal { last_relevant(spec, &number, spaces) } else { None };
        // MI, SG: znak ma swoje miejsce we wzorcu; samo PL pisze tylko plus, więc minus zostaje przy liczbie
        let signed = if spec.plus || spec.minus { spec.minus } else { !negative && spec.fill && spec.sign == LeadSign::None };
        let mut count = (spec.pre + spec.post).saturating_sub(1);
        if !signed && spaces == 0 {
            count += 1;
        }
        Writer {
            sign: if spec.sign == LeadSign::Before && spec.pre == spec.pre_sign { LeadSign::After } else { spec.sign },
            bracket: spec.bracket && !(spec.fill && !negative),
            zero_from: spec.zero.then(|| spec.zero_start - 1),
            spec, number, spaces, negative, last, count, signed,
            in_number: false, at: 0, next: 0, out: String::new(),
        }
    }

    fn write(mut self, nodes: &[Node]) -> String {
        for node in nodes {
            let key = match node {
                Node::Lit(c) => {
                    self.out.push(*c);
                    continue;
                }
                Node::Key(key) => *key,
            };
            let fill = self.spec.fill;
            match key {
                Key::Nine | Key::Zero | Key::Dot | Key::D => self.position(key),
                Key::Comma | Key::G if self.in_number => self.out.push(','),
                Key::Comma | Key::G if !fill => self.out.push(' '),
                Key::Currency => self.out.push(' '),
                Key::Mi if self.negative => self.out.push('-'),
                Key::Pl if !self.negative => self.out.push('+'),
                Key::Mi | Key::Pl if !fill => self.out.push(' '),
                Key::Sg => self.out.push(if self.negative { '-' } else { '+' }),
                Key::Th | Key::ThLower if !self.negative && !self.spec.decimal && self.number.first() != Some(&b'#') => {
                    let end = ordinal(std::str::from_utf8(&self.number).unwrap_or(""));
                    self.out += &if key == Key::Th { end.to_uppercase() } else { end.to_string() };
                }
                _ => {}
            }
        }
        self.out
    }

    /// Zero przed kropką, które wzorzec z samymi `9` pomija (`9.9` → ` .5`).
    fn hidden_zero(&self) -> bool {
        !self.spec.zero && self.next == 0 && self.number.first() == Some(&b'0') && self.spec.post != 0
    }

    fn last_is_dot(&self) -> bool {
        self.last.is_some_and(|i| self.number[i] == b'.')
    }

    fn position(&mut self, key: Key) {
        let fill = self.spec.fill;
        if !self.signed && (self.at >= self.spaces || self.zero_from == Some(self.at)) && (!self.hidden_zero() || self.last_is_dot()) {
            self.write_sign();
        }
        if self.at < self.spaces {
            if self.zero_from.is_some_and(|z| z <= self.at) {
                self.out.push('0');
                self.in_number = true;
            } else if !fill {
                self.out.push(' ');
            }
        } else {
            match self.number.get(self.next) {
                None => {}
                Some(b'.') => self.out.push('.'),
                Some(_) if self.last.is_some_and(|l| self.next > l) && key != Key::Zero => {}
                Some(_) if self.hidden_zero() => {
                    if !fill {
                        self.out.push(' ');
                    } else if self.last_is_dot() {
                        self.out.push('0');
                    }
                }
                Some(c) => {
                    self.out.push(char::from(*c));
                    self.in_number = true;
                }
            }
            if self.next < self.number.len() {
                self.next += 1;
            }
        }
        let end = if self.last == Some(self.next) {
            self.at
        } else {
            self.count + usize::from(self.spaces > 0) + usize::from(self.spec.decimal)
        };
        if self.at + 1 == end {
            if self.signed && self.bracket {
                self.out.push(if self.negative { '>' } else { ' ' });
            } else if self.sign == LeadSign::After {
                self.out.push(if self.negative { '-' } else { '+' });
            }
        }
        self.at += 1;
    }

    fn write_sign(&mut self) {
        match self.sign {
            LeadSign::Before => self.out.push(if self.negative { '-' } else { '+' }),
            LeadSign::After => return,
            LeadSign::None if self.bracket => self.out.push(if self.negative { '<' } else { ' ' }),
            LeadSign::None if self.negative => self.out.push('-'),
            LeadSign::None => {
                if !self.spec.fill {
                    self.out.push(' ');
                }
            }
        }
        self.signed = true;
    }
}

/// `FM` ucina końcowe zera ułamka, ale nie te, na które wzorzec ma `0`.
fn last_relevant(spec: &Spec, number: &[u8], spaces: usize) -> Option<usize> {
    let dot = number.iter().position(|b| *b == b'.')?;
    let last = number.iter().rposition(|b| *b != b'0').map_or(dot, |i| i.max(dot));
    let forced = if spec.zero_end > spaces { (spec.zero_end - spaces).min(number.len() - 1) } else { 0 };
    Some(last.max(forced))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding() {
        let round = |i: &str, f: &str, n| { let (i, f) = round(i, f, n); format!("{i}.{f}") };
        assert_eq!(round("123", "456", 2), "123.46");
        assert_eq!(round("999", "999", 2), "1000.00");
        assert_eq!(round("", "5", 0), "1.");
        assert_eq!(round("", "", 3), ".000");
    }

    /// Przykłady z dokumentacji PostgreSQL i częste wzorce kwot.
    #[test]
    fn documented_patterns() {
        let cases = [
            ("-0.1", "99.99", "  -.10"), ("-0.1", "FM9.99", "-.1"), ("-0.1", "FM90.99", "-0.1"), ("0.1", "0.9", " 0.1"), ("12", "9990999.9", "    0012.0"),
            ("12", "FM9990999.9", "0012."), ("485", "999", " 485"), ("-485", "999", "-485"), ("485", "9 9 9", " 4 8 5"), ("1485", "9,999", " 1,485"),
            ("1485", "9G999", " 1,485"), ("148.5", "999.999", " 148.500"), ("148.5", "FM999.999", "148.5"), ("148.5", "FM999.990", "148.500"),
            ("3148.5", "9G999D999", " 3,148.500"), ("-485", "999S", "485-"), ("-485", "999MI", "485-"), ("485", "999MI", "485 "), ("485", "FM999MI", "485"),
            ("485", "SG999", "+485"), ("-485", "SG999", "-485"), ("-485", "9SG99", "4-85"), ("-485", "999PR", "<485>"), ("485", "RN", "        CDLXXXV"),
            ("485", "FMRN", "CDLXXXV"), ("5.2", "FMRN", "V"), ("482", "999th", " 482nd"), ("485", "\"Good number:\"999", "Good number: 485"),
            ("485.8", "\"Pre:\"999\" Post:\" .999", "Pre: 485 Post: .800"), ("12", "99V999", " 12000"), ("12.4", "99V999", " 12400"), ("12.45", "99V9", " 125"),
            ("0.0004859", "9.99EEEE", " 4.86e-04"), ("0.5", "FM0.00", "0.50"), ("1234.5", "FM999,999,990.00", "1,234.50"), ("0", "FM990.00", "0.00"),
            ("-5", "S999", "  -5"), ("1234567.891", "FM9G999G990D00", "1,234,567.89"), ("0", "FM9.99", "0."), ("5", "FM000", "005"), ("-5", "FM000", "-005"),
            ("-0.001", "0.00", " 0.00"), ("12345", "999", " ###"), ("7", "Fm9", "Fm 7"),
        ];
        for (n, pattern, expected) in cases {
            let v = Value::Numeric(n.parse().unwrap());
            assert_eq!(to_char_number(&v, pattern).unwrap(), expected, "to_char({n}, '{pattern}')");
        }
        for pattern in ["9.9.9", "S9S", "9PR9", "EEEE9", "9V9.9", "FM9EEEE", "RN0", "BRN", "B9EEEE"] {
            assert_eq!(to_char_number(&Value::Integer(1), pattern).unwrap_err().sqlstate(), "42601", "{pattern}");
        }
    }
}
