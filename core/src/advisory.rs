//! Blokady doradcze (0.11.0, 23b): `pg_advisory_lock` i odmiany. To liczba, na którą umawia się aplikacja (np. „tylko jedna instancja
//! wysyła maile”); baza niczego przy niej nie pilnuje sama. Blokada sesji trwa do `pg_advisory_unlock` albo końca sesji, blokada
//! transakcji (`_xact_`) do jej końca. Leżą tylko w pamięci procesu, więc po awarii ich nie ma, jak w PostgreSQL.
//!
//! Czekanie nie ma limitu (jak w PostgreSQL), ale da się je anulować. Zakleszczenie dwóch sesji czekających na swoje blokady kończy się
//! błędem 40P01. Transakcja, która już pisze, czeka z pisarzem w ręku: jeśli właściciel blokady też chce pisać, dostanie po
//! `busy_timeout` błąd zajętej bazy. Przy kilku piszących (`Options::concurrent_writes`) oddaje na ten czas pisarza ([`rowlock::wait_advisory`]).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::cache::lock;
use crate::error::{Result, sql_err};
use crate::{interrupt, rowlock};
use crate::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use crate::sync::{Arc, Condvar, Mutex, MutexGuard};

/// Co tyle czekający sprawdza, czy instrukcji nie anulowano.
const POLL: Duration = Duration::from_millis(20);

