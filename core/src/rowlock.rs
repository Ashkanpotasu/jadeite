//! Blokady pojedynczych wierszy (0.7.0, krok 19f): `SELECT ... FOR UPDATE` w READ COMMITTED sterownika JDBC.
//!
//! W bazie pisze jedna transakcja naraz. Dawniej `FOR UPDATE` brało pisarza do końca transakcji, więc blokada jednego wiersza
//! zatrzymywała wszystkie zapisy. Teraz instrukcja z `FOR UPDATE` bierze pisarza na chwilę: czyta najnowszy stan, zapisuje
//! zablokowane wiersze tutaj ([`Locks`]) i oddaje pisarza. Blokady trzyma blok transakcji sesji (`SessionHandle`) aż do jej końca.
//! Gdy wiersza nie da się wskazać (tabela bez klucza głównego, podzapytanie, ponad [`MAX_ROWS`] wierszy), działa stary sposób.
//!
//! Zapisy pytają tę listę o każdy zmieniany wiersz ([`write`]); bez żadnych blokad nie sprawdzają nic ([`Locks::any`]).
//! Nowa blokada powstaje tylko w rękach pisarza, więc w trakcie cudzej transakcji piszącej lista się nie powiększa.
//!
//! Osłona ([`GRACE`]): transakcja bez własnych blokad, która chce zacząć pisać, czeka najwyżej sekundę na koniec transakcji
//! z młodszymi blokadami. Bez niej zwykły układ „zablokuj wiersz, potem go zmień” kończyłby się zakleszczeniem: pisarz, który
//! zmienił już coś wcześniej, czekałby na ten wiersz z pisarzem w ręku, a właściciel blokady – na pisarza. PostgreSQL tego
//! nie zna, bo pisze w nim wielu naraz.
//!
//! Instrukcja, która trafi na cudzą blokadę, a jej transakcja jeszcze nic nie zmieniła, nie czeka z pisarzem w ręku: zgłasza
//! błąd z numerem właściciela ([`take_retry`]), wołający oddaje pisarza, czeka ([`Locks::wait_owner`]) i wykonuje ją od nowa.

//!
//! Kilku piszących (0.13.0, krok 25d, `Options::concurrent_writes`): transakcja oddaje pisarza po każdej instrukcji ([`crate::draft`]),
//! więc tutaj zapisuje wszystko, czego nikt inny nie może ruszyć przed jej końcem: zmienione i wstawione wiersze oraz wartości pilnowane
//! przez `UNIQUE` i `EXCLUDE` ([`hold_value`]). Na cudzą blokadę nikt nie czeka z pisarzem w ręku: instrukcja zawsze jest cofana i ponawiana,
//! więc osłona nie jest potrzebna. Kto musi mieć bazę dla siebie (zmiana schematu, bardzo duża transakcja), czeka przy bramce
//! ([`Locks::wait_alone`]), aż skończą wszyscy, którzy mają niezatwierdzone zmiany; w tym czasie nikt nowy nie zaczyna.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use crate::advisory::Key;
use crate::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use crate::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::error::{Error, Result, sql_err};
use crate::interrupt;
use crate::sql::ast::{LockStrength, LockWait};

/// Jak długo blokada działa po staremu, czyli zatrzymuje transakcje bez blokad, które chcą zacząć pisać.
pub(crate) const GRACE: Duration = Duration::from_secs(1);

/// Najwięcej wierszy zablokowanych przez jedną transakcję; więcej = blokada całej bazy, jak dawniej (pamięć).
pub(crate) const MAX_ROWS: usize = 10_000;

/// Co ile czekający sprawdza anulowanie instrukcji.
const POLL: Duration = Duration::from_millis(20);

/// Siła blokady, jak w PostgreSQL. Zapis wiersza to `NoKeyUpdate` (bez zmiany klucza) albo `Update`
/// (usunięcie, zmiana klucza); sprawdzenie klucza obcego w tabeli nadrzędnej to `KeyShare`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Mode {
    KeyShare,
    Share,
    NoKeyUpdate,
    Update,
}

impl Mode {
    /// Tabela zgodności z dokumentacji PostgreSQL („Row-Level Locks”): suma numerów ≥ 3 = konflikt.
    fn conflicts(self, other: Mode) -> bool {
        self as u8 + other as u8 >= 3
    }

