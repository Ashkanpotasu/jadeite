//! Przerywanie trwającej instrukcji: `Statement.cancel()` i `Statement.setQueryTimeout` z JDBC.
//!
//! Instrukcji nie da się zatrzymać z zewnątrz, więc sama sprawdza znacznik w miejscach, przez które przechodzi każda długa praca:
//! odczyt strony, wiersz sprawdzany warunkiem, wiersz wyniku, czekanie na pisarza. Znacznik leży w zmiennej wątku (jak strefa
//! sesji), więc funkcje rdzenia nie dostają dodatkowego argumentu. Przerwanie to zwykły błąd SQL `57014`, jak w PostgreSQL.
//!
//! Commit i rollback działają pod [`shield`]: po zapisaniu commitu nie wolno zgłosić, że instrukcję anulowano.

use std::cell::{Cell, RefCell};
use crate::sync::Arc;
use crate::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::error::{Result, sql_err};

/// Co które wywołanie [`check`] naprawdę sprawdza znacznik i zegar; pozostałe tylko zmniejszają licznik, bo wołamy je dla każdego wiersza.
const CHECK_EVERY: u32 = 8;

struct Current {
    interrupt: Arc<Interrupt>,
    deadline: Option<Instant>,
    /// Testy: numer sprawdzenia.
    #[cfg(test)]
    checks: Cell<u32>,
    /// Testy: przerwij przy tym sprawdzeniu, żeby przejść przez wszystkie po kolei.
    #[cfg(test)]
    stop_at: Option<u32>,
}

thread_local! {
    static CURRENT: RefCell<Option<Current>> = const { RefCell::new(None) };
    /// Ile wywołań [`check`] pominąć. Osobna zmienna bez destruktora: dostęp do niej jest dużo tańszy niż do `CURRENT`.
    static SKIP: Cell<u32> = const { Cell::new(0) };
}

/// Ustawia bieżącą instrukcję wątku; najbliższe sprawdzenie będzie pełne.
fn enter(current: Option<Current>) -> Restore {
    SKIP.set(0);
    Restore(CURRENT.replace(current))
}

/// Uchwyt do przerwania jednej instrukcji z innego wątku (sterownik JDBC).
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct Interrupt(AtomicBool);

impl Interrupt {
    /// Przerywa instrukcję przy jej najbliższym sprawdzeniu; nie czeka na nią.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Czyści znacznik – sterownik JDBC używa jednego uchwytu dla kolejnych instrukcji połączenia,
    /// dopóki nikt inny go nie trzyma (otwarty wynik dostaje własny).
    pub fn reset(&self) {
        self.0.store(false, Ordering::Relaxed);
    }

    /// Wykonuje `f`, którą można przerwać przez [`cancel`](Self::cancel) albo która sama przerwie się po czasie `limit`.
    pub fn run<T>(self: &Arc<Self>, limit: Option<Duration>, f: impl FnOnce() -> T) -> T {
        let deadline = limit.and_then(|l| crate::sync::now().checked_add(l));
        let _restore = enter(Some(Current {
            interrupt: self.clone(),
            deadline,
            #[cfg(test)]
            checks: Cell::new(0),
            #[cfg(test)]
            stop_at: None,
        }));
        f()
    }
}

/// Przywraca poprzedni stan wątku (także po błędzie albo panice).
struct Restore(Option<Current>);

impl Drop for Restore {
    fn drop(&mut self) {
        SKIP.set(0);
        CURRENT.set(self.0.take());
    }
}

/// Do końca życia wyniku nic nie przerywa pracy tego wątku.
#[must_use]
pub(crate) fn shield() -> impl Drop {
    enter(None)
}

/// Błąd, gdy bieżącą instrukcję anulowano albo minął jej czas.
#[inline]
pub(crate) fn check() -> Result<()> {
    match SKIP.get() {
        0 => check_now(),
        n => {
            SKIP.set(n - 1);
            Ok(())
        }
    }
}

