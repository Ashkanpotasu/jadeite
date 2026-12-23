//! Współdzielony cache stron.
//!
//! Trzyma **niezmienne wersje** stron: klucz to (numer strony, LSN wersji), gdzie LSN 0
//! oznacza wersję z pliku bazy. Wersja raz zapisana się nie zmienia, więc wątki dostają ją
//! jako `Arc<PageBuf>` (wspólny wskaźnik z licznikiem odwołań) i czytają bez żadnej blokady.
//! Wyrzucenie z cache tylko zmniejsza licznik – czytelnik, który jeszcze używa strony,
//! dalej ma ją w pamięci.
//!
//! Cache jest podzielony na 16 niezależnych części (shardów) z osobnymi blokadami, żeby
//! wątki czytające różne strony nie czekały na siebie. Odczyt bierze blokadę współdzieloną
//! (`RwLock::read` – wiele wątków naraz; bit „referenced” jest atomowy), wyłączną tylko
//! wstawianie i usuwanie. Każdy shard wyrzuca strony algorytmem CLOCK (przybliżenie LRU).

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use crate::sync::atomic::{AtomicBool, Ordering};
use crate::sync::{Arc, Mutex, RwLock};

use crate::page::*;

const SHARDS: usize = 16;

/// (numer strony, LSN wersji; 0 = wersja z pliku bazy)
pub type Key = (PageId, u64);

#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(29) ^ n).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

struct Slot {
    key: Key,
    page: Arc<PageBuf>,
    referenced: AtomicBool,
}

struct Shard {
    map: HashMap<Key, usize, BuildHasherDefault<KeyHasher>>,
    slots: Vec<Option<Slot>>,
    /// Miejsca po usuniętych wersjach.
    free: Vec<usize>,
    hand: usize,
    cap: usize,
}

impl Shard {
    /// CLOCK: wolny slot albo pierwszy bez bitu „referenced” (pozostałe dostają drugą szansę).
    fn victim(&mut self) -> usize {
        loop {
            let i = self.hand;
            self.hand = (self.hand + 1) % self.slots.len();
            match &mut self.slots[i] {
                None => return i,
                Some(s) if s.referenced.swap(false, Ordering::Relaxed) => {}
                Some(_) => return i,
            }
        }
    }

    /// Wstawia wersję, której nie ma w mapie.
    fn add(&mut self, key: Key, page: Arc<PageBuf>) {
        let i = if let Some(i) = self.free.pop() {
            i
        } else if self.slots.len() < self.cap {
            self.slots.push(None);
            self.slots.len() - 1
        } else {
            self.victim()
        };
        if let Some(old) = self.slots[i].take() {
            self.map.remove(&old.key);
        }
        self.slots[i] = Some(Slot { key, page, referenced: AtomicBool::new(true) });
        self.map.insert(key, i);
    }
}

/// Wartość na własnej linii pamięci procesora (128 B na Apple Silicon, 64 B na x64). Bez tego dwie sąsiednie blokady leżą
/// na jednej linii i wątki używające różnych blokad i tak czekają na siebie.
#[derive(Default)]
#[repr(align(128))]
pub(crate) struct Padded<T>(pub T);

impl<T> std::ops::Deref for Padded<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

pub(crate) struct PageCache {
    shards: Vec<Padded<RwLock<Shard>>>,
}

impl PageCache {
    pub fn new(pages: usize) -> PageCache {
        let cap = (pages / SHARDS).max(4);
        let shards = (0..SHARDS)
            .map(|_| {
                Padded(RwLock::new(Shard {
                    map: HashMap::with_capacity_and_hasher(cap, Default::default()),
                    slots: Vec::with_capacity(cap),
                    free: Vec::new(),
                    hand: 0,
                    cap,
                }))
            })
            .collect();
        PageCache { shards }
    }

    fn shard(&self, id: PageId) -> &RwLock<Shard> {
        &self.shards[(id.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 60) as usize % SHARDS]
    }

    pub fn get(&self, key: Key) -> Option<Arc<PageBuf>> {
        let s = self.shard(key.0).read().unwrap_or_else(|e| e.into_inner());
        let slot = s.slots[*s.map.get(&key)?].as_ref().expect("mapped slot is occupied");
        if !slot.referenced.load(Ordering::Relaxed) {
            slot.referenced.store(true, Ordering::Relaxed); // zapis tylko gdy trzeba (mniej ruchu w cache CPU)
        }
        Some(slot.page.clone())
    }

