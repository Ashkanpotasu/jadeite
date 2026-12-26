//! `PREPARE`/`EXECUTE`, `DISCARD`, `LOCK TABLE`, `TABLESAMPLE`, `ON CONFLICT DO SELECT` i drobne funkcje (0.14.0, krok 26b).
//! Zgodność z PostgreSQL sprawdza `data/postgres/prepared.sql`.

use std::time::Duration;

use jadeite::{Db, Error, Options, Rows, Session, SessionHandle, Transaction, Value};

fn code(e: &Error) -> String {
    match e {
        Error::Busy => "busy".into(),
        Error::Sql(e) => format!("{} {}", e.code, e.message),
        e => e.sqlstate().into(),
    }
}

fn text(rows: jadeite::Result<Rows>) -> String {
    let rows: jadeite::Result<Vec<String>> = rows.and_then(|r| {
        r.map(|r| r.map(|r| r.values().iter().map(|v| if v.is_null() { "NULL".into() } else { v.to_string() }).collect::<Vec<_>>().join("|"))).collect()
    });
    rows.map_or_else(|e| code(&e), |r| r.join(";"))
}

fn count(r: jadeite::Result<u64>) -> String {
    r.map_or_else(|e| code(&e), |n| n.to_string())
}

/// Instrukcje jednej sesji; wynik to wiersze, a z `!` na początku sama liczba zmienionych.
fn session(s: &Session, cases: &[(&str, &str)]) {
    for (sql, want) in cases {
        let got = match sql.strip_prefix('!') {
            Some(sql) => count(s.execute(sql, &[])),
            None => text(s.query(sql, &[])),
        };
        assert_eq!(got, *want, "{sql}");
    }
}

fn inside(tx: &mut Transaction, cases: &[(&str, &str)]) {
    for (sql, want) in cases {
        let got = match sql.strip_prefix('!') {
            Some(sql) => count(tx.execute(sql, &[])),
            None => text(tx.query(sql, &[])),
        };
        assert_eq!(got, *want, "{sql}");
    }
}

fn run(db: &Db, sql: &str) {
    for s in sql.split(';').filter(|s| !s.trim().is_empty()) {
        db.execute(s, &[]).unwrap_or_else(|e| panic!("{s}: {e}"));
    }
}

fn sample() -> Db {
    let db = Db::memory().unwrap();
    run(&db, "CREATE TABLE t (id int PRIMARY KEY, name varchar(10), at date); INSERT INTO t VALUES (1, 'a', '2026-01-01'), (2, 'b', '2026-01-02'), (3, 'c', NULL)");
    db
}

