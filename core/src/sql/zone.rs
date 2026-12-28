//! Strefy czasowe (0.6.0): nazwy z bazy IANA (`Europe/Warsaw`), skróty (`CET`, `MSK`) i zapis POSIX (`EST5EDT,M3.2.0,M11.1.0`).
//! Same dane daje crate `jiff-tzdb` (pliki TZif wbudowane w bibliotekę); czytanie i zasady wyboru przesunięcia są nasze,
//! z wynikami jak w PostgreSQL. Sekundy i mikrosekundy liczone od 1970 roku, przesunięcie dodatnie = na wschód od UTC.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use crate::sync::{Arc, PoisonError, RwLock};

use super::datetime::{DAY, civil_from_days, days_from_civil, is_finite};
use super::money::Currency;
use super::trigram::Limits;
use super::types::{DataType, Value};
use crate::error::{Result, sql_err};

const SECOND: i64 = 1_000_000;
const DAY_SECONDS: i64 = 86_400;
/// Do tego roku zmiany czasu z reguły są policzone z góry (potem liczone przy każdym pytaniu).
const LAST_YEAR: i64 = 2100;
/// Najdłuższa nazwa strefy (`TZ_STRLEN_MAX` w PostgreSQL).
const MAX_NAME: usize = 255;

/// Skróty stref o stałym przesunięciu (minuty na wschód od UTC): domyślna lista PostgreSQL 19 (`timezone_abbreviations = 'Default'`).
const FIXED: &[(i64, &str)] = &[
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

/// Skróty z tej samej listy, których przesunięcie zależy od daty: strefa, z której je brać.
const DATED: &[(&str, &str)] = &[
    ("America/Argentina/Buenos_Aires", "art arst"), ("America/Santiago", "clt"), ("America/Guyana", "gyt"), ("America/Asuncion", "pyt"),
    ("America/Caracas", "vet"), ("Antarctica/Davis", "davt"), ("Antarctica/Mawson", "mawt"), ("Asia/Yerevan", "amst"),
    ("Asia/Anadyr", "anast anat"), ("Asia/Baku", "azst azt"), ("Asia/Tbilisi", "gest get"), ("Asia/Irkutsk", "irkst irkt"),
    ("Asia/Bishkek", "kgt"), ("Asia/Krasnoyarsk", "krast krat"), ("Asia/Colombo", "lkt"), ("Asia/Magadan", "magst magt"),
    ("Asia/Novosibirsk", "novst novt"), ("Asia/Omsk", "omsst omst"), ("Asia/Kamchatka", "petst pett"), ("Asia/Singapore", "sgt"),
    ("Asia/Ashgabat", "tmt"), ("Asia/Ulaanbaatar", "ulat"), ("Asia/Vladivostok", "vlast vlat"), ("Asia/Yakutsk", "yakst yakt"),
    ("Asia/Yekaterinburg", "yekt"), ("Atlantic/Stanley", "fkst fkt"), ("Australia/Lord_Howe", "lhdt"), ("Europe/Moscow", "msk"),
    ("Europe/Volgograd", "volt"), ("Indian/Chagos", "iot"), ("Pacific/Rarotonga", "ckt"), ("Pacific/Easter", "easst east"),
    ("Pacific/Kosrae", "kost"), ("Pacific/Kiritimati", "lint"), ("Pacific/Niue", "nut"), ("Pacific/Fakaofo", "tkt"),
];

/// Strefa podana w SQL-u.
#[derive(Debug, Clone)]
pub enum Zone {
    /// Stałe przesunięcie w mikrosekundach.
    Fixed(i64),
    /// Skrót, którego znaczenie zmieniało się w czasie (`MSK`), i strefa, która je zna.
    Abbreviation(String, Arc<Rules>),
    Named(Arc<Rules>),
}

impl Zone {
    /// Najpierw skrót, potem nazwa z bazy stref, na końcu zapis POSIX – kolejność jak w PostgreSQL.
    pub fn find(name: &str) -> Result<Zone> {
        abbreviation(name).or_else(|| named(name)).ok_or_else(|| not_recognized(name))
    }

    /// Jak `find`, ale skrót zależny od daty oznacza całą swoją strefę (`date_trunc`, `date_add`, `generate_series`).
    pub fn find_rules(name: &str) -> Result<Zone> {
        Ok(match Zone::find(name)? {
            Zone::Abbreviation(_, rules) => Zone::Named(rules),
            zone => zone,
        })
    }

    /// Chwila (UTC) → czas na zegarze w strefie.
    pub fn to_local(&self, utc: i64) -> i64 {
        if !is_finite(utc) {
            return utc;
        }
        let t = utc.div_euclid(SECOND);
        utc.saturating_add(match self {
            Zone::Fixed(offset) => *offset,
            Zone::Named(rules) => rules.offset(t) * SECOND,
            Zone::Abbreviation(name, rules) => {
                rules.meaning(name, t).unwrap_or_else(|| rules.offset_of_local(t + rules.offset(t))) * SECOND
            }
        })
    }

    /// Czas na zegarze w strefie → chwila (UTC). Godzina pominięta wiosną liczy się według czasu sprzed zmiany,
    /// a powtórzona jesienią – według czasu po zmianie.
    pub fn to_utc(&self, local: i64) -> i64 {
        if !is_finite(local) {
            return local;
        }
        let t = local.div_euclid(SECOND);
        local.saturating_sub(match self {
            Zone::Fixed(offset) => *offset,
            Zone::Named(rules) => rules.offset_of_local(t) * SECOND,
            Zone::Abbreviation(name, rules) => {
                let offset = rules.offset_of_local(t);
                rules.meaning(name, t - offset).unwrap_or(offset) * SECOND
            }
        })
    }

    /// Czy przesunięcie zależy od daty (wtedy sama godzina ze strefą nie ma sensu).
    pub fn needs_date(&self) -> bool {
        matches!(self, Zone::Named(rules) if rules.kinds.iter().any(|k| k.offset != rules.kinds[0].offset))
    }
}

// ---------------------------------------------------------------- strefa sesji

/// Ustawienia sesji, od których zależy tekst wartości: strefa (`SET TIME ZONE`), zapis kwot (`SET lc_monetary`) i domyślna
/// konfiguracja pełnego tekstu, gdy choć jedno jest inne niż domyślne (UTC, dolar, `english`). Idą razem, bo potrzebne są w tych samych miejscach: w pamięci planów, w wyniku i w wątku.
#[derive(Debug)]
pub struct SessionZone {
    /// Nazwa pokazywana przez `SHOW TIME ZONE`.
    pub name: String,
    rules: Arc<Rules>,
    style: Style,
}

/// Ustawienia sesji inne niż strefa.
#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    /// `None` = dolar.
    pub money: Option<&'static Currency>,
    /// `default_text_search_config` ze schematem; `None` = `pg_catalog.english`.
    pub text: Option<Arc<str>>,
    /// Progi `pg_trgm.*`.
    pub limits: Limits,
}

