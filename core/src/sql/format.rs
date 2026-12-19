//! Funkcje formatowania PostgreSQL: `to_char`, `to_date`, `to_timestamp` i `format`.
//! Tutaj `to_char` liczb i `format`; daty, czas i interwały: `format/pattern.rs` (podział wzorca), `format/moment.rs` (zapis),
//! `format/input.rs` (czytanie). Strefa sesji to zawsze UTC, nazwy dni i miesięcy są po angielsku (locale C).
//! Wyniki sprawdzone z prawdziwym PostgreSQL przez CI (`tests/data/postgres/{format,to_char,to_timestamp}.sql`).

mod input;
mod moment;
mod pattern;

pub use input::{Moment, Template, to_date, to_timestamp};
pub use moment::to_char_moment;

use super::types::Value;
use crate::error::{Result, sql_err};

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];

// ---------------------------------------------------------------- tokenizer

#[derive(Clone, Copy, PartialEq, Debug)]
enum Key {
    Fm, Mi,
    Nine, Zero, B, S, Pr, V, Rn, Eeee, Decimal, Group,
}

#[derive(Clone, Copy, PartialEq)]
enum Case { Upper, Lower, Title }

fn case_of(s: &str) -> Case {
    // tylko litery – kropki w `A.M.`/`p.m.` nie psują rozpoznania wielkości
    let letters: Vec<char> = s.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.iter().all(|c| c.is_lowercase()) {
        Case::Lower
    } else if letters.first().is_some_and(|c| c.is_uppercase()) && letters[1..].iter().all(|c| c.is_lowercase()) {
        Case::Title
    } else {
        Case::Upper
    }
}

fn apply_case(s: &str, case: Case) -> String {
    match case {
        Case::Upper => s.to_uppercase(),
        Case::Lower => s.to_lowercase(),
        Case::Title => {
            let mut chars = s.chars();
            match chars.next() {
                Some(f) => f.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase(),
                None => String::new(),
            }
        }
    }
}

enum Node {
    Key(Key, Case),
    Lit(String),
}

/// Kolejność ma znaczenie: najpierw najdłuższe słowa kluczowe.
const NUM_KEYS: &[(&str, Key)] = &[
    ("EEEE", Key::Eeee), ("RN", Key::Rn), ("FM", Key::Fm), ("MI", Key::Mi), ("PR", Key::Pr),
    ("S", Key::S), ("B", Key::B), ("V", Key::V), ("D", Key::Decimal), ("G", Key::Group),
    ("9", Key::Nine), ("0", Key::Zero), (".", Key::Decimal), (",", Key::Group),
];

