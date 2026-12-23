//! Testy kolumn generowanych (`GENERATED ALWAYS AS (...) STORED`, 0.10.0, 22d).

use jadeite::{Db, Error, Value};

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

fn rows(db: &Db, sql: &str) -> Vec<String> {
    let text = |v: &Value| if v.is_null() { "NULL".to_string() } else { v.to_string() };
    let rs = db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rs.map(|r| r.unwrap_or_else(|e| panic!("{sql}: {e}")).values().iter().map(text).collect::<Vec<_>>().join("|")).collect()
}

/// Kod, treść, szczegóły i podpowiedź błędu.
fn error(db: &Db, sql: &str) -> String {
    match db.execute(sql, &[]) {
        Err(Error::Sql(e)) => {
            let more = [&e.detail, &e.hint].into_iter().flatten().map(|s| format!(" / {s}")).collect::<String>();
            format!("{} {}{more}", e.code, e.message)
        }
        other => panic!("expected an SQL error for {sql}, got {other:?}"),
    }
}

#[test]
fn values_are_computed_on_every_write_path() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT GENERATED ALWAYS AS (a * 2) STORED, s TEXT DEFAULT 'x', u TEXT GENERATED ALWAYS AS (upper(s) || id) STORED)",
        "CREATE UNIQUE INDEX t_b ON t (b)",
        "CREATE INDEX t_u ON t (lower(u))",
    ]);
    assert_eq!(rows(&db, "INSERT INTO t (id, a) VALUES (1, 10), (2, NULL) RETURNING *"), ["1|10|20|x|X1", "2|NULL|NULL|x|X2"]);
    run(&db, &["INSERT INTO t VALUES (3, 30, DEFAULT, 'q', DEFAULT)", "INSERT INTO t (id, a, s) SELECT 4, 40, 'sel'"]);
    for i in 5..8 {
        db.execute("INSERT INTO t (id, a, s) VALUES ($1, $2, $3)", &[Value::Integer(i), Value::Integer(i * 10), Value::Text("p".into())]).unwrap();
    }
    assert_eq!(rows(&db, "SELECT b, u FROM t WHERE id >= 3 ORDER BY id"), ["60|Q3", "80|SEL4", "100|P5", "120|P6", "140|P7"]);
    assert_eq!(rows(&db, "UPDATE t SET a = 11 WHERE id = 1 RETURNING b, u"), ["22|X1"]);
    assert_eq!(rows(&db, "UPDATE t SET b = DEFAULT, id = 100 WHERE id = 1 RETURNING b, u"), ["22|X100"]);
    for i in 5..8 {
        assert_eq!(db.execute("UPDATE t SET a = $1 WHERE id = $2", &[Value::Integer(i * 100), Value::Integer(i)]).unwrap(), 1);
    }
    assert_eq!(rows(&db, "SELECT id FROM t WHERE b = 1200"), ["6"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE b = 120"), Vec::<String>::new());
    assert_eq!(rows(&db, "UPDATE t SET a = x.n FROM (SELECT 3 AS id, 33 AS n) x WHERE x.id = t.id RETURNING b"), ["66"]);
    // EXCLUDED ma już policzoną wartość, a konflikt może dotyczyć kolumny generowanej
    assert_eq!(
        rows(&db, "INSERT INTO t (id, a) VALUES (50, 33) ON CONFLICT (b) DO UPDATE SET a = EXCLUDED.b, s = 'ex' RETURNING id, a, b, u"),
        ["3|66|132|EX3"]
    );
    assert_eq!(error(&db, "INSERT INTO t (id, a) VALUES (51, 66)"), "23505 duplicate key value violates unique constraint \"t_b\" / Key (b)=(132) already exists.");
    assert_eq!(
        rows(&db, "MERGE INTO t USING (VALUES (4, 1), (60, 7)) x (id, n) ON t.id = x.id WHEN MATCHED THEN UPDATE SET a = x.n \
                   WHEN NOT MATCHED THEN INSERT (id, a) VALUES (x.id, x.n) RETURNING t.id, t.b, t.u"),
        ["4|2|SEL4", "60|14|X60"]
    );
    db.check_integrity().unwrap();
}

#[test]
fn only_default_may_be_written() {
    let db = db(&["CREATE TABLE t (a INT PRIMARY KEY, b INT GENERATED ALWAYS AS (a * 2) STORED)", "CREATE VIEW v AS SELECT * FROM t", "INSERT INTO t VALUES (1)"]);
    let insert = "428C9 cannot insert a non-DEFAULT value into column \"b\" / Column \"b\" is a generated column.";
    let update = "428C9 column \"b\" can only be updated to DEFAULT / Column \"b\" is a generated column.";
    for sql in [
        "INSERT INTO t VALUES (2, 4)",
        "INSERT INTO t VALUES (2, NULL)",
        "INSERT INTO t VALUES (2, DEFAULT), (3, 6)",
        "INSERT INTO t OVERRIDING SYSTEM VALUE VALUES (2, 4)",
        "INSERT INTO t SELECT 2, 4",
        "INSERT INTO v VALUES (2, 4)",
        "MERGE INTO t USING (SELECT 5 AS x) s ON a = x WHEN NOT MATCHED THEN INSERT VALUES (x, 10)",
    ] {
        assert_eq!(error(&db, sql), insert, "{sql}");
    }
    for sql in [
        "UPDATE t SET b = 2",
        "UPDATE v SET b = 2",
        "INSERT INTO t VALUES (1) ON CONFLICT (a) DO UPDATE SET b = 5",
        "MERGE INTO t USING (SELECT 1 AS x) s ON a = x WHEN MATCHED THEN UPDATE SET b = 1",
    ] {
        assert_eq!(error(&db, sql), update, "{sql}");
    }
    run(&db, &["INSERT INTO v VALUES (2, DEFAULT)", "UPDATE v SET a = 7 WHERE b = 4"]);
    assert_eq!(rows(&db, "SELECT * FROM v ORDER BY a"), ["1|2", "7|14"]);
}

#[test]
fn definitions_are_checked() {
    let db = db(&["CREATE FUNCTION vol(n int) RETURNS int LANGUAGE sql AS 'SELECT n'"]);
    let t = |c: &str| error(&db, &format!("CREATE TABLE t (a INT, {c})"));
    let start = |c: &str, want: &str| assert!(t(c).starts_with(want), "{c}: {}", t(c));
    let other = "42P17 cannot use generated column \"b\" in column generation expression / A generated column cannot reference another generated column.";
    assert_eq!(t("b INT GENERATED ALWAYS AS (a) STORED, c INT GENERATED ALWAYS AS (b) STORED"), other);
    assert_eq!(t("b INT GENERATED ALWAYS AS (b + 1) STORED"), other);
    assert_eq!(t("b INT DEFAULT 5 GENERATED ALWAYS AS (a) STORED"), "42601 both default and generation expression specified for column \"b\" of table \"t\"");
    assert_eq!(
        t("b INT GENERATED ALWAYS AS IDENTITY GENERATED ALWAYS AS (a) STORED"),
        "42601 both identity and generation expression specified for column \"b\" of table \"t\""
    );
    assert_eq!(
        t("b INT GENERATED ALWAYS AS (a) STORED GENERATED ALWAYS AS (a) STORED"),
        "42601 multiple generation clauses specified for column \"b\" of table \"t\""
    );
    start("b INT GENERATED BY DEFAULT AS (a) STORED", "42601 for a generated column, GENERATED ALWAYS must be specified");
    start("b DOUBLE PRECISION GENERATED ALWAYS AS (random()) STORED", "42P17 generation expression is not immutable");
    start("b INT GENERATED ALWAYS AS (vol(a)) STORED", "42P17 generation expression is not immutable");
    start("b TIMESTAMPTZ GENERATED ALWAYS AS (now()) STORED", "42P17 generation expression is not immutable");
    start("b DATE GENERATED ALWAYS AS (to_timestamp(a)::date) STORED", "42P17 generation expression is not immutable");
    start("b INT GENERATED ALWAYS AS ((SELECT a)) STORED", "0A000 cannot use subquery in column generation expression");
    start("b INT GENERATED ALWAYS AS (sum(a)) STORED", "42803 ");
    start("b INT GENERATED ALWAYS AS (row_number() OVER ()) STORED", "42P20 ");
    start("b INT GENERATED ALWAYS AS (generate_series(1, a)) STORED", "0A000 ");
    start("b INT GENERATED ALWAYS AS (nope) STORED", "42703 ");
    start("b BOOLEAN GENERATED ALWAYS AS (a) STORED", "42804 ");
    start("b INT GENERATED ALWAYS AS (a) VIRTUAL", "0A000 virtual generated columns are not supported yet / Add STORED after the expression.");
    start("b INT GENERATED ALWAYS AS (a)", "0A000 virtual generated columns are not supported yet / Add STORED after the expression.");
    run(&db, &["CREATE TABLE p (id INT PRIMARY KEY)"]);
    for (action, what) in [("ON UPDATE CASCADE", "UPDATE"), ("ON UPDATE SET NULL", "UPDATE"), ("ON DELETE SET NULL", "DELETE"), ("ON DELETE SET DEFAULT", "DELETE")] {
        assert_eq!(
            t(&format!("b INT GENERATED ALWAYS AS (a) STORED REFERENCES p {action}")),
            format!("42601 invalid ON {what} action for foreign key constraint containing generated column")
        );
    }
}

#[test]
fn constraints_and_foreign_keys_see_computed_values() {
    let db = db(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "INSERT INTO p VALUES (2), (4), (6)",
        "CREATE TABLE c (a INT, b INT GENERATED ALWAYS AS (a * 2) STORED REFERENCES p ON DELETE CASCADE, n INT NOT NULL GENERATED ALWAYS AS (nullif(a, 3)) STORED, CHECK (b <> 6))",
        "INSERT INTO c VALUES (1), (2)",
        // klucz główny z kolumny generowanej, wskazywany przez inną tabelę
        "CREATE TABLE k (a INT, b INT GENERATED ALWAYS AS (a + 100) STORED PRIMARY KEY)",
        "CREATE TABLE kc (r INT REFERENCES k ON UPDATE CASCADE, d INT GENERATED ALWAYS AS (r * 10) STORED)",
        "CREATE INDEX kc_d ON kc (d)",
        "INSERT INTO k VALUES (1), (2)",
        "INSERT INTO kc VALUES (101), (102)",
    ]);
    assert!(error(&db, "INSERT INTO c VALUES (5)").starts_with("23503 "));
    assert!(error(&db, "UPDATE c SET a = 9").starts_with("23503 "));
    assert!(error(&db, "INSERT INTO c VALUES (3)").starts_with("23502 null value in column \"n\""));
    run(&db, &["DELETE FROM p WHERE id = 2", "UPDATE k SET a = 5 WHERE a = 1"]);
    assert_eq!(rows(&db, "SELECT a, b FROM c"), ["2|4"]);
    assert_eq!(rows(&db, "SELECT r, d FROM kc ORDER BY r"), ["102|1020", "105|1050"]);
    assert_eq!(rows(&db, "SELECT r FROM kc WHERE d = 1050"), ["105"]);
    db.check_integrity().unwrap();
}

