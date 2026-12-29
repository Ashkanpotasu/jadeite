//! Blokady, liczniki atomowe i zegar silnika.
//!
//! Poza testami to dokładnie typy z `std::sync` (same nazwy, zero kosztu). W testach jednostkowych każde użycie jest też miejscem, w którym
//! planista ([`sched`]) może oddać głos innemu wątkowi. Dzięki temu test z kilkoma wątkami przebiega zawsze tak samo dla tego samego ziarna.
//!
//! **Nowy kod silnika bierze blokady, atomiki i [`now`] stąd, nie z `std`.** Blokada z `std` trzymana w chwili, gdy planista zatrzyma wątek,
//! zawiesiłaby taki test na dobre.

pub(crate) use std::sync::{Arc, OnceLock, PoisonError, Weak};
use std::time::Instant;

#[cfg(not(test))]
pub(crate) use std::sync::{Condvar, Mutex, MutexGuard, RwLock};
#[cfg(test)]
pub(crate) use sched::{Condvar, Mutex, MutexGuard, RwLock};

pub(crate) mod atomic {
    #[cfg(test)]
    pub(crate) use super::sched::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize};
    pub(crate) use std::sync::atomic::Ordering;
    #[cfg(not(test))]
    pub(crate) use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize};
}

/// Bieżąca chwila; pod planistą zegar jest udawany, więc czekanie „przez sekundę” nic nie trwa i zawsze wypada tak samo.
#[inline]
pub(crate) fn now() -> Instant {
    #[cfg(test)]
    if let Some(t) = sched::virtual_now() {
        return t;
    }
    Instant::now()
}

/// Planista wątków do testów: wątki są prawdziwe, ale działa zawsze tylko jeden, a kto następny, losuje generator z ziarnem.
///
/// Wątek może stracić głos przed każdą blokadą, operacją atomową i dostępem do symulowanego dysku. Czekanie na zmienną warunkową kończy
/// powiadomienie albo udawany zegar. Gdy nikt nie może ruszyć, to zakleszczenie i test pada z listą, kto na co czeka. Planista nie udaje
/// słabszego porządku pamięci procesora (np. brakującego `Release`), tylko przeplatanie operacji.
#[cfg(test)]
pub(crate) mod sched {
    use std::cell::RefCell;
    use std::ops::{Deref, DerefMut};
    use std::panic::Location;
    use std::sync::atomic::Ordering;
    use std::sync::{self as std_sync, Arc, LockResult, PoisonError, TryLockError};
    use std::time::{Duration, Instant};

    /// Po tylu krokach uznajemy, że wątki kręcą się bez końca.
    const MAX_STEPS: u64 = 20_000_000;

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Task {
        Ready,
        /// Czeka na blokadę o tym adresie.
        Lock(usize),
        /// Czeka na zmienną warunkową o tym adresie, najdłużej do tej chwili udawanego zegara.
        Wait(usize, Duration),
        Done,
    }

    struct State {
        rng: u64,
        /// Średnio co tyle kroków zmienia się wątek (losowane na cały przebieg: raz drobne przeplatanie, raz długie odcinki).
        slice: u64,
        tasks: Vec<Task>,
        /// Gdzie w kodzie każdy wątek ostatnio mógł oddać głos (do raportu).
        places: Vec<Option<&'static Location<'static>>>,
        current: usize,
        clock: Duration,
        steps: u64,
        trace: u64,
        dead: Option<String>,
        /// `JADEITE_SCHED_TRACE=1`: wypisuje każdy krok, żeby porównać dwa przebiegi.
        verbose: bool,
    }

    impl State {
        fn below(&mut self, n: u64) -> u64 {
            self.rng ^= self.rng >> 12;
            self.rng ^= self.rng << 25;
            self.rng ^= self.rng >> 27;
            (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 16) % n
        }

