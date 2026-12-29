use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::{BackupOptions, Db, Encryption, Error, MAX_KEY_SIZE, MAX_VALUE_SIZE, Options, PAGE_SIZE, SyncMode};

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
    Options::new().cache_pages(16).sync(SyncMode::Normal)
}

/// Domyślny cache, ale bez fsync przy każdym commicie (tysiące commitów w teście).
fn fast() -> Options {
    Options::new().sync(SyncMode::Normal)
}

fn collect(it: jadeite::Iter<'_>) -> Vec<(Vec<u8>, Vec<u8>)> {
    it.map(|r| r.unwrap()).collect()
}

#[test]
fn put_get_overwrite_delete() {
    let t = TempPath::new("basic");
    let db = Db::open(&t.0).unwrap();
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
        let db = Db::open(&t.0).unwrap();
        let mut tx = db.begin().unwrap();
        for i in 0u32..20_000 {
            tx.put(&i.to_be_bytes(), format!("value-{i}").as_bytes()).unwrap();
        }
        tx.commit().unwrap();
        db.close().unwrap();
    }
    let db = Db::open(&t.0).unwrap();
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
    let db = Db::open(&t.0).unwrap();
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
    let db = Db::open(&t.0).unwrap();
    let mut tx = db.begin().unwrap();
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
    let db = Db::open_with(&t.0, fast()).unwrap();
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
        let db = Db::open(&t.0).unwrap();
        let mut tx = db.begin().unwrap();
        for i in 0u32..5_000 {
            tx.put(&i.to_be_bytes(), b"payload").unwrap();
        }
        tx.commit().unwrap();
    }
    // przekłamanie jednego bitu w środku strony 3
    let mut bytes = std::fs::read(&t.0).unwrap();
    bytes[3 * PAGE_SIZE + 1000] ^= 0x01;
    std::fs::write(&t.0, &bytes).unwrap();

    let db = Db::open(&t.0).unwrap();
    match db.check_integrity() {
        Err(Error::Corruption(msg)) => assert!(msg.contains("checksum"), "{msg}"),
        other => panic!("expected corruption, got {other:?}"),
    }
}

#[test]
fn detects_page_written_at_wrong_offset() {
    let t = TempPath::new("misdirected");
    {
        let db = Db::open(&t.0).unwrap();
        let mut tx = db.begin().unwrap();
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

    let db = Db::open(&t.0).unwrap();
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
    let db = Db::open(&t.0).unwrap();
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
    // blokada nie przeszkadza w czytaniu pliku (kopia, podgląd) – także na Windowsie, gdzie blokady są „twarde”
    db.put(b"k", b"v").unwrap();
    db.checkpoint().unwrap();
    let bytes = std::fs::read(&t.0).unwrap();
    assert_eq!(&bytes[8..16], b"JADEITE\0");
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
        let db = Db::open(&t.0).unwrap();
        let mut tx = db.begin().unwrap();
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
    let db = Db::open(&t.0).unwrap();
    assert_eq!(db.get(b"a").unwrap(), None);
    assert_eq!(db.get(b"b").unwrap(), Some(b"short".to_vec()));
}

/// Losowe bajty (nie dają się skompresować, więc liczba stron przepełnienia jest przewidywalna).
fn pattern(len: usize, seed: u8) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ u64::from(seed);
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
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
        let db = Db::open_with(&t.0, small_cache()).unwrap();
        for (i, &n) in sizes.iter().enumerate() {
            db.put(&[b'k', i as u8], &pattern(n, i as u8)).unwrap();
        }
        let stats = db.check_integrity().unwrap();
        assert_eq!(stats.overflow_pages, expected_pages);
        db.close().unwrap();
    }
    let db = Db::open_with(&t.0, small_cache()).unwrap();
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
        let db = Db::open(&t.0).unwrap();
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
    let db = Db::open(&t.0).unwrap();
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

/// Wartości podobne do prawdziwych danych: JSON z powtarzającymi się nazwami pól.
fn json_like(len: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed | 1);
    let mut out = Vec::with_capacity(len + 64);
    while out.len() < len {
        let id = rng.below(1_000_000);
        let name = rng.bytes(3, 12);
        out.extend_from_slice(format!("{{\"id\": {id}, \"name\": \"").as_bytes());
        out.extend_from_slice(&name);
        out.extend_from_slice(b"\", \"active\": true, \"tags\": [\"new\", \"customer\"]}, ");
    }
    out.truncate(len);
    out
}

/// Test modelowy kompresji: wartości ściśliwe, częściowo ściśliwe i losowe, w liściu i w łańcuchach,
/// także większe niż blok kompresji (256 KiB); co jakiś czas kompresja jest wyłączana.
#[test]
fn compressed_values_match_reference_model() {
    let t = TempPath::new("compress-model");
    let mut model = BTreeMap::new();
    let mut rng = Rng(0xC0FFEE);
    let options = |step: u64| small_cache().compression((step / 700) % 3 != 2);
    let mut db = Db::open_with(&t.0, options(0)).unwrap();
    for step in 0..3_500u64 {
        let key = format!("k{:03}", rng.below(120)).into_bytes();
        match rng.below(10) {
            0..=5 => {
                let len = match rng.below(4) {
                    0 => rng.below(4_000) as usize,
                    1 => rng.below(20_000) as usize,
                    2 => rng.below(70_000) as usize,
                    _ => 250_000 + rng.below(20_000) as usize,
                };
                let val = match rng.below(3) {
                    0 => json_like(len, rng.next()),
                    1 => pattern(len, rng.next() as u8),
                    _ => {
                        let mut v = json_like(len / 2, rng.next());
                        v.extend(pattern(len - len / 2, rng.next() as u8));
                        v
                    }
                };
                db.put(&key, &val).unwrap();
                model.insert(key, val);
            }
            6..=7 => assert_eq!(db.delete(&key).unwrap(), model.remove(&key).is_some()),
            _ => assert_eq!(db.get(&key).unwrap(), model.get(&key).cloned()),
        }
        if step % 700 == 699 {
            assert_eq!(db.check_integrity().unwrap().entries, model.len() as u64);
            db.close().unwrap();
            db = Db::open_with(&t.0, options(step + 1)).unwrap();
        }
    }
    let all = collect(db.iter());
    let expected: Vec<_> = model.into_iter().collect();
    assert_eq!(all, expected);
}

/// Kompresja zmniejsza plik, a wyłączona – działa jak przed formatem 8.
#[test]
fn compression_saves_space_and_can_be_disabled() {
    let mut sizes = Vec::new();
    for compression in [true, false] {
        let t = TempPath::new("compress-size");
        let db = Db::open_with(&t.0, fast().compression(compression)).unwrap();
        let mut tx = db.begin().unwrap();
        for i in 0u32..2_000 {
            tx.put(&i.to_be_bytes(), &json_like(2_000, u64::from(i))).unwrap();
        }
        // ściśliwa, ale za duża na liść: skompresowany łańcuch
        tx.put(b"big", &json_like(100_000, 7)).unwrap();
        // nieściśliwa: zwykły łańcuch
        tx.put(b"noise", &pattern(10_000, 1)).unwrap();
        tx.commit().unwrap();
        let stats = db.check_integrity().unwrap();
        let raw_chains = 100_000usize.div_ceil(OVERFLOW_CAP) + 10_000usize.div_ceil(OVERFLOW_CAP);
        if compression {
            // wartości 2 KB mieszczą się w liściu, łańcuch „big” jest kilka razy krótszy
            assert!((stats.overflow_pages as usize) < raw_chains / 2, "{stats:?}");
        } else {
            assert_eq!(stats.overflow_pages as usize, 2_000 + raw_chains, "{stats:?}");
        }
        assert_eq!(db.get(b"big").unwrap(), Some(json_like(100_000, 7)));
        assert_eq!(db.get(&7u32.to_be_bytes()).unwrap(), Some(json_like(2_000, 7)));
        db.close().unwrap();
        sizes.push(std::fs::metadata(&t.0).unwrap().len());
    }
    assert!(sizes[0] * 3 < sizes[1], "compressed {} vs plain {}", sizes[0], sizes[1]);
}