#[test]
fn prepared_statements() {
    let db = sample();
    let h = SessionHandle::default();
    let s = db.attach(&h);
    session(&s, &[
        ("!PREPARE p AS SELECT * FROM t WHERE id = $1", "0"),
        ("EXECUTE p(2)", "2|b|2026-01-02"),
        ("EXECUTE p('3')", "3|c|NULL"),
        ("EXECUTE p(1 + 1)", "2|b|2026-01-02"),
        ("EXECUTE p(NULL)", ""),
        ("EXECUTE p('x')", "22P02 invalid input syntax for type integer: \"x\""),
        ("EXECUTE p", "42601 wrong number of parameters for prepared statement \"p\""),
        ("EXECUTE p((SELECT 1))", "0A000 cannot use subquery in EXECUTE parameter"),
        ("EXECUTE nope(1)", "26000 prepared statement \"nope\" does not exist"),
        ("!PREPARE p AS SELECT 1", "42P05 prepared statement \"p\" already exists"),
        ("!PREPARE q AS SELECT * FROM missing", "42P01 relation \"missing\" does not exist"),
        ("!PREPARE ins (int, text, date) AS INSERT INTO t VALUES ($1, $2, $3) RETURNING name", "0"),
        ("EXECUTE ins(4, 'd', '2026-02-03')", "d"),
        ("EXECUTE ins(4, 'd', '2026-02-03')", "23505 duplicate key value violates unique constraint \"t_pkey\""),
        ("!PREPARE upd AS UPDATE t SET name = $2 WHERE id = $1", "0"),
        ("!EXECUTE upd(4, 'dd')", "1"),
        ("!CREATE TABLE c AS EXECUTE p(4)", "1"),
        ("SELECT * FROM c", "4|dd|2026-02-03"),
        ("!CREATE TABLE d AS EXECUTE upd(4, 'x')", "42809 prepared statement is not a SELECT"),
        ("SELECT name, parameter_types, result_types FROM pg_prepared_statements ORDER BY name",
         "ins|{integer,text,date}|{\"character varying\"};p|{integer}|{integer,\"character varying\",date};upd|{integer,\"character varying\"}|NULL"),
        ("!DEALLOCATE upd", "0"),
        ("EXECUTE upd(1, 'x')", "26000 prepared statement \"upd\" does not exist"),
        // zmiana tabeli: instrukcja działa dalej na nowej postaci
        ("!ALTER TABLE t RENAME COLUMN at TO day", "0"),
        ("EXECUTE p(1)", "1|a|2026-01-01"),
        ("!DROP TABLE t", "0"),
        ("EXECUTE p(1)", "42P01 relation \"t\" does not exist"),
        ("!DEALLOCATE ALL", "0"),
        ("SELECT count(*) FROM pg_prepared_statements", "0"),
    ]);
    // inna sesja nie widzi tych instrukcji, a bez sesji nie ma ich gdzie trzymać
    s.execute("PREPARE mine AS SELECT 1", &[]).unwrap();
    assert_eq!(text(db.session().query("EXECUTE mine", &[])), "26000 prepared statement \"mine\" does not exist");
    assert!(count(db.execute("PREPARE p AS SELECT 1", &[])).starts_with("0A000"));
    assert!(text(db.query("EXECUTE p", &[])).starts_with("0A000"));
}

#[test]
fn prepared_in_transactions() {
    let db = sample();
    let s = db.session();
    let mut tx = s.begin().unwrap();
    inside(&mut tx, &[
        ("!CREATE TABLE fresh (a int)", "0"),
        ("!PREPARE f AS INSERT INTO fresh VALUES ($1), ($1 + 1) RETURNING a", "0"),
        ("EXECUTE f(1)", "1;2"),
        ("!SAVEPOINT x", "0"),
        ("EXECUTE f(10)", "10;11"),
        ("!ROLLBACK TO x", "0"),
        ("SELECT sum(a) FROM fresh", "3"),
        ("!DISCARD ALL", "25001 DISCARD ALL cannot run inside a transaction block"),
    ]);
    tx.rollback();
    // instrukcja przeżywa rollback, jak w PostgreSQL, a tabela nie
    session(&s, &[("EXECUTE f(1)", "42P01 relation \"fresh\" does not exist"), ("!CREATE TABLE fresh (a int)", "0"), ("EXECUTE f(5)", "5;6")]);
    s.execute("PREPARE r AS SELECT count(*) FROM fresh", &[]).unwrap();
    let r = s.read();
    assert_eq!(text(r.query("EXECUTE r", &[])), "2");
    assert!(text(r.query("EXECUTE f(1)", &[])).starts_with("25006"));
    // parametry samego EXECUTE
    s.execute("PREPARE two AS SELECT $1::int + $2::int", &[]).unwrap();
    assert_eq!(text(s.query("EXECUTE two($1, $2 * 2)", &[Value::Integer(1), Value::Integer(5)])), "11");
}

