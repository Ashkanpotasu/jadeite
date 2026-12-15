//! Funkcje formatowania PostgreSQL: `to_char`, `to_date`, `to_timestamp` i `format`.
//! Wspólny tokenizer wzorców (słowa kluczowe jak w DCH PostgreSQL, literały w cudzysłowach, `FM`, `TH`, `FX`).
//! Strefa sesji to zawsze UTC, nazwy dni i miesięcy po angielsku (locale C). `to_date`/`to_timestamp` dostają
//! bieżący rok jako ukryty argument (YY/Y/I, STABLE). Czytelny `0A000`: `to_char(interval)` i sufiks `SP`.
//! Wyniki sprawdzone z prawdziwym PostgreSQL przez CI (`tests/data/postgres/format.sql`, `format.differences`).

use super::datetime::{DAY, civil_from_days, days_from_civil};
use super::types::Value;
use crate::error::{Result, sql_err};

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];

// ---------------------------------------------------------------- tokenizer

#[derive(Clone, Copy, PartialEq, Debug)]
enum Key {
    Yyyy, Ycomma, Yyy, Yy, Y, Iyyy, Iy, I,
    Mm, Mon, Month, Rm,
    Dd, Ddd, Dy, Day, D, W, Ww, Iw, Id, Iddd, Cc, J, Q,
    Hh, Hh12, Hh24, Mi, Ss, Ms, Us, Ssss,
    Am, Pm, AmDot, PmDot, Tz, Of,
    Fm, Th, Fx,
    // liczby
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
const DT_KEYS: &[(&str, Key)] = &[
    ("Y,YYY", Key::Ycomma), ("IYYY", Key::Iyyy), ("YYYY", Key::Yyyy), ("SSSS", Key::Ssss), ("IDDD", Key::Iddd),
    ("HH24", Key::Hh24), ("HH12", Key::Hh12), ("A.M.", Key::AmDot), ("P.M.", Key::PmDot), ("MONTH", Key::Month),
    ("DDD", Key::Ddd), ("DAY", Key::Day), ("YYY", Key::Yyy), ("MON", Key::Mon),
    ("YY", Key::Yy), ("IY", Key::Iy), ("RM", Key::Rm), ("WW", Key::Ww), ("IW", Key::Iw), ("ID", Key::Id),
    ("CC", Key::Cc), ("HH", Key::Hh), ("MI", Key::Mi), ("SS", Key::Ss), ("MS", Key::Ms), ("US", Key::Us),
    ("AM", Key::Am), ("PM", Key::Pm), ("MM", Key::Mm), ("DD", Key::Dd), ("DY", Key::Dy), ("OF", Key::Of),
    ("TZ", Key::Tz), ("FM", Key::Fm), ("TH", Key::Th), ("FX", Key::Fx),
    ("Y", Key::Y), ("I", Key::I), ("D", Key::D), ("W", Key::W), ("J", Key::J), ("Q", Key::Q),
];

const NUM_KEYS: &[(&str, Key)] = &[
    ("EEEE", Key::Eeee), ("RN", Key::Rn), ("FM", Key::Fm), ("MI", Key::Mi), ("PR", Key::Pr),
    ("S", Key::S), ("B", Key::B), ("V", Key::V), ("D", Key::Decimal), ("G", Key::Group),
    ("9", Key::Nine), ("0", Key::Zero), (".", Key::Decimal), (",", Key::Group),
];

fn tokenize(pattern: &str, numeric: bool) -> Result<Vec<Node>> {
    let keys = if numeric { NUM_KEYS } else { DT_KEYS };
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
        if !numeric && rest.len() >= 2 && rest.is_char_boundary(2) && rest[..2].eq_ignore_ascii_case("SP") {
            return Err(sql_err("0A000", "the SP (spelled-out) format is not supported yet"));
        }
        let mut matched = None;
        for (word, key) in keys {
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
    Ok(out)
}

// ---------------------------------------------------------------- pola daty

struct Fields {
    y: i64, m: i64, d: i64,
    hh: i64, mi: i64, ss: i64, us: i64,
    dow: i64, doy: i64, iso_y: i64, iso_w: i64, iso_d: i64, iso_doy: i64,
    jd: i64, cc: i64, w: i64, ww: i64, q: i64,
}

fn weeks_in(y: i64) -> i64 {
    let p = |y: i64| (y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400)).rem_euclid(7);
    if p(y) == 4 || p(y - 1) == 3 { 53 } else { 52 }
}

fn fields(days: i64, time: i64) -> Fields {
    let (y, m, d) = civil_from_days(days);
    let doy = days - days_from_civil(y, 1, 1) + 1;
    let dow = (days + 4).rem_euclid(7) + 1; // 1 = niedziela
    let iso_d = (days + 3).rem_euclid(7) + 1; // 1 = poniedziałek
    let w = (doy - iso_d + 10) / 7;
    let (iso_y, iso_w) = if w < 1 {
        (y - 1, weeks_in(y - 1))
    } else if w > weeks_in(y) {
        (y + 1, 1)
    } else {
        (y, w)
    };
    let jan4 = days_from_civil(iso_y, 1, 4);
    let iso_start = jan4 - ((jan4 + 3).rem_euclid(7));
    Fields {
        y, m, d,
        hh: time / 3_600_000_000, mi: time / 60_000_000 % 60, ss: time / 1_000_000 % 60, us: time % 1_000_000,
        dow, doy, iso_y, iso_w, iso_d, iso_doy: days - iso_start + 1,
        jd: days + 2_440_588, cc: (y + 99) / 100, w: (d - 1) / 7 + 1, ww: (doy - 1) / 7 + 1, q: (m - 1) / 3 + 1,
    }
}

fn ordinal(n: i64) -> &'static str {
    match n.rem_euclid(100) {
        11..=13 => "th",
        _ => match n.rem_euclid(10) {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        },
    }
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

fn is_date_key(k: Key) -> bool {
    matches!(k, Key::Yyyy | Key::Ycomma | Key::Yyy | Key::Yy | Key::Y | Key::Iyyy | Key::Iy | Key::I
        | Key::Mm | Key::Mon | Key::Month | Key::Rm | Key::Dd | Key::Ddd | Key::Dy | Key::Day | Key::D
        | Key::W | Key::Ww | Key::Iw | Key::Id | Key::Iddd | Key::Cc | Key::J | Key::Q)
}

/// Liczba z zerami wiodącymi albo bez nich (`FM`); `None` = pole tekstowe.
fn padded(n: i64, width: usize, fm: bool) -> (String, Option<i64>) {
    let s = if fm { n.to_string() } else { format!("{n:0width$}") };
    (s, Some(n))
}

fn render_key(k: Key, case: Case, f: &Fields, fm: bool, tz: bool) -> Result<(String, Option<i64>)> {
    let name = |s: &str, pad: bool| {
        let mut out = apply_case(s, case);
        if pad && !fm {
            while out.chars().count() < 9 {
                out.push(' ');
            }
        }
        (out, None)
    };
    Ok(match k {
        Key::Yyyy => padded(f.y, 4, fm),
        Key::Ycomma => {
            let s = f.y.to_string();
            let out = if s.len() > 3 { format!("{},{}", &s[..s.len() - 3], &s[s.len() - 3..]) } else { s };
            (out, Some(f.y))
        }
        Key::Yyy => padded(f.y.rem_euclid(1000), 3, fm),
        Key::Yy => padded(f.y.rem_euclid(100), 2, fm),
        Key::Y => padded(f.y.rem_euclid(10), 1, fm),
        Key::Iyyy => padded(f.iso_y, 4, fm),
        Key::Iy => padded(f.iso_y.rem_euclid(100), 2, fm),
        Key::I => padded(f.iso_y.rem_euclid(10), 1, fm),
        Key::Mm => padded(f.m, 2, fm),
        Key::Mon => name(&MONTHS[(f.m - 1) as usize][..3], false),
        Key::Month => name(MONTHS[(f.m - 1) as usize], true),
        Key::Rm => {
            let mut s = apply_case(&roman(f.m), case);
            if !fm {
                while s.chars().count() < 4 {
                    s.push(' ');
                }
            }
            (s, Some(f.m))
        }
        Key::Dd => padded(f.d, 2, fm),
        Key::Ddd => padded(f.doy, 3, fm),
        Key::Dy => name(&DAYS[(f.dow - 1) as usize][..3], false),
        Key::Day => name(DAYS[(f.dow - 1) as usize], true),
        Key::D => padded(f.dow, 1, fm),
        Key::W => padded(f.w, 1, fm),
        Key::Ww => padded(f.ww, 2, fm),
        Key::Iw => padded(f.iso_w, 2, fm),
        Key::Id => padded(f.iso_d, 1, fm),
        Key::Iddd => padded(f.iso_doy, 3, fm),
        Key::Cc => padded(f.cc, 2, fm),
        Key::J => padded(f.jd, 1, fm),
        Key::Q => padded(f.q, 1, fm),
        Key::Hh | Key::Hh12 => padded(if f.hh % 12 == 0 { 12 } else { f.hh % 12 }, 2, fm),
        Key::Hh24 => padded(f.hh, 2, fm),
        Key::Mi => padded(f.mi, 2, fm),
        Key::Ss => padded(f.ss, 2, fm),
        Key::Ms => padded(f.us / 1000, 3, fm),
        Key::Us => padded(f.us, 6, fm),
        Key::Ssss => padded(f.hh * 3600 + f.mi * 60 + f.ss, 1, fm),
        Key::Am => name(if f.hh < 12 { "AM" } else { "PM" }, false),
        Key::Pm => name(if f.hh < 12 { "AM" } else { "PM" }, false),
        Key::AmDot => name(if f.hh < 12 { "A.M." } else { "P.M." }, false),
        Key::PmDot => name(if f.hh < 12 { "A.M." } else { "P.M." }, false),
        // sesja jest UTC: timestamptz podaje „UTC”, timestamp bez strefy – pusty tekst
        Key::Tz => {
            if tz {
                name("UTC", false)
            } else {
                (String::new(), None)
            }
        }
        Key::Of => ("+00".to_string(), None),
        Key::Fm | Key::Th | Key::Fx => (String::new(), None),
        _ => return Err(sql_err("0A000", "numeric format in to_char of a datetime")),
    })
}

pub fn to_char_moment(v: &Value, pattern: &str) -> Result<String> {
    let nodes = tokenize(pattern, false)?;
    let tz = matches!(v, Value::Timestamptz(_));
    let (days, time, time_only) = match v {
        Value::Date(d) => (i64::from(*d), 0, false),
        Value::Timestamp(us) | Value::Timestamptz(us) => (us.div_euclid(DAY), us.rem_euclid(DAY), false),
        Value::Time(us) => (0, *us, true),
        _ => return Err(sql_err("XX000", "to_char of a non-datetime value")),
    };
    let f = fields(days, time);
    let mut out = String::new();
    let mut fm = false;
    let mut last_num: Option<i64> = None;
    for node in nodes {
        match node {
            Node::Lit(s) => {
                out.push_str(&s);
                last_num = None;
            }
            Node::Key(Key::Fm, _) => fm = !fm,
            Node::Key(Key::Th, case) => {
                if let Some(n) = last_num {
                    out.push_str(&apply_case(ordinal(n), case));
                }
            }
            Node::Key(Key::Fx, _) => {}
            Node::Key(k, case) => {
                if time_only && is_date_key(k) {
                    return Err(sql_err("0A000", "date fields in to_char of time are not supported yet"));
                }
                let (text, num) = render_key(k, case, &f, fm, tz)?;
                out.push_str(&text);
                last_num = num;
            }
        }
    }
    Ok(out)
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
    let nodes = tokenize(pattern, true)?;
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

// ---------------------------------------------------------------- to_date / to_timestamp

#[derive(Default)]
struct DateParse {
    y: Option<i64>, m: Option<i64>, d: Option<i64>,
    doy: Option<i64>, jd: Option<i64>,
    iso_y: Option<i64>, iso_w: Option<i64>, iso_d: Option<i64>, iso_doy: Option<i64>,
    cc: Option<i64>, yy: Option<i64>,
    hh: Option<i64>, mi: Option<i64>, ss: Option<i64>, us: Option<i64>,
    pm: Option<bool>, offset: Option<i64>,
}

struct In<'a> {
    rest: &'a str,
    fx: bool,
}

impl<'a> In<'a> {
    fn skip_ws(&mut self) {
        if !self.fx {
            self.rest = self.rest.trim_start_matches([' ', '\t', '\n', '\r']);
        }
    }

