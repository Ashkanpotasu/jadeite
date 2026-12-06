use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::{Db, Error, MAX_KEY_SIZE, MAX_VALUE_SIZE, Options, PAGE_SIZE, SyncMode};

/// Tymczasowy plik usuwany po teście.
struct TempPath(PathBuf);

impl TempPath {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "jadeite-{}-{}-{}.jdt",
            name,
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let t = TempPath(p);
        t.remove();
        t
    }

    fn wal(&self) -> PathBuf {
        let mut p = self.0.as_os_str().to_owned();
        p.push("-wal");
        PathBuf::from(p)
    }

    fn remove(&self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.wal());
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Deterministyczny generator (xorshift64*), żeby testy były powtarzalne.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn bytes(&mut self, min: usize, max: usize) -> Vec<u8> {
        let len = min + self.below((max - min + 1) as u64) as usize;
        // mały alfabet = dużo wspólnych prefiksów i kolizji kluczy
        (0..len).map(|_| b'a' + self.below(4) as u8).collect()
    }
}

/// Granica wpisu trzymanego w całości w liściu (klucz + wartość), jak w `btree.rs`.
const INLINE_LIMIT: usize = 1000;
/// Bajty danych na stronie przepełnienia.
const OVERFLOW_CAP: usize = PAGE_SIZE - 24;

fn small_cache() -> Options {
    // mały cache wymusza ciągłe wyrzucanie stron; Normal = bez fsync przy każdym commicie
    Options { cache_pages: 16, sync: SyncMode::Normal }
}

/// Domyślny cache, ale bez fsync przy każdym commicie (tysiące commitów w teście).
fn fast() -> Options {
    Options { sync: SyncMode::Normal, ..Options::default() }
}

fn collect(it: jadeite::Iter<'_>) -> Vec<(Vec<u8>, Vec<u8>)> {
    it.map(|r| r.unwrap()).collect()
}

#[test]
fn put_get_overwrite_delete() {
    let t = TempPath::new("basic");
    let mut db = Db::open(&t.0).unwrap();
    assert_eq!(db.get(b"a").unwrap(), None);
    db.put(b"a", b"1").unwrap();
    db.put(b"b", b"2").unwrap();
    db.put(b"a", b"3").unwrap();
    assert_eq!(db.get(b"a").unwrap(), Some(b"3".to_vec()));
    assert_eq!(db.get(b"b").unwrap(), Some(b"2".to_vec()));
    assert!(db.delete(b"a").unwrap());
    assert!(!db.delete(b"a").unwrap());
    assert_eq!(db.get(b"a").unwrap(), None);
    db.put(b"", b"empty key works").unwrap();
    assert_eq!(db.get(b"").unwrap(), Some(b"empty key works".to_vec()));
    db.check_integrity().unwrap();
}

#[test]
fn data_survives_reopen() {
    let t = TempPath::new("reopen");
    {
        let mut db = Db::open(&t.0).unwrap();
        let mut tx = db.begin();
        for i in 0u32..20_000 {
            tx.put(&i.to_be_bytes(), format!("value-{i}").as_bytes()).unwrap();
        }
        tx.commit().unwrap();
        db.close().unwrap();
    }
    let mut db = Db::open(&t.0).unwrap();
    for i in 0u32..20_000 {
        assert_eq!(db.get(&i.to_be_bytes()).unwrap(), Some(format!("value-{i}").into_bytes()));
    }
    let stats = db.check_integrity().unwrap();
    assert_eq!(stats.entries, 20_000);
}