#[test]
fn triggers_see_null_before_and_the_value_after() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT GENERATED ALWAYS AS (a * 2) STORED)",
        "CREATE INDEX t_b ON t (b)",
        "CREATE TABLE log (seq SERIAL PRIMARY KEY, m TEXT)",
        "CREATE FUNCTION early() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO log (m) VALUES (''before '' || coalesce(NEW.b::text, ''null'')); NEW.a := NEW.a + 1; NEW.b := 999; RETURN NEW; END'",
        "CREATE FUNCTION late() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO log (m) VALUES (TG_NAME || '' '' || NEW.b); RETURN NULL; END'",
        "CREATE TRIGGER e BEFORE INSERT OR UPDATE ON t FOR EACH ROW EXECUTE FUNCTION early()",
        "CREATE TRIGGER l AFTER INSERT ON t FOR EACH ROW WHEN (NEW.b > 0) EXECUTE FUNCTION late()",
        "CREATE TRIGGER o AFTER UPDATE OF b ON t FOR EACH ROW EXECUTE FUNCTION late()",
    ]);
    assert_eq!(rows(&db, "INSERT INTO t VALUES (1, 10) RETURNING a, b"), ["11|22"]);
    assert_eq!(rows(&db, "UPDATE t SET a = 20 RETURNING a, b"), ["21|42"]);
    assert_eq!(rows(&db, "INSERT INTO t VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET a = EXCLUDED.b RETURNING a, b"), ["13|26"]);
    assert_eq!(rows(&db, "SELECT m FROM log ORDER BY seq"), ["before null", "l 22", "before null", "o 42", "before null", "before null", "o 26"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE b = 26"), ["1"]);
    let when = "42P17 BEFORE trigger's WHEN condition cannot reference NEW generated columns / Column \"b\" is a generated column.";
    assert_eq!(error(&db, "CREATE TRIGGER w BEFORE INSERT ON t FOR EACH ROW WHEN (NEW.b > 0) EXECUTE FUNCTION early()"), when);
    run(&db, &["CREATE TRIGGER w BEFORE UPDATE ON t FOR EACH ROW WHEN (OLD.b > 1000) EXECUTE FUNCTION early()"]);
    db.check_integrity().unwrap();
}

#[test]
fn alter_table() {
    let db = db(&["CREATE TABLE t (id INT PRIMARY KEY, a INT)", "INSERT INTO t VALUES (1, 1), (2, 2)", "CREATE VIEW v AS SELECT id FROM t"]);
    run(&db, &["ALTER TABLE t ADD COLUMN b INT GENERATED ALWAYS AS (a * 2) STORED NOT NULL CHECK (b > 0)", "CREATE INDEX t_b ON t (b)"]);
    assert_eq!(rows(&db, "SELECT * FROM t ORDER BY id"), ["1|1|2", "2|2|4"]);
    assert!(error(&db, "ALTER TABLE t ADD COLUMN z INT GENERATED ALWAYS AS (nullif(a, 2)) STORED NOT NULL").starts_with("23502 "));
    assert_eq!(
        error(&db, "ALTER TABLE t ALTER COLUMN b SET DEFAULT 1"),
        "42601 column \"b\" of relation \"t\" is a generated column / Use ALTER TABLE ... ALTER COLUMN ... SET EXPRESSION instead."
    );
    assert_eq!(
        error(&db, "ALTER TABLE t ALTER COLUMN b DROP DEFAULT"),
        "42601 column \"b\" of relation \"t\" is a generated column / Use ALTER TABLE ... ALTER COLUMN ... DROP EXPRESSION instead."
    );
    assert_eq!(
        error(&db, "ALTER TABLE t ALTER COLUMN a TYPE BIGINT"),
        "0A000 cannot alter type of a column used by a generated column / Column \"a\" is used by generated column \"b\"."
    );
    assert_eq!(
        error(&db, "ALTER TABLE t ALTER COLUMN b TYPE BIGINT USING b + 1"),
        "42611 cannot specify USING when altering type of generated column / Column \"b\" is a generated column."
    );
    assert_eq!(error(&db, "ALTER TABLE t ALTER COLUMN a DROP EXPRESSION"), "55000 column \"a\" of relation \"t\" is not a generated column");
    assert_eq!(error(&db, "ALTER TABLE t ALTER COLUMN a SET EXPRESSION AS (1)"), "55000 column \"a\" of relation \"t\" is not a generated column");
    run(&db, &[
        "ALTER TABLE t ALTER COLUMN a DROP EXPRESSION IF EXISTS",
        "ALTER TABLE t ALTER COLUMN b TYPE BIGINT",
        "ALTER TABLE t ALTER COLUMN b SET EXPRESSION AS (a * 3)",
        "ALTER TABLE t RENAME COLUMN a TO \"Base\"",
        "ALTER TABLE t RENAME TO tt",
        "INSERT INTO tt VALUES (3, 3)",
    ]);
    assert_eq!(rows(&db, "SELECT id FROM tt WHERE b = 9"), ["3"]);
    assert_eq!(
        rows(&db, "SELECT column_name, column_default, is_generated, generation_expression, data_type FROM information_schema.columns WHERE table_name = 'tt' ORDER BY ordinal_position"),
        ["id|NULL|NEVER|NULL|integer", "Base|NULL|NEVER|NULL|integer", "b|NULL|ALWAYS|\"Base\" * 3|bigint"]
    );
    assert_eq!(rows(&db, "SELECT column_name, dependent_column FROM information_schema.column_column_usage"), ["Base|b"]);
    assert_eq!(
        error(&db, "ALTER TABLE tt DROP COLUMN \"Base\""),
        "2BP01 cannot drop column Base of table tt because other objects depend on it / column b of table tt depends on column Base of table tt / Use DROP ... CASCADE to drop the dependent objects too."
    );
    db.check_integrity().unwrap();
    // po DROP EXPRESSION zostają policzone wartości
    run(&db, &["ALTER TABLE tt ALTER COLUMN b DROP EXPRESSION", "UPDATE tt SET b = 5, \"Base\" = 0 WHERE id = 1", "INSERT INTO tt VALUES (9, 9, 1)"]);
    assert_eq!(rows(&db, "SELECT * FROM tt ORDER BY id"), ["1|0|5", "2|2|6", "3|3|9", "9|9|1"]);
    run(&db, &["ALTER TABLE tt ADD COLUMN x INT GENERATED ALWAYS AS (\"Base\") STORED", "ALTER TABLE tt DROP COLUMN \"Base\" CASCADE"]);
    assert_eq!(rows(&db, "SELECT * FROM tt WHERE id < 3 ORDER BY id"), ["1|5", "2|6"]);
    db.check_integrity().unwrap();
}

#[test]
fn dependencies_drop_the_whole_column() {
    let db = db(&[
        "CREATE FUNCTION twice(n int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS 'BEGIN RETURN n * 2; END'",
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
        // kolumny zależne stoją przed podstawową, żeby sprawdzić przesuwanie numerów
        "CREATE TABLE t (g INT GENERATED ALWAYS AS (twice(a)) STORED, m TEXT GENERATED ALWAYS AS (CASE WHEN a > 1 THEN 'ok'::mood ELSE 'sad'::mood END::text) STORED, \
         h BOOLEAN GENERATED ALWAYS AS (s = 'X' COLLATE ci) STORED, k BOOLEAN GENERATED ALWAYS AS (e = 'ok') STORED, a INT, s TEXT, e mood)",
        "CREATE INDEX t_g ON t (g)",
        "INSERT INTO t (a, s, e) VALUES (1, 'x', 'ok'), (2, 'y', 'sad')",
        "CREATE VIEW v AS SELECT g FROM t",
    ]);
    assert_eq!(rows(&db, "SELECT * FROM t ORDER BY a"), ["2|sad|true|true|1|x|ok", "4|ok|false|false|2|y|sad"]);
    let e = error(&db, "DROP FUNCTION twice");
    assert!(e.starts_with("2BP01 ") && e.contains("column g of table t depends on function twice(integer)"), "{e}");
    assert!(error(&db, "DROP TYPE mood").starts_with("2BP01 "));
    assert!(error(&db, "DROP COLLATION ci").starts_with("2BP01 "));
    run(&db, &["DROP FUNCTION twice CASCADE", "DROP COLLATION ci CASCADE", "ALTER TYPE mood RENAME TO state", "INSERT INTO t (a, s, e) VALUES (3, 'z', 'ok')"]);
    assert_eq!(rows(&db, "SELECT * FROM t ORDER BY a"), ["sad|true|1|x|ok", "ok|false|2|y|sad", "ok|true|3|z|ok"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM information_schema.views"), ["0"]);
    run(&db, &["DROP TYPE state CASCADE"]);
    assert_eq!(rows(&db, "SELECT * FROM t ORDER BY a"), ["1|x", "2|y", "3|z"]);
    db.check_integrity().unwrap();
}

#[test]
fn survives_reopening() {
    let path = std::env::temp_dir().join(format!("jadeite-generated-{}.jdt", std::process::id()));
    let wal = format!("{}-wal", path.display());
    let remove = || [path.to_str().unwrap(), &wal].iter().for_each(|p| drop(std::fs::remove_file(p)));
    remove();
    {
        let db = Db::open(&path).unwrap();
        run(&db, &[
            "CREATE SCHEMA app",
            "CREATE TABLE app.doc (id INT PRIMARY KEY, body TEXT, v TSVECTOR GENERATED ALWAYS AS (to_tsvector('english', body)) STORED)",
            "CREATE INDEX doc_v ON app.doc USING gin (v)",
            "INSERT INTO app.doc VALUES (1, 'running cats'), (2, 'a dog')",
        ]);
    }
    let db = Db::open(&path).unwrap();
    run(&db, &["UPDATE app.doc SET body = 'cats and dogs' WHERE id = 2"]);
    assert_eq!(rows(&db, "SELECT id FROM app.doc WHERE v @@ to_tsquery('english', 'cat') ORDER BY id"), ["1", "2"]);
    db.check_integrity().unwrap();
    drop(db);
    remove();
}

/// Losowe zmiany wszystkimi drogami: kolumna generowana zawsze równa się wyrażeniu policzonemu od nowa, a indeks daje to co pełny skan.
#[test]
fn random_changes_keep_columns_in_step() {
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let mut next = move |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    for trigger in [false, true] {
        let db = db(&[
            "CREATE FUNCTION f(n int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT n % 7'",
            "CREATE TABLE p (id INT PRIMARY KEY)",
            "INSERT INTO p SELECT g FROM generate_series(0, 39) g",
            "CREATE TABLE t (g INT GENERATED ALWAYS AS (a * 3 + b) STORED, id INT PRIMARY KEY, a INT, b INT DEFAULT 1, r INT REFERENCES p ON UPDATE CASCADE ON DELETE SET NULL, \
             h INT GENERATED ALWAYS AS (coalesce(r, -1)) STORED, k INT GENERATED ALWAYS AS (f(a)) STORED)",
            "CREATE INDEX t_g ON t (g)",
            "CREATE INDEX t_h ON t (h) INCLUDE (k)",
            "CREATE INDEX t_k ON t ((k + h)) WHERE g > 20",
            "CREATE VIEW v AS SELECT * FROM t WHERE a < 1000",
        ]);
        if trigger {
            run(&db, &[
                "CREATE FUNCTION bump() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.b := NEW.b + 1; NEW.g := 0; RETURN NEW; END'",
                "CREATE TRIGGER bump BEFORE INSERT OR UPDATE ON t FOR EACH ROW EXECUTE FUNCTION bump()",
            ]);
        }
        for step in 0..600 {
            let (id, a, r) = (next(60), next(50), next(40));
            let sql = match next(11) {
                0 => format!("INSERT INTO t (id, a, r) VALUES ({id}, {a}, {r})"),
                1 => format!("INSERT INTO t (id, a) VALUES ({id}, {a}) ON CONFLICT (id) DO UPDATE SET a = EXCLUDED.g % 50"),
                2 => format!("UPDATE t SET a = {a} WHERE id = {id}"),
                3 => format!("UPDATE t SET b = b + 1, r = {r} WHERE g % 5 = {}", a % 5),
                4 => format!("UPDATE t SET id = id + 1000, a = a + 1 WHERE id = {id}"),
                5 => format!("UPDATE p SET id = id + 100 WHERE id = {r}"),
                6 => format!("DELETE FROM p WHERE id = {r}"),
                7 => format!("UPDATE v SET a = {a} WHERE k = {}", a % 7),
                8 => format!("MERGE INTO t USING (VALUES ({id}, {a}), ({}, 1)) x (i, n) ON id = i WHEN MATCHED AND n > 25 THEN DELETE WHEN MATCHED THEN UPDATE SET a = n WHEN NOT MATCHED THEN INSERT (id, a) VALUES (i, n)", id + 60),
                9 => format!("INSERT INTO p VALUES ({r}) ON CONFLICT DO NOTHING"),
                _ => format!("WITH u AS (UPDATE t SET a = a + 1 WHERE id = {id} RETURNING g) UPDATE t SET b = b + 1 WHERE id = {a}"),
            };
            if let Err(e) = db.execute(&sql, &[]) {
                assert!(["23505", "23503"].contains(&e.sqlstate()), "{sql}: {e}");
            }
            let bad = "SELECT * FROM t WHERE g IS DISTINCT FROM a * 3 + b OR h IS DISTINCT FROM coalesce(r, -1) OR k IS DISTINCT FROM a % 7";
            assert_eq!(rows(&db, bad), Vec::<String>::new(), "step {step}: {sql}");
            if step % 50 == 0 {
                db.check_integrity().unwrap();
                assert_eq!(rows(&db, &format!("SELECT id FROM t WHERE h = {r} ORDER BY id")), rows(&db, &format!("SELECT id FROM t WHERE h + 0 = {r} ORDER BY id")));
            }
        }
        db.check_integrity().unwrap();
    }
}

/// Tabela z innego schematu niż `search_path`: nazwy z wyrażenia mają znaczyć to samo co przy tworzeniu.
#[test]
fn names_do_not_depend_on_the_search_path() {
    let db = db(&[]);
    let s = db.session();
    for sql in [
        "CREATE SCHEMA app",
        "SET search_path = app",
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE FUNCTION twice(n int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT n * 2'",
        "CREATE TABLE t (a INT, b INT GENERATED ALWAYS AS (twice(a)) STORED, m mood GENERATED ALWAYS AS (CASE WHEN a > 1 THEN 'ok'::mood ELSE 'sad'::mood END) STORED)",
        "INSERT INTO t VALUES (1)",
        "SET search_path = public",
        "INSERT INTO app.t VALUES (2)",
        "UPDATE app.t SET a = 5 WHERE a = 1",
    ] {
        s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    assert_eq!(rows(&db, "SELECT * FROM app.t ORDER BY a"), ["2|4|ok", "5|10|ok"]);
}

/// To samo dla CHECK, DEFAULT, WHEN i domeny.
#[test]
fn other_stored_expressions_do_not_depend_on_the_search_path() {
    let db = db(&[]);
    let s = db.session();
    let run = |sql: &str| s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    for sql in [
        "CREATE SCHEMA app",
        "SET search_path = app",
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE SEQUENCE nr START 50",
        "CREATE FUNCTION twice(n int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT n * 2'",
        "CREATE DOMAIN even AS int DEFAULT twice(4) CHECK (twice(value) % 4 = 0)",
        "CREATE FUNCTION note() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.t := ''big''; RETURN NEW; END'",
        "CREATE TABLE t (a INT CHECK (twice(a) > 0), m mood DEFAULT 'ok'::mood, d INT DEFAULT twice(21), e even, n INT DEFAULT nextval('nr'), t TEXT DEFAULT current_schema())",
        "CREATE TRIGGER big BEFORE INSERT ON t FOR EACH ROW WHEN (twice(NEW.a) > 100) EXECUTE FUNCTION note()",
        "SET search_path = public",
        "CREATE FUNCTION twice(n int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT -1'",
        "INSERT INTO app.t (a) VALUES (1), (60)",
        "ALTER TABLE app.t ALTER COLUMN d SET DEFAULT app.twice(5), ADD COLUMN z INT DEFAULT app.twice(3), ADD CHECK (app.twice(d) > 0)",
        "INSERT INTO app.t (a, e) VALUES (2, 4)",
    ] {
        run(sql);
    }
    assert_eq!(rows(&db, "SELECT * FROM app.t ORDER BY n"), ["1|ok|42|8|50|public|6", "60|ok|42|8|51|big|6", "2|ok|10|4|52|public|6"]);
    assert_eq!(s.execute("INSERT INTO app.t (a, e) VALUES (2, 3)", &[]).unwrap_err().sqlstate(), "23514");
}