impl Default for Style {
    fn default() -> Style {
        Style { money: None, text: None, limits: Limits::DEFAULT }
    }
}

/// Nazwa strefy domyślnej.
const UTC: &str = "UTC";

impl PartialEq for SessionZone {
    fn eq(&self, other: &SessionZone) -> bool {
        self.name == other.name && self.style == other.style
    }
}

impl SessionZone {
    /// Wartość `SET TIME ZONE`: nazwa, zapis POSIX, liczba godzin na wschód od UTC albo `INTERVAL '...'`. Sam skrót (`CEST`)
    /// nie wystarcza, bo nie mówi, kiedy zmienia się czas – tak samo w PostgreSQL. `None` = UTC.
    pub fn find(value: &str) -> Result<Option<Arc<SessionZone>>> {
        let invalid = || super::settings::invalid("TimeZone", value);
        let out_of_range = || invalid().with_detail("UTC timezone offset is out of range.");
        let interval = value.get(..8).filter(|w| w.eq_ignore_ascii_case("interval")).map(|_| value[8..].trim_start());
        let seconds = if let Some(text) = interval {
            let text = text.strip_prefix('\'').and_then(|t| t.strip_suffix('\'')).ok_or_else(invalid)?;
            let i: super::interval::Interval = text.parse()?;
            if i.months() != 0 {
                return Err(invalid().with_detail("Cannot specify months in time zone interval."));
            }
            if i.days() != 0 {
                return Err(invalid().with_detail("Cannot specify days in time zone interval."));
            }
            Some(i.micros() / SECOND)
        } else {
            let number = value.trim_start();
            let digits = number.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-' | '.'));
            number.parse::<f64>().ok().filter(|_| digits).map(|hours| (hours * 3600.0) as i64)
        };
        let (name, rules) = match seconds {
            Some(s) => {
                let name = offset_name(s);
                let rules = posix(&name).ok_or_else(out_of_range)?;
                (name, Arc::new(rules))
            }
            None => match jiff_tzdb::get(value) {
                Some((name, _)) => (name.to_string(), iana(name).ok_or_else(invalid)?),
                None if value.len() > MAX_NAME => return Err(invalid()),
                None => {
                    let name = value.to_ascii_uppercase();
                    let rules = posix(&name).ok_or_else(invalid)?;
                    (name, Arc::new(rules))
                }
            },
        };
        // tyle mieści `ZoneOffset` w Javie; prawdziwe strefy nie przekraczają 15 h
        if rules.kinds.iter().any(|k| k.offset.abs() > 18 * 3600) {
            return Err(out_of_range());
        }
        Ok((name != UTC).then(|| Arc::new(SessionZone { name, rules, style: Style::default() })))
    }

    /// Strefa `zone` (`None` = UTC) z pozostałymi ustawieniami `style`; `None` = wszystko domyślne.
    pub fn of(zone: Option<&SessionZone>, style: Style) -> Option<Arc<SessionZone>> {
        let (name, rules) = match zone {
            Some(z) if !z.is_utc() => (z.name.clone(), z.rules.clone()),
            _ if style == Style::default() => return None,
            _ => (UTC.to_string(), Arc::new(posix("UTC0")?)),
        };
        Some(Arc::new(SessionZone { name, rules, style }))
    }

    pub fn style(&self) -> &Style {
        &self.style
    }

    fn is_utc(&self) -> bool {
        self.name == UTC
    }

    /// Przesunięcie (sekundy na wschód od UTC) w chwili `us`.
    pub fn offset(&self, us: i64) -> i64 {
        self.rules.offset(us.div_euclid(SECOND))
    }
}

