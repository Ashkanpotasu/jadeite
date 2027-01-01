//! Biblioteka natywna dla sterownika JDBC: API w C wywoływane z Javy przez Foreign Function & Memory API (Java 22+)
//! albo JNI (Java 17–21, [`jni`]). Obie drogi idą przez [`jd_call`].
//!
//! Każda funkcja `jd_*` (poza `jd_protocol` i `jd_free`) zwraca bufor odpowiedzi zaalokowany tutaj:
//! bajt `0` + treść albo bajt `1` + błąd (układ w [`wire`]). Java czyta go i oddaje przez [`jd_free`].
//! Połączenia i wyniki to uchwyty liczbowe z tabeli (nie wskaźniki), więc pomyłka po stronie Javy
//! (np. podwójne zamknięcie) daje błąd, a nie uszkodzenie pamięci. Panika jest łapana i zamieniana
//! w błąd `XX000` – nie może przejść przez granicę z Javą.

mod conn;
mod jni;
mod wire;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use jadeite::{BackupOptions, Encryption, Error, IndexPart, Interrupt, RestoreOptions, Until};

use conn::{Conn, Cursor, Isolation, Outcome, Settings};
use wire::{In, Out, Params, sql_error};

/// Systemowy `malloc` na macOS i w musl (Alpine) zwalnia przy wielu wątkach. Dotyczy tylko pamięci tej biblioteki, nie Javy.
#[cfg(any(target_os = "macos", target_env = "musl"))]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Wersja protokołu między tą biblioteką a `Engine.PROTOCOL`; sterownik odmawia pracy przy niezgodności.
pub const PROTOCOL: u32 = 29;

/// Próg wysyłania `bytea` jako uchwyt strumieniowego BLOB-a (256 KiB).
const STREAM_BLOB_MIN: usize = 256 * 1024;
/// Maksymalny rozmiar jednego kawałka w `jd_blob_read` (4 MiB).
const MAX_BLOB_CHUNK: usize = 4 * 1024 * 1024;
/// Maksymalna liczba równocześnie otwartych uchwytów strumieniowych BLOB-ów na jednym połączeniu.
const MAX_BLOBS_PER_CONN: usize = 4096;

/// Flaga `jd_execute`: zapytanie o metadane (protokół 10).
const CATALOG: u32 = 1;

/// Flaga `jd_execute`: instrukcję anulowano, zanim tu dotarła (`cancel()` między instrukcjami wsadu; protokół 15).
const CANCELLED: u32 = 2;

/// Gdy porcja wierszy przekroczy tyle bajtów, wysyłamy ją wcześniej (duże wartości).
const BATCH_BYTES: usize = 1 << 20;

enum Handle {
    Conn(Arc<Mutex<Conn>>, Arc<Running>),
    Cursor(Arc<Mutex<Open>>),
    Blob(u64, Arc<Mutex<BlobEntry>>),
}

/// Bufor strumieniowego BLOB-a powiązany z połączeniem właściciela.
struct BlobEntry {
    writable: bool,
    buf: jadeite::__ffi::BlobBuffer,
}

/// Otwarty wynik i to, co może przerwać jego czytanie.
struct Open {
    cursor: Cursor,
    active: Active,
    owner_conn: u64,
    running: Arc<Running>,
    encrypted: bool,
}

/// Instrukcja, którą można przerwać: znacznik i czas, jaki jej został. Liczy się tylko czas pracy silnika, a nie ten,
/// w którym aplikacja przetwarza pobrane wiersze.
struct Active {
    interrupt: Arc<Interrupt>,
    left: Option<Duration>,
}

impl Active {
    fn run<T>(&mut self, f: impl FnOnce() -> T) -> T {
        let started = self.left.map(|_| Instant::now());
        let result = self.interrupt.run(self.left, f);
        if let (Some(left), Some(started)) = (&mut self.left, started) {
            *left = left.saturating_sub(started.elapsed());
        }
        result
    }
}

/// Ile ostatnich numerów z `cancel` pamięta połączenie.
const CANCELLED_KEPT: usize = 16;

/// Instrukcje połączenia, które trwają albo mają otwarty wynik: `(numer od sterownika, znacznik)`. Osobno od [`Conn`],
/// bo `jd_cancel` przychodzi z innego wątku, gdy połączenie jest zajęte.
struct Running {
    list: Mutex<Vec<(u64, Weak<Interrupt>)>>,
    /// Jeden uchwyt na kolejne instrukcje, dopóki nikt inny go nie trzyma: zwykłe wykonanie nie alokuje nic.
    /// Otwarty wynik dostaje własny uchwyt, więc `cancel` jednego nie rusza drugiego.
    shared: Arc<Interrupt>,
    /// Ostatnie numery z `cancel`. Wsad ma numer użyty tylko raz, więc po nim pozna przerwanie wysłane, zanim się zaczął
    /// (albo między jego częściami). Zwykła instrukcja używa swojego numeru wiele razy i tu nie zagląda.
    cancelled: Mutex<VecDeque<u64>>,
    /// Otwarte uchwyty strumieniowych BLOB-ów należące do tego połączenia (`None` = połączenie zamknięte).
    blobs: Mutex<Option<HashSet<u64>>>,
}

impl Default for Running {
    fn default() -> Self {
        Running {
            list: Mutex::new(Vec::new()),
            shared: Arc::new(Interrupt::default()),
            cancelled: Mutex::new(VecDeque::new()),
            blobs: Mutex::new(Some(HashSet::new())),
        }
    }
}

impl Running {
    fn add_blob(&self, id: u64) -> Result<(), Error> {
        let mut guard = lock(&self.blobs);
        let Some(set) = guard.as_mut() else {
            return Err(sql_error("08003", "the connection is closed"));
        };
        if set.len() >= MAX_BLOBS_PER_CONN {
            return Err(sql_error("53200", "too many open blob handles"));
        }
        set.insert(id);
        Ok(())
    }

    fn remove_blob(&self, id: u64) {
        if let Some(set) = lock(&self.blobs).as_mut() {
            set.remove(&id);
        }
    }

    fn close_blobs(&self) -> Vec<u64> {
        lock(&self.blobs).take().map(|s| s.into_iter().collect()).unwrap_or_default()
    }
    fn start(&self, statement: u64) -> Arc<Interrupt> {
        let mut list = lock(&self.list);
        let shared = Arc::as_ptr(&self.shared);
        // Wpisy czyścimy, zanim sami weźmiemy uchwyt: współdzielony żyje w liście tylko podczas wykonania
        // (potem trzyma go wyłącznie `shared`), wpis własnego uchwytu – dopóki wynik jest otwarty.
        list.retain(|(_, i)| i.strong_count() > usize::from(std::ptr::eq(i.as_ptr(), shared)));
        let interrupt = if Arc::strong_count(&self.shared) == 1 {
            self.shared.reset(); // znacznik z `cancel` między instrukcjami i tak by przepadł (nie ma czego przerywać)
            self.shared.clone()
        } else {
            Arc::new(Interrupt::default())
        };
        list.push((statement, Arc::downgrade(&interrupt)));
        interrupt
    }

    /// Jak [`Running::start`], dla wsadu o numerze użytym tylko dla niego.
    fn start_batch(&self, batch: u64) -> Arc<Interrupt> {
        let interrupt = self.start(batch);
        // po wpisaniu na listę: `cancel` najpierw zapisuje numer, a potem czyta listę, więc jedna ze stron zawsze zobaczy drugą
        if lock(&self.cancelled).contains(&batch) {
            interrupt.cancel();
        }
        interrupt
    }

    /// `0` = wszystkie instrukcje połączenia.
    fn cancel(&self, statement: u64) {
        if statement != 0 {
            let mut cancelled = lock(&self.cancelled);
            if cancelled.len() == CANCELLED_KEPT {
                cancelled.pop_front();
            }
            cancelled.push_back(statement);
        }
        for (_, i) in lock(&self.list).iter().filter(|(id, _)| statement == 0 || *id == statement) {
            if let Some(i) = i.upgrade() {
                i.cancel();
            }
        }
    }
}

/// Tabela uchwytów w częściach: każde wywołanie z Javy szuka swojego uchwytu, a jedna wspólna blokada ustawiałaby
/// wszystkie wątki w kolejce. Uchwyty dostają kolejne numery, więc połączenia trafiają do różnych części.
static HANDLES: [Part; PARTS] = [const { Part(Mutex::new(None)) }; PARTS];
const PARTS: usize = 64;
static NEXT: AtomicU64 = AtomicU64::new(1);

/// Wyrównanie do linii pamięci procesora (128 B na Apple Silicon): sąsiednie blokady nie przeszkadzają sobie nawzajem.
#[repr(align(128))]
struct Part(Mutex<Option<HashMap<u64, Handle>>>);

fn handles(id: u64) -> MutexGuard<'static, Option<HashMap<u64, Handle>>> {
    lock(&HANDLES[id as usize % PARTS].0)
}

fn register(h: Handle) -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    handles(id).get_or_insert_with(HashMap::new).insert(id, h);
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
    conn_running(id).map(|(c, _)| c)
}

fn conn_running(id: u64) -> Result<(Shared<Conn>, Arc<Running>), Error> {
    match handles(id).as_ref().and_then(|h| h.get(&id)) {
        Some(Handle::Conn(c, r)) => Ok((Shared(Some(c.clone())), r.clone())),
        _ => Err(sql_error("08003", "the connection is closed")),
    }
}

fn running(id: u64) -> Option<Arc<Running>> {
    match handles(id).as_ref().and_then(|h| h.get(&id)) {
        Some(Handle::Conn(_, r)) => Some(r.clone()),
        _ => None,
    }
}

fn cursor(id: u64) -> Result<Shared<Open>, Error> {
    match handles(id).as_ref().and_then(|h| h.get(&id)) {
        Some(Handle::Cursor(c)) => Ok(Shared(Some(c.clone()))),
        _ => Err(sql_error("24000", "the result set is closed")),
    }
}

fn register_blob(owner_conn: u64, running: &Running, writable: bool, buf: jadeite::__ffi::BlobBuffer) -> Result<u64, Error> {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    running.add_blob(id)?;
    let entry = Handle::Blob(owner_conn, Arc::new(Mutex::new(BlobEntry { writable, buf })));
    handles(id).get_or_insert_with(HashMap::new).insert(id, entry);
    Ok(id)
}

fn blob(conn_id: u64, blob_id: u64) -> Result<Arc<Mutex<BlobEntry>>, Error> {
    let entry = match handles(blob_id).as_ref().and_then(|h| h.get(&blob_id)) {
        Some(Handle::Blob(owner, b)) if *owner == conn_id => b.clone(),
        _ => return Err(sql_error("55000", "invalid or closed blob handle")),
    };
    Ok(entry)
}

