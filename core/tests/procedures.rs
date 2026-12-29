//! Testy procedur (`CREATE/DROP PROCEDURE`, `DROP ROUTINE`, `CALL`), bloków `DO` oraz `COMMIT`/`ROLLBACK` (0.9.0, 21g).

use jadeite::{Db, SqlError};

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    for sql in setup {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    db.query(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .map(|r| r.unwrap().values().iter().map(ToString::to_string).collect::<Vec<_>>().join("|"))
        .collect()
}

fn one(db: &Db, sql: &str) -> String {
    let list = rows(db, sql);
    assert_eq!(list.len(), 1, "{sql}: {list:?}");
    list.into_iter().next().unwrap()
}

fn fail(db: &Db, sql: &str) -> SqlError {
    match db.execute(sql, &[]) {
        Err(jadeite::Error::Sql(e)) => *e,
        other => panic!("{sql}: expected SQL error, got {other:?}"),
    }
}

#[test]
fn do_blocks_and_tx_control() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
    ]);
    db.execute(
        "DO $$
        BEGIN
            FOR i IN 1..5 LOOP
                INSERT INTO t VALUES (i, i * 10);
                IF i % 2 = 0 THEN
                    COMMIT;
                END IF;
            END LOOP;
            INSERT INTO t VALUES (99, 99);
            ROLLBACK;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|10", "2|20", "3|30", "4|40"]);

    // COMMIT/ROLLBACK rejected inside explicit transaction (2D000)
    let mut tx = db.begin().unwrap();
    let e = tx.execute("DO $$ BEGIN COMMIT; END $$", &[]).unwrap_err();
    assert_eq!(e.sqlstate(), "2D000");
    drop(tx);

    // COMMIT/ROLLBACK rejected inside EXCEPTION block (2D000)
    assert_eq!(
        fail(&db, "DO $$ BEGIN BEGIN INSERT INTO t VALUES (50, 50); COMMIT; EXCEPTION WHEN unique_violation THEN NULL; END; END $$").code,
        "2D000"
    );

    // DO LANGUAGE sql -> 0A000, unknown language -> 42704
    assert_eq!(fail(&db, "DO LANGUAGE sql $$ SELECT 1 $$").code, "0A000");
    assert_eq!(fail(&db, "DO LANGUAGE perl $$ print 1 $$").code, "42704");
}

#[test]
fn create_call_drop_and_overloading() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE log (msg TEXT)",
        "CREATE PROCEDURE add_item(p_id INT, p_v INT) LANGUAGE plpgsql AS $$
        BEGIN
            INSERT INTO t VALUES (p_id, p_v);
            COMMIT;
        END $$",
        "CREATE PROCEDURE add_item(p_id INT) LANGUAGE sql AS $$
            INSERT INTO t VALUES (p_id, 0);
        $$",
        "CREATE FUNCTION add_one(x INT) RETURNS INT LANGUAGE sql AS $$ SELECT x + 1 $$",
    ]);

    // Wrong attributes on procedure
    assert_eq!(fail(&db, "CREATE PROCEDURE bad() RETURNS int LANGUAGE sql AS 'SELECT 1'").code, "42601");
    assert_eq!(fail(&db, "CREATE PROCEDURE bad() IMMUTABLE LANGUAGE sql AS 'SELECT 1'").code, "42P13");
    assert_eq!(fail(&db, "CREATE PROCEDURE bad() STRICT LANGUAGE sql AS 'SELECT 1'").code, "42P13");

    // Wrong kind calls/drops -> 42809
    assert_eq!(db.query("SELECT add_item(1)", &[]).err().unwrap().sqlstate(), "42809");
    assert_eq!(fail(&db, "CALL add_one(1)").code, "42809");
    assert_eq!(fail(&db, "DROP FUNCTION add_item(int)").code, "42809");
    assert_eq!(fail(&db, "DROP PROCEDURE add_one(int)").code, "42809");
    assert_eq!(fail(&db, "CREATE OR REPLACE FUNCTION add_item(p_id INT) RETURNS void LANGUAGE sql AS 'SELECT 1'").code, "42809");

    // Valid calls
    db.execute("CALL add_item(1, 10)", &[]).unwrap();
    db.execute("CALL add_item(2)", &[]).unwrap();
    db.execute("CALL public.add_item($1, $2)", &[3.into(), 30.into()]).unwrap();
    assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|10", "2|0", "3|30"]);

    // information_schema.routines reports PROCEDURE with NULL return type
    assert_eq!(
        rows(&db, "SELECT routine_name, routine_type, coalesce(data_type, 'NULL'), coalesce(type_udt_name, 'NULL') FROM information_schema.routines ORDER BY specific_name"),
        [
            "add_item|PROCEDURE|NULL|NULL",
            "add_item|PROCEDURE|NULL|NULL",
            "add_one|FUNCTION|integer|int4",
        ]
    );

    // Nested CALL + COMMIT + DROP ROUTINE
    db.execute("CREATE PROCEDURE wrapper(p_id INT) LANGUAGE plpgsql AS $$ BEGIN CALL add_item(p_id, p_id * 5); END $$", &[]).unwrap();
    db.execute("CALL wrapper(4)", &[]).unwrap();
    assert_eq!(one(&db, "SELECT v FROM t WHERE id = 4"), "20");

    db.execute("DROP PROCEDURE add_item(int)", &[]).unwrap();
    db.execute("DROP ROUTINE wrapper(int), add_one(int)", &[]).unwrap();
    assert_eq!(one(&db, "SELECT count(*) FROM information_schema.routines"), "1");
}

