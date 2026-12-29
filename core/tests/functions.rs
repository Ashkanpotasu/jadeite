//! Funkcje użytkownika w języku SQL (0.9.0, 21c).

use jadeite::{DataType, Db, Error, SqlError, Value};

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    for s in setup {
        db.execute(s, &[]).unwrap_or_else(|e| panic!("{s}: {e}"));
    }
    db
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    rows_with(db, sql, &[])
}

fn rows_with(db: &Db, sql: &str, params: &[Value]) -> Vec<String> {
    let text = |v: &Value| if matches!(v, Value::Null) { "NULL".to_string() } else { v.to_string() };
    let all = db.query(sql, params).unwrap_or_else(|e| panic!("{sql}: {e}"));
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

fn code(db: &Db, sql: &str) -> String {
    fail(db, sql).code.to_string()
}

const TAX: &str = "CREATE FUNCTION tax(price numeric, rate integer) RETURNS numeric LANGUAGE sql IMMUTABLE AS $$ SELECT round(price * rate / 100, 2) $$";

#[test]
fn dollar_quotes() {
    let db = db(&[]);
    assert_eq!(one(&db, "SELECT $$it's; -- $1 \\n$$"), "it's; -- $1 \\n");
    assert_eq!(one(&db, "SELECT $a$ $$ $b$ $a$"), " $$ $b$ ");
    assert_eq!(one(&db, "SELECT $zażółć$x$zażółć$"), "x");
    assert_eq!(one(&db, "SELECT $$$$"), "");
    assert_eq!(code(&db, "SELECT $$abc"), "42601");
    assert_eq!(code(&db, "SELECT $a$abc$A$"), "42601");
}

#[test]
fn called_everywhere() {
    let db = db(&[
        TAX,
        "CREATE TABLE item (id INT PRIMARY KEY, price NUMERIC(10,2), kind TEXT)",
        "INSERT INTO item VALUES (1, 10, 'a'), (2, 20, 'b'), (3, NULL, 'a')",
        "CREATE FUNCTION price_of(i integer) RETURNS numeric LANGUAGE sql STABLE AS 'SELECT price FROM item WHERE id = i'",
        "CREATE FUNCTION kinds() RETURNS bigint LANGUAGE sql AS $$ SELECT count(DISTINCT kind) FROM item $$",
    ]);
    assert_eq!(one(&db, "SELECT tax(200, 23)"), "46.00");
    assert_eq!(one(&db, "SELECT public.tax(200, 23)"), "46.00");
    assert_eq!(rows(&db, "SELECT id, tax(price, 10) FROM item ORDER BY id"), ["1|1.00", "2|2.00", "3|NULL"]);
    assert_eq!(rows(&db, "SELECT id FROM item WHERE tax(price, 10) > 1.5"), ["2"]);
    assert_eq!(rows(&db, "SELECT id FROM item ORDER BY tax(price, 10) DESC NULLS LAST LIMIT 1"), ["2"]);
    assert_eq!(rows(&db, "SELECT kind, sum(tax(price, 10)) FROM item GROUP BY kind ORDER BY kind"), ["a|1.00", "b|2.00"]);
    assert_eq!(rows(&db, "SELECT tax(price, 10), count(*) FROM item GROUP BY tax(price, 10) HAVING tax(price, 10) > 1"), ["2.00|1"]);
    assert_eq!(rows(&db, "SELECT a.id, b.id FROM item a JOIN item b ON price_of(a.id) = b.price ORDER BY 1"), ["1|1", "2|2"]);
    assert_eq!(rows(&db, "SELECT id FROM item WHERE id = kinds()"), ["2"]);
    assert_eq!(rows(&db, "SELECT * FROM kinds()"), ["2"]);
    assert_eq!(rows(&db, "SELECT i.id, t FROM item i, tax(i.price, 50) t ORDER BY 1"), ["1|5.00", "2|10.00", "3|NULL"]);
    assert_eq!(rows(&db, "SELECT (SELECT max(tax(price, 10)) FROM item), CASE WHEN kinds() = 2 THEN 'ok' END"), ["2.00|ok"]);
    assert_eq!(rows(&db, "SELECT id, sum(tax(price, 10)) OVER (ORDER BY id) FROM item ORDER BY id"), ["1|1.00", "2|3.00", "3|3.00"]);
    assert_eq!(one(&db, "SELECT price_of(99)"), "NULL");
    assert_eq!(db.query("SELECT kinds()", &[]).unwrap().columns()[0].name, "kinds");
    // zmiany danych
    db.execute("INSERT INTO item VALUES (kinds()::int + 2, tax(100, 5), 'c')", &[]).unwrap();
    db.execute("INSERT INTO item SELECT id + 10, tax(price, 10), kind FROM item WHERE id = 1", &[]).unwrap();
    db.execute("UPDATE item SET price = tax(price, 200) WHERE price_of(id) = 20", &[]).unwrap();
    db.execute("DELETE FROM item WHERE tax(price, 100) = 10", &[]).unwrap();
    db.execute("INSERT INTO item VALUES (2, 7, 'z') ON CONFLICT (id) DO UPDATE SET price = tax(item.price, 50) + price_of(2)", &[]).unwrap();
    db.execute("MERGE INTO item USING (VALUES (3)) s(i) ON id = i WHEN MATCHED THEN UPDATE SET price = kinds()", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id, price FROM item ORDER BY id"), ["2|60.00", "3|3.00", "4|5.00", "11|1.00"]);
    let explain = rows(&db, "EXPLAIN SELECT * FROM item WHERE price = price_of(2)").join("\n");
    assert!(explain.contains("item"), "{explain}");
    db.check_integrity().unwrap();
}

#[test]
fn arguments() {
    let db = db(&[
        "CREATE TABLE t (id INT, x INT)",
        "INSERT INTO t VALUES (1, 5)",
        "CREATE FUNCTION by_number(integer, integer) RETURNS integer LANGUAGE sql AS 'SELECT $1 - $2'",
        "CREATE FUNCTION column_wins(x integer) RETURNS integer LANGUAGE sql AS 'SELECT x + column_wins.x + $1 FROM t'",
        "CREATE FUNCTION deep(id integer) RETURNS bigint LANGUAGE sql AS 'WITH a AS (SELECT $1 AS v) SELECT (SELECT count(*) FROM t WHERE t.id = deep.id) + v FROM a'",
        "CREATE FUNCTION twice(x int) RETURNS int STRICT LANGUAGE sql AS 'SELECT coalesce(x, 7) * 2'",
        "CREATE FUNCTION loose(x int) RETURNS int CALLED ON NULL INPUT LANGUAGE sql AS 'SELECT coalesce(x, 7) * 2'",
        "CREATE FUNCTION first_of(a int[]) RETURNS int LANGUAGE sql AS 'SELECT a[1]'",
        "CREATE FUNCTION doc(j jsonb, k text) RETURNS text LANGUAGE sql AS 'SELECT j ->> k'",
    ]);
    assert_eq!(one(&db, "SELECT by_number(10, 3)"), "7");
    assert_eq!(one(&db, "SELECT column_wins(100)"), "205");
    assert_eq!(one(&db, "SELECT deep(1)"), "2");
    assert_eq!(one(&db, "SELECT twice(NULL)"), "NULL");
    assert_eq!(one(&db, "SELECT loose(NULL)"), "14");
    assert_eq!(one(&db, "SELECT first_of(ARRAY[4, 5])"), "4");
    assert_eq!(one(&db, "SELECT doc('{\"a\": 1}', 'a')"), "1");
    // parametry zapytania i parametry funkcji to dwie różne listy
    assert_eq!(rows_with(&db, "SELECT by_number($2, $1) FROM t WHERE x = $3", &[Value::Integer(1), Value::Integer(9), Value::Integer(5)]), ["8"]);
    let mut tx = db.begin().unwrap();
    let got: Vec<_> = tx.query("SELECT by_number($1, 1)", &[Value::Integer(4)]).unwrap().map(|r| r.unwrap()[0].clone()).collect();
    assert_eq!(got, [Value::Integer(3)]);
    tx.rollback();
    assert_eq!(code(&db, "SELECT twice('x')"), "22P02");
    assert_eq!(code(&db, "SELECT twice(1.5)"), "42883");
    assert_eq!(code(&db, "SELECT twice()"), "42883");
    assert_eq!(code(&db, "SELECT twice(DISTINCT 1)"), "42809");
}

#[test]
fn variants() {
    let db = db(&[
        "CREATE FUNCTION f(a integer) RETURNS text LANGUAGE sql AS $$ SELECT 'int' $$",
        "CREATE FUNCTION f(a double precision) RETURNS text LANGUAGE sql AS $$ SELECT 'double' $$",
        "CREATE FUNCTION f(a text) RETURNS text LANGUAGE sql AS $$ SELECT 'text' $$",
        "CREATE FUNCTION f(a text, b text) RETURNS text LANGUAGE sql AS $$ SELECT 'two' $$",
        "CREATE FUNCTION g(a integer, b bigint) RETURNS text LANGUAGE sql AS $$ SELECT 'ib' $$",
        "CREATE FUNCTION g(a bigint, b integer) RETURNS text LANGUAGE sql AS $$ SELECT 'bi' $$",
    ]);
    let cases = [("1", "int"), ("1::smallint", "double"), ("1.5", "double"), ("1::bigint", "double"), ("'a'", "text"), ("'a'::varchar(3)", "text"), ("NULL", "text"), ("'a', 'b'", "two")];
    for (args, expected) in cases {
        assert_eq!(one(&db, &format!("SELECT f({args})")), expected, "{args}");
    }
    let e = fail(&db, "SELECT g(1, 1)");
    assert_eq!((e.code, e.message.as_str()), ("42725", "function g(integer, integer) is not unique"));
    assert_eq!(code(&db, "SELECT f(true)"), "42883");
    let e = fail(&db, "DROP FUNCTION f");
    assert_eq!((e.code, e.message.as_str()), ("42725", "function name \"f\" is not unique"));
    db.execute("DROP FUNCTION f(integer), f(text, text)", &[]).unwrap();
    assert_eq!(one(&db, "SELECT f(1)"), "double");
    assert_eq!(code(&db, "SELECT f('a', 'b')"), "42883");
}

#[test]
fn definition_errors() {
    let db = db(&["CREATE TABLE t (a INT, b TEXT)", TAX]);
    let create = |head: &str, body: &str| format!("CREATE FUNCTION {head} LANGUAGE sql AS $${body}$$");
    let cases = [
        (TAX.to_string(), "42723"),
        (create("f() RETURNS integer", "SELECT 'x'::text"), "42P13"),
        (create("f() RETURNS integer", "SELECT 1, 2"), "42P13"),
        (create("f() RETURNS integer", ""), "42P13"),
        (create("f() RETURNS integer", "SELEC 1"), "42601"),
        (create("f() RETURNS integer", "SELECT missing FROM t"), "42703"),
        (create("f() RETURNS integer", "SELECT 1 FROM missing"), "42P01"),
        (create("f(a integer) RETURNS integer", "SELECT $2"), "42P02"),
        (create("f(a integer, a integer) RETURNS integer", "SELECT 1"), "42P13"),
        (create("f()", "SELECT 1"), "42P13"),
        (create("lower(a text) RETURNS text", "SELECT a"), "0A000"),
        (create("f() RETURNS integer", "SELECT 1; UPDATE t SET a = 2"), "42P13"),
        (create("f() RETURNS missing", "SELECT 1"), "42704"),
        ("CREATE FUNCTION f() RETURNS integer AS 'SELECT 1'".into(), "42P13"),
        ("CREATE FUNCTION f() RETURNS integer LANGUAGE sql".into(), "42P13"),
        ("CREATE FUNCTION f() RETURNS integer LANGUAGE plpgsql AS ''".into(), "42601"),
        ("CREATE FUNCTION f() RETURNS integer LANGUAGE perl AS ''".into(), "42704"),
        ("CREATE FUNCTION f() RETURNS integer LANGUAGE sql LANGUAGE sql AS 'SELECT 1'".into(), "42601"),
        ("DROP FUNCTION missing".into(), "42883"),
        ("DROP FUNCTION tax(integer)".into(), "42883"),
    ];
    for (sql, expected) in &cases {
        assert_eq!(code(&db, sql), *expected, "{sql}");
    }
    let e = fail(&db, &create("f() RETURNS integer", "SELECT 'x'::text"));
    assert_eq!(e.message, "return type mismatch in function declared to return integer");
    assert_eq!(e.detail.as_deref(), Some("Actual return type is text."));
    // nieudane CREATE nic nie zostawia
    assert_eq!(code(&db, "SELECT f()"), "42883");
    // funkcja STABLE z DML: jak w PostgreSQL błąd dopiero przy wywołaniu
    db.execute(&create("f() RETURNS integer STABLE", "DELETE FROM t RETURNING a"), &[]).unwrap();
    assert_eq!(code(&db, "SELECT f()"), "0A000");
    db.execute("DROP FUNCTION f()", &[]).unwrap();
    db.execute("DROP FUNCTION IF EXISTS missing, tax(integer), tax", &[]).unwrap();
    assert_eq!(code(&db, "SELECT tax(1, 1)"), "42883");
}

#[test]
fn replace() {
    let db = db(&[TAX]);
    assert_eq!(one(&db, "SELECT tax(100, 1)"), "1.00");
    db.execute("CREATE OR REPLACE FUNCTION tax(price numeric, rate integer) RETURNS numeric LANGUAGE sql AS 'SELECT price + rate'", &[]).unwrap();
    assert_eq!(one(&db, "SELECT tax(100, 1)"), "101");
    let e = fail(&db, "CREATE OR REPLACE FUNCTION tax(price numeric, rate integer) RETURNS text LANGUAGE sql AS 'SELECT 1'");
    assert_eq!((e.code, e.hint.as_deref()), ("42P13", Some("Use DROP FUNCTION tax(numeric, integer) first.")));
    assert_eq!(code(&db, "CREATE OR REPLACE FUNCTION tax(p numeric, rate integer) RETURNS numeric LANGUAGE sql AS 'SELECT 1'"), "42P13");
}

#[test]
fn recursion_and_limits() {
    let run = || {
        let db = db(&[
            "CREATE FUNCTION fact(n numeric) RETURNS numeric LANGUAGE sql AS 'SELECT CASE WHEN n <= 1 THEN 1 ELSE n * fact(n - 1) END'",
            "CREATE FUNCTION sum_down(n integer) RETURNS integer LANGUAGE sql AS 'SELECT CASE WHEN n <= 0 THEN 0 ELSE n + sum_down(n - 1) END'",
            "CREATE FUNCTION endless(n integer) RETURNS integer LANGUAGE sql AS 'SELECT endless(n + 1)'",
            "CREATE FUNCTION boom(n integer) RETURNS integer LANGUAGE sql AS 'SELECT 1 / n'",
        ]);
        assert_eq!(one(&db, "SELECT fact(20)"), "2432902008176640000");
        let deepest = (1..2000).take_while(|n| db.query(&format!("SELECT sum_down({n})"), &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).is_ok()).count();
        assert!((15..1999).contains(&deepest), "{deepest}");
        let e = fail(&db, "SELECT endless(1)");
        assert_eq!((e.code, e.message.as_str()), ("54001", "stack depth limit exceeded"));
        let e = fail(&db, "SELECT            boom(0)");
        assert_eq!((e.code, e.position), ("22012", None));
        // po błędzie baza działa dalej
        assert_eq!(one(&db, "SELECT fact(5)"), "120");
    };
    if cfg!(debug_assertions) {
        std::thread::Builder::new().stack_size(4 << 20).spawn(run).unwrap().join().unwrap();
    } else {
        run();
    }
}

#[test]
fn transactions_and_schema_changes() {
    let db = db(&[
        "CREATE TABLE t (a INT)",
        "INSERT INTO t VALUES (1)",
        "CREATE FUNCTION total() RETURNS bigint LANGUAGE sql AS 'SELECT sum(a) FROM t'",
        "CREATE FUNCTION at() RETURNS timestamptz LANGUAGE sql AS 'SELECT now()'",
    ]);
    let old = db.read();
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (10)", &[]).unwrap();
    let mut get = |sql: &str| tx.query(sql, &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    assert_eq!(get("SELECT total()"), "11"); // własne zmiany
    let first = get("SELECT at()");
    std::thread::sleep(std::time::Duration::from_millis(2));
    for _ in 0..2 {
        assert_eq!(get("SELECT at()"), first);
        assert_eq!(get("SELECT now()"), first);
    }
    tx.execute("CREATE FUNCTION private() RETURNS bigint LANGUAGE sql AS 'SELECT total() + 1'", &[]).unwrap();
    assert_eq!(tx.query("SELECT private()", &[]).unwrap().next().unwrap().unwrap()[0], Value::BigInt(12));
    tx.rollback();
    assert_eq!(code(&db, "SELECT private()"), "42883");
    db.execute("INSERT INTO t VALUES (100)", &[]).unwrap();
    assert_eq!(one(&db, "SELECT total()"), "101");
    assert_eq!(old.query("SELECT total()", &[]).unwrap().next().unwrap().unwrap()[0], Value::BigInt(1)); // snapshot
    // `now()` w zapytaniu i w funkcji to ta sama chwila, także z planem z pamięci
    (0..3).for_each(|_| assert_eq!(one(&db, "SELECT at() = now()"), "true"));
    // treść nie blokuje zmian tabeli, ale jest sprawdzana przy wywołaniu
    db.execute("ALTER TABLE t ALTER COLUMN a TYPE text", &[]).unwrap();
    assert_eq!(code(&db, "SELECT total()"), "42883");
    db.execute("DROP TABLE t", &[]).unwrap();
    assert_eq!(code(&db, "SELECT total()"), "42P01");
    db.check_integrity().unwrap();
}

#[test]
fn views() {
    let db = db(&[
        TAX,
        "CREATE TABLE item (id INT PRIMARY KEY, price NUMERIC)",
        "INSERT INTO item VALUES (1, 100)",
        "CREATE VIEW taxed AS SELECT id, tax(price, 23) AS tax FROM item",
        "CREATE VIEW outer_view AS SELECT tax FROM taxed",
        "CREATE MATERIALIZED VIEW stored AS SELECT tax(price, 10) AS tax FROM item",
        "CREATE FUNCTION from_view() RETURNS numeric LANGUAGE sql AS 'SELECT tax FROM outer_view'",
    ]);
    assert_eq!(one(&db, "SELECT tax FROM outer_view"), "23.00");
    assert_eq!(one(&db, "SELECT from_view()"), "23.00");
    db.execute("UPDATE item SET price = 200", &[]).unwrap();
    db.execute("REFRESH MATERIALIZED VIEW stored", &[]).unwrap();
    assert_eq!(one(&db, "SELECT tax FROM stored"), "20.00");
    db.execute("ALTER TABLE item RENAME COLUMN price TO cost", &[]).unwrap();
    assert_eq!(one(&db, "SELECT tax FROM taxed"), "46.00");
    let e = fail(&db, "DROP FUNCTION tax");
    assert_eq!((e.code, e.message.as_str()), ("2BP01", "cannot drop function tax(numeric, integer) because other objects depend on it"));
    let detail = e.detail.unwrap();
    assert!(detail.contains("view taxed depends on function tax(numeric, integer)") && detail.contains("materialized view stored"), "{detail}");
    db.execute("DROP FUNCTION tax CASCADE", &[]).unwrap();
    for v in ["taxed", "outer_view", "stored"] {
        assert_eq!(code(&db, &format!("SELECT * FROM {v}")), "42P01");
    }
    db.check_integrity().unwrap();
}

/// Widok zapamiętuje funkcję tekstem, więc lepiej pasujący wariant dodany później zmieniłby jego znaczenie.
#[test]
fn new_variant_cannot_change_a_view() {
    let db = db(&[
        "CREATE TABLE t (a INT)",
        "CREATE FUNCTION f(a bigint) RETURNS text LANGUAGE sql AS $$ SELECT 'big' $$",
        "CREATE VIEW v AS SELECT f(a) AS x FROM t",
    ]);
    assert_eq!(code(&db, "CREATE FUNCTION f(a integer) RETURNS text LANGUAGE sql AS $$ SELECT 'int' $$"), "0A000");
    db.execute("CREATE FUNCTION f(a text) RETURNS text LANGUAGE sql AS $$ SELECT 'text' $$", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    assert_eq!(one(&db, "SELECT x FROM v"), "big");
}

#[test]
fn survives_reopening() {
    let path = std::env::temp_dir().join(format!("jadeite-functions-{}.jdt", std::process::id()));
    let files = [path.clone(), path.with_extension("jdt-wal")];
    files.iter().for_each(|f| drop(std::fs::remove_file(f)));
    {
        let db = Db::open(&path).unwrap();
        db.execute(TAX, &[]).unwrap();
        db.execute("CREATE FUNCTION \"Odd Name\"(\"A b\" varchar(3)) RETURNS varchar(2) STABLE STRICT LANGUAGE sql AS $$ SELECT \"A b\" || 'ż' $$", &[]).unwrap();
        db.close().unwrap();
    }
    let db = Db::open(&path).unwrap();
    assert_eq!(one(&db, "SELECT tax(100, 5), \"Odd Name\"('long text')"), "5.00|long textż");
    db.check_integrity().unwrap();
    drop(db);
    files.iter().for_each(|f| drop(std::fs::remove_file(f)));
}

#[test]
fn many_threads() {
    let db = std::sync::Arc::new(db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "INSERT INTO t SELECT g, g * 2 FROM generate_series(1, 100) g",
        "CREATE FUNCTION get(i integer) RETURNS integer STABLE LANGUAGE sql AS 'SELECT a FROM t WHERE id = i'",
    ]));
    std::thread::scope(|s| {
        for n in 1..=4 {
            let db = &db;
            s.spawn(move || {
                for i in 1..=200 {
                    let id = (i * n) % 100 + 1;
                    assert_eq!(rows_with(db, "SELECT get($1)", &[Value::Integer(id)]), [(id * 2).to_string()]);
                }
            });
        }
        s.spawn(|| (0..20).for_each(|i| assert!(db.execute(&format!("CREATE TABLE x{i} (a INT)"), &[]).is_ok())));
    });
    assert_eq!(db.query("SELECT get(1)", &[]).unwrap().columns()[0].data_type, DataType::Integer);
}

/// Gdzie funkcja jest wołana, tam musi dać to samo co wpisane wyrażenie.
#[test]
fn same_result_as_the_expression() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, s TEXT)",
        "INSERT INTO t SELECT g, CASE WHEN g % 7 = 0 THEN NULL ELSE g % 10 END, 'x' || (g % 5) FROM generate_series(1, 300) g",
        "CREATE INDEX ta ON t (a)",
        "CREATE FUNCTION f(x integer, y text) RETURNS text IMMUTABLE LANGUAGE sql AS $$ SELECT coalesce(x * 3, -1)::text || y $$",
        "CREATE FUNCTION k(x integer) RETURNS integer STABLE LANGUAGE sql AS $$ SELECT count(*)::integer % 10 FROM t WHERE id < x $$",
    ]);
    let (f, k) = ("(coalesce(#a * 3, -1)::text || #s)", "(SELECT count(*)::integer % 10 FROM t n WHERE n.id < #id)");
    let queries = [
        "SELECT id, F(t) FROM t ORDER BY F(t) DESC, id LIMIT 20",
        "SELECT F(t), count(*), max(K(t)) FROM t GROUP BY F(t) ORDER BY 1",
        "SELECT t.id, u.id FROM t JOIN t u ON u.id = K(t) WHERE t.id < 50 ORDER BY 1, 2",
        "SELECT t.id, u.id FROM t LEFT JOIN t u ON F(u) = F(t) AND u.id < t.id WHERE t.id < 40 ORDER BY 1, 2",
        "SELECT id FROM t WHERE a = K(t) OR F(t) LIKE '1%' ORDER BY id",
        "SELECT id FROM t WHERE id IN (SELECT K(u) FROM t u WHERE u.a > 3) ORDER BY id",
        "SELECT DISTINCT F(t) FROM t ORDER BY 1",
        "SELECT id, row_number() OVER (PARTITION BY K(t) ORDER BY F(t), id) FROM t ORDER BY id",
        "SELECT K(t) FROM t WHERE id < 30 UNION SELECT a FROM t ORDER BY 1",
        "SELECT x, count(*) FROM (SELECT K(t) AS x, F(t) AS y FROM t) q WHERE y <> '3x1' GROUP BY x ORDER BY x",
    ];
    for q in queries {
        let (mut called, mut inline) = (q.to_string(), q.to_string());
        for t in ["t", "u"] {
            called = called.replace(&format!("F({t})"), &format!("f({t}.a, {t}.s)")).replace(&format!("K({t})"), &format!("k({t}.id)"));
            let fill = |e: &str| e.replace('#', &format!("{t}."));
            inline = inline.replace(&format!("F({t})"), &fill(f)).replace(&format!("K({t})"), &fill(k));
        }
        assert_eq!(rows(&db, &called), rows(&db, &inline), "{q}");
    }
}

