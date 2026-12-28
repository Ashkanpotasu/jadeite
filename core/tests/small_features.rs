//! Drobne funkcje i składnia z kroku 22g (0.10.0). Zgodność wartości z PostgreSQL sprawdza `data/postgres/misc.sql`.

use jadeite::{Db, Error, Rows, Value};

fn code(e: Error) -> String {
    match e {
        Error::Sql(e) => format!("{} {}", e.code, e.message),
        e => panic!("{e:?}"),
    }
}

fn text(rows: jadeite::Result<Rows>) -> String {
    let rows: jadeite::Result<Vec<String>> = rows.and_then(|r| {
        r.map(|r| r.map(|r| r.values().iter().map(|v| if v.is_null() { "NULL".into() } else { v.to_string() }).collect::<Vec<_>>().join("|"))).collect()
    });
    match rows {
        Ok(rows) => rows.join(";"),
        Err(e) => code(e),
    }
}

fn check(db: &Db, cases: &[(&str, &str)]) {
    for (sql, want) in cases {
        assert_eq!(text(db.query(sql, &[])), *want, "{sql}");
    }
}

#[test]
fn variance_and_deviation() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("SELECT variance(x), var_pop(x) FROM (VALUES (1), (2), (4)) t(x)", "2.3333333333333333|1.5555555555555556"),
        ("SELECT stddev(x), stddev_samp(x), stddev_pop(x) FROM (VALUES (1), (2), (4)) t(x)", "1.5275252316519467|1.5275252316519467|1.2472191289246471"),
        ("SELECT stddev(x), var_pop(x) FROM (VALUES (2::float8), (4), (4), (4), (5), (5), (7), (9)) t(x)", "2.138089935299395|4"),
        ("SELECT stddev(x), stddev_pop(x) FROM (VALUES (5)) t(x)", "NULL|0"),
        ("SELECT stddev(x), var_pop(x::float8) FROM (VALUES (NULL::int)) t(x)", "NULL|NULL"),
        ("SELECT var_pop(x) FROM (VALUES (9223372036854775807), (-9223372036854775808), (9223372036854775807), (-9223372036854775808)) t(x)", "85070591730234615856620279821087277056"),
        ("SELECT g, stddev_pop(x) FROM (VALUES (1, 1), (1, 3), (2, 5)) t(g, x) GROUP BY g ORDER BY g", "1|1.00000000000000000000;2|0"),
        ("SELECT stddev('a'::text)", "42883 function stddev(text) does not exist"),
    ]);
}

/// Przesuwane okno odejmuje stare wartości; wynik ma być taki, jak liczony od nowa.
#[test]
fn sliding_variance_matches_recomputation() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id int PRIMARY KEY, a int, b bigint, c numeric, d float8)", &[]).unwrap();
    let mut x = 0x9e37_79b9_7f4a_7c15_u64;
    for id in 0..200 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let small = (x % 1000) as i32 - 500;
        let row = [Value::Integer(id), if x.is_multiple_of(7) { Value::Null } else { Value::Integer(small) }, Value::BigInt(x as i64)];
        db.execute("INSERT INTO t VALUES ($1, $2, $3, $2 / 7.0, $2 / 7.0::float8)", &row).unwrap();
    }
    for f in ["stddev", "variance", "var_pop", "stddev_pop"] {
        for c in ["a", "b", "c", "d"] {
            let window = format!("SELECT id, {f}({c}) OVER (ORDER BY id ROWS BETWEEN 4 PRECEDING AND 2 FOLLOWING) FROM t ORDER BY id");
            let plain = format!("SELECT o.id, (SELECT {f}({c}) FROM t WHERE id BETWEEN o.id - 4 AND o.id + 2) FROM t o ORDER BY o.id");
            assert_eq!(text(db.query(&window, &[])), text(db.query(&plain, &[])), "{f}({c})");
        }
    }
}

