//! Testy kolumn generowanych `VIRTUAL` (0.12.0, 24a): wartości nie ma w pliku, liczy ją dopiero odczyt.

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

#[test]
fn values_are_computed_on_read() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, a int, b int GENERATED ALWAYS AS (a * 2), s text, u text GENERATED ALWAYS AS (upper(s) || id) VIRTUAL)",
        "INSERT INTO t (id, a, s) VALUES (1, 10, 'x'), (2, NULL, 'y')",
        "INSERT INTO t VALUES (3, 30, DEFAULT, 'z', DEFAULT)",
    ]);
    assert_eq!(rows(&db, "SELECT * FROM t ORDER BY b NULLS FIRST"), ["2|NULL|NULL|y|Y2", "1|10|20|x|X1", "3|30|60|z|Z3"]);
    assert_eq!(rows(&db, "UPDATE t SET a = b + 1 WHERE b = 20 RETURNING b, old.b, new.b, old.u"), ["42|20|42|X1"]);
    assert_eq!(rows(&db, "SELECT sum(b), max(u) FROM t"), ["102|Z3"]);
    assert_eq!(rows(&db, "SELECT b, count(*) FROM t GROUP BY b HAVING b > 50"), ["60|1"]);
    assert_eq!(rows(&db, "SELECT (t).b, t FROM t WHERE id = 3"), ["60|(3,30,60,z,Z3)"]);
    assert_eq!(rows(&db, "SELECT (SELECT t.b + x.n FROM (VALUES (1)) x(n)) FROM t WHERE id = 1"), ["43"]);
    assert_eq!(rows(&db, "DELETE FROM t USING (VALUES (42)) x(n) WHERE b = n RETURNING b, old.b, new.b"), ["42|42|NULL"]);
    assert_eq!(
        rows(&db, "INSERT INTO t (id, a) VALUES (3, 7) ON CONFLICT (id) DO UPDATE SET a = excluded.b + t.b WHERE t.b = 60 RETURNING a, b, old.b"),
        ["74|148|60"]
    );
    assert_eq!(
        rows(&db, "MERGE INTO t USING (VALUES (3, 1), (9, 4)) x(i, n) ON id = i WHEN MATCHED AND b = 148 THEN UPDATE SET a = n + b \
                   WHEN NOT MATCHED THEN INSERT (id, a) VALUES (i, n) RETURNING id, b, old.b"),
        ["3|298|148", "9|8|NULL"]
    );
    db.check_integrity().unwrap();
}

#[test]
fn missing_rows_give_null_not_a_computed_value() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, a int, b int GENERATED ALWAYS AS (coalesce(a, 0)), one int GENERATED ALWAYS AS (1))",
        "INSERT INTO t VALUES (1, NULL), (2, 5)",
        "CREATE TABLE o (id int)",
        "INSERT INTO o VALUES (2), (3)",
        "CREATE VIEW v AS SELECT id, b AS vb, one FROM t",
    ]);
    assert_eq!(rows(&db, "SELECT o.id, t.b, t.one FROM o LEFT JOIN t USING (id) ORDER BY 1"), ["2|5|1", "3|NULL|NULL"]);
    assert_eq!(rows(&db, "SELECT o.id, v.vb, v.one FROM o LEFT JOIN v USING (id) ORDER BY 1"), ["2|5|1", "3|NULL|NULL"]);
    assert_eq!(rows(&db, "SELECT o.id FROM o LEFT JOIN t USING (id) WHERE t.one IS NULL"), ["3"]);
    assert_eq!(rows(&db, "SELECT t.id, t.one, o.id FROM t FULL JOIN o ON t.b = o.id + 3 ORDER BY 1, 3"), ["1|1|NULL", "2|1|2", "NULL|NULL|3"]);
    assert_eq!(rows(&db, "SELECT o.id, t FROM t RIGHT JOIN o USING (id) ORDER BY 1"), ["2|(2,5,5,1)", "3|NULL"]);
    assert_eq!(rows(&db, "SELECT o.id, (SELECT t.one) FROM o LEFT JOIN t USING (id) ORDER BY 1"), ["2|1", "3|NULL"]);
    assert_eq!(rows(&db, "INSERT INTO t VALUES (7) RETURNING old.one, new.one, old"), ["NULL|1|NULL"]);
}

