//! Kilku piszących naraz (0.13.0, krok 25d): transakcje z `Session::begin_concurrent`, które oddają pisarza między instrukcjami.
//!
//! Z `busy_timeout` równym zero transakcja, która trafi na cudzą blokadę, od razu dostaje błąd. Dzięki temu kilka transakcji można przeplatać
//! w jednym wątku i porównywać z prostym modelem (`interleaved_transactions_match_model`). `JADEITE_WRITERS_ROUNDS` i `JADEITE_WRITERS_SEED`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Barrier;
use std::time::{Duration, Instant};

use jadeite::{Db, Error, Options, Session, Transaction, Value};

fn options(timeout: Duration) -> Options {
    Options { concurrent_writes: true, busy_timeout: timeout, ..Options::default() }
}

/// Baza, w której zajęty wiersz od razu daje błąd.
fn impatient() -> Db {
    Db::memory_with(options(Duration::ZERO)).unwrap()
}

fn patient() -> Db {
    Db::memory_with(options(Duration::from_secs(20))).unwrap()
}

fn run(db: &Db, sql: &str) {
    for s in sql.split(';').filter(|s| !s.trim().is_empty()) {
        db.execute(s, &[]).unwrap_or_else(|e| panic!("{s}: {e}"));
    }
}

fn exec(tx: &mut Transaction, sql: &str) -> u64 {
    tx.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn text(rows: jadeite::Rows) -> String {
    rows.map(|r| r.unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join(",")).collect::<Vec<_>>().join(" ")
}

fn all(db: &Db, sql: &str) -> String {
    text(db.query(sql, &[]).unwrap())
}

fn seen(tx: &mut Transaction, sql: &str) -> String {
    text(tx.query(sql, &[]).unwrap())
}

fn code(e: Error) -> String {
    match e {
        Error::Busy => "busy".into(),
        e => e.sqlstate().to_string(),
    }
}

fn fails(tx: &mut Transaction, sql: &str) -> String {
    code(tx.execute(sql, &[]).map(|n| panic!("{sql} changed {n} rows")).unwrap_err())
}

fn temp(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("jadeite-writers-{name}-{}.jdt", std::process::id()));
    remove(&path);
    path
}

