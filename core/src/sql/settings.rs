//! Ustawienia sesji zmieniane przez `SET`: strefa czasowa (`TimeZone`, 0.6.0) i parametry wyszukiwania w indeksie HNSW
//! jak w pgvector (8d2).
//! Nazwy, wartości domyślne, zakresy i komunikaty błędów jak w PostgreSQL z pgvector.

use std::path::{Path, PathBuf};
use crate::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::rowlock::{self, Locks};

use super::ast::{SetArg, Statement};
use super::exec::{ColumnInfo, Rows};
use super::temp::{Temp, TempPath};
use super::types::{DataType, Value};
use super::zone::SessionZone;
use crate::SyncMode;
use crate::error::{Error, Result, sql_err};

/// Domyślna ścieżka wyszukiwania schematów (jak w PostgreSQL: `"$user", public`).
pub(crate) fn default_search_path() -> &'static Arc<[String]> {
    static DEFAULT: OnceLock<Arc<[String]>> = OnceLock::new();
    DEFAULT.get_or_init(|| Arc::from(["$user".to_string(), "public".to_string()]))
}

/// Wartości parametrów jednej sesji (albo transakcji – `SET LOCAL`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    pub(crate) hnsw: Hnsw,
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
const NAMES: [&str; 7] = ["TimeZone", "synchronous_commit", "search_path", "hnsw.ef_search", "hnsw.iterative_scan", "hnsw.max_scan_tuples", "hnsw.scan_mem_multiplier"];

