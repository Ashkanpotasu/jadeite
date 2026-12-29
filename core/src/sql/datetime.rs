//! Daty i czas. Data = dni od 1970-01-01, znacznik czasu = mikrosekundy od 1970-01-01 00:00
//! (dla `TIMESTAMPTZ` w UTC), godzina = mikrosekundy od północy. Kalendarz gregoriański,
//! lata 1–294246, a poza nimi `infinity` i `-infinity` (0.14.0): największa i najmniejsza liczba swojego typu. Strefy czasowe, także strefa sesji, są w [`super::zone`].

pub mod words;

use super::zone::{self, Zone};
use crate::error::{Error, Result, sql_err};

pub const DAY: i64 = 86_400_000_000;
/// 0001-01-01 i 294246-12-31.
pub const MIN_DATE: i32 = -719_162;
pub const MAX_DATE: i32 = 106_751_981;

/// `infinity` i `-infinity`. Działania na datach muszą sprawdzić je pierwsze ([`is_finite`]).
pub const INFINITY: i64 = i64::MAX;
pub const NEG_INFINITY: i64 = i64::MIN;

pub fn is_finite(us: i64) -> bool {
    us != INFINITY && us != NEG_INFINITY
}

pub fn is_finite_date(days: i32) -> bool {
    days != i32::MAX && days != i32::MIN
}

pub fn infinity(negative: bool) -> i64 {
    if negative { NEG_INFINITY } else { INFINITY }
}

/// Północ zaczynająca dzień; nieskończoność zostaje nieskończonością.
pub fn midnight(days: i32) -> i64 {
    match days {
        i32::MAX => INFINITY,
        i32::MIN => NEG_INFINITY,
        d => i64::from(d) * DAY,
    }
}

/// Dzień, w którym wypada chwila.
pub fn day_of(us: i64) -> i32 {
    match us {
        INFINITY => i32::MAX,
        NEG_INFINITY => i32::MIN,
        us => us.div_euclid(DAY) as i32,
    }
}

fn infinity_text(negative: bool) -> String {
    if negative { "-infinity".into() } else { "infinity".into() }
}

/// Dni od 1970-01-01 (algorytm Howarda Hinnanta).
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1)
}

pub fn date_text(days: i32) -> String {
    if !is_finite_date(days) {
        return infinity_text(days < 0);
    }
    let (y, m, d) = civil_from_days(days.into());
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn time_text(us: i64) -> String {
    let (s, frac) = (us / 1_000_000, us % 1_000_000);
    let mut out = format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60);
    if frac != 0 {
        out.push_str(format!(".{frac:06}").trim_end_matches('0'));
    }
    out
}

pub fn timestamp_text(us: i64) -> String {
    if !is_finite(us) {
        return infinity_text(us < 0);
    }
    format!("{} {}", date_text(us.div_euclid(DAY) as i32), time_text(us.rem_euclid(DAY)))
}

pub fn check_date(days: i64) -> Result<i32> {
    i32::try_from(days).ok().filter(|d| (MIN_DATE..=MAX_DATE).contains(d)).ok_or_else(|| sql_err("22008", "date out of range"))
}

pub fn check_timestamp(us: i64) -> Result<i64> {
    match (i64::from(MIN_DATE)..=i64::from(MAX_DATE)).contains(&us.div_euclid(DAY)) {
        true => Ok(us),
        false => Err(sql_err("22008", "timestamp out of range")),
    }
}

/// Jak [`check_timestamp`], ale nieskończoność też jest dobra.
pub fn check_any_timestamp(us: i64) -> Result<i64> {
    if is_finite(us) { check_timestamp(us) } else { Ok(us) }
}

/// Zaokrągla mikrosekundy do `precision` cyfr ułamka sekundy.
pub fn round_us(us: i64, precision: u8) -> i64 {
    if !is_finite(us) {
        return us;
    }
    let unit = 10i64.pow(6 - u32::from(precision.min(6)));
    (us + unit / 2).div_euclid(unit) * unit
}

