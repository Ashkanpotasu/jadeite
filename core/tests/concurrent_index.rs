//! Testy `CREATE INDEX CONCURRENTLY` i `DROP INDEX CONCURRENTLY` (0.16.0, 28e).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use jadeite::{Db, Error, Options, SyncMode, Value};

fn err_code<T: std::fmt::Debug>(r: Result<T, Error>) -> &'static str {
    r.expect_err("expected SQL error").sqlstate()
}

fn count(db: &Db, sql: &str) -> i64 {
    match db.query(sql, &[]).unwrap().next().unwrap().unwrap()[0] {
        Value::BigInt(n) => n,
        ref other => panic!("expected bigint, got {other:?}"),
    }
}

fn query_ids(db: &Db, sql: &str) -> Vec<i32> {
    let mut out = Vec::new();
    for row in db.query(sql, &[]).unwrap() {
        match row.unwrap()[0] {
            Value::Integer(n) => out.push(n),
            ref other => panic!("expected int, got {other:?}"),
        }
    }
    out
}

#[test]
fn syntax_errors_and_transaction_block_rules() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY, v INT, note TEXT, tags TEXT[], b BOX, vec vector(3))", &[])
        .unwrap();
    db.execute(
        "CREATE TABLE part (id INT NOT NULL, g INT NOT NULL) PARTITION BY RANGE (g)",
        &[],
    )
    .unwrap();
    db.execute("CREATE TABLE part_1 PARTITION OF part FOR VALUES FROM (0) TO (10)", &[])
        .unwrap();
    db.execute("INSERT INTO t VALUES (1, 10, 'alpha', ARRAY['a','b'], '(0,0),(1,1)', '[1,0,0]')", &[])
        .unwrap();

    // B-tree, wyrażeniowy, częściowy, INCLUDE, UNIQUE, GIN, GiST, HNSW
    db.execute("CREATE INDEX CONCURRENTLY idx_v ON t (v)", &[]).unwrap();
    db.execute("CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_v ON t (v)", &[]).unwrap();
    db.execute("CREATE INDEX CONCURRENTLY idx_expr ON t (lower(note)) INCLUDE (v) WHERE v > 0", &[])
        .unwrap();
    db.execute("CREATE UNIQUE INDEX CONCURRENTLY idx_u ON t (v) NULLS NOT DISTINCT", &[]).unwrap();
    db.execute("CREATE INDEX CONCURRENTLY idx_gin ON t USING gin (tags)", &[]).unwrap();
    db.execute("CREATE INDEX CONCURRENTLY idx_gist ON t USING gist (b)", &[]).unwrap();
    db.execute("CREATE INDEX CONCURRENTLY idx_hnsw ON t USING hnsw (vec vector_l2_ops)", &[]).unwrap();
    db.execute("CREATE INDEX CONCURRENTLY ON t (note)", &[]).unwrap();
    db.check_integrity().unwrap();

    // Odrzucane w bloku transakcji (25001)
    {
        let mut tx = db.begin().unwrap();
        assert_eq!(err_code(tx.execute("CREATE INDEX CONCURRENTLY x ON t (v)", &[])), "25001");
    }
    {
        let mut tx = db.begin().unwrap();
        assert_eq!(err_code(tx.execute("DROP INDEX CONCURRENTLY idx_v", &[])), "25001");
    }
    {
        let s = db.session();
        let mut tx = s.begin().unwrap();
        assert_eq!(err_code(tx.execute("CREATE INDEX CONCURRENTLY x ON t (v)", &[])), "25001");
    }
    assert_eq!(
        err_code(db.execute("DO $$ BEGIN EXECUTE 'CREATE INDEX CONCURRENTLY x ON t (v)'; END $$", &[])),
        "25001"
    );

    // Niedozwolone opcje (0A000 / 2BP01 / 42704)
    assert_eq!(err_code(db.execute("DROP INDEX CONCURRENTLY idx_v, idx_u", &[])), "0A000");
    assert_eq!(err_code(db.execute("CREATE INDEX CONCURRENTLY p_idx ON part (id)", &[])), "0A000");
    db.execute("CREATE INDEX p_idx ON part (id)", &[]).unwrap();
    assert_eq!(err_code(db.execute("DROP INDEX CONCURRENTLY p_idx", &[])), "0A000");
    assert_eq!(err_code(db.execute("DROP INDEX CONCURRENTLY t_pkey", &[])), "2BP01");
    assert_eq!(err_code(db.execute("DROP INDEX CONCURRENTLY no_such_idx", &[])), "42704");
    db.execute("DROP INDEX CONCURRENTLY IF EXISTS no_such_idx", &[]).unwrap();
    db.execute("DROP INDEX CONCURRENTLY IF EXISTS no_such_schema.no_such_idx", &[]).unwrap();

    // Usunięcie wszystkich utworzonych indeksów
    for name in ["idx_v", "idx_expr", "idx_u", "idx_gin", "idx_gist", "idx_hnsw"] {
        db.execute(&format!("DROP INDEX CONCURRENTLY {name}"), &[]).unwrap();
        db.execute(&format!("DROP INDEX CONCURRENTLY IF EXISTS {name}"), &[]).unwrap();
    }
    db.check_integrity().unwrap();
}