/// Nazwa strefy o stałym przesunięciu, np. `<+02>-02` (w zapisie POSIX znak jest odwrotny).
fn offset_name(seconds: i64) -> String {
    let s = seconds.unsigned_abs();
    let mut text = format!("{:02}", s / 3600);
    if !s.is_multiple_of(3600) {
        text.push_str(&format!(":{:02}", s / 60 % 60));
        if !s.is_multiple_of(60) {
            text.push_str(&format!(":{:02}", s % 60));
        }
    }
    if seconds < 0 { format!("<-{text}>+{text}") } else { format!("<+{text}>-{text}") }
}

/// Jak czytać literały bez strefy przy wiązaniu wyrażeń.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Literals {
    /// W strefie sesji.
    Session,
    /// W UTC: teksty zapisane w katalogu (widoki, CHECK, DEFAULT, indeksy) muszą znaczyć to samo w każdej sesji.
    Utc,
    /// Jak [`Utc`](Literals::Utc), w zapytaniu widoku i warunku polityki. Tam tekst zamieniany na `regconfig` dopiero przy wykonaniu
    /// (`x::regconfig`) szuka nazwy na ścieżce sesji, jak w PostgreSQL.
    View,
    /// Przy tworzeniu takiego tekstu: błąd, gdy w UTC literał znaczyłby co innego niż w strefie sesji.
    Stored,
}

thread_local! {
    /// Strefa sesji, której instrukcję wykonuje ten wątek (`None` = UTC). Zmienna wątku, bo strefy potrzebuje też tekst wartości
    /// ([`Display`](std::fmt::Display)) i porównanie, a te nie mają dostępu do ustawień.
    static CURRENT: RefCell<Option<Arc<SessionZone>>> = const { RefCell::new(None) };
    static LITERALS: Cell<Literals> = const { Cell::new(Literals::Session) };
    /// Wiązane wyrażenie daje wynik zależny od strefy sesji ([`watch`]).
    static USED: Cell<Dependence> = const { Cell::new(Dependence::None) };
}

/// Przywraca poprzednią strefę po zakończeniu instrukcji (także przez błąd albo panikę).
pub struct Entered(Option<Arc<SessionZone>>);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0.take());
    }
}

/// Ustawia strefę sesji na czas życia wyniku.
#[must_use]
pub fn enter(zone: &Option<Arc<SessionZone>>) -> Entered {
    Entered(CURRENT.replace(zone.clone()))
}

/// Strefa sesji, w której powstał wynik zapytania ([`Rows::zone`](super::Rows::zone)).
#[doc(hidden)]
#[derive(Debug, Clone, Default)]
pub struct RowsZone(pub(super) Option<Arc<SessionZone>>);

impl RowsZone {
    /// Wykonuje `f`, w którym tekst wartości i [`value_offset`] używają tej strefy.
    pub fn scope<T>(&self, f: impl FnOnce() -> T) -> T {
        let _zone = enter(&self.0);
        f()
    }
}

/// Przesunięcie `timestamptz` (sekundy na wschód od UTC) w strefie z [`RowsZone::scope`]; poza nim 0.
#[doc(hidden)]
pub fn value_offset(us: i64) -> i32 {
    CURRENT.with_borrow(|z| z.as_ref().filter(|_| is_finite(us)).map_or(0, |z| z.offset(us) as i32))
}

pub struct ReadingLiterals(Literals);

impl Drop for ReadingLiterals {
    fn drop(&mut self) {
        LITERALS.set(self.0);
    }
}

/// Ustawia sposób czytania literałów na czas życia wyniku.
#[must_use]
pub fn literals(mode: Literals) -> ReadingLiterals {
    ReadingLiterals(LITERALS.replace(mode))
}

/// Czy wiązane wyrażenie trafi do katalogu?
pub fn is_storing() -> bool {
    LITERALS.get() == Literals::Stored
}

/// Czy wiązane wyrażenie jest zapisane w katalogu albo właśnie tam trafia?
pub fn is_stored() -> bool {
    LITERALS.get() != Literals::Session
}

/// Czy to, co powstaje w trakcie wykonania, ma szukać nazw na ścieżce sesji? Tylko opisy tabel i domen są wspólne dla wszystkich ścieżek.
pub fn uses_session_path() -> bool {
    matches!(LITERALS.get(), Literals::Session | Literals::View)
}

/// Zamienia literał na wartość zgodnie z [`Literals`].
pub fn literal(text: &str, read: impl Fn() -> Result<Value>) -> Result<Value> {
    let mode = LITERALS.get();
    if mode == Literals::Session || is_default() {
        return read();
    }
    let in_utc = {
        let _utc = enter(&None);
        read()
    };
    if mode == Literals::Stored && let Ok(v) = read() && in_utc.as_ref().ok() != Some(&v) {
        let zoned = {
            let _dollars = enter(&CURRENT.with_borrow(|z| SessionZone::of(z.as_deref(), Style::default())));
            read().ok() == Some(v)
        };
        return Err(if zoned && !is_utc() {
            sql_err("0A000", format!("literal \"{text}\" depends on the session time zone and cannot be stored"))
                .with_hint("Add an explicit offset or time zone to the literal, or use SET TIME ZONE 'UTC'.")
        } else {
            sql_err("0A000", format!("literal \"{text}\" depends on lc_monetary and cannot be stored"))
                .with_hint("Use a number, for example 12.50::numeric::money, or RESET lc_monetary.")
        });
    }
    in_utc
}

