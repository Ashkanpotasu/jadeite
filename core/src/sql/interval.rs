//! `INTERVAL` jak w PostgreSQL: miesiące, dni i mikrosekundy osobno, bo „miesiąc” i „dzień” nie mają stałej
//! długości przy dodawaniu do dat (31 stycznia + 1 miesiąc = koniec lutego). Porównanie i klucz sprowadzają wartość
//! do mikrosekund tak jak PostgreSQL (miesiąc = 30 dni, dzień = 24 h), więc `'1 day' = '24 hours'`, choć to różne
//! wartości (inny tekst, inny wynik dodania do daty przy zmianie czasu – strefa sesji to UTC, inną podaje się w `date_add`).
//!
//! Tekst: wyjście w domyślnym stylu PostgreSQL (`IntervalStyle = postgres`): `1 year 2 mons 3 days 04:05:06`.
//! Wejście: ten styl, słowa z jednostkami (`3 days`, `1.5 hours`, `2 weeks ago`), `HH:MM[:SS]`, `D HH:MM:SS`,
//! `Y-M` i ISO 8601 (`P1Y2M3DT4H5M6S`). Ułamki spływają do mniejszych jednostek jak w PostgreSQL 15+.

use std::fmt;

use super::datetime::{self, DAY};
use super::zone::Zone;
use crate::error::{Error, Result, sql_err};

pub const HOUR: i64 = 3_600_000_000;
pub const MINUTE: i64 = 60_000_000;
pub const SECOND: i64 = 1_000_000;
const DAYS_PER_MONTH: i64 = 30;

/// `INTERVAL` value storing months, days, and microseconds independently (PostgreSQL semantics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Interval {
    months: i32,
    days: i32,
    micros: i64,
}

/// `INTERVAL` field qualifier (e.g. `INTERVAL DAY TO SECOND`) restricting which fields are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum IntervalFields {
    All,
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
    YearToMonth,
    DayToHour,
    DayToMinute,
    DayToSecond,
    HourToMinute,
    HourToSecond,
    MinuteToSecond,
}

impl IntervalFields {
    /// `YEAR TO MONTH` itd.; `None`, gdy takiego zakresu nie ma w SQL.
    pub(crate) fn from_names(first: &str, last: Option<&str>) -> Option<IntervalFields> {
        use IntervalFields::*;
        Some(match (first, last) {
            ("year", None) => Year,
            ("month", None) => Month,
            ("day", None) => Day,
            ("hour", None) => Hour,
            ("minute", None) => Minute,
            ("second", None) => Second,
            ("year", Some("month")) => YearToMonth,
            ("day", Some("hour")) => DayToHour,
            ("day", Some("minute")) => DayToMinute,
            ("day", Some("second")) => DayToSecond,
            ("hour", Some("minute")) => HourToMinute,
            ("hour", Some("second")) => HourToSecond,
            ("minute", Some("second")) => MinuteToSecond,
            _ => return None,
        })
    }

    /// Kod w katalogu (format pliku!).
    pub(crate) fn code(self) -> u32 {
        self as u32
    }

    pub(crate) fn from_code(code: u32) -> Option<IntervalFields> {
        use IntervalFields::*;
        [All, Year, Month, Day, Hour, Minute, Second, YearToMonth, DayToHour, DayToMinute, DayToSecond, HourToMinute, HourToSecond, MinuteToSecond]
            .get(code as usize)
            .copied()
    }
}

impl fmt::Display for IntervalFields {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use IntervalFields::*;
        f.write_str(match self {
            All => "",
            Year => "year",
            Month => "month",
            Day => "day",
            Hour => "hour",
            Minute => "minute",
            Second => "second",
            YearToMonth => "year to month",
            DayToHour => "day to hour",
            DayToMinute => "day to minute",
            DayToSecond => "day to second",
            HourToMinute => "hour to minute",
            HourToSecond => "hour to second",
            MinuteToSecond => "minute to second",
        })
    }
}

pub(crate) fn out_of_range() -> Error {
    sql_err("22008", "interval out of range")
}

fn timestamp_out_of_range() -> Error {
    sql_err("22008", "timestamp out of range")
}

/// Pola interwału po rozbiciu (`interval2itm` w PostgreSQL): wszystkie części czasu mają znak mikrosekund.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Parts {
    pub year: i64,
    pub mon: i64,
    pub day: i64,
    pub hour: i64,
    pub min: i64,
    pub sec: i64,
    pub usec: i64,
}

impl Interval {
    pub const fn new(months: i32, days: i32, micros: i64) -> Interval {
        Interval { months, days, micros }
    }

    pub const fn months(&self) -> i32 {
        self.months
    }

    pub const fn days(&self) -> i32 {
        self.days
    }

    pub const fn micros(&self) -> i64 {
        self.micros
    }

    /// `infinity` i `-infinity` (0.14.0): wszystkie pola największe albo najmniejsze, więc porównanie i klucz nie mają osobnego kodu.
    pub(crate) const fn infinite(negative: bool) -> Interval {
        match negative {
            true => Interval { months: i32::MIN, days: i32::MIN, micros: i64::MIN },
            false => Interval { months: i32::MAX, days: i32::MAX, micros: i64::MAX },
        }
    }