#[test]
fn concurrent_writes_btree_unique_gin_gist_hnsw() {
    for concurrent_writes in [false, true] {
        for sync in [SyncMode::Normal, SyncMode::Full] {
            let db = Arc::new(
                Db::memory_with(Options {
                    concurrent_writes,
                    sync,
                    ..Options::default()
                })
                .unwrap(),
            );
            db.execute(
                "CREATE TABLE items (
                    id INT PRIMARY KEY,
                    k INT,
                    tag TEXT,
                    doc TSVECTOR,
                    pt POINT,
                    vec vector(8)
                )",
                &[],
            )
            .unwrap();
            db.execute(
                "INSERT INTO items
                 SELECT g, g * 3, 't' || (g % 17), to_tsvector('english', 'word' || (g % 50) || ' common'),
                        point(g % 100, (g / 100) % 100),
                        ARRAY[g::real / 1000.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7]::vector(8)
                 FROM generate_series(1, 2000) g",
                &[],
            )
            .unwrap();

            let stop = Arc::new(AtomicBool::new(false));
            let writes_done = Arc::new(AtomicUsize::new(0));
            let start = Arc::new(Barrier::new(3));
            let writers: Vec<_> = (0..2)
                .map(|tid| {
                    let db = db.clone();
                    let stop = stop.clone();
                    let writes_done = writes_done.clone();
                    let start = start.clone();
                    thread::spawn(move || {
                        start.wait();
                        let mut i = 0i32;
                        while !stop.load(Ordering::Relaxed) {
                            let id = 10_000 + tid * 100_000 + i;
                            let k = id * 3 + 1;
                            let tag = format!("w{tid}_{}", i % 11);
                            let doc = format!("word{} fresh{tid}", i % 40);
                            db.execute(
                                "INSERT INTO items VALUES ($1, $2, $3, to_tsvector('english', $4), point($5, $6), $7::vector(8))",
                                &[
                                    id.into(),
                                    k.into(),
                                    tag.into(),
                                    doc.into(),
                                    f64::from(i % 50).into(),
                                    f64::from(tid * 10).into(),
                                    format!("[{},0.2,0.3,0.4,0.5,0.6,0.7,0.8]", f64::from(i) / 500.0).into(),
                                ],
                            )
                            .unwrap();
                            if i % 3 == 0 {
                                db.execute("UPDATE items SET k = k + 2, tag = 'upd' WHERE id = $1", &[id.into()])
                                    .unwrap();
                            }
                            if i % 5 == 0 {
                                db.execute("DELETE FROM items WHERE id = $1", &[id.into()]).unwrap();
                            }
                            writes_done.fetch_add(1, Ordering::Relaxed);
                            i += 1;
                        }
                    })
                })
                .collect();

            start.wait();
            db.execute("CREATE INDEX CONCURRENTLY idx_k ON items (k)", &[]).unwrap();
            db.execute("CREATE UNIQUE INDEX CONCURRENTLY idx_u ON items (k)", &[]).unwrap();
            db.execute("CREATE INDEX CONCURRENTLY idx_gin ON items USING gin (doc)", &[]).unwrap();
            db.execute("CREATE INDEX CONCURRENTLY idx_gist ON items USING gist (pt)", &[]).unwrap();
            db.execute("CREATE INDEX CONCURRENTLY idx_hnsw ON items USING hnsw (vec vector_l2_ops)", &[])
                .unwrap();
            stop.store(true, Ordering::Relaxed);
            for w in writers {
                w.join().unwrap();
            }
            assert!(writes_done.load(Ordering::Relaxed) > 0, "writers should make progress");
            db.check_integrity().unwrap();

            // Porównaj wynik przez indeks z pełnym skanem
            assert_eq!(
                query_ids(&db, "SELECT id FROM items WHERE k >= 30 AND k <= 90 ORDER BY id"),
                query_ids(&db, "SELECT id FROM items WHERE k + 0 >= 30 AND k + 0 <= 90 ORDER BY id")
            );
            assert_eq!(
                count(&db, "SELECT count(*) FROM items WHERE doc @@ to_tsquery('english', 'word7')"),
                count(&db, "SELECT count(*) FROM items WHERE (doc || ''::tsvector) @@ to_tsquery('english', 'word7')")
            );
            assert!(count(&db, "SELECT count(*) FROM items WHERE pt <@ box '(0,0),(20,20)'") > 0);
            assert_eq!(
                query_ids(&db, "SELECT id FROM items ORDER BY vec <-> '[0.5,0.2,0.3,0.4,0.5,0.6,0.7,0.8]'::vector(8) LIMIT 5")
                    .len(),
                5
            );
            db.execute("DROP INDEX CONCURRENTLY idx_k", &[]).unwrap();
            db.check_integrity().unwrap();
        }
    }
}

