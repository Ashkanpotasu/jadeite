//! Tabele, widoki i sekwencje tymczasowe (0.10.0, 22c): widoczność w sesji, `ON COMMIT`, reguły zależności, sprzątanie.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::{BackupOptions, Db, Error, Session, Transaction, Value};

struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str) -> TempFile {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let f = TempFile(std::env::temp_dir().join(format!("jadeite-temp-{}-{name}-{n}.jdt", std::process::id())));
        f.remove();
        f
    }

    fn remove(&self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(format!("{}-wal", self.0.display()));
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Coś, co wykonuje SQL: sesja albo transakcja.
trait Sql {
    fn try_run(&mut self, sql: &str) -> Result<u64, Error>;
    fn try_rows(&mut self, sql: &str) -> Result<Vec<Vec<Value>>, Error>;

    fn run(&mut self, sql: &str) -> u64 {
        self.try_run(sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    fn rows(&mut self, sql: &str) -> Vec<String> {
        let show = |v: &Value| if *v == Value::Null { "NULL".to_string() } else { v.to_string() };
        let rows = self.try_rows(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        rows.iter().map(|r| r.iter().map(show).collect::<Vec<_>>().join("|")).collect()
    }

    fn one(&mut self, sql: &str) -> String {
        self.rows(sql).join(",")
    }

    fn fails(&mut self, sql: &str, code: &str, message: &str) {
        let result = self.try_run(sql).map(drop).and_then(|()| self.try_rows(sql).map(drop));
        match result {
            Err(Error::Sql(e)) => assert_eq!((e.code, e.message.as_str()), (code, message), "{sql}"),
            other => panic!("{sql}: {other:?}"),
        }
    }
}

impl Sql for Session<'_> {
    fn try_run(&mut self, sql: &str) -> Result<u64, Error> {
        match self.execute(sql, &[]) {
            Err(Error::Sql(e)) if e.code == "0100E" => Ok(0), // SELECT: sprawdzi go `try_rows`
            r => r,
        }
    }

    fn try_rows(&mut self, sql: &str) -> Result<Vec<Vec<Value>>, Error> {
        self.query(sql, &[])?.map(|r| r.map(|r| r.into_values())).collect()
    }
}

impl Sql for Transaction<'_> {
    fn try_run(&mut self, sql: &str) -> Result<u64, Error> {
        self.execute(sql, &[])
    }

    fn try_rows(&mut self, sql: &str) -> Result<Vec<Vec<Value>>, Error> {
        self.query(sql, &[])?.map(|r| r.map(|r| r.into_values())).collect()
    }
}

/// Schematy tymczasowe zapisane w bazie. Widać je tylko pośrednio: zajęta nazwa daje inny błąd niż wolna.
fn leftovers(db: &Db) -> usize {
    let mut s = db.session();
    s.run("CREATE TEMP TABLE probe (id INT)");
    let own: usize = s.one("SELECT table_schema FROM information_schema.tables WHERE table_name = 'probe'").strip_prefix("pg_temp_").unwrap().parse().unwrap();
    (own.saturating_sub(500)..own)
        .filter(|n| match s.query(&format!("SELECT * FROM pg_temp_{n}.nosuch"), &[]) {
            Err(Error::Sql(e)) => e.code == "0A000",
            _ => panic!("a missing table was found"),
        })
        .count()
}

#[test]
fn tables_belong_to_one_session_and_hide_permanent_ones() {
    let db = Db::memory().unwrap();
    let (mut a, mut b) = (db.session(), db.session());
    a.run("CREATE TABLE t (id INT PRIMARY KEY, v TEXT)");
    a.run("INSERT INTO t VALUES (1, 'public')");
    for s in [&mut a, &mut b] {
        assert_eq!(s.one("SELECT v FROM t WHERE id = 1"), "public"); // plan trafia do wspólnej pamięci
    }
    a.run("CREATE TEMPORARY TABLE t (id SERIAL PRIMARY KEY, v TEXT UNIQUE, n INT CHECK (n > 0))");
    a.run("INSERT INTO t (v, n) VALUES ('a', 1), ('a2', 2)");
    b.run("CREATE LOCAL TEMP TABLE t (id INT PRIMARY KEY, v TEXT)");
    b.run("INSERT INTO t VALUES (1, 'b')");
    for _ in 0..3 {
        assert_eq!(a.one("SELECT v FROM t WHERE id = 1"), "a");
        assert_eq!(b.one("SELECT v FROM t WHERE id = 1"), "b");
        assert_eq!(db.query("SELECT v FROM t WHERE id = 1", &[]).unwrap().next().unwrap().unwrap()[0], "public".into());
    }
    assert_eq!(a.one("SELECT v FROM public.t"), "public");
    assert_eq!(a.rows("SELECT v FROM pg_temp.t ORDER BY id"), ["a", "a2"]);
    // zmiany danych z zapamiętanym planem też trafiają do właściwej tabeli
    for _ in 0..3 {
        assert_eq!(a.run("UPDATE t SET v = v || '!' WHERE id = 1"), 1);
        assert_eq!(b.run("UPDATE t SET v = v || '?' WHERE id = 1"), 1);
    }
    assert_eq!((a.one("SELECT v FROM t WHERE id = 1"), b.one("SELECT v FROM t")), ("a!!!".into(), "b???".into()));
    assert_eq!(a.one("SELECT v FROM public.t"), "public");
    a.fails("INSERT INTO t (v, n) VALUES ('x', 0)", "23514", "new row for relation \"t\" violates check constraint \"t_n_check\"");
    a.run("CREATE INDEX ON t (n)");
    a.run("ALTER TABLE t ADD COLUMN extra INT DEFAULT 7");
    assert_eq!(a.one("SELECT extra FROM t WHERE n = 2"), "7");
    db.check_integrity().unwrap();
    // najpierw znika tymczasowa, potem zwykła
    a.run("DROP TABLE t");
    assert_eq!(a.one("SELECT v FROM t"), "public");
    a.run("DROP TABLE t");
    a.fails("SELECT * FROM t", "42P01", "relation \"t\" does not exist");
    assert_eq!(b.one("SELECT v FROM t"), "b???");
    a.run("CREATE TEMP TABLE IF NOT EXISTS t (x INT)");
    a.run("CREATE TEMP TABLE IF NOT EXISTS t (y INT)");
    a.fails("CREATE TEMP TABLE t (x INT)", "42P07", "relation \"t\" already exists");
    assert_eq!(a.one("SELECT count(x) FROM t"), "0");
    db.check_integrity().unwrap();
}

#[test]
fn other_sessions_and_missing_sessions() {
    let db = Db::memory().unwrap();
    match db.execute("CREATE TEMP TABLE t (id INT)", &[]) {
        Err(Error::Sql(e)) => assert_eq!((e.code, e.hint.as_deref()), ("0A000", Some("Execute the statement through Db::session()."))),
        r => panic!("{r:?}"),
    }
    let (mut a, mut b) = (db.session(), db.session());
    a.run("CREATE TEMP TABLE t (id INT)");
    let schema = a.one("SELECT table_schema FROM information_schema.tables WHERE table_name = 't'");
    assert!(schema.starts_with("pg_temp_"));
    assert_eq!(a.one(&format!("SELECT count(*) FROM {schema}.t")), "0");
    let read = "cannot access temporary tables of other sessions";
    for sql in ["SELECT * FROM S.t", "INSERT INTO S.t VALUES (1)", "DROP TABLE S.t", "SELECT 1 WHERE EXISTS (SELECT 1 FROM S.t)", "CREATE TEMP VIEW v AS SELECT * FROM S.t"] {
        b.fails(&sql.replace("S.", &format!("{schema}.")), "0A000", read);
    }
    b.fails(&format!("CREATE TABLE {schema}.x (id INT)"), "42P16", "cannot create relations in temporary schemas of other sessions");
    b.fails("SELECT * FROM pg_temp_999999999.t", "42P01", "relation \"pg_temp_999999999.t\" does not exist");
    b.fails("SELECT * FROM pg_temp.t", "42P01", "relation \"pg_temp.t\" does not exist");
    b.run(&format!("SET search_path = {schema}, public"));
    b.fails("SELECT * FROM t", "42P01", "relation \"t\" does not exist");
    for sql in ["SELECT count(*) FROM information_schema.tables WHERE table_name = 't'", "SELECT count(*) FROM information_schema.columns WHERE table_name = 't'", "SELECT count(*) FROM information_schema.schemata WHERE schema_name LIKE 'pg_temp%'"] {
        assert_eq!((a.one(sql), b.one(sql)), ("1".into(), "0".into()), "{sql}");
    }
    a.run("ALTER TABLE t ADD PRIMARY KEY (id)");
    assert!(db.indexes().unwrap().is_empty() && b.read().indexes().unwrap().is_empty());
    assert_eq!(a.read().indexes().unwrap().len(), 1);
}

#[test]
fn search_path_with_pg_temp() {
    let db = Db::memory().unwrap();
    let mut s = db.session();
    s.run("CREATE TABLE t (v TEXT)");
    s.run("INSERT INTO t VALUES ('public')");
    assert_eq!(s.one("SELECT current_schemas(true)"), "{pg_catalog,public}");
    s.run("CREATE TEMP TABLE t (v TEXT)");
    s.run("INSERT INTO t VALUES ('temp')");
    let own = s.one("SELECT table_schema FROM information_schema.tables WHERE table_type = 'LOCAL TEMPORARY'");
    assert_eq!(s.one("SELECT current_schema()"), "public");
    assert_eq!(s.one("SELECT current_schemas(false)"), "{public}");
    assert_eq!(s.one("SELECT current_schemas(true)"), format!("{{{own},pg_catalog,public}}"));
    assert_eq!(s.one("SHOW search_path"), "\"$user\", public");
    s.run("CREATE TABLE plain (id INT)");
    assert_eq!(s.one("SELECT table_type FROM information_schema.tables WHERE table_name = 'plain'"), "BASE TABLE");
    s.run("SET search_path = public, pg_temp");
    assert_eq!((s.one("SELECT v FROM t"), s.one("SHOW search_path")), ("public".into(), "public, pg_temp".into()));
    s.run("SET search_path = pg_temp, public");
    assert_eq!((s.one("SELECT v FROM t"), s.one("SELECT current_schema()")), ("temp".into(), own.clone()));
    s.run("CREATE TABLE implicit (id INT) ON COMMIT DELETE ROWS");
    assert_eq!(s.one("SELECT table_schema FROM information_schema.tables WHERE table_name = 'implicit'"), own);
    s.fails("CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'", "0A000", "only tables, views and sequences can be created in a temporary schema");
    s.run("RESET ALL");
    assert_eq!(s.one("SELECT v FROM t"), "temp");
    // `pg_temp` pierwsze na ścieżce sesji, która jeszcze nic tymczasowego nie ma
    let mut fresh = db.session();
    fresh.run("SET search_path = pg_temp, public");
    fresh.run("CREATE TABLE first (id INT)");
    assert_eq!(fresh.one("SELECT table_type FROM information_schema.tables WHERE table_name = 'first'"), "LOCAL TEMPORARY");
}

#[test]
fn on_commit_in_transactions_and_autocommit() {
    let db = Db::memory().unwrap();
    let mut s = db.session();
    s.run("CREATE TEMP TABLE keep (id INT) ON COMMIT PRESERVE ROWS");
    s.run("CREATE TEMP TABLE del (id INT PRIMARY KEY, v TEXT) ON COMMIT DELETE ROWS");
    s.run("CREATE INDEX ON del (v)");
    s.run("CREATE TEMP TABLE gone (id INT) ON COMMIT DROP");
    s.fails("SELECT * FROM gone", "42P01", "relation \"gone\" does not exist");
    s.run("INSERT INTO keep VALUES (1)");
    s.run("INSERT INTO del VALUES (1, 'a')");
    assert_eq!((s.one("SELECT count(*) FROM keep"), s.one("SELECT count(*) FROM del")), ("1".into(), "0".into()));

    let mut tx = s.begin().unwrap();
    tx.run("CREATE TEMP TABLE gone (id INT) ON COMMIT DROP");
    tx.run("INSERT INTO gone VALUES (1), (2)");
    tx.run("INSERT INTO del VALUES (1, 'a'), (2, 'b')");
    assert_eq!((tx.one("SELECT count(*) FROM gone"), tx.one("SELECT id FROM del WHERE v = 'b'")), ("2".into(), "2".into()));
    tx.commit().unwrap();
    s.fails("SELECT * FROM gone", "42P01", "relation \"gone\" does not exist");
    assert_eq!(s.one("SELECT count(*) FROM del"), "0");
    db.check_integrity().unwrap();

    // zmiana opisu tabeli (przepisanie, nazwa) nie gubi ustawienia
    s.run("ALTER TABLE del ALTER COLUMN v TYPE INT USING 0");
    s.run("ALTER TABLE del RENAME TO del2");
    s.run("INSERT INTO del2 VALUES (1, 1)");
    assert_eq!(s.one("SELECT count(*) FROM del2"), "0");
    s.run("VACUUM");
    s.run("INSERT INTO del2 VALUES (1, 1)");
    assert_eq!(s.one("SELECT count(*) FROM del2"), "0");

    s.fails("CREATE TABLE p (id INT) ON COMMIT DROP", "42P16", "ON COMMIT can only be used on temporary tables");
    s.fails("CREATE TEMP TABLE public.p (id INT)", "42P16", "cannot create temporary relation in non-temporary schema");
    s.run("CREATE TABLE pg_temp.p (id INT) ON COMMIT DROP");
    s.fails("SELECT * FROM p", "42P01", "relation \"p\" does not exist");
}

#[test]
fn on_commit_with_foreign_keys_and_deferred_checks() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let mut tx = s.begin().unwrap();
    tx.run("CREATE TEMP TABLE a (id INT PRIMARY KEY) ON COMMIT DELETE ROWS");
    tx.run("CREATE TEMP TABLE b (id INT REFERENCES a DEFERRABLE INITIALLY DEFERRED) ON COMMIT DELETE ROWS");
    tx.run("INSERT INTO b VALUES (1)");
    tx.run("INSERT INTO a VALUES (1)");
    tx.commit().unwrap();
    // odłożone sprawdzenie działa przed ON COMMIT, więc zły wiersz nie zniknie po cichu
    let mut tx = s.begin().unwrap();
    tx.run("INSERT INTO b VALUES (1)");
    assert!(matches!(tx.commit(), Err(Error::Sql(e)) if e.code == "23503"));
    let mut tx = s.begin().unwrap();
    tx.run("CREATE TEMP TABLE c (id INT REFERENCES a)");
    match tx.commit() {
        Err(Error::Sql(e)) => {
            assert_eq!((e.code, e.message.as_str()), ("0A000", "unsupported ON COMMIT and foreign key combination"));
            assert_eq!(e.detail.as_deref(), Some("Table \"c\" references \"a\", but they do not have the same ON COMMIT setting."));
        }
        r => panic!("{r:?}"),
    }
    // DROP usuwa też to, co od tabeli zależy
    let mut tx = s.begin().unwrap();
    tx.run("CREATE TEMP TABLE d (id INT PRIMARY KEY) ON COMMIT DROP");
    tx.run("CREATE TEMP TABLE e (id INT REFERENCES d)");
    tx.run("CREATE TEMP VIEW vd AS SELECT id FROM d");
    tx.run("INSERT INTO d VALUES (1)");
    tx.run("INSERT INTO e VALUES (1)");
    tx.commit().unwrap();
    let mut s = s;
    assert_eq!(s.one("SELECT count(*) FROM e"), "1");
    s.run("INSERT INTO e VALUES (2)");
    s.fails("SELECT * FROM vd", "42P01", "relation \"vd\" does not exist");
    s.run("CREATE TABLE perm (id INT PRIMARY KEY)");
    s.fails("CREATE TABLE x (id INT REFERENCES a)", "42P16", "constraints on permanent tables may reference only permanent tables");
    s.fails("CREATE TEMP TABLE x (id INT REFERENCES perm)", "42P16", "constraints on temporary tables may reference only temporary tables");
    db.check_integrity().unwrap();
}

#[test]
fn rollback_and_savepoints() {
    let db = Db::memory().unwrap();
    let mut s = db.session();
    let mut tx = s.begin().unwrap();
    tx.run("CREATE TEMP TABLE t (id INT) ON COMMIT DROP");
    tx.run("INSERT INTO t VALUES (1)");
    drop(tx);
    s.fails("SELECT * FROM t", "42P01", "relation \"t\" does not exist");
    s.run("CREATE TABLE other (id INT)"); // pierwszy zapis po rollbacku odkrywa, że schematu nie ma
    assert_eq!(s.one("SELECT current_schemas(true)"), "{pg_catalog,public}");

    s.run("CREATE TEMP TABLE t (id INT)");
    let mut tx = s.begin().unwrap();
    tx.run("INSERT INTO t VALUES (1)");
    tx.run("SAVEPOINT a");
    tx.run("CREATE TEMP TABLE u (id INT) ON COMMIT DROP");
    tx.run("DROP TABLE t");
    tx.run("ROLLBACK TO a");
    tx.run("INSERT INTO t VALUES (2)");
    tx.commit().unwrap();
    assert_eq!(s.one("SELECT count(*) FROM t"), "2");
    let mut tx = s.begin().unwrap();
    tx.run("DROP TABLE t");
    drop(tx);
    assert_eq!(s.one("SELECT count(*) FROM t"), "2");
    // po usunięciu ostatniej tabeli sesja wraca do zwykłej ścieżki, a potem może zacząć od nowa
    s.run("DROP TABLE t");
    assert_eq!(s.one("SELECT current_schemas(true)"), "{pg_catalog,public}");
    s.run("CREATE TEMP TABLE t (id INT)");
    assert_eq!(s.one("SELECT count(*) FROM t"), "0");
    db.check_integrity().unwrap();
}

#[test]
fn views_and_sequences() {
    let db = Db::memory().unwrap();
    let (mut s, mut other) = (db.session(), db.session());
    s.run("CREATE TABLE p (id INT, v TEXT)");
    s.run("INSERT INTO p VALUES (1, 'p')");
    s.run("CREATE TEMP TABLE t (id INT)");
    s.run("INSERT INTO t VALUES (1), (5)");
    let (_, notices) = jadeite::collect_notices(|| s.run("CREATE VIEW v AS SELECT t.id, p.v FROM t LEFT JOIN p USING (id)"));
    assert_eq!(notices.iter().map(|n| n.message.as_str()).collect::<Vec<_>>(), ["view \"v\" will be a temporary view"]);
    assert_eq!(s.rows("SELECT * FROM v ORDER BY id"), ["1|p", "5|NULL"]);
    other.fails("SELECT * FROM v", "42P01", "relation \"v\" does not exist");
    s.fails("CREATE VIEW public.v AS SELECT * FROM t", "42P16", "cannot create temporary relation in non-temporary schema");
    s.fails("CREATE MATERIALIZED VIEW m AS SELECT * FROM v", "0A000", "materialized views must not use temporary objects");
    s.run("CREATE OR REPLACE TEMP VIEW big AS SELECT id FROM t WHERE id > 3 WITH CHECK OPTION");
    s.run("INSERT INTO big VALUES (9)");
    s.fails("INSERT INTO big VALUES (1)", "44000", "new row violates check option for view \"big\"");
    assert_eq!(s.one("SELECT string_agg(table_name, ',' ORDER BY table_name) FROM information_schema.tables WHERE table_type = 'LOCAL TEMPORARY'"), "big,t,v");
    assert_eq!(s.one("SELECT string_agg(is_updatable, ',' ORDER BY table_name) FROM information_schema.views"), "YES,NO");
    s.fails("DROP TABLE t", "2BP01", "cannot drop table t because other objects depend on it");

    // inna sesja może zmienić zwykłą tabelę, której używa cudzy widok tymczasowy
    other.run("ALTER TABLE p RENAME TO p2");
    other.run("CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'");
    other.run("DROP FUNCTION f()");
    other.fails("ALTER TABLE p2 ALTER COLUMN v TYPE VARCHAR(3)", "0A000", "cannot alter type of a column used by a view or rule");
    assert_eq!(s.one("SELECT v FROM v WHERE id = 1"), "p");
    other.run("DROP TABLE p2 CASCADE");
    s.fails("SELECT * FROM v", "42P01", "relation \"v\" does not exist");
    s.run("DROP TABLE t CASCADE");

    s.run("CREATE SEQUENCE seq START 100");
    s.run("CREATE TABLE uses (id INT DEFAULT nextval('seq'))");
    s.run("CREATE TEMP SEQUENCE seq");
    assert_eq!((s.one("SELECT nextval('seq')"), s.one("SELECT nextval('pg_temp.seq')"), s.one("SELECT nextval('public.seq')")), ("1".into(), "2".into(), "100".into()));
    s.fails("ALTER SEQUENCE seq SET SCHEMA public", "0A000", "cannot move objects into or out of temporary schemas");
    drop(s);
    // sprzątanie sekwencji sesji nie rusza wartości domyślnej, która wymienia zwykłą sekwencję o tej samej nazwie
    other.run("INSERT INTO uses DEFAULT VALUES");
    assert_eq!(other.one("SELECT id FROM uses"), "101");
    db.check_integrity().unwrap();
}

#[test]
fn moving_between_schemas_is_refused() {
    let db = Db::memory().unwrap();
    let mut s = db.session();
    s.run("CREATE TABLE p (id INT)");
    s.run("CREATE TEMP TABLE t (id INT)");
    s.run("CREATE TEMP VIEW v AS SELECT 1 AS x");
    let refused = "cannot move objects into or out of temporary schemas";
    for sql in ["ALTER TABLE t SET SCHEMA public", "ALTER TABLE p SET SCHEMA pg_temp", "ALTER VIEW v SET SCHEMA public"] {
        s.fails(sql, "0A000", refused);
    }
    s.fails("CREATE TYPE pg_temp.mood AS ENUM ('a')", "0A000", "only tables, views and sequences can be created in a temporary schema");
}

#[test]
fn procedures_and_functions() {
    let db = Db::memory().unwrap();
    let mut s = db.session();
    s.run(
        "CREATE FUNCTION total(n INT) RETURNS INT LANGUAGE plpgsql AS $$
         DECLARE r INT;
         BEGIN
           CREATE TEMP TABLE work (x INT) ON COMMIT DROP;
           INSERT INTO work SELECT g FROM generate_series(1, n) g;
           UPDATE work SET x = x * 2;
           SELECT sum(x) INTO r FROM work;
           RETURN r;
         END $$",
    );
    for n in [3, 4, 3] {
        assert_eq!(s.one(&format!("SELECT total({n})")), (n * (n + 1)).to_string());
    }
    s.run("CREATE TABLE log (n BIGINT)");
    s.run("CREATE TEMP TABLE d (x INT) ON COMMIT DELETE ROWS");
    s.run(
        "DO $$
         DECLARE r RECORD;
         BEGIN
           INSERT INTO d VALUES (1), (2), (3);
           INSERT INTO log SELECT count(*) FROM d;
           FOR r IN SELECT x FROM d ORDER BY x LOOP
             COMMIT;
             INSERT INTO log SELECT r.x * 10 + count(*) FROM d;
           END LOOP;
         END $$",
    );
    assert_eq!(s.rows("SELECT n FROM log ORDER BY n"), ["3", "10", "20", "30"]);
    db.check_integrity().unwrap();
}

#[test]
fn finished_sessions_leave_nothing_behind() {
    let db = Db::memory().unwrap();
    let mut keeper = db.session();
    keeper.run("CREATE TEMP TABLE t (id INT PRIMARY KEY)");
    {
        let mut s = db.session();
        s.run("CREATE TEMP TABLE a (id SERIAL PRIMARY KEY)");
        s.run("CREATE TEMP TABLE b (id INT REFERENCES a)");
        s.run("CREATE TEMP VIEW v AS SELECT * FROM b");
        s.run("CREATE TEMP SEQUENCE q");
        s.run("INSERT INTO a DEFAULT VALUES");
    }
    assert_eq!(leftovers(&db), 1); // tylko `keeper`
    // sesja kończy się, gdy pisze ktoś inny: sprząta następny pisarz
    let mut writer = db.session();
    writer.run("CREATE TABLE p (id INT)");
    let mut s = db.session();
    s.run("CREATE TEMP TABLE a (id INT)");
    let mut tx = writer.begin().unwrap();
    tx.run("INSERT INTO p VALUES (1)");
    drop(s);
    tx.commit().unwrap();
    writer.run("INSERT INTO p VALUES (2)");
    assert_eq!(leftovers(&db), 1);
    // wynik czytany po końcu sesji nadal widzi jej tabelę
    let s = db.session();
    s.execute("CREATE TEMP TABLE r (id INT)", &[]).unwrap();
    s.execute("INSERT INTO r SELECT * FROM generate_series(1, 5000)", &[]).unwrap();
    let rows = s.query("SELECT id FROM r", &[]).unwrap();
    drop(s);
    writer.run("INSERT INTO p VALUES (3)");
    assert_eq!(rows.filter(|r| r.is_ok()).count(), 5000);
    writer.run("INSERT INTO p VALUES (4)");
    assert_eq!(leftovers(&db), 1);
    assert_eq!(keeper.one("SELECT count(*) FROM t"), "0");
    db.check_integrity().unwrap();
}

#[test]
fn orphans_from_a_copy_or_crash_are_removed_on_open() {
    let (file, copy) = (TempFile::new("crash"), TempFile::new("copy"));
    let db = Db::open(&file.0).unwrap();
    let mut s = db.session();
    s.run("CREATE TABLE p (id INT)");
    s.run("CREATE TEMP TABLE t (id INT PRIMARY KEY, v TEXT) ON COMMIT PRESERVE ROWS");
    s.run("INSERT INTO t SELECT g, repeat('x', 100) FROM generate_series(1, 2000) g");
    // kopia trwającej bazy wygląda jak plik po awarii: sesja nie zdążyła posprzątać
    db.backup_with(&copy.0, BackupOptions::default()).unwrap();
    let opened = Db::open(&copy.0).unwrap();
    assert_eq!(leftovers(&opened), 0);
    opened.check_integrity().unwrap();
    let mut fresh = opened.session();
    fresh.fails("SELECT * FROM t", "42P01", "relation \"t\" does not exist");
    fresh.run("INSERT INTO p VALUES (1)");
    drop(fresh);
    drop(opened);
    assert_eq!(s.one("SELECT count(*) FROM t"), "2000");
    drop(s);
    drop(db);
    let again = Db::open(&file.0).unwrap();
    assert_eq!(leftovers(&again), 0);
    again.check_integrity().unwrap();
}

#[test]
fn sessions_on_many_threads() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY, v INT)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, -1)", &[]).unwrap();
    std::thread::scope(|scope| {
        for n in 0..6 {
            let db = &db;
            scope.spawn(move || {
                for round in 0..15 {
                    let mut s = db.session();
                    s.run("CREATE TEMP TABLE t (id INT PRIMARY KEY, v INT) ON COMMIT PRESERVE ROWS");
                    s.run(&format!("INSERT INTO t VALUES (1, {n})"));
                    for _ in 0..5 {
                        assert_eq!(s.one("SELECT v FROM t WHERE id = 1"), n.to_string());
                        assert_eq!(s.run("UPDATE t SET v = v WHERE id = 1"), 1);
                    }
                    if round % 2 == 0 {
                        s.run("DROP TABLE t");
                        assert_eq!(s.one("SELECT v FROM t WHERE id = 1"), "-1");
                    }
                }
            });
        }
    });
    db.execute("UPDATE t SET v = 0", &[]).unwrap();
    assert_eq!(leftovers(&db), 0);
    db.check_integrity().unwrap();
}