#[test]
fn random_operations_match_reference_model() {
    let t = TempPath::new("model");
    let mut model = BTreeMap::new();
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut db = Db::open_with(&t.0, small_cache()).unwrap();

    for step in 0..60_000 {
        let key = rng.bytes(0, 24);
        match rng.below(10) {
            0..=5 => {
                let val = match rng.below(100) {
                    0 | 1 => vec![7u8; INLINE_LIMIT - key.len()], // największy wpis w liściu
                    2 | 3 => vec![8u8; INLINE_LIMIT + 1 - key.len()], // najmniejszy z przepełnieniem
                    4 => rng.bytes(1, 20_000),                      // duża wartość, kilka stron
                    _ => rng.bytes(0, 120),
                };
                db.put(&key, &val).unwrap();
                model.insert(key, val);
            }
            6..=8 => {
                assert_eq!(db.delete(&key).unwrap(), model.remove(&key).is_some());
            }
            _ => assert_eq!(db.get(&key).unwrap(), model.get(&key).cloned()),
        }
        if step % 10_000 == 9_999 {
            let stats = db.check_integrity().unwrap();
            assert_eq!(stats.entries, model.len() as u64);
            // zamknięcie i ponowne otwarcie w trakcie
            db.close().unwrap();
            db = Db::open_with(&t.0, small_cache()).unwrap();
        }
    }

    // pełny skan == model
    let all = collect(db.iter());
    let expected: Vec<_> = model.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    assert_eq!(all, expected);

    // losowe zakresy z różnymi rodzajami granic
    for _ in 0..300 {
        let a = rng.bytes(0, 6);
        let b = rng.bytes(0, 6);
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let start = match rng.below(3) {
            0 => Bound::Included(lo.as_slice()),
            1 => Bound::Excluded(lo.as_slice()),
            _ => Bound::Unbounded,
        };
        let end = match rng.below(3) {
            0 => Bound::Included(hi.as_slice()),
            1 => Bound::Excluded(hi.as_slice()),
            _ => Bound::Unbounded,
        };
        if matches!((start, end), (Bound::Excluded(s), Bound::Excluded(e)) if s == e) {
            continue; // BTreeMap panikuje na takim zakresie
        }
        let got = collect(db.range(start, end));
        let want: Vec<_> = model
            .range::<[u8], _>((start, end))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert_eq!(got, want);
    }
}

#[test]
fn prefix_scan() {
    let t = TempPath::new("prefix");
    let mut db = Db::open(&t.0).unwrap();
    for k in ["user:1", "user:2", "user:10", "users", "order:1", "user\u{ff}"] {
        db.put(k.as_bytes(), b"x").unwrap();
    }
    db.put(&[0xFF, 0xFF], b"x").unwrap();
    db.put(&[0xFF, 0xFF, 0x01], b"x").unwrap();
    let keys: Vec<_> = collect(db.prefix(b"user:")).into_iter().map(|(k, _)| k).collect();
    assert_eq!(keys, vec![b"user:1".to_vec(), b"user:10".to_vec(), b"user:2".to_vec()]);
    assert_eq!(collect(db.prefix(&[0xFF, 0xFF])).len(), 2);
    assert_eq!(collect(db.prefix(b"")).len(), 8);
}

#[test]
fn sequential_inserts_pack_pages_tightly() {
    let t = TempPath::new("seq");
    let mut db = Db::open(&t.0).unwrap();
    let mut tx = db.begin();
    for i in 0u64..100_000 {
        tx.put(&i.to_be_bytes(), &[0u8; 32]).unwrap();
    }
    tx.commit().unwrap();
    let stats = db.check_integrity().unwrap();
    assert!(stats.leaf_fill > 0.9, "leaf fill {:.2}", stats.leaf_fill);
    assert!(stats.depth <= 3, "depth {}", stats.depth);
}

#[test]
fn deleting_everything_frees_and_reuses_pages() {
    let t = TempPath::new("free");
    let mut db = Db::open_with(&t.0, fast()).unwrap();
    let mut rng = Rng(42);
    let keys: Vec<_> = (0..20_000).map(|_| rng.next().to_le_bytes()).collect();
    for k in &keys {
        db.put(k, &[1u8; 64]).unwrap();
    }
    let full = db.check_integrity().unwrap();
    for k in &keys {
        assert!(db.delete(k).unwrap());
    }
    let empty = db.check_integrity().unwrap();
    assert_eq!(empty.entries, 0);
    assert_eq!(empty.depth, 0);
    assert_eq!(empty.free_pages, empty.total_pages - 1, "all pages returned to free list");

    for k in &keys {
        db.put(k, &[2u8; 64]).unwrap();
    }
    let again = db.check_integrity().unwrap();
    assert_eq!(again.total_pages, full.total_pages, "file did not grow: pages were reused");
}

