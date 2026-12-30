//! Rozlewanie dużych operacji na dysk (`work_mem`, `maintenance_work_mem`; 0.16.0, krok 28a).
//! Wszystkie testy różnicowe porównują wynik przy `work_mem = '64kB'` z wynikiem w pamięci (`64MB`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use jadeite::{Db, Error, Interrupt, Options, Session};

/// Chroni sprawdzanie braku resztkowych plików `jadeite-spill-{pid}-*` między równoległymi testami w tym pliku.
static TEMP_LOCK: Mutex<()> = Mutex::new(());

fn rows_text(s: &Session, sql: &str) -> Vec<String> {
    s.query(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .map(|r| {
            let r = r.unwrap_or_else(|e| panic!("{sql}: {e}"));
            r.values().iter().map(|v| if v.is_null() { "NULL".into() } else { v.to_string() }).collect::<Vec<_>>().join("|")
        })
        .collect()
}

fn one(s: &Session, sql: &str) -> String {
    rows_text(s, sql).join(";")
}

fn err_code(e: Error) -> String {
    match e {
        Error::Sql(s) => s.code.to_string(),
        other => other.sqlstate().into(),
    }
}

fn same_sorted(s: &Session, sql: &str) {
    s.execute("SET work_mem = '64MB'", &[]).unwrap();
    let mut mem = rows_text(s, sql);
    mem.sort();
    s.execute("SET work_mem = '64kB'", &[]).unwrap();
    let mut disk = rows_text(s, sql);
    disk.sort();
    assert_eq!(disk, mem, "mismatch (sorted) for: {sql}");
}

fn same_ordered(s: &Session, sql: &str) {
    s.execute("SET work_mem = '64MB'", &[]).unwrap();
    let mem = rows_text(s, sql);
    s.execute("SET work_mem = '64kB'", &[]).unwrap();
    let disk = rows_text(s, sql);
    assert_eq!(disk, mem, "mismatch (ordered) for: {sql}");
}

fn own_spill_files() -> Vec<std::path::PathBuf> {
    let prefix = format!("jadeite-spill-{}-", std::process::id());
    std::fs::read_dir(std::env::temp_dir())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&prefix)))
        .collect()
}

fn populate_big(db: &Db) {
    db.execute(
        "CREATE TABLE items (
            id integer PRIMARY KEY,
            grp integer,
            sk integer,
            label text,
            payload text,
            amt numeric(12,2),
            tags text[]
        )",
        &[],
    )
    .unwrap();
    db.execute(
        "INSERT INTO items
         SELECT
             g,
             CASE WHEN g % 37 = 0 THEN NULL ELSE (g * 73) % 900 END,
             CASE WHEN g % 10 < 7 THEN 1 ELSE (g * 17) % 150 END,
             CASE WHEN g % 19 = 0 THEN NULL ELSE 'lbl_' || lpad(((g * 29) % 500)::text, 4, '0') END,
             repeat(md5(g::text), 4),
             ((g * 31) % 10000)::numeric / 100,
             ARRAY['t' || (g % 13), 'u' || (g % 7)]
         FROM generate_series(1, 2200) g",
        &[],
    )
    .unwrap();
}

