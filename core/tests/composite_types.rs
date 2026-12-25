//! Typy złożone w kolumnach (0.12.0, 24b): `CREATE TYPE ... AS (...)`.

use jadeite::{Db, Error, Value};
use std::path::PathBuf;

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    run(&db, setup);
    db
}

fn run(db: &Db, list: &[&str]) {
    for sql in list {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

fn text(v: &Value) -> String {
    if v.is_null() { "NULL".into() } else { v.to_string() }
}

fn try_rows(db: &Db, sql: &str) -> Result<Vec<String>, Error> {
    let reads = ["SELECT", "WITH", "EXPLAIN"].iter().any(|w| sql.starts_with(w)) || sql.contains(" RETURNING ");
    if !reads {
        return db.execute(sql, &[]).map(|n| vec![n.to_string()]);
    }
    let rows = db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>())?;
    Ok(rows.iter().map(|r| r.values().iter().map(text).collect::<Vec<_>>().join("|")).collect())
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    try_rows(db, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// Kod, treść i szczegóły błędu.
fn error(db: &Db, sql: &str) -> String {
    match try_rows(db, sql) {
        Err(Error::Sql(e)) => format!("{} {}{}", e.code, e.message, e.detail.iter().map(|s| format!(" / {s}")).collect::<String>()),
        other => panic!("expected an SQL error for {sql}, got {other:?}"),
    }
}

const PAIR: &[&str] = &["CREATE TYPE pt AS (x int, y numeric(6,2))", "CREATE TYPE seg AS (a pt, b pt, tags text[])"];

#[test]
fn values_are_stored_and_read() {
    let db = db(PAIR);
    run(&db, &[
        "CREATE TABLE t (id int PRIMARY KEY, s seg, ps pt[])",
        "INSERT INTO t VALUES (1, ROW(ROW(1, 2), ROW(3, 4.555), '{a,\"b c\"}'), ARRAY[ROW(9, 9)::pt]), (2, '(\"(5,)\",,)', '{}'), (3, NULL, NULL)",
    ]);
    assert_eq!(rows(&db, "SELECT * FROM t"), [
        "1|(\"(1,2.00)\",\"(3,4.56)\",\"{a,\"\"b c\"\"}\")|{\"(9,9.00)\"}",
        "2|(\"(5,)\",,)|{}",
        "3|NULL|NULL",
    ]);
    assert_eq!(rows(&db, "SELECT (s).a.x, ((s).b).y, (s).tags[2], (ps[1]).x, (t.s).a FROM t WHERE id = 1"), ["1|4.56|b c|9|(1,2.00)"]);
    assert_eq!(rows(&db, "SELECT ((s).a).* FROM t"), ["1|2.00", "5|NULL", "NULL|NULL"]);
    assert_eq!(error(&db, "SELECT (s).z FROM t"), "42703 column \"z\" not found in data type seg");
    assert_eq!(error(&db, "INSERT INTO t VALUES (4, ROW(1))"), "42846 cannot cast type record to seg / Input has too few columns.");
    assert_eq!(error(&db, "INSERT INTO t VALUES (4, 5)"), "42804 column \"s\" is of type seg but expression is of type integer");
    assert_eq!(error(&db, "SELECT '(1)'::pt"), "22P02 malformed record literal: \"(1)\" / Too few columns.");
    assert_eq!(rows(&db, "SELECT to_jsonb(s) FROM t WHERE id = 2"), ["{\"a\": {\"x\": 5, \"y\": null}, \"b\": null, \"tags\": null}"]);
    db.check_integrity().unwrap();
}

#[test]
fn fields_are_assigned() {
    let db = db(PAIR);
    run(&db, &["CREATE TABLE t (id int PRIMARY KEY, s seg, ps pt[])", "INSERT INTO t VALUES (1, NULL), (2, ROW(ROW(1, 2), NULL, '{q}'))"]);
    run(&db, &["UPDATE t SET s.a.x = 7, s.tags[1] = 'z', ps[2].y = 1.239"]);
    assert_eq!(rows(&db, "SELECT s, ps FROM t"), ["(\"(7,)\",,{z})|[2:2]={\"(,1.24)\"}", "(\"(7,2.00)\",,{z})|[2:2]={\"(,1.24)\"}"]);
    run(&db, &["INSERT INTO t VALUES (1) ON CONFLICT (id) DO UPDATE SET s.b = ROW(t.id, 3)"]);
    run(&db, &["MERGE INTO t USING (VALUES (2)) v(i) ON id = i WHEN MATCHED THEN UPDATE SET s.b.x = i * 10"]);
    assert_eq!(rows(&db, "SELECT (s).b FROM t"), ["(1,3.00)", "(20,)"]);
    assert_eq!(error(&db, "UPDATE t SET s.q = 1"), "42703 cannot assign to field \"q\" of column \"s\" because there is no such column in data type seg");
    assert_eq!(error(&db, "UPDATE t SET id.q = 1"), "42804 cannot assign to field \"q\" of column \"id\" because its type integer is not a composite type");
    assert_eq!(error(&db, "UPDATE t SET s.a = DEFAULT"), "0A000 cannot set a subfield to DEFAULT");
}

/// `INSERT INTO t (kolumna.pole)`: podane części składają się w jedną wartość, reszta pól jest pusta.
#[test]
fn parts_of_a_column_are_inserted() {
    let db = db(PAIR);
    run(&db, &[
        "CREATE TABLE t (id int PRIMARY KEY, p pt DEFAULT '(8,8)', s seg, a int[], ps pt[])",
        "CREATE SEQUENCE sq",
        "CREATE VIEW v AS SELECT id, p AS q, (p).x AS px FROM t",
        "CREATE DOMAIN dp AS pt CHECK ((VALUE).x > 0)",
        "CREATE TABLE d (id int, p dp)",
        "CREATE FUNCTION add(n int) RETURNS void LANGUAGE sql AS 'INSERT INTO t (id, p.x, a[n]) VALUES (n, n, n)'",
    ]);
    for (sql, expected) in [
        ("INSERT INTO t (id, p.x) VALUES (1, 2) RETURNING *", "1|(2,)|NULL|NULL|NULL"),
        ("INSERT INTO t (id, p.y, p.x) VALUES (2, 2.266, '7'), (3, 1, NULL) RETURNING p", "(7,2.27) (,1.00)"),
        ("INSERT INTO t (id, s.a.x, s.b.y, s.a.y, s.tags[2]) VALUES (4, 1, 2, 3, 'z') RETURNING s", "(\"(1,3.00)\",\"(,2.00)\",[2:2]={z})"),
        ("INSERT INTO t (id, a[2], a[3], ps[1].x, ps[1].y) VALUES (5, 1, 2, 3, 4) RETURNING a, ps", "[2:3]={1,2}|{\"(3,4.00)\"}"),
        ("INSERT INTO t (id, p.x, a[1:2]) SELECT 6, '5', '{8,9}' RETURNING p, a", "(5,)|{8,9}"),
        ("INSERT INTO t (id, p.x) VALUES (1, 100) ON CONFLICT (id) DO UPDATE SET p.y = (excluded.p).x RETURNING p", "(2,100.00)"),
        // każde wyrażenie liczy się raz, także gdy części jest kilka
        ("INSERT INTO t (id, s.a.x, s.a.y, s.b.x) VALUES (10, nextval('sq'), nextval('sq'), nextval('sq')) RETURNING s", "(\"(1,2.00)\",\"(3,)\",)"),
        ("UPDATE t SET s.a.x = nextval('sq'), s.a.y = nextval('sq'), s.b.x = nextval('sq') WHERE id = 10 RETURNING s", "(\"(4,5.00)\",\"(6,)\",)"),
        ("INSERT INTO v (id, q.x, q.y) VALUES (30, 1, 2) RETURNING *", "30|(1,2.00)|1"),
        ("INSERT INTO d (id, p.y, p.x) VALUES (1, 1, 5) RETURNING p", "(5,1.00)"),
        ("INSERT INTO t (id, p.x) VALUES (50, (SELECT max(id) FROM t)) RETURNING p", "(30,)"),
        ("WITH n AS (INSERT INTO t (id, p.x) VALUES (51, 1) RETURNING p) SELECT * FROM n", "(1,)"),
    ] {
        let sql_rows = if sql.starts_with("WITH") { db.query(sql, &[]).unwrap().map(|r| text(&r.unwrap()[0])).collect() } else { rows(&db, sql) };
        assert_eq!(sql_rows.join(" "), expected, "{sql}");
    }
    run(&db, &[
        "MERGE INTO t USING (VALUES (20, 5)) v(i, q) ON t.id = v.i WHEN NOT MATCHED THEN INSERT (id, p.x, p.y) VALUES (v.i, v.q, v.q + 1)",
        "DO $$ BEGIN PERFORM add(40); END $$",
    ]);
    assert_eq!(rows(&db, "SELECT p, a FROM t WHERE id IN (20, 40) ORDER BY id"), ["(5,6.00)|NULL", "(40,)|[40:40]={40}"]);
    for (sql, expected) in [
        ("INSERT INTO t (id, p, p.x) VALUES (9, NULL, 6)", "42701 column \"p\" specified more than once"),
        ("INSERT INTO t (id, p.x, p) VALUES (9, 6, NULL)", "42701 column \"p\" specified more than once"),
        ("INSERT INTO t (id, p.z) VALUES (9, 6)", "42703 cannot assign to field \"z\" of column \"p\" because there is no such column in data type pt"),
        ("INSERT INTO t (id.z) VALUES (9)", "42804 cannot assign to field \"z\" of column \"id\" because its type integer is not a composite type"),
        ("INSERT INTO t (id, p.x) VALUES (9, DEFAULT)", "0A000 cannot set a subfield to DEFAULT"),
        ("INSERT INTO t (id, a[1]) VALUES (9, 1), (10, DEFAULT)", "0A000 cannot set an array element to DEFAULT"),
        ("INSERT INTO t (id, p.x, p.y) VALUES (9, 1)", "42601 INSERT has more target columns than expressions"),
        ("INSERT INTO t (id, p.x) VALUES (9, 1, 2)", "42601 INSERT has more expressions than target columns"),
        ("INSERT INTO t (id, p.x) VALUES (9, 'abc')", "22P02 invalid input syntax for type integer: \"abc\""),
        ("INSERT INTO d (id, p.x) VALUES (1, -1)", "23514 value for domain dp violates check constraint \"dp_check\""),
        ("INSERT INTO v (id, px, q.x) VALUES (9, 1, 1)", "0A000 cannot insert into column \"px\" of view \"v\""),
    ] {
        let e = error(&db, sql);
        assert!(e.starts_with(expected), "{sql}: {e}");
    }
    // ta sama instrukcja z parametrami, wiele razy (pamięć planów)
    for i in 100..110 {
        db.execute("INSERT INTO t (id, p.x, p.y) VALUES ($1, $2, $3)", &[Value::Integer(i), Value::Integer(i * 2), Value::Null]).unwrap();
    }
    assert_eq!(rows(&db, "SELECT count(*), sum((p).x) FROM t WHERE id >= 100"), ["10|2090"]);
    db.check_integrity().unwrap();
}

#[test]
fn null_tests_look_at_the_fields() {
    let db = db(PAIR);
    run(&db, &["CREATE TABLE t (id int PRIMARY KEY, p pt)", "INSERT INTO t VALUES (1, NULL), (2, ROW(NULL, NULL)), (3, ROW(1, NULL)), (4, ROW(1, 2))"]);
    for index in ["", "CREATE INDEX i ON t (p)", "CREATE INDEX j ON t (id) WHERE p IS NOT NULL"] {
        if !index.is_empty() {
            run(&db, &[index]);
        }
        assert_eq!(rows(&db, "SELECT id FROM t WHERE p IS NULL"), ["1", "2"]);
        assert_eq!(rows(&db, "SELECT id FROM t WHERE p IS NOT NULL"), ["4"]);
        assert_eq!(rows(&db, "SELECT id FROM t WHERE p IS DISTINCT FROM NULL ORDER BY 1"), ["2", "3", "4"]);
        assert_eq!(rows(&db, "SELECT id FROM t WHERE p = ROW(1, 2)::pt"), ["4"]);
        assert!(error(&db, "SELECT id FROM t WHERE p = ROW(1, 2)").starts_with("42804 cannot compare dissimilar column types numeric and integer"));
    }
    assert_eq!(rows(&db, "SELECT count(p), count(DISTINCT p) FROM t"), ["3|3"]);
    // pole, które samo jest wierszem, liczy się jako całość
    assert_eq!(rows(&db, "SELECT ROW(p) IS NULL, ROW(p) IS NOT NULL FROM t WHERE id < 3"), ["true|false", "false|true"]);
}

#[test]
fn keys_and_order() {
    let db = db(PAIR);
    run(&db, &["CREATE TABLE k (p pt PRIMARY KEY, n int)", "INSERT INTO k VALUES (ROW(2, 1), 1), (ROW(1, 9), 2), (ROW(1, NULL), 3), (ROW(-5, 0), 4)"]);
    assert_eq!(rows(&db, "SELECT p, n FROM k ORDER BY p"), ["(-5,0.00)|4", "(1,9.00)|2", "(1,)|3", "(2,1.00)|1"]);
    assert_eq!(rows(&db, "SELECT n FROM k WHERE p > ROW(1, 9)::pt ORDER BY p DESC"), ["1", "3"]);
    assert_eq!(error(&db, "INSERT INTO k VALUES ('(1,9)', 0)"), "23505 duplicate key value violates unique constraint \"k_pkey\" / Key (p)=((1,9.00)) already exists.");
    assert_eq!(rows(&db, "SELECT max(p), min(p) FROM k"), ["(2,1.00)|(-5,0.00)"]);
    run(&db, &["CREATE TYPE j AS (a json)", "CREATE TABLE jt (v j)"]);
    assert!(error(&db, "SELECT v FROM jt ORDER BY v").starts_with("42883"));
    db.check_integrity().unwrap();
}

#[test]
fn domains_inside_are_checked() {
    let db = db(&["CREATE DOMAIN pos AS int CHECK (VALUE > 0)", "CREATE TYPE dd AS (p pos, q text)", "CREATE TYPE deep AS (l dd[], o dd)", "CREATE TABLE d (id int, v dd, w deep)"]);
    let failed = "23514 value for domain pos violates check constraint \"pos_check\"";
    for sql in [
        "INSERT INTO d VALUES (1, ROW(-1, 'a'))",
        "INSERT INTO d VALUES (1, '(-1,a)')",
        "SELECT ROW(-1, 'a')::dd",
        "INSERT INTO d (w) VALUES (ROW(ARRAY[ROW(1, 'a'), ROW(0, 'b')]::dd[], NULL))",
        "INSERT INTO d (w) VALUES (ROW(NULL, ROW(-3, '')))",
        "SELECT jsonb_populate_record(NULL::deep, '{\"o\": {\"p\": -4}}')",
    ] {
        assert_eq!(error(&db, sql), failed, "{sql}");
    }
    run(&db, &["INSERT INTO d VALUES (1, ROW(1, 'a'))"]);
    assert_eq!(error(&db, "UPDATE d SET v.p = 0"), failed);
    assert_eq!(error(&db, "ALTER DOMAIN pos ADD CHECK (VALUE < 9)"), "0A000 cannot alter type \"pos\" because column \"d.v\" uses it");
    run(&db, &["CREATE DOMAIN dct AS dd CHECK ((VALUE).q <> '')", "CREATE TABLE dt (d dct)", "INSERT INTO dt VALUES ('(3,k)')"]);
    assert!(error(&db, "UPDATE dt SET d.q = ''").starts_with("23514 value for domain dct"));
}

#[test]
fn attributes_change_without_rewriting_rows() {
    let db = db(PAIR);
    run(&db, &[
        "CREATE TABLE t (id int PRIMARY KEY, p pt, CHECK ((p).x > 0))",
        "CREATE INDEX ty ON t (((p).y))",
        "CREATE INDEX tp ON t (p)",
        "CREATE VIEW v AS SELECT id, (p).x, x.x AS other FROM t, (SELECT 5 AS x) x",
        "INSERT INTO t VALUES (1, ROW(1, 2)), (2, NULL)",
        "ALTER TYPE pt RENAME ATTRIBUTE x TO \"X 1\"",
    ]);
    assert_eq!(rows(&db, "SELECT * FROM v"), ["1|1|5", "2|NULL|5"]);
    assert_eq!(rows(&db, "SELECT view_definition FROM information_schema.views"), ["SELECT t.id, (t.p).\"X 1\" AS x, x.x AS other FROM public.t, (SELECT 5 AS x) x"]);
    assert!(error(&db, "UPDATE t SET p.\"X 1\" = 0").starts_with("23514"));
    run(&db, &["ALTER TYPE pt ADD ATTRIBUTE z text, ADD ATTRIBUTE w int"]);
    assert_eq!(rows(&db, "SELECT p FROM t WHERE p = ROW(1, 2, NULL, NULL)::pt"), ["(1,2.00,,)"]);
    assert_eq!(error(&db, "ALTER TYPE pt DROP ATTRIBUTE y"), "2BP01 cannot alter type pt because other objects depend on it / table t: column \"y\" not found in data type pt");
    run(&db, &["DROP INDEX ty", "UPDATE t SET p.z = 'q'", "ALTER TYPE pt DROP ATTRIBUTE y, DROP ATTRIBUTE IF EXISTS nope"]);
    assert_eq!(rows(&db, "SELECT p FROM t WHERE p >= ROW(1, NULL, NULL)::pt"), ["(,q,)"]);
    // usunięty numer nie wraca: stare wartości `y` nie pokażą się w nowym atrybucie o tej nazwie
    run(&db, &["ALTER TYPE pt ADD ATTRIBUTE y int"]);
    assert_eq!(rows(&db, "SELECT p FROM t"), ["(1,q,,)", "(,q,,)"]);
    assert_eq!(error(&db, "ALTER TYPE pt ALTER ATTRIBUTE y TYPE bigint"), "0A000 cannot alter type \"pt\" because column \"t.p\" uses it");
    assert_eq!(error(&db, "ALTER TYPE pt ADD ATTRIBUTE me pt[]"), "42P16 composite type pt cannot be made a member of itself");
    assert_eq!(error(&db, "ALTER TYPE pt ADD ATTRIBUTE me seg"), "42P16 composite type pt cannot be made a member of itself");
    assert_eq!(error(&db, "DROP TYPE pt"), "2BP01 cannot drop type pt because other objects depend on it");
    db.check_integrity().unwrap();
    run(&db, &["DROP TYPE pt CASCADE"]);
    assert_eq!(rows(&db, "SELECT * FROM t"), ["1", "2"]);
    assert_eq!(rows(&db, "SELECT '(x)'::text, ROW('{a}')::seg"), ["(x)|({a})"]);
    db.check_integrity().unwrap();
}

#[test]
fn functions_take_and_return_them() {
    let db = db(PAIR);
    run(&db, &[
        "CREATE FUNCTION mk(a int, b numeric) RETURNS pt LANGUAGE sql AS 'SELECT a, b'",
        "CREATE FUNCTION total(p pt) RETURNS numeric LANGUAGE sql AS 'SELECT p.x + (p).y'",
        "CREATE FUNCTION bump(p pt) RETURNS pt LANGUAGE plpgsql AS $$ DECLARE r pt; q pt := ROW(7, 8); BEGIN r := p; r.x := r.x + q.x; p.y := 0; r.y := p.y; RETURN r; END $$",
        "CREATE FUNCTION many() RETURNS SETOF pt LANGUAGE plpgsql AS $$ DECLARE r pt; BEGIN FOR i IN 1..2 LOOP r.x := i; RETURN NEXT r; END LOOP; RETURN QUERY SELECT 5, 5.5::numeric(6,2); END $$",
    ]);
    run(&db, &["CREATE FUNCTION bad() RETURNS pt LANGUAGE plpgsql AS $$ DECLARE r pt; BEGIN r := '(1,2)'; RETURN r; END $$"]);
    assert_eq!(error(&db, "SELECT bad()"), "42804 cannot assign non-composite value to a record variable");
    assert_eq!(rows(&db, "SELECT mk(1, 2), (mk(3, 4)).y, total(ROW(1, 2)), total('(3,4)'), bump(mk(1, 1))"), ["(1,2.00)|4.00|3.00|7.00|(8,0.00)"]);
    assert_eq!(rows(&db, "SELECT * FROM mk(5, 6)"), ["5|6.00"]);
    assert_eq!(rows(&db, "SELECT many()"), ["(1,)", "(2,)", "(5,5.50)"]);
    assert_eq!(rows(&db, "SELECT y, x FROM many() WHERE x > 1"), ["NULL|2", "5.50|5"]);
    run(&db, &["ALTER TYPE pt RENAME TO point2", "CREATE SCHEMA s", "ALTER TYPE point2 SET SCHEMA s"]);
    assert_eq!(rows(&db, "SELECT mk(1, 2), total(ROW(1, 2))"), ["(1,2.00)|3.00"]);
    assert_eq!(error(&db, "DROP TYPE s.point2").split(" / ").next().unwrap(), "2BP01 cannot drop type s.point2 because other objects depend on it");
    run(&db, &["DROP TYPE s.point2 CASCADE"]);
    assert!(error(&db, "SELECT mk(1, 2)").starts_with("42883"));
}

#[test]
fn definitions_are_checked() {
    let db = db(&["CREATE TABLE t (a int)", "CREATE TYPE none AS ()"]);
    assert_eq!(rows(&db, "SELECT ROW()::none"), ["()"]);
    for (sql, want) in [
        ("CREATE TYPE bad AS (a int, a int)", "42701 column \"a\" specified more than once"),
        ("CREATE TYPE bad AS (a record)", "42P16 a column cannot have pseudo-type record"),
        ("CREATE TYPE bad AS (a nosuch)", "42704 type \"nosuch\" does not exist"),
        ("CREATE TYPE none AS (a int)", "42710 type \"none\" already exists"),
        ("CREATE TYPE bad AS (a int COLLATE \"C\")", "42804 collations are not supported by type integer"),
        ("ALTER TYPE none ADD VALUE 'x'", "42809 \"none\" is not an enum"),
        ("ALTER TYPE none DROP ATTRIBUTE q", "42703 column \"q\" of relation \"none\" does not exist"),
        ("ALTER TYPE none RENAME ATTRIBUTE q TO r", "42703 column \"q\" does not exist"),
        ("SELECT CASE WHEN true THEN ROW()::none ELSE ROW(1) END", "42804 CASE types none and record cannot be matched"),
    ] {
        assert_eq!(error(&db, sql), want, "{sql}");
    }
    run(&db, &["COMMENT ON TYPE none IS 'n'", "ALTER TYPE none ADD ATTRIBUTE a int", "COMMENT ON COLUMN none.a IS 'first'"]);
    assert_eq!(rows(&db, "SELECT udt_name, attribute_name, data_type FROM information_schema.attributes"), ["none|a|integer"]);
    assert_eq!(rows(&db, "SELECT user_defined_type_name, user_defined_type_category FROM information_schema.user_defined_types"), ["none|STRUCTURED"]);
}

#[test]
fn values_as_parameters() {
    let db = db(PAIR);
    run(&db, &["CREATE TABLE t (id int PRIMARY KEY, p pt, ps pt[])", "INSERT INTO t VALUES (1, ROW(1, 2), ARRAY[ROW(3, 4)::pt])"]);
    let read = || db.query("SELECT p, ps FROM t WHERE id = 1", &[]).unwrap().next().unwrap().unwrap().values().to_vec();
    let old = read();
    let insert = "INSERT INTO t SELECT 1 + count(*), $1, $2 FROM t";
    assert_eq!(db.execute(insert, &old).unwrap(), 1);
    assert_eq!(rows(&db, "SELECT * FROM t WHERE id = 2"), ["2|(1,2.00)|{\"(3,4.00)\"}"]);
    let find = |p: &Value| db.query("SELECT id FROM t WHERE p = $1", std::slice::from_ref(p)).map(|r| r.count());
    assert_eq!(find(&old[0]).unwrap(), 2);
    run(&db, &["ALTER TYPE pt ADD ATTRIBUTE z int"]);
    for bad in [db.execute(insert, &old).map(drop), find(&old[0]).map(drop), find(&old[1]).map(drop)] {
        assert_eq!(bad.unwrap_err().sqlstate(), "0A000");
    }
    let new = read();
    assert_eq!(db.execute(insert, &new).unwrap(), 1);
    assert_eq!(find(&new[0]).unwrap(), 3);
    db.check_integrity().unwrap();
}

#[test]
fn nesting_is_limited() {
    let db = db(&["CREATE TYPE t1 AS (a int)", "CREATE TYPE w0 AS (a int, b int)"]);
    for i in 2..=24 {
        run(&db, &[&format!("CREATE TYPE t{i} AS (a t{}[])", i - 1)]);
    }
    assert_eq!(error(&db, "CREATE TYPE t25 AS (a t24)"), "54001 type \"t25\" is nested too deeply (maximum 24 levels)");
    run(&db, &["CREATE TYPE one AS (a int)"]);
    assert!(error(&db, "ALTER TYPE t1 ADD ATTRIBUTE b one").starts_with("54001"));
    for i in 1..=7 {
        run(&db, &[&format!("CREATE TYPE w{i} AS (a w{0}, b w{0}, c w{0})", i - 1)]);
    }
    assert!(error(&db, "CREATE TYPE w8 AS (a w7, b w7, c w7)").starts_with("54011"));
    run(&db, &["CREATE TABLE t (v t24, w w7)", "INSERT INTO t VALUES (NULL, NULL)", "UPDATE t SET w.a.b.c = NULL"]);
    db.check_integrity().unwrap();
}

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// Tabela z typem złożonym i ta sama tabela z osobnymi kolumnami mają dawać te same wyniki, także po zmianach atrybutów.
#[test]
fn a_composite_column_matches_plain_columns() {
    let env = |name: &str| std::env::var(name).ok().map(|v| v.parse::<u64>().expect("a number"));
    let first = env("JADEITE_COMPOSITE_SEED").unwrap_or(1);
    let rounds = env("JADEITE_COMPOSITE_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 15 } else { 80 });
    for seed in first..first + rounds {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let db = db(&[
            "CREATE TYPE mood AS ENUM ('b', 'a', 'c')",
            "CREATE TYPE c AS (k int, s text, m mood)",
            "CREATE TABLE one (id int PRIMARY KEY, c c)",
            "CREATE TABLE two (id int PRIMARY KEY, k int, s text, m mood)",
        ]);
        let mut fields: Vec<(String, &str)> = vec![("k".into(), "int"), ("s".into(), "text"), ("m".into(), "mood")];
        let mut added = 0;
        for step in 0..60 {
            let ctx = format!("seed {seed}, step {step}");
            let value = |rng: &mut Rng, ty: &str| match ty {
                _ if rng.next(4) == 0 => "NULL".to_string(),
                "int" => (rng.next(5) as i64 - 2).to_string(),
                "mood" => format!("'{}'", ["a", "b", "c"][rng.next(3)]),
                _ => format!("'{}'", ["", "a", "a b", "(,)", "\"\\", "ż"][rng.next(6)]),
            };
            let id = rng.next(12);
            match rng.next(12) {
                0..=3 => {
                    let v: Vec<String> = fields.iter().map(|f| value(&mut rng, f.1)).collect();
                    let v = v.join(", ");
                    let comma = if v.is_empty() { "" } else { ", " };
                    let a = try_rows(&db, &format!("INSERT INTO one VALUES ({id}, ROW({v})::c)")).map_err(|e| e.sqlstate().to_string());
                    let b = try_rows(&db, &format!("INSERT INTO two VALUES ({id}{comma}{v})")).map_err(|e| e.sqlstate().to_string());
                    assert_eq!(a, b, "{ctx}");
                }
                4..=6 if !fields.is_empty() => {
                    let (f, ty) = fields[rng.next(fields.len())].clone();
                    let v = value(&mut rng, ty);
                    let one = rows(&db, &format!("UPDATE one SET c.{f} = {v} WHERE id < {id}"));
                    assert_eq!(one, rows(&db, &format!("UPDATE two SET {f} = {v} WHERE id < {id}")), "{ctx}");
                }
                7 => assert_eq!(rows(&db, &format!("DELETE FROM one WHERE id = {id}")), rows(&db, &format!("DELETE FROM two WHERE id = {id}")), "{ctx}"),
                8 if fields.len() < 6 => {
                    added += 1;
                    let ty = ["int", "text", "mood"][rng.next(3)];
                    run(&db, &[&format!("ALTER TYPE c ADD ATTRIBUTE n{added} {ty}"), &format!("ALTER TABLE two ADD n{added} {ty}")]);
                    fields.push((format!("n{added}"), ty));
                }
                9 if fields.len() > 1 => {
                    let f = fields.remove(rng.next(fields.len())).0;
                    run(&db, &[&format!("ALTER TYPE c DROP ATTRIBUTE {f}"), &format!("ALTER TABLE two DROP {f}")]);
                }
                10 => run(&db, &[["DROP INDEX IF EXISTS i", "CREATE INDEX IF NOT EXISTS i ON one (c)", "CREATE INDEX IF NOT EXISTS i ON one (c DESC, id)"][rng.next(3)]]),
                _ => {
                    added += 1;
                    run(&db, &[&format!("ALTER TYPE mood ADD VALUE 'v{added}' BEFORE 'a'")]);
                }
            }
            if step % 5 != 0 {
                continue;
            }
            db.check_integrity().unwrap_or_else(|e| panic!("{ctx}: {e}"));
            let names: Vec<&str> = fields.iter().map(|f| f.0.as_str()).collect();
            let list = names.join(", ");
            assert_eq!(rows(&db, "SELECT id, (c).* FROM one ORDER BY id"), rows(&db, "SELECT * FROM two ORDER BY id"), "{ctx}");
            assert_eq!(rows(&db, "SELECT c, id FROM one ORDER BY c, id"), rows(&db, &format!("SELECT ROW({list})::c, id FROM two ORDER BY {list}, id")), "{ctx}");
            for other in rows(&db, "SELECT id FROM two ORDER BY id LIMIT 3") {
                let one = format!("SELECT id FROM one WHERE c >= (SELECT ROW({list})::c FROM two WHERE id = {other}) ORDER BY id");
                let two = format!("SELECT id FROM two WHERE ROW({list})::c >= (SELECT ROW({list})::c FROM two WHERE id = {other}) ORDER BY id");
                assert_eq!(rows(&db, &one), rows(&db, &two), "{ctx}");
            }
            let null = names.iter().map(|n| format!("{n} IS NULL")).collect::<Vec<_>>().join(" AND ");
            assert_eq!(rows(&db, "SELECT id FROM one WHERE c IS NULL"), rows(&db, &format!("SELECT id FROM two WHERE {null}")), "{ctx}");
        }
    }
}

fn fixture() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format28_composites.jdt")
}

/// Tworzy plik formatu 28 z typami złożonymi (uruchamiać ręcznie).
#[test]
#[ignore]
fn write_format28_composites() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    run(&db, &[
        "CREATE DOMAIN pos AS int CHECK (VALUE > 0)",
        "CREATE TYPE place AS (street text COLLATE \"pl-x-icu\", no pos, gone int)",
        "CREATE TYPE trip AS (a place, b place[])",
        "CREATE TABLE t (id int PRIMARY KEY, p place UNIQUE, r trip)",
        "INSERT INTO t VALUES (1, ROW('Żabia', 5, 1), ROW(ROW('Ąa', 1, 2), ARRAY[ROW('x', 2, 3)::place])), (2, ROW('Ala', NULL, 9), NULL)",
        "ALTER TYPE place DROP ATTRIBUTE gone",
        "ALTER TYPE place ADD ATTRIBUTE zip varchar(6)",
        "UPDATE t SET p.zip = '00-1' WHERE id = 1",
        "COMMENT ON COLUMN place.no IS 'number'",
        "CREATE FUNCTION home() RETURNS place LANGUAGE sql AS $$ SELECT 'Dom', 1::pos, NULL::varchar $$",
    ]);
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format28_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-composite-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    for _ in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert_eq!(rows(&db, "SELECT id, p FROM t ORDER BY p"), ["2|(Ala,,)", "1|(Żabia,5,00-1)"]);
        assert_eq!(rows(&db, "SELECT r, home() FROM t WHERE p = ROW('Żabia', 5, '00-1')::place"), ["(\"(Ąa,1,)\",\"{\"\"(x,2,)\"\"}\")|(Dom,1,)"]);
        assert!(error(&db, "UPDATE t SET p.no = -1").starts_with("23514"));
        run(&db, &["UPDATE t SET p.no = 5 WHERE id = 1", "REINDEX TABLE t"]);
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

/// GIN na tablicy typów złożonych haszuje całe elementy, więc zmiana atrybutów musi go zbudować od nowa (błąd z 24b).
#[test]
fn attribute_changes_rebuild_gin_and_gist_indexes() {
    let db = db(&[
        "CREATE TYPE pt AS (x int, y int)",
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE TABLE t (id int PRIMARY KEY, list pt[], m mood, r int4range, EXCLUDE USING gist (m WITH =, r WITH &&))",
        "INSERT INTO t VALUES (1, ARRAY[ROW(1, 2)::pt], 'ok', '[1,5)'), (2, NULL, 'sad', '[1,5)')",
        "CREATE INDEX ON t USING gin (list)",
        "ALTER TYPE pt ADD ATTRIBUTE z int",
        "ALTER TYPE mood ADD VALUE 'fine' BEFORE 'ok'",
    ]);
    db.check_integrity().unwrap();
    run(&db, &["ALTER TYPE pt DROP ATTRIBUTE y"]);
    db.check_integrity().unwrap();
    assert!(error(&db, "INSERT INTO t VALUES (3, NULL, 'ok', '[4,6)')").starts_with("23P01 "));
}