    pub(crate) fn of(s: LockStrength) -> Mode {
        match s {
            LockStrength::KeyShare => Mode::KeyShare,
            LockStrength::Share => Mode::Share,
            LockStrength::NoKeyUpdate => Mode::NoKeyUpdate,
            LockStrength::Update => Mode::Update,
        }
    }
}

static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

/// Nowy numer właściciela blokad (transakcji); 0 znaczy „nikt”.
pub(crate) fn new_owner() -> u64 {
    NEXT_OWNER.fetch_add(1, Ordering::Relaxed)
}

/// Wiersz: identyfikator tabeli i klucz wiersza. Numer tabeli (`Table::id`) jest unikalny w całej bazie,
/// więc `s1.t` i `s2.t` nie kolidują, a zmiana nazwy lub schematu nie psuje blokad. Drugi numer to 0 dla wiersza, a dla wartości
/// w indeksie korzeń jego drzewa.
type RowId = (u32, u64, Box<[u8]>);

/// Wpis, który mówi tylko, że transakcja coś zmieniła (nikomu nie przeszkadza, ale bramka na nią czeka).
const PRESENT: (u32, u64) = (0, 0);

struct Held {
    since: Instant,
    rows: Vec<(RowId, Mode)>,
    /// Ma niezatwierdzone zmiany w brudnopisie, a nie tylko wiersze z `FOR UPDATE`.
    changed: bool,
}

#[derive(Debug, Clone, Copy)]
enum Waiting {
    Owner(u64),
    Writer,
}

#[derive(Default)]
struct State {
    rows: HashMap<RowId, Vec<(u64, Mode)>>,
    owners: HashMap<u64, Held>,
    /// Kto na co czeka – do wykrywania zakleszczeń.
    waits: HashMap<u64, Waiting>,
    /// Kto czeka przy bramce na bazę dla siebie.
    gate: Vec<u64>,
    /// Następny ukryty numer wiersza w tabelach, w których numery zajęły niezatwierdzone transakcje.
    row_ids: HashMap<u32, u64>,
}

impl State {
    /// Najstarszy inny właściciel z niezatwierdzonymi zmianami (nie pierwszy z `HashMap`: testy mają być powtarzalne).
    fn other_changed(&self, owner: u64) -> Option<u64> {
        self.owners.iter().filter(|(o, h)| **o != owner && h.changed).map(|(o, _)| *o).min()
    }

    fn blocker(&self, owner: u64, row: &RowId, mode: Mode) -> Option<u64> {
        self.rows.get(row)?.iter().find(|(o, m)| *o != owner && mode.conflicts(*m)).map(|(o, _)| *o)
    }

    /// Czy idąc po krawędziach „czeka na” od `from` dojdziemy do `target`? Każdy czeka najwyżej na jedno, więc to ścieżka.
    fn reaches(&self, mut from: u64, target: u64, writer: u64) -> bool {
        let mut seen = HashSet::new();
        loop {
            if from == target {
                return true;
            }
            if from == 0 || !seen.insert(from) {
                return false;
            }
            from = match self.waits.get(&from) {
                Some(Waiting::Owner(o)) => *o,
                Some(Waiting::Writer) => writer,
                None => return false,
            };
        }
    }
}

/// Blokady wierszy jednej bazy.
pub(crate) struct Locks {
    state: Mutex<State>,
    changed: Condvar,
    /// Liczba właścicieli, którzy mają blokady; 0 = nikt niczego nie sprawdza.
    active: AtomicUsize,
    /// Transakcje oddają pisarza między instrukcjami.
    pub(crate) concurrent: bool,
    /// Właściciel trzymający pisarza (ustawia `Db`, zeruje pager przy oddaniu pisarza).
    writer: Arc<AtomicU64>,
    busy_timeout: Duration,
}

impl std::fmt::Debug for Locks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Locks")
    }
}

fn deadlock() -> Error {
    sql_err("40P01", "deadlock detected")
}

fn row_locked(table: &str) -> Error {
    sql_err("55P03", format!("could not obtain lock on row in relation \"{table}\""))
}