/// Przekłamane skompresowane dane (z poprawioną sumą kontrolną, czyli tak, jakby błąd powstał
/// przed jej policzeniem) nigdy nie wywołują paniki – co najwyżej `Error::Corruption`.
#[test]
fn corrupted_compressed_values_never_panic() {
    let t = TempPath::new("compress-corrupt");
    {
        let db = Db::open(&t.0).unwrap();
        let mut tx = db.begin().unwrap();
        for i in 0u32..40 {
            let len = if i % 4 == 0 { 30_000 } else { 1_500 + 100 * i as usize };
            tx.put(&i.to_be_bytes(), &json_like(len, u64::from(i))).unwrap();
        }
        tx.commit().unwrap();
        db.close().unwrap();
    }
    let original = std::fs::read(&t.0).unwrap();
    let pages = original.len() / PAGE_SIZE;
    let mut rng = Rng(0xBAD);
    let mut detected = 0;
    for _ in 0..300 {
        let mut bytes = original.clone();
        let page = 1 + rng.below(pages as u64 - 1) as usize;
        let buf = &mut bytes[page * PAGE_SIZE..(page + 1) * PAGE_SIZE];
        for _ in 0..1 + rng.below(4) {
            let at = 6 + rng.below((PAGE_SIZE - 6) as u64) as usize;
            buf[at] = rng.next() as u8;
        }
        let crc = crc32c::crc32c_append(crc32c::crc32c(&(page as u64).to_le_bytes()), &buf[4..]);
        buf[..4].copy_from_slice(&crc.to_le_bytes());
        std::fs::write(&t.0, &bytes).unwrap();
        let _ = std::fs::remove_file(t.wal());
        let Ok(db) = Db::open(&t.0) else { continue };
        let mut failed = false;
        for i in 0u32..40 {
            let r = db.get(&i.to_be_bytes());
            assert!(matches!(r, Ok(_) | Err(Error::Corruption(_))), "{r:?}");
            failed |= r.is_err();
        }
        for r in db.iter() {
            assert!(matches!(r, Ok(_) | Err(Error::Corruption(_))), "{r:?}");
            failed |= r.is_err();
        }
        let r = db.check_integrity();
        assert!(matches!(r, Ok(_) | Err(Error::Corruption(_))), "{r:?}");
        // sprawdzenie integralności wykrywa wszystko, na czym potknąłby się odczyt
        assert!(!failed || r.is_err(), "check_integrity missed a corruption");
        detected += usize::from(r.is_err());
    }
    assert!(detected > 100, "only {detected} corruptions detected");
}

#[test]
fn transactions_commit_rollback_and_drop() {
    let t = TempPath::new("tx");
    let db = Db::open(&t.0).unwrap();
    db.put(b"base", b"1").unwrap();

    // rollback: nic nie zostaje, a w trakcie transakcja widzi własne zmiany
    let mut tx = db.begin().unwrap();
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
        let mut tx = db.begin().unwrap();
        tx.put(b"dropped", b"x").unwrap();
    }
    assert_eq!(db.get(b"dropped").unwrap(), None);

    // błąd walidacji nie przerywa transakcji
    let mut tx = db.begin().unwrap();
    tx.put(b"c", b"3").unwrap();
    assert!(matches!(tx.put(&vec![0u8; MAX_KEY_SIZE + 1], b""), Err(Error::KeyTooLarge { .. })));
    tx.put(b"d", b"4").unwrap();
    tx.commit().unwrap();
    db.check_integrity().unwrap();
    db.close().unwrap();

    let db = Db::open(&t.0).unwrap();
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
        let mut tx = db.begin().unwrap();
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
    let db = Db::open(&t.0).unwrap();
    db.put(b"committed-1", b"a").unwrap();
    let mut tx = db.begin().unwrap();
    tx.put(b"committed-2", &pattern(10_000, 9)).unwrap();
    tx.commit().unwrap();
    assert!(std::fs::metadata(t.wal()).unwrap().len() > 32, "commits should be in the WAL");
    std::fs::copy(&t.0, &copy.0).unwrap();
    std::fs::copy(t.wal(), copy.wal()).unwrap();
    drop(db);

    let recovered = Db::open(&copy.0).unwrap();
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
    let db = Db::open(&t.0).unwrap();
    db.put(b"first", b"1").unwrap();
    // za ostatnią ramką jest zapas miejsca z samych zer
    let wal = std::fs::read(t.wal()).unwrap();
    let used = wal.iter().rposition(|&b| b != 0).unwrap() + 1;
    let after_first = 32 + (used - 32).next_multiple_of(40 + 4096); // nagłówek pliku i całe ramki
    assert!(wal.len() > after_first + 1_000_000, "no reserved space in the WAL");
    db.put(b"second", b"2").unwrap();
    std::fs::copy(&t.0, &copy.0).unwrap();
    let mut wal = std::fs::read(t.wal()).unwrap();
    drop(db);
    // przekłamanie bajtu w ramce drugiego commitu
    wal[after_first + 100] ^= 0xFF;
    std::fs::write(copy.wal(), &wal).unwrap();

    let db = Db::open(&copy.0).unwrap();
    assert_eq!(db.get(b"first").unwrap(), Some(b"1".to_vec()));
    assert_eq!(db.get(b"second").unwrap(), None);
    db.check_integrity().unwrap();
}

// ---------------------------------------------------------------- współbieżność (faza 4)

#[test]
fn db_is_shareable_between_threads() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Db>();
    fn assert_send<T: Send>() {}
    assert_send::<jadeite::Transaction<'static>>();
}

fn balance(v: &[u8]) -> i64 {
    i64::from_le_bytes(v.try_into().unwrap())
}

/// Przelewy między kontami z wielu wątków naraz, a równolegle czytelnicy sumują salda.
/// Każdy snapshot musi mieć tę samą sumę (brak „połowy przelewu”) i dawać te same wyniki
/// przy powtórnym odczycie; po wszystkim suma i integralność muszą się zgadzać.
#[test]
fn concurrent_transfers_keep_total_in_every_snapshot() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    const ACCOUNTS: u64 = 20;
    const TOTAL: i64 = ACCOUNTS as i64 * 1_000;

    let t = TempPath::new("bank");
    let db = Arc::new(Db::open_with(&t.0, fast().cache_pages(64)).unwrap());
    let mut tx = db.begin().unwrap();
    for a in 0..ACCOUNTS {
        tx.put(&a.to_be_bytes(), &1_000i64.to_le_bytes()).unwrap();
    }
    tx.commit().unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let writers: Vec<_> = (0..4u64)
        .map(|w| {
            let db = db.clone();
            std::thread::spawn(move || {
                let mut rng = Rng(w + 1);
                for i in 0..400 {
                    let (from, to) = (rng.below(ACCOUNTS), rng.below(ACCOUNTS));
                    let amount = rng.below(50) as i64;
                    let mut tx = db.begin().unwrap();
                    let a = balance(&tx.get(&from.to_be_bytes()).unwrap().unwrap());
                    tx.put(&from.to_be_bytes(), &(a - amount).to_le_bytes()).unwrap();
                    let b = balance(&tx.get(&to.to_be_bytes()).unwrap().unwrap());
                    tx.put(&to.to_be_bytes(), &(b + amount).to_le_bytes()).unwrap();
                    // przy okazji duże wartości: strony przepełnienia też muszą być spójne
                    if i % 50 == 0 {
                        tx.put(format!("blob-{w}").as_bytes(), &pattern(9_000, i as u8)).unwrap();
                    }
                    if rng.below(10) == 0 {
                        tx.rollback();
                    } else {
                        tx.commit().unwrap();
                    }
                    if i % 100 == 99 {
                        db.checkpoint().unwrap();
                    }
                }
            })
        })
        .collect();
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let (db, stop) = (db.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut snapshots = 0;
                while !stop.load(Ordering::Relaxed) || snapshots < 10 {
                    let r = db.read();
                    let sum: i64 = r.iter().filter(|e| e.as_ref().unwrap().0.len() == 8).map(|e| balance(&e.unwrap().1)).sum();
                    assert_eq!(sum, TOTAL, "snapshot saw a half-done transfer");
                    let again: i64 = (0..ACCOUNTS).map(|a| balance(&r.get(&a.to_be_bytes()).unwrap().unwrap())).sum();
                    assert_eq!(again, TOTAL, "repeated read in one snapshot differs");
                    snapshots += 1;
                }
                snapshots
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }
    stop.store(true, Ordering::Relaxed);
    for r in readers {
        assert!(r.join().unwrap() >= 10);
    }
    let sum: i64 = (0..ACCOUNTS).map(|a| balance(&db.get(&a.to_be_bytes()).unwrap().unwrap())).sum();
    assert_eq!(sum, TOTAL);
    db.check_integrity().unwrap();
}