#[test]
fn an_expression_that_fails_blocks_only_its_readers() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, a int, b int GENERATED ALWAYS AS (10 / a), c varchar(2) GENERATED ALWAYS AS (a::text))",
        "INSERT INTO t VALUES (1, 0), (2, 5), (3, 1000)",
    ]);
    assert_eq!(rows(&db, "SELECT id, a FROM t"), ["1|0", "2|5", "3|1000"]);
    assert_eq!(error(&db, "SELECT b FROM t"), "22012 division by zero");
    assert_eq!(error(&db, "SELECT c FROM t"), "22001 value too long for type character varying(2)");
    assert_eq!(rows(&db, "SELECT b FROM t WHERE id > 1"), ["2", "0"]);
    assert_eq!(rows(&db, "SELECT CASE WHEN a <> 0 THEN b END FROM t"), ["NULL", "2", "0"]);
    run(&db, &["UPDATE t SET a = 0 WHERE id = 2", "CREATE TABLE copy AS SELECT id, a FROM t", "DELETE FROM t WHERE id = 1", "VACUUM"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM t"), ["2"]);
    db.check_integrity().unwrap();
}

#[test]
fn definitions_are_checked() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, a int, b int GENERATED ALWAYS AS (a * 2))",
        "CREATE TABLE plain (id int PRIMARY KEY)",
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE DOMAIN pos AS int CHECK (VALUE > 0)",
        "CREATE FUNCTION f(int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT $1'",
    ]);
    for (sql, expected) in [
        ("CREATE TABLE e (a int, b int GENERATED ALWAYS AS (a) PRIMARY KEY)", "0A000 primary keys on virtual generated columns are not supported"),
        ("CREATE TABLE e (a int, b int GENERATED ALWAYS AS (a) UNIQUE)", "0A000 unique constraints on virtual generated columns are not supported"),
        ("CREATE TABLE e (a int, b int GENERATED ALWAYS AS (a) REFERENCES plain)", "0A000 foreign key constraints on virtual generated columns are not supported"),
        ("CREATE INDEX ON t (b)", "0A000 indexes on virtual generated columns are not supported"),
        ("CREATE INDEX ON t ((b + 1))", "0A000 indexes on virtual generated columns are not supported"),
        ("CREATE INDEX ON t (a) WHERE b > 1", "0A000 indexes on virtual generated columns are not supported"),
        ("CREATE INDEX ON t (a) INCLUDE (b)", "0A000 indexes on virtual generated columns are not supported"),
        ("CREATE TABLE e (a int, b mood GENERATED ALWAYS AS ('ok'))", "0A000 "),
        ("CREATE TABLE e (a int, b pos GENERATED ALWAYS AS (a))", "0A000 "),
        ("CREATE TABLE e (a mood, b text GENERATED ALWAYS AS (a::text))", "0A000 generation expression uses user-defined type"),
        ("CREATE TABLE e (a int, b int GENERATED ALWAYS AS (f(a)))", "0A000 generation expression uses user-defined function"),
        ("CREATE TABLE e (a int, b int GENERATED ALWAYS AS (b))", "42P17 cannot use generated column"),
        ("CREATE TABLE e (a int, b float GENERATED ALWAYS AS (random()))", "42P17 generation expression is not immutable"),
        ("ALTER TABLE t ALTER b DROP EXPRESSION", "0A000 ALTER TABLE / DROP EXPRESSION is not supported for virtual generated columns"),
        ("INSERT INTO t VALUES (1, 1, 1)", "428C9 cannot insert a non-DEFAULT value into column \"b\""),
        ("UPDATE t SET b = 1", "428C9 column \"b\" can only be updated to DEFAULT"),
    ] {
        let got = error(&db, sql);
        assert!(got.starts_with(expected), "{sql}: {got}");
    }
    db.check_integrity().unwrap();
}

