//! Ustawienia sesji zmieniane przez `SET`: strefa czasowa (`TimeZone`, 0.6.0) i parametry wyszukiwania w indeksie HNSW
//! jak w pgvector (8d2).
//! Nazwy, wartości domyślne, zakresy i komunikaty błędów jak w PostgreSQL z pgvector.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use crate::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use crate::rowlock::{self, Locks};

use super::ast::{SetArg, Statement};
use super::exec::{ColumnInfo, Rows};
use super::roles::{self, Acting, Identity, RoleSource, Seat};
use super::routine;
use super::temp::{Temp, TempPath};
use super::tsobject;
use super::types::{DataType, Value};
use super::money::{self, Currency};
use super::trigram::Limits;
use super::zone::{SessionZone, Style};
use crate::SyncMode;
use crate::error::{Error, Result, sql_err};

/// Domyślna ścieżka wyszukiwania schematów (jak w PostgreSQL: `"$user", public`).
pub(crate) fn default_search_path() -> &'static Arc<[String]> {
    static DEFAULT: OnceLock<Arc<[String]>> = OnceLock::new();
    DEFAULT.get_or_init(|| Arc::from(["$user".to_string(), "public".to_string()]))
}

/// Nazwy i wartości z `ALTER ROLE ... SET`.
type Defaults = Arc<[(String, Vec<SetArg>)]>;

/// Limity pamięci dla sortowania, złączeń, grupowania i budowy indeksów (0.16.0, 28a).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MemoryLimits {
    /// `work_mem` w kB (domyślnie 4 MiB).
    pub(crate) work_kb: u32,
    /// `maintenance_work_mem` w kB (domyślnie 64 MiB).
    pub(crate) maintenance_kb: u32,
}

impl Default for MemoryLimits {
    fn default() -> MemoryLimits {
        MemoryLimits { work_kb: 4096, maintenance_kb: 65_536 }
    }
}

/// Wartości parametrów jednej sesji (albo transakcji – `SET LOCAL`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    pub(crate) hnsw: Hnsw,
    /// Limity pamięci (`work_mem`, `maintenance_work_mem`).
    pub(crate) mem: MemoryLimits,
    /// Strefa czasowa sesji; `None` = UTC (domyślna).
    pub(crate) zone: Option<Arc<SessionZone>>,
    /// `synchronous_commit`; `None` = tryb, z którym otwarto bazę ([`SyncMode`]).
    pub(crate) sync_commit: Option<&'static str>,
    /// `search_path`; `None` = domyślne `["$user", "public"]`.
    pub(crate) search_path: Option<Arc<[String]>>,
    /// Schemat tymczasowy sesji; `None` = bez sesji, więc bez tabel tymczasowych.
    temp: Option<Arc<TempPath>>,
    /// Jedyny katalog, w którym instrukcje SQL mogą czytać i tworzyć pliki (tryb serwerowy); `None` = bez ograniczeń.
    pub(crate) directory: Option<Arc<Path>>,
    /// `check_function_bodies = off`: `CREATE FUNCTION` nie sprawdza treści, więc funkcja może powstać przed swoimi tabelami.
    pub(crate) unchecked_bodies: bool,
    /// `row_security = off`: zapytanie ograniczone polityką jest błędem, zamiast po cichu pominąć wiersze.
    rows_off: bool,
    /// Własne parametry aplikacji (`SET app.user = 'jan'`) i `application_name`.
    own: Option<Arc<BTreeMap<String, String>>>,
    /// Rola, która się zalogowała, i role z `SET ROLE` i `SET SESSION AUTHORIZATION`; `None` = administrator.
    acting: Option<Arc<Acting>>,
    /// Ustawienia z `ALTER ROLE ... SET` zalogowanej roli: do nich, a nie do zwykłych domyślnych, wraca `RESET`.
    defaults: Option<Defaults>,
    /// Ścieżka z nazwą roli zamiast `"$user"`; `None` = jak w [`listed`](Settings::listed).
    own_path: Option<Arc<[String]>>,
}

/// Parametry `hnsw.*`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hnsw {
    /// `hnsw.ef_search`: ilu kandydatów trzyma wyszukiwanie w grafie (więcej = dokładniej i wolniej).
    pub(crate) ef_search: i32,
    pub(crate) iterative_scan: IterativeScan,
    /// `hnsw.max_scan_tuples`: ile wierszy najwyżej przejrzy skan iteracyjny.
    pub(crate) max_scan_tuples: i32,
    /// `hnsw.scan_mem_multiplier`: limit pamięci skanu iteracyjnego (wielokrotność podstawowego).
    pub(crate) scan_mem_multiplier: f64,
}

/// `hnsw.iterative_scan`: czy szukać dalej, gdy WHERE odrzuci część znalezionych wierszy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IterativeScan {
    Off,
    /// Wyniki mogą przyjść nie całkiem po kolei.
    RelaxedOrder,
    /// Wyniki ściśle po kolei odległości.
    StrictOrder,
}

impl Default for Hnsw {
    fn default() -> Hnsw {
        Hnsw { ef_search: 40, iterative_scan: IterativeScan::Off, max_scan_tuples: 20_000, scan_mem_multiplier: 1.0 }
    }
}

/// Parametry, które znamy (jak w PostgreSQL wielkość liter nie ma znaczenia).
const NAMES: [&str; 16] = ["TimeZone", "lc_monetary", "default_text_search_config", "row_security", "check_function_bodies", "synchronous_commit", "search_path", "work_mem", "maintenance_work_mem", "hnsw.ef_search", "hnsw.iterative_scan", "hnsw.max_scan_tuples", "hnsw.scan_mem_multiplier", "pg_trgm.similarity_threshold", "pg_trgm.word_similarity_threshold", "pg_trgm.strict_word_similarity_threshold"];

/// Co zrobić z inną wartością parametru, który istnieje tylko w PostgreSQL.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Other {
    /// Bez wpływu na wyniki, więc wystarczy ostrzeżenie.
    Ignore,
    /// Zmieniłaby wyniki albo znaczenie tekstu SQL, więc błąd.
    Refuse,
}

