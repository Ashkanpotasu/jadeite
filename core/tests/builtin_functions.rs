//! Funkcje wbudowane dodane w 0.11.0 (23b). Wyniki zwykłych wyrażeń porównuje z PostgreSQL plik `data/postgres/functions.sql`;
//! tu jest to, czego jedno wyrażenie nie pokaże: losowość, sesje, blokady doradcze, własne funkcje o tych samych nazwach.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use jadeite::{Db, Options, Session, Value};

fn one(s: &Session, sql: &str) -> String {
    let row = s.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}")).next().unwrap().unwrap_or_else(|e| panic!("{sql}: {e}"));
    row[0].to_string()
}

fn code(s: &Session, sql: &str) -> String {
    let r = s.query(sql, &[]).and_then(|rows| rows.collect::<Result<Vec<_>, _>>());
    r.err().unwrap_or_else(|| panic!("{sql} should fail")).sqlstate().to_string()
}

#[test]
fn setseed_repeats_random_numbers() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let draw = |s: &Session| {
        s.query("SELECT setseed(0.42)", &[]).unwrap().for_each(|r| drop(r.unwrap()));
        ["random()", "random(1, 1000000)", "random(1.00, 9.99)", "random_normal()"].map(|e| one(s, &format!("SELECT {e}")))
    };
    let first = draw(&s);
    assert_eq!(first, draw(&s));
    assert_eq!(first, draw(&db.session()));
    // sesja bez ziarna losuje z systemu
    assert_ne!(one(&db.session(), "SELECT random()"), one(&db.session(), "SELECT random()"));
    assert_eq!(code(&s, "SELECT setseed(2)"), "22023");
    assert_eq!(db.query("SELECT setseed(0)", &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).unwrap_err().sqlstate(), "0A000");
}

#[test]
fn random_ranges_stay_in_bounds() {
    let db = Db::memory().unwrap();
    let s = db.session();
    for (sql, expected) in [
        ("SELECT count(DISTINCT random(1, 6)) FROM generate_series(1, 2000)", "6"),
        ("SELECT bool_and(random(-3, 3) BETWEEN -3 AND 3) FROM generate_series(1, 500)", "true"),
        ("SELECT bool_and(random(0.10, 0.25) BETWEEN 0.10 AND 0.25) FROM generate_series(1, 500)", "true"),
        ("SELECT count(DISTINCT random(0.1, 0.4)) FROM generate_series(1, 500)", "4"),
        ("SELECT scale(random(1, 2.500))", "3"),
        ("SELECT random(7, 7)", "7"),
        ("SELECT bool_and(random(-9223372036854775808, 9223372036854775807) IS NOT NULL) FROM generate_series(1, 50)", "true"),
        ("SELECT count(DISTINCT random(date '2026-01-01', date '2026-01-03')) FROM generate_series(1, 300)", "3"),
        ("SELECT random(min => 5, max => 5)", "5"),
    ] {
        assert_eq!(one(&s, sql), expected, "{sql}");
    }
    assert_eq!(code(&s, "SELECT make_timestamptz(2026, 1, 1, 0, 0, 0, '+ß')"), "22023");
    assert_eq!(code(&s, "SELECT random(2, 1)"), "22023");
    assert_eq!(code(&s, "SELECT random(2.5, 1.5)"), "22023");
}