#[test]
fn not_null_and_checks_see_the_value() {
    let db = db(&["CREATE TABLE t (id int PRIMARY KEY, a int, b int NOT NULL GENERATED ALWAYS AS (nullif(a, 3)) CHECK (b < 100), s int GENERATED ALWAYS AS (a) STORED)"]);
    run(&db, &["INSERT INTO t VALUES (1, 1)"]);
    let null = "23502 null value in column \"b\" of relation \"t\" violates not-null constraint / Failing row contains";
    assert_eq!(error(&db, "INSERT INTO t VALUES (2, 3)"), format!("{null} (2, 3, virtual, 3)."));
    assert_eq!(error(&db, "UPDATE t SET a = 3 WHERE id = 1"), format!("{null} (1, 3, virtual, 3)."));
    assert_eq!(error(&db, "INSERT INTO t VALUES (2, 100)"), "23514 new row for relation \"t\" violates check constraint \"t_b_check\" / Failing row contains (2, 100, virtual, 100).");
    // zmiana wyrażenia nie przepisuje tabeli, ale sprawdza wiersze
    assert_eq!(error(&db, "ALTER TABLE t ALTER b SET EXPRESSION AS (nullif(a, 1))"), "23502 column \"b\" of relation \"t\" contains null values");
    assert_eq!(error(&db, "ALTER TABLE t ALTER b SET EXPRESSION AS (a + 99)"), "23514 check constraint \"t_b_check\" of relation \"t\" is violated by some row");
    run(&db, &["ALTER TABLE t ALTER b SET EXPRESSION AS (a + 50)"]);
    assert_eq!(rows(&db, "SELECT * FROM t"), ["1|1|51|1"]);
    assert_eq!(error(&db, "ALTER TABLE t ADD d int NOT NULL GENERATED ALWAYS AS (nullif(a, 1))"), "23502 column \"d\" of relation \"t\" contains null values");
    run(&db, &["ALTER TABLE t ADD d int GENERATED ALWAYS AS (nullif(a, 1))"]);
    assert_eq!(error(&db, "ALTER TABLE t ALTER d SET NOT NULL"), "23502 column \"d\" of relation \"t\" contains null values");
    db.check_integrity().unwrap();
}

#[test]
fn a_later_function_does_not_take_over_a_built_in_call() {
    let db = db(&[
        "CREATE TABLE t (id int, a smallint, v int NOT NULL GENERATED ALWAYS AS (gcd(a, 6)))",
        "CREATE FUNCTION gcd(smallint, int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT 40'",
        "INSERT INTO t VALUES (1, 4)",
    ]);
    assert_eq!(rows(&db, "SELECT gcd(a, 6), v FROM t"), ["40|2"]);
    assert_eq!(rows(&db, "SELECT id, v FROM (VALUES (1), (3)) x(id) LEFT JOIN t USING (id) ORDER BY 1"), ["1|2", "3|NULL"]);
    run(&db, &["DROP FUNCTION gcd(smallint, int)"]);
}

#[test]
fn an_index_on_the_same_expression_is_used() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, s text, l text GENERATED ALWAYS AS (lower(s)))",
        "CREATE INDEX t_l ON t (lower(s))",
        "INSERT INTO t SELECT g, 'Name' || g FROM generate_series(1, 2000) g",
    ]);
    let plan = |sql: &str| rows(&db, &format!("EXPLAIN (COSTS OFF) {sql}")).join(" ");
    assert!(plan("SELECT * FROM t WHERE l = 'name77'").contains("t_l"));
    assert!(plan("SELECT * FROM t ORDER BY l LIMIT 5").contains("t_l"));
    assert!(plan("UPDATE t SET s = 'x' WHERE l = 'name77'").contains("t_l"));
    assert_eq!(rows(&db, "SELECT id FROM t WHERE l = 'name77'"), ["77"]);
}