#[test]
fn settings_work_mem_and_maintenance_work_mem() {
    let db = Db::memory().unwrap();
    let s = db.session();

    assert_eq!(one(&s, "SHOW work_mem"), "4MB");
    assert_eq!(one(&s, "SHOW maintenance_work_mem"), "64MB");

    s.execute("SET work_mem = '64kB'", &[]).unwrap();
    assert_eq!(one(&s, "SHOW work_mem"), "64kB");
    s.execute("SET work_mem = 128", &[]).unwrap();
    assert_eq!(one(&s, "SHOW work_mem"), "128kB");
    s.execute("SET work_mem = '2MB'", &[]).unwrap();
    assert_eq!(one(&s, "SHOW work_mem"), "2MB");
    s.execute("SET work_mem = '1GB'", &[]).unwrap();
    assert_eq!(one(&s, "SHOW work_mem"), "1GB");
    s.execute("RESET work_mem", &[]).unwrap();
    assert_eq!(one(&s, "SHOW work_mem"), "4MB");

    s.execute("SET maintenance_work_mem = '1MB'", &[]).unwrap();
    assert_eq!(one(&s, "SHOW maintenance_work_mem"), "1MB");
    s.execute("RESET maintenance_work_mem", &[]).unwrap();
    assert_eq!(one(&s, "SHOW maintenance_work_mem"), "64MB");

    {
        let mut tx = s.begin().unwrap();
        tx.execute("SET LOCAL work_mem = '256kB'", &[]).unwrap();
        assert_eq!(
            tx.query("SHOW work_mem", &[]).unwrap().next().unwrap().unwrap().values()[0].to_string(),
            "256kB"
        );
        tx.rollback();
    }
    assert_eq!(one(&s, "SHOW work_mem"), "4MB");

    for bad in [
        "SET work_mem = '32kB'",
        "SET work_mem = '0'",
        "SET work_mem = 'abc'",
        "SET maintenance_work_mem = '512kB'",
        "SET maintenance_work_mem = '-1MB'",
    ] {
        let code = err_code(s.execute(bad, &[]).unwrap_err());
        assert_eq!(code, "22023", "{bad}");
    }

    assert_eq!(one(&s, "SELECT setting, context FROM pg_settings WHERE name = 'work_mem'"), "4MB|user");
    assert_eq!(one(&s, "SELECT setting, context FROM pg_settings WHERE name = 'maintenance_work_mem'"), "64MB|user");

    s.execute("CREATE ROLE spill_role", &[]).unwrap();
    s.execute("ALTER ROLE spill_role SET work_mem = '128kB'", &[]).unwrap();
    s.execute("ALTER ROLE spill_role SET maintenance_work_mem = '2MB'", &[]).unwrap();
    assert_eq!(one(&s, "SELECT rolconfig::text FROM pg_roles WHERE rolname = 'spill_role'"), "{work_mem=128kB,maintenance_work_mem=2MB}");
}

#[test]
fn order_by_spills_match_memory() {
    let _g = TEMP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let db = Db::memory().unwrap();
    populate_big(&db);
    let s = db.session();

    // Wieloprzebiegowe sortowanie zewnętrzne (przy 64kB powstaje wiele przebiegów).
    same_ordered(&s, "SELECT id, grp, label, payload, amt, tags FROM items ORDER BY payload DESC, id ASC");
    same_ordered(&s, "SELECT id, grp, label FROM items ORDER BY grp ASC NULLS FIRST, label DESC NULLS LAST, id ASC");
    same_ordered(&s, "SELECT id, label FROM items ORDER BY label COLLATE \"C\" ASC NULLS LAST, id DESC");
    same_ordered(&s, "SELECT id, payload FROM items ORDER BY payload ASC, id ASC LIMIT 50 OFFSET 1200");
    // Bez tiebreakera kolejność wierszy o tym samym `grp` nie jest określona — porównujemy posortowany zbiór par.
    same_sorted(&s, "SELECT id, grp FROM items ORDER BY grp ASC NULLS LAST FETCH FIRST 40 ROWS WITH TIES");
    // Kompleksowe typy w wierszu: numeric, text[], rekord, zakres, NULL, tekst.
    same_ordered(
        &s,
        "SELECT id, amt, tags, ROW(grp, label), int4range(id, id + 5), payload FROM items ORDER BY amt DESC, id ASC LIMIT 200",
    );
}

#[test]
fn group_by_and_grouping_sets_spill() {
    let _g = TEMP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let db = Db::memory().unwrap();
    populate_big(&db);
    let s = db.session();

    same_sorted(
        &s,
        "SELECT grp, count(*), sum(amt), count(DISTINCT sk), array_agg(id ORDER BY id)
         FROM items GROUP BY grp HAVING count(*) >= 2",
    );
    same_sorted(
        &s,
        "SELECT grp, label, count(*), max(payload) FROM items GROUP BY grp, label",
    );
    same_sorted(
        &s,
        "SELECT grp, sk, grouping(grp, sk), count(*), sum(amt)
         FROM items GROUP BY ROLLUP (grp, sk)",
    );
    same_sorted(
        &s,
        "SELECT grp, sk, grouping(grp), grouping(sk), count(*)
         FROM items GROUP BY CUBE (grp, sk)",
    );
    same_sorted(
        &s,
        "SELECT grp, label, count(*) FROM items GROUP BY GROUPING SETS ((grp, label), (grp), (label), ())",
    );
}

