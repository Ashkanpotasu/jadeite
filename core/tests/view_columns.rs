//! Widoki a zmiany kolumn tabel pod nimi, wartości domyślne kolumn widoku, `CREATE RECURSIVE VIEW`, `USING INDEX` i zmiana nazwy sekwencji
//! (0.14.0, 26f).

use jadeite::{Db, Error};

fn run(db: &Db, list: &[&str]) {
    for sql in list {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    run(&db, setup);
    db
}

fn try_rows(db: &Db, sql: &str) -> Result<String, Error> {
    if !["SELECT", "WITH"].iter().any(|w| sql.starts_with(w)) && !sql.contains(" RETURNING ") {
        return db.execute(sql, &[]).map(|n| n.to_string());
    }
    let rows = db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>())?;
    let text = |v: &jadeite::Value| if v.is_null() { "NULL".into() } else { v.to_string() };
    Ok(rows.iter().map(|r| r.values().iter().map(text).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(";"))
}

fn show(db: &Db, sql: &str) -> String {
    try_rows(db, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn error(db: &Db, sql: &str) -> String {
    match try_rows(db, sql) {
        Err(Error::Sql(e)) => format!("{} {}", e.code, e.message),
        other => panic!("expected an SQL error for {sql}, got {other:?}"),
    }
}

fn definition(db: &Db, view: &str) -> String {
    show(db, &format!("SELECT view_definition FROM information_schema.views WHERE table_name = '{view}'"))
}

/// Widok ma dawać to samo, choćby tabele pod nim dostały kolumny o nazwach, które zmieniłyby znaczenie jego tekstu.
#[test]
fn views_keep_their_meaning() {
    let db = db(&[
        "CREATE TABLE a (x int, p int)",
        "CREATE TABLE b (x int, q int)",
        "CREATE TABLE c (y int, r int)",
        "INSERT INTO a VALUES (1, 2)",
        "INSERT INTO b VALUES (1, 3)",
        "INSERT INTO c VALUES (1, 4)",
        "CREATE VIEW nat AS SELECT * FROM a NATURAL JOIN b",
        "CREATE VIEW us AS SELECT x, a.p, b.x AS bx FROM a JOIN b USING (x)",
        "CREATE VIEW three AS SELECT a.p, r FROM a JOIN c ON y = x JOIN b USING (x)",
        "CREATE VIEW none AS SELECT * FROM a NATURAL LEFT JOIN c",
        "CREATE VIEW bare AS SELECT z, p FROM a, (SELECT 5 AS z) s",
        "CREATE VIEW outside AS SELECT (SELECT max(b.q) FROM b WHERE b.x = p - 1) AS m FROM a",
        "CREATE VIEW named AS SELECT k.two, one FROM a AS k(one, two)",
        "CREATE VIEW full_name AS SELECT public.b.q, public.b.x FROM public.a JOIN public.b USING (x)",
    ]);
    let views = ["nat", "us", "three", "none", "bare", "outside", "named", "full_name"];
    let all = || views.map(|v| show(&db, &format!("SELECT * FROM {v}")));
    let before = all();
    assert_eq!(before, ["1|2|3", "1|2|1", "2|4", "1|2|1|4", "5|2", "3", "2|1", "3|1"]);
    for change in [
        "ALTER TABLE b ADD COLUMN p int",
        "ALTER TABLE c ADD COLUMN x int",
        "ALTER TABLE a ADD COLUMN z int DEFAULT 9",
        "ALTER TABLE a ADD COLUMN one int",
        "ALTER TABLE a ADD COLUMN y int",
        "ALTER TABLE b RENAME COLUMN x TO bx",
        "ALTER TABLE a RENAME COLUMN p TO pp",
        "ALTER TABLE a RENAME COLUMN x TO xx",
        "ALTER TABLE c RENAME COLUMN r TO q",
        "ALTER TABLE a DROP COLUMN one",
        "CREATE SCHEMA s2",
        "ALTER TABLE b SET SCHEMA s2",
        "ALTER TABLE s2.b RENAME TO a",
        "ALTER TABLE s2.a ADD COLUMN x int",
    ] {
        run(&db, &[change]);
        assert_eq!(all(), before, "after {change}");
        db.check_integrity().unwrap();
    }
    assert_eq!(definition(&db, "named"), "SELECT k.two, k.one FROM public.a AS k(one, two, z)");
    // widok z dodatkowymi kolumnami pod innym widokiem
    run(&db, &["CREATE VIEW low AS SELECT y FROM c", "CREATE VIEW top AS SELECT * FROM low NATURAL JOIN c", "CREATE OR REPLACE VIEW low AS SELECT y, 7 AS q FROM c"]);
    assert_eq!(show(&db, "SELECT * FROM top"), "1|4|NULL");
}

#[test]
fn column_aliases_of_tables() {
    let db = db(&["CREATE TABLE t (id int PRIMARY KEY, a int, b int)", "INSERT INTO t VALUES (1, 2, 3), (4, 5, 6)", "CREATE VIEW v AS SELECT id, a FROM t"]);
    assert_eq!(show(&db, "SELECT x, y, b FROM t AS k(x, y) WHERE x = 4"), "4|5|6");
    assert_eq!(show(&db, "SELECT * FROM v AS k(b) JOIN t USING (b)"), "");
    assert_eq!(show(&db, "SELECT row_to_json(k), (k).x FROM t AS k(x) WHERE k.x = 1"), "{\"id\":1,\"a\":2,\"b\":3}|1");
    assert_eq!(show(&db, "WITH w AS (SELECT 1 AS a, 2 AS b) SELECT z, b FROM w AS q(z)"), "1|2");
    assert_eq!(show(&db, "UPDATE t SET a = 0 FROM v AS k(i, j) WHERE i = id AND j = 5 RETURNING t.*"), "4|0|6");
    assert_eq!(error(&db, "SELECT * FROM t AS k(a, b, c, d)"), "42P10 table \"k\" has 3 columns available but 4 columns specified");
    assert_eq!(error(&db, "WITH q(a, b) AS (SELECT 1) SELECT * FROM q"), "42P10 WITH query \"q\" has 1 columns available but 2 columns specified");
    assert_eq!(error(&db, "SELECT id FROM t AS k(x)"), "42703 column \"id\" does not exist");
    assert_eq!(error(&db, "SELECT x FROM t AS k(x, x)"), "42702 column reference \"x\" is ambiguous");
}

#[test]
fn defaults_of_view_columns() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, a text DEFAULT 'table', b int DEFAULT 7)",
        "CREATE SEQUENCE s",
        "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 42'",
        "CREATE VIEW v AS SELECT id AS k, a, b, b + 1 AS c FROM t",
        "CREATE VIEW o AS SELECT a, k, b FROM v",
        "ALTER VIEW v ALTER COLUMN a SET DEFAULT 'view'",
        "ALTER VIEW v ALTER k SET DEFAULT nextval('s')",
        "ALTER TABLE v ALTER b SET DEFAULT f()",
    ]);
    assert_eq!(show(&db, "INSERT INTO v (a) VALUES ('x') RETURNING *"), "1|x|42|43");
    assert_eq!(show(&db, "INSERT INTO v DEFAULT VALUES RETURNING *"), "2|view|42|43");
    assert_eq!(show(&db, "INSERT INTO t (id) VALUES (100) RETURNING *"), "100|table|7");
    assert_eq!(show(&db, "INSERT INTO o (k, a) VALUES (50, DEFAULT) RETURNING *"), "view|50|42");
    run(&db, &["ALTER VIEW o ALTER a SET DEFAULT 'outer'"]);
    assert_eq!(show(&db, "INSERT INTO o (k) VALUES (51) RETURNING *"), "outer|51|42");
    assert_eq!(show(&db, "UPDATE o SET a = DEFAULT, b = 1 WHERE k = 50 RETURNING *"), "outer|50|1");
    assert_eq!(show(&db, "MERGE INTO v USING (VALUES (77)) AS n(x) ON k = x WHEN NOT MATCHED THEN INSERT (k) VALUES (x) RETURNING v.*"), "77|view|42|43");
    assert_eq!(show(&db, "SELECT adrelid::regclass, adnum, pg_get_expr(adbin, adrelid) FROM pg_attrdef WHERE adrelid = 'v'::regclass ORDER BY 2"), "v|1|nextval('s');v|2|'view';v|3|f()");
    assert_eq!(error(&db, "DROP SEQUENCE s"), "2BP01 cannot drop sequence s because other objects depend on it");
    assert_eq!(error(&db, "DROP FUNCTION f()"), "2BP01 cannot drop function f() because other objects depend on it");
    // wartości zostają przy zmianach nazw i przy OR REPLACE, a znikają razem z tym, czego używają
    run(&db, &["CREATE SCHEMA app", "ALTER FUNCTION f() SET SCHEMA app", "ALTER SEQUENCE s RENAME TO s2", "ALTER VIEW v RENAME COLUMN a TO aa", "ALTER VIEW v SET SCHEMA app"]);
    run(&db, &["CREATE OR REPLACE VIEW app.v AS SELECT id AS k, a AS aa, b, b + 1 AS c, 1 AS d FROM t"]);
    assert_eq!(show(&db, "INSERT INTO app.v DEFAULT VALUES RETURNING *"), "3|view|42|43|1");
    run(&db, &["DROP FUNCTION app.f() CASCADE"]);
    assert_eq!(show(&db, "INSERT INTO app.v DEFAULT VALUES RETURNING *"), "4|view|7|8|1");
    run(&db, &["ALTER VIEW app.v ALTER c SET DEFAULT 5"]);
    assert_eq!(error(&db, "INSERT INTO app.v (k) VALUES (300)"), "0A000 cannot insert into column \"c\" of view \"v\"");
    run(&db, &["ALTER VIEW app.v ALTER c DROP DEFAULT", "INSERT INTO app.v (k) VALUES (300)", "ALTER VIEW IF EXISTS nope ALTER k SET DEFAULT 1"]);
    assert_eq!(error(&db, "ALTER VIEW app.v ALTER zz DROP DEFAULT"), "42703 column \"zz\" of relation \"v\" does not exist");
    assert_eq!(error(&db, "ALTER VIEW app.v ALTER k SET DEFAULT 'abc'"), "22P02 invalid input syntax for type integer: \"abc\"");
    assert_eq!(error(&db, "ALTER VIEW app.v ALTER k SET DEFAULT b"), "0A000 cannot use column reference in DEFAULT expression");
    db.check_integrity().unwrap();
}