/// Snapshot czytelnika nie widzi późniejszych commitów; checkpoint nie czyści WAL,
/// dopóki stary czytelnik żyje, a po jego zakończeniu – czyści.
#[test]
fn reader_snapshot_is_stable_and_blocks_wal_reset() {
    let t = TempPath::new("snapshot");
    let db = Db::open_with(&t.0, fast()).unwrap();
    db.put(b"k", b"old").unwrap();
    db.checkpoint().unwrap();

    let reader = db.read();
    for i in 0..300u32 {
        db.put(&i.to_be_bytes(), &[1u8; 200]).unwrap();
    }
    db.put(b"k", b"new").unwrap();
    db.checkpoint().unwrap();
    assert_eq!(reader.get(b"k").unwrap(), Some(b"old".to_vec()));
    assert_eq!(reader.iter().count(), 1, "reader sees only its snapshot");
    assert_eq!(db.get(b"k").unwrap(), Some(b"new".to_vec()));
    assert!(std::fs::metadata(t.wal()).unwrap().len() > 32, "WAL kept for the old reader");
    reader.check_integrity().unwrap();

    drop(reader);
    db.checkpoint().unwrap();
    assert_eq!(std::fs::metadata(t.wal()).unwrap().len(), 32, "WAL reset after the reader finished");
    assert_eq!(db.read().iter().count(), 301);
    db.check_integrity().unwrap();
}

#[test]
fn second_writer_waits_then_gets_busy() {
    use std::time::Duration;
    let t = TempPath::new("busy");
    let db = Db::open_with(&t.0, fast().busy_timeout(Duration::from_millis(100))).unwrap();
    let mut tx = db.begin().unwrap();
    tx.put(b"a", b"1").unwrap();
    std::thread::scope(|s| {
        let started = std::time::Instant::now();
        let other = s.spawn(|| db.begin().map(|_| ()));
        assert!(matches!(other.join().unwrap(), Err(Error::Busy)));
        assert!(started.elapsed() >= Duration::from_millis(100));
        // czytelnik w tym czasie nie czeka i nie widzi niezatwierdzonej zmiany
        assert_eq!(db.get(b"a").unwrap(), None);
    });
    tx.commit().unwrap();
    db.put(b"b", b"2").unwrap(); // pisarz wolny
    assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
}

/// Wiele wątków robi autocommit w trybie Full (fsync): wszystko trwałe po ponownym otwarciu.
#[test]
fn group_commit_from_many_threads_is_durable() {
    let t = TempPath::new("group");
    {
        let db = Db::open(&t.0).unwrap();
        std::thread::scope(|s| {
            for th in 0..8u32 {
                let db = &db;
                s.spawn(move || {
                    for i in 0..25u32 {
                        db.put(&[th.to_be_bytes(), i.to_be_bytes()].concat(), b"v").unwrap();
                    }
                });
            }
        });
    }
    let db = Db::open(&t.0).unwrap();
    assert_eq!(db.iter().count(), 8 * 25);
    db.check_integrity().unwrap();
}

fn with_password(p: &str) -> Options {
    small_cache().password(p)
}

#[test]
fn encrypted_database_hides_data_and_checks_password() {
    let t = TempPath::new("encrypted");
    let secret = b"bardzo-tajna-wartosc";
    let big = pattern(50_000, 3);
    let db = Db::open_with(&t.0, with_password("pierwsze")).unwrap();
    for i in 0..300u32 {
        db.put(&[b"tajny-klucz".as_slice(), &i.to_be_bytes()].concat(), secret).unwrap();
    }
    db.put(b"big", &big).unwrap();
    db.execute("CREATE TABLE tajna_tabela (id INT PRIMARY KEY, v TEXT)", &[]).unwrap();
    let hidden = || {
        for p in [&t.0, &t.wal()] {
            let file = std::fs::read(p).unwrap();
            for text in [secret.as_slice(), b"tajny-klucz", b"tajna_tabela", &big[100..120]] {
                assert!(!file.windows(text.len()).any(|w| w == text), "plain text in {p:?}");
            }
        }
    };
    hidden(); // dane są jeszcze częściowo w WAL
    db.check_integrity().unwrap();
    db.close().unwrap();
    hidden();

    let error = |o: Options| match Db::open_with(&t.0, o) {
        Err(e) => e.to_string(),
        Ok(_) => "ok".into(),
    };
    assert_eq!(error(small_cache()), Error::PasswordRequired.to_string());
    assert_eq!(error(with_password("")), Error::PasswordRequired.to_string());
    assert_eq!(error(with_password("drugie")), Error::WrongPassword.to_string());
    let db = Db::open_with(&t.0, with_password("pierwsze")).unwrap();
    assert!(matches!(db.change_password(""), Err(Error::PasswordRequired)));
    // stary blok klucza znika z pliku od razu, nawet gdy otwarty czytelnik wstrzymuje checkpoint
    let old = std::fs::read(&t.0).unwrap()[..8192].to_vec();
    let reader = db.read();
    db.put(b"after", b"0").unwrap();
    db.change_password("drugie").unwrap();
    let new = std::fs::read(&t.0).unwrap()[..8192].to_vec();
    assert!(old[..4096] != new[..4096] && old[4096..] != new[4096..]);
    assert_eq!(reader.get(b"after").unwrap(), None);
    drop(reader);
    db.put(b"after", b"1").unwrap();
    drop(db);
    assert_eq!(error(with_password("pierwsze")), Error::WrongPassword.to_string());

    // uszkodzona pierwsza kopia bloku klucza naprawia się z drugiej, a potem druga z pierwszej
    for at in [100, 4096 + 100] {
        let mut file = std::fs::read(&t.0).unwrap();
        file[at] ^= 1;
        std::fs::write(&t.0, &file).unwrap();
        let db = Db::open_with(&t.0, with_password("drugie")).unwrap();
        assert_eq!(db.get(b"big").unwrap().as_ref(), Some(&big));
        assert_eq!(db.get(b"after").unwrap(), Some(b"1".to_vec()));
        drop(db);
    }
    let file = std::fs::read(&t.0).unwrap();
    assert_eq!(file[..4096], file[4096..8192]);
    assert!(!format!("{:?}", with_password("drugie")).contains("drugie"));
}

#[test]
fn encrypted_pages_detect_tampering() {
    let t = TempPath::new("tamper");
    let db = Db::open_with(&t.0, with_password("x")).unwrap();
    for i in 0..500u32 {
        db.put(&i.to_be_bytes(), &[7; 100]).unwrap();
    }
    db.close().unwrap();
    let good = std::fs::read(&t.0).unwrap();
    let (start, len) = (8192, 4136);
    let pages = (good.len() - start) / len;
    assert!(pages > 5 && (good.len() - start).is_multiple_of(len));
    let check = |file: &[u8]| {
        std::fs::write(&t.0, file).unwrap();
        Db::open_with(&t.0, with_password("x")).and_then(|db| db.check_integrity().map(drop))
    };
    check(&good).unwrap();
    for (page, at) in [(0, 30), (1, 0), (2, 23), (3, 2000), (4, 4130)] {
        let mut bad = good.clone();
        bad[start + page * len + at] ^= 1;
        // odrzuca podpis, a nie dopiero suma kontrolna po odszyfrowaniu
        assert!(matches!(check(&bad), Err(Error::Corruption(m)) if m.contains("was modified")), "page {page}, byte {at}");
    }
    // dwie poprawne strony zamienione miejscami
    let mut bad = good.clone();
    let (a, b) = (start + 2 * len, start + 3 * len);
    bad[a..a + len].copy_from_slice(&good[b..b + len]);
    bad[b..b + len].copy_from_slice(&good[a..a + len]);
    assert!(matches!(check(&bad), Err(Error::Corruption(_))));
    // obcięty plik i obie kopie bloku klucza uszkodzone
    for cut in [good.len() - 1, start + 10, start, 5000, 4096, 100] {
        assert!(matches!(check(&good[..cut]), Err(Error::Corruption(_) | Error::Io(_))), "cut at {cut}");
    }
    let mut bad = good.clone();
    (bad[50], bad[4096 + 50]) = (!bad[50], !bad[4096 + 50]);
    assert!(matches!(check(&bad), Err(Error::Corruption(_))));
}