#[test]
fn detects_corrupted_page() {
    let t = TempPath::new("corrupt");
    {
        let mut db = Db::open(&t.0).unwrap();
        let mut tx = db.begin();
        for i in 0u32..5_000 {
            tx.put(&i.to_be_bytes(), b"payload").unwrap();
        }
        tx.commit().unwrap();
    }
    // przekłamanie jednego bitu w środku strony 3
    let mut bytes = std::fs::read(&t.0).unwrap();
    bytes[3 * PAGE_SIZE + 1000] ^= 0x01;
    std::fs::write(&t.0, &bytes).unwrap();

    let mut db = Db::open(&t.0).unwrap();
    match db.check_integrity() {
        Err(Error::Corruption(msg)) => assert!(msg.contains("checksum"), "{msg}"),
        other => panic!("expected corruption, got {other:?}"),
    }
}

#[test]
fn detects_page_written_at_wrong_offset() {
    let t = TempPath::new("misdirected");
    {
        let mut db = Db::open(&t.0).unwrap();
        let mut tx = db.begin();
        for i in 0u32..5_000 {
            tx.put(&i.to_be_bytes(), b"payload").unwrap();
        }
        tx.commit().unwrap();
    }
    // poprawna strona 2 skopiowana w miejsce strony 3: bajty są „zdrowe”, adres nie
    let mut bytes = std::fs::read(&t.0).unwrap();
    let page2 = bytes[2 * PAGE_SIZE..3 * PAGE_SIZE].to_vec();
    bytes[3 * PAGE_SIZE..4 * PAGE_SIZE].copy_from_slice(&page2);
    std::fs::write(&t.0, &bytes).unwrap();

    let mut db = Db::open(&t.0).unwrap();
    assert!(matches!(db.check_integrity(), Err(Error::Corruption(_))));
}

#[test]
fn rejects_files_that_are_not_databases() {
    let t = TempPath::new("garbage");
    std::fs::write(&t.0, vec![0xAB; PAGE_SIZE * 2]).unwrap();
    assert!(matches!(Db::open(&t.0), Err(Error::Corruption(_))));
}

#[test]
fn rejects_oversized_entries() {
    let t = TempPath::new("limits");
    let mut db = Db::open(&t.0).unwrap();
    let big_key = vec![0u8; MAX_KEY_SIZE + 1];
    assert!(matches!(db.put(&big_key, b""), Err(Error::KeyTooLarge { .. })));
    // calloc: system nie przydziela realnie pamięci dla zer, więc 1 GiB jest tani
    let big_val = vec![0u8; MAX_VALUE_SIZE + 1];
    assert!(matches!(db.put(b"k", &big_val), Err(Error::ValueTooLarge { .. })));
    db.put(&vec![1u8; MAX_KEY_SIZE], &vec![0u8; 50_000]).unwrap();
    assert_eq!(db.get(&vec![1u8; MAX_KEY_SIZE]).unwrap().map(|v| v.len()), Some(50_000));
}

#[test]
fn second_instance_cannot_open_same_file() {
    let t = TempPath::new("lock");
    let db = Db::open(&t.0).unwrap();
    assert!(matches!(Db::open(&t.0), Err(Error::Locked)));
    drop(db);
    Db::open(&t.0).unwrap();
}

/// Częste nadpisywanie wartościami o różnej długości tworzy dziury w stronach,
/// które potem muszą zostać skompaktowane. Model (BTreeMap) pilnuje poprawności.
#[test]
fn overwrites_with_changing_sizes_match_reference_model() {
    let t = TempPath::new("overwrite");
    let mut model = BTreeMap::new();
    let mut rng = Rng(7);
    let mut db = Db::open_with(&t.0, small_cache()).unwrap();
    for step in 0..40_000 {
        let key = format!("k{:03}", rng.below(300)).into_bytes();
        if rng.below(8) == 0 {
            assert_eq!(db.delete(&key).unwrap(), model.remove(&key).is_some());
        } else {
            let val = vec![rng.below(256) as u8; rng.below(300) as usize];
            db.put(&key, &val).unwrap();
            model.insert(key, val);
        }
        if step % 5_000 == 4_999 {
            assert_eq!(db.check_integrity().unwrap().entries, model.len() as u64);
            db.close().unwrap();
            db = Db::open_with(&t.0, small_cache()).unwrap();
        }
    }
    let all = collect(db.iter());
    let expected: Vec<_> = model.into_iter().collect();
    assert_eq!(all, expected);
}

