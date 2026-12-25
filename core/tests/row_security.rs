//! Polityki wierszy, RLS (0.13.0, 25a4): `CREATE POLICY`, `ENABLE ROW LEVEL SECURITY` i sprawdzanie na każdej drodze odczytu i zapisu.
//! Zgodność z PostgreSQL sprawdza `data/postgres/row_security.sql`.

use jadeite::{Db, Error, Session, Value};
use std::collections::BTreeMap;

fn run(s: &Session, list: &[&str]) {
    for sql in list {
        s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

fn attempt(s: &Session, sql: &str) -> Result<String, Error> {
    let rows = s.query(sql, &[])?.collect::<Result<Vec<_>, _>>()?;
    Ok(rows.iter().map(|r| r.values().iter().map(Value::to_string).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(";"))
}

fn one(s: &Session, sql: &str) -> String {
    attempt(s, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// Kod i treść błędu instrukcji.
fn refused(s: &Session, sql: &str) -> String {
    let reads = ["SELECT", "EXPLAIN", "TABLE", "WITH"].iter().any(|w| sql.starts_with(w));
    let e = if reads { attempt(s, sql).map(|_| ()) } else { s.execute(sql, &[]).map(|_| ()) }.expect_err(sql);
    format!("{} {e}", e.sqlstate())
}

fn acting<'a>(db: &'a Db, role: &str) -> Session<'a> {
    let s = db.session();
    s.execute(&format!("SET ROLE {role}"), &[]).unwrap();
    s
}

const NEW: &str = "42501 new row violates row-level security policy for table \"t\"";

/// Tabela `t`, w której każdy widzi tylko swoje wiersze, i role `ola` oraz `jan` z pełnymi uprawnieniami.
fn notes(db: &Db) -> Session<'_> {
    let s = db.session();
    run(&s, &[
        "CREATE ROLE ola", "CREATE ROLE jan", "CREATE TABLE t (id int PRIMARY KEY, who text, n int)",
        "INSERT INTO t VALUES (1, 'ola', 10), (2, 'jan', 20), (3, 'ola', 30), (4, 'jan', 40)", "GRANT ALL ON t TO PUBLIC",
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY", "CREATE POLICY own ON t USING (who = current_user)",
    ]);
    s
}

#[test]
fn every_read_sees_only_allowed_rows() {
    let db = Db::memory().unwrap();
    let admin = notes(&db);
    run(&admin, &["CREATE INDEX ON t (n)", "CREATE TABLE k (id int)", "INSERT INTO k VALUES (1), (2), (3), (4)", "GRANT SELECT ON k TO PUBLIC"]);
    let s = acting(&db, "ola");
    for (sql, want) in [
        ("SELECT id FROM t ORDER BY id", "1;3"), ("TABLE t", "1|ola|10;3|ola|30"), ("SELECT count(*) FROM t", "2"), ("SELECT id FROM t WHERE id = 2", ""),
        ("SELECT id FROM t WHERE id IN (1, 2, 4)", "1"), ("SELECT id FROM t ORDER BY n DESC LIMIT 1", "3"), ("SELECT id FROM t WHERE n = 20 OR n = 30", "3"),
        ("SELECT k.id, t.id FROM k LEFT JOIN t ON t.id = k.id ORDER BY 1", "1|1;2|NULL;3|3;4|NULL"), ("SELECT k.id FROM k WHERE id IN (SELECT id FROM t)", "1;3"),
        ("SELECT k.id FROM k JOIN t USING (id) ORDER BY 1", "1;3"), ("SELECT k.id FROM k WHERE NOT EXISTS (SELECT 1 FROM t WHERE t.id = k.id)", "2;4"),
        ("SELECT max(n), sum(n) FROM t", "30|40"), ("WITH x AS (SELECT * FROM t) SELECT count(*) FROM x a, x b", "4"), ("SELECT id FROM t UNION SELECT 9 ORDER BY 1", "1;3;9"),
        ("SELECT id FROM t FOR UPDATE", "1;3"), ("SELECT t FROM t WHERE id < 3", "(1,ola,10)"), ("SELECT x.id FROM k, LATERAL (SELECT * FROM t WHERE t.id = k.id) x ORDER BY 1", "1;3"),
        ("SELECT row_security_active('t'), row_security_active('k')", "true|false"),
    ] {
        assert_eq!(one(&s, sql), want, "{sql}");
    }
    // ta sama instrukcja z pamięci planów, na zmianę z różnymi rolami
    let j = acting(&db, "jan");
    for _ in 0..3 {
        assert_eq!(one(&s, "SELECT id FROM t WHERE n > 5"), "1;3");
        assert_eq!(one(&j, "SELECT id FROM t WHERE n > 5"), "2;4");
        assert_eq!(one(&admin, "SELECT id FROM t WHERE n > 5"), "1;2;3;4");
        assert_eq!(one(&s, "SELECT n FROM t WHERE id = 1"), "10");
        assert_eq!(one(&j, "SELECT n FROM t WHERE id = 1"), "");
    }
    run(&admin, &["ALTER ROLE jan BYPASSRLS"]);
    assert_eq!(one(&j, "SELECT count(*) FROM t"), "4");
    run(&admin, &["ALTER TABLE t DISABLE ROW LEVEL SECURITY"]);
    assert_eq!(one(&s, "SELECT count(*) FROM t"), "4");
    db.check_integrity().unwrap();
}

#[test]
fn every_write_is_checked() {
    let db = Db::memory().unwrap();
    let admin = notes(&db);
    let s = acting(&db, "ola");
    for (sql, count) in [
        ("UPDATE t SET n = n + 1", 2), ("UPDATE t SET n = 0 WHERE id = 2", 0), ("DELETE FROM t WHERE id = 4", 0), ("INSERT INTO t VALUES (5, 'ola', 5)", 1),
        ("INSERT INTO t VALUES (2, 'ola', 5) ON CONFLICT DO NOTHING", 0), ("INSERT INTO t VALUES (5, 'ola', 6) ON CONFLICT (id) DO UPDATE SET n = excluded.n", 1),
        ("UPDATE t SET n = x.n FROM t x WHERE x.id = t.id", 3), ("DELETE FROM t USING t x WHERE x.id = 2", 0), ("DELETE FROM t WHERE id = 5", 1),
        ("MERGE INTO t USING (VALUES (1), (7)) v(i) ON id = i WHEN MATCHED THEN UPDATE SET n = 1 WHEN NOT MATCHED THEN INSERT VALUES (i, 'ola', 7)", 2),
        ("MERGE INTO t USING (VALUES (7)) v(i) ON id = i WHEN MATCHED THEN DELETE", 1),
    ] {
        assert_eq!(s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}")), count, "{sql}");
    }
    for sql in [
        "INSERT INTO t VALUES (9, 'jan', 1)", "INSERT INTO t SELECT 9, 'jan', 1", "UPDATE t SET who = 'jan'", "UPDATE t SET who = 'jan' WHERE id = 1",
        "INSERT INTO t VALUES (1, 'ola', 1) ON CONFLICT (id) DO UPDATE SET who = 'jan'", "INSERT INTO t VALUES (1, 'jan', 1) ON CONFLICT (id) DO NOTHING",
        "MERGE INTO t USING (VALUES (1)) v(i) ON id = i WHEN MATCHED THEN UPDATE SET who = 'jan'",
        "MERGE INTO t USING (VALUES (8)) v(i) ON id = i WHEN NOT MATCHED THEN INSERT VALUES (i, 'jan', 0)",
        "WITH x AS (UPDATE t SET who = 'jan' RETURNING id) SELECT * FROM x",
    ] {
        assert!(refused(&s, sql).starts_with(NEW), "{sql}: {}", refused(&s, sql));
    }
    let hidden = refused(&s, "INSERT INTO t VALUES (2, 'ola', 1) ON CONFLICT (id) DO UPDATE SET n = 1");
    assert!(hidden.starts_with("42501 new row violates row-level security policy (USING expression) for table \"t\""), "{hidden}");
    // cudzy wiersz zajmuje klucz: błąd nie pokazuje jego wartości
    let taken = refused(&s, "INSERT INTO t VALUES (2, 'ola', 1)");
    assert!(taken.starts_with("23505") && !taken.contains("jan") && !taken.contains("Key ("), "{taken}");
    let copy = refused(&s, "COPY t FROM '/nope'");
    assert!(copy.starts_with("42501") || copy.starts_with("0A000"), "{copy}");
    assert_eq!(one(&admin, "SELECT * FROM t ORDER BY id"), "1|ola|1;2|jan|20;3|ola|31;4|jan|40");
    // bez RETURNING i bez WHERE instrukcja nie czyta tabeli, więc wystarczy polityka polecenia
    run(&admin, &["DROP POLICY own ON t", "CREATE POLICY i ON t FOR INSERT WITH CHECK (true)", "CREATE POLICY u ON t FOR UPDATE USING (who = 'ola')", "CREATE POLICY d ON t FOR DELETE USING (true)"]);
    assert_eq!(one(&s, "SELECT count(*) FROM t"), "0");
    run(&s, &["INSERT INTO t VALUES (6, 'ela', 0)"]);
    assert!(refused(&s, "INSERT INTO t VALUES (7, 'ela', 0) RETURNING id").starts_with(NEW));
    assert_eq!(s.execute("UPDATE t SET n = 5", &[]).unwrap(), 2);
    assert_eq!(s.execute("UPDATE t SET n = n", &[]).unwrap(), 0);
    assert_eq!(s.execute("DELETE FROM t WHERE id > 0", &[]).unwrap(), 0);
    assert_eq!(s.execute("DELETE FROM t", &[]).unwrap(), 5);
    db.check_integrity().unwrap();
}

#[test]
fn restrictive_policies_must_all_pass() {
    let db = Db::memory().unwrap();
    let admin = notes(&db);
    run(&admin, &["CREATE POLICY few ON t AS RESTRICTIVE USING (n < 25)", "CREATE POLICY big ON t AS RESTRICTIVE FOR UPDATE TO ola USING (true) WITH CHECK (n < 20)"]);
    let (s, j) = (acting(&db, "ola"), acting(&db, "jan"));
    assert_eq!((one(&s, "SELECT id FROM t"), one(&j, "SELECT id FROM t")), ("1".into(), "2".into()));
    assert!(refused(&s, "UPDATE t SET n = 22").starts_with("42501 new row violates row-level security policy \"big\" for table \"t\""));
    assert!(refused(&s, "INSERT INTO t VALUES (9, 'ola', 50)").starts_with("42501 new row violates row-level security policy \"few\" for table \"t\""));
    run(&j, &["UPDATE t SET n = 22"]);
    run(&admin, &["DROP POLICY own ON t"]);
    // sama polityka ograniczająca niczego nie dopuszcza
    assert_eq!(one(&j, "SELECT count(*) FROM t"), "0");
}

#[test]
fn owners_are_limited_only_by_force() {
    let db = Db::memory().unwrap();
    let admin = notes(&db);
    run(&admin, &["ALTER TABLE t OWNER TO ola", "CREATE ROLE szef", "GRANT ola TO szef"]);
    let (s, b) = (acting(&db, "ola"), acting(&db, "szef"));
    assert_eq!(one(&s, "SELECT count(*) FROM t"), "4");
    assert_eq!(one(&b, "SELECT count(*) FROM t"), "4");
    run(&s, &["ALTER TABLE t FORCE ROW LEVEL SECURITY"]);
    assert_eq!(one(&s, "SELECT count(*), row_security_active('t') FROM t"), "2|true");
    assert_eq!(one(&b, "SELECT count(*) FROM t"), "0");
    assert_eq!(one(&admin, "SELECT count(*), row_security_active('t') FROM t"), "4|false");
    run(&s, &["SET row_security = off"]);
    let e = refused(&s, "SELECT * FROM t");
    assert!(e.starts_with("42501 query would be affected by row-level security policy for table \"t\""), "{e}");
    assert!(refused(&s, "DELETE FROM t").starts_with("42501 query would be"));
    run(&s, &["SET row_security = on"]);
    assert_eq!(one(&s, "SELECT count(*) FROM t"), "2");
    run(&s, &["ALTER TABLE t NO FORCE ROW LEVEL SECURITY"]);
    assert_eq!(one(&s, "SELECT count(*) FROM t"), "4");
    for sql in ["CREATE POLICY x ON t", "DROP POLICY own ON t", "ALTER POLICY own ON t RENAME TO z", "ALTER TABLE t DISABLE ROW LEVEL SECURITY", "COMMENT ON POLICY own ON t IS 'x'"] {
        assert!(refused(&acting(&db, "jan"), sql).starts_with("42501 must be owner of"), "{sql}");
    }
}

#[test]
fn views_functions_and_triggers_use_the_right_role() {
    let db = Db::memory().unwrap();
    let admin = notes(&db);
    run(&admin, &[
        "CREATE VIEW v AS SELECT * FROM t", "CREATE VIEW o AS SELECT * FROM t", "ALTER VIEW o OWNER TO ola", "CREATE VIEW i WITH (security_invoker = true) AS SELECT * FROM t",
        "ALTER VIEW i OWNER TO ola", "GRANT ALL ON v, o, i TO PUBLIC", "CREATE FUNCTION f() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM t'",
        "CREATE FUNCTION g() RETURNS bigint LANGUAGE sql SECURITY DEFINER AS 'SELECT count(*) FROM t'",
        "CREATE FUNCTION who() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN IF NEW.n = 0 THEN NEW.who := ''jan''; END IF; RETURN NEW; END'",
        "CREATE TRIGGER w BEFORE INSERT OR UPDATE ON t FOR EACH ROW EXECUTE FUNCTION who()",
    ]);
    // w polityce current_user to zawsze ten, kto pyta, a prawo do wierszy wynika z właściciela widoku
    let j = acting(&db, "jan");
    assert_eq!(one(&j, "SELECT (SELECT count(*) FROM v), (SELECT count(*) FROM o), (SELECT count(*) FROM i), f(), g()"), "4|2|2|2|4");
    assert_eq!(one(&j, "SELECT string_agg(id::text, ',') FROM i"), "2,4");
    run(&admin, &["CREATE POLICY see ON t FOR SELECT TO ola USING (n = 10)"]);
    assert_eq!(one(&j, "SELECT string_agg(id::text, ',') FROM o"), "1,2,4");
    assert_eq!(one(&j, "SELECT string_agg(id::text, ',') FROM i"), "2,4");
    run(&admin, &["DROP POLICY see ON t"]);
    assert!(refused(&j, "INSERT INTO i VALUES (9, 'ola', 1)").starts_with(NEW));
    assert_eq!(j.execute("UPDATE i SET n = n + 1", &[]).unwrap(), 2);
    assert_eq!(j.execute("UPDATE v SET n = n + 1", &[]).unwrap(), 4);
    // liczy się wiersz po wyzwalaczu BEFORE
    run(&j, &["INSERT INTO t VALUES (9, 'ola', 0)"]);
    assert!(refused(&acting(&db, "ola"), "UPDATE t SET n = 0 WHERE id = 1").starts_with(NEW));
}

#[test]
fn policies_may_read_other_tables() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, &[
        "CREATE ROLE ola", "CREATE TABLE team (who text, grp int)", "CREATE TABLE doc (id int PRIMARY KEY, grp int)", "INSERT INTO team VALUES ('ola', 1), ('ola', 3)",
        "INSERT INTO doc SELECT i, i % 4 FROM generate_series(1, 12) i", "ALTER TABLE doc ENABLE ROW LEVEL SECURITY", "GRANT ALL ON doc, team TO ola",
        "CREATE POLICY mine ON doc USING (grp IN (SELECT grp FROM team WHERE who = current_user))",
    ]);
    let o = acting(&db, "ola");
    assert_eq!(one(&o, "SELECT id FROM doc ORDER BY id"), "1;3;5;7;9;11");
    run(&o, &["INSERT INTO doc VALUES (21, 3)", "UPDATE doc SET grp = 1 WHERE id = 21", "DELETE FROM doc WHERE id = 21"]);
    assert!(refused(&o, "INSERT INTO doc VALUES (21, 2)").starts_with("42501 new row"));
    // tabela z polityki też ma swoje polityki i uprawnienia
    run(&s, &["ALTER TABLE team ENABLE ROW LEVEL SECURITY", "CREATE POLICY one ON team USING (grp = 1)"]);
    assert_eq!(one(&o, "SELECT count(*) FROM doc"), "3");
    run(&s, &["REVOKE ALL ON team FROM ola"]);
    assert!(refused(&o, "SELECT count(*) FROM doc").starts_with("42501 permission denied for table team"));
    run(&s, &["GRANT SELECT ON team TO ola", "CREATE POLICY loops ON team USING (EXISTS (SELECT 1 FROM doc))"]);
    for sql in ["SELECT * FROM doc", "SELECT * FROM team", "INSERT INTO doc VALUES (30, 1)", "UPDATE doc SET grp = 1"] {
        assert!(refused(&o, sql).starts_with("42P17 infinite recursion detected in policy for relation"), "{sql}: {}", refused(&o, sql));
    }
    assert_eq!(one(&s, "SELECT count(*) FROM doc"), "12");
}

