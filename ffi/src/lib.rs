//! Biblioteka natywna dla sterownika JDBC: API w C wywoływane z Javy przez Foreign Function & Memory API.
//!
//! Każda funkcja `jd_*` (poza `jd_protocol` i `jd_free`) zwraca bufor odpowiedzi zaalokowany tutaj:
//! bajt `0` + treść albo bajt `1` + błąd (układ w [`wire`]). Java czyta go i oddaje przez [`jd_free`].
//! Połączenia i wyniki to uchwyty liczbowe z tabeli (nie wskaźniki), więc pomyłka po stronie Javy
//! (np. podwójne zamknięcie) daje błąd, a nie uszkodzenie pamięci. Panika jest łapana i zamieniana
//! w błąd `XX000` – nie może przejść przez granicę z Javą.

mod conn;
mod wire;

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use jadeite::{BackupOptions, Encryption, Error, IndexPart, RestoreOptions, Until};

use conn::{Conn, Cursor, Isolation, Outcome, Settings};
use wire::{In, Out, sql_error};

/// Wersja protokołu między tą biblioteką a `Native.java`; sterownik odmawia pracy przy niezgodności.
pub const PROTOCOL: u32 = 14;

/// Flaga `jd_execute`: zapytanie o metadane (protokół 10).
const CATALOG: u32 = 1;

/// Gdy porcja wierszy przekroczy tyle bajtów, wysyłamy ją wcześniej (duże wartości).
const BATCH_BYTES: usize = 1 << 20;

enum Handle {
    Conn(Arc<Mutex<Conn>>),
    Cursor(Arc<Mutex<Cursor>>),
}

static HANDLES: Mutex<Option<HashMap<u64, Handle>>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn handles() -> MutexGuard<'static, Option<HashMap<u64, Handle>>> {
    HANDLES.lock().unwrap_or_else(|e| e.into_inner())
}

fn register(h: Handle) -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    handles().get_or_insert_with(HashMap::new).insert(id, h);
    id
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Obiekt z tabeli uchwytów na czas jednego wywołania. Gdy inny wątek zamknie w tym czasie uchwyt, ostatnie
/// odwołanie znika tutaj, a nie w [`close`] – więc też pod blokadą rejestru baz ([`conn::release`]): ostatnie `Db`
/// zamyka plik, zanim ktoś otworzy go od nowa. `Arc::into_inner` wybiera atomowo jednego ostatniego, więc zwykłe
/// wywołanie nie dotyka blokady rejestru.
struct Shared<T>(Option<Arc<Mutex<T>>>);

impl<T> std::ops::Deref for Shared<T> {
    type Target = Mutex<T>;

    fn deref(&self) -> &Mutex<T> {
        self.0.as_deref().expect("odwołanie żyje do końca strażnika")
    }
}

impl<T> Drop for Shared<T> {
    fn drop(&mut self) {
        if let Some(last) = self.0.take().and_then(Arc::into_inner) {
            conn::release(last);
        }
    }
}

fn conn(id: u64) -> Result<Shared<Conn>, Error> {
    match handles().as_ref().and_then(|h| h.get(&id)) {
        Some(Handle::Conn(c)) => Ok(Shared(Some(c.clone()))),
        _ => Err(sql_error("08003", "the connection is closed")),
    }
}

fn cursor(id: u64) -> Result<Shared<Cursor>, Error> {
    match handles().as_ref().and_then(|h| h.get(&id)) {
        Some(Handle::Cursor(c)) => Ok(Shared(Some(c.clone()))),
        _ => Err(sql_error("24000", "the result set is closed")),
    }
}

/// Usuwa uchwyt; to, co trzymał, jest porzucane pod blokadą rejestru baz (przez [`Shared`] – także wtedy,
/// gdy ostatnie odwołanie ma jeszcze trwające wywołanie).
fn close(id: u64) {
    let removed = handles().as_mut().and_then(|h| h.remove(&id));
    match removed {
        Some(Handle::Conn(c)) => {
            drop(lock(&c)); // poczekaj, aż skończy się trwające wywołanie
            drop(Shared(Some(c)));
        }
        Some(Handle::Cursor(c)) => {
            drop(lock(&c));
            drop(Shared(Some(c)));
        }
        None => {}
    }
}

