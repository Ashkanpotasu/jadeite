//! `to_date` i `to_timestamp`: czytanie tekstu według wzorca, jak w PostgreSQL.
//!
//! Reguły, które łatwo pomylić: pole liczbowe bierze tyle cyfr, ile ma wzorzec, tylko gdy zaraz za nim stoi następne pole liczbowe;
//! inaczej bierze wszystkie. Tekst krótszy niż wzorzec nie jest błędem (brakujące pola zostają domyślne), a nadmiarowy jest pomijany.
//! Pole równe 0 znaczy „nie podano” (`2024-00-10` to styczeń).

use super::super::datetime::{DAY, check_date, check_timestamp, civil_from_days, days_from_civil, round_us};
use super::super::zone::{self, Zone};
use super::super::interval::days_in_month;
use super::pattern::{Key, Node, parse};
use super::{DAYS, MONTHS, roman};
use crate::error::{Error, Result, sql_err};

/// Wartości pól; 0 = nie podano.
#[derive(Default)]
struct Parsed {
    year: i64,
    /// Ile ostatnich cyfr roku podaje wzorzec (`YY` = 2); stulecie (`CC`) liczy się tylko przy jednej lub dwóch.
    year_digits: usize,
    century: i64,
    month: i64,
    day: i64,
    year_day: i64,
    /// Dzień tygodnia, 1 = niedziela.
    week_day: i64,
    week: i64,
    month_week: i64,
    julian: i64,
    hour: i64,
    min: i64,
    sec: i64,
    day_seconds: i64,
    millis: i64,
    micros: i64,
    /// Precyzja z `FF1`–`FF6`: wynik jest do niej zaokrąglany.
    precision: Option<u8>,
    pm: i64,
    bc: i64,
    clock12: bool,
    /// Kalendarz pól daty: zwykły (`false`) albo tygodni ISO (`true`); nie wolno ich mieszać.
    iso: Option<bool>,
    zone_sign: i64,
    zone_hour: i64,
    zone_min: i64,
    /// Strefa ze skrótu; liczy się, gdy nie ma `zone_sign`. Bez obu obowiązuje strefa sesji.
    zone: Option<Zone>,
}

/// Wpisuje pole; dwie różne wartości tego samego pola to błąd.
fn set(field: &mut i64, value: i64, word: &str) -> Result<()> {
    if *field != 0 && *field != value {
        return Err(sql_err("22007", format!("conflicting values for \"{word}\" field in formatting string"))
            .with_detail("This value contradicts a previous setting for the same field type."));
    }
    *field = value;
    Ok(())
}

fn out_of_range(input: &str) -> Error {
    sql_err("22008", format!("date/time field value out of range: \"{input}\""))
}

/// Tekst wejściowy i miejsce czytania. Działa na bajtach, bo pola to zawsze ASCII.
struct Input<'a> {
    s: &'a [u8],
    at: usize,
}

