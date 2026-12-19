//! Funkcje w języku PL/pgSQL (0.9.0, 21d): na razie takie, które liczą i czytają.

use jadeite::{Db, Error, SqlError, Value};

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    for s in setup {
        db.execute(s, &[]).unwrap_or_else(|e| panic!("{s}: {e}"));
    }
    db
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    let text = |v: &Value| if matches!(v, Value::Null) { "NULL".to_string() } else { v.to_string() };
    let all = db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    all.map(|r| r.unwrap_or_else(|e| panic!("{sql}: {e}")).into_values().iter().map(text).collect::<Vec<_>>().join("|")).collect()
}

fn one(db: &Db, sql: &str) -> String {
    let all = rows(db, sql);
    assert_eq!(all.len(), 1, "{sql}");
    all[0].clone()
}

fn fail(db: &Db, sql: &str) -> SqlError {
    let done = if sql.starts_with("SELECT") { db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map(drop) } else { db.execute(sql, &[]).map(drop) };
    match done.map(|()| panic!("no error: {sql}")).unwrap_err() {
        Error::Sql(e) => *e,
        e => panic!("{sql}: {e}"),
    }
}

fn create(head: &str, body: &str) -> String {
    format!("CREATE OR REPLACE FUNCTION {head} LANGUAGE plpgsql AS $fn${body}$fn$")
}

/// Wynik funkcji `f()` o tej treści.
fn run(db: &Db, returns: &str, body: &str) -> String {
    db.execute("DROP FUNCTION IF EXISTS f()", &[]).unwrap();
    db.execute(&create(&format!("f() RETURNS {returns}"), body), &[]).unwrap_or_else(|e| panic!("{body}: {e}"));
    one(db, "SELECT f()")
}

fn run_error(db: &Db, returns: &str, body: &str) -> SqlError {
    db.execute("DROP FUNCTION IF EXISTS f()", &[]).unwrap();
    db.execute(&create(&format!("f() RETURNS {returns}"), body), &[]).unwrap_or_else(|e| panic!("{body}: {e}"));
    fail(db, "SELECT f()")
}