#[test]
fn distinct_spills_match_memory() {
    let _g = TEMP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let db = Db::memory().unwrap();
    populate_big(&db);
    let s = db.session();

    same_sorted(&s, "SELECT DISTINCT payload, grp FROM items");
    same_ordered(&s, "SELECT DISTINCT payload, grp, id FROM items ORDER BY payload DESC, id ASC");
    same_ordered(&s, "SELECT DISTINCT payload, id FROM items ORDER BY payload ASC, id ASC LIMIT 30 OFFSET 500");
    same_ordered(&s, "SELECT DISTINCT grp, label FROM items ORDER BY grp ASC NULLS FIRST, label ASC NULLS FIRST LIMIT 40");
    same_ordered(&s, "SELECT DISTINCT grp FROM items ORDER BY grp ASC NULLS LAST FETCH FIRST 10 ROWS WITH TIES");

    // Wymuszenie przejścia przez DistinctState::OrderedSpilled (szerokie wiersze > 64 KiB przed LIMIT/WITH TIES).
    db.execute("CREATE TABLE wide_dist (id integer, grp integer, p text)", &[]).unwrap();
    db.execute("INSERT INTO wide_dist SELECT g, g / 3, repeat(md5(g::text), 12) FROM generate_series(1, 600) g", &[]).unwrap();
    same_ordered(&s, "SELECT DISTINCT p, grp FROM wide_dist ORDER BY grp ASC, p ASC OFFSET 250 LIMIT 30");
    same_ordered(&s, "SELECT DISTINCT grp, repeat(md5(grp::text), 10) AS big FROM wide_dist ORDER BY grp ASC FETCH FIRST 180 ROWS WITH TIES");
}

#[test]
fn set_ops_spill_match_memory() {
    let _g = TEMP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE a (k text, p text)", &[]).unwrap();
    db.execute("CREATE TABLE b (k text, p text)", &[]).unwrap();
    db.execute(
        "INSERT INTO a SELECT 'k' || (g % 1100), repeat(md5((g % 1100)::text), 4) FROM generate_series(1, 2200) g",
        &[],
    )
    .unwrap();
    db.execute(
        "INSERT INTO b SELECT 'k' || (g % 1100 + 300), repeat(md5((g % 1100 + 300)::text), 4) FROM generate_series(1, 2000) g",
        &[],
    )
    .unwrap();
    let s = db.session();

    same_sorted(&s, "SELECT k, p FROM a UNION SELECT k, p FROM b");
    same_sorted(&s, "SELECT k, p FROM a INTERSECT SELECT k, p FROM b");
    same_sorted(&s, "SELECT k, p FROM a INTERSECT ALL SELECT k, p FROM b");
    same_sorted(&s, "SELECT k, p FROM a EXCEPT SELECT k, p FROM b");
    same_sorted(&s, "SELECT k, p FROM a EXCEPT ALL SELECT k, p FROM b");
}