#[test]
fn defaults_survive_reopening() {
    let path = std::env::temp_dir().join(format!("jadeite-view-defaults-{}.jdt", std::process::id()));
    let wal = path.with_extension("jdt-wal");
    for f in [&path, &wal] {
        let _ = std::fs::remove_file(f);
    }
    let first = Db::open(&path).unwrap();
    run(&first, &["CREATE TABLE t (id int, a int)", "CREATE VIEW v AS SELECT a, id FROM t", "ALTER VIEW v ALTER id SET DEFAULT 6", "CREATE RECURSIVE VIEW r (n) AS VALUES (1) UNION ALL SELECT n + 1 FROM r WHERE n < 4"]);
    first.close().unwrap();
    let again = Db::open(&path).unwrap();
    assert_eq!(show(&again, "INSERT INTO v (a) VALUES (1) RETURNING *"), "1|6");
    assert_eq!(show(&again, "SELECT sum(n) FROM r"), "10");
    again.check_integrity().unwrap();
    again.close().unwrap();
    for f in [&path, &wal] {
        let _ = std::fs::remove_file(f);
    }
}

#[test]
fn instead_of_views_use_their_defaults() {
    let db = db(&[
        "CREATE TABLE z (id int)",
        "CREATE VIEW zv AS SELECT id + 0 AS id FROM z",
        "CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO z VALUES (NEW.id); RETURN NEW; END'",
        "CREATE TRIGGER tr INSTEAD OF INSERT ON zv FOR EACH ROW EXECUTE FUNCTION tf()",
        "ALTER VIEW zv ALTER id SET DEFAULT 33",
        "INSERT INTO zv DEFAULT VALUES",
    ]);
    assert_eq!(show(&db, "SELECT * FROM z"), "33");
}