#[test]
fn definitions_are_checked_and_follow_their_table() {
    let db = Db::memory().unwrap();
    let s = notes(&db);
    for (sql, want) in [
        ("CREATE POLICY own ON t", "42710"), ("CREATE POLICY x ON nope", "42P01"), ("CREATE POLICY x ON t USING (nope)", "42703"), ("CREATE POLICY x ON t USING (n)", "42804"),
        ("CREATE POLICY x ON t USING (count(*) > 1)", "42803"), ("CREATE POLICY x ON t USING (rank() OVER () > 1)", "42P20"), ("CREATE POLICY x ON t FOR INSERT USING (true)", "42601"),
        ("CREATE POLICY x ON t FOR SELECT WITH CHECK (true)", "42601"), ("CREATE POLICY x ON t TO nobody", "42704"), ("CREATE POLICY x ON t AS WRONG", "42601"),
        ("DROP POLICY x ON t", "42704"), ("ALTER POLICY x ON t RENAME TO y", "42704"), ("ALTER POLICY own ON t RENAME TO own", "42710"), ("ALTER TABLE t DROP COLUMN who", "2BP01"),
        ("ALTER TABLE t ALTER who TYPE varchar", "0A000"), ("DROP ROLE jan", "2BP01"),
    ] {
        if sql.starts_with("DROP ROLE") {
            run(&s, &["CREATE POLICY for_jan ON t TO jan", "REVOKE ALL ON t FROM jan"]);
        }
        assert!(refused(&s, sql).starts_with(want), "{sql}: {}", refused(&s, sql));
    }
    run(&s, &[
        "DROP POLICY for_jan ON t", "DROP POLICY IF EXISTS for_jan ON t", "ALTER POLICY own ON t RENAME TO mine", "COMMENT ON POLICY mine ON t IS 'x'", "ALTER TABLE t RENAME who TO owner",
        "ALTER TABLE t RENAME TO notes", "CREATE SCHEMA app", "ALTER TABLE notes SET SCHEMA app", "GRANT USAGE ON SCHEMA app TO ola",
    ]);
    let o = acting(&db, "ola");
    assert_eq!(one(&o, "SELECT id FROM app.notes"), "1;3");
    run(&s, &["ALTER POLICY mine ON app.notes TO ola USING (n = 10) WITH CHECK (n < 100)"]);
    assert_eq!(one(&o, "SELECT id FROM app.notes"), "1");
    assert_eq!(one(&acting(&db, "ola"), "SELECT owner FROM app.notes"), "ola");
    run(&s, &["DROP OWNED BY ola", "DROP ROLE ola", "DROP ROLE jan", "ALTER TABLE app.notes DROP COLUMN n CASCADE", "DROP SCHEMA app CASCADE"]);
    db.check_integrity().unwrap();
}

