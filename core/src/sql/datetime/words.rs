//! Daty i czas zapisane inaczej niż w ISO 8601 (0.14.0): `January 8, 1999`, `1/8/1999`, `08-Jan-1999`, `19990108`, `04:05 PM`,
//! `today`, `tomorrow 14:30`, `now`, `epoch`, `infinity`. Zasady jak w PostgreSQL przy domyślnym `DateStyle` (`ISO, MDY`):
//! z samych liczb pierwszy jest miesiąc, chyba że zaczyna rok z co najmniej trzech cyfr.
//!
//! Najpierw tekst jest dzielony na pola ([`split`]), a potem każde pole dostaje znaczenie zależne od tego, co już wiadomo ([`Decoder`]).

use std::cell::Cell;

use super::super::zone::{self, Zone};
use super::{DAY, Parsed, civil_from_days, days_from_civil};
use crate::error::Error;

const MINUTE: i64 = 60_000_000;
const HOUR: i64 = 60 * MINUTE;
/// Tyle pól może mieć tekst (`MAXDATEFIELDS` w PostgreSQL).
const MAX_FIELDS: usize = 25;

/// Dlaczego tekst nie jest datą.
pub enum Fail {
    Format,
    /// Dobry zapis, ale np. 31 lutego albo godzina 25.
    Range,
    /// Przesunięcie strefy ponad 15:59.
    Displacement,
    Other(Error),
}

type Read<T> = Result<T, Fail>;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Number,
    /// Liczby albo słowa z `-`, `/`, `.` w środku; także nazwa strefy z takim znakiem.
    Date,
    Time,
    Zone,
    Word,
    /// Słowo ze znakiem na początku (`-infinity`).
    Signed,
}

#[derive(Clone, Copy, PartialEq)]
enum Prefix {
    Julian,
    /// `T` przed godziną.
    Time,
    /// Jednostka, po której PostgreSQL też nic nie przyjmuje (`y2024`).
    Unsupported,
}

#[derive(Clone, Copy)]
enum Word {
    Ignored,
    Now,
    Today(i64),
    AllBalls,
    Epoch,
    Infinity(bool),
    Month(i64),
    Weekday,
    /// `DST` po skrócie strefy: godzina więcej.
    Summer,
    Afternoon(bool),
    BeforeChrist(bool),
    Prefix(Prefix),
}

const MONTHS: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
const WEEKDAYS: [&str; 7] = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];

fn word(w: &str) -> Option<Word> {
    if w == "sept" {
        return Some(Word::Month(9));
    }
    if let Some(i) = MONTHS.iter().position(|m| w == *m || w == &m[..3]) {
        return Some(Word::Month(i as i64 + 1));
    }
    if WEEKDAYS.iter().any(|d| w == *d || w == &d[..3]) || ["tues", "weds", "thur", "thurs"].contains(&w) {
        return Some(Word::Weekday);
    }
    Some(match w {
        "at" | "on" => Word::Ignored,
        "now" => Word::Now,
        "today" => Word::Today(0),
        "tomorrow" => Word::Today(1),
        "yesterday" => Word::Today(-1),
        "allballs" => Word::AllBalls,
        "epoch" => Word::Epoch,
        "infinity" | "+infinity" => Word::Infinity(false),
        "-infinity" => Word::Infinity(true),
        "dst" => Word::Summer,
        "am" => Word::Afternoon(false),
        "pm" => Word::Afternoon(true),
        "ad" => Word::BeforeChrist(false),
        "bc" => Word::BeforeChrist(true),
        "j" | "jd" | "julian" => Word::Prefix(Prefix::Julian),
        "t" => Word::Prefix(Prefix::Time),
        "d" | "dow" | "doy" | "h" | "isodow" | "isoyear" | "m" | "mm" | "s" | "y" => Word::Prefix(Prefix::Unsupported),
        _ => return None,
    })
}

thread_local! {
    /// Chwila, którą znaczy `now` (początek transakcji), i czy ktoś o nią zapytał.
    static CLOCK: Cell<(Option<i64>, bool)> = const { Cell::new((None, false)) };
}