    /// Returns `true` for finite intervals (neither `infinity` nor `-infinity`).
    pub fn is_finite(&self) -> bool {
        *self != Interval::infinite(false) && *self != Interval::infinite(true)
    }

    /// Parses PostgreSQL interval syntax (e.g. `'1 day 02:00:00'`, `'P1D'`, `'3 hours ago'`).
    pub fn parse(s: &str) -> Result<Interval> {
        parse(s, IntervalFields::All)
    }

    /// Długość w mikrosekundach do porównań (miesiąc = 30 dni, dzień = 24 h; `interval_cmp_value`).
    pub(crate) fn span(&self) -> i128 {
        (i128::from(self.months) * i128::from(DAYS_PER_MONTH) + i128::from(self.days)) * i128::from(DAY) + i128::from(self.micros)
    }

    /// Kopia z liczb dowolnej szerokości; za duże → błąd zakresu.
    fn checked(months: i64, days: i64, micros: i128) -> Result<Interval> {
        let months = i32::try_from(months).map_err(|_| out_of_range())?;
        let days = i32::try_from(days).map_err(|_| out_of_range())?;
        let micros = i64::try_from(micros).map_err(|_| out_of_range())?;
        Ok(Interval { months, days, micros }).and_then(|i| if i.is_finite() { Ok(i) } else { Err(out_of_range()) })
    }

    pub(crate) fn add(&self, o: &Interval) -> Result<Interval> {
        match (self.is_finite(), o.is_finite()) {
            (true, true) => {}
            (false, false) if self != o => return Err(out_of_range()),
            (false, _) => return Ok(*self),
            _ => return Ok(*o),
        }
        Self::checked(
            i64::from(self.months) + i64::from(o.months),
            i64::from(self.days) + i64::from(o.days),
            i128::from(self.micros) + i128::from(o.micros),
        )
    }

    pub(crate) fn sub(&self, o: &Interval) -> Result<Interval> {
        self.add(&o.neg()?)
    }

    pub(crate) fn neg(&self) -> Result<Interval> {
        if !self.is_finite() {
            return Ok(Interval::infinite(self.months > 0));
        }
        Self::checked(-i64::from(self.months), -i64::from(self.days), -i128::from(self.micros))
    }

    /// `interval * liczba` (`interval_mul`): ułamki miesięcy spływają do dni, ułamki dni do czasu.
    pub(crate) fn mul(&self, factor: f64) -> Result<Interval> {
        if !self.is_finite() || factor.is_infinite() {
            // nieskończoność razy zero nie ma wartości
            let sign = factor * self.span().signum() as f64;
            return if sign.is_nan() || sign == 0.0 { Err(out_of_range()) } else { Ok(Interval::infinite(sign < 0.0)) };
        }
        self.scale(factor, |x| x * factor)
    }

    /// `interval / liczba` (`interval_div`).
    pub(crate) fn div(&self, factor: f64) -> Result<Interval> {
        if factor == 0.0 {
            return Err(sql_err("22012", "division by zero"));
        }
        if !self.is_finite() {
            return if factor.is_finite() { Ok(Interval::infinite((self.months < 0) != (factor < 0.0))) } else { Err(out_of_range()) };
        }
        self.scale(factor, |x| x / factor)
    }

    fn scale(&self, factor: f64, op: impl Fn(f64) -> f64) -> Result<Interval> {
        if factor.is_nan() {
            return Err(out_of_range());
        }
        let in_i32 = |d: f64| if d.is_finite() && (-2_147_483_648.0..2_147_483_648.0).contains(&d.trunc()) { Ok(d.trunc() as i64) } else { Err(out_of_range()) };
        let month_f = op(f64::from(self.months));
        let months = in_i32(month_f)?;
        let day_f = op(f64::from(self.days));
        let mut days = in_i32(day_f)?;
        // TSROUND: zaokrąglenie do mikrosekund, żeby nie zostawały ślady błędów zmiennoprzecinkowych
        let tsround = |x: f64| (x * 1e6).round_ties_even() / 1e6;
        let month_remainder_days = tsround((month_f - months as f64) * DAYS_PER_MONTH as f64);
        let mut sec_remainder = tsround((day_f - days as f64 + month_remainder_days - month_remainder_days.trunc()) * 86_400.0);
        if sec_remainder.abs() >= 86_400.0 {
            let whole = (sec_remainder / 86_400.0).trunc();
            days += whole as i64;
            sec_remainder -= whole * 86_400.0;
        }
        days += month_remainder_days.trunc() as i64;
        let micros = (op(self.micros as f64) + sec_remainder * 1e6).round_ties_even();
        if !micros.is_finite() || !(-9.223_372_036_854_776e18..9.223_372_036_854_776e18).contains(&micros) {
            return Err(out_of_range());
        }
        Self::checked(months, days, micros as i128)
    }

    /// `justify_hours`: pełne doby z czasu do dni (znak dni i czasu wyrównany).
    pub(crate) fn justify_hours(&self) -> Result<Interval> {
        if !self.is_finite() {
            return Ok(*self);
        }
        let mut days = i64::from(self.days) + self.micros / DAY;
        let mut micros = self.micros % DAY;
        if days > 0 && micros < 0 {
            micros += DAY;
            days -= 1;
        } else if days < 0 && micros > 0 {
            micros -= DAY;
            days += 1;
        }
        Self::checked(self.months.into(), days, micros.into())
    }