#[test]
fn small_functions() {
    let db = Db::memory().unwrap();
    let version = format!("Jadeite {}", env!("CARGO_PKG_VERSION"));
    check(&db, &[
        ("SELECT version()", &version),
        ("SELECT md5('abc'), md5('abc'::bytea), md5(NULL)", "900150983cd24fb0d6963f7d28e17f72|900150983cd24fb0d6963f7d28e17f72|NULL"),
        ("SELECT date '2026-12-22' + time '10:30', time '24:00' + date '2026-12-22'", "2026-12-22 10:30:00|2026-12-23 00:00:00"),
        ("SELECT date '2026-12-22' - time '10:30'", "2026-12-21 13:30:00"),
        ("SELECT timestamp '2026-12-22 01:00' + time '10:30', timestamp '2026-12-22 01:00' - time '2:00', time '1:00' + timestamptz '2026-12-22 01:00+00'",
         "2026-12-22 11:30:00|2026-12-21 23:00:00|2026-12-22 02:00:00+00"),
        ("SELECT time '10:30' + time '1:00'", "42725 operator is not unique: time without time zone + time without time zone"),
        (r#"SELECT jsonb_set_lax('{"a": 1}', '{a}', NULL), jsonb_set_lax('{"a": 1}', '{a}', NULL, null_value_treatment => 'delete_key')"#, r#"{"a": null}|{}"#),
        (r#"SELECT jsonb_set_lax('{"a": 1}', '{a}', NULL, true, 'raise_exception')"#, "22004 JSON value must not be null"),
    ]);
    db.execute("CREATE TABLE t (id int PRIMARY KEY, d date, h time, s text)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, '2026-01-02', '03:04', 'x')", &[]).unwrap();
    check(&db, &[("SELECT d + h, h + d FROM t WHERE d + h > '2026-01-02 03:00'", "2026-01-02 03:04:00|2026-01-02 03:04:00")]);
    db.execute("CREATE INDEX i ON t (md5(s))", &[]).unwrap();
    assert!(text(db.query("EXPLAIN SELECT * FROM t WHERE md5(s) = 'x'", &[])).contains("t"));
    assert_eq!(code(db.execute("CREATE INDEX v ON t ((s || version()))", &[]).unwrap_err()), "42P17 functions in index expression must be marked IMMUTABLE");
}

#[test]
fn currval_belongs_to_the_session() {
    let db = Db::memory().unwrap();
    let (a, b) = (db.session(), db.session());
    a.execute("CREATE SEQUENCE s START 5", &[]).unwrap();
    a.execute("CREATE TABLE t (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, x int)", &[]).unwrap();
    let undefined = "55000 currval of sequence \"s\" is not yet defined in this session";
    let q = |s: &jadeite::Session, sql: &str| text(s.query(sql, &[]));
    assert_eq!(q(&a, "SELECT currval('s')"), undefined);
    assert_eq!(q(&a, "SELECT lastval()"), "55000 lastval is not yet defined in this session");
    assert_eq!(q(&a, "SELECT currval('nope')"), "42P01 relation \"nope\" does not exist");
    assert_eq!(q(&a, "SELECT nextval('s'), currval('s'), nextval('s'), currval('s')"), "5|5|6|6");
    assert_eq!(q(&b, "SELECT currval('s')"), undefined);
    assert_eq!(q(&b, "SELECT nextval('s')"), "7");
    assert_eq!(q(&a, "SELECT currval('public.s'), lastval()"), "6|6");
    // wartość IDENTITY też jest widoczna, a SELECT z currval nie potrzebuje pisarza
    a.execute("INSERT INTO t (x) VALUES (1), (2)", &[]).unwrap();
    let writer = db.begin().unwrap();
    assert_eq!(q(&a, "SELECT lastval(), currval('t_id_seq'), currval('s')"), "2|2|6");
    assert_eq!(q(&a, "SELECT currval('s') + g FROM generate_series(1, 3) g"), "7;8;9");
    writer.rollback();
    // setval zmienia currval, chyba że is_called = false
    assert_eq!(q(&a, "SELECT setval('s', 20), currval('s')"), "20|20");
    assert_eq!(q(&a, "SELECT setval('s', 30, false), currval('s')"), "30|20");
    // rollback nie cofa ani sekwencji, ani currval
    let mut tx = a.begin().unwrap();
    assert_eq!(text(tx.query("SELECT nextval('s')", &[])), "30");
    tx.rollback();
    assert_eq!(q(&a, "SELECT currval('s')"), "30");
    // sekwencja usunięta i utworzona od nowa to inna sekwencja
    a.execute("DROP SEQUENCE s", &[]).unwrap();
    a.execute("CREATE SEQUENCE s", &[]).unwrap();
    assert_eq!(q(&a, "SELECT currval('s')"), undefined);
    // także po rollbacku CREATE, gdy następna może dostać ten sam numer w katalogu
    let mut tx = a.begin().unwrap();
    tx.execute("CREATE SEQUENCE r", &[]).unwrap();
    assert_eq!(text(tx.query("SELECT nextval('r')", &[])), "1");
    tx.rollback();
    a.execute("CREATE SEQUENCE r2", &[]).unwrap();
    assert_eq!(q(&a, "SELECT currval('r2')"), "55000 currval of sequence \"r2\" is not yet defined in this session");
    assert_eq!(code(a.execute("CREATE VIEW v AS SELECT currval('s') AS c", &[]).unwrap_err()), "0A000 a view with currval() is not supported yet");
}

/// Funkcja ma wspólny plan dla wszystkich sesji, ale `currval` każdej z nich jest inny.
#[test]
fn currval_in_functions_and_defaults() {
    let db = Db::memory().unwrap();
    db.execute("CREATE SEQUENCE s", &[]).unwrap();
    db.execute("CREATE FUNCTION f() RETURNS bigint LANGUAGE plpgsql AS 'BEGIN RETURN currval(''s''); END'", &[]).unwrap();
    db.execute("CREATE FUNCTION g() RETURNS bigint LANGUAGE sql AS 'SELECT currval(''s'')'", &[]).unwrap();
    db.execute("CREATE TABLE t (id int PRIMARY KEY, c bigint DEFAULT currval('s'))", &[]).unwrap();
    let (a, b) = (db.session(), db.session());
    let q = |s: &jadeite::Session, sql: &str| text(s.query(sql, &[]));
    q(&a, "SELECT nextval('s')");
    q(&b, "SELECT nextval('s')");
    for _ in 0..3 {
        assert_eq!(q(&a, "SELECT f(), g(), x FROM generate_series(1, 2) x"), "1|1|1;1|1|2");
        assert_eq!(q(&b, "SELECT f(), g(), currval('s')"), "2|2|2");
    }
    a.execute("INSERT INTO t (id) VALUES (1)", &[]).unwrap();
    b.execute("INSERT INTO t (id) VALUES (2)", &[]).unwrap();
    assert_eq!(q(&a, "SELECT c FROM t ORDER BY id"), "1;2");
    // dwa niedoczytane wyniki naraz: każdy widzi swoją sesję
    let (mut x, mut y) = (a.query("SELECT currval('s') FROM generate_series(1, 2)", &[]).unwrap(), b.query("SELECT currval('s') FROM generate_series(1, 2)", &[]).unwrap());
    for _ in 0..2 {
        assert_eq!(x.next().unwrap().unwrap()[0], Value::BigInt(1));
        assert_eq!(y.next().unwrap().unwrap()[0], Value::BigInt(2));
    }
}

#[test]
fn extensions_and_unsupported_statements() {
    let db = Db::memory().unwrap();
    for sql in ["CREATE EXTENSION vector", "CREATE EXTENSION IF NOT EXISTS vector", "CREATE EXTENSION IF NOT EXISTS \"vector\" WITH SCHEMA public VERSION '0.8.0' CASCADE", "CREATE EXTENSION IF NOT EXISTS plpgsql"] {
        assert_eq!(db.execute(sql, &[]).unwrap(), 0, "{sql}");
    }
    assert_eq!(code(db.execute("CREATE EXTENSION IF NOT EXISTS postgis", &[]).unwrap_err()), "0A000 extension \"postgis\" is not available");
    assert!(code(db.execute("CREATE EXTENSION vector SCHEMA ext", &[]).unwrap_err()).starts_with("0A000"));
    for sql in ["DECLARE c CURSOR FOR SELECT 1", "FETCH 1 FROM c", "MOVE c", "CLOSE c"] {
        let done = if sql.starts_with("FETCH") { db.query(sql, &[]).map(|_| ()) } else { db.execute(sql, &[]).map(|_| ()) };
        let got = code(done.unwrap_err());
        assert!(got.starts_with("0A000 cursors require a session"), "{sql}: {got}");
    }
    for sql in ["PREPARE p AS SELECT 1", "EXECUTE p", "CREATE TABLE z AS EXECUTE p", "DEALLOCATE p"] {
        let got = code(db.execute(sql, &[]).unwrap_err());
        assert!(got.starts_with("0A000 prepared statements require a session"), "{sql}: {got}");
    }
    assert!(code(db.query("EXPLAIN ANALYZE EXECUTE p", &[]).map(|_| ()).unwrap_err()).starts_with("0A000 prepared statements require a session"));
    // `rows` nadal może być nazwą tabeli
    db.execute("CREATE TABLE rows (id int PRIMARY KEY)", &[]).unwrap();
    assert_eq!(text(db.query("SELECT * FROM rows", &[])), "");
}

#[test]
fn distinct_on() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id int PRIMARY KEY, g int, v text)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, 1, 'c'), (2, 1, 'a'), (3, 2, 'b'), (4, NULL, 'z'), (5, 2, 'a'), (6, NULL, 'y')", &[]).unwrap();
    const RULE: &str = "42P10 SELECT DISTINCT ON expressions must match initial ORDER BY expressions";
    check(&db, &[
        ("SELECT DISTINCT ON (g) g, v FROM t ORDER BY g, v", "1|a;2|a;NULL|y"),
        ("SELECT DISTINCT ON (g) id FROM t ORDER BY g DESC, id DESC", "6;5;2"),
        ("SELECT DISTINCT ON (g) v FROM t ORDER BY g, v LIMIT 1 OFFSET 1", "a"),
        ("SELECT DISTINCT ON (g, v) id FROM t ORDER BY v, g", "2;5;3;1;6;4"),
        ("SELECT DISTINCT ON (1) g % 2 AS odd, id FROM t WHERE g > 0 ORDER BY odd, id", "0|3;1|1"),
        ("SELECT DISTINCT ON (g, g) id FROM t ORDER BY g, id", "1;3;4"),
        ("SELECT DISTINCT ON (g, v) g, v FROM t ORDER BY g", "1|a;1|c;2|a;2|b;NULL|y;NULL|z"),
        ("SELECT * FROM (SELECT DISTINCT ON (g) g, id FROM t ORDER BY g, id) x WHERE id > 1", "2|3;NULL|4"),
        ("SELECT DISTINCT ON (g) g, count(*) FROM t GROUP BY g, v ORDER BY g, v", "1|1;2|1;NULL|1"),
        ("SELECT DISTINCT ON (g) id, row_number() OVER (ORDER BY id) FROM t ORDER BY g, id", "1|1;3|3;4|4"),
        // funkcja zwracająca wiersze: z ORDER BY liczona po wyborze wierszy, bez niego przed nim
        ("SELECT DISTINCT ON (g) g, generate_series(1, 2) AS n FROM t ORDER BY g, id", "1|1;1|2;2|1;2|2;NULL|1;NULL|2"),
        ("SELECT DISTINCT ON (g) g, generate_series(1, 2) AS n FROM t ORDER BY g, id LIMIT 2 OFFSET 1", "1|2;2|1"),
        ("SELECT DISTINCT ON (g) g, generate_series(1, 2) AS n FROM t ORDER BY g, n DESC", "1|2;2|2;NULL|2"),
        ("SELECT count(*) FROM (SELECT DISTINCT ON (g) g, generate_series(1, 2) AS n FROM t) x", "3"),
        ("SELECT DISTINCT ON (g) id FROM t ORDER BY id", RULE),
        ("SELECT DISTINCT ON (g) id FROM t ORDER BY id, g", RULE),
        ("SELECT DISTINCT ON (g, v) id FROM t ORDER BY g, id", RULE),
        ("SELECT DISTINCT ON (g) id FROM t FOR UPDATE", "0A000 FOR UPDATE is not allowed with DISTINCT clause"),
    ]);
    assert_eq!(text(db.query("SELECT DISTINCT ON (g) id FROM t WHERE id > $1 ORDER BY g, id", &[Value::Integer(1)])), "2;3;4");
    db.execute("CREATE VIEW v AS SELECT DISTINCT ON (g) * FROM t ORDER BY g, id", &[]).unwrap();
    db.execute("ALTER TABLE t RENAME COLUMN g TO grp", &[]).unwrap();
    assert_eq!(text(db.query("SELECT id, g FROM v", &[])), "1|1;3|2;4|NULL");
    assert_eq!(code(db.execute("DELETE FROM v", &[]).unwrap_err()), "55000 cannot delete from view \"v\"");
    db.check_integrity().unwrap();
}