    fn digits(&mut self, width: usize, key: &str) -> Result<i64> {
        self.skip_ws();
        // FX dotyczy literałów, nie szerokości pól – cyfry zawsze od 1 do width
        let n = self.rest.bytes().take_while(u8::is_ascii_digit).count();
        let take = n.min(width).max(1);
        if n < take {
            return Err(sql_err("22007", format!("invalid value \"{}\" for \"{key}\"", self.rest)));
        }
        let (d, rest) = self.rest.split_at(take);
        self.rest = rest;
        d.parse().map_err(|_| sql_err("22007", format!("invalid value \"{d}\" for \"{key}\"")))
    }

    fn letters(&mut self, key: &str) -> Result<&'a str> {
        self.skip_ws();
        let n = self.rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
        if n == 0 {
            return Err(sql_err("22007", format!("invalid value \"{}\" for \"{key}\"", self.rest)));
        }
        let (s, rest) = self.rest.split_at(n);
        self.rest = rest;
        Ok(s)
    }

    fn literal(&mut self, want: &str) -> Result<()> {
        for w in want.chars() {
            if self.fx {
                match self.rest.chars().next() {
                    Some(c) if c == w => self.rest = &self.rest[c.len_utf8()..],
                    _ => return Err(sql_err("22007", format!("invalid value \"{}\" for \"{want}\"", self.rest))),
                }
            } else if w.is_whitespace() {
                self.rest = self.rest.trim_start_matches([' ', '\t', '\n', '\r']);
            } else if w.is_ascii_punctuation() {
                // interpunkcja we wzorcu pasuje do dowolnej interpunkcji w wejściu (może jej nie być)
                if self.rest.chars().next().is_some_and(|c| c.is_ascii_punctuation()) {
                    let c = self.rest.chars().next().unwrap();
                    self.rest = &self.rest[c.len_utf8()..];
                }
            } else {
                match self.rest.chars().next() {
                    Some(c) if c.eq_ignore_ascii_case(&w) => self.rest = &self.rest[c.len_utf8()..],
                    _ => return Err(sql_err("22007", format!("invalid value \"{}\" for \"{want}\"", self.rest))),
                }
            }
        }
        Ok(())
    }
}