#[test]
fn unique_violation_during_build_and_concurrent_drop_with_reader() {
    let db = Arc::new(Db::memory().unwrap());
    db.execute("CREATE TABLE u (id INT PRIMARY KEY, v INT)", &[]).unwrap();
    db.execute("INSERT INTO u SELECT g, g FROM generate_series(1, 500) g", &[]).unwrap();

    // Duplikat już w tabeli -> 23505, brak osieroconego indeksu
    db.execute("INSERT INTO u VALUES (999, 10)", &[]).unwrap();
    assert_eq!(err_code(db.execute("CREATE UNIQUE INDEX CONCURRENTLY u_v ON u (v)", &[])), "23505");
    assert_eq!(count(&db, "SELECT count(*) FROM pg_indexes WHERE indexname = 'u_v'"), 0);
    db.check_integrity().unwrap();

    // Usunięcie duplikatu pozwala zbudować indeks
    db.execute("DELETE FROM u WHERE id = 999", &[]).unwrap();
    db.execute("CREATE UNIQUE INDEX CONCURRENTLY u_v ON u (v)", &[]).unwrap();
    db.check_integrity().unwrap();

    // Czytelnik aktywny podczas DROP INDEX CONCURRENTLY
    let mut rows = db.query("SELECT id FROM u WHERE v >= 100 ORDER BY v", &[]).unwrap();
    let first = rows.next().unwrap().unwrap()[0].clone();
    assert_eq!(first, Value::Integer(100));
    db.execute("DROP INDEX CONCURRENTLY u_v", &[]).unwrap();
    let rest = rows.count();
    assert_eq!(rest, 400);
    assert_eq!(count(&db, "SELECT count(*) FROM pg_indexes WHERE indexname = 'u_v'"), 0);
    db.check_integrity().unwrap();

    // Równoległy TRUNCATE / ADD COLUMN podczas budowy
    let db2 = db.clone();
    let t = thread::spawn(move || {
        thread::sleep(Duration::from_millis(2));
        let _ = db2.execute("ALTER TABLE u ADD COLUMN extra INT DEFAULT 7", &[]);
    });
    db.execute("CREATE INDEX CONCURRENTLY u_v2 ON u (v)", &[]).unwrap();
    t.join().unwrap();
    db.check_integrity().unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM pg_indexes WHERE indexname = 'u_v2'"), 1);

    // Równoległy TRUNCATE podczas budowy indeksu
    let db3 = db.clone();
    let t2 = thread::spawn(move || {
        let _ = db3.execute("TRUNCATE u", &[]);
    });
    db.execute("CREATE INDEX CONCURRENTLY u_v3 ON u (v)", &[]).unwrap();
    t2.join().unwrap();
    db.check_integrity().unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM pg_indexes WHERE indexname = 'u_v3'"), 1);
}

#[test]
fn concurrent_unique_insert_conflict_and_cancel() {
    let db = Arc::new(Db::memory().unwrap());
    db.execute("CREATE TABLE cu (id INT PRIMARY KEY, v INT)", &[]).unwrap();
    db.execute("INSERT INTO cu SELECT g, g FROM generate_series(1, 3000) g", &[]).unwrap();

    // Przerwanie przez Interrupt (57014) nie zostawia śmieci ani uszkodzeń
    let intr = Arc::new(jadeite::Interrupt::default());
    let intr_bg = intr.clone();
    let db_bg = db.clone();
    let handle = thread::spawn(move || {
        intr_bg.run(None, || db_bg.execute("CREATE INDEX CONCURRENTLY cu_cancel ON cu (v)", &[]))
    });
    intr.cancel();
    if let Err(e) = handle.join().unwrap() {
        assert_eq!(e.sqlstate(), "57014");
    }
    db.check_integrity().unwrap();

    // Wstawienie duplikatu w trakcie budowy UNIQUE -> albo 23505, albo spójny indeks bez duplikatu
    let db_w = db.clone();
    let writer = thread::spawn(move || {
        let _ = db_w.execute("INSERT INTO cu VALUES (9000, 1)", &[]);
    });
    let res = db.execute("CREATE UNIQUE INDEX CONCURRENTLY cu_u ON cu (v)", &[]);
    writer.join().unwrap();
    match res {
        Ok(_) => assert_eq!(count(&db, "SELECT count(*) FROM cu WHERE v = 1"), 1),
        Err(e) => assert_eq!(e.sqlstate(), "23505"),
    }
    db.check_integrity().unwrap();
}