    /// `justify_days`: każde 30 dni to miesiąc.
    pub(crate) fn justify_days(&self) -> Result<Interval> {
        if !self.is_finite() {
            return Ok(*self);
        }
        let mut months = i64::from(self.months) + i64::from(self.days) / DAYS_PER_MONTH;
        let mut days = i64::from(self.days) % DAYS_PER_MONTH;
        if months > 0 && days < 0 {
            days += DAYS_PER_MONTH;
            months -= 1;
        } else if months < 0 && days > 0 {
            days -= DAYS_PER_MONTH;
            months += 1;
        }
        Self::checked(months, days, self.micros.into())
    }

    /// `justify_interval`: oba naraz, z wyrównaniem znaków wszystkich pól.
    pub(crate) fn justify_interval(&self) -> Result<Interval> {
        if !self.is_finite() {
            return Ok(*self);
        }
        let (mut months, mut days, mut micros) = (i64::from(self.months), i64::from(self.days), self.micros);
        if (days > 0 && micros > 0) || (days < 0 && micros < 0) {
            months += days / DAYS_PER_MONTH;
            days %= DAYS_PER_MONTH;
        }
        days += micros / DAY;
        micros %= DAY;
        months += days / DAYS_PER_MONTH;
        days %= DAYS_PER_MONTH;
        if months > 0 && (days < 0 || (days == 0 && micros < 0)) {
            days += DAYS_PER_MONTH;
            months -= 1;
        } else if months < 0 && (days > 0 || (days == 0 && micros > 0)) {
            days -= DAYS_PER_MONTH;
            months += 1;
        }
        if days > 0 && micros < 0 {
            micros += DAY;
            days -= 1;
        } else if days < 0 && micros > 0 {
            micros -= DAY;
            days += 1;
        }
        Self::checked(months, days, micros.into())
    }

    pub(crate) fn parts(&self) -> Parts {
        let t = self.micros;
        Parts {
            year: i64::from(self.months) / 12,
            mon: i64::from(self.months) % 12,
            day: self.days.into(),
            hour: t / HOUR,
            min: t % HOUR / MINUTE,
            sec: t % MINUTE / SECOND,
            usec: t % SECOND,
        }
    }

    pub(crate) fn from_parts(p: Parts) -> Result<Interval> {
        let micros = i128::from(p.hour) * i128::from(HOUR)
            + i128::from(p.min) * i128::from(MINUTE)
            + i128::from(p.sec) * i128::from(SECOND)
            + i128::from(p.usec);
        Self::checked(p.year * 12 + p.mon, p.day, micros)
    }

    /// Dopasowanie do typu `INTERVAL pola(dokładność)` (`AdjustIntervalForTypmod`).
    pub(crate) fn fit(self, fields: IntervalFields, precision: Option<u8>) -> Result<Interval> {
        use IntervalFields::*;
        if !self.is_finite() {
            return Ok(self);
        }
        let Interval { mut months, mut days, mut micros } = self;
        match fields {
            Year => {
                months = months / 12 * 12;
                days = 0;
                micros = 0;
            }
            Month | YearToMonth => {
                days = 0;
                micros = 0;
            }
            Day => micros = 0,
            Hour | DayToHour => micros = micros / HOUR * HOUR,
            Minute | HourToMinute | DayToMinute => micros = micros / MINUTE * MINUTE,
            All | Second | DayToSecond | HourToSecond | MinuteToSecond => {}
        }
        if let Some(p) = precision.filter(|&p| p < 6) {
            let scale = 10i64.pow(6 - u32::from(p));
            // połówka od zera w obie strony (jak PostgreSQL)
            let round = |t: i64| (i128::from(t) + i128::from(scale / 2)) / i128::from(scale) * i128::from(scale);
            let r = if micros >= 0 { round(micros) } else { -round(-micros) };
            micros = i64::try_from(r).map_err(|_| out_of_range())?;
        }
        Ok(Interval { months, days, micros })
    }

    /// Godzina z części czasowej (`interval → time`): reszta z doby, dni i miesiące przepadają.
    pub(crate) fn to_time(self) -> i64 {
        self.micros.rem_euclid(DAY)
    }
}

/// Znacznik czasu (mikrosekundy od 1970) + interwał (`timestamp_pl_interval`): najpierw miesiące (dzień
/// przycięty do długości miesiąca), potem dni, na końcu czas.
pub(crate) fn add_to_timestamp(ts: i64, iv: &Interval) -> Result<i64> {
    if !iv.is_finite() {
        let to = datetime::infinity(iv.months < 0);
        // przeciwne nieskończoności
        return if datetime::is_finite(ts) || ts == to { Ok(to) } else { Err(timestamp_out_of_range()) };
    }
    if !datetime::is_finite(ts) {
        return Ok(ts);
    }
    let mut t = ts;
    if iv.months != 0 {
        let (days, time) = (t.div_euclid(DAY), t.rem_euclid(DAY));
        let (y, m, d) = datetime::civil_from_days(days);
        let total = y * 12 + (m - 1) + i64::from(iv.months);
        let (y, m) = (total.div_euclid(12), total.rem_euclid(12) + 1);
        if !(1..=294_246).contains(&y) {
            return Err(timestamp_out_of_range());
        }
        let d = d.min(days_in_month(y, m));
        t = datetime::days_from_civil(y, m, d) * DAY + time;
    }
    let t = i128::from(t) + i128::from(iv.days) * i128::from(DAY) + i128::from(iv.micros);
    let t = i64::try_from(t).map_err(|_| timestamp_out_of_range())?;
    datetime::check_timestamp(t)
}