/// Przywraca poprzednią chwilę [`at`].
pub struct At(Option<i64>);

impl Drop for At {
    fn drop(&mut self) {
        CLOCK.set((self.0, CLOCK.get().1));
    }
}

/// Ustawia chwilę, którą znaczą `now` i `today`, na czas życia wyniku.
#[must_use]
pub fn at(moment: i64) -> At {
    let (before, asked) = CLOCK.get();
    CLOCK.set((Some(moment), asked));
    At(before)
}

/// Zmienia chwilę w środku [`at`]: po `COMMIT` w procedurze zaczyna się nowa transakcja.
pub fn move_to(moment: i64) {
    CLOCK.set((Some(moment), CLOCK.get().1));
}

/// Wykonuje `f` i mówi, czy wynik zależał od bieżącej chwili.
pub fn watch<T>(f: impl FnOnce() -> T) -> (T, bool) {
    let (moment, before) = CLOCK.get();
    CLOCK.set((moment, false));
    let out = f();
    let (moment, asked) = CLOCK.get();
    CLOCK.set((moment, before || asked));
    (out, asked)
}

fn clock() -> i64 {
    let (moment, _) = CLOCK.get();
    CLOCK.set((moment, true));
    moment.unwrap_or_else(super::super::now)
}

/// Czy tekst może zawierać słowo zależne od bieżącej chwili? Tani test przed [`watch`].
pub fn mentions_clock(s: &str) -> bool {
    let b = s.as_bytes();
    if !b.iter().any(|c| matches!(c, b'w' | b'W' | b'y' | b'Y')) {
        return false; // `now`, `today`, `tomorrow`, `yesterday`
    }
    let known = |w: &str| ["now", "today", "tomorrow", "yesterday"].iter().any(|k| w.eq_ignore_ascii_case(k));
    s.split(|c: char| !c.is_ascii_alphabetic()).any(known)
}

/// Pola tekstu; `None` = znak, którego w dacie być nie może.
fn split(s: &str) -> Option<Vec<(Kind, String)>> {
    let b = s.as_bytes();
    let mut out: Vec<(Kind, String)> = Vec::new();
    let mut i = 0;
    let is = |i: usize, f: &dyn Fn(u8) -> bool| b.get(i).is_some_and(|c| f(*c));
    let digit = |c: u8| c.is_ascii_digit();
    let blank = |c: u8| c.is_ascii_whitespace() || c == 0x0B;
    while i < b.len() {
        let c = b[i];
        if blank(c) {
            i += 1;
            continue;
        }
        let start = i;
        let mut sign = "";
        let run = |mut i: usize, f: &dyn Fn(u8) -> bool| {
            while is(i, f) {
                i += 1;
            }
            i
        };
        let kind = if digit(c) {
            i = run(i, &digit);
            match b.get(i) {
                Some(b':') => {
                    i = run(i, &|c| digit(c) || c == b':' || c == b'.');
                    Kind::Time
                }
                Some(&mark @ (b'-' | b'/' | b'.')) => {
                    i += 1;
                    if is(i, &digit) {
                        i = run(i, &digit);
                        if is(i, &|c| c == mark) {
                            i = run(i, &|c| digit(c) || c == mark);
                            Kind::Date
                        } else if mark == b'.' {
                            Kind::Number
                        } else {
                            Kind::Date
                        }
                    } else {
                        i = run(i, &|c| c.is_ascii_alphanumeric() || c == mark);
                        Kind::Date
                    }
                }
                _ => Kind::Number,
            }
        } else if c == b'.' {
            i = run(i + 1, &digit);
            Kind::Number
        } else if c.is_ascii_alphabetic() {
            i = run(i, &|c| c.is_ascii_alphabetic());
            let more = match b.get(i) {
                Some(b'-' | b'/' | b'.') => true,
                Some(c) if *c == b'+' || digit(*c) => word(&s[start..i].to_ascii_lowercase()).is_none(),
                _ => false,
            };
            if more {
                i = run(i, &|c| c.is_ascii_alphanumeric() || b"+-/_.:".contains(&c));
                Kind::Date
            } else {
                Kind::Word
            }
        } else if c == b'+' || c == b'-' {
            sign = &s[i..=i];
            i = run(i + 1, &blank);
            let from = i;
            let kind = if is(i, &digit) {
                i = run(i, &|c| digit(c) || matches!(c, b':' | b'.' | b'-'));
                Kind::Zone
            } else if is(i, &|c| c.is_ascii_alphabetic()) {
                i = run(i, &|c| c.is_ascii_alphabetic());
                Kind::Signed
            } else {
                return None;
            };
            out.push((kind, format!("{sign}{}", s[from..i].to_ascii_lowercase())));
            kind
        } else if c.is_ascii_punctuation() {
            i += 1;
            continue; // przecinki i nawiasy nic nie znaczą
        } else {
            return None;
        };
        if sign.is_empty() {
            out.push((kind, s[start..i].to_ascii_lowercase()));
        }
        if out.len() > MAX_FIELDS {
            return None;
        }
    }
    Some(out)
}