/// Rozebrany tekst daty i/lub czasu.
#[derive(Default)]
pub struct Parsed {
    pub days: Option<i64>,
    /// Mikrosekundy od północy (24:00:00 dozwolone).
    pub time: Option<i64>,
    /// Przesunięcie strefy w mikrosekundach.
    pub offset: Option<i64>,
    /// `infinity` albo (`true`) `-infinity`; reszta pól jest wtedy pusta.
    pub infinite: Option<bool>,
}

struct Text<'a>(&'a str);

impl Text<'_> {
    fn eat(&mut self, c: char) -> bool {
        let rest = self.0.strip_prefix(c);
        self.0 = rest.unwrap_or(self.0);
        rest.is_some()
    }

    /// Od `min` do `max` cyfr.
    fn number(&mut self, min: usize, max: usize) -> Option<i64> {
        let n = self.0.bytes().take_while(u8::is_ascii_digit).count();
        if !(min..=max).contains(&n) {
            return None;
        }
        let (digits, rest) = self.0.split_at(n);
        self.0 = rest;
        digits.parse().ok()
    }
}

/// Słowa, które w dacie znaczą co innego niż strefa, więc `PM+3` nie jest zapisem strefy (lista jak w PostgreSQL).
const DATE_WORDS: &str = "ad allballs am apr april at aug august bc d dec december dow doy dst epoch feb february fri friday h infinity \
    isodow isoyear j jan january jd jul julian july jun june m mar march may mm mon monday nov november now oct october on pm s sat \
    saturday sep sept september sun sunday t thu thur thurs thursday today tomorrow tue tues tuesday wed wednesday weds y yesterday";

/// Strefa na końcu literału. `None` = to nie strefa, `Err` = wygląda na nazwę strefy, ale takiej nie ma.
fn zone_at_end(name: &str) -> Option<Result<Zone>> {
    let letters = name.bytes().take_while(u8::is_ascii_alphabetic).count();
    let Some(&next) = name.as_bytes().get(letters) else {
        return zone::abbreviation(name).or_else(|| zone::named(name)).map(Ok);
    };
    let word = &name[..letters];
    let date_word = || DATE_WORDS.split(' ').any(|w| w.eq_ignore_ascii_case(word));
    let starts = matches!(next, b'-' | b'/' | b'.') || ((next == b'+' || next.is_ascii_digit()) && !date_word());
    if !starts || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-/_.:".contains(&b)) {
        return None;
    }
    Some(zone::named(name).ok_or_else(|| zone::not_recognized(&name.to_ascii_lowercase())))
}

/// Format ISO: `2024-01-31`, `2024-01-31 12:30[:15[.123456]][+02[:00] | CET | Europe/Warsaw]` (także z `T`), `12:30[:15]`;
/// czego on nie zna, czyta [`words`]. `time_only` = typ bez daty.
pub fn parse(s: &str, type_name: &str, time_only: bool) -> Result<Parsed> {
    if let Some(done) = parse_inner(s) {
        return done;
    }
    words::read(s, time_only).map_err(|f| match f {
        words::Fail::Format => sql_err("22007", format!("invalid input syntax for type {type_name}: \"{s}\"")),
        words::Fail::Range => range_error(s),
        words::Fail::Displacement => displacement_error(s),
        words::Fail::Other(e) => e,
    })
}

fn displacement_error(s: &str) -> Error {
    sql_err("22009", format!("time zone displacement out of range: \"{s}\""))
}

pub fn range_error(s: &str) -> Error {
    sql_err("22008", format!("date/time field value out of range: \"{s}\""))
}