/// Migawka stanu przerwania do przekazania wątkom roboczym (np. równoległa budowa HNSW).
#[derive(Clone)]
pub(crate) struct Token {
    inner: Option<(Arc<Interrupt>, Option<Instant>)>,
    /// Testy krokowe (`stop_at`): wymuszają wykonanie jednowątkowe, żeby numeracja sprawdzeń była deterministyczna.
    stepped: bool,
}

impl Token {
    pub(crate) fn current() -> Token {
        CURRENT.with_borrow(|c| match c {
            None => Token { inner: None, stepped: false },
            Some(c) => {
                #[cfg(test)]
                let stepped = c.stop_at.is_some();
                #[cfg(not(test))]
                let stepped = false;
                Token { inner: Some((c.interrupt.clone(), c.deadline)), stepped }
            }
        })
    }

    pub(crate) fn is_stepped(&self) -> bool {
        self.stepped
    }

    #[inline]
    pub(crate) fn check(&self) -> Result<()> {
        let Some((interrupt, deadline)) = &self.inner else { return Ok(()) };
        if interrupt.0.load(Ordering::Relaxed) {
            return Err(sql_err("57014", "canceling statement due to user request"));
        }
        if deadline.is_some_and(|d| crate::sync::now() >= d) {
            return Err(sql_err("57014", "canceling statement due to statement timeout"));
        }
        Ok(())
    }
}

#[cold]
#[inline(never)]
fn check_now() -> Result<()> {
    CURRENT.with_borrow(|c| {
        // bez instrukcji do przerwania nie ma czego sprawdzać aż do `enter`, które zeruje licznik
        SKIP.set(c.as_ref().map_or(u32::MAX, Current::skip));
        c.as_ref().map_or(Ok(()), Current::check)
    })
}

/// Jak [`check`], ale bez pomijania. Zwraca, czy instrukcję w ogóle można przerwać.
#[doc(hidden)]
pub fn check_interrupt() -> Result<bool> {
    CURRENT.with_borrow(|c| c.as_ref().map_or(Ok(false), |c| c.check().map(|()| true)))
}

impl Current {
    fn skip(&self) -> u32 {
        #[cfg(test)]
        if self.stop_at.is_some() {
            return 0;
        }
        CHECK_EVERY - 1
    }