impl Locks {
    pub(crate) fn new(writer: Arc<AtomicU64>, busy_timeout: Duration, concurrent: bool) -> Locks {
        Locks { state: Mutex::default(), changed: Condvar::new(), active: AtomicUsize::new(0), concurrent, writer, busy_timeout }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Czy ktoś ma blokady? Tylko wtedy zapisy je sprawdzają.
    pub(crate) fn any(&self) -> bool {
        self.active.load(Ordering::Acquire) > 0
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        crate::sync::now().checked_add(self.busy_timeout)
    }

    /// Liczba blokad właściciela (znacznik dla savepointu i dla blokad jednej instrukcji).
    pub(crate) fn count(&self, owner: u64) -> usize {
        if !self.any() {
            return 0;
        }
        self.state().owners.get(&owner).map_or(0, |h| h.rows.len())
    }

    /// Zwalnia blokady właściciela założone po `mark` (`ROLLBACK TO SAVEPOINT`; 0 = wszystkie, koniec transakcji).
    pub(crate) fn release_after(&self, owner: u64, mark: usize) {
        if !self.any() {
            return;
        }
        let mut st = self.state();
        let Some(h) = st.owners.get_mut(&owner) else { return };
        if h.rows.len() <= mark {
            return;
        }
        let gone = h.rows.split_off(mark);
        if h.rows.is_empty() {
            st.owners.remove(&owner);
            self.active.fetch_sub(1, Ordering::AcqRel);
            if st.owners.is_empty() {
                st.row_ids.clear();
            }
        }
        for (row, mode) in gone {
            if let Some(list) = st.rows.get_mut(&row) {
                if let Some(i) = list.iter().position(|e| *e == (owner, mode)) {
                    list.swap_remove(i);
                }
                if list.is_empty() {
                    st.rows.remove(&row);
                }
            }
        }
        drop(st);
        self.changed.notify_all();
    }

    /// Dopisuje blokadę (wołający trzyma pisarza i sprawdził konflikty). `false` = za dużo wierszy.
    fn add(&self, st: &mut State, owner: u64, row: RowId, mode: Mode) -> bool {
        if st.rows.get(&row).is_some_and(|l| l.iter().any(|(o, m)| *o == owner && *m >= mode)) {
            return true; // silniejsza albo ta sama blokada już jest
        }
        let held = match st.owners.get_mut(&owner) {
            Some(h) => h,
            None => {
                self.active.fetch_add(1, Ordering::AcqRel);
                st.owners.entry(owner).or_insert(Held { since: crate::sync::now(), rows: Vec::new(), changed: false })
            }
        };
        if held.rows.len() >= MAX_ROWS {
            return false;
        }
        held.rows.push((row.clone(), mode));
        st.rows.entry(row).or_default().push((owner, mode));
        true
    }

    /// Czy niezatwierdzone zmiany ma ktoś inny niż `owner`? Same wiersze z `FOR UPDATE` się nie liczą: nikomu nie psują zmiany schematu,
    /// a aplikacje (Keycloak) trzymają taką blokadę na jednym połączeniu, gdy drugie zmienia schemat.
    pub(crate) fn others_changed(&self, owner: u64) -> bool {
        self.any() && self.state().other_changed(owner).is_some()
    }

    /// Transakcja ma zmiany w brudnopisie. Może nie mieć żadnego zajętego wiersza (np. pobrała tylko numer z sekwencji).
    pub(crate) fn declare(&self, owner: u64) {
        let mut st = self.state();
        if !st.owners.contains_key(&owner) {
            self.add(&mut st, owner, (PRESENT.0, PRESENT.1, Box::default()), Mode::KeyShare);
        }
        if let Some(h) = st.owners.get_mut(&owner) {
            h.changed = true;
        }
    }

    /// Czeka, aż nikt inny nie będzie miał niezatwierdzonych zmian (wołający nie trzyma pisarza). Do końca wyniku nikt nowy nie zacznie.
    pub(crate) fn wait_alone(&self, owner: u64, timeout: Duration) -> Result<Gate<'_>> {
        let deadline = crate::sync::now().checked_add(timeout);
        self.state().gate.push(owner);
        let gate = Gate { locks: self, owner };
        self.wait_for(owner, deadline, |st| st.other_changed(owner))?;
        Ok(gate)
    }