/// Parametry PostgreSQL, których tu nie ma czym ustawiać: nazwa i wartość opisująca to, jak naprawdę działa Jadeite.
const FIXED: &[(&str, &str, Other)] = &[
    ("backslash_quote", "safe_encoding", Other::Ignore),
    ("bytea_output", "hex", Other::Refuse),
    ("client_encoding", "UTF8", Other::Refuse),
    ("client_min_messages", "notice", Other::Ignore),
    ("DateStyle", "ISO, MDY", Other::Refuse),
    ("default_table_access_method", "heap", Other::Ignore),
    ("default_tablespace", "", Other::Ignore),
    ("default_toast_compression", "lz4", Other::Ignore),
    ("default_transaction_read_only", "off", Other::Refuse),
    ("default_with_oids", "off", Other::Refuse),
    ("effective_cache_size", "0", Other::Ignore),
    ("effective_io_concurrency", "0", Other::Ignore),
    ("extra_float_digits", "1", Other::Ignore),
    ("idle_in_transaction_session_timeout", "0", Other::Ignore),
    ("idle_session_timeout", "0", Other::Ignore),
    ("IntervalStyle", "postgres", Other::Refuse),
    ("jit", "off", Other::Ignore),
    ("lock_timeout", "0", Other::Ignore),
    ("max_parallel_maintenance_workers", "0", Other::Ignore),
    ("max_parallel_workers_per_gather", "0", Other::Ignore),
    ("pgcrypto.builtin_crypto_enabled", "on", Other::Refuse),
    ("random_page_cost", "0", Other::Ignore),
    ("server_encoding", "UTF8", Other::Refuse),
    ("standard_conforming_strings", "on", Other::Refuse),
    ("statement_timeout", "0", Other::Ignore),
    ("temp_buffers", "0", Other::Ignore),
    ("transaction_timeout", "0", Other::Ignore),
    ("xmloption", "content", Other::Ignore),
];

/// Rozpoznana nazwa parametru.
#[derive(Debug)]
enum Known {
    /// Jeden z [`NAMES`].
    Ours(&'static str),
    Fixed(&'static (&'static str, &'static str, Other)),
    /// Klucz w [`Settings::own`].
    Own(String),
}

impl Known {
    fn name(&self) -> &str {
        match self {
            Known::Ours(n) => n,
            Known::Fixed(f) => f.0,
            Known::Own(n) => n,
        }
    }
}

/// Znany parametr albo błąd jak w PostgreSQL.
fn lookup(name: &str) -> Result<Known> {
    let lower = name.to_lowercase();
    if let Some(n) = NAMES.iter().find(|n| n.eq_ignore_ascii_case(&lower)) {
        return Ok(Known::Ours(n));
    }
    if let Some(f) = FIXED.iter().find(|f| f.0.eq_ignore_ascii_case(&lower)) {
        return Ok(Known::Fixed(f));
    }
    if lower == "application_name" {
        return Ok(Known::Own(lower));
    }
    if lower.contains('.') {
        let invalid = |detail: &str| sql_err("42602", format!("invalid configuration parameter name \"{name}\"")).with_detail(detail);
        // rozszerzenia rezerwują swoje przedrostki (MarkGUCPrefixReserved)
        if let Some(prefix) = ["hnsw", "pg_trgm"].iter().find(|p| lower.split('.').next() == Some(p)) {
            return Err(invalid(&format!("\"{prefix}\" is a reserved prefix.")));
        }
        let word = |s: &str| {
            s.starts_with(|c: char| c.is_alphabetic() || c == '_') && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        };
        return match lower.split('.').all(word) {
            true => Ok(Known::Own(lower)),
            false => Err(invalid("Custom parameter names must be two or more simple identifiers separated by dots.")),
        };
    }
    Err(sql_err("0A000", format!("configuration parameter \"{name}\" is not supported")))
}

/// Czy `value` znaczy to samo, co jedyna wartość parametru?
fn same_value(fixed: &str, value: &str) -> bool {
    let plain = |s: &str| s.trim().to_lowercase().replace([' ', '-', '_'], "");
    let value = plain(value);
    let zero = |s: &str| s.trim_end_matches(char::is_alphabetic).parse::<f64>() == Ok(0.0);
    match fixed {
        "0" => zero(&value),
        "on" => matches!(value.as_str(), "on" | "true" | "yes" | "1"),
        "off" => matches!(value.as_str(), "off" | "false" | "no" | "0"),
        "UTF8" => matches!(value.as_str(), "utf8" | "unicode"),
        "ISO, MDY" => matches!(value.as_str(), "iso" | "iso,mdy" | "mdy" | "iso,us"),
        f => plain(f) == value,
    }
}

pub(super) fn invalid(name: &str, value: &str) -> Error {
    sql_err("22023", format!("invalid value for parameter \"{name}\": \"{value}\""))
}

/// Liczba całkowita jak `strtol` z podstawą 0: `0x..` szesnastkowo, `0..` ósemkowo.
fn strtol(t: &str) -> Option<i64> {
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let (radix, digits) = match digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        Some(hex) => (16, hex),
        None if digits.len() > 1 && digits.starts_with('0') => (8, &digits[1..]),
        None => (10, digits),
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let v = i64::from_str_radix(digits, radix).ok()?;
    Some(if neg { -v } else { v })
}

/// Liczba całkowita jak `parse_int` w PostgreSQL (ustawienia, parametry `WITH`): także `0x..`, `0..`
/// i ułamek (zaokrąglenie do parzystej).
pub(crate) fn parse_int(value: &str) -> Option<i64> {
    let t = value.trim();
    strtol(t).or_else(|| match t.parse::<f64>() {
        Ok(f) if f.is_finite() && !t.contains(char::is_alphabetic) => Some(f.round_ties_even().clamp(i64::MIN as f64, i64::MAX as f64) as i64),
        _ => None,
    })
}

fn int(name: &str, value: &str, min: i32, max: i32) -> Result<i32> {
    let v = parse_int(value).ok_or_else(|| invalid(name, value))?;
    if v < i64::from(min) || v > i64::from(max) {
        return Err(sql_err("22023", format!("{v} is outside the valid range for parameter \"{name}\" ({min} .. {max})")));
    }
    Ok(v as i32)
}

/// Formatuje limit pamięci podany w kB tak jak PostgreSQL (`4MB`, `1GB`, `64kB`).
fn format_memory_kb(kb: u32) -> String {
    if kb > 0 && kb.is_multiple_of(1024 * 1024) {
        format!("{}GB", kb / (1024 * 1024))
    } else if kb > 0 && kb.is_multiple_of(1024) {
        format!("{}MB", kb / 1024)
    } else {
        format!("{kb}kB")
    }
}

/// Parsuje limit pamięci jak PostgreSQL (`'64kB'`, `'4MB'`, `'1.5MB'`, `'1GB'`, `'4096'`). Jednostka domyślna: kB.
fn parse_memory_kb(name: &str, text: &str, min_kb: u32, max_kb: u32) -> Result<u32> {
    let s = text.trim();
    if s.is_empty() {
        return Err(invalid(name, text));
    }
    let split = s.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-'))).unwrap_or(s.len());
    let (num_str, unit_raw) = s.split_at(split);
    if num_str.is_empty() {
        return Err(invalid(name, text));
    }
    let unit = unit_raw.trim().to_ascii_lowercase();
    let mult_kb: f64 = match unit.as_str() {
        "" | "kb" => 1.0,
        "b" => 1.0 / 1024.0,
        "mb" => 1024.0,
        "gb" => 1024.0 * 1024.0,
        "tb" => 1024.0 * 1024.0 * 1024.0,
        _ => return Err(invalid(name, text)),
    };
    let val = num_str.parse::<f64>().map_err(|_| invalid(name, text))?;
    if !val.is_finite() {
        return Err(invalid(name, text));
    }
    let kb_f = val * mult_kb;
    let kb = if unit.is_empty() {
        if val.fract() != 0.0 || val < i64::MIN as f64 || val > i64::MAX as f64 {
            return Err(invalid(name, text));
        }
        val as i64
    } else {
        kb_f.round() as i64
    };
    if kb < i64::from(min_kb) || kb > i64::from(max_kb) {
        return Err(sql_err("22023", format!("{kb} is outside the valid range for parameter \"{name}\" ({min_kb} .. {max_kb})")));
    }
    Ok(kb as u32)
}

fn real(name: &str, value: &str, min: f64, max: f64) -> Result<f64> {
    let t = value.trim();
    let v: f64 = match t.parse() {
        Ok(v) if !t.contains(char::is_alphabetic) || t.contains(['e', 'E']) => v,
        _ => return Err(invalid(name, value)),
    };
    if !(min..=max).contains(&v) {
        return Err(sql_err("22023", format!("{v} is outside the valid range for parameter \"{name}\" ({min} .. {max})")));
    }
    Ok(v)
}

/// Próg o tej nazwie parametru.
fn threshold<'a>(limits: &'a mut Limits, key: &str) -> &'a mut f64 {
    match key {
        "pg_trgm.similarity_threshold" => &mut limits.similarity,
        "pg_trgm.word_similarity_threshold" => &mut limits.word,
        _ => &mut limits.strict_word,
    }
}