#[test]
fn plain_database_rejects_password_and_foreign_wal() {
    let t = TempPath::new("plain-pw");
    let db = Db::open_with(&t.0, small_cache()).unwrap();
    db.put(b"k", b"v").unwrap();
    assert!(matches!(db.change_password("x"), Err(Error::NotEncrypted)));
    db.close().unwrap();
    assert!(matches!(Db::open_with(&t.0, with_password("x")), Err(Error::NotEncrypted)));
    // WAL zaszyfrowanej bazy z niezapisanymi jeszcze transakcjami
    let other = TempPath::new("foreign-wal");
    let db = Db::open_with(&other.0, with_password("x")).unwrap();
    db.put(b"k", b"other").unwrap();
    std::fs::copy(other.wal(), t.wal()).unwrap();
    assert!(matches!(Db::open_with(&t.0, small_cache()), Err(Error::Corruption(_))));
    drop(db);
    std::fs::remove_file(t.wal()).unwrap();
    assert_eq!(Db::open(&t.0).unwrap().get(b"k").unwrap(), Some(b"v".to_vec()));
}

/// Kopia robiona w trakcie zapisów odpowiada stanowi po jednym z commitów: każda transakcja
/// dopisuje klucz `i` i ustawia licznik na `i`, więc w spójnej kopii jest dokładnie 0..=licznik.
#[test]
fn backup_is_a_consistent_snapshot_during_writes() {
    let t = TempPath::new("backup-live");
    let db = Db::open_with(&t.0, fast().cache_pages(64)).unwrap();
    db.put(b"count", &0u64.to_be_bytes()).unwrap();
    let copies: Vec<TempPath> = (0..6).map(|_| TempPath::new("backup-copy")).collect();
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut i = 0u64;
            while !stop.load(Ordering::Relaxed) {
                i += 1;
                let mut tx = db.begin().unwrap();
                tx.put(&i.to_be_bytes(), &pattern(50 + (i % 7) as usize * 700, i as u8)).unwrap();
                tx.put(b"count", &i.to_be_bytes()).unwrap();
                tx.commit().unwrap();
                if i.is_multiple_of(300) {
                    db.checkpoint().unwrap();
                }
            }
        });
        for c in &copies {
            std::thread::sleep(std::time::Duration::from_millis(20));
            db.backup_to(&c.0).unwrap();
        }
        stop.store(true, Ordering::Relaxed);
    });
    let mut counts = Vec::new();
    for c in &copies {
        let copy = Db::open(&c.0).unwrap();
        copy.check_integrity().unwrap();
        let n = u64::from_be_bytes(copy.get(b"count").unwrap().unwrap().try_into().unwrap());
        let keys: Vec<u64> = collect(copy.iter())
            .into_iter()
            .filter(|(k, _)| k.len() == 8)
            .map(|(k, v)| {
                let i = u64::from_be_bytes(k.try_into().unwrap());
                assert_eq!(v, pattern(50 + (i % 7) as usize * 700, i as u8));
                i
            })
            .collect();
        assert_eq!(keys, (1..=n).collect::<Vec<_>>());
        counts.push(n);
    }
    assert!(counts.windows(2).all(|w| w[0] <= w[1]) && counts[0] < counts[5], "{counts:?}");
}

/// Każda kombinacja: zwykła/zaszyfrowana baza × ta sama/bez/nowe szyfrowanie kopii.
#[test]
fn backup_can_keep_remove_or_change_encryption() {
    let marker = b"MARKER-visible-only-without-encryption";
    for source_password in [None, Some("źródło")] {
        let t = TempPath::new("backup-src");
        let options = || {
            let mut o = fast();
            o.password = source_password.map(Into::into);
            o
        };
        let db = Db::open_with(&t.0, options()).unwrap();
        db.execute("CREATE TABLE t (id INT PRIMARY KEY, v TEXT UNIQUE)", &[]).unwrap();
        let mut tx = db.begin().unwrap();
        for i in 1..=2000 {
            tx.execute("INSERT INTO t VALUES ($1, $2)", &[i.into(), format!("v{i}").into()]).unwrap();
        }
        tx.commit().unwrap();
        db.put(b"m", marker).unwrap();
        for (encryption, copy_password) in [
            (Encryption::Same, source_password),
            (Encryption::None, None),
            (Encryption::Password("kopia".into()), Some("kopia")),
        ] {
            let c = TempPath::new("backup-dst");
            db.backup_with(&c.0, BackupOptions::new().encryption(encryption.clone())).unwrap();
            let bytes = std::fs::read(&c.0).unwrap();
            let visible = bytes.windows(marker.len()).any(|w| w == marker);
            assert_eq!(visible, copy_password.is_none(), "{source_password:?} {encryption:?}");
            if let Some(p) = copy_password {
                assert!(matches!(Db::open(&c.0), Err(Error::PasswordRequired)));
                let wrong = fast().password(format!("{p}x"));
                assert!(matches!(Db::open_with(&c.0, wrong), Err(Error::WrongPassword)));
            } else {
                let with = fast().password("x");
                assert!(matches!(Db::open_with(&c.0, with), Err(Error::NotEncrypted)));
            }
            let mut co = fast();
            co.password = copy_password.map(Into::into);
            let copy = Db::open_with(&c.0, co).unwrap();
            copy.check_integrity().unwrap();
            assert_eq!(copy.get(b"m").unwrap(), Some(marker.to_vec()));
            let row = copy.query("SELECT count(*), max(id) FROM t WHERE v LIKE 'v1%'", &[]).unwrap().next().unwrap().unwrap();
            assert_eq!(format!("{:?} {:?}", row[0], row[1]), "BigInt(1111) Integer(1999)");
            let row = copy.query("SELECT id FROM t WHERE v = 'v1234'", &[]).unwrap().next().unwrap().unwrap();
            assert_eq!(format!("{:?}", row[0]), "Integer(1234)");
            // kopia jest zwykłą bazą: da się w niej pisać
            copy.execute("INSERT INTO t VALUES (5000, 'nowy')", &[]).unwrap();
            copy.close().unwrap();
        }
    }
}

/// Kopia nie nadpisuje istniejących plików, a pozostałość po przerwanej kopii jest zastępowana.
#[test]
fn backup_never_overwrites_existing_files() {
    let t = TempPath::new("backup-exists");
    let db = Db::open(&t.0).unwrap();
    db.put(b"k", b"v").unwrap();
    let c = TempPath::new("backup-target");
    std::fs::write(&c.0, b"precious").unwrap();
    let e = db.backup_to(&c.0).unwrap_err();
    assert!(matches!(&e, Error::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists), "{e:?}");
    assert_eq!(std::fs::read(&c.0).unwrap(), b"precious");
    std::fs::remove_file(&c.0).unwrap();
    std::fs::write(c.wal(), b"wal").unwrap();
    assert!(db.backup_to(&c.0).is_err());
    assert!(!c.0.exists());
    std::fs::remove_file(c.wal()).unwrap();
    // przerwana wcześniej kopia
    let mut partial = c.0.as_os_str().to_owned();
    partial.push("-partial");
    std::fs::write(&partial, vec![7u8; 100_000]).unwrap();
    db.backup_to(&c.0).unwrap();
    assert!(!std::path::Path::new(&partial).exists());
    assert_eq!(Db::open(&c.0).unwrap().get(b"k").unwrap(), Some(b"v".to_vec()));
}

