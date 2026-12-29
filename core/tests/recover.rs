//! Testy integracyjne odzyskiwania uszkodzonych plików `.jdt` (`jadeite::recover`, krok `29d`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::{Db, Encryption, Options, RecoverOptions, Value, recover};

fn temp(name: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("jadeite-recover-{}-{name}-{n}.jdt", std::process::id()))
}

fn cleanup(p: &Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(format!("{}-wal", p.display()));
    let _ = std::fs::remove_file(format!("{}-partial", p.display()));
    let _ = std::fs::remove_file(format!("{}-partial-wal", p.display()));
}

fn page_type(bytes: &[u8], page: usize) -> u8 {
    bytes[page * 4096 + 4]
}

fn corrupt_page(bytes: &mut [u8], page: usize) {
    let off = page * 4096 + 100;
    bytes[off] ^= 0xFF;
}

fn find_pages(bytes: &[u8], kind: u8) -> Vec<usize> {
    (1..bytes.len() / 4096).filter(|&p| page_type(bytes, p) == kind).collect()
}

fn seal(bytes: &mut [u8], page: usize) {
    let buf = &mut bytes[page * 4096..(page + 1) * 4096];
    let seed = crc32c::crc32c(&(page as u64).to_le_bytes());
    let crc = crc32c::crc32c_append(seed, &buf[4..]);
    buf[..4].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn healthy_database_recovers_all_objects_and_data() {
    let src = temp("healthy-src");
    let dst = temp("healthy-dst");
    cleanup(&src);
    cleanup(&dst);
    {
        let db = Db::open(&src).unwrap();
        db.execute("CREATE SCHEMA app", &[]).unwrap();
        db.execute("CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')", &[]).unwrap();
        db.execute("CREATE DOMAIN posint AS INT CHECK (VALUE > 0)", &[]).unwrap();
        db.execute("CREATE SEQUENCE seq START 100", &[]).unwrap();
        let _ = db.query("SELECT nextval('seq')", &[]).unwrap().next().unwrap().unwrap();
        let _ = db.query("SELECT nextval('seq')", &[]).unwrap().next().unwrap().unwrap();
        db.execute(
            "CREATE TABLE app.items (
                id INT PRIMARY KEY,
                name TEXT NOT NULL UNIQUE,
                m mood DEFAULT 'ok',
                qty posint DEFAULT 1,
                body TEXT,
                tags TEXT[],
                vec vector(3)
            )",
            &[],
        )
        .unwrap();
        db.execute("CREATE INDEX items_v ON app.items USING gin (to_tsvector('simple', body))", &[]).unwrap();
        db.execute("CREATE INDEX items_tags ON app.items USING gin (tags)", &[]).unwrap();
        db.execute("CREATE INDEX items_vec ON app.items USING hnsw (vec vector_l2_ops) WITH (m = 4, ef_construction = 8)", &[]).unwrap();
        db.execute("CREATE VIEW app.item_names AS SELECT id, name FROM app.items", &[]).unwrap();
        for i in 1..=50i32 {
            db.execute(
                "INSERT INTO app.items VALUES ($1, $2, 'happy', $1, $3, ARRAY['shared', 'g' || ($1 % 3)], $4::vector)",
                &[
                    Value::Integer(i),
                    Value::Text(format!("item-{i}")),
                    Value::Text(format!("alpha beta word{i}")),
                    Value::Text(format!("[{},{},{}]", i % 5, i % 3, i)),
                ],
            )
            .unwrap();
        }
        db.put(b"kv:1", b"val1").unwrap();
        db.put(b"kv:big", &vec![b'B'; 12_000]).unwrap();
        db.close().unwrap();
    }

    let r = recover(&src, &dst, RecoverOptions::new()).unwrap();
    assert_eq!(r.tables, 1);
    assert_eq!(r.rows, 50);
    assert_eq!(r.rows_skipped, 0);
    assert_eq!(r.kv_entries, 2);
    assert_eq!(r.kv_skipped, 0);
    assert_eq!(r.damaged_pages, 0);

    let db = Db::open(&dst).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(db.get(b"kv:1").unwrap().as_deref(), Some(b"val1".as_slice()));
    assert_eq!(db.get(b"kv:big").unwrap().unwrap().len(), 12_000);
    assert_eq!(db.query("SELECT count(*) FROM app.items", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(50));
    assert_eq!(db.query("SELECT count(*) FROM app.items WHERE to_tsvector('simple', body) @@ to_tsquery('simple', 'alpha')", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(50));
    assert_eq!(db.query("SELECT count(*) FROM app.items WHERE tags @> ARRAY['shared']", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(50));
    assert_eq!(db.query("SELECT count(*) FROM app.item_names", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(50));
    assert_eq!(db.query("SELECT nextval('seq')", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(102));
    db.close().unwrap();
    cleanup(&src);
    cleanup(&dst);
}

#[test]
fn corrupted_secondary_indexes_lose_zero_rows() {
    let src = temp("bad-idx-src");
    let dst = temp("bad-idx-dst");
    cleanup(&src);
    cleanup(&dst);
    {
        let db = Db::open(&src).unwrap();
        db.execute("CREATE TABLE docs (id INT PRIMARY KEY, title TEXT, tags TEXT[], v vector(4))", &[]).unwrap();
        db.execute("CREATE INDEX docs_title ON docs (title)", &[]).unwrap();
        db.execute("CREATE INDEX docs_tags ON docs USING gin (tags)", &[]).unwrap();
        db.execute("CREATE INDEX docs_v ON docs USING hnsw (v vector_l2_ops) WITH (m = 4, ef_construction = 8)", &[]).unwrap();
        for i in 1..=100i32 {
            db.execute(
                "INSERT INTO docs VALUES ($1, 't' || $1, ARRAY['common', 'k' || ($1 % 4)], $2::vector)",
                &[Value::Integer(i), Value::Text(format!("[{},{},{},{}]", i % 7, i % 5, i % 3, i))],
            )
            .unwrap();
        }
        db.close().unwrap();
    }
    let mut bytes = std::fs::read(&src).unwrap();
    let hnsw_pages = find_pages(&bytes, 7); // HnswMeta
    assert!(!hnsw_pages.is_empty());
    for p in hnsw_pages {
        corrupt_page(&mut bytes, p);
    }
    let hnsw_nodes = find_pages(&bytes, 8);
    if let Some(&p) = hnsw_nodes.first() {
        corrupt_page(&mut bytes, p);
    }
    std::fs::write(&src, &bytes).unwrap();

    let r = recover(&src, &dst, RecoverOptions::new()).unwrap();
    assert_eq!(r.rows, 100);
    assert_eq!(r.rows_skipped, 0);

    let db = Db::open(&dst).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(db.query("SELECT count(*) FROM docs WHERE title = 't42'", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(1));
    assert_eq!(db.query("SELECT count(*) FROM docs WHERE tags @> ARRAY['common']", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(100));
    assert_eq!(db.query("SELECT count(*) FROM (SELECT id FROM docs ORDER BY v <-> '[1,2,3,4]' LIMIT 5) q", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(5));
    db.close().unwrap();
    cleanup(&src);
    cleanup(&dst);
}

#[test]
fn corrupted_table_leaf_and_overflow_salvage_rest() {
    let src = temp("bad-leaf-src");
    let dst = temp("bad-leaf-dst");
    cleanup(&src);
    cleanup(&dst);
    {
        let db = Db::open(&src).unwrap();
        db.execute("CREATE TABLE big (id INT PRIMARY KEY, data TEXT)", &[]).unwrap();
        db.execute("CREATE TABLE other (id INT PRIMARY KEY, v TEXT)", &[]).unwrap();
        for i in 1..=10i32 {
            // Nieściśliwe dane pseudolosowe -> pewne strony overflow.
            let mut x = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let s: String = (0..12_000).map(|_| {
                x ^= x >> 12;
                x ^= x << 25;
                x ^= x >> 27;
                (b'a' + (x.wrapping_mul(0x2545_F491_4F6C_DD1D) % 26) as u8) as char
            }).collect();
            db.execute("INSERT INTO big VALUES ($1, $2)", &[Value::Integer(i), Value::Text(s)]).unwrap();
        }
        for i in 1..=20i32 {
            db.execute("INSERT INTO other VALUES ($1, 'ok')", &[Value::Integer(i)]).unwrap();
        }
        db.close().unwrap();
    }
    let mut bytes = std::fs::read(&src).unwrap();
    let overflows = find_pages(&bytes, 5); // PageType::Overflow
    assert!(!overflows.is_empty());
    corrupt_page(&mut bytes, overflows[0]);
    std::fs::write(&src, &bytes).unwrap();

    let r = recover(&src, &dst, RecoverOptions::new()).unwrap();
    assert_eq!(r.rows_skipped, 1);
    assert_eq!(r.rows, 29);
    assert!(r.damaged_pages >= 1);

    let db = Db::open(&dst).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(db.query("SELECT count(*) FROM big", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(9));
    assert_eq!(db.query("SELECT count(*) FROM other", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(20));
    db.close().unwrap();
    cleanup(&src);
    cleanup(&dst);
}

#[test]
fn destroyed_header_and_catalog_internal_recover_via_fallback_scan() {
    let src = temp("bad-hdr-src");
    let dst = temp("bad-hdr-dst");
    cleanup(&src);
    cleanup(&dst);
    {
        let db = Db::open(&src).unwrap();
        for t in 0..40 {
            db.execute(&format!("CREATE TABLE tbl_{t} (id INT PRIMARY KEY, body TEXT)"), &[]).unwrap();
            db.execute(&format!("CREATE INDEX tbl_{t}_body ON tbl_{t} (body)"), &[]).unwrap();
            db.execute(&format!("INSERT INTO tbl_{t} VALUES (1, 'a'), (2, 'b')"), &[]).unwrap();
        }
        db.close().unwrap();
    }

    // Przypadek 1: całkowicie wyzerowana strona 0 (nagłówek).
    let mut bytes = std::fs::read(&src).unwrap();
    let original = bytes.clone();
    bytes[..4096].fill(0);
    std::fs::write(&src, &bytes).unwrap();

    let r = recover(&src, &dst, RecoverOptions::new()).unwrap();
    assert_eq!(r.tables, 40);
    assert_eq!(r.rows, 80);
    assert!(r.damaged_pages >= 1);
    assert!(r.warnings.iter().any(|w| w.contains("fallback catalog scan")));
    let db = Db::open(&dst).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(db.query("SELECT count(*) FROM tbl_39", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(2));
    db.close().unwrap();
    cleanup(&dst);

    // Przypadek 2: zniszczony korzeń katalogu (wewnętrzny węzeł B+drzewa katalogu).
    let cat_root = u64::from_le_bytes(original[56..64].try_into().unwrap()) as usize;
    let mut bad_cat = original;
    corrupt_page(&mut bad_cat, cat_root);
    std::fs::write(&src, &bad_cat).unwrap();
    let r2 = recover(&src, &dst, RecoverOptions::new()).unwrap();
    assert!(r2.tables >= 30, "expected fallback scan to salvage catalog tables, got {}", r2.tables);
    let db = Db::open(&dst).unwrap();
    db.check_integrity().unwrap();
    db.close().unwrap();
    cleanup(&src);
    cleanup(&dst);
}

#[test]
fn corrupted_wal_replays_valid_prefix() {
    let src = temp("wal-src");
    let dst = temp("wal-dst");
    cleanup(&src);
    cleanup(&dst);
    {
        let db = Db::open(&src).unwrap();
        db.execute("CREATE TABLE t (id INT PRIMARY KEY, v TEXT)", &[]).unwrap();
        db.execute("INSERT INTO t VALUES (1, 'one'), (2, 'two')", &[]).unwrap();
        // Bez close()/checkpoint(), żeby transakcje siedziały w WAL-u.
        std::mem::forget(db);
    }
    let wal_file = PathBuf::from(format!("{}-wal", src.display()));
    assert!(wal_file.exists());
    let mut wal_bytes = std::fs::read(&wal_file).unwrap();
    // Nadpisz pierwszą pustą ramkę tuż za ostatnią zapisaną ramką WAL (przed zerowym zapasem RESERVE_MIN).
    let frame_size = 40 + 4096;
    let mut pos = 32usize;
    while pos + frame_size <= wal_bytes.len() && wal_bytes[pos..pos + frame_size].iter().any(|&b| b != 0) {
        pos += frame_size;
    }
    if pos + 64 <= wal_bytes.len() {
        wal_bytes[pos..pos + 64].fill(0xDE);
    } else {
        wal_bytes.extend_from_slice(&vec![0xDE; frame_size]);
    }
    std::fs::write(&wal_file, &wal_bytes).unwrap();

    let r = recover(&src, &dst, RecoverOptions::new()).unwrap();
    assert_eq!(r.rows, 2);
    assert!(r.warnings.iter().any(|w| w.contains("WAL")));
    let db = Db::open(&dst).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(db.query("SELECT count(*) FROM t", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(2));
    db.close().unwrap();
    cleanup(&src);
    cleanup(&dst);
}

#[test]
fn encrypted_recovery_modes_and_backup_key_block() {
    let src = temp("enc-src");
    let same = temp("enc-same");
    let plain = temp("enc-plain");
    let rekey = temp("enc-rekey");
    for p in [&src, &same, &plain, &rekey] {
        cleanup(p);
    }
    {
        let db = Db::open_with(&src, Options::new().password("pw1")).unwrap();
        db.execute("CREATE TABLE s (id INT PRIMARY KEY, secret TEXT)", &[]).unwrap();
        db.execute("INSERT INTO s VALUES (1, 'TOP_SECRET_DATA')", &[]).unwrap();
        db.close().unwrap();
    }

    // Złe hasło -> błąd.
    assert!(recover(&src, &same, RecoverOptions::new().password("wrong")).is_err());
    assert!(!same.exists());

    // Uszkodzenie pierwszej kopii bloku klucza -> druga kopia pozwala odzyskać.
    let mut bytes = std::fs::read(&src).unwrap();
    bytes[0..4096].fill(0xAA);
    std::fs::write(&src, &bytes).unwrap();

    // Encryption::Same
    let r = recover(&src, &same, RecoverOptions::new().password("pw1")).unwrap();
    assert_eq!(r.rows, 1);
    let db = Db::open_with(&same, Options::new().password("pw1")).unwrap();
    assert!(db.is_encrypted());
    db.check_integrity().unwrap();
    db.close().unwrap();

    // Encryption::None
    recover(&src, &plain, RecoverOptions::new().password("pw1").encryption(Encryption::None)).unwrap();
    let db = Db::open(&plain).unwrap();
    assert!(!db.is_encrypted());
    assert_eq!(db.query("SELECT count(*) FROM s", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(1));
    db.close().unwrap();

    // Encryption::Password("pw2")
    recover(&src, &rekey, RecoverOptions::new().password("pw1").encryption(Encryption::Password("pw2".into()))).unwrap();
    let db = Db::open_with(&rekey, Options::new().password("pw2")).unwrap();
    assert!(db.is_encrypted());
    db.check_integrity().unwrap();
    db.close().unwrap();

    for p in [&src, &same, &plain, &rekey] {
        cleanup(p);
    }
}

#[test]
fn broken_foreign_key_marks_not_valid_and_keeps_child_rows() {
    let src = temp("fk-src");
    let dst = temp("fk-dst");
    cleanup(&src);
    cleanup(&dst);
    {
        let db = Db::open(&src).unwrap();
        db.execute("CREATE TABLE parent (id INT PRIMARY KEY, pad TEXT)", &[]).unwrap();
        db.execute("CREATE TABLE child (id INT PRIMARY KEY, pid INT REFERENCES parent(id))", &[]).unwrap();
        db.execute("INSERT INTO parent SELECT g, repeat('p', 400) FROM generate_series(1, 200) g", &[]).unwrap();
        db.execute("INSERT INTO child SELECT g, g FROM generate_series(1, 200) g", &[]).unwrap();
        db.close().unwrap();
    }
    let mut bytes = std::fs::read(&src).unwrap();
    // Znajdź liść należący do tabeli parent (zawiera dużo bajtów 'p').
    let parent_leaf = (1..bytes.len() / 4096)
        .find(|&p| page_type(&bytes, p) == 2 && bytes[p * 4096..(p + 1) * 4096].iter().filter(|&&b| b == b'p').count() > 200)
        .expect("parent leaf");
    corrupt_page(&mut bytes, parent_leaf);
    std::fs::write(&src, &bytes).unwrap();

    let r = recover(&src, &dst, RecoverOptions::new()).unwrap();
    assert!(r.warnings.iter().any(|w| w.contains("NOT VALID")));
    let db = Db::open(&dst).unwrap();
    db.check_integrity().unwrap();
    // Wszystkie 200 wierszy dziecka ocalało!
    assert_eq!(db.query("SELECT count(*) FROM child", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(200));
    let parent_left = db.query("SELECT count(*) FROM parent", &[]).unwrap().next().unwrap().unwrap()[0].as_i64().unwrap();
    assert!(parent_left < 200 && parent_left > 0);
    db.close().unwrap();
    cleanup(&src);
    cleanup(&dst);
}

#[test]
fn refuses_existing_target_and_preserves_source() {
    let src = temp("refuse-src");
    let dst = temp("refuse-dst");
    cleanup(&src);
    cleanup(&dst);
    let db = Db::open(&src).unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[]).unwrap();
    db.close().unwrap();
    let src_bytes = std::fs::read(&src).unwrap();
    std::fs::write(&dst, b"existing").unwrap();

    assert!(recover(&src, &dst, RecoverOptions::new()).is_err());
    assert_eq!(std::fs::read(&dst).unwrap(), b"existing");
    assert_eq!(std::fs::read(&src).unwrap(), src_bytes);
    assert!(!PathBuf::from(format!("{}-partial", dst.display())).exists());
    cleanup(&src);
    cleanup(&dst);
}

#[test]
fn random_corrupted_pages_always_produce_valid_db_or_clean_error() {
    let base = temp("rand-base");
    cleanup(&base);
    {
        let db = Db::open(&base).unwrap();
        db.execute("CREATE TABLE a (id INT PRIMARY KEY, s TEXT, n INT)", &[]).unwrap();
        db.execute("CREATE INDEX a_s ON a (s)", &[]).unwrap();
        db.execute("CREATE INDEX a_gin ON a USING gin (to_tsvector('simple', s))", &[]).unwrap();
        db.execute("CREATE TABLE b (id INT PRIMARY KEY, aid INT REFERENCES a(id), v TEXT)", &[]).unwrap();
        for i in 1..=120i32 {
            db.execute("INSERT INTO a VALUES ($1, $2, $3)", &[Value::Integer(i), Value::Text(format!("row {i} alpha")), Value::Integer(i * 3)]).unwrap();
            db.execute("INSERT INTO b VALUES ($1, $1, $2)", &[Value::Integer(i), Value::Text(format!("child {i}"))]).unwrap();
        }
        db.put(b"k1", b"v1").unwrap();
        db.close().unwrap();
    }
    let original = std::fs::read(&base).unwrap();
    cleanup(&base);

    let rounds: u64 = std::env::var("JADEITE_RECOVER_ROUNDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(if cfg!(debug_assertions) { 25 } else { 100 });
    let mut state = 0x29D0_2026_1229_0001u64;
    let mut next = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };
    let pages = original.len() / 4096;
    for round in 0..rounds {
        let mut bytes = original.clone();
        let count = 1 + (next() as usize % 3);
        for _ in 0..count {
            let p = next() as usize % pages;
            if next() % 3 == 0 {
                // Uszkodzenie z poprawnym CRC (dociera głęboko do dekoderów).
                let off = p * 4096 + 8 + (next() as usize % 120);
                bytes[off] ^= 0xFF;
                seal(&mut bytes, p);
            } else {
                corrupt_page(&mut bytes, p);
            }
        }
        let src = temp(&format!("r-src-{round}"));
        let dst = temp(&format!("r-dst-{round}"));
        cleanup(&src);
        cleanup(&dst);
        std::fs::write(&src, &bytes).unwrap();
        if let Ok(_stats) = recover(&src, &dst, RecoverOptions::new()) {
            let db = Db::open(&dst).unwrap_or_else(|e| panic!("round {round}: recovered db failed to open: {e}"));
            db.check_integrity().unwrap_or_else(|e| panic!("round {round}: recovered db failed check_integrity: {e}"));
            db.close().unwrap();
        }
        cleanup(&src);
        cleanup(&dst);
    }
}