/// `pg_trgm.similarity_threshold` prosto z ustawień sesji; `None` = poza sesją.
pub(crate) fn similarity_threshold() -> Option<f64> {
    calling_session("show_limit").ok().map(|(handle, _)| handle.current().style().limits.similarity)
}

/// Zła wartość parametru wyliczeniowego, z podpowiedzią jak w PostgreSQL.
fn invalid_choice(name: &str, value: &str, choices: &str) -> Error {
    invalid(name, value).with_hint(format!("Available values: {choices}."))
}

/// `synchronous_commit`. Nie ma serwerów zapasowych, więc wszystkie wartości poza `off` znaczą to samo: czekaj na dysk.
fn sync_commit(name: &str, value: &str) -> Result<&'static str> {
    Ok(match value.to_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => "on",
        "off" | "false" | "no" | "0" => "off",
        "local" => "local",
        "remote_write" => "remote_write",
        "remote_apply" => "remote_apply",
        _ => return Err(invalid_choice(name, value, "local, remote_write, remote_apply, on, off")),
    })
}

/// Jak w PostgreSQL: pojedynczy pusty ciąg (`SET search_path = ''`) daje pustą listę;
/// poza tym każdy argument (identyfikator albo literał w apostrofach) jest jedną nazwą schematu.
fn parse_search_path(values: &[SetArg]) -> Result<Option<Arc<[String]>>> {
    if values.is_empty() {
        return Ok(None);
    }
    if matches!(values, [SetArg::String(s)] if s.is_empty()) {
        return Ok(Some(Arc::from([])));
    }
    let mut out = Vec::with_capacity(values.len());
    for v in values {
        let s = match v {
            SetArg::Ident(s) | SetArg::String(s) => s,
        };
        if s.contains('\0') {
            return Err(sql_err("42602", "invalid list syntax in parameter \"search_path\""));
        }
        out.push(s.clone());
    }
    Ok(Some(Arc::from(out)))
}

fn format_search_path(path: &[String]) -> String {
    let needs_quote = |s: &str| {
        s.is_empty()
            || !s.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
            || !s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    };
    path.iter()
        .map(|s| if needs_quote(s) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.clone() })
        .collect::<Vec<_>>()
        .join(", ")
}

impl Settings {
    /// Ustawienia nowej sesji: domyślne, z własnym schematem tymczasowym.
    fn of_session() -> Settings {
        Settings { temp: Some(Arc::new(TempPath::new(Arc::new(Temp::new()), default_search_path()))), ..Settings::default() }
    }

    /// Schemat tymczasowy sesji (być może jeszcze nieutworzony).
    pub(crate) fn temp(&self) -> Option<&Temp> {
        self.temp.as_ref().map(|t| &*t.temp)
    }

    /// To, co należy do sesji, a nie do jej ustawień: schemat tymczasowy i pamięć `currval`.
    pub(crate) fn temp_handle(&self) -> Option<Arc<Temp>> {
        self.temp.as_ref().map(|t| t.temp.clone())
    }

    /// Wartość `search_path` ustawiona przez użytkownika.
    fn listed(&self) -> &Arc<[String]> {
        self.search_path.as_ref().unwrap_or_else(|| default_search_path())
    }

    /// Aktywna ścieżka wyszukiwania schematów, razem ze schematem tymczasowym sesji ([`TempPath`]).
    pub(crate) fn search_path(&self) -> &[String] {
        self.path()
    }

    fn path(&self) -> &Arc<[String]> {
        self.temp.as_ref().map_or_else(|| self.own_path.as_ref().unwrap_or_else(|| self.listed()), |t| t.path())
    }

    /// Tani uchwyt `Arc` do ścieżki wyszukiwania (dla kluczy pamięci planów).
    pub(crate) fn search_path_key(&self) -> Arc<[String]> {
        self.path().clone()
    }

    /// Czy commit czeka, aż dane będą na dysku? `sync` = tryb, z którym otwarto bazę.
    pub(crate) fn waits_for_disk(&self, sync: SyncMode) -> bool {
        self.sync_commit.map_or(sync == SyncMode::Full, |v| v != "off")
    }

    pub(crate) fn work_mem(&self) -> usize {
        (self.mem.work_kb as usize).saturating_mul(1024)
    }

    pub(crate) fn maintenance_work_mem(&self) -> usize {
        (self.mem.maintenance_kb as usize).saturating_mul(1024)
    }

    /// Wartość parametru jako tekst (`SHOW`).
    pub(crate) fn show(&self, name: &str, sync: SyncMode) -> Result<String> {
        if name.eq_ignore_ascii_case("role") {
            return Ok(self.acting.as_ref().and_then(|a| a.role.as_ref()).map_or("none", |r| &r.1).into());
        }
        let key = match lookup(name)? {
            Known::Ours(n) => n,
            Known::Fixed(f) => return Ok(f.1.into()),
            Known::Own(n) => return self.show_own(&n, name),
        };
        Ok(match key {
            "check_function_bodies" => if self.unchecked_bodies { "off" } else { "on" }.into(),
            "row_security" => if self.rows_off { "off" } else { "on" }.into(),
            "synchronous_commit" => self.sync_commit.unwrap_or(if sync == SyncMode::Full { "on" } else { "off" }).into(),
            "TimeZone" => self.zone.as_ref().map_or("UTC", |z| &z.name).into(),
            "lc_monetary" => self.style().money.map_or(money::DOLLAR, |m| m.name).into(),
            "default_text_search_config" => self.style().text.map_or(tsobject::DEFAULT_CONFIG.into(), |t| t.to_string()),
            "search_path" => format_search_path(self.listed()),
            "work_mem" => format_memory_kb(self.mem.work_kb),
            "maintenance_work_mem" => format_memory_kb(self.mem.maintenance_kb),
            "hnsw.ef_search" => self.hnsw.ef_search.to_string(),
            "hnsw.iterative_scan" => match self.hnsw.iterative_scan {
                IterativeScan::Off => "off",
                IterativeScan::RelaxedOrder => "relaxed_order",
                IterativeScan::StrictOrder => "strict_order",
            }
            .into(),
            "hnsw.max_scan_tuples" => self.hnsw.max_scan_tuples.to_string(),
            "hnsw.scan_mem_multiplier" => self.hnsw.scan_mem_multiplier.to_string(),
            _ => threshold(&mut self.style().limits, key).to_string(),
        })
    }

