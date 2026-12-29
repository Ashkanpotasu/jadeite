//! Blokady pojedynczych wierszy (0.7.0, 19f): `SELECT ... FOR UPDATE` tak, jak wykonuje je sterownik JDBC w READ COMMITTED
//! (blok transakcji sesji, pisarz tylko na czas instrukcji). Liczby czasu mają duży zapas, bo CI bywa wolne.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use jadeite::__ffi::SessionHandle;
use jadeite::{Db, Error, Value};

/// Połączenie JDBC w READ COMMITTED: blokady w bloku sesji, zapis w osobnej transakcji rdzenia.
struct Conn<'a> {
    db: &'a Db,
    h: SessionHandle,
}

impl<'a> Conn<'a> {
    fn new(db: &'a Db) -> Self {
        Conn { db, h: SessionHandle::default() }
    }

    fn lock(&self, sql: &str) -> Result<Vec<i64>, Error> {
        let s = self.db.attach(&self.h);
        s.open_block();
        let rows = s.lock_rows(sql, &[])?.expect("the rows can be locked one by one");
        Ok(rows.map(|r| r.unwrap()[0].as_i64().unwrap()).collect())
    }

    /// Zapis w transakcji połączenia (blokady zostają do [`end`](Conn::end)).
    fn write(&self, sql: &str) -> Result<u64, Error> {
        let s = self.db.attach(&self.h);
        s.open_block();
        let mut tx = s.begin()?;
        let n = tx.execute(sql, &[])?;
        tx.commit()?;
        Ok(n)
    }

    fn end(&self) {
        self.db.attach(&self.h).close_block(true);
    }
}

fn setup() -> Db {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE job (id INT PRIMARY KEY, state TEXT, n INT DEFAULT 0)", &[]).unwrap();
    db.execute("INSERT INTO job (id, state) SELECT g, 'new' FROM generate_series(1, 5) g", &[]).unwrap();
    db.execute("CREATE TABLE other (id INT PRIMARY KEY)", &[]).unwrap();
    db
}

fn code(e: Error) -> &'static str {
    e.sqlstate()
}

fn value(db: &Db, sql: &str) -> String {
    db.query(sql, &[]).unwrap().next().unwrap().unwrap()[0].to_string()
}

#[test]
fn a_held_lock_stops_writers_only_for_a_moment() {
    // Keycloak: blokada migracji na jednym połączeniu, migracja na drugim
    let db = setup();
    let a = Conn::new(&db);
    assert_eq!(a.lock("SELECT id FROM job WHERE id = 1 FOR UPDATE").unwrap(), [1]);
    let start = Instant::now();
    db.execute("INSERT INTO other VALUES (1)", &[]).unwrap(); // osłona: czeka, aż blokada skończy sekundę
    let first = start.elapsed();
    assert!(first >= Duration::from_millis(800) && first < Duration::from_secs(5), "{first:?}");
    let start = Instant::now();
    db.execute("INSERT INTO other VALUES (2)", &[]).unwrap();
    db.execute("UPDATE job SET n = 1 WHERE id = 2", &[]).unwrap();
    assert!(start.elapsed() < Duration::from_millis(500), "{:?}", start.elapsed());
    // właściciel blokady pisze bez czekania
    let start = Instant::now();
    a.write("UPDATE job SET state = 'running' WHERE id = 1").unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    a.end();
    assert_eq!(value(&db, "SELECT state FROM job WHERE id = 1"), "running");
}

#[test]
fn a_writer_on_a_locked_row_waits_without_blocking_others() {
    let db = setup();
    let a = Conn::new(&db);
    a.lock("SELECT id FROM job WHERE id = 1 FOR NO KEY UPDATE").unwrap();
    let done = AtomicU64::new(0);
    std::thread::scope(|s| {
        s.spawn(|| {
            db.execute("UPDATE job SET n = n + 10 WHERE id = 1", &[]).unwrap();
            done.store(1, Ordering::SeqCst);
        });
        std::thread::sleep(Duration::from_millis(1500));
        // czekający zapis oddał pisarza: inne wiersze dają się zmieniać od razu
        let start = Instant::now();
        db.execute("UPDATE job SET n = 5 WHERE id = 2", &[]).unwrap();
        assert!(start.elapsed() < Duration::from_millis(500), "{:?}", start.elapsed());
        assert_eq!(done.load(Ordering::SeqCst), 0);
        a.write("UPDATE job SET n = 1 WHERE id = 1").unwrap();
        a.end();
    });
    assert_eq!(done.load(Ordering::SeqCst), 1);
    assert_eq!(value(&db, "SELECT n FROM job WHERE id = 1"), "11"); // zapis po zwolnieniu widzi stan po commicie A
}