impl Input<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.at).copied()
    }

    /// Pomija białe znaki; zwraca ich liczbę.
    fn spaces(&mut self) -> i64 {
        let start = self.at;
        while self.peek().is_some_and(is_space) {
            self.at += 1;
        }
        (self.at - start) as i64
    }

    /// Pomija jeden znak (UTF-8).
    fn skip_char(&mut self) {
        self.at += usize::from(self.at < self.s.len());
        while self.peek().is_some_and(|b| b & 0xC0 == 0x80) {
            self.at += 1;
        }
    }

    fn invalid(&self, word: &str) -> Error {
        let rest = String::from_utf8_lossy(&self.s[self.at..]);
        sql_err("22007", format!("invalid value \"{}\" for \"{word}\"", rest.split_whitespace().next().unwrap_or_default()))
    }

    /// Liczba ze znakiem: wszystkie cyfry (`all`) albo dokładnie `width` znaków. Zwraca też liczbę przeczytanych znaków.
    fn int(&mut self, width: usize, all: bool, word: &str) -> Result<(i64, usize)> {
        let start = self.at;
        self.spaces();
        let text = &self.s[self.at..];
        if !all && text.len() < width {
            return Err(sql_err("22007", format!("source string too short for \"{word}\" formatting field"))
                .with_detail(format!("Field requires {width} characters, but only {} remain.", text.len()))
                .with_hint("If your source string is not fixed-width, try using the \"FM\" modifier."));
        }
        let text = if all { text } else { &text[..width] };
        let sign = usize::from(matches!(text.first(), Some(b'+' | b'-')));
        let digits = text[sign..].iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return Err(self.invalid(word).with_detail("Value must be an integer."));
        }
        if !all && sign + digits < width {
            return Err(self.invalid(word)
                .with_detail(format!("Field requires {width} characters, but only {} could be parsed.", sign + digits))
                .with_hint("If your source string is not fixed-width, try using the \"FM\" modifier."));
        }
        let n = text[sign..sign + digits].iter().fold(0i64, |n, d| n.saturating_mul(10).saturating_add(i64::from(d - b'0')));
        let n = if text[0] == b'-' { -n } else { n };
        if i32::try_from(n).is_err() {
            return Err(sql_err("22008", format!("value for \"{word}\" in source string is out of range"))
                .with_detail(format!("Value must be in the range {} to {}.", i32::MIN, i32::MAX)));
        }
        self.at += sign + digits;
        Ok((n, self.at - start))
    }

    /// Pierwsza nazwa z listy, którą zaczyna się tekst (bez względu na wielkość liter); zwraca jej numer.
    fn name<S: AsRef<str>>(&mut self, names: impl IntoIterator<Item = S>, word: &str) -> Result<i64> {
        for (i, name) in names.into_iter().enumerate() {
            let name = name.as_ref().as_bytes();
            if self.s[self.at..].get(..name.len()).is_some_and(|t| t.eq_ignore_ascii_case(name)) {
                self.at += name.len();
                return Ok(i as i64);
            }
        }
        Err(self.invalid(word).with_detail("The given value did not match any of the allowed values for this field."))
    }
}

/// Jak `isspace` w C (razem z tabulatorem pionowym).
fn is_space(b: u8) -> bool {
    b.is_ascii_whitespace() || b == 0x0B
}

/// Czy za polem `i` na pewno nie ma cyfry – wtedy pole liczbowe bierze wszystkie cyfry.
fn ends_number(nodes: &[Node], i: usize) -> bool {
    if matches!(&nodes[i], Node::Key(k) if k.th.is_some()) {
        return true;
    }
    match nodes.get(i + 1) {
        None => true,
        Some(Node::Key(k)) => !k.is_number(),
        Some(Node::Lit { c, .. }) => !c.is_ascii_digit(),
    }
}

/// Lata 0–69 to 2000–2069, 70–99 to 1970–1999, 100–519 to 2100–2519, 520–999 to 1520–1999.
fn full_year(y: i64) -> i64 {
    match y {
        ..70 | 100..520 => y + 2000,
        70..100 => y + 1900,
        520..1000 => y + 1000,
        _ => y,
    }
}