    fn style(&self) -> Style {
        self.zone.as_ref().map_or_else(Style::default, |z| z.style().clone())
    }

    /// Własny parametr aplikacji. Jak w PostgreSQL: raz ustawiony w sesji zostaje znany i po `RESET` albo rollbacku jest pusty.
    fn show_own(&self, key: &str, name: &str) -> Result<String> {
        if let Some(v) = self.own.as_ref().and_then(|m| m.get(key)) {
            return Ok(v.clone());
        }
        let known = key == "application_name" || self.temp().is_some_and(|t| crate::cache::lock(&t.parameters).contains(key));
        match known {
            true => Ok(String::new()),
            false => Err(sql_err("42704", format!("unrecognized configuration parameter \"{name}\""))),
        }
    }

    /// `SET nazwa = wartości` (pusta lista = `DEFAULT`). Przy błędzie nic się nie zmienia.
    pub(crate) fn set(&mut self, name: &str, values: &[SetArg]) -> Result<()> {
        if values.is_empty()
            && let Some(own) = self.defaults.clone()
            && let Some((_, values)) = own.iter().find(|(n, v)| n.eq_ignore_ascii_case(name) && !v.is_empty())
        {
            return self.set(name, values);
        }
        let key = match lookup(name)? {
            Known::Ours(n) => n,
            Known::Fixed(&(name, fixed, other)) => {
                let value = values.iter().map(SetArg::as_str).collect::<Vec<_>>().join(", ");
                if other == Other::Refuse && !values.is_empty() && !same_value(fixed, &value) {
                    return Err(sql_err("0A000", format!("parameter \"{name}\" cannot be set to \"{value}\""))
                        .with_detail(format!("Jadeite always works as with \"{fixed}\".")));
                }
                return Ok(());
            }
            Known::Own(n) => {
                let own = Arc::make_mut(self.own.get_or_insert_default());
                match values {
                    [] => drop(own.remove(&n)),
                    [v] => drop(own.insert(n.clone(), v.as_str().into())),
                    _ => return Err(sql_err("22023", format!("SET {n} takes only one argument"))),
                }
                if let Some(t) = self.temp() {
                    crate::cache::lock(&t.parameters).insert(n);
                }
                return Ok(());
            }
        };
        if key == "search_path" {
            self.search_path = parse_search_path(values)?;
            self.refresh_path();
            return Ok(());
        }
        let default = Hnsw::default();
        let value = match values {
            [] => None,
            [v] => Some(v.as_str()),
            _ => return Err(sql_err("22023", format!("SET {key} takes only one argument"))),
        };
        match key {
            "check_function_bodies" | "row_security" => {
                let off = match value.map(|v| (same_value("on", v), same_value("off", v))) {
                    None | Some((true, _)) => false,
                    Some((_, true)) => true,
                    _ => return Err(sql_err("22023", format!("parameter \"{key}\" requires a Boolean value"))),
                };
                *(if key == "row_security" { &mut self.rows_off } else { &mut self.unchecked_bodies }) = off;
            }
            "TimeZone" => {
                let zone = value.map_or(Ok(None), SessionZone::find)?;
                self.zone = SessionZone::of(zone.as_deref(), self.style());
            }
            "lc_monetary" => {
                let money = value.map_or(Ok(None), Currency::find)?;
                self.zone = SessionZone::of(self.zone.as_deref(), Style { money, ..self.style() });
            }
            "default_text_search_config" => {
                let text = value.map_or(Ok(None), |v| tsobject::default_setting(v, self.path()))?;
                self.zone = SessionZone::of(self.zone.as_deref(), Style { text, ..self.style() });
            }
            "synchronous_commit" => self.sync_commit = value.map(|v| sync_commit(key, v)).transpose()?,
            "work_mem" => self.mem.work_kb = value.map_or(Ok(MemoryLimits::default().work_kb), |v| parse_memory_kb(key, v, 64, 2_147_483_647))?,
            "maintenance_work_mem" => {
                self.mem.maintenance_kb = value.map_or(Ok(MemoryLimits::default().maintenance_kb), |v| parse_memory_kb(key, v, 1024, 2_147_483_647))?
            }
            "hnsw.ef_search" => self.hnsw.ef_search = value.map_or(Ok(default.ef_search), |v| int(key, v, 1, 1000))?,
            "hnsw.max_scan_tuples" => {
                self.hnsw.max_scan_tuples = value.map_or(Ok(default.max_scan_tuples), |v| int(key, v, 1, i32::MAX))?;
            }
            "hnsw.iterative_scan" => {
                self.hnsw.iterative_scan = match value.map(|v| v.trim().to_lowercase()).as_deref() {
                    None => default.iterative_scan,
                    Some("off") => IterativeScan::Off,
                    Some("relaxed_order") => IterativeScan::RelaxedOrder,
                    Some("strict_order") => IterativeScan::StrictOrder,
                    Some(_) => return Err(invalid_choice(key, value.unwrap_or_default(), "off, relaxed_order, strict_order")),
                };
            }
            "hnsw.scan_mem_multiplier" => self.hnsw.scan_mem_multiplier = value.map_or(Ok(default.scan_mem_multiplier), |v| real(key, v, 1.0, 1000.0))?,
            _ => {
                let mut style = self.style();
                *threshold(&mut style.limits, key) = value.map_or_else(|| Ok(*threshold(&mut Limits::DEFAULT.clone(), key)), |v| real(key, v, 0.0, 1.0))?;
                self.zone = SessionZone::of(self.zone.as_deref(), style);
            }
        }
        Ok(())
    }

    /// `RESET ALL`.
    pub(crate) fn reset_all(&mut self) {
        // ról `RESET ALL` nie zmienia, jak w PostgreSQL
        *self = Settings { temp: self.temp.take(), directory: self.directory.take(), acting: self.acting.take(), ..Settings::default() }.with_defaults(self.defaults.take());
        self.refresh_path();
    }