/// Przesunięcie strefy `name` dla daty i godziny z `p`.
fn zone(name: &str, p: &mut Parsed) -> Option<Result<()>> {
    let zone = match zone_at_end(name)? {
        Ok(z) => z,
        Err(e) => return Some(Err(e)),
    };
    if p.days.is_none() && zone.needs_date() {
        return None;
    }
    // data spoza kalendarza i tak skończy się błędem, więc tu wystarczy nie przepełnić liczby
    let local = p.days.unwrap_or(0).clamp(MIN_DATE.into(), MAX_DATE.into()) * DAY + p.time.unwrap_or(0);
    p.offset = Some(local - zone.to_utc(local));
    Some(Ok(()))
}

/// Time of day with a UTC offset (`time with time zone`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimeTz {
    /// Microseconds since midnight in this offset's local clock.
    pub time: i64,
    /// Offset in seconds east of UTC.
    pub offset: i32,
}

/// Największe przesunięcie strefy: ±18 godzin, jak `ZoneOffset` w Javie.
const MAX_OFFSET: i32 = 18 * 3600;

impl TimeTz {
    /// Creates a `TimeTz` value from microseconds since midnight and a UTC offset in seconds.
    ///
    /// Returns an error if `time` is outside `0..=86_400_000_000` or `offset` is outside `±64_800` (±18 hours).
    pub fn new(time: i64, offset: i32) -> Result<TimeTz> {
        TimeTz { time, offset }.check()
    }

    pub(crate) fn check(self) -> Result<TimeTz> {
        let ok = (0..=DAY).contains(&self.time) && (-MAX_OFFSET..=MAX_OFFSET).contains(&self.offset);
        if ok { Ok(self) } else { Err(sql_err("22008", "time out of range")) }
    }

    /// Godzina `time` w strefie sesji; przesunięcie jest takie jak dzisiaj, bo sama godzina nie mówi, czy to lato.
    pub(crate) fn in_session(time: i64) -> TimeTz {
        TimeTz::on_day(super::zone::to_local(super::now()).div_euclid(DAY), time)
    }

    fn on_day(day: i64, time: i64) -> TimeTz {
        let local = day * DAY + time;
        TimeTz { time, offset: ((local - super::zone::to_utc(local)) / 1_000_000) as i32 }
    }

    /// Godzina na zegarze sesji w podanej chwili.
    pub(crate) fn at(us: i64) -> TimeTz {
        TimeTz { time: super::zone::to_local(us).rem_euclid(DAY), offset: super::zone::session_offset(us).0 as i32 }
    }

    /// Ta sama chwila doby na zegarze z innym przesunięciem.
    pub(crate) fn moved_to(self, offset: i32) -> TimeTz {
        TimeTz { time: (self.utc() + i64::from(offset) * 1_000_000).rem_euclid(DAY), offset }
    }

    /// Mikrosekundy od północy UTC (może wyjść poza dobę).
    pub(crate) fn utc(self) -> i64 {
        self.time - i64::from(self.offset) * 1_000_000
    }

    /// Kolejność jak w PostgreSQL: chwila doby w UTC, a przy tej samej najpierw strefa bardziej na wschód.
    pub(crate) fn order(self) -> (i64, i32) {
        (self.utc(), -self.offset)
    }
}

pub(crate) fn parse_timetz(s: &str) -> Result<TimeTz> {
    let p = parse(s, "time with time zone", true)?;
    let time = p.time.ok_or_else(|| sql_err("22007", format!("invalid input syntax for type time with time zone: \"{s}\"")))?;
    match (p.offset, p.days) {
        (Some(offset), _) => TimeTz { time, offset: (offset / 1_000_000) as i32 },
        (None, Some(day)) => TimeTz::on_day(check_date(day)?.into(), time),
        (None, None) => TimeTz::in_session(time),
    }
    .check()
}

impl std::fmt::Display for TimeTz {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", time_text(self.time), super::zone::offset_text(self.offset.into(), false))
    }
}