/// Usunięte i nadpisane wartości nie mogą zostać w pliku (zerowanie komórek w miejscu).
#[test]
fn deleted_and_overwritten_values_do_not_remain_in_file() {
    let t = TempPath::new("erase");
    let secret_a = b"SECRET-A-must-be-erased".to_vec();
    let secret_b = b"SECRET-B-must-be-erased".to_vec();
    {
        let mut db = Db::open(&t.0).unwrap();
        let mut tx = db.begin();
        for i in 0u32..200 {
            tx.put(&i.to_be_bytes(), b"filler").unwrap();
        }
        tx.commit().unwrap();
        db.put(b"a", &secret_a).unwrap();
        db.put(b"b", &secret_b).unwrap();
        db.checkpoint().unwrap();
        db.delete(b"a").unwrap(); // usunięcie
        db.put(b"b", b"short").unwrap(); // nadpisanie krótszą wartością
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    // ani w pliku bazy, ani w WAL (po zamknięciu WAL jest wyczyszczony)
    for path in [t.0.clone(), t.wal()] {
        let bytes = std::fs::read(&path).unwrap();
        for secret in [&secret_a, &secret_b] {
            assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_slice()), "deleted data found in {path:?}");
        }
    }
    let mut db = Db::open(&t.0).unwrap();
    assert_eq!(db.get(b"a").unwrap(), None);
    assert_eq!(db.get(b"b").unwrap(), Some(b"short".to_vec()));
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

/// Wartości na granicach stron przepełnienia: zapis, odczyt, skan, ponowne otwarcie
/// i dokładna liczba stron w łańcuchach.
#[test]
fn large_values_roundtrip() {
    let t = TempPath::new("large");
    let key_len = 2; // klucze [b'k', i]
    let sizes = [
        INLINE_LIMIT - key_len,     // jeszcze w liściu
        INLINE_LIMIT + 1 - key_len, // już przepełnienie (1 strona)
        OVERFLOW_CAP,
        OVERFLOW_CAP + 1, // 2 strony, druga z 1 bajtem
        3 * OVERFLOW_CAP,
        1_000_000,
    ];
    let expected_pages: u64 = sizes[1..].iter().map(|&n| n.div_ceil(OVERFLOW_CAP) as u64).sum();
    {
        let mut db = Db::open_with(&t.0, small_cache()).unwrap();
        for (i, &n) in sizes.iter().enumerate() {
            db.put(&[b'k', i as u8], &pattern(n, i as u8)).unwrap();
        }
        let stats = db.check_integrity().unwrap();
        assert_eq!(stats.overflow_pages, expected_pages);
        db.close().unwrap();
    }
    let mut db = Db::open_with(&t.0, small_cache()).unwrap();
    for (i, &n) in sizes.iter().enumerate() {
        assert_eq!(db.get(&[b'k', i as u8]).unwrap(), Some(pattern(n, i as u8)));
    }
    let all = collect(db.iter());
    assert_eq!(all.len(), sizes.len());
    for (i, (k, v)) in all.into_iter().enumerate() {
        assert_eq!(k, vec![b'k', i as u8]);
        assert_eq!(v, pattern(sizes[i], i as u8));
    }
}