/// `strict` = tryb standardowy z `jsonpath`: odstępy i znaki muszą się zgadzać dokładnie, a tekst i wzorzec skończyć się razem.
fn read(input: &str, nodes: &[Node], strict: bool) -> Result<Parsed> {
    let mut p = Parsed::default();
    let mut s = Input { s: input.as_bytes(), at: 0 };
    let mut exact = strict; // FX: bez pomijania odstępów
    let mut extra = 0; // znaki pominięte ponad to, co jest we wzorcu
    for (i, node) in nodes.iter().enumerate() {
        if s.peek().is_none() {
            if strict {
                return Err(sql_err("22007", "input string is too short for datetime format"));
            }
            break;
        }
        let starts_exact = matches!(node, Node::Key(k) if k.word == "FX");
        if !exact && !starts_exact && (i == 0 || matches!(node, Node::Key(_))) {
            extra += s.spaces();
        }
        match node {
            Node::Lit { c, quoted } if strict => {
                if !s.s[s.at..].starts_with(c.encode_utf8(&mut [0; 4]).as_bytes()) {
                    let what = if *quoted { "character" } else { "separator" };
                    return Err(sql_err("22007", format!("unmatched format {what} \"{c}\"")));
                }
                s.at += c.len_utf8();
            }
            // w trybie FX każdy znak wzorca zużywa jeden znak tekstu, jaki by nie był
            Node::Lit { .. } if exact => s.skip_char(),
            // odstęp lub znak przestankowy pasuje do dowolnego takiego znaku albo do niczego
            Node::Lit { c, quoted: false } if c.is_ascii_punctuation() || u8::try_from(*c).is_ok_and(is_space) => {
                extra -= 1;
                if s.peek().is_some_and(|b| is_space(b) || b.is_ascii_punctuation()) {
                    s.at += 1;
                    extra += 1;
                }
            }
            // zwykły znak pomija jeden znak tekstu, chyba że pominęliśmy już coś nadmiarowego
            Node::Lit { .. } if extra > 0 => extra -= 1,
            Node::Lit { .. } => s.skip_char(),
            Node::Key(key) => {
                exact |= starts_exact;
                field(&mut p, &mut s, key, ends_number(nodes, i), extra)?;
                if key.th.is_some() && key.is_number() && key.word != "TZM" {
                    s.skip_char();
                    s.skip_char();
                }
                if !exact {
                    extra = s.spaces();
                }
            }
        }
    }
    if strict {
        s.spaces();
        if s.peek().is_some() {
            return Err(sql_err("22007", "trailing characters remain in input string after datetime format"));
        }
    }
    Ok(p)
}