#[test]
fn clocks() {
    let db = Db::memory().unwrap();
    let s = db.session();
    assert_eq!(one(&s, "SELECT count(DISTINCT statement_timestamp()) FROM generate_series(1, 5000)"), "1");
    assert_ne!(one(&s, "SELECT count(DISTINCT clock_timestamp()) FROM generate_series(1, 5000)"), "1");
    let mut tx = s.begin().unwrap();
    let mut read = |sql: &str| tx.query(sql, &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    let (now, statement) = (read("SELECT now()"), read("SELECT statement_timestamp()"));
    thread::sleep(Duration::from_millis(5));
    assert_eq!(read("SELECT now()"), now);
    assert_ne!(read("SELECT statement_timestamp()"), statement); // ten sam tekst, a jednak nie z pamięci planów
    drop(tx);
    let start = Instant::now();
    assert_eq!(one(&s, "SELECT pg_sleep(0.05)"), "");
    assert!(start.elapsed() >= Duration::from_millis(50));
    assert_eq!(one(&s, "SELECT pg_sleep(-5)"), "");
}

#[test]
fn sleep_is_cancelled_by_timeout() {
    let db = Db::memory().unwrap();
    let interrupt = Arc::new(jadeite::Interrupt::default());
    let start = Instant::now();
    let r = interrupt.run(Some(Duration::from_millis(50)), || db.session().query("SELECT pg_sleep(60)", &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()));
    assert_eq!(r.unwrap_err().sqlstate(), "57014");
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn own_function_with_the_same_name() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let run = |sql: &str| {
        s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    };
    run("CREATE FUNCTION factorial(n text) RETURNS text LANGUAGE sql AS 'SELECT ''mine '' || n'");
    run("CREATE FUNCTION gcd(a integer, b text) RETURNS text LANGUAGE sql AS 'SELECT ''mine'''");
    run("CREATE FUNCTION make_date(day text) RETURNS text LANGUAGE sql AS 'SELECT ''mine '' || day'");
    run("CREATE FUNCTION date(a integer) RETURNS text LANGUAGE sql AS 'SELECT ''mine'''");
    assert_eq!(one(&s, "SELECT factorial('5'::text)"), "mine 5");
    assert_eq!(one(&s, "SELECT factorial(5)"), "120");
    assert_eq!(one(&s, "SELECT gcd(4, '6'::text)"), "mine");
    assert_eq!(one(&s, "SELECT gcd(4, 6)"), "2");
    assert_eq!(one(&s, "SELECT make_date(day => 'x')"), "mine x");
    assert_eq!(one(&s, "SELECT make_date(day => 2, month => 1, year => 2026)"), "2026-01-02");
    assert_eq!(one(&s, "SELECT date(1)"), "mine");
    assert_eq!(code(&s, "SELECT gcd(true, false)"), "42883");
    assert_eq!(code(&s, "SELECT make_date(2026, 13, 1)"), "22008");
}

#[test]
fn stored_and_indexed() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let run = |sql: &str| {
        s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    };
    run("CREATE TABLE t (id int PRIMARY KEY, a text, h text GENERATED ALWAYS AS (encode(sha256(a::bytea), 'hex')) STORED, CHECK (a IS NFC NORMALIZED))");
    run("CREATE INDEX ON t (translate(a, 'ab', 'xy'))");
    run("INSERT INTO t (id, a) VALUES (1, 'abc'), (2, 'x')");
    assert_eq!(one(&s, "SELECT id FROM t WHERE translate(a, 'ab', 'xy') = 'xyc'"), "1");
    assert_eq!(one(&s, "SELECT left(h, 8) FROM t WHERE id = 1"), "ba7816bf");
    let fails = |sql: &str| s.execute(sql, &[]).unwrap_err().sqlstate().to_string();
    assert_eq!(fails("INSERT INTO t (id, a) VALUES (3, E'a\\u0301')"), "23514");
    // wynik zależy od chwili, losu albo strefy sesji, więc indeks byłby zepsuty
    for e in ["random(1, id)", "clock_timestamp()", "make_timestamptz(id, 1, 1, 0, 0, 0)", "statement_timestamp()"] {
        assert_eq!(fails(&format!("CREATE INDEX ON t (({e}))")), "42P17", "{e}");
    }
    // dwa różne wykonania tego samego INSERT-u: wartość domyślna nie może zostać w zapamiętanym planie
    run("CREATE TABLE d (id int PRIMARY KEY, s timestamptz DEFAULT statement_timestamp(), c timestamptz DEFAULT clock_timestamp())");
    for id in 0..5 {
        s.execute("INSERT INTO d (id) VALUES ($1)", &[Value::Integer(id)]).unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(one(&s, "SELECT count(DISTINCT s) || ' ' || count(DISTINCT c) FROM d"), "5 5");
    run("CREATE VIEW v AS SELECT overlaps_test FROM (SELECT (date '2026-01-01', date '2026-02-01') OVERLAPS (date '2026-01-10', interval '1 day') AS overlaps_test) q");
    assert_eq!(one(&s, "SELECT * FROM v"), "true");
}

#[test]
fn pair_aggregates_match_their_definition() {
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("CREATE TABLE p (g int, y double precision, x double precision)", &[]).unwrap();
    s.execute("INSERT INTO p SELECT i % 3, i * 2 + 1 + (i % 5), i FROM generate_series(1, 90) i", &[]).unwrap();
    s.execute("INSERT INTO p VALUES (0, NULL, 5), (0, 5, NULL)", &[]).unwrap();
    let near = "SELECT bool_and(ok) FROM (SELECT g, \
        abs(regr_slope(y, x) - covar_pop(y, x) / var_pop(x) FILTER (WHERE y IS NOT NULL)) < 1e-9 \
        AND abs(corr(y, x) - covar_samp(y, x) / (stddev(x) FILTER (WHERE y IS NOT NULL) * stddev(y) FILTER (WHERE x IS NOT NULL))) < 1e-9 \
        AND abs(regr_r2(y, x) - corr(y, x) ^ 2) < 1e-9 AND regr_count(y, x) = 30 \
        AND abs(regr_intercept(y, x) - (regr_avgy(y, x) - regr_slope(y, x) * regr_avgx(y, x))) < 1e-9 AS ok FROM p GROUP BY g) q";
    assert_eq!(one(&s, near), "true");
    // w oknie z ruchomym początkiem liczone od nowa
    let window = "SELECT bool_and(w = r) FROM (SELECT covar_pop(y, x) OVER (ORDER BY x ROWS BETWEEN 2 PRECEDING AND CURRENT ROW) AS w, \
        (SELECT covar_pop(b.y, b.x) FROM p b WHERE b.x BETWEEN a.x - 2 AND a.x) AS r FROM p a WHERE y IS NOT NULL AND x IS NOT NULL) q";
    assert_eq!(one(&s, window), "true");
    assert_eq!(one(&s, "SELECT bit_xor(DISTINCT v) FROM (VALUES (5), (5), (3)) t(v)"), "6");
    assert_eq!(one(&s, "SELECT any_value(v ORDER BY v DESC) FROM (VALUES (NULL), (1), (3)) t(v)"), "3");
}

// ---------------------------------------------------------------- blokady doradcze

#[test]
fn advisory_locks_belong_to_the_session() {
    let db = Db::memory().unwrap();
    let (a, b) = (db.session(), db.session());
    let try_b = |sql: &str| one(&b, sql);
    one(&a, "SELECT pg_advisory_lock(1)");
    one(&a, "SELECT pg_advisory_lock(1)");
    assert_eq!(try_b("SELECT pg_try_advisory_lock(1)"), "false");
    assert_eq!(try_b("SELECT pg_try_advisory_lock(0, 1)"), "true"); // dwie liczby to inna przestrzeń numerów
    assert_eq!(one(&a, "SELECT pg_advisory_unlock(1)"), "true");
    assert_eq!(try_b("SELECT pg_try_advisory_lock_shared(1)"), "false"); // wzięta dwa razy
    assert_eq!(one(&a, "SELECT pg_advisory_unlock(1)"), "true");
    assert_eq!(one(&a, "SELECT pg_advisory_unlock(1)"), "false");
    // współdzielone
    one(&a, "SELECT pg_advisory_lock_shared(1)");
    assert_eq!(try_b("SELECT pg_try_advisory_lock_shared(1)"), "true");
    assert_eq!(try_b("SELECT pg_try_advisory_lock(1)"), "false");
    one(&a, "SELECT pg_advisory_unlock_all()");
    assert_eq!(try_b("SELECT pg_try_advisory_lock(1)"), "true");
    // koniec sesji zwalnia wszystko
    drop(b);
    assert_eq!(one(&a, "SELECT pg_try_advisory_lock(1)"), "true");
    assert_eq!(one(&a, "SELECT pg_advisory_lock(NULL) IS NULL"), "true");
    assert_eq!(code(&a, "SELECT pg_advisory_lock('x'::text)"), "42883");
    assert_eq!(db.query("SELECT pg_advisory_lock(1)", &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).unwrap_err().sqlstate(), "0A000");
}

#[test]
fn transaction_locks_end_with_the_transaction() {
    let db = Db::memory().unwrap();
    let (a, b) = (db.session(), db.session());
    let free = |k: i32| {
        let got = one(&b, &format!("SELECT pg_try_advisory_lock({k})")) == "true";
        if got {
            one(&b, &format!("SELECT pg_advisory_unlock({k})"));
        }
        got
    };
    one(&a, "SELECT pg_advisory_xact_lock(1)");
    assert!(free(1), "autocommit: the statement is the transaction");
    // w trakcie czytania wyniku instrukcja jeszcze trwa
    let mut rows = a.query("SELECT pg_advisory_xact_lock(1), i FROM generate_series(1, 3) i", &[]).unwrap();
    rows.next().unwrap().unwrap();
    assert!(!free(1));
    drop(rows);
    assert!(free(1));

    let mut tx = a.begin().unwrap();
    for sql in ["SELECT pg_advisory_xact_lock(1)", "SELECT pg_advisory_lock(9)"] {
        tx.query(sql, &[]).unwrap().for_each(|r| drop(r.unwrap()));
    }
    assert!(!free(1));
    tx.execute("SAVEPOINT s", &[]).unwrap();
    for sql in ["SELECT pg_advisory_xact_lock(1)", "SELECT pg_advisory_xact_lock(2)", "SELECT pg_advisory_lock(3)"] {
        tx.query(sql, &[]).unwrap().for_each(|r| drop(r.unwrap()));
    }
    tx.execute("ROLLBACK TO s", &[]).unwrap();
    assert!(!free(1), "taken before the savepoint");
    assert!(free(2), "taken after the savepoint");
    assert!(!free(3), "session locks ignore rollback");
    assert_eq!(tx.query("SELECT pg_advisory_unlock(1)", &[]).unwrap().next().unwrap().unwrap()[0], Value::Boolean(false));
    tx.commit().unwrap();
    assert!(free(1));
    assert!(!free(9));
}

/// Wynik zapytania w środku funkcji nie kończy instrukcji, więc blokada musi dotrwać do commitu.
#[test]
fn transaction_locks_inside_functions() {
    let db = Db::memory().unwrap();
    let (a, b) = (db.session(), db.session());
    a.execute("CREATE TABLE seen (step text, free boolean)", &[]).unwrap();
    let check = |k: i32| one(&b, &format!("SELECT pg_try_advisory_xact_lock({k})"));
    a.execute(
        "CREATE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN \
         PERFORM pg_advisory_xact_lock(5); FOR r IN SELECT 1 LOOP END LOOP; PERFORM pg_sleep(0.4); INSERT INTO seen VALUES ('x', true); RETURN 1; END $$",
        &[],
    )
    .unwrap();
    thread::scope(|t| {
        t.spawn(|| assert_eq!(one(&a, "SELECT f()"), "1"));
        thread::sleep(Duration::from_millis(150));
        assert_eq!(check(5), "false");
    });
    assert_eq!(check(5), "true");
    // blok EXCEPTION cofa blokady założone w nim
    a.execute("DO $$ BEGIN BEGIN PERFORM pg_advisory_xact_lock(6); RAISE EXCEPTION 'x'; EXCEPTION WHEN OTHERS THEN NULL; END; PERFORM pg_sleep(0); END $$", &[]).unwrap();
    assert_eq!(check(6), "true");
}

#[test]
fn waiting_deadlock_and_mutual_exclusion() {
    let db = Arc::new(Db::memory_with(Options::default()).unwrap());
    // wzajemne wykluczanie: licznik bez blokady gubiłby zmiany
    let inside = AtomicU32::new(0);
    thread::scope(|t| {
        for _ in 0..4 {
            t.spawn(|| {
                let s = db.session();
                for _ in 0..25 {
                    one(&s, "SELECT pg_advisory_lock(77)");
                    assert_eq!(inside.fetch_add(1, Ordering::SeqCst), 0);
                    thread::yield_now();
                    inside.fetch_sub(1, Ordering::SeqCst);
                    assert_eq!(one(&s, "SELECT pg_advisory_unlock(77)"), "true");
                }
            });
        }
    });
    // zakleszczenie: dokładnie jedna z dwóch sesji dostaje błąd, druga dostaje blokadę
    let gate = std::sync::Barrier::new(2);
    let errors: u32 = thread::scope(|t| {
        let work = |mine: i32, other: i32| {
            let (db, gate) = (&db, &gate);
            move || {
                let s = db.session();
                one(&s, &format!("SELECT pg_advisory_lock({mine})"));
                gate.wait();
                let r = s.query(&format!("SELECT pg_advisory_lock({other})"), &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>());
                match r {
                    Ok(_) => 0,
                    Err(e) => {
                        assert_eq!(e.sqlstate(), "40P01");
                        1
                    }
                }
            }
        };
        let (a, b) = (t.spawn(work(1, 2)), t.spawn(work(2, 1)));
        a.join().unwrap() + b.join().unwrap()
    });
    assert_eq!(errors, 1);
}