#[test]
fn joins_spill_match_memory() {
    let _g = TEMP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE jl (id integer, k integer, p text)", &[]).unwrap();
    db.execute("CREATE TABLE jr (id integer, k integer, p text)", &[]).unwrap();
    db.execute(
        "INSERT INTO jl SELECT g, CASE WHEN g % 15 = 0 THEN NULL WHEN g % 3 = 0 THEN 7 ELSE g % 600 END, repeat(md5(g::text), 5)
         FROM generate_series(1, 900) g",
        &[],
    )
    .unwrap();
    db.execute(
        "INSERT INTO jr SELECT g, CASE WHEN g % 13 = 0 THEN NULL WHEN g % 4 = 0 THEN 7 ELSE (g + 250) % 700 END, repeat(md5((g + 5000)::text), 5)
         FROM generate_series(1, 800) g",
        &[],
    )
    .unwrap();
    // Pusta tabela do testów skrajnych.
    let s = db.session();

    // Grace Hash Join dla INNER / LEFT / RIGHT / FULL z NULL-ami, duplikatami i skosem na k=7.
    same_sorted(&s, "SELECT jl.id, jr.id FROM jl INNER JOIN jr ON jl.k = jr.k WHERE jl.id <= 150 AND jr.id <= 150");
    same_sorted(&s, "SELECT jl.id, jr.id FROM jl LEFT JOIN jr ON jl.k = jr.k AND jl.id % 2 = jr.id % 2 WHERE jl.id <= 120");
    same_sorted(&s, "SELECT jl.id, jr.id FROM jl RIGHT JOIN jr ON jl.k = jr.k AND jl.id % 2 = jr.id % 2 WHERE jr.id <= 120");
    same_sorted(
        &s,
        "SELECT jl.id, jr.id FROM (SELECT * FROM jl WHERE id <= 400) jl
         FULL JOIN (SELECT * FROM jr WHERE id <= 400) jr ON jl.k = jr.k",
    );
    // Skos kluczy (wszystkie wiersze mają ten sam klucz → trafia w rekurencyjny podział i MAX_SPILL_DEPTH).
    db.execute("CREATE TABLE skew_l (id integer, k text, p text)", &[]).unwrap();
    db.execute("CREATE TABLE skew_r (id integer, k text, p text)", &[]).unwrap();
    db.execute("INSERT INTO skew_l SELECT g, 'same', repeat('x', 200) FROM generate_series(1, 100) g", &[]).unwrap();
    db.execute("INSERT INTO skew_r SELECT g, 'same', repeat('y', 200) FROM generate_series(1, 400) g", &[]).unwrap();
    same_sorted(&s, "SELECT l.id, r.id FROM skew_l l INNER JOIN skew_r r ON l.k = r.k WHERE l.id <= 10");

    // Non-equi Nested Loop przelany na dysk (LEFT / RIGHT / FULL).
    db.execute("CREATE TABLE nl_l (id integer, v integer, p text)", &[]).unwrap();
    db.execute("CREATE TABLE nl_r (id integer, v integer, p text)", &[]).unwrap();
    db.execute("INSERT INTO nl_l SELECT g, g * 2, repeat('a', 300) FROM generate_series(1, 40) g", &[]).unwrap();
    db.execute("INSERT INTO nl_r SELECT g, g + 50, repeat('b', 300) FROM generate_series(1, 300) g", &[]).unwrap();
    same_sorted(&s, "SELECT l.id, r.id FROM nl_l l LEFT JOIN nl_r r ON r.v < l.v AND r.id <= 10");
    same_sorted(&s, "SELECT l.id, r.id FROM nl_l l RIGHT JOIN nl_r r ON r.v = l.v + 50 AND l.id <= 10 WHERE r.id <= 60");
    same_sorted(&s, "SELECT l.id, r.id FROM (SELECT * FROM nl_l WHERE id <= 20) l FULL JOIN nl_r r ON r.v < l.v AND r.id <= 5 WHERE coalesce(r.id, 0) <= 50");

    // Pusta lewa strona dla RIGHT i FULL (zarówno Grace Hash Join, jak i przelany Nested Loop).
    db.execute("CREATE TABLE empty_l (id integer, k integer, p text)", &[]).unwrap();
    same_sorted(&s, "SELECT l.id, r.id FROM empty_l l RIGHT JOIN jr r ON l.k = r.k WHERE r.id <= 120");
    same_sorted(&s, "SELECT l.id, r.id FROM empty_l l FULL JOIN jr r ON l.k = r.k WHERE r.id <= 120");
    same_sorted(&s, "SELECT l.id, r.id FROM empty_l l RIGHT JOIN nl_r r ON r.v > l.k");
    same_sorted(&s, "SELECT l.id, r.id FROM empty_l l FULL JOIN nl_r r ON r.v > l.k");
}