fn read_blob_param(conn_id: u64, blob_id: u64) -> Result<jadeite::Value, Error> {
    let entry = blob(conn_id, blob_id)?;
    let bytes = lock(&entry).buf.read_all()?;
    Ok(jadeite::Value::Bytea(bytes))
}

fn check_blob_param(conn_id: u64, blob_id: u64) -> Result<jadeite::Value, Error> {
    let _ = blob(conn_id, blob_id)?;
    Ok(jadeite::Value::Bytea(Vec::new()))
}

/// Usuwa uchwyt; to, co trzymał, jest porzucane pod blokadą rejestru baz (przez [`Shared`] – także wtedy,
/// gdy ostatnie odwołanie ma jeszcze trwające wywołanie).
fn close(id: u64) {
    let removed = handles(id).as_mut().and_then(|h| h.remove(&id));
    match removed {
        Some(Handle::Conn(c, running)) => {
            drop(lock(&c)); // poczekaj, aż skończy się trwające wywołanie
            for blob_id in running.close_blobs() {
                let _ = handles(blob_id).as_mut().and_then(|h| h.remove(&blob_id));
            }
            drop(Shared(Some(c)));
        }
        Some(Handle::Cursor(c)) => {
            drop(lock(&c));
            drop(Shared(Some(c)));
        }
        Some(Handle::Blob(_, b)) => {
            drop(lock(&b));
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

/// Najmniejszy bufor odpowiedzi: mały wynik mieści się w nim od razu, więc bufor nie rośnie po kilka razy. [`jd_free`] zna
/// z Javy tylko długość odpowiedzi, dlatego krótsza zawsze zajmuje dokładnie tyle.
const REPLY: usize = 512;

/// Bufory odpowiedzi z odzysku: Java oddaje je przez [`jd_free`], a kolejne wywołania tego samego wątku
/// biorą je z powrotem (para malloc/free na każde wywołanie mniej).
const REPLY_POOL: usize = 4;
/// Bufory większe niż ten (wyniki z wieloma wierszami) są zwalniane zamiast odkładane.
const REPLY_POOL_MAX: usize = 64 * 1024;

thread_local! {
    static REPLIES: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
}

/// Buduje odpowiedź, łapiąc błędy i panikę. Długość bufora trafia do `*out_len`.
fn reply(out_len: *mut usize, f: impl FnOnce(&mut Out) -> Result<(), Error>) -> *mut u8 {
    let mut out = Out(REPLIES.with_borrow_mut(Vec::pop).map_or_else(|| Vec::with_capacity(REPLY), |mut v| {
        v.clear();
        v
    }));
    out.u8(0);
    let failure = match catch_unwind(AssertUnwindSafe(|| f(&mut out))) {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e),
        Err(_) => Some(sql_error("XX000", "internal error in the Jadeite native library")),
    };
    if let Some(e) = failure {
        out = Out(vec![1]);
        out.error(&e);
    }
    let mut buf = out.0;
    if !out_len.is_null() {
        // SAFETY: Java przekazuje wskaźnik na zmienną `size_t`
        unsafe { *out_len = buf.len() };
    }
    buf.resize(buf.len().max(REPLY), 0);
    Box::into_raw(buf.into_boxed_slice()).cast::<u8>()
}

/// Wiersze z wyniku do bufora: `[n u32][wiersze]`. Duże wartości `bytea` (`>= STREAM_BLOB_MIN`)
/// trafiają jako uchwyt `[33 u8][handle u64][długość u64]`. Zwraca, czy wynik się skończył.
fn fetch_rows(out: &mut Out, cursor: &mut Cursor, max: u32, owner_conn: u64, running: &Running, encrypted: bool) -> Result<bool, Error> {
    let count_at = out.0.len();
    out.u32(0);
    let start = out.0.len();
    let mut streamed_bytes = 0usize;
    let mut n = 0u32;
    let mut done = false;
    let zone = cursor.zone();
    let enums = cursor.enums();
    let mut created = Vec::new();
    let res: Result<bool, Error> = (|| {
        while n < max.max(1) && (out.0.len() - start).saturating_add(streamed_bytes) < BATCH_BYTES {
            match cursor.next_row() {
                Some(row) => {
                    let row = row?;
                    // strefa raz na wiersz, nie na wartość: przy dużym wyniku to kilkanaście procent czasu
                    zone.scope(|| -> Result<(), Error> {
                        for v in &mut row.into_values() {
                            match v {
                                jadeite::Value::Bytea(b) if b.len() >= STREAM_BLOB_MIN => {
                                    streamed_bytes = streamed_bytes.saturating_add(b.len());
                                    created.push(put_blob(out, std::mem::take(b), owner_conn, running, encrypted)?);
                                }
                                other => out.value_with(other, &enums),
                            }
                        }
                        Ok(())
                    })?;
                    n += 1;
                }
                None => {
                    done = true;
                    break;
                }
            }
        }
        Ok(done)
    })();
    if let Err(e) = res {
        for handle in created {
            running.remove_blob(handle);
            let _ = handles(handle).as_mut().and_then(|h| h.remove(&handle));
        }
        return Err(e);
    }
    out.0[count_at..count_at + 4].copy_from_slice(&n.to_le_bytes());
    Ok(done)
}

/// Duża wartość `bytea` idzie jako uchwyt. Osobno, bo zdarza się rzadko, a pętla wyżej obsługuje każdą wartość każdego wyniku.
#[cold]
#[inline(never)]
fn put_blob(out: &mut Out, bytes: Vec<u8>, owner_conn: u64, running: &Running, encrypted: bool) -> Result<u64, Error> {
    let len = bytes.len() as u64;
    let handle = register_blob(owner_conn, running, false, jadeite::__ffi::BlobBuffer::from_vec(bytes, encrypted)?)?;
    out.u8(33);
    out.u64(handle);
    out.u64(len);
    Ok(handle)
}

/// Wersja protokołu ([`PROTOCOL`]).
#[unsafe(no_mangle)]
pub extern "C" fn jd_protocol() -> u32 {
    PROTOCOL
}

/// Zwalnia bufor odpowiedzi (albo odkłada go do ponownego użycia przez ten sam wątek).
///
/// # Safety
/// `ptr` i `len` muszą pochodzić z odpowiedzi tej biblioteki, każda zwolniona raz.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_free(ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    let len = len.max(REPLY);
    // SAFETY: bufor powstał w `reply` jako `Box<[u8]>` o tej długości, nie mniejszej niż `REPLY`
    let buf = unsafe { Vec::from_raw_parts(ptr, len, len) };
    REPLIES.with_borrow_mut(|p| {
        if p.len() < REPLY_POOL && buf.capacity() <= REPLY_POOL_MAX {
            p.push(buf);
        }
    });
}

/// Otwiera połączenie. Odpowiedź: `[uchwyt u64][nazwa zalogowanej roli]`.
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
        let c = conn::connect(path, settings)?;
        let user = c.user().unwrap_or_default();
        out.u64(register(Handle::Conn(Arc::new(Mutex::new(c)), Arc::default())));
        out.str(&user);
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

/// Wykonuje instrukcję. `params` = `[n u32][wartości]`. Odpowiedź: `[0][liczba wierszy u64][ostrzeżenia]`
/// albo `[1][uchwyt wyniku u64, 0 = cały w odpowiedzi][n u32][kolumny][pierwsza porcja wierszy]`
/// (gdzie porcja kończy się `[ostrzeżenia][jest dalej u8]`).
/// `flags`: bit [`CATALOG`] = zapytanie `DatabaseMetaData` (widoki zmaterializowane widoczne w `information_schema`),
/// bit [`CANCELLED`]. `statement` = numer instrukcji dla [`jd_cancel`] (nadaje sterownik, niezerowy), `timeout` = limit czasu
/// w milisekundach (0 = bez), wspólny dla wykonania i czytania wyniku.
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
    statement: u64,
    timeout: u64,
    out_len: *mut usize,
) -> *mut u8 {
    reply(out_len, |out| {
        // SAFETY: jak w opisie funkcji
        let sql = unsafe { text(sql, sql_len)? };
        let (c, running) = conn_running(conn)?;
        let params = In::new(unsafe { bytes(params, params_len) }).params_with(|id| read_blob_param(conn, id))?;
        let mut encrypted = false;
        let interrupt = running.start(statement);
        if flags & CANCELLED != 0 {
            interrupt.cancel();
        }
        let mut active = Active { interrupt, left: (timeout > 0).then(|| Duration::from_millis(timeout)) };
        let (exec_res, notices) = jadeite::collect_notices(|| -> Result<(Option<u64>, bool), Error> {
            let run = || {
                let mut c = lock(&c);
                encrypted = c.is_encrypted();
                c.execute(sql, params)
            };
            let outcome = active.run(|| match flags & CATALOG != 0 {
                true => jadeite::__ffi::catalog_scope(run),
                false => run(),
            })?;
            match outcome {
                Outcome::Count(n) => {
                    out.u8(0);
                    out.u64(n);
                    Ok((None, true))
                }
                Outcome::Rows(mut cursor) => {
                    out.u8(1);
                    let id_at = out.0.len();
                    out.u64(0);
                    let enums = cursor.enums();
                    cursor.with_columns(|columns| {
                        out.u32(columns.len() as u32);
                        columns.iter().for_each(|c| out.column_with(c, &enums));
                    });
                    let done = active.run(|| fetch_rows(out, &mut cursor, fetch, conn, &running, encrypted));
                    if matches!(done, Ok(false)) {
                        let id = register(Handle::Cursor(Arc::new(Mutex::new(Open {
                            cursor,
                            active,
                            owner_conn: conn,
                            running: running.clone(),
                            encrypted,
                        }))));
                        out.0[id_at..id_at + 8].copy_from_slice(&id.to_le_bytes());
                    }
                    // skończony wynik wolno porzucić bez blokady rejestru baz: `c` trzyma połączenie, a ono bazę
                    Ok((Some(0), done?))
                }
            }
        });
        let (rows, done) = exec_res?;
        out.notices(&notices);
        if rows.is_some() {
            // `jest dalej` zostaje na samym końcu, bo `JadeiteServer` sprawdza ostatni bajt odpowiedzi `FETCH`.
            out.u8(u8::from(!done));
        }
        Ok(())
    })
}