/// Bajty od Javy. `len == 0` może przyjść z dowolnym wskaźnikiem (także null).
///
/// # Safety
/// `ptr` musi wskazywać `len` bajtów ważnych przez czas wywołania.
unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 || ptr.is_null() {
        return &[];
    }
    // SAFETY: wołający (Java) przekazuje segment pamięci o tej długości, żywy do końca wywołania
    unsafe { std::slice::from_raw_parts(ptr, len) }
}

unsafe fn text<'a>(ptr: *const u8, len: usize) -> Result<&'a str, Error> {
    // SAFETY: jak w `bytes`
    std::str::from_utf8(unsafe { bytes(ptr, len) }).map_err(|_| sql_error("08P01", "invalid message from the JDBC driver: text is not UTF-8"))
}

/// Buduje odpowiedź, łapiąc błędy i panikę. Długość bufora trafia do `*out_len`.
fn reply(out_len: *mut usize, f: impl FnOnce(&mut Out) -> Result<(), Error>) -> *mut u8 {
    let mut out = Out(vec![0]);
    let failure = match catch_unwind(AssertUnwindSafe(|| f(&mut out))) {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e),
        Err(_) => Some(sql_error("XX000", "internal error in the Jadeite native library")),
    };
    if let Some(e) = failure {
        out = Out(vec![1]);
        out.error(&e);
    }
    let buf = out.0.into_boxed_slice();
    if !out_len.is_null() {
        // SAFETY: Java przekazuje wskaźnik na zmienną `size_t`
        unsafe { *out_len = buf.len() };
    }
    Box::into_raw(buf).cast::<u8>()
}

/// Wiersze z wyniku do bufora: `[n u32][wiersze][jest dalej u8]`. Zwraca, czy wynik się skończył.
fn fetch_into(out: &mut Out, cursor: &mut Cursor, max: u32) -> Result<bool, Error> {
    let count_at = out.0.len();
    out.u32(0);
    let start = out.0.len();
    let mut n = 0u32;
    let mut done = false;
    let zone = cursor.zone();
    while n < max.max(1) && out.0.len() - start < BATCH_BYTES {
        match cursor.next_row() {
            Some(row) => {
                let row = row?;
                zone.scope(|| row.values().iter().for_each(|v| out.value(v)));
                n += 1;
            }
            None => {
                done = true;
                break;
            }
        }
    }
    out.0[count_at..count_at + 4].copy_from_slice(&n.to_le_bytes());
    out.u8(u8::from(!done));
    Ok(done)
}

/// Wersja protokołu ([`PROTOCOL`]).
#[unsafe(no_mangle)]
pub extern "C" fn jd_protocol() -> u32 {
    PROTOCOL
}

/// Zwalnia bufor odpowiedzi.
///
/// # Safety
/// `ptr` i `len` muszą pochodzić z odpowiedzi tej biblioteki, każda zwolniona raz.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        // SAFETY: bufor powstał w `reply` jako `Box<[u8]>` o tej długości
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
    }
}

/// Otwiera połączenie. Odpowiedź: `[uchwyt u64]`.
///
/// # Safety
/// Wskaźniki z długościami opisują bufory ważne przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_open(path: *const u8, path_len: usize, settings: *const u8, settings_len: usize, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        // SAFETY: jak w opisie funkcji
        let path = unsafe { text(path, path_len)? };
        let settings = Settings::decode(unsafe { bytes(settings, settings_len) })?;
        if path.is_empty() {
            return Err(sql_error("08001", "the JDBC URL has no database path (expected jdbc:jadeite:<path>)"));
        }
        let db = conn::open(path, settings)?;
        out.u64(register(Handle::Conn(Arc::new(Mutex::new(Conn::new(db))))));
        Ok(())
    })
}