/// Jak wynik wyrażenia zależy od strefy sesji.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub enum Dependence {
    None,
    /// Tylko przez skrót strefy (`AT TIME ZONE 'IST'`): strefa sesji może go rozumieć inaczej. W indeksie wolno (jak w PostgreSQL).
    Abbreviation,
    /// Wyrażenie STABLE – nie do indeksu.
    Session,
}

/// Zapisuje, że wiązane właśnie wyrażenie zależy od strefy sesji.
pub fn depends(how: Dependence) {
    if how > USED.get() {
        USED.set(how);
    }
}

/// `timestamptz`, tablica albo zakres takich wartości lub typ złożony z takim atrybutem: ich tekst zależy od strefy.
fn holds_moment(t: DataType) -> bool {
    match t {
        DataType::Domain(_) | DataType::Array(_) | DataType::Composite(_) | DataType::Range(_) | DataType::Multirange(_) => {
            t.holds(&|t| matches!(t, DataType::Timestamptz(_)))
        }
        t => matches!(t, DataType::Timestamptz(_)),
    }
}

/// Kwota (także w środku): jej tekst zależy od `lc_monetary`.
fn holds_money(t: DataType) -> bool {
    t == DataType::Money || t.holds(&|t| t == DataType::Money)
}

/// Czy literał typu `t` może znaczyć co innego w innej strefie albo walucie?
pub fn reads_session(t: DataType) -> bool {
    holds_moment(t) || t.holds(&|t| matches!(t, DataType::TimeTz(_) | DataType::Money))
}

/// Zależność, gdy wartość typu `from` zamienia się na `to` albo się z nim porównuje.
pub fn depends_on_types(from: DataType, to: DataType) {
    let clock = |t: DataType| t.holds(&|t| matches!(t, DataType::TimeTz(_)));
    // godzina bez strefy (także z tekstu) dostaje strefę sesji i dzisiejszą datę
    // jak w PostgreSQL każda zamiana kwoty jest STABLE, także na liczbę
    // tekst może być słowem `now` albo `today`
    let dated = |t: DataType| t.holds(&|t| t.is_moment() || t.is_clock());
    if (from.is_string() && dated(to)) || holds_moment(from) != holds_moment(to) || (clock(to) && !clock(from)) || holds_money(from) != holds_money(to) {
        depends(Dependence::Session);
    }
}

/// Wynik `bind` i zależność wyrażenia od strefy sesji.
pub fn watch<T>(bind: impl FnOnce() -> T) -> (T, Dependence) {
    let before = USED.replace(Dependence::None);
    let out = bind();
    (out, USED.replace(before))
}

/// Czy sesja jest w UTC (domyślnie tak)?
pub fn is_utc() -> bool {
    CURRENT.with_borrow(|z| z.as_ref().is_none_or(|z| z.is_utc()))
}

/// Czy sesja jest w UTC i pisze kwoty w dolarach?
pub fn is_default() -> bool {
    CURRENT.with_borrow(Option::is_none)
}

/// Zapis kwot w tej sesji; `None` = dolar.
pub fn currency() -> Option<&'static Currency> {
    CURRENT.with_borrow(|z| z.as_ref().and_then(|z| z.style.money))
}

/// `default_text_search_config` tej sesji; `None` = `pg_catalog.english`.
pub fn text_config() -> Option<Arc<str>> {
    CURRENT.with_borrow(|z| z.as_ref().and_then(|z| z.style.text.clone()))
}

/// Progi podobieństwa `pg_trgm.*` tej sesji.
pub fn limits() -> Limits {
    CURRENT.with_borrow(|z| z.as_ref().map_or(Limits::DEFAULT, |z| z.style.limits))
}

/// Strefa sesji; `None` = UTC.
pub fn session() -> Option<Zone> {
    CURRENT.with_borrow(|z| z.as_ref().filter(|z| !z.is_utc()).map(|z| Zone::Named(z.rules.clone())))
}

/// Przesunięcie strefy sesji (sekundy) i jej skrót w chwili `us`.
pub fn session_offset(us: i64) -> (i64, String) {
    CURRENT.with_borrow(|z| match z {
        None => (0, "UTC".into()),
        Some(z) => {
            let kind = &z.rules.kinds[z.rules.last_change(us.div_euclid(SECOND)).map_or(0, |c| c.1)];
            (kind.offset, kind.name.clone())
        }
    })
}

/// Chwila (UTC) → czas na zegarze w strefie sesji.
pub fn to_local(utc: i64) -> i64 {
    CURRENT.with_borrow(|z| z.as_ref().filter(|_| is_finite(utc)).map_or(utc, |z| utc.saturating_add(z.offset(utc) * SECOND)))
}

/// Czas na zegarze w strefie sesji → chwila (UTC).
pub fn to_utc(local: i64) -> i64 {
    CURRENT.with_borrow(|z| {
        z.as_ref().filter(|_| is_finite(local)).map_or(local, |z| local.saturating_sub(z.rules.offset_of_local(local.div_euclid(SECOND)) * SECOND))
    })
}