#[test]
fn returning_calls_functions() {
    let db = db(&[
        "CREATE TABLE t (a INT)",
        "CREATE FUNCTION f(x integer) RETURNS integer IMMUTABLE LANGUAGE sql AS 'SELECT x + 1'",
        "CREATE FUNCTION g(x integer) RETURNS bigint STABLE LANGUAGE sql AS 'SELECT count(*) FROM t'",
    ]);
    assert_eq!(rows(&db, "INSERT INTO t VALUES (1), (2) RETURNING a, f(a) * 10"), ["1|20", "2|30"]);
    assert_eq!(rows(&db, "UPDATE t SET a = a + 5 RETURNING f(a)"), ["7", "8"]);
    assert_eq!(rows(&db, "WITH d AS (DELETE FROM t RETURNING f(a) AS x) SELECT sum(x) FROM d"), ["15"]);
    assert_eq!(db.query("INSERT INTO t VALUES (1) RETURNING g(a)", &[]).map(drop).unwrap_err().sqlstate(), "0A000");
    assert_eq!(one(&db, "SELECT count(*) FROM t"), "0");
}

#[test]
fn metadata() {
    let db = db(&[TAX, "CREATE FUNCTION tax(a int[], real) RETURNS varchar(5)[] STRICT LANGUAGE sql AS $$ SELECT '{}'::text[] $$"]);
    assert_eq!(
        rows(&db, "SELECT routine_name, p.oid::regprocedure, specific_name = nameconcatoid(proname, p.oid), routine_type, data_type, type_udt_name, external_language, is_deterministic, is_null_call \
             FROM information_schema.routines JOIN pg_proc p ON specific_name = proname || '_' || p.oid ORDER BY 2::text DESC"),
        ["tax|tax(numeric,integer)|true|FUNCTION|numeric|numeric|SQL|YES|NO", "tax|tax(integer[],real)|true|FUNCTION|ARRAY|_varchar|SQL|NO|YES"]
    );
    assert_eq!(
        rows(&db, "SELECT ordinal_position, parameter_mode, parameter_name, data_type, udt_name FROM information_schema.parameters ORDER BY specific_name, 1"),
        ["1|IN|price|numeric|numeric", "2|IN|rate|integer|int4", "1|IN|a|ARRAY|_int4", "2|IN|NULL|real|float4"]
    );
}