#[test]
fn discard_and_show_all() {
    let db = sample();
    let s = db.session();
    session(&s, &[
        ("!CREATE SEQUENCE q", "0"),
        ("SELECT nextval('q'), currval('q')", "1|1"),
        ("!DISCARD SEQUENCES", "0"),
        ("SELECT currval('q')", "55000 currval of sequence \"q\" is not yet defined in this session"),
        ("!CREATE TEMP TABLE tt (a int)", "0"),
        ("!DISCARD TEMP", "0"),
        ("SELECT * FROM tt", "42P01 relation \"tt\" does not exist"),
        ("!CREATE TEMP TABLE tt (a int)", "0"),
        ("!PREPARE p AS SELECT 1", "0"),
        ("!SET TIME ZONE 'Europe/Warsaw'", "0"),
        ("SELECT pg_try_advisory_lock(5)", "true"),
        ("!DISCARD PLANS", "0"),
        ("EXECUTE p", "1"),
        ("!DISCARD ALL", "0"),
        ("SHOW TimeZone", "UTC"),
        ("SELECT * FROM tt", "42P01 relation \"tt\" does not exist"),
        ("EXECUTE p", "26000 prepared statement \"p\" does not exist"),
    ]);
    assert_eq!(text(db.session().query("SELECT pg_try_advisory_lock(5)", &[])), "true", "DISCARD ALL gives advisory locks back");
    let all: Vec<_> = s.query("SHOW ALL", &[]).unwrap().map(|r| r.unwrap()).collect();
    assert!(all.iter().any(|r| r[0].to_string() == "search_path"), "{} settings", all.len());
    session(&s, &[("!ANALYZE", "0"), ("!ANALYZE VERBOSE t (id)", "0"), ("!ANALYZE missing", "42P01 relation \"missing\" does not exist")]);
}

#[test]
fn lock_table() {
    let db = Db::memory_with(Options { busy_timeout: Duration::ZERO, ..Options::default() }).unwrap();
    run(&db, "CREATE TABLE t (id int PRIMARY KEY); CREATE TABLE u (id int); CREATE VIEW v AS SELECT id FROM t; CREATE TABLE p (a int) PARTITION BY LIST (a); \
              CREATE TABLE p1 PARTITION OF p FOR VALUES IN (1); CREATE SEQUENCE q; CREATE MATERIALIZED VIEW m AS SELECT 1 AS a; INSERT INTO t VALUES (1)");
    let s = db.session();
    assert_eq!(count(s.execute("LOCK TABLE t", &[])), "25P01 LOCK TABLE can only be used in transaction blocks");
    let mut tx = s.begin().unwrap();
    inside(&mut tx, &[
        ("!LOCK t", "0"),
        ("!LOCK TABLE t, u IN SHARE ROW EXCLUSIVE MODE", "0"),
    ]);
    drop(tx);
    for (sql, want) in [
        ("LOCK TABLE v, p IN EXCLUSIVE MODE NOWAIT", "0"),
        ("LOCK TABLE ONLY t IN ROW SHARE MODE", "0"),
        ("LOCK TABLE missing", "42P01 relation \"missing\" does not exist"),
        ("LOCK TABLE q", "42809 cannot lock relation \"q\""),
        ("LOCK TABLE m", "42809 cannot lock relation \"m\""),
        ("LOCK TABLE t IN FANCY MODE", "42601 syntax error at or near \"FANCY\""),
    ] {
        let mut tx = s.begin().unwrap();
        assert_eq!(count(tx.execute(sql, &[])), want, "{sql}");
    }
    // zablokowana tabela zatrzymuje piszących, nie czytelników
    let mut tx = s.begin().unwrap();
    tx.execute("LOCK TABLE t", &[]).unwrap();
    assert_eq!(count(db.execute("INSERT INTO t VALUES (2)", &[])), "busy");
    assert_eq!(text(db.query("SELECT * FROM t", &[])), "1");
    tx.commit().unwrap();
    assert_eq!(count(db.execute("INSERT INTO t VALUES (2)", &[])), "1");
    // w funkcji
    db.session().execute("DO $$ BEGIN LOCK TABLE t IN SHARE MODE; INSERT INTO t VALUES (3); END $$", &[]).unwrap();
    assert_eq!(text(db.query("SELECT count(*) FROM t", &[])), "3");
}