/// Dwie chwile na wspólnej osi: gdy tylko jedna ma strefę, druga jest czytana w strefie sesji (jak rzutowanie na `timestamptz`).
pub fn aligned(a: &Value, b: &Value) -> (i64, i64) {
    let (x, y) = (a.as_moment().unwrap_or_default(), b.as_moment().unwrap_or_default());
    match (matches!(a, Value::Timestamptz(_)), matches!(b, Value::Timestamptz(_))) {
        (true, false) => (x, to_utc(y)),
        (false, true) => (to_utc(x), y),
        _ => (x, y),
    }
}

/// Znacznik czasu ze strefą jako tekst: czas na zegarze sesji i przesunięcie, np. `2024-07-01 14:00:00+02`.
/// `iso` = postać ISO 8601 dla JSON-a (`T`, minuty przesunięcia zawsze).
pub fn timestamptz_text(us: i64, iso: bool) -> String {
    zoned_text(us, CURRENT.with_borrow(|z| z.as_ref().map_or(0, |z| z.offset(us))), iso)
}

/// Jak [`timestamptz_text`], ale z podanym przesunięciem (sekundy na wschód od UTC).
pub fn zoned_text(us: i64, offset: i64, iso: bool) -> String {
    if !is_finite(us) {
        return super::datetime::timestamp_text(us);
    }
    let local = us.saturating_add(offset * SECOND);
    let days = local.div_euclid(DAY);
    let (y, m, d) = civil_from_days(days);
    // na zachód od UTC początek 1 roku wypada jeszcze w 1 roku p.n.e.
    let (y, era) = if y > 0 { (y, "") } else { (1 - y, " BC") };
    let time = super::datetime::time_text(local.rem_euclid(DAY));
    format!("{y:04}-{m:02}-{d:02}{}{time}{}{era}", if iso { 'T' } else { ' ' }, offset_text(offset, iso))
}

/// Przesunięcie jako tekst, np. `+02`; `iso` = minuty zawsze (`+02:00`).
pub fn offset_text(offset: i64, iso: bool) -> String {
    let o = offset.unsigned_abs();
    let mut out = format!("{}{:02}", if offset < 0 { '-' } else { '+' }, o / 3600);
    if iso || !o.is_multiple_of(3600) {
        out.push_str(&format!(":{:02}", o / 60 % 60));
    }
    if !o.is_multiple_of(60) {
        out.push_str(&format!(":{:02}", o % 60));
    }
    out
}

pub fn not_recognized(name: &str) -> crate::error::Error {
    sql_err("22023", format!("time zone \"{name}\" not recognized"))
}

/// Skrót strefy, np. `CEST`; wielkość liter bez znaczenia. Strefa sesji ma pierwszeństwo: `IST` to w Kalkucie co innego niż w Izraelu.
pub fn abbreviation(name: &str) -> Option<Zone> {
    if name.len() > 6 || !name.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let name_in_session = CURRENT.with_borrow(|z| z.as_ref().and_then(|z| z.rules.abbreviation(name, &z.rules)));
    if name_in_session.is_some() {
        return name_in_session;
    }
    let is = |list: &str| list.split(' ').any(|z| z.eq_ignore_ascii_case(name));
    if let Some((minutes, _)) = FIXED.iter().find(|(_, list)| is(list)) {
        return Some(Zone::Fixed(minutes * 60 * SECOND));
    }
    let (zone, _) = DATED.iter().find(|(_, list)| is(list))?;
    Some(Zone::Abbreviation(name.to_ascii_uppercase(), iana(zone)?))
}

/// Pełna nazwa z bazy stref albo zapis POSIX.
pub fn named(name: &str) -> Option<Zone> {
    if name.len() > MAX_NAME {
        return None;
    }
    iana(name).or_else(|| posix(&name.to_ascii_uppercase()).map(Arc::new)).map(Zone::Named)
}

/// Strefa z bazy IANA; odczytana raz na proces (nazw jest skończenie wiele, więc pamięć nie rośnie bez końca).
fn iana(name: &str) -> Option<Arc<Rules>> {
    static LOADED: RwLock<BTreeMap<&str, Arc<Rules>>> = RwLock::new(BTreeMap::new());
    let (name, data) = jiff_tzdb::get(name)?;
    if let Some(rules) = LOADED.read().unwrap_or_else(PoisonError::into_inner).get(name) {
        return Some(rules.clone());
    }
    let rules = Arc::new(tzif(data)?);
    LOADED.write().unwrap_or_else(PoisonError::into_inner).insert(name, rules.clone());
    Some(rules)
}

/// Strefy z bazy IANA w chwili `now`: nazwa, skrót, przesunięcie w sekundach, czy czas letni (`pg_timezone_names`).
pub fn listed(now: i64) -> Vec<(&'static str, String, i64, bool)> {
    let t = now.div_euclid(SECOND);
    let one = |name: &'static str| {
        let rules = iana(name)?;
        let kind = &rules.kinds[rules.last_change(t).map_or(0, |c| c.1)];
        Some((name, kind.name.clone(), kind.offset, kind.summer))
    };
    jiff_tzdb::available().filter_map(one).collect()
}

/// Rodzaj czasu w strefie, np. CET albo CEST.
#[derive(Debug, PartialEq)]
struct Kind {
    /// Sekundy na wschód od UTC.
    offset: i64,
    name: String,
    summer: bool,
}