/// Jak `add_to_timestamp`, ale miesiące i dni liczone na zegarze w strefie: doba ze zmianą czasu ma 23 albo 25 godzin.
pub(crate) fn add_in_zone(ts: i64, iv: &Interval, zone: &Zone) -> Result<i64> {
    if !iv.is_finite() || !datetime::is_finite(ts) {
        return add_to_timestamp(ts, iv);
    }
    let mut t = ts;
    for part in [Interval::new(iv.months, 0, 0), Interval::new(0, iv.days, 0)] {
        if part.months != 0 || part.days != 0 {
            t = datetime::check_timestamp(zone.to_utc(add_to_timestamp(zone.to_local(t), &part)?))?;
        }
    }
    add_to_timestamp(t, &Interval::new(0, 0, iv.micros))
}

pub(crate) fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Różnica dwóch znaczników czasu (`timestamp_mi`): pełne doby jako dni, reszta jako czas.
/// Różnica, gdy choć jedna chwila jest nieskończona; `None` = obie zwykłe.
fn infinite_between(a: i64, b: i64) -> Option<Result<Interval>> {
    match (datetime::is_finite(a), datetime::is_finite(b)) {
        (true, true) => None,
        (false, false) if a == b => Some(Err(out_of_range())),
        (false, _) => Some(Ok(Interval::infinite(a < 0))),
        _ => Some(Ok(Interval::infinite(b > 0))),
    }
}

pub(crate) fn between(a: i64, b: i64) -> Result<Interval> {
    if let Some(done) = infinite_between(a, b) {
        return done;
    }
    let diff = a.checked_sub(b).ok_or_else(out_of_range)?;
    Interval::new(0, 0, diff).justify_hours()
}

/// `time + interval` (`time_pl_interval`): liczy się tylko czas, wynik zawija się w obrębie doby.
/// `subtract` tylko do treści błędu: `iv` ma już odwrócony znak.
pub(crate) fn add_to_time(time: i64, iv: &Interval, subtract: bool) -> Result<i64> {
    if !iv.is_finite() {
        return Err(sql_err("22008", if subtract { "cannot subtract infinite interval from time" } else { "cannot add infinite interval to time" }));
    }
    Ok((time + iv.micros % DAY).rem_euclid(DAY))
}

/// `age(a, b)` (`timestamp_age`): różnica pól kalendarza (lata, miesiące, dni...), z pożyczaniem jak przy
/// odejmowaniu w słupku – długość pożyczonego miesiąca bierze się z wcześniejszej daty. `flip` = `a` jest wcześniejsze
/// (osobno, bo w powtórzonej jesienią godzinie czas na zegarze tego nie mówi).
pub(crate) fn age(a: i64, b: i64, flip: bool) -> Result<Interval> {
    if let Some(done) = infinite_between(a, b) {
        return done;
    }
    let split = |t: i64| {
        let (y, m, d) = datetime::civil_from_days(t.div_euclid(DAY));
        let time = t.rem_euclid(DAY);
        [y, m, d, time / HOUR, time % HOUR / MINUTE, time % MINUTE / SECOND, time % SECOND]
    };
    let (t1, t2) = (split(a), split(b));
    let mut f: [i64; 7] = std::array::from_fn(|i| t1[i] - t2[i]); // rok, miesiąc, dzień, godz., min, s, µs
    if flip {
        f.iter_mut().for_each(|x| *x = -*x);
    }
    let limits = [0, 12, 0, 24, 60, 60, SECOND];
    for i in (4..7).rev() {
        while f[i] < 0 {
            f[i] += limits[i];
            f[i - 1] -= 1;
        }
    }
    while f[3] < 0 {
        f[3] += 24;
        f[2] -= 1;
    }
    while f[2] < 0 {
        // PostgreSQL bierze miesiąc wcześniejszej daty (przy odwróconej kolejności – pierwszej)
        let (y, m) = if flip { (t1[0], t1[1]) } else { (t2[0], t2[1]) };
        f[2] += days_in_month(y, m);
        f[1] -= 1;
    }
    while f[1] < 0 {
        f[1] += 12;
        f[0] -= 1;
    }
    if flip {
        f.iter_mut().for_each(|x| *x = -*x);
    }
    Interval::from_parts(Parts { year: f[0], mon: f[1], day: f[2], hour: f[3], min: f[4], sec: f[5], usec: f[6] })
}