fn remove(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

#[test]
fn both_transactions_write_and_see_commits() {
    let db = impatient();
    run(&db, "CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 10), (2, 20)");
    let (sa, sb) = (db.session(), db.session());
    let (mut a, mut b) = (sa.begin_concurrent().unwrap(), sb.begin_concurrent().unwrap());
    exec(&mut a, "UPDATE t SET n = 11 WHERE id = 1");
    exec(&mut b, "UPDATE t SET n = 21 WHERE id = 2");
    exec(&mut a, "INSERT INTO t VALUES (3, 30)");
    exec(&mut b, "INSERT INTO t VALUES (4, 40)");
    assert_eq!(seen(&mut a, "SELECT * FROM t ORDER BY id"), "1,11 2,20 3,30");
    assert_eq!(seen(&mut b, "SELECT * FROM t ORDER BY id"), "1,10 2,21 4,40");
    assert_eq!(all(&db, "SELECT * FROM t ORDER BY id"), "1,10 2,20");
    run(&db, "INSERT INTO t VALUES (5, 50)"); // zwykła instrukcja też nie czeka
    a.commit().unwrap();
    assert_eq!(seen(&mut b, "SELECT * FROM t ORDER BY id"), "1,11 2,21 3,30 4,40 5,50"); // READ COMMITTED
    b.commit().unwrap();
    assert_eq!(all(&db, "SELECT * FROM t ORDER BY id"), "1,11 2,21 3,30 4,40 5,50");
    db.check_integrity().unwrap();
}

#[test]
fn off_by_default() {
    let db = Db::memory_with(Options { busy_timeout: Duration::ZERO, ..Options::default() }).unwrap();
    run(&db, "CREATE TABLE t (id INT PRIMARY KEY)");
    let (sa, sb) = (db.session(), db.session());
    let _a = sa.begin_concurrent().unwrap();
    assert!(matches!(sb.begin_concurrent(), Err(Error::Busy)));
}

#[test]
fn conflicts_on_rows_and_values() {
    let db = impatient();
    run(&db, "CREATE TABLE p (id INT PRIMARY KEY, u INT UNIQUE, d INT UNIQUE DEFERRABLE INITIALLY DEFERRED, v TEXT);
        CREATE TABLE c (id INT PRIMARY KEY, p INT REFERENCES p);
        CREATE TABLE r (room INT, span int4range, EXCLUDE USING gist (room WITH =, span WITH &&));
        CREATE TABLE area (floor INT, place box, EXCLUDE USING gist (floor WITH =, place WITH &&));
        CREATE UNIQUE INDEX part ON p (lower(v)) WHERE id < 100;
        INSERT INTO p VALUES (1, 1, 1, 'a'), (2, 2, 2, 'b'), (3, 3, 3, 'c')");
    // co robi pierwsza transakcja, co druga, i czy druga musi poczekać
    let cases = [
        ("UPDATE p SET v = 'x' WHERE id = 1", "UPDATE p SET v = 'y' WHERE id = 1", true),
        ("UPDATE p SET v = 'x' WHERE id = 1", "DELETE FROM p WHERE id = 1", true),
        ("UPDATE p SET v = 'x' WHERE id = 1", "UPDATE p SET v = 'y' WHERE id = 2", false),
        ("UPDATE p SET v = 'x' WHERE id = 1", "UPDATE p SET v = 'X' WHERE id = 2", true),
        ("UPDATE p SET v = 'x' WHERE id = 1", "UPDATE p SET v = 'A' WHERE id = 2", true), // 'a' może wrócić
        ("INSERT INTO p VALUES (9, 9, 9, 'q')", "INSERT INTO p VALUES (9, 8, 8, 'w')", true),
        ("INSERT INTO p VALUES (9, 9, 9, 'q')", "INSERT INTO p VALUES (8, 9, 8, 'w')", true),
        ("INSERT INTO p VALUES (9, 9, 9, 'q')", "INSERT INTO p VALUES (8, 8, 9, 'w')", true),
        ("INSERT INTO p VALUES (9, 9, 9, 'q')", "INSERT INTO p VALUES (8, 8, 8, 'Q')", true),
        ("INSERT INTO p VALUES (109, 9, 9, 'q')", "INSERT INTO p VALUES (8, 8, 8, 'Q')", false),
        ("INSERT INTO p VALUES (9, 9, 9, 'q')", "INSERT INTO p VALUES (8, 8, 8, 'w')", false),
        ("INSERT INTO p VALUES (9, 9, 9, 'q')", "INSERT INTO p VALUES (9, 8, 8, 'w') ON CONFLICT (id) DO NOTHING", true),
        ("INSERT INTO p VALUES (9, 9, 9, 'q')", "INSERT INTO p VALUES (8, 9, 8, 'w') ON CONFLICT (u) DO UPDATE SET v = 'z'", true),
        ("INSERT INTO p VALUES (1, 9, 9, 'q') ON CONFLICT (id) DO NOTHING", "UPDATE p SET v = 'y' WHERE id = 1", false),
        ("DELETE FROM p WHERE id = 3", "INSERT INTO p VALUES (3, 8, 8, 'w')", true),
        ("DELETE FROM p WHERE id = 3", "INSERT INTO p VALUES (8, 3, 8, 'w')", true),
        ("UPDATE p SET id = 7 WHERE id = 3", "INSERT INTO p VALUES (7, 8, 8, 'w')", true),
        ("UPDATE p SET id = 7 WHERE id = 3", "INSERT INTO p VALUES (3, 8, 8, 'w')", true),
        ("INSERT INTO c VALUES (1, 1)", "DELETE FROM p WHERE id = 1", true),
        ("INSERT INTO c VALUES (1, 1)", "UPDATE p SET id = 7 WHERE id = 1", true),
        ("INSERT INTO c VALUES (1, 1)", "UPDATE p SET v = 'y' WHERE id = 1", false),
        ("INSERT INTO c VALUES (1, 1)", "INSERT INTO c VALUES (2, 1)", false),
        ("DELETE FROM p WHERE id = 1", "INSERT INTO c VALUES (1, 1)", true),
        ("SELECT * FROM p WHERE id = 1 FOR UPDATE", "UPDATE p SET v = 'y' WHERE id = 1", true),
        ("SELECT * FROM p WHERE id = 1 FOR UPDATE", "SELECT * FROM p WHERE id = 1 FOR UPDATE", true),
        ("SELECT * FROM p WHERE id = 1 FOR UPDATE", "UPDATE p SET v = 'y' WHERE id = 2", false),
        ("INSERT INTO r VALUES (1, '[1,5)')", "INSERT INTO r VALUES (1, '[3,9)')", true),
        ("INSERT INTO r VALUES (1, '[1,5)')", "INSERT INTO r VALUES (2, '[3,9)')", false),
        ("INSERT INTO area VALUES (1, '(2,2),(0,0)')", "INSERT INTO area VALUES (1, '(3,3),(1,1)')", true),
        ("INSERT INTO area VALUES (1, '(2,2),(0,0)')", "INSERT INTO area VALUES (2, '(3,3),(1,1)')", false),
        ("DELETE FROM p", "INSERT INTO p VALUES (8, 8, 8, 'w')", false),
        ("DELETE FROM p", "UPDATE p SET v = 'y' WHERE id = 1", true),
        ("SELECT pg_advisory_xact_lock(1)", "SELECT pg_try_advisory_xact_lock(1)", false),
    ];
    let step = |tx: &mut Transaction, sql: &str| match sql.starts_with("SELECT") {
        true => tx.query(sql, &[]).map(drop),
        false => tx.execute(sql, &[]).map(drop),
    };
    for (first, second, waits) in cases {
        for second_alone in [false, true] {
            let (sa, sb) = (db.session(), db.session());
            let mut a = sa.begin_concurrent().unwrap();
            step(&mut a, first).unwrap_or_else(|e| panic!("{first}: {e}"));
            let got = if second_alone {
                // zwykła instrukcja: zatwierdzona od razu, więc jej skutki trzeba cofnąć
                if !waits || second.starts_with("SELECT") {
                    continue;
                }
                sb.execute(second, &[]).map(drop)
            } else {
                step(&mut sb.begin_concurrent().unwrap(), second)
            };
            let got = got.map_err(code);
            assert_eq!(got, if waits { Err("busy".into()) } else { Ok(()) }, "{first} / {second} (alone: {second_alone})");
            a.rollback();
        }
    }
    db.check_integrity().unwrap();
    assert_eq!(all(&db, "SELECT * FROM p ORDER BY id"), "1,1,1,a 2,2,2,b 3,3,3,c");
}

/// Druga transakcja czeka, aż pierwsza się skończy, i liczy na nowej wartości.
#[test]
fn waiting_for_a_row() {
    let db = patient();
    run(&db, "CREATE TABLE t (id INT PRIMARY KEY, n INT, u INT UNIQUE); INSERT INTO t VALUES (1, 0, 1)");
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                let session = db.session();
                for i in 0..25 {
                    let mut tx = session.begin_concurrent().unwrap();
                    exec(&mut tx, "UPDATE t SET n = n + 1 WHERE id = 1");
                    if i % 5 == 0 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    tx.commit().unwrap();
                }
            });
        }
    });
    assert_eq!(all(&db, "SELECT n FROM t"), "200");
    // powtórzenie wartości wychodzi dopiero, gdy pierwsza transakcja się zatwierdzi
    for (commit, expected) in [(false, Ok(1)), (true, Err("23505".to_string()))] {
        let (sa, sb) = (db.session(), db.session());
        let mut a = sa.begin_concurrent().unwrap();
        exec(&mut a, "INSERT INTO t VALUES (5, 0, 5)");
        std::thread::scope(|s| {
            let other = s.spawn(|| {
                let mut b = sb.begin_concurrent().unwrap();
                let result = b.execute("INSERT INTO t VALUES (6, 0, 5)", &[]).map_err(code);
                b.rollback();
                result
            });
            std::thread::sleep(Duration::from_millis(50));
            assert!(!other.is_finished());
            if commit { a.commit().unwrap() } else { a.rollback() }
            assert_eq!(other.join().unwrap(), expected);
        });
    }
}