/// Historia zmian czasu w strefie i reguła na przyszłość.
#[derive(Debug)]
pub struct Rules {
    /// (chwila zmiany w sekundach UTC, numer rodzaju od tej chwili), rosnąco. Przed pierwszą zmianą obowiązuje rodzaj 0.
    changes: Vec<(i64, usize)>,
    kinds: Vec<Kind>,
    yearly: Option<Yearly>,
}

impl Rules {
    /// Ostatnia zmiana nie później niż `t`.
    fn last_change(&self, t: i64) -> Option<(i64, usize)> {
        let i = self.changes.partition_point(|c| c.0 <= t);
        let known = i.checked_sub(1).map(|i| self.changes[i]);
        match &self.yearly {
            Some(y) if i == self.changes.len() => {
                y.near(t).into_iter().rev().find(|c| c.0 <= t && known.is_none_or(|k| c.0 > k.0)).or(known)
            }
            _ => known,
        }
    }

    /// Pierwsza zmiana po `t`.
    fn next_change(&self, t: i64) -> Option<(i64, usize)> {
        let i = self.changes.partition_point(|c| c.0 <= t);
        self.changes.get(i).copied().or_else(|| self.yearly.as_ref()?.near(t).into_iter().find(|c| c.0 > t))
    }

    /// Przesunięcie w chwili `t`.
    fn offset(&self, t: i64) -> i64 {
        self.kinds[self.last_change(t).map_or(0, |c| c.1)].offset
    }

    /// Przesunięcie dla czasu na zegarze (`DetermineTimeZoneOffset`): porównujemy oba odczytania z najbliższą zmianą.
    fn offset_of_local(&self, local: i64) -> i64 {
        let start = local - DAY_SECONDS;
        let before = self.offset(start);
        let Some((change, kind)) = self.next_change(start) else { return before };
        let after = self.kinds[kind].offset;
        let (by_before, by_after) = (local - before, local - after);
        if by_before < change && by_after < change {
            before
        } else if by_before > change && by_after >= change {
            after
        } else {
            // godzina pominięta albo powtórzona
            before.min(after)
        }
    }

    /// Skrót używany w tej strefie (`this` = ta sama strefa).
    fn abbreviation(&self, name: &str, this: &Arc<Rules>) -> Option<Zone> {
        let mut offsets = self.kinds.iter().filter(|k| k.name.eq_ignore_ascii_case(name)).map(|k| k.offset);
        let first = offsets.next()?;
        Some(match offsets.all(|o| o == first) {
            true => Zone::Fixed(first * SECOND),
            false => Zone::Abbreviation(name.to_ascii_uppercase(), this.clone()),
        })
    }

    /// Co skrót znaczył w chwili `t`, a jeśli nie był wtedy używany – najbliżej wcześniej, potem później.
    fn meaning(&self, name: &str, t: i64) -> Option<i64> {
        let i = self.changes.partition_point(|c| c.0 <= t);
        let used = |kind: usize| (self.kinds[kind].name == name).then(|| self.kinds[kind].offset);
        let (past, future) = self.changes.split_at(i);
        past.iter().rev().find_map(|c| used(c.1)).or_else(|| used(0)).or_else(|| future.iter().find_map(|c| used(c.1)))
    }
}

/// Coroczna zmiana czasu (zapis POSIX): od kiedy do kiedy trwa czas letni.
#[derive(Debug)]
struct Yearly {
    start: Moment,
    end: Moment,
    standard: usize,
    summer: usize,
}

impl Yearly {
    fn near(&self, t: i64) -> [(i64, usize); 6] {
        let year = civil_from_days(t.div_euclid(DAY_SECONDS)).0;
        let [a, b] = self.year(year - 1);
        let [c, d] = self.year(year);
        let [e, f] = self.year(year + 1);
        [a, b, c, d, e, f]
    }

    /// Obie zmiany w roku, po kolei (na półkuli południowej lato kończy się przed początkiem następnego).
    fn year(&self, year: i64) -> [(i64, usize); 2] {
        let (start, end) = ((self.start.in_year(year), self.summer), (self.end.in_year(year), self.standard));
        if start.0 <= end.0 { [start, end] } else { [end, start] }
    }
}

/// Moment zmiany w roku.
#[derive(Debug)]
struct Moment {
    day: RuleDay,
    /// Sekundy od północy UTC dnia `day` (godzina na zegarze minus przesunięcie sprzed zmiany).
    time: i64,
}

#[derive(Debug)]
enum RuleDay {
    /// `Jn`: dzień 1–365, 29 lutego nie jest liczony.
    Julian(i64),
    /// `n`: dzień 0–365.
    Zero(i64),
    /// `Mm.w.d`: w-ty (5 = ostatni) dzień tygodnia d miesiąca m, 0 = niedziela.
    Weekday { month: i64, week: i64, day: i64 },
}

impl Moment {
    fn in_year(&self, year: i64) -> i64 {
        let days = match self.day {
            RuleDay::Julian(n) => {
                let first = if n >= 60 { days_from_civil(year, 3, 1) - 59 } else { days_from_civil(year, 1, 1) };
                first + n - 1
            }
            RuleDay::Zero(n) => days_from_civil(year, 1, 1) + n,
            RuleDay::Weekday { month, week, day } => {
                let first = days_from_civil(year, month, 1);
                let next = if month == 12 { days_from_civil(year + 1, 1, 1) } else { days_from_civil(year, month + 1, 1) };
                // 1970-01-01 to czwartek (4)
                let d = first + (day - (first + 4)).rem_euclid(7) + (week - 1) * 7;
                if d >= next { d - 7 } else { d }
            }
        };
        days * DAY_SECONDS + self.time
    }
}