/// Nadpisywanie dużych wartości (duża→mała, mała→duża, duża→duża) i usuwanie zwalnia
/// łańcuchy: na końcu wszystkie strony są wolne, a dane nie zostają w pliku.
#[test]
fn overwriting_and_deleting_large_values_frees_chains() {
    let t = TempPath::new("large-free");
    let secret = b"TOP-SECRET-overflow-data".repeat(1000); // ~24 KB, 6 stron
    {
        let mut db = Db::open(&t.0).unwrap();
        db.put(b"a", &secret).unwrap();
        db.put(b"b", &secret).unwrap();
        db.put(b"c", b"small").unwrap();
        db.checkpoint().unwrap();
        db.put(b"a", b"now small").unwrap(); // duża -> mała
        db.put(b"b", &pattern(9_000, 1)).unwrap(); // duża -> inna duża
        db.put(b"c", &pattern(20_000, 2)).unwrap(); // mała -> duża
        let s = db.check_integrity().unwrap();
        assert_eq!(s.overflow_pages, 3 + 5);
        db.checkpoint().unwrap();
        let bytes = std::fs::read(&t.0).unwrap();
        assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_slice()), "old value found in file");
        assert!(!bytes.windows(24).any(|w| w == &secret[..24]), "fragment of old value found in file");

        for k in [b"a", b"b", b"c"] {
            assert!(db.delete(k).unwrap());
        }
        let s = db.check_integrity().unwrap();
        assert_eq!((s.entries, s.overflow_pages), (0, 0));
        assert_eq!(s.free_pages, s.total_pages - 1, "all pages returned to free list");
        db.close().unwrap();
    }
    let mut db = Db::open(&t.0).unwrap();
    assert_eq!(collect(db.iter()).len(), 0);
}

/// Test modelowy z dużą liczbą dużych wartości: mały cache, ponowne otwieranie, porównanie z BTreeMap.
#[test]
fn large_values_match_reference_model() {
    let t = TempPath::new("large-model");
    let mut model = BTreeMap::new();
    let mut rng = Rng(0xABCDEF);
    let mut db = Db::open_with(&t.0, small_cache()).unwrap();
    for step in 0..6_000 {
        let key = format!("k{:03}", rng.below(150)).into_bytes();
        match rng.below(10) {
            0..=5 => {
                let len = match rng.below(3) {
                    0 => rng.below(1_200) as usize,
                    1 => rng.below(15_000) as usize,
                    _ => rng.below(60_000) as usize,
                };
                let val = pattern(len, rng.next() as u8);
                db.put(&key, &val).unwrap();
                model.insert(key, val);
            }
            6..=7 => assert_eq!(db.delete(&key).unwrap(), model.remove(&key).is_some()),
            _ => assert_eq!(db.get(&key).unwrap(), model.get(&key).cloned()),
        }
        if step % 1_000 == 999 {
            assert_eq!(db.check_integrity().unwrap().entries, model.len() as u64);
            db.close().unwrap();
            db = Db::open_with(&t.0, small_cache()).unwrap();
        }
    }
    let all = collect(db.iter());
    let expected: Vec<_> = model.into_iter().collect();
    assert_eq!(all, expected);
}

#[test]
fn transactions_commit_rollback_and_drop() {
    let t = TempPath::new("tx");
    let mut db = Db::open(&t.0).unwrap();
    db.put(b"base", b"1").unwrap();

    // rollback: nic nie zostaje, a w trakcie transakcja widzi własne zmiany
    let mut tx = db.begin();
    tx.put(b"a", b"x").unwrap();
    tx.delete(b"base").unwrap();
    assert_eq!(tx.get(b"a").unwrap(), Some(b"x".to_vec()));
    assert_eq!(tx.get(b"base").unwrap(), None);
    assert_eq!(collect(tx.iter()).len(), 1);
    tx.rollback();
    assert_eq!(db.get(b"a").unwrap(), None);
    assert_eq!(db.get(b"base").unwrap(), Some(b"1".to_vec()));

    // porzucenie bez commit = rollback (np. wyjście z funkcji przez `?`)
    {
        let mut tx = db.begin();
        tx.put(b"dropped", b"x").unwrap();
    }
    assert_eq!(db.get(b"dropped").unwrap(), None);

    // błąd walidacji nie przerywa transakcji
    let mut tx = db.begin();
    tx.put(b"c", b"3").unwrap();
    assert!(matches!(tx.put(&vec![0u8; MAX_KEY_SIZE + 1], b""), Err(Error::KeyTooLarge { .. })));
    tx.put(b"d", b"4").unwrap();
    tx.commit().unwrap();
    db.check_integrity().unwrap();
    db.close().unwrap();

    let mut db = Db::open(&t.0).unwrap();
    let keys: Vec<_> = collect(db.iter()).into_iter().map(|(k, _)| k).collect();
    assert_eq!(keys, vec![b"base".to_vec(), b"c".to_vec(), b"d".to_vec()]);
}