/// Zamyka połączenie (trwająca transakcja jest wycofana). Zamknięte wcześniej – bez błędu.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_close(conn: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |_| {
        close(conn);
        Ok(())
    })
}

/// Wykonuje instrukcję. `params` = `[n u32][wartości]`. Odpowiedź: `[0][liczba wierszy u64]`
/// albo `[1][uchwyt wyniku u64, 0 = cały w odpowiedzi][n u32][kolumny][pierwsza porcja wierszy]`.
/// `flags`: bit [`CATALOG`] = zapytanie `DatabaseMetaData` (widoki zmaterializowane widoczne w `information_schema`).
///
/// # Safety
/// Wskaźniki z długościami opisują bufory ważne przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_execute(
    conn: u64,
    sql: *const u8,
    sql_len: usize,
    params: *const u8,
    params_len: usize,
    fetch: u32,
    flags: u32,
    out_len: *mut usize,
) -> *mut u8 {
    reply(out_len, |out| {
        // SAFETY: jak w opisie funkcji
        let sql = unsafe { text(sql, sql_len)? };
        let params = In::new(unsafe { bytes(params, params_len) }).values()?;
        let c = self::conn(conn)?;
        let outcome = match flags & CATALOG != 0 {
            true => jadeite::catalog_scope(|| lock(&c).execute(sql, &params))?,
            false => lock(&c).execute(sql, &params)?,
        };
        match outcome {
            Outcome::Count(n) => {
                out.u8(0);
                out.u64(n);
            }
            Outcome::Rows(columns, mut cursor) => {
                out.u8(1);
                let id_at = out.0.len();
                out.u64(0);
                out.u32(columns.len() as u32);
                columns.iter().for_each(|c| out.column(c));
                let done = fetch_into(out, &mut cursor, fetch);
                if matches!(done, Ok(false)) {
                    let id = register(Handle::Cursor(Arc::new(Mutex::new(cursor))));
                    out.0[id_at..id_at + 8].copy_from_slice(&id.to_le_bytes());
                } else {
                    conn::release(cursor);
                }
                done?;
            }
        }
        Ok(())
    })
}

/// Następna porcja wierszy: `[n u32][wiersze][jest dalej u8]`. Skończony albo błędny wynik
/// jest zamykany.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_fetch(cursor: u64, fetch: u32, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        let c = self::cursor(cursor)?;
        let done = fetch_into(out, &mut lock(&c), fetch);
        if !matches!(done, Ok(false)) {
            close(cursor);
        }
        done.map(drop)
    })
}

/// Zamyka wynik (zwalnia jego snapshot). Zamknięty wcześniej – bez błędu.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_cursor_close(cursor: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |_| {
        close(cursor);
        Ok(())
    })
}

/// Liczba parametrów `$n` instrukcji: `[n u32]`.
///
/// # Safety
/// Wskaźniki z długościami opisują bufory ważne przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_describe(conn: u64, sql: *const u8, sql_len: usize, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        // SAFETY: jak w opisie funkcji
        let sql = unsafe { text(sql, sql_len)? };
        let c = self::conn(conn)?;
        let info = lock(&c).db().describe(sql)?;
        out.u32(info.params as u32);
        Ok(())
    })
}

/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_commit(conn: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |_| {
        let c = self::conn(conn)?;
        lock(&c).commit()
    })
}

/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_rollback(conn: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |_| {
        let c = self::conn(conn)?;
        lock(&c).rollback();
        Ok(())
    })
}

/// Ustawienie połączenia: `1` autocommit, `2` tylko do odczytu (wartość 0/1),
/// `3` izolacja (0 = READ COMMITTED, 1 = SERIALIZABLE).
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_set(conn: u64, what: u32, value: u32, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |_| {
        let c = self::conn(conn)?;
        let mut c = lock(&c);
        match (what, value) {
            (1, v) => c.set_autocommit(v != 0),
            (2, v) => c.set_read_only(v != 0),
            (3, 0) => c.set_isolation(Isolation::ReadCommitted),
            (3, 1) => c.set_isolation(Isolation::Serializable),
            _ => Err(sql_error("08P01", format!("invalid message from the JDBC driver: setting {what} = {value}"))),
        }
    })
}

