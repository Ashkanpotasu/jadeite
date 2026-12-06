use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::{Db, Error, Options, MAX_ENTRY_SIZE, MAX_KEY_SIZE, PAGE_SIZE};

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
        let _ = std::fs::remove_file(&p);
        TempPath(p)
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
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

fn small_cache() -> Options {
    Options { cache_pages: 16 } // wymusza ciągłe wyrzucanie stron z cache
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
        for i in 0u32..20_000 {
            db.put(&i.to_be_bytes(), format!("value-{i}").as_bytes()).unwrap();
        }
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
                let val = if rng.below(50) == 0 {
                    vec![7u8; MAX_ENTRY_SIZE - key.len()] // od czasu do czasu maksymalny wpis
                } else {
                    rng.bytes(0, 120)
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
    for i in 0u64..100_000 {
        db.put(&i.to_be_bytes(), &[0u8; 32]).unwrap();
    }
    let stats = db.check_integrity().unwrap();
    assert!(stats.leaf_fill > 0.9, "leaf fill {:.2}", stats.leaf_fill);
    assert!(stats.depth <= 3, "depth {}", stats.depth);
}

#[test]
fn deleting_everything_frees_and_reuses_pages() {
    let t = TempPath::new("free");
    let mut db = Db::open(&t.0).unwrap();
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
        for i in 0u32..5_000 {
            db.put(&i.to_be_bytes(), b"payload").unwrap();
        }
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
        for i in 0u32..5_000 {
            db.put(&i.to_be_bytes(), b"payload").unwrap();
        }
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
    let big_val = vec![0u8; MAX_ENTRY_SIZE];
    assert!(matches!(db.put(b"k", &big_val), Err(Error::EntryTooLarge { .. })));
    db.put(&vec![1u8; MAX_KEY_SIZE], &vec![0u8; MAX_ENTRY_SIZE - MAX_KEY_SIZE]).unwrap();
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
        for i in 0u32..200 {
            db.put(&i.to_be_bytes(), b"filler").unwrap();
        }
        db.put(b"a", &secret_a).unwrap();
        db.put(b"b", &secret_b).unwrap();
        db.flush().unwrap();
        db.delete(b"a").unwrap(); // usunięcie
        db.put(b"b", b"short").unwrap(); // nadpisanie krótszą wartością
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let bytes = std::fs::read(&t.0).unwrap();
    for secret in [&secret_a, &secret_b] {
        assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_slice()), "deleted data found in file");
    }
    let mut db = Db::open(&t.0).unwrap();
    assert_eq!(db.get(b"a").unwrap(), None);
    assert_eq!(db.get(b"b").unwrap(), Some(b"short".to_vec()));
}