        /// Wybiera następny wątek; `None` = wszystkie skończyły.
        fn pick(&mut self, me: usize) -> Option<usize> {
            self.steps += 1;
            let micros = 1 + self.below(4);
            self.clock += Duration::from_micros(micros);
            if self.steps > MAX_STEPS {
                self.die("no progress");
            }
            let me_ready = self.tasks[me] == Task::Ready;
            if me_ready && self.below(self.slice) != 0 {
                return Some(me);
            }
            loop {
                let clock = self.clock;
                for t in &mut self.tasks {
                    if matches!(t, Task::Wait(_, until) if *until <= clock) {
                        *t = Task::Ready;
                    }
                }
                let ready: Vec<usize> = (0..self.tasks.len()).filter(|&i| self.tasks[i] == Task::Ready).collect();
                if !ready.is_empty() {
                    let next = ready[self.below(ready.len() as u64) as usize];
                    self.trace = (self.trace ^ (next as u64 + 1) ^ (self.steps << 8)).wrapping_mul(0x0100_0000_01B3);
                    return Some(next);
                }
                let next = self.tasks.iter().filter_map(|t| if let Task::Wait(_, until) = t { Some(*until) } else { None }).min();
                match next {
                    Some(until) => self.clock = until,
                    None if self.tasks.iter().all(|t| *t == Task::Done) => return None,
                    None => self.die("deadlock"),
                }
            }
        }

        fn die(&mut self, why: &str) {
            if self.dead.is_none() {
                self.dead = Some(format!("{why} after {} steps: {:x?} at {:#?}", self.steps, self.tasks, self.places));
            }
            for t in &mut self.tasks {
                if *t != Task::Done {
                    *t = Task::Ready;
                }
            }
        }

        fn wake(&mut self, addr: usize) {
            for t in &mut self.tasks {
                if *t == Task::Lock(addr) {
                    *t = Task::Ready;
                }
            }
        }
    }

    struct Scheduler {
        state: std_sync::Mutex<State>,
        turn: Vec<std_sync::Condvar>,
        start: Instant,
    }

    thread_local! {
        static ME: RefCell<Option<(Arc<Scheduler>, usize)>> = const { RefCell::new(None) };
    }

    fn with<T>(f: impl FnOnce(&Scheduler, usize) -> T) -> Option<T> {
        // zmienna może już nie istnieć, gdy wątek się kończy
        ME.try_with(|m| m.borrow().as_ref().map(|(s, i)| f(s, *i))).ok().flatten()
    }

    impl Scheduler {
        fn state(&self) -> std_sync::MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// Wątek `me` przechodzi w stan `to` i oddaje głos (może go od razu dostać z powrotem).
        fn step(&self, me: usize, to: Task, at: &'static Location<'static>) {
            let mut st = self.state();
            st.tasks[me] = to;
            st.places[me] = Some(at);
            if st.verbose {
                eprintln!("{me} {at}");
            }
            let next = st.pick(me);
            if let Some(next) = next
                && next != me
            {
                st.current = next;
                self.turn[next].notify_one();
            }
            if to != Task::Done {
                self.wait_turn(st, me);
            }
        }

        fn wait_turn(&self, mut st: std_sync::MutexGuard<'_, State>, me: usize) {
            while st.current != me {
                st = self.turn[me].wait(st).unwrap_or_else(PoisonError::into_inner);
            }
            if let Some(why) = st.dead.clone() {
                drop(st);
                if !std::thread::panicking() {
                    panic!("{why}");
                }
            }
        }
    }

    /// Miejsce, w którym inny wątek może dostać głos.
    #[track_caller]
    pub(crate) fn yield_point() {
        let at = Location::caller();
        with(|s, me| s.step(me, Task::Ready, at));
    }

    pub(crate) fn virtual_now() -> Option<Instant> {
        with(|s, _| s.start + s.state().clock)
    }

    /// Numer wątku w planiście (poza nim `None`).
    pub(crate) fn index() -> Option<usize> {
        with(|_, me| me)
    }