/// Podział wzorca liczby.
fn tokenize(pattern: &str) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::new();
    let mut lit = String::new();
    let mut rest = pattern;
    let flush = |lit: &mut String, out: &mut Vec<Node>| {
        if !lit.is_empty() {
            out.push(Node::Lit(std::mem::take(lit)));
        }
    };
    while !rest.is_empty() {
        let c = rest.chars().next().unwrap();
        if c == '"' {
            flush(&mut lit, &mut out);
            rest = &rest[1..];
            let mut s = String::new();
            while !rest.is_empty() && !rest.starts_with('"') {
                let ch = rest.chars().next().unwrap();
                if ch == '\\' && rest.len() > 1 {
                    let esc = rest[1..].chars().next().unwrap();
                    s.push(esc);
                    rest = &rest[1 + esc.len_utf8()..];
                } else {
                    s.push(ch);
                    rest = &rest[ch.len_utf8()..];
                }
            }
            rest = rest.strip_prefix('"').unwrap_or(rest);
            out.push(Node::Lit(s));
            continue;
        }
        if c == '\\' {
            // poza cudzysłowem backslash jest zwykłym literałem (YYYY\MM\DD → 2024\02\29)
            lit.push('\\');
            rest = &rest[1..];
            continue;
        }
        let mut matched = None;
        for (word, key) in NUM_KEYS {
            if rest.len() >= word.len() && rest.is_char_boundary(word.len()) && rest[..word.len()].eq_ignore_ascii_case(word) {
                matched = Some((*word, *key));
                break;
            }
        }
        match matched {
            Some((word, key)) => {
                flush(&mut lit, &mut out);
                out.push(Node::Key(key, case_of(&rest[..word.len()])));
                rest = &rest[word.len()..];
            }
            None => {
                lit.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    flush(&mut lit, &mut out);
    out
}

fn roman(mut n: i64) -> String {
    const TABLE: [(i64, &str); 13] = [
        (1000, "M"), (900, "CM"), (500, "D"), (400, "CD"), (100, "C"), (90, "XC"), (50, "L"),
        (40, "XL"), (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I"),
    ];
    let mut out = String::new();
    for (v, s) in TABLE {
        while n >= v {
            out.push_str(s);
            n -= v;
        }
    }
    out
}

// ---------------------------------------------------------------- to_char liczby

/// Rozbija dziesiętny tekst na znak, cyfry części całkowitej i ułamkowej.
fn split_decimal(s: &str) -> (bool, String, String) {
    let (neg, s) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i.to_string(), f.to_string()),
        None => (s.to_string(), String::new()),
    };
    (neg, int, frac)
}

/// Zaokrągla część ułamkową do `digits` cyfr (połówki od zera, jak numeric).
fn round_frac(int: &mut String, frac: &str, digits: usize) -> String {
    if frac.len() <= digits {
        return format!("{frac:0<digits$}");
    }
    let mut kept: Vec<u8> = frac[..digits].bytes().collect();
    let up = frac.as_bytes()[digits] >= b'5';
    if up {
        let mut i = kept.len();
        loop {
            if i == 0 {
                // przeniesienie do części całkowitej
                let mut intb: Vec<u8> = int.bytes().collect();
                let mut j = intb.len();
                loop {
                    if j == 0 {
                        intb.insert(0, b'1');
                        break;
                    }
                    j -= 1;
                    if intb[j] == b'9' {
                        intb[j] = b'0';
                    } else {
                        intb[j] += 1;
                        break;
                    }
                }
                *int = String::from_utf8(intb).unwrap();
                break;
            }
            i -= 1;
            if kept[i] == b'9' {
                kept[i] = b'0';
            } else {
                kept[i] += 1;
                break;
            }
        }
    }
    String::from_utf8(kept).unwrap()
}

pub fn to_char_number(v: &Value, pattern: &str) -> Result<String> {
    let nodes = tokenize(pattern);
    let s = match v {
        Value::Numeric(n) => n.to_string(),
        Value::SmallInt(n) => n.to_string(),
        Value::Integer(n) => n.to_string(),
        Value::BigInt(n) => n.to_string(),
        _ => return Err(sql_err("XX000", "to_char of a non-number value")),
    };
    let (neg, mut int, frac) = split_decimal(&s);

    // RN: rzymskie 1..3999 (tylko dodatnie), wyrównane do prawej w polu 15 znaków; poza zakresem – 15 #
    if let Some(Node::Key(_, case)) = nodes.iter().find(|n| matches!(n, Node::Key(Key::Rn, _))) {
        let n: i64 = if !neg && frac.bytes().all(|b| b == b'0') { int.parse().unwrap_or(0) } else { 0 };
        let out = if (1..=3999).contains(&n) { apply_case(&roman(n), *case) } else { "#".repeat(15) };
        return Ok(if fm_flag(&nodes) { out } else { format!("{out:>15}") });
    }

    let mut before = 0usize;
    let mut after = 0usize;
    let mut seen_dot = false;
    let mut v_shift = 0usize;
    let mut in_v = false;
    let mut sign = ' '; // ' ' = domyślny (spacja/-), 'S', 'M' (MI), 'P' (PR)
    let mut eeee = false;
    let mut fm = false;
    let mut last_digit = 0usize;
    let mut s_at = usize::MAX;
    for (i, node) in nodes.iter().enumerate() {
        if let Node::Key(k, _) = node {
            match k {
                Key::Nine | Key::Zero => {
                    last_digit = i;
                    if seen_dot { after += 1 } else { before += 1 }
                    if in_v { v_shift += 1 }
                }
                Key::Decimal => { seen_dot = true; last_digit = i; in_v = false; }
                Key::Group => in_v = false,
                Key::V => in_v = true,
                Key::S => { sign = 'S'; s_at = i; }
                Key::Mi => sign = 'M',
                Key::Pr => sign = 'P',
                Key::Eeee => eeee = true,
                Key::Fm => fm = !fm,
                _ => {}
            }
        }
    }
    let s_trailing = s_at != usize::MAX && s_at > last_digit;

    // V: cyfry za V to całkowite cyfry przesuniętej wartości (V zastępuje kropkę)
    if v_shift > 0 {
        before += after;
        after = 0;
        seen_dot = false;
    }
    let mut frac = frac;
    for _ in 0..v_shift {
        let c = frac.chars().next().unwrap_or('0');
        if !frac.is_empty() {
            frac.remove(0);
        }
        int.push(c);
    }
    if v_shift > 0 {
        let trimmed = int.trim_start_matches('0');
        int = if trimmed.is_empty() { "0".to_string() } else { trimmed.to_string() };
    }

    let mut exp = 0i64;
    if eeee {
        // normalizacja do jednej cyfry przed kropką
        let significant = int.trim_start_matches('0').to_string();
        if !significant.is_empty() {
            exp = significant.len() as i64 - 1;
            frac = format!("{}{}", &significant[1..], frac);
            int = significant[..1].to_string();
        } else {
            match frac.bytes().position(|b| b != b'0') {
                Some(p) => {
                    exp = -(p as i64) - 1;
                    int = frac[p..p + 1].to_string();
                    frac = frac[p + 1..].to_string();
                }
                None => { int = "0".to_string(); frac = String::new(); }
            }
        }
    }
    let mut frac = round_frac(&mut int, &frac, after);
    if eeee && int.len() > 1 {
        // przeniesienie przy zaokrągleniu (np. 9.999 → 10.00): wracamy do jednej cyfry i podbijamy wykładnik
        exp += 1;
        let shifted = format!("{}{}", &int[1..], frac);
        frac = shifted[..after.min(shifted.len())].to_string();
        int.truncate(1);
    }

    // znak: domyślnie spacja dla dodatnich i minus dla ujemnych (także przy samych 0);
    // S na końcu wzorca → przyrostek; MI → przyrostek; PR → nawiasy
    let apply_sign = |out: &mut String| match sign {
        'S' if s_trailing => out.push(if neg { '-' } else { '+' }),
        'S' => out.insert(0, if neg { '-' } else { '+' }),
        'M' => out.push(if neg { '-' } else { ' ' }),
        'P' => *out = if neg { format!("<{out}>") } else { format!(" {out} ") },
        _ => out.insert(0, if neg { '-' } else { ' ' }),
    };

    // przepełnienie (także brak miejsca na część całkowitą): # na pozycjach cyfr, literały zostają
    if before == 0 || int.len() > before {
        let mut out = String::new();
        for node in &nodes {
            match node {
                Node::Lit(s) => out.push_str(s),
                Node::Key(Key::Nine | Key::Zero, _) => out.push('#'),
                Node::Key(Key::Decimal, _) => out.push('.'),
                Node::Key(Key::Group, _) => out.push(','),
                _ => {}
            }
        }
        apply_sign(&mut out);
        if fm {
            out = out.trim_start_matches(' ').to_string();
        }
        return Ok(out);
    }

    // część całkowita: dopełnienie do `before`; zera wiodące → spacje, ale ostatnia cyfra zawsze
    // widoczna bez kropki dziesiętnej (to_char(0, '9') = ' 0'); z kropką – zera wiodące znikają (to_char(0, '9.9') = '  .0')
    let int_digits: Vec<char> = {
        let mut d = vec!['0'; before - int.len()];
        d.extend(int.chars());
        d
    };
    let zero_slots: Vec<bool> = {
        let mut z = Vec::new();
        let mut dot = false;
        for node in &nodes {
            match node {
                Node::Key(Key::Decimal, _) => dot = true,
                Node::Key(Key::Nine, _) if !dot => z.push(false),
                Node::Key(Key::Zero, _) if !dot => z.push(true),
                _ => {}
            }
        }
        z
    };
    let force_last = !seen_dot || eeee;
    let mut int_out = String::new();
    let mut significant = false;
    for (i, d) in int_digits.iter().enumerate() {
        if *d != '0' {
            significant = true;
        }
        let keep_zero = zero_slots.get(i).copied().unwrap_or(false);
        let last = i + 1 == int_digits.len();
        int_out.push(if !significant && !keep_zero && !(force_last && last) { ' ' } else { *d });
    }

    // renderowanie w kolejności węzłów: cyfry całkowite, kropka, cyfry ułamkowe, literały
    let mut out = String::new();
    let mut int_iter = int_out.chars();
    let mut frac_iter = frac.chars();
    let mut int_left = before;
    for node in &nodes {
        match node {
            Node::Lit(s) => out.push_str(s),
            Node::Key(Key::Nine | Key::Zero, _) => {
                if int_left > 0 {
                    out.push(int_iter.next().unwrap_or('0'));
                    int_left -= 1;
                } else {
                    out.push(frac_iter.next().unwrap_or('0'));
                }
            }
            Node::Key(Key::Decimal, _) => out.push('.'),
            Node::Key(Key::Group, _) => out.push(','),
            _ => {}
        }
    }
    apply_sign(&mut out);
    if eeee {
        out.push_str(&format!("e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs()));
    }
    if fm {
        // FM: bez spacji wiodących, bez zer końcowych ułamka (kropka zostaje), bez końcowej spacji MI
        let mut t = out.trim_start_matches(' ').to_string();
        if seen_dot && !eeee {
            while t.ends_with('0') {
                t.pop();
            }
        }
        if sign == 'M' {
            while t.ends_with(' ') {
                t.pop();
            }
        }
        out = t;
    }
    Ok(out)
}

/// Czy wzorzec kończy się z włączonym FM (ostatni węzeł FM przełącza tryb).
fn fm_flag(nodes: &[Node]) -> bool {
    let mut fm = false;
    for node in nodes {
        if matches!(node, Node::Key(Key::Fm, _)) {
            fm = !fm;
        }
    }
    fm
}

pub fn to_timestamp_epoch(seconds: f64) -> Result<i64> {
    if !seconds.is_finite() {
        return Err(sql_err("22008", "timestamp out of range"));
    }
    let us = (seconds * 1e6).round_ties_even() as i64;
    super::datetime::check_timestamp(us)
}

// ---------------------------------------------------------------- format()

/// Tekst wartości jak w `concat`: boolean to `t`/`f` (nie `true`/`false`), `char(n)` ze spacjami.
pub(super) fn piece(v: &Value) -> String {
    match v {
        Value::Boolean(b) => if *b { "t" } else { "f" }.to_string(),
        Value::Char(s) => s.clone(),
        v => v.to_string(),
    }
}

/// Limit długości wyniku `format()` (chroni przed OOM przy `%999999999s`).
const MAX_FORMAT_LEN: usize = 16 * 1024 * 1024;

pub fn format(fmt: &str, args: &[Value]) -> Result<String> {
    let mut out = String::new();
    let mut chars = fmt.chars().peekable();
    let mut next = 0usize;
    while let Some(c) = chars.next() {
        if c != '%' {
            if out.len() + c.len_utf8() > MAX_FORMAT_LEN {
                return Err(sql_err("54000", "format() output exceeds maximum length"));
            }
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'%') {
            chars.next();
            if out.len() + 1 > MAX_FORMAT_LEN {
                return Err(sql_err("54000", "format() output exceeds maximum length"));
            }
            out.push('%');
            continue;
        }
        let mut spec = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_ascii_digit() || c == '-' || c == '$' {
                spec.push(c);
                chars.next();
            } else {
                break;
            }
        }
        let conv = chars.next().ok_or_else(|| sql_err("22023", "format() unterminated conversion specifier"))?;
        let (pos, left, width) = parse_spec(&spec)?;
        let idx = match pos {
            Some(n) => n,
            None => {
                let i = next;
                next += 1;
                i
            }
        };
        let v = args.get(idx).ok_or_else(|| sql_err("22023", "too few arguments for format()"))?;
        let piece = match conv {
            's' => if v.is_null() { String::new() } else { piece(v) },
            'I' => {
                if v.is_null() {
                    return Err(sql_err("22004", "null values cannot be formatted as an SQL identifier"));
                }
                format!("\"{}\"", piece(v).replace('"', "\"\""))
            }
            'L' => {
                if v.is_null() {
                    "NULL".to_string()
                } else {
                    let s = piece(v);
                    if s.contains('\\') {
                        format!("E'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
                    } else {
                        format!("'{}'", s.replace('\'', "''"))
                    }
                }
            }
            _ => return Err(sql_err("22023", format!("unrecognized format() type specifier \"{conv}\""))),
        };
        let pad = width.map_or(0, |w| w.saturating_sub(piece.chars().count()));
        if out.len().saturating_add(piece.len()).saturating_add(pad) > MAX_FORMAT_LEN {
            return Err(sql_err("54000", "format() output exceeds maximum length"));
        }
        match width {
            Some(_) => {
                if left {
                    out.push_str(&piece);
                    out.extend(std::iter::repeat_n(' ', pad));
                } else {
                    out.extend(std::iter::repeat_n(' ', pad));
                    out.push_str(&piece);
                }
            }
            None => out.push_str(&piece),
        }
    }
    Ok(out)
}

/// `[n$][-][width]`
fn parse_spec(spec: &str) -> Result<(Option<usize>, bool, Option<usize>)> {
    let mut rest = spec;
    let mut pos = None;
    if let Some((n, tail)) = rest.split_once('$') {
        let n: usize = n.parse().map_err(|_| sql_err("22023", "format() argument number must be positive"))?;
        if n == 0 {
            return Err(sql_err("22023", "format() argument numbers are 1-based"));
        }
        pos = Some(n - 1);
        rest = tail;
    }
    let left = rest.starts_with('-');
    if left {
        rest = &rest[1..];
    }
    let width = if rest.is_empty() {
        None
    } else {
        Some(rest.parse::<usize>().map_err(|_| sql_err("22023", format!("invalid format() width \"{rest}\"")))?)
    };
    Ok((pos, left, width))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roman_numbers() {
        assert_eq!([4, 9, 1994, 2024, 3999].map(roman), ["IV", "IX", "MCMXCIV", "MMXXIV", "MMMCMXCIX"]);
    }

    #[test]
    fn rounding() {
        let mut int = "123".to_string();
        assert_eq!(round_frac(&mut int, "456", 2), "46");
        let mut int = "999".to_string();
        assert_eq!(round_frac(&mut int, "999", 2), "00");
        assert_eq!(int, "1000");
        let mut int = "0".to_string();
        assert_eq!(round_frac(&mut int, "5", 0), "");
        assert_eq!(int, "1");
    }
}