#[test]
fn recursive_views() {
    let db = db(&["CREATE RECURSIVE VIEW nums (n) AS VALUES (1) UNION ALL SELECT n + 1 FROM nums WHERE n < 5"]);
    assert_eq!(show(&db, "SELECT sum(n) FROM nums"), "15");
    run(&db, &["CREATE OR REPLACE RECURSIVE VIEW public.nums (n) AS VALUES (1) UNION ALL SELECT n + 1 FROM nums WHERE n < 6"]);
    assert_eq!(show(&db, "SELECT sum(n) FROM nums"), "21");
    run(&db, &["CREATE RECURSIVE VIEW two (n, m) AS SELECT 1, 2 -- koniec"]);
    assert_eq!(show(&db, "SELECT * FROM two"), "1|2");
    assert!(error(&db, "CREATE RECURSIVE VIEW x AS SELECT 1").starts_with("42601 "));
    assert_eq!(error(&db, "CREATE RECURSIVE VIEW x (n) AS SELECT 1 WITH CHECK OPTION"), "0A000 WITH CHECK OPTION not supported on recursive views");
}

#[test]
fn constraints_from_existing_indexes() {
    let db = db(&[
        "CREATE TABLE t (a int, b text, c int)",
        "INSERT INTO t VALUES (3, 'x', 1), (1, 'y', 2), (2, 'z', 3)",
        "CREATE UNIQUE INDEX ia ON t (a)",
        "CREATE UNIQUE INDEX ib ON t (b) INCLUDE (c)",
        "CREATE INDEX ic ON t (c)",
        "CREATE UNIQUE INDEX ie ON t ((a + 1))",
        "CREATE UNIQUE INDEX ip ON t (a) WHERE a > 0",
        "CREATE UNIQUE INDEX id ON t (a DESC)",
        "CREATE UNIQUE INDEX cu ON t (c) NULLS NOT DISTINCT",
        "CREATE TABLE u (a int)",
        "INSERT INTO u VALUES (NULL)",
        "CREATE UNIQUE INDEX ua ON u (a)",
        "COMMENT ON INDEX ia IS 'first'",
    ]);
    for (sql, wanted) in [
        ("ALTER TABLE t ADD PRIMARY KEY USING INDEX nope", "42704 index \"nope\" does not exist"),
        ("ALTER TABLE t ADD PRIMARY KEY USING INDEX ua", "55000 index \"ua\" does not belong to table \"t\""),
        ("ALTER TABLE t ADD PRIMARY KEY USING INDEX ic", "42809 \"ic\" is not a unique index"),
        ("ALTER TABLE t ADD PRIMARY KEY USING INDEX ie", "42809 index \"ie\" contains expressions"),
        ("ALTER TABLE t ADD UNIQUE USING INDEX ip", "42809 \"ip\" is a partial index"),
        ("ALTER TABLE t ADD UNIQUE USING INDEX id", "42809 index \"id\" column number 1 does not have default sorting behavior"),
        ("ALTER TABLE t ADD PRIMARY KEY USING INDEX cu", "42P16 primary keys cannot use NULLS NOT DISTINCT indexes"),
        ("ALTER TABLE t ADD CONSTRAINT ib PRIMARY KEY USING INDEX ia", "42P07 relation \"ib\" already exists"),
        ("ALTER TABLE u ADD PRIMARY KEY USING INDEX ua", "23502 column \"a\" of relation \"u\" contains null values"),
        ("CREATE TABLE w (a int, UNIQUE USING INDEX ua)", "0A000 cannot use an existing index in CREATE TABLE"),
    ] {
        assert_eq!(error(&db, sql), wanted, "{sql}");
    }
    run(&db, &[
        "ALTER TABLE t ADD CONSTRAINT t_pk PRIMARY KEY USING INDEX ia",
        "ALTER TABLE t ADD CONSTRAINT t_b UNIQUE USING INDEX ib",
        "ALTER TABLE t ADD CONSTRAINT t_c UNIQUE USING INDEX cu DEFERRABLE INITIALLY DEFERRED",
    ]);
    db.check_integrity().unwrap();
    assert_eq!(
        show(&db, "SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = 't'::regclass AND contype <> 'n' ORDER BY 1"),
        "t_b|UNIQUE (b) INCLUDE (c);t_c|UNIQUE NULLS NOT DISTINCT (c) DEFERRABLE INITIALLY DEFERRED;t_pk|PRIMARY KEY (a)"
    );
    assert_eq!(show(&db, "SELECT obj_description('t_pk'::regclass, 'pg_class')"), "first");
    assert_eq!(error(&db, "INSERT INTO t VALUES (3, 'q', 9)"), "23505 duplicate key value violates unique constraint \"t_pk\"");
    assert_eq!(error(&db, "INSERT INTO t VALUES (4, 'x', 9)"), "23505 duplicate key value violates unique constraint \"t_b\"");
    assert_eq!(error(&db, "INSERT INTO t VALUES (4, 'q', 1)"), "23505 duplicate key value violates unique constraint \"t_c\"");
    assert_eq!(error(&db, "INSERT INTO t VALUES (NULL, 'q', 1)"), "23502 null value in column \"a\" of relation \"t\" violates not-null constraint");
    assert_eq!(show(&db, "UPDATE t SET c = 4 - c RETURNING c"), "2;1;3");
    assert_eq!(error(&db, "ALTER TABLE t ADD UNIQUE USING INDEX t_b"), "55000 index \"t_b\" is already associated with a constraint");
    // najpierw sprawdzany jest sam indeks
    assert!(error(&db, "ALTER TABLE t ADD PRIMARY KEY USING INDEX id").starts_with("42809"));
    run(&db, &["CREATE UNIQUE INDEX again ON t (a)"]);
    assert_eq!(error(&db, "ALTER TABLE t ADD PRIMARY KEY USING INDEX again"), "42P16 multiple primary keys for table \"t\" are not allowed");
    run(&db, &["CREATE TABLE child (a int REFERENCES t, b text REFERENCES t (b))", "INSERT INTO child VALUES (1, 'y')", "ALTER TABLE t DROP CONSTRAINT t_c"]);
    // tabela partycjonowana, jak w PostgreSQL
    run(&db, &["CREATE TABLE p (a int) PARTITION BY RANGE (a)", "CREATE UNIQUE INDEX pa ON p (a)", "CREATE TABLE p1 PARTITION OF p DEFAULT"]);
    assert_eq!(error(&db, "ALTER TABLE p ADD UNIQUE USING INDEX pa"), "0A000 ALTER TABLE / ADD CONSTRAINT USING INDEX is not supported on partitioned tables");
    db.check_integrity().unwrap();
}