#[test]
fn skip_locked_and_nowait_see_single_rows() {
    let db = setup();
    let (a, b) = (Conn::new(&db), Conn::new(&db));
    let take = "SELECT id FROM job WHERE state = 'new' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED";
    assert_eq!(a.lock(take).unwrap(), [1]);
    assert_eq!(b.lock(take).unwrap(), [2]);
    assert_eq!(b.lock("SELECT id FROM job WHERE id <= 3 FOR UPDATE SKIP LOCKED").unwrap(), [2, 3]);
    let e = b.lock("SELECT id FROM job WHERE id = 1 FOR UPDATE NOWAIT").unwrap_err();
    assert_eq!((code(e), ""), ("55P03", ""));
    let e = b.lock("SELECT id FROM job WHERE id = 1 FOR UPDATE NOWAIT").unwrap_err().to_string();
    assert!(e.contains("could not obtain lock on row in relation \"job\""), "{e}");
    // zgodne blokady: FOR SHARE obok FOR SHARE, FOR KEY SHARE obok FOR NO KEY UPDATE
    let c = Conn::new(&db);
    c.lock("SELECT id FROM job WHERE id = 4 FOR SHARE").unwrap();
    b.lock("SELECT id FROM job WHERE id = 4 FOR SHARE NOWAIT").unwrap();
    assert_eq!(code(a.lock("SELECT id FROM job WHERE id = 4 FOR NO KEY UPDATE NOWAIT").unwrap_err()), "55P03");
    assert_eq!(a.lock("SELECT id FROM job WHERE id = 3 FOR KEY SHARE NOWAIT").unwrap_err().sqlstate(), "55P03"); // b: FOR UPDATE
    a.end();
    b.end();
    c.end();
    assert_eq!(a.lock(take).unwrap(), [1]);
    a.end();
}

#[test]
fn savepoints_release_later_locks() {
    let db = setup();
    let (a, b) = (Conn::new(&db), Conn::new(&db));
    a.lock("SELECT id FROM job WHERE id = 1 FOR UPDATE").unwrap();
    let mark = a.h.settings_mark();
    a.lock("SELECT id FROM job WHERE id = 2 FOR UPDATE").unwrap();
    assert!(b.lock("SELECT id FROM job WHERE id = 2 FOR UPDATE NOWAIT").is_err());
    a.h.restore_settings(&mark);
    assert_eq!(b.lock("SELECT id FROM job WHERE id = 2 FOR UPDATE NOWAIT").unwrap(), [2]);
    assert!(b.lock("SELECT id FROM job WHERE id = 1 FOR UPDATE NOWAIT").is_err());
    assert!(a.h.holds_locks());
    a.end();
    assert!(!a.h.holds_locks());
    b.end();
}

#[test]
fn transactions_waiting_for_each_other_get_a_deadlock_error() {
    let db = setup();
    let (a, b) = (Conn::new(&db), Conn::new(&db));
    a.lock("SELECT id FROM job WHERE id = 1 FOR UPDATE").unwrap();
    b.lock("SELECT id FROM job WHERE id = 2 FOR UPDATE").unwrap();
    std::thread::scope(|s| {
        let waiting = s.spawn(|| a.lock("SELECT id FROM job WHERE id = 2 FOR UPDATE"));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(code(b.lock("SELECT id FROM job WHERE id = 1 FOR UPDATE").unwrap_err()), "40P01");
        b.end(); // aplikacja wycofuje transakcję po błędzie
        assert_eq!(waiting.join().unwrap().unwrap(), [2]);
    });
    a.end();
}