/// Kopia zapasowa online. `mode`: 0 = to samo szyfrowanie, 1 = bez szyfrowania, 2 = nowe hasło.
///
/// # Safety
/// Wskaźniki z długościami opisują bufory ważne przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_backup(
    conn: u64,
    path: *const u8,
    path_len: usize,
    mode: u32,
    password: *const u8,
    password_len: usize,
    out_len: *mut usize,
) -> *mut u8 {
    reply(out_len, |_| {
        // SAFETY: jak w opisie funkcji
        let path = unsafe { text(path, path_len)? };
        let encryption = match mode {
            0 => Encryption::Same,
            1 => Encryption::None,
            2 => Encryption::Password(unsafe { text(password, password_len)? }.into()),
            _ => return Err(sql_error("08P01", "invalid message from the JDBC driver: backup mode")),
        };
        let c = self::conn(conn)?;
        let db = lock(&c).db_arc();
        db.backup_with(path, BackupOptions { encryption })
    })
}

/// Zmiana hasła zaszyfrowanej bazy.
///
/// # Safety
/// Wskaźniki z długościami opisują bufory ważne przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_change_password(conn: u64, password: *const u8, password_len: usize, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |_| {
        // SAFETY: jak w opisie funkcji
        let password = unsafe { text(password, password_len)? };
        let c = self::conn(conn)?;
        let db = lock(&c).db_arc();
        conn::change_password(&db, password)
    })
}

/// Przepisanie WAL do pliku bazy.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_checkpoint(conn: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |_| {
        let c = self::conn(conn)?;
        let db = lock(&c).db_arc();
        db.checkpoint()
    })
}

/// Numer ostatniej zatwierdzonej transakcji (8e). Odpowiedź: `[numer u64]`.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_last_commit(conn: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        let c = self::conn(conn)?;
        let db = lock(&c).db_arc();
        out.u64(db.last_commit());
        Ok(())
    })
}

/// Odtworzenie bazy z kopii i archiwum WAL (8e), bez połączenia. Żądanie: `[cel str][kopia str][archiwum str]
/// [hasło opt_str][rodzaj u8]` i dalej dla rodzaju `1` (chwila) `[mikrosekundy od 1970 i64]`, `2` (numer) `[numer i64]`,
/// `3` (punkt) `[nazwa str]`; `0` = do końca archiwum. Odpowiedź: `[numer u64][chwila: 0 | 1 + mikrosekundy i64][zastosowane u64]`.
///
/// # Safety
/// Wskaźnik z długością opisuje bufor ważny przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_restore(request: *const u8, request_len: usize, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        // SAFETY: jak w opisie funkcji
        let mut r = In::new(unsafe { bytes(request, request_len) });
        let target = PathBuf::from(r.str()?);
        let backup = PathBuf::from(r.str()?);
        let archive = PathBuf::from(r.str()?);
        let password = r.opt_str()?.map(Into::into);
        let until = match r.u8()? {
            0 => Until::Latest,
            1 => Until::Time(micros_time(r.i64()?).ok_or_else(|| sql_error("22008", "restore target time out of range"))?),
            2 => Until::Commit(r.i64()? as u64),
            3 => Until::Point(r.str()?.to_string()),
            _ => return Err(sql_error("08P01", "invalid message from the JDBC driver: restore target")),
        };
        if !r.is_empty() {
            return Err(sql_error("08P01", "invalid message from the JDBC driver: trailing bytes"));
        }
        let restored = jadeite::restore(&target, RestoreOptions { backup, archive, until, password })?;
        out.u64(restored.commit);
        match restored.time.map(time_micros) {
            Some(t) => {
                out.u8(1);
                out.i64(t);
            }
            None => out.u8(0),
        }
        out.u64(restored.applied);
        Ok(())
    })
}