    /// Ustawienia zalogowanej roli. Zła wartość (np. nieznany już parametr) nie blokuje logowania, tylko nie działa, jak w PostgreSQL.
    fn with_defaults(mut self, defaults: Option<Defaults>) -> Settings {
        for (name, values) in defaults.iter().flat_map(|d| d.iter()) {
            let _ = self.set(name, values);
        }
        self.defaults = defaults;
        self
    }

    /// Sesja, w której zalogowała się ta rola.
    fn log_in(&mut self, role: &roles::Role) {
        self.act_as(Some(Acting { login: Some((role.id, role.name.clone())), ..Acting::default() }));
        let list = role.settings.iter().map(|(n, values)| (n.clone(), values.iter().cloned().map(SetArg::String).collect()));
        *self = std::mem::take(self).with_defaults(Some(list.collect()));
    }

    /// Liczy ścieżki od nowa po zmianie `search_path` albo roli.
    fn refresh_path(&mut self) {
        // schematu o nazwie administratora nie szukamy: jego `"$user"` nigdy nic tu nie znaczyło
        let user = self.acting.as_ref().and_then(|a| a.name());
        self.own_path = user.filter(|_| self.listed().iter().any(|s| s == "$user")).map(|user| {
            self.listed().iter().map(|s| if s == "$user" { user.to_string() } else { s.clone() }).collect()
        });
        let path = self.own_path.as_ref().unwrap_or_else(|| self.listed());
        self.temp = self.temp.as_ref().map(|t| Arc::new(TempPath::new(t.temp.clone(), path)));
    }

    /// Role, z którymi działają instrukcje.
    pub(crate) fn identity(&self) -> Identity {
        Identity { rows_off: self.rows_off, ..self.acting.as_ref().map_or(Identity::ADMIN, |a| a.identity()) }
    }

    /// Te same ustawienia w funkcji `SECURITY DEFINER`: `"$user"` na ścieżce znaczy w niej schemat właściciela.
    pub(crate) fn for_definer(&self, id: u32, name: &str) -> Settings {
        let mut s = self.clone();
        let (login, session) = self.acting.as_ref().map(|a| (a.login.clone(), a.session.clone())).unwrap_or_default();
        s.act_as(Some(Acting { login, session, role: Some((id, name.into())) }));
        s
    }

    fn act_as(&mut self, acting: Option<Acting>) {
        self.acting = acting.map(Arc::new);
        self.refresh_path();
    }

    /// Wartości parametru dla `ALTER ROLE ... SET ... FROM CURRENT`.
    pub(crate) fn current_values(&self, name: &str) -> Result<Vec<String>> {
        if name.eq_ignore_ascii_case("search_path") {
            return Ok(self.listed().to_vec());
        }
        Ok(vec![self.show(name, SyncMode::Full)?])
    }
}

/// `SET` bez sesji (`Db::execute`): ustawienia żyją w sesji, a `Db` sesji nie ma.
pub(crate) fn no_session() -> Error {
    sql_err("0A000", "SET and RESET require a session: execute them through Db::session()")
}

/// Stan ustawień sesji: wartości sesji i otwarty blok transakcji.
#[derive(Debug)]
struct State {
    session: Settings,
    block: Option<Block>,
    /// Miejsce zalogowanej roli w jej limicie połączeń.
    seat: Option<Seat>,
}

/// Ustawienia w trakcie transakcji: stan sprzed niej (do przywrócenia przy rollbacku) i `SET LOCAL`.
/// Blok jest też właścicielem blokad wierszy transakcji (`FOR UPDATE` w READ COMMITTED sterownika JDBC).
#[derive(Debug)]
struct Block {
    saved: Settings,
    /// Wartości obowiązujące do końca transakcji; `SET` zmienia je razem z wartościami sesji.
    local: Option<Settings>,
    /// Numer właściciela blokad wierszy.
    owner: u64,
    /// Baza, w której transakcja ma blokady (zwalniane z końcem bloku).
    locks: Option<Arc<Locks>>,
}

impl Block {
    fn lock_count(&self) -> usize {
        self.locks.as_ref().map_or(0, |l| l.count(self.owner))
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        if let Some(l) = &self.locks {
            l.release_after(self.owner, 0);
        }
    }
}

/// Zapamiętane ustawienia sesji ([`SessionHandle::settings_mark`]).
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct SettingsMark(Marked, usize);

/// Stan sesji w chwili savepointu: `SET`, `SET LOCAL` i blokady doradcze transakcji.
pub(crate) type Marked = (Settings, Option<Settings>, super::temp::Mark);

/// Wspólny uchwyt ustawień jednej sesji: sesja, jej transakcje i połączenie JDBC widzą te same wartości.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct SessionHandle(Arc<Mutex<State>>);

impl Default for SessionHandle {
    fn default() -> SessionHandle {
        let session = Settings::of_session();
        let temp = session.temp_handle();
        let state = Arc::new(Mutex::new(State { session, block: None, seat: None }));
        if let Some(t) = temp {
            let _ = t.control.set(Control { state: Arc::downgrade(&state), sync: OnceLock::new() });
        }
        SessionHandle(state)
    }
}

impl SessionHandle {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ogranicza `BACKUP TO` i `COPY` do katalogu; ścieżki względne liczą się od niego. Ustawia to serwer, SQL nie może tego zmienić.
    #[doc(hidden)]
    pub fn confine_to(&self, directory: PathBuf) {
        self.state().session.directory = Some(directory.into());
    }

    /// Od teraz to sesja tej roli.
    pub(crate) fn log_in(&self, role: &roles::Role, seat: Seat) {
        let mut st = self.state();
        st.session.log_in(role);
        st.seat = Some(seat);
    }

    pub(crate) fn directory(&self) -> Option<Arc<Path>> {
        self.state().session.directory.clone()
    }

    /// Tryb zapisu bazy, do której należy sesja (domyślne `synchronous_commit` dla `current_setting`).
    pub(crate) fn belongs_to(&self, sync: SyncMode, hub: &Arc<crate::notify::Hub>) {
        let st = self.state();
        let Some(t) = st.session.temp() else { return };
        t.notifier.belongs_to(hub);
        if let Some(c) = t.control.get() {
            let _ = c.sync.set(sync);
        }
    }

    /// Wartości dla instrukcji wykonywanej teraz.
    pub(crate) fn current(&self) -> Settings {
        let st = self.state();
        st.block.as_ref().and_then(|b| b.local.as_ref()).unwrap_or(&st.session).clone()
    }

    /// Otwiera blok transakcji; `false` = blok już trwa (transakcja dołącza do niego).
    pub(crate) fn open_block(&self) -> bool {
        let mut st = self.state();
        if st.block.is_some() {
            return false;
        }
        st.block = Some(Block { saved: st.session.clone(), local: None, owner: rowlock::new_owner(), locks: None });
        if let Some(t) = &st.session.temp {
            t.temp.advisory.begin_block();
            t.temp.notifier.begin_block();
            t.temp.cursors.begin_block();
        }
        true
    }