/// `regprocedure` i `specific_name` z metadanych JDBC nadają się do `DROP FUNCTION` dla każdego typu.
#[test]
fn every_type_as_an_argument() {
    let types = [
        "boolean", "smallint", "int", "bigint", "numeric(5,2)", "real", "float8", "text", "varchar(3)", "char(3)", "bytea", "date", "time", "timestamp(3)", "timestamptz", "interval",
        "uuid", "json", "jsonb", "jsonpath", "tsvector", "tsquery", "vector(3)", "halfvec(3)", "sparsevec(3)", "bit(3)", "varbit(3)",
    ];
    let db = db(&[]);
    let mut all = types.map(String::from).to_vec();
    all.extend(types.map(|t| format!("{t}[]")));
    for t in &all {
        db.execute(&format!("CREATE FUNCTION f(x {t}) RETURNS {t} LANGUAGE sql AS 'SELECT x'"), &[]).unwrap_or_else(|e| panic!("{t}: {e}"));
        assert_eq!(one(&db, &format!("SELECT f(NULL::{t})")), "NULL", "{t}");
    }
    db.check_integrity().unwrap();
    let shown = jadeite::__ffi::catalog_scope(|| rows(&db, "SELECT specific_name FROM information_schema.routines"));
    let sorted = |mut names: Vec<String>| {
        names.sort();
        names
    };
    let short = shown.iter().map(|s| s.replace(", ", ",")).collect();
    assert_eq!(sorted(rows(&db, "SELECT oid::regprocedure FROM pg_proc WHERE proname = 'f'")), sorted(short));
    for signature in shown {
        db.execute(&format!("DROP FUNCTION {signature}"), &[]).unwrap_or_else(|e| panic!("{signature}: {e}"));
    }
    assert_eq!(one(&db, "SELECT count(*) FROM information_schema.routines"), "0");
}