const YEAR: u8 = 1;
const MONTH: u8 = 2;
const DAY_OF_MONTH: u8 = 4;
const TIME: u8 = 8;
const ZONE: u8 = 16;
/// Dzień roku zamiast miesiąca i dnia.
const DAY_OF_YEAR: u8 = 32;
/// Przed naszą erą, pora dnia, dzień tygodnia, czas letni: każde najwyżej raz.
const ERA: u8 = 64;
const DATE: u8 = YEAR | MONTH | DAY_OF_MONTH;

#[derive(Default)]
struct Decoder {
    /// Co już wiadomo (stałe wyżej).
    seen: u8,
    year: i64,
    month: i64,
    day: i64,
    time: i64,
    offset: i64,
    zone: Option<Zone>,
    summer: bool,
    afternoon: Option<bool>,
    before_christ: Option<bool>,
    weekday: bool,
    two_digits: bool,
    text_month: bool,
    julian: bool,
    /// Czyta samą godzinę (`time`, `timetz`).
    time_only: bool,
}

fn number(s: &str) -> Read<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Fail::Format);
    }
    s.parse::<i32>().map(i64::from).map_err(|_| Fail::Range)
}

/// Ułamek sekundy z tekstu za kropką, w mikrosekundach.
fn fraction(s: &str) -> Read<i64> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Fail::Format);
    }
    Ok((format!("0.{s}").parse::<f64>().map_err(|_| Fail::Format)? * 1e6).round_ties_even() as i64)
}

impl Decoder {
    /// Zapisuje, że pola `what` są już znane; drugi raz to błąd.
    fn mark(&mut self, what: u8) -> Read<()> {
        if self.seen & what != 0 {
            return Err(Fail::Format);
        }
        self.seen |= what;
        Ok(())
    }

    /// Dla samej godziny liczby znaczą to, co po kompletnej dacie.
    fn known(&self) -> u8 {
        if self.time_only { self.seen | DATE } else { self.seen }
    }

    /// `HH:MM[:SS[.ułamek]]` albo `MM:SS.ułamek`.
    fn clock_text(&mut self, s: &str) -> Read<()> {
        self.mark(TIME)?;
        let (whole, frac) = s.split_once('.').map_or((s, None), |(w, f)| (w, Some(f)));
        let parts: Vec<i64> = whole.split(':').map(number).collect::<Read<_>>()?;
        let us = frac.map_or(Ok(0), fraction)?;
        let (h, m, sec) = match (&parts[..], frac) {
            (&[m, sec], Some(_)) => (0, m, sec),
            (&[h, m], None) => (h, m, 0),
            (&[h, m, sec], _) => (h, m, sec),
            _ => return Err(Fail::Format),
        };
        if m > 59 || sec > 60 {
            return Err(Fail::Range);
        }
        self.time = h * HOUR + m * MINUTE + sec * 1_000_000 + us;
        if self.time > DAY { Err(Fail::Range) } else { Ok(()) }
    }