/// Strefa w zapisie POSIX (wielkimi literami): `nazwa przesunięcie [nazwa letnia [przesunięcie] [,początek,koniec]]`.
/// Uwaga na znak: w POSIX `+` to na zachód, więc `UTC+3` = trzy godziny **za** UTC. Nazwa może być pusta (`+02`), jak w PostgreSQL.
fn posix(text: &str) -> Option<Rules> {
    let mut p = Posix(text);
    let name = p.name()?;
    let offset = -p.offset()?;
    let mut rules = Rules { changes: vec![], kinds: vec![Kind { offset, name, summer: false }], yearly: None };
    if p.0.is_empty() {
        return Some(rules);
    }
    let name = p.name().filter(|n| !n.is_empty())?;
    let summer = if p.0.is_empty() || p.0.starts_with([',', ';']) { offset + 3600 } else { -p.offset()? };
    if p.0.is_empty() {
        p.0 = ",M3.2.0,M11.1.0"; // domyślna reguła PostgreSQL: Stany Zjednoczone
    }
    if !(p.eat(',') || p.eat(';')) {
        return None;
    }
    let start = p.moment(offset)?;
    let end = p.eat(',').then(|| p.moment(summer))??;
    if !p.0.is_empty() {
        return None;
    }
    rules.kinds.push(Kind { offset: summer, name, summer: true });
    let yearly = Yearly { start, end, standard: 0, summer: 1 };
    // czas letni dłuższy niż rok (`XXX3EDT4,0/0,J365/23`) trwa zawsze
    let gap = |y: i64, length: i64| yearly.end.in_year(y) - yearly.start.in_year(y) >= length * DAY_SECONDS + offset - summer;
    if gap(2023, 365) && gap(2024, 366) {
        rules.kinds.remove(0);
    } else {
        rules.yearly = Some(yearly);
    }
    Some(rules)
}

struct Posix<'a>(&'a str);

impl Posix<'_> {
    fn eat(&mut self, c: char) -> bool {
        let rest = self.0.strip_prefix(c);
        self.0 = rest.unwrap_or(self.0);
        rest.is_some()
    }

    fn name(&mut self) -> Option<String> {
        let quoted = self.eat('<');
        let end = if quoted {
            self.0.find('>')?
        } else {
            self.0.find(|c: char| c.is_ascii_digit() || matches!(c, ',' | '-' | '+')).unwrap_or(self.0.len())
        };
        let name = self.0[..end].to_string();
        self.0 = &self.0[end + usize::from(quoted)..];
        Some(name)
    }

    fn number(&mut self, min: i64, max: i64) -> Option<i64> {
        let digits = self.0.bytes().take_while(u8::is_ascii_digit).count();
        let (n, rest) = self.0.split_at(digits);
        let n = n.parse().ok().filter(|n| (min..=max).contains(n))?;
        self.0 = rest;
        Some(n)
    }

    /// `[+-]hh[:mm[:ss]]` w sekundach.
    fn offset(&mut self) -> Option<i64> {
        let negative = self.eat('-');
        if !negative {
            self.eat('+');
        }
        let mut seconds = self.number(0, 167)? * 3600;
        if self.eat(':') {
            seconds += self.number(0, 59)? * 60;
            if self.eat(':') {
                seconds += self.number(0, 60)?;
            }
        }
        Some(if negative { -seconds } else { seconds })
    }

    /// `dzień[/godzina]`; `offset` = przesunięcie obowiązujące tuż przed zmianą.
    fn moment(&mut self, offset: i64) -> Option<Moment> {
        let day = if self.eat('J') {
            RuleDay::Julian(self.number(1, 365)?)
        } else if self.eat('M') {
            let month = self.number(1, 12)?;
            let week = self.eat('.').then(|| self.number(1, 5))??;
            let day = self.eat('.').then(|| self.number(0, 6))??;
            RuleDay::Weekday { month, week, day }
        } else {
            RuleDay::Zero(self.number(0, 365)?)
        };
        let time = if self.eat('/') { self.offset()? } else { 2 * 3600 };
        Some(Moment { day, time: time - offset })
    }
}

