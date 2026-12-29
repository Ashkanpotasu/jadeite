//! cargo run --release --example bench
use std::path::{Path, PathBuf};
use std::time::Instant;

use jadeite::{Db, Options, SyncMode};

const N: u64 = 1_000_000;

fn rate(label: &str, n: u64, start: Instant) {
    let s = start.elapsed().as_secs_f64();
    println!("{label:<40} {:>8.2} s  {:>12.0} op/s", s, n as f64 / s);
}

fn rate_mb(label: &str, n: u64, size: usize, start: Instant) {
    let s = start.elapsed().as_secs_f64();
    let mib = (n as f64 * size as f64) / 1048576.0;
    println!("{label:<40} {:>8.2} s  {:>12.0} op/s  {:>7.0} MiB/s", s, n as f64 / s, mib / s);
}

fn shuffle(v: &mut [u64]) {
    let mut x = 0x2545F4914F6CDD1Du64;
    for i in (1..v.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.swap(i, (x % (i as u64 + 1)) as usize);
    }
}

/// Świeża ścieżka w katalogu tymczasowym (bez starej bazy i WAL).
fn fresh(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(name);
    remove(&p);
    p
}

fn remove(p: &Path) {
    let _ = std::fs::remove_file(p);
    let mut wal = p.as_os_str().to_owned();
    wal.push("-wal");
    let _ = std::fs::remove_file(wal);
}