    /// `+02`, `-3:30`, `+0530`.
    fn offset_text(&mut self, s: &str) -> Read<()> {
        self.mark(ZONE)?;
        let digits = s.strip_prefix(['+', '-']).ok_or(Fail::Format)?;
        let mut parts = digits.split(':');
        let mut next = || parts.next().map(|p| number(p).map_err(|f| if matches!(f, Fail::Range) { Fail::Displacement } else { f })).transpose();
        let mut h = next()?.ok_or(Fail::Format)?;
        let mut m = next()?;
        let sec = next()?.unwrap_or(0);
        if parts.next().is_some() {
            return Err(Fail::Format);
        }
        if m.is_none() && digits.len() > 2 {
            m = Some(h % 100);
            h /= 100;
        }
        let m = m.unwrap_or(0);
        if h > 15 || m > 59 || sec > 59 {
            return Err(Fail::Displacement);
        }
        let us = h * HOUR + m * MINUTE + sec * 1_000_000;
        self.offset = if s.starts_with('-') { -us } else { us };
        Ok(())
    }

    fn zone_name(&mut self, name: &str) -> Read<()> {
        self.mark(ZONE)?;
        self.zone = Some(zone::named(name).ok_or_else(|| Fail::Other(zone::not_recognized(name)))?);
        Ok(())
    }

    /// Cyfry pisane razem: `19990108`, `990108`, `040506[.789]`, `0405`.
    fn joined(&mut self, s: &str, known: u8) -> Read<()> {
        let (digits, frac) = match s.split_once('.') {
            Some((d, f)) => (d, Some(fraction(f)?)),
            None => (s, None),
        };
        number(&digits[..digits.len().min(9)])?;
        let two = |from: usize| number(&digits[from..from + 2]);
        if frac.is_none() && known & DATE != DATE && digits.len() >= 6 {
            self.mark(DATE)?;
            let n = digits.len();
            self.year = number(&digits[..n - 4])?;
            (self.month, self.day) = (two(n - 4)?, two(n - 2)?);
            self.two_digits = n == 6;
            return Ok(());
        }
        let (h, m, sec) = match digits.len() {
            6 => (two(0)?, two(2)?, two(4)?),
            4 => (two(0)?, two(2)?, 0),
            _ => return Err(Fail::Format),
        };
        self.mark(TIME)?;
        self.time = h * HOUR + m * MINUTE + sec * 1_000_000 + frac.unwrap_or(0);
        if m > 59 || sec > 60 || self.time > DAY { Err(Fail::Range) } else { Ok(()) }
    }

    /// Liczba, której znaczenie wynika z tego, co już wiadomo.
    fn plain_number(&mut self, s: &str) -> Read<()> {
        let known = self.known();
        if let Some(at) = s.find('.') {
            if at > 2 {
                return self.joined(s, known | DATE);
            }
            return Err(Fail::Format);
        }
        let n = number(s)?;
        let long = s.len() >= 3;
        if s.len() == 3 && known & DATE == YEAR && (1..=366).contains(&n) {
            self.mark(MONTH | DAY_OF_MONTH | DAY_OF_YEAR)?;
            self.day = n;
            return Ok(());
        }
        let what = match known & DATE {
            0 if long => YEAR,
            0 => MONTH,
            YEAR => MONTH,
            MONTH if self.text_month && long => YEAR,
            MONTH => DAY_OF_MONTH,
            // `08-Jan-1999`: pierwsza liczba z dwóch cyfr okazuje się dniem
            YEAR_MONTH if self.text_month && long && self.two_digits => {
                self.mark(DAY_OF_MONTH)?;
                (self.day, self.year, self.two_digits) = (self.year, n, false);
                return Ok(());
            }
            YEAR_MONTH => DAY_OF_MONTH,
            DAY_OF_MONTH => MONTH,
            MONTH_DAY => YEAR,
            DATE => return self.joined(s, known),
            _ => return Err(Fail::Format),
        };
        self.mark(what)?;
        match what {
            YEAR => (self.year, self.two_digits) = (n, s.len() <= 2),
            MONTH => self.month = n,
            _ => self.day = n,
        }
        Ok(())
    }