/// Plik TZif (RFC 9636): bierzemy drugą część, z czasami 64-bitowymi, i regułę POSIX z końca pliku.
fn tzif(data: &[u8]) -> Option<Rules> {
    let (_, counts) = header(data)?;
    let [isut, isstd, leap, times, types, chars] = counts;
    let data = data.get(44 + times * 5 + types * 6 + chars + leap * 8 + isstd + isut..)?;
    let (version, [isut, isstd, leap, times, types, chars]) = header(data)?;
    if version < b'2' {
        return None;
    }
    let body = data.get(44..)?;
    let (at, body) = body.split_at_checked(times * 8)?;
    let (kind, body) = body.split_at_checked(times)?;
    let (infos, body) = body.split_at_checked(types * 6)?;
    let (names, body) = body.split_at_checked(chars)?;
    let footer = body.get(leap * 12 + isstd + isut..)?;

    let mut kinds = Vec::with_capacity(types);
    for info in infos.as_chunks::<6>().0 {
        let offset = i32::from_be_bytes(info[..4].try_into().ok()?);
        let name = names.get(usize::from(info[5])..)?.split(|&b| b == 0).next()?;
        kinds.push(Kind { offset: offset.into(), name: String::from_utf8(name.to_vec()).ok()?, summer: info[4] != 0 });
    }
    let mut changes = Vec::with_capacity(times);
    for (at, &kind) in at.as_chunks::<8>().0.iter().zip(kind) {
        changes.push((i64::from_be_bytes(*at), usize::from(kind)));
    }
    if kinds.is_empty() || changes.iter().any(|c| c.1 >= kinds.len()) {
        return None;
    }
    let mut rules = Rules { changes, kinds, yearly: None };
    let footer = std::str::from_utf8(footer.strip_prefix(b"\n")?.strip_suffix(b"\n")?).ok()?;
    // reguła bez czasu letniego tylko powtarza ostatni rodzaj czasu
    if let Some(Rules { yearly: Some(mut yearly), kinds, .. }) = posix(footer) {
        let first = rules.kinds.len();
        rules.kinds.extend(kinds);
        (yearly.standard, yearly.summer) = (first, first + 1);
        let last = rules.changes.last().map_or(i64::MIN, |c| c.0);
        let from = if rules.changes.is_empty() { 1900 } else { civil_from_days(last.div_euclid(DAY_SECONDS)).0 };
        rules.changes.extend((from..=LAST_YEAR).flat_map(|y| yearly.year(y)).filter(|c| c.0 > last));
        rules.yearly = Some(yearly);
    }
    Some(rules)
}

/// Wersja i liczniki z nagłówka części pliku: isut, isstd, sekundy przestępne, zmiany, rodzaje, znaki nazw.
fn header(data: &[u8]) -> Option<(u8, [usize; 6])> {
    let head = data.get(..44).filter(|h| h.starts_with(b"TZif"))?;
    let mut counts = [0; 6];
    for (n, bytes) in counts.iter_mut().zip(head[20..].as_chunks::<4>().0) {
        *n = u32::from_be_bytes(*bytes) as usize;
    }
    Some((head[4], counts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bundled_zone_loads() {
        for name in jiff_tzdb::available() {
            let zone = iana(name).unwrap_or_else(|| panic!("{name}"));
            assert!(zone.changes.is_sorted_by(|a, b| a.0 < b.0), "{name}");
        }
        for (zone, _) in DATED {
            assert!(iana(zone).is_some(), "{zone}");
        }
        assert_eq!(FIXED.iter().map(|f| f.1.split(' ').count()).sum::<usize>(), 145);
        assert_eq!(DATED.iter().map(|d| d.1.split(' ').count()).sum::<usize>(), 50);
    }

    /// Zmiany policzone z góry i liczone z reguły muszą się zgadzać, a przeliczenie tam i z powrotem – wracać do tej samej chwili.
    #[test]
    fn yearly_rule_agrees_with_precomputed_changes() {
        for name in jiff_tzdb::available() {
            let full = iana(name).unwrap();
            let Some(y) = &full.yearly else { continue };
            let later = days_from_civil(2088, 1, 1) * DAY_SECONDS; // wcześniejsze bywają wpisane w danych wprost (Gaza: ramadan do 2086)
            for &(at, kind) in full.changes.iter().filter(|c| c.0 > later) {
                assert!(y.near(at).contains(&(at, kind)), "{name} {at}");
            }
            let zone = Zone::Named(full.clone());
            // 400 lat to pełny cykl kalendarza, więc rok 2090 i 2490 zachowują się tak samo
            let cycle = 146_097 * DAY_SECONDS * SECOND;
            for i in 0..400 {
                let t = (days_from_civil(2090, 1, 1) * DAY_SECONDS + i * 78_901) * SECOND;
                assert_eq!(zone.to_local(t) + cycle, zone.to_local(t + cycle), "{name}");
                assert_eq!(zone.to_utc(t) + cycle, zone.to_utc(t + cycle), "{name}");
            }
        }
    }

    #[test]
    fn posix_rules() {
        let offsets = |text: &str, days: &[(i64, i64)]| -> Vec<i64> {
            let r = posix(text).unwrap();
            days.iter().map(|&(m, d)| r.offset(days_from_civil(2024, m, d) * DAY_SECONDS) / 60).collect()
        };
        assert_eq!(offsets("EST5EDT", &[(1, 1), (7, 1), (12, 1)]), [-300, -240, -300]);
        assert_eq!(offsets("AEST-10AEDT,M10.1.0,M4.1.0/3", &[(1, 1), (7, 1), (12, 1)]), [660, 600, 660]);
        assert_eq!(offsets("XXX3EDT4,0/0,J365/23", &[(1, 1), (7, 1)]), [-240, -240]);
        assert_eq!(offsets("<+0330>-3:30", &[(1, 1)]), [210]);
        assert_eq!(offsets("+02", &[(1, 1)]), [-120]);
        for bad in ["", "ABC", "ABC168", "ABC1:60", "ABC1DEF,M1.1.0", "ABC1DEF,M13.1.0,M1.1.0", "<ABC", "ABC1,M3.2.0,M11.1.0", "ABC1DEF,J0,J1"] {
            assert!(posix(bad).is_none(), "{bad}");
        }
    }
}