#[test]
fn create_table_as() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id int PRIMARY KEY, name varchar(5) COLLATE \"pl-x-icu\", d numeric(6, 2))", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, 'ą', 1.5), (2, 'b', 2)", &[]).unwrap();
    db.execute("CREATE SEQUENCE s", &[]).unwrap();
    let run = |sql: &str| db.execute(sql, &[]).map_err(code);
    assert_eq!(run("CREATE TABLE a AS SELECT *, nextval('s') AS n FROM t"), Ok(2));
    check(&db, &[
        ("SELECT * FROM a ORDER BY name", "1|ą|1.50|1;2|b|2.00|2"),
        ("SELECT column_name, udt_name, character_maximum_length, is_nullable, collation_name FROM information_schema.columns WHERE table_name = 'a' AND ordinal_position < 3 ORDER BY ordinal_position",
         "id|int4|NULL|YES|NULL;name|varchar|5|YES|pl-x-icu"),
        ("SELECT count(*) FROM information_schema.table_constraints WHERE table_name = 'a'", "0"),
    ]);
    assert_eq!(run("CREATE TABLE b (x, y) AS SELECT id, name, d FROM t WITH NO DATA"), Ok(0));
    check(&db, &[("SELECT count(*), count(x), count(y), count(d) FROM b", "0|0|0|0")]);
    assert_eq!(run("CREATE TABLE IF NOT EXISTS b AS SELECT 1 / 0 AS x"), Ok(0));
    assert_eq!(run("CREATE TABLE c AS VALUES (1, 'x'), (2, NULL)"), Ok(2));
    assert_eq!(run("CREATE TABLE d AS (WITH w AS (SELECT 1 AS q) SELECT q, NULL AS e, 'lit' AS f FROM w)"), Ok(1));
    check(&db, &[("SELECT column1, column2 FROM c ORDER BY 1", "1|x;2|NULL"), ("SELECT * FROM d", "1|NULL|lit")]);
    assert_eq!(db.execute("CREATE TABLE p AS SELECT * FROM t WHERE id = $1", &[Value::Integer(2)]).unwrap(), 1);
    for (sql, want) in [
        ("CREATE TABLE b AS SELECT 1 AS x", "42P07 relation \"b\" already exists"),
        ("CREATE TABLE z AS SELECT 1 AS x, 2 AS x", "42701 column \"x\" specified more than once"),
        ("CREATE TABLE z (a, b) AS SELECT 1", "42601 too many column names were specified"),
        ("CREATE TABLE z AS SELECT 1 / 0 AS x", "22012 division by zero"),
        ("CREATE TABLE z ON COMMIT DROP AS SELECT 1", "42P16 ON COMMIT can only be used on temporary tables"),
        ("CREATE TABLE z AS WITH x AS (DELETE FROM t RETURNING *) SELECT * FROM x", "0A000 CREATE TABLE AS with a data-modifying statement in WITH is not supported yet"),
        ("CREATE TABLE z AS EXECUTE q", "0A000 prepared statements require a session: execute them through Db::session()"),
    ] {
        assert_eq!(run(sql), Err(want.to_string()), "{sql}");
    }
    assert_eq!(text(db.query("SELECT * FROM z", &[])), "42P01 relation \"z\" does not exist");

    // sesja: tabela tymczasowa, transakcja, wycofanie
    let s = db.session();
    assert_eq!(s.execute("CREATE TEMP TABLE t AS SELECT 9 AS id", &[]).unwrap(), 1);
    assert_eq!(text(s.query("SELECT * FROM t", &[])), "9");
    s.execute("CREATE TEMP TABLE del (id) ON COMMIT DELETE ROWS AS SELECT 1", &[]).unwrap();
    assert_eq!(text(s.query("SELECT count(*) FROM del", &[])), "0");
    let mut tx = db.begin().unwrap();
    tx.execute("CREATE TABLE gone AS SELECT * FROM a", &[]).unwrap();
    assert_eq!(text(tx.query("SELECT count(*) FROM gone", &[])), "2");
    tx.rollback();
    assert_eq!(text(db.query("SELECT count(*) FROM gone", &[])), "42P01 relation \"gone\" does not exist");
    db.execute("DO 'BEGIN CREATE TABLE inside AS SELECT id FROM t; END'", &[]).unwrap();
    assert_eq!(text(db.query("SELECT count(*) FROM inside", &[])), "2");
    db.check_integrity().unwrap();
}

