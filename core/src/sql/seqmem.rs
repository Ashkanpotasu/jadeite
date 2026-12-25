//! Pamięć sesji dla `currval` i `lastval` (0.10.0, 22g): ostatni numer, który `nextval` wydał **tej** sesji. Jak w PostgreSQL nie cofa
//! go rollback. Pamięć należy do sesji ([`Temp`]), a na czas instrukcji trafia do zmiennej wątku, bo `nextval` może wykonać się
//! głęboko w środku (wartość domyślna kolumny, funkcja, wyzwalacz).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use crate::sync::{Arc, Mutex, Weak};

use super::catalog::{Sequence, SequenceState};
use super::settings::Settings;
use super::temp::Temp;
use crate::cache::lock;
use crate::error::{Result, sql_err};

/// Numery znane sesji, według numeru sekwencji w katalogu. Ten numer może po rollbacku `CREATE` dostać inna sekwencja, więc wpis
/// pamięta też, czyj stan widział.
#[derive(Debug, Default)]
pub(crate) struct Seen {
    values: HashMap<u32, (Weak<Mutex<SequenceState>>, i64)>,
    /// Sekwencja ostatniego `nextval` (dla `lastval`).
    last: Option<u32>,
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<Temp>>> = const { RefCell::new(None) };
    /// Czy ten wątek wykonywał już instrukcję sesji? Bez niej `CURRENT` jest puste i nie trzeba go ruszać.
    static USED: Cell<bool> = const { Cell::new(false) };
    /// `statement_timestamp()` bieżącej instrukcji; 0 = nikt jeszcze nie pytał.
    static STATEMENT: Cell<i64> = const { Cell::new(0) };
}

/// Początek instrukcji sesji. Zegar jest czytany dopiero przy pierwszym pytaniu, czyli przy planowaniu, zanim cokolwiek się wykona.
pub(crate) fn statement_start() -> i64 {
    if STATEMENT.get() == 0 {
        STATEMENT.set(super::now());
    }
    STATEMENT.get()
}

/// Przywraca poprzednią pamięć po zakończeniu instrukcji.
pub(crate) struct Entered(Option<Arc<Temp>>);

impl Drop for Entered {
    fn drop(&mut self) {
        if USED.get() {
            CURRENT.set(self.0.take());
        }
    }
}

/// Instrukcja wykonywana do końca wyniku używa pamięci tej sesji.
#[must_use]
pub(crate) fn enter(settings: &Settings) -> Entered {
    STATEMENT.set(0);
    let session = settings.temp_handle();
    if session.is_some() {
        USED.set(true);
    } else if !USED.get() {
        return Entered(None);
    }
    Entered(CURRENT.replace(session))
}

/// Następna liczba z ciągu ustawionego przez `setseed` w tej sesji.
pub(crate) fn seeded() -> Option<u64> {
    if !USED.get() {
        return None;
    }
    CURRENT.with_borrow(|c| lock(&c.as_ref()?.random).as_mut().map(super::func::Seeded::next))
}

pub(crate) fn set_seed(seed: super::func::Seeded) -> Result<()> {
    CURRENT.with_borrow(|c| {
        let session = c.as_ref().ok_or_else(|| sql_err("0A000", "setseed() requires a session: execute it through Db::session()"))?;
        *lock(&session.random) = Some(seed);
        Ok(())
    })
}

/// Pamięć bieżącej instrukcji dla wyniku czytanego później ([`Rows`](super::Rows)).
pub(crate) fn current_session() -> Option<Arc<Temp>> {
    if USED.get() { CURRENT.with_borrow(Clone::clone) } else { None }
}

/// Sesja wyniku czytanego po kawałku. Gdy to wynik całej instrukcji (`whole`), koniec czytania jest jej końcem, a więc i końcem
/// blokad doradczych `_xact_` w autocommit. Wyniki czytane w środku instrukcji (np. w funkcji) niczego nie kończą.
pub(crate) struct Reading {
    pub(crate) session: Option<Arc<Temp>>,
    pub(crate) whole: bool,
    /// Czytanie skończyło się błędem.
    pub(crate) failed: bool,
}

impl Reading {
    /// Wynik niezależny od sesji.
    pub(crate) const NONE: Reading = Reading { session: None, whole: false, failed: false };

    pub(crate) fn current() -> Reading {
        Reading { session: current_session(), whole: false, failed: false }
    }

    pub(crate) fn end(&self) {
        if self.whole && let Some(t) = &self.session {
            t.end_statement(!self.failed);
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.end();
    }
}

/// Zamienia pamięć wątku z `slot`; bez liczników `Arc`, bo dzieje się to przy każdym wierszu wyniku.
pub(crate) struct Swapped<'a>(&'a mut Option<Arc<Temp>>);

impl<'a> Swapped<'a> {
    pub(crate) fn new(slot: &'a mut Option<Arc<Temp>>) -> Swapped<'a> {
        if slot.is_some() {
            USED.set(true);
        }
        if USED.get() {
            CURRENT.with_borrow_mut(|c| std::mem::swap(c, slot));
        }
        Swapped(slot)
    }
}

impl Drop for Swapped<'_> {
    fn drop(&mut self) {
        if USED.get() {
            CURRENT.with_borrow_mut(|c| std::mem::swap(c, self.0));
        }
    }
}

fn remember(s: &Sequence, value: i64, issued: bool) {
    CURRENT.with_borrow(|c| {
        let Some(t) = c else { return };
        let mut seen = lock(&t.sequences);
        match seen.values.get_mut(&s.id) {
            Some((state, v)) if state.as_ptr() == Arc::as_ptr(&s.state) => *v = value,
            _ => {
                seen.values.insert(s.id, (Arc::downgrade(&s.state), value));
            }
        }
        if issued {
            seen.last = Some(s.id);
        }
    });
}

pub(crate) fn next(s: &Sequence) -> Result<i64> {
    let value = s.next()?;
    remember(s, value, true);
    Ok(value)
}

/// `setval`; z `is_called = false` nie zmienia `currval`, jak w PostgreSQL.
pub(crate) fn set(s: &Sequence, value: i64, called: bool) -> Result<i64> {
    s.set(value, called)?;
    if called {
        remember(s, value, false);
    }
    Ok(value)
}

/// `currval(s)`, a bez sekwencji `lastval()`.
pub(crate) fn current(s: Option<&Sequence>) -> Result<i64> {
    let found = CURRENT.with_borrow(|c| {
        let seen = lock(&c.as_ref()?.sequences);
        let id = match s {
            Some(s) => s.id,
            None => seen.last?,
        };
        let (state, value) = seen.values.get(&id)?;
        s.is_none_or(|s| state.as_ptr() == Arc::as_ptr(&s.state)).then_some(*value)
    });
    found.ok_or_else(|| match s {
        Some(s) => sql_err("55000", format!("currval of sequence \"{}\" is not yet defined in this session", s.name)),
        None => sql_err("55000", "lastval is not yet defined in this session"),
    })
}