#[test]
fn functions_in_conditions_never_see_hidden_rows() {
    let db = Db::memory().unwrap();
    let s = notes(&db);
    run(&s, &[
        "CREATE FUNCTION leak(text) RETURNS boolean LANGUAGE plpgsql COST 0.0001 AS 'BEGIN RAISE NOTICE ''%'', $1; RETURN true; END'", "CREATE TABLE k (id int)",
        "INSERT INTO k VALUES (1), (2)", "GRANT SELECT ON k TO PUBLIC", "CREATE VIEW v WITH (security_invoker = true) AS SELECT * FROM t WHERE leak(who)", "GRANT ALL ON v TO PUBLIC",
    ]);
    let o = acting(&db, "ola");
    for sql in [
        "SELECT * FROM t WHERE leak(who)", "SELECT * FROM k JOIN t ON leak(who) AND k.id = t.id", "UPDATE t SET n = 1 WHERE leak(who)", "DELETE FROM t WHERE leak(who) AND n < 0",
        "INSERT INTO t VALUES (2, 'ola', 0) ON CONFLICT (id) DO UPDATE SET n = 1 WHERE leak(t.who)", "SELECT * FROM v", "INSERT INTO v VALUES (2, 'ola', 0) ON CONFLICT (id) DO UPDATE SET n = 1",
        "MERGE INTO t USING k ON k.id = t.id AND leak(who) WHEN MATCHED THEN UPDATE SET n = 1", "SELECT * FROM t WHERE id = 2 AND leak(who)",
    ] {
        let (_, seen) = jadeite::collect_notices(|| s_run(&o, sql));
        assert!(seen.iter().all(|n| n.message == "ola"), "{sql}: {seen:?}");
    }
}

