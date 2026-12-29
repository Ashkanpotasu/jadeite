//! Skompresowane listy kluczy wierszy (*posting lists*) w indeksach GIN (0.16.0, krok 28c, format 32).

use std::sync::Arc;
use std::thread;

use jadeite::{Db, Options, Session};

fn one(s: &Session, sql: &str) -> String {
    s.query(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .map(|r| r.unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|"))
        .collect::<Vec<_>>()
        .join(";")
}

fn pg_pages(s: &Session, name: &str) -> i64 {
    let sql = format!("SELECT pg_relation_size('{name}')");
    one(s, &sql).parse::<i64>().unwrap() / 4096
}

#[test]
fn all_ops_classes_and_multicolumn() {
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("CREATE EXTENSION pg_trgm", &[]).unwrap();
    s.execute("CREATE EXTENSION hstore", &[]).unwrap();
    s.execute("CREATE EXTENSION ltree", &[]).unwrap();
    s.execute(
        "CREATE TABLE docs (
            id integer PRIMARY KEY,
            v tsvector,
            j jsonb,
            tags text[],
            grp integer,
            title text,
            kv hstore,
            path ltree,
            paths ltree[]
        )",
        &[],
    )
    .unwrap();
    s.execute(
        "INSERT INTO docs SELECT
            g,
            to_tsvector('simple', 'w' || (g % 20) || ' c' || (g % 5) || ' doc' || g),
            jsonb_build_object('k', g % 10, 't', 'tag' || (g % 7)),
            ARRAY['a' || (g % 8), 'b' || (g % 3)],
            g % 6,
            'hello_world_' || (g % 15) || '_end',
            hstore('k' || (g % 9), 'v' || (g % 4)),
            text2ltree('root.n' || (g % 5) || '.l' || g),
            ARRAY[text2ltree('p.x' || (g % 4)), text2ltree('p.y' || (g % 3))]
         FROM generate_series(1, 600) g",
        &[],
    )
    .unwrap();
    for sql in [
        "CREATE INDEX ix_v ON docs USING gin (v)",
        "CREATE INDEX ix_j ON docs USING gin (j)",
        "CREATE INDEX ix_jp ON docs USING gin (j jsonb_path_ops)",
        "CREATE INDEX ix_tags ON docs USING gin (tags)",
        "CREATE INDEX ix_grp ON docs USING gin (grp)",
        "CREATE INDEX ix_trgm ON docs USING gin (title gin_trgm_ops)",
        "CREATE INDEX ix_hstore ON docs USING gin (kv)",
        "CREATE INDEX ix_ltree ON docs USING gist (path)",
        "CREATE INDEX ix_ltrees ON docs USING gist (paths)",
        "CREATE INDEX ix_multi ON docs USING gin (v, grp)",
    ] {
        s.execute(sql, &[]).unwrap();
    }
    db.check_integrity().unwrap();

    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE v @@ 'c0'"), "120");
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE v @@ 'c0 & w0'"), "30");
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE j @> '{\"k\": 2}'"), "60");
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE j ? 't'"), "600");
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE tags @> ARRAY['a1', 'b1']"), "25");
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE tags && ARRAY['a0', 'a2']"), "150");
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE grp = 3"), "100");
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE title LIKE '%world_5%'"), "40");
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE kv @> 'k0=>v0'"), "16");
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE path <@ 'root.n2'"), "120");
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE paths @> ARRAY['p.x1'::ltree]"), "150");
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE v @@ 'c1' AND grp = 1"), "20");

    // UPDATE (diff), DELETE, REINDEX, VACUUM
    s.execute("UPDATE docs SET v = to_tsvector('simple', 'updated c9'), grp = 9 WHERE id <= 150", &[]).unwrap();
    s.execute("DELETE FROM docs WHERE id > 200 AND id <= 520", &[]).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE v @@ 'updated'"), "150");
    assert_eq!(one(&s, "SELECT count(*) FROM docs WHERE grp = 9"), "150");

    s.execute("VACUUM docs", &[]).unwrap();
    db.check_integrity().unwrap();
    s.execute("REINDEX TABLE docs", &[]).unwrap();
    db.check_integrity().unwrap();
}

#[test]
fn all_pk_types_and_build_order() {
    let db = Db::memory().unwrap();
    let s = db.session();

    // BIGINT PK (delta-varint 8B) + wstawianie w odwrotnej kolejności
    s.execute("CREATE TABLE p_big (id bigint PRIMARY KEY, v tsvector)", &[]).unwrap();
    s.execute("CREATE INDEX p_big_v ON p_big USING gin (v)", &[]).unwrap();
    s.execute("INSERT INTO p_big SELECT g * 100000, to_tsvector('simple', 'common k' || (g % 7)) FROM generate_series(500, 1, -1) g", &[]).unwrap();
    assert_eq!(one(&s, "SELECT count(*) FROM p_big WHERE v @@ 'common'"), "500");

    // Bez PK (ukryty _rowid)
    s.execute("CREATE TABLE p_none (v tsvector)", &[]).unwrap();
    s.execute("CREATE INDEX p_none_v ON p_none USING gin (v)", &[]).unwrap();
    s.execute("INSERT INTO p_none SELECT to_tsvector('simple', 'shared g' || (g % 5)) FROM generate_series(1, 400) g", &[]).unwrap();
    assert_eq!(one(&s, "SELECT count(*) FROM p_none WHERE v @@ 'shared'"), "400");

    // TEXT PK (front-coding)
    s.execute("CREATE TABLE p_text (id text PRIMARY KEY, v tsvector)", &[]).unwrap();
    s.execute("INSERT INTO p_text SELECT 'tenant-alpha-' || lpad(g::text, 6, '0'), to_tsvector('simple', 'tok x' || (g % 11)) FROM generate_series(1, 500) g", &[]).unwrap();
    s.execute("CREATE INDEX p_text_v ON p_text USING gin (v)", &[]).unwrap();
    assert_eq!(one(&s, "SELECT count(*) FROM p_text WHERE v @@ 'tok'"), "500");
    s.execute("DELETE FROM p_text WHERE id <= 'tenant-alpha-000250'", &[]).unwrap();
    s.execute("INSERT INTO p_text SELECT 'tenant-alpha-' || lpad((g * 2)::text, 6, '0'), to_tsvector('simple', 'tok y') FROM generate_series(1, 100) g", &[]).unwrap();
    assert_eq!(one(&s, "SELECT count(*) FROM p_text WHERE v @@ 'tok'"), "350");

    // UUID PK (front-coding)
    s.execute("CREATE TABLE p_uuid (id uuid PRIMARY KEY, v tsvector)", &[]).unwrap();
    s.execute("INSERT INTO p_uuid SELECT gen_random_uuid(), to_tsvector('simple', 'all z' || (g % 4)) FROM generate_series(1, 300) g", &[]).unwrap();
    s.execute("CREATE INDEX p_uuid_v ON p_uuid USING gin (v)", &[]).unwrap();
    assert_eq!(one(&s, "SELECT count(*) FROM p_uuid WHERE v @@ 'all'"), "300");

    // Złożony PK (tenant, id) (front-coding)
    s.execute("CREATE TABLE p_comp (tenant text, id integer, v tsvector, PRIMARY KEY (tenant, id))", &[]).unwrap();
    s.execute("CREATE INDEX p_comp_v ON p_comp USING gin (v)", &[]).unwrap();
    s.execute(
        "INSERT INTO p_comp SELECT 't' || (g % 5), g, to_tsvector('simple', 'comp w' || (g % 9)) FROM generate_series(1, 500) g",
        &[],
    )
    .unwrap();
    assert_eq!(one(&s, "SELECT count(*) FROM p_comp WHERE v @@ 'comp & w3'"), "56");
    s.execute("DELETE FROM p_comp WHERE id % 3 = 0", &[]).unwrap();
    s.execute("VACUUM p_comp", &[]).unwrap();

    db.check_integrity().unwrap();
}

#[test]
fn concurrent_writes_preserve_gin_postings() {
    let db = Arc::new(Db::memory_with(Options { concurrent_writes: true, ..Options::default() }).unwrap());
    db.execute("CREATE TABLE cw (id integer PRIMARY KEY, v tsvector)", &[]).unwrap();
    db.execute("CREATE INDEX cw_v ON cw USING gin (v)", &[]).unwrap();

    let handles: Vec<_> = (0..4)
        .map(|tid| {
            let db = db.clone();
            thread::spawn(move || {
                let s = db.session();
                for i in 0..80i32 {
                    let id = tid * 1000 + i;
                    let mut tx = s.begin_concurrent().unwrap();
                    tx.execute("INSERT INTO cw VALUES ($1, to_tsvector('simple', $2))", &[id.into(), format!("hot g{}", i % 5).into()]).unwrap();
                    if i % 3 == 0 {
                        tx.execute("UPDATE cw SET v = to_tsvector('simple', $2) WHERE id = $1", &[id.into(), format!("hot upd g{}", i % 5).into()]).unwrap();
                    }
                    if i % 5 == 0 {
                        tx.execute("DELETE FROM cw WHERE id = $1", &[id.into()]).unwrap();
                    }
                    tx.commit().unwrap();
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }

    db.check_integrity().unwrap();
    let s = db.session();
    let expected = one(&s, "SELECT count(*) FROM cw");
    assert_eq!(one(&s, "SELECT count(*) FROM cw WHERE v @@ 'hot'"), expected);
    assert_eq!(expected, "256");
}

#[test]
fn format14_upgrade_and_size_reduction() {
    let path = std::env::temp_dir().join(format!("jadeite-gin-f14-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    std::fs::write(&path, include_bytes!("data/format14.jdt")).unwrap();
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    let s = db.session();
    assert_eq!(one(&s, "SELECT id FROM doc WHERE v @@ 'kot:*' ORDER BY id"), "1;100");
    assert_eq!(one(&s, "SELECT id FROM doc WHERE j ? 'kot'"), "2");
    s.execute("REINDEX TABLE doc", &[]).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(one(&s, "SELECT id FROM doc WHERE v @@ 'kot:*' ORDER BY id"), "1;100");
    assert_eq!(one(&s, "SELECT id FROM doc WHERE j ? 'kot'"), "2");
    drop(s);
    drop(db);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));

    // Sprawdzenie rozmiaru indeksu GIN na 10 000 dokumentach × 10 słów.
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("SET maintenance_work_mem = '1MB'", &[]).unwrap();
    s.execute("CREATE TABLE big (id integer PRIMARY KEY, v tsvector)", &[]).unwrap();
    s.execute(
        "INSERT INTO big SELECT g, to_tsvector('simple',
            'w' || (g % 50) || ' w' || ((g * 3) % 100) || ' w' || ((g * 7) % 200) || ' w' || ((g * 11) % 300) || ' w' || ((g * 13) % 400) ||
            ' w' || ((g * 17) % 500) || ' w' || ((g * 19) % 600) || ' w' || ((g * 23) % 700) || ' w' || ((g * 29) % 800) || ' w' || ((g * 31) % 1000))
         FROM generate_series(1, 10000) g",
        &[],
    )
    .unwrap();
    s.execute("CREATE INDEX big_v ON big USING gin (v)", &[]).unwrap();
    db.check_integrity().unwrap();
    // Sprawdzenie rozmiaru indeksu GIN na 10 000 dokumentach × 10 słów (ok. 100 tys. par).
    // Bez kompresji to ~450-550 stron; skompresowane listy zajmują < 120 stron.
    let pages = pg_pages(&s, "big_v");
    assert!(pages > 0 && pages < 120, "expected compressed GIN index 1..119 pages, got {pages}");
    assert_eq!(one(&s, "SELECT count(*) FROM big WHERE v @@ 'w0'"), "200");
}

fn format32_fixture() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format32_gin_postings.jdt")
}

/// Uruchamiane ręcznie przy zmianie formatu: `cargo test -p jadeite --test gin_postings write_format32_gin_postings -- --ignored`.
#[test]
#[ignore = "writes tests/data/format32_gin_postings.jdt"]
fn write_format32_gin_postings() {
    let path = format32_fixture();
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let db = Db::open(&path).unwrap();
    let s = db.session();
    // 4-bajtowy klucz główny (delta-varint), singleton i front-coding (tekstowy klucz główny).
    s.execute("CREATE TABLE g4 (id integer PRIMARY KEY, v tsvector, tags text[])", &[]).unwrap();
    s.execute(
        "INSERT INTO g4 SELECT g, to_tsvector('simple', 'common w' || (g % 10) || CASE WHEN g = 1 THEN ' uniqueone' ELSE '' END),
         ARRAY['t' || (g % 5), 's' || (g % 3)] FROM generate_series(1, 200) g",
        &[],
    )
    .unwrap();
    s.execute("CREATE INDEX g4_multi ON g4 USING gin (v, tags)", &[]).unwrap();
    // 8-bajtowy klucz główny (delta-varint) + LIKE ... INCLUDING INDEXES.
    s.execute("CREATE TABLE g8 (id bigint PRIMARY KEY, v tsvector)", &[]).unwrap();
    s.execute("INSERT INTO g8 SELECT g::bigint * 100, to_tsvector('simple', 'alpha b' || (g % 7)) FROM generate_series(1, 150) g", &[]).unwrap();
    s.execute("CREATE INDEX g8_v ON g8 USING gin (v)", &[]).unwrap();
    s.execute("CREATE TABLE g8_like (LIKE g8 INCLUDING INDEXES)", &[]).unwrap();
    s.execute("INSERT INTO g8_like SELECT * FROM g8", &[]).unwrap();
    // Klucz tekstowy (front-coding).
    s.execute("CREATE TABLE gt (k text PRIMARY KEY, v tsvector)", &[]).unwrap();
    s.execute("INSERT INTO gt SELECT 'prefix_' || lpad(g::text, 4, '0'), to_tsvector('simple', 'fc k' || (g % 6)) FROM generate_series(1, 120) g", &[]).unwrap();
    s.execute("CREATE INDEX gt_v ON gt USING gin (v)", &[]).unwrap();
    // Tabela partycjonowana z indeksem GIN.
    s.execute("CREATE TABLE gp (id integer, p integer, v tsvector, PRIMARY KEY (p, id)) PARTITION BY LIST (p)", &[]).unwrap();
    s.execute("CREATE TABLE gp_0 PARTITION OF gp FOR VALUES IN (0)", &[]).unwrap();
    s.execute("CREATE TABLE gp_1 PARTITION OF gp FOR VALUES IN (1)", &[]).unwrap();
    s.execute("CREATE INDEX gp_v ON gp USING gin (v)", &[]).unwrap();
    s.execute("INSERT INTO gp SELECT g, g % 2, to_tsvector('simple', 'part p' || (g % 4)) FROM generate_series(1, 100) g", &[]).unwrap();
    drop(s);
    db.check_integrity().unwrap();
    drop(db);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

#[test]
fn format32_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-format32-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    std::fs::copy(format32_fixture(), &path).unwrap();
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    let s = db.session();
    assert_eq!(one(&s, "SELECT count(*) FROM g4 WHERE v @@ 'common'"), "200");
    assert_eq!(one(&s, "SELECT count(*) FROM g4 WHERE v @@ 'uniqueone'"), "1");
    assert_eq!(one(&s, "SELECT count(*) FROM g4 WHERE tags @> ARRAY['t0']"), "40");
    assert_eq!(one(&s, "SELECT count(*) FROM g8 WHERE v @@ 'alpha'"), "150");
    assert_eq!(one(&s, "SELECT count(*) FROM g8_like WHERE v @@ 'alpha'"), "150");
    assert_eq!(one(&s, "SELECT count(*) FROM gt WHERE v @@ 'fc'"), "120");
    assert_eq!(one(&s, "SELECT count(*) FROM gp WHERE v @@ 'part'"), "100");
    s.execute("INSERT INTO g8_like VALUES (999999, to_tsvector('simple', 'alpha added'))", &[]).unwrap();
    assert_eq!(one(&s, "SELECT count(*) FROM g8_like WHERE v @@ 'added'"), "1");
    drop(s);
    db.check_integrity().unwrap();
    drop(db);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}