    /// Transakcja bez blokad, zanim zajmie pierwszy wiersz: przepuszcza tych, którzy czekają na bazę dla siebie.
    pub(crate) fn pass_gate(&self, owner: u64) -> Result<()> {
        let blocked = |st: &State| match st.owners.contains_key(&owner) {
            true => None,
            false => st.gate.iter().copied().find(|g| *g != owner),
        };
        if blocked(&self.state()).is_none() {
            return Ok(());
        }
        self.wait_for(owner, self.deadline(), blocked)
    }

    /// Czeka, dopóki `blocker` kogoś wskazuje.
    fn wait_for(&self, owner: u64, deadline: Option<Instant>, blocker: impl Fn(&State) -> Option<u64>) -> Result<()> {
        let mut st = self.state();
        let result = loop {
            let Some(b) = blocker(&st) else { break Ok(()) };
            if st.reaches(b, owner, self.writer.load(Ordering::Acquire)) {
                break Err(deadlock());
            }
            st.waits.insert(owner, Waiting::Owner(b));
            match self.pause(st, deadline) {
                Ok(s) => st = s,
                Err(e) => {
                    st = self.state();
                    break Err(e);
                }
            }
        };
        st.waits.remove(&owner);
        result
    }

    /// Czeka, aż blokada `row` przestanie przeszkadzać (`owner` może trzymać pisarza). Zakleszczenie → 40P01, koniec czasu → [`Error::Busy`].
    fn wait_row(&self, owner: u64, row: &RowId, mode: Mode, deadline: Option<Instant>) -> Result<()> {
        self.wait_for(owner, deadline, |st| st.blocker(owner, row, mode))
    }

    /// Czeka, aż `blocker` zwolni którąś blokadę (wołający oddał już pisarza i ponowi instrukcję).
    pub(crate) fn wait_owner(&self, owner: u64, blocker: u64) -> Result<()> {
        let Some(start) = self.state().owners.get(&blocker).map(|h| h.rows.len()) else { return Ok(()) };
        self.wait_for(owner, self.deadline(), |st| st.owners.get(&blocker).filter(|h| h.rows.len() >= start).map(|_| blocker))
    }

    /// Jedno czekanie na zmianę, z anulowaniem instrukcji i terminem.
    fn pause<'a>(&'a self, st: MutexGuard<'a, State>, deadline: Option<Instant>) -> Result<MutexGuard<'a, State>> {
        let mut wait = POLL;
        if let Some(d) = deadline {
            let left = d.saturating_duration_since(crate::sync::now());
            if left.is_zero() {
                return Err(Error::Busy);
            }
            wait = wait.min(left);
        }
        let st = self.changed.wait_timeout(st, wait).unwrap_or_else(|e| e.into_inner()).0;
        interrupt::check()?;
        Ok(st)
    }

    /// Przed czekaniem na pisarza: zakleszczenie, gdy pisarz czeka (pośrednio) na `owner`.
    pub(crate) fn enter_writer_wait(&self, owner: u64) -> Result<()> {
        let mut st = self.state();
        let writer = AtomicU64::load(&self.writer, Ordering::Acquire);
        if writer != 0 && writer != owner && st.reaches(writer, owner, writer) {
            return Err(deadlock());
        }
        st.waits.insert(owner, Waiting::Writer);
        Ok(())
    }

    pub(crate) fn leave_writer_wait(&self, owner: u64) {
        let mut st = self.state();
        if matches!(st.waits.get(&owner), Some(Waiting::Writer)) {
            st.waits.remove(&owner);
        }
    }

    /// Osłona: transakcja bez własnych blokad czeka przed zapisem na koniec transakcji z blokadami młodszymi niż [`GRACE`].
    pub(crate) fn grace(&self, owner: u64) -> Result<()> {
        if self.concurrent || !self.any() {
            return Ok(());
        }
        let mut st = self.state();
        if st.owners.contains_key(&owner) {
            return Ok(());
        }
        let now = crate::sync::now();
        let young: Vec<u64> = st.owners.iter().filter(|(_, h)| now < h.since + GRACE).map(|(o, _)| *o).collect();
        loop {
            let now = crate::sync::now();
            let until = young.iter().filter_map(|o| st.owners.get(o)).map(|h| h.since + GRACE).filter(|t| now < *t).max();
            let Some(until) = until else { return Ok(()) };
            st = self.pause(st, Some(until)).or_else(|e| match e {
                Error::Busy => Ok(self.state()), // osłona minęła
                e => Err(e),
            })?;
        }
    }
}