#[test]
fn add_generated_identity() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id int PRIMARY KEY, a int, b smallint NOT NULL DEFAULT 1, s text NOT NULL)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (10, 1, 1, 'x')", &[]).unwrap();
    for (sql, want) in [
        ("ALTER TABLE t ALTER a ADD GENERATED ALWAYS AS IDENTITY", "55000 column \"a\" of relation \"t\" must be declared NOT NULL before identity can be added"),
        ("ALTER TABLE t ALTER b ADD GENERATED ALWAYS AS IDENTITY", "55000 column \"b\" of relation \"t\" already has a default value"),
        ("ALTER TABLE t ALTER s ADD GENERATED ALWAYS AS IDENTITY", "22023 identity column type must be smallint, integer, or bigint"),
        ("ALTER TABLE t ALTER zz ADD GENERATED ALWAYS AS IDENTITY", "42703 column \"zz\" of relation \"t\" does not exist"),
    ] {
        assert_eq!(db.execute(sql, &[]).map_err(code), Err(want.to_string()), "{sql}");
    }
    db.execute("ALTER TABLE t ALTER COLUMN id ADD GENERATED BY DEFAULT AS IDENTITY (START WITH 11 INCREMENT BY 5)", &[]).unwrap();
    db.execute("INSERT INTO t (s) VALUES ('y'), ('z')", &[]).unwrap();
    assert_eq!(text(db.query("SELECT id FROM t ORDER BY id", &[])), "10;11;16");
    assert!(code(db.execute("ALTER TABLE t ALTER id ADD GENERATED ALWAYS AS IDENTITY", &[]).unwrap_err()).contains("is already an identity column"));
    db.execute("ALTER TABLE t ALTER b DROP DEFAULT, ALTER b ADD GENERATED ALWAYS AS IDENTITY", &[]).unwrap();
    db.execute("INSERT INTO t (s) VALUES ('w')", &[]).unwrap();
    assert_eq!(text(db.query("SELECT id, b FROM t WHERE s = 'w'", &[])), "21|1");
    db.execute("DROP TABLE t", &[]).unwrap();
    assert_eq!(text(db.query("SELECT count(*) FROM information_schema.sequences", &[])), "0");
    db.check_integrity().unwrap();
}