fn month_by_name(s: &str) -> Option<i64> {
    if s.len() < 3 {
        return None;
    }
    MONTHS.iter().position(|m| m.len() >= s.len() && m[..s.len()].eq_ignore_ascii_case(s)).map(|i| i as i64 + 1)
}

fn roman_parse(s: &str) -> Option<i64> {
    let s = s.to_ascii_uppercase();
    let mut total = 0i64;
    let mut prev = 0i64;
    for c in s.chars().rev() {
        let v = match c { 'I' => 1, 'V' => 5, 'X' => 10, 'L' => 50, 'C' => 100, 'D' => 500, 'M' => 1000, _ => return None };
        total += if v < prev { -v } else { v };
        prev = prev.max(v);
    }
    Some(total)
}

fn parse_fields(input: &str, pattern: &str, year: i64) -> Result<DateParse> {
    let nodes = tokenize(pattern, false)?;
    let mut p = DateParse::default();
    let mut in_ = In { rest: input.trim(), fx: false };
    for node in &nodes {
        let Node::Key(k, _) = node else {
            if let Node::Lit(s) = node {
                in_.literal(s)?;
            }
            continue;
        };
        let key = format!("{k:?}").to_uppercase();
        match k {
            Key::Fm => {}
            Key::Fx => in_.fx = true,
            Key::Th => {
                // przyrostek porządkowy (1st) – pomijamy litery
                let n = in_.rest.bytes().take_while(|b| b.is_ascii_alphabetic()).count().min(2);
                in_.rest = &in_.rest[n..];
            }
            Key::Yyyy => p.y = Some(in_.digits(4, "YYYY")?),
            Key::Ycomma => {
                in_.skip_ws();
                let n = in_.rest.bytes().take_while(u8::is_ascii_digit).count().min(4);
                if n == 0 {
                    return Err(sql_err("22007", format!("invalid value \"{}\" for \"Y,YYY\"", in_.rest)));
                }
                let (d, rest) = in_.rest.split_at(n);
                let mut y: i64 = d.parse().unwrap();
                in_.rest = rest;
                if in_.rest.starts_with(',') {
                    in_.rest = &in_.rest[1..];
                    y = y * 1000 + in_.digits(3, "Y,YYY")?;
                }
                p.y = Some(y);
            }
            Key::Yyy => p.y = Some(2000 + in_.digits(3, "YYY")?),
            Key::Yy => p.yy = Some(in_.digits(2, "YY")?),
            Key::Iyyy => p.iso_y = Some(in_.digits(4, "IYYY")?),
            Key::Iy => p.iso_y = Some(2000 + in_.digits(2, "IY")?),
            Key::Y => p.y = Some(year.div_euclid(10) * 10 + in_.digits(1, "Y")?),
            Key::I => p.iso_y = Some(year.div_euclid(10) * 10 + in_.digits(1, "I")?),
            Key::Mm => {
                let m = in_.digits(2, "MM")?;
                // PostgreSQL: miesiąc 0 przechodzi na styczeń
                let m = if m == 0 { 1 } else { m };
                if !(1..=12).contains(&m) {
                    return Err(sql_err("22008", format!("date/time field value out of range: \"{m}\"")));
                }
                p.m = Some(m);
            }
            Key::Mon | Key::Month => {
                let s = in_.letters("MON")?;
                p.m = Some(month_by_name(s).ok_or_else(|| sql_err("22007", format!("invalid value \"{s}\" for \"MON\"")))?);
            }
            Key::Rm => {
                let s = in_.letters("RM")?;
                let m = roman_parse(s).filter(|m| (1..=12).contains(m)).ok_or_else(|| sql_err("22007", format!("invalid value \"{s}\" for \"RM\"")))?;
                p.m = Some(m);
            }
            Key::Dd => p.d = Some(in_.digits(2, "DD")?),
            Key::Ddd => p.doy = Some(in_.digits(3, "DDD")?),
            Key::D => { in_.digits(1, "D")?; }
            Key::Dy | Key::Day => { in_.letters("DY")?; }
            Key::W => { in_.digits(1, "W")?; }
            Key::Ww => { in_.digits(2, "WW")?; }
            Key::Iw => p.iso_w = Some(in_.digits(2, "IW")?),
            Key::Id => p.iso_d = Some(in_.digits(1, "ID")?),
            Key::Iddd => p.iso_doy = Some(in_.digits(3, "IDDD")?),
            Key::Cc => p.cc = Some(in_.digits(2, "CC")?),
            Key::J => p.jd = Some(in_.digits(7, "J")?),
            Key::Q => { in_.digits(1, "Q")?; }
            Key::Hh | Key::Hh12 => p.hh = Some(in_.digits(2, "HH")?),
            Key::Hh24 => p.hh = Some(in_.digits(2, "HH24")?),
            Key::Mi => p.mi = Some(in_.digits(2, "MI")?),
            Key::Ss => p.ss = Some(in_.digits(2, "SS")?),
            Key::Ms => p.us = Some(in_.digits(3, "MS")? * 1000),
            Key::Us => p.us = Some(in_.digits(6, "US")?),
            Key::Ssss => {
                let s = in_.digits(5, "SSSS")?;
                p.hh = Some(s / 3600);
                p.mi = Some(s / 60 % 60);
                p.ss = Some(s % 60);
            }
            Key::Am | Key::Pm | Key::AmDot | Key::PmDot => {
                in_.skip_ws();
                let n = in_.rest.bytes().take_while(|b| b.is_ascii_alphabetic() || *b == b'.').count();
                let (s, rest) = in_.rest.split_at(n);
                let bare: String = s.chars().filter(|c| *c != '.').collect();
                let pm = if bare.eq_ignore_ascii_case("AM") {
                    false
                } else if bare.eq_ignore_ascii_case("PM") {
                    true
                } else {
                    return Err(sql_err("22007", format!("invalid value \"{s}\" for \"AM/PM\"")));
                };
                in_.rest = rest;
                p.pm = Some(pm);
            }
            Key::Tz => {
                let s = in_.letters("TZ")?;
                if !s.eq_ignore_ascii_case("UTC") && !s.eq_ignore_ascii_case("GMT") {
                    return Err(sql_err("0A000", format!("time zone \"{s}\" is not supported (the session time zone is UTC)")));
                }
                p.offset = Some(0);
            }
            Key::Of => {
                in_.skip_ws();
                let sign = match in_.rest.chars().next() {
                    Some('+') => 1,
                    Some('-') => -1,
                    _ => return Err(sql_err("22007", format!("invalid value \"{}\" for \"OF\"", in_.rest))),
                };
                in_.rest = &in_.rest[1..];
                let h = in_.digits(2, "OF")?;
                let m = if in_.rest.starts_with(':') {
                    in_.rest = &in_.rest[1..];
                    in_.digits(2, "OF")?
                } else if in_.rest.bytes().take_while(u8::is_ascii_digit).count() >= 2 {
                    in_.digits(2, "OF")?
                } else {
                    0
                };
                if h > 15 || m > 59 {
                    return Err(sql_err("22008", "time zone displacement out of range"));
                }
                p.offset = Some(sign * (h * 60 + m) * 60_000_000);
            }
            _ => return Err(sql_err("0A000", format!("numeric format key {key} in a datetime pattern"))),
        }
    }
    // PostgreSQL ignoruje nadmiarowe wejście po wyczerpaniu wzorca
    Ok(p)
}