/// Uszkodzona strona źródła przerywa kopię błędem – nie powstaje kopia z uszkodzeniem.
#[test]
fn backup_refuses_to_copy_corrupted_pages() {
    let t = TempPath::new("backup-corrupt");
    {
        let db = Db::open(&t.0).unwrap();
        let mut tx = db.begin().unwrap();
        for i in 0u32..5_000 {
            tx.put(&i.to_be_bytes(), b"payload").unwrap();
        }
        tx.commit().unwrap();
    }
    let mut bytes = std::fs::read(&t.0).unwrap();
    bytes[5 * PAGE_SIZE + 1000] ^= 0x01;
    std::fs::write(&t.0, &bytes).unwrap();
    let db = Db::open(&t.0).unwrap();
    let c = TempPath::new("backup-of-corrupt");
    match db.backup_to(&c.0) {
        Err(Error::Corruption(msg)) => assert!(msg.contains("page 5"), "{msg}"),
        other => panic!("expected corruption, got {other:?}"),
    }
    assert!(!c.0.exists());
    let mut partial = c.0.as_os_str().to_owned();
    partial.push("-partial");
    assert!(!std::path::Path::new(&partial).exists());
}

/// Kopia „jak źródło” po zmianie hasła otwiera się nowym hasłem, nie starym.
#[test]
fn backup_after_password_change_uses_new_password() {
    let t = TempPath::new("backup-repass");
    let db = Db::open_with(&t.0, fast().password("stare")).unwrap();
    db.put(b"k", b"v").unwrap();
    db.change_password("nowe").unwrap();
    let c = TempPath::new("backup-repass-copy");
    db.backup_to(&c.0).unwrap();
    let old = fast().password("stare");
    assert!(matches!(Db::open_with(&c.0, old), Err(Error::WrongPassword)));
    let copy = Db::open_with(&c.0, fast().password("nowe")).unwrap();
    assert_eq!(copy.get(b"k").unwrap(), Some(b"v".to_vec()));
}

/// Tymczasowy katalog usuwany po teście.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!("jadeite-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    fn segments(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().path()).collect();
        v.sort();
        v
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn kv(db: &Db) -> BTreeMap<Vec<u8>, Vec<u8>> {
    db.iter().map(|r| r.unwrap()).collect()
}