#[test]
fn triggers_see_null_in_new_and_old() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, a int, b int GENERATED ALWAYS AS (coalesce(a, 0) + 1))",
        "CREATE TABLE log (n int GENERATED ALWAYS AS IDENTITY, m text)",
        "CREATE FUNCTION lg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log (m) VALUES (TG_NAME || coalesce(NEW.b::text, 'null') || NEW.a); RETURN NEW; END $$",
        "CREATE TRIGGER k AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION lg()",
        "CREATE TRIGGER w AFTER UPDATE ON t FOR EACH ROW WHEN (NEW.b > 10 AND OLD.b < 10) EXECUTE FUNCTION lg()",
        "CREATE TRIGGER o AFTER UPDATE OF b ON t FOR EACH ROW EXECUTE FUNCTION lg()",
        "INSERT INTO t VALUES (1, 5)",
        "UPDATE t SET a = 20",
        "UPDATE t SET id = 2",
    ]);
    assert_eq!(rows(&db, "SELECT m FROM log ORDER BY n"), ["knull5", "onull20", "wnull20"]);
    // po zmianie wiersza w wyzwalaczu BEFORE wartość liczy się z nowego wiersza
    run(&db, &[
        "CREATE FUNCTION up() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.a := 7; NEW.b := 999; RETURN NEW; END $$",
        "CREATE TRIGGER z BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION up()",
    ]);
    assert_eq!(rows(&db, "INSERT INTO t VALUES (3, 1) RETURNING b"), ["8"]);
    db.check_integrity().unwrap();
}

#[test]
fn views_pass_the_column_through() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, a int, b int GENERATED ALWAYS AS (coalesce(a, 0) * 2))",
        "CREATE VIEW v1 AS SELECT b AS bb, a, id, b + 1 AS more FROM t WHERE b < 100 WITH CHECK OPTION",
        "CREATE VIEW v2 AS SELECT id AS i, bb AS k, more, a FROM v1 WHERE bb >= 0",
    ]);
    assert_eq!(rows(&db, "INSERT INTO v2 (i, a, k) VALUES (1, 5, DEFAULT) RETURNING *, old.k, new.k, new.more"), ["1|10|11|5|NULL|10|11"]);
    assert_eq!(rows(&db, "UPDATE v2 SET a = k + 1 WHERE k = 10 RETURNING k, old.k, old.more"), ["22|10|11"]);
    assert_eq!(error(&db, "INSERT INTO v2 (i, a, k) VALUES (2, 5, 1)"), "428C9 cannot insert a non-DEFAULT value into column \"b\" / Column \"b\" is a generated column.");
    assert!(error(&db, "INSERT INTO v2 (i, a) VALUES (2, 500)").starts_with("44000 new row violates check option for view \"v1\""));
    assert_eq!(rows(&db, "DELETE FROM v2 WHERE k = 22 RETURNING *, new.k"), ["1|22|23|11|NULL"]);
}

#[test]
fn metadata_and_copies() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, a int, b int GENERATED ALWAYS AS (a * 2) VIRTUAL)",
        "CREATE TABLE l (LIKE t INCLUDING ALL)",
        "CREATE TABLE p (LIKE t)",
        "INSERT INTO l VALUES (1, 4)",
        "INSERT INTO p VALUES (1, 4, 5)",
    ]);
    assert_eq!(rows(&db, "SELECT is_generated, generation_expression FROM information_schema.columns WHERE table_name = 'l' AND column_name = 'b'"), ["ALWAYS|a * 2"]);
    assert_eq!(rows(&db, "SELECT * FROM l UNION ALL SELECT * FROM p"), ["1|4|8", "1|4|5"]);
    run(&db, &["ALTER TABLE l RENAME a TO z", "ALTER TABLE l ALTER b TYPE bigint", "COMMENT ON COLUMN l.b IS 'twice'"]);
    assert_eq!(rows(&db, "SELECT z, b, pg_typeof(b) FROM l"), ["4|8|bigint"]);
    assert!(error(&db, "ALTER TABLE l DROP COLUMN z").starts_with("2BP01"));
    run(&db, &["ALTER TABLE l DROP COLUMN z CASCADE"]);
    assert_eq!(rows(&db, "SELECT * FROM l"), ["1"]);
    db.check_integrity().unwrap();
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }
}

/// Losowe wyrażenie liczbowe nad kolumnami tabeli o aliasie `q`.
fn number(rng: &mut Rng, q: &str) -> String {
    match rng.below(5) {
        0 => format!("{q}.a"),
        1 | 2 => format!("{q}.g"),
        3 => format!("length({q}.h)"),
        _ => format!("coalesce({q}.g, {q}.id)"),
    }
}