fn field(p: &mut Parsed, s: &mut Input, key: &Key, last: bool, extra: i64) -> Result<()> {
    let word = key.word;
    let all = key.fm || last;
    let iso = match word {
        "IYYY" | "IYY" | "IY" | "I" | "IW" | "ID" | "IDDD" => Some(true),
        "Y,YYY" | "YYYY" | "YYY" | "YY" | "Y" | "MONTH" | "MON" | "MM" | "RM" | "DDD" | "DD" | "D" | "WW" | "W" => Some(false),
        _ => None,
    };
    if iso.is_some() && *p.iso.get_or_insert(iso == Some(true)) != (iso == Some(true)) {
        return Err(sql_err("22007", "invalid combination of date conventions")
            .with_hint("Do not mix Gregorian and ISO week date conventions in a formatting template."));
    }
    // znak strefy mógł zostać wzięty za separator (`05 -03` z wzorcem `SS TZH`)
    let zone_sign = |s: &mut Input| match s.peek() {
        Some(b'-') => { s.at += 1; -1 }
        Some(b'+' | b' ') => { s.at += 1; 1 }
        _ if extra > 0 && s.at > 0 && s.s[s.at - 1] == b'-' => -1,
        _ => 1,
    };
    // ułamek: `5` to pół sekundy, więc krótszy zapis dopełniamy zerami z prawej
    let scale = |len: usize, digits: usize| 10i64.pow(digits.saturating_sub(len) as u32);
    match word {
        "AM" | "PM" | "A.M." | "P.M." => {
            let names = if word.len() == 2 { ["AM", "PM"] } else { ["A.M.", "P.M."] };
            set(&mut p.pm, s.name(names, word)?, word)?;
            p.clock12 = true;
        }
        "AD" | "BC" => set(&mut p.bc, s.name(["AD", "BC"], word)?, word)?,
        "A.D." | "B.C." => set(&mut p.bc, s.name(["A.D.", "B.C."], word)?, word)?,
        "HH" | "HH12" => {
            set(&mut p.hour, s.int(2, all, word)?.0, word)?;
            p.clock12 = true;
        }
        "HH24" => set(&mut p.hour, s.int(2, all, word)?.0, word)?,
        "MI" => set(&mut p.min, s.int(2, all, word)?.0, word)?,
        "SS" => set(&mut p.sec, s.int(2, all, word)?.0, word)?,
        "SSSS" | "SSSSS" => set(&mut p.day_seconds, s.int(word.len(), all, word)?.0, word)?,
        "MS" => {
            let (n, len) = s.int(3, all, word)?;
            set(&mut p.millis, n, word)?;
            p.millis *= scale(len, 3);
        }
        "US" | "FF1" | "FF2" | "FF3" | "FF4" | "FF5" | "FF6" => {
            let digits = word.strip_prefix("FF").map(|d| d.as_bytes()[0] - b'0');
            p.precision = digits.or(p.precision);
            let (n, len) = s.int(usize::from(digits.unwrap_or(6)), all, word)?;
            set(&mut p.micros, n, word)?;
            p.micros *= scale(len, 6);
        }
        "TZ" if s.peek().is_some_and(|b| b.is_ascii_alphabetic()) => {
            // najdłuższy znany skrót na początku tekstu
            let letters = s.s[s.at..].iter().take(10).take_while(|b| b.is_ascii_alphabetic()).count();
            let found = (1..=letters).rev().find_map(|n| {
                let name = std::str::from_utf8(&s.s[s.at..s.at + n]).ok()?;
                Some((n, zone::abbreviation(name)?))
            });
            let Some((n, zone)) = found else {
                return Err(s.invalid(word).with_detail("Time zone abbreviation is not recognized."));
            };
            p.zone = Some(zone);
            p.zone_sign = 0;
            s.at += n;
        }
        "TZ" | "OF" => {
            p.zone_sign = zone_sign(s);
            set(&mut p.zone_hour, s.int(2, all, word)?.0, word)?;
            if s.peek() == Some(b':') {
                s.at += 1;
                set(&mut p.zone_min, s.int(2, all, word)?.0, word)?;
            }
        }
        "TZH" => {
            p.zone_sign = zone_sign(s);
            set(&mut p.zone_hour, s.int(2, all, word)?.0, word)?;
        }
        "TZM" => {
            p.zone_sign = if p.zone_sign == 0 { 1 } else { p.zone_sign };
            set(&mut p.zone_min, s.int(2, all, word)?.0, word)?;
        }
        "MONTH" => set(&mut p.month, s.name(MONTHS, word)? + 1, word)?,
        "MON" => set(&mut p.month, s.name(MONTHS.map(|m| &m[..3]), word)? + 1, word)?,
        // od XII w dół, żeby `VIII` nie skończyło się na `V`
        "RM" => set(&mut p.month, 12 - s.name((1..=12).rev().map(roman), word)?, word)?,
        "MM" => set(&mut p.month, s.int(2, all, word)?.0, word)?,
        "DAY" => set(&mut p.week_day, s.name(DAYS, word)? + 1, word)?,
        "DY" => set(&mut p.week_day, s.name(DAYS.map(|d| &d[..3]), word)? + 1, word)?,
        "D" => set(&mut p.week_day, s.int(1, all, word)?.0, word)?,
        "ID" => {
            let n = s.int(1, all, word)?.0;
            set(&mut p.week_day, if n + 1 > 7 { 1 } else { n + 1 }, word)?;
        }
        "DDD" | "IDDD" => set(&mut p.year_day, s.int(3, all, word)?.0, word)?,
        "DD" => set(&mut p.day, s.int(2, all, word)?.0, word)?,
        "WW" | "IW" => set(&mut p.week, s.int(2, all, word)?.0, word)?,
        "W" => set(&mut p.month_week, s.int(1, all, word)?.0, word)?,
        // kwartał jest czytany i pomijany: nie wiadomo, który jego dzień wziąć
        "Q" => { s.int(1, all, word)?; }
        "CC" => set(&mut p.century, s.int(2, all, word)?.0, word)?,
        "J" => set(&mut p.julian, s.int(1, all, word)?.0, word)?,
        "Y,YYY" => {
            let (thousands, _) = s.int(4, true, word)?;
            if s.peek() != Some(b',') {
                return Err(s.invalid(word));
            }
            s.at += 1;
            let digits = s.s[s.at..].iter().take(3).take_while(|b| b.is_ascii_digit()).count();
            let (rest, _) = s.int(digits, false, word)?;
            set(&mut p.year, thousands * 1000 + rest, word)?;
            p.year_digits = 4;
        }
        "YYYY" | "IYYY" => {
            set(&mut p.year, s.int(4, all, word)?.0, word)?;
            p.year_digits = 4;
        }
        "YYY" | "IYY" | "YY" | "IY" | "Y" | "I" => {
            let (n, len) = s.int(word.len(), all, word)?;
            set(&mut p.year, n, word)?;
            if len < 4 {
                p.year = full_year(n);
            }
            p.year_digits = word.len();
        }
        _ => {} // FX
    }
    Ok(())
}