fn main() -> jadeite::Result<()> {
    let opts = Options::new().cache_pages(32_768); // 128 MiB, SyncMode::Full
    let value = [0x5Au8; 100];

    // 1. sekwencyjne klucze (np. auto-increment ID), jedna transakcja
    let p1 = fresh("jadeite-bench-seq.jdt");
    let db = Db::open_with(&p1, opts.clone())?;
    let t = Instant::now();
    let mut tx = db.begin()?;
    for i in 0..N {
        tx.put(&i.to_be_bytes(), &value)?;
    }
    tx.commit()?;
    db.checkpoint()?;
    rate("insert sekwencyjny (1 tx + checkpoint)", N, t);

    // 2. losowe klucze, jedna transakcja
    let p2 = fresh("jadeite-bench-rand.jdt");
    let mut keys: Vec<u64> = (0..N).collect();
    shuffle(&mut keys);
    let db2 = Db::open_with(&p2, opts.clone())?;
    let t = Instant::now();
    let mut tx = db2.begin()?;
    for k in &keys {
        tx.put(&k.to_be_bytes(), &value)?;
    }
    tx.commit()?;
    db2.checkpoint()?;
    rate("insert losowy (1 tx + checkpoint)", N, t);

    shuffle(&mut keys);
    let t = Instant::now();
    for k in &keys {
        assert!(db2.get(&k.to_be_bytes())?.is_some());
    }
    rate("get losowy (dane w cache)", N, t);

    let t = Instant::now();
    let mut n = 0;
    for item in db2.iter() {
        item?;
        n += 1;
    }
    assert_eq!(n, N);
    rate("pełny skan", N, t);

    // równoległe odczyty: ten sam zestaw get-ów podzielony między wątki (MVCC: bez blokad)
    for threads in [1usize, 2, 4, 8] {
        let t = Instant::now();
        let chunk = keys.len() / threads;
        std::thread::scope(|s| {
            for part in keys.chunks(chunk) {
                let db2 = &db2;
                s.spawn(move || {
                    for k in part {
                        assert!(db2.get(&k.to_be_bytes()).unwrap().is_some());
                    }
                });
            }
        });
        rate(&format!("get losowy, {threads} wątk(i)"), N, t);
    }

    let stats = db2.check_integrity()?;
    let s1 = db.check_integrity()?;
    drop(db);
    drop(db2);
    remove(&p1);
    remove(&p2);

    // 3. duże wartości (strony przepełnienia): 2000 × 64 KiB = 125 MiB, jedna transakcja
    let p3 = fresh("jadeite-bench-large.jdt");
    const LARGE_N: u64 = 2_000;
    // losowe bajty: kompresja ich nie zmniejszy (mierzy sam łańcuch przepełnienia)
    let mut x = 0x2545F4914F6CDD1Du64;
    let big: Vec<u8> = (0..64 * 1024)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    let db3 = Db::open_with(&p3, opts.clone())?;
    let t = Instant::now();
    let mut tx = db3.begin()?;
    for i in 0..LARGE_N {
        tx.put(&i.to_be_bytes(), &big)?;
    }
    tx.commit()?;
    db3.checkpoint()?;
    rate_mb("insert 64 KiB (1 tx + checkpoint)", LARGE_N, big.len(), t);
    let t = Instant::now();
    for i in 0..LARGE_N {
        let k = (i * 7919) % LARGE_N; // pseudolosowa kolejność
        assert_eq!(db3.get(&k.to_be_bytes())?.map(|v| v.len()), Some(big.len()));
    }
    rate_mb("get 64 KiB", LARGE_N, big.len(), t);
    drop(db3);
    remove(&p3);

    // 4. małe transakcje (autocommit: każdy put to osobny commit)
    for (sync, n) in [(SyncMode::Full, 2_000u64), (SyncMode::Normal, 200_000)] {
        let p = fresh("jadeite-bench-commit.jdt");
        let db = Db::open_with(&p, opts.clone().sync(sync))?;
        let t = Instant::now();
        for i in 0..n {
            db.put(&(i * 2_654_435_761 % 1_000_003).to_be_bytes(), &value)?;
        }
        rate(&format!("autocommit put, SyncMode::{sync:?}"), n, t);
        drop(db);
        remove(&p);
    }

    // 5. group commit: 8 wątków robi autocommit w trybie Full – fsync-i są współdzielone
    let p = fresh("jadeite-bench-group.jdt");
    let db = Db::open_with(&p, opts.clone())?;
    let per_thread = 500u64;
    let t = Instant::now();
    std::thread::scope(|s| {
        for th in 0..8u64 {
            let db = &db;
            s.spawn(move || {
                for i in 0..per_thread {
                    db.put(&(th * 1_000_000 + i).to_be_bytes(), &value).unwrap();
                }
            });
        }
    });
    rate("autocommit put, Full, 8 wątków", 8 * per_thread, t);
    drop(db);
    remove(&p);

    // Szyfrowanie: zapis i odczyt stron spoza cache (cache 1 MiB, więc prawie każdy get czyta plik)
    for (name, password) in [("bez szyfrowania", None), ("z szyfrowaniem", Some("tajne".into()))] {
        let p = fresh("jadeite-bench-enc.jdt");
        let t = Instant::now();
        let mut o = opts.clone();
        o.password = password.clone();
        let db = Db::open_with(&p, o)?;
        println!("utworzenie bazy {name}: {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        let mut tx = db.begin()?;
        for i in 0..N {
            tx.put(&i.to_be_bytes(), &value)?;
        }
        tx.commit()?;
        db.close()?;
        rate(&format!("insert sekwencyjny {name}"), N, t);
        let mut o = opts.clone().cache_pages(256);
        o.password = password;
        let db = Db::open_with(&p, o)?;
        let t = Instant::now();
        for &k in &keys[..200_000] {
            assert!(db.get(&k.to_be_bytes())?.is_some());
        }
        rate(&format!("get spoza cache {name}"), 200_000, t);
        let t = Instant::now();
        assert_eq!(db.iter().count() as u64, N);
        rate(&format!("pełny skan spoza cache {name}"), N, t);
        let copy = fresh("jadeite-bench-backup.jdt");
        let size = std::fs::metadata(&p)?.len();
        let t = Instant::now();
        db.backup_to(&copy)?;
        let s = t.elapsed().as_secs_f64();
        println!("backup {name}: {:.2} s  {:.0} MiB/s", s, size as f64 / 1048576.0 / s);
        remove(&copy);
        drop(db);
        remove(&p);
    }

    // Kompresja: dokumenty podobne do JSON-a, zapis i odczyt spoza cache bazy, rozmiar pliku
    let json = |i: u64, len: usize| {
        let mut out = String::with_capacity(len + 100);
        let mut j = i;
        while out.len() < len {
            j = j.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            out.push_str(&format!(
                "{{\"id\": {}, \"customer\": \"user{}@example.com\", \"status\": \"{}\", \"amount\": {}.{:02}}}, ",
                j >> 40,
                (j >> 20) % 100_000,
                ["new", "paid", "shipped"][(j % 3) as usize],
                (j >> 8) % 10_000,
                j % 100
            ));
        }
        out.truncate(len);
        out.into_bytes()
    };
    for (size, n) in [(2_000usize, 100_000u64), (64 * 1024, 2_000)] {
        for compression in [false, true] {
            let docs: Vec<Vec<u8>> = (0..n.min(1000)).map(|i| json(i, size)).collect();
            let p = fresh("jadeite-bench-compress.jdt");
            let db = Db::open_with(&p, opts.clone().compression(compression))?;
            let label = format!("{} B, kompresja {}", size, if compression { "tak" } else { "nie" });
            let t = Instant::now();
            let mut tx = db.begin()?;
            for i in 0..n {
                tx.put(&i.to_be_bytes(), &docs[(i % 1000) as usize])?;
            }
            tx.commit()?;
            db.close()?;
            rate_mb(&format!("insert {label}"), n, size, t);
            let file = std::fs::metadata(&p)?.len();
            let db = Db::open_with(&p, opts.clone().cache_pages(256).compression(compression))?;
            let t = Instant::now();
            for i in 0..n {
                let k = (i * 7919) % n;
                assert_eq!(db.get(&k.to_be_bytes())?.map(|v| v.len()), Some(size));
            }
            rate_mb(&format!("get spoza cache {label}"), n, size, t);
            println!("plik {label}: {:.1} MiB", file as f64 / 1048576.0);
            drop(db);
            remove(&p);
        }
    }

    // 6. SQL: te same dane jako tabela (parametry, tekst zapytania z pamięci podręcznej)
    let p = fresh("jadeite-bench-sql.jdt");
    let db = Db::open_with(&p, opts.clone())?;
    db.execute("CREATE TABLE t (id BIGINT PRIMARY KEY, v BYTEA NOT NULL)", &[])?;
    let t = Instant::now();
    let mut tx = db.begin()?;
    for i in 0..N as i64 {
        tx.execute("INSERT INTO t VALUES ($1, $2)", &[i.into(), value[..].into()])?;
    }
    tx.commit()?;
    db.checkpoint()?;
    rate("SQL insert sekwencyjny (1 tx)", N, t);
    let t = Instant::now();
    for &k in &keys {
        assert_eq!(db.query("SELECT v FROM t WHERE id = $1", &[(k as i64).into()])?.count(), 1);
    }
    rate("SQL select po kluczu", N, t);
    let t = Instant::now();
    let n = db.query("SELECT id, v FROM t WHERE id % 2 = 0", &[])?.count() as u64;
    assert_eq!(n, N / 2);
    rate("SQL pełny skan z filtrem", N, t);
    let t = Instant::now();
    let mut tx = db.begin()?;
    for &k in &keys[..200_000] {
        tx.execute("UPDATE t SET v = $2 WHERE id = $1", &[(k as i64).into(), value[..].into()])?;
    }
    tx.commit()?;
    rate("SQL update po kluczu (1 tx)", 200_000, t);
    let t = Instant::now();
    assert_eq!(db.query("SELECT id % 100, count(*), sum(id) FROM t GROUP BY id % 100", &[])?.count(), 100);
    rate("SQL GROUP BY (100 grup)", N, t);
    // losowe wartości z indeksem UNIQUE, jak e-mail lub UUID
    db.execute("CREATE TABLE u (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, k BIGINT UNIQUE)", &[])?;
    let t = Instant::now();
    let mut tx = db.begin()?;
    for &k in &keys {
        tx.execute("INSERT INTO u (k) VALUES ($1)", &[(k as i64).into()])?;
    }
    tx.commit()?;
    rate("SQL insert: IDENTITY + UNIQUE (1 tx)", N, t);
    let t = Instant::now();
    for &k in &keys {
        assert_eq!(db.query("SELECT id FROM u WHERE k = $1", &[(k as i64).into()])?.count(), 1);
    }
    rate("SQL select przez indeks", N, t);
    let t = Instant::now();
    for i in 0..20_000i64 {
        assert_eq!(db.query("SELECT id FROM u WHERE k >= $1 AND k < $1 + 20", &[(i * 40).into()])?.count(), 20);
    }
    rate("SQL zakres 20 wierszy przez indeks", 20_000, t);
    let t = Instant::now();
    for i in 0..20_000i64 {
        assert_eq!(db.query("SELECT id FROM u ORDER BY k DESC LIMIT 20 OFFSET $1", &[(i % 10).into()])?.count(), 20);
    }
    rate("SQL ORDER BY k DESC LIMIT 20", 20_000, t);
    let t = Instant::now();
    assert_eq!(db.query("SELECT id FROM u ORDER BY k % 1000003 DESC LIMIT 20", &[])?.count(), 20);
    rate("SQL to samo bez indeksu (wiersze/s)", N, t);
    let count = |sql: &str| db.query(sql, &[]).and_then(|mut r| r.next().expect("one row")).map(|r| r[0].as_i64());
    let t = Instant::now();
    assert_eq!(count("SELECT count(*) FROM u JOIN t ON t.id = u.k")?, Some(N as i64));
    rate("SQL JOIN po kluczu głównym", N, t);
    let t = Instant::now();
    assert_eq!(count("SELECT count(*) FROM u JOIN (SELECT id FROM t) x ON x.id = u.k")?, Some(N as i64));
    rate("SQL JOIN przez tablicę skrótów", N, t);
    let t = Instant::now();
    assert_eq!(count("SELECT count(*) FROM u WHERE EXISTS (SELECT 1 FROM t WHERE t.id = u.k)")?, Some(N as i64));
    rate("SQL EXISTS zależne od wiersza", N, t);
    let t = Instant::now();
    assert_eq!(count("SELECT count(*) FROM (SELECT id FROM t UNION SELECT k FROM u) x")?, Some(N as i64));
    rate("SQL UNION 2 × 1 mln (wiersze/s)", 2 * N, t);
    let t = Instant::now();
    assert_eq!(count("WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 300000) SELECT count(*) FROM r")?, Some(300_000));
    rate("SQL WITH RECURSIVE (kroki/s)", 300_000, t);
    let t = Instant::now();
    assert_eq!(count("SELECT max(n) FROM (SELECT row_number() OVER (PARTITION BY id % 100 ORDER BY k) AS n FROM u) x")?, Some(N as i64 / 100));
    rate("SQL row_number() w 100 grupach", N, t);
    let t = Instant::now();
    assert_eq!(count("SELECT max(n) FROM (SELECT count(k) OVER (ORDER BY k ROWS 999 PRECEDING) AS n FROM u) x")?, Some(1000));
    rate("SQL okno przesuwne 1000 wierszy", N, t);
    let t = Instant::now();
    assert_eq!(count("SELECT count(*) FROM generate_series(1, 10000000) g WHERE g % 2 = 0")?, Some(5_000_000));
    rate("SQL generate_series (wiersze/s)", 10_000_000, t);
    db.execute("CREATE TABLE docs (id INT PRIMARY KEY, body JSONB)", &[])?;
    let doc = format!("{{\"tags\": [{}]}}", (0..10).map(|i| format!("\"t{i}\"")).collect::<Vec<_>>().join(", "));
    db.execute("INSERT INTO docs SELECT g, $1::jsonb FROM generate_series(1, 100000) g", &[doc.into()])?;
    let t = Instant::now();
    assert_eq!(count("SELECT count(*) FROM docs, jsonb_array_elements_text(docs.body->'tags') t WHERE t.value = 't3'")?, Some(100_000));
    rate("SQL LATERAL jsonb_array_elements (el./s)", 1_000_000, t);
    // indeks na wyrażeniu z dokumentu JSON (8b3): budowa i wyszukiwanie po polu
    db.execute("UPDATE docs SET body = jsonb_build_object('email', 'user' || id || '@x.org')", &[])?;
    let t = Instant::now();
    db.execute("CREATE INDEX docs_email ON docs ((body->>'email'))", &[])?;
    rate("SQL CREATE INDEX na wyrażeniu (wiersze/s)", 100_000, t);
    let t = Instant::now();
    for i in 0..100_000u64 {
        let k = format!("user{}@x.org", 1 + i * 7919 % 100_000);
        assert_eq!(db.query("SELECT id FROM docs WHERE body->>'email' = $1", &[k.into()])?.count(), 1);
    }
    rate("SQL select przez indeks na wyrażeniu", 100_000, t);
    // indeks GIN (8c2): 100 tys. dokumentów po 10 słów ze słownika 10 tys. – każde słowo w ~100 dokumentach
    db.execute("CREATE TABLE fts (id INT PRIMARY KEY, v TSVECTOR)", &[])?;
    let words = (1..=10).map(|i| format!("'w' || ((g * 7919 + {}) % 10000)", i * 104729)).collect::<Vec<_>>().join(" || ' ' || ");
    db.execute(&format!("INSERT INTO fts SELECT g, to_tsvector('simple', {words}) FROM generate_series(1, 100000) g"), &[])?;
    let t = Instant::now();
    db.execute("CREATE INDEX fts_v ON fts USING gin (v)", &[])?;
    rate("SQL CREATE INDEX USING gin (dokumenty/s)", 100_000, t);
    let t = Instant::now();
    for i in 0..10_000u64 {
        let q = format!("w{}", i * 7 % 10000);
        assert!(db.query("SELECT id FROM fts WHERE v @@ $1::tsquery", &[q.into()])?.count() > 0);
    }
    rate("SQL @@ przez GIN (~100 trafień)", 10_000, t);
    let t = Instant::now();
    for i in 0..10_000u64 {
        let q = format!("w{} & w{}", i % 10000, (i + 1) % 10000);
        db.query("SELECT id FROM fts WHERE v @@ $1::tsquery", &[q.into()])?.count();
    }
    rate("SQL @@ przez GIN, dwa słowa (AND)", 10_000, t);
    let t = Instant::now();
    let mut tx = db.begin()?;
    for i in 0..10_000u64 {
        let v = format!("w{} w{} w{} nowe", i % 10000, i * 3 % 10000, i * 11 % 10000);
        tx.execute("INSERT INTO fts VALUES ($1, to_tsvector('simple', $2))", &[((200_000 + i) as i32).into(), v.into()])?;
    }
    tx.commit()?;
    rate("SQL INSERT z indeksem GIN (1 tx)", 10_000, t);
    // wektory (8d1): 100 tys. × 128 wymiarów, najbliżsi sąsiedzi pełnym skanem
    db.execute("CREATE TABLE emb (id INT PRIMARY KEY, v VECTOR(128))", &[])?;
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut vector = || {
        let v: Vec<f32> = (0..128)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed % 2000) as f32 / 1000.0 - 1.0
            })
            .collect();
        jadeite::Value::Vector(jadeite::Vector::new(v).unwrap())
    };
    let t = Instant::now();
    let mut tx = db.begin()?;
    for i in 0..100_000i32 {
        tx.execute("INSERT INTO emb VALUES ($1, $2)", &[i.into(), vector()])?;
    }
    tx.commit()?;
    rate("SQL INSERT vector(128) (1 tx)", 100_000, t);
    let t = Instant::now();
    for _ in 0..20 {
        assert_eq!(db.query("SELECT id FROM emb ORDER BY v <-> $1 LIMIT 10", &[vector()])?.count(), 10);
    }
    rate("SQL ORDER BY v <-> q LIMIT 10 (wiersze/s)", 20 * 100_000, t);

    // HNSW (8d2b): budowa indeksu, zapytania przez indeks, trafność względem pełnego skanu
    let queries: Vec<jadeite::Value> = (0..100).map(|_| vector()).collect();
    let ids = |rows: jadeite::Rows| rows.map(|r| r.map(|r| r[0].to_string())).collect::<jadeite::Result<Vec<_>>>();
    let mut exact = Vec::new();
    for q in &queries {
        exact.push(ids(db.query("SELECT id FROM emb ORDER BY v <-> $1 LIMIT 10", std::slice::from_ref(q))?)?);
    }
    let t = Instant::now();
    db.execute("CREATE INDEX emb_v ON emb USING hnsw (v vector_l2_ops)", &[])?;
    rate("SQL CREATE INDEX hnsw, 100 tys. × 128", 100_000, t);
    let s = db.session();
    for ef in [40, 200] {
        s.execute(&format!("SET hnsw.ef_search = {ef}"), &[])?;
        let t = Instant::now();
        let mut hits = 0;
        for _ in 0..5 {
            for (q, want) in queries.iter().zip(&exact) {
                let got = ids(s.query("SELECT id FROM emb ORDER BY v <-> $1 LIMIT 10", std::slice::from_ref(q))?)?;
                hits += got.iter().filter(|i| want.contains(i)).count();
            }
        }
        rate(&format!("SQL KNN przez HNSW, ef_search {ef}"), 500, t);
        println!("{:<40} {:>8.1} %", format!("  trafność (recall@10), ef_search {ef}"), hits as f64 / 50.0);
    }
    let t = Instant::now();
    let mut tx = db.begin()?;
    for i in 100_000..110_000i32 {
        tx.execute("INSERT INTO emb VALUES ($1, $2)", &[i.into(), vector()])?;
    }
    tx.commit()?;
    rate("SQL INSERT vector(128) z HNSW (1 tx)", 10_000, t);
    let t = Instant::now();
    db.execute("DELETE FROM emb WHERE id % 10 = 0", &[])?;
    rate("SQL DELETE z naprawą grafu HNSW", 11_000, t);
    drop(s);
    drop(db);
    remove(&p);

    println!(
        "\nlosowe: głębokość {}, liście {}, wypełnienie {:.0}%, plik {:.1} MiB",
        stats.depth,
        stats.leaf_pages,
        stats.leaf_fill * 100.0,
        (stats.total_pages * jadeite::PAGE_SIZE as u64) as f64 / 1048576.0
    );
    println!(
        "sekwencyjne: głębokość {}, wypełnienie {:.0}%, plik {:.1} MiB",
        s1.depth,
        s1.leaf_fill * 100.0,
        (s1.total_pages * jadeite::PAGE_SIZE as u64) as f64 / 1048576.0
    );
    Ok(())
}