fn condition(rng: &mut Rng, q: &str) -> String {
    let n = rng.below(9);
    match rng.below(6) {
        0 => format!("{q}.g = {n}"),
        1 => format!("{q}.g > {n} AND {q}.id < 9"),
        2 => format!("{q}.g IS NULL"),
        3 => format!("{q}.h = 'X{n}'"),
        4 => format!("{q}.id = {n}"),
        _ => format!("{} <> {n}", number(rng, q)),
    }
}

fn statement(rng: &mut Rng) -> String {
    let (id, a) = (rng.below(14), rng.pick(&["1", "2", "3", "4", "5", "6", "NULL", "0"]));
    let s = rng.pick(&["'x1'", "'x2'", "'x3'", "''", "NULL", "'b'"]);
    let end = rng.pick(&["", " RETURNING *", " RETURNING g, h, id", " RETURNING old.g, new.g, new.h", " RETURNING old, new"]);
    let (w, wx) = (condition(rng, "t"), condition(rng, "x"));
    match rng.below(9) {
        0..3 => format!("INSERT INTO t (id, a, s) VALUES ({id}, {a}, {s}), ({}, {id}, {s}){end}", id + 1),
        3 => format!("INSERT INTO t AS t (id, a, s) VALUES ({id}, {a}, {s}) ON CONFLICT (id) DO UPDATE SET a = excluded.g, s = t.h || 'e' WHERE {w}{end}"),
        4 => format!("UPDATE t SET a = {} % 8, s = lower(h) WHERE {w}{end}", number(rng, "t")),
        5 => {
            let end = if end == " RETURNING g, h, id" { " RETURNING t.g, x.h, t.id" } else { end };
            format!("UPDATE t SET a = x.g % 9 FROM t x WHERE t.id = x.id + 1 AND {wx}{end}")
        }
        6 => format!("DELETE FROM t WHERE {w} AND id % 3 = 0{end}"),
        7 => {
            let end = end.replace('*', "t.*").replace(", id", "");
            let end = if end.contains("RETURNING g") { " RETURNING t.g, t.h".to_string() } else { end };
            format!(
                "MERGE INTO t USING (SELECT id + 1 AS i, g AS n FROM t x WHERE {wx}) q ON t.id = q.i WHEN MATCHED AND {w} THEN UPDATE SET a = n % 7 \
                 WHEN MATCHED AND t.g = 5 THEN DELETE WHEN NOT MATCHED THEN INSERT (id, a) VALUES (i, n % 5) \
                 WHEN NOT MATCHED BY SOURCE AND t.g IS NULL THEN UPDATE SET a = 1{end}"
            )
        }
        _ => format!("UPDATE t SET id = id + 20, g = DEFAULT WHERE {w}{end}"),
    }
}

fn query(rng: &mut Rng) -> String {
    let (w, x, y) = (condition(rng, "x"), number(rng, "x"), number(rng, "y"));
    let join = rng.pick(&["JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN"]);
    match rng.below(9) {
        0 => format!("SELECT * FROM t x WHERE {w} ORDER BY id"),
        1 => format!("SELECT x.id, {x}, y.g, y.h, y FROM t x {join} t y ON x.g = y.id ORDER BY 1, y.id"),
        2 => format!("SELECT x.id, {x}, {y} FROM t x {join} (SELECT * FROM t WHERE g > 2) y ON x.id = {y} ORDER BY x.id, y.id"),
        3 => format!("SELECT x.g, count(*), max(x.h) FROM t x WHERE {w} GROUP BY x.g ORDER BY 1"),
        4 => format!("SELECT x.id, rank() OVER (ORDER BY {x}, x.id), sum(x.g) OVER (PARTITION BY x.h) FROM t x ORDER BY 1"),
        5 => format!("SELECT x.id FROM t x WHERE EXISTS (SELECT 1 FROM t y WHERE y.g = x.id AND {w}) ORDER BY 1"),
        6 => format!("SELECT x.id, l.v FROM t x LEFT JOIN LATERAL (SELECT y.g + x.g AS v FROM t y WHERE y.id = x.id + 1) l ON true WHERE {w} ORDER BY 1"),
        7 => format!("SELECT * FROM t x {join} t y USING (g) WHERE {w} ORDER BY x.id, y.id"),
        _ => format!("WITH c AS (SELECT DISTINCT g, h FROM t x WHERE {w}) SELECT * FROM c x {join} t y USING (h) ORDER BY y.id, x.g, h"),
    }
}