/// Poniedziałek pierwszego tygodnia ISO, w dniach od 1970 roku.
fn iso_start(year: i64) -> i64 {
    let jan4 = days_from_civil(year, 1, 4);
    jan4 - (jan4 + 3).rem_euclid(7)
}

/// Data (dni od 1970) i czas doby (mikrosekundy). Bez `dated` pola daty się nie liczą, a data to początek roku 0, jak w PostgreSQL.
fn assemble(p: &Parsed, input: &str, dated: bool) -> Result<(i32, i64)> {
    let (mut hour, mut min, mut sec) = (p.day_seconds / 3600, p.day_seconds / 60 % 60, p.day_seconds % 60);
    for (field, value) in [(&mut hour, p.hour), (&mut min, p.min), (&mut sec, p.sec)] {
        if value != 0 {
            *field = value;
        }
    }
    if p.clock12 {
        if !(1..=12).contains(&hour) {
            return Err(sql_err("22007", format!("hour \"{hour}\" is invalid for the 12-hour clock"))
                .with_hint("Use the 24-hour clock, or give an hour between 1 and 12."));
        }
        hour = hour % 12 + 12 * p.pm;
    }
    let days = if dated { date(p, input)? } else { days_from_civil(0, 1, 1) as i32 };
    let micros = p.millis * 1000 + p.micros;
    if !(0..24).contains(&hour) || !(0..60).contains(&min) || !(0..60).contains(&sec) || !(0..1_000_000).contains(&micros) {
        return Err(out_of_range(input));
    }
    if p.zone_sign != 0 && !((0..=15).contains(&p.zone_hour) && (0..60).contains(&p.zone_min)) {
        return Err(sql_err("22009", format!("time zone displacement out of range: \"{input}\"")));
    }
    Ok((days, ((hour * 60 + min) * 60 + sec) * 1_000_000 + micros))
}

