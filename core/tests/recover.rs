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

#[test]
fn recovers_complex_schema_with_extensions_operators_ranges_partitions_inheritance_rls_and_matviews() {
    let src = temp("complex-src");
    let dst = temp("complex-dst");
    cleanup(&src);
    cleanup(&dst);
    {
        let db = Db::open(&src).unwrap();
        db.execute("CREATE SCHEMA app", &[]).unwrap();
        db.execute("CREATE EXTENSION pg_trgm", &[]).unwrap();
        db.execute("CREATE EXTENSION hstore", &[]).unwrap();
        db.execute("CREATE EXTENSION ltree", &[]).unwrap();
        db.execute("CREATE FUNCTION app.eq_int(int, int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT $1 = $2'", &[]).unwrap();
        db.execute("CREATE OPERATOR app.=== (LEFTARG = int, RIGHTARG = int, FUNCTION = app.eq_int, COMMUTATOR = OPERATOR(app.===))", &[]).unwrap();
        db.execute("CREATE TYPE app.r1 AS RANGE (subtype = int)", &[]).unwrap();
        db.execute("CREATE TYPE app.r2 AS RANGE (subtype = bigint)", &[]).unwrap();
        db.execute("CREATE FUNCTION app.bucket(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT abs(x) % 2'", &[]).unwrap();
        db.execute("CREATE TABLE app.part (id int, k int, v text) PARTITION BY LIST (app.bucket(k))", &[]).unwrap();
        db.execute("CREATE TABLE app.part_0 PARTITION OF app.part FOR VALUES IN (0)", &[]).unwrap();
        db.execute("CREATE TABLE app.part_1 PARTITION OF app.part FOR VALUES IN (1)", &[]).unwrap();
        db.execute("INSERT INTO app.part VALUES (1, 0, 'a'), (2, 1, 'b'), (3, 2, 'c'), (4, 3, 'd'), (5, 4, 'e'), (6, 5, 'f')", &[]).unwrap();
        db.execute("CREATE TABLE app.base (id int, note text CHECK (id > 0))", &[]).unwrap();
        db.execute("CREATE TABLE app.sub (extra int) INHERITS (app.base)", &[]).unwrap();
        db.execute("INSERT INTO app.base VALUES (1, 'root')", &[]).unwrap();
        db.execute("INSERT INTO app.sub VALUES (2, 'child', 42)", &[]).unwrap();
        db.execute("CREATE TABLE app.ext_tbl (id int PRIMARY KEY, body text, kv hstore, path ltree)", &[]).unwrap();
        db.execute("CREATE INDEX ext_trgm ON app.ext_tbl USING gin (body gin_trgm_ops)", &[]).unwrap();
        db.execute("CREATE INDEX ext_hs ON app.ext_tbl USING gin (kv gin_hstore_ops)", &[]).unwrap();
        db.execute("CREATE INDEX ext_lt ON app.ext_tbl USING gist (path)", &[]).unwrap();
        db.execute("INSERT INTO app.ext_tbl VALUES (1, 'jadeite database', 'a=>1,b=>2'::hstore, 'root.child'::ltree)", &[]).unwrap();
        db.execute("CREATE TABLE app.secret (id int, owner text)", &[]).unwrap();
        db.execute("ALTER TABLE app.secret ENABLE ROW LEVEL SECURITY", &[]).unwrap();
        db.execute("CREATE POLICY p_own ON app.secret USING (owner = 'alice')", &[]).unwrap();
        db.execute("INSERT INTO app.secret VALUES (1, 'alice'), (2, 'bob')", &[]).unwrap();
        db.execute("CREATE MATERIALIZED VIEW app.mv AS SELECT id, v FROM app.part", &[]).unwrap();
        db.close().unwrap();
    }

    let r = recover(&src, &dst, RecoverOptions::new()).unwrap();
    assert!(r.warnings.is_empty(), "expected clean recovery without warnings, got: {:?}", r.warnings);
    assert_eq!(r.rows, 17); // 6 part + 1 base + 1 sub + 1 ext_tbl + 2 secret + 6 mv

    let db = Db::open(&dst).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(db.query("SELECT count(*) FROM app.part", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(6));
    assert_eq!(db.query("SELECT count(*) FROM app.base", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(2));
    assert_eq!(db.query("SELECT count(*) FROM app.mv", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(6));
    assert_eq!(db.query("SELECT 5 OPERATOR(app.===) 5", &[]).unwrap().next().unwrap().unwrap()[0].as_bool(), Some(true));
    assert_eq!(db.query("SELECT count(*) FROM app.ext_tbl WHERE body LIKE '%jade%' AND kv ? 'a' AND path <@ 'root'::ltree", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(1));
    assert_eq!(db.query("SELECT count(*) FROM pg_extension WHERE extname IN ('pg_trgm', 'hstore', 'ltree')", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(3));
    assert_eq!(db.query("SELECT count(*) FROM pg_type WHERE typname IN ('r1', 'r2')", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(2));
    // Nowy schemat i tabela po odzyskaniu nie mogą kolidować z OID-ami (naprawa #4).
    db.execute("CREATE SCHEMA after_recover", &[]).unwrap();
    db.execute("CREATE TABLE after_recover.ok (id int PRIMARY KEY)", &[]).unwrap();
    db.check_integrity().unwrap();
    db.close().unwrap();
    cleanup(&src);
    cleanup(&dst);
}

#[test]
fn fallback_scan_rescues_tables_with_enum_and_user_collation() {
    let src = temp("enum-coll-src");
    let dst = temp("enum-coll-dst");
    cleanup(&src);
    cleanup(&dst);
    {
        let db = Db::open(&src).unwrap();
        db.execute("CREATE SCHEMA app", &[]).unwrap();
        db.execute("CREATE TYPE app.status AS ENUM ('new', 'done')", &[]).unwrap();
        db.execute("CREATE COLLATION app.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)", &[]).unwrap();
        for t in 0..40 {
            db.execute(
                &format!("CREATE TABLE app.t_{t} (id int PRIMARY KEY, s app.status DEFAULT 'new', name text COLLATE app.ci)"),
                &[],
            )
            .unwrap();
            db.execute(&format!("INSERT INTO app.t_{t} VALUES (1, 'done', 'Alice')"), &[]).unwrap();
        }
        db.close().unwrap();
    }
    let mut bytes = std::fs::read(&src).unwrap();
    bytes[..4096].fill(0);
    std::fs::write(&src, &bytes).unwrap();

    let r = recover(&src, &dst, RecoverOptions::new()).unwrap();
    assert_eq!(r.tables, 40);
    assert_eq!(r.rows, 40);
    let db = Db::open(&dst).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(db.query("SELECT count(*) FROM app.t_39 WHERE s = 'done' AND name = 'alice'", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(1));
    db.close().unwrap();
    cleanup(&src);
    cleanup(&dst);
}

#[test]
fn recover_from_partial_suffix_preserves_source() {
    let base = temp("partial-target");
    let src = PathBuf::from(format!("{}-partial", base.display()));
    cleanup(&base);
    cleanup(&src);
    {
        let db = Db::open(&src).unwrap();
        db.execute("CREATE TABLE keep (id int PRIMARY KEY, v text)", &[]).unwrap();
        db.execute("INSERT INTO keep VALUES (1, 'intact')", &[]).unwrap();
        db.close().unwrap();
    }
    let original = std::fs::read(&src).unwrap();

    let r = recover(&src, &base, RecoverOptions::new()).unwrap();
    assert_eq!(r.tables, 1);
    assert_eq!(r.rows, 1);
    assert!(src.exists(), "source ending with -partial must not be deleted");
    assert_eq!(std::fs::read(&src).unwrap(), original);

    let db = Db::open(&base).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(db.query("SELECT v FROM keep WHERE id = 1", &[]).unwrap().next().unwrap().unwrap()[0].as_str(), Some("intact"));
    db.close().unwrap();
    cleanup(&base);
    cleanup(&src);
}

#[test]
fn encrypted_wal_key_block_and_password_on_plain_db() {
    let plain_src = temp("plain-pw-src");
    let plain_dst = temp("plain-pw-dst");
    let enc_src = temp("wal-key-src");
    let enc_dst = temp("wal-key-dst");
    for p in [&plain_src, &plain_dst, &enc_src, &enc_dst] {
        cleanup(p);
    }

    // Zwykła baza + hasło -> Error::NotEncrypted.
    {
        let db = Db::open(&plain_src).unwrap();
        db.execute("CREATE TABLE t (id int PRIMARY KEY)", &[]).unwrap();
        db.close().unwrap();
    }
    let err = recover(&plain_src, &plain_dst, RecoverOptions::new().password("pw")).unwrap_err();
    assert!(matches!(err, jadeite::Error::NotEncrypted), "expected NotEncrypted, got {err:?}");
    assert!(!plain_dst.exists());

    // Zmiana hasła w niecheckpointowanym WAL-u -> `recover` używa KEY_PAGE z WAL-u.
    // Otwarta transakcja odczytu przypina WAL, więc `change_password` (które woła checkpoint) zostawia w nim ramkę KEY_PAGE.
    {
        let db = Db::open_with(&enc_src, Options::new().password("old_pw")).unwrap();
        db.execute("CREATE TABLE s (id int PRIMARY KEY, v text)", &[]).unwrap();
        db.execute("INSERT INTO s VALUES (1, 'rekeyed')", &[]).unwrap();
        let snap = db.read();
        db.change_password("new_pw").unwrap();
        std::mem::forget(snap);
        std::mem::forget(db);
    }
    // Uszkodź obie kopie bloku klucza w głównym pliku, żeby wymusić użycie zatwierdzonego KEY_PAGE z WAL-u.
    let mut enc_bytes = std::fs::read(&enc_src).unwrap();
    enc_bytes[0..8192].fill(0xAA);
    std::fs::write(&enc_src, &enc_bytes).unwrap();
    // Stare hasło musi się nie udać (WAL zawiera zatwierdzony nowy KEY_PAGE).
    assert!(recover(&enc_src, &enc_dst, RecoverOptions::new().password("old_pw")).is_err());
    assert!(!enc_dst.exists());

    let r = recover(&enc_src, &enc_dst, RecoverOptions::new().password("new_pw")).unwrap();
    assert_eq!(r.rows, 1);
    assert!(r.warnings.iter().any(|w| w.contains("key block from WAL")));
    let db = Db::open_with(&enc_dst, Options::new().password("new_pw")).unwrap();
    assert!(db.is_encrypted());
    db.check_integrity().unwrap();
    assert_eq!(db.query("SELECT v FROM s WHERE id = 1", &[]).unwrap().next().unwrap().unwrap()[0].as_str(), Some("rekeyed"));
    db.close().unwrap();

    for p in [&plain_src, &plain_dst, &enc_src, &enc_dst] {
        cleanup(p);
    }
}

#[test]
fn inheritance_and_view_triggers_survive_recovery() {
    let src = temp("inh-trg-src");
    let dst = temp("inh-trg-dst");
    cleanup(&src);
    cleanup(&dst);
    {
        let db = Db::open(&src).unwrap();
        db.execute("CREATE TABLE log (msg text)", &[]).unwrap();
        db.execute("CREATE TABLE parent (id int PRIMARY KEY, note text CHECK (id > 0))", &[]).unwrap();
        db.execute("CREATE TABLE child (extra int) INHERITS (parent)", &[]).unwrap();
        db.execute("CREATE VIEW pv AS SELECT id, note FROM parent", &[]).unwrap();
        db.execute(
            "CREATE FUNCTION trg_log() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN INSERT INTO log VALUES ('hit'); RETURN NEW; END; $$",
            &[],
        )
        .unwrap();
        db.execute("CREATE TRIGGER t_ins AFTER INSERT ON parent FOR EACH ROW EXECUTE FUNCTION trg_log()", &[]).unwrap();
        db.execute("CREATE TRIGGER v_ins INSTEAD OF INSERT ON pv FOR EACH ROW EXECUTE FUNCTION trg_log()", &[]).unwrap();
        db.execute("INSERT INTO parent VALUES (1, 'p')", &[]).unwrap();
        db.execute("INSERT INTO child VALUES (2, 'c', 99)", &[]).unwrap();
        db.close().unwrap();
    }

    let r = recover(&src, &dst, RecoverOptions::new()).unwrap();
    assert!(r.warnings.is_empty(), "expected no warnings, got: {:?}", r.warnings);
    let db = Db::open(&dst).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(db.query("SELECT count(*) FROM parent", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(2));
    db.execute("INSERT INTO parent VALUES (3, 'p3')", &[]).unwrap();
    db.execute("INSERT INTO pv VALUES (4, 'v4')", &[]).unwrap();
    assert_eq!(db.query("SELECT count(*) FROM log", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(3));
    db.close().unwrap();
    cleanup(&src);
    cleanup(&dst);
}

/// Uszkadza stronę (`page`), odzyskuje bazę i oddaje wynik razem z otwartą nową bazą.
fn recovered(original: &[u8], pages: &[usize]) -> (jadeite::Recovered, Db, PathBuf) {
    let (src, dst) = (temp("lost-src"), temp("lost-dst"));
    let mut bytes = original.to_vec();
    pages.iter().for_each(|&p| corrupt_page(&mut bytes, p));
    std::fs::write(&src, &bytes).unwrap();
    let stats = recover(&src, &dst, RecoverOptions::new()).unwrap();
    cleanup(&src);
    let db = Db::open(&dst).unwrap();
    db.check_integrity().unwrap();
    (stats, db, dst)
}

fn text(db: &Db, sql: &str) -> String {
    db.query(sql, &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect::<Vec<_>>().join(",")
}

/// Zepsuty węzeł drzewa nie może zabrać ze sobą zdrowych stron, które leżą pod nim (0.17.0 gubiła wtedy nawet całą tabelę).
#[test]
fn damaged_tree_nodes_lose_no_rows() {
    let base = temp("nodes");
    cleanup(&base);
    {
        let db = Db::open(&base).unwrap();
        for sql in [
            "CREATE TABLE a (id int PRIMARY KEY, t text, n int)",
            "CREATE TABLE b (id bigint PRIMARY KEY, d double precision, s varchar(50) NOT NULL)",
            "CREATE TABLE p (id int PRIMARY KEY, x text) PARTITION BY RANGE (id)",
            "CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (3001)",
            "CREATE TABLE p2 PARTITION OF p FOR VALUES FROM (3001) TO (9000)",
            "CREATE TABLE h (v vector(3), note text)",
            "INSERT INTO a SELECT g, repeat('x', 40) || g, g % 7 FROM generate_series(1, 6000) g",
            "INSERT INTO b SELECT g, g / 3.0, 'row ' || g FROM generate_series(1, 6000) g",
            "INSERT INTO p SELECT g, repeat('p', 30) || g FROM generate_series(1, 6000) g",
            "INSERT INTO h SELECT ARRAY[g, g % 5, 1]::vector, 'note ' || g FROM generate_series(1, 700) g",
            "CREATE INDEX a_n ON a (n)",
            "CREATE UNIQUE INDEX b_s ON b (s) INCLUDE (d)",
            "CREATE INDEX a_words ON a USING gin (to_tsvector('simple', t))",
            "CREATE INDEX h_v ON h USING hnsw (v vector_l2_ops)",
        ] {
            db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        for i in 0..1500u32 {
            db.put(&i.to_be_bytes(), &[7; 60]).unwrap();
        }
        db.close().unwrap();
    }
    let original = std::fs::read(&base).unwrap();
    cleanup(&base);

    let nodes = find_pages(&original, 3); // Internal
    assert!(nodes.len() >= 9, "za mało węzłów: {nodes:?}");
    let sums = "SELECT (SELECT count(*) || '/' || sum(id) || '/' || sum(n) FROM a) || ' ' || (SELECT count(*) || '/' || sum(id) FROM b)
                || ' ' || (SELECT count(*) || '/' || sum(id) FROM p) || ' ' || (SELECT count(*) || '/' || count(DISTINCT note) FROM h)";
    for page in nodes.iter().copied().chain([0]) {
        let (stats, db, path) = recovered(&original, &[page]);
        assert_eq!((stats.rows, stats.rows_skipped, stats.kv_entries, stats.kv_skipped), (18_700, 0, 1500, 0), "strona {page}: {:?}", stats.warnings);
        assert_eq!(text(&db, sums), "6000/18003000/17998 6000/18003000 6000/18003000 700/700", "strona {page}");
        assert_eq!(db.iter().count(), 1500);
        assert_eq!(db.get(&77u32.to_be_bytes()).unwrap(), Some(vec![7; 60]));
        db.close().unwrap();
        cleanup(&path);
    }
    // wszystkie węzły naraz: tabele nadal da się rozpoznać, a wpisy klucz–wartość już nie, bo mogłyby być z indeksu
    let (stats, db, path) = recovered(&original, &nodes);
    assert_eq!((stats.rows, stats.rows_skipped), (18_700, 0), "{:?}", stats.warnings);
    assert_eq!(text(&db, sums), "6000/18003000/17998 6000/18003000 6000/18003000 700/700");
    assert_eq!(db.iter().count(), 0);
    assert!(stats.warnings.iter().any(|w| w.contains("could not be assigned")), "{:?}", stats.warnings);
    db.close().unwrap();
    cleanup(&path);
}

/// Dwie takie same tabele bez węzłów: program nie zgaduje, której są wiersze, tylko o tym mówi.
#[test]
fn rows_of_look_alike_tables_are_never_mixed() {
    let base = temp("twins");
    cleanup(&base);
    {
        let db = Db::open(&base).unwrap();
        for t in ["one", "two"] {
            db.execute(&format!("CREATE TABLE {t} (id int PRIMARY KEY, who text)"), &[]).unwrap();
            db.execute(&format!("INSERT INTO {t} SELECT g, '{t}' || repeat('.', 50) FROM generate_series(1, 3000) g"), &[]).unwrap();
        }
        db.close().unwrap();
    }
    let original = std::fs::read(&base).unwrap();
    cleanup(&base);
    let nodes = find_pages(&original, 3);
    let wrong = "SELECT (SELECT count(*) FROM one WHERE who NOT LIKE 'one%') + (SELECT count(*) FROM two WHERE who NOT LIKE 'two%')";
    for lost in nodes.iter().map(|&n| vec![n]).chain([nodes.clone()]) {
        let (stats, db, path) = recovered(&original, &lost);
        assert_eq!(text(&db, wrong), "0", "{lost:?}");
        if lost.len() == 1 {
            assert_eq!(stats.rows, 6000, "{lost:?}: {:?}", stats.warnings);
        } else {
            assert!(stats.warnings.iter().any(|w| w.contains("could not be assigned")), "{:?}", stats.warnings);
        }
        db.close().unwrap();
        cleanup(&path);
    }
}

/// Ta sama strona zepsuta w zwykłym i w zaszyfrowanym pliku kosztuje tyle samo (kopia ma te same strony, inna jest tylko ich postać na dysku).
#[test]
fn encrypted_files_lose_no_more_than_plain_ones() {
    let (base, copy) = (temp("same-plain"), temp("same-encrypted"));
    cleanup(&base);
    cleanup(&copy);
    {
        let db = Db::open(&base).unwrap();
        for sql in [
            "CREATE TABLE a (id int PRIMARY KEY, t text, b bytea)",
            "INSERT INTO a SELECT g, repeat('x', 40) || g FROM generate_series(1, 4000) g",
            "UPDATE a SET b = decode(repeat(md5(id::text), 400), 'hex') || sha256(id::text::bytea) WHERE id % 1000 = 0",
            "CREATE TABLE h (v vector(3), note text)",
            "INSERT INTO h SELECT ARRAY[g, g % 5, 1]::vector, 'note ' || g FROM generate_series(1, 300) g",
            "CREATE INDEX a_words ON a USING gin (to_tsvector('simple', t))",
            "CREATE INDEX h_v ON h USING hnsw (v vector_l2_ops)",
        ] {
            db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        for i in 0..300u32 {
            db.put(&i.to_be_bytes(), &[7; 60]).unwrap();
        }
        db.backup_with(&copy, jadeite::BackupOptions::new().encryption(Encryption::Password("x".into()))).unwrap();
        db.close().unwrap();
    }
    let (plain, encrypted) = (std::fs::read(&base).unwrap(), std::fs::read(&copy).unwrap());
    cleanup(&base);
    cleanup(&copy);
    let count = plain.len() / 4096;
    assert_eq!(encrypted.len(), 8192 + count * 4136);

    // po dwie strony każdego rodzaju (nagłówek, liście, węzły, przepełnienia, HNSW), a do tego co trzydziesta
    let mut pages: Vec<usize> = (1..=8).flat_map(|kind| find_pages(&plain, kind).into_iter().rev().take(2)).chain((0..count).step_by(30)).collect();
    pages.sort_unstable();
    pages.dedup();
    let result = |bytes: &[u8], options: RecoverOptions, password: Option<&str>| {
        let (src, dst) = (temp("same-src"), temp("same-dst"));
        std::fs::write(&src, bytes).unwrap();
        let s = recover(&src, &dst, options).unwrap();
        cleanup(&src);
        let mut open = Options::new();
        if let Some(p) = password {
            open = open.password(p);
        }
        let db = Db::open_with(&dst, open).unwrap();
        assert_eq!(db.is_encrypted(), password.is_some());
        db.check_integrity().unwrap();
        let sums = text(&db, "SELECT (SELECT count(*) || '/' || sum(id) || '/' || coalesce(sum(length(b)), 0) FROM a) || ' ' || (SELECT count(*) FROM h)");
        let keys = db.iter().count();
        db.close().unwrap();
        cleanup(&dst);
        ((s.tables, s.rows, s.rows_skipped, s.kv_entries, s.kv_skipped, s.damaged_pages), sums, keys, s.warnings)
    };
    for page in pages {
        let (mut p, mut e) = (plain.clone(), encrypted.clone());
        corrupt_page(&mut p, page);
        e[8192 + page * 4136 + 100] ^= 0xFF;
        let expected = result(&p, RecoverOptions::new(), None);
        let got = result(&e, RecoverOptions::new().password("x"), Some("x"));
        assert_eq!((&got.0, &got.1, got.2), (&expected.0, &expected.1, expected.2), "strona {page} (rodzaj {}): {:?}\n{:?}", page_type(&plain, page), got.3, expected.3);
    }
}

const OWNERS: &[&str] = &[
    "CREATE ROLE keeper",
    "CREATE ROLE gone_role",
    "GRANT keeper TO gone_role WITH ADMIN OPTION",
    "ALTER ROLE keeper SET work_mem = '8MB'",
    "CREATE SCHEMA own AUTHORIZATION keeper",
    "CREATE TABLE own.t (id int PRIMARY KEY, a text, b text)",
    "INSERT INTO own.t VALUES (1, 'a', 'b')",
    "ALTER TABLE own.t OWNER TO keeper",
    "GRANT SELECT (a) ON own.t TO gone_role",
    "CREATE VIEW own.v AS SELECT a FROM own.t",
    "ALTER VIEW own.v OWNER TO keeper",
    "CREATE MATERIALIZED VIEW own.m AS SELECT a FROM own.t",
    "GRANT SELECT ON own.m TO keeper",
    "CREATE FUNCTION own.f() RETURNS bigint LANGUAGE sql SECURITY DEFINER AS 'SELECT count(*) FROM own.t'",
    "ALTER FUNCTION own.f() OWNER TO keeper",
    "REVOKE EXECUTE ON FUNCTION own.f() FROM PUBLIC",
    "CREATE FUNCTION own.g() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT 1'",
    "ALTER FUNCTION own.g() OWNER TO gone_role",
    "CREATE SEQUENCE own.s",
    "GRANT USAGE ON SEQUENCE own.s TO keeper, gone_role",
    "CREATE TYPE own.e AS ENUM ('x')",
    "ALTER TYPE own.e OWNER TO keeper",
    "CREATE POLICY p ON own.t TO keeper USING (id > 0)",
    "ALTER DEFAULT PRIVILEGES IN SCHEMA own GRANT SELECT ON TABLES TO keeper",
    "ALTER DEFAULT PRIVILEGES FOR ROLE keeper REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC",
    "REVOKE CONNECT ON DATABASE jadeite FROM PUBLIC",
    "COMMENT ON ROLE keeper IS 'note'",
    "COMMENT ON COLUMN own.t.a IS 'note'",
];

/// Wszystkie wiersze wszystkich tabel systemowych.
fn whole_catalog(db: &Db) -> Vec<(String, String)> {
    let names = "SELECT table_schema || '.' || table_name FROM information_schema.tables
        WHERE table_schema IN ('pg_catalog', 'information_schema') AND table_name <> 'pg_stat_activity' ORDER BY 1";
    let names: Vec<String> = db.query(names, &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
    assert!(names.len() > 100);
    names.into_iter().map(|n| (n.clone(), text(db, &format!("SELECT coalesce(string_agg(x::text, chr(10) ORDER BY x::text), '') FROM {n} x")))).collect()
}

/// Dawniej ginęli właściciele i `GRANT`-y, a funkcja `SECURITY DEFINER` zostawała z prawami administratora.
#[test]
fn owners_and_privileges_survive_recovery() {
    let (src, dst) = (temp("owners-src"), temp("owners-dst"));
    let db = Db::open(&src).unwrap();
    for sql in OWNERS {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    let before = whole_catalog(&db);
    db.close().unwrap();
    let r = recover(&src, &dst, RecoverOptions::new()).unwrap();
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let db = Db::open(&dst).unwrap();
    for (old, new) in before.iter().zip(whole_catalog(&db)) {
        assert_eq!(*old, new);
    }
    db.close().unwrap();
    cleanup(&dst);

    // opis jednej roli jest zepsuty: znika tylko to, co jej dotyczyło, a jej funkcja nie staje się dostępna dla wszystkich
    let mut bytes = std::fs::read(&src).unwrap();
    let mut hits = 0;
    for page in find_pages(&bytes, 2) {
        let (from, to) = (page * 4096, (page + 1) * 4096);
        let key = b"\x0cgone_role\x01";
        while let Some(at) = bytes[from..to].windows(key.len()).position(|w| w == key) {
            bytes[from + at + key.len() - 1] = 99;
            hits += 1;
        }
        seal(&mut bytes, page);
    }
    assert!(hits > 0);
    std::fs::write(&src, &bytes).unwrap();
    let r = recover(&src, &dst, RecoverOptions::new()).unwrap();
    assert!(r.warnings.iter().any(|w| w.contains("privileges referencing a missing role")), "{:?}", r.warnings);
    let db = Db::open(&dst).unwrap();
    db.check_integrity().unwrap();
    let role = |sql: &str| {
        let s = db.session();
        s.execute("SET ROLE keeper", &[]).unwrap();
        s.query(sql, &[]).and_then(|mut rows| rows.next().unwrap()).map(|row| row[0].to_string()).map_err(|e| e.sqlstate().to_string())
    };
    assert_eq!(role("SELECT own.f()"), Ok("1".into()));
    assert_eq!(role("SELECT own.g()"), Err("42501".into()));
    assert_eq!(role("SELECT nextval('own.s')"), Ok("1".into()));
    assert_eq!(text(&db, "SELECT pg_get_userbyid(proowner) FROM pg_proc WHERE proname = 'g'"), "jadeite");
    db.close().unwrap();
    cleanup(&src);
    cleanup(&dst);
}