/// `None` = zły format, `Err` = format dobry, ale np. 31 lutego.
fn parse_inner(s: &str) -> Option<Result<Parsed>> {
    let mut t = Text(s.trim_matches([' ', '\t', '\n', '\r']));
    let mut p = Parsed::default();
    let mut valid = true;
    if t.0.bytes().take_while(u8::is_ascii_digit).count() >= 4 {
        let y = t.number(4, 6)?;
        let m = t.eat('-').then(|| t.number(1, 2))??;
        let d = t.eat('-').then(|| t.number(1, 2))??;
        let days = days_from_civil(y, m, d);
        // 31 lutego „przelewa się” na marzec, więc powrót do kalendarza daje inną datę
        valid = (1..=12).contains(&m) && civil_from_days(days) == (y, m, d);
        p.days = Some(days);
        if t.0.is_empty() {
            return Some(if valid { Ok(p) } else { Err(range_error(s)) });
        }
        if !(t.eat('T') || t.eat('t') || t.eat(' ')) {
            return None;
        }
        t.0 = t.0.trim_start_matches(' ');
        if t.0.starts_with(|c: char| c.is_ascii_alphabetic()) {
            // sama data ze strefą = północ w tej strefie
            return zone(t.0, &mut p).map(|r| r.and(if valid { Ok(p) } else { Err(range_error(s)) }));
        }
    }
    if p.days.is_none() && t.0.starts_with(['T', 't']) {
        t.0 = &t.0[1..]; // ISO 8601: sama godzina z `T` na początku
    }
    let h = t.number(1, 2)?;
    let min = t.eat(':').then(|| t.number(2, 2))??;
    let (mut sec, mut frac) = (0, 0);
    if t.eat(':') {
        sec = t.number(2, 2)?;
        if t.eat('.') {
            let digits = t.0.bytes().take_while(u8::is_ascii_digit).count();
            let (f, rest) = t.0.split_at(digits);
            t.0 = rest;
            frac = (format!("0.{f}").parse::<f64>().ok()? * 1e6).round_ties_even() as i64;
        }
    }
    let time = ((h * 60 + min) * 60 + sec) * 1_000_000 + frac;
    valid &= min < 60 && sec <= 60 && time <= DAY;
    p.time = Some(time);
    t.0 = t.0.trim_start_matches(' ');
    if t.0.starts_with(|c: char| c.is_ascii_alphabetic()) {
        if let Err(e) = zone(t.0, &mut p)? {
            return Some(Err(e));
        }
    } else if !t.0.is_empty() {
        let sign = if t.eat('-') { -1 } else if t.eat('+') { 1 } else { return None };
        let (h, m) = match t.0.len() {
            4 if !t.0.contains(':') => {
                let n = t.number(4, 4)?;
                (n / 100, n % 100)
            }
            _ => (t.number(1, 2)?, if t.eat(':') { t.number(2, 2)? } else { 0 }),
        };
        let sec = if t.eat(':') { t.number(2, 2)? } else { 0 };
        if !t.0.is_empty() {
            return None;
        }
        if h >= 16 || m >= 60 || sec >= 60 {
            return Some(Err(displacement_error(s)));
        }
        p.offset = Some(sign * ((h * 60 + m) * 60 + sec) * 1_000_000);
    }
    Some(if valid { Ok(p) } else { Err(range_error(s)) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_roundtrip() {
        for days in (MIN_DATE..MAX_DATE).step_by(9973).chain([MIN_DATE, -1, 0, 1, 19_782, MAX_DATE]) {
            let (y, m, d) = civil_from_days(days.into());
            assert_eq!(days_from_civil(y, m, d), days.into());
        }
        assert_eq!((date_text(MIN_DATE), date_text(MAX_DATE)), ("0001-01-01".into(), "294246-12-31".into()));
        assert_eq!((date_text(0), date_text(19_782)), ("1970-01-01".into(), "2024-02-29".into()));
        assert_eq!(timestamp_text(-1), "1969-12-31 23:59:59.999999");
        assert_eq!(timestamp_text(1_500_000), "1970-01-01 00:00:01.5");
        assert_eq!((round_us(1_234_567, 3), round_us(-1_500_000, 0)), (1_235_000, -1_000_000));
    }
}