    fn month_name(&mut self, m: i64) -> Read<()> {
        // liczba wzięta wcześniej za miesiąc była dniem: `8 January 1999`
        if self.seen & (MONTH | DAY_OF_MONTH) == MONTH && !self.text_month && (1..=31).contains(&self.month) {
            self.mark(DAY_OF_MONTH)?;
            self.day = self.month;
        } else {
            self.mark(MONTH)?;
        }
        (self.month, self.text_month) = (m, true);
        Ok(())
    }

    /// Cała data w jednym polu: `1/8/1999`, `1999-Jan-08`, `1999.008`.
    fn date_text(&mut self, s: &str) -> Read<()> {
        let mut parts: Vec<&str> = Vec::new();
        let mut rest = s;
        while let Some(at) = rest.find(|c: char| c.is_ascii_alphanumeric()) {
            rest = &rest[at..];
            let digits = rest.starts_with(|c: char| c.is_ascii_digit());
            let end = rest.find(|c: char| if digits { !c.is_ascii_digit() } else { !c.is_ascii_alphabetic() }).unwrap_or(rest.len());
            parts.push(&rest[..end]);
            rest = &rest[end..];
        }
        if parts.len() > 3 {
            return Err(Fail::Format);
        }
        // nazwa miesiąca najpierw, bo mówi, czym są liczby
        for p in parts.iter().filter(|p| p.starts_with(|c: char| c.is_ascii_alphabetic())) {
            match word(p) {
                Some(Word::Month(m)) => self.mark(MONTH).map(|()| (self.month, self.text_month) = (m, true))?,
                Some(Word::Ignored) => {}
                _ => return Err(Fail::Format),
            }
        }
        for p in parts.iter().filter(|p| p.starts_with(|c: char| c.is_ascii_digit())) {
            if self.seen & DATE == DATE {
                return Err(Fail::Format);
            }
            self.plain_number(p)?;
        }
        if self.seen & DATE == DATE { Ok(()) } else { Err(Fail::Format) }
    }

    /// Dzień juliański: `J2451187`, `J2451187.5`.
    fn julian_day(&mut self, s: &str) -> Read<()> {
        self.mark(DATE)?;
        let (whole, frac) = s.split_once('.').map_or((s, None), |(w, f)| (w, Some(f)));
        (self.year, self.month, self.day) = civil_from_days(number(whole)? - 2_440_588);
        self.julian = true;
        if let Some(f) = frac {
            self.mark(TIME)?;
            if !f.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Fail::Format);
            }
            let part: f64 = format!("0.{f}").parse().map_err(|_| Fail::Format)?;
            self.time = (part * DAY as f64).round_ties_even() as i64;
        }
        Ok(())
    }

    /// Dni od 1970 roku.
    fn days(&mut self) -> Read<i64> {
        if !self.julian {
            match self.before_christ {
                Some(true) => {
                    if self.year <= 0 {
                        return Err(Fail::Range);
                    }
                    self.year = 1 - self.year;
                }
                _ if self.two_digits => self.year += if self.year < 70 { 2000 } else { 1900 },
                _ if self.year <= 0 => return Err(Fail::Range),
                _ => {}
            }
        }
        let first = days_from_civil(self.year, 1, 1);
        if self.seen & DAY_OF_YEAR != 0 {
            return Ok(first + self.day - 1);
        }
        let days = days_from_civil(self.year, self.month.clamp(1, 12), self.day);
        if (1..=12).contains(&self.month) && civil_from_days(days) == (self.year, self.month, self.day) { Ok(days) } else { Err(Fail::Range) }
    }
}

const YEAR_MONTH: u8 = YEAR | MONTH;
const MONTH_DAY: u8 = MONTH | DAY_OF_MONTH;

