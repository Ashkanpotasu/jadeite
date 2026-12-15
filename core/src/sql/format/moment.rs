//! `to_char` chwil (data, czas, znacznik czasu) i interwałów (0.6.0) – jeden kod dla obu, jak w PostgreSQL.
//! Wzorzec: `FM`/`TM` działają tylko na następne pole, `TH`/`th` (i `SP`, ignorowane) tylko na poprzednie. Słowo kluczowe musi być
//! całe wielkimi albo całe małymi literami (nazwy dni i miesięcy także `Month`, `Dy`); wszystko inne jest zwykłym tekstem.

use super::super::datetime::{DAY, civil_from_days};
use super::super::interval::Interval;
use super::super::types::Value;
use super::{Case, DAYS, MONTHS, apply_case, case_of, roman};
use crate::error::{Result, sql_err};

/// Słowa kluczowe, najdłuższe najpierw.
const WORDS: &[&str] = &[
    "Y,YYY", "MONTH", "SSSSS", "IYYY", "YYYY", "SSSS", "IDDD", "HH24", "HH12", "A.M.", "P.M.", "A.D.", "B.C.", "DDD", "DAY", "YYY", "IYY",
    "MON", "TZH", "TZM", "FF1", "FF2", "FF3", "FF4", "FF5", "FF6", "YY", "IY", "RM", "WW", "IW", "ID", "CC", "HH", "MI", "SS", "MS", "US",
    "AM", "PM", "AD", "BC", "MM", "DD", "DY", "OF", "TZ", "FX", "Y", "I", "D", "W", "J", "Q",
];

struct Key {
    word: &'static str,
    case: Case,
    /// `FM`: bez zer i spacji dopełniających.
    fm: bool,
    /// `TM`: nazwy w języku bazy; u nas zawsze angielskie, ale bez spacji dopełniających.
    tm: bool,
    th: Option<Case>,
}

enum Node {
    Key(Key),
    Lit(char),
}

fn keyword(rest: &str) -> Option<(&'static str, Case)> {
    WORDS.iter().find_map(|word| {
        let text = rest.get(..word.len())?;
        let titled = matches!(*word, "MONTH" | "MON" | "DAY" | "DY") && text == apply_case(word, Case::Title);
        (text == *word || titled || text == word.to_ascii_lowercase()).then(|| (*word, if titled { Case::Title } else { case_of(text) }))
    })
}

fn parse(pattern: &str) -> Vec<Node> {
    let mut out = Vec::new();
    let mut rest = pattern;
    while !rest.is_empty() {
        let (mut fm, mut tm) = (false, false);
        if let Some(r) = rest.strip_prefix("FM").or_else(|| rest.strip_prefix("fm")) {
            (fm, rest) = (true, r);
        } else if let Some(r) = rest.strip_prefix("TM").or_else(|| rest.strip_prefix("tm")) {
            (tm, rest) = (true, r);
        }
        if let Some((word, case)) = keyword(rest) {
            rest = &rest[word.len()..];
            let mut th = None;
            for (suffix, case) in [("TH", Some(Case::Upper)), ("th", Some(Case::Lower)), ("SP", None)] {
                if let Some(r) = rest.strip_prefix(suffix) {
                    th = case;
                    rest = r;
                    break;
                }
            }
            out.push(Node::Key(Key { word, case, fm, tm, th }));
        } else if let Some(quoted) = rest.strip_prefix('"') {
            let mut chars = quoted.chars();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    // ukośnik na samym końcu wzorca jest zwykłym znakiem
                    '\\' => out.push(Node::Lit(chars.next().unwrap_or('\\'))),
                    c => out.push(Node::Lit(c)),
                }
            }
            rest = chars.as_str();
        } else {
            // poza cudzysłowem ukośnik znaczy coś tylko przed `"`
            let mut chars = rest.strip_prefix('\\').filter(|r| r.starts_with('"')).unwrap_or(rest).chars();
            out.extend(chars.next().map(Node::Lit));
            rest = chars.as_str();
        }
    }
    out
}

/// Chwila albo interwał rozłożone na pola. Pola interwału mogą być ujemne, a miesiąc i dzień – zerowe.
struct Fields {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    min: i64,
    sec: i64,
    micros: i64,
    /// Dzień roku; dla interwału przybliżona długość w dniach (miesiąc = 30 dni).
    year_day: i64,
    interval: bool,
    utc: bool,
}

/// Dzień juliański; działa też dla miesiąca 0 i pól ujemnych (dzielenie obcina w stronę zera, jak w PostgreSQL).
fn julian(year: i64, month: i64, day: i64) -> i64 {
    let (y, m) = if month > 2 { (year + 4800, month + 1) } else { (year + 4799, month + 13) };
    let century = y / 100;
    y * 365 - 32167 + y / 4 - century + century / 4 + 7834 * m / 256 + day
}