#[test]
fn lock_table_with_several_writers() {
    let db = Db::memory_with(Options { concurrent_writes: true, busy_timeout: Duration::ZERO, ..Options::default() }).unwrap();
    run(&db, "CREATE TABLE t (id int PRIMARY KEY, n int); INSERT INTO t VALUES (1, 0), (2, 0)");
    let (a, b) = (db.session(), db.session());
    // słabe tryby nie przeszkadzają innym piszącym
    let mut x = a.begin_concurrent().unwrap();
    x.execute("LOCK TABLE t IN ROW EXCLUSIVE MODE", &[]).unwrap();
    let mut y = b.begin_concurrent().unwrap();
    y.execute("UPDATE t SET n = 1 WHERE id = 2", &[]).unwrap();
    // mocny czeka na tego, kto ma zajęty wiersz
    let e = x.execute("LOCK TABLE t IN EXCLUSIVE MODE NOWAIT", &[]).unwrap_err();
    assert_eq!(code(&e), "55P03 could not obtain lock on relation \"t\"");
    y.commit().unwrap();
    drop(x);
    let mut x = a.begin_concurrent().unwrap();
    x.execute("LOCK TABLE t IN EXCLUSIVE MODE", &[]).unwrap();
    assert_eq!(text(x.query("SELECT sum(n) FROM t", &[])), "1");
    let mut y = b.begin_concurrent().unwrap();
    assert!(y.execute("UPDATE t SET n = 5 WHERE id = 1", &[]).is_err(), "the table is locked");
    drop(y);
    x.execute("UPDATE t SET n = 7", &[]).unwrap();
    x.commit().unwrap();
    let mut y = b.begin_concurrent().unwrap();
    y.execute("UPDATE t SET n = n + 1 WHERE id = 1", &[]).unwrap();
    y.commit().unwrap();
    assert_eq!(text(db.query("SELECT n FROM t ORDER BY id", &[])), "8;7");
}

#[test]
fn lock_table_needs_rights() {
    let db = sample();
    run(&db, "CREATE ROLE reader; CREATE ROLE writer; GRANT SELECT ON t TO reader; GRANT INSERT ON t TO writer; CREATE TABLE secret (a int); \
              CREATE VIEW open AS SELECT a FROM secret; GRANT UPDATE ON open TO writer");
    for (role, sql, want) in [
        ("reader", "LOCK TABLE t IN ACCESS SHARE MODE", "0"),
        ("reader", "LOCK TABLE t IN ROW SHARE MODE", "42501 permission denied for table t"),
        ("writer", "LOCK TABLE t IN ROW EXCLUSIVE MODE", "0"),
        ("writer", "LOCK TABLE t IN SHARE MODE", "42501 permission denied for table t"),
        ("writer", "LOCK TABLE secret", "42501 permission denied for table secret"),
        ("writer", "LOCK TABLE open", "0"),
    ] {
        let s = db.session();
        s.execute(&format!("SET ROLE {role}"), &[]).unwrap();
        let mut tx = s.begin().unwrap();
        assert_eq!(count(tx.execute(sql, &[])), want, "{role}: {sql}");
    }
}