#[test]
fn uuid_versions_and_regclass_names() {
    let db = Db::memory().unwrap();
    db.execute("CREATE SCHEMA s", &[]).unwrap();
    db.execute("CREATE SEQUENCE s.n", &[]).unwrap();
    // tak zapisuje wartości domyślne `pg_dump`
    db.execute("CREATE TABLE s.t (id int DEFAULT nextval('s.n'::regclass) PRIMARY KEY, u uuid DEFAULT uuidv7())", &[]).unwrap();
    db.execute("INSERT INTO s.t (u) SELECT uuidv7() FROM generate_series(1, 3)", &[]).unwrap();
    for (sql, expected) in [
        ("SELECT string_agg(id::text, ',' ORDER BY u) FROM s.t", "1,2,3"),
        ("SELECT nextval('s.n'::pg_catalog.regclass), setval(CAST('s.n' AS regclass), 9), nextval('s.n')", "4|9|10"),
        ("SELECT count(DISTINCT u), min(substr(u::text, 15, 1)), max(substr(u::text, 15, 1)) FROM (SELECT uuidv7() u FROM generate_series(1, 5000)) x", "5000|7|7"),
        ("SELECT bool_and(u > p) FROM (SELECT u, lag(u) OVER (ORDER BY g) p FROM (SELECT g, uuidv7() u FROM generate_series(1, 5000) g) y) x", "true"),
        // pierwsze 12 cyfr to milisekundy od 1970
        ("SELECT abs(('x' || substr(replace(uuidv7()::text, '-', ''), 1, 12))::bit(48)::bigint - extract(epoch FROM now()) * 1000) < 60000", "true"),
        ("SELECT substr(uuidv4()::text, 15, 1), uuidv4() = uuidv4()", "4|false"),
    ] {
        assert_eq!(text(db.query(sql, &[])), expected, "{sql}");
    }
    assert_eq!(text(db.query("SELECT 's.n'::regclass", &[])), "s.n");
    assert!(db.execute("CREATE INDEX ON s.t (uuidv7())", &[]).map_err(code).unwrap_err().starts_with("42P17"));
}