/// Miejsce przy bramce ([`Locks::wait_alone`]).
pub(crate) struct Gate<'l> {
    locks: &'l Locks,
    owner: u64,
}

impl Drop for Gate<'_> {
    fn drop(&mut self) {
        let mut st = self.locks.state();
        if let Some(i) = st.gate.iter().position(|o| *o == self.owner) {
            st.gate.swap_remove(i);
        }
        drop(st);
        self.locks.changed.notify_all();
    }
}

// ---------------------------------------------------------------- instrukcja

/// Co instrukcja robi z blokadami.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keep {
    /// Tylko sprawdza cudze (pisarz zostaje przy transakcji do jej końca).
    Nothing,
    /// Zapisuje wiersze z `FOR UPDATE`.
    Selected,
    /// Zapisuje też wszystko, co zmienia (brudnopis).
    Changes,
}

/// Blokady widziane przez bieżącą instrukcję.
struct Ctx {
    locks: Arc<Locks>,
    owner: u64,
    keep: Keep,
    /// Po trafieniu na cudzą blokadę: błąd i ponowienie zamiast czekania (transakcja nic jeszcze nie zmieniła).
    retry: bool,
    deadline: Option<Instant>,
}

thread_local! {
    static CTX: RefCell<Option<Ctx>> = const { RefCell::new(None) };
    static FLAGS: Flags = const { Flags { active: Cell::new(false), retry: Cell::new(0), whole: Cell::new(false), advisory: Cell::new(None) } };
}

/// Stan blokad instrukcji w jednej zmiennej wątku: każda instrukcja czyta je wszystkie, a samo sięgnięcie po zmienną wątku kosztuje ok. 1 ns.
struct Flags {
    /// Szybka droga: czy jest `CTX`.
    active: Cell<bool>,
    /// Właściciel blokady, na której instrukcja się zatrzymała (do ponowienia).
    retry: Cell<u64>,
    /// Instrukcja potrzebuje blokady całej bazy (sposób sprzed 0.7.0).
    whole: Cell<bool>,
    /// Blokada doradcza, na której stanęła instrukcja brudnopisu ([`wait_advisory`]).
    advisory: Cell<Option<(Key, bool)>>,
}

/// Ustawia blokady dla instrukcji wykonywanej w tym wątku; znikają z [`Guard`].
pub(crate) struct Guard(());

impl Drop for Guard {
    fn drop(&mut self) {
        if FLAGS.with(|f| f.active.replace(false)) {
            CTX.with_borrow_mut(|c| *c = None);
        }
    }
}

pub(crate) fn enter(locks: &Arc<Locks>, owner: u64, keep: Keep, retry: bool) -> Guard {
    let active = keep != Keep::Nothing || locks.any();
    FLAGS.with(|f| {
        f.retry.set(0);
        f.whole.set(false);
        f.advisory.set(None);
        f.active.set(active);
    });
    if active {
        let ctx = Ctx { locks: locks.clone(), owner, keep, retry, deadline: locks.deadline() };
        CTX.with_borrow_mut(|c| *c = Some(ctx));
    }
    Guard(())
}

/// Czy bieżąca instrukcja ma blokady do sprawdzenia albo zapisania?
pub(crate) fn active() -> bool {
    FLAGS.with(|f| f.active.get())
}

/// Właściciel blokady, przez którą instrukcja się nie udała (trzeba oddać pisarza, poczekać i ją ponowić).
pub(crate) fn take_retry() -> Option<u64> {
    Some(FLAGS.with(|f| f.retry.replace(0))).filter(|&o| o != 0)
}