fn assemble_days(p: &DateParse) -> Result<i64> {
    let days = if let Some(jd) = p.jd {
        jd - 2_440_588
    } else if p.iso_w.is_some() || p.iso_d.is_some() {
        let Some(y) = p.iso_y.or(p.y) else {
            return Err(sql_err("22008", "date/time field value out of range: year 0 (BC) is not supported"));
        };
        let w = p.iso_w.unwrap_or(1);
        let d = p.iso_d.unwrap_or(1);
        if !(1..=53).contains(&w) || !(1..=7).contains(&d) {
            return Err(sql_err("22008", "date/time field value out of range"));
        }
        let jan4 = days_from_civil(y, 1, 4);
        let start = jan4 - ((jan4 + 3).rem_euclid(7));
        start + (w - 1) * 7 + (d - 1)
    } else if let Some(doy) = p.iso_doy {
        if !(1..=371).contains(&doy) {
            return Err(sql_err("22008", "date/time field value out of range"));
        }
        let y = p.iso_y.or(p.y).unwrap_or(1);
        let jan4 = days_from_civil(y, 1, 4);
        let start = jan4 - ((jan4 + 3).rem_euclid(7));
        start + doy - 1
    } else {
        // bez roku PostgreSQL daje rok 0 (1 BC) – Jadeite nie ma lat BC
        if p.y.is_none() && p.iso_y.is_none() && p.yy.is_none() {
            return Err(sql_err("22008", "date/time field value out of range: year 0 (BC) is not supported"));
        }
        let mut y = p.y.or(p.iso_y).unwrap_or(1);
        if let Some(yy) = p.yy {
            let base = match p.cc {
                Some(cc) => (cc - 1) * 100,
                None => if yy > 69 { 1900 } else { 2000 }, // PostgreSQL: 00–69 → 2000–2069, 70–99 → 1970–1999
            };
            y = base + yy;
        }
        let m = p.m.unwrap_or(1);
        let d = p.d.unwrap_or(1);
        if let Some(doy) = p.doy {
            let max_doy = if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 { 366 } else { 365 };
            if !(1..=max_doy).contains(&doy) {
                return Err(sql_err("22008", format!("date/time field value out of range: \"{doy}\"")));
            }
            days_from_civil(y, 1, 1) + doy - 1
        } else {
            if !(1..=12).contains(&m) {
                return Err(sql_err("22008", format!("date/time field value out of range: \"{m}\"")));
            }
            let dim = days_in_month(y, m);
            if d < 1 || d > dim {
                return Err(sql_err("22008", format!("date/time field value out of range: \"{d}\"")));
            }
            days_from_civil(y, m, d)
        }
    };
    Ok(days)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 { 29 } else { 28 },
    }
}