/// Poniedziałek pierwszego tygodnia ISO (tego, w którym jest 4 stycznia).
fn iso_start(year: i64) -> i64 {
    let jan4 = julian(year, 1, 4);
    jan4 - jan4.rem_euclid(7)
}

impl Fields {
    fn new(v: &Value) -> Result<Fields> {
        let (days, time, utc) = match v {
            Value::Date(d) => (i64::from(*d), 0, false),
            Value::Timestamp(us) => (us.div_euclid(DAY), us.rem_euclid(DAY), false),
            Value::Timestamptz(us) => (us.div_euclid(DAY), us.rem_euclid(DAY), true),
            // jak w PostgreSQL, gdzie `time` zamienia się tu niejawnie na interwał
            Value::Time(us) => return Ok(Fields::of_interval(&Interval::new(0, 0, *us))),
            Value::Interval(i) => return Ok(Fields::of_interval(i)),
            _ => return Err(sql_err("XX000", "to_char of a non-datetime value")),
        };
        let (year, month, day) = civil_from_days(days);
        let year_day = julian(year, month, day) - julian(year, 1, 1) + 1;
        Ok(Fields { year, month, day, year_day, interval: false, utc, ..Fields::of_interval(&Interval::new(0, 0, time)) })
    }

    fn of_interval(i: &Interval) -> Fields {
        let (months, day, time) = (i64::from(i.months()), i64::from(i.days()), i.micros());
        Fields {
            year: months / 12,
            month: months % 12,
            day,
            hour: time / 3_600_000_000,
            min: time / 60_000_000 % 60,
            sec: time / 1_000_000 % 60,
            micros: time % 1_000_000,
            year_day: months * 30 + day,
            interval: true,
            utc: false,
        }
    }

    fn julian(&self) -> i64 {
        julian(self.year, self.month, self.day)
    }

    fn iso_year(&self) -> i64 {
        let today = self.julian();
        if today < iso_start(self.year) {
            self.year - 1
        } else if today >= iso_start(self.year + 1) {
            self.year + 1
        } else {
            self.year
        }
    }

    fn render(&self, key: &Key) -> Result<String> {
        // liczba dopełniona zerami; liczba ujemna ma o jeden znak więcej (na minus)
        let signed = |n: i64, sign: i64, width: usize| match key.fm {
            true => n.to_string(),
            false => format!("{n:0w$}", w = width + usize::from(sign < 0)),
        };
        let number = |n: i64, width: usize| signed(n, n, width);
        let fixed = |n: i64, width: usize| signed(n, 0, width);
        let name = |s: &str, width: usize| {
            let s = apply_case(s, key.case);
            if key.fm || key.tm { s } else { format!("{s:width$}") }
        };
        let fraction = |digits: usize| format!("{:0digits$}", self.micros / 10i64.pow(6 - digits as u32));
        let date_only = matches!(
            key.word,
            "TZ" | "TZH" | "TZM" | "OF" | "AD" | "BC" | "A.D." | "B.C." | "MONTH" | "MON" | "DAY" | "DY" | "D" | "ID"
        );
        if self.interval && date_only {
            return Err(sql_err("22007", "invalid format specification for an interval value")
                .with_hint("Intervals are not tied to specific calendar dates."));
        }
        let week_day = (self.julian() + 1).rem_euclid(7); // 0 = niedziela
        let noon = self.hour % 24 >= 12;
        let mut out = match key.word {
            "AM" | "PM" => apply_case(if noon { "PM" } else { "AM" }, key.case),
            "A.M." | "P.M." => apply_case(if noon { "P.M." } else { "A.M." }, key.case),
            "HH" | "HH12" => signed(if self.hour % 12 == 0 { 12 } else { self.hour % 12 }, self.hour, 2),
            "HH24" => number(self.hour, 2),
            "MI" => number(self.min, 2),
            "SS" => number(self.sec, 2),
            "FF1" => fraction(1),
            "FF2" => fraction(2),
            "FF3" | "MS" => fraction(3),
            "FF4" => fraction(4),
            "FF5" => fraction(5),
            "FF6" | "US" => fraction(6),
            "SSSS" | "SSSSS" => (self.hour * 3600 + self.min * 60 + self.sec).to_string(),
            // sesja jest zawsze w UTC; `timestamp` bez strefy nie ma nazwy strefy
            "TZ" => if self.utc { apply_case("UTC", key.case) } else { String::new() },
            "TZH" => "+00".into(),
            "TZM" => "00".into(),
            "OF" => if key.fm { "+0" } else { "+00" }.into(),
            // lat przed naszą erą Jadeite nie ma
            "AD" | "BC" => apply_case("AD", key.case),
            "A.D." | "B.C." => apply_case("A.D.", key.case),
            "MONTH" => name(MONTHS[(self.month - 1) as usize], 9),
            "MON" => name(&MONTHS[(self.month - 1) as usize][..3], 0),
            "DAY" => name(DAYS[week_day as usize], 9),
            "DY" => name(&DAYS[week_day as usize][..3], 0),
            "MM" => number(self.month, 2),
            "DD" => fixed(self.day, 2),
            "DDD" => fixed(self.year_day, 3),
            "IDDD" => fixed(self.julian() - iso_start(self.iso_year()) + 1, 3),
            "D" => (week_day + 1).to_string(),
            "ID" => (if week_day == 0 { 7 } else { week_day }).to_string(),
            "WW" => fixed((self.year_day - 1) / 7 + 1, 2),
            "IW" => fixed((self.julian() - iso_start(self.iso_year())) / 7 + 1, 2),
            "W" => ((self.day - 1) / 7 + 1).to_string(),
            "Q" if self.month == 0 => return Ok(String::new()),
            "Q" => ((self.month - 1) / 3 + 1).to_string(),
            "CC" => number(if self.interval { self.year / 100 } else { (self.year - 1) / 100 + 1 }, 2),
            "Y,YYY" => format!("{},{:03}", self.year / 1000, self.year % 1000),
            "YYYY" => number(self.year, 4),
            "IYYY" => signed(self.iso_year(), self.year, 4),
            "YYY" => signed(self.year % 1000, self.year, 3),
            "IYY" => signed(self.iso_year() % 1000, self.year, 3),
            "YY" => signed(self.year % 100, self.year, 2),
            "IY" => signed(self.iso_year() % 100, self.year, 2),
            "Y" => (self.year % 10).to_string(),
            "I" => (self.iso_year() % 10).to_string(),
            "J" => self.julian().to_string(),
            "RM" => {
                // pełne lata to grudzień (ujemne – styczeń), a ujemne miesiące liczą się od końca roku
                let month = match (self.month, self.year) {
                    (0, 0) => return Ok(String::new()),
                    (0, y) => if y > 0 { 12 } else { 1 },
                    (m, _) => if m > 0 { m } else { 13 + m },
                };
                let s = apply_case(&roman(month), key.case);
                if key.fm { s } else { format!("{s:4}") }
            }
            _ => String::new(), // FX
        };
        if let Some(case) = key.th
            && !matches!(key.word, "RM" | "TZH" | "TZM" | "OF")
            && out.ends_with(|c: char| c.is_ascii_digit())
        {
            out.push_str(&apply_case(ordinal(&out), case));
        }
        Ok(out)
    }
}