#[test]
fn partial_commit_durability_and_deferred_fk() {
    let path = std::env::temp_dir().join(format!("jadeite-proc-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    {
        let db = Db::open(&path).unwrap();
        db.execute("CREATE TABLE p (id INT PRIMARY KEY)", &[]).unwrap();
        db.execute("CREATE TABLE c (id INT PRIMARY KEY, pid INT REFERENCES p(id) DEFERRABLE INITIALLY DEFERRED)", &[]).unwrap();
        db.execute(
            "CREATE PROCEDURE partial() LANGUAGE plpgsql AS $$
            BEGIN
                INSERT INTO p VALUES (1);
                COMMIT;
                INSERT INTO p VALUES (2);
                RAISE EXCEPTION 'fail after commit';
            END $$",
            &[],
        ).unwrap();
        assert_eq!(fail(&db, "CALL partial()").code, "P0001");
        assert_eq!(rows(&db, "SELECT id FROM p"), ["1"]);

        // Deferred FK checked on procedure COMMIT
        db.execute(
            "CREATE PROCEDURE bad_fk() LANGUAGE plpgsql AS $$
            BEGIN
                INSERT INTO c VALUES (10, 999);
                COMMIT;
            END $$",
            &[],
        ).unwrap();
        assert_eq!(fail(&db, "CALL bad_fk()").code, "23503");

        // Good deferred FK committed cleanly
        db.execute(
            "CREATE PROCEDURE good_fk() LANGUAGE plpgsql AS $$
            BEGIN
                INSERT INTO c VALUES (10, 2);
                INSERT INTO p VALUES (2);
                COMMIT;
            END $$",
            &[],
        ).unwrap();
        db.execute("CALL good_fk()", &[]).unwrap();
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert_eq!(rows(&db, "SELECT id FROM p ORDER BY id"), ["1", "2"]);
        assert_eq!(rows(&db, "SELECT id, pid FROM c"), ["10|2"]);
        db.execute("CALL partial()", &[]).err().unwrap();
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn describe_call_infers_parameter_types() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, label TEXT)",
        "CREATE PROCEDURE put_item(a INT, b TEXT) LANGUAGE plpgsql AS $$ BEGIN INSERT INTO t VALUES (a, b); END $$",
    ]);
    let tx = db.read();
    let d = tx.describe_for_ffi("CALL put_item($1, $2)", &[jadeite::Value::Null, jadeite::Value::Null]).unwrap();
    assert_eq!(d.params, vec![jadeite::DataType::Integer, jadeite::DataType::Text]);
    assert!(d.columns.is_none());
}