#[test]
fn deadlock_is_reported() {
    let db = patient();
    run(&db, "CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 0), (2, 0)");
    let both = Barrier::new(2);
    let results: Vec<Result<(), String>> = std::thread::scope(|s| {
        let run = |first: &'static str, second: &'static str| {
            let (db, both) = (&db, &both);
            s.spawn(move || {
                let session = db.session();
                let mut tx = session.begin_concurrent().unwrap();
                exec(&mut tx, first);
                both.wait();
                tx.execute(second, &[]).map_err(code)?;
                tx.commit().map_err(code)
            })
        };
        let one = run("UPDATE t SET n = n + 1 WHERE id = 1", "UPDATE t SET n = n + 1 WHERE id = 2");
        let two = run("UPDATE t SET n = n + 1 WHERE id = 2", "UPDATE t SET n = n + 1 WHERE id = 1");
        vec![one.join().unwrap(), two.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "{results:?}");
    assert!(results.contains(&Err("40P01".into())), "{results:?}");
    assert_eq!(all(&db, "SELECT n FROM t ORDER BY id"), "1 1");
}

#[test]
fn savepoints_and_errors() {
    let db = impatient();
    run(&db, "CREATE TABLE t (id INT PRIMARY KEY, v TEXT)");
    let (sa, sb) = (db.session(), db.session());
    let (mut a, mut b) = (sa.begin_concurrent().unwrap(), sb.begin_concurrent().unwrap());
    exec(&mut a, "INSERT INTO t VALUES (1, 'a')");
    exec(&mut a, "SAVEPOINT s");
    exec(&mut a, "INSERT INTO t VALUES (2, 'a')");
    assert_eq!(fails(&mut a, "INSERT INTO t VALUES (1, 'again')"), "23505");
    // po błędzie pisarz nie zostaje w ręku transakcji, która czeka na ROLLBACK TO
    exec(&mut b, "INSERT INTO t VALUES (10, 'b')");
    assert!(matches!(a.execute("INSERT INTO t VALUES (3, 'a')", &[]), Err(Error::TransactionAborted)));
    exec(&mut a, "ROLLBACK TO SAVEPOINT s");
    b.commit().unwrap();
    exec(&mut a, "INSERT INTO t VALUES (4, 'a')");
    exec(&mut a, "SAVEPOINT s2");
    exec(&mut a, "DELETE FROM t WHERE id = 10");
    // zmiana schematu: transakcja zostaje sama z pisarzem, a savepointy dalej działają
    exec(&mut a, "ALTER TABLE t ADD COLUMN w INT");
    exec(&mut a, "INSERT INTO t VALUES (5, 'a', 5)");
    assert!(matches!(sb.execute("INSERT INTO t VALUES (11, 'b')", &[]), Err(Error::Busy)));
    exec(&mut a, "ROLLBACK TO SAVEPOINT s2");
    assert_eq!(seen(&mut a, "SELECT * FROM t ORDER BY id"), "1,a 4,a 10,b");
    exec(&mut a, "ROLLBACK TO SAVEPOINT s");
    exec(&mut a, "INSERT INTO t VALUES (6, 'a')");
    a.commit().unwrap();
    assert_eq!(all(&db, "SELECT * FROM t ORDER BY id"), "1,a 6,a 10,b");
    db.check_integrity().unwrap();
}

/// Wyzwalacze, kaskady, PL/pgSQL z EXCEPTION i odłożone sprawdzenia przenoszą się razem z resztą zmian.
#[test]
fn triggers_cascades_and_deferred_checks() {
    let db = impatient();
    run(&db, "CREATE TABLE log (id INT GENERATED ALWAYS AS IDENTITY, what TEXT);
        CREATE TABLE p (id INT PRIMARY KEY, n INT);
        CREATE TABLE c (id INT PRIMARY KEY, p INT REFERENCES p ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED);
        INSERT INTO p VALUES (1, 1), (2, 2);
        INSERT INTO c VALUES (1, 1), (2, 1), (3, 2)");
    db.execute(
        "CREATE FUNCTION note() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            BEGIN INSERT INTO p VALUES (1, 1); INSERT INTO p VALUES (2, 1); EXCEPTION WHEN unique_violation THEN NULL; END;
            INSERT INTO log (what) VALUES (TG_OP || ' ' || coalesce(old.id, new.id)); RETURN NULL; END $$",
        &[],
    )
    .unwrap();
    run(&db, "CREATE TRIGGER t AFTER INSERT OR DELETE ON c FOR EACH ROW EXECUTE FUNCTION note()");
    let (sa, sb) = (db.session(), db.session());
    let (mut a, mut b) = (sa.begin_concurrent().unwrap(), sb.begin_concurrent().unwrap());
    exec(&mut a, "INSERT INTO c VALUES (4, 7)"); // rodzic dopiero powstanie
    exec(&mut b, "DELETE FROM p WHERE id = 1");
    exec(&mut a, "INSERT INTO p VALUES (7, 7)");
    b.commit().unwrap();
    a.commit().unwrap();
    assert_eq!(all(&db, "SELECT * FROM c ORDER BY id"), "3,2 4,7");
    assert_eq!(all(&db, "SELECT what FROM log ORDER BY what"), "DELETE 1 DELETE 2 INSERT 4");
    assert_eq!(all(&db, "SELECT count(DISTINCT id) FROM log"), "3");
    let mut a = sa.begin_concurrent().unwrap();
    exec(&mut a, "INSERT INTO c VALUES (5, 99)");
    assert_eq!(code(a.commit().unwrap_err()), "23503");
    db.check_integrity().unwrap();
}

/// Tabele bez klucza głównego: ukryte numery wierszy dwóch transakcji nigdy się nie powtarzają.
#[test]
fn hidden_row_numbers() {
    let db = impatient();
    run(&db, "CREATE TABLE t (v INT); INSERT INTO t VALUES (0)");
    let (sa, sb) = (db.session(), db.session());
    let (mut a, mut b) = (sa.begin_concurrent().unwrap(), sb.begin_concurrent().unwrap());
    for i in 1..=5 {
        for (tx, k) in [(&mut a, 10), (&mut b, 20)] {
            tx.execute("INSERT INTO t VALUES ($1), ($1 + 100)", &[Value::Integer(k + i)]).unwrap();
        }
        db.execute("INSERT INTO t VALUES ($1)", &[Value::Integer(30 + i)]).unwrap();
    }
    b.commit().unwrap();
    a.commit().unwrap();
    assert_eq!(all(&db, "SELECT count(*), count(DISTINCT v) FROM t"), "26,26");
    db.check_integrity().unwrap();
}

#[test]
fn sequences_do_not_repeat_after_reopening() {
    let path = temp("sequences");
    let open = || Db::open_with(&path, options(Duration::ZERO)).unwrap();
    let db = open();
    run(&db, "CREATE TABLE t (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, v INT); CREATE SEQUENCE s");
    let (sa, sb) = (db.session(), db.session());
    let (mut a, mut b) = (sa.begin_concurrent().unwrap(), sb.begin_concurrent().unwrap());
    exec(&mut a, "INSERT INTO t (v) VALUES (1)");
    exec(&mut b, "INSERT INTO t (v) VALUES (2), (3)");
    b.commit().unwrap(); // ma dalsze numery
    a.commit().unwrap(); // nie może zapisać starszego stanu
    let mut a = sa.begin_concurrent().unwrap();
    assert_eq!(seen(&mut a, "SELECT nextval('s'), nextval('s')"), "1,2"); // same numery, żadnej innej zmiany
    a.commit().unwrap();
    drop((sa, sb));
    db.close().unwrap();
    let db = open();
    run(&db, "INSERT INTO t (v) VALUES (4)");
    assert_eq!(all(&db, "SELECT * FROM t ORDER BY id"), "1,1 2,2 3,3 4,4");
    assert_eq!(all(&db, "SELECT nextval('s')"), "3");
    db.check_integrity().unwrap();
    db.close().unwrap();
    remove(&path);
}

/// Zmiana schematu, `TRUNCATE`, HNSW i API klucz–wartość czekają na innych piszących, a potem mają bazę dla siebie.
#[test]
fn exclusive_statements_wait_for_others() {
    let setup = |db: &Db| {
        run(db, "CREATE TABLE t (id INT PRIMARY KEY); CREATE TABLE other (id INT PRIMARY KEY); CREATE TABLE v (id INT PRIMARY KEY, e vector(2));
            CREATE INDEX ON v USING hnsw (e vector_l2_ops); INSERT INTO other VALUES (1)");
    };
    let db = impatient();
    setup(&db);
    for sql in ["CREATE TABLE x (id INT)", "TRUNCATE other", "INSERT INTO v VALUES (1, '[1,2]')", "VACUUM"] {
        for alone in [false, true] {
            if alone && sql.starts_with("INSERT") || !alone && sql == "VACUUM" {
                continue; // zwykła instrukcja z HNSW nikomu nie przeszkadza
            }
            let (sa, sb) = (db.session(), db.session());
            let mut a = sa.begin_concurrent().unwrap();
            exec(&mut a, "INSERT INTO t VALUES (1)");
            let got = if alone { sb.execute(sql, &[]) } else { sb.begin_concurrent().unwrap().execute(sql, &[]) };
            assert_eq!(got.map_err(code), Err("busy".into()), "{sql} (alone: {alone})");
        }
    }
    let sa = db.session();
    let mut a = sa.begin_concurrent().unwrap();
    // sam zablokowany wiersz nie przeszkadza w zmianie schematu (tak robi Keycloak)
    assert_eq!(seen(&mut a, "SELECT * FROM other FOR UPDATE"), "1");
    run(&db, "CREATE TABLE y (id INT); TRUNCATE t");
    assert!(matches!(db.execute("TRUNCATE other", &[]), Err(Error::Busy)));
    exec(&mut a, "INSERT INTO t VALUES (1)");
    assert!(matches!(db.begin(), Err(Error::Busy)));
    a.commit().unwrap();

    // to samo z czekaniem: DDL wykonuje się po zatwierdzeniu pierwszej transakcji, z jej zmianami
    let db = patient();
    setup(&db);
    let (sa, sb) = (db.session(), db.session());
    let mut a = sa.begin_concurrent().unwrap();
    exec(&mut a, "INSERT INTO t VALUES (1)");
    std::thread::scope(|s| {
        let other = s.spawn(|| {
            let mut b = sb.begin_concurrent().unwrap();
            exec(&mut b, "INSERT INTO other VALUES (2)");
            exec(&mut b, "ALTER TABLE t ADD COLUMN n INT NOT NULL DEFAULT 7");
            exec(&mut b, "INSERT INTO t VALUES (2, 8)");
            b.commit().unwrap();
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!other.is_finished());
        exec(&mut a, "INSERT INTO t VALUES (3)"); // kto już zaczął, może skończyć
        a.commit().unwrap();
        other.join().unwrap();
    });
    assert_eq!(all(&db, "SELECT * FROM t ORDER BY id"), "1,7 2,8 3,7");
    assert_eq!(all(&db, "SELECT * FROM other ORDER BY id"), "1 2");
    db.check_integrity().unwrap();
}

/// Czekanie na blokadę doradczą oddaje pisarza temu, kto ją ma.
#[test]
fn advisory_locks_do_not_hold_the_writer() {
    let db = patient();
    run(&db, "CREATE TABLE t (id INT PRIMARY KEY)");
    let (sa, sb) = (db.session(), db.session());
    let mut a = sa.begin_concurrent().unwrap();
    a.query("SELECT pg_advisory_xact_lock(1)", &[]).unwrap();
    std::thread::scope(|s| {
        let other = s.spawn(|| {
            let mut b = sb.begin_concurrent().unwrap();
            exec(&mut b, "INSERT INTO t VALUES (2)");
            b.query("SELECT pg_advisory_lock(7), pg_advisory_xact_lock(1)", &[]).unwrap();
            b.commit().unwrap();
        });
        std::thread::sleep(Duration::from_millis(50));
        exec(&mut a, "INSERT INTO t VALUES (1)");
        assert!(!other.is_finished());
        a.commit().unwrap();
        other.join().unwrap();
    });
    // instrukcja zaczęła się od nowa, ale blokadę sesji wzięła raz
    assert_eq!(text(sb.query("SELECT pg_advisory_unlock(7)", &[]).unwrap()), "t".replace('t', "true"));
    assert_eq!(text(sb.query("SELECT pg_advisory_unlock(7)", &[]).unwrap()), "false");
}

// ---------------------------------------------------------------- model

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 11) % n
    }
}

type Row = (Option<i64>, String);
/// Zmiany transakcji: klucz → nowy wiersz albo `None` = usunięty.
type Changes = BTreeMap<i64, Option<Row>>;

struct Writer<'db> {
    tx: Transaction<'db>,
    changes: Changes,
    savepoints: Vec<Changes>,
}

fn overlay(committed: &BTreeMap<i64, Row>, changes: &Changes) -> BTreeMap<i64, Row> {
    let mut out = committed.clone();
    for (k, c) in changes {
        match c {
            Some(r) => out.insert(*k, r.clone()),
            None => out.remove(k),
        };
    }
    out
}

fn rows(rows: jadeite::Rows) -> BTreeMap<i64, Row> {
    let row = |r: jadeite::Row| (r[0].as_i64().unwrap(), (r[1].as_i64(), r[2].as_str().unwrap().to_string()));
    rows.map(|r| row(r.unwrap())).collect()
}

const ALL: &str = "SELECT id, u, v FROM t";

/// Wiersz zmieniony przez niezatwierdzoną transakcję jest zajęty, więc widok każdej z nich to zatwierdzony stan z jej zmianami na wierzchu.
#[test]
fn interleaved_transactions_match_model() {
    let env = |name: &str, default: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
    let (rounds, seed) = (env("JADEITE_WRITERS_ROUNDS", if cfg!(debug_assertions) { 6 } else { 30 }), env("JADEITE_WRITERS_SEED", 1));
    for round in seed..seed + rounds {
        model_round(round);
    }
}

fn model_round(seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let small = seed % 3 == 0; // strony niezatwierdzonych transakcji nie mieszczą się wtedy w pamięci
    let db = Db::memory_with(Options { cache_pages: if small { 24 } else { 512 }, ..options(Duration::ZERO) }).unwrap();
    let partitioned = seed % 4 == 1;
    if partitioned {
        run(&db, "CREATE TABLE t (id BIGINT PRIMARY KEY, u BIGINT, v TEXT) PARTITION BY RANGE (id);
            CREATE TABLE t1 PARTITION OF t FOR VALUES FROM (MINVALUE) TO (300); CREATE TABLE t2 PARTITION OF t DEFAULT;
            CREATE UNIQUE INDEX ON t1 (u); CREATE INDEX ON t (left(v, 20), id)");
    } else {
        run(&db, "CREATE TABLE t (id BIGINT PRIMARY KEY, u BIGINT UNIQUE, v TEXT); CREATE INDEX ON t (left(v, 20))");
    }
    let sessions: Vec<Session> = (0..4).map(|_| db.session()).collect();
    let mut writers: Vec<Option<Writer>> = (0..4).map(|_| None).collect();
    let mut committed: BTreeMap<i64, Row> = BTreeMap::new();
    for step in 0..400 {
        let who = rng.below(5) as usize;
        let at = format!("seed {seed}, step {step}, writer {who}");
        // co robi: `k` = klucz, `row` = nowy wiersz
        let k = rng.below(600) as i64;
        let u = (!partitioned && rng.below(4) > 0).then(|| rng.below(3000) as i64);
        let len = match rng.below(12) {
            0 => 3000 + rng.below(9000) as usize,
            1..4 => 300,
            _ => 10,
        };
        let row: Row = (u, format!("{:x}", rng.next()).repeat(1 + len / 16));
        let params = [Value::BigInt(k), u.map_or(Value::Null, Value::BigInt), Value::Text(row.1.clone())];
        let kind = rng.below(14);
        let (sql, params) = match kind {
            0..6 => ("INSERT INTO t VALUES ($1, $2, $3)", &params[..]),
            6..8 => ("UPDATE t SET u = $2, v = $3 WHERE id = $1", &params[..]),
            8 => ("DELETE FROM t WHERE id = $1", &params[..1]),
            9 => ("DELETE FROM t WHERE id BETWEEN $1 AND $1 + 40", &params[..1]),
            _ => ("INSERT INTO t SELECT g, NULL, 'many' FROM generate_series($1, $1 + 60) g ON CONFLICT (id) DO NOTHING", &params[..1]),
        };
        // skutek na podanym widoku; `Err` = powtórzenie
        let apply = |view: &BTreeMap<i64, Row>| -> Result<Changes, ()> {
            let mut out = Changes::new();
            let taken = |u: Option<i64>| u.is_some() && view.iter().any(|(id, r)| *id != k && r.0 == u);
            match kind {
                0..6 if view.contains_key(&k) || taken(u) => return Err(()),
                0..6 => drop(out.insert(k, Some(row.clone()))),
                6..8 if view.contains_key(&k) && taken(u) => return Err(()),
                6..8 if view.contains_key(&k) => drop(out.insert(k, Some(row.clone()))),
                6..8 => {}
                8 => drop(view.contains_key(&k).then(|| out.insert(k, None))),
                9 => out.extend(view.range(k..=k + 40).map(|(id, _)| (*id, None))),
                _ => out.extend((k..=k + 60).filter(|id| !view.contains_key(id)).map(|id| (id, Some((None, "many".to_string()))))),
            }
            Ok(out)
        };
        if who == 4 {
            match (db.execute(sql, params), apply(&committed)) {
                (Ok(n), Ok(c)) => {
                    assert_eq!(n as usize, c.len(), "{at}: {sql}");
                    committed = overlay(&committed, &c);
                }
                (Err(e), expected) => {
                    let c = code(e);
                    assert!(c == "busy" || c == "23505" && expected.is_err(), "{at}: {sql}: {c}");
                }
                (Ok(_), Err(())) => panic!("{at}: {sql} should fail"),
            }
            continue;
        }
        let w = writers[who].get_or_insert_with(|| Writer { tx: sessions[who].begin_concurrent().unwrap(), changes: Changes::new(), savepoints: Vec::new() });
        match rng.below(16) {
            0 => {
                let w = writers[who].take().unwrap();
                w.tx.commit().unwrap_or_else(|e| panic!("{at}: commit: {e}"));
                committed = overlay(&committed, &w.changes);
                db.check_integrity().unwrap_or_else(|e| panic!("{at}: {e}"));
                assert!(rows(db.query(ALL, &[]).unwrap()) == committed, "{at}: after commit");
            }
            1 => drop(writers[who].take()),
            2 => {
                w.tx.savepoint("s").unwrap();
                w.savepoints.push(w.changes.clone());
            }
            3 if !w.savepoints.is_empty() => {
                w.tx.rollback_to("s").unwrap();
                w.changes = w.savepoints.last().unwrap().clone();
            }
            4 if step % 3 == 0 => db.checkpoint().unwrap(),
            _ => match (w.tx.execute(sql, params), apply(&overlay(&committed, &w.changes))) {
                (Ok(n), Ok(c)) => {
                    assert_eq!(n as usize, c.len(), "{at}: {sql}");
                    w.changes.extend(c);
                }
                (Err(e), expected) => {
                    let c = code(e);
                    assert!(c == "busy" || c == "40P01" || c == "23505" && expected.is_err(), "{at}: {sql}: {c}");
                    if w.savepoints.is_empty() {
                        writers[who] = None;
                    } else {
                        w.tx.rollback_to("s").unwrap();
                        w.changes = w.savepoints.last().unwrap().clone();
                    }
                }
                (Ok(_), Err(())) => panic!("{at}: {sql} should fail"),
            },
        }
        if let Some(w) = &mut writers[who] {
            let got = w.tx.query(ALL, &[]).map(rows).unwrap_or_else(|e| panic!("{at}: {e}"));
            assert!(got == overlay(&committed, &w.changes), "{at}: the transaction sees other rows");
        }
    }
    drop(writers);
    db.check_integrity().unwrap();
    assert!(rows(db.query(ALL, &[]).unwrap()) == committed, "seed {seed}: at the end");
}

/// Przelewy z wielu wątków, z przerwą w środku transakcji, obok zmian schematu: suma się nie zmienia, a baza zostaje spójna.
#[test]
fn transfers_from_many_threads() {
    let path = temp("transfers");
    let db = Db::open_with(&path, Options { sync: jadeite::SyncMode::Normal, ..options(Duration::from_secs(30)) }).unwrap();
    run(&db, "CREATE TABLE account (id INT PRIMARY KEY, n INT NOT NULL CHECK (n >= 0));
        CREATE TABLE entry (id BIGINT GENERATED ALWAYS AS IDENTITY, account INT REFERENCES account, n INT);
        CREATE INDEX ON entry (account);
        INSERT INTO account SELECT g, 1000 FROM generate_series(1, 40) g");
    let stop = Instant::now() + Duration::from_millis(1500);
    let done: u64 = std::thread::scope(|s| {
        let threads: Vec<_> = (0..8u64)
            .map(|t| {
                let db = &db;
                s.spawn(move || {
                    let (session, mut rng, mut done) = (db.session(), Rng(t * 7919 + 1), 0);
                    while Instant::now() < stop {
                        let (a, b, n) = (rng.below(40) as i32 + 1, rng.below(40) as i32 + 1, rng.below(50) as i32);
                        let result = (|| {
                            let mut tx = session.begin_concurrent()?;
                            for (id, n) in [(a, -n), (b, n)] {
                                tx.execute("UPDATE account SET n = n + $2 WHERE id = $1", &[Value::Integer(id), Value::Integer(n)])?;
                                tx.execute("INSERT INTO entry (account, n) VALUES ($1, $2)", &[Value::Integer(id), Value::Integer(n)])?;
                                if rng.below(3) == 0 {
                                    std::thread::sleep(Duration::from_micros(300));
                                }
                            }
                            tx.commit()
                        })();
                        match result {
                            Ok(()) => done += 1,
                            Err(e) => assert!(["40P01", "23514"].contains(&e.sqlstate()), "{e}"),
                        }
                    }
                    done
                })
            })
            .collect();
        s.spawn(|| {
            for i in 0..6 {
                std::thread::sleep(Duration::from_millis(200));
                run(&db, &format!("ALTER TABLE entry ADD COLUMN extra{i} INT DEFAULT {i}"));
                db.query("SELECT sum(n) FROM account", &[]).unwrap();
            }
        });
        threads.into_iter().map(|t| t.join().unwrap()).sum()
    });
    assert_eq!(all(&db, "SELECT sum(n) FROM account"), "40000");
    assert_eq!(all(&db, "SELECT count(*), sum(n), count(DISTINCT id) FROM entry"), format!("{},0,{}", done * 2, done * 2));
    assert_eq!(all(&db, "SELECT count(*) FROM account a WHERE n <> 1000 + (SELECT coalesce(sum(n), 0) FROM entry WHERE account = a.id)"), "0");
    db.check_integrity().unwrap();
    db.close().unwrap();
    remove(&path);
}