    fn check(&self) -> Result<()> {
        #[cfg(test)]
        {
            self.checks.set(self.checks.get() + 1);
            if self.stop_at.is_some_and(|n| self.checks.get() >= n) {
                self.interrupt.cancel();
            }
        }
        if self.interrupt.0.load(Ordering::Relaxed) {
            return Err(sql_err("57014", "canceling statement due to user request"));
        }
        if self.deadline.is_some_and(|d| crate::sync::now() >= d) {
            return Err(sql_err("57014", "canceling statement due to statement timeout"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Db, Error, Value};

    /// Wykonuje `f`, przerywając ją przy `n`-tym sprawdzeniu.
    fn stopped<T>(n: u32, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let current = Current { interrupt: Arc::default(), deadline: None, checks: Cell::new(0), stop_at: Some(n) };
        let _restore = enter(Some(current));
        f()
    }

    fn is_cancel<T>(r: &Result<T>) -> bool {
        matches!(r, Err(e) if e.sqlstate() == "57014")
    }

    const TABLES: [&str; 9] = ["t", "c", "v", "m", "q", "inv", "numbers", "tr", "gen"];

    /// Cała treść bazy: wiersze tabel, komentarze i lista indeksów.
    fn content(db: &Db) -> String {
        let mut out = String::new();
        for table in TABLES {
            // po CREATE/ALTER tabela może mieć inne kolumny, ale nigdy nie znika
            let rows = db.query(&format!("SELECT * FROM {table} ORDER BY id"), &[]).unwrap();
            out += &rows.map(|r| format!("{:?}\n", r.unwrap().values())).collect::<String>();
        }
        let comments = crate::catalog_scope(|| db.query("SELECT * FROM information_schema.comments ORDER BY 1, 2, 3, 4", &[])).unwrap();
        out += &comments.map(|r| format!("{:?}\n", r.unwrap().values())).collect::<String>();
        let tables = db.query("SELECT table_name FROM information_schema.tables WHERE table_schema = 'public' ORDER BY 1", &[]).unwrap();
        out += &tables.map(|r| format!("{:?}\n", r.unwrap().values())).collect::<String>();
        for view in ["enabled_roles", "applicable_roles"] {
            let roles = db.query(&format!("SELECT * FROM information_schema.{view}"), &[]).unwrap();
            out += &roles.map(|r| format!("{:?}\n", r.unwrap().values())).collect::<String>();
        }
        out + &format!("{:?}", db.indexes().unwrap())
    }

    /// Przerwanie w dowolnym miejscu instrukcji: albo błąd i baza bez zmian, albo sukces ze wszystkimi zmianami.
    /// Nigdy „anulowano” po zatwierdzeniu, uszkodzone drzewo ani zablokowany pisarz.
    #[test]
    fn statements_are_atomic_at_every_check() {
        let db = Db::memory_with(crate::Options { cache_pages: 16, ..Default::default() }).unwrap();
        for sql in [
            "CREATE TABLE t (id INT PRIMARY KEY, a INT UNIQUE, s TEXT, j JSONB)",
            "CREATE INDEX t_s ON t (left(s, 20))",
            "CREATE INDEX t_j ON t USING gin (j)",
            "CREATE TABLE c (id INT PRIMARY KEY, t INT REFERENCES t ON DELETE CASCADE)",
            "CREATE TABLE v (id INT PRIMARY KEY, e VECTOR(3))",
            "CREATE INDEX v_e ON v USING hnsw (e vector_l2_ops)",
            "INSERT INTO t SELECT g, g, repeat('x', g * 7 % 1500), jsonb_build_object('k', g % 9) FROM generate_series(1, 300) g",
            "INSERT INTO c SELECT g, g % 300 + 1 FROM generate_series(1, 400) g",
            "INSERT INTO v SELECT g, ARRAY[g, g % 7, g % 11]::vector FROM generate_series(1, 60) g",
            "CREATE TABLE q (id INT PRIMARY KEY, pos INT UNIQUE DEFERRABLE, up INT REFERENCES q DEFERRABLE INITIALLY DEFERRED)",
            "INSERT INTO q SELECT g, g, g FROM generate_series(1, 200) g",
            "CREATE FUNCTION total(n int) RETURNS bigint LANGUAGE sql AS 'SELECT sum(c.id) FROM c JOIN t ON t.id = c.t WHERE c.id < n'",
            "CREATE FUNCTION next_total(n int) RETURNS bigint LANGUAGE plpgsql AS 'DECLARE r record; s bigint := 0; BEGIN FOR r IN SELECT id FROM c WHERE id < n LOOP s := s + r.id; END LOOP; RETURN s; END'",
            "CREATE PROCEDURE churn(n int) LANGUAGE plpgsql AS 'DECLARE i int; BEGIN FOR i IN 1..4 LOOP BEGIN UPDATE c SET id = id + n * 10 WHERE id % 50 = i; \
                 INSERT INTO t (id) VALUES (n + i), (n + i / 3); EXCEPTION WHEN unique_violation THEN INSERT INTO t (id) VALUES (n + 10 + i); END; END LOOP; END'",
            "CREATE FUNCTION renamed(n int) RETURNS TABLE (c_id int, label text) LANGUAGE plpgsql AS 'BEGIN FOR c_id IN SELECT id FROM c WHERE id % 60 = n LOOP \
                 UPDATE t SET s = ''r'' || c_id WHERE id = c_id RETURNING s INTO label; RETURN NEXT; END LOOP; RETURN QUERY DELETE FROM c WHERE id % 60 = n RETURNING id, ''gone''::text; END'",
            "CREATE PROCEDURE counted(n int, OUT total bigint) LANGUAGE plpgsql AS 'BEGIN UPDATE t SET a = a + 1000000 WHERE id % 70 = n; SELECT count(*) INTO total FROM renamed(n); END'",
            "CREATE ROLE staff",
            "CREATE ROLE staff_admin",
            "CREATE ROLE staff_admin2",
            "CREATE TABLE numbers (id TEXT PRIMARY KEY, n INT)",
            "INSERT INTO numbers VALUES ('inv', 0)",
            "CREATE FUNCTION next_no() RETURNS integer LANGUAGE sql AS 'UPDATE numbers SET n = n + 1 RETURNING n'",
            "CREATE FUNCTION tens(n int) RETURNS integer IMMUTABLE LANGUAGE plpgsql AS 'BEGIN RETURN n / 10; END'",
            "CREATE TABLE inv (no INT DEFAULT next_no(), id INT PRIMARY KEY CHECK (tens(id) >= 0))",
            "CREATE INDEX inv_tens ON inv (tens(id)) WHERE tens(no) > 1",
            "CREATE TABLE tr (id INT PRIMARY KEY, n INT)",
            "INSERT INTO tr SELECT g, g FROM generate_series(1, 60) g",
            "CREATE TABLE tr_log (seq SERIAL PRIMARY KEY, n BIGINT)",
            "CREATE VIEW tr_view AS SELECT tr.id, tr.n, x.n AS other FROM tr JOIN tr x ON x.id = tr.id",
            "CREATE FUNCTION tr_io() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN UPDATE tr SET n = NEW.n + 1 WHERE id = OLD.id; RETURN NEW; END'",
            "CREATE FUNCTION tr_sum() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO tr_log (n) SELECT sum(n) FROM fresh; RETURN NULL; END'",
            "CREATE FUNCTION tr_count() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO tr_log (n) SELECT count(*) FROM tr; RETURN NULL; END'",
            "CREATE TRIGGER io INSTEAD OF UPDATE ON tr_view FOR EACH ROW EXECUTE FUNCTION tr_io()",
            "CREATE TRIGGER sums AFTER UPDATE ON tr REFERENCING NEW TABLE AS fresh EXECUTE FUNCTION tr_sum()",
            "CREATE TRIGGER cleared AFTER TRUNCATE ON tr EXECUTE FUNCTION tr_count()",
            "CREATE CONSTRAINT TRIGGER late AFTER DELETE ON tr INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION tr_count()",
            "CREATE TABLE gen (id INT PRIMARY KEY, a INT, b INT GENERATED ALWAYS AS (tens(a)) STORED)",
            "CREATE INDEX gen_b ON gen (b)",
            "INSERT INTO gen SELECT g, g FROM generate_series(1, 60) g",
            "CREATE MATERIALIZED VIEW m AS SELECT a AS id, count(*) AS n FROM t JOIN c ON c.t = t.id GROUP BY a",
        ] {
            db.execute(sql, &[]).unwrap();
        }
        let file = std::env::temp_dir().join(format!("jadeite-interrupt-{}.txt", std::process::id()));
        std::fs::write(&file, (70001..70060).map(|i| format!("{i}\t{i}\tcopied {i}\t{{\"k\": 2}}\n")).collect::<String>()).unwrap();
        let copy = format!("COPY t FROM '{}' WHERE id % 7 <> 0", file.display());
        let script = file.with_extension("sql");
        std::fs::write(&script, (80001..80012).map(|i| format!("INSERT INTO t VALUES ({i}, {i}, 'script', NULL);\nINSERT INTO t (id) VALUES ({});\n", i / 2 * 2)).collect::<String>()
            + "CREATE TABLE scripted (id int);\nCOPY scripted FROM stdin;\n1\n2\n\\.\nDROP TABLE scripted;\n").unwrap();
        let run_script = format!("RUNSCRIPT FROM '{}' (CONTINUE_ON_ERROR)", script.display());
        let mut stops = 0;
        for sql in [
            copy.as_str(),
            run_script.as_str(),
            "INSERT INTO t SELECT g, g, 'new', '{\"k\": 1}' FROM generate_series(301, 400) g",
            "UPDATE t SET a = a + 1000, s = s || 'y', j = '{\"z\": [1, 2]}' WHERE id % 3 = 0",
            "INSERT INTO t VALUES (1, 5000, 'up', NULL), (900, 900, 'in', NULL) ON CONFLICT (id) DO UPDATE SET s = EXCLUDED.s",
            "INSERT INTO t SELECT g, g + 700000 FROM generate_series(280, 440) g ON CONFLICT (id) DO SELECT FOR UPDATE WHERE t.a > 5 RETURNING old.id, t.s",
            "MERGE INTO t USING (SELECT * FROM c) x ON t.id = x.id WHEN MATCHED THEN UPDATE SET s = 'merged' WHEN NOT MATCHED THEN INSERT (id) VALUES (x.id + 2000)",
            "WITH d AS (DELETE FROM t WHERE id % 50 = 1 RETURNING *), u AS (UPDATE t SET a = a + 5000 WHERE id % 50 = 2) INSERT INTO t SELECT id + 5000, a + 20000, s FROM d",
            "UPDATE t SET a = a + 100000 + total(id) WHERE id % 40 = 3 AND total(id) > 10",
            "UPDATE t SET a = a + 1000000 + next_total(id) WHERE id % 40 = 4",
            "DELETE FROM t WHERE id % 5 = 0",
            "INSERT INTO t (id, s) SELECT c_id + 60000, label FROM renamed(7) WHERE label <> 'gone'",
            "CALL counted(8, NULL)",
            "ALTER TABLE t ADD COLUMN later INT DEFAULT 3 CHECK (later > 0), ADD CONSTRAINT late_check CHECK (id > 0) NOT VALID, VALIDATE CONSTRAINT late_check",
            "CREATE USER anna PASSWORD 'x' IN ROLE staff ADMIN staff_admin",
            "GRANT anna, staff TO staff_admin2",
            "REVOKE staff FROM anna, staff_admin2",
            "DROP ROLE anna, staff, staff_admin2",
            "INSERT INTO inv (id) SELECT n FROM generate_series(1, 60) n",
            "UPDATE inv SET id = id + 5, no = DEFAULT WHERE id > 20",
            "ALTER TABLE inv ADD COLUMN extra INT DEFAULT next_no()",
            "CREATE OR REPLACE FUNCTION tens(n int) RETURNS integer IMMUTABLE LANGUAGE plpgsql AS 'BEGIN RETURN n / 9; END'",
            "DELETE FROM inv WHERE tens(id) = 2",
            "INSERT INTO gen SELECT g, g FROM generate_series(50, 80) g ON CONFLICT (id) DO UPDATE SET a = EXCLUDED.b",
            "UPDATE gen SET a = a * 2 WHERE id % 3 = 0",
            "ALTER TABLE gen ADD COLUMN c TEXT GENERATED ALWAYS AS ('v' || a) STORED",
            "ALTER TABLE gen ALTER COLUMN c SET EXPRESSION AS ('w' || a)",
            "DO 'BEGIN FOR i IN 1..3 LOOP COMMENT ON TABLE gen IS ''rows''; COMMENT ON COLUMN gen.a IS ''source''; COMMENT ON INDEX gen_b IS ''lookup''; END LOOP; END'",
            "DROP FUNCTION tens CASCADE",
            "CALL churn(30000)",
            "DO 'BEGIN CALL churn(40000); EXECUTE ''CREATE TABLE made (id INT PRIMARY KEY)''; INSERT INTO made SELECT id FROM c; DROP TABLE made; UPDATE t SET s = ''do'' WHERE id > 40000; END'",
            "UPDATE q SET pos = 201 - pos, up = up % 100 + 1",
            "ALTER TABLE q ADD UNIQUE (id, up) INITIALLY DEFERRED",
            "UPDATE v SET e = e + '[1,1,1]'::vector WHERE id % 4 = 0",
            "DELETE FROM v WHERE id % 6 = 0",
            "UPDATE tr_view SET n = other * 2 WHERE id % 7 = 0",
            "UPDATE tr SET n = n + 1",
            "DELETE FROM tr WHERE id % 9 = 0",
            "TRUNCATE tr",
            "CREATE INDEX t_low ON t (left(lower(s), 30), a DESC)",
            "ALTER TABLE t ALTER COLUMN s TYPE VARCHAR(2000) USING upper(s)",
            "ALTER TABLE c ADD COLUMN extra INT DEFAULT 5",
            "CREATE TABLE made AS SELECT id, s, next_total(id % 5) AS n FROM t WHERE id < 200",
            "ALTER TABLE made ADD PRIMARY KEY (id) DEFERRABLE",
            "REFRESH MATERIALIZED VIEW m",
            "REINDEX DATABASE",
            "ALTER INDEX t_s RENAME TO t_renamed",
            "DROP INDEX t_j",
            "EXPLAIN ANALYZE MERGE INTO t USING (SELECT id FROM c WHERE id % 40 = 1) x ON t.id = x.id WHEN MATCHED THEN UPDATE SET s = 'explained'",
            "EXPLAIN ANALYZE WITH d AS (DELETE FROM c WHERE id % 40 = 2 RETURNING t) UPDATE t SET s = 'gone' FROM d WHERE d.t = t.id",
            "UPDATE t SET (a, s) = (SELECT max(id) + 3000000 + t.id, 'row' FROM c WHERE c.t < 9) WHERE id % 40 = 6 RETURNING old.a, new.a",
            "CREATE TABLE alike (LIKE t INCLUDING ALL, extra INT)",
            "ALTER TABLE alike ADD UNIQUE NULLS NOT DISTINCT (extra, id)",
            "DELETE FROM c",
        ] {
            let explain = sql.starts_with("EXPLAIN");
            let before = content(&db);
            let mut n = 1;
            loop {
                let r = stopped(n, || if explain { db.query(sql, &[]).map(|_| 0) } else { db.execute(sql, &[]) });
                if !is_cancel(&r) {
                    r.unwrap_or_else(|e| panic!("{sql}: {e}"));
                    break;
                }
                stops += 1;
                assert!(content(&db) == before, "{sql}, stop at {n}");
                db.check_integrity().unwrap_or_else(|e| panic!("{sql}, stop at {n}: {e}"));
                // ta sama instrukcja w transakcji z savepointem: powrót i dalsza praca
                let mut tx = db.begin().unwrap();
                tx.execute("INSERT INTO c (id) VALUES (-1)", &[]).unwrap();
                tx.savepoint("s").unwrap();
                let in_tx = stopped(n, || if explain { tx.query(sql, &[]).map(|_| 0) } else { tx.execute(sql, &[]) });
                if is_cancel(&in_tx) {
                    assert!(matches!(tx.execute("DELETE FROM c", &[]), Err(Error::TransactionAborted)));
                    tx.rollback_to("s").unwrap();
                    tx.execute("DELETE FROM c WHERE id = -1", &[]).unwrap();
                    tx.commit().unwrap();
                    assert!(content(&db) == before, "{sql}, savepoint, stop at {n}");
                    db.check_integrity().unwrap_or_else(|e| panic!("{sql}, savepoint, stop at {n}: {e}"));
                } else {
                    // W transakcji punkty przerwań bywają inne niż w autocommit: odłożone sprawdzenia
                    // (DEFERRABLE) czekają tam na `commit`, a tu liczą się do instrukcji. Instrukcja
                    // skończyła się przed n-tym sprawdzeniem – cała transakcja wraca do savepointu.
                    in_tx.unwrap();
                    tx.rollback();
                    assert!(content(&db) == before, "{sql}, finished in tx, stop at {n}");
                }
                n += 1 + n / if cfg!(debug_assertions) { 2 } else { 12 };
            }
            assert!(n > 1, "{sql} was never interrupted");
            assert!(content(&db) != before || sql.starts_with("RE") || sql.starts_with("CREATE OR"), "{sql} changed nothing");
            db.check_integrity().unwrap();
        }
        assert!(stops > 100, "{stops}");
        let _ = std::fs::remove_file(file);
        let _ = std::fs::remove_file(script);
    }

    /// Tabele tymczasowe: przerwanie instrukcji razem z `ON COMMIT` na jej końcu nie zostawia połowy zmian ani złej ścieżki sesji.
    #[test]
    fn temporary_tables_are_atomic_at_every_check() {
        let db = Db::memory_with(crate::Options { cache_pages: 16, ..Default::default() }).unwrap();
        db.execute("CREATE TABLE p (id INT PRIMARY KEY, v TEXT)", &[]).unwrap();
        db.execute("INSERT INTO p SELECT g, 'p' FROM generate_series(1, 100) g", &[]).unwrap();
        let session = db.session();
        // `None` = tabeli nie widać (zniknęła albo jeszcze jej nie ma)
        let content = || {
            ["p", "keep", "del", "made", "made_view"].map(|t| {
                let rows = session.query(&format!("SELECT * FROM {t} ORDER BY 1"), &[]).ok()?;
                Some(rows.map(|r| format!("{:?}", r.unwrap().values())).collect::<Vec<_>>())
            })
        };
        let mut stops = 0;
        for sql in [
            "CREATE TEMP TABLE keep (id SERIAL PRIMARY KEY, v TEXT UNIQUE)",
            "CREATE TEMP TABLE del (id INT PRIMARY KEY, v TEXT) ON COMMIT DELETE ROWS",
            "CREATE TEMP TABLE p (id INT, v TEXT)",
            "INSERT INTO keep (v) SELECT g::text FROM generate_series(1, 200) g",
            "DO 'BEGIN INSERT INTO del SELECT id, v FROM keep; CREATE TEMP TABLE made (id INT) ON COMMIT DROP; INSERT INTO made SELECT id FROM del; \
                 CREATE TEMP VIEW made_view AS SELECT id FROM made; UPDATE keep SET v = v || (SELECT count(*) FROM made_view); END'",
            "DROP TABLE p",
            "DROP TABLE keep",
            "DROP TABLE del",
        ] {
            let before = content();
            let mut n = 1;
            loop {
                let r = stopped(n, || session.execute(sql, &[]));
                if !is_cancel(&r) {
                    r.unwrap_or_else(|e| panic!("{sql}: {e}"));
                    break;
                }
                stops += 1;
                assert!(content() == before, "{sql}, stop at {n}");
                db.check_integrity().unwrap_or_else(|e| panic!("{sql}, stop at {n}: {e}"));
                n += 1 + n / if cfg!(debug_assertions) { 2 } else { 12 };
            }
            assert!(content() != before || sql.contains(" del"), "{sql} changed nothing");
            db.check_integrity().unwrap();
        }
        assert!(stops > 20, "{stops}");
    }

    /// Przerwanie procedury z `COMMIT`: zostają dokładnie te części, które zatwierdziła, a blok EXCEPTION nie połyka przerwania.
    #[test]
    fn stopped_procedures_keep_whole_committed_parts() {
        let db = Db::memory_with(crate::Options { cache_pages: 16, ..Default::default() }).unwrap();
        for sql in [
            "CREATE TABLE t (id INT PRIMARY KEY, part INT, s TEXT)",
            "CREATE INDEX ON t (part)",
            "CREATE PROCEDURE fill() LANGUAGE plpgsql AS 'BEGIN FOR p IN 1..5 LOOP BEGIN INSERT INTO t SELECT p * 100 + g, p, repeat(''x'', 300) FROM generate_series(1, 20) g; \
             EXCEPTION WHEN OTHERS THEN NULL; END; COMMIT; END LOOP; END'",
        ] {
            db.execute(sql, &[]).unwrap();
        }
        let (mut n, mut partial) = (1, 0);
        loop {
            let r = stopped(n, || db.execute("CALL fill()", &[]));
            let parts = db.query("SELECT part, count(*) FROM t GROUP BY part", &[]).unwrap().map(|r| r.unwrap()[1].as_i64().unwrap()).collect::<Vec<_>>();
            assert!(parts.iter().all(|c| *c == 20), "stop at {n}: {parts:?}");
            db.check_integrity().unwrap_or_else(|e| panic!("stop at {n}: {e}"));
            if !is_cancel(&r) {
                r.unwrap();
                assert_eq!(parts.len(), 5);
                break;
            }
            partial += usize::from(!parts.is_empty() && parts.len() < 5);
            db.execute("DELETE FROM t", &[]).unwrap();
            n += 1 + n / 12;
        }
        assert!(partial > 5, "{partial}");
    }

    /// Długie zapytania bez odczytu stron też dają się przerwać, a limit czasu działa bez pomocy z zewnątrz.
    #[test]
    fn long_queries_stop_in_time() {
        let db = Db::memory().unwrap();
        db.execute("CREATE TABLE t (id INT)", &[]).unwrap();
        db.execute("INSERT INTO t SELECT g FROM generate_series(1, 3000) g", &[]).unwrap();
        let spin = "BEGIN CASE n WHEN 0 THEN LOOP END LOOP; WHEN 1 THEN WHILE true LOOP END LOOP; WHEN 2 THEN <<a>> LOOP LOOP CONTINUE a; END LOOP; END LOOP; \
                    ELSE PERFORM * FROM generate_series(1, 4000000000); END CASE; RETURN 1; END";
        db.execute(&format!("CREATE FUNCTION spin(n int) RETURNS int LANGUAGE plpgsql AS '{spin}'"), &[]).unwrap();
        for sql in [
            "SELECT count(*) FROM generate_series(1, 4000000000) g",
            "SELECT count(*) FROM t a, t b, t c WHERE a.id + b.id + c.id = 0",
            "SELECT count(*) FROM generate_series(1, 100000) a JOIN generate_series(1, 100000) b ON a + b = 0",
            "WITH RECURSIVE r AS (SELECT 1 AS x UNION ALL SELECT x + 1 FROM r) SELECT count(*) FROM r",
            "SELECT g FROM generate_series(1, 4000000000) g WHERE g < 0",
            "SELECT count(*) FROM generate_series(1, 4000000000) g WHERE repeat('a', 60) ~ 'a*a*b'",
            "SELECT min(g) OVER (ORDER BY g ROWS BETWEEN 50000 PRECEDING AND CURRENT ROW) FROM generate_series(1, 200000) g",
            "SELECT (SELECT count(*) FROM t b WHERE b.id > a.id) FROM t a, t c",
            "INSERT INTO t SELECT g FROM generate_series(1, 2000000000) g",
            "SELECT spin(0)",
            "SELECT spin(1)",
            "SELECT spin(2)",
            "SELECT spin(3)",
            "INSERT INTO t SELECT spin(0)",
        ] {
            let run = || match sql.starts_with("INSERT") {
                true => db.execute(sql, &[]).map(drop),
                false => db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>>>()).map(drop),
            };
            let started = crate::sync::now();
            let r = Arc::new(Interrupt::default()).run(Some(Duration::from_millis(50)), run);
            assert_eq!(r.unwrap_err().to_string(), "canceling statement due to statement timeout (SQLSTATE 57014)", "{sql}");
            // z dużym zapasem: w debug jeden wiersz z regexem trwa setki milisekund
            assert!(started.elapsed() < Duration::from_secs(if cfg!(debug_assertions) { 30 } else { 5 }), "{sql}: {:?}", started.elapsed());

            let interrupt = Arc::new(Interrupt::default());
            let r = std::thread::scope(|s| {
                let other = interrupt.clone();
                s.spawn(move || {
                    std::thread::sleep(Duration::from_millis(20));
                    other.cancel();
                });
                interrupt.run(None, run)
            });
            assert_eq!(r.unwrap_err().to_string(), "canceling statement due to user request (SQLSTATE 57014)", "{sql}");
        }
        assert_eq!(db.query("SELECT count(*) FROM t", &[]).unwrap().next().unwrap().unwrap()[0], Value::BigInt(3000));
    }

    /// Czekanie na pisarza: przerwane przed `busy_timeout`, a kolejka działa dalej.
    #[test]
    fn waiting_for_the_writer_stops() {
        let db = Db::memory().unwrap();
        db.execute("CREATE TABLE t (id INT)", &[]).unwrap();
        let tx = db.begin().unwrap();
        let started = crate::sync::now();
        std::thread::scope(|s| {
            let waiting = s.spawn(|| db.execute("INSERT INTO t VALUES (1)", &[]));
            let stopped = s.spawn(|| Arc::new(Interrupt::default()).run(Some(Duration::from_millis(60)), || db.execute("INSERT INTO t VALUES (2)", &[])));
            assert!(is_cancel(&stopped.join().unwrap()));
            assert!(started.elapsed() < Duration::from_secs(5));
            drop(tx);
            assert_eq!(waiting.join().unwrap().unwrap(), 1);
        });
    }
}