#[test]
fn discount() {
    let db = db(&["CREATE FUNCTION discount(total numeric) RETURNS numeric LANGUAGE plpgsql AS $$
        DECLARE
          rate numeric := 0;  -- domyślnie bez zniżki
        BEGIN
          IF total < 0 THEN
            RAISE EXCEPTION 'total cannot be negative: %', total USING HINT = 'check the order', DETAIL = 'n' || total;
          ELSIF total > 1000 THEN
            rate := 0.10;
          ELSE /* nic */ NULL;
          END IF;
          RETURN round(total * (1 - rate), 2);
        END $$"]);
    assert_eq!(one(&db, "SELECT discount(100), discount(2000), discount(NULL)"), "100.00|1800.00|NULL");
    let e = fail(&db, "SELECT discount(-5)");
    assert_eq!((e.code, e.message.as_str(), e.detail.as_deref(), e.hint.as_deref()), ("P0001", "total cannot be negative: -5", Some("n-5"), Some("check the order")));
    assert_eq!(rows(&db, "SELECT discount(x * 600) FROM generate_series(1, 3) x ORDER BY 1 DESC"), ["1620.00", "1080.00", "600.00"]);
}

#[test]
fn control_flow() {
    let db = db(&[]);
    let cases = [
        ("int", "DECLARE n int := 0; BEGIN FOR i IN 1..10 LOOP n := n + i; END LOOP; RETURN n; END", "55"),
        ("int", "DECLARE n int = 0; BEGIN FOR i IN REVERSE 10..1 BY 3 LOOP n := n * 100 + i; END LOOP; RETURN n; END;", "10070401"),
        ("int", "DECLARE n int := 0; BEGIN FOR i IN 5..1 LOOP n := 9; END LOOP; IF FOUND THEN RETURN -1; END IF; RETURN n; END", "0"),
        ("int", "DECLARE n int := 0; BEGIN FOR i IN 2147483646..2147483647 LOOP n := n + 1; END LOOP; RETURN n; END", "2"),
        ("int", "DECLARE n int := 0; BEGIN WHILE n < 7 LOOP n := n + 2; END LOOP; RETURN n; END", "8"),
        ("int", "DECLARE n int := 0; BEGIN LOOP n := n + 1; EXIT WHEN n = 5; END LOOP; RETURN n; END", "5"),
        ("int", "DECLARE n int := 0; BEGIN LOOP n := n + 1; CONTINUE WHEN n < 5; EXIT; END LOOP; RETURN n; END", "5"),
        // zmienna pętli zasłania zmienną o tej samej nazwie, a po pętli wraca stara
        ("int", "DECLARE i int := 100; n int := 0; BEGIN FOR i IN 1..3 LOOP n := n + i; END LOOP; RETURN i + n; END", "106"),
        ("text", "DECLARE s text := ''; BEGIN <<a>> FOR i IN 1..3 LOOP FOR j IN 1..3 LOOP CONTINUE a WHEN j = 2; s := s || i || j || ' '; END LOOP; END LOOP a; RETURN s; END", "11 21 31 "),
        ("text", "DECLARE s text := ''; BEGIN <<a>> FOR i IN 1..3 LOOP FOR j IN 1..3 LOOP EXIT a WHEN i = 2; s := s || i || j || ' '; END LOOP; END LOOP; RETURN s; END", "11 12 13 "),
        ("int", "DECLARE n int := 1; BEGIN <<b>> BEGIN n := 2; EXIT b; n := 3; END b; RETURN n; END", "2"),
        ("int", "<<o>> DECLARE n int := 1; BEGIN <<b>> DECLARE n int := 5; BEGIN o.n := b.n + o.n; n := n * 10; END; RETURN n; END", "6"),
        ("text", "BEGIN CASE 3 WHEN 1, 2 THEN RETURN 'a'; WHEN 3, 4 THEN RETURN 'b'; ELSE RETURN 'c'; END CASE; END", "b"),
        ("text", "BEGIN CASE WHEN false THEN RETURN 'a'; WHEN NULL THEN RETURN 'b'; ELSE RETURN 'c'; END CASE; END", "c"),
        ("text", "DECLARE s text := ''; BEGIN FOR i IN 1..2 LOOP CASE i::text WHEN '1' THEN s := s || 'x'; ELSE s := s || 'y'; END CASE; END LOOP; RETURN s; END", "xy"),
        ("int", "BEGIN IF CASE WHEN true THEN false ELSE true END THEN RETURN 1; ELSEIF 2 > 1 THEN RETURN 2; END IF; END", "2"),
        ("int", "BEGIN RETURN (SELECT max(x) FROM generate_series(1, 4) x); END", "4"),
        ("int", "BEGIN RETURN max(x) FROM generate_series(1, 4) x; END", "4"), // wyrażenie to tekst za SELECT
        ("bigint", "BEGIN RETURN count(*); END", "1"),
        ("int", "BEGIN ASSERT 1 = 1, 'x'; RETURN 1; END", "1"),
        ("void", "BEGIN END", ""),
        ("void", "BEGIN RETURN; END", ""),
        ("text", "DECLARE a int[] := '{1,2}'; BEGIN a[3] := 7; a[1:2] := ARRAY[8, 9]; a[cardinality(a) + 1] := a[1]; RETURN a; END", "{8,9,7,8}"),
        ("int[]", "DECLARE a int[]; BEGIN FOR i IN 1..3 LOOP a[i] := i * i; END LOOP; RETURN a; END", "{1,4,9}"),
        ("int", "DECLARE n int := 0; x int; BEGIN FOREACH x IN ARRAY ARRAY[[1,2],[3,4]] LOOP n := n * 10 + x; END LOOP; RETURN n; END", "1234"),
        ("text", "DECLARE s text := ''; x int[]; BEGIN FOREACH x SLICE 1 IN ARRAY ARRAY[[1,2],[3,4]] LOOP s := s || x::text; END LOOP; RETURN s; END", "{1,2}{3,4}"),
        ("text", "BEGIN return 'a;b' || $$;$$ || ';' /* ; */; END", "a;b;;"),
    ];
    for (returns, body, expected) in cases {
        assert_eq!(run(&db, returns, body), expected, "{body}");
    }
}

#[test]
fn types_and_conversions() {
    let db = db(&["CREATE TABLE t (id int, name varchar(5), price numeric(5,1))"]);
    let cases = [
        ("int", "BEGIN RETURN '42'; END", "42"),
        ("int", "DECLARE s text := '42'; BEGIN RETURN s; END", "42"), // rzutowanie przez tekst
        ("int", "BEGIN RETURN 2.5; END", "3"),
        ("text", "DECLARE n numeric(5,1) := 1.26; BEGIN RETURN n; END", "1.3"),
        ("text", "DECLARE a t.price%TYPE := 7.77; b a%TYPE := a + 1; BEGIN RETURN a || ' ' || b; END", "7.8 8.8"),
        ("text", "DECLARE b boolean := 'yes'; BEGIN RETURN b; END", "true"),
        ("text", "DECLARE d date := '2026-12-19'; BEGIN d := d + interval '1 day'; RETURN d; END", "2026-12-20"),
        ("text", "DECLARE a CONSTANT int := 5; x int := a * 2; BEGIN RETURN x; END", "10"),
        ("text", "DECLARE a int := 1; BEGIN DECLARE a int := a + 1; BEGIN RETURN a; END; END", "2"),
        ("text", "DECLARE j jsonb := '{\"a\": [1, 2]}'; BEGIN RETURN j -> 'a' ->> 1; END", "2"),
        ("numeric", "DECLARE r t%ROWTYPE; BEGIN r.price := 1.25; r.id := 3; RETURN r.price * r.id; END", "3.9"),
    ];
    for (returns, body, expected) in cases {
        assert_eq!(run(&db, returns, body), expected, "{body}");
    }
    let errors = [
        ("int", "DECLARE s text := 'x'; BEGIN RETURN s; END", "22P02"),
        ("text", "DECLARE s varchar(2) := 'abc'; BEGIN RETURN s; END", "22001"),
        ("text", "DECLARE s t.name%TYPE := 'abcdef'; BEGIN RETURN s; END", "22001"),
        ("int", "DECLARE a int NOT NULL := 1; BEGIN a := NULL; RETURN a; END", "22004"),
        ("int", "BEGIN RETURN 1 / 0; END", "22012"),
        ("int", "BEGIN RETURN missing; END", "42703"),
        ("int", "BEGIN RETURN missing(1); END", "42883"),
        ("int", "BEGIN RETURN x FROM generate_series(1, 2) x; END", "21000"),
        ("int", "BEGIN RETURN 1, 2; END", "42601"),
        ("int", "BEGIN IF 'x' THEN RETURN 1; END IF; RETURN 2; END", "22P02"),
        ("int", "BEGIN END", "2F005"),
        ("int", "BEGIN CASE 1 WHEN 2 THEN RETURN 1; END CASE; END", "20000"),
        ("int", "BEGIN FOR i IN 1..NULL LOOP NULL; END LOOP; RETURN 1; END", "22004"),
        ("int", "BEGIN FOR i IN 1..2 BY 0 LOOP NULL; END LOOP; RETURN 1; END", "22023"),
        ("int", "DECLARE x int; BEGIN FOREACH x IN ARRAY NULL::int[] LOOP NULL; END LOOP; RETURN 1; END", "22004"),
        ("int", "DECLARE x int; BEGIN FOREACH x IN ARRAY 5 LOOP NULL; END LOOP; RETURN 1; END", "42804"),
        ("int", "DECLARE x int[]; BEGIN FOREACH x SLICE 2 IN ARRAY ARRAY[1] LOOP NULL; END LOOP; RETURN 1; END", "2202E"),
        ("int", "DECLARE x int; BEGIN x[1] := 2; RETURN 1; END", "42804"),
        ("int", "BEGIN ASSERT false; END", "P0004"),
    ];
    for (returns, body, expected) in errors {
        assert_eq!(run_error(&db, returns, body).code, expected, "{body}");
    }
}

#[test]
fn queries_and_records() {
    let db = db(&[
        "CREATE TABLE item (id int PRIMARY KEY, name text, price numeric)",
        "INSERT INTO item VALUES (1, 'a', 10), (2, 'b', 20), (3, 'c', 30)",
    ]);
    let cases = [
        ("text", "DECLARE n text; p numeric; BEGIN SELECT name, price INTO n, p FROM item WHERE id = 2; RETURN n || p || found; END", "b20true"),
        ("text", "DECLARE n text := 'x'; BEGIN SELECT name INTO n FROM item WHERE id = 9; RETURN coalesce(n, 'none') || found; END", "nonefalse"),
        ("text", "DECLARE n text; BEGIN SELECT name FROM item ORDER BY id DESC INTO n; RETURN n; END", "c"),
        ("text", "DECLARE n text; BEGIN SELECT INTO STRICT n name FROM item WHERE id = 1; RETURN n; END", "a"),
        ("text", "DECLARE n text; BEGIN WITH x AS (SELECT * FROM item) SELECT max(name) INTO n FROM x; RETURN n; END", "c"),
        ("text", "DECLARE a int; b int; BEGIN SELECT 1 INTO a, b; RETURN a || coalesce(b, 0)::text; END", "10"),
        ("text", "DECLARE r record; BEGIN SELECT * INTO r FROM item WHERE id = 3; RETURN r.name || r.price; END", "c30"),
        ("text", "DECLARE r item%ROWTYPE; s record; BEGIN SELECT * INTO r FROM item WHERE id = 3; s := r; r := NULL; RETURN s.name || coalesce(r.name, '-'); END", "c-"),
        ("text", "DECLARE r record; s text := ''; BEGIN FOR r IN SELECT * FROM item ORDER BY id LOOP s := s || r.name || r.price; END LOOP; RETURN s || r.id; END", "a10b20c303"),
        ("text", "DECLARE i int; n text; s text := ''; BEGIN FOR i, n IN SELECT id, name FROM item ORDER BY id DESC LOOP s := s || i || n; EXIT WHEN i = 2; END LOOP; RETURN s; END", "3c2b"),
        ("text", "DECLARE r record; s text := ''; BEGIN FOR r IN VALUES (1, 'x'), (2, 'y') LOOP s := s || r.column2; END LOOP; RETURN s; END", "xy"),
        // zapytanie w pętli i zapytania w jej treści
        ("numeric", "DECLARE r record; q record; n numeric := 0; BEGIN FOR r IN SELECT id FROM item WHERE id < 3 ORDER BY id LOOP
            FOR q IN SELECT price FROM item WHERE id > r.id ORDER BY id LOOP n := n + q.price * r.id; END LOOP; END LOOP; RETURN n; END", "110"),
        // rekord zmienia budowę w trakcie
        ("text", "DECLARE r record; s text := ''; BEGIN FOR i IN 1..4 LOOP IF i % 2 = 0 THEN SELECT i AS v INTO r; ELSE SELECT 'x' || i AS v, 1 AS w INTO r; END IF; s := s || r.v; END LOOP; RETURN s; END", "x12x34"),
        ("bigint", "DECLARE n bigint; BEGIN PERFORM * FROM item; GET DIAGNOSTICS n = ROW_COUNT; RETURN n; END", "3"),
        ("boolean", "BEGIN PERFORM 1 FROM item WHERE id = 9; RETURN FOUND; END", "false"),
        ("boolean", "BEGIN IF EXISTS (SELECT 1 FROM item WHERE id = 1) AND NOT EXISTS (SELECT 1 FROM item WHERE id = 5) THEN RETURN true; END IF; RETURN false; END", "true"),
        ("int", "DECLARE n int := 0; i int := 0; BEGIN LOOP i := i + 1; n := n + (SELECT count(*) FROM item WHERE id <= i); EXIT WHEN i = 3; END LOOP; RETURN n; END", "6"),
        ("int", "DECLARE r record; BEGIN FOR r IN WITH RECURSIVE x(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM x) SELECT n FROM x LOOP
            IF r.n > (WITH RECURSIVE y(m) AS (SELECT 1 UNION ALL SELECT m + 1 FROM y WHERE m < 5) SELECT max(m) FROM y) THEN RETURN r.n; END IF; END LOOP; END", "6"),
    ];
    for (returns, body, expected) in cases {
        assert_eq!(run(&db, returns, body), expected, "{body}");
    }
    let errors = [
        ("text", "DECLARE n text; BEGIN SELECT name INTO STRICT n FROM item WHERE id = 9; RETURN n; END", "P0002"),
        ("text", "DECLARE n text; BEGIN SELECT name INTO STRICT n FROM item; RETURN n; END", "P0003"),
        ("text", "BEGIN SELECT name FROM item; RETURN 1; END", "42601"),
        ("text", "DECLARE r record; BEGIN RETURN r.name; END", "55000"),
        ("text", "DECLARE r record; BEGIN SELECT 1 AS a INTO r; RETURN r.b; END", "42703"),
        ("text", "DECLARE r record; BEGIN SELECT 1 AS a INTO r; RETURN r; END", "0A000"),
    ];
    for (returns, body, expected) in errors {
        assert_eq!(run_error(&db, returns, body).code, expected, "{body}");
    }
}

/// Nazwa, która jest i kolumną, i zmienną.
#[test]
fn variable_conflicts() {
    let db = db(&["CREATE TABLE t (id int, x int)", "INSERT INTO t VALUES (1, 10), (2, 20)"]);
    let body = |option: &str| format!("{option}\nDECLARE x int := 2; n int; BEGIN SELECT sum(id) INTO n FROM t WHERE id = x; RETURN n; END");
    let e = run_error(&db, "int", &body(""));
    assert_eq!((e.code, e.message.as_str()), ("42702", "column reference \"x\" is ambiguous"));
    assert_eq!(e.detail.as_deref(), Some("It could refer to either a PL/pgSQL variable or a table column."));
    assert_eq!(run(&db, "int", &body("#variable_conflict use_variable")), "2");
    assert_eq!(run(&db, "int", &body("#variable_conflict use_column")), "NULL");
    assert_eq!(run(&db, "int", "<<o>> DECLARE x int := 2; BEGIN RETURN (SELECT t.x + o.x FROM t WHERE t.id = o.x); END"), "22");
}

#[test]
fn definition_errors() {
    let db = db(&["CREATE TABLE t (a int)"]);
    let cases = [
        ("f() RETURNS int", "", "42601"),
        ("f() RETURNS int", "BEGIN RETURN 1; END; x", "42601"),
        ("f() RETURNS int", "BEGIN RETURN 1 END", "42601"),
        ("f() RETURNS int", "BEGIN RETURN; END", "42601"),
        ("f() RETURNS void", "BEGIN RETURN 1; END", "42804"),
        ("f() RETURNS int", "BEGIN IF true RETURN 1; END IF; END", "42601"),
        ("f() RETURNS int", "BEGIN IF true THEN RETURN 1; END; END", "42601"),
        ("f() RETURNS int", "BEGIN x := 1; END", "42601"),
        ("f() RETURNS int", "BEGIN RETURN 1 +; END", "42601"),
        ("f() RETURNS int", "BEGIN RETURN (1; END", "42601"),
        ("f() RETURNS int", "BEGIN EXIT; END", "42601"),
        ("f() RETURNS int", "BEGIN CONTINUE; END", "42601"),
        ("f() RETURNS int", "BEGIN <<a>> BEGIN CONTINUE a; END; END", "42601"),
        ("f() RETURNS int", "BEGIN LOOP EXIT b; END LOOP; END", "42601"),
        ("f() RETURNS int", "BEGIN <<a>> LOOP NULL; END LOOP b; END", "42601"),
        ("f() RETURNS int", "DECLARE a int; a text; BEGIN END", "42601"),
        ("f() RETURNS int", "DECLARE a int NOT NULL; BEGIN END", "42601"),
        ("f() RETURNS int", "DECLARE a CONSTANT int := 1; BEGIN a := 2; END", "22005"),
        ("f() RETURNS int", "DECLARE a missing; BEGIN END", "42704"),
        ("f() RETURNS int", "DECLARE a missing.b%TYPE; BEGIN END", "42P01"),
        ("f() RETURNS int", "DECLARE a t.b%TYPE; BEGIN END", "42703"),
        ("f() RETURNS int", "DECLARE a missing%ROWTYPE; BEGIN END", "42P01"),
        ("f() RETURNS int", "DECLARE r record; a int; BEGIN SELECT 1, 2 INTO r, a; END", "42601"),
        ("f() RETURNS int", "BEGIN FOR r IN SELECT 1 LOOP NULL; END LOOP; END", "42804"),
        ("f() RETURNS int", "BEGIN RAISE EXCEPTION 'a %'; END", "42601"),
        ("f() RETURNS int", "BEGIN RAISE EXCEPTION 'a %%', 1; END", "42601"),
        ("f() RETURNS int", "BEGIN RAISE no_such_condition; END", "42704"),
        ("f() RETURNS int", "BEGIN RAISE SQLSTATE 'abc'; END", "42601"),
        ("f() RETURNS int", "BEGIN RETURN $1; END", "42P02"),
        ("f() RETURNS int", "BEGIN RETURN 1; EXCEPTION WHEN OTHERS THEN RETURN 2; END", "0A000"),
        ("f() RETURNS int", "BEGIN EXECUTE 'SELECT 1'; END", "0A000"),
        ("f() RETURNS int", "DECLARE c CURSOR FOR SELECT 1; BEGIN END", "0A000"),
        ("f() RETURNS int", "BEGIN COMMIT; END", "0A000"),
        ("f() RETURNS int", "BEGIN CREATE TABLE x (a int); END", "0A000"),
        ("f() RETURNS int", "BEGIN RETURN NEXT 1; END", "0A000"),
        ("f() RETURNS trigger", "BEGIN RETURN 1; END", "42804"),
    ];
    for (head, body, expected) in cases {
        assert_eq!(fail(&db, &create(head, body)).code, expected, "{body}");
    }
    let deep = |n: usize| format!("BEGIN {} {} RETURN 1; END", "IF true THEN ".repeat(n), "END IF; ".repeat(n));
    assert_eq!(fail(&db, &create("f() RETURNS int", &deep(10_000))).code, "54001");
    let deep = format!("BEGIN {} RETURN 1; {} END", "IF true THEN ".repeat(49), "END IF; ".repeat(49));
    assert_eq!(run(&db, "int", &deep), "1");
}

#[test]
fn raise() {
    let db = db(&[]);
    let cases = [
        ("RAISE EXCEPTION 'a % b % 100%%', 1, NULL::int", "P0001", "a 1 b <NULL> 100%"),
        ("RAISE 'x %', true", "P0001", "x t"),
        ("RAISE division_by_zero", "22012", "division_by_zero"),
        ("RAISE EXCEPTION unique_violation USING MESSAGE = 'taken'", "23505", "taken"),
        ("RAISE SQLSTATE 'U0001'", "U0001", "U0001"),
        ("RAISE EXCEPTION 'own' USING ERRCODE = 'U0002', TABLE = 't'", "U0002", "own"),
        ("RAISE 'own' USING ERRCODE = 'check_' || 'violation'", "23514", "own"),
        ("RAISE USING MESSAGE := 'a' || 'b'", "P0001", "ab"),
        ("RAISE 'a' USING MESSAGE = 'b'", "42601", "RAISE option already specified: MESSAGE"),
        ("RAISE 'a' USING HINT = NULL", "22004", "RAISE statement option cannot be null"),
        ("RAISE 'a' USING ERRCODE = 'nothing'", "42704", "unrecognized exception condition \"nothing\""),
        ("RAISE NOTICE 'a %', 1 / 0", "22012", "division by zero"),
        ("ASSERT NULL, 'not ' || 'ok'", "P0004", "not ok"),
    ];
    for (statement, code, message) in cases {
        let e = run_error(&db, "void", &format!("BEGIN {statement}; END"));
        assert_eq!((e.code, e.message.as_str()), (code, message), "{statement}");
    }
    assert_eq!(run(&db, "int", "BEGIN RAISE NOTICE 'a %', 1; RAISE WARNING 'b'; RAISE INFO division_by_zero; RETURN 1; END"), "1");
}

#[test]
fn recursion() {
    let db = db(&[
        "CREATE FUNCTION fact(n numeric) RETURNS numeric LANGUAGE plpgsql AS 'BEGIN IF n <= 1 THEN RETURN 1; END IF; RETURN n * fact(n - 1); END'",
        "CREATE FUNCTION endless(n int) RETURNS int LANGUAGE plpgsql AS 'BEGIN RETURN endless(n + 1); END'",
        "CREATE FUNCTION mixed(n int) RETURNS int LANGUAGE sql AS 'SELECT CASE WHEN n > 0 THEN n ELSE 0 END'",
        "CREATE FUNCTION total(n int) RETURNS int LANGUAGE plpgsql AS 'DECLARE s int := 0; BEGIN FOR i IN 1..n LOOP s := s + mixed(i); END LOOP; RETURN s; END'",
    ]);
    assert_eq!(one(&db, "SELECT fact(10), total(4)"), "3628800|10");
    assert_eq!(fail(&db, "SELECT endless(1)").code, "54001");
    let deepest = (1..500).take_while(|n| db.query(&format!("SELECT fact({n})"), &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).is_ok()).count();
    assert!((15..499).contains(&deepest), "{deepest}");
}

#[test]
fn sees_transaction_and_schema_changes() {
    let db = db(&[
        "CREATE TABLE t (a int)",
        "INSERT INTO t VALUES (1)",
        "CREATE FUNCTION total() RETURNS text LANGUAGE plpgsql AS 'DECLARE r t%ROWTYPE; s text; BEGIN SELECT * INTO r FROM t ORDER BY a DESC; SELECT sum(a) INTO s FROM t; RETURN s || r.a; END'",
        "CREATE FUNCTION moment() RETURNS timestamptz LANGUAGE plpgsql AS 'DECLARE m timestamptz := now(); BEGIN FOR i IN 1..3 LOOP m := greatest(m, now()); END LOOP; RETURN m; END'",
        // tabela powstanie później, jak w PostgreSQL
        "CREATE FUNCTION later() RETURNS int LANGUAGE plpgsql AS 'BEGIN RETURN (SELECT b FROM later); END'",
        "CREATE VIEW v AS SELECT total() AS x",
    ]);
    assert_eq!(one(&db, "SELECT total()"), "11");
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (10)", &[]).unwrap();
    assert_eq!(tx.query("SELECT total()", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "1110");
    tx.execute("ALTER TABLE t ALTER COLUMN a TYPE numeric(5,1)", &[]).unwrap();
    assert_eq!(tx.query("SELECT total()", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "11.010.0");
    tx.rollback();
    assert_eq!(one(&db, "SELECT x FROM v"), "11");
    db.execute("ALTER TABLE t ALTER COLUMN a TYPE numeric(5,1)", &[]).unwrap();
    assert_eq!(one(&db, "SELECT x FROM v"), "1.01.0");
    (0..3).for_each(|_| assert_eq!(one(&db, "SELECT moment() = now()"), "true"));
    assert_eq!(fail(&db, "SELECT later()").code, "42P01");
    db.execute("CREATE TABLE later AS SELECT 1", &[]).ok();
    db.execute("CREATE TABLE IF NOT EXISTS later (b int)", &[]).unwrap();
    db.execute("INSERT INTO later VALUES (7)", &[]).unwrap();
    assert_eq!(one(&db, "SELECT later()"), "7");
    assert_eq!(fail(&db, "DROP FUNCTION total").code, "2BP01");
}

#[test]
fn survives_reopening() {
    let path = std::env::temp_dir().join(format!("jadeite-plpgsql-{}.jdt", std::process::id()));
    let files = [path.clone(), path.with_extension("jdt-wal")];
    files.iter().for_each(|f| drop(std::fs::remove_file(f)));
    {
        let db = Db::open(&path).unwrap();
        db.execute(&create("f(a int, b text) RETURNS text STRICT IMMUTABLE", "BEGIN RETURN a || b; END"), &[]).unwrap();
        db.execute(&create("g(a int) RETURNS void", "BEGIN IF a > 5 THEN RAISE 'too big'; END IF; END"), &[]).unwrap();
        db.close().unwrap();
    }
    let db = Db::open(&path).unwrap();
    assert_eq!(one(&db, "SELECT f(1, 'ż'), f(NULL, 'x'), g(1)"), "1ż|NULL|");
    assert_eq!(fail(&db, "SELECT g(6)").message, "too big");
    assert_eq!(
        rows(&db, "SELECT routine_name, data_type, external_language, routine_body FROM information_schema.routines ORDER BY 1"),
        ["f|text|PLPGSQL|EXTERNAL", "g|void|PLPGSQL|EXTERNAL"]
    );
    assert_eq!(fail(&db, "CREATE OR REPLACE FUNCTION g(a int) RETURNS text LANGUAGE sql AS 'SELECT 1'").code, "42P13");
    db.execute("CREATE OR REPLACE FUNCTION g(a int) RETURNS void LANGUAGE sql AS 'SELECT a, a'", &[]).unwrap();
    assert_eq!(one(&db, "SELECT g(1)"), "NULL");
    db.check_integrity().unwrap();
    drop(db);
    files.iter().for_each(|f| drop(std::fs::remove_file(f)));
}

/// Ta sama funkcja z wielu wątków: wspólne plany, własne zmienne.
#[test]
fn many_threads() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, a int)",
        "INSERT INTO t SELECT g, g * 2 FROM generate_series(1, 100) g",
        "CREATE FUNCTION near(i int) RETURNS int LANGUAGE plpgsql AS 'DECLARE r record; s int := 0; BEGIN FOR r IN SELECT a FROM t WHERE id BETWEEN i AND i + 2 LOOP s := s + r.a; END LOOP; RETURN s; END'",
    ]);
    std::thread::scope(|s| {
        for n in 1..=4 {
            let db = &db;
            s.spawn(move || {
                for i in 0..200 {
                    let id = (i * n) % 90 + 1;
                    assert_eq!(one(db, &format!("SELECT near({id})")), (id * 6 + 6).to_string());
                }
            });
        }
        s.spawn(|| (0..20).for_each(|i| assert!(db.execute(&format!("CREATE TABLE x{i} (a int)"), &[]).is_ok())));
    });
}

#[test]
fn dml_and_sequences() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE log (msg TEXT)",
        "CREATE SEQUENCE sq START 1",
    ]);
    db.execute(
        "CREATE FUNCTION populate() RETURNS int LANGUAGE plpgsql AS $$
        DECLARE
            got int;
            cnt bigint;
            r record;
            sum_ins int := 0;
        BEGIN
            INSERT INTO t VALUES (1, 10), (2, 20), (3, 30);
            GET DIAGNOSTICS cnt = ROW_COUNT;
            INSERT INTO log VALUES ('ins:' || cnt || ':' || FOUND);

            UPDATE t SET v = v + 5 WHERE id = 2 RETURNING v INTO STRICT got;
            GET DIAGNOSTICS cnt = ROW_COUNT;
            INSERT INTO log VALUES ('upd:' || got || ':' || cnt || ':' || FOUND);

            DELETE FROM t WHERE id = 999 RETURNING v INTO got;
            INSERT INTO log VALUES ('del0:' || coalesce(got::text, 'NULL') || ':' || FOUND);

            FOR r IN SELECT * FROM t ORDER BY id LOOP
                UPDATE t SET v = v * 2 WHERE id = r.id;
            END LOOP;

            FOR r IN INSERT INTO t VALUES (4, 40), (5, 50) RETURNING id, v LOOP
                sum_ins := sum_ins + r.v;
            END LOOP;

            MERGE INTO t USING (VALUES (1, 100), (6, 60)) AS s(id, v) ON t.id = s.id
                WHEN MATCHED THEN UPDATE SET v = s.v
                WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.v);

            WITH d AS (DELETE FROM t WHERE id = 3 RETURNING v)
                INSERT INTO log SELECT 'cte:' || v FROM d;

            RETURN sum_ins;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT populate()"), "90");
    assert_eq!(
        rows(&db, "SELECT id, v FROM t ORDER BY id"),
        ["1|100", "2|50", "4|40", "5|50", "6|60"]
    );
    assert_eq!(
        rows(&db, "SELECT msg FROM log"),
        ["ins:3:true", "upd:25:1:true", "del0:NULL:false", "cte:60"]
    );

    // STABLE PL/pgSQL functions reject DML / modifying CTE / nextval at execution time with 0A000
    for (name, body) in [
        ("bad_ins", "BEGIN INSERT INTO t VALUES (99, 99); RETURN 1; END"),
        ("bad_cte", "BEGIN WITH x AS (DELETE FROM t RETURNING id) INSERT INTO log VALUES ('no'); RETURN 1; END"),
        ("bad_seq", "BEGIN RETURN nextval('sq'); END"),
    ] {
        db.execute(&format!("CREATE FUNCTION {name}() RETURNS int STABLE LANGUAGE plpgsql AS $${body}$$"), &[]).unwrap();
        assert_eq!(fail(&db, &format!("SELECT {name}()")).code, "0A000", "{name}");
    }

    // STRICT error on 0 rows and >1 rows
    db.execute(
        "CREATE FUNCTION strict_zero() RETURNS int LANGUAGE plpgsql AS $$
        DECLARE x int; BEGIN DELETE FROM t WHERE id = 999 RETURNING v INTO STRICT x; RETURN x; END $$",
        &[],
    ).unwrap();
    assert_eq!(fail(&db, "SELECT strict_zero()").code, "P0002");

    db.execute(
        "CREATE FUNCTION strict_many() RETURNS int LANGUAGE plpgsql AS $$
        DECLARE x int; BEGIN UPDATE t SET v = v + 1 RETURNING v INTO STRICT x; RETURN x; END $$",
        &[],
    ).unwrap();
    assert_eq!(fail(&db, "SELECT strict_many()").code, "P0003");

    // Sequence persistence across reopen from PL/pgSQL
    let path = std::env::temp_dir().join(format!("jadeite-plpgsql-seq-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    {
        let db = Db::open(&path).unwrap();
        db.execute("CREATE SEQUENCE s2 START 50", &[]).unwrap();
        db.execute("CREATE FUNCTION next2() RETURNS bigint LANGUAGE plpgsql AS $$ DECLARE x bigint; BEGIN x := nextval('s2'); RETURN x; END $$", &[]).unwrap();
        assert_eq!(one(&db, "SELECT next2()"), "50");
        assert_eq!(one(&db, "SELECT next2()"), "51");
        db.close().unwrap();
    }
    {
        let db = Db::open(&path).unwrap();
        assert_eq!(one(&db, "SELECT next2()"), "52");
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(&path);
}
