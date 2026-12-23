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

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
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
/// więc `s1.t` i `s2.t` nie kolidują, a zmiana nazwy lub schematu nie psuje blokad.
type RowId = (u32, Box<[u8]>);

struct Held {
    since: Instant,
    rows: Vec<(RowId, Mode)>,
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
}

impl State {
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
    pub(crate) fn new(writer: Arc<AtomicU64>, busy_timeout: Duration) -> Locks {
        Locks { state: Mutex::default(), changed: Condvar::new(), active: AtomicUsize::new(0), writer, busy_timeout }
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
                st.owners.entry(owner).or_insert(Held { since: crate::sync::now(), rows: Vec::new() })
            }
        };
        if held.rows.len() >= MAX_ROWS {
            return false;
        }
        held.rows.push((row.clone(), mode));
        st.rows.entry(row).or_default().push((owner, mode));
        true
    }

    /// Czeka, aż blokada `row` przestanie przeszkadzać (`owner` może trzymać pisarza). Zakleszczenie → 40P01, koniec czasu → [`Error::Busy`].
    fn wait_row(&self, owner: u64, row: &RowId, mode: Mode, deadline: Option<Instant>) -> Result<()> {
        let mut st = self.state();
        let result = loop {
            let Some(b) = st.blocker(owner, row, mode) else { break Ok(()) };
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

    /// Czeka, aż `blocker` zwolni którąś blokadę (wołający oddał już pisarza i ponowi instrukcję).
    pub(crate) fn wait_owner(&self, owner: u64, blocker: u64) -> Result<()> {
        let deadline = self.deadline();
        let mut st = self.state();
        let Some(start) = st.owners.get(&blocker).map(|h| h.rows.len()) else { return Ok(()) };
        let result = loop {
            if st.owners.get(&blocker).is_none_or(|h| h.rows.len() < start) {
                break Ok(());
            }
            if st.reaches(blocker, owner, self.writer.load(Ordering::Acquire)) {
                break Err(deadlock());
            }
            st.waits.insert(owner, Waiting::Owner(blocker));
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
        let writer = self.writer.load(Ordering::Acquire);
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
        if !self.any() {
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

// ---------------------------------------------------------------- instrukcja

/// Blokady widziane przez bieżącą instrukcję.
struct Ctx {
    locks: Arc<Locks>,
    owner: u64,
    /// Zapisuje blokady (`FOR UPDATE` bez trzymania pisarza do końca transakcji).
    register: bool,
    /// Po trafieniu na cudzą blokadę: błąd i ponowienie zamiast czekania (transakcja nic jeszcze nie zmieniła).
    retry: bool,
    deadline: Option<Instant>,
}

thread_local! {
    static CTX: RefCell<Option<Ctx>> = const { RefCell::new(None) };
    /// Szybka droga: czy jest `CTX`.
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Właściciel blokady, na której instrukcja się zatrzymała (do ponowienia).
    static RETRY: Cell<u64> = const { Cell::new(0) };
    /// Instrukcja potrzebuje blokady całej bazy (sposób sprzed 0.7.0).
    static WHOLE: Cell<bool> = const { Cell::new(false) };
}

/// Ustawia blokady dla instrukcji wykonywanej w tym wątku; znikają z [`Guard`].
pub(crate) struct Guard(());

impl Drop for Guard {
    fn drop(&mut self) {
        CTX.with_borrow_mut(|c| *c = None);
        ACTIVE.set(false);
    }
}

pub(crate) fn enter(locks: &Arc<Locks>, owner: u64, register: bool, retry: bool) -> Guard {
    RETRY.set(0);
    WHOLE.set(false);
    if register || locks.any() {
        let ctx = Ctx { locks: locks.clone(), owner, register, retry, deadline: locks.deadline() };
        CTX.with_borrow_mut(|c| *c = Some(ctx));
        ACTIVE.set(true);
    }
    Guard(())
}

/// Czy bieżąca instrukcja ma blokady do sprawdzenia albo zapisania?
pub(crate) fn active() -> bool {
    ACTIVE.get()
}

/// Właściciel blokady, przez którą instrukcja się nie udała (trzeba oddać pisarza, poczekać i ją ponowić).
pub(crate) fn take_retry() -> Option<u64> {
    Some(RETRY.replace(0)).filter(|&o| o != 0)
}

/// Czy instrukcja czeka na ponowienie ([`take_retry`])? Jej błędu nie wolno obsłużyć w bloku `EXCEPTION`.
pub(crate) fn retry_pending() -> bool {
    RETRY.get() != 0
}

/// Czy instrukcja potrzebuje blokady całej bazy?
pub(crate) fn take_whole() -> bool {
    WHOLE.replace(false)
}

/// Instrukcja `FOR UPDATE`, której wierszy nie da się zablokować pojedynczo. Bez zapisywania blokad nic się nie dzieje.
pub(crate) fn whole() -> Result<()> {
    let register = CTX.with_borrow(|c| c.as_ref().is_some_and(|c| c.register));
    if !register {
        return Ok(());
    }
    WHOLE.set(true);
    Err(sql_err("XX000", "this FOR UPDATE needs the whole database"))
}

/// Wiersz zwracany przez `FOR UPDATE`: `true` = wolno go zwrócić, `false` = pominąć (`SKIP LOCKED`).
pub(crate) fn lock_row(table_id: u32, table: &str, key: Vec<u8>, mode: Mode, wait: LockWait) -> Result<bool> {
    if !ACTIVE.get() {
        return Ok(true);
    }
    CTX.with_borrow(|c| {
        let Some(c) = c else { return Ok(true) };
        let row: RowId = (table_id, key.into());
        loop {
            let mut st = c.locks.state();
            let Some(b) = st.blocker(c.owner, &row, mode) else {
                if c.register && !c.locks.add(&mut st, c.owner, row, mode) {
                    WHOLE.set(true);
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
    if !ACTIVE.get() {
        return Ok(());
    }
    CTX.with_borrow(|c| {
        let Some(c) = c else { return Ok(()) };
        let row: RowId = (table_id, key.into());
        loop {
            let Some(b) = c.locks.state().blocker(c.owner, &row, mode) else { return Ok(()) };
            conflict(c, b, &row, mode, table)?;
        }
    })
}

/// Zmiana całej tabeli (TRUNCATE, ALTER, DROP): czeka, aż nikt inny nie ma w niej blokad.
pub(crate) fn table(table_id: u32, name: &str) -> Result<()> {
    if !ACTIVE.get() {
        return Ok(());
    }
    CTX.with_borrow(|c| {
        let Some(c) = c else { return Ok(()) };
        loop {
            let st = c.locks.state();
            // najstarszy właściciel, a nie pierwszy z `HashMap`: kolejność tam jest losowa, a testy mają być powtarzalne
            let found = st.rows.iter().filter(|((t, _), _)| *t == table_id).flat_map(|(_, l)| l).map(|(o, _)| *o).filter(|o| *o != c.owner).min();
            let Some(b) = found else { return Ok(()) };
            let row = st.owners[&b].rows.iter().find(|((t, _), _)| *t == table_id).map(|(r, _)| r.clone());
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
        RETRY.set(blocker);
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
        Arc::new(Locks::new(Arc::default(), Duration::from_secs(5)))
    }

    #[test]
    fn locks_are_released_by_mark_and_owner() {
        let l = locks();
        let (a, b) = (new_owner(), new_owner());
        {
            let _g = enter(&l, a, true, false);
            assert!(lock_row(1, "t", vec![1], Mode::Update, LockWait::Block).unwrap());
            assert!(lock_row(1, "t", vec![1], Mode::Share, LockWait::Block).unwrap()); // słabsza już jest
            assert!(lock_row(1, "t", vec![2], Mode::Share, LockWait::Block).unwrap());
        }
        assert_eq!(l.count(a), 2);
        {
            let _g = enter(&l, b, true, false);
            assert!(!lock_row(1, "t", vec![1], Mode::KeyShare, LockWait::SkipLocked).unwrap());
            assert!(lock_row(1, "t", vec![2], Mode::KeyShare, LockWait::NoWait).unwrap());
            assert_eq!(lock_row(1, "t", vec![2], Mode::Update, LockWait::NoWait).unwrap_err().sqlstate(), "55P03");
        }
        {
            let _g = enter(&l, b, false, true);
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
            let _g = enter(&l, a, true, false);
            lock_row(1, "t", vec![5], Mode::NoKeyUpdate, LockWait::Block).unwrap();
        }
        // `w` trzyma pisarza i czeka na wiersz `a`
        l.writer.store(w, Ordering::Release);
        let waiter = {
            let l = l.clone();
            std::thread::spawn(move || {
                let _g = enter(&l, w, false, false);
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
            let _g = enter(&l, a, true, false);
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
            let _g = enter(&l, a, true, false);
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