impl fmt::Display for Interval {
    /// Default PostgreSQL style (`-1 mons +2 days -04:05:06.5`, zero is `00:00:00`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.is_finite() {
            return f.write_str(if self.months < 0 { "-infinity" } else { "infinity" });
        }
        let p = self.parts();
        let (mut is_zero, mut is_before) = (true, false);
        for (value, unit) in [(p.year, "year"), (p.mon, "mon"), (p.day, "day")] {
            if value == 0 {
                continue;
            }
            let space = if is_zero { "" } else { " " };
            let plus = if is_before && value > 0 { "+" } else { "" };
            let plural = if value != 1 { "s" } else { "" };
            write!(f, "{space}{plus}{value} {unit}{plural}")?;
            is_before = value < 0;
            is_zero = false;
        }
        if is_zero || p.hour != 0 || p.min != 0 || p.sec != 0 || p.usec != 0 {
            let minus = p.hour < 0 || p.min < 0 || p.sec < 0 || p.usec < 0;
            let space = if is_zero { "" } else { " " };
            let sign = if minus { "-" } else if is_before { "+" } else { "" };
            write!(f, "{space}{sign}{:02}:{:02}:{:02}", p.hour.unsigned_abs(), p.min.unsigned_abs(), p.sec.unsigned_abs())?;
            if p.usec != 0 {
                f.write_str(format!(".{:06}", p.usec.unsigned_abs()).trim_end_matches('0'))?;
            }
        }
        Ok(())
    }
}

impl std::str::FromStr for Interval {
    type Err = Error;
    fn from_str(s: &str) -> Result<Interval> {
        Interval::parse(s)
    }
}

// ---------------------------------------------------------------- wejście

/// Jednostki wejścia (bity = maska pól jak w PostgreSQL: każde pole wolno podać raz).
#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Micro = 1,
    Milli = 2,
    Second = 4,
    Minute = 8,
    Hour = 16,
    Day = 32,
    Week = 64,
    Month = 128,
    Year = 256,
    Decade = 512,
    Century = 1024,
    Millennium = 2048,
}

fn unit(word: &str) -> Option<Unit> {
    Some(match word {
        "microsecond" | "microseconds" | "microsecon" | "us" | "usec" | "usecs" | "useconds" => Unit::Micro,
        "millisecond" | "milliseconds" | "millisecon" | "ms" | "msec" | "msecs" | "mseconds" => Unit::Milli,
        "second" | "seconds" | "s" | "sec" | "secs" => Unit::Second,
        "minute" | "minutes" | "m" | "min" | "mins" => Unit::Minute,
        "hour" | "hours" | "h" | "hr" | "hrs" => Unit::Hour,
        "day" | "days" | "d" => Unit::Day,
        "week" | "weeks" | "w" => Unit::Week,
        "month" | "months" | "mon" | "mons" => Unit::Month,
        "year" | "years" | "y" | "yr" | "yrs" => Unit::Year,
        "decade" | "decades" | "dec" | "decs" => Unit::Decade,
        "century" | "centuries" | "c" | "cent" => Unit::Century,
        "millennium" | "millennia" | "millenniums" | "mil" | "mils" => Unit::Millennium,
        _ => return None,
    })
}

/// Suma pól w szerokich liczbach; zakres sprawdzany na końcu.
#[derive(Default)]
struct Acc {
    months: i128,
    days: i128,
    micros: i128,
    mask: u32,
}

/// Liczba z wejścia: część całkowita i ułamek z tym samym znakiem (`-1.5` = −1 i −0,5).
#[derive(Clone, Copy)]
struct Number {
    int: i128,
    frac: f64,
}

/// Błąd składni (`None`) albo zakresu (`Err`).
type Step<T> = Option<std::result::Result<T, ()>>;

fn rint(x: f64) -> i128 {
    x.round_ties_even() as i128
}

impl Acc {
    fn mark(&mut self, bits: u32) -> Option<()> {
        if self.mask & bits != 0 {
            return None;
        }
        self.mask |= bits;
        Some(())
    }

    /// Ułamek dni → pełne dni + mikrosekundy.
    fn frac_days(&mut self, d: f64) {
        let whole = d.trunc();
        self.days += whole as i128;
        self.micros += rint((d - whole) * DAY as f64);
    }

    fn apply(&mut self, n: Number, u: Unit) -> Option<()> {
        self.mark(u as u32)?;
        let Number { int, frac } = n;
        let us = |scale: i64| int * i128::from(scale) + rint(frac * scale as f64);
        match u {
            Unit::Micro => self.micros += rint(int as f64 + frac),
            Unit::Milli => self.micros += rint((int as f64 + frac) * 1000.0),
            Unit::Second => self.micros += us(SECOND),
            Unit::Minute => self.micros += us(MINUTE),
            Unit::Hour => self.micros += us(HOUR),
            Unit::Day => {
                self.days += int;
                self.micros += rint(frac * DAY as f64);
            }
            Unit::Week => {
                self.days += int * 7;
                self.frac_days(frac * 7.0);
            }
            Unit::Month => {
                self.months += int;
                self.frac_days(frac * DAYS_PER_MONTH as f64);
            }
            Unit::Year | Unit::Decade | Unit::Century | Unit::Millennium => {
                let years = match u {
                    Unit::Year => 1,
                    Unit::Decade => 10,
                    Unit::Century => 100,
                    _ => 1000,
                };
                self.months += int * 12 * years + rint(frac * 12.0 * years as f64);
            }
        }
        Some(())
    }

    fn finish(self, negate: bool) -> std::result::Result<Interval, ()> {
        let sign = if negate { -1 } else { 1 };
        let months = i32::try_from(self.months * sign).map_err(drop)?;
        let days = i32::try_from(self.days * sign).map_err(drop)?;
        let micros = i64::try_from(self.micros * sign).map_err(drop)?;
        Ok(Interval { months, days, micros })
    }
}

