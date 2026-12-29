//! Kursory sesji: `DECLARE`, `FETCH`, `MOVE`, `CLOSE`, `WHERE CURRENT OF` i `refcursor` w PL/pgSQL (0.14.0, krok 26d).
//! Zgodność z PostgreSQL sprawdza `data/postgres/cursors.sql`.

use jadeite::__ffi::SessionHandle;
use jadeite::{Db, Error, Rows, Session, Transaction, Value};

fn code(e: &Error) -> String {
    match e {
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

/// Wynik to wiersze, a z `!` na początku sama liczba.
fn session(s: &Session, cases: &[(&str, &str)]) {
    for (sql, want) in cases {
        let got = match sql.strip_prefix('!') {
            Some(sql) => count(s.execute(sql, &[])),
            None => text(s.query(sql, &[])),
        };
        assert_eq!(got, *want, "{sql}");
    }
}

/// Po błędzie transakcja jest przerwana, więc każdy błąd dostaje własny savepoint.
fn inside(tx: &mut Transaction, cases: &[(&str, &str)]) {
    for (sql, want) in cases {
        let failing = want.as_bytes().get(5) == Some(&b' ');
        if failing {
            tx.savepoint("before").unwrap();
        }
        let got = match sql.strip_prefix('!') {
            Some(sql) => count(tx.execute(sql, &[])),
            None => text(tx.query(sql, &[])),
        };
        assert_eq!(got, *want, "{sql}");
        if failing {
            tx.rollback_to("before").unwrap();
        }
    }
}

fn run(db: &Db, sql: &str) {
    for s in sql.split(";;").filter(|s| !s.trim().is_empty()) {
        db.execute(s, &[]).unwrap_or_else(|e| panic!("{s}: {e}"));
    }
}

fn sample() -> Db {
    let db = Db::memory().unwrap();
    run(&db, "CREATE TABLE t (id int PRIMARY KEY, name text);; INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd'), (5, 'e')");
    db
}

#[test]
fn moving_around() {
    let db = sample();
    let h = SessionHandle::default();
    let s = db.attach(&h);
    let mut tx = s.begin().unwrap();
    inside(&mut tx, &[
        ("!DECLARE c SCROLL CURSOR FOR SELECT * FROM t ORDER BY id", "0"),
        ("FETCH c", "1|a"),
        ("FETCH 2 FROM c", "2|b;3|c"),
        ("FETCH ALL IN c", "4|d;5|e"),
        ("FETCH NEXT FROM c", ""),
        ("FETCH PRIOR FROM c", "5|e"),
        ("FETCH FIRST FROM c", "1|a"),
        ("FETCH LAST FROM c", "5|e"),
        ("FETCH ABSOLUTE 2 FROM c", "2|b"),
        ("FETCH ABSOLUTE -2 FROM c", "4|d"),
        ("FETCH ABSOLUTE 4 FROM c", "4|d"),
        ("FETCH RELATIVE 0 FROM c", "4|d"),
        ("FETCH RELATIVE -2 FROM c", "2|b"),
        ("FETCH RELATIVE 3 FROM c", "5|e"),
        ("FETCH BACKWARD 2 FROM c", "4|d;3|c"),
        ("FETCH -1 FROM c", "2|b"),
        ("FETCH FORWARD 0 FROM c", "2|b"),
        ("FETCH BACKWARD ALL FROM c", "1|a"),
        ("FETCH FORWARD 0 FROM c", ""),
        ("!MOVE 3 FROM c", "3"),
        ("!MOVE FORWARD ALL FROM c", "2"),
        ("!MOVE c", "0"),
        ("!MOVE BACKWARD 2 IN c", "2"),
        ("!MOVE ABSOLUTE 0 IN c", "0"),
        ("FETCH c", "1|a"),
        ("FETCH ABSOLUTE 9 FROM c", ""),
        ("FETCH ABSOLUTE -9 FROM c", ""),
        ("FETCH next", "34000 cursor \"next\" does not exist"),
        ("!CLOSE c", "0"),
        ("FETCH c", "34000 cursor \"c\" does not exist"),
        ("!CLOSE c", "34000 cursor \"c\" does not exist"),
    ]);
    tx.commit().unwrap();
}

/// Kursor `NO SCROLL` nie cofa się nawet na ten sam wiersz.
#[test]
fn no_scroll() {
    let db = sample();
    let h = SessionHandle::default();
    let s = db.attach(&h);
    let mut tx = s.begin().unwrap();
    let back = "55000 cursor can only scan forward";
    inside(&mut tx, &[
        ("!DECLARE c NO SCROLL CURSOR FOR SELECT id FROM t ORDER BY id", "0"),
        ("FETCH ABSOLUTE 2 FROM c", "2"),
        ("FETCH ABSOLUTE 4 FROM c", "4"),
        ("FETCH PRIOR FROM c", back),
        ("FETCH ABSOLUTE 1 FROM c", back),
        ("FETCH FIRST FROM c", back),
        ("FETCH LAST FROM c", back),
        ("FETCH 0 FROM c", back),
        ("!MOVE 0 FROM c", "1"),
        ("!MOVE BACKWARD 1 FROM c", back),
        ("FETCH ALL FROM c", "5"),
    ]);
}

#[test]
fn declaring() {
    let db = sample();
    let h = SessionHandle::default();
    let s = db.attach(&h);
    session(&s, &[
        ("!DECLARE c CURSOR FOR SELECT 1", "25P01 DECLARE CURSOR can only be used in transaction blocks"),
        ("!DECLARE c SCROLL NO SCROLL CURSOR FOR SELECT 1", "42P11 cannot specify both SCROLL and NO SCROLL"),
        ("!DECLARE c CURSOR WITH HOLD FOR SELECT * FROM t FOR UPDATE", "0A000 DECLARE CURSOR WITH HOLD ... FOR UPDATE is not supported"),
        ("!DECLARE c SCROLL CURSOR FOR SELECT * FROM t FOR SHARE", "0A000 DECLARE SCROLL CURSOR ... FOR SHARE is not supported"),
        ("!DECLARE c INSENSITIVE CURSOR FOR SELECT * FROM t FOR UPDATE", "42P11 DECLARE INSENSITIVE CURSOR ... FOR UPDATE is not valid"),
        ("!DECLARE c CURSOR FOR WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d", "0A000 DECLARE CURSOR must not contain data-modifying statements in WITH"),
        ("EXPLAIN DECLARE c CURSOR FOR SELECT * FROM t WHERE id = 1", "Index Scan using t_pkey on t  (rows=1)"),
    ]);
    assert_eq!(count(db.execute("DECLARE c CURSOR WITH HOLD FOR SELECT 1", &[])), "0A000 cursors require a session: execute them through Db::session()");
    assert_eq!(text(db.query("FETCH c", &[])), "0A000 cursors require a session: execute them through Db::session()");
    let mut tx = s.begin().unwrap();
    tx.execute("DECLARE p BINARY NO SCROLL CURSOR FOR SELECT id FROM t WHERE id > $1 ORDER BY id", &[Value::Integer(3)]).unwrap();
    inside(&mut tx, &[
        ("!DECLARE p CURSOR FOR SELECT 1", "42P03 cursor \"p\" already exists"),
        ("!DECLARE \"P q\" CURSOR FOR VALUES (1), (2)", "0"),
        ("FETCH ALL FROM \"P q\"", "1;2"),
        ("SELECT * FROM (SELECT name, is_holdable, is_binary, is_scrollable FROM pg_cursors) c ORDER BY 1", "P q|false|false|true;p|false|true|false"),
        ("SELECT statement FROM pg_cursors WHERE name = 'P q'", "DECLARE \"P q\" CURSOR FOR VALUES (1), (2)"),
        ("FETCH ALL FROM p", "4;5"),
        ("!CLOSE ALL", "0"),
        ("SELECT count(*) FROM pg_cursors", "0"),
        ("!DECLARE u CURSOR FOR SELECT id FROM t WHERE id < 3 FOR UPDATE", "0"),
        ("FETCH ALL FROM u", "1;2"),
        ("!DECLARE s CURSOR FOR SELECT nextval('nope')", "42P01 relation \"nope\" does not exist"),
    ]);
}

/// `WITH HOLD` przeżywa zatwierdzenie, ale nie wycofanie transakcji, w której powstał.
#[test]
fn lifetime() {
    let db = sample();
    let h = SessionHandle::default();
    let s = db.attach(&h);
    let gone = |c: &str| format!("34000 cursor \"{c}\" does not exist");
    let mut tx = s.begin().unwrap();
    inside(&mut tx, &[
        ("!DECLARE a CURSOR FOR SELECT id FROM t ORDER BY id", "0"),
        ("!DECLARE h CURSOR WITH HOLD FOR SELECT id FROM t ORDER BY id", "0"),
        ("FETCH h", "1"),
        ("!DELETE FROM t WHERE id = 2", "1"),
        ("FETCH h", "2"),
    ]);
    tx.commit().unwrap();
    session(&s, &[("FETCH a", &gone("a")), ("FETCH h", "3"), ("!UPDATE t SET name = 'x' WHERE id = 3", "1"), ("FETCH h", "4")]);
    let mut tx = s.begin().unwrap();
    inside(&mut tx, &[("!DECLARE x CURSOR WITH HOLD FOR SELECT 1", "0"), ("!UPDATE t SET name = 'x' WHERE CURRENT OF h", "24000 cursor \"h\" is held from a previous transaction")]);
    tx.rollback();
    session(&s, &[("FETCH x", &gone("x")), ("FETCH h", "5"), ("!CLOSE h", "0"), ("FETCH h", &gone("h"))]);

    let mut tx = s.begin().unwrap();
    inside(&mut tx, &[("!DECLARE a CURSOR FOR SELECT id FROM t ORDER BY id", "0"), ("FETCH a", "1")]);
    tx.savepoint("one").unwrap();
    inside(&mut tx, &[("!DECLARE b CURSOR FOR SELECT 1", "0"), ("FETCH a", "3")]);
    tx.rollback_to("one").unwrap();
    // pozycja się nie cofa
    inside(&mut tx, &[("FETCH a", "4"), ("FETCH b", &gone("b"))]);
    drop(tx);
    session(&s, &[("!DECLARE h CURSOR WITH HOLD FOR SELECT 1", "0"), ("!DISCARD ALL", "0"), ("FETCH h", &gone("h"))]);
}

#[test]
fn current_of() {
    let db = sample();
    run(&db, "CREATE TABLE p (a int, b text, n int, PRIMARY KEY (a, b));; INSERT INTO p VALUES (1, 'x', 0), (1, 'y', 0), (2, 'x', 0);; \
              CREATE TABLE free (a int);; INSERT INTO free VALUES (1);; CREATE VIEW v AS SELECT * FROM t");
    let h = SessionHandle::default();
    let s = db.attach(&h);
    let mut tx = s.begin().unwrap();
    inside(&mut tx, &[
        ("!DECLARE c CURSOR FOR SELECT name FROM t WHERE id > 1 ORDER BY id", "0"),
        ("!UPDATE t SET name = 'B' WHERE CURRENT OF c", "24000 cursor \"c\" is not positioned on a row"),
        ("FETCH c", "b"),
        ("UPDATE t SET name = 'B' WHERE CURRENT OF c RETURNING *", "2|B"),
        ("FETCH c", "c"),
        ("!DELETE FROM t WHERE CURRENT OF c", "1"),
        ("!DELETE FROM t WHERE CURRENT OF c", "0"),
        ("SELECT * FROM t ORDER BY id", "1|a;2|B;4|d;5|e"),
        ("!UPDATE p SET n = 1 WHERE CURRENT OF c", "24000 cursor \"c\" is not a simply updatable scan of table \"p\""),
        ("!UPDATE free SET a = 1 WHERE CURRENT OF c", "0A000 WHERE CURRENT OF requires a primary key on table \"free\""),
        ("!UPDATE v SET name = 'x' WHERE CURRENT OF c", "0A000 WHERE CURRENT OF on a view is not supported"),
        ("!UPDATE t SET name = 'x' WHERE CURRENT OF nope", "34000 cursor \"nope\" does not exist"),
        ("SELECT * FROM t WHERE CURRENT OF c", "42601 syntax error at or near \"OF\""),
        ("!DECLARE j CURSOR FOR SELECT p.*, t.name FROM p LEFT JOIN t ON t.id = p.a + 1 ORDER BY a, b", "0"),
        ("FETCH 2 FROM j", "1|x|0|B;1|y|0|B"),
        ("UPDATE p SET n = 7 WHERE CURRENT OF j RETURNING *", "1|y|7"),
        ("UPDATE t SET name = 'z' WHERE CURRENT OF j RETURNING *", "2|z"),
        ("FETCH j", "2|x|0|NULL"),
        ("!UPDATE t SET name = 'z' WHERE CURRENT OF j", "24000 cursor \"j\" is not positioned on a row"),
        ("!DECLARE g CURSOR FOR SELECT count(*) FROM t", "0"),
        ("FETCH g", "4"),
        ("!UPDATE t SET name = 'z' WHERE CURRENT OF g", "24000 cursor \"g\" is not a simply updatable scan of table \"t\""),
        ("!DECLARE d CURSOR FOR SELECT DISTINCT name FROM t", "0"),
        ("FETCH d", "a"),
        ("!UPDATE t SET name = 'z' WHERE CURRENT OF d", "24000 cursor \"d\" is not a simply updatable scan of table \"t\""),
    ]);
    // ten sam tekst instrukcji trafia za każdym razem w inny wiersz
    inside(&mut tx, &[("!DECLARE k CURSOR FOR SELECT id FROM t ORDER BY id", "0")]);
    for _ in 0..4 {
        inside(&mut tx, &[("!MOVE k", "1"), ("!UPDATE t SET name = 'k' || id WHERE CURRENT OF k", "1")]);
    }
    inside(&mut tx, &[("SELECT string_agg(name, ',' ORDER BY id) FROM t", "k1,k2,k4,k5")]);
}

#[test]
fn from_functions() {
    let db = sample();
    run(&db, "CREATE FUNCTION f() RETURNS refcursor LANGUAGE plpgsql AS $$ DECLARE c refcursor; BEGIN OPEN c FOR SELECT * FROM t ORDER BY id; RETURN c; END $$;; \
              CREATE FUNCTION g(c refcursor, n int) RETURNS refcursor LANGUAGE plpgsql AS $$ BEGIN OPEN c SCROLL FOR EXECUTE 'SELECT id FROM t WHERE id <= $1 ORDER BY id' USING n; RETURN c; END $$;; \
              CREATE FUNCTION next(c refcursor) RETURNS int LANGUAGE plpgsql AS $$ DECLARE n int; BEGIN FETCH c INTO n; RETURN n; END $$;; \
              CREATE FUNCTION pair() RETURNS SETOF refcursor LANGUAGE plpgsql AS $$ DECLARE a refcursor := 'one'; b CURSOR FOR SELECT 2; BEGIN OPEN a FOR SELECT 1; RETURN NEXT a; b := 'two'; OPEN b; RETURN NEXT b; END $$;; \
              CREATE FUNCTION total() RETURNS int LANGUAGE plpgsql AS $$ DECLARE c refcursor := f(); r record; s int := 0; BEGIN LOOP FETCH c INTO r; EXIT WHEN NOT FOUND; s := s + r.id; END LOOP; CLOSE c; RETURN s; END $$;; \
              CREATE FUNCTION mark() RETURNS text LANGUAGE plpgsql AS $$ DECLARE c CURSOR (n int) FOR SELECT * FROM t WHERE id > n ORDER BY id; BEGIN FOR r IN c(3) LOOP UPDATE t SET name = upper(r.name) WHERE CURRENT OF c; END LOOP; RETURN coalesce(c::text, 'null'); END $$");
    let h = SessionHandle::default();
    let s = db.attach(&h);
    let mut tx = s.begin().unwrap();
    inside(&mut tx, &[
        ("SELECT f()", "<unnamed portal 1>"),
        ("FETCH 2 FROM \"<unnamed portal 1>\"", "1|a;2|b"),
        ("SELECT next('<unnamed portal 1>')", "3"),
        ("SELECT g('mine', 2)", "mine"),
        ("FETCH ALL FROM mine", "1;2"),
        ("FETCH FIRST FROM mine", "1"),
        ("SELECT g('mine', 2)", "42P03 cursor \"mine\" already in use"),
        ("SELECT pg_typeof(f())", "refcursor"),
        ("SELECT * FROM pair()", "one;two"),
        ("FETCH ALL FROM one", "1"),
        ("FETCH ALL FROM two", "2"),
        ("SELECT next(NULL)", "22004 cursor variable \"c\" is null"),
        ("SELECT next('nope')", "34000 cursor \"nope\" does not exist"),
        ("SELECT total()", "15"),
        ("SELECT mark()", "null"),
        ("SELECT name FROM t ORDER BY id", "a;b;c;D;E"),
    ]);
    tx.commit().unwrap();
    session(&s, &[("SELECT count(*) FROM pg_cursors", "0"), ("SELECT total()", "15"), ("SELECT f() IS NULL", "false")]);
    // bez sesji kursor żyje do końca wywołania
    assert_eq!(text(db.query("SELECT total()", &[])), "15");
    assert_eq!(text(db.query("SELECT g('mine', 1), next('mine')", &[])), "34000 cursor \"mine\" does not exist");
}

#[test]
fn inside_plpgsql() {
    let db = sample();
    let h = SessionHandle::default();
    let s = db.attach(&h);
    let check = |body: &str, want: &str| {
        s.execute(&format!("CREATE OR REPLACE FUNCTION x() RETURNS text LANGUAGE plpgsql AS $$ {body} $$"), &[]).unwrap_or_else(|e| panic!("{body}: {e}"));
        assert_eq!(text(s.query("SELECT x()", &[])), want, "{body}");
    };
    // blok EXCEPTION zamyka kursory otwarte w środku
    check("DECLARE c refcursor := 'c'; d refcursor := 'd'; r int; BEGIN OPEN d FOR SELECT id FROM t ORDER BY id; \
           BEGIN OPEN c FOR SELECT 1; FETCH d INTO r; PERFORM 1 / 0; EXCEPTION WHEN division_by_zero THEN NULL; END; \
           FETCH d INTO r; OPEN c FOR SELECT 2; RETURN r; END", "2");
    // zmienna po CLOSE zachowuje nazwę
    check("DECLARE c refcursor; r int; BEGIN OPEN c FOR SELECT 1; CLOSE c; FETCH c INTO r; RETURN r; END", "34000 cursor \"<unnamed portal 1>\" does not exist");
    check("DECLARE c CURSOR FOR SELECT 1; BEGIN CLOSE c; RETURN 1; END", "22004 cursor variable \"c\" is null");
    check("DECLARE c CONSTANT refcursor := NULL; BEGIN OPEN c FOR SELECT 1; RETURN c; END", "22005 variable \"c\" is declared CONSTANT");
    check("DECLARE c CURSOR FOR SELECT id FROM t ORDER BY id; d c%TYPE; n int; BEGIN OPEN c; d := c; FETCH d INTO n; MOVE FORWARD 2 FROM c; GET DIAGNOSTICS n = ROW_COUNT; FETCH d INTO n; RETURN n; END", "4");
    check("DECLARE a refcursor[]; r int; BEGIN a[1] := 'z'; EXECUTE 'DECLARE z CURSOR FOR SELECT 7'; EXECUTE 'FETCH z' INTO r; EXECUTE 'CLOSE z'; RETURN a[1] || r::text; END", "z7");
    // pętla nie rusza zewnętrznej zmiennej o tej samej nazwie
    check("DECLARE c CURSOR FOR SELECT id FROM t; r int := 9; BEGIN FOR r IN c LOOP NULL; END LOOP; RETURN r; END", "9");
}

#[test]
fn as_a_type() {
    let db = sample();
    let h = SessionHandle::default();
    let s = db.attach(&h);
    session(&s, &[
        ("SELECT 'a'::refcursor, 'b'::text::refcursor::text", "a|b"),
        ("!CREATE TABLE r (c refcursor)", "0A000 type refcursor is supported only in expressions and functions, not as a stored value"),
        ("SELECT 'a'::refcursor || 'x', 'x' || 'a'::refcursor", "ax|xa"),
        ("SELECT 'a'::refcursor = 'a'::refcursor", "42883 operator does not exist: refcursor = refcursor"),
        ("SELECT 1790::regtype, 'refcursor[]'::regtype::oid", "refcursor|2201"),
    ]);
}

/// Losowe przejścia wobec prostego modelu: wiersze 1..n i pozycja 0..n+1.
#[test]
fn random_walks() {
    let rounds: u64 = std::env::var("JADEITE_CURSOR_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(60);
    let mut seed: u64 = std::env::var("JADEITE_CURSOR_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(0x9e37_79b9);
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let db = Db::memory().unwrap();
    let h = SessionHandle::default();
    let s = db.attach(&h);
    let mut tx = s.begin().unwrap();
    for _ in 0..rounds {
        let n = next(7) as i64;
        tx.execute(&format!("DECLARE c CURSOR FOR SELECT * FROM generate_series(1, {n})"), &[]).unwrap();
        let mut pos = 0i64;
        for _ in 0..40 {
            let k = next(9) as i64 - 4;
            let (dir, rows) = match next(4) {
                0 => {
                    pos = if k >= 0 { k.min(n + 1) } else { (n + 1 + k).max(0) };
                    (format!("ABSOLUTE {k}"), vec![pos])
                }
                1 => {
                    pos = (pos + k).clamp(0, n + 1);
                    (format!("RELATIVE {k}"), vec![pos])
                }
                d => {
                    let k = if next(6) == 0 { 100 } else { k };
                    let step = if d == 2 { k } else { -k };
                    let list = match step {
                        0 => vec![pos],
                        k if k > 0 => (pos + 1..=(pos + k).min(n)).collect(),
                        k => ((pos + k).max(1)..pos).rev().collect(),
                    };
                    pos = (pos + step).clamp(0, n + 1);
                    let count = if k == 100 { "ALL".into() } else { k.to_string() };
                    (format!("{} {count}", if d == 2 { "FORWARD" } else { "BACKWARD" }), list)
                }
            };
            let want: Vec<String> = rows.into_iter().filter(|r| (1..=n).contains(r)).map(|r| r.to_string()).collect();
            if next(3) == 0 {
                assert_eq!(count(tx.execute(&format!("MOVE {dir} FROM c"), &[])), want.len().to_string(), "MOVE {dir}, {n} rows");
            } else {
                assert_eq!(text(tx.query(&format!("FETCH {dir} FROM c"), &[])), want.join(";"), "FETCH {dir}, {n} rows");
            }
        }
        tx.execute("CLOSE c", &[]).unwrap();
    }
}