#[test]
fn conflict_do_select() {
    let db = sample();
    let s = db.session();
    session(&s, &[
        ("INSERT INTO t VALUES (1, 'z') ON CONFLICT (id) DO SELECT RETURNING *", "1|a|2026-01-01"),
        ("INSERT INTO t VALUES (1, 'z'), (7, 'new') ON CONFLICT (id) DO SELECT RETURNING id, name, old.id, new.id", "1|a|1|1;7|new|NULL|7"),
        ("INSERT INTO t VALUES (1, 'z'), (1, 'y') ON CONFLICT (id) DO SELECT RETURNING id", "1;1"),
        ("INSERT INTO t VALUES (1, 'z'), (1, 'y') ON CONFLICT (id) DO SELECT FOR UPDATE RETURNING id", "1;1"),
        ("INSERT INTO t VALUES (9, 'z'), (9, 'y') ON CONFLICT (id) DO SELECT FOR UPDATE RETURNING id", "21000 ON CONFLICT DO SELECT command cannot affect row a second time"),
        ("INSERT INTO t VALUES (1, 'z'), (2, 'y') ON CONFLICT (id) DO SELECT WHERE excluded.name = 'y' RETURNING id", "2"),
        ("INSERT INTO t VALUES (1, 'z') ON CONFLICT DO SELECT RETURNING id", "42601 ON CONFLICT DO SELECT requires inference specification or constraint name"),
        ("!INSERT INTO t VALUES (1, 'z'), (8, 'x') ON CONFLICT (id) DO SELECT RETURNING id", "2"),
        ("SELECT count(*) FROM t", "5"),
    ]);
    db.check_integrity().unwrap();
}

#[test]
fn table_samples() {
    let db = Db::memory().unwrap();
    run(&db, "CREATE TABLE t (id int PRIMARY KEY, n int); CREATE INDEX ON t (n); INSERT INTO t SELECT g, g % 10 FROM generate_series(1, 10000) g");
    let n = |sql: &str| -> i64 { text(db.query(sql, &[])).parse().unwrap_or_else(|e| panic!("{sql}: {e}")) };
    for method in ["BERNOULLI", "SYSTEM"] {
        assert_eq!(n(&format!("SELECT count(*) FROM t TABLESAMPLE {method} (100)")), 10_000);
        assert_eq!(n(&format!("SELECT count(*) FROM t TABLESAMPLE {method} (0)")), 0);
        for seed in 0..5 {
            let sql = format!("SELECT count(*) FROM t TABLESAMPLE {method} (10) REPEATABLE ({seed})");
            let got = n(&sql);
            assert!((800..1200).contains(&got), "{sql}: {got}");
            assert_eq!(got, n(&sql), "the same seed gives the same rows");
        }
    }
    // indeks wybiera wiersze z tej samej próbki co pełny odczyt
    let sum = "SELECT coalesce(sum(id), 0) FROM t TABLESAMPLE BERNOULLI (30) REPEATABLE (7)";
    let parts: i64 = (0..10).map(|d| n(&format!("{sum} WHERE n = {d}"))).sum();
    assert_eq!(parts, n(sum));
    for (sql, want) in [
        ("SELECT 1 FROM t TABLESAMPLE SYSTEM (101)", "2202H sample percentage must be between 0 and 100"),
        ("SELECT 1 FROM t TABLESAMPLE SYSTEM (NULL)", "2202H TABLESAMPLE parameter cannot be null"),
        ("SELECT 1 FROM t TABLESAMPLE SYSTEM (1) REPEATABLE (NULL)", "2202G TABLESAMPLE REPEATABLE parameter cannot be null"),
        ("SELECT 1 FROM t TABLESAMPLE foo (1)", "42704 tablesample method foo does not exist"),
    ] {
        assert_eq!(text(db.query(sql, &[])), want, "{sql}");
    }
}