/// Usuwa z archiwum segmenty niepotrzebne do odtwarzania z tej kopii (8e). Żądanie: `[archiwum str][kopia str]
/// [hasło opt_str]`. Odpowiedź: `[liczba usuniętych u64]`.
///
/// # Safety
/// Wskaźnik z długością opisuje bufor ważny przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_prune_archive(request: *const u8, request_len: usize, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        // SAFETY: jak w opisie funkcji
        let mut r = In::new(unsafe { bytes(request, request_len) });
        let archive = PathBuf::from(r.str()?);
        let backup = PathBuf::from(r.str()?);
        let password: Option<jadeite::Password> = r.opt_str()?.map(Into::into);
        if !r.is_empty() {
            return Err(sql_error("08P01", "invalid message from the JDBC driver: trailing bytes"));
        }
        out.u64(jadeite::prune_archive(&archive, &backup, password.as_ref())?);
        Ok(())
    })
}

/// Chwila z mikrosekund od 1970; `None`, gdy `SystemTime` jej nie pomieści (na Windowsie tylko lata 1601–30828).
fn micros_time(us: i64) -> Option<SystemTime> {
    let d = Duration::from_micros(us.unsigned_abs());
    if us >= 0 { SystemTime::UNIX_EPOCH.checked_add(d) } else { SystemTime::UNIX_EPOCH.checked_sub(d) }
}

fn time_micros(t: SystemTime) -> i64 {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_micros()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_micros()).unwrap_or(i64::MAX),
    }
}