/// Wykonuje wsad jednakowych instrukcji (JDBC `executeBatch`) jednym wywołaniem – bez osobnej odpowiedzi,
/// uchwytu przerywania i blokady połączenia na wiersz. `params` = `[wiersze u32][na wiersz: długość u32 + parametry]`.
/// Odpowiedź: `[wykonane u32][liczby wierszy u64 × wykonane][ostrzeżenia][błąd u8][gdy 1: błąd jak w reszcie funkcji]`;
/// błąd dotyczy wiersza o numerze `wykonane` (licząc od 0), dalsze wiersze nie są wykonywane.
/// Limit czasu dotyczy każdego wiersza osobno, jak przy wywołaniach pojedynczych. `batch` = numer użyty tylko dla tego wsadu
/// (także dla kolejnych jego części): `jd_cancel` z tym numerem działa również, gdy przyszedł przed wywołaniem.
///
/// # Safety
/// Wskaźniki z długościami opisują bufory ważne przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_execute_batch(
    conn: u64,
    sql: *const u8,
    sql_len: usize,
    params: *const u8,
    params_len: usize,
    batch: u64,
    timeout: u64,
    out_len: *mut usize,
) -> *mut u8 {
    reply(out_len, |out| {
        // SAFETY: jak w opisie funkcji
        let sql = unsafe { text(sql, sql_len)? };
        let mut rows = Batch::new(unsafe { bytes(params, params_len) })?;
        let (c, running) = conn_running(conn)?;
        let interrupt = running.start_batch(batch);
        let per_row = (timeout > 0).then(|| Duration::from_millis(timeout));
        let mut active = Active { interrupt, left: per_row };
        let done_at = out.0.len();
        out.u32(0);
        let mut done = 0u32;
        let mut failure = None;
        let (batch_res, notices) = jadeite::collect_notices(|| -> Result<(), Error> {
            let conn_id = conn;
            let mut conn = lock(&c);
            let mut prepared = None;
            let mut params = Params { values: Vec::new(), open: Vec::new() };
            conn.set_batch(true);
            loop {
                match rows.next_params_into(conn_id, &mut params) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(e) if e.sqlstate() == "08P01" => {
                        conn.set_batch(false);
                        return Err(e);
                    }
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
                active.left = per_row; // limit czasu liczy się dla każdego wiersza osobno
                match active.run(|| conn.execute_batch_row(sql, &mut params, &mut prepared)) {
                    Ok(Outcome::Count(n)) => {
                        out.u64(n);
                        done += 1;
                    }
                    Ok(Outcome::Rows(_)) => {
                        failure = Some(sql_error("0100E", "A result was returned when none was expected."));
                        break;
                    }
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
            }
            conn.set_batch(false);
            Ok(())
        });
        batch_res?;
        out.0[done_at..done_at + 4].copy_from_slice(&done.to_le_bytes());
        out.notices(&notices);
        match failure {
            None => out.u8(0),
            Some(e) => {
                out.u8(1);
                out.error(&e);
            }
        }
        Ok(())
    })
}

/// Parametry wsadu: `[wiersze u32][na wiersz: długość u32 + parametry w formacie `In`], czytane po jednym.
struct Batch<'a> {
    input: In<'a>,
    left: u32,
}

impl<'a> Batch<'a> {
    fn new(buf: &'a [u8]) -> Result<Batch<'a>, Error> {
        let mut input = In::new(buf);
        let left = input.u32()?;
        Ok(Batch { input, left })
    }

    /// Parametry następnego wiersza wpisane do `out`; `false` na końcu (bufor musi być wtedy przeczytany w całości).
    fn next_params_into(&mut self, conn_id: u64, out: &mut Params) -> Result<bool, Error> {
        if self.left == 0 {
            if !self.input.is_empty() {
                return Err(sql_error("08P01", "invalid message from the JDBC driver: trailing bytes in a batch"));
            }
            return Ok(false);
        }
        self.left -= 1;
        let row = self.input.bytes()?;
        In::new(row).params_into_with(out, |id| read_blob_param(conn_id, id))?;
        Ok(true)
    }
}

/// Przerywa instrukcję `statement` połączenia (`0` = wszystkie): trwającą albo z niedoczytanym wynikiem. Nie czeka na nią;
/// przerwana daje `57014`. Nic nie trwa albo połączenie zamknięte – bez skutku i bez błędu. Wolno wołać z innego wątku.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_cancel(conn: u64, statement: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |_| {
        if let Some(r) = running(conn) {
            r.cancel(statement);
        }
        Ok(())
    })
}

/// Następna porcja wierszy: `[n u32][wiersze][ostrzeżenia][jest dalej u8]`. Skończony albo błędny wynik
/// jest zamykany.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_fetch(cursor: u64, fetch: u32, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        let c = self::cursor(cursor)?;
        let (done, notices) = jadeite::collect_notices(|| {
            let mut open = lock(&c);
            let Open { cursor, active, owner_conn, running, encrypted } = &mut *open;
            // wynik policzony od razu nie ma już czego sprawdzać, więc anulowanie widać tylko tutaj
            active.run(|| {
                if !cursor.is_committed() {
                    jadeite::__ffi::check_interrupt()?;
                }
                fetch_rows(out, cursor, fetch, *owner_conn, running, *encrypted)
            })
        });
        if !matches!(done, Ok(false)) {
            close(cursor);
        }
        let done = done?;
        out.notices(&notices);
        out.u8(u8::from(!done));
        Ok(())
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

/// Opis instrukcji bez jej wykonania: `[n u32][typy parametrów][1 = zwraca wiersze, 0 = nie]`, przy `1` dalej `[n u32][kolumny]`. `params` jak w [`jd_execute`], NULL = wartości jeszcze nie podano
/// (typ wynika z miejsca w instrukcji).
///
/// # Safety
/// Wskaźniki z długościami opisują bufory ważne przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_describe(
    conn: u64,
    sql: *const u8,
    sql_len: usize,
    params: *const u8,
    params_len: usize,
    out_len: *mut usize,
) -> *mut u8 {
    reply(out_len, |out| {
        // SAFETY: jak w opisie funkcji
        let sql = unsafe { text(sql, sql_len)? };
        let c = self::conn(conn)?;
        let params = In::new(unsafe { bytes(params, params_len) }).params_with(|id| check_blob_param(conn, id))?;
        let d = lock(&c).describe(sql, &params.values)?;
        let enums = d.enums();
        out.u32(d.params.len() as u32);
        d.params.iter().for_each(|t| out.data_type_with(*t, &enums));
        out.u8(u8::from(d.columns.is_some()));
        if let Some(columns) = &d.columns {
            out.u32(columns.len() as u32);
            columns.iter().for_each(|c| out.column_with(c, &enums));
        }
        Ok(())
    })
}

/// Zatwierdza transakcję; odpowiedź: `[ostrzeżenia]`.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_commit(conn: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        let c = self::conn(conn)?;
        let (res, notices) = jadeite::collect_notices(|| lock(&c).commit());
        res?;
        out.notices(&notices);
        Ok(())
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
        let db = lock(&c).administered("back up the database")?;
        db.backup_with(path, BackupOptions::new().encryption(encryption))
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
        let db = lock(&c).administered("change the database password")?;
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
        let db = lock(&c).administered("run a checkpoint")?;
        db.checkpoint()
    })
}

/// Wyłączenie `keepAlive` nazwanej bazy w pamięci: znika z ostatnim połączeniem (protokół 18).
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_stop_keep_alive(conn: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |_| {
        let c = self::conn(conn)?;
        let db = lock(&c).administered("stop keepAlive")?;
        conn::stop_keep_alive(&db)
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

/// Powiadomienia z kanałów, których połączenie słucha (`LISTEN`, protokół 26); gdy żadnego nie ma, czeka najwyżej `wait` milisekund.
/// Czekanie nie zajmuje połączenia. Odpowiedź: `[liczba u32]` i na każde `[kanał str][treść str]`.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_notifications(conn: u64, wait: u32, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        let mailbox = lock(&*self::conn(conn)?).mailbox();
        let list = mailbox.take(Duration::from_millis(wait.into()));
        out.u32(list.len() as u32);
        for n in &list {
            out.str(&n.channel);
            out.str(&n.payload);
        }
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
        let password: Option<jadeite::Password> = r.opt_str()?.map(Into::into);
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
        let mut opts = RestoreOptions::new(backup, archive).until(until);
        if let Some(p) = password {
            opts = opts.password(p);
        }
        let restored = jadeite::restore(&target, opts)?;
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
        out.u64(jadeite::prune_archive(&archive, &backup, password)?);
        Ok(())
    })
}

/// Odzyskuje ocalałe dane z uszkodzonego pliku bazy do nowego pliku (protokół 29).
/// Żądanie: `[source str][target str][password opt_str][enc_mode u8][new_password str (jeśli enc_mode == 2)]`.
/// Odpowiedź: `[tables u64][rows u64][rows_skipped u64][kv_entries u64][kv_skipped u64][damaged_pages u64][warnings_len u32][warnings str...]`.
///
/// # Safety
/// `request` wskazuje `request_len` bajtów ważnych przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_recover(request: *const u8, request_len: usize, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        // SAFETY: jak w opisie funkcji
        let mut r = In::new(unsafe { bytes(request, request_len) });
        let source = PathBuf::from(r.str()?);
        let target = PathBuf::from(r.str()?);
        let password = r.opt_str()?;
        let enc_mode = r.u8()?;
        let encryption = match enc_mode {
            0 => Encryption::Same,
            1 => Encryption::None,
            2 => Encryption::Password(r.str()?.into()),
            _ => return Err(sql_error("08P01", format!("invalid message from the JDBC driver: recovery encryption mode {enc_mode}"))),
        };
        if !r.is_empty() {
            return Err(sql_error("08P01", "invalid message from the JDBC driver: trailing bytes"));
        }
        let mut opts = jadeite::RecoverOptions::new().encryption(encryption);
        if let Some(pw) = password {
            opts = opts.password(pw);
        }
        let res = jadeite::recover(&source, &target, opts)?;
        out.u64(res.tables);
        out.u64(res.rows);
        out.u64(res.rows_skipped);
        out.u64(res.kv_entries);
        out.u64(res.kv_skipped);
        out.u64(res.damaged_pages);
        out.u32(res.warnings.len() as u32);
        for w in &res.warnings {
            out.str(w);
        }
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
/// `[n u32]`, każdy `[schemat str][tabela str][nazwa str][unikalny u8][klucz główny u8][warunek opt_str][k u32]`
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
            out.str(&ix.schema);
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
                    _ => return Err(sql_error("XX000", "unsupported index part")),
                };
                out.u8(kind);
                out.str(text);
                out.u8(ix.options.get(i).map_or(0, |o| u8::from(o.desc) | (u8::from(o.nulls_first) << 1)));
            }
        }
        Ok(())
    })
}