/// Czyta tekst, którego nie rozpoznał prosty odczyt ISO.
pub fn read(s: &str, time_only: bool) -> Read<Parsed> {
    let fields = split(s).ok_or(Fail::Format)?;
    let mut d = Decoder { time_only, ..Decoder::default() };
    let mut prefix: Option<Prefix> = None;
    let mut special = None;
    for (i, (kind, text)) in fields.iter().enumerate() {
        let text = text.as_str();
        let numeric = text.starts_with(|c: char| c.is_ascii_digit());
        // przy samej godzinie data może stać tylko na początku, przed czymś, co na pewno jest godziną
        let date_first = i == 0 && fields.len() >= 2 && (fields[fields.len() - 1].0 == Kind::Date || fields[1].0 == Kind::Time);
        match kind {
            Kind::Date => {
                let complete = d.seen & MONTH_DAY == MONTH_DAY || (time_only && !date_first);
                if prefix == Some(Prefix::Julian) {
                    // `J2451187-08`: dzień i strefa
                    let at = text.find(['+', '-']).ok_or(Fail::Format)?;
                    prefix = None;
                    d.julian_day(&text[..at])?;
                    d.offset_text(&text[at..])?;
                    if d.seen & TIME == 0 {
                        d.mark(TIME)?;
                    }
                } else if complete || prefix.is_some() {
                    if numeric || prefix.is_some() {
                        if prefix.take().is_some_and(|p| p != Prefix::Time) {
                            return Err(Fail::Format);
                        }
                        // godzina pisana razem, ze strefą: `040506-08`
                        let at = text.find('-').ok_or(Fail::Format)?;
                        d.offset_text(&text[at..])?;
                        d.joined(&text[..at], d.known())?;
                    } else {
                        d.zone_name(text)?;
                    }
                } else {
                    let was = std::mem::replace(&mut d.time_only, false);
                    d.date_text(text)?;
                    d.time_only = was;
                }
            }
            Kind::Time => {
                if prefix.take().is_some_and(|p| p != Prefix::Time) {
                    return Err(Fail::Format);
                }
                d.clock_text(text)?;
            }
            Kind::Zone => d.offset_text(text)?,
            Kind::Number => match prefix.take() {
                Some(Prefix::Julian) => d.julian_day(text)?,
                Some(Prefix::Time) => d.joined(text, d.known() | DATE)?,
                Some(Prefix::Unsupported) => return Err(Fail::Format),
                None => {
                    let known = d.known();
                    match text.find('.') {
                        Some(_) if known & DATE == 0 => d.date_text(text)?,
                        Some(at) if at > 2 => d.joined(text, known)?,
                        None if text.len() >= 6 && (known & DATE == 0 || known & TIME == 0) => d.joined(text, known)?,
                        _ => d.plain_number(text)?,
                    }
                }
            },
            Kind::Word | Kind::Signed => {
                if *kind == Kind::Word && let Some(z) = zone::abbreviation(text) {
                    d.mark(ZONE)?;
                    d.zone = Some(z);
                    continue;
                }
                let Some(found) = word(text) else {
                    if *kind == Kind::Signed {
                        return Err(Fail::Format);
                    }
                    d.mark(ZONE)?;
                    d.zone = Some(zone::named(text).ok_or(Fail::Format)?);
                    continue;
                };
                match found {
                    Word::Ignored => {}
                    Word::Now => {
                        d.mark(if time_only { TIME | ZONE } else { DATE | TIME | ZONE })?;
                        let now = clock();
                        let local = zone::to_local(now);
                        (d.year, d.month, d.day) = civil_from_days(local.div_euclid(DAY));
                        (d.time, d.offset) = (local.rem_euclid(DAY), local - now);
                    }
                    Word::AllBalls => d.mark(TIME | ZONE)?,
                    _ if time_only && matches!(found, Word::Today(_) | Word::Epoch | Word::Infinity(_) | Word::Month(_)) => return Err(Fail::Format),
                    Word::Today(shift) => {
                        d.mark(DATE)?;
                        (d.year, d.month, d.day) = civil_from_days(zone::to_local(clock()).div_euclid(DAY) + shift);
                    }
                    Word::Epoch | Word::Infinity(_) => {
                        d.mark(DATE | TIME | ZONE)?;
                        special = Some(found);
                    }
                    Word::Month(m) => d.month_name(m)?,
                    Word::Weekday => {
                        if std::mem::replace(&mut d.weekday, true) {
                            return Err(Fail::Format);
                        }
                    }
                    Word::Summer => {
                        if std::mem::replace(&mut d.summer, true) {
                            return Err(Fail::Format);
                        }
                    }
                    Word::Afternoon(pm) => {
                        if d.afternoon.replace(pm).is_some() {
                            return Err(Fail::Format);
                        }
                    }
                    Word::BeforeChrist(bc) => {
                        d.mark(ERA)?;
                        d.before_christ = Some(bc);
                    }
                    Word::Prefix(p) => {
                        if prefix.replace(p).is_some() {
                            return Err(Fail::Format);
                        }
                    }
                }
            }
        }
    }
    if prefix.is_some() {
        return Err(Fail::Format);
    }
    match special {
        Some(Word::Infinity(negative)) => return Ok(Parsed { infinite: Some(negative), ..Parsed::default() }),
        Some(_) => return Ok(Parsed { days: Some(0), time: Some(0), offset: Some(0), infinite: None }),
        None => {}
    }
    if let Some(pm) = d.afternoon {
        if d.time >= 13 * HOUR {
            return Err(Fail::Range);
        }
        let noon = d.time >= 12 * HOUR;
        d.time += match (pm, noon) {
            (false, true) => -12 * HOUR,
            (true, false) => 12 * HOUR,
            _ => 0,
        };
    }
    let dated = d.seen & DATE != 0;
    if dated && d.seen & DATE != DATE {
        // jak w PostgreSQL: dzień 1999 w `8 1999` jest poza zakresem, zanim wyjdzie, że brakuje roku
        let outside = |what: u8, n: i64, max: i64| d.seen & what != 0 && !(1..=max).contains(&n);
        let year = d.seen & YEAR != 0 && d.year <= 0 && !d.two_digits;
        return Err(if year || outside(MONTH, d.month, 12) || outside(DAY_OF_MONTH, d.day, 31) { Fail::Range } else { Fail::Format });
    }
    let days = if dated { Some(d.days()?) } else { None };
    let time = (d.seen & TIME != 0).then_some(d.time);
    if days.is_none() && time.is_none() {
        return Err(Fail::Format);
    }
    let summer = if d.summer { HOUR } else { 0 };
    let offset = match &d.zone {
        Some(z) if days.is_none() && z.needs_date() => return Err(Fail::Format),
        Some(z) => {
            let local = days.unwrap_or(0).clamp(super::MIN_DATE.into(), super::MAX_DATE.into()) * DAY + d.time;
            Some(local - z.to_utc(local) + summer)
        }
        None => (d.seen & ZONE != 0).then_some(d.offset + summer),
    };
    Ok(Parsed { days, time, offset, infinite: None })
}

