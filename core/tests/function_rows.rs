//! Argumenty funkcji (`DEFAULT`, `VARIADIC`, nazwy, `OUT`) i funkcje zwracające wiersze (0.9.0, 21h).

use jadeite::{Db, Error, SqlError, Value};

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    run(&db, setup);
    db
}

fn run(db: &Db, list: &[&str]) {
    for s in list {
        db.execute(s, &[]).unwrap_or_else(|e| panic!("{s}: {e}"));
    }
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    let text = |v: &Value| if matches!(v, Value::Null) { "NULL".to_string() } else { v.to_string() };
    let all = db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    all.map(|r| r.unwrap_or_else(|e| panic!("{sql}: {e}")).into_values().iter().map(text).collect::<Vec<_>>().join("|")).collect()
}

fn one(db: &Db, sql: &str) -> String {
    rows(db, sql).join(" / ")
}

fn names(db: &Db, sql: &str) -> Vec<String> {
    db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}")).columns().iter().map(|c| c.name.clone()).collect()
}

fn fail(db: &Db, sql: &str) -> SqlError {
    let done = if sql.starts_with("SELECT") { db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map(drop) } else { db.execute(sql, &[]).map(drop) };
    match done.map(|()| panic!("no error: {sql}")).unwrap_err() {
        Error::Sql(e) => *e,
        e => panic!("{sql}: {e}"),
    }
}

fn fails(db: &Db, cases: &[(&str, &str, &str)]) {
    for (sql, code, message) in cases {
        let e = fail(db, sql);
        assert_eq!(e.code, *code, "{sql}: {}", e.message);
        assert!(e.message.contains(message), "{sql}: {}", e.message);
    }
}

const ITEMS: [&str; 2] = [
    "CREATE TABLE item (id INT PRIMARY KEY, name TEXT, price NUMERIC)",
    "INSERT INTO item VALUES (1, 'pen', 2), (2, 'book', 30), (3, 'lamp', 80)",
];