#[test]
fn cte_cursor_tx_returning_and_indexes_spill() {
    let _g = TEMP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let db = Db::memory().unwrap();
    populate_big(&db);
    let s = db.session();
    s.execute("SET work_mem = '64kB'", &[]).unwrap();
    s.execute("SET maintenance_work_mem = '1MB'", &[]).unwrap();

    // Zmaterializowane WITH CTE czytane dwukrotnie.
    assert_eq!(
        one(
            &s,
            "WITH big AS MATERIALIZED (SELECT id, payload FROM items)
             SELECT (SELECT count(*) FROM big), (SELECT count(*) FROM big WHERE id > 1000)"
        ),
        "2200|1200"
    );

    // Kursor przewijany (SCROLL WITH HOLD) + WHERE CURRENT OF.
    let p1500 = one(&s, "SELECT payload FROM items WHERE id = 1500");
    let p1499 = one(&s, "SELECT payload FROM items WHERE id = 1499");
    let p2200 = one(&s, "SELECT payload FROM items WHERE id = 2200");
    let p5 = one(&s, "SELECT payload FROM items WHERE id = 5");
    let p10 = one(&s, "SELECT payload FROM items WHERE id = 10");
    {
        let mut tx = s.begin().unwrap();
        tx.execute("DECLARE c SCROLL CURSOR WITH HOLD FOR SELECT id, payload FROM items ORDER BY id", &[]).unwrap();
        let tx_one = |tx: &mut jadeite::Transaction, sql: &str| {
            tx.query(sql, &[])
                .unwrap()
                .map(|r| r.unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|"))
                .collect::<Vec<_>>()
                .join(";")
        };
        assert_eq!(tx_one(&mut tx, "FETCH ABSOLUTE 1500 FROM c"), format!("1500|{p1500}"));
        assert_eq!(tx_one(&mut tx, "FETCH PRIOR FROM c"), format!("1499|{p1499}"));
        assert_eq!(tx_one(&mut tx, "FETCH LAST FROM c"), format!("2200|{p2200}"));
        assert_eq!(tx_one(&mut tx, "FETCH ABSOLUTE 5 FROM c"), format!("5|{p5}"));
        assert_eq!(tx.query("FETCH BACKWARD 3 FROM c", &[]).unwrap().count(), 3);
        tx.commit().unwrap();
    }
    assert_eq!(one(&s, "FETCH ABSOLUTE 10 FROM c"), format!("10|{p10}"));
    s.execute("CLOSE c", &[]).unwrap();
    {
        let mut tx = s.begin().unwrap();
        tx.execute("DECLARE u CURSOR FOR SELECT id, payload FROM items", &[]).unwrap();
        for _ in 0..1200 {
            tx.query("FETCH NEXT FROM u", &[]).unwrap().count();
        }
        assert_eq!(tx.execute("UPDATE items SET label = 'cursor_hit' WHERE CURRENT OF u", &[]).unwrap(), 1);
        tx.execute("CLOSE u", &[]).unwrap();
        tx.rollback();
    }

    // Duży SELECT wewnątrz transakcji zapisu.
    {
        let mut tx = s.begin().unwrap();
        tx.execute("INSERT INTO items (id, grp, sk, label, payload, amt, tags) VALUES (9999, 1, 1, 'new', repeat('z', 128), 1.00, ARRAY['x'])", &[])
            .unwrap();
        assert_eq!(tx.query("SELECT id, payload FROM items ORDER BY id", &[]).unwrap().count(), 2201);
        tx.rollback();
    }

    // Duży UPDATE / DELETE / INSERT ... RETURNING.
    assert_eq!(rows_text(&s, "UPDATE items SET sk = sk + 1 RETURNING id, payload").len(), 2200);
    s.execute("CREATE TABLE items_copy (id integer, payload text)", &[]).unwrap();
    assert_eq!(rows_text(&s, "INSERT INTO items_copy SELECT id, payload FROM items RETURNING id, payload").len(), 2200);
    assert_eq!(rows_text(&s, "DELETE FROM items_copy RETURNING id, payload").len(), 2200);

    // Budowa indeksów z maintenance_work_mem = '1MB'.
    db.execute("CREATE TABLE idx_big (id integer PRIMARY KEY, u text, body text, tags text[], rng int4range)", &[]).unwrap();
    db.execute(
        "INSERT INTO idx_big SELECT g, 'u' || lpad(g::text, 8, '0'), repeat(md5(g::text), 8), ARRAY['a' || (g % 50), 'b' || (g % 30)], int4range(g, g + 10)
         FROM generate_series(1, 5500) g",
        &[],
    )
    .unwrap();
    s.execute("CREATE INDEX idx_big_body ON idx_big (body)", &[]).unwrap();
    s.execute("CREATE UNIQUE INDEX idx_big_u ON idx_big (u)", &[]).unwrap();
    s.execute("CREATE INDEX idx_big_tags ON idx_big USING gin (tags)", &[]).unwrap();
    s.execute("CREATE INDEX idx_big_rng ON idx_big USING gist (rng)", &[]).unwrap();
    s.execute("REINDEX TABLE idx_big", &[]).unwrap();
    assert_eq!(one(&s, "SELECT count(*) FROM idx_big WHERE u = 'u00004321'"), "1");
    assert_eq!(one(&s, "SELECT count(*) FROM idx_big WHERE tags @> ARRAY['a10']"), "110");
    assert_eq!(one(&s, "SELECT count(*) FROM idx_big WHERE rng && int4range(100, 105)"), "14");

    // Duplikat przy CREATE UNIQUE INDEX daje 23505.
    assert_eq!(err_code(s.execute("INSERT INTO idx_big VALUES (9999, 'u00000001', 'dup', ARRAY[]::text[], int4range(1, 2))", &[]).unwrap_err()), "23505");
    s.execute("DROP INDEX idx_big_u", &[]).unwrap();
    s.execute("INSERT INTO idx_big VALUES (9999, 'u00000001', 'dup', ARRAY[]::text[], int4range(1, 2))", &[]).unwrap();
    assert_eq!(err_code(s.execute("CREATE UNIQUE INDEX idx_big_u ON idx_big (u)", &[]).unwrap_err()), "23505");
}

#[test]
fn encrypted_spill_and_cleanup() {
    let _g = TEMP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("jadeite-spill-enc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("enc.jdt");

    let opts = Options::new().password("super-secret-pass");
    let db = Db::open_with(&path, opts).unwrap();
    populate_big(&db);
    let s = db.session();

    same_ordered(&s, "SELECT id, payload FROM items ORDER BY payload DESC, id ASC");
    same_sorted(&s, "SELECT grp, count(*), max(payload) FROM items GROUP BY grp");
    same_sorted(&s, "SELECT a.id, b.id FROM items a INNER JOIN items b ON a.grp = b.grp WHERE a.id <= 50 AND b.id <= 50");

    s.execute("SET maintenance_work_mem = '1MB'", &[]).unwrap();
    db.execute("CREATE TABLE enc_idx (id integer PRIMARY KEY, b text)", &[]).unwrap();
    db.execute("INSERT INTO enc_idx SELECT g, repeat(md5(g::text), 8) FROM generate_series(1, 5000) g", &[]).unwrap();
    s.execute("CREATE INDEX enc_idx_b ON enc_idx (b)", &[]).unwrap();
    assert_eq!(one(&s, "SELECT count(*) FROM enc_idx WHERE b = repeat(md5('123'), 8)"), "1");

    // Regresja 28f: DECLARE CURSOR w transakcji zapisu z wynikiem > 4 MiB na bazie szyfrowanej
    // nie może ponownie przelewać wyniku bez szyfrowania.
    db.execute("CREATE TABLE enc_big (id integer, body text)", &[]).unwrap();
    db.execute("INSERT INTO enc_big SELECT g, repeat(md5(g::text), 40) FROM generate_series(1, 3600) g", &[]).unwrap();
    s.execute("SET work_mem = '64kB'", &[]).unwrap();
    {
        let mut tx = s.begin().unwrap();
        tx.execute("INSERT INTO enc_big VALUES (99999, repeat('s', 64))", &[]).unwrap();
        tx.execute("DECLARE ec CURSOR FOR SELECT id, body FROM enc_big ORDER BY id", &[]).unwrap();
        let mut count = 0usize;
        loop {
            let n = tx.query("FETCH 500 FROM ec", &[]).unwrap().count();
            if n == 0 {
                break;
            }
            count += n;
        }
        assert_eq!(count, 3601);
        tx.execute("CLOSE ec", &[]).unwrap();
        tx.rollback();
    }

    drop(s);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);

    let leftovers = own_spill_files();
    assert!(leftovers.is_empty(), "leftover spill files: {leftovers:?}");
}

#[test]
fn interrupt_during_spilled_sort_and_join() {
    let _g = TEMP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE big_int (id integer, p text)", &[]).unwrap();
    db.execute("INSERT INTO big_int SELECT g, repeat(md5(g::text), 6) FROM generate_series(1, 4000) g", &[]).unwrap();
    let s = db.session();
    s.execute("SET work_mem = '64kB'", &[]).unwrap();

    // Sortowanie przerwane natychmiast ustawionym tokenem przerwania (powinno zwrócić 57014).
    let tok = Arc::new(Interrupt::default());
    tok.cancel();
    let e = tok.run(None, || s.query("SELECT id, p FROM big_int ORDER BY p DESC, id ASC", &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>())).unwrap_err();
    assert_eq!(err_code(e), "57014");

    // Sortowanie/złączenie przerwane po krótkim czasie.
    let tok = Arc::new(Interrupt::default());
    let e = tok
        .run(Some(Duration::from_millis(5)), || {
            s.query("SELECT a.id FROM big_int a INNER JOIN big_int b ON a.id % 5 = b.id % 5", &[])
                .and_then(|r| r.collect::<Result<Vec<_>, _>>())
        })
        .unwrap_err();
    assert_eq!(err_code(e), "57014");

    let leftovers = own_spill_files();
    assert!(leftovers.is_empty(), "leftover spill files after interrupt: {leftovers:?}");
}

/// ORDER BY z indeksu pierwszej tabeli JOIN-a: gdy złączenie przelewa się na dysk, nie może zgubić tej kolejności (0.16.0 i 0.17.0
/// zwracały wtedy pomieszane wiersze, a z LIMIT nie te, co trzeba). Zapytania są losowe, a kolumny z ORDER BY porównywane po kolei.
#[test]
fn joins_keep_the_order_of_the_first_table() {
    let _guard = TEMP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let db = Db::memory().unwrap();
    let s = db.session();
    for sql in [
        "CREATE TABLE a (id int PRIMARY KEY, k int, m int, t text)",
        "CREATE TABLE b (x int, y text)",
        "CREATE TABLE c (x int, z text)",
        "INSERT INTO a SELECT g, CASE WHEN g % 11 <> 0 THEN (g * 7919) % 2503 END, g % 40, 'a' || g FROM generate_series(1, 2500) g",
        "INSERT INTO b SELECT (g * 31) % 2503, repeat('y', 40) || g FROM generate_series(1, 2600) g",
        "INSERT INTO c SELECT CASE WHEN g % 9 <> 0 THEN g % 1200 END, repeat('z', 50) || g FROM generate_series(1, 2000) g",
        "CREATE INDEX a_m ON a (m, id)",
        "CREATE INDEX a_k ON a (k)",
    ] {
        s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    let mut state = 0x1616_2026_1230_0001u64;
    let mut pick = |n: u64| {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D) % n
    };
    let mut complete = 0;
    for _ in 0..if cfg!(debug_assertions) { 25 } else { 80 } {
        let (keys, order) = [
            ("a.id", "a.id"), ("a.id", "a.id DESC"), ("a.m, a.id", "a.m, a.id"), ("a.m, a.id", "a.m DESC, a.id DESC"), ("a.k", "a.k"),
        ][pick(5) as usize];
        let left = |n| if n == 0 { "LEFT " } else { "" };
        let mut from = format!("a {}JOIN b ON b.x = a.k", left(pick(2)));
        if pick(2) == 0 {
            from += &format!(" {}JOIN c ON c.x = a.id", left(pick(2)));
        }
        let filter = ["", " WHERE a.id > 300", " WHERE a.m < 30", " WHERE length(b.y) > 41"][pick(4) as usize];
        let limit = ["", "", " LIMIT 40", " LIMIT 700 OFFSET 150", " FETCH FIRST 9 ROWS WITH TIES"][pick(5) as usize];
        // tylko klucze sortowania: wiersze o równych kluczach mogą stać w dowolnej kolejności
        same_ordered(&s, &format!("SELECT {keys} FROM {from}{filter} ORDER BY {order}{limit}"));
        if limit.is_empty() {
            let wide = format!("SELECT {keys}, a.t, b.y FROM {from}{filter} ORDER BY {order}");
            same_sorted(&s, &wide);
            complete += 1;
        }
    }
    assert!(complete > 5);
}