    /// Zamyka blok: `commit` zostawia wartości z `SET`, rollback przywraca stan sprzed transakcji.
    /// `SET LOCAL` znika w obu przypadkach.
    pub(crate) fn close_block(&self, commit: bool) {
        let mut st = self.state();
        if let Some(b) = st.block.take()
            && !commit
        {
            st.session = b.saved.clone();
        }
        if let Some(t) = &st.session.temp {
            t.temp.advisory.end_block();
            t.temp.notifier.end_block(commit);
            t.temp.cursors.end_block(commit);
        }
    }

    /// Koniec instrukcji, której wynik jest już policzony.
    pub(crate) fn end_statement(&self, ok: bool) {
        if let Some(t) = &self.state().session.temp {
            t.temp.end_statement(ok);
        }
    }

    /// Wartości sesji i `SET LOCAL` w chwili savepointu.
    pub(crate) fn mark(&self) -> Marked {
        let st = self.state();
        let mark = st.session.temp.as_ref().map(|t| t.temp.mark()).unwrap_or_default();
        (st.session.clone(), st.block.as_ref().and_then(|b| b.local.clone()), mark)
    }

    /// Ustawienia do zapamiętania przy savepoincie, który sterownik JDBC tworzy przed pierwszym zapisem
    /// transakcji (gdy nie ma jeszcze [`Transaction`](crate::Transaction), w której byłby savepoint).
    #[doc(hidden)]
    pub fn settings_mark(&self) -> SettingsMark {
        let locks = self.state().block.as_ref().map_or(0, Block::lock_count);
        SettingsMark(self.mark(), locks)
    }

    /// Przywraca ustawienia z [`settings_mark`](Self::settings_mark) (ROLLBACK TO SAVEPOINT).
    #[doc(hidden)]
    /// Zwalnia też blokady wierszy założone po savepoincie, jak PostgreSQL.
    pub fn restore_settings(&self, mark: &SettingsMark) {
        self.restore(mark.0.clone());
        let st = self.state();
        if let Some(b) = &st.block
            && let Some(l) = &b.locks
        {
            l.release_after(b.owner, mark.1);
        }
    }

    /// Numer właściciela blokad wierszy otwartego bloku transakcji.
    pub(crate) fn block_owner(&self) -> Option<u64> {
        self.state().block.as_ref().map(|b| b.owner)
    }

    /// Transakcja założyła blokady wierszy w `locks`; zwolni je koniec bloku.
    pub(crate) fn keep_locks(&self, locks: &Arc<Locks>) {
        if let Some(b) = &mut self.state().block {
            b.locks.get_or_insert_with(|| locks.clone());
        }
    }

    /// Czy transakcja trzyma blokady wierszy (sterownik JDBC: transakcja trwa także bez pisarza).
    #[doc(hidden)]
    pub fn holds_locks(&self) -> bool {
        self.state().block.as_ref().is_some_and(|b| b.lock_count() > 0)
    }

    /// ROLLBACK TO SAVEPOINT: `SET` i `SET LOCAL` wykonane po savepoincie znikają (jak w PostgreSQL).
    pub(crate) fn restore(&self, (session, local, mark): Marked) {
        let mut st = self.state();
        if let Some(t) = &session.temp {
            t.temp.restore(&mark);
        }
        st.session = session;
        if let Some(b) = &mut st.block {
            b.local = local;
        }
    }

    /// Skrzynka na powiadomienia tej sesji. Czekanie na niej nie zajmuje sesji ani połączenia.
    #[doc(hidden)]
    pub fn mailbox(&self) -> Mailbox {
        Mailbox(self.state().session.temp().map(|t| t.notifier.inbox()))
    }

    /// `LISTEN`, `UNLISTEN` albo `NOTIFY` w tej sesji: w bloku czeka na jego koniec, poza nim działa od razu.
    pub(crate) fn notify(&self, stmt: &Statement) -> Result<()> {
        let temp = self.current().temp_handle().ok_or_else(|| crate::notify::no_session("LISTEN/NOTIFY"))?;
        let result = crate::notify::run(&temp.notifier, stmt);
        temp.notifier.end_statement(result.is_ok());
        result
    }

    /// `RESET ALL`.
    pub(crate) fn reset_all(&self) {
        self.state().session.reset_all();
    }

    /// Zwykły `SET` z funkcji `set_config`.
    fn set(&self, stmt: &Statement, sync: SyncMode) -> Result<()> {
        let mut st = self.state();
        let State { session, block, .. } = &mut *st;
        command(stmt, Some(session), block.as_mut().map(|b| &mut b.local), sync, None).map(drop)
    }

    /// `SET`, `RESET` albo `SHOW` w tej sesji (w bloku, jeśli trwa).
    pub(crate) fn command(&self, stmt: &Statement, sync: SyncMode, known: RoleSource) -> Result<Option<Rows<'static>>> {
        let mut st = self.state();
        let State { session, block, .. } = &mut *st;
        let local = block.as_mut().map(|b| &mut b.local);
        command(stmt, Some(session), local, sync, Some(known))
    }
}

#[doc(hidden)]
pub struct Mailbox(Option<Arc<crate::notify::Inbox>>);

impl std::fmt::Debug for Mailbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mailbox").finish_non_exhaustive()
    }
}

impl Mailbox {
    pub fn take(&self, wait: std::time::Duration) -> Vec<crate::Notification> {
        self.0.as_ref().map(|i| i.take(wait)).unwrap_or_default()
    }
}

/// Ostrzeżenie, że wartość parametru PostgreSQL nic tu nie zmienia.
fn warn_ignored(name: &str, values: &[SetArg]) {
    if let Ok(Known::Fixed(&(name, fixed, Other::Ignore))) = lookup(name)
        && !values.is_empty()
    {
        let value = values.iter().map(SetArg::as_str).collect::<Vec<_>>().join(", ");
        if !same_value(fixed, &value) {
            routine::warn(format!("parameter \"{name}\" is ignored: it has no effect in Jadeite"));
        }
    }
}

/// Droga od funkcji `set_config` i `current_setting` do ustawień sesji, która je woła (leży w [`Temp`]).
#[derive(Debug)]
pub(crate) struct Control {
    state: Weak<Mutex<State>>,
    sync: OnceLock<SyncMode>,
}

/// Ustawienia sesji, której instrukcja właśnie działa.
fn calling_session(func: &str) -> Result<(SessionHandle, SyncMode)> {
    let found = super::seqmem::current_session().and_then(|t| {
        let c = t.control.get()?;
        Some((SessionHandle(c.state.upgrade()?), c.sync.get().copied().unwrap_or_default()))
    });
    found.ok_or_else(|| sql_err("0A000", format!("{func}() requires a session: execute it through Db::session()")))
}

/// Znane parametry według nazw: wartość i czy wolno ją zmienić (`pg_settings`). Poza sesją tylko stałe.
pub(crate) fn listed() -> Result<Vec<(String, String, bool)>> {
    match calling_session("pg_settings") {
        Ok((handle, sync)) => all(Some((&handle.current(), sync))),
        Err(_) => all(None),
    }
}