/// Data z pól, w dniach od 1970 roku.
fn date(p: &Parsed, input: &str) -> Result<i32> {
    let mut year = match (p.year, p.century) {
        (0, 0) => 0,
        (0, c) => (c - 1) * 100 + 1, // sam wiek: jego pierwszy rok
        // wiek XXI to lata 2001–2100
        (y, c) if c != 0 && p.year_digits <= 2 => if y % 100 == 0 { c * 100 } else { (c - 1) * 100 + y % 100 },
        (y, _) => y,
    };
    let no_year = year == 0;
    let (mut month, mut day) = (1, 1);
    if p.julian != 0 {
        (year, month, day) = civil_from_days(p.julian - 2_440_588);
    }
    let iso = p.iso == Some(true);
    let mut year_day = p.year_day;
    if p.week != 0 && iso {
        let week_day = if p.week_day == 0 { 0 } else { (p.week_day + 5).rem_euclid(7) }; // od poniedziałku
        (year, month, day) = civil_from_days(iso_start(year) + (p.week - 1) * 7 + week_day);
    } else if p.week != 0 {
        year_day = (p.week - 1) * 7 + 1;
    }
    if p.month_week != 0 {
        day = (p.month_week - 1) * 7 + 1;
    }
    if p.day != 0 && p.month_week == 0 {
        day = p.day;
    }
    if p.month != 0 {
        month = p.month;
    }
    if year_day != 0 && (month <= 1 || day <= 1) {
        if no_year && p.julian == 0 && p.bc == 0 {
            return Err(sql_err("22007", "cannot calculate day of year without year information"));
        }
        if iso {
            (year, month, day) = civil_from_days(iso_start(year) + year_day - 1);
        } else {
            let leap = days_in_month(year, 2) == 29;
            if !(1..=365 + i64::from(leap)).contains(&year_day) {
                return Err(out_of_range(input));
            }
            let (_, m, d) = civil_from_days(days_from_civil(year, 1, 1) + year_day - 1);
            month = if month <= 1 { m } else { month };
            day = if day <= 1 { d } else { day };
        }
    }
    if !(1..=12).contains(&month) || !(1..=days_in_month(year, month)).contains(&day) {
        return Err(out_of_range(input));
    }
    // bez roku PostgreSQL bierze rok 0, czyli 1 p.n.e.; Jadeite nie ma lat przed naszą erą
    if year <= 0 || p.bc != 0 {
        return Err(sql_err("22008", "date/time field value out of range: BC years are not supported"));
    }

    check_date(days_from_civil(year, month, day))
}

pub fn to_date(input: &str, pattern: &str) -> Result<i32> {
    Ok(assemble(&read(input, &parse(pattern), false)?, input, true)?.0)
}

pub fn to_timestamp(input: &str, pattern: &str) -> Result<i64> {
    let p = read(input, &parse(pattern), false)?;
    let (days, time) = assemble(&p, input, true)?;
    let local = i64::from(days) * DAY + time;
    let us = match (p.zone_sign, &p.zone) {
        (0, Some(zone)) => zone.to_utc(local),
        (0, None) => zone::to_utc(local),
        (sign, _) => local - sign * (p.zone_hour * 60 + p.zone_min) * 60_000_000,
    };
    check_timestamp(p.precision.map_or(us, |digits| round_us(us, digits)))
}

/// Data albo czas z `jsonpath`; przesunięcie strefy w sekundach na wschód od UTC, czas w mikrosekundach.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Moment {
    /// Dni od 1970 roku.
    Date(i32),
    Time(i64),
    /// Czas na zegarze i przesunięcie.
    TimeTz(i64, i64),
    Timestamp(i64),
    /// Chwila w UTC i przesunięcie, z którym ją podano.
    TimestampTz(i64, i64),
}

/// Wzorzec w trybie standardowym (`.datetime("...")` w `jsonpath`). O typie wyniku decyduje to, jakie pola ma wzorzec.
pub struct Template {
    nodes: Vec<Node>,
    dated: bool,
    timed: bool,
    zoned: bool,
}

impl Template {
    /// Poza cudzysłowem wolno użyć tylko znaków `-./,':; `.
    pub fn standard(pattern: &str) -> Result<Template> {
        let mut t = Template { nodes: parse(pattern), dated: false, timed: false, zoned: false };
        for node in &t.nodes {
            match node {
                Node::Lit { c, quoted: false } if !"-./,':; ".contains(*c) => {
                    return Err(sql_err("22007", format!("invalid datetime format separator: \"{c}\"")));
                }
                Node::Lit { .. } => {}
                Node::Key(key) => match key.word {
                    "FX" => {}
                    "TZ" | "TZH" | "TZM" | "OF" => t.zoned = true,
                    "AM" | "PM" | "A.M." | "P.M." | "HH" | "HH12" | "HH24" | "MI" | "SS" | "MS" | "US" | "SSSS" | "SSSSS" | "FF1" | "FF2" | "FF3"
                    | "FF4" | "FF5" | "FF6" => t.timed = true,
                    _ => t.dated = true,
                },
            }
        }
        Ok(t)
    }