/// PITR (8e): kopia zapasowa + archiwum WAL odtwarzają dokładnie stan po wybranej transakcji, z chwili
/// albo z końca archiwum; dziura w archiwum i cel poza archiwum to błąd, nie cichy, niepełny wynik.
#[test]
fn point_in_time_recovery_matches_model() {
    for password in [None, Some("tajne")] {
        let dir = TempDir::new("archive");
        let path = TempPath::new("pitr");
        let options = || {
            let mut o = Options::new().cache_pages(16).sync(SyncMode::Normal).wal_archive(dir.0.clone());
            o.password = password.map(Into::into);
            o
        };
        let mut db = Db::open_with(&path.0, options()).unwrap();
        let mut rng = Rng(0x0008_E000 + u64::from(password.is_some()));
        let mut model = BTreeMap::new();
        let step = |db: &Db, model: &mut BTreeMap<Vec<u8>, Vec<u8>>, rng: &mut Rng| {
            let mut tx = db.begin().unwrap();
            for _ in 0..1 + rng.below(20) {
                let k = rng.bytes(1, 3);
                if rng.below(4) == 0 {
                    tx.delete(&k).unwrap();
                    model.remove(&k);
                } else {
                    // czasem duża wartość: łańcuch przepełnienia i wypychanie stron do WAL przed commitem
                    let v = if rng.below(10) == 0 { vec![rng.below(256) as u8; 30_000] } else { rng.bytes(1, 50) };
                    tx.put(&k, &v).unwrap();
                    model.insert(k, v);
                }
            }
            if rng.below(8) == 0 {
                drop(tx); // rollback – bez numeru
                *model = kv(db);
                return;
            }
            tx.commit().unwrap();
        };
        for _ in 0..20 {
            step(&db, &mut model, &mut rng);
        }
        let backup = TempPath::new("pitr-backup");
        db.backup_to(&backup.0).unwrap();
        let start = db.last_commit();
        assert_eq!(kv(&db), model);
        // stany po każdej transakcji (numer → zawartość) i chwile między nimi
        let mut states = vec![(start, model.clone())];
        let mut moments = Vec::new();
        for i in 0..120 {
            step(&db, &mut model, &mut rng);
            if db.last_commit() != states.last().unwrap().0 {
                states.push((db.last_commit(), model.clone()));
            }
            if i % 30 == 29 {
                std::thread::sleep(std::time::Duration::from_millis(3));
                moments.push((std::time::SystemTime::now(), states.len() - 1));
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
            match i % 25 {
                10 => db.checkpoint().unwrap(),
                20 => {
                    drop(db);
                    db = Db::open_with(&path.0, options()).unwrap();
                }
                _ => {}
            }
        }
        // numery bez przerw: każda zatwierdzona transakcja ze zmianą = +1
        assert!(states.windows(2).all(|w| w[1].0 == w[0].0 + 1), "{:?}", states.iter().map(|s| s.0).collect::<Vec<_>>());
        let last = db.last_commit();
        db.close().unwrap(); // ostatni checkpoint = ostatni segment
        assert!(dir.segments().len() >= 3, "{:?}", dir.segments());

        let restore = |until: jadeite::Until| {
            let target = TempPath::new("pitr-restored");
            let mut ro = jadeite::RestoreOptions::new(backup.0.clone(), dir.0.clone()).until(until);
            ro.password = password.map(Into::into);
            let r = jadeite::restore(&target.0, ro);
            (target, r)
        };
        let open = |p: &TempPath| {
            let mut o = Options::new();
            o.password = password.map(Into::into);
            Db::open_with(&p.0, o).unwrap()
        };
        for i in [0, 1, 2, states.len() / 2, states.len() - 2, states.len() - 1] {
            let (n, want) = &states[i];
            let (target, r) = restore(jadeite::Until::Commit(*n));
            let r = r.unwrap();
            assert_eq!((r.commit, r.applied), (*n, *n - start));
            let restored = open(&target);
            assert_eq!(kv(&restored), *want, "commit {n}");
            assert_eq!(restored.last_commit(), *n);
            restored.check_integrity().unwrap();
        }
        let (target, r) = restore(jadeite::Until::Latest);
        assert_eq!(r.unwrap().commit, last);
        assert_eq!(kv(&open(&target)), model);
        for (t, i) in &moments {
            let (target, r) = restore(jadeite::Until::Time(*t));
            if *i + 1 == states.len() {
                // po tej chwili nie ma już transakcji: nie wiadomo, czy archiwum jest kompletne (jak w PostgreSQL)
                assert!(matches!(r, Err(Error::Io(ref e)) if e.kind() == std::io::ErrorKind::NotFound), "{r:?}");
                continue;
            }
            assert_eq!(r.unwrap().commit, states[*i].0);
            assert_eq!(kv(&open(&target)), states[*i].1);
        }
        // cel poza archiwum, cel sprzed kopii
        let (_, r) = restore(jadeite::Until::Commit(last + 1));
        assert!(matches!(r, Err(Error::Io(ref e)) if e.kind() == std::io::ErrorKind::NotFound), "{r:?}");
        if start > 0 {
            assert!(restore(jadeite::Until::Commit(start - 1)).1.is_err());
        }
        // istniejący cel nie jest nadpisywany
        let mut ro = jadeite::RestoreOptions::new(backup.0.clone(), dir.0.clone()).until(jadeite::Until::Latest);
        ro.password = password.map(Into::into);
        let r = jadeite::restore(&path.0, ro);
        assert!(matches!(r, Err(Error::Io(ref e)) if e.kind() == std::io::ErrorKind::AlreadyExists), "{r:?}");
        // dziura w archiwum: brak środkowego segmentu
        let segments = dir.segments();
        let middle = &segments[segments.len() / 2];
        let saved = std::fs::read(middle).unwrap();
        std::fs::remove_file(middle).unwrap();
        let (_, r) = restore(jadeite::Until::Latest);
        assert!(matches!(r, Err(Error::Io(ref e)) if e.kind() == std::io::ErrorKind::NotFound && e.to_string().contains("missing")), "{r:?}");
        // uszkodzony segment
        let mut bad = saved.clone();
        let at = bad.len() - 100;
        bad[at] ^= 1;
        std::fs::write(middle, &bad).unwrap();
        let (_, r) = restore(jadeite::Until::Latest);
        assert!(matches!(r, Err(Error::Corruption(_))), "{r:?}");
        std::fs::write(middle, &saved).unwrap();
        // sprzątanie: segmenty całe sprzed nowej kopii znikają, odtwarzanie z niej dalej działa
        let db = open(&path);
        let backup2 = TempPath::new("pitr-backup2");
        db.backup_to(&backup2.0).unwrap();
        let removed = jadeite::prune_archive(&dir.0, &backup2.0, password.map(Into::into)).unwrap();
        assert!(removed >= 3, "{removed}");
        drop(db);
        let target = TempPath::new("pitr-after-prune");
        let mut ro = jadeite::RestoreOptions::new(backup2.0.clone(), dir.0.clone()).until(jadeite::Until::Latest);
        ro.password = password.map(Into::into);
        let r = jadeite::restore(&target.0, ro);
        assert_eq!(r.unwrap().commit, last);
        assert_eq!(kv(&open(&target)), model);
        // stara kopia nie ma już segmentów: „do końca archiwum” = sama kopia, a konkretny cel – błąd
        let (_, r) = restore(jadeite::Until::Latest);
        assert_eq!(r.unwrap().applied, 0);
        assert!(restore(jadeite::Until::Commit(start + 1)).1.is_err());
    }
}

/// Zła ścieżka archiwum to błąd już przy otwarciu, zanim powstanie albo zmieni się plik bazy.
#[test]
fn missing_wal_archive_directory_is_an_error_at_open() {
    let dir = TempDir::new("archive-check");
    let path = TempPath::new("archive-check");
    let missing = dir.0.join("missing");
    let open = |archive: &std::path::Path| Db::open_with(&path.0, Options::new().wal_archive(archive));
    let error = |archive: &std::path::Path| match open(archive) {
        Err(Error::Io(e)) => (e.kind(), e.to_string()),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("opened with {}", archive.display()),
    };
    let (kind, text) = error(&missing);
    assert_eq!(kind, std::io::ErrorKind::NotFound);
    assert_eq!(text, format!("WAL archive directory \"{}\" does not exist", missing.display()));
    assert!(!path.0.exists() && !missing.exists());
    let file = dir.0.join("file");
    std::fs::write(&file, b"x").unwrap();
    assert_eq!(error(&file).0, std::io::ErrorKind::NotADirectory);
    // istniejąca baza: nieudane otwarcie nie trzyma blokady i niczego nie zmienia
    Db::open(&path.0).unwrap().put(b"k", b"v").unwrap();
    let before = std::fs::read(&path.0).unwrap();
    assert_eq!(error(&missing).0, std::io::ErrorKind::NotFound);
    assert_eq!(std::fs::read(&path.0).unwrap(), before);
    std::fs::create_dir(&missing).unwrap();
    let db = open(&missing).unwrap();
    assert_eq!(db.get(b"k").unwrap(), Some(b"v".to_vec()));
    db.put(b"k", b"w").unwrap();
    db.close().unwrap();
    assert_eq!(std::fs::read_dir(&missing).unwrap().count(), 1);
}

/// Nazwane punkty przywracania z SQL (8e): `pg_create_restore_point` zwraca pozycję `X/Y`, a odtwarzanie do punktu
/// kończy się przed transakcją, która go utworzyła – także gdy ta transakcja została wycofana.
#[test]
fn restore_points_from_sql() {
    let dir = TempDir::new("points");
    let path = TempPath::new("points");
    let options = Options::new().sync(SyncMode::Normal).wal_archive(dir.0.clone());
    let db = Db::open_with(&path.0, options).unwrap();
    let ids = |db: &Db| -> Vec<i64> {
        db.query("SELECT id FROM t ORDER BY id", &[]).unwrap().map(|r| r.unwrap()[0].as_i64().unwrap()).collect()
    };
    let point = |name: &str| -> String {
        let mut rows = db.query("SELECT pg_create_restore_point($1)", &[jadeite::Value::Text(name.into())]).unwrap();
        rows.next().unwrap().unwrap()[0].to_string()
    };
    db.execute("CREATE TABLE t (id bigint PRIMARY KEY)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    let backup = TempPath::new("points-backup");
    db.backup_to(&backup.0).unwrap();
    db.execute("INSERT INTO t VALUES (2)", &[]).unwrap();
    // autocommit: punkt to osobna transakcja z następnym numerem
    let n = db.last_commit() + 1;
    assert_eq!(point("po_dwa"), format!("{:X}/{:X}", n >> 32, n & 0xFFFF_FFFF));
    assert_eq!(db.last_commit(), n);
    db.execute("INSERT INTO t VALUES (3)", &[]).unwrap();
    // w transakcji: punkt przed jej zmianami
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (4)", &[]).unwrap();
    let rows: Vec<_> = tx.query("SELECT pg_create_restore_point('w_tx'), pg_create_restore_point(NULL)", &[]).unwrap().collect();
    assert_eq!(rows[0].as_ref().unwrap()[1], jadeite::Value::Null);
    tx.commit().unwrap();
    // wycofana transakcja: zmiany znikają, punkt zostaje
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (5)", &[]).unwrap();
    tx.query("SELECT pg_create_restore_point('wycofany')", &[]).unwrap().for_each(|r| drop(r.unwrap()));
    tx.rollback();
    db.execute("INSERT INTO t VALUES (6)", &[]).unwrap();

    // błędy jak w PostgreSQL
    let code = |r: Result<jadeite::Rows, Error>| match r.map(|rows| rows.collect::<Result<Vec<_>, _>>()) {
        Err(Error::Sql(e)) | Ok(Err(Error::Sql(e))) => e.code.to_string(),
        other => panic!("{other:?}"),
    };
    assert_eq!(code(db.read().query("SELECT pg_create_restore_point('x')", &[])), "25006");
    assert_eq!(code(db.query(&format!("SELECT pg_create_restore_point('{}')", "a".repeat(64)), &[])), "22023");
    assert_eq!(code(db.query("INSERT INTO t VALUES (7) RETURNING pg_create_restore_point('x')", &[])), "0A000");
    point(&"a".repeat(63));
    db.close().unwrap();

    let restore = |name: &str| {
        let target = TempPath::new("points-restored");
        let r = jadeite::restore(&target.0, jadeite::RestoreOptions::new(backup.0.clone(), dir.0.clone()).until(jadeite::Until::Point(name.into())));
        (target, r)
    };
    for (name, want) in [("po_dwa", vec![1, 2]), ("w_tx", vec![1, 2, 3]), ("wycofany", vec![1, 2, 3, 4])] {
        let (target, r) = restore(name);
        r.unwrap();
        assert_eq!(ids(&Db::open(&target.0).unwrap()), want, "{name}");
    }
    assert!(matches!(restore("brak").1, Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound));
}

/// Baza w pamięci: losowe transakcje (z rollbackami, dużymi i skompresowanymi wartościami, małym cache
/// i checkpointami) porównane z modelem; na końcu kopia do pliku ma dokładnie tę samą zawartość.
#[test]
fn memory_database_matches_reference_model_and_backs_up_to_file() {
    let mut model = BTreeMap::new();
    let mut rng = Rng(0x3E30);
    let db = Db::memory_with(small_cache()).unwrap();
    for round in 0..300 {
        let mut next = model.clone();
        let mut tx = db.begin().unwrap();
        let ops = if rng.below(10) == 0 { 2_000 } else { 1 + rng.below(40) };
        for _ in 0..ops {
            let key = rng.bytes(1, 6);
            if rng.below(3) == 0 {
                assert_eq!(tx.delete(&key).unwrap(), next.remove(&key).is_some());
            } else {
                let val = match rng.below(40) {
                    0 => pattern(5_000, 3),
                    1 => json_like(3_000, rng.next()),
                    _ => rng.bytes(0, 100),
                };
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
            db.checkpoint().unwrap();
        }
        if round % 7 == 0 {
            let expected: Vec<_> = model.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            assert_eq!(collect(db.iter()), expected);
        }
    }
    let expected: Vec<_> = model.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let t = TempPath::new("memory-backup");
    db.backup_to(&t.0).unwrap();
    drop(db);
    let file = Db::open(&t.0).unwrap();
    assert_eq!(collect(file.iter()), expected);
    file.check_integrity().unwrap();
}

/// Dwie bazy w pamięci są od siebie niezależne, a dane znikają z `Db`.
#[test]
fn memory_databases_are_separate_and_temporary() {
    let a = Db::memory().unwrap();
    let b = Db::memory().unwrap();
    a.put(b"k", b"a").unwrap();
    assert_eq!(b.get(b"k").unwrap(), None);
    drop(a);
    assert_eq!(Db::memory().unwrap().get(b"k").unwrap(), None);
}

#[test]
fn memory_database_rejects_password_and_wal_archive() {
    for options in [
        Options::new().password("x"),
        Options::new().wal_archive(std::env::temp_dir()),
    ] {
        match Db::memory_with(options) {
            Err(Error::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput),
            other => panic!("expected InvalidInput, got {:?}", other.err()),
        }
    }
}

/// Przelewy z wielu wątków na bazie w pamięci: snapshoty spójne jak w pliku.
#[test]
fn memory_database_concurrent_transfers() {
    use std::sync::Arc;
    const ACCOUNTS: u64 = 10;
    let db = Arc::new(Db::memory_with(Options::new().cache_pages(32)).unwrap());
    for a in 0..ACCOUNTS {
        db.put(&a.to_be_bytes(), &100i64.to_le_bytes()).unwrap();
    }
    let workers: Vec<_> = (0..4u64)
        .map(|w| {
            let db = db.clone();
            std::thread::spawn(move || {
                let mut rng = Rng(w + 7);
                for i in 0..300 {
                    if w == 0 {
                        // czytelnik: suma w każdym snapshocie stała
                        let sum: i64 = db.read().iter().map(|e| balance(&e.unwrap().1)).sum();
                        assert_eq!(sum, ACCOUNTS as i64 * 100);
                        continue;
                    }
                    let (from, to) = (rng.below(ACCOUNTS), rng.below(ACCOUNTS));
                    let mut tx = db.begin().unwrap();
                    let a = balance(&tx.get(&from.to_be_bytes()).unwrap().unwrap());
                    tx.put(&from.to_be_bytes(), &(a - 1).to_le_bytes()).unwrap();
                    let b = balance(&tx.get(&to.to_be_bytes()).unwrap().unwrap());
                    tx.put(&to.to_be_bytes(), &(b + 1).to_le_bytes()).unwrap();
                    tx.commit().unwrap();
                    if i % 100 == 99 {
                        db.checkpoint().unwrap();
                    }
                }
            })
        })
        .collect();
    for w in workers {
        w.join().unwrap();
    }
    db.check_integrity().unwrap();
}

/// Savepointy na API klucz–wartość: losowe zmiany, zagnieżdżone savepointy, powroty i zwolnienia porównane
/// ze stosem modeli. Mały cache wypycha strony do WAL także między savepointami; po każdej transakcji integralność,
/// co jakiś czas ponowne otwarcie (odtworzenie z WAL po zamknięciu bez checkpointu nie dotyczy – `close` robi checkpoint).
#[test]
fn savepoints_match_reference_model() {
    type Model = BTreeMap<Vec<u8>, Vec<u8>>;
    let t = TempPath::new("savepoint-model");
    let mut model = Model::new();
    let mut rng = Rng(0x5A7E);
    let mut db = Db::open_with(&t.0, small_cache()).unwrap();
    for round in 0..200 {
        let mut tx = db.begin().unwrap();
        let mut current = model.clone();
        // stos: (nazwa, stan w chwili savepointu)
        let mut stack: Vec<(String, Model)> = Vec::new();
        for step in 0..1 + rng.below(60) {
            match rng.below(12) {
                0 => {
                    let name = format!("s{}", rng.below(4));
                    tx.savepoint(&name).unwrap();
                    stack.push((name, current.clone()));
                }
                1 if !stack.is_empty() => {
                    let name = stack[rng.below(stack.len() as u64) as usize].0.clone();
                    let i = stack.iter().rposition(|s| s.0 == name).unwrap();
                    tx.rollback_to(&name).unwrap();
                    current = stack[i].1.clone();
                    stack.truncate(i + 1);
                }
                2 if !stack.is_empty() => {
                    let name = stack[rng.below(stack.len() as u64) as usize].0.clone();
                    let i = stack.iter().rposition(|s| s.0 == name).unwrap();
                    tx.release(&name).unwrap();
                    stack.truncate(i);
                }
                3 => {
                    assert_eq!(tx.rollback_to("missing").unwrap_err().sqlstate(), "3B001");
                    if stack.is_empty() {
                        break; // bez savepointu błąd wycofał transakcję
                    }
                    // po błędzie transakcja czeka na ROLLBACK TO
                    assert!(matches!(tx.put(b"x", b"y"), Err(Error::TransactionAborted)));
                    let i = rng.below(stack.len() as u64) as usize;
                    let name = stack[i].0.clone();
                    let i = stack.iter().rposition(|s| s.0 == name).unwrap();
                    tx.rollback_to(&name).unwrap();
                    current = stack[i].1.clone();
                    stack.truncate(i + 1);
                }
                _ => {
                    let n = if rng.below(20) == 0 { 300 } else { 1 + rng.below(8) };
                    for _ in 0..n {
                        let key = rng.bytes(1, 6);
                        if rng.below(3) == 0 {
                            assert_eq!(tx.delete(&key).unwrap(), current.remove(&key).is_some());
                        } else {
                            let val = if rng.below(25) == 0 { pattern(6_000, step as u8) } else { rng.bytes(0, 80) };
                            tx.put(&key, &val).unwrap();
                            current.insert(key, val);
                        }
                    }
                }
            }
            if rng.below(8) == 0 {
                let expected: Vec<_> = current.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                assert_eq!(collect(tx.iter()), expected, "round {round}");
            }
        }
        if rng.below(5) == 0 || matches!(tx.get(b"probe"), Err(Error::TransactionAborted)) {
            tx.rollback();
            // przerwana transakcja (błąd bez savepointu) też się wycofuje
        } else {
            tx.commit().unwrap();
            model = current;
        }
        assert_eq!(db.check_integrity().unwrap().entries, model.len() as u64, "round {round}");
        let expected: Vec<_> = model.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        assert_eq!(collect(db.iter()), expected, "round {round}");
        if round % 40 == 39 {
            db.close().unwrap();
            db = Db::open_with(&t.0, small_cache()).unwrap();
        }
    }
}

/// `BACKUP TO` w SQL robi to samo co `backup_to`: też z bazy w pamięci, z parametrem i obok trwającego pisarza.
#[test]
fn backup_to_works_in_sql() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    let copies: Vec<TempPath> = (0..3).map(|_| TempPath::new("backup-sql")).collect();
    let quoted = format!("backup to '{}';", copies[0].0.display().to_string().replace('\'', "''"));
    // otwarty pisarz nie przeszkadza, a jego zmian kopia nie widzi
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (2)", &[]).unwrap();
    assert_eq!(db.execute(&quoted, &[]).unwrap(), 0);
    let name = |i: usize| [jadeite::Value::from(copies[i].0.to_str().unwrap())];
    assert_eq!(db.session().execute("BACKUP TO $1", &name(1)).unwrap(), 0);
    // w transakcji: 25001 i jak po każdym błędzie transakcja przerwana
    assert_eq!(tx.execute("BACKUP TO $1", &name(2)).unwrap_err().sqlstate(), "25001");
    assert_eq!(tx.execute("INSERT INTO t VALUES (3)", &[]).unwrap_err().sqlstate(), "25P02");
    drop(tx);
    assert!(!copies[2].0.exists());
    for c in &copies[..2] {
        let copy = Db::open(&c.0).unwrap();
        copy.check_integrity().unwrap();
        assert_eq!(copy.query("SELECT count(*) FROM t", &[]).unwrap().next().unwrap().unwrap()[0], 1i64.into());
    }
    let info = db.describe("BACKUP TO $1").unwrap();
    assert!(info.backup() && !info.writes && !info.returns_rows && info.params == 1, "{info:?}");
    let existing = db.execute(&quoted, &[]).unwrap_err();
    assert!(matches!(&existing, Error::Io(e) if e.kind() == std::io::ErrorKind::AlreadyExists), "{existing:?}");
    let missing = db.execute("BACKUP TO '/no/such/directory/x.jdt'", &[]).unwrap_err();
    assert!(missing.sqlstate() == "58030" && missing.to_string().contains("x.jdt"), "{missing}");
    for (sql, params, code) in [
        ("BACKUP TO $1", vec![jadeite::Value::Null], "22004"),
        ("BACKUP TO $1", vec![1.into()], "42804"),
        ("BACKUP TO ''", vec![], "22023"),
        ("BACKUP TO $1", vec![], "08P01"),
        ("BACKUP TO $2", vec!["x".into()], "08P01"),
        ("BACKUP", vec![], "42601"),
        ("BACKUP TO", vec![], "42601"),
        ("BACKUP TO plik", vec![], "42601"),
        ("BACKUP TO 'a' 'b' x", vec![], "42601"),
        ("BACKUP TO 'a' || 'b'", vec![], "42601"),
        ("EXPLAIN BACKUP TO 'a'", vec![], "42601"),
    ] {
        assert_eq!(db.execute(sql, &params).unwrap_err().sqlstate(), code, "{sql}");
        assert_eq!(db.session().execute(sql, &params).unwrap_err().sqlstate(), code, "{sql}");
    }
    assert_eq!(db.query(&quoted, &[]).err().unwrap().sqlstate(), "02000");
}

/// Wiele wątków robi kopię do tego samego pliku: udaje się dokładnie jednemu, a kopia jest cała.
#[test]
fn concurrent_backups_to_one_file_do_not_mix() {
    let db = Db::memory().unwrap();
    let mut tx = db.begin().unwrap();
    for i in 0u64..20_000 {
        tx.put(&i.to_be_bytes(), &pattern(100, i as u8)).unwrap();
    }
    tx.commit().unwrap();
    for _ in 0..5 {
        let c = TempPath::new("backup-race");
        let barrier = std::sync::Barrier::new(8);
        let done: usize = std::thread::scope(|s| {
            let tasks: Vec<_> = (0..8u64)
                .map(|n| {
                    let (db, c, barrier) = (&db, &c, &barrier);
                    s.spawn(move || {
                        barrier.wait();
                        db.put(&(1_000_000 + n).to_be_bytes(), b"x").unwrap();
                        match db.backup_to(&c.0) {
                            Ok(()) => 1,
                            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::AlreadyExists => 0,
                            Err(e) => panic!("{e}"),
                        }
                    })
                })
                .collect();
            tasks.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!(done, 1);
        Db::open(&c.0).unwrap().check_integrity().unwrap();
    }
}

/// Anulowana kopia niczego nie zostawia.
#[test]
fn cancelled_backup_leaves_no_file() {
    let db = Db::memory().unwrap();
    db.put(b"k", b"v").unwrap();
    let c = TempPath::new("backup-cancel");
    let sql = format!("BACKUP TO '{}'", c.0.display());
    let interrupt = std::sync::Arc::new(jadeite::Interrupt::default());
    interrupt.cancel();
    let e = interrupt.run(None, || db.execute(&sql, &[])).unwrap_err();
    assert_eq!(e.sqlstate(), "57014");
    let mut partial = c.0.as_os_str().to_owned();
    partial.push("-partial");
    assert!(!c.0.exists() && !std::path::Path::new(&partial).exists());
    interrupt.reset();
    interrupt.run(None, || db.execute(&sql, &[])).unwrap();
    assert!(c.0.exists());
}

#[test]
fn api_29a_surface() {
    use jadeite::{
        Array, BitString, Circle, DataType, Error, HalfVec, Interrupt, Line, Money, Password, Point, Rect, SparseVec, TimeTz, Value, Vector, Xml,
        collect_notices,
    };
    use std::error::Error as StdError;
    use std::str::FromStr;

    let db = Db::memory().unwrap();
    assert!(!db.is_encrypted());
    assert!(format!("{db:?}").contains("Db"));
    db.execute("CREATE TABLE items (id INT PRIMARY KEY, name TEXT)", &[]).unwrap();
    let s = db.session();
    assert!(format!("{s:?}").contains("Session"));
    assert_eq!(s.indexes().unwrap().len(), 1);
    assert!(format!("{:?}", db.read()).contains("ReadTransaction"));

    let row = db.query("SELECT id, name FROM items", &[]).unwrap();
    assert!(format!("{row:?}").contains("Rows"));
    db.execute("INSERT INTO items VALUES (1, 'ok')", &[]).unwrap();
    let r = db.query("SELECT id, name FROM items", &[]).unwrap().next().unwrap().unwrap();
    assert_eq!(r.len(), 2);
    assert!(!r.is_empty());

    let arr = Array::new(DataType::Integer, vec![1.into(), 2.into()]);
    assert_eq!(arr.len(), 2);

    let pw = Password::new("secret");
    assert_eq!(format!("{pw:?}"), "Password(***)");
    assert!(TimeTz::new(1_000_000, 3600).is_ok());
    assert!(TimeTz::new(-1, 0).is_err());

    let err = db.query("SELECT * FROM no_such_table", &[]).unwrap_err();
    assert!(matches!(err, Error::Sql(_)));
    assert!(err.source().is_some());
    assert!(err.source().unwrap().to_string().contains("42P01"));

    let v_f32: Value = 1.5_f32.into();
    assert_eq!(v_f32.data_type(), Some(DataType::Real));
    assert_eq!(Value::Null.data_type(), None);

    let _xml = Xml::from_str("<a/>").unwrap();
    let _bits = BitString::from_str("1010").unwrap();
    assert_eq!(Money::default().0, 0);
    let _money = Money::from_str("$12.34").unwrap();
    let _vec = Vector::from_str("[1,2,3]").unwrap();
    let _hvec = HalfVec::from_str("[1,2]").unwrap();
    let _svec = SparseVec::from_str("{1:2.5}/4").unwrap();

    let p = Point { x: 1.0, y: 2.0 };
    assert_eq!(p, Point { x: 1.0, y: 2.0 });
    assert_eq!(p.to_string(), "(1,2)");
    let rect = Rect { high: Point { x: 3.0, y: 4.0 }, low: p };
    assert_eq!(rect, Rect { high: Point { x: 3.0, y: 4.0 }, low: p });
    assert_eq!(rect.to_string(), "(3,4),(1,2)");
    let line = Line { a: 1.0, b: -1.0, c: 0.0 };
    assert_eq!(line, Line { a: 1.0, b: -1.0, c: 0.0 });
    assert_eq!(line.to_string(), "{1,-1,0}");
    let circle = Circle { center: p, radius: 5.0 };
    assert_eq!(circle, Circle { center: p, radius: 5.0 });
    assert_eq!(circle.to_string(), "<(1,2),5>");

    let (res, notices) = collect_notices(|| {
        db.execute("CREATE FUNCTION f_note() RETURNS INT LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'hi'; RETURN 7; END; $$", &[]).unwrap();
        db.query("SELECT f_note()", &[]).unwrap().next().unwrap().unwrap()[0].as_i64()
    });
    assert_eq!(res, Some(7));
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].message, "hi");

    let cancel = std::sync::Arc::new(Interrupt::default());
    cancel.reset();
    let out = cancel.run(None, || db.query("SELECT 42", &[]).unwrap().next().unwrap().unwrap()[0].as_i64());
    assert_eq!(out, Some(42));
}