fn assemble_time(p: &DateParse) -> Result<i64> {
    let mut hh = p.hh.unwrap_or(0);
    let mi = p.mi.unwrap_or(0);
    let ss = p.ss.unwrap_or(0);
    let us = p.us.unwrap_or(0);
    if let Some(pm) = p.pm {
        if !(1..=12).contains(&hh) {
            return Err(sql_err("22008", "hour is invalid for the 12-hour clock"));
        }
        if pm && hh < 12 {
            hh += 12;
        } else if !pm && hh == 12 {
            hh = 0;
        }
    }
    if hh > 24 || mi > 59 || ss > 60 || us > 999_999 {
        return Err(sql_err("22008", "date/time field value out of range"));
    }
    let total = ((hh * 60 + mi) * 60 + ss) * 1_000_000 + us;
    if total > DAY {
        return Err(sql_err("22008", "date/time field value out of range"));
    }
    Ok(total)
}

pub fn to_date(input: &str, pattern: &str, year: i64) -> Result<i32> {
    let p = parse_fields(input, pattern, year)?;
    let days = assemble_days(&p)?;
    super::datetime::check_date(days)
}

pub fn to_timestamp(input: &str, pattern: &str, year: i64) -> Result<i64> {
    let p = parse_fields(input, pattern, year)?;
    let days = i64::from(super::datetime::check_date(assemble_days(&p)?)?);
    let time = assemble_time(&p)?;
    let utc = days
        .checked_mul(DAY)
        .and_then(|d| d.checked_add(time))
        .and_then(|l| l.checked_sub(p.offset.unwrap_or(0)))
        .ok_or_else(|| sql_err("22008", "timestamp out of range"))?;
    super::datetime::check_timestamp(utc)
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
fn piece(v: &Value) -> String {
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
    fn calendar_fields() {
        // 2024-02-29: czwartek, 60. dzień roku, ISO tydzień 9
        let days = days_from_civil(2024, 2, 29);
        let f = fields(days, 0);
        assert_eq!((f.y, f.m, f.d, f.dow, f.doy), (2024, 2, 29, 5, 60));
        assert_eq!((f.iso_y, f.iso_w, f.iso_d), (2024, 9, 4));
        assert_eq!(f.jd, 2_460_370);
        // 2021-01-01 należy do ISO 2020-W53
        let f = fields(days_from_civil(2021, 1, 1), 0);
        assert_eq!((f.iso_y, f.iso_w, f.iso_d), (2020, 53, 5));
        assert_eq!(ordinal(1), "st");
        assert_eq!(ordinal(11), "th");
        assert_eq!(ordinal(22), "nd");
        assert_eq!(ordinal(113), "th");
        assert_eq!(roman(2024), "MMXXIV");
    }

    #[test]
    fn roman_roundtrip() {
        for n in 1..=3999 {
            assert_eq!(roman_parse(&roman(n)), Some(n), "{n}");
        }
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