#[test]
fn defaults_and_names() {
    let db = db(&[
        "CREATE FUNCTION f(a int, b int DEFAULT 10, c text = 'x' || 'y') RETURNS text LANGUAGE sql AS $$ SELECT a || ':' || b || ':' || c $$",
        "CREATE FUNCTION p(a int, b int DEFAULT 2) RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN a * 100 + $2; END $$",
        "CREATE FUNCTION late(at timestamptz DEFAULT now()) RETURNS boolean LANGUAGE sql AS $$ SELECT at = now() $$",
        "CREATE FUNCTION twice(n int DEFAULT p(1)) RETURNS int LANGUAGE sql AS $$ SELECT n * 2 $$",
        "CREATE FUNCTION small(n smallint DEFAULT 7) RETURNS text LANGUAGE sql AS $$ SELECT n::text $$",
    ]);
    for (sql, expected) in [
        ("SELECT f(1)", "1:10:xy"),
        ("SELECT f(1, 2)", "1:2:xy"),
        ("SELECT f(1, c => 'z')", "1:10:z"),
        ("SELECT f(c => 'z', a => 3)", "3:10:z"),
        ("SELECT f(b => 4, a => 3, c => NULL)", "NULL"),
        ("SELECT p(1), p(b => 5, a => 1)", "102|105"),
        ("SELECT twice()", "204"),
        ("SELECT small()", "7"),
        ("SELECT p(x.n) FROM (VALUES (1), (2)) x(n) ORDER BY 1", "102 / 202"),
    ] {
        assert_eq!(one(&db, sql), expected, "{sql}");
    }
    // wartość `now()` nie może zostać w zapamiętanym planie
    for _ in 0..3 {
        assert_eq!(one(&db, "SELECT late()"), "true");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    fails(&db, &[
        ("SELECT f()", "42883", "function f() does not exist"),
        ("SELECT f(1, 2, 'a', 4)", "42883", "does not exist"),
        ("SELECT f(1, d => 4)", "42883", "f(integer, d => integer) does not exist"),
        ("SELECT f(1, a => 4)", "42883", "does not exist"),
        ("SELECT f(a => 1, 2)", "42601", "positional argument cannot follow named argument"),
        ("SELECT f(a => 1, a => 2)", "42601", "used more than once"),
        ("CREATE FUNCTION g(a int DEFAULT 1, b int) RETURNS int LANGUAGE sql AS 'SELECT 1'", "42P13", "input parameters after one with a default"),
        ("CREATE FUNCTION g(a int DEFAULT 'x') RETURNS int LANGUAGE sql AS 'SELECT 1'", "22P02", "integer"),
        ("CREATE FUNCTION g(a int DEFAULT true) RETURNS int LANGUAGE sql AS 'SELECT 1'", "42804", "argument of DEFAULT must be type integer"),
        ("CREATE FUNCTION g(a int DEFAULT b) RETURNS int LANGUAGE sql AS 'SELECT 1'", "42P10", "cannot use column references"),
        ("CREATE FUNCTION g(a int, b int DEFAULT $1) RETURNS int LANGUAGE sql AS 'SELECT 1'", "42P02", "there is no parameter $1"),
        ("CREATE FUNCTION g(a int DEFAULT (SELECT 1)) RETURNS int LANGUAGE sql AS 'SELECT 1'", "0A000", "parameter default value"),
        ("CREATE FUNCTION g(OUT a int DEFAULT 1) LANGUAGE sql AS 'SELECT 1'", "42P13", "only input parameters can have default values"),
        ("CREATE OR REPLACE FUNCTION p(a int, b int) RETURNS int LANGUAGE sql AS 'SELECT 1'", "42P13", "cannot remove parameter defaults"),
        ("DROP FUNCTION f(int, int, text DEFAULT 'a')", "42601", ""),
    ]);
    run(&db, &["CREATE OR REPLACE FUNCTION p(a int, b int DEFAULT 3) RETURNS int LANGUAGE sql AS 'SELECT a * b'"]);
    assert_eq!(one(&db, "SELECT p(5)"), "15");
    // wartość domyślna parametru tworzy zależność (jak w PostgreSQL), w odróżnieniu od treści funkcji
    assert_eq!(fail(&db, "DROP FUNCTION p(int, int)").code, "2BP01");
    run(&db, &["DROP FUNCTION p(int, int) CASCADE"]);
    assert_eq!(fail(&db, "SELECT twice()").code, "42883");
}

#[test]
fn the_best_variant_wins() {
    let db = db(&[
        "CREATE FUNCTION v(int) RETURNS text LANGUAGE sql AS $$ SELECT 'one' $$",
        "CREATE FUNCTION v(int, int DEFAULT 1) RETURNS text LANGUAGE sql AS $$ SELECT 'default' $$",
        "CREATE FUNCTION v(VARIADIC int[]) RETURNS text LANGUAGE sql AS $$ SELECT 'variadic ' || $1::text $$",
        "CREATE FUNCTION d(int, int DEFAULT 1) RETURNS int LANGUAGE sql AS 'SELECT 1'",
        "CREATE FUNCTION d(int, text DEFAULT 'a') RETURNS int LANGUAGE sql AS 'SELECT 2'",
    ]);
    for (sql, expected) in [
        ("SELECT v(1)", "one"),
        ("SELECT v(1, 2)", "default"),
        ("SELECT v(1, 2, 3)", "variadic {1,2,3}"),
        ("SELECT v(VARIADIC ARRAY[4, 5])", "variadic {4,5}"),
        ("SELECT v(VARIADIC '{}')", "variadic {}"),
        ("SELECT d(1, 'x')", "2"),
    ] {
        assert_eq!(one(&db, sql), expected, "{sql}");
    }
    fails(&db, &[("SELECT d(1)", "42725", "function d(integer) is not unique"), ("SELECT v()", "42883", "does not exist")]);
}

#[test]
fn variadic() {
    let db = db(&[
        "CREATE FUNCTION j(sep text, VARIADIC list text[]) RETURNS text LANGUAGE sql AS $$ SELECT array_to_string(list, sep) $$",
        "CREATE FUNCTION total(VARIADIC n numeric[] DEFAULT '{5}') RETURNS numeric LANGUAGE plpgsql AS
         $$ DECLARE s numeric := 0; x numeric; BEGIN FOREACH x IN ARRAY n LOOP s := s + x; END LOOP; RETURN s; END $$",
    ]);
    for (sql, expected) in [
        ("SELECT j('-', 'a')", "a"),
        ("SELECT j('-', 'a', 'b', 'c')", "a-b-c"),
        ("SELECT j('-', VARIADIC ARRAY['a', 'b'])", "a-b"),
        ("SELECT j(sep => '+', VARIADIC list => ARRAY['a', 'b'])", "a+b"),
        ("SELECT total(), total(1), total(1, 2.5, 3::bigint)", "5|1|6.5"),
        ("SELECT * FROM total(1, 2)", "3"),
        ("SELECT * FROM total(VARIADIC '{7,8}')", "15"),
    ] {
        assert_eq!(one(&db, sql), expected, "{sql}");
    }
    fails(&db, &[
        ("SELECT j('-')", "42883", "does not exist"),
        ("SELECT j('-', VARIADIC ARRAY['a'], 'b')", "42601", "VARIADIC parameter must be the last"),
        ("CREATE FUNCTION g(VARIADIC a int) RETURNS int LANGUAGE sql AS 'SELECT 1'", "42P13", "VARIADIC parameter must be an array"),
        ("CREATE FUNCTION g(VARIADIC a int[], b int) RETURNS int LANGUAGE sql AS 'SELECT 1'", "42P13", "VARIADIC parameter must be the last"),
    ]);
}

#[test]
fn out_parameters() {
    let db = db(&[
        "CREATE FUNCTION one_out(a int, OUT doubled int) LANGUAGE sql AS 'SELECT a * 2'",
        "CREATE FUNCTION two(a int, OUT sum int, OUT text) LANGUAGE sql AS $$ SELECT a + 1, 'n' || $1 $$",
        "CREATE FUNCTION pl(INOUT a int, b int, OUT c text) LANGUAGE plpgsql AS $$ BEGIN a := a + b; IF b > 5 THEN RETURN; END IF; c := 'small ' || $2; $3 := c || '!'; END $$",
        "CREATE FUNCTION pl_one(a int, OUT r text) RETURNS text LANGUAGE plpgsql AS $$ BEGIN r := 'r' || a; END $$",
        "CREATE FUNCTION empty(OUT a int, OUT b int) LANGUAGE sql AS 'SELECT 1, 2 WHERE false'",
        "CREATE FUNCTION strict_two(a int, OUT b int, OUT c int) STRICT LANGUAGE sql AS 'SELECT a, a'",
    ]);
    for (sql, expected) in [
        ("SELECT one_out(4)", "8"),
        ("SELECT * FROM two(4)", "5|n4"),
        ("SELECT t.sum FROM two(4) t", "5"),
        ("SELECT x, y FROM two(4) AS t(x, y)", "5|n4"),
        ("SELECT * FROM pl(1, 2)", "3|small 2!"),
        ("SELECT * FROM pl(1, 9)", "10|NULL"),
        ("SELECT pl_one(3)", "r3"),
        ("SELECT * FROM empty()", "NULL|NULL"),
        ("SELECT * FROM strict_two(NULL)", "NULL|NULL"),
        ("SELECT n, f.c FROM generate_series(1, 3) n, pl(n, 1) f", "1|small 1! / 2|small 1! / 3|small 1!"),
        ("SELECT n, f.b FROM generate_series(1, 2) n LEFT JOIN LATERAL strict_two(n) f ON f.b > 1", "1|NULL / 2|2"),
    ] {
        assert_eq!(one(&db, sql), expected, "{sql}");
    }
    assert_eq!(names(&db, "SELECT * FROM one_out(1) AS x"), ["doubled"]);
    assert_eq!(names(&db, "SELECT * FROM two(1)"), ["sum", "column2"]);
    assert_eq!(names(&db, "SELECT one_out(1)"), ["one_out"]);
    fails(&db, &[
        ("SELECT two(1)", "0A000", "supported only in FROM"),
        ("SELECT * FROM two(1, 2)", "42883", "does not exist"),
        ("CREATE FUNCTION g(OUT a int) RETURNS text LANGUAGE sql AS 'SELECT 1'", "42P13", "function result type must be integer because of OUT parameters"),
        ("CREATE FUNCTION g(OUT a int, OUT b int) RETURNS int LANGUAGE sql AS 'SELECT 1'", "42P13", "function result type must be record"),
        ("CREATE FUNCTION g(OUT a int, OUT b int) LANGUAGE sql AS 'SELECT 1'", "42P13", "return type mismatch"),
        ("CREATE FUNCTION g(OUT a int, OUT b int) LANGUAGE sql AS 'SELECT 1, true'", "42P13", "return type mismatch"),
        ("CREATE FUNCTION g(a int, OUT a int) LANGUAGE sql AS 'SELECT 1'", "42P13", "used more than once"),
        ("CREATE FUNCTION g() RETURNS record LANGUAGE sql AS 'SELECT 1, 2'", "0A000", "must have OUT parameters"),
        ("CREATE FUNCTION g(OUT a int) LANGUAGE plpgsql AS 'BEGIN RETURN 1; END'", "42804", "RETURN cannot have a parameter in function with OUT"),
        ("CREATE OR REPLACE FUNCTION two(a int, OUT sum int, OUT int) LANGUAGE sql AS 'SELECT 1, 2'", "42P13", "cannot change return type"),
    ]);
    // parametry OUT nie są częścią nazwy funkcji
    run(&db, &["DROP FUNCTION two(int)", "DROP FUNCTION pl(INOUT int, int, OUT text)", "CREATE OR REPLACE FUNCTION one_out(a int, OUT doubled int) LANGUAGE sql AS 'SELECT a * 4'"]);
    assert_eq!(one(&db, "SELECT one_out(1)"), "4");
}

#[test]
fn sets_in_sql() {
    let db = db(&ITEMS);
    run(&db, &[
        "CREATE FUNCTION ids(top numeric) RETURNS SETOF int STABLE ROWS 10 LANGUAGE sql AS 'SELECT id FROM item WHERE price < top ORDER BY id'",
        "CREATE FUNCTION found(text) RETURNS TABLE (item_id int, label text) STABLE LANGUAGE sql AS $$ SELECT id, upper(name) FROM item WHERE name LIKE $1 ORDER BY id $$",
        "CREATE FUNCTION cheap() RETURNS SETOF item LANGUAGE sql STABLE AS 'SELECT * FROM item WHERE price < 50 ORDER BY id'",
        "CREATE FUNCTION first_item() RETURNS item LANGUAGE sql STABLE AS 'SELECT * FROM item ORDER BY id DESC'",
        "CREATE FUNCTION strict_set(a int) RETURNS SETOF int STRICT LANGUAGE sql AS 'SELECT a UNION ALL SELECT a'",
        "CREATE FUNCTION raise_all(by numeric) RETURNS TABLE (id int, price numeric) LANGUAGE sql AS 'UPDATE item SET price = item.price + by RETURNING item.id, item.price'",
    ]);
    for (sql, expected) in [
        ("SELECT * FROM ids(50)", "1 / 2"),
        ("SELECT ids(50)", "1 / 2"),
        ("SELECT ids(50) + 1, 'a'", "2|a / 3|a"),
        ("SELECT count(*) FROM ids(0)", "0"),
        ("SELECT x, n FROM ids(100) WITH ORDINALITY AS t(x, n) WHERE n > 1", "2|2 / 3|3"),
        ("SELECT * FROM found('%n%')", "1|PEN"),
        ("SELECT label FROM found('%') f WHERE item_id IN (SELECT ids(50))", "PEN / BOOK"),
        ("SELECT i.name, f FROM item i JOIN ids(50) f ON f = i.id ORDER BY 1", "book|2 / pen|1"),
        ("SELECT i.id, s FROM item i, strict_set(i.id) s WHERE i.id < 3", "1|1 / 1|1 / 2|2 / 2|2"),
        ("SELECT name FROM cheap()", "pen / book"),
        ("SELECT * FROM first_item()", "3|lamp|80"),
        ("SELECT * FROM strict_set(NULL)", ""),
        ("SELECT sum(price) FROM raise_all(1)", "115"),
        ("SELECT price FROM item ORDER BY id", "3 / 31 / 81"),
        ("SELECT n, ids(n) FROM generate_series(1, 35, 17) n", "18|1 / 35|1 / 35|2"),
    ] {
        assert_eq!(one(&db, sql), expected, "{sql}");
    }
    assert_eq!(names(&db, "SELECT * FROM ids(1) AS x"), ["x"]);
    assert_eq!(names(&db, "SELECT * FROM cheap() AS x"), ["id", "name", "price"]);
    fails(&db, &[
        ("SELECT 1 WHERE ids(1) = 1", "0A000", "set-returning functions are not allowed here"),
        ("SELECT CASE WHEN true THEN ids(1) END", "0A000", "not allowed in CASE"),
        ("SELECT found('%')", "0A000", "supported only in FROM"),
        ("SELECT sum(ids(1))", "0A000", "cannot contain set-returning"),
        ("CREATE FUNCTION g() RETURNS int ROWS 5 LANGUAGE sql AS 'SELECT 1'", "22023", "ROWS is not applicable"),
        ("CREATE FUNCTION g() RETURNS SETOF missing LANGUAGE sql AS 'SELECT 1'", "42704", "type \"missing\" does not exist"),
        ("CREATE FUNCTION g(OUT a int) RETURNS TABLE (b int) LANGUAGE sql AS 'SELECT 1'", "42P13", "TABLE functions"),
        ("CREATE FUNCTION g() RETURNS SETOF item LANGUAGE sql AS 'SELECT 1'", "42P13", "declared to return item"),
    ]);
    let e = fail(&db, "CREATE FUNCTION g() RETURNS TABLE (a int, b int) LANGUAGE sql AS 'SELECT 1, true'");
    assert_eq!(e.detail.as_deref(), Some("Final statement returns boolean instead of integer at column 2."));
}

#[test]
fn sets_in_plpgsql() {
    let db = db(&ITEMS);
    run(&db, &[
        "CREATE FUNCTION up_to(n int) RETURNS SETOF int LANGUAGE plpgsql AS $$ BEGIN FOR i IN 1..n LOOP RETURN NEXT i * i; END LOOP; RETURN; RETURN NEXT 0; END $$",
        "CREATE FUNCTION labels() RETURNS TABLE (no int, label text) LANGUAGE plpgsql AS $$
         BEGIN no := 0; RETURN NEXT; RETURN QUERY SELECT id, name FROM item WHERE id < 3 ORDER BY id;
         IF NOT FOUND THEN RETURN; END IF; no := 9; label := 'end'; RETURN NEXT; END $$",
        "CREATE FUNCTION dyn(tab text, top int) RETURNS SETOF item LANGUAGE plpgsql AS $$ DECLARE n int;
         BEGIN RETURN QUERY EXECUTE 'SELECT * FROM ' || tab || ' WHERE id <= $1 ORDER BY id' USING top; GET DIAGNOSTICS n = ROW_COUNT;
         RETURN QUERY SELECT n, 'rows'::text, NULL::numeric; END $$",
        "CREATE FUNCTION recs() RETURNS SETOF item LANGUAGE plpgsql AS $$ DECLARE r item%ROWTYPE; q record;
         BEGIN FOR r IN SELECT * FROM item ORDER BY id LOOP r.price := r.price * 2; RETURN NEXT r; END LOOP;
         FOR q IN SELECT 5, 'five'::text, 5.5 LOOP RETURN NEXT q; END LOOP; END $$",
        "CREATE FUNCTION get(i int) RETURNS item LANGUAGE plpgsql AS $$ DECLARE r item; BEGIN SELECT * INTO r FROM item WHERE id = i; RETURN r; END $$",
        "CREATE FUNCTION nothing() RETURNS item LANGUAGE plpgsql AS $$ BEGIN RETURN NULL; END $$",
        "CREATE FUNCTION kept() RETURNS SETOF int LANGUAGE plpgsql AS $$ BEGIN BEGIN RETURN NEXT 1; PERFORM 1 / 0; EXCEPTION WHEN division_by_zero THEN RETURN NEXT 2; END; END $$",
        "CREATE FUNCTION moved() RETURNS SETOF int LANGUAGE plpgsql AS $$ BEGIN RETURN QUERY UPDATE item SET id = id + 10 RETURNING id; END $$",
        "CREATE FUNCTION tree(n int) RETURNS SETOF int LANGUAGE plpgsql AS $$ BEGIN RETURN NEXT n; IF n > 1 THEN RETURN QUERY SELECT * FROM tree(n - 1); END IF; END $$",
    ]);
    for (sql, expected) in [
        ("SELECT * FROM up_to(4)", "1 / 4 / 9 / 16"),
        ("SELECT up_to(2), up_to(3)", "1|1 / 4|4 / NULL|9"),
        ("SELECT up_to(2) FROM item GROUP BY up_to(2) ORDER BY up_to(2) DESC", "4 / 1"),
        ("SELECT up_to(2) + 1 AS x, count(*) FROM item GROUP BY up_to(2) ORDER BY 1", "2|3 / 5|3"),
        ("SELECT * FROM up_to(0)", ""),
        ("SELECT * FROM labels()", "0|NULL / 1|pen / 2|book / 9|end"),
        ("SELECT * FROM dyn('item', 2)", "1|pen|2 / 2|book|30 / 2|rows|NULL"),
        ("SELECT id, price FROM recs()", "1|4 / 2|60 / 3|160 / 5|5.5"),
        ("SELECT name FROM get(2)", "book"),
        ("SELECT * FROM get(7)", "NULL|NULL|NULL"),
        ("SELECT * FROM nothing()", "NULL|NULL|NULL"),
        ("SELECT * FROM kept()", "1 / 2"),
        ("SELECT * FROM tree(4)", "4 / 3 / 2 / 1"),
        ("SELECT * FROM moved()", "11 / 12 / 13"),
        ("SELECT count(*) FROM item WHERE id > 10", "3"),
    ] {
        assert_eq!(one(&db, sql), expected, "{sql}");
    }
    let set = |body: &str| format!("CREATE FUNCTION g() RETURNS SETOF int LANGUAGE plpgsql AS $$ {body} $$");
    let (with_value, bare) = (set("BEGIN RETURN 1; END"), set("BEGIN RETURN NEXT; END"));
    fails(&db, &[
        (&with_value, "42804", "RETURN cannot have a parameter in function returning set"),
        (&bare, "42601", "missing expression"),
        ("CREATE FUNCTION g() RETURNS int LANGUAGE plpgsql AS 'BEGIN RETURN QUERY SELECT 1; END'", "42804", "cannot use RETURN QUERY in a non-SETOF function"),
        ("CREATE FUNCTION g() RETURNS TABLE (a int) LANGUAGE plpgsql AS 'BEGIN RETURN NEXT 1; END'", "42804", "RETURN NEXT cannot have a parameter"),
        ("CREATE FUNCTION g() RETURNS SETOF item LANGUAGE plpgsql AS 'DECLARE i int; BEGIN RETURN NEXT i; END'", "42804", "non-composite value"),
        ("CREATE FUNCTION g() RETURNS SETOF item LANGUAGE plpgsql AS 'BEGIN RETURN NEXT (1, 2); END'", "0A000", "row built by an expression"),
    ]);
    let wrong = [
        ("RETURN QUERY SELECT 1", "structure of query does not match function result type", "Number of returned columns (1) does not match expected column count (2)."),
        ("RETURN QUERY SELECT 1, 'a'::varchar", "structure of query does not match function result type", "Returned type character varying does not match expected type text in column 2."),
        ("RETURN QUERY EXECUTE 'SELECT 1::bigint, ''a''::text'", "structure of query does not match function result type", "Returned type bigint does not match expected type integer in column 1."),
    ];
    for (body, message, detail) in wrong {
        run(&db, &[&format!("CREATE OR REPLACE FUNCTION w() RETURNS TABLE (a int, b text) LANGUAGE plpgsql AS $$ BEGIN {body}; END $$")]);
        let e = fail(&db, "SELECT * FROM w()");
        assert_eq!((e.code, e.message.as_ref(), e.detail.as_deref()), ("42804", message, Some(detail)), "{body}");
    }
    run(&db, &["CREATE FUNCTION bad_rec() RETURNS SETOF item LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN SELECT 1 INTO r; RETURN NEXT r; END $$"]);
    assert_eq!(fail(&db, "SELECT * FROM bad_rec()").message, "wrong record type supplied in RETURN NEXT");
}

#[test]
fn procedures_with_out() {
    let db = db(&[
        "CREATE TABLE log (n int)",
        "CREATE PROCEDURE calc(a int, INOUT b int, OUT c text) LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log VALUES (a); b := a + b; c := 'c' || b; END $$",
        "CREATE PROCEDURE sql_out(a int, OUT b int) LANGUAGE sql AS 'INSERT INTO log VALUES (a) RETURNING n * 2'",
        "CREATE PROCEDURE plain(a int DEFAULT 5) LANGUAGE sql AS 'INSERT INTO log VALUES (a)'",
        "CREATE PROCEDURE chain(OUT r text) LANGUAGE plpgsql AS $$ DECLARE n int := 10; rec record;
         BEGIN CALL calc(1, n, r); CALL calc(c => r, a => 2, b => n); SELECT 0 AS f INTO rec; CALL sql_out(7, rec.f); r := r || ':' || n || ':' || rec.f; END $$",
        "CREATE PROCEDURE commits(INOUT n int) LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log VALUES (n); COMMIT; n := n + 1; END $$",
    ]);
    assert_eq!(one(&db, "CALL calc(1, 2, NULL)"), "3|c3");
    assert_eq!(names(&db, "CALL calc(1, 2, NULL)"), ["b", "c"]);
    assert_eq!(one(&db, "CALL calc(c => NULL, b => 5, a => 1)"), "6|c6");
    assert_eq!(one(&db, "CALL sql_out(4, NULL)"), "8");
    assert_eq!(one(&db, "CALL chain(NULL)"), "c13:13:14");
    assert_eq!(one(&db, "CALL commits(40)"), "41");
    run(&db, &["DELETE FROM log", "CALL plain()", "CALL plain(6)", "CALL plain(a => 7)", "CALL calc(1, 2, NULL)"]);
    assert_eq!(one(&db, "SELECT n FROM log ORDER BY n"), "1 / 5 / 6 / 7");
    let mut tx = db.begin().unwrap();
    assert_eq!(tx.query("CALL calc($1, $2, $3)", &[Value::Integer(3), Value::Integer(4), Value::Null]).unwrap().count(), 1);
    tx.rollback();
    assert!(db.query("CALL plain()", &[]).is_err());
    fails(&db, &[
        ("CALL calc(1, 2)", "42883", "does not exist"),
        ("CREATE PROCEDURE g(a int DEFAULT 1, OUT b int) LANGUAGE sql AS 'SELECT 1'", "42P13", "procedure OUT parameters cannot appear after one with a default value"),
        ("DO $$ BEGIN CALL calc(1, 2, NULL); END $$", "42601", "procedure parameter \"b\" is an output parameter but corresponding argument is not writable"),
        ("DO $$ DECLARE k CONSTANT int := 1; t text; BEGIN CALL calc(1, k, t); END $$", "42601", "not writable"),
    ]);
}

#[test]
fn row_type_dependencies() {
    let db = db(&ITEMS);
    run(&db, &[
        "CREATE FUNCTION f() RETURNS SETOF item LANGUAGE plpgsql AS 'BEGIN RETURN QUERY SELECT * FROM item ORDER BY id; END'",
        "CREATE VIEW over AS SELECT name FROM f()",
        "CREATE VIEW cheap AS SELECT id FROM item WHERE price < 50",
        "CREATE FUNCTION g() RETURNS SETOF cheap LANGUAGE sql AS 'SELECT * FROM cheap'",
    ]);
    let e = fail(&db, "DROP TABLE item");
    assert_eq!((e.code, e.detail.as_deref()), ("2BP01", Some("function f() depends on type item")));
    assert_eq!(fail(&db, "DROP VIEW cheap").code, "2BP01");
    run(&db, &["ALTER TABLE item ADD COLUMN extra int DEFAULT 4"]);
    assert_eq!(one(&db, "SELECT extra, id FROM f() WHERE id = 1"), "4|1");
    run(&db, &["ALTER VIEW cheap RENAME TO low"]);
    assert_eq!(one(&db, "SELECT routine_name, data_type, type_udt_name FROM information_schema.routines ORDER BY 1"), "f|USER-DEFINED|item / g|USER-DEFINED|low");
    run(&db, &["DROP TABLE item CASCADE"]);
    assert_eq!(one(&db, "SELECT count(*) FROM information_schema.routines"), "0");
    assert_eq!(one(&db, "SELECT count(*) FROM information_schema.views"), "0");
    db.check_integrity().unwrap();
}

#[test]
fn metadata() {
    let db = db(&["CREATE FUNCTION f(a int, INOUT b text DEFAULT 'x', OUT c int, VARIADIC d int[] DEFAULT '{}') LANGUAGE sql AS $$ SELECT 'a', 1 $$"]);
    assert_eq!(
        one(&db, "SELECT ordinal_position, parameter_mode, parameter_name, data_type, parameter_default FROM information_schema.parameters ORDER BY 1"),
        "1|IN|a|integer|NULL / 2|INOUT|b|text|'x' / 3|OUT|c|integer|NULL / 4|IN|d|ARRAY|'{}'"
    );
    assert_eq!(one(&db, "SELECT data_type FROM information_schema.routines"), "record");
}

#[test]
fn rows_survive_restart_and_threads() {
    let dir = std::env::temp_dir().join(format!("jadeite-function-rows-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&dir);
    {
        let db = Db::open(&dir).unwrap();
        run(&db, &ITEMS);
        run(&db, &["CREATE FUNCTION f(a int DEFAULT 2, VARIADIC b int[] DEFAULT '{1}') RETURNS TABLE (x int, y int) LANGUAGE plpgsql AS 'BEGIN x := a; FOREACH y IN ARRAY b LOOP RETURN NEXT; END LOOP; END'"]);
        db.close().unwrap();
    }
    let db = Db::open(&dir).unwrap();
    assert_eq!(one(&db, "SELECT * FROM f(3, 4, 5)"), "3|4 / 3|5");
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| (0..200).for_each(|_| assert_eq!(one(&db, "SELECT * FROM f()"), "2|1")));
        }
    });
    db.close().unwrap();
    let _ = std::fs::remove_file(&dir);
    let _ = std::fs::remove_file(format!("{}-wal", dir.display()));
}