/// `(bigint)` i `(integer, integer)` to w PostgreSQL dwie osobne przestrzenie numerów.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    One(i64),
    Two(i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Held {
    session: u64,
    shared: bool,
    /// Do końca transakcji.
    xact: bool,
    /// Ile razy sesja ją wzięła; tyle samo razy trzeba ją zwolnić.
    count: u32,
}

#[derive(Debug, Default)]
struct State {
    held: HashMap<Key, Vec<Held>>,
    waits: HashMap<u64, (Key, bool)>,
}

impl State {
    fn blockers(&self, session: u64, key: Key, shared: bool) -> impl Iterator<Item = u64> {
        self.held.get(&key).into_iter().flatten().filter(move |h| h.session != session && !(h.shared && shared)).map(|h| h.session)
    }

    /// Czy któryś z blokujących czeka (także pośrednio) na tę sesję?
    fn is_deadlock(&self, session: u64, key: Key, shared: bool) -> bool {
        let mut todo: Vec<u64> = self.blockers(session, key, shared).collect();
        let mut seen = HashSet::new();
        while let Some(s) = todo.pop() {
            if s == session {
                return true;
            }
            if seen.insert(s)
                && let Some(&(key, shared)) = self.waits.get(&s)
            {
                todo.extend(self.blockers(s, key, shared));
            }
        }
        false
    }

    /// Zdejmuje blokady pasujące do `gone`.
    fn drop_where(&mut self, mut gone: impl FnMut(&Held) -> bool) {
        self.held.retain(|_, list| {
            list.retain(|h| !gone(h));
            !list.is_empty()
        });
    }
}

/// Blokady doradcze jednej bazy.
#[derive(Debug, Default)]
pub(crate) struct Advisory {
    state: Mutex<State>,
    changed: Condvar,
}

impl Advisory {
    /// `false` = zajęta, a `wait` nie pozwala czekać.
    fn acquire(&self, session: u64, key: Key, shared: bool, xact: bool, wait: bool) -> Result<bool> {
        let mut st = lock(&self.state);
        if st.blockers(session, key, shared).next().is_some() {
            if !wait {
                return Ok(false);
            }
            if rowlock::wait_advisory(key, shared) {
                return Err(sql_err("55P03", "could not obtain advisory lock"));
            }
            st = self.wait_free(st, session, key, shared)?;
        }
        let list = st.held.entry(key).or_default();
        match list.iter_mut().find(|h| h.session == session && h.shared == shared && h.xact == xact) {
            Some(h) => h.count += 1,
            None => list.push(Held { session, shared, xact, count: 1 }),
        }
        Ok(true)
    }

    /// Czeka, aż nikt inny nie będzie miał tej blokady.
    fn wait_free<'a>(&'a self, mut st: MutexGuard<'a, State>, session: u64, key: Key, shared: bool) -> Result<MutexGuard<'a, State>> {
        let mut result = Ok(());
        while st.blockers(session, key, shared).next().is_some() {
            if st.is_deadlock(session, key, shared) {
                result = Err(sql_err("40P01", "deadlock detected"));
                break;
            }
            st.waits.insert(session, (key, shared));
            st = self.changed.wait_timeout(st, POLL).unwrap_or_else(|e| e.into_inner()).0;
            if let Err(e) = interrupt::check_interrupt() {
                result = Err(e);
                break;
            }
        }
        st.waits.remove(&session);
        result.map(|()| st)
    }

    /// Zwalnia blokadę sesji; `false` = sesja jej nie ma.
    fn release(&self, session: u64, key: Key, shared: bool) -> bool {
        let mut st = lock(&self.state);
        let Some(list) = st.held.get_mut(&key) else { return false };
        let Some(i) = list.iter().position(|h| h.session == session && h.shared == shared && !h.xact) else { return false };
        list[i].count -= 1;
        if list[i].count == 0 {
            list.swap_remove(i);
            if list.is_empty() {
                st.held.remove(&key);
            }
            drop(st);
            self.changed.notify_all();
        }
        true
    }

    fn drop_where(&self, gone: impl FnMut(&Held) -> bool) {
        lock(&self.state).drop_where(gone);
        self.changed.notify_all();
    }
}

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

/// Blokady jednej sesji. Końcem sesji jest koniec tej wartości.
#[derive(Debug)]
pub(crate) struct Holder {
    session: u64,
    /// Ustawiane przy pierwszej blokadzie, więc zwykła sesja nic nie sprząta.
    locks: Mutex<Option<Arc<Advisory>>>,
    /// Trwa blok transakcji: blokady `_xact_` zwalnia jego koniec, a nie koniec instrukcji.
    in_block: AtomicBool,
    xact: AtomicBool,
}

impl Default for Holder {
    fn default() -> Holder {
        Holder { session: NEXT_SESSION.fetch_add(1, Ordering::Relaxed), locks: Mutex::default(), in_block: AtomicBool::new(false), xact: AtomicBool::new(false) }
    }
}

impl Holder {
    pub(crate) fn acquire(&self, db: &Arc<Advisory>, key: Key, shared: bool, xact: bool, wait: bool) -> Result<bool> {
        let ok = db.acquire(self.session, key, shared, xact, wait)?;
        if ok {
            lock(&self.locks).get_or_insert_with(|| db.clone());
            if xact {
                self.xact.store(true, Ordering::Relaxed);
            }
        }
        Ok(ok)
    }

    /// Czeka, aż blokada będzie wolna, ale jej nie bierze.
    pub(crate) fn wait(&self, db: &Advisory, key: Key, shared: bool) -> Result<()> {
        db.wait_free(lock(&db.state), self.session, key, shared).map(drop)
    }

    pub(crate) fn release(&self, db: &Advisory, key: Key, shared: bool) -> bool {
        db.release(self.session, key, shared)
    }

    /// `pg_advisory_unlock_all`.
    pub(crate) fn release_all(&self, db: &Advisory) {
        db.drop_where(|h| h.session == self.session && !h.xact);
    }

    pub(crate) fn begin_block(&self) {
        self.in_block.store(true, Ordering::Relaxed);
    }

    pub(crate) fn end_block(&self) {
        self.in_block.store(false, Ordering::Relaxed);
        self.end_statement();
    }

    /// Koniec instrukcji; poza blokiem transakcji jest też końcem transakcji.
    #[inline]
    pub(crate) fn end_statement(&self) {
        if self.xact.load(Ordering::Relaxed) && !self.in_block.load(Ordering::Relaxed) {
            self.end_transaction();
        }
    }

    #[cold]
    fn end_transaction(&self) {
        self.xact.store(false, Ordering::Relaxed);
        if let Some(l) = &*lock(&self.locks) {
            l.drop_where(|h| h.session == self.session && h.xact);
        }
    }

    /// Blokady transakcji w chwili savepointu.
    pub(crate) fn mark(&self) -> Mark {
        if self.xact.load(Ordering::Relaxed) { self.mark_all() } else { Mark::default() }
    }

    /// Wszystkie blokady sesji, także te, które przeżywają transakcję – dla instrukcji, która może zacząć się od nowa.
    pub(crate) fn mark_all(&self) -> Mark {
        let mut out = Vec::new();
        if let Some(l) = &*lock(&self.locks)
        {
            for (key, list) in &lock(&l.state).held {
                out.extend(list.iter().filter(|h| h.session == self.session).map(|h| (*key, h.shared, h.xact, h.count)));
            }
        }
        Mark(out)
    }

    /// `ROLLBACK TO SAVEPOINT` zwalnia blokady transakcji założone po nim; blokady sesji zostają.
    pub(crate) fn restore(&self, mark: &Mark) {
        if self.xact.load(Ordering::Relaxed) {
            self.restore_where(mark, |h| h.xact);
        }
    }

    /// Stan sprzed instrukcji ([`mark_all`](Self::mark_all)).
    pub(crate) fn restore_all(&self, mark: &Mark) {
        self.restore_where(mark, |_| true);
    }

    fn restore_where(&self, mark: &Mark, which: impl Fn(&Held) -> bool) {
        let Some(l) = &*lock(&self.locks) else { return };
        let mut st = lock(&l.state);
        st.held.retain(|key, list| {
            list.retain_mut(|h| {
                if h.session != self.session || !which(h) {
                    return true;
                }
                h.count = mark.0.iter().find(|(k, shared, xact, _)| k == key && *shared == h.shared && *xact == h.xact).map_or(0, |m| m.3);
                h.count > 0
            });
            !list.is_empty()
        });
        drop(st);
        l.changed.notify_all();
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        if let Some(l) = lock(&self.locks).take() {
            l.drop_where(|h| h.session == self.session);
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Mark(Vec<(Key, bool, bool, u32)>);