/// Wczytuje skrypt SQL po kawałku: `step` 0 = początek (`flags` 1 = pomijaj błędne instrukcje), 1 = dane, 2 = ostatnie dane,
/// 3 = porzucenie. Odpowiedź: `[ostrzeżenia]`, a po kroku 2 najpierw
/// `[instrukcje u64][wiersze u64][pominięte u64][n u32][n × linia u64, instrukcja, kod, powód]`.
///
/// # Safety
/// Wskaźniki z długościami opisują bufory ważne przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_import(conn: u64, data: *const u8, data_len: usize, step: u32, flags: u32, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        // SAFETY: jak w opisie funkcji
        let data = unsafe { bytes(data, data_len) };
        let (c, running) = conn_running(conn)?;
        let mut active = Active { interrupt: running.start(0), left: None };
        let (result, notices) = jadeite::collect_notices(|| {
            active.run(|| {
                let mut c = lock(&c);
                match step {
                    0 => c.import_start(flags & 1 != 0).map(|()| None),
                    1 | 2 => c.import_data(data, step == 2),
                    3 => {
                        c.import_abort();
                        Ok(None)
                    }
                    _ => Err(sql_error("08P01", format!("invalid message from the JDBC driver: script step {step}"))),
                }
            })
        });
        if let Some(r) = result? {
            out.u64(r.statements);
            out.u64(r.rows);
            out.u64(r.skipped_count);
            out.u32(r.skipped.len() as u32);
            for s in &r.skipped {
                out.u64(s.line);
                out.str(&s.statement);
                out.str(&s.code);
                out.str(&s.reason);
            }
        }
        out.notices(&notices);
        Ok(())
    })
}

/// Tworzy nowy, zapisywalny uchwyt strumieniowego BLOB-a (protokół 28). Odpowiedź: `[handle u64]`.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_blob_create(conn: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        let (c, running) = conn_running(conn)?;
        let encrypted = lock(&c).is_encrypted();
        let id = register_blob(conn, &running, true, jadeite::__ffi::BlobBuffer::new(encrypted))?;
        out.u64(id);
        Ok(())
    })
}

/// Odczytuje do `len` bajtów (najwyżej [`MAX_BLOB_CHUNK`]) od `offset`. Odpowiedź: `[bytes]`.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_blob_read(conn: u64, blob_id: u64, offset: u64, len: u32, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |out| {
        let entry = blob(conn, blob_id)?;
        let want = (len as usize).min(MAX_BLOB_CHUNK);
        let data = lock(&entry).buf.read_at(offset, want)?;
        out.bytes(&data);
        Ok(())
    })
}

/// Zapisuje `data` w buforze strumieniowego BLOB-a od `offset`. Odpowiedź: `[nowa długość u64]`.
///
/// # Safety
/// `data` wskazuje `data_len` bajtów ważnych przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_blob_write(
    conn: u64,
    blob_id: u64,
    offset: u64,
    data: *const u8,
    data_len: usize,
    out_len: *mut usize,
) -> *mut u8 {
    reply(out_len, |out| {
        if data_len > MAX_BLOB_CHUNK {
            return Err(sql_error("22023", "blob write chunk exceeds maximum size"));
        }
        // SAFETY: jak w opisie funkcji
        let data = unsafe { bytes(data, data_len) };
        let entry = blob(conn, blob_id)?;
        let mut entry = lock(&entry);
        if !entry.writable {
            return Err(sql_error("55000", "blob handle is read-only"));
        }
        let new_len = entry.buf.write_at(offset, data)?;
        out.u64(new_len);
        Ok(())
    })
}

/// Przycina zapisywalny bufor strumieniowego BLOB-a do `new_len`.
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_blob_truncate(conn: u64, blob_id: u64, new_len: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |_| {
        let entry = blob(conn, blob_id)?;
        let mut entry = lock(&entry);
        if !entry.writable {
            return Err(sql_error("55000", "blob handle is read-only"));
        }
        entry.buf.truncate(new_len)?;
        Ok(())
    })
}

/// Zamyka uchwyt strumieniowego BLOB-a (bez błędu, gdy już zamknięty).
///
/// # Safety
/// `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_blob_close(conn: u64, blob_id: u64, out_len: *mut usize) -> *mut u8 {
    reply(out_len, |_| {
        let removed = {
            let mut part = handles(blob_id);
            match part.as_ref().and_then(|h| h.get(&blob_id)) {
                Some(Handle::Blob(owner, _)) if *owner == conn => part.as_mut().and_then(|h| h.remove(&blob_id)),
                _ => None,
            }
        };
        if let Some(Handle::Blob(_, b)) = removed {
            drop(lock(&b));
            if let Some(r) = running(conn) {
                r.remove_blob(blob_id);
            }
        }
        Ok(())
    })
}