fn all(session: Option<(&Settings, SyncMode)>) -> Result<Vec<(String, String, bool)>> {
    let mut out: Vec<_> = FIXED.iter().map(|f| (f.0.to_string(), f.1.to_string(), f.2 == Other::Ignore)).collect();
    if let Some((now, sync)) = session {
        for name in NAMES {
            out.push((name.to_string(), now.show(name, sync)?, true));
        }
        out.push(("application_name".into(), now.show("application_name", sync).unwrap_or_default(), true));
    }
    out.sort_unstable_by_key(|s| s.0.to_lowercase());
    Ok(out)
}

/// `current_setting(nazwa [, brak dozwolony])`; `None` = parametru nie ma.
pub(crate) fn current_setting(name: &str, missing_ok: bool) -> Result<Option<String>> {
    let (handle, sync) = calling_session("current_setting")?;
    match handle.current().show(name, sync) {
        Err(Error::Sql(e)) if missing_ok && matches!(e.code, "42704" | "0A000") => Ok(None),
        r => r.map(Some),
    }
}

/// `set_config(nazwa, wartość, tylko w tej transakcji)`; `None` = wartość domyślna. Zwraca nową wartość.
pub(crate) fn set_config(name: &str, value: Option<&str>, local: bool) -> Result<String> {
    let (handle, sync) = calling_session("set_config")?;
    let known = lookup(name)?;
    if matches!(known, Known::Ours(_)) && routine::inside() {
        // instrukcje funkcji mają ustawienia z jej początku, więc następne nie widziałyby zmiany
        return Err(sql_err("0A000", format!("set_config() of \"{}\" inside a function is not supported yet", known.name())));
    }
    let values = match value {
        None => Vec::new(),
        Some(v) if known.name() == "search_path" => split_names(v)?,
        Some(v) => vec![SetArg::String(v.into())],
    };
    if ["role", "session_authorization"].iter().any(|n| name.eq_ignore_ascii_case(n)) {
        return Err(sql_err("0A000", format!("set_config() of \"{name}\" is not supported yet")).with_hint("Use SET ROLE or SET SESSION AUTHORIZATION."));
    }
    let set = Statement::Set { name: super::ast::Name { text: name.into(), pos: 0 }, values: values.clone(), local };
    handle.set(&set, sync)?;
    // poza transakcją zmiana lokalna już przepadła, ale wynikiem jest i tak nowa wartość
    let mut new = handle.current();
    if local {
        new.set(name, &values)?;
    }
    new.show(name, sync)
}

/// Lista nazw z jednego napisu (`"$user", public`), jak `SplitIdentifierString` w PostgreSQL.
fn split_names(text: &str) -> Result<Vec<SetArg>> {
    let bad = || sql_err("22023", format!("invalid value for parameter \"search_path\": \"{text}\"")).with_detail("List syntax is invalid.");
    let mut rest = text.trim();
    if rest.is_empty() {
        return Ok(vec![SetArg::String(String::new())]);
    }
    let mut out = Vec::new();
    loop {
        let name;
        if let Some(quoted) = rest.strip_prefix('"') {
            let (mut value, mut tail) = (String::new(), quoted);
            loop {
                let (part, after) = tail.split_once('"').ok_or_else(bad)?;
                value.push_str(part);
                match after.strip_prefix('"') {
                    Some(more) => {
                        value.push('"');
                        tail = more;
                    }
                    None => {
                        rest = after;
                        break;
                    }
                }
            }
            name = value;
        } else {
            let end = rest.find(|c: char| c == ',' || c.is_whitespace()).unwrap_or(rest.len());
            name = rest[..end].to_lowercase();
            rest = &rest[end..];
        }
        if name.is_empty() {
            return Err(bad());
        }
        out.push(SetArg::Ident(name));
        rest = rest.trim_start();
        if rest.is_empty() {
            return Ok(out);
        }
        rest = rest.strip_prefix(',').ok_or_else(bad)?.trim_start();
    }
}