/// Czy instrukcja czeka na ponowienie ([`take_retry`])? Jej błędu nie wolno obsłużyć w bloku `EXCEPTION`.
pub(crate) fn retry_pending() -> bool {
    FLAGS.with(|f| f.retry.get() != 0 || f.advisory.get().is_some())
}

/// Blokada doradcza jest zajęta. `true` = instrukcja ma się przerwać i zacząć od nowa, gdy blokada będzie wolna: w brudnopisie nie wolno czekać
/// z pisarzem w ręku, bo ten, kto ją ma, bez pisarza nie skończy.
pub(crate) fn wait_advisory(key: Key, shared: bool) -> bool {
    let give_way = FLAGS.with(|f| f.active.get()) && CTX.with_borrow(|c| c.as_ref().is_some_and(|c| c.keep == Keep::Changes));
    if give_way {
        FLAGS.with(|f| f.advisory.set(Some((key, shared))));
    }
    give_way
}

pub(crate) fn take_advisory() -> Option<(Key, bool)> {
    FLAGS.with(|f| f.advisory.take())
}

/// Czy instrukcja potrzebuje blokady całej bazy?
pub(crate) fn take_whole() -> bool {
    FLAGS.with(|f| f.whole.replace(false))
}

/// Instrukcja, która musi mieć bazę dla siebie: `FOR UPDATE`, którego wierszy nie da się zablokować pojedynczo, albo `LOCK TABLE`. Bez zapisywania blokad nic się nie dzieje.
pub(crate) fn whole() -> Result<()> {
    let register = CTX.with_borrow(|c| c.as_ref().is_some_and(|c| c.keep != Keep::Nothing));
    if !register {
        return Ok(());
    }
    FLAGS.with(|f| f.whole.set(true));
    Err(sql_err("XX000", "this lock needs the whole database"))
}

/// Wiersz zwracany przez `FOR UPDATE`: `true` = wolno go zwrócić, `false` = pominąć (`SKIP LOCKED`).
pub(crate) fn lock_row(table_id: u32, table: &str, key: Vec<u8>, mode: Mode, wait: LockWait) -> Result<bool> {
    if !FLAGS.with(|f| f.active.get()) {
        return Ok(true);
    }
    CTX.with_borrow(|c| {
        let Some(c) = c else { return Ok(true) };
        let row: RowId = (table_id, 0, key.into());
        loop {
            let mut st = c.locks.state();
            let Some(b) = st.blocker(c.owner, &row, mode) else {
                if c.keep != Keep::Nothing && !c.locks.add(&mut st, c.owner, row, mode) {
                    FLAGS.with(|f| f.whole.set(true));
                    return Err(sql_err("XX000", "too many rows for row locks"));
                }
                return Ok(true);
            };
            drop(st);
            match wait {
                LockWait::SkipLocked => return Ok(false),
                LockWait::NoWait => return Err(row_locked(table)),
                LockWait::Block => conflict(c, b, &row, mode, table)?,
            }
        }
    })
}

/// Zapis wiersza (zmiana, usunięcie, sprawdzenie klucza obcego): czeka na cudze blokady.
pub(crate) fn write(table_id: u32, table: &str, key: &[u8], mode: Mode) -> Result<()> {
    if !FLAGS.with(|f| f.active.get()) {
        return Ok(());
    }
    lock((table_id, 0, key.into()), table, mode, true)
}

/// Klucz wiersza (`root` = 0) albo wartość w indeksie, którego powtórzeń ktoś pilnuje (`root` = korzeń jego drzewa). Kto ją dodał albo usunął,
/// ma ją zajętą do końca transakcji: dopóki nie wiadomo, czy się zatwierdzi, nikt inny nie wie, czy taka wartość jest w tabeli.
/// Przed sprawdzeniem, czy wartość już jest: czeka na tych, którzy ją zajęli, ale sam jej nie zajmuje (powtórzenie nie blokuje istniejącego wiersza).
pub(crate) fn check_value(table_id: u32, table: &str, root: u64, key: &[u8]) -> Result<()> {
    if !drafting() {
        return Ok(());
    }
    lock((table_id, root, key.into()), table, Mode::Update, false)
}

/// Po dodaniu wartości albo przed jej usunięciem.
pub(crate) fn hold_value(table_id: u32, table: &str, root: u64, key: &[u8]) -> Result<()> {
    if !drafting() {
        return Ok(());
    }
    lock((table_id, root, key.into()), table, Mode::Update, true)
}

