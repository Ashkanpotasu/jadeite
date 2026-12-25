//! Właściciele i uprawnienia (0.13.0, 25a2): `GRANT`, `REVOKE`, `OWNER TO` i sprawdzanie w każdej instrukcji, także z planem z pamięci.
//! Zgodność z PostgreSQL sprawdza `data/postgres/privileges.sql`.

use jadeite::{Db, Error, Options, Session, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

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
    // instrukcje bez wyniku idą przez `execute`, reszta przez `query`
    let reads = ["SELECT", "EXPLAIN"].iter().any(|w| sql.starts_with(w));
    let e = if reads { attempt(s, sql).map(|_| ()) } else { s.execute(sql, &[]).map(|_| ()) }.expect_err(sql);
    format!("{} {e}", e.sqlstate())
}

fn acting<'a>(db: &'a Db, role: &str) -> Session<'a> {
    let s = db.session();
    s.execute(&format!("SET ROLE {role}"), &[]).unwrap();
    s
}

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = Dir(std::env::temp_dir().join(format!("jadeite-privileges-{name}-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&d.0);
        std::fs::create_dir_all(&d.0).unwrap();
        d
    }

    fn file(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().replace('\'', "''")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn nothing_is_allowed_without_a_grant() {
    let db = Db::memory().unwrap();
    let admin = db.session();
    run(&admin, &[
        "CREATE ROLE ola", "CREATE SCHEMA app", "CREATE TABLE t (id int PRIMARY KEY, a text)", "CREATE TABLE app.x (id int)", "CREATE SEQUENCE q",
        "CREATE VIEW v AS SELECT id FROM t", "CREATE MATERIALIZED VIEW m AS SELECT id FROM t", "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
        "REVOKE ALL ON FUNCTION f() FROM PUBLIC",
    ]);
    let s = acting(&db, "ola");
    for (sql, want) in [
        ("SELECT * FROM t", "42501 permission denied for table t"),
        ("SELECT 1 FROM t LIMIT 0", "42501 permission denied for table t"),
        ("EXPLAIN SELECT * FROM t", "42501 permission denied for table t"),
        ("SELECT * FROM v", "42501 permission denied for view v"),
        ("SELECT * FROM m", "42501 permission denied for materialized view m"),
        ("SELECT * FROM app.x", "42501 permission denied for schema app"),
        ("SELECT f()", "42501 permission denied for function f"),
        ("SELECT nextval('q')", "42501 permission denied for sequence q"),
        ("INSERT INTO t VALUES (1)", "42501 permission denied for table t"),
        ("UPDATE t SET a = 'x'", "42501 permission denied for table t"),
        ("DELETE FROM t", "42501 permission denied for table t"),
        ("TRUNCATE t", "42501 permission denied for table t"),
        ("WITH d AS (DELETE FROM t RETURNING id) INSERT INTO t SELECT id + 1 FROM d", "42501 permission denied for table t"),
        ("CREATE TABLE mine (id int)", "42501 permission denied for schema public"),
        ("CREATE TABLE mine AS SELECT 1 AS a", "42501 permission denied for schema public"),
        ("DROP TABLE t", "42501 must be owner of table t"),
        ("CREATE INDEX ON t (a)", "42501 must be owner of table t"),
        ("REFRESH MATERIALIZED VIEW m", "42501"),
        ("REINDEX TABLE t", "42501"),
        ("CREATE ROLE other", "42501"),
    ] {
        let got = refused(&s, sql);
        assert!(got.starts_with(want), "{sql}: {got}");
    }
    // nic z tego nie zostało, a administrator może wszystko
    assert_eq!(one(&admin, "SELECT count(*) FROM t"), "0");
    db.check_integrity().unwrap();
}

/// Plan z pamięci jest wspólny dla sesji, a uprawnienia nie: każda rola i każda zmiana uprawnień musi być sprawdzona od nowa.
#[test]
fn cached_plans_ask_every_role() {
    let db = Db::memory().unwrap();
    let admin = db.session();
    run(&admin, &["CREATE ROLE ola", "CREATE ROLE jan", "CREATE TABLE t (id int PRIMARY KEY, a int, b int)", "GRANT SELECT ON t TO ola", "GRANT INSERT, UPDATE ON t TO jan"]);
    let (ola, jan) = (acting(&db, "ola"), acting(&db, "jan"));
    let (read, insert, update) = ("SELECT a FROM t WHERE id = $1", "INSERT INTO t VALUES ($1, 1, 2)", "UPDATE t SET a = 5");
    for i in 0..300 {
        let p = [Value::Integer(i)];
        let get = |s: &Session| s.query(read, &p).and_then(|r| r.collect::<Result<Vec<_>, _>>());
        admin.execute(insert, &p).unwrap();
        assert_eq!(get(&admin).unwrap().len(), 1);
        assert_eq!(get(&ola).unwrap().len(), 1);
        assert_eq!(get(&jan).unwrap_err().sqlstate(), "42501");
        assert_eq!(ola.execute(insert, &[Value::Integer(i + 1000)]).unwrap_err().sqlstate(), "42501");
        assert_eq!(jan.execute(insert, &[Value::Integer(i + 1000)]).unwrap(), 1);
        assert_eq!(ola.execute(update, &[]).unwrap_err().sqlstate(), "42501");
        jan.execute(update, &[]).unwrap();
    }
    run(&admin, &["REVOKE SELECT ON t FROM ola"]);
    assert!(refused(&ola, "SELECT a FROM t WHERE id = 1").starts_with("42501"));
    // rola wchodzi do transakcji razem z sesją, a cofnięty GRANT znika
    let mut tx = admin.begin().unwrap();
    tx.execute("GRANT SELECT ON t TO ola", &[]).unwrap();
    tx.execute("SET LOCAL ROLE ola", &[]).unwrap();
    assert_eq!(tx.query("SELECT count(*) FROM t", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "600");
    tx.rollback();
    assert!(refused(&ola, "SELECT count(*) FROM t").starts_with("42501"));
}

#[test]
fn views_read_as_their_owner_and_functions_as_the_caller() {
    let db = Db::memory().unwrap();
    let admin = db.session();
    run(&admin, &[
        "CREATE ROLE own", "CREATE ROLE ola", "GRANT CREATE ON SCHEMA public TO own", "CREATE TABLE t (id int PRIMARY KEY, a text)",
        "INSERT INTO t VALUES (1, 'x')", "GRANT SELECT, UPDATE ON t TO own", "SET ROLE own", "CREATE VIEW v AS SELECT id, a FROM t", "CREATE VIEW vv AS SELECT * FROM v",
        "CREATE FUNCTION f() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM t'",
        "CREATE FUNCTION g() RETURNS bigint LANGUAGE plpgsql AS 'BEGIN RETURN (SELECT count(*) FROM t); END'",
        "CREATE VIEW calls AS SELECT f() AS n", "GRANT SELECT, UPDATE ON vv TO ola", "GRANT SELECT ON calls TO ola", "RESET ROLE",
    ]);
    let ola = acting(&db, "ola");
    assert_eq!(one(&ola, "SELECT * FROM vv"), "1|x");
    ola.execute("UPDATE vv SET a = 'y'", &[]).unwrap();
    assert!(refused(&ola, "SELECT * FROM v").contains("view v"));
    // funkcję, także w widoku, woła bieżąca rola
    for sql in ["SELECT f()", "SELECT g()", "SELECT * FROM calls"] {
        assert!(refused(&ola, sql).contains("table t"), "{sql}");
    }
    run(&admin, &["REVOKE SELECT ON t FROM own"]);
    assert!(refused(&ola, "SELECT * FROM vv").contains("table t"));
    assert_eq!(one(&admin, "SELECT count(*) FROM t"), "1");
    assert!(refused(&admin, "SELECT * FROM vv").contains("table t"), "the owner of the view cannot read the table");
}

#[test]
fn owners_dependents_and_dropped_objects() {
    let db = Db::memory().unwrap();
    let admin = db.session();
    run(&admin, &[
        "CREATE ROLE own", "CREATE ROLE ola", "GRANT ALL ON SCHEMA public TO own", "SET ROLE own", "CREATE TABLE t (id serial PRIMARY KEY, a text, b text)",
        "GRANT SELECT (a, b) ON t TO ola", "RESET ROLE",
    ]);
    // własna sekwencja idzie za tabelą, a uprawnienie do kolumny za kolumną
    assert_eq!(one(&admin, "SELECT has_sequence_privilege('own', 't_id_seq', 'UPDATE')"), "true");
    run(&admin, &["ALTER TABLE t RENAME COLUMN a TO c", "ALTER TABLE t RENAME TO tt", "ALTER TABLE tt DROP COLUMN b", "ALTER TABLE tt ADD COLUMN b text"]);
    assert_eq!(one(&admin, "SELECT has_column_privilege('ola', 'tt', 'c', 'SELECT'), has_column_privilege('ola', 'tt', 'b', 'SELECT')"), "true|false");
    let e = refused(&admin, "DROP ROLE own");
    assert!(e.starts_with("2BP01"), "{e}");
    assert!(refused(&admin, "DROP ROLE ola").starts_with("2BP01"));
    run(&admin, &["ALTER TABLE tt OWNER TO ola", "REVOKE ALL ON SCHEMA public FROM own", "DROP ROLE own"]);
    assert_eq!(one(&acting(&db, "ola"), "SELECT count(*) FROM tt"), "0");
    // nowa tabela o tej samej nazwie nie dziedziczy niczego po usuniętej
    run(&admin, &["DROP TABLE tt", "CREATE TABLE tt (c text)"]);
    assert!(refused(&acting(&db, "ola"), "SELECT c FROM tt").starts_with("42501"));
    run(&admin, &["DROP TABLE tt", "DROP ROLE ola"]);
    db.check_integrity().unwrap();
}

/// Pliki po stronie bazy są tylko dla administratora, a dane przez połączenie dla każdego, kto ma prawo do tabeli.
#[test]
fn files_belong_to_superusers() {
    let dir = Dir::new("files");
    std::fs::write(dir.0.join("x.sql"), "SELECT 1;").unwrap();
    let db = Db::open(dir.0.join("db.jdt")).unwrap();
    let admin = db.session();
    run(&admin, &["CREATE ROLE ola", "CREATE TABLE t (id int)", "GRANT ALL ON t TO ola"]);
    let s = acting(&db, "ola");
    for sql in [
        format!("COPY t TO '{}'", dir.file("out")),
        format!("COPY t FROM '{}'", dir.file("x.sql")),
        format!("COPY (SELECT 1) TO '{}'", dir.file("out")),
        format!("BACKUP TO '{}'", dir.file("copy.jdt")),
        format!("RUNSCRIPT FROM '{}'", dir.file("x.sql")),
        "SELECT pg_create_restore_point('p')".into(),
    ] {
        assert!(refused(&s, &sql).starts_with("42501"), "{sql}");
    }
    assert!(!dir.0.join("out").exists() && !dir.0.join("copy.jdt").exists());
    assert_eq!(attempt(&s, "SELECT count(*) FROM t").unwrap(), "0");
}

/// Błąd nie zdradza wartości z wiersza, którego rola nie może czytać.
#[test]
fn errors_do_not_show_unreadable_rows() {
    let db = Db::memory().unwrap();
    let admin = db.session();
    run(&admin, &["CREATE ROLE ola", "CREATE TABLE t (id int PRIMARY KEY, a text CHECK (a <> 'secret'))", "INSERT INTO t VALUES (7, 'x')", "GRANT INSERT ON t TO ola"]);
    let ola = acting(&db, "ola");
    let detail = |s: &Session, sql: &str| match s.execute(sql, &[]).unwrap_err() {
        Error::Sql(e) => e.detail.clone(),
        e => panic!("{e}"),
    };
    for sql in ["INSERT INTO t VALUES (7, 'y')", "INSERT INTO t VALUES (8, 'secret')"] {
        assert!(detail(&admin, sql).is_some(), "{sql}");
        assert_eq!(detail(&ola, sql), None, "{sql}");
    }
    // przez widok liczy się prawo do tabeli pod nim
    run(&admin, &["CREATE VIEW v AS SELECT * FROM t WHERE id < 10 WITH CHECK OPTION", "GRANT INSERT, SELECT ON v TO ola"]);
    let sql = "INSERT INTO v VALUES (20, 'z')";
    assert_eq!(detail(&ola, sql), None);
    run(&admin, &["GRANT SELECT ON t TO ola"]);
    assert_eq!(detail(&ola, sql).as_deref(), Some("Failing row contains (20, z)."));
}

/// W czyim imieniu idzie nadanie: `GRANTED BY` bierze dokładnie wskazaną rolę, a bez niego własne prawo wygrywa z prawem właściciela.
#[test]
fn grants_come_from_the_right_role() {
    let db = Db::memory().unwrap();
    let admin = db.session();
    run(&admin, &[
        "CREATE ROLE own", "CREATE ROLE ola IN ROLE own", "CREATE ROLE jan", "CREATE ROLE x", "CREATE TABLE t (id int)", "ALTER TABLE t OWNER TO own",
        "GRANT SELECT ON t TO ola WITH GRANT OPTION",
    ]);
    let ola = acting(&db, "ola");
    let by = |s: &Session| one(s, "SELECT grantor, privilege_type FROM information_schema.table_privileges WHERE grantee = 'x' ORDER BY 1, 2");
    run(&ola, &["GRANT SELECT ON t TO x"]);
    assert_eq!(by(&admin), "ola|SELECT");
    run(&ola, &["GRANT SELECT, INSERT ON t TO x GRANTED BY own"]);
    assert_eq!(by(&admin), "ola|SELECT;own|INSERT;own|SELECT");
    run(&admin, &["REVOKE SELECT ON t FROM x GRANTED BY ola", "REVOKE INSERT ON t FROM x"]);
    assert_eq!(by(&admin), "own|SELECT");
    let e = refused(&ola, "GRANT SELECT ON t TO x GRANTED BY jan");
    assert!(e.starts_with("42501 must inherit privileges of role \"jan\""), "{e}");
    // administrator może wskazać każdego, ale taki ktoś musi mieć prawo do tabeli
    assert!(refused(&admin, "GRANT SELECT ON t TO x GRANTED BY jan").starts_with("42501 permission denied for table t"));
    run(&admin, &["GRANT INSERT ON t TO jan", "GRANT SELECT ON t TO x GRANTED BY jan"]); // samo ostrzeżenie: nic nie nadano
    assert_eq!(by(&admin), "own|SELECT");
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
}

const COLUMNS: [&str; 3] = ["a", "b", "c"];
const ROLES: [&str; 4] = ["r0", "r1", "r2", "r3"];
const RELATIONS: [&str; 3] = ["t0", "t1", "v"];

/// `(komu, relacja, kolumna albo cała relacja, uprawnienie)`; komu = 4 to PUBLIC.
type Grant = (usize, usize, Option<usize>, &'static str);

struct Model {
    grants: BTreeSet<Grant>,
    members: BTreeSet<(usize, usize)>,
}

impl Model {
    /// Rola, wszystkie, do których należy, i PUBLIC.
    fn closure(&self, role: usize) -> BTreeSet<usize> {
        let mut all = BTreeSet::from([role, 4]);
        while let Some(&(of, _)) = self.members.iter().find(|(of, m)| all.contains(m) && !all.contains(of)) {
            all.insert(of);
        }
        all
    }

    fn has(&self, role: usize, rel: usize, column: Option<usize>, privilege: &'static str) -> bool {
        self.closure(role).iter().any(|&r| self.grants.contains(&(r, rel, None, privilege)) || column.is_some_and(|c| self.grants.contains(&(r, rel, Some(c), privilege))))
    }

    fn any(&self, role: usize, rel: usize, privilege: &'static str) -> bool {
        (0..3).any(|c| self.has(role, rel, Some(c), privilege))
    }
}

/// Losowe GRANT, REVOKE i członkostwa, a po każdym instrukcje z kilku ról: odmowa wtedy i tylko wtedy, gdy mówi tak prosty model.
#[test]
fn random_grants_match_a_model() {
    let get = |k: &str, d: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let (rounds, mut rng) = (get("JADEITE_PRIVILEGE_ROUNDS", 600), Rng(get("JADEITE_PRIVILEGE_SEED", 0x9E37_79B9)));
    let db = Db::memory().unwrap();
    let admin = db.session();
    for r in ROLES {
        run(&admin, &[&format!("CREATE ROLE {r}")]);
    }
    // v należy do r3, które czyta i zmienia przez nią t0 własnymi uprawnieniami
    run(&admin, &[
        "CREATE TABLE t0 (a int, b int, c int)", "CREATE TABLE t1 (a int, b int, c int)", "CREATE INDEX ON t0 (a)", "INSERT INTO t0 VALUES (1, 1, 1)",
        "INSERT INTO t1 VALUES (1, 1, 1)", "CREATE VIEW v AS SELECT a, b, c FROM t0", "ALTER VIEW v OWNER TO r3",
    ]);
    let sessions: Vec<_> = ROLES.iter().map(|r| acting(&db, r)).collect();
    let mut m = Model { grants: BTreeSet::new(), members: BTreeSet::new() };
    for p in ["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"] {
        m.grants.insert((3, 2, None, p));
    }
    let (mut allowed, mut denied) = (0, 0);
    for round in 0..rounds {
        let (to, rel) = (rng.below(5), rng.below(3));
        let who = if to == 4 { "PUBLIC" } else { ROLES[to] };
        let change = match rng.below(8) {
            0 => {
                // tylko w jedną stronę, więc bez cykli
                let (a, b) = (rng.below(4), rng.below(4));
                let (a, b) = (a.min(b), a.max(b));
                if a == b {
                    continue;
                }
                if m.members.remove(&(a, b)) {
                    format!("REVOKE {} FROM {}", ROLES[a], ROLES[b])
                } else {
                    m.members.insert((a, b));
                    format!("GRANT {} TO {}", ROLES[a], ROLES[b])
                }
            }
            k => {
                let p = ["SELECT", "INSERT", "UPDATE", "DELETE"][rng.below(4)];
                let column = (p != "DELETE" && rng.below(3) > 0).then(|| rng.below(3));
                let shown = column.map(|c| format!(" ({})", COLUMNS[c])).unwrap_or_default();
                if k < 5 {
                    m.grants.insert((to, rel, column, p));
                    format!("GRANT {p}{shown} ON {} TO {who}", RELATIONS[rel])
                } else {
                    // odebranie całej tabeli odbiera też kolumny, ale nie odwrotnie
                    m.grants.retain(|&(g, r, c, q)| (g, r, q) != (to, rel, p) || (column.is_some() && c != column));
                    format!("REVOKE {p}{shown} ON {} FROM {who}", RELATIONS[rel])
                }
            }
        };
        admin.execute(&change, &[]).unwrap_or_else(|e| panic!("{change}: {e}"));
        for _ in 0..12 {
            let (role, rel, x, y) = (rng.below(4), rng.below(3), rng.below(3), rng.below(3));
            let (name, cx, cy) = (RELATIONS[rel], COLUMNS[x], COLUMNS[y]);
            // te same warunki obowiązują rolę na relacji, a przy widoku także jego właściciela na tabeli pod spodem
            let both = |test: &dyn Fn(usize, usize) -> bool| test(role, rel) && (rel != 2 || test(3, 0));
            let read = |c: usize| both(&|who, on| m.has(who, on, Some(c), "SELECT"));
            // zapytanie widoku czyta wszystkie swoje kolumny
            let through = rel != 2 || (0..3).all(|c| m.has(3, 0, Some(c), "SELECT"));
            let (sql, ok) = match rng.below(9) {
                0 => (format!("SELECT {cx} FROM {name} WHERE {cy} = 1"), read(x) && read(y)),
                1 => (format!("SELECT count(*) FROM {name}"), m.any(role, rel, "SELECT")),
                2 => (format!("SELECT * FROM {name}"), (0..3).all(read)),
                3 => (format!("UPDATE {name} SET {cx} = 1"), both(&|who, on| m.has(who, on, Some(x), "UPDATE"))),
                4 => (format!("UPDATE {name} SET {cx} = {cy} WHERE {cy} = 1"), both(&|who, on| m.has(who, on, Some(x), "UPDATE")) && read(y)),
                5 => (format!("INSERT INTO {name} ({cx}) VALUES (2)"), both(&|who, on| m.has(who, on, Some(x), "INSERT"))),
                6 => (format!("DELETE FROM {name} WHERE {cx} = 2"), both(&|who, on| m.has(who, on, None, "DELETE")) && read(x)),
                7 => (format!("SELECT x.{cx} FROM {name} x JOIN t1 y ON x.a = y.{cy} LIMIT 1"), read(x) && read(0) && m.has(role, 1, Some(y), "SELECT")),
                _ => (format!("SELECT a FROM t1 WHERE EXISTS (SELECT 1 FROM {name} z WHERE z.{cx} = t1.a)"), m.has(role, 1, Some(0), "SELECT") && read(x)),
            };
            let ok = ok && through;
            let result = if sql.starts_with("SELECT") { attempt(&sessions[role], &sql).map(|_| ()) } else { sessions[role].execute(&sql, &[]).map(|_| ()) };
            match result {
                Ok(()) => assert!(ok, "round {round} after {change}: {} did {sql}\n{:?}\n{:?}", ROLES[role], m.grants, m.members),
                Err(e) => assert!(!ok && e.sqlstate() == "42501", "round {round} after {change}: {} {sql}: {e}\n{:?}\n{:?}", ROLES[role], m.grants, m.members),
            }
            if ok { allowed += 1 } else { denied += 1 }
        }
        let (role, rel, c) = (rng.below(4), rng.below(3), rng.below(3));
        for (sql, want) in [
            (format!("SELECT has_table_privilege('{}', '{}', 'UPDATE')", ROLES[role], RELATIONS[rel]), m.has(role, rel, None, "UPDATE")),
            (format!("SELECT has_column_privilege('{}', '{}', '{}', 'SELECT')", ROLES[role], RELATIONS[rel], COLUMNS[c]), m.has(role, rel, Some(c), "SELECT")),
            (format!("SELECT has_any_column_privilege('{}', '{}', 'INSERT')", ROLES[role], RELATIONS[rel]), m.any(role, rel, "INSERT")),
        ] {
            assert_eq!(one(&admin, &sql), want.to_string(), "round {round}: {sql}");
        }
        if round % 50 == 0 {
            db.check_integrity().unwrap();
        }
    }
    assert!(allowed > rounds && denied > rounds, "{allowed} allowed, {denied} denied");
    db.check_integrity().unwrap();
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format29_privileges.jdt")
}

#[test]
#[ignore = "writes tests/data/format29_privileges.jdt"]
fn write_format29_privileges() {
    let path = fixture();
    assert!(!path.exists(), "remove the old file first");
    let db = Db::open(&path).unwrap();
    run(&db.session(), &[
        "CREATE ROLE own", "CREATE ROLE ola", "CREATE SCHEMA app AUTHORIZATION own", "GRANT USAGE ON SCHEMA app TO PUBLIC", "GRANT CREATE ON DATABASE jadeite TO own",
        "SET ROLE own", "CREATE TYPE app.mood AS ENUM ('ok')", "CREATE TABLE app.t (id int PRIMARY KEY, a text, m app.mood)", "INSERT INTO app.t VALUES (1, 'x', 'ok')",
        "CREATE VIEW app.v AS SELECT id FROM app.t", "CREATE SEQUENCE app.q", "CREATE FUNCTION app.f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
        "GRANT SELECT (id, m), UPDATE (a) ON app.t TO ola WITH GRANT OPTION", "GRANT SELECT ON app.v TO PUBLIC", "REVOKE EXECUTE ON FUNCTION app.f() FROM PUBLIC",
        "REVOKE USAGE ON TYPE app.mood FROM PUBLIC", "GRANT USAGE ON SEQUENCE app.q TO ola",
    ]);
    db.close().unwrap();
}

#[test]
fn format29_file_opens() {
    let dir = Dir::new("format29");
    let path = dir.0.join("x.jdt");
    std::fs::copy(fixture(), &path).unwrap();
    for _ in 0..2 {
        let db = Db::open_with(&path, Options::default()).unwrap();
        db.check_integrity().unwrap();
        let ola = acting(&db, "ola");
        assert_eq!(one(&ola, "SELECT id, m FROM app.t"), "1|ok");
        assert_eq!(one(&ola, "SELECT * FROM app.v"), "1");
        one(&ola, "SELECT nextval('app.q')");
        ola.execute("UPDATE app.t SET a = 'z'", &[]).unwrap();
        for sql in ["SELECT a FROM app.t", "SELECT app.f()", "SELECT 'ok'::app.mood", "CREATE TABLE app.y (id int)"] {
            // samo rzutowanie nie pyta o typ, tak jak w PostgreSQL
            if sql.contains("::") { one(&ola, sql); } else { assert!(refused(&ola, sql).starts_with("42501"), "{sql}") }
        }
        assert!(refused(&db.session(), "DROP ROLE own").starts_with("2BP01"));
        drop(ola);
        db.close().unwrap();
    }
}