fn fixture() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format24.jdt")
}

/// Tworzy plik formatu 24 z funkcjami (uruchamiać tylko ręcznie, gdy plik ma powstać od nowa).
#[test]
#[ignore]
fn write_format24_fixture() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    for sql in [
        TAX,
        "CREATE TABLE item (id INT PRIMARY KEY, price NUMERIC)",
        "INSERT INTO item VALUES (1, 100), (2, 50)",
        "CREATE FUNCTION tax(id integer) RETURNS numeric STABLE STRICT LANGUAGE sql AS 'SELECT tax(price, 23) FROM item WHERE item.id = $1'",
        "CREATE VIEW taxed AS SELECT id, tax(id) AS tax FROM item",
        "CREATE FUNCTION level(price numeric) RETURNS text IMMUTABLE LANGUAGE plpgsql AS \
         'BEGIN IF price >= 100 THEN RETURN ''high''; END IF; RETURN ''low''; END'",
        "CREATE FUNCTION nothing() RETURNS void LANGUAGE plpgsql AS 'BEGIN END'",
        "CREATE PROCEDURE add_item(id integer, price numeric) LANGUAGE plpgsql AS 'BEGIN INSERT INTO item VALUES ($1, $2); COMMIT; END'",
        "CREATE FUNCTION stamp() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.price := coalesce(NEW.price, TG_ARGV[0]::numeric); RETURN NEW; END'",
        "CREATE TRIGGER item_price BEFORE INSERT OR UPDATE OF price ON item FOR EACH ROW WHEN (NEW.id > 0) EXECUTE FUNCTION stamp('7')",
        "CREATE FUNCTION seen() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO seen SELECT count(*) FROM item; RETURN NULL; END'",
        "CREATE TABLE seen (n BIGINT)",
        "CREATE FUNCTION fresh() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO seen SELECT f.price - s.price FROM fresh f JOIN stale s USING (id); RETURN NULL; END'",
        "CREATE FUNCTION priced_io() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO item VALUES (NEW.id, TG_ARGV[0]::numeric); RETURN NEW; END'",
        "CREATE TRIGGER item_seen AFTER INSERT ON item EXECUTE FUNCTION seen()",
        "CREATE FUNCTION cheap(price_limit numeric DEFAULT 50 + 25, VARIADIC skip integer[] DEFAULT '{}') RETURNS TABLE (item_id integer, tax numeric) LANGUAGE sql STABLE AS 'SELECT id, tax(price, 23) FROM item WHERE price <= price_limit AND id <> ALL (skip) ORDER BY id'",
        "CREATE FUNCTION all_items() RETURNS SETOF item LANGUAGE plpgsql AS 'BEGIN RETURN QUERY SELECT * FROM item ORDER BY id; END'",
        "CREATE TABLE label (id INT PRIMARY KEY, name TEXT DEFAULT level(500) CHECK (level(id) <> 'high'))",
        "CREATE UNIQUE INDEX label_level ON label (level(id), name) WHERE level(id) = 'low'",
        "INSERT INTO label (id) VALUES (1)",
        "CREATE TRIGGER item_fresh AFTER UPDATE ON item REFERENCING OLD TABLE AS stale NEW TABLE AS fresh EXECUTE FUNCTION fresh()",
        "CREATE TRIGGER item_cleared BEFORE TRUNCATE ON item EXECUTE FUNCTION seen()",
        "CREATE CONSTRAINT TRIGGER item_late AFTER DELETE ON item DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (OLD.id > 0) EXECUTE FUNCTION seen()",
        "CREATE VIEW priced AS SELECT id, price, level(price) AS level FROM item",
        "CREATE TRIGGER priced_io INSTEAD OF INSERT ON priced FOR EACH ROW EXECUTE FUNCTION priced_io('5')",
        "CREATE PROCEDURE bounds(INOUT low numeric, OUT high numeric) LANGUAGE sql AS 'SELECT min(price) + low, max(price) FROM item'",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format24_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-functions-24-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(rows(&db, "SELECT id, tax FROM taxed ORDER BY id"), ["1|23.00", "2|11.50"]);
    assert_eq!(rows(&db, "SELECT level(price) FROM item ORDER BY id"), ["high", "low"]);
    assert_eq!(rows(&db, "SELECT nothing()::text = '' FROM item WHERE id = 1"), ["true"]);
    assert_eq!(code(&db, "DROP FUNCTION tax(integer)"), "2BP01");
    assert_eq!(rows(&db, "SELECT * FROM cheap()"), ["2|11.50"]);
    assert_eq!(rows(&db, "SELECT item_id FROM cheap(100, 2, 7)"), ["1"]);
    assert_eq!(rows(&db, "SELECT price FROM all_items()"), ["100", "50"]);
    assert_eq!(rows(&db, "CALL bounds(1, NULL)"), ["51|100"]);
    assert_eq!(code(&db, "DROP TABLE item"), "2BP01");
    db.execute("CALL add_item(3, NULL)", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT price, (SELECT n FROM seen) FROM item WHERE id = 3"), ["7|3"]);
    assert_eq!(code(&db, "DROP FUNCTION stamp()"), "2BP01");
    db.execute("DELETE FROM seen", &[]).unwrap();
    db.execute("INSERT INTO priced (id) VALUES (4)", &[]).unwrap();
    db.execute("UPDATE item SET price = price + 10 WHERE id = 4", &[]).unwrap();
    let mut tx = db.begin().unwrap();
    tx.execute("DELETE FROM item WHERE id IN (3, 4)", &[]).unwrap();
    tx.execute("INSERT INTO seen VALUES (-1)", &[]).unwrap();
    tx.commit().unwrap();
    db.execute("TRUNCATE item", &[]).unwrap();
    // INSERT przez widok, różnica z tabel przejściowych, dwa odłożone DELETE po -1, stan przed TRUNCATE
    assert_eq!(rows(&db, "SELECT string_agg(n::text, ',') FROM seen"), ["4,10,-1,2,2,2"]);
    assert_eq!(code(&db, "DROP FUNCTION level"), "2BP01");
    assert_eq!(rows(&db, "SELECT id FROM label WHERE level(id) = 'low' AND name = 'high'"), ["1"]);
    assert_eq!(code(&db, "INSERT INTO label (id) VALUES (2)"), "23505");
    assert_eq!(code(&db, "INSERT INTO label VALUES (200, 'x')"), "23514");
    db.check_integrity().unwrap();
    drop(db);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn sql_dml_and_writing_selects() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE log (msg TEXT)",
        "CREATE SEQUENCE s START 10",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
        "CREATE FUNCTION add_row(p_id INT, p_v INT) RETURNS INT LANGUAGE sql AS $$ INSERT INTO t VALUES (p_id, p_v) RETURNING v $$",
        "CREATE FUNCTION touch_and_log(p_id INT) RETURNS INT LANGUAGE sql AS $$ INSERT INTO log VALUES ('x:' || p_id); UPDATE t SET v = v + 1 WHERE id = p_id RETURNING v $$",
        "CREATE FUNCTION next_s() RETURNS BIGINT LANGUAGE sql AS $$ SELECT nextval('s') $$",
        "CREATE FUNCTION wrap_add(p_id INT, p_v INT) RETURNS INT LANGUAGE sql AS $$ SELECT add_row(p_id, p_v) $$",
        "CREATE VIEW v_write AS SELECT id, touch_and_log(id) AS nv FROM t",
    ]);
    db.execute("CREATE FUNCTION bad_stable() RETURNS INT STABLE LANGUAGE sql AS $$ INSERT INTO log VALUES ('no') RETURNING 1 $$", &[]).unwrap();
    assert_eq!(code(&db, "SELECT bad_stable()"), "0A000");
    db.execute("CREATE FUNCTION bad_imm_seq() RETURNS BIGINT IMMUTABLE LANGUAGE sql AS $$ SELECT nextval('s') $$", &[]).unwrap();
    assert_eq!(code(&db, "SELECT bad_imm_seq()"), "0A000");
    db.execute("CREATE FUNCTION bad_indirect() RETURNS INT STABLE LANGUAGE sql AS $$ SELECT add_row(9, 9) $$", &[]).unwrap();
    assert_eq!(code(&db, "SELECT bad_indirect()"), "0A000");

    // Db::describe reports writes = true for writing SELECTs (direct, wrapper, view)
    assert!(db.describe("SELECT add_row(3, 30)").unwrap().writes);
    assert!(db.describe("SELECT wrap_add(3, 30)").unwrap().writes);
    assert!(db.describe("SELECT next_s()").unwrap().writes);
    assert!(db.describe("SELECT * FROM v_write").unwrap().writes);
    assert!(!db.describe("SELECT id FROM t").unwrap().writes);

    // Db::query executes writing SELECTs
    assert_eq!(one(&db, "SELECT add_row(3, 30)"), "30");
    assert_eq!(one(&db, "SELECT wrap_add(4, 40)"), "40");
    assert_eq!(rows(&db, "SELECT touch_and_log(id) FROM t WHERE id <= 2 ORDER BY id"), ["11", "21"]);
    assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|11", "2|21", "3|30", "4|40"]);
    assert_eq!(one(&db, "SELECT count(*) FROM log"), "2");

    // view calling writing function
    assert_eq!(rows(&db, "SELECT id, nv FROM v_write WHERE id = 1"), ["1|12"]);
    assert_eq!(one(&db, "SELECT v FROM t WHERE id = 1"), "12");

    // Transaction::query and Session::query
    let mut tx = db.begin().unwrap();
    assert_eq!(tx.query("SELECT add_row(5, 50)", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "50");
    tx.commit().unwrap();
    assert_eq!(one(&db, "SELECT v FROM t WHERE id = 5"), "50");

    let sess = db.session();
    assert_eq!(sess.query("SELECT add_row(6, 60)", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "60");
    drop(sess);
    assert_eq!(one(&db, "SELECT v FROM t WHERE id = 6"), "60");

    // Volatile writing function inside INSERT ... SELECT, UPDATE, DELETE (cx_rw + late_snapshot)
    db.execute("CREATE FUNCTION note(tag text) RETURNS int LANGUAGE sql AS $$ INSERT INTO log VALUES (tag) RETURNING 1 $$", &[]).unwrap();
    db.execute("CREATE TABLE dst (id INT PRIMARY KEY, n INT)", &[]).unwrap();
    db.execute("INSERT INTO dst SELECT id, note('ins:' || id) FROM t WHERE id IN (1, 2)", &[]).unwrap();
    db.execute("UPDATE dst SET n = n + note('upd:' || id) WHERE id = 1", &[]).unwrap();
    db.execute("DELETE FROM dst WHERE id = 2 AND note('del:' || id) = 1", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id, n FROM dst ORDER BY id"), ["1|2"]);
    assert_eq!(
        rows(&db, "SELECT msg FROM log WHERE msg LIKE 'ins:%' OR msg LIKE 'upd:%' OR msg LIKE 'del:%' ORDER BY msg"),
        ["del:2", "ins:1", "ins:2", "upd:1"]
    );

    // ReadTransaction rejects writing SELECT with 25006
    let ro = db.read();
    let e1 = ro.query("SELECT add_row(7, 70)", &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).unwrap_err();
    assert_eq!(e1.sqlstate(), "25006");
    let e2 = ro.query("SELECT next_s()", &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).unwrap_err();
    assert_eq!(e2.sqlstate(), "25006");
    drop(ro);

    // Sequences in VOLATILE SQL function persist across reopen
    let path = std::env::temp_dir().join(format!("jadeite-sql-dml-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    {
        let db = Db::open(&path).unwrap();
        db.execute("CREATE SEQUENCE sq START 100", &[]).unwrap();
        db.execute("CREATE FUNCTION take_sq() RETURNS BIGINT LANGUAGE sql AS $$ SELECT nextval('sq') $$", &[]).unwrap();
        assert_eq!(one(&db, "SELECT take_sq()"), "100");
        assert_eq!(one(&db, "SELECT take_sq()"), "101");
        db.close().unwrap();
    }
    {
        let db = Db::open(&path).unwrap();
        assert_eq!(one(&db, "SELECT take_sq()"), "102");
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn sql_function_error_context() {
    let db = Db::memory().unwrap();
    let e = fail(&db, "CREATE FUNCTION bad_sql() RETURNS int LANGUAGE sql AS $$\nSELECT\n  1 + 'x' + ;\n$$");
    assert_eq!(e.context.as_deref(), Some("SQL function \"bad_sql\" near line 3"));

    db.execute("CREATE FUNCTION sql_div(n int) RETURNS int LANGUAGE sql AS 'SELECT 10 / n'", &[]).unwrap();
    assert_eq!(fail(&db, "SELECT sql_div(0)").context.as_deref(), Some("SQL function \"sql_div\""));

    db.execute("CREATE TABLE sc (id int PRIMARY KEY)", &[]).unwrap();
    db.execute(
        "CREATE FUNCTION sql_multi(n int) RETURNS int LANGUAGE sql AS 'INSERT INTO sc VALUES (1); SELECT 10 / n'",
        &[],
    )
    .unwrap();
    assert_eq!(fail(&db, "SELECT sql_multi(0)").context.as_deref(), Some("SQL function \"sql_multi\" statement 2"));
}

#[test]
fn audit_090_function_fixes() {
    let db = Db::memory().unwrap();
    // A1 #1: IMMUTABLE wieloinstrukcyjna funkcja SQL nie może zapisać przez wołaną funkcję
    db.execute("CREATE TABLE flog (x int)", &[]).unwrap();
    db.execute("CREATE FUNCTION do_write(v int) RETURNS int VOLATILE LANGUAGE plpgsql AS $$ BEGIN INSERT INTO flog VALUES (v); RETURN v; END $$", &[]).unwrap();
    db.execute("CREATE FUNCTION pure_multi(v int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT 0; SELECT do_write(v)'", &[]).unwrap();
    assert_eq!(fail(&db, "SELECT pure_multi(42)").code, "0A000");
    assert_eq!(one(&db, "SELECT count(*) FROM flog"), "0");

    // A1 #9: bit_count / get_bit / set_bit działają w FROM i nie można ich przysłonić
    assert_eq!(one(&db, "SELECT * FROM bit_count(B'1010')"), "2");
    assert_eq!(fail(&db, "CREATE FUNCTION bit_count(bit) RETURNS bigint LANGUAGE sql AS 'SELECT 999::bigint'").code, "0A000");

    // A1 #10: argument nazwany z pominiętym domyślnym VARIADIC
    db.execute("CREATE FUNCTION vf(a int, VARIADIC b int[] DEFAULT ARRAY[1, 2]) RETURNS int LANGUAGE sql AS 'SELECT a + cardinality(b)'", &[]).unwrap();
    assert_eq!(one(&db, "SELECT vf(a => 10)"), "12");
    assert_eq!(fail(&db, "SELECT vf(a => 10, b => ARRAY[3, 4])").code, "42883");

    // A1 #20: CREATE OR REPLACE nie może przełączać VARIADIC
    assert_eq!(fail(&db, "CREATE OR REPLACE FUNCTION vf(a int, b int[] DEFAULT ARRAY[1, 2]) RETURNS int LANGUAGE sql AS 'SELECT a'").code, "42P13");

    // A1 #16 + #17 + A2 #10: procedura SQL wołająca COMMIT, DROP PROCEDURE z OUT, information_schema.routines
    db.execute("CREATE PROCEDURE p_commit() LANGUAGE plpgsql AS $$ BEGIN COMMIT; END $$", &[]).unwrap();
    db.execute("CREATE PROCEDURE p_wrap() LANGUAGE sql AS $$ CALL p_commit(); $$", &[]).unwrap();
    db.execute("CALL p_wrap()", &[]).unwrap();
    assert_eq!(one(&db, "SELECT coalesce(type_udt_catalog, 'null') || ',' || coalesce(is_null_call, 'null') FROM information_schema.routines WHERE routine_name = 'p_commit'"), "null,null");
    db.execute("CREATE PROCEDURE p_out(OUT a int) LANGUAGE plpgsql AS $$ BEGIN a := 1; END $$", &[]).unwrap();
    db.execute("DROP PROCEDURE p_out(int)", &[]).unwrap();

    // A2 #5: funkcja czytająca widok zapisujący działa w autocommit
    db.execute("CREATE VIEW v_write AS SELECT do_write(7) AS x", &[]).unwrap();
    db.execute("CREATE FUNCTION read_vw() RETURNS int LANGUAGE sql AS 'SELECT x FROM v_write'", &[]).unwrap();
    assert_eq!(one(&db, "SELECT read_vw()"), "7");
    assert_eq!(one(&db, "SELECT count(*) FROM flog"), "1");

    // A4 #1: shared_modify nie zamraża funkcji z DEFAULT now()
    db.execute("CREATE TABLE ts_t (id int PRIMARY KEY, ts timestamptz)", &[]).unwrap();
    db.execute("INSERT INTO ts_t VALUES (1, '2020-01-01 00:00:00+00')", &[]).unwrap();
    db.execute("CREATE FUNCTION stamp(x timestamptz DEFAULT now()) RETURNS timestamptz STABLE LANGUAGE sql AS 'SELECT x'", &[]).unwrap();
    db.execute("UPDATE ts_t SET ts = stamp() WHERE id = $1", &[1.into()]).unwrap();
    let t1 = one(&db, "SELECT ts FROM ts_t WHERE id = 1");
    std::thread::sleep(std::time::Duration::from_millis(5));
    db.execute("UPDATE ts_t SET ts = stamp() WHERE id = $1", &[1.into()]).unwrap();
    let t2 = one(&db, "SELECT ts FROM ts_t WHERE id = 1");
    assert_ne!(t1, t2);
    db.check_integrity().unwrap();
}