#[test]
fn renamed_sequences() {
    let db = db(&[
        "CREATE SEQUENCE own",
        "CREATE TABLE s (id serial PRIMARY KEY, n int GENERATED ALWAYS AS IDENTITY, m int DEFAULT nextval('own'))",
        "INSERT INTO s DEFAULT VALUES",
        "ALTER SEQUENCE s_id_seq RENAME TO first",
        "ALTER SEQUENCE s_n_seq RENAME TO second",
        "ALTER SEQUENCE own RENAME TO \"Third one\"",
        "ALTER SEQUENCE IF EXISTS nope RENAME TO x",
    ]);
    assert_eq!(show(&db, "INSERT INTO s DEFAULT VALUES RETURNING *"), "2|2|2");
    assert_eq!(show(&db, "SELECT pg_get_serial_sequence('s', 'id'), pg_get_serial_sequence('s', 'n')"), "public.first|public.second");
    assert_eq!(error(&db, "ALTER SEQUENCE first RENAME TO s"), "42P07 relation \"s\" already exists");
    assert_eq!(error(&db, "ALTER SEQUENCE nope RENAME TO x"), "42P01 sequence \"nope\" does not exist");
    run(&db, &["DROP TABLE s"]);
    assert_eq!(show(&db, "SELECT sequence_name FROM information_schema.sequences"), "Third one");
    db.check_integrity().unwrap();
}
