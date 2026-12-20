//! Granice stosu bieżącego wątku (0.9.0, 21i): zamiast stałego limitu sprawdzamy, ile stosu naprawdę zostało.
//! Bez nowych zależności – własne wywołania funkcji systemowych dla macOS, Linuksa (glibc i musl) i Windowsa.
//! Gdy systemu nie da się zapytać, zwracamy `None`, a [`crate::sql::routine`] wraca do stałego limitu.

use std::cell::Cell;

/// Zakres adresów stosu wątku: `low` = dno (stos rośnie w dół), `high` = początek.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bounds {
    pub low: usize,
    pub high: usize,
}

thread_local! {
    /// Wynik zapytania do systemu, policzony raz na wątek: `None` = jeszcze nie pytano, `Some(None)` = niedostępne.
    static BOUNDS: Cell<Option<Option<Bounds>>> = const { Cell::new(None) };
}

/// Zwraca granice stosu bieżącego wątku, jeśli system je podaje i zawierają adres `sp`.
#[inline]
pub(crate) fn bounds(sp: usize) -> Option<Bounds> {
    let cached = match BOUNDS.get() {
        Some(v) => v,
        None => {
            let v = query();
            BOUNDS.set(Some(v));
            v
        }
    }?;
    (cached.low < cached.high && cached.low <= sp && sp <= cached.high).then_some(cached)
}

#[cfg(target_os = "macos")]
fn query() -> Option<Bounds> {
    use std::ffi::c_void;

    unsafe extern "C" {
        fn pthread_self() -> *mut c_void;
        fn pthread_get_stackaddr_np(thread: *mut c_void) -> *mut c_void;
        fn pthread_get_stacksize_np(thread: *mut c_void) -> usize;
    }

    // SAFETY: `pthread_self` zwraca uchwyt żywego bieżącego wątku; obie funkcje `*_np` tylko go odczytują.
    let (addr, size) = unsafe {
        let me = pthread_self();
        (pthread_get_stackaddr_np(me), pthread_get_stacksize_np(me))
    };
    let high = addr.addr();
    let low = high.checked_sub(size)?;
    (size > 0 && low < high).then_some(Bounds { low, high })
}

#[cfg(target_os = "linux")]
fn query() -> Option<Bounds> {
    use std::ffi::c_void;

    // W musl `pthread_getattr_np` na głównym wątku podaje tylko już zmapowany obszar, nie `RLIMIT_STACK`.
    // Wątki potomne (w tym wątki testów Rusta i wątki JVM) mają dokładne granice.
    #[cfg(target_env = "musl")]
    if is_main_thread_musl() != Some(false) {
        return None;
    }

    /// `pthread_attr_t` ma 56 B w glibc i 128 B w musl (na x86_64/aarch64); bufor z zapasem i wyrównaniem 16 B.
    #[repr(C, align(16))]
    struct PthreadAttr([u8; 128]);

    unsafe extern "C" {
        fn pthread_self() -> usize;
        fn pthread_getattr_np(thread: usize, attr: *mut PthreadAttr) -> i32;
        fn pthread_attr_getstack(attr: *const PthreadAttr, stackaddr: *mut *mut c_void, stacksize: *mut usize) -> i32;
        fn pthread_attr_destroy(attr: *mut PthreadAttr) -> i32;
    }

    let mut attr = PthreadAttr([0u8; 128]);
    // SAFETY: `attr` ma rozmiar i wyrównanie pokrywające `pthread_attr_t` w glibc i musl; przy sukcesie `pthread_getattr_np`
    // zawsze zwalniamy je przez `pthread_attr_destroy`.
    let (rc, addr, size) = unsafe {
        if pthread_getattr_np(pthread_self(), &mut attr) != 0 {
            return None;
        }
        let mut addr = std::ptr::null_mut();
        let mut size = 0usize;
        let rc = pthread_attr_getstack(&attr, &mut addr, &mut size);
        pthread_attr_destroy(&mut attr);
        (rc, addr, size)
    };
    if rc != 0 || size == 0 {
        return None;
    }
    let low = addr.addr();
    let high = low.checked_add(size)?;
    (low < high).then_some(Bounds { low, high })
}

#[cfg(all(target_os = "linux", target_env = "musl"))]
fn is_main_thread_musl() -> Option<bool> {
    #[cfg(target_arch = "x86_64")]
    const SYS_GETTID: isize = 186;
    #[cfg(target_arch = "aarch64")]
    const SYS_GETTID: isize = 178;
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    return None;

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        unsafe extern "C" {
            fn getpid() -> i32;
            fn syscall(num: isize, ...) -> isize;
        }
        // SAFETY: `getpid` i `SYS_gettid` nie przyjmują wskaźników ani nie zmieniają pamięci.
        let (pid, tid) = unsafe { (getpid() as isize, syscall(SYS_GETTID)) };
        (tid > 0).then_some(pid == tid)
    }
}

#[cfg(target_os = "windows")]
fn query() -> Option<Bounds> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    }

    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: obie zmienne są żywe i wyrównane dla `ULONG_PTR` (`usize`).
    unsafe {
        GetCurrentThreadStackLimits(&mut low, &mut high);
    }
    (low < high).then_some(Bounds { low, high })
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn query() -> Option<Bounds> {
    None
}