/// Te same instrukcje na tabeli z kolumnami STORED i VIRTUAL dają te same wiersze i kody błędów.
#[test]
fn virtual_columns_match_stored_ones() {
    let env = |name: &str, default: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
    let (rounds, seed) = (env("JADEITE_VIRTUAL_ROUNDS", 40), env("JADEITE_VIRTUAL_SEED", 1));
    for round in 0..rounds {
        let mut rng = Rng((seed + round).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let index = rng.pick(&["", "CREATE INDEX ON t ((coalesce(a, 1) + 1))", "CREATE INDEX ON t (upper(s))"]);
        let extra = rng.pick(&["", ", CHECK (g <> 4)", ", CHECK (h <> 'X3' OR a > 1)"]);
        let not_null = rng.pick(&["", " NOT NULL"]);
        let make = |kind: &str| {
            let db = db(&[&format!(
                "CREATE TABLE t (id int PRIMARY KEY, a int, g int GENERATED ALWAYS AS (coalesce(a, 1) + 1) {kind}, s text, h text{not_null} GENERATED ALWAYS AS (upper(s)) {kind}{extra})"
            )]);
            if !index.is_empty() {
                run(&db, &[index]);
            }
            db
        };
        let (stored, computed) = (make("STORED"), make("VIRTUAL"));
        for step in 0..60 {
            let sql = if rng.below(2) == 0 { statement(&mut rng) } else { query(&mut rng) };
            let result = |db: &Db| try_rows(db, &sql).map_err(|e| e.sqlstate().to_string());
            let (a, b) = (result(&stored), result(&computed));
            assert!(!matches!(&a, Err(e) if e.starts_with("42") || e.starts_with("0A") || e.starts_with("XX")), "round {round}: {sql}: {a:?}");
            assert_eq!(a, b, "round {round}, step {step}: {sql}");
        }
        assert_eq!(rows(&stored, "SELECT * FROM t"), rows(&computed, "SELECT * FROM t"), "round {round}");
        computed.check_integrity().unwrap();
    }
}

fn fixture() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format28.jdt")
}

/// Tworzy plik formatu 28 z kolumnami VIRTUAL (uruchamiać ręcznie).
#[test]
#[ignore]
fn write_format28_fixture() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    run(&db, &[
        "CREATE TABLE t (id int PRIMARY KEY, a int, b int NOT NULL GENERATED ALWAYS AS (a * 2) CHECK (b < 100), s int GENERATED ALWAYS AS (a + 1) STORED)",
        "CREATE INDEX t_twice ON t ((a * 2))",
        "CREATE VIEW v AS SELECT id, b FROM t",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
        "ALTER TABLE t ADD c text GENERATED ALWAYS AS ('#' || a) VIRTUAL",
    ]);
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format28_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-virtual-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    for round in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert_eq!(rows(&db, "SELECT * FROM t WHERE b = 40"), ["2|20|40|21|#20"]);
        assert_eq!(rows(&db, "SELECT b FROM v WHERE id = 1"), ["20"]);
        assert!(error(&db, "INSERT INTO t VALUES (9, 50)").starts_with("23514"));
        run(&db, &[&format!("INSERT INTO t VALUES ({}, 3)", 5 + round), "REINDEX TABLE t"]);
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

#[test]
fn subqueries_read_merged_columns_of_a_full_join() {
    let db = db(&[]);
    let sql = "SELECT id, (SELECT id * 10) FROM (VALUES (1), (2)) a(id) FULL JOIN (VALUES (2), (3)) b(id) USING (id) ORDER BY 1";
    assert_eq!(rows(&db, sql), ["1|10", "2|20", "3|30"]);
}