/// `[+-]cyfry[.cyfry]`; za długa część całkowita = błąd zakresu.
fn number(s: &str) -> Step<Number> {
    let (neg, body) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    if (int.is_empty() && frac.is_empty()) || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let Ok(n) = (if int.is_empty() { Ok(0) } else { int.parse::<i64>() }) else { return Some(Err(())) };
    let f = if frac.is_empty() { 0.0 } else { format!("0.{frac}").parse::<f64>().ok()? };
    let sign = if neg { -1 } else { 1 };
    Some(Ok(Number { int: i128::from(n) * sign, frac: f * sign as f64 }))
}

/// Tekst interwału dla typu z polami `fields` (`'5'::interval hour` to 5 godzin).
pub(crate) fn parse(s: &str, fields: IntervalFields) -> Result<Interval> {
    let text = s.trim_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C']).to_ascii_lowercase();
    let body = text.strip_prefix('@').map_or(text.as_str(), str::trim_start);
    match body {
        "infinity" | "+infinity" => return Ok(Interval::infinite(false)),
        "-infinity" => return Ok(Interval::infinite(true)),
        _ => {}
    }
    let result = match body.strip_prefix('p') {
        Some(iso) => parse_iso(iso),
        None => parse_words(body, fields),
    };
    match result {
        Some(Ok(v)) => Ok(v),
        Some(Err(())) => Err(sql_err("22015", format!("interval field value out of range: \"{s}\""))),
        None => Err(sql_err("22007", format!("invalid input syntax for type interval: \"{s}\""))),
    }
}

/// Kawałek tekstu: słowo albo „liczbopodobny” ciąg (liczba, czas `H:M:S`, `Y-M`).
fn tokens(s: &str) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    for chunk in s.split_ascii_whitespace() {
        let mut rest = chunk;
        while !rest.is_empty() {
            let b = rest.as_bytes();
            let n = if b[0].is_ascii_alphabetic() {
                b.iter().take_while(|c| c.is_ascii_alphabetic()).count()
            } else if b[0].is_ascii_digit() || matches!(b[0], b'+' | b'-' | b'.') {
                1 + b[1..].iter().take_while(|c| c.is_ascii_digit() || matches!(c, b'.' | b':' | b'-')).count()
            } else {
                return None;
            };
            out.push(&rest[..n]);
            rest = &rest[n..];
        }
    }
    Some(out)
}

fn is_number_like(t: &str) -> bool {
    !t.as_bytes()[0].is_ascii_alphabetic()
}

fn parse_words(s: &str, fields: IntervalFields) -> Step<Interval> {
    use IntervalFields::*;
    let toks = tokens(s)?;
    if toks.is_empty() {
        return None;
    }
    let mut acc = Acc::default();
    let mut negate = false;
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i];
        let next = toks.get(i + 1).copied();
        if !is_number_like(t) {
            // „ago” tylko na końcu
            if t != "ago" || i + 1 != toks.len() || i == 0 {
                return None;
            }
            negate = true;
            i += 1;
            continue;
        }
        let unsigned = t.trim_start_matches(['+', '-']);
        if unsigned.contains(':') {
            acc.mark(Unit::Hour as u32 | Unit::Minute as u32 | Unit::Second as u32)?;
            match time(t, fields)? {
                Ok(us) => acc.micros += us,
                Err(()) => return Some(Err(())),
            }
            i += 1;
            continue;
        }
        if unsigned.contains('-') {
            // SQL: `lata-miesiące`
            let neg = t.starts_with('-');
            let (y, m) = unsigned.split_once('-')?;
            let (Some(Ok(y)), Some(Ok(m))) = (number(y), number(m)) else { return None };
            if y.frac != 0.0 || m.frac != 0.0 {
                return None;
            }
            if m.int >= 12 {
                return Some(Err(()));
            }
            acc.mark(Unit::Year as u32 | Unit::Month as u32)?;
            acc.months += (y.int * 12 + m.int) * if neg { -1 } else { 1 };
            i += 1;
            continue;
        }
        let n = match number(t)? {
            Ok(n) => n,
            Err(()) => return Some(Err(())),
        };
        match next {
            Some(w) if !is_number_like(w) && w != "ago" => {
                acc.apply(n, unit(w)?)?;
                i += 2;
            }
            // `1 12:00:00` = dzień i czas
            Some(w) if w.trim_start_matches(['+', '-']).contains(':') => {
                if n.frac != 0.0 {
                    return None;
                }
                acc.mark(Unit::Day as u32)?;
                acc.days += n.int;
                i += 1;
            }
            Some(w) if w != "ago" => return None,
            _ => {
                // sama liczba: jednostka to ostatnie pole typu (bez pól – sekundy)
                let u = match fields {
                    Year => Unit::Year,
                    Month | YearToMonth => Unit::Month,
                    Day => Unit::Day,
                    Hour | DayToHour => Unit::Hour,
                    Minute | HourToMinute | DayToMinute => Unit::Minute,
                    _ => Unit::Second,
                };
                acc.apply(n, u)?;
                i += 1;
            }
        }
    }
    Some(acc.finish(negate))
}