/// Jedno wejście do wszystkich funkcji zwracających odpowiedź (protokół 19). Dzięki niemu FFM i JNI nie mają własnych list funkcji,
/// które mogłyby się rozjechać. Numery jak w `Native.java`; znaczenie argumentów zależy od funkcji:
/// `first` i `second` to bufory (tekst w UTF-8 albo wartości), reszta to liczby.
///
/// # Safety
/// Wskaźniki z długościami opisują bufory ważne przez czas wywołania; `out_len` wskazuje `size_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jd_call(
    function: u32,
    handle: u64,
    first: *const u8,
    first_len: usize,
    second: *const u8,
    second_len: usize,
    a: u32,
    b: u32,
    c: u64,
    d: u64,
    out_len: *mut usize,
) -> *mut u8 {
    // SAFETY: warunki wywoływanych funkcji są takie same jak tej
    unsafe {
        match function {
            1 => jd_open(first, first_len, second, second_len, out_len),
            2 => jd_close(handle, out_len),
            3 => jd_execute(handle, first, first_len, second, second_len, a, b, c, d, out_len),
            4 => jd_cancel(handle, c, out_len),
            5 => jd_fetch(handle, a, out_len),
            6 => jd_cursor_close(handle, out_len),
            7 => jd_describe(handle, first, first_len, second, second_len, out_len),
            8 => jd_commit(handle, out_len),
            9 => jd_rollback(handle, out_len),
            10 => jd_set(handle, a, b, out_len),
            11 => jd_backup(handle, first, first_len, a, second, second_len, out_len),
            12 => jd_change_password(handle, first, first_len, out_len),
            13 => jd_checkpoint(handle, out_len),
            14 => jd_stop_keep_alive(handle, out_len),
            15 => jd_indexes(handle, out_len),
            16 => jd_last_commit(handle, out_len),
            17 => jd_restore(first, first_len, out_len),
            18 => jd_prune_archive(first, first_len, out_len),
            19 => jd_execute_batch(handle, first, first_len, second, second_len, c, d, out_len),
            20 => jd_import(handle, first, first_len, a, b, out_len),
            21 => jd_notifications(handle, a, out_len),
            22 => jd_blob_create(handle, out_len),
            23 => jd_blob_read(handle, c, d, a, out_len),
            24 => jd_blob_write(handle, c, d, first, first_len, out_len),
            25 => jd_blob_truncate(handle, c, d, out_len),
            26 => jd_blob_close(handle, c, out_len),
            27 => jd_recover(first, first_len, out_len),
            _ => reply(out_len, |_| Err(sql_error("08P01", format!("invalid message from the JDBC driver: function {function}")))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn describe_returns_parameter_types_and_columns() {
        let c = open(Path::new("mem:"), &[]).unwrap();
        execute(c, "CREATE TABLE t (id BIGINT PRIMARY KEY, a INT)", NO_PARAMS, 10).unwrap();
        let describe = |sql: &str, params: &[u8]| {
            call(|len| unsafe { jd_describe(c, sql.as_ptr(), sql.len(), params.as_ptr(), params.len(), len) })
        };
        let mut two = Out::default();
        two.u32(2);
        two.value(&jadeite::Value::Null);
        two.value(&jadeite::Value::Null);
        assert_eq!(describe("INSERT INTO t VALUES ($1, $2)", &two.0).unwrap(), [2, 0, 0, 0, 3, 2, 0]);
        let returning = describe("INSERT INTO t VALUES ($1, $2) RETURNING a", &two.0).unwrap();
        assert_eq!(returning, [2, 0, 0, 0, 3, 2, 1, 1, 0, 0, 0, 1, 0, 0, 0, b'a', 2]);
        assert_eq!(describe("INSERT INTO t VALUES ($1, $2)", NO_PARAMS), Err("08P01".into()));
        assert_eq!(describe("SELECT * FROM missing WHERE $1 = $2", &two.0), Err("42P01".into()));
        assert_eq!(describe("SELECT 1", &[9]), Err("08P01".into()));
        call(|len| unsafe { jd_close(c, len) }).unwrap();
    }

    /// O znaczeniu wartości bez typu decyduje instrukcja; pamięć typów nie może przeżyć zmiany schematu.
    #[test]
    fn open_parameters_take_the_type_of_their_place() {
        let c = open(Path::new("mem:"), &[]).unwrap();
        let run = |sql: &str, params: &[u8]| execute(c, sql, params, 10);
        let moment = |local: i64, instant: i64| {
            let mut p = Out::default();
            p.u32(1);
            p.u8(29);
            p.value(&jadeite::Value::Timestamp(local));
            p.i64(instant);
            p.0
        };
        let text = |s: &str| {
            let mut p = Out::default();
            p.u32(1);
            p.u8(28);
            p.str(s);
            p.0
        };
        let count = |sql: &str| u64::from_le_bytes(run(sql, NO_PARAMS).unwrap()[1..9].try_into().unwrap());
        run("CREATE TABLE t (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, at TIMESTAMPTZ, j JSONB)", NO_PARAMS).unwrap();
        let insert = "INSERT INTO t (at) VALUES ($1)";
        run(insert, &moment(0, 60_000_000)).unwrap();
        run(insert, &moment(0, 60_000_000)).unwrap();
        assert_eq!(count("DELETE FROM t WHERE at = '1970-01-01 00:01:00+00'"), 2);
        // ten sam tekst instrukcji, inny typ kolumny: w transakcji, po niej i po jej wycofaniu
        let alter = "ALTER TABLE t ALTER COLUMN at TYPE TIMESTAMP";
        call(|len| unsafe { jd_set(c, 1, 0, len) }).unwrap();
        run(alter, NO_PARAMS).unwrap();
        run(insert, &moment(0, 60_000_000)).unwrap();
        assert_eq!(count("DELETE FROM t WHERE at = '1970-01-01 00:00:00'"), 1);
        call(|len| unsafe { jd_rollback(c, len) }).unwrap();
        run(insert, &moment(0, 60_000_000)).unwrap();
        assert_eq!(count("DELETE FROM t WHERE at = '1970-01-01 00:01:00+00'"), 1);
        run(alter, NO_PARAMS).unwrap();
        call(|len| unsafe { jd_commit(c, len) }).unwrap();
        run(insert, &moment(0, 60_000_000)).unwrap();
        assert_eq!(count("DELETE FROM t WHERE at = '1970-01-01 00:00:00'"), 1);
        call(|len| unsafe { jd_commit(c, len) }).unwrap();

        run("INSERT INTO t (j) VALUES ($1)", &text("{\"a\": [1]}")).unwrap();
        assert_eq!(count("DELETE FROM t WHERE j @> '{\"a\": [1]}'"), 1);
        // zły tekst przerywa transakcję jak każdy błąd instrukcji, a błąd samej instrukcji zostaje jej błędem
        assert_eq!(run("INSERT INTO t (j) VALUES ($1)", &text("{")), Err("22P02".into()));
        assert_eq!(run("SELECT 1", NO_PARAMS), Err("25P02".into()));
        assert_eq!(run("SELECT $1", &text("x")), Err("25P02".into()));
        call(|len| unsafe { jd_rollback(c, len) }).unwrap();
        assert_eq!(run("SELECT * FROM missing WHERE a = $1", &text("x")), Err("42P01".into()));
        call(|len| unsafe { jd_close(c, len) }).unwrap();
    }

    /// Każdy numer z `Native.java` prowadzi do swojej funkcji, a nieznany daje błąd.
    #[test]
    fn one_entry_reaches_every_function() {
        let at = |function: u32, handle: u64, first: &[u8], second: &[u8], a: u32, b: u32| {
            // SAFETY: bufory żyją do końca wywołania
            call(|len| unsafe {
                jd_call(function, handle, first.as_ptr(), first.len(), second.as_ptr(), second.len(), a, b, 0, 0, len)
            })
        };
        let path = temp("entry");
        let c = u64::from_le_bytes(at(1, 0, path.to_str().unwrap().as_bytes(), NO_PARAMS, 0, 0).unwrap()[..8].try_into().unwrap());
        at(3, c, b"CREATE TABLE t (id INT PRIMARY KEY)", NO_PARAMS, 10, 0).unwrap();
        assert_eq!(at(16, c, &[], &[], 0, 0).unwrap(), 2u64.to_le_bytes()); // numer ostatniej transakcji: utworzenie pliku i tabeli
        assert_eq!(at(15, c, &[], &[], 0, 0).unwrap()[..4], [1, 0, 0, 0]); // jeden indeks: klucz główny
        at(10, c, &[], &[], 1, 0).unwrap(); // autocommit wyłączony
        at(3, c, b"INSERT INTO t SELECT * FROM generate_series(1, 100)", NO_PARAMS, 10, 0).unwrap();
        at(9, c, &[], &[], 0, 0).unwrap(); // rollback
        let deleted = at(3, c, b"DELETE FROM t", NO_PARAMS, 10, 0).unwrap();
        assert_eq!(deleted[1..9], 0u64.to_le_bytes());
        assert_eq!(deleted[9..13], 0u32.to_le_bytes());
        at(3, c, b"INSERT INTO t SELECT * FROM generate_series(1, 100)", NO_PARAMS, 10, 0).unwrap();
        at(8, c, &[], &[], 0, 0).unwrap(); // commit
        let rows = at(3, c, b"SELECT id FROM t", NO_PARAMS, 10, 0).unwrap();
        let cursor = u64::from_le_bytes(rows[1..9].try_into().unwrap());
        assert_eq!(at(5, cursor, &[], &[], 10, 0).unwrap()[..4], [10, 0, 0, 0]);
        at(6, cursor, &[], &[], 0, 0).unwrap();
        assert_eq!(at(5, cursor, &[], &[], 10, 0), Err("24000".into()));
        at(8, c, &[], &[], 0, 0).unwrap();
        assert_eq!(at(7, c, b"SELECT 1", NO_PARAMS, 0, 0).unwrap()[..5], [0, 0, 0, 0, 1]);
        at(4, c, &[], &[], 0, 0).unwrap(); // nic nie trwa
        at(13, c, &[], &[], 0, 0).unwrap();
        let copy = path.with_file_name("copy.jdt");
        at(11, c, copy.to_str().unwrap().as_bytes(), &[], 0, 0).unwrap();
        assert!(copy.exists());
        assert!(at(12, c, b"secret", &[], 0, 0).is_err()); // baza bez szyfrowania
        assert_eq!(at(14, c, &[], &[], 0, 0), Err("22023".into())); // plik, nie baza w pamięci
        assert_eq!(at(17, 0, &[9], &[], 0, 0), Err("08P01".into()));
        assert_eq!(at(18, 0, &[9], &[], 0, 0), Err("08P01".into()));
        assert_eq!(at(27, 0, &[9], &[], 0, 0), Err("08P01".into()));
        at(2, c, &[], &[], 0, 0).unwrap();
        assert_eq!(at(8, c, &[], &[], 0, 0), Err("08003".into()));
        assert_eq!(at(21, c, &[], &[], 0, 0), Err("08003".into()));
        assert_eq!(at(22, c, &[], &[], 0, 0), Err("08003".into()));
        for unknown in [0, 28, u32::MAX] {
            assert_eq!(at(unknown, 0, &[], &[], 0, 0), Err("08P01".into()));
        }
    }

    #[test]
    fn recover_over_ffi() {
        let src = temp("ffi-recover-src");
        let dst = temp("ffi-recover-dst");
        let _ = std::fs::remove_file(&dst);
        let c = open(&src, &[]).unwrap();
        execute(c, "CREATE TABLE items (id INT PRIMARY KEY, name TEXT)", NO_PARAMS, 10).unwrap();
        execute(c, "INSERT INTO items VALUES (1, 'a'), (2, 'b')", NO_PARAMS, 10).unwrap();
        call(|len| unsafe { jd_close(c, len) }).unwrap();

        let mut req = Out::default();
        req.str(src.to_str().unwrap());
        req.str(dst.to_str().unwrap());
        req.opt_str(None);
        req.u8(0); // Encryption::Same
        let reply = call(|len| unsafe { jd_call(27, 0, req.0.as_ptr(), req.0.len(), [].as_ptr(), 0, 0, 0, 0, 0, len) }).unwrap();
        let mut r = In::new(&reply);
        assert_eq!(r.i64().unwrap(), 1); // tables
        assert_eq!(r.i64().unwrap(), 2); // rows
        assert_eq!(r.i64().unwrap(), 0); // rows_skipped
        assert_eq!(r.i64().unwrap(), 0); // kv_entries
        assert_eq!(r.i64().unwrap(), 0); // kv_skipped
        assert_eq!(r.i64().unwrap(), 0); // damaged_pages
        assert_eq!(r.u32().unwrap(), 0); // warnings

        let db = jadeite::Db::open(&dst).unwrap();
        let count = db.query("SELECT count(*) FROM items", &[]).unwrap().next().unwrap().unwrap()[0].as_i64().unwrap();
        assert_eq!(count, 2);
        let _ = db.close();
        let _ = std::fs::remove_file(&dst);
        let _ = std::fs::remove_file(format!("{}-wal", dst.display()));
    }

    #[test]
    fn streamed_blobs_round_trip_and_cleanup() {
        let c1 = open(Path::new("mem:"), &[]).unwrap();
        let c2 = open(Path::new("mem:"), &[]).unwrap();
        execute(c1, "CREATE TABLE blobs (id INT PRIMARY KEY, data BYTEA)", NO_PARAMS, 10).unwrap();

        let b = u64::from_le_bytes(call(|len| unsafe { jd_blob_create(c1, len) }).unwrap()[..8].try_into().unwrap());
        let part1 = vec![0x11u8; 200 * 1024];
        let part2 = vec![0x22u8; 150 * 1024];
        let mut expected = part1.clone();
        expected.extend_from_slice(&part2);
        let l1 = u64::from_le_bytes(call(|len| unsafe { jd_blob_write(c1, b, 0, part1.as_ptr(), part1.len(), len) }).unwrap()[..8].try_into().unwrap());
        assert_eq!(l1 as usize, part1.len());
        let l2 = u64::from_le_bytes(call(|len| unsafe { jd_blob_write(c1, b, l1, part2.as_ptr(), part2.len(), len) }).unwrap()[..8].try_into().unwrap());
        assert_eq!(l2 as usize, expected.len());
        // inne połączenie nie ma dostępu do uchwytu
        assert_eq!(call(|len| unsafe { jd_blob_read(c2, b, 0, 10, len) }), Err("55000".into()));

        // truncate i ponowne dopisanie
        let cut = expected.len() - 1024;
        call(|len| unsafe { jd_blob_truncate(c1, b, cut as u64, len) }).unwrap();
        let tail = vec![0x33u8; 1024];
        expected.truncate(cut);
        expected.extend_from_slice(&tail);
        call(|len| unsafe { jd_blob_write(c1, b, cut as u64, tail.as_ptr(), tail.len(), len) }).unwrap();

        // describe i execute z parametrem tag 33
        let mut p = Out::default();
        p.u32(2);
        p.value(&jadeite::Value::Integer(1));
        p.u8(33);
        p.u64(b);
        let d_sql = "INSERT INTO blobs VALUES ($1, $2)";
        assert_eq!(
            call(|len| unsafe { jd_describe(c1, d_sql.as_ptr(), d_sql.len(), p.0.as_ptr(), p.0.len(), len) }).unwrap()[..6],
            [2, 0, 0, 0, 2, 7]
        );
        execute(c1, d_sql, &p.0, 10).unwrap();
        call(|len| unsafe { jd_blob_close(c1, b, len) }).unwrap();
        assert_eq!(call(|len| unsafe { jd_blob_read(c1, b, 0, 10, len) }), Err("55000".into()));

        // SELECT >= 256 KiB wraca jako tag 33 + handle + len
        let res = execute(c1, "SELECT data FROM blobs WHERE id = 1", NO_PARAMS, 10).unwrap();
        let mut r = In::new(&res[1 + 8 + 4..]); // pomiń kind=1, cursor, col_count
        let _col_name = r.str().unwrap();
        let col_kind = r.u8().unwrap();
        assert_eq!(col_kind, 7);
        assert_eq!(r.u32().unwrap(), 1);
        assert_eq!(r.u8().unwrap(), 33);
        let rb = u64::from_le_bytes((0..8).map(|_| r.u8().unwrap()).collect::<Vec<_>>().try_into().unwrap());
        let rlen = u64::from_le_bytes((0..8).map(|_| r.u8().unwrap()).collect::<Vec<_>>().try_into().unwrap());
        assert_eq!(rlen as usize, expected.len());
        // uchwyt odczytowy jest tylko do odczytu
        assert_eq!(call(|len| unsafe { jd_blob_write(c1, rb, 0, b"x".as_ptr(), 1, len) }), Err("55000".into()));
        let mut got = Vec::new();
        let mut off = 0u64;
        while off < rlen {
            let reply = call(|len| unsafe { jd_blob_read(c1, rb, off, 65_536, len) }).unwrap();
            let chunk_len = u32::from_le_bytes(reply[..4].try_into().unwrap()) as usize;
            assert!(chunk_len > 0);
            got.extend_from_slice(&reply[4..4 + chunk_len]);
            off += chunk_len as u64;
        }
        assert_eq!(got, expected);

        // nie zamknięty uchwyt `rb` znika przy jd_close(c1)
        call(|len| unsafe { jd_close(c1, len) }).unwrap();
        assert_eq!(call(|len| unsafe { jd_blob_read(c2, rb, 0, 10, len) }), Err("55000".into()));
        assert!(handles(rb).as_ref().and_then(|h| h.get(&rb)).is_none());
        call(|len| unsafe { jd_close(c2, len) }).unwrap();
    }

    /// Skrypt po kawałku: w trakcie połączenie nie przyjmuje niczego innego, a porzucenie i błąd wycofują całość.
    #[test]
    fn script_comes_in_pieces() {
        let c = open(Path::new("mem:"), &[]).unwrap();
        let step = |step: u32, data: &[u8], flags: u32| call(|len| unsafe { jd_import(c, data.as_ptr(), data.len(), step, flags, len) });
        let count = || execute(c, "SELECT count(*) FROM information_schema.tables WHERE table_name = 't'", NO_PARAMS, 10).map(|r| r[r.len() - 13]);
        assert_eq!(step(1, b"SELECT 1;", 0), Err("55000".into()));
        for end in [3, 9] {
            step(0, &[], 0).unwrap();
            step(1, b"CREATE TABLE t (id int); INSERT INTO t VALUES (1); SEL", 0).unwrap();
            assert_eq!(step(0, &[], 0), Err("55006".into()));
            assert_eq!(execute(c, "SELECT 1", NO_PARAMS, 10), Err("55006".into()));
            assert_eq!(call(|len| unsafe { jd_commit(c, len) }), Err("55006".into()));
            match end {
                3 => drop(step(3, &[], 0).unwrap()),
                _ => assert_eq!(step(2, b"ECT nothing", 0), Err("42703".into())),
            }
            assert_eq!(step(2, &[], 0), Err("55000".into()));
            assert_eq!(count().unwrap(), 0);
        }
        assert_eq!(step(7, &[], 0), Err("08P01".into()));
        step(3, &[], 0).unwrap(); // nie ma czego porzucać
        step(0, &[], 1).unwrap();
        step(1, b"CREATE TABLE t (id int); INSERT INTO t VALUES (1); SEL", 0).unwrap();
        let report = step(2, b"ECT nothing", 0).unwrap();
        assert_eq!(report[..28], [2, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(count().unwrap(), 1);
        // zamknięcie połączenia w trakcie
        step(0, &[], 0).unwrap();
        step(1, b"DROP TABLE t; ", 0).unwrap();
        call(|len| unsafe { jd_close(c, len) }).unwrap();
        assert_eq!(step(1, b"SELECT 1;", 0), Err("08003".into()));
    }

    /// Wsad jednakowych instrukcji jednym wywołaniem ([`jd_execute_batch`]): liczby wierszy po kolei,
    /// błąd wiersza przerywa resztę, wcześniejszy `cancel` przerywa pierwszy wiersz, zepsuty bufor to `08P01`.
    #[test]
    fn batch_runs_in_one_call() {
        let c = open(Path::new("mem:"), &[]).unwrap();
        let run = |sql: &str, params: &[u8]| execute(c, sql, params, 10);
        let int = |v: i64| {
            let mut p = Out::default();
            p.u32(1);
            p.value(&jadeite::Value::BigInt(v));
            p.0
        };
        // [wiersze u32][na wiersz: długość u32 + parametry]
        let flatten = |rows: &[Vec<u8>]| -> Vec<u8> {
            let mut b = Out::default();
            b.u32(rows.len() as u32);
            for r in rows {
                b.bytes(r);
            }
            b.0
        };
        let batch_with = |sql: &str, rows: &[Vec<u8>], id: u64| -> Result<Vec<u8>, String> {
            let buf = flatten(rows);
            call(|len| unsafe { jd_execute_batch(c, sql.as_ptr(), sql.len(), buf.as_ptr(), buf.len(), id, 0, len) })
        };
        let batch = |sql: &str, rows: &[Vec<u8>]| batch_with(sql, rows, 1);
        // (wykonane wiersze, ich liczby wierszy, SQLState błędu)
        let counts = |reply: &[u8]| -> (u32, Vec<u64>, Option<String>) {
            let done = u32::from_le_bytes(reply[..4].try_into().unwrap()) as usize;
            let mut out = Vec::with_capacity(done);
            for i in 0..done {
                out.push(u64::from_le_bytes(reply[4 + i * 8..12 + i * 8].try_into().unwrap()));
            }
            let at = 4 + done * 8;
            let notices = u32::from_le_bytes(reply[at..at + 4].try_into().unwrap());
            assert_eq!(notices, 0);
            let at = at + 4;
            let failed = reply[at] != 0;
            (done as u32, out, failed.then(|| String::from_utf8(reply[at + 1..at + 6].to_vec()).unwrap()))
        };

        run("CREATE TABLE t (id INT PRIMARY KEY)", NO_PARAMS).unwrap();
        assert_eq!(counts(&batch("INSERT INTO t VALUES ($1)", &[int(1), int(2), int(3)]).unwrap()), (3, vec![1, 1, 1], None));
        // duplikat w drugim wierszu: pierwszy wykonany, reszta nie
        assert_eq!(counts(&batch("INSERT INTO t VALUES ($1)", &[int(4), int(2), int(5)]).unwrap()), (1, vec![1], Some("23505".into())));
        // 4 jest w tabeli, 5 nie (autocommit: każdy wiersz osobno)
        assert_eq!(counts(&batch("DELETE FROM t WHERE id = $1", &[int(4), int(5)]).unwrap()), (2, vec![1, 0], None));
        // instrukcja zwracająca wiersze nie należy do wsadu
        assert_eq!(counts(&batch("SELECT $1", &[int(1)]).unwrap()), (0, vec![], Some("0100E".into())));
        // pusty wsad: zero wierszy, bez błędu
        assert_eq!(counts(&batch("INSERT INTO t VALUES ($1)", &[]).unwrap()), (0, vec![], None));
        // `cancel` sprzed startu przerywa wsad o tym numerze (także jego dalsze części), ale nie inny wsad ani zwykłą instrukcję
        call(|len| unsafe { jd_cancel(c, 9, len) }).unwrap();
        for _ in 0..2 {
            assert_eq!(counts(&batch_with("INSERT INTO t VALUES ($1)", &[int(9)], 9).unwrap()), (0, vec![], Some("57014".into())));
        }
        let insert = "INSERT INTO t VALUES (9)";
        call(|len| unsafe { jd_execute(c, insert.as_ptr(), insert.len(), NO_PARAMS.as_ptr(), NO_PARAMS.len(), 10, 0, 9, 0, len) }).unwrap();
        assert_eq!(counts(&batch_with("DELETE FROM t WHERE id = $1", &[int(9)], 10).unwrap()), (1, vec![1], None));
        // w transakcji: błąd wiersza przerywa ją jak przy pojedynczych wywołaniach
        call(|len| unsafe { jd_set(c, 1, 0, len) }).unwrap(); // autocommit wyłączony
        assert_eq!(counts(&batch("INSERT INTO t VALUES ($1)", &[int(7), int(7)]).unwrap()), (1, vec![1], Some("23505".into())));
        assert_eq!(run("INSERT INTO t VALUES (8)", NO_PARAMS), Err("25P02".into()));
        call(|len| unsafe { jd_rollback(c, len) }).unwrap();
        call(|len| unsafe { jd_set(c, 1, 1, len) }).unwrap();
        // zepsute bufory: wiersz poza deklarowaną liczbą i ucięty wiersz
        let mut trailing = flatten(&[int(100)]);
        trailing.push(7);
        assert_eq!(call(|len| unsafe {
            let sql = b"INSERT INTO t VALUES ($1)";
            jd_execute_batch(c, sql.as_ptr(), sql.len(), trailing.as_ptr(), trailing.len(), 1, 0, len)
        }), Err("08P01".into()));
        let truncated = &flatten(&[int(1)])[..6];
        assert_eq!(call(|len| unsafe {
            let sql = b"INSERT INTO t VALUES ($1)";
            jd_execute_batch(c, sql.as_ptr(), sql.len(), truncated.as_ptr(), truncated.len(), 1, 0, len)
        }), Err("08P01".into()));
        call(|len| unsafe { jd_close(c, len) }).unwrap();
    }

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
        call(|len| unsafe { jd_execute(conn, sql.as_ptr(), sql.len(), params.as_ptr(), params.len(), fetch, flags, 1, 0, len) })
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
        assert_eq!(execute(c, "CREATE TABLE t (id INT PRIMARY KEY)", NO_PARAMS, 10).unwrap(), [0; 13]);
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
        assert_eq!(call(|len| unsafe { jd_execute(c, bad.as_ptr(), 2, NO_PARAMS.as_ptr(), 4, 10, 0, 1, 0, len) }), Err("08P01".into()));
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
        // [n = 1]["public"]["t"]["t_pkey"][unikalny][główny][brak warunku][1 część][kolumna]["id"][opcje]
        let ix = call(|len| unsafe { jd_indexes(c, len) }).unwrap();
        assert_eq!(&ix[..4], &[1, 0, 0, 0]);
        assert_eq!(ix.len(), 4 + 10 + 5 + 10 + 2 + 4 + 4 + 1 + 6 + 1);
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

    /// Anulowanie i limit czasu: trwająca instrukcja, niedoczytany wynik, wsad, brak trwającej instrukcji, zamknięte połączenie.
    #[test]
    fn statements_can_be_cancelled() {
        const FOREVER: &str = "SELECT count(*) FROM generate_series(1, 4000000000) g";
        let c = open(Path::new("mem:"), &[]).unwrap();
        // SAFETY: bufory żyją do końca wywołania
        let run = |sql: &str, flags: u32, statement: u64, timeout: u64| {
            call(|len| unsafe { jd_execute(c, sql.as_ptr(), sql.len(), NO_PARAMS.as_ptr(), 4, 10, flags, statement, timeout, len) })
        };
        let cancel = |statement: u64| call(|len| unsafe { jd_cancel(c, statement, len) }).unwrap();
        let cancelled = Err("57014".to_string());
        let cursor = |reply: Vec<u8>| u64::from_le_bytes(reply[1..9].try_into().unwrap());

        cancel(7); // nic nie trwa
        run("SELECT 1", 0, 7, 0).unwrap();
        assert_eq!(run(FOREVER, 0, 7, 30), cancelled);
        for (running, target) in [(7, 7), (8, 0)] {
            std::thread::scope(|s| {
                let t = s.spawn(|| run(FOREVER, 0, running, 0));
                std::thread::sleep(Duration::from_millis(50));
                cancel(99); // inna instrukcja
                std::thread::sleep(Duration::from_millis(50));
                assert!(!t.is_finished());
                while !t.is_finished() {
                    cancel(target);
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert_eq!(t.join().unwrap(), cancelled);
            });
        }
        // niedoczytany wynik: strumieniowy i policzony od razu (transakcja pisząca)
        run("CREATE TABLE t (id INT)", 0, 1, 0).unwrap();
        run("INSERT INTO t SELECT g FROM generate_series(1, 5000) g", 0, 1, 0).unwrap();
        for autocommit in [1, 0] {
            call(|len| unsafe { jd_set(c, 1, autocommit, len) }).unwrap();
            run("UPDATE t SET id = id", 0, 1, 0).unwrap();
            let open = cursor(run("SELECT id FROM t", 0, 5, 0).unwrap());
            let other = cursor(run("SELECT id FROM t", 0, 6, 0).unwrap());
            call(|len| unsafe { jd_fetch(open, 10, len) }).unwrap();
            cancel(5);
            assert_eq!(call(|len| unsafe { jd_fetch(open, 10, len) }), cancelled);
            assert_eq!(call(|len| unsafe { jd_fetch(open, 10, len) }), Err("24000".into()));
            call(|len| unsafe { jd_fetch(other, 10_000, len) }).unwrap();
        }
        // w transakcji: anulowanie to błąd jak każdy inny, także zgłoszone przed startem
        assert_eq!(run("SELECT 1", CANCELLED, 1, 0), cancelled);
        assert_eq!(run("SELECT 1", 0, 1, 0), Err("25P02".into()));
        call(|len| unsafe { jd_rollback(c, len) }).unwrap();
        run("SAVEPOINT s", 0, 1, 0).unwrap();
        run("DELETE FROM t WHERE id = 1", 0, 1, 0).unwrap();
        assert_eq!(run("DELETE FROM t", CANCELLED, 1, 0), cancelled);
        run("ROLLBACK TO s", CANCELLED, 1, 0).unwrap(); // powrotu nie da się anulować
        run("SELECT 1", 0, 1, 0).unwrap();
        // limit liczy tylko pracę silnika, nie przerwy między porcjami
        let open = cursor(run("SELECT id FROM t", 0, 9, 1000).unwrap());
        std::thread::sleep(Duration::from_millis(1100));
        call(|len| unsafe { jd_fetch(open, 10_000, len) }).unwrap();
        call(|len| unsafe { jd_close(c, len) }).unwrap();
        cancel(1); // zamknięte połączenie: bez błędu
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
    /// Odpowiedź krótsza, równa i dłuższa niż najmniejszy bufor wraca w całości.
    #[test]
    fn replies_of_every_length() {
        let c = open(Path::new("mem:"), &[]).unwrap();
        for n in (0..40).chain(REPLY - 80..REPLY + 20).chain([5000]) {
            let reply = execute(c, &format!("SELECT repeat('x', {n}) || 'end' AS s"), NO_PARAMS, 10).unwrap();
            assert_eq!(reply.iter().filter(|b| **b == b'x').count(), n);
            assert_eq!(reply[reply.len() - 8..], *b"end\0\0\0\0\0");
        }
        call(|len| unsafe { jd_close(c, len) }).unwrap();
    }

    /// Połączenie zamykane w trakcie zapytania z innego wątku: plik jest zwalniany pod blokadą rejestru baz, więc ponowne
    /// otwarcie nigdy nie trafia na jeszcze zablokowany plik.
    #[test]
    fn connections_closed_during_queries_free_the_file() {
        std::thread::scope(|s| {
            for thread in 0..4 {
                // osobny plik, żeby każde zamknięcie było ostatnim
                s.spawn(move || {
                    let path = temp(&format!("race{thread}"));
                    let c = open(&path, &[]).unwrap();
                    execute(c, "CREATE TABLE t (id INT PRIMARY KEY)", NO_PARAMS, 10).unwrap();
                    execute(c, "INSERT INTO t SELECT g FROM generate_series(1, 300) g", NO_PARAMS, 10).unwrap();
                    call(|len| unsafe { jd_close(c, len) }).unwrap();
                    for round in 0..150 {
                        let c = open(&path, &[]).unwrap();
                        let fetch = if round % 2 == 0 { 1000 } else { 10 };
                        let query = std::thread::spawn(move || {
                            while let Ok(rows) = execute(c, "SELECT id FROM t", NO_PARAMS, fetch) {
                                let cursor = u64::from_le_bytes(rows[1..9].try_into().unwrap());
                                call(|len| unsafe { jd_cursor_close(cursor, len) }).unwrap();
                            }
                        });
                        std::thread::sleep(Duration::from_micros(50 * (round + thread) % 400));
                        call(|len| unsafe { jd_close(c, len) }).unwrap();
                        // od razu, choć zapytanie mogło jeszcze nie oddać bazy
                        let again = open(&path, &[]).unwrap();
                        query.join().unwrap();
                        call(|len| unsafe { jd_close(again, len) }).unwrap();
                        jadeite::Db::open(&path).unwrap().close().unwrap();
                    }
                });
            }
        });
    }

    #[test]
    fn read_only_autocommit_sees_function_turning_writer() {
        let path = temp("ro_cache");
        let w = open(&path, &[]).unwrap();
        execute(w, "CREATE TABLE log (x INT)", NO_PARAMS, 10).unwrap();
        execute(w, "CREATE FUNCTION f() RETURNS INT LANGUAGE sql AS 'SELECT 1'", NO_PARAMS, 10).unwrap();

        let ro = open(&path, &[]).unwrap();
        call(|len| unsafe { jd_set(ro, 2, 1, len) }).unwrap();
        // pierwsze wykonanie zapisuje w `described` info.writes = false
        let rows = execute(ro, "SELECT f()", NO_PARAMS, 10).unwrap();
        let cursor = u64::from_le_bytes(rows[1..9].try_into().unwrap());
        call(|len| unsafe { jd_cursor_close(cursor, len) }).unwrap();

        execute(w, "CREATE OR REPLACE FUNCTION f() RETURNS INT LANGUAGE sql AS 'INSERT INTO log VALUES (1) RETURNING 1'", NO_PARAMS, 10).unwrap();
        // drugie wykonanie w readOnly musi odrzucić zapis kodem 25006 i nie wpisać wiersza
        let err = execute(ro, "SELECT f()", NO_PARAMS, 10).unwrap_err();
        assert_eq!(err, "25006");
        call(|len| unsafe { jd_close(ro, len) }).unwrap();
        call(|len| unsafe { jd_close(w, len) }).unwrap();
        let db = jadeite::Db::open(&path).unwrap();
        assert_eq!(db.query("SELECT count(*) FROM log", &[]).unwrap().next().unwrap().unwrap()[0], jadeite::Value::BigInt(0));
    }

    #[test]
    fn blob_limits_and_batch_error_recovery() {
        let c = open(Path::new("mem:"), &[]).unwrap();
        // Odrzucenie porcji > MAX_BLOB_CHUNK (4 MiB) kodem 22023.
        let b_res = call(|len| unsafe { jd_blob_create(c, len) }).unwrap();
        let blob_id = u64::from_le_bytes(b_res[..8].try_into().unwrap());
        let too_big = vec![0u8; MAX_BLOB_CHUNK + 1];
        let err = call(|len| unsafe { jd_blob_write(c, blob_id, 0, too_big.as_ptr(), too_big.len(), len) }).unwrap_err();
        assert_eq!(err, "22023");
        call(|len| unsafe { jd_blob_close(c, blob_id, len) }).unwrap();

        // Odzyskanie stanu batch po błędzie read_blob_param (zamknięty uchwyt BLOB).
        execute(c, "CREATE TABLE bt (id INT PRIMARY KEY, data BYTEA)", NO_PARAMS, 10).unwrap();
        let mut row = Out::default();
        row.u32(2);
        row.u8(3); // int32
        row.0.extend_from_slice(&1i32.to_le_bytes());
        row.u8(33); // closed blob handle
        row.u64(blob_id);
        let mut batch = Out::default();
        batch.u32(1);
        batch.bytes(&row.0);
        let sql = "INSERT INTO bt VALUES ($1, $2)";
        let res = call(|len| unsafe { jd_execute_batch(c, sql.as_ptr(), sql.len(), batch.0.as_ptr(), batch.0.len(), 77, 0, len) }).unwrap();
        assert_eq!(u32::from_le_bytes(res[..4].try_into().unwrap()), 0);
        // Po błędzie kolejne zapytanie na tym samym połączeniu musi działać normalnie (batch = false).
        execute(c, "INSERT INTO bt VALUES (2, '\\x0102'::bytea)", NO_PARAMS, 10).unwrap();
        // Limit MAX_BLOBS_PER_CONN (4096) -> 53200.
        let mut ids = Vec::with_capacity(MAX_BLOBS_PER_CONN);
        for _ in 0..MAX_BLOBS_PER_CONN {
            let r = call(|len| unsafe { jd_blob_create(c, len) }).unwrap();
            ids.push(u64::from_le_bytes(r[..8].try_into().unwrap()));
        }
        assert_eq!(call(|len| unsafe { jd_blob_create(c, len) }).unwrap_err(), "53200");
        for id in ids {
            call(|len| unsafe { jd_blob_close(c, id, len) }).unwrap();
        }
        call(|len| unsafe { jd_close(c, len) }).unwrap();
    }

    struct FuzzRng(u64);
    impl FuzzRng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() as usize) % n
        }
    }

    fn env_u64(name: &str) -> Option<u64> {
        std::env::var(name).ok().and_then(|v| v.parse().ok())
    }

    #[test]
    fn fuzz_jd_call_and_wire_protocol() {
        let rounds = env_u64("JADEITE_FFI_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 300 } else { 3000 });
        let seed = env_u64("JADEITE_FFI_SEED").unwrap_or(0);
        let mut rng = FuzzRng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);

        // 1. Fuzzowanie dekodera wire (In::value i In::params_with).
        let mut sample_param = Out::default();
        sample_param.u32(2);
        sample_param.value(&jadeite::Value::Integer(7));
        sample_param.u8(33);
        sample_param.u64(123);
        let sample_arr = {
            let mut o = Out::default();
            o.u8(25);
            o.u8(3);
            o.u8(1);
            o.u32(2);
            o.i32(1);
            o.value(&jadeite::Value::Integer(10));
            o.value(&jadeite::Value::Null);
            o.0
        };
        let wire_bases = [sample_param.0.as_slice(), sample_arr.as_slice()];
        for _ in 0..rounds {
            let buf: Vec<u8> = match rng.below(3) {
                0 => {
                    let len = rng.below(64);
                    (0..len).map(|_| rng.next() as u8).collect()
                }
                1 => {
                    let mut v = wire_bases[rng.below(wire_bases.len())].to_vec();
                    let flips = 1 + rng.below(4);
                    for _ in 0..flips {
                        if !v.is_empty() {
                            let i = rng.below(v.len());
                            v[i] = match rng.below(3) {
                                0 => rng.next() as u8,
                                1 => [0, 1, 25, 28, 29, 30, 33, 0xff][rng.below(8)],
                                _ => v[i] ^ (1 << rng.below(8)),
                            };
                        }
                    }
                    v
                }
                _ => {
                    let b = wire_bases[rng.below(wire_bases.len())];
                    b[..rng.below(b.len() + 1)].to_vec()
                }
            };
            let _ = In::new(&buf).value();
            let _ = In::new(&buf).params_with(|_| Ok(jadeite::Value::Bytea(b"x".to_vec())));
        }

        // 2. Fuzzowanie jd_call po wszystkich kodach operacji 0..=27 i u32::MAX.
        // Katalog tymczasowy gwarantuje, że żadna operacja plikowa nie wyjdzie poza temp_dir.
        let fuzz_dir = std::env::temp_dir().join(format!("jadeite-ffi-fuzz-{}-{seed}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fuzz_dir);
        std::fs::create_dir_all(&fuzz_dir).unwrap();
        let backup_path = fuzz_dir.join("bak.jdt");
        let open_path = fuzz_dir.join("db.jdt");
        let mem_url = b"mem:";
        let open_bytes = open_path.to_str().unwrap().as_bytes().to_vec();
        let backup_bytes = backup_path.to_str().unwrap().as_bytes().to_vec();

        let invoke = |func: u32, handle: u64, first: &[u8], second: &[u8], a: u32, b: u32, c: u64, d: u64| -> (bool, Vec<u8>) {
            let mut len = 0usize;
            // SAFETY: bufory żyją przez czas wywołania, `len` jest poprawnym wskaźnikiem
            let ptr = unsafe {
                jd_call(func, handle, first.as_ptr(), first.len(), second.as_ptr(), second.len(), a, b, c, d, &mut len)
            };
            assert!(!ptr.is_null(), "jd_call returned null for function {func}");
            assert!(len >= 1, "jd_call returned empty reply for function {func}");
            // SAFETY: `ptr` ma co najmniej `len` bajtów i został zaalokowany przez `jd_call`
            let reply = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
            // SAFETY: zwalniamy bufor zwrócony przez `jd_call`
            unsafe { jd_free(ptr, len) };
            match reply[0] {
                0 => (true, reply[1..].to_vec()),
                1 => {
                    assert!(reply.len() >= 6, "short error reply for function {func}: {reply:?}");
                    let code = &reply[1..6];
                    assert!(code.iter().all(|b| b.is_ascii_alphanumeric()), "bad SQLSTATE {code:?} for function {func}");
                    (false, reply[1..].to_vec())
                }
                tag => panic!("invalid reply tag {tag} for function {func}"),
            }
        };

        let (ok, r) = invoke(1, 0, mem_url, NO_PARAMS, 0, 0, 0, 0);
        assert!(ok);
        let main_conn = u64::from_le_bytes(r[..8].try_into().unwrap());
        let _ = invoke(3, main_conn, b"CREATE TABLE ft (id INT PRIMARY KEY, v TEXT, b BYTEA)", NO_PARAMS, 10, 0, 50, 0);
        let _ = invoke(3, main_conn, b"INSERT INTO ft VALUES (1, 'a', '\\x0102'::bytea)", NO_PARAMS, 10, 0, 50, 0);

        let mut conns = vec![main_conn];
        let mut cursors: Vec<u64> = Vec::new();
        let mut blobs: Vec<u64> = Vec::new();
        let sqls: [&[u8]; 6] = [
            b"SELECT * FROM ft",
            b"SELECT $1, $2",
            b"INSERT INTO ft VALUES (9, 'z', NULL)",
            b"SELECT FROM",
            b"\xff\xfe",
            b"",
        ];

        for _ in 0..rounds {
            let func = match rng.below(31) {
                29 => 28,
                30 => u32::MAX,
                x => x as u32,
            };
            let random_bytes = |rng: &mut FuzzRng| -> Vec<u8> {
                let len = rng.below(48);
                (0..len).map(|_| rng.next() as u8).collect()
            };
            let pick_handle = |rng: &mut FuzzRng, list: &[u64]| -> u64 {
                if !list.is_empty() && rng.below(2) == 0 {
                    list[rng.below(list.len())]
                } else {
                    match rng.below(4) {
                        0 => 0,
                        1 => u64::MAX,
                        2 => main_conn,
                        _ => rng.next(),
                    }
                }
            };
            let handle = match func {
                5 | 6 => pick_handle(&mut rng, &cursors),
                _ => pick_handle(&mut rng, &conns),
            };
            let (first, second, a, b, c, d): (Vec<u8>, Vec<u8>, u32, u32, u64, u64) = match func {
                1 => {
                    // Tylko `mem:` lub kontrolowany katalog tymczasowy (nigdy CWD).
                    let p = if rng.below(2) == 0 { mem_url.to_vec() } else { open_bytes.clone() };
                    let opts = if rng.below(2) == 0 { NO_PARAMS.to_vec() } else { random_bytes(&mut rng) };
                    (p, opts, 0, 0, 0, 0)
                }
                3 | 7 => {
                    let sql = if rng.below(2) == 0 { sqls[rng.below(sqls.len())].to_vec() } else { random_bytes(&mut rng) };
                    let params = match rng.below(3) {
                        0 => NO_PARAMS.to_vec(),
                        1 => sample_param.0.clone(),
                        _ => random_bytes(&mut rng),
                    };
                    (sql, params, rng.below(20) as u32, rng.below(4) as u32, (1 + rng.below(50)) as u64, rng.next())
                }
                11 => {
                    // Zapis tylko do kontrolowanego pliku w temp_dir.
                    (backup_bytes.clone(), random_bytes(&mut rng), rng.below(3) as u32, 0, 0, 0)
                }
                17 | 18 | 27 => {
                    // Niepoprawne bufory opcji: failują na dekodowaniu zanim dotkną obcych ścieżek.
                    let mut bad = random_bytes(&mut rng);
                    if !bad.is_empty() && bad[0] == 0 {
                        bad[0] = 9;
                    }
                    (bad, Vec::new(), 0, 0, 0, 0)
                }
                19 => {
                    let sql = sqls[rng.below(sqls.len())].to_vec();
                    (sql, random_bytes(&mut rng), 0, 0, (rng.below(50)) as u64, rng.below(2) as u64)
                }
                21 => {
                    // Ograniczone czekanie na powiadomienia (0..=5 ms).
                    (Vec::new(), Vec::new(), rng.below(5) as u32, 0, 0, 0)
                }
                23 => {
                    let bid = pick_handle(&mut rng, &blobs);
                    let want = [0, 1, 64, MAX_BLOB_CHUNK as u32, u32::MAX][rng.below(5)];
                    (Vec::new(), Vec::new(), want, 0, bid, rng.below(4096) as u64)
                }
                24 => {
                    let bid = pick_handle(&mut rng, &blobs);
                    let data = random_bytes(&mut rng);
                    (data, Vec::new(), 0, 0, bid, rng.below(4096) as u64)
                }
                25 | 26 => {
                    let bid = pick_handle(&mut rng, &blobs);
                    (Vec::new(), Vec::new(), 0, 0, bid, rng.below(4096) as u64)
                }
                _ => {
                    let f = if rng.below(2) == 0 { random_bytes(&mut rng) } else { Vec::new() };
                    let s = if rng.below(2) == 0 { random_bytes(&mut rng) } else { Vec::new() };
                    (f, s, rng.below(12) as u32, rng.below(12) as u32, rng.next(), rng.next())
                }
            };
            let (ok, payload) = invoke(func, handle, &first, &second, a, b, c, d);
            if ok {
                match func {
                    1 if payload.len() >= 8 => {
                        let new_c = u64::from_le_bytes(payload[..8].try_into().unwrap());
                        if conns.len() < 8 {
                            conns.push(new_c);
                        } else {
                            let _ = invoke(2, new_c, &[], &[], 0, 0, 0, 0);
                        }
                    }
                    3 if payload.len() >= 9 && payload[0] == 1 => {
                        let cur = u64::from_le_bytes(payload[1..9].try_into().unwrap());
                        if cursors.len() < 16 {
                            cursors.push(cur);
                        } else {
                            let _ = invoke(6, cur, &[], &[], 0, 0, 0, 0);
                        }
                    }
                    22 if payload.len() >= 8 => {
                        let bid = u64::from_le_bytes(payload[..8].try_into().unwrap());
                        if blobs.len() < 16 {
                            blobs.push(bid);
                        } else {
                            let _ = invoke(26, handle, &[], &[], 0, 0, bid, 0);
                        }
                    }
                    _ => {}
                }
            }
            // Nie pozwól, by główny uchwyt zniknął na długo z puli fuzzowania.
            if func == 2 && handle == main_conn {
                let (ok, r) = invoke(1, 0, mem_url, NO_PARAMS, 0, 0, 0, 0);
                if ok && r.len() >= 8 {
                    let c = u64::from_le_bytes(r[..8].try_into().unwrap());
                    if !conns.contains(&c) {
                        conns.push(c);
                    }
                }
            }
        }

        for cur in cursors {
            let _ = invoke(6, cur, &[], &[], 0, 0, 0, 0);
        }
        for c in conns {
            for b in &blobs {
                let _ = invoke(26, c, &[], &[], 0, 0, *b, 0);
            }
            let _ = invoke(2, c, &[], &[], 0, 0, 0, 0);
        }
        let _ = std::fs::remove_dir_all(&fuzz_dir);
    }
}