/// Nazwa znanego parametru albo błąd jak w PostgreSQL.
pub(crate) fn lookup(name: &str) -> Result<&'static str> {
    let lower = name.to_lowercase();
    if let Some(n) = NAMES.iter().find(|n| n.eq_ignore_ascii_case(&lower)) {
        return Ok(n);
    }
    // pgvector rezerwuje przedrostek `hnsw` (MarkGUCPrefixReserved)
    if lower.starts_with("hnsw.") {
        let mut e = sql_err("42602", format!("invalid configuration parameter name \"{name}\""));
        if let Error::Sql(s) = &mut e {
            s.detail = Some("\"hnsw\" is a reserved prefix.".into());
        }
        return Err(e);
    }
    Err(sql_err("0A000", format!("configuration parameter \"{name}\" is not supported")))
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
        self.temp.as_ref().map_or_else(|| self.listed(), |t| t.path())
    }

    /// Tani uchwyt `Arc` do ścieżki wyszukiwania (dla kluczy pamięci planów).
    pub(crate) fn search_path_key(&self) -> Arc<[String]> {
        self.path().clone()
    }

    /// Czy commit czeka, aż dane będą na dysku? `sync` = tryb, z którym otwarto bazę.
    pub(crate) fn waits_for_disk(&self, sync: SyncMode) -> bool {
        self.sync_commit.map_or(sync == SyncMode::Full, |v| v != "off")
    }

    /// Wartość parametru jako tekst (`SHOW`).
    pub(crate) fn show(&self, name: &str, sync: SyncMode) -> Result<String> {
        Ok(match lookup(name)? {
            "synchronous_commit" => self.sync_commit.unwrap_or(if sync == SyncMode::Full { "on" } else { "off" }).into(),
            "TimeZone" => self.zone.as_ref().map_or("UTC", |z| &z.name).into(),
            "search_path" => format_search_path(self.listed()),
            "hnsw.ef_search" => self.hnsw.ef_search.to_string(),
            "hnsw.iterative_scan" => match self.hnsw.iterative_scan {
                IterativeScan::Off => "off",
                IterativeScan::RelaxedOrder => "relaxed_order",
                IterativeScan::StrictOrder => "strict_order",
            }
            .into(),
            "hnsw.max_scan_tuples" => self.hnsw.max_scan_tuples.to_string(),
            _ => self.hnsw.scan_mem_multiplier.to_string(),
        })
    }

    /// `SET nazwa = wartości` (pusta lista = `DEFAULT`). Przy błędzie nic się nie zmienia.
    pub(crate) fn set(&mut self, name: &str, values: &[SetArg]) -> Result<()> {
        let key = lookup(name)?;
        if key == "search_path" {
            self.search_path = parse_search_path(values)?;
            self.temp = self.temp.take().map(|t| Arc::new(TempPath::new(t.temp.clone(), self.listed())));
            return Ok(());
        }
        let default = Hnsw::default();
        let value = match values {
            [] => None,
            [v] => Some(v.as_str()),
            _ => return Err(sql_err("22023", format!("SET {key} takes only one argument"))),
        };
        match key {
            "TimeZone" => self.zone = value.map_or(Ok(None), SessionZone::find)?,
            "synchronous_commit" => self.sync_commit = value.map(|v| sync_commit(key, v)).transpose()?,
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
            _ => self.hnsw.scan_mem_multiplier = value.map_or(Ok(default.scan_mem_multiplier), |v| real(key, v, 1.0, 1000.0))?,
        }
        Ok(())
    }

    /// `RESET ALL`.
    pub(crate) fn reset_all(&mut self) {
        let temp = self.temp.take().map(|t| Arc::new(TempPath::new(t.temp.clone(), default_search_path())));
        *self = Settings { temp, directory: self.directory.take(), ..Settings::default() };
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
pub(crate) type Marked = (Settings, Option<Settings>, crate::advisory::Mark);

/// Wspólny uchwyt ustawień jednej sesji: sesja, jej transakcje i połączenie JDBC widzą te same wartości.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct SessionHandle(Arc<Mutex<State>>);

impl Default for SessionHandle {
    fn default() -> SessionHandle {
        SessionHandle(Arc::new(Mutex::new(State { session: Settings::of_session(), block: None })))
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

    pub(crate) fn directory(&self) -> Option<Arc<Path>> {
        self.state().session.directory.clone()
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
        }
    }

    /// Koniec instrukcji, której wynik jest już policzony.
    pub(crate) fn end_statement(&self) {
        if let Some(t) = &self.state().session.temp {
            t.temp.advisory.end_statement();
        }
    }

    /// Wartości sesji i `SET LOCAL` w chwili savepointu.
    pub(crate) fn mark(&self) -> Marked {
        let st = self.state();
        let advisory = st.session.temp.as_ref().map(|t| t.temp.advisory.mark()).unwrap_or_default();
        (st.session.clone(), st.block.as_ref().and_then(|b| b.local.clone()), advisory)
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
    pub(crate) fn restore(&self, (session, local, advisory): Marked) {
        let mut st = self.state();
        if let Some(t) = &session.temp {
            t.temp.advisory.restore(&advisory);
        }
        st.session = session;
        if let Some(b) = &mut st.block {
            b.local = local;
        }
    }

    /// `SET`, `RESET` albo `SHOW` w tej sesji (w bloku, jeśli trwa).
    pub(crate) fn command(&self, stmt: &Statement, sync: SyncMode) -> Result<Option<Rows<'static>>> {
        let mut st = self.state();
        let State { session, block, .. } = &mut *st;
        let local = block.as_mut().map(|b| &mut b.local);
        command(stmt, Some(session), local, sync)
    }
}

/// Wykonuje `SET`/`RESET`/`SHOW`. `session` = `None`: bez sesji (`Db::begin`), `local` = `None`: poza transakcją.
/// `sync` = tryb, z którym otwarto bazę (domyślne `synchronous_commit`). Przy błędzie nic się nie zmienia.
pub(crate) fn command(
    stmt: &Statement,
    session: Option<&mut Settings>,
    local: Option<&mut Option<Settings>>,
    sync: SyncMode,
) -> Result<Option<Rows<'static>>> {
    let base = session.as_deref().cloned().unwrap_or_default();
    match stmt {
        Statement::Show { name } => {
            let current = local.and_then(|l| l.clone()).unwrap_or(base);
            let value = current.show(&name.text, sync)?;
            let columns = [ColumnInfo { name: lookup(&name.text)?.into(), data_type: DataType::Text }];
            Ok(Some(Rows::ready(columns.into(), vec![vec![Value::Text(value)]])))
        }
        Statement::Set { name, values, local: true } => {
            // poza transakcją `SET LOCAL` nic nie zmienia (PostgreSQL ostrzega)
            let mut new = local.as_deref().and_then(|l| l.clone()).unwrap_or(base);
            new.set(&name.text, values)?;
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
        assert_eq!(set("work_mem", "4MB").unwrap_err()[..5], *"0A000");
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
