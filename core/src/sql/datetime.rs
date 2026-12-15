//! Daty i czas. Data = dni od 1970-01-01, znacznik czasu = mikrosekundy od 1970-01-01 00:00
//! (dla `TIMESTAMPTZ` w UTC), godzina = mikrosekundy od północy. Kalendarz gregoriański,
//! lata 1–294246. Strefa sesji to zawsze UTC; nazwy stref (np. `Europe/Warsaw`) nie są obsługiwane, a skróty
//! (`CET`, `EST`) tylko te o stałym przesunięciu.

use crate::error::{Error, Result, sql_err};

pub const DAY: i64 = 86_400_000_000;
/// 0001-01-01 i 294246-12-31.
pub const MIN_DATE: i32 = -719_162;
pub const MAX_DATE: i32 = 106_751_981;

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

/// Zaokrągla mikrosekundy do `precision` cyfr ułamka sekundy.
pub fn round_us(us: i64, precision: u8) -> i64 {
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

/// Skróty stref o stałym przesunięciu (minuty na wschód od UTC): domyślna lista PostgreSQL 19 (`timezone_abbreviations = 'Default'`).
const ZONES: &[(i64, &str)] = &[
    (-600, "hst taht"), (-570, "mart"), (-540, "akst gamt"), (-480, "akdt pst"), (-420, "mst pdt"), (-360, "cst galt mdt"),
    (-300, "act cdt cot est pet"), (-240, "amt ast bot edt"), (-210, "nft nst"), (-180, "adt bra brt clst gft pmst pyst uyt wgt"),
    (-150, "ndt"), (-120, "brst fnt pmdt uyst wgst"), (-60, "azot egt fnst"), (0, "azost egst gmt uct ut utc wet z zulu"),
    (60, "bst cet met mez wat wetdst"), (120, "bdst cest cetdst eet ist mest mesz metdst sast"), (180, "eat eest eetdst fet idt"),
    (210, "irt"), (240, "msd mut ret sct"), (270, "aft"), (300, "must mvt pkt tft tjt uzt"), (345, "npt"),
    (360, "almt bdt btt kgst pkst uzst xjt yekst"), (390, "mmt"), (420, "almst cxt ict wast"),
    (480, "awst bnt bort cct hkt myt pht wadt"), (525, "acwst"), (540, "awsst jayt jst kst pwt ulast wdt"), (570, "acst cast"),
    (600, "aest chut ddut kdt ligt mpt pgt trut yapt"), (630, "acdt acsst cadt lhst sadt"), (660, "aedt aesst pont vut"),
    (720, "fjt gilt mht nzst nzt tvt wakt wft"), (765, "chast"), (780, "fjst nzdt tot"), (825, "chadt"),
];

/// Skróty z tej samej listy, których przesunięcie zależy od daty – wymagają pełnej bazy stref, której Jadeite nie ma.
const DATED_ZONES: &str = "amst anast anat arst art azst azt ckt clt davt easst east fkst fkt gest get gyt iot irkst irkt kgt kost krast krat lhdt \
    lint lkt magst magt mawt msk novst novt nut omsst omst petst pett pyt sgt tkt tmt ulat vet vlast vlat volt yakst yakt yekt";

/// Przesunięcie (w mikrosekundach) skrótu strefy, np. `CEST`; wielkość liter bez znaczenia. `None` = nieznany skrót.
pub fn zone_abbreviation(name: &str) -> Option<Result<i64>> {
    let is = |list: &str| list.split(' ').any(|z| z.eq_ignore_ascii_case(name));
    if let Some((minutes, _)) = ZONES.iter().find(|(_, list)| is(list)) {
        return Some(Ok(minutes * 60_000_000));
    }
    is(DATED_ZONES).then(|| Err(sql_err("0A000", format!("time zone abbreviation \"{name}\" is not supported (its offset depends on the date)"))))
}

/// Format ISO: `2024-01-31`, `2024-01-31 12:30[:15[.123456]][+02[:00] | CET]` (także z `T`), `12:30[:15]`.
pub fn parse(s: &str, type_name: &str) -> Result<Parsed> {
    let invalid = || sql_err("22007", format!("invalid input syntax for type {type_name}: \"{s}\""));
    parse_inner(s).ok_or_else(invalid)?
}

pub fn range_error(s: &str) -> Error {
    sql_err("22008", format!("date/time field value out of range: \"{s}\""))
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
        match zone_abbreviation(t.0)? {
            Ok(offset) => p.offset = Some(offset),
            Err(e) => return Some(Err(e)),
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
        if !t.0.is_empty() {
            return None;
        }
        valid &= h < 16 && m < 60;
        p.offset = Some(sign * (h * 60 + m) * 60_000_000);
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