fn lock(row: RowId, table: &str, mode: Mode, hold: bool) -> Result<()> {
    CTX.with_borrow(|c| {
        let Some(c) = c else { return Ok(()) };
        loop {
            let mut st = c.locks.state();
            let Some(b) = st.blocker(c.owner, &row, mode) else {
                if hold && c.keep == Keep::Changes && !c.locks.add(&mut st, c.owner, row, mode) {
                    FLAGS.with(|f| f.whole.set(true)); // instrukcja dokończy pracę bez blokad, a potem zacznie się od nowa z całą bazą dla siebie
                }
                return Ok(());
            };
            drop(st);
            conflict(c, b, &row, mode, table)?;
        }
    })
}

/// Czy instrukcja działa obok brudnopisów innych transakcji (albo sama jest w brudnopisie)?
pub(crate) fn drafting() -> bool {
    FLAGS.with(|f| f.active.get()) && CTX.with_borrow(|c| c.as_ref().is_some_and(|c| c.locks.concurrent))
}

/// Ukryty numer nowego wiersza: `next` albo większy, gdy ten zajęła już inna, niezatwierdzona transakcja.
pub(crate) fn row_id(table_id: u32, next: u64) -> u64 {
    if !drafting() {
        return next;
    }
    CTX.with_borrow(|c| {
        let Some(c) = c else { return next };
        let mut st = c.locks.state();
        let free = st.row_ids.entry(table_id).or_default();
        let id = next.max(*free);
        *free = id.saturating_add(1);
        id
    })
}

/// Czy ktoś inny ma zajęte wiersze tej tabeli (`LOCK TABLE ... NOWAIT`)?
pub(crate) fn is_held(table_id: u32) -> bool {
    CTX.with_borrow(|c| c.as_ref().is_some_and(|c| c.locks.state().rows.iter().any(|((t, ..), l)| *t == table_id && l.iter().any(|(o, _)| *o != c.owner))))
}

/// Zmiana całej tabeli (TRUNCATE, ALTER, DROP): czeka, aż nikt inny nie ma w niej blokad.
pub(crate) fn table(table_id: u32, name: &str) -> Result<()> {
    if !FLAGS.with(|f| f.active.get()) {
        return Ok(());
    }
    CTX.with_borrow(|c| {
        let Some(c) = c else { return Ok(()) };
        loop {
            let st = c.locks.state();
            // najstarszy właściciel, a nie pierwszy z `HashMap`: kolejność tam jest losowa, a testy mają być powtarzalne
            let found = st.rows.iter().filter(|((t, ..), _)| *t == table_id).flat_map(|(_, l)| l).map(|(o, _)| *o).filter(|o| *o != c.owner).min();
            let Some(b) = found else { return Ok(()) };
            let row = st.owners[&b].rows.iter().find(|((t, ..), _)| *t == table_id).map(|(r, _)| r.clone());
            drop(st);
            match row {
                Some(row) => conflict(c, b, &row, Mode::Update, name)?,
                None => return Ok(()),
            }
        }
    })
}