    /// Wykonuje wszystkie zadania, każde w osobnym wątku, w kolejności wyznaczonej przez `seed`. Panika zadania to panika testu.
    /// Zwraca skrót przebiegu: ten sam dla tego samego ziarna.
    pub(crate) fn run<'a>(seed: u64, tasks: Vec<Box<dyn FnOnce() + Send + 'a>>) -> u64 {
        let mut state = State {
            rng: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            slice: 1,
            tasks: vec![Task::Ready; tasks.len()],
            places: vec![None; tasks.len()],
            current: 0,
            clock: Duration::ZERO,
            steps: 0,
            trace: 0xCBF2_9CE4_8422_2325,
            dead: None,
            verbose: std::env::var_os("JADEITE_SCHED_TRACE").is_some(),
        };
        state.slice = [2, 5, 20, 100][state.below(4) as usize];
        state.current = state.below(tasks.len() as u64) as usize;
        let turn = tasks.iter().map(|_| std_sync::Condvar::new()).collect();
        let s = Arc::new(Scheduler { state: std_sync::Mutex::new(state), turn, start: Instant::now() });
        std::thread::scope(|scope| {
            for (i, task) in tasks.into_iter().enumerate() {
                let s = s.clone();
                scope.spawn(move || {
                    /// Oddaje głos także po panice zadania.
                    struct End;
                    impl Drop for End {
                        fn drop(&mut self) {
                            let (s, i) = ME.take().expect("registered above");
                            s.step(i, Task::Done, Location::caller());
                        }
                    }
                    ME.set(Some((s.clone(), i)));
                    let _end = End;
                    s.wait_turn(s.state(), i);
                    task();
                });
            }
        });
        s.state().trace
    }

    fn address<T>(x: &T) -> usize {
        std::ptr::from_ref(x) as usize
    }

    /// Bierze blokadę `addr`: próbuje, a gdy jest zajęta, śpi do jej zwolnienia.
    #[track_caller]
    fn acquire<G>(addr: usize, mut attempt: impl FnMut() -> Result<G, TryLockError<G>>, block: impl FnOnce() -> LockResult<G>) -> LockResult<G> {
        if index().is_none() {
            return block();
        }
        yield_point();
        let at = Location::caller();
        loop {
            match attempt() {
                Ok(g) => return Ok(g),
                Err(TryLockError::Poisoned(p)) => return Err(p),
                Err(TryLockError::WouldBlock) => {
                    with(|s, me| s.step(me, Task::Lock(addr), at));
                }
            }
        }
    }

    /// Zwolnienie blokady budzi czekających (bez oddawania głosu: następne użycie blokady i tak go odda).
    fn released(addr: usize) {
        with(|s, _| s.state().wake(addr));
    }

    fn wrap<G, W>(r: LockResult<G>, f: impl FnOnce(G) -> W) -> LockResult<W> {
        match r {
            Ok(g) => Ok(f(g)),
            Err(p) => Err(PoisonError::new(f(p.into_inner()))),
        }
    }

    #[derive(Debug, Default)]
    pub(crate) struct Mutex<T>(std_sync::Mutex<T>);

    #[derive(Debug)]
    pub(crate) struct MutexGuard<'a, T> {
        /// `None` tylko w trakcie zwalniania.
        guard: Option<std_sync::MutexGuard<'a, T>>,
        mutex: &'a Mutex<T>,
    }

    impl<T> Mutex<T> {
        pub(crate) const fn new(v: T) -> Mutex<T> {
            Mutex(std_sync::Mutex::new(v))
        }

        #[track_caller]
        pub(crate) fn lock(&self) -> LockResult<MutexGuard<'_, T>> {
            let r = acquire(address(&self.0), || self.0.try_lock(), || self.0.lock());
            wrap(r, |g| MutexGuard { guard: Some(g), mutex: self })
        }

        #[allow(dead_code)] // jak w `std`; dziś nie każda metoda jest używana
        pub(crate) fn into_inner(self) -> LockResult<T> {
            self.0.into_inner()
        }

        #[allow(dead_code)]
        pub(crate) fn get_mut(&mut self) -> LockResult<&mut T> {
            self.0.get_mut()
        }
    }

    impl<T> Drop for MutexGuard<'_, T> {
        fn drop(&mut self) {
            if self.guard.take().is_some() {
                released(address(&self.mutex.0));
            }
        }
    }

    impl<T> Deref for MutexGuard<'_, T> {
        type Target = T;
        fn deref(&self) -> &T {
            self.guard.as_ref().expect("held")
        }
    }

    impl<T> DerefMut for MutexGuard<'_, T> {
        fn deref_mut(&mut self) -> &mut T {
            self.guard.as_mut().expect("held")
        }
    }

    #[derive(Debug, Default)]
    pub(crate) struct RwLock<T>(std_sync::RwLock<T>);

    /// Strażnik czytelnika (`G` z `std`) albo pisarza.
    pub(crate) struct RwGuard<G> {
        guard: Option<G>,
        addr: usize,
    }

    impl<T> RwLock<T> {
        pub(crate) const fn new(v: T) -> RwLock<T> {
            RwLock(std_sync::RwLock::new(v))
        }

        pub(crate) fn into_inner(self) -> LockResult<T> {
            self.0.into_inner()
        }

        #[track_caller]
        pub(crate) fn read(&self) -> LockResult<RwGuard<std_sync::RwLockReadGuard<'_, T>>> {
            let addr = address(&self.0);
            wrap(acquire(addr, || self.0.try_read(), || self.0.read()), |g| RwGuard { guard: Some(g), addr })
        }

        #[track_caller]
        pub(crate) fn write(&self) -> LockResult<RwGuard<std_sync::RwLockWriteGuard<'_, T>>> {
            let addr = address(&self.0);
            wrap(acquire(addr, || self.0.try_write(), || self.0.write()), |g| RwGuard { guard: Some(g), addr })
        }

        #[allow(dead_code)]
        pub(crate) fn get_mut(&mut self) -> LockResult<&mut T> {
            self.0.get_mut()
        }
    }

    impl<G> Drop for RwGuard<G> {
        fn drop(&mut self) {
            drop(self.guard.take());
            released(self.addr);
        }
    }

    impl<G: Deref> Deref for RwGuard<G> {
        type Target = G::Target;
        fn deref(&self) -> &G::Target {
            self.guard.as_ref().expect("held")
        }
    }

    impl<G: DerefMut> DerefMut for RwGuard<G> {
        fn deref_mut(&mut self) -> &mut G::Target {
            self.guard.as_mut().expect("held")
        }
    }

    #[derive(Debug, Default)]
    pub(crate) struct Condvar(std_sync::Condvar);

    impl Condvar {
        pub(crate) const fn new() -> Condvar {
            Condvar(std_sync::Condvar::new())
        }

        /// Jak w `std`, ale drugi element wyniku jest pusty (nikt go nie czyta).
        #[track_caller]
        pub(crate) fn wait_timeout<'a, T>(&self, mut g: MutexGuard<'a, T>, limit: Duration) -> LockResult<(MutexGuard<'a, T>, ())> {
            let mutex = g.mutex;
            if index().is_none() {
                let inner = g.guard.take().expect("held");
                return wrap(self.0.wait_timeout(inner, limit), |(guard, _)| (MutexGuard { guard: Some(guard), mutex }, ()));
            }
            drop(g);
            let at = Location::caller();
            with(|s, me| {
                let until = s.state().clock + limit;
                s.step(me, Task::Wait(address(&self.0), until), at);
            });
            wrap(mutex.lock(), |g| (g, ()))
        }

        pub(crate) fn notify_all(&self) {
            self.0.notify_all();
            self.notify(usize::MAX);
        }

        pub(crate) fn notify_one(&self) {
            self.0.notify_one();
            self.notify(1);
        }

        fn notify(&self, n: usize) {
            let addr = address(&self.0);
            with(|s, _| {
                let mut st = s.state();
                for _ in 0..n {
                    let waiting: Vec<usize> = (0..st.tasks.len()).filter(|&i| matches!(st.tasks[i], Task::Wait(a, _) if a == addr)).collect();
                    if waiting.is_empty() {
                        break;
                    }
                    let i = waiting[st.below(waiting.len() as u64) as usize];
                    st.tasks[i] = Task::Ready;
                }
            });
        }
    }

    macro_rules! atomics {
        ($($name:ident $int:ty;)*) => {$(
            #[derive(Debug, Default)]
            pub(crate) struct $name(std_sync::atomic::$name);

            impl $name {
                pub(crate) const fn new(v: $int) -> $name {
                    $name(std_sync::atomic::$name::new(v))
                }
                #[track_caller]
                pub(crate) fn load(&self, o: Ordering) -> $int {
                    yield_point();
                    self.0.load(o)
                }
                #[track_caller]
                pub(crate) fn store(&self, v: $int, o: Ordering) {
                    yield_point();
                    self.0.store(v, o);
                }
            }
        )*};
    }
    atomics! { AtomicBool bool; AtomicU32 u32; AtomicU64 u64; AtomicUsize usize; }

    macro_rules! counters {
        ($($name:ident $int:ty;)*) => {$(
            #[allow(dead_code)]
            impl $name {
                #[track_caller]
                pub(crate) fn fetch_add(&self, v: $int, o: Ordering) -> $int {
                    yield_point();
                    self.0.fetch_add(v, o)
                }
                #[track_caller]
                pub(crate) fn fetch_sub(&self, v: $int, o: Ordering) -> $int {
                    yield_point();
                    self.0.fetch_sub(v, o)
                }
                #[track_caller]
                pub(crate) fn fetch_max(&self, v: $int, o: Ordering) -> $int {
                    yield_point();
                    self.0.fetch_max(v, o)
                }
            }
        )*};
    }
    counters! { AtomicU32 u32; AtomicU64 u64; AtomicUsize usize; }

    impl AtomicBool {
        #[track_caller]
        pub(crate) fn swap(&self, v: bool, o: Ordering) -> bool {
            yield_point();
            self.0.swap(v, o)
        }
    }
}