#[test]
fn foreign_keys_and_table_changes_respect_row_locks() {
    let db = setup();
    db.execute("CREATE TABLE step (id INT PRIMARY KEY, job INT REFERENCES job (id))", &[]).unwrap();
    let a = Conn::new(&db);
    // FOR NO KEY UPDATE (Hibernate) nie zatrzymuje wierszy wskazujących
    a.lock("SELECT id FROM job WHERE id = 1 FOR NO KEY UPDATE").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let start = Instant::now();
    db.execute("INSERT INTO step VALUES (1, 1)", &[]).unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    a.end();
    // FOR UPDATE – tak (jak FOR KEY SHARE w PostgreSQL), tak samo TRUNCATE i ALTER TABLE
    for (lock, sql) in [
        ("SELECT id FROM job WHERE id = 1 FOR UPDATE", "INSERT INTO step VALUES (2, 1)"),
        ("SELECT id FROM job WHERE id = 3 FOR KEY SHARE", "TRUNCATE other"),
        ("SELECT id FROM job WHERE id = 3 FOR KEY SHARE", "ALTER TABLE job ADD COLUMN extra INT"),
        ("SELECT id FROM job WHERE id = 3 FOR KEY SHARE", "DELETE FROM job WHERE id = 3"),
        ("SELECT id FROM job WHERE id = 4 FOR KEY SHARE", "UPDATE job SET id = 40 WHERE id = 4"),
    ] {
        a.lock(lock).unwrap();
        let done = AtomicU64::new(0);
        std::thread::scope(|s| {
            s.spawn(|| {
                db.execute(sql, &[]).unwrap();
                done.store(1, Ordering::SeqCst);
            });
            std::thread::sleep(Duration::from_millis(1500));
            let expected = u64::from(sql.contains("other")); // inna tabela nie czeka
            assert_eq!(done.load(Ordering::SeqCst), expected, "{sql}");
            a.end();
        });
        assert_eq!(done.load(Ordering::SeqCst), 1, "{sql}");
    }
    // FOR KEY SHARE nie przeszkadza w zmianie bez klucza
    a.lock("SELECT id FROM job WHERE id = 2 FOR KEY SHARE").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let start = Instant::now();
    db.execute("UPDATE job SET n = 7 WHERE id = 2", &[]).unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    a.end();
    db.check_integrity().unwrap();
}

#[test]
fn rows_that_cannot_be_named_lock_the_whole_database() {
    let db = setup();
    db.execute("CREATE TABLE plain (v INT)", &[]).unwrap();
    db.execute("INSERT INTO plain VALUES (1)", &[]).unwrap();
    db.execute("CREATE VIEW new_jobs AS SELECT * FROM job WHERE state = 'new'", &[]).unwrap();
    let h = SessionHandle::default();
    let s = db.attach(&h);
    s.open_block();
    for sql in [
        "SELECT * FROM plain FOR UPDATE",
        "SELECT * FROM new_jobs FOR UPDATE",
        "SELECT * FROM (SELECT id FROM job) j FOR UPDATE",
        "SELECT j.id FROM job j, plain p FOR UPDATE",
    ] {
        assert!(s.lock_rows(sql, &[]).unwrap().is_none(), "{sql}");
        assert!(!h.holds_locks(), "{sql}");
    }
    // OF tylko tabeli z kluczem: da się
    assert!(s.lock_rows("SELECT j.id FROM job j, plain p FOR UPDATE OF j", &[]).unwrap().is_some());
    assert!(h.holds_locks());
    s.close_block(false);
}

#[test]
fn locked_rows_are_read_in_their_latest_state() {
    let db = setup();
    let a = Conn::new(&db);
    a.lock("SELECT id FROM job WHERE id = 1 FOR UPDATE").unwrap();
    let b = Conn::new(&db);
    std::thread::scope(|s| {
        let waiting = s.spawn(|| {
            let s = db.attach(&b.h);
            s.open_block();
            let rows = s.lock_rows("SELECT n FROM job WHERE id = 1 FOR UPDATE", &[]).unwrap().unwrap();
            rows.map(|r| r.unwrap()[0].clone()).collect::<Vec<_>>()
        });
        std::thread::sleep(Duration::from_millis(200));
        a.write("UPDATE job SET n = 42 WHERE id = 1").unwrap();
        a.end();
        assert_eq!(waiting.join().unwrap(), [Value::Integer(42)]);
    });
    b.end();
}