/// `[+-]H:M[:S[.f]]` (godziny bez limitu); `M:S.f` przy `MINUTE TO SECOND` albo gdy drugie pole ma ułamek.
fn time(t: &str, fields: IntervalFields) -> Step<i128> {
    let (neg, body) = match t.as_bytes()[0] {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    let parts: Vec<&str> = body.split(':').collect();
    let whole = |p: &str| -> Option<i128> {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.len() > 18 {
            return None;
        }
        p.parse().ok()
    };
    let seconds = |p: &str| -> Option<(i128, f64)> {
        let (s, f) = p.split_once('.').unwrap_or((p, ""));
        if !f.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some((whole(s)?, if f.is_empty() { 0.0 } else { format!("0.{f}").parse().ok()? }))
    };
    let (h, m, (s, f)) = match parts.as_slice() {
        [a, b] if fields == IntervalFields::MinuteToSecond || b.contains('.') => (0, whole(a)?, seconds(b)?),
        [a, b] => (whole(a)?, whole(b)?, (0, 0.0)),
        [a, b, c] => (whole(a)?, whole(b)?, seconds(c)?),
        _ => return None,
    };
    if (parts.len() == 3 || h != 0) && m >= 60 || s >= 60 {
        return Some(Err(()));
    }
    let us = h * i128::from(HOUR) + m * i128::from(MINUTE) + s * i128::from(SECOND) + rint(f * 1e6);
    Some(Ok(if neg { -us } else { us }))
}

/// ISO 8601 po literze `P`: `1Y2M3W4DT5H6M7.5S` (każda liczba z własnym znakiem i ułamkiem).
fn parse_iso(s: &str) -> Step<Interval> {
    if s.is_empty() {
        return None;
    }
    let mut acc = Acc::default();
    let mut date = true;
    let mut rest = s;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('t') {
            if !date || r.is_empty() {
                return None;
            }
            date = false;
            rest = r;
            continue;
        }
        let n = rest.bytes().enumerate().take_while(|&(i, c)| c.is_ascii_digit() || c == b'.' || (i == 0 && (c == b'-' || c == b'+'))).count();
        if n == 0 {
            return None;
        }
        let num = match number(&rest[..n])? {
            Ok(v) => v,
            Err(()) => return Some(Err(())),
        };
        let u = match (date, rest.as_bytes().get(n)) {
            (true, Some(b'y')) => Unit::Year,
            (true, Some(b'm')) => Unit::Month,
            (true, Some(b'w')) => Unit::Week,
            (true, Some(b'd')) => Unit::Day,
            (false, Some(b'h')) => Unit::Hour,
            (false, Some(b'm')) => Unit::Minute,
            (false, Some(b's')) => Unit::Second,
            // postać „alternatywna” (P0001-02-03T04:05:06) nie jest obsługiwana
            _ => return None,
        };
        acc.apply(num, u)?;
        rest = &rest[n + 1..];
    }
    Some(acc.finish(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iv(s: &str) -> String {
        Interval::parse(s).map_or_else(|e| e.sqlstate().to_string(), |v| v.to_string())
    }

    #[test]
    fn text_like_postgres() {
        for (input, out) in [
            ("1 day", "1 day"),
            ("2 days", "2 days"),
            ("0", "00:00:00"),
            ("1 year 2 months 3 days 4 hours 5 minutes 6 seconds", "1 year 2 mons 3 days 04:05:06"),
            ("-1 year 2 mons", "-10 mons"),
            ("-1 mon 2 days", "-1 mons +2 days"),
            ("1 year -2 days", "1 year -2 days"),
            ("1 day -2 hours", "1 day -02:00:00"),
            ("-1 day 2 hours", "-1 days +02:00:00"),
            ("-2 hours", "-02:00:00"),
            ("1.5 hours", "01:30:00"),
            ("1.5 days", "1 day 12:00:00"),
            ("1.5 months", "1 mon 15 days"),
            ("1.5 years", "1 year 6 mons"),
            ("1 week", "7 days"),
            ("1.5 weeks", "10 days 12:00:00"),
            ("2 weeks ago", "-14 days"),
            ("1 day 2 hours ago", "-1 days -02:00:00"),
            ("@ 1 hour", "01:00:00"),
            ("10", "00:00:10"),
            ("1.25", "00:00:01.25"),
            ("100:00:00", "100:00:00"),
            ("1 12:00:00", "1 day 12:00:00"),
            ("-01:02:03.5", "-01:02:03.5"),
            ("1:30", "01:30:00"),
            ("1-2", "1 year 2 mons"),
            ("-1-2", "-1 years -2 mons"),
            ("3days", "3 days"),
            ("500 ms", "00:00:00.5"),
            ("1 decade", "10 years"),
            ("1 century 1 millennium", "1100 years"),
            ("P1Y2M3DT4H5M6S", "1 year 2 mons 3 days 04:05:06"),
            ("PT1.5S", "00:00:01.5"),
            ("PT90M", "01:30:00"),
            ("P1W", "7 days"),
            ("P-1D", "-1 days"),
            ("PT36H", "36:00:00"),
            ("0.000001 seconds", "00:00:00.000001"),
            // błędy
            ("", "22007"),
            ("day", "22007"),
            ("1 day 2 days", "22007"),
            ("1 fortnight", "22007"),
            ("1 hour 01:00:00", "22007"),
            ("P", "22007"),
            ("P1H", "22007"),
            ("ago 1 day", "22007"),
            ("1-12", "22015"),
            ("99999999999999999999 days", "22015"),
            ("3000000000 days", "22015"),
            ("1:60:00", "22015"),
        ] {
            assert_eq!(iv(input), out, "{input:?}");
        }
    }

    /// Losowe interwały: tekst wraca do tej samej wartości, a kolejność kluczy to kolejność porównania.
    #[test]
    fn random_text_roundtrip_and_key_order() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut values = Vec::new();
        for _ in 0..5000 {
            let pick = |n: u64, r: u64| (r % (2 * n + 1)) as i64 - n as i64;
            let scale = [1, 1000, 1_000_000, 100_000_000_000, i64::MAX as u64 / 2][(next() % 5) as usize];
            let v = Interval::new(pick(400, next()) as i32, pick(40, next()) as i32, pick(scale, next()));
            let text = v.to_string();
            assert_eq!(Interval::parse(&text).unwrap(), v, "{text}");
            values.push(v);
        }
        // śmieci na wejściu: błąd, nigdy panika
        let alphabet: Vec<char> = "0123456789 .:-+@pPtTyYmMwWdDhHsS agoday hours ą\t".chars().collect();
        for _ in 0..20_000 {
            let len = (next() % 24) as usize;
            let text: String = (0..len).map(|_| alphabet[(next() % alphabet.len() as u64) as usize]).collect();
            let _ = parse(&text, IntervalFields::All);
            let _ = parse(&text, IntervalFields::MinuteToSecond);
        }
        let key = |v: &Interval| {
            let mut out = Vec::new();
            super::super::codec::push_key(&mut out, &super::super::types::Value::Interval(*v));
            out
        };
        for w in values.windows(2) {
            assert_eq!(key(&w[0]).cmp(&key(&w[1])), w[0].span().cmp(&w[1].span()), "{} vs {}", w[0], w[1]);
        }
    }

    #[test]
    fn fields_and_precision() {
        use IntervalFields::*;
        let v = |s: &str, f, p| parse(s, f).unwrap().fit(f, p).unwrap().to_string();
        assert_eq!(v("5", Hour, None), "05:00:00");
        assert_eq!(v("5", Day, None), "5 days");
        assert_eq!(v("5", YearToMonth, None), "5 mons");
        assert_eq!(v("1:30", MinuteToSecond, None), "00:01:30");
        assert_eq!(v("1 year 2 mons 3 days 04:05:06", Year, None), "1 year");
        assert_eq!(v("1 year 2 mons 3 days 04:05:06", DayToHour, None), "1 year 2 mons 3 days 04:00:00");
        assert_eq!(v("1.23456789 seconds", Second, Some(2)), "00:00:01.23");
        assert_eq!(v("-1.235 seconds", All, Some(2)), "-00:00:01.24");
        assert_eq!(v("1.5 seconds", All, Some(0)), "00:00:02");
    }

    #[test]
    fn arithmetic_like_postgres() {
        let p = |s: &str| Interval::parse(s).unwrap();
        assert_eq!(p("1 mon").mul(1.5).unwrap().to_string(), "1 mon 15 days");
        assert_eq!(p("1 day").mul(1.5).unwrap().to_string(), "1 day 12:00:00");
        assert_eq!(p("1 mon").div(3.0).unwrap().to_string(), "10 days");
        assert_eq!(p("1 hour").div(7.0).unwrap().to_string(), "00:08:34.285714");
        assert_eq!(p("1 day").div(0.0).unwrap_err().sqlstate(), "22012");
        assert_eq!(p("35 days 25 hours").justify_hours().unwrap().to_string(), "36 days 01:00:00");
        assert_eq!(p("35 days").justify_days().unwrap().to_string(), "1 mon 5 days");
        assert_eq!(p("1 mon -1 hour").justify_interval().unwrap().to_string(), "29 days 23:00:00");
        assert_eq!(p("1 day").span(), p("24 hours").span());
        assert!(p("1 mon").span() > p("29 days").span());
        // 31 stycznia + 1 miesiąc = 29 lutego (rok przestępny), + 30 dni = 1 marca
        let jan31 = datetime::days_from_civil(2024, 1, 31) * DAY;
        assert_eq!(datetime::timestamp_text(add_to_timestamp(jan31, &p("1 mon")).unwrap()), "2024-02-29 00:00:00");
        assert_eq!(datetime::timestamp_text(add_to_timestamp(jan31, &p("30 days")).unwrap()), "2024-03-01 00:00:00");
        let t = |y, m, d| datetime::days_from_civil(y, m, d) * DAY;
        assert_eq!(between(t(2024, 3, 1) + HOUR, t(2024, 1, 1)).unwrap().to_string(), "60 days 01:00:00");
        assert_eq!(between(t(2024, 1, 1), t(2024, 1, 2) + HOUR).unwrap().to_string(), "-1 days -01:00:00");
        assert_eq!(age(t(2024, 3, 15), t(2023, 1, 31), false).unwrap().to_string(), "1 year 1 mon 15 days");
        assert_eq!(age(t(2023, 1, 31), t(2024, 3, 15), true).unwrap().to_string(), "-1 years -1 mons -15 days");
        assert_eq!(age(t(2001, 4, 10), t(1957, 6, 13), false).unwrap().to_string(), "43 years 9 mons 27 days");
        assert_eq!(add_to_time(23 * HOUR, &p("2 hours"), false).unwrap(), HOUR);
        assert_eq!(add_to_time(HOUR, &p("-2 hours"), false).unwrap(), 23 * HOUR);
    }
}