    /// Czyta stronę z cache bez klonowania `Arc` (zero atomowych zmian licznika referencji – szczególnie ważne przy wielu wątkach).
    #[inline]
    pub fn with_page<R>(&self, key: Key, f: impl FnOnce(&PageBuf) -> R) -> Option<R> {
        let s = self.shard(key.0).read().unwrap_or_else(|e| e.into_inner());
        let slot = s.slots[*s.map.get(&key)?].as_ref().expect("mapped slot is occupied");
        if !slot.referenced.load(Ordering::Relaxed) {
            slot.referenced.store(true, Ordering::Relaxed);
        }
        Some(f(&slot.page))
    }

    pub fn insert(&self, key: Key, page: Arc<PageBuf>) {
        let mut s = self.shard(key.0).write().unwrap_or_else(|e| e.into_inner());
        if s.map.contains_key(&key) {
            return; // ta sama wersja – treść identyczna
        }
        s.add(key, page);
    }

    /// Wstawia lub nadpisuje wersję (używane przez checkpoint przy aktualizacji `(id, 0)`).
    pub fn replace(&self, key: Key, page: Arc<PageBuf>) {
        let mut s = self.shard(key.0).write().unwrap_or_else(|e| e.into_inner());
        if let Some(&i) = s.map.get(&key) {
            let slot = s.slots[i].as_mut().expect("mapped slot is occupied");
            slot.page = page;
            slot.referenced.store(true, Ordering::Relaxed);
            return;
        }
        s.add(key, page);
    }

    /// Usuwa wersję (np. stronę z pliku bazy, którą checkpoint właśnie nadpisał).
    pub fn remove(&self, key: Key) {
        drop(self.take(key));
    }

    /// Zabiera wersję z cache.
    pub fn take(&self, key: Key) -> Option<Arc<PageBuf>> {
        let mut s = self.shard(key.0).write().unwrap_or_else(|e| e.into_inner());
        let i = s.map.remove(&key)?;
        s.free.push(i);
        s.slots[i].take().map(|slot| slot.page)
    }

    /// Wersja, która wkrótce będzie nieaktualna: do wyrzucenia w pierwszej kolejności, jeśli nikt jej znów nie użyje.
    pub fn demote(&self, key: Key) {
        let s = self.shard(key.0).read().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = s.map.get(&key).and_then(|&i| s.slots[i].as_ref()) {
            slot.referenced.store(false, Ordering::Relaxed);
        }
    }

    /// Usuwa z cache wszystkie strony o numerze `>= min_page` (po skróceniu pliku w `VACUUM`).
    pub fn remove_above(&self, min_page: PageId) {
        for shard in &self.shards {
            let mut s = shard.write().unwrap_or_else(|e| e.into_inner());
            let doomed: Vec<Key> = s.map.keys().copied().filter(|(id, _)| *id >= min_page).collect();
            for key in doomed {
                if let Some(i) = s.map.remove(&key) {
                    s.slots[i] = None;
                    s.free.push(i);
                }
            }
        }
    }
}

/// Blokada odporna na „zatrucie” (panikę innego wątku trzymającego blokadę): dane w naszych
/// muteksach są spójne po każdej pojedynczej operacji, więc bezpiecznie używamy ich dalej.
#[cfg_attr(test, track_caller)]
pub(crate) fn lock<T>(m: &Mutex<T>) -> crate::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Miejsca po zabranych wersjach są używane ponownie, a wersja po `demote` wypada pierwsza.
    #[test]
    fn freed_slots_are_reused_and_demoted_versions_go_first() {
        let cache = PageCache::new(0); // 4 strony na część
        let page = || Arc::new([0u8; PAGE_SIZE]);
        for lsn in 0..4 {
            cache.insert((1, lsn), page());
        }
        assert!(cache.take((1, 2)).is_some());
        assert!(cache.take((1, 2)).is_none());
        cache.insert((1, 4), page());
        let kept = |lsns: &[u64]| lsns.iter().all(|&l| cache.with_page((1, l), |_| ()).is_some());
        assert!(kept(&[0, 1, 3, 4]), "a free slot must be used before evicting anything");
        // pierwszy obieg wskazówki zdejmuje bity, następne użycie ustawia je na nowo
        cache.insert((1, 5), page());
        let left: Vec<u64> = (0..6).filter(|&l| kept(&[l])).collect();
        assert_eq!(left.len(), 4);
        let cold = left[2];
        cache.demote((1, cold));
        cache.insert((1, 6), page());
        assert!(!kept(&[cold]));
        assert!(left.iter().filter(|&&l| l != cold).all(|&l| kept(&[l])));
    }
}