/// Losowe transakcje różnej wielkości (także większe niż cache – strony trafiają do WAL
/// przed commitem), co czwarta wycofana; po każdym otwarciu stan = ostatni commit.
#[test]
fn random_transactions_with_rollbacks_match_reference_model() {
    let t = TempPath::new("tx-model");
    let mut model = BTreeMap::new();
    let mut rng = Rng(0x7A7A);
    let mut db = Db::open_with(&t.0, small_cache()).unwrap();
    for round in 0..300 {
        let mut next = model.clone();
        let mut tx = db.begin();
        let ops = if rng.below(10) == 0 { 2_000 } else { 1 + rng.below(40) };
        for _ in 0..ops {
            let key = rng.bytes(1, 6);
            if rng.below(3) == 0 {
                assert_eq!(tx.delete(&key).unwrap(), next.remove(&key).is_some());
            } else {
                let val = if rng.below(30) == 0 { pattern(5_000, 3) } else { rng.bytes(0, 100) };
                tx.put(&key, &val).unwrap();
                next.insert(key, val);
            }
        }
        if rng.below(4) == 0 {
            tx.rollback();
        } else {
            tx.commit().unwrap();
            model = next;
        }
        if round % 50 == 49 {
            assert_eq!(db.check_integrity().unwrap().entries, model.len() as u64);
            db.close().unwrap();
            db = Db::open_with(&t.0, small_cache()).unwrap();
        }
        if round % 7 == 0 {
            let expected: Vec<_> = model.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            assert_eq!(collect(db.iter()), expected);
        }
    }
}

/// „Awaria” na prawdziwych plikach: kopiujemy plik bazy i WAL, gdy baza jest otwarta
/// (commity są tylko w WAL, plik bazy ich nie ma). Kopia musi się otworzyć z tymi commitami.
#[test]
fn committed_transactions_are_recovered_from_wal() {
    let t = TempPath::new("wal-recover");
    let copy = TempPath::new("wal-recover-copy");
    let mut db = Db::open(&t.0).unwrap();
    db.put(b"committed-1", b"a").unwrap();
    let mut tx = db.begin();
    tx.put(b"committed-2", &pattern(10_000, 9)).unwrap();
    tx.commit().unwrap();
    assert!(std::fs::metadata(t.wal()).unwrap().len() > 32, "commits should be in the WAL");
    std::fs::copy(&t.0, &copy.0).unwrap();
    std::fs::copy(t.wal(), copy.wal()).unwrap();
    drop(db);

    let mut recovered = Db::open(&copy.0).unwrap();
    assert_eq!(recovered.get(b"committed-1").unwrap(), Some(b"a".to_vec()));
    assert_eq!(recovered.get(b"committed-2").unwrap(), Some(pattern(10_000, 9)));
    recovered.check_integrity().unwrap();
    drop(recovered);
    // odtworzenie od razu robi checkpoint: WAL wraca do samego nagłówka
    assert_eq!(std::fs::metadata(copy.wal()).unwrap().len(), 32);
}

/// Uszkodzony koniec WAL (rozdarty ostatni zapis) nie psuje wcześniejszych commitów.
#[test]
fn torn_wal_tail_is_ignored() {
    let t = TempPath::new("wal-torn");
    let copy = TempPath::new("wal-torn-copy");
    let mut db = Db::open(&t.0).unwrap();
    db.put(b"first", b"1").unwrap();
    let after_first = std::fs::metadata(t.wal()).unwrap().len();
    db.put(b"second", b"2").unwrap();
    std::fs::copy(&t.0, &copy.0).unwrap();
    let mut wal = std::fs::read(t.wal()).unwrap();
    drop(db);
    // przekłamanie bajtu w ramce drugiego commitu
    wal[after_first as usize + 100] ^= 0xFF;
    std::fs::write(copy.wal(), &wal).unwrap();

    let mut db = Db::open(&copy.0).unwrap();
    assert_eq!(db.get(b"first").unwrap(), Some(b"1".to_vec()));
    assert_eq!(db.get(b"second").unwrap(), None);
    db.check_integrity().unwrap();
}