    pub fn read(&self, input: &str) -> Result<Moment> {
        let p = read(input, &self.nodes, true)?;
        let (days, time) = assemble(&p, input, self.dated)?;
        let local = i64::from(days) * DAY + time;
        let offset = match (p.zone_sign, &p.zone) {
            (0, Some(zone)) => (local - zone.to_utc(local)) / 1_000_000,
            (sign, _) => sign * (p.zone_hour * 60 + p.zone_min) * 60,
        };
        let round = |us: i64| p.precision.map_or(us, |digits| round_us(us, digits));
        Ok(match (self.dated, self.timed, self.zoned) {
            (true, true, true) => Moment::TimestampTz(check_timestamp(round(local - offset * 1_000_000))?, offset),
            (true, true, false) => Moment::Timestamp(check_timestamp(round(local))?),
            (true, false, false) => Moment::Date(days),
            (false, true, true) => Moment::TimeTz(round(time), offset),
            (false, true, false) => Moment::Time(round(time)),
            (true, false, true) => return Err(sql_err("22007", "datetime format is zoned but not timed")),
            (false, false, _) => return Err(sql_err("22007", "datetime format is not dated and not timed")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::pattern::WORDS;
    use super::super::to_char_moment;
    use super::*;
    use crate::sql::types::Value;

    /// Prosty generator deterministyczny (xorshift).
    fn next(seed: &mut u64, n: usize) -> usize {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed % n as u64) as usize
    }

    #[test]
    fn random_input_never_panics() {
        const PIECES: &[&str] = &[
            "2024", "05", "6", "-", "+", " ", ":", ".", ",", "999999999999999999999", "0", "-7", "Feb", "may", "Mon", "am", "P.M.", "ad", "BC", "xii",
            "utc", "EST", "msk", "ą", "\u{1F600}", "th", "\t", "2147483647", "-2147483648", "53", "366", "x",
        ];
        let mut seed = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..200_000 {
            let mut input = String::new();
            let mut pattern = String::new();
            for _ in 0..=next(&mut seed, 5) {
                input.push_str(PIECES[next(&mut seed, PIECES.len())]);
                pattern.push_str(["", "", "FM", "FX", "TM"][next(&mut seed, 5)]);
                pattern.push_str(WORDS[next(&mut seed, WORDS.len())]);
                pattern.push_str(["", "", "TH", " ", "-", "\"ą\"", "\\"][next(&mut seed, 7)]);
            }
            let _ = (to_date(&input, &pattern), to_timestamp(&input, &pattern));
            let _ = Template::standard(&pattern).map(|t| t.read(&input));
        }
    }

    #[test]
    fn reads_back_what_to_char_wrote() {
        let mut seed = 42;
        for pattern in [
            "YYYY-MM-DD HH24:MI:SS.US", "YYYYMMDDHH24MISSUS", "DD Month YYYY HH12:MI:SS.FF6 AM", "IYYY-IW-ID SSSSS.US", "YYYY DDD HH24MISS FF6",
            "FMDDth FMMon YYYY FMHH24:FMMI:FMSS.US TZ", "J HH24:MI:SS.US TZH:TZM", "Y,YYY RM DD A.D. HH:MI:SS.US p.m. OF",
        ] {
            for _ in 0..2000 {
                let days = next(&mut seed, 2_900_000) as i64 - 700_000; // lata 54–7993
                let us = days * DAY + next(&mut seed, DAY as usize) as i64;
                let us = if pattern.starts_with("YYYYMMDD") { us.max(0) } else { us };
                let us = if pattern.contains("SSSSS") || pattern.contains("DDD") { us.max(0) } else { us };
                let Value::Text(text) = to_char_moment(&Value::Timestamptz(us), pattern).unwrap() else { panic!() };
                assert_eq!(to_timestamp(&text, pattern).map_err(|e| e.to_string()), Ok(us), "{text} {pattern}");
            }
        }
    }
}