/// Indeksy wszystkich tabel (dla `DatabaseMetaData.getIndexInfo`), widziane przez to połączenie:
/// `[n u32]`, każdy `[tabela str][nazwa str][unikalny u8][klucz główny u8][warunek opt_str][k u32]`
/// i `k` części `[0 = kolumna, 1 = wyrażenie u8][tekst str][opcje u8: bit 0 = DESC, bit 1 = NULLS FIRST]`.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_indexes(conn: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        let c = self::conn(conn)?;
        let indexes = lock(&c).indexes()?;
        out.u32(indexes.len() as u32);
        for ix in &indexes {
            out.str(&ix.table);
            out.str(&ix.name);
            out.u8(u8::from(ix.unique));
            out.u8(u8::from(ix.primary));
            out.opt_str(ix.predicate.as_deref());
            out.u32(ix.parts.len() as u32);
            for (i, part) in ix.parts.iter().enumerate() {
                let (kind, text) = match part {
                    IndexPart::Column(name) => (0, name),
                    IndexPart::Expression(text) => (1, text),
                };
                out.u8(kind);
                out.str(text);
                out.u8(ix.options.get(i).map_or(0, |o| o.code()));
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// Wywołanie przez C API jak z Javy: `Ok(treść)` albo `Err(SQLState)`.
    fn call(f: impl FnOnce(*mut usize) -> *mut u8) -> Result<Vec<u8>, String> {
        let mut len = 0usize;
        let ptr = f(&mut len);
        // SAFETY: bufor z `reply` o długości `len`, zwalniany raz
        let reply = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
        unsafe { jd_free(ptr, len) };
        match reply[0] {
            0 => Ok(reply[1..].to_vec()),
            _ => Err(String::from_utf8(reply[1..6].to_vec()).unwrap()),
        }
    }

    fn open(path: &Path, settings: &[(&str, &str)]) -> Result<u64, String> {
        let mut s = Out::default();
        s.u32(settings.len() as u32);
        for (k, v) in settings {
            s.str(k);
            s.str(v);
        }
        let p = path.to_str().unwrap();
        // SAFETY: bufory żyją do końca wywołania
        call(|len| unsafe { jd_open(p.as_ptr(), p.len(), s.0.as_ptr(), s.0.len(), len) }).map(|b| u64::from_le_bytes(b[..8].try_into().unwrap()))
    }

    fn execute(conn: u64, sql: &str, params: &[u8], fetch: u32) -> Result<Vec<u8>, String> {
        execute_with(conn, sql, params, fetch, 0)
    }

    fn execute_with(conn: u64, sql: &str, params: &[u8], fetch: u32, flags: u32) -> Result<Vec<u8>, String> {
        // SAFETY: bufory żyją do końca wywołania
        call(|len| unsafe { jd_execute(conn, sql.as_ptr(), sql.len(), params.as_ptr(), params.len(), fetch, flags, len) })
    }

    const NO_PARAMS: &[u8] = &[0, 0, 0, 0];

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("jadeite-ffi-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("t.jdt")
    }

    #[test]
    fn misuse_gives_errors_not_crashes() {
        let path = temp("misuse");
        let c = open(&path, &[]).unwrap();
        assert_eq!(execute(c, "CREATE TABLE t (id INT PRIMARY KEY)", NO_PARAMS, 10).unwrap(), [0, 0, 0, 0, 0, 0, 0, 0, 0]);
        execute(c, "INSERT INTO t SELECT g FROM generate_series(1, 100) g", NO_PARAMS, 10).unwrap();
        // wynik nie zmieścił się w pierwszej porcji – jest uchwyt
        let rows = execute(c, "SELECT id FROM t", NO_PARAMS, 10).unwrap();
        let cursor = u64::from_le_bytes(rows[1..9].try_into().unwrap());
        assert_ne!(cursor, 0);
        // SAFETY: tylko `out_len` jest wskaźnikiem
        assert!(call(|len| unsafe { jd_fetch(cursor, 1000, len) }).is_ok());
        assert_eq!(call(|len| unsafe { jd_fetch(cursor, 10, len) }), Err("24000".into())); // skończony = zamknięty
        assert!(call(|len| unsafe { jd_cursor_close(cursor, len) }).is_ok()); // drugi raz bez błędu
        assert_eq!(call(|len| unsafe { jd_fetch(u64::MAX, 10, len) }), Err("24000".into()));
        // zepsute bufory od Javy
        assert_eq!(execute(c, "SELECT 1", &[], 10), Err("08P01".into()));
        assert_eq!(execute(c, "SELECT $1", &[1, 0, 0, 0, 99], 10), Err("08P01".into()));
        assert_eq!(execute(c, "SELECT $1", &[1, 0, 0, 0], 10), Err("08P01".into()));
        let bad = [0xff, 0xfe];
        assert_eq!(call(|len| unsafe { jd_execute(c, bad.as_ptr(), 2, NO_PARAMS.as_ptr(), 4, 10, 0, len) }), Err("08P01".into()));
        assert_eq!(call(|len| unsafe { jd_set(c, 9, 9, len) }), Err("08P01".into()));
        assert_eq!(call(|len| unsafe { jd_set(c, 3, 7, len) }), Err("08P01".into()));
        // uchwyt połączenia użyty jako wynik i odwrotnie
        assert_eq!(call(|len| unsafe { jd_fetch(c, 10, len) }), Err("24000".into()));
        assert_eq!(execute(cursor, "SELECT 1", NO_PARAMS, 10), Err("08003".into()));
        assert_eq!(call(|len| unsafe { jd_indexes(cursor, len) }), Err("08003".into()));
        // flaga katalogu: widoki zmaterializowane w `information_schema` (tylko w tym wywołaniu)
        execute(c, "CREATE MATERIALIZED VIEW m AS SELECT 1 AS x", NO_PARAMS, 10).unwrap();
        let types = "SELECT table_type FROM information_schema.tables";
        let has = |reply: Vec<u8>| reply.windows(17).any(|w| w == b"MATERIALIZED VIEW");
        assert!(has(execute_with(c, types, NO_PARAMS, 10, CATALOG).unwrap()));
        assert!(!has(execute(c, types, NO_PARAMS, 10).unwrap()));
        execute(c, "DROP MATERIALIZED VIEW m", NO_PARAMS, 10).unwrap();
        // [n = 1]["t"]["t_pkey"][unikalny][główny][brak warunku][1 część][kolumna]["id"][opcje]
        let ix = call(|len| unsafe { jd_indexes(c, len) }).unwrap();
        assert_eq!(&ix[..4], &[1, 0, 0, 0]);
        assert_eq!(ix.len(), 4 + 5 + 10 + 2 + 4 + 4 + 1 + 6 + 1);
        assert!(call(|len| unsafe { jd_close(c, len) }).is_ok());
        assert!(call(|len| unsafe { jd_close(c, len) }).is_ok());
        assert_eq!(execute(c, "SELECT 1", NO_PARAMS, 10), Err("08003".into()));
        assert_eq!(open(Path::new(""), &[]), Err("08001".into()));
        assert_eq!(open(&path, &[("cachePages", "0")]), Err("22023".into()));
        assert_eq!(open(&path, &[("color", "red")]), Err("22023".into()));
    }

    /// `mem:nazwa`: połączenia z tą samą nazwą widzą jedną bazę, która znika z ostatnim połączeniem
    /// (chyba że `keepAlive=true`); `mem:` bez nazwy – osobna baza każdego połączenia.
    #[test]
    fn memory_databases_live_with_their_connections() {
        let close = |h: u64| call(|len| unsafe { jd_close(h, len) }).unwrap();
        let create = "CREATE TABLE t (id INT PRIMARY KEY)";
        let insert = "INSERT INTO t VALUES (1)";
        let name = format!("mem:ffi-{}", std::process::id());
        let a = open(Path::new(&name), &[]).unwrap();
        let b = open(Path::new(&name), &[("cachePages", "64")]).unwrap();
        execute(a, create, NO_PARAMS, 10).unwrap();
        execute(b, insert, NO_PARAMS, 10).unwrap();
        assert_eq!(execute(a, insert, NO_PARAMS, 10), Err("23505".into()));
        // inna nazwa i baza bez nazwy to osobne bazy
        let other = open(Path::new(&format!("{name}-other")), &[]).unwrap();
        assert_eq!(execute(other, insert, NO_PARAMS, 10), Err("42P01".into()));
        let private = open(Path::new("mem:"), &[]).unwrap();
        assert_eq!(execute(private, insert, NO_PARAMS, 10), Err("42P01".into()));
        execute(private, create, NO_PARAMS, 10).unwrap();
        let private2 = open(Path::new("mem:"), &[]).unwrap();
        assert_eq!(execute(private2, insert, NO_PARAMS, 10), Err("42P01".into()));
        for h in [b, other, private, private2] {
            close(h);
        }
        execute(a, "INSERT INTO t VALUES (2)", NO_PARAMS, 10).unwrap(); // `a` jeszcze trzyma bazę
        close(a);
        // po ostatnim połączeniu baza znikła
        let a = open(Path::new(&name), &[("keepAlive", "true")]).unwrap();
        assert_eq!(execute(a, insert, NO_PARAMS, 10), Err("42P01".into()));
        execute(a, create, NO_PARAMS, 10).unwrap();
        close(a);
        // keepAlive: przetrwała bez połączeń
        let a = open(Path::new(&name), &[]).unwrap();
        execute(a, insert, NO_PARAMS, 10).unwrap();
        close(a);
        // ustawienia bez sensu dla bazy w pamięci
        for settings in [&[("password", "x")][..], &[("walArchive", "/tmp")], &[("keepAlive", "yes")]] {
            assert_eq!(open(Path::new(&name), settings), Err("22023".into()));
        }
        assert_eq!(open(Path::new("mem:"), &[("keepAlive", "true")]), Err("22023".into()));
        assert_eq!(open(&temp("keep"), &[("keepAlive", "true")]), Err("22023".into()));
    }

    /// Savepointy połączenia: przed pierwszym zapisem (bez pisarza) i po nim, błąd i powrót, RELEASE, autocommit.
    #[test]
    fn savepoints_in_jdbc_transactions() {
        let c = open(Path::new("mem:"), &[]).unwrap();
        let set = |what: u32, value: u32| call(|len| unsafe { jd_set(c, what, value, len) }).unwrap();
        let run = |sql: &str| execute(c, sql, NO_PARAMS, 10).map(|_| ());
        run("CREATE TABLE t (id INT PRIMARY KEY)").unwrap();
        assert_eq!(run("SAVEPOINT x"), Err("25P01".into()));
        set(1, 0);
        run("SAVEPOINT s1").unwrap(); // jeszcze bez pisarza
        run("INSERT INTO t VALUES (1)").unwrap();
        run("SAVEPOINT s2").unwrap();
        run("INSERT INTO t VALUES (2)").unwrap();
        assert_eq!(run("INSERT INTO t VALUES (2)"), Err("23505".into()));
        assert_eq!(run("INSERT INTO t VALUES (3)"), Err("25P02".into()));
        assert_eq!(run("RELEASE s2"), Err("25P02".into()));
        run("ROLLBACK TO s2").unwrap();
        run("INSERT INTO t VALUES (2)").unwrap(); // 2 zniknęło razem z s2
        run("ROLLBACK TO SAVEPOINT s1").unwrap(); // savepoint sprzed pisarza: cała transakcja od nowa
        run("INSERT INTO t VALUES (1)").unwrap();
        run("SAVEPOINT a").unwrap();
        run("RELEASE SAVEPOINT s1").unwrap(); // zwalnia też a
        assert_eq!(run("ROLLBACK TO a"), Err("3B001".into())); // bez savepointów błąd kończy transakcję
        assert_eq!(run("SELECT 1"), Err("25P02".into()));
        call(|len| unsafe { jd_rollback(c, len) }).unwrap();
        run("INSERT INTO t VALUES (1)").unwrap();
        run("SAVEPOINT b").unwrap();
        run("INSERT INTO t VALUES (2)").unwrap();
        run("RELEASE b").unwrap();
        call(|len| unsafe { jd_commit(c, len) }).unwrap();
        set(1, 1);
        assert_eq!(run("INSERT INTO t VALUES (1)"), Err("23505".into()));
        assert_eq!(run("INSERT INTO t VALUES (2)"), Err("23505".into()));
        // transakcja tylko do odczytu: savepoint chroni przed błędem
        set(2, 1);
        set(1, 0);
        run("SAVEPOINT r").unwrap();
        assert_eq!(run("SELECT 1 / 0"), Err("22012".into()));
        run("ROLLBACK TO r").unwrap();
        run("SELECT 1").unwrap();
        call(|len| unsafe { jd_commit(c, len) }).unwrap();
        call(|len| unsafe { jd_close(c, len) }).unwrap();
    }

    #[test]
    fn last_connection_closes_the_file() {
        let path = temp("reopen");
        for round in 0..3 {
            let a = open(&path, &[]).unwrap();
            let b = open(&path, &[]).unwrap();
            if round == 0 {
                execute(a, "CREATE TABLE t (id INT PRIMARY KEY)", NO_PARAMS, 10).unwrap();
            }
            execute(b, &format!("INSERT INTO t VALUES ({round})"), NO_PARAMS, 10).unwrap();
            // otwarty wynik trzyma bazę także po zamknięciu połączeń
            let rows = execute(a, "SELECT id FROM t", NO_PARAMS, 1).unwrap();
            let cursor = u64::from_le_bytes(rows[1..9].try_into().unwrap());
            for h in [a, b] {
                call(|len| unsafe { jd_close(h, len) }).unwrap();
            }
            if round > 0 {
                assert_ne!(cursor, 0);
                // SAFETY: tylko `out_len` jest wskaźnikiem
                call(|len| unsafe { jd_fetch(cursor, 100, len) }).unwrap();
            }
            call(|len| unsafe { jd_cursor_close(cursor, len) }).unwrap();
        }
        // plik wolny: zwykłe `Db::open` się udaje
        jadeite::Db::open(&path).unwrap().close().unwrap();
    }
}