/// Cudza blokada na drodze: ponowienie (błąd z numerem właściciela) albo czekanie z pisarzem w ręku.
fn conflict(c: &Ctx, blocker: u64, row: &RowId, mode: Mode, table: &str) -> Result<()> {
    if c.retry {
        FLAGS.with(|f| f.retry.set(blocker));
        return Err(row_locked(table));
    }
    c.locks.wait_row(c.owner, row, mode, c.deadline)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_conflict_like_postgres() {
        use Mode::*;
        let all = [KeyShare, Share, NoKeyUpdate, Update];
        // wiersze tabeli „Conflicting Row-Level Locks” z dokumentacji PostgreSQL
        let expected = [
            [false, false, false, true],
            [false, false, true, true],
            [false, true, true, true],
            [true, true, true, true],
        ];
        for (a, row) in all.iter().zip(expected) {
            for (b, want) in all.iter().zip(row) {
                assert_eq!(a.conflicts(*b), want, "{a:?} {b:?}");
            }
        }
    }

    fn locks() -> Arc<Locks> {
        Arc::new(Locks::new(Arc::default(), Duration::from_secs(5), false))
    }

    #[test]
    fn locks_are_released_by_mark_and_owner() {
        let l = locks();
        let (a, b) = (new_owner(), new_owner());
        {
            let _g = enter(&l, a, Keep::Selected, false);
            assert!(lock_row(1, "t", vec![1], Mode::Update, LockWait::Block).unwrap());
            assert!(lock_row(1, "t", vec![1], Mode::Share, LockWait::Block).unwrap()); // słabsza już jest
            assert!(lock_row(1, "t", vec![2], Mode::Share, LockWait::Block).unwrap());
        }
        assert_eq!(l.count(a), 2);
        {
            let _g = enter(&l, b, Keep::Selected, false);
            assert!(!lock_row(1, "t", vec![1], Mode::KeyShare, LockWait::SkipLocked).unwrap());
            assert!(lock_row(1, "t", vec![2], Mode::KeyShare, LockWait::NoWait).unwrap());
            assert_eq!(lock_row(1, "t", vec![2], Mode::Update, LockWait::NoWait).unwrap_err().sqlstate(), "55P03");
        }
        {
            let _g = enter(&l, b, Keep::Nothing, true);
            assert_eq!(write(1, "t", &[1], Mode::NoKeyUpdate).unwrap_err().sqlstate(), "55P03");
            assert_eq!(take_retry(), Some(a));
            assert_eq!(table(1, "t").unwrap_err().sqlstate(), "55P03");
            assert_eq!(take_retry(), Some(a));
            write(2, "u", &[1], Mode::Update).unwrap();
        }
        l.release_after(a, 1);
        assert_eq!(l.count(a), 1);
        l.release_after(a, 0);
        l.release_after(b, 0);
        assert!(!l.any());
        assert!(l.state().rows.is_empty());
    }

    #[test]
    fn waiting_writer_and_lock_owner_deadlock() {
        let l = locks();
        let (a, w) = (new_owner(), new_owner());
        {
            let _g = enter(&l, a, Keep::Selected, false);
            lock_row(1, "t", vec![5], Mode::NoKeyUpdate, LockWait::Block).unwrap();
        }
        // `w` trzyma pisarza i czeka na wiersz `a`
        l.writer.store(w, Ordering::Release);
        let waiter = {
            let l = l.clone();
            std::thread::spawn(move || {
                let _g = enter(&l, w, Keep::Nothing, false);
                write(1, "t", &[5], Mode::NoKeyUpdate)
            })
        };
        while !matches!(l.state().waits.get(&w), Some(Waiting::Owner(_))) {
            std::thread::yield_now();
        }
        // `a` chce pisarza: zakleszczenie wykrywa ten, kto domyka krąg
        assert_eq!(l.enter_writer_wait(a).unwrap_err().sqlstate(), "40P01");
        l.release_after(a, 0);
        waiter.join().unwrap().unwrap();
    }

    #[test]
    fn grace_waits_only_for_young_locks() {
        let l = locks();
        let (a, b) = (new_owner(), new_owner());
        {
            let _g = enter(&l, a, Keep::Selected, false);
            lock_row(1, "t", vec![1], Mode::Update, LockWait::Block).unwrap();
        }
        let start = crate::sync::now();
        let releaser = {
            let l = l.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                l.release_after(a, 0);
            })
        };
        l.grace(b).unwrap();
        let waited = start.elapsed();
        assert!(waited >= Duration::from_millis(90) && waited < GRACE, "{waited:?}");
        releaser.join().unwrap();
        // blokada starsza niż osłona nikogo nie zatrzymuje
        {
            let _g = enter(&l, a, Keep::Selected, false);
            lock_row(1, "t", vec![1], Mode::Update, LockWait::Block).unwrap();
        }
        l.state().owners.get_mut(&a).unwrap().since -= GRACE;
        let start = crate::sync::now();
        l.grace(b).unwrap();
        assert!(start.elapsed() < Duration::from_millis(50));
        // własne blokady: bez czekania
        l.state().owners.get_mut(&a).unwrap().since += GRACE;
        l.grace(a).unwrap();
    }
}