/// Angielska końcówka liczebnika porządkowego.
fn ordinal(number: &str) -> &'static str {
    let digits = number.as_bytes();
    let teen = digits.len() > 1 && digits[digits.len() - 2] == b'1';
    match digits.last() {
        Some(b'1') if !teen => "st",
        Some(b'2') if !teen => "nd",
        Some(b'3') if !teen => "rd",
        _ => "th",
    }
}

/// Pusty wzorzec daje NULL, jak w PostgreSQL.
pub fn to_char_moment(v: &Value, pattern: &str) -> Result<Value> {
    if pattern.is_empty() {
        return Ok(Value::Null);
    }
    let fields = Fields::new(v)?;
    let mut out = String::new();
    for node in parse(pattern) {
        match node {
            Node::Lit(c) => out.push(c),
            Node::Key(key) => out.push_str(&fields.render(&key)?),
        }
    }
    Ok(Value::Text(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::datetime::days_from_civil;

    #[test]
    fn calendar_fields() {
        let at = |y, m, d| Fields::new(&Value::Date(days_from_civil(y, m, d) as i32)).unwrap();
        let f = at(2024, 2, 29);
        assert_eq!((f.julian(), f.year_day, f.iso_year()), (2_460_370, 60, 2024));
        assert_eq!(at(2021, 1, 1).iso_year(), 2020);
        assert_eq!(at(2024, 12, 30).iso_year(), 2025);
        // każdy dzień przez 400 lat: dzień juliański zgodny z kalendarzem
        for days in -60_000..90_000 {
            let f = Fields::new(&Value::Date(days)).unwrap();
            assert_eq!(f.julian(), i64::from(days) + 2_440_588);
        }
        assert_eq!(["1", "11", "22", "113", "1003"].map(ordinal), ["st", "th", "nd", "th", "rd"]);
    }

    #[test]
    fn extreme_intervals_do_not_overflow() {
        let all: String = WORDS.iter().filter(|w| !w.contains("TZ")).map(|w| format!("{w}TH ")).collect();
        for i in [Interval::new(i32::MIN, i32::MIN, i64::MIN), Interval::new(i32::MAX, i32::MAX, i64::MAX), Interval::new(0, 0, 0)] {
            for word in WORDS {
                let _ = to_char_moment(&Value::Interval(i), &format!("{word}TH FM{word}"));
            }
            assert!(to_char_moment(&Value::Interval(i), &all).is_err());
        }
    }
}