#[test]
fn deferrable_primary_key() {
    let dir = std::env::temp_dir().join(format!("jadeite-defpk-{}", std::process::id()));
    let _ = std::fs::remove_file(&dir);
    let db = Db::open(&dir).unwrap();
    let run = |db: &Db, sql: &str| db.execute(sql, &[]).map_err(code);
    db.execute("CREATE TABLE t (id int PRIMARY KEY DEFERRABLE, v text)", &[]).unwrap();
    db.execute("CREATE TABLE late (a int, b int, CONSTRAINT late_key PRIMARY KEY (a, b) INITIALLY DEFERRED)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'c')", &[]).unwrap();
    assert_eq!(run(&db, "UPDATE t SET id = id + 1"), Ok(3));
    assert_eq!(run(&db, "INSERT INTO t VALUES (2, 'x')"), Err("23505 duplicate key value violates unique constraint \"t_pkey\"".into()));
    assert!(run(&db, "INSERT INTO t VALUES (NULL, 'x')").unwrap_err().starts_with("23502"));
    assert!(run(&db, "ALTER TABLE t ALTER id DROP NOT NULL").unwrap_err().starts_with("42P16"));
    assert!(run(&db, "ALTER TABLE t ADD PRIMARY KEY (v)").unwrap_err().starts_with("42P16 multiple primary keys"));
    assert!(run(&db, "ALTER TABLE t ADD PRIMARY KEY (v) DEFERRABLE").unwrap_err().starts_with("42P16 multiple primary keys"));
    assert_eq!(run(&db, "CREATE TABLE f (x int REFERENCES t)"), Err("55000 cannot use a deferrable primary key for referenced table \"t\"".into()));
    assert!(run(&db, "CREATE TABLE f (x int REFERENCES t (id))").unwrap_err().starts_with("55000 cannot use a deferrable unique constraint"));
    assert!(run(&db, "INSERT INTO t VALUES (2, 'q') ON CONFLICT (id) DO NOTHING").unwrap_err().starts_with("55000"));
    assert!(run(&db, "DROP INDEX t_pkey").unwrap_err().starts_with("2BP01"));
    assert!(text(db.query("SELECT id, v FROM t GROUP BY id", &[])).starts_with("42803"));

    // odłożone do końca transakcji
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO late VALUES (1, 1), (1, 1)", &[]).unwrap();
    assert_eq!(code(tx.commit().unwrap_err()), "23505 duplicate key value violates unique constraint \"late_key\"");
    let mut tx = db.begin().unwrap();
    tx.execute("SET CONSTRAINTS t_pkey DEFERRED", &[]).unwrap();
    tx.execute("INSERT INTO t VALUES (2, 'again')", &[]).unwrap();
    tx.execute("DELETE FROM t WHERE v = 'a'", &[]).unwrap();
    tx.commit().unwrap();

    db.execute("COMMENT ON CONSTRAINT late_key ON late IS 'key'", &[]).unwrap();
    db.execute("ALTER TABLE late ADD COLUMN c int DEFAULT 5", &[]).unwrap();
    db.execute("ALTER TABLE late RENAME CONSTRAINT late_key TO late_pk", &[]).unwrap();
    db.close().unwrap();
    let db = Db::open(&dir).unwrap();
    check(&db, &[
        ("SELECT id, v FROM t ORDER BY id", "2|again;3|b;4|c"),
        ("SELECT table_name, constraint_name, constraint_type, is_deferrable, initially_deferred FROM information_schema.table_constraints ORDER BY 1",
         "late|late_pk|PRIMARY KEY|YES|YES;t|t_pkey|PRIMARY KEY|YES|NO"),
        ("SELECT column_name FROM information_schema.key_column_usage WHERE table_name = 'late' ORDER BY ordinal_position", "a;b"),
    ]);
    assert_eq!(db.indexes().unwrap().iter().filter(|i| i.primary && i.unique).count(), 2);

    // dodany do istniejącej tabeli i usunięty
    db.execute("CREATE TABLE x (id int, v text)", &[]).unwrap();
    db.execute("INSERT INTO x VALUES (1, 'a'), (1, 'b'), (NULL, 'c')", &[]).unwrap();
    assert!(run(&db, "ALTER TABLE x ADD PRIMARY KEY (id) DEFERRABLE").unwrap_err().starts_with("23505"));
    db.execute("DELETE FROM x WHERE v = 'b'", &[]).unwrap();
    assert!(run(&db, "ALTER TABLE x ADD PRIMARY KEY (id) DEFERRABLE").unwrap_err().starts_with("23502"));
    db.execute("DELETE FROM x WHERE id IS NULL", &[]).unwrap();
    db.execute("ALTER TABLE x ADD PRIMARY KEY (id) DEFERRABLE", &[]).unwrap();
    db.check_integrity().unwrap();
    db.execute("ALTER TABLE x DROP CONSTRAINT x_pkey", &[]).unwrap();
    db.execute("INSERT INTO x VALUES (1, 'b')", &[]).unwrap();
    db.execute("ALTER TABLE t DROP COLUMN id", &[]).unwrap();
    db.execute("ALTER TABLE t ADD PRIMARY KEY (v)", &[]).unwrap();
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(&dir);
    let _ = std::fs::remove_file(format!("{}-wal", dir.display()));
}