#[cfg(test)]
mod tests {
    use super::super::parse;

    /// Losowe sklejki słów, liczb i znaków: zawsze wynik albo błąd, nigdy panika.
    #[test]
    fn random_texts_never_panic() {
        const PARTS: &[&str] = &[
            "1", "12", "31", "99", "008", "1999", "0405", "040506", "19990108", "2147483647", "99999999999999999999", ".5", ".999999999", "0", "-", "/", ".", ":", "+", ",", " ", " ",
            "Jan", "february", "sat", "pm", "am", "bc", "ad", "j", "T", "t", "z", "utc", "PST", "dst", "Europe/Warsaw", "America/New_York", "now", "today", "tomorrow", "epoch",
            "allballs", "infinity", "-infinity", "at", "on", "y", "ż", "\u{1F600}", "24:00", "23:59:60", "04:05:06.789", "-08", "+15:59:59", "+0530", "(", ";",
        ];
        let mut seed = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut read = 0;
        for _ in 0..300_000 {
            let text: String = (0..1 + next(7)).map(|_| PARTS[next(PARTS.len())]).collect();
            read += usize::from(parse(&text, "date", false).is_ok()) + usize::from(parse(&text, "time", true).is_ok());
        }
        assert!(read > 5_000, "{read}");
    }
}