#[test]
fn audit_28f_concurrent_index_regressions() {
    // 1. Zaparkowany brudnopis (`concurrent_writes = true`) sprzed fazy 1 nie może zgubić wierszy.
    let opts = Options { concurrent_writes: true, ..Options::default() };
    let db = Arc::new(Db::memory_with(opts).unwrap());
    db.execute("CREATE TABLE pd (id INT PRIMARY KEY, v INT)", &[]).unwrap();
    db.execute("INSERT INTO pd SELECT g, g FROM generate_series(1, 200) g", &[]).unwrap();
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO pd VALUES (500, 999)", &[]).unwrap();
    // Budowa w osobnym wątku czeka na wyłączną fazę 1, potem brudnopis commituje.
    let db2 = db.clone();
    let build = thread::spawn(move || {
        db2.execute("CREATE INDEX CONCURRENTLY pd_v ON pd (v)", &[]).unwrap();
    });
    thread::sleep(Duration::from_millis(10));
    tx.commit().unwrap();
    build.join().unwrap();
    assert_eq!(query_ids(&db, "SELECT id FROM pd WHERE v = 999"), vec![500]);
    db.check_integrity().unwrap();

    // 2. Kontrola uprawnień w fazie 1 DROP INDEX CONCURRENTLY [IF EXISTS].
    let db = Db::memory().unwrap();
    let admin = db.session();
    admin.execute("CREATE SCHEMA secret", &[]).unwrap();
    admin.execute("CREATE TABLE secret.t (id INT PRIMARY KEY, v INT)", &[]).unwrap();
    admin.execute("CREATE INDEX secret_idx ON secret.t (v)", &[]).unwrap();
    admin.execute("CREATE ROLE reader LOGIN", &[]).unwrap();
    let user = db.session();
    user.execute("SET ROLE reader", &[]).unwrap();
    assert_eq!(err_code(user.execute("DROP INDEX CONCURRENTLY IF EXISTS secret.missing_idx", &[])), "42501");
    assert_eq!(err_code(user.execute("DROP INDEX CONCURRENTLY secret.missing_idx", &[])), "42501");
    assert_eq!(err_code(user.execute("DROP INDEX CONCURRENTLY secret.secret_idx", &[])), "42501");
    assert_eq!(err_code(user.execute("DROP INDEX CONCURRENTLY secret.t_pkey", &[])), "42501");

    // 3. Blokada dostępu do cudzej tabeli tymczasowej (pg_temp_N) w CONCURRENTLY.
    let s1 = db.session();
    let s2 = db.session();
    s1.execute("CREATE TEMP TABLE tmp_t (id INT PRIMARY KEY, v INT)", &[]).unwrap();
    let tmp_schema = match s1.query("SELECT nspname FROM pg_namespace WHERE oid = pg_my_temp_schema()", &[]).unwrap().next().unwrap().unwrap()[0].clone() {
        Value::Text(s) => s,
        other => panic!("expected text schema, got {other:?}"),
    };
    s1.execute("CREATE INDEX tmp_idx ON tmp_t (v)", &[]).unwrap();
    assert_eq!(err_code(s2.execute(&format!("CREATE INDEX CONCURRENTLY bad_ix ON {tmp_schema}.tmp_t (v)"), &[])), "0A000");
    assert_eq!(err_code(s2.execute(&format!("DROP INDEX CONCURRENTLY {tmp_schema}.tmp_idx"), &[])), "0A000");

    // 4. Ostrzeżenie `USING gist is ignored` emitowane tylko raz (nie w fazie 1 i 3).
    admin.execute("CREATE TABLE docs (id INT PRIMARY KEY, body tsvector)", &[]).unwrap();
    admin.execute("INSERT INTO docs VALUES (1, to_tsvector('simple', 'hello world'))", &[]).unwrap();
    let (res, notices) = jadeite::collect_notices(|| admin.execute("CREATE INDEX CONCURRENTLY docs_g ON docs USING gist (body)", &[]));
    res.unwrap();
    let gist_warns = notices.iter().filter(|n| n.message.contains("USING gist")).count();
    assert_eq!(gist_warns, 1, "expected exactly 1 USING gist warning, got {notices:?}");
    db.check_integrity().unwrap();
}