/// Napisy oddzielone nową linią są jednym napisem, jak w standardzie SQL.
#[test]
fn strings_over_several_lines() {
    let db = Db::memory().unwrap();
    let get = |sql: &str| db.query(sql, &[]).map(|mut r| r.next().unwrap().unwrap()[0].to_string()).map_err(|e| e.sqlstate().to_string());
    assert_eq!(get("SELECT 'a'\n  'b''c'\r\n'd'"), Ok("ab'cd".into()));
    assert_eq!(get("SELECT 'a' -- opis\n -- drugi 'x'\n 'b' || 'c'"), Ok("abc".into()));
    assert_eq!(get("SELECT E'a\\t'\n'\\'b'"), Ok("a\t'b".into()));
    assert_eq!(get("SELECT B'10'\n'01'"), Ok("1001".into()));
    assert_eq!(get("SELECT 'a'\n AS b"), Ok("a".into()));
    // w jednej linii i po komentarzu blokowym to dwa napisy, czyli błąd; nazwy się nie łączą
    for sql in ["SELECT 'a' 'b'", "SELECT 'a' /*\n*/ 'b'", "SELECT 1 AS \"a\"\n\"b\"", "SELECT 'a'\n'b"] {
        assert_eq!(get(sql), Err("42601".into()), "{sql}");
    }
    // skrypt dzieli tekst na instrukcje osobno
    let mut tx = db.begin().unwrap();
    tx.execute("CREATE TABLE t (a text)", &[]).unwrap();
    let script = "INSERT INTO t VALUES (E'a' -- x\n'\\'; b');\nINSERT INTO t VALUES ('a'\n'\\');\n";
    tx.import_dump(script.as_bytes(), Default::default()).unwrap();
    assert_eq!(tx.query("SELECT string_agg(a, '|') FROM t", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "a'; b|a\\");
}