#[test]
fn small_functions() {
    let db = sample();
    let s = db.session();
    session(&s, &[
        ("SELECT gamma(5), lgamma(1), erf(0), erfc(0), gamma('inf'), erf('nan')", "24|0|0|1|Infinity|NaN"),
        ("SELECT round(erf(0.5)::numeric, 12), round(gamma(0.5)::numeric, 12), round(lgamma(100)::numeric, 10)", "0.520499877813|1.772453850906|359.1342053696"),
        ("SELECT gamma(0)", "22003 value out of range: overflow"),
        ("SELECT gamma(-200.5)", "22003 value out of range: underflow"),
        ("SELECT lgamma(-1)", "22003 value out of range: overflow"),
        ("SELECT pg_input_is_valid('42', 'integer'), pg_input_is_valid('abcd', 'varchar(3)'), pg_input_is_valid(NULL, 'date')", "true|false|NULL"),
        ("SELECT * FROM pg_input_error_info('42000000000', 'integer')", "value \"42000000000\" is out of range for type integer|NULL|NULL|22003"),
        ("SELECT * FROM pg_input_error_info('1', 'integer')", "NULL|NULL|NULL|NULL"),
        ("SELECT pg_input_is_valid('1', 'nosuch')", "42704 type \"nosuch\" does not exist"),
        ("!CREATE DOMAIN pos AS int CHECK (VALUE > 0)", "0"),
        ("SELECT pg_input_is_valid('5', 'pos'), pg_input_is_valid('-5', 'pos'), pg_input_is_valid('t', 'regclass'), pg_input_is_valid('t9', 'regclass')", "true|false|true|false"),
        ("SELECT pg_column_size(NULL::int), pg_column_size('hello'::text) > pg_column_size('hi'::text)", "NULL|true"),
        ("!CREATE SEQUENCE q AS smallint START 5 CYCLE", "0"),
        ("SELECT start_value, maximum_value, increment, cycle_option, data_type::regtype FROM pg_sequence_parameters('q'::regclass)", "5|32767|1|true|smallint"),
        ("SELECT * FROM pg_identify_object('pg_class'::regclass, 't'::regclass, 2)", "table column|public|t|public.t.name"),
        ("SELECT information_schema._pg_truetypid(a, t)::regtype, information_schema._pg_char_max_length(a.atttypid, a.atttypmod) FROM pg_attribute a \
          JOIN pg_type t ON t.oid = a.atttypid WHERE a.attrelid = 't'::regclass AND a.attnum > 0 ORDER BY a.attnum", "integer|NULL;character varying|10;date|NULL"),
    ]);
}

/// Numer transakcji jest stały do jej końca, rośnie i u jedynego pisarza równa się numerowi commitu.
#[test]
fn transaction_numbers() {
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("CREATE TABLE t (id int GENERATED ALWAYS AS IDENTITY, tx bigint DEFAULT txid_current(), n int)", &[]).unwrap();
    assert_eq!(text(s.query("SELECT txid_current_if_assigned()", &[])), "NULL");
    let mut tx = s.begin().unwrap();
    tx.execute("INSERT INTO t(n) VALUES (1), (2)", &[]).unwrap();
    tx.execute("INSERT INTO t(n) SELECT 3", &[]).unwrap();
    let own = text(tx.query("SELECT txid_current()", &[]));
    tx.commit().unwrap();
    assert_eq!(own, db.last_commit().to_string());
    s.execute("INSERT INTO t(n) VALUES (4)", &[]).unwrap();
    s.execute("UPDATE t SET tx = DEFAULT WHERE id = 1", &[]).unwrap();
    assert_eq!(text(s.query(&format!("SELECT id, tx - {own} FROM t ORDER BY id"), &[])), "1|2;2|0;3|0;4|1");
    assert!(text(s.read().query("SELECT txid_current()", &[])).starts_with("25006"));

    let db = Db::memory_with(Options { concurrent_writes: true, ..Options::default() }).unwrap();
    db.execute("CREATE TABLE t (id int PRIMARY KEY, tx bigint DEFAULT txid_current())", &[]).unwrap();
    let (a, b) = (db.session(), db.session());
    let (mut x, mut y) = (a.begin_concurrent().unwrap(), b.begin_concurrent().unwrap());
    x.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    y.execute("INSERT INTO t VALUES (2)", &[]).unwrap();
    y.commit().unwrap();
    x.execute("INSERT INTO t VALUES (3)", &[]).unwrap();
    x.commit().unwrap();
    assert_eq!(text(db.query("SELECT count(DISTINCT tx), min(tx) FILTER (WHERE id = 1) = min(tx) FILTER (WHERE id = 3) FROM t", &[])), "2|true");
}