/// Po `COMMIT` zaczyna się nowa transakcja: nowe `now()` (także w wołanych funkcjach), kursory zamknięte, zatwierdzone dane zostają.
#[test]
fn commit_starts_a_new_transaction() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "CREATE FUNCTION f_now() RETURNS timestamptz LANGUAGE sql AS 'SELECT now()'",
        "CREATE PROCEDURE p(text) LANGUAGE plpgsql AS $$ BEGIN INSERT INTO t VALUES ($1::int); END $$",
    ]);
    db.execute(
        "DO $$
         DECLARE a timestamptz := now(); b timestamptz; c CURSOR FOR SELECT 1; x int;
         BEGIN
             PERFORM count(*) FROM generate_series(1, 20000);
             COMMIT;
             b := f_now();
             IF b <= a OR b <> now() THEN RAISE 'now: % % %', a, b, now(); END IF;
             OPEN c;
             ROLLBACK;
             BEGIN
                 FETCH c INTO x;
                 RAISE 'cursor still open';
             EXCEPTION WHEN invalid_cursor_name THEN NULL;
             END;
             CALL p('7');
         END $$",
        &[],
    )
    .unwrap();
    assert_eq!(one(&db, "SELECT id FROM t"), "7");

    // pętla po tabeli, którą sama zatwierdza po kawałku
    db.execute("INSERT INTO t SELECT g FROM generate_series(100, 1100) g", &[]).unwrap();
    db.execute("DO $$ DECLARE r record; BEGIN FOR r IN SELECT id FROM t LOOP UPDATE t SET id = -r.id WHERE id = r.id; IF r.id % 100 = 0 THEN COMMIT; END IF; END LOOP; END $$", &[]).unwrap();
    assert_eq!(one(&db, "SELECT count(*) || ',' || max(id) FROM t"), "1002,-7");
    // DDL przed COMMIT i po nim
    db.execute("DO $$ DECLARE n int; BEGIN EXECUTE 'CREATE TABLE a (x int)'; COMMIT; EXECUTE 'INSERT INTO a VALUES (1)'; EXECUTE 'DROP TABLE a'; ROLLBACK; EXECUTE 'SELECT count(*) FROM a' INTO n; IF n <> 0 THEN RAISE 'n = %', n; END IF; END $$", &[]).unwrap();
    assert_eq!(one(&db, "SELECT count(*) FROM a"), "0");
    db.check_integrity().unwrap();

    // COMMIT niedozwolony: funkcja, wywołanie z funkcji, EXECUTE
    for body in ["PERFORM bad()", "EXECUTE 'CALL bad_p()'", "PERFORM indirect()"] {
        db.execute("CREATE OR REPLACE FUNCTION bad() RETURNS void LANGUAGE plpgsql AS 'BEGIN COMMIT; END'", &[]).unwrap();
        db.execute("CREATE OR REPLACE PROCEDURE bad_p() LANGUAGE plpgsql AS 'BEGIN COMMIT; END'", &[]).unwrap();
        db.execute("CREATE OR REPLACE FUNCTION indirect() RETURNS void LANGUAGE plpgsql AS 'BEGIN CALL bad_p(); END'", &[]).unwrap();
        assert_eq!(fail(&db, &format!("DO $$ BEGIN {body}; END $$")).code, "2D000", "{body}");
    }
    // błąd w treści zagnieżdżonego DO wychodzi przy wykonaniu
    db.execute("CREATE PROCEDURE later() LANGUAGE plpgsql AS $$ BEGIN DO 'to nie jest kod'; END $$", &[]).unwrap();
    let e = fail(&db, "CALL later()");
    assert_eq!(e.code, "42601");
    assert_eq!(
        e.context.as_deref(),
        Some("compilation of PL/pgSQL function \"inline_code_block\" near line 1\nPL/pgSQL function later() line 1")
    );
    assert!(e.position.is_none());
}
