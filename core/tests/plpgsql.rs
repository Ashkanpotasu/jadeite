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
        ("f() RETURNS int", "BEGIN CREATE TABLE x (a int,); END", "42601"),
        ("f() RETURNS int", "BEGIN SET TIME ZONE 'UTC'; END", "0A000"),
        ("f() RETURNS int", "BEGIN RETURN NEXT 1; END", "42804"),
        ("f() RETURNS int", "DECLARE c CURSOR FOR SELECT 1; r record; BEGIN FETCH FORWARD 2 FROM c INTO r; END", "0A000"),
        ("f() RETURNS int", "BEGIN FETCH x INTO y; END", "42601"),
        ("f() RETURNS int", "BEGIN NULL; EXCEPTION END", "42601"),
        ("f() RETURNS int", "BEGIN NULL; EXCEPTION WHEN no_such_name THEN NULL; END", "42704"),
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

#[test]
fn exceptions() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE log (seq SERIAL PRIMARY KEY, msg TEXT)",
        "INSERT INTO t VALUES (1, 10)",
    ]);
    // Basic catch + rollback of writes inside failing block + SQLSTATE/SQLERRM + GET STACKED DIAGNOSTICS
    db.execute(
        "CREATE FUNCTION test_exc(kind text) RETURNS text LANGUAGE plpgsql AS $$
        DECLARE
            st text;
            msg text;
            det text;
            hnt text;
        BEGIN
            INSERT INTO log (msg) VALUES ('before');
            BEGIN
                INSERT INTO log (msg) VALUES ('rolled_back');
                IF kind = 'div' THEN
                    PERFORM 1 / 0;
                ELSIF kind = 'dup' THEN
                    INSERT INTO t VALUES (1, 99);
                ELSIF kind = 'custom' THEN
                    RAISE EXCEPTION 'boom' USING ERRCODE = 'U0042', DETAIL = 'd1', HINT = 'h1';
                ELSIF kind = 'reraise' THEN
                    RAISE EXCEPTION 'orig' USING ERRCODE = 'U0099';
                ELSIF kind = 'class' THEN
                    PERFORM 'nope'::int;
                END IF;
                RETURN 'ok';
            EXCEPTION
                WHEN division_by_zero THEN
                    GET STACKED DIAGNOSTICS st = RETURNED_SQLSTATE, msg = MESSAGE_TEXT;
                    RETURN 'div:' || SQLSTATE || ':' || st;
                WHEN unique_violation THEN
                    GET STACKED DIAGNOSTICS det = PG_EXCEPTION_DETAIL;
                    RETURN 'dup:' || SQLSTATE || ':' || (det <> '');
                WHEN data_exception THEN
                    RETURN 'class:' || SQLSTATE;
                WHEN SQLSTATE 'U0042' THEN
                    GET STACKED DIAGNOSTICS st = RETURNED_SQLSTATE, msg = MESSAGE_TEXT, det = PG_EXCEPTION_DETAIL, hnt = PG_EXCEPTION_HINT;
                    RETURN st || ':' || msg || ':' || det || ':' || hnt;
                WHEN OTHERS THEN
                    RAISE;
            END;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT test_exc('div')"), "div:22012:22012");
    assert_eq!(one(&db, "SELECT test_exc('dup')"), "dup:23505:true");
    assert_eq!(one(&db, "SELECT test_exc('class')"), "class:22P02");
    assert_eq!(one(&db, "SELECT test_exc('custom')"), "U0042:boom:d1:h1");
    assert_eq!(fail(&db, "SELECT test_exc('reraise')").code, "U0099");
    // Writes inside failing EXCEPTION blocks were rolled back; outer 'before' survived
    assert_eq!(rows(&db, "SELECT msg FROM log WHERE msg = 'rolled_back'"), Vec::<String>::new());
    assert_eq!(one(&db, "SELECT count(*) FROM log WHERE msg = 'before'"), "4"); // 'reraise' wycofał całą instrukcję

    // WHEN OTHERS does NOT catch ASSERT failure (P0004)
    db.execute(
        "CREATE FUNCTION uncaught_assert() RETURNS int LANGUAGE plpgsql AS $$
        BEGIN
            BEGIN
                ASSERT false, 'bad';
            EXCEPTION WHEN OTHERS THEN
                RETURN 99;
            END;
            RETURN 1;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(fail(&db, "SELECT uncaught_assert()").code, "P0004");

    // Nested EXCEPTION blocks
    db.execute(
        "CREATE FUNCTION nested_exc() RETURNS text LANGUAGE plpgsql AS $$
        BEGIN
            BEGIN
                BEGIN
                    PERFORM 1 / 0;
                EXCEPTION WHEN unique_violation THEN
                    RETURN 'wrong';
                END;
            EXCEPTION WHEN division_by_zero THEN
                RETURN 'outer:' || SQLSTATE;
            END;
            RETURN 'none';
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT nested_exc()"), "outer:22012");

    // EXCEPTION inside a trigger rolls back only the failing subtransaction
    db.execute(
        "CREATE FUNCTION safe_log() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            BEGIN
                INSERT INTO t VALUES (1, 0);
            EXCEPTION WHEN unique_violation THEN
                INSERT INTO log (msg) VALUES ('caught_in_trigger');
            END;
            RETURN NEW;
        END $$",
        &[],
    ).unwrap();
    db.execute("CREATE TABLE items (id INT PRIMARY KEY)", &[]).unwrap();
    db.execute("CREATE TRIGGER items_bi BEFORE INSERT ON items FOR EACH ROW EXECUTE FUNCTION safe_log()", &[]).unwrap();
    db.execute("INSERT INTO items VALUES (1)", &[]).unwrap();
    assert_eq!(one(&db, "SELECT count(*) FROM items"), "1");
    assert_eq!(one(&db, "SELECT count(*) FROM log WHERE msg = 'caught_in_trigger'"), "1");
}

#[test]
fn dynamic_execute() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)",
    ]);
    db.execute(
        "CREATE FUNCTION dyn_ops(tbl text, min_v int) RETURNS int LANGUAGE plpgsql AS $$
        DECLARE
            res int;
            cnt bigint;
            r record;
            total int := 0;
        BEGIN
            EXECUTE 'SELECT sum(v) FROM ' || tbl || ' WHERE v >= $1' INTO STRICT res USING min_v;
            EXECUTE 'UPDATE ' || tbl || ' SET v = v + $1 WHERE id = $2' USING 5, 1;
            GET DIAGNOSTICS cnt = ROW_COUNT;
            IF cnt <> 1 OR FOUND THEN -- EXECUTE nie zmienia FOUND
                RAISE EXCEPTION 'bad row count %', cnt;
            END IF;
            -- EXECUTE SELECT without INTO discards rows cleanly
            EXECUTE 'SELECT * FROM ' || tbl;
            GET DIAGNOSTICS cnt = ROW_COUNT;
            IF cnt <> 3 THEN
                RAISE EXCEPTION 'bad select row count %', cnt;
            END IF;
            FOR r IN EXECUTE 'SELECT v FROM ' || tbl || ' ORDER BY id' LOOP
                total := total + r.v;
            END LOOP;
            RETURN res + total;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT dyn_ops('t', 20)"), "115"); // 50 + (15 + 20 + 30)

    // NULL query string -> 22004
    db.execute("CREATE FUNCTION dyn_null() RETURNS void LANGUAGE plpgsql AS $$ BEGIN EXECUTE NULL; END $$", &[]).unwrap();
    assert_eq!(fail(&db, "SELECT dyn_null()").code, "22004");

    // INTO with non-returning command -> 42601
    db.execute("CREATE FUNCTION dyn_bad_into() RETURNS int LANGUAGE plpgsql AS $$ DECLARE x int; BEGIN EXECUTE 'DELETE FROM t WHERE id = 999' INTO x; RETURN x; END $$", &[]).unwrap();
    assert_eq!(fail(&db, "SELECT dyn_bad_into()").code, "42601");

    // Disallowed statements in EXECUTE -> 0A000
    for stmt in ["SAVEPOINT sp", "VACUUM", "SET TIME ZONE UTC", "BACKUP TO ''x.jdt''"] {
        db.execute(&format!("CREATE OR REPLACE FUNCTION dyn_disallowed() RETURNS void LANGUAGE plpgsql AS $$ BEGIN EXECUTE '{stmt}'; END $$"), &[]).unwrap();
        assert_eq!(fail(&db, "SELECT dyn_disallowed()").code, "0A000", "{stmt}");
    }

    // STABLE function cannot run modifying EXECUTE -> 0A000
    db.execute("CREATE FUNCTION dyn_stable_write() RETURNS void STABLE LANGUAGE plpgsql AS $$ BEGIN EXECUTE 'INSERT INTO t VALUES (99, 99)'; END $$", &[]).unwrap();
    assert_eq!(fail(&db, "SELECT dyn_stable_write()").code, "0A000");

    // Dynamic DDL inside EXECUTE + rollback via EXCEPTION block (verifies Run.private cache safety)
    db.execute(
        "CREATE FUNCTION dyn_ddl_rollback() RETURNS int LANGUAGE plpgsql AS $$
        DECLARE n int;
        BEGIN
            BEGIN
                EXECUTE 'CREATE TABLE tmp_dyn (a INT PRIMARY KEY)';
                EXECUTE 'INSERT INTO tmp_dyn VALUES (1), (2)';
                EXECUTE 'SELECT count(*) FROM tmp_dyn' INTO n;
                RAISE EXCEPTION 'undo ddl %', n;
            EXCEPTION WHEN raise_exception THEN
                NULL;
            END;
            RETURN n;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT dyn_ddl_rollback()"), "2");
    assert_eq!(fail(&db, "SELECT * FROM tmp_dyn").code, "42P01");
}

#[test]
fn cursors() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30), (4, 40)",
    ]);
    db.execute(
        "CREATE FUNCTION cur_scroll(min_id int) RETURNS text LANGUAGE plpgsql AS $$
        DECLARE
            c SCROLL CURSOR (p int) FOR SELECT id, v FROM t WHERE id >= p ORDER BY id;
            r record;
            out text := '';
        BEGIN
            OPEN c(min_id);
            FETCH NEXT FROM c INTO r;
            out := out || r.id;
            FETCH LAST FROM c INTO r;
            out := out || ',' || r.id;
            FETCH PRIOR FROM c INTO r;
            out := out || ',' || r.id;
            FETCH FIRST FROM c INTO r;
            out := out || ',' || r.id;
            FETCH ABSOLUTE 2 FROM c INTO r;
            out := out || ',' || r.id;
            FETCH RELATIVE 1 FROM c INTO r;
            out := out || ',' || r.id;
            MOVE BACKWARD 2 FROM c;
            FETCH NEXT FROM c INTO r;
            out := out || ',' || r.id;
            CLOSE c;
            RETURN out;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT cur_scroll(1)"), "1,4,3,1,2,3,2");

    // Unbound refcursor + dynamic OPEN + FOR loop over bound cursor
    db.execute(
        "CREATE FUNCTION cur_ref_and_for() RETURNS int LANGUAGE plpgsql AS $$
        DECLARE
            rc refcursor;
            bc CURSOR FOR SELECT v FROM t ORDER BY id;
            r record;
            s int := 0;
        BEGIN
            OPEN rc FOR EXECUTE 'SELECT v FROM t WHERE id > $1 ORDER BY id' USING 2;
            LOOP
                FETCH rc INTO r;
                EXIT WHEN NOT FOUND;
                s := s + r.v;
            END LOOP;
            CLOSE rc;
            FOR r IN bc LOOP
                s := s + r.v;
            END LOOP;
            RETURN s;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT cur_ref_and_for()"), "170"); // (30+40) + (10+20+30+40)

    // NO SCROLL rejects backward scan (55000)
    db.execute(
        "CREATE FUNCTION cur_noscroll() RETURNS int LANGUAGE plpgsql AS $$
        DECLARE
            c NO SCROLL CURSOR FOR SELECT id FROM t ORDER BY id;
            x int;
        BEGIN
            OPEN c;
            FETCH FIRST FROM c INTO x; -- świeżo otwarty kursor stoi przed pierwszym wierszem, więc to ruch w przód
            FETCH ABSOLUTE 3 FROM c INTO x;
            IF x <> 3 THEN RETURN x; END IF;
            FETCH FIRST FROM c INTO x;
            RETURN x;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(fail(&db, "SELECT cur_noscroll()").code, "55000");

    // Already open (42P03) and not open (34000)
    db.execute(
        "CREATE FUNCTION cur_dup_open() RETURNS void LANGUAGE plpgsql AS $$
        DECLARE c CURSOR FOR SELECT id FROM t;
        BEGIN OPEN c; OPEN c; END $$",
        &[],
    ).unwrap();
    assert_eq!(fail(&db, "SELECT cur_dup_open()").code, "42P03");

    db.execute(
        "CREATE FUNCTION cur_closed() RETURNS void LANGUAGE plpgsql AS $$
        DECLARE c CURSOR FOR SELECT id FROM t;
        BEGIN CLOSE c; END $$",
        &[],
    ).unwrap();
    assert_eq!(fail(&db, "SELECT cur_closed()").code, "22004"); // jeszcze nieotwarty
    db.execute(
        "CREATE FUNCTION cur_twice() RETURNS void LANGUAGE plpgsql AS $$
        DECLARE c CURSOR FOR SELECT id FROM t;
        BEGIN OPEN c; CLOSE c; CLOSE c; END $$",
        &[],
    ).unwrap();
    assert_eq!(fail(&db, "SELECT cur_twice()").code, "34000");

    // ROW_COUNT po MOVE: ile wierszy minięto; ujemna liczba odwraca kierunek
    db.execute(
        "CREATE FUNCTION cur_moves() RETURNS text LANGUAGE plpgsql AS $$
        DECLARE
            c SCROLL CURSOR FOR SELECT id FROM t ORDER BY id;
            n bigint;
            x int;
            out text := '';
        BEGIN
            OPEN c;
            MOVE FORWARD 2 FROM c;
            GET DIAGNOSTICS n = ROW_COUNT;
            FETCH RELATIVE 0 FROM c INTO x;
            out := out || n || '/' || x;
            MOVE FORWARD 10 FROM c;
            GET DIAGNOSTICS n = ROW_COUNT;
            out := out || ' ' || n || '/' || FOUND;
            MOVE FORWARD 10 FROM c;
            GET DIAGNOSTICS n = ROW_COUNT;
            out := out || ' ' || n || '/' || FOUND;
            MOVE FORWARD -3 FROM c;
            GET DIAGNOSTICS n = ROW_COUNT;
            FETCH RELATIVE 0 FROM c INTO x;
            out := out || ' ' || n || '/' || x;
            MOVE BACKWARD ALL FROM c;
            GET DIAGNOSTICS n = ROW_COUNT;
            FETCH c INTO x;
            out := out || ' ' || n || '/' || x;
            FETCH ABSOLUTE -2 FROM c INTO x;
            out := out || ' ' || x;
            FETCH ABSOLUTE 9 FROM c INTO x;
            RETURN out || ' ' || (x IS NULL);
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT cur_moves()"), "2/2 2/true 0/false 3/2 1/1 3 true");
}

/// `RAISE` bez parametrów i `GET STACKED DIAGNOSTICS` poza obsługą błędu, błędy rdzenia bez kodu SQL i blok bez zapisów.
#[test]
fn exception_details() {
    let db = db(&["CREATE TABLE t (id TEXT PRIMARY KEY)"]);
    assert_eq!(fail(&db, "DO $$ BEGIN RAISE; END $$").code, "0Z002");
    assert_eq!(fail(&db, "DO $$ DECLARE s text; BEGIN GET STACKED DIAGNOSTICS s = MESSAGE_TEXT; END $$").code, "0Z002");
    // za długi klucz (błąd spoza warstwy SQL)
    db.execute("DO $$ BEGIN INSERT INTO t VALUES (repeat('x', 1000)); EXCEPTION WHEN program_limit_exceeded THEN INSERT INTO t VALUES (SQLSTATE); END $$", &[])
        .unwrap();
    assert_eq!(one(&db, "SELECT id FROM t"), "54000");

    // typowe „spróbuj zamienić”: działa też w transakcji tylko do odczytu
    db.execute(
        "CREATE FUNCTION try_int(s text) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$
         BEGIN RETURN s::int; EXCEPTION WHEN invalid_text_representation THEN RETURN NULL; END $$",
        &[],
    )
    .unwrap();
    let read = db.read();
    let got: Vec<String> = read.query("SELECT coalesce(try_int(x), -1) FROM unnest(ARRAY['1', 'a', '3']) x", &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
    assert_eq!(got, ["1", "-1", "3"]);

    // zmienne zachowują wartości sprzed błędu, zapisy nie; ustawia je też błąd w obsłudze innego błędu
    db.execute("CREATE TABLE log (msg text)", &[]).unwrap();
    db.execute(
        "DO $$
         DECLARE n int := 0;
         BEGIN
             FOR i IN 1..3 LOOP
                 BEGIN
                     n := n + 1;
                     INSERT INTO log VALUES ('row ' || i);
                     IF i = 2 THEN RAISE unique_violation; END IF;
                 EXCEPTION WHEN unique_violation THEN
                     BEGIN
                         RAISE EXCEPTION 'inner';
                     EXCEPTION WHEN OTHERS THEN
                         INSERT INTO log VALUES (SQLERRM || ' ' || n);
                     END;
                     INSERT INTO log VALUES (SQLSTATE);
                 END;
             END LOOP;
         END $$",
        &[],
    )
    .unwrap();
    assert_eq!(rows(&db, "SELECT msg FROM log"), ["row 1", "inner 2", "23505", "row 3"]);
    db.check_integrity().unwrap();
}

/// `EXECUTE` zmieniające tabelę, której używa instrukcja w toku: 55006 jak w PostgreSQL. Bez tej kontroli strony zwolnione przez DDL
/// dostałyby jeszcze wiersze, a nowy indeks nie znałby wierszy zapisanych później.
#[test]
fn tables_in_use_cannot_be_rebuilt() {
    let setup = || {
        db(&[
            "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
            "CREATE INDEX ix ON t (v)",
            "INSERT INTO t SELECT g, g * 10 FROM generate_series(1, 1000) g",
            "CREATE VIEW vw AS SELECT id, v FROM t",
            "CREATE TABLE child (id INT REFERENCES t ON DELETE CASCADE)",
            "CREATE TABLE other (a INT)",
        ])
    };
    let ddl = [
        "DROP TABLE t CASCADE",
        "TRUNCATE t CASCADE",
        "CREATE INDEX ix2 ON t (v)",
        "DROP INDEX ix",
        "REINDEX TABLE t",
        "ALTER TABLE t ADD COLUMN z int DEFAULT 5",
        "DROP TRIGGER a ON t",
    ];
    for ddl in ddl {
        let run = |when: &str, sql: &str| {
            let db = setup();
            db.execute(&format!("CREATE FUNCTION g(x int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN IF x = 3 THEN EXECUTE '{ddl}'; END IF; RETURN x; END $$"), &[]).unwrap();
            db.execute("CREATE FUNCTION tg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id = 1003 THEN PERFORM g(3); END IF; RETURN NEW; END $$", &[]).unwrap();
            db.execute("CREATE FUNCTION h() RETURNS bigint LANGUAGE plpgsql AS $$ DECLARE n bigint; BEGIN SELECT sum(g(id)) INTO n FROM vw; RETURN n; END $$", &[]).unwrap();
            db.execute("CREATE FUNCTION e() RETURNS bigint LANGUAGE plpgsql AS $$ DECLARE n bigint := (SELECT sum(g(id)) FROM t); BEGIN RETURN n; END $$", &[]).unwrap();
            db.execute(&format!("CREATE TRIGGER a {when} ON t FOR EACH ROW EXECUTE FUNCTION tg()"), &[]).unwrap();
            let e = db.execute(sql, &[]).or_else(|e| if e.sqlstate() == "0A000" || sql.starts_with("SELECT") { db.query(sql, &[]).map(|r| r.count() as u64) } else { Err(e) }).unwrap_err();
            assert_eq!(e.sqlstate(), "55006", "{ddl}: {sql}: {e}");
            db.check_integrity().unwrap();
            assert_eq!(one(&db, "SELECT count(*) FROM t"), "1000", "{ddl}: {sql}");
        };
        run("BEFORE INSERT", "INSERT INTO t SELECT g, g FROM generate_series(1001, 1005) g");
        run("AFTER INSERT", "INSERT INTO t SELECT g, g FROM generate_series(1001, 1005) g");
        run("BEFORE INSERT", "SELECT sum(g(id)) FROM t");
        run("BEFORE INSERT", "SELECT sum(g(id)) FROM vw");
        run("BEFORE INSERT", "UPDATE t SET v = g(id) WHERE id < 10");
        run("BEFORE INSERT", "DELETE FROM t WHERE g(id) = 5");
        run("BEFORE INSERT", "SELECT h()");
        run("BEFORE INSERT", "SELECT e()");
        run("BEFORE INSERT", "INSERT INTO other SELECT g(id) FROM t");
    }
    // inna tabela nie przeszkadza, także nowa tabela z wyzwalacza (częsty wzorzec: partycje tworzone w locie)
    let db = setup();
    db.execute("CREATE FUNCTION part() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN EXECUTE 'CREATE TABLE IF NOT EXISTS part_' || NEW.v || ' (id int)'; EXECUTE 'INSERT INTO part_' || NEW.v || ' VALUES ($1)' USING NEW.id; RETURN NEW; END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER p BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION part()", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (2001, 1), (2002, 2), (2003, 1)", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id FROM part_1"), ["2001", "2003"]);
    assert_eq!(rows(&db, "SELECT id FROM part_2"), ["2002"]);
    db.check_integrity().unwrap();
}

/// Zapytanie w treści funkcji czyta tabelę, którą zmienia wołana przez nie funkcja; schemat zmieniony piętro niżej.
#[test]
fn called_functions_change_data_and_schema() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "INSERT INTO t SELECT g, g FROM generate_series(1, 1000) g",
        "CREATE FUNCTION shift(x int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN UPDATE t SET id = id + 100000 WHERE id = x; RETURN x; END $$",
        "CREATE FUNCTION by_loop() RETURNS bigint LANGUAGE plpgsql AS $$
         DECLARE r record; n bigint := 0;
         BEGIN FOR r IN SELECT id FROM t LOOP PERFORM shift(r.id); n := n + 1; END LOOP; RETURN n; END $$",
        "CREATE FUNCTION by_perform() RETURNS bigint LANGUAGE plpgsql AS $$
         DECLARE n bigint; BEGIN PERFORM shift(id) FROM t; GET DIAGNOSTICS n = ROW_COUNT; RETURN n; END $$",
        "CREATE FUNCTION by_into() RETURNS bigint LANGUAGE plpgsql AS $$ DECLARE n bigint; BEGIN SELECT count(shift(id)) INTO n FROM t; RETURN n; END $$",
        "CREATE FUNCTION by_assign() RETURNS bigint LANGUAGE plpgsql AS $$ DECLARE n bigint; BEGIN n := (SELECT count(shift(id)) FROM t); RETURN n; END $$",
        "CREATE FUNCTION by_cursor() RETURNS bigint LANGUAGE plpgsql AS $$
         DECLARE c CURSOR FOR SELECT shift(id) AS x FROM t; r record; n bigint := 0; BEGIN FOR r IN c LOOP n := n + 1; END LOOP; RETURN n; END $$",
    ]);
    for (i, f) in ["by_loop", "by_perform", "by_into", "by_assign", "by_cursor"].iter().enumerate() {
        assert_eq!(one(&db, &format!("SELECT {f}()")), "1000", "{f}");
        assert_eq!(one(&db, "SELECT min(id) || ',' || count(*) FROM t"), format!("{},1000", (i + 1) * 100000 + 1), "{f}");
        db.check_integrity().unwrap();
    }

    // to samo bez PL/pgSQL: każda instrukcja czyta stan sprzed siebie
    db.execute("CREATE TABLE n (a bigint)", &[]).unwrap();
    for (i, sql) in [
        "INSERT INTO n SELECT count(shift(id)) FROM t",
        "INSERT INTO n VALUES ((SELECT count(shift(id)) FROM t))",
        "UPDATE n SET a = (SELECT count(shift(id)) FROM t)",
        "DELETE FROM n WHERE a <> (SELECT count(shift(id)) FROM t)",
        "UPDATE n SET a = x.c FROM (SELECT count(shift(id)) AS c FROM t) x",
        "DELETE FROM n USING (SELECT count(shift(id)) AS c FROM t) x WHERE a <> x.c",
        "MERGE INTO n USING (SELECT count(shift(id)) AS c FROM t) x ON a = x.c WHEN MATCHED THEN UPDATE SET a = x.c",
    ]
    .iter()
    .enumerate()
    {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert_eq!(rows(&db, "SELECT DISTINCT a FROM n"), ["1000"], "{sql}");
        assert_eq!(one(&db, "SELECT min(id) || ',' || count(*) FROM t"), format!("{},1000", (i + 6) * 100000 + 1), "{sql}");
    }
    assert_eq!(one(&db, "SELECT (SELECT count(shift(id)) FROM t)"), "1000");
    db.check_integrity().unwrap();

    // plan zapytania o tabelę zastąpioną przez wołaną funkcję
    db.execute("CREATE FUNCTION again(n int) RETURNS void LANGUAGE plpgsql AS $$ BEGIN EXECUTE 'DROP TABLE t'; EXECUTE 'CREATE TABLE t (a text, id int)'; EXECUTE 'INSERT INTO t SELECT ''x'', g FROM generate_series(1, $1) g' USING n; END $$", &[]).unwrap();
    db.execute("CREATE FUNCTION counts() RETURNS text LANGUAGE plpgsql AS $$ DECLARE n int; o text := ''; BEGIN FOR i IN 1..3 LOOP SELECT count(id) INTO n FROM t; o := o || n || ' '; PERFORM again(i); END LOOP; RETURN o; END $$", &[]).unwrap();
    assert_eq!(one(&db, "SELECT counts()"), "1000 1 2 ");
    assert_eq!(one(&db, "SELECT count(*) FROM t"), "3");

    // wycofany schemat nie może zostać we wspólnej pamięci
    db.execute("CREATE FUNCTION reads() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM t'", &[]).unwrap();
    for end in ["RAISE EXCEPTION 'undo'", "NULL"] {
        let result = db.execute(&format!("DO $$ DECLARE n bigint; BEGIN PERFORM again(50); n := reads(); IF n <> 50 THEN RAISE 'got %', n; END IF; {end}; END $$"), &[]);
        assert_eq!(result.is_err(), end != "NULL", "{result:?}");
        let n = if end == "NULL" { "50" } else { "3" };
        db.execute("CREATE TABLE IF NOT EXISTS unrelated (a int)", &[]).unwrap();
        assert_eq!(one(&db, "SELECT reads()"), n);
        assert_eq!(one(&db, "SELECT count(*) FROM t"), n);
    }
    db.check_integrity().unwrap();
}