fn s_run(s: &Session, sql: &str) {
    let _ = attempt(s, sql).err().filter(|e| e.sqlstate() == "02000").map(|_| s.execute(sql, &[]));
}

#[test]
fn policies_survive_reopening() {
    let dir = std::env::temp_dir().join(format!("jadeite-rls-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.jdt");
    {
        let db = Db::open(&path).unwrap();
        run(&notes(&db), &["ALTER TABLE t FORCE ROW LEVEL SECURITY", "CREATE POLICY few ON t AS RESTRICTIVE FOR SELECT TO ola, jan USING (n < 35)"]);
        db.close().unwrap();
    }
    let db = Db::open(&path).unwrap();
    assert_eq!(one(&acting(&db, "ola"), "SELECT id FROM t"), "1;3");
    assert_eq!(one(&acting(&db, "jan"), "SELECT id FROM t"), "2");
    db.check_integrity().unwrap();
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn fixture() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format29_policies.jdt")
}

#[test]
#[ignore = "writes tests/data/format29_policies.jdt"]
fn write_format29_policies() {
    assert!(!fixture().exists(), "remove the old file first");
    let db = Db::open(fixture()).unwrap();
    run(&notes(&db), &[
        "ALTER TABLE t FORCE ROW LEVEL SECURITY", "CREATE TABLE team (who text, lim int)", "INSERT INTO team VALUES ('ola', 25), ('jan', 100)", "GRANT SELECT ON team TO PUBLIC",
        "CREATE POLICY few ON t AS RESTRICTIVE FOR SELECT TO ola, jan USING (n < (SELECT lim FROM team WHERE who = current_user))",
        "CREATE POLICY put ON t AS RESTRICTIVE FOR INSERT WITH CHECK (n > 0)", "COMMENT ON POLICY put ON t IS 'only positive'",
    ]);
    db.close().unwrap();
}

#[test]
fn format29_policies_open() {
    let dir = std::env::temp_dir().join(format!("jadeite-rls29-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("x.jdt");
    std::fs::copy(fixture(), &path).unwrap();
    for i in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        let o = acting(&db, "ola");
        assert_eq!((one(&o, "SELECT id FROM t"), one(&acting(&db, "jan"), "SELECT id FROM t")), ("1".into(), "2;4".into()));
        assert!(refused(&o, "INSERT INTO t VALUES (8, 'ola', 0)").starts_with("42501 new row violates row-level security policy \"put\""));
        run(&o, &[&format!("INSERT INTO t VALUES (1{i}, 'ola', 50)")]);
        drop(o);
        db.close().unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Długi łańcuch polityk, z których każda czyta następną tabelę, ma dać błąd, a nie przepełnić stos.
#[test]
fn long_chains_of_policies_fit_on_a_small_stack() {
    let size = if cfg!(debug_assertions) { 8 << 20 } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) { 496 << 10 } else { 608 << 10 };
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, &["CREATE ROLE ola", "CREATE TABLE c40 (id int)", "GRANT ALL ON c40 TO ola"]);
    for i in (0..40).rev() {
        run(&s, &[
            &format!("CREATE TABLE c{i} (id int)"), &format!("INSERT INTO c{i} VALUES (1)"), &format!("GRANT ALL ON c{i} TO ola"), &format!("ALTER TABLE c{i} ENABLE ROW LEVEL SECURITY"),
            &format!("CREATE POLICY p ON c{i} USING ({} (id IN (SELECT id FROM c{})){})", "(".repeat(30), i + 1, ")".repeat(30)),
        ]);
    }
    run(&s, &["INSERT INTO c40 VALUES (1)"]);
    std::thread::scope(|t| {
        std::thread::Builder::new().stack_size(size).spawn_scoped(t, || {
            let o = acting(&db, "ola");
            for sql in ["SELECT * FROM c0", "UPDATE c0 SET id = id", "INSERT INTO c0 VALUES (1) RETURNING id"] {
                assert!(refused(&o, sql).starts_with("54001"), "{sql}");
            }
            assert_eq!(one(&o, "SELECT * FROM c30"), "1");
        }).unwrap().join().unwrap();
    });
}

// ---------------------------------------------------------------- model losowy

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

type Pair = (i64, i64);

/// Warunek polityki albo WHERE: tekst i to samo w Ruście.
#[derive(Clone, Copy, Debug)]
enum Test {
    True,
    Above(i64),
    Is(i64),
    Even,
    Key(i64),
    Listed,
}

impl Test {
    fn random(r: &mut Rng) -> Test {
        let k = r.below(6) as i64;
        [Test::True, Test::Above(k), Test::Is(k), Test::Even, Test::Key(k * 3), Test::Listed][r.below(6)]
    }

    fn text(self) -> String {
        match self {
            Test::True => "true".into(),
            Test::Above(k) => format!("a > {k}"),
            Test::Is(k) => format!("a = {k}"),
            Test::Even => "a % 2 = 0".into(),
            Test::Key(k) => format!("id < {k}"),
            Test::Listed => "a IN (SELECT n FROM allowed)".into(),
        }
    }

    fn holds(self, (id, a): Pair) -> bool {
        match self {
            Test::True => true,
            Test::Above(k) => a > k,
            Test::Is(k) => a == k,
            Test::Even => a % 2 == 0,
            Test::Key(k) => id < k,
            Test::Listed => matches!(a, 1 | 2 | 5),
        }
    }
}

#[derive(Debug)]
struct Rule {
    command: &'static str,
    permissive: bool,
    /// 0 i 1 = rola, 2 = PUBLIC.
    role: usize,
    using: Option<Test>,
    check: Option<Test>,
}

struct Model {
    rows: BTreeMap<i64, i64>,
    rules: Vec<Rule>,
}

impl Model {
    /// Czy polityki polecenia `command` dopuszczają wiersz? `new` = wiersz zapisywany (WITH CHECK, a bez niego USING).
    fn allows(&self, who: usize, command: &str, new: bool, row: Pair) -> bool {
        let mine = self.rules.iter().filter(|r| (r.role == 2 || r.role == who) && (r.command == "ALL" || r.command == command));
        // polityka bez warunku niczego nie dopuszcza i niczego nie zabrania
        let ok = |r: &Rule| (if new { r.check.or(r.using) } else { r.using }).map(|t| t.holds(row));
        let (mut any, mut all) = (false, true);
        for r in mine {
            if r.permissive { any |= ok(r) == Some(true) } else { all &= ok(r) != Some(false) }
        }
        any && all
    }

    fn sees(&self, who: usize, row: Pair) -> bool {
        self.allows(who, "SELECT", false, row)
    }

    /// Wynik zapisu: `None` = błąd 42501.
    fn written(&self, who: usize, command: &str, read: bool, row: Pair) -> Option<()> {
        (self.allows(who, command, true, row) && (!read || self.sees(who, row))).then_some(())
    }
}

/// Losowe polityki i instrukcje. Reguły PostgreSQL są policzone tu drugi raz, na zwykłej mapie wierszy.
#[test]
fn random_policies_match_a_model() {
    let get = |k: &str, d: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let (rounds, mut rng) = (get("JADEITE_RLS_ROUNDS", 250), Rng(get("JADEITE_RLS_SEED", 0x9E37_79B9)));
    let db = Db::memory().unwrap();
    let admin = db.session();
    run(&admin, &[
        "CREATE ROLE r0", "CREATE ROLE r1", "CREATE TABLE allowed (n int)", "INSERT INTO allowed VALUES (1), (2), (5)", "CREATE TABLE t (id int PRIMARY KEY, a int)", "CREATE INDEX ON t (a)",
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY", "CREATE VIEW v WITH (security_invoker = true) AS SELECT id, a FROM t", "CREATE VIEW o AS SELECT id, a FROM t", "ALTER VIEW o OWNER TO r0",
        "GRANT ALL ON allowed, t, v, o TO PUBLIC",
    ]);
    let sessions = [acting(&db, "r0"), acting(&db, "r1")];
    let mut m = Model { rows: BTreeMap::new(), rules: Vec::new() };
    let (mut done, mut denied, mut hidden) = (0, 0, 0);
    for round in 0..rounds {
        run(&admin, &["DELETE FROM t"]);
        m.rows = (1..=12).map(|i| (i, rng.below(7) as i64)).collect();
        for (i, a) in &m.rows {
            run(&admin, &[&format!("INSERT INTO t VALUES ({i}, {a})")]);
        }
        for i in 0..m.rules.len() {
            run(&admin, &[&format!("DROP POLICY p{i} ON t")]);
        }
        m.rules = (0..1 + rng.below(5)).map(|_| {
            let command = ["ALL", "ALL", "SELECT", "INSERT", "UPDATE", "DELETE"][rng.below(6)];
            let mut test = |may: bool, odds: usize| (may && rng.below(odds) > 0).then(|| Test::random(&mut rng));
            let (using, check) = (test(command != "INSERT", 8), test(!matches!(command, "SELECT" | "DELETE"), 2));
            Rule { command, permissive: rng.below(4) > 0, role: rng.below(3), using, check }
        }).collect();
        for (i, r) in m.rules.iter().enumerate() {
            let kind = if r.permissive { "PERMISSIVE" } else { "RESTRICTIVE" };
            let using = r.using.map(|t| format!(" USING ({})", t.text())).unwrap_or_default();
            let check = r.check.map(|t| format!(" WITH CHECK ({})", t.text())).unwrap_or_default();
            run(&admin, &[&format!("CREATE POLICY p{i} ON t AS {kind} FOR {} TO {}{using}{check}", r.command, ["r0", "r1", "PUBLIC"][r.role])]);
        }
        for _ in 0..14 {
            let role = rng.below(2);
            let rel = ["t", "t", "v", "o"][rng.below(4)];
            // widok `o` czyta tabelę prawami swojego właściciela
            let who = if rel == "o" { 0 } else { role };
            let (cond, id, a) = (Test::random(&mut rng), 1 + rng.below(16) as i64, rng.below(7) as i64);
            let filter = (rng.below(3) > 0).then_some(cond);
            let place = filter.map(|t| format!(" WHERE {}", t.text())).unwrap_or_default();
            let returning = rng.below(3) == 0;
            let tail = if returning { " RETURNING id, a" } else { "" };
            let mut next = m.rows.clone();
            // jak w PostgreSQL liczy się to, co czyta instrukcja, a nie zapytanie widoku
            let read = returning || filter.is_some_and(|t| !matches!(t, Test::True));
            let hit = |command: &str, read: bool| -> Vec<Pair> {
                let old = m.rows.iter().map(|(&i, &a)| (i, a));
                old.filter(|&r| m.allows(who, command, false, r) && (!read || m.sees(who, r)) && filter.is_none_or(|t| t.holds(r))).collect()
            };
            let (sql, want): (String, Option<Vec<Pair>>) = match rng.below(7) {
                0 | 1 => (format!("SELECT id, a FROM {rel}{place} ORDER BY id"), Some(m.rows.iter().map(|(&i, &a)| (i, a)).filter(|&r| m.sees(who, r) && filter.is_none_or(|t| t.holds(r))).collect())),
                2 => {
                    // `a = a + 1` czyta kolumnę, stała nie
                    let grows = rng.below(2) == 0;
                    let read = read || grows;
                    let rows: Vec<Pair> = hit("UPDATE", read).into_iter().map(|(i, x)| (i, if grows { x + 1 } else { a })).collect();
                    let ok = rows.iter().try_for_each(|&r| m.written(who, "UPDATE", read, r));
                    next.extend(rows.iter().copied());
                    (format!("UPDATE {rel} SET a = {}{place}{tail}", if grows { "a + 1".into() } else { a.to_string() }), ok.map(|_| rows))
                }
                3 => {
                    let rows = hit("DELETE", read);
                    next.retain(|i, _| !rows.iter().any(|r| r.0 == *i));
                    (format!("DELETE FROM {rel}{place}{tail}"), Some(rows))
                }
                4 => {
                    let id = m.rows.keys().max().unwrap_or(&0) + 1;
                    next.insert(id, a);
                    let source = if rng.below(2) == 0 { format!("VALUES ({id}, {a})") } else { format!("SELECT {id}, {a}") };
                    (format!("INSERT INTO {rel} {source}{tail}"), m.written(who, "INSERT", returning, (id, a)).map(|_| vec![(id, a)]))
                }
                5 => {
                    let sql = format!("INSERT INTO t VALUES ({id}, {a}) ON CONFLICT (id) DO UPDATE SET a = excluded.a{tail}");
                    let mut ok = m.written(role, "INSERT", true, (id, a));
                    if let Some(&old) = m.rows.get(&id) {
                        let old = (id, old);
                        ok = ok.filter(|_| m.allows(role, "UPDATE", false, old) && m.sees(role, old)).and_then(|_| m.written(role, "UPDATE", true, (id, a)));
                    }
                    next.insert(id, a);
                    (sql, ok.map(|_| vec![(id, a)]))
                }
                _ => {
                    let sql = format!("MERGE INTO t USING (VALUES ({id})) s(i) ON id = i WHEN MATCHED THEN UPDATE SET a = {a}");
                    let old = m.rows.get(&id).map(|&x| (id, x)).filter(|&r| m.sees(role, r));
                    let ok = old.is_none_or(|r| m.allows(role, "UPDATE", false, r) && m.written(role, "UPDATE", true, (id, a)).is_some());
                    if old.is_some() {
                        next.insert(id, a);
                    }
                    (sql, ok.then(|| old.map(|_| (id, a)).into_iter().collect()))
                }
            };
            let what = format!("round {round}, r{role}: {sql}\n{:#?}\n{:?}", m.rules, m.rows);
            let selects = sql.starts_with("SELECT") || sql.contains("RETURNING");
            let got = if selects { attempt(&sessions[role], &sql) } else { sessions[role].execute(&sql, &[]).map(|n| n.to_string()) };
            match want {
                Some(rows) => {
                    let mut got: Vec<_> = got.unwrap_or_else(|e| panic!("{e}\n{what}")).split_terminator(';').map(String::from).collect();
                    let mut shown = if selects { rows.iter().map(|r| format!("{}|{}", r.0, r.1)).collect() } else { vec![rows.len().to_string()] };
                    // RETURNING nie ma ustalonej kolejności
                    got.sort();
                    shown.sort();
                    assert_eq!(got, shown, "{what}");
                    if !sql.starts_with("SELECT") {
                        m.rows = next;
                    }
                    done += 1;
                    hidden += usize::from(rows.is_empty());
                }
                None => {
                    assert_eq!(got.expect_err(&what).sqlstate(), "42501", "{what}");
                    denied += 1;
                }
            }
        }
        let all: Vec<_> = m.rows.iter().map(|(i, a)| format!("{i}|{a}")).collect();
        assert_eq!(one(&admin, "SELECT id, a FROM t ORDER BY id"), all.join(";"), "round {round}");
    }
    assert!(done > rounds * 5 && denied > rounds && hidden > rounds as usize, "{done} {denied} {hidden}");
    db.check_integrity().unwrap();
}