/// Wykonuje `SET`/`RESET`/`SHOW`. `session` = `None`: bez sesji (`Db::begin`), `local` = `None`: poza transakcją.
/// `sync` = tryb, z którym otwarto bazę (domyślne `synchronous_commit`). Przy błędzie nic się nie zmienia.
pub(crate) fn command(
    stmt: &Statement,
    session: Option<&mut Settings>,
    local: Option<&mut Option<Settings>>,
    sync: SyncMode,
    mut known: Option<RoleSource>,
) -> Result<Option<Rows<'static>>> {
    let base = session.as_deref().cloned().unwrap_or_default();
    // wartość `default_text_search_config` może wskazywać konfigurację użytkownika
    let _types = match (&mut known, stmt) {
        (Some(k), Statement::Set { .. } | Statement::Reset { .. }) => Some(k.types()?),
        _ => None,
    };
    match stmt {
        Statement::Show { name } if let Some(what) = ["session_authorization", "is_superuser"].into_iter().find(|n| name.text.eq_ignore_ascii_case(n)) => {
            let who = local.and_then(|l| l.clone()).unwrap_or(base).identity();
            let roles = known.as_mut().ok_or_else(no_session)?.roles()?;
            let value = match what {
                "is_superuser" => if roles.is_superuser(who.current) { "on" } else { "off" },
                _ => roles.name_of(who.session)?,
            };
            let columns = [ColumnInfo { name: what.into(), data_type: DataType::Text }];
            Ok(Some(Rows::ready(columns.into(), vec![vec![Value::Text(value.into())]])))
        }
        Statement::SetRole { session: authorization, role, local: only_here } => {
            let roles = known.as_mut().ok_or_else(no_session)?.roles()?;
            let effective = local.as_deref().and_then(|l| l.clone()).unwrap_or(base);
            let new = roles::choose(&roles, effective.acting.as_deref(), *authorization, role.as_ref())?;
            let within = |s: &Settings, acting: Option<Acting>| {
                let mut s = s.clone();
                s.act_as(acting);
                s
            };
            if *only_here {
                match local {
                    Some(l) => *l = Some(within(&effective, new)),
                    None if session.is_none() => return Err(no_session()),
                    None => {} // poza transakcją nic nie zmienia
                }
                return Ok(None);
            }
            let session = session.ok_or_else(no_session)?;
            if let Some(l) = local.and_then(Option::as_mut) {
                l.act_as(new);
                session.acting.clone_from(&l.acting);
                session.refresh_path();
            } else {
                session.act_as(new);
            }
            Ok(None)
        }
        Statement::Show { name } if name.text == "all" => {
            let current = local.and_then(|l| l.clone()).unwrap_or(base);
            let columns = ["name", "setting", "description"].map(|n| ColumnInfo { name: n.into(), data_type: DataType::Text });
            let rows = all(Some((&current, sync)))?.into_iter().map(|(name, value, _)| vec![Value::Text(name), Value::Text(value), Value::Text(String::new())]);
            Ok(Some(Rows::ready(columns.into(), rows.collect())))
        }
        Statement::Show { name } => {
            let current = local.and_then(|l| l.clone()).unwrap_or(base);
            let value = current.show(&name.text, sync)?;
            let columns = [ColumnInfo { name: if name.text.eq_ignore_ascii_case("role") { "role".into() } else { lookup(&name.text)?.name().into() }, data_type: DataType::Text }];
            Ok(Some(Rows::ready(columns.into(), vec![vec![Value::Text(value)]])))
        }
        Statement::Set { name, values, local: true } => {
            // poza transakcją `SET LOCAL` nic nie zmienia (PostgreSQL ostrzega)
            let mut new = local.as_deref().and_then(|l| l.clone()).unwrap_or(base);
            new.set(&name.text, values)?;
            warn_ignored(&name.text, values);
            match local {
                Some(l) => *l = Some(new),
                None if session.is_none() => return Err(no_session()),
                None => {}
            }
            Ok(None)
        }
        Statement::Set { name, local: false, .. } | Statement::Reset { name: Some(name) } => {
            let session = session.ok_or_else(no_session)?;
            let values = match stmt {
                Statement::Set { values, .. } => values.as_slice(),
                _ => &[], // RESET = SET ... TO DEFAULT
            };
            let mut new = session.clone();
            new.set(&name.text, values)?;
            let mut new_local = local.as_deref().and_then(|l| l.clone());
            if let Some(l) = &mut new_local {
                l.set(&name.text, values)?;
            }
            warn_ignored(&name.text, values);
            *session = new;
            if let Some(l) = local {
                *l = new_local;
            }
            Ok(None)
        }
        Statement::Reset { name: None } => {
            let session = session.ok_or_else(no_session)?;
            session.reset_all();
            if let Some(l) = local {
                *l = None;
            }
            Ok(None)
        }
        _ => Err(sql_err("XX000", "not a session command")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(name: &str, v: &str) -> std::result::Result<String, String> {
        let mut s = Settings::default();
        s.set(name, &[SetArg::String(v.to_string())]).map_err(|e| match e {
            Error::Sql(e) => format!("{} {}", e.code, e.message),
            e => e.to_string(),
        })?;
        Ok(s.show(name, SyncMode::Full).unwrap())
    }

    #[test]
    fn values_ranges_and_errors_like_postgres() {
        assert_eq!(set("hnsw.ef_search", "100"), Ok("100".into()));
        assert_eq!(set("HNSW.EF_SEARCH", " 7 "), Ok("7".into()));
        assert_eq!(set("hnsw.ef_search", "10.5"), Ok("10".into()));
        assert_eq!(set("hnsw.ef_search", "0x10"), Ok("16".into()));
        assert_eq!(set("hnsw.ef_search", "010"), Ok("8".into()));
        assert_eq!(set("hnsw.ef_search", "0"), Err("22023 0 is outside the valid range for parameter \"hnsw.ef_search\" (1 .. 1000)".into()));
        assert_eq!(set("hnsw.ef_search", "x"), Err("22023 invalid value for parameter \"hnsw.ef_search\": \"x\"".into()));
        assert_eq!(set("hnsw.iterative_scan", "Strict_Order"), Ok("strict_order".into()));
        assert!(set("hnsw.iterative_scan", "on").is_err());
        assert_eq!(set("hnsw.scan_mem_multiplier", "2.5"), Ok("2.5".into()));
        assert_eq!(
            set("hnsw.scan_mem_multiplier", "0.5"),
            Err("22023 0.5 is outside the valid range for parameter \"hnsw.scan_mem_multiplier\" (1 .. 1000)".into())
        );
        assert_eq!(set("hnsw.foo", "1").unwrap_err()[..5], *"42602");
        assert_eq!(set("work_mem", "4MB"), Ok("4MB".into()));
        assert_eq!(set("work_mem", "64kB"), Ok("64kB".into()));
        assert_eq!(set("work_mem", "1.5MB"), Ok("1536kB".into()));
        assert_eq!(set("work_mem", "1GB"), Ok("1GB".into()));
        assert_eq!(set("work_mem", "2048"), Ok("2MB".into()));
        assert_eq!(set("maintenance_work_mem", "128MB"), Ok("128MB".into()));
        assert_eq!(set("maintenance_work_mem", "512kB").unwrap_err()[..5], *"22023");
        assert_eq!(set("work_mem", "32kB").unwrap_err()[..5], *"22023");
        assert_eq!(set("work_mem", "-1MB").unwrap_err()[..5], *"22023");
        assert_eq!(set("work_mem", "4XB").unwrap_err()[..5], *"22023");
        assert_eq!(set("shared_buffers", "4MB").unwrap_err()[..5], *"0A000");
        assert_eq!(set("statement_timeout", "0"), Ok("0".into()));
        assert_eq!(set("client_encoding", "utf-8"), Ok("UTF8".into()));
        assert_eq!(set("client_encoding", "LATIN1").unwrap_err()[..5], *"0A000");
        assert_eq!(set("standard_conforming_strings", "off").unwrap_err()[..5], *"0A000");
        assert_eq!(set("App.User", "jan"), Ok("jan".into()));
        assert_eq!(set("app.1x", "jan").unwrap_err()[..5], *"42602");
        let names = |s: &str| split_names(s).map(|l| l.iter().map(|a| a.as_str().to_string()).collect::<Vec<_>>());
        assert_eq!(names(" \"$user\" , Public,\"a\"\"b\"").unwrap(), ["$user", "public", "a\"b"]);
        assert_eq!(names("").unwrap(), [""]);
        assert!(names("a,").is_err() && names("a b").is_err() && names("\"a").is_err());
        assert_eq!(set("search_path", "app, public"), Ok("\"app, public\"".into()));
        assert_eq!(set("search_path", ""), Ok("".into()));
        let mut multi = Settings::default();
        multi.set("search_path", &[SetArg::String("$user".into()), SetArg::String("My,Schema".into())]).unwrap();
        assert_eq!(multi.show("search_path", SyncMode::Full).unwrap(), "\"$user\", \"My,Schema\"");
        assert_eq!(set("Synchronous_Commit", "OFF"), Ok("off".into()));
        assert_eq!(set("synchronous_commit", "true"), Ok("on".into()));
        assert_eq!(set("synchronous_commit", "local"), Ok("local".into()));
        assert_eq!(set("synchronous_commit", "maybe"), Err("22023 invalid value for parameter \"synchronous_commit\": \"maybe\"".into()));
        let mut s = Settings::default();
        assert!(s.set("hnsw.ef_search", &[SetArg::String("1".into()), SetArg::String("2".into())]).is_err());
        s.set("hnsw.ef_search", &[SetArg::String("5".into())]).unwrap();
        s.set("search_path", &[SetArg::Ident("app".into())]).unwrap();
        s.set("hnsw.ef_search", &[]).unwrap();
        s.set("search_path", &[]).unwrap();
        assert_eq!(s, Settings::default());
    }
}