#[test]
fn transfers_with_row_locks_keep_the_total() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE acc (id INT PRIMARY KEY, balance INT)", &[]).unwrap();
    db.execute("INSERT INTO acc SELECT g, 1000 FROM generate_series(1, 8) g", &[]).unwrap();
    let mut seed = 7u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let plans: Vec<Vec<(i64, i64, i64)>> =
        (0..6).map(|_| (0..40).map(|_| ((next() % 8 + 1) as i64, (next() % 8 + 1) as i64, (next() % 50) as i64)).collect()).collect();
    std::thread::scope(|s| {
        for plan in &plans {
            let db = &db;
            s.spawn(move || {
                for &(from, to, amount) in plan {
                    if from == to {
                        continue;
                    }
                    let c = Conn::new(db);
                    // blokady zawsze w tej samej kolejności, więc bez zakleszczeń
                    let (lo, hi) = (from.min(to), from.max(to));
                    c.lock(&format!("SELECT id FROM acc WHERE id IN ({lo}, {hi}) ORDER BY id FOR NO KEY UPDATE")).unwrap();
                    let balance = |id| value(db, &format!("SELECT balance FROM acc WHERE id = {id}")).parse::<i64>().unwrap();
                    let (f, t) = (balance(from), balance(to));
                    c.write(&format!("UPDATE acc SET balance = {} WHERE id = {from}", f - amount)).unwrap();
                    c.write(&format!("UPDATE acc SET balance = {} WHERE id = {to}", t + amount)).unwrap();
                    c.end();
                }
            });
        }
    });
    // odczyt, potem zapis wartości obliczonej w aplikacji: bez blokad wierszy zgubione aktualizacje zmieniłyby sumę
    assert_eq!(value(&db, "SELECT sum(balance) FROM acc"), "8000");
    db.check_integrity().unwrap();
}

#[test]
fn procedures_wait_for_locked_rows() {
    // instrukcja czeka na wiersz poza transakcją i zaczyna się od nowa; EXCEPTION nie może tego przechwycić
    let db = setup();
    let bump = "BEGIN INSERT INTO other VALUES (n); BEGIN UPDATE job SET n = job.n + 1 WHERE id = 1; EXCEPTION WHEN OTHERS THEN UPDATE job SET state = 'caught' WHERE id = 2; END; END";
    db.execute(&format!("CREATE PROCEDURE bump(n int) LANGUAGE plpgsql AS $$ {bump} $$"), &[]).unwrap();
    let body = bump.replace("VALUES (n)", "VALUES (9)");
    for (i, sql) in ["CALL bump(7)".to_string(), format!("DO $$ {body} $$")].iter().enumerate() {
        let a = Conn::new(&db);
        a.lock("SELECT id FROM job WHERE id = 1 FOR UPDATE").unwrap();
        let done = AtomicU64::new(0);
        std::thread::scope(|s| {
            s.spawn(|| {
                db.execute(sql, &[]).unwrap();
                done.store(1, Ordering::SeqCst);
            });
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(done.load(Ordering::SeqCst), 0, "{sql}");
            a.end();
        });
        assert_eq!(value(&db, "SELECT n FROM job WHERE id = 1"), (i + 1).to_string(), "{sql}");
        assert_eq!(value(&db, "SELECT count(*) FROM other"), (i + 1).to_string(), "{sql}");
        assert_eq!(value(&db, "SELECT state FROM job WHERE id = 2"), "new", "{sql}");
    }
}

#[test]
fn a_procedure_that_committed_still_waits_for_a_locked_row() {
    let db = setup();
    db.execute("CREATE PROCEDURE steps() LANGUAGE plpgsql AS $$ BEGIN INSERT INTO other VALUES (1); COMMIT; UPDATE job SET n = n + 1 WHERE id = 1; END $$", &[]).unwrap();
    let a = Conn::new(&db);
    a.lock("SELECT id FROM job WHERE id = 1 FOR UPDATE").unwrap();
    std::thread::scope(|s| {
        let t = s.spawn(|| db.execute("CALL steps()", &[]));
        std::thread::sleep(Duration::from_millis(300));
        a.end();
        // ponowienie całej procedury wstawiłoby zatwierdzony wiersz drugi raz (23505)
        t.join().unwrap().unwrap();
    });
    assert_eq!(value(&db, "SELECT n FROM job WHERE id = 1"), "1");
    assert_eq!(value(&db, "SELECT count(*) FROM other"), "1");
}