/// Numer z sekwencji pobrany w bloku cofniętym przez `EXCEPTION` (albo przed `ROLLBACK TO`) jest zużyty także po ponownym otwarciu.
#[test]
fn sequences_survive_subtransaction_rollback() {
    let path = std::env::temp_dir().join(format!("jadeite-plseq-{}.jdt", std::process::id()));
    let clean = || {
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    };
    clean();
    {
        let db = Db::open(&path).unwrap();
        db.execute("CREATE SEQUENCE s", &[]).unwrap();
        db.execute("CREATE TABLE q (id bigint PRIMARY KEY)", &[]).unwrap();
        db.execute("DO $$ DECLARE x bigint; BEGIN BEGIN x := nextval('s'); PERFORM 1 / 0; EXCEPTION WHEN division_by_zero THEN NULL; END; INSERT INTO q VALUES (x); END $$", &[]).unwrap();
        let mut tx = db.begin().unwrap();
        tx.savepoint("p").unwrap();
        let x = tx.query("SELECT nextval('s')", &[]).unwrap().next().unwrap().unwrap()[0].clone();
        tx.rollback_to("p").unwrap();
        tx.execute("INSERT INTO q VALUES ($1)", &[x]).unwrap();
        tx.commit().unwrap();
        db.close().unwrap();
    }
    let db = Db::open(&path).unwrap();
    db.execute("INSERT INTO q VALUES (nextval('s'))", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id FROM q ORDER BY id"), ["1", "2", "3"]);
    db.check_integrity().unwrap();
    drop(db);
    clean();
}

#[test]
fn schema_changes_inside_blocks() {
    // najczęstszy wzór z migracji: zmiana tylko wtedy, gdy jeszcze jej nie ma
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1), (2)", &[]).unwrap();
    let add = "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_name = 't' AND column_name = 'note') THEN \
               ALTER TABLE t ADD COLUMN note text DEFAULT 'new'; UPDATE t SET note = 'old' WHERE id = 1; END IF; END $$";
    db.execute(add, &[]).unwrap();
    db.execute(add, &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id, note FROM t ORDER BY id"), ["1|old", "2|new"]);
    db.execute(
        "DO $$ DECLARE n int; BEGIN CREATE TABLE a (x int PRIMARY KEY, y int); CREATE INDEX a_y ON a (y); INSERT INTO a SELECT g, g FROM generate_series(1, 5) g; \
         SELECT count(*) INTO n FROM a WHERE y > 2; TRUNCATE a; INSERT INTO a VALUES (n, n); REINDEX TABLE a; \
         BEGIN CREATE TABLE t (x int); EXCEPTION WHEN duplicate_table THEN INSERT INTO a VALUES (10, 10); END; \
         BEGIN DROP TABLE t; RAISE 'back'; EXCEPTION WHEN raise_exception THEN NULL; END; \
         CREATE FUNCTION twice(n int) RETURNS int LANGUAGE sql AS 'SELECT n * 2'; UPDATE a SET y = twice(y); END $$",
        &[],
    )
    .unwrap();
    assert_eq!(rows(&db, "SELECT x, y FROM a ORDER BY x"), ["3|6", "10|20"]);
    assert_eq!(one(&db, "SELECT count(*) FROM t"), "2");
    assert_eq!(db.execute("DO 'BEGIN DROP TABLE a; PERFORM 1 / 0; END'", &[]).unwrap_err().sqlstate(), "22012");
    assert_eq!(one(&db, "SELECT count(*) FROM a"), "2");
    db.check_integrity().unwrap();
}

/// Głębokość rekurencji rośnie razem ze stosem wątku (21i), a mały stos kończy się `54001`, nie awarią procesu.
#[test]
fn recursion_scales_with_thread_stack() {
    // glibc używa z powrotem stosów z cache do 4× większych niż żądane (`nptl/allocatestack.c`),
    // więc `small = 256 KiB` nie dostanie domyślnego stosu 2 MiB, a `medium = 2 MiB` uruchamia się przed `large = 4 MiB`.
    let (small, medium, large) = if cfg!(debug_assertions) {
        (2 << 20, 4 << 20, 8 << 20)
    } else {
        (256 << 10, 2 << 20, 4 << 20)
    };
    let max_depth = |stack: usize| {
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn(|| {
                let db = Db::memory().unwrap();
                db.execute(
                    "CREATE FUNCTION down(n int) RETURNS int LANGUAGE plpgsql AS $$
                     BEGIN IF n <= 0 THEN RETURN 0; END IF; RETURN 1 + down(n - 1); END $$",
                    &[],
                )
                .unwrap();
                // najpierw nieskończona rekurencja na tym stosie musi dać 54001
                assert_eq!(fail(&db, "SELECT down(100000)").code, "54001");
                let mut lo = 0i32;
                let mut hi = 2000i32;
                while lo < hi {
                    let mid = (lo + hi + 1) / 2;
                    let ok = db.query(&format!("SELECT down({mid})"), &[]).and_then(|mut r| r.next().unwrap()).is_ok();
                    if ok {
                        lo = mid;
                    } else {
                        hi = mid - 1;
                    }
                }
                lo
            })
            .unwrap()
            .join()
            .unwrap()
    };
    let d_small = max_depth(small);
    let d_medium = max_depth(medium);
    let d_large = max_depth(large);
    assert!(d_small < d_medium, "expected small ({d_small}) < medium ({d_medium})");
    assert!(d_medium < d_large, "expected medium ({d_medium}) < large ({d_large})");
    if !cfg!(debug_assertions) {
        assert!(d_large as f64 >= d_medium as f64 * 1.8, "expected 4 MiB depth ({d_large}) >= 1.8x 2 MiB depth ({d_medium})");
    }
}

/// Kontekst błędów (`SqlError::context`): kompilacja (parser i lekser), wykonanie, `DECLARE`, `ELSIF`, `CASE WHEN`,
/// stos wywołań, `PG_EXCEPTION_CONTEXT` i `RAISE;` bez duplikowania ramki.
#[test]
fn error_context_with_line_numbers() {
    let db = db(&["CREATE TABLE t (id INT PRIMARY KEY)"]);

    // błąd leksera w treści funkcji
    let e = fail(&db, "CREATE FUNCTION bad_lex() RETURNS void LANGUAGE plpgsql AS $$\nBEGIN\n  RAISE 'unterminated\nEND $$");
    assert_eq!(e.context.as_deref(), Some("compilation of PL/pgSQL function \"bad_lex\" near line 3"));

    // błąd składni w treści funkcji
    let e = fail(&db, "CREATE FUNCTION bad_parse() RETURNS void LANGUAGE plpgsql AS $$\nBEGIN\n  x := 1;\nEND $$");
    assert_eq!(e.context.as_deref(), Some("compilation of PL/pgSQL function \"bad_parse\" near line 3"));

    // błąd wykonania w DECLARE, ELSIF, CASE WHEN
    db.execute(
        "CREATE FUNCTION bad_decl() RETURNS int LANGUAGE plpgsql AS $$\nDECLARE\n  x int := 1 / 0;\nBEGIN\n  RETURN x;\nEND $$",
        &[],
    )
    .unwrap();
    assert_eq!(fail(&db, "SELECT bad_decl()").context.as_deref(), Some("PL/pgSQL function bad_decl() line 3"));

    db.execute(
        "CREATE FUNCTION bad_elsif(n int) RETURNS int LANGUAGE plpgsql AS $$\nBEGIN\n  IF n = 1 THEN\n    RETURN 1;\n  ELSIF (1 / 0) = 1 THEN\n    RETURN 2;\n  END IF;\n  RETURN 0;\nEND $$",
        &[],
    )
    .unwrap();
    assert_eq!(fail(&db, "SELECT bad_elsif(2)").context.as_deref(), Some("PL/pgSQL function bad_elsif(integer) line 5"));

    db.execute(
        "CREATE FUNCTION bad_case(n int) RETURNS int LANGUAGE plpgsql AS $$\nBEGIN\n  CASE\n    WHEN n = 1 THEN RETURN 1;\n    WHEN (1 / 0) = 1 THEN RETURN 2;\n  END CASE;\nEND $$",
        &[],
    )
    .unwrap();
    assert_eq!(fail(&db, "SELECT bad_case(2)").context.as_deref(), Some("PL/pgSQL function bad_case(integer) line 5"));

    // stos zagnieżdżonych wywołań + RAISE; bez duplikatu
    db.execute(
        "CREATE FUNCTION inner_err() RETURNS int LANGUAGE plpgsql AS $$\nBEGIN\n  PERFORM 1 / 0;\n  RETURN 0;\nEND $$",
        &[],
    )
    .unwrap();
    db.execute(
        "CREATE FUNCTION mid_reraise() RETURNS int LANGUAGE plpgsql AS $$\nBEGIN\n  RETURN inner_err();\nEXCEPTION WHEN division_by_zero THEN\n  RAISE;\nEND $$",
        &[],
    )
    .unwrap();
    db.execute(
        "CREATE FUNCTION outer_call() RETURNS int LANGUAGE plpgsql AS $$\nBEGIN\n  RETURN mid_reraise();\nEND $$",
        &[],
    )
    .unwrap();
    let e = fail(&db, "SELECT outer_call()");
    assert_eq!(e.code, "22012");
    assert_eq!(
        e.context.as_deref(),
        Some("PL/pgSQL function inner_err() line 3\nPL/pgSQL function mid_reraise() line 3\nPL/pgSQL function outer_call() line 3")
    );

    // GET STACKED DIAGNOSTICS ... = PG_EXCEPTION_CONTEXT
    db.execute(
        "CREATE FUNCTION stacked_ctx() RETURNS text LANGUAGE plpgsql AS $$\nDECLARE ctx text;\nBEGIN\n  PERFORM inner_err();\n  RETURN '';\nEXCEPTION WHEN division_by_zero THEN\n  GET STACKED DIAGNOSTICS ctx = PG_EXCEPTION_CONTEXT;\n  RETURN ctx;\nEND $$",
        &[],
    )
    .unwrap();
    assert_eq!(
        one(&db, "SELECT stacked_ctx()"),
        "PL/pgSQL function inner_err() line 3\nPL/pgSQL function stacked_ctx() line 4"
    );

    // blok bez RETURN (2F005)
    db.execute("CREATE FUNCTION no_ret() RETURNS int LANGUAGE plpgsql AS $$\nBEGIN\n  NULL;\nEND $$", &[]).unwrap();
    let e = fail(&db, "SELECT no_ret()");
    assert_eq!(e.code, "2F005");
    assert_eq!(e.context.as_deref(), Some("PL/pgSQL function no_ret()"));
}

/// Zbieranie komunikatów `RAISE NOTICE` / `INFO` / `WARNING` (`LOG`/`DEBUG` ignorowane).
#[test]
fn notices_are_collected() {
    let db = db(&[]);
    db.execute(
        "CREATE FUNCTION emit_all(x int) RETURNS int LANGUAGE plpgsql AS $$
         BEGIN
             RAISE DEBUG 'hidden debug';
             RAISE LOG 'hidden log';
             RAISE INFO 'info %', x;
             RAISE NOTICE 'notice %% %', x USING DETAIL = 'd1', HINT = 'h1';
             RAISE WARNING 'warn %', x USING ERRCODE = '0100C';
             BEGIN
                 RAISE NOTICE 'before err';
                 PERFORM 1 / 0;
             EXCEPTION WHEN division_by_zero THEN
                 RAISE NOTICE 'caught %', SQLSTATE;
             END;
             RETURN x;
         END $$",
        &[],
    )
    .unwrap();
    let (res, notices) = jadeite::collect_notices(|| one(&db, "SELECT emit_all(42)"));
    assert_eq!(res, "42");
    assert_eq!(
        notices,
        vec![
            jadeite::Notice { code: "00000", message: "info 42".into(), detail: None, hint: None },
            jadeite::Notice { code: "00000", message: "notice % 42".into(), detail: Some("d1".into()), hint: Some("h1".into()) },
            jadeite::Notice { code: "0100C", message: "warn 42".into(), detail: None, hint: None },
            jadeite::Notice { code: "00000", message: "before err".into(), detail: None, hint: None },
            jadeite::Notice { code: "00000", message: "caught 22012".into(), detail: None, hint: None },
        ]
    );
}

/// Plan `IF [NOT] EXISTS (SELECT ...)` jest pamiętany, ale wyniki zawsze odpowiadają bieżącym danym i schematowi.
#[test]
fn if_exists_cached_plan_stays_fresh() {
    let db = db(&["CREATE TABLE items (id INT PRIMARY KEY, v INT)"]);
    db.execute(
        "CREATE FUNCTION toggle_items(n int) RETURNS text LANGUAGE plpgsql AS $$
         DECLARE out text := '';
         BEGIN
             FOR i IN 1..n LOOP
                 IF NOT EXISTS (SELECT 1 FROM items WHERE id = i) THEN
                     INSERT INTO items (id, v) VALUES (i, i * 10);
                     out := out || '+';
                 END IF;
                 IF EXISTS (SELECT 1 FROM items WHERE id = i) THEN
                     out := out || '!';
                 END IF;
                 IF i % 2 = 0 THEN
                     DELETE FROM items WHERE id = i;
                 END IF;
                 IF EXISTS (SELECT 1 FROM items WHERE id = i) THEN
                     out := out || 'k';
                 ELSE
                     out := out || 'd';
                 END IF;
             END LOOP;
             RETURN out;
         END $$",
        &[],
    )
    .unwrap();
    assert_eq!(one(&db, "SELECT toggle_items(4)"), "+!k+!d+!k+!d");
    // drugie wywołanie korzysta ze wspólnego planu z `Snippet::ready`
    assert_eq!(one(&db, "SELECT toggle_items(4)"), "!k+!d!k+!d");
    // zmiana schematu unieważnia pamięć planu
    db.execute("DROP TABLE items", &[]).unwrap();
    db.execute("CREATE TABLE items (v text, id int PRIMARY KEY)", &[]).unwrap();
    db.execute("INSERT INTO items VALUES ('x', 1)", &[]).unwrap();
    assert_eq!(one(&db, "SELECT toggle_items(2)"), "!k+!d");
}

#[test]
fn audit_090_plpgsql_fixes() {
    let db = Db::memory().unwrap();
    // A1 #2: EXCEPTION WHEN cofa zapisy przez widok zapisujący
    db.execute("CREATE TABLE alog (x int)", &[]).unwrap();
    db.execute("CREATE FUNCTION do_log(v int) RETURNS int VOLATILE LANGUAGE plpgsql AS $$ BEGIN INSERT INTO alog VALUES (v); RETURN v; END $$", &[]).unwrap();
    db.execute("CREATE VIEW v_log AS SELECT do_log(1) AS x", &[]).unwrap();
    db.execute(
        "CREATE FUNCTION try_view_write() RETURNS void LANGUAGE plpgsql AS $$
        DECLARE y int;
        BEGIN
            SELECT x INTO y FROM v_log;
            RAISE EXCEPTION 'undo';
        EXCEPTION WHEN others THEN
            NULL;
        END $$",
        &[],
    ).unwrap();
    db.execute("DO $$ BEGIN PERFORM try_view_write(); END $$", &[]).unwrap();
    assert_eq!(one(&db, "SELECT count(*) FROM alog"), "0");

    // A1 #3: podindeks tablicy z podzapytaniem nie zatruwa pamięci planu
    db.execute("CREATE TABLE idx_tbl (v int)", &[]).unwrap();
    db.execute("INSERT INTO idx_tbl VALUES (1)", &[]).unwrap();
    db.execute(
        "CREATE FUNCTION set_at_sub() RETURNS int[] LANGUAGE plpgsql AS $$
        DECLARE a int[] := ARRAY[0, 0, 0];
        BEGIN
            a[(SELECT v FROM idx_tbl)] := 99;
            RETURN a;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT set_at_sub()"), "{99,0,0}");
    db.execute("UPDATE idx_tbl SET v = 2", &[]).unwrap();
    assert_eq!(one(&db, "SELECT set_at_sub()"), "{0,99,0}");

    // A1 #4: Run::keep nie zapisuje nietrwałego planu widoku z podzapytaniem w pętli
    db.execute("CREATE TABLE lt1 (id int)", &[]).unwrap();
    db.execute("INSERT INTO lt1 VALUES (1)", &[]).unwrap();
    db.execute("CREATE TABLE lt2 (x int)", &[]).unwrap();
    db.execute("CREATE VIEW v_sub AS SELECT id FROM lt1 WHERE id IN (SELECT x FROM lt2)", &[]).unwrap();
    db.execute(
        "CREATE FUNCTION loop_view_sub() RETURNS int[] LANGUAGE plpgsql AS $$
        DECLARE res int[] := '{}'; cnt int;
        BEGIN
            FOR i IN 1..2 LOOP
                SELECT count(*) INTO cnt FROM v_sub;
                res := res || cnt;
                INSERT INTO lt2 VALUES (1);
            END LOOP;
            RETURN res;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT loop_view_sub()"), "{0,1}");

    // A1 #5: DEFAULT nextval('seq') jest jawnie odrzucane (0A000) przy tworzeniu funkcji
    db.execute("CREATE SEQUENCE gseq", &[]).unwrap();
    assert_eq!(
        fail(&db, "CREATE FUNCTION gnext(x bigint DEFAULT nextval('gseq')) RETURNS bigint LANGUAGE sql AS 'SELECT x'").code,
        "0A000"
    );

    // A1 #6: EXECUTE ... USING zachowuje typ NULL
    db.execute("CREATE FUNCTION dyn_setof(a int) RETURNS SETOF int LANGUAGE plpgsql AS $$ BEGIN RETURN QUERY EXECUTE 'SELECT $1' USING a; END $$", &[]).unwrap();
    assert_eq!(one(&db, "SELECT coalesce(x::text, 'null') FROM dyn_setof(NULL) x"), "null");
    db.execute("CREATE FUNCTION ov(x int) RETURNS text LANGUAGE sql AS 'SELECT ''int'''", &[]).unwrap();
    db.execute("CREATE FUNCTION ov(x text) RETURNS text LANGUAGE sql AS 'SELECT ''text'''", &[]).unwrap();
    db.execute("CREATE FUNCTION call_ov(a int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE r text; BEGIN EXECUTE 'SELECT ov($1)' INTO r USING a; RETURN r; END $$", &[]).unwrap();
    assert_eq!(one(&db, "SELECT call_ov(NULL)"), "int");

    // A1 #8: RAISE NOTICE; jest błędem składni, nie reraise
    assert_eq!(fail(&db, "CREATE FUNCTION bad_raise() RETURNS void LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE; END $$").code, "42601");

    // A1 #11: EXECUTE 'SELECT ...' INTO ma ROW_COUNT = 1, a błąd STRICT nie nadpisuje ROW_COUNT
    db.execute("CREATE TABLE rc_t (id int)", &[]).unwrap();
    db.execute("INSERT INTO rc_t VALUES (1), (2), (3)", &[]).unwrap();
    db.execute(
        "CREATE FUNCTION exec_rc() RETURNS text LANGUAGE plpgsql AS $$
        DECLARE x int; n1 int; n2 int;
        BEGIN
            EXECUTE 'SELECT id FROM rc_t' INTO x;
            GET DIAGNOSTICS n1 = ROW_COUNT;
            BEGIN
                EXECUTE 'SELECT id FROM rc_t' INTO STRICT x;
            EXCEPTION WHEN too_many_rows THEN
                GET DIAGNOSTICS n2 = ROW_COUNT;
            END;
            RETURN n1 || ',' || n2;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT exec_rc()"), "1,1");

    // A1 #12 i #13: MOVE FORWARD 0 i pominięte FROM/IN
    db.execute(
        "CREATE FUNCTION cur_moves() RETURNS text LANGUAGE plpgsql AS $$
        DECLARE c SCROLL CURSOR FOR SELECT id FROM rc_t ORDER BY id; x int; n0 int; f0 bool;
        BEGIN
            OPEN c;
            FETCH NEXT c INTO x;
            MOVE FORWARD 0 c;
            GET DIAGNOSTICS n0 = ROW_COUNT;
            f0 := FOUND;
            FETCH ABSOLUTE 2 c INTO x;
            CLOSE c;
            RETURN n0 || ',' || f0 || ',' || x;
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT cur_moves()"), "0,false,2");

    // A1 #14: CASE NULL WHEN 1
    db.execute("DO $$ BEGIN CASE NULL WHEN 1 THEN NULL; ELSE NULL; END CASE; END $$", &[]).unwrap();

    // A1 #15: nadpisanie zmiennej kursora jest zabronione
    assert_eq!(fail(&db, "CREATE FUNCTION bad_cur() RETURNS void LANGUAGE plpgsql AS $$ DECLARE c refcursor; BEGIN c := 'x'; END $$").code, "42804");

    // A1 #18: WHILE zgłasza numer linii warunku w iteracji >= 2
    db.execute(
        "CREATE FUNCTION bad_while() RETURNS void LANGUAGE plpgsql AS $$\nDECLARE i int := 1;\nBEGIN\n  WHILE 1 / i > 0 LOOP\n    i := i - 1;\n  END LOOP;\nEND $$",
        &[],
    ).unwrap();
    assert_eq!(fail(&db, "SELECT bad_while()").context.as_deref(), Some("PL/pgSQL function bad_while() line 4"));

    // A1 #20: wielkość liter ERRCODE, RETURN NEXT NULL w SETOF tabela, zamknięty kursor po FOR
    db.execute("DO $$ BEGIN BEGIN RAISE USING ERRCODE = 'UNIQUE_VIOLATION'; EXCEPTION WHEN unique_violation THEN NULL; END; BEGIN RAISE USING ERRCODE = 'p0001'; EXCEPTION WHEN sqlstate 'P0001' THEN NULL; END; END $$", &[]).unwrap();
    db.execute("CREATE FUNCTION null_row() RETURNS SETOF rc_t LANGUAGE plpgsql AS $$ BEGIN RETURN NEXT NULL; END $$", &[]).unwrap();
    assert_eq!(one(&db, "SELECT coalesce(id::text, 'null') FROM null_row()"), "null");
    db.execute(
        "CREATE FUNCTION for_close() RETURNS text LANGUAGE plpgsql AS $$
        DECLARE bc CURSOR FOR SELECT id FROM rc_t; r record;
        BEGIN
            FOR r IN bc LOOP NULL; END LOOP;
            CLOSE bc;
            RETURN 'bad';
        EXCEPTION WHEN invalid_cursor_name THEN
            RETURN 'closed';
        END $$",
        &[],
    ).unwrap();
    assert_eq!(one(&db, "SELECT for_close()"), "closed");
    db.check_integrity().unwrap();
}
