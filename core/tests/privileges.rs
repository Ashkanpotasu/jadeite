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
/// `v` czyta `t0` z prawami swojego właściciela (r3), a `i` (`security_invoker`) z prawami pytającego.
const RELATIONS: [&str; 4] = ["t0", "t1", "v", "i"];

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
        "CREATE VIEW i WITH (security_invoker = true) AS SELECT a, b, c FROM t0", "ALTER VIEW i OWNER TO r3",
    ]);
    let sessions: Vec<_> = ROLES.iter().map(|r| acting(&db, r)).collect();
    let mut m = Model { grants: BTreeSet::new(), members: BTreeSet::new() };
    for p in ["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"] {
        m.grants.insert((3, 2, None, p));
        m.grants.insert((3, 3, None, p));
    }
    let (mut allowed, mut denied) = (0, 0);
    for round in 0..rounds {
        let (to, rel) = (rng.below(5), rng.below(4));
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
            let (role, rel, x, y) = (rng.below(4), rng.below(4), rng.below(3), rng.below(3));
            let (name, cx, cy) = (RELATIONS[rel], COLUMNS[x], COLUMNS[y]);
            let under = [None, None, Some(3), Some(role)][rel];
            // te same warunki obowiązują rolę na relacji, a przy widoku także jego właściciela na tabeli pod spodem
            let both = |test: &dyn Fn(usize, usize) -> bool| test(role, rel) && under.is_none_or(|who| test(who, 0));
            let read = |c: usize| both(&|who, on| m.has(who, on, Some(c), "SELECT"));
            // zapytanie widoku czyta wszystkie swoje kolumny
            let through = under.is_none_or(|who| (0..3).all(|c| m.has(who, 0, Some(c), "SELECT")));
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
        let (role, rel, c) = (rng.below(4), rng.below(4), rng.below(3));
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

#[test]
fn definer_functions_work_as_their_owner() {
    let db = Db::memory().unwrap();
    let admin = db.session();
    run(&admin, &[
        "CREATE ROLE own", "CREATE ROLE ola", "GRANT CREATE ON DATABASE jadeite TO own", "GRANT CREATE ON SCHEMA public TO own", "SET ROLE own",
        "CREATE TABLE secret (id int PRIMARY KEY, a text)", "INSERT INTO secret VALUES (1, 'x')",
        "CREATE FUNCTION inv() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM secret'",
        "CREATE FUNCTION def() RETURNS bigint LANGUAGE sql SECURITY DEFINER AS 'SELECT count(*) FROM secret'",
        // wołana przez `def2` widzi już właściciela, nie wołającego
        "CREATE FUNCTION def2() RETURNS bigint LANGUAGE plpgsql EXTERNAL SECURITY DEFINER AS $$ BEGIN RETURN inv(); END $$",
        "CREATE FUNCTION who() RETURNS text LANGUAGE sql STABLE SECURITY DEFINER AS 'SELECT current_user || ''/'' || session_user || ''/'' || current_schema()'",
        "CREATE FUNCTION list() RETURNS SETOF secret LANGUAGE sql SECURITY DEFINER AS 'SELECT * FROM secret'",
        "CREATE FUNCTION path() RETURNS bigint LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN RETURN (SELECT count(*) FROM here); END $$",
        "CREATE FUNCTION bad() RETURNS int LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN RETURN 1 / 0; END $$",
        "CREATE PROCEDURE add(i int) LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN INSERT INTO secret VALUES (i, current_user); END $$",
        "CREATE PROCEDURE done() LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN COMMIT; END $$",
        "CREATE PROCEDURE make() LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN EXECUTE 'CREATE TABLE made (id int)'; END $$",
        "CREATE FUNCTION note() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN INSERT INTO secret VALUES (NEW.id, TG_NAME); RETURN NEW; END $$",
        "CREATE TABLE open (id int)", "GRANT INSERT ON open TO ola", "CREATE TRIGGER tr AFTER INSERT ON open FOR EACH ROW EXECUTE FUNCTION note()",
        "CREATE SCHEMA own", "CREATE TABLE own.here (id int)",
    ]);
    let s = acting(&db, "ola");
    for _ in 0..3 {
        assert!(refused(&s, "SELECT inv()").starts_with("42501"));
        assert_eq!(one(&s, "SELECT def() = def2(), who(), current_user"), "true|own/jadeite/own|ola");
        assert_eq!(one(&s, "SELECT a FROM list() WHERE id = 1"), "x");
        assert_eq!(one(&s, "SELECT path()"), "0");
        // po błędzie wraca rola wołającego
        assert!(refused(&s, "SELECT bad()").starts_with("22012"));
        assert_eq!(one(&s, "SELECT current_user"), "ola");
        assert!(refused(&s, "SELECT * FROM secret").starts_with("42501"));
    }
    run(&s, &["CALL add(2)", "INSERT INTO open VALUES (3)", "CALL make()"]);
    assert_eq!(one(&admin, "SELECT string_agg(id || a, ',' ORDER BY id) FROM secret"), "1x,2own,3tr");
    assert!(refused(&s, "SELECT * FROM own.made").starts_with("42501"));
    assert!(refused(&s, "CALL done()").contains("invalid transaction termination"));
    assert_eq!(one(&admin, "SELECT security_type FROM information_schema.routines WHERE routine_name IN ('def', 'inv') ORDER BY routine_name"), "DEFINER;INVOKER");

    // `CREATE OR REPLACE` bierze cechę z nowej definicji, a ALTER zmienia tylko ją
    run(&admin, &["CREATE OR REPLACE FUNCTION public.def() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM secret'"]);
    assert!(refused(&s, "SELECT def()").starts_with("42501"));
    run(&admin, &["ALTER FUNCTION def() SECURITY DEFINER", "ALTER ROUTINE def STABLE"]);
    assert_eq!(one(&s, "SELECT def()"), "3");
    // nowy właściciel, nowe prawa
    run(&admin, &["RESET ROLE", "ALTER FUNCTION def() OWNER TO ola"]);
    assert!(refused(&admin, "SELECT def()").starts_with("42501"));
    assert!(refused(&s, "ALTER FUNCTION def2() SECURITY INVOKER").starts_with("42501"));
    for (sql, want) in [
        ("ALTER PROCEDURE add(int) STRICT", "42601"),
        ("ALTER ROUTINE add(int) STRICT", "42P13"),
        ("ALTER FUNCTION def() SECURITY DEFINER SECURITY INVOKER", "42601"),
        ("ALTER FUNCTION nope() STABLE", "42883"),
        ("ALTER FUNCTION def() ROWS 5", "22023"),
        ("CREATE FUNCTION z() RETURNS int LANGUAGE sql SECURITY DEFINER SECURITY DEFINER AS 'SELECT 1'", "42601"),
    ] {
        assert!(refused(&admin, sql).starts_with(want), "{sql}: {}", refused(&admin, sql));
    }
    db.check_integrity().unwrap();
}

/// Zmiana `STRICT` i `IMMUTABLE` zmienia wartości w indeksie, więc trzeba go zbudować od nowa.
#[test]
fn altered_function_rebuilds_indexes() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, &[
        "CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT coalesce(x, -1)'", "CREATE TABLE t (id int PRIMARY KEY, a int)",
        "INSERT INTO t SELECT i, nullif(i % 10, 0) FROM generate_series(1, 2000) i", "CREATE INDEX ti ON t (f(a))",
    ]);
    assert_eq!(one(&s, "SELECT count(*) FROM t WHERE f(a) = -1"), "200");
    run(&s, &["ALTER FUNCTION f(int) STRICT"]);
    assert_eq!(one(&s, "SELECT count(*) FROM t WHERE f(a) = -1"), "0");
    db.check_integrity().unwrap();
    // PostgreSQL na to pozwala, ale indeks przestałby wtedy pasować do tabeli
    assert!(refused(&s, "ALTER FUNCTION f(int) VOLATILE").starts_with("42P17"));
    run(&s, &["ALTER FUNCTION f(int) CALLED ON NULL INPUT COST 5"]);
    assert_eq!(one(&s, "SELECT count(*) FROM t WHERE f(a) = -1"), "200");
    run(&s, &["INSERT INTO t VALUES (0, NULL)", "DELETE FROM t WHERE id = 10"]);
    db.check_integrity().unwrap();
}

#[test]
fn invoker_views_read_with_the_callers_rights() {
    let db = Db::memory().unwrap();
    let admin = db.session();
    run(&admin, &[
        "CREATE ROLE ola", "CREATE TABLE t (id int PRIMARY KEY, a int)", "INSERT INTO t VALUES (1, 1), (2, 2)",
        "CREATE VIEW i WITH (security_invoker) AS SELECT id, a FROM t WHERE a > 0", "CREATE VIEW over AS SELECT * FROM i",
        "GRANT ALL ON i, over TO ola",
    ]);
    let s = acting(&db, "ola");
    let checks = ["SELECT * FROM i", "SELECT * FROM over", "UPDATE i SET a = 5", "DELETE FROM over", "INSERT INTO i VALUES (3, 3)"];
    for sql in checks {
        assert!(refused(&s, sql).starts_with("42501 permission denied for table t"), "{sql}");
    }
    run(&admin, &["GRANT SELECT ON t TO ola"]);
    assert_eq!(one(&s, "SELECT count(*) FROM over"), "2");
    assert!(refused(&s, "UPDATE i SET a = 5").starts_with("42501"));
    run(&admin, &["REVOKE SELECT ON t FROM ola", "ALTER VIEW i SET (security_invoker = off, check_option = cascaded)"]);
    assert_eq!(one(&s, "SELECT count(*) FROM i"), "2");
    assert!(refused(&s, "INSERT INTO i VALUES (3, -3)").starts_with("44000"));
    // nazwa i schemat widoku się zmieniają, opcja zostaje
    run(&admin, &["ALTER VIEW i SET (security_invoker = yes)", "ALTER TABLE t RENAME COLUMN a TO b", "ALTER VIEW i RENAME TO j", "CREATE SCHEMA z", "ALTER VIEW j SET SCHEMA z", "GRANT USAGE ON SCHEMA z TO ola"]);
    assert!(refused(&s, "SELECT * FROM z.j").starts_with("42501 permission denied for table t"));
    run(&admin, &["CREATE OR REPLACE VIEW z.j AS SELECT id, b AS a FROM t WHERE b > 0"]);
    assert_eq!(one(&s, "SELECT count(*) FROM z.j"), "2");
    run(&s, &["INSERT INTO z.j VALUES (4, -3)"]);
    for (sql, want) in [
        ("ALTER VIEW z.j SET (security_invoker = maybe)", "22023"),
        ("ALTER VIEW z.j SET (security_invoker, security_invoker)", "22023"),
        ("ALTER VIEW z.j SET (nope = 1)", "22023"),
        ("ALTER VIEW nope SET (security_invoker)", "42P01"),
        ("ALTER VIEW t SET (security_invoker)", "42809"),
        ("CREATE VIEW g WITH (check_option = local) AS SELECT count(*) FROM t", "0A000"),
    ] {
        assert!(refused(&admin, sql).starts_with(want), "{sql}: {}", refused(&admin, sql));
    }
    run(&admin, &["ALTER VIEW IF EXISTS nope SET (security_invoker)", "CREATE VIEW g AS SELECT count(*) FROM t"]);
    assert!(refused(&admin, "ALTER VIEW g SET (check_option = local)").starts_with("0A000"));
    assert!(refused(&s, "ALTER VIEW z.j RESET (security_invoker)").starts_with("42501"));
}

/// Losowe `ALTER DEFAULT PRIVILEGES` i nowe tabele wobec prostego modelu: wpis dla bazy i dla schematu się sumują.
#[test]
fn default_privileges_match_a_model() {
    const PRIVILEGES: [&str; 3] = ["SELECT", "INSERT", "DELETE"];
    let db = Db::memory().unwrap();
    let admin = db.session();
    run(&admin, &["CREATE ROLE r0", "CREATE ROLE r1", "CREATE ROLE own", "CREATE SCHEMA s0", "CREATE SCHEMA s1", "ALTER SCHEMA s0 OWNER TO own", "ALTER SCHEMA s1 OWNER TO own"]);
    let own = acting(&db, "own");
    let mut rng = Rng(0x1234_5678_9ABC);
    // (czyje, schemat albo cała baza, komu, co)
    let mut model: BTreeSet<(usize, Option<usize>, usize, usize)> = BTreeSet::new();
    for round in 0..300 {
        let (who, to, p) = (rng.below(2), rng.below(2), rng.below(3));
        let schema = Some(rng.below(3)).filter(|s| *s < 2);
        let place = schema.map(|s| format!(" IN SCHEMA s{s}")).unwrap_or_default();
        let entry = (who, schema, to, p);
        let change = if rng.below(2) == 0 { model.insert(entry); "GRANT" } else { model.remove(&entry); "REVOKE" };
        let word = if change == "GRANT" { "TO" } else { "FROM" };
        let role = ["jadeite", "own"][who];
        run(if who == 1 && rng.below(2) == 0 { &own } else { &admin }, &[&format!("ALTER DEFAULT PRIVILEGES FOR ROLE {role}{place} {change} {} ON TABLES {word} r{to}", PRIVILEGES[p])]);
        let (who, s) = (rng.below(2), rng.below(2));
        let made = if rng.below(3) == 0 { format!("CREATE VIEW s{s}.x AS SELECT 1 AS id") } else { format!("CREATE TABLE s{s}.x (id serial)") };
        run([&admin, &own][who], &[&made]);
        for to in 0..2 {
            for (p, name) in PRIVILEGES.iter().enumerate() {
                let want = model.contains(&(who, None, to, p)) || model.contains(&(who, Some(s), to, p));
                assert_eq!(one(&admin, &format!("SELECT has_table_privilege('r{to}', 's{s}.x', '{name}')")), want.to_string(), "round {round}: r{to} {name}\n{model:?}");
            }
        }
        assert_eq!(one(&admin, &format!("SELECT has_table_privilege('own', 's{s}.x', 'UPDATE')")), (who == 1).to_string());
        run(&admin, &[&format!("DROP {} s{s}.x", if made.contains("VIEW") { "VIEW" } else { "TABLE" })]);
        if round % 40 == 0 {
            db.check_integrity().unwrap();
        }
    }
    run(&admin, &["DROP OWNED BY r0, r1, own CASCADE", "DROP ROLE r0, r1, own"]);
    db.check_integrity().unwrap();
}

#[test]
fn default_privileges_of_every_kind() {
    let db = Db::memory().unwrap();
    let admin = db.session();
    run(&admin, &[
        "CREATE ROLE own", "CREATE ROLE ola", "GRANT CREATE ON DATABASE jadeite TO own", "CREATE SCHEMA app AUTHORIZATION own", "SET ROLE own",
        "ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON ROUTINES FROM PUBLIC", "ALTER DEFAULT PRIVILEGES REVOKE USAGE ON TYPES FROM PUBLIC",
        "ALTER DEFAULT PRIVILEGES GRANT USAGE ON SEQUENCES TO ola", "ALTER DEFAULT PRIVILEGES GRANT USAGE, CREATE ON SCHEMAS TO ola WITH GRANT OPTION",
        "ALTER DEFAULT PRIVILEGES IN SCHEMA app GRANT EXECUTE ON FUNCTIONS TO ola", "ALTER DEFAULT PRIVILEGES REVOKE INSERT ON TABLES FROM own",
        "CREATE SCHEMA fresh", "CREATE FUNCTION fresh.f() RETURNS int LANGUAGE sql AS 'SELECT 1'", "CREATE FUNCTION app.f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
        "CREATE TYPE fresh.e AS ENUM ('a')", "CREATE TABLE fresh.t (id serial)", "CREATE SEQUENCE fresh.q", "CREATE TEMP TABLE tmp (id int)",
    ]);
    let ask = |what: &str| one(&admin, &format!("SELECT {what}"));
    for (what, want) in [
        ("has_function_privilege('ola', 'fresh.f()', 'EXECUTE')", "false"),
        ("has_function_privilege('ola', 'app.f()', 'EXECUTE')", "true"),
        ("has_type_privilege('ola', 'fresh.e', 'USAGE')", "false"),
        ("has_schema_privilege('ola', 'fresh', 'CREATE WITH GRANT OPTION')", "true"),
        ("has_sequence_privilege('ola', 'fresh.t_id_seq', 'USAGE')", "true"),
        ("has_sequence_privilege('ola', 'fresh.q', 'SELECT')", "false"),
        ("has_table_privilege('own', 'fresh.t', 'INSERT')", "false"),
        ("has_table_privilege('own', 'fresh.t', 'SELECT')", "true"),
    ] {
        assert_eq!(ask(what), want, "{what}");
    }
    // sekwencja kolumny dodanej przez administratora należy do właściciela tabeli i ma jego domyślne uprawnienia
    run(&admin, &["RESET ROLE", "ALTER TABLE fresh.t ADD COLUMN n int GENERATED ALWAYS AS IDENTITY"]);
    assert_eq!(ask("has_sequence_privilege('ola', 'fresh.t_n_seq', 'USAGE')"), "true");
    // wpis schematu idzie za jego nazwą i znika razem z nim
    run(&admin, &["ALTER SCHEMA app RENAME TO app2", "SET ROLE own", "CREATE FUNCTION app2.g() RETURNS int LANGUAGE sql AS 'SELECT 1'", "RESET ROLE"]);
    assert_eq!(ask("has_function_privilege('ola', 'app2.g()', 'EXECUTE')"), "true");
    run(&admin, &["DROP SCHEMA app2 CASCADE", "CREATE SCHEMA app2 AUTHORIZATION own", "SET ROLE own", "CREATE FUNCTION app2.g() RETURNS int LANGUAGE sql AS 'SELECT 1'", "RESET ROLE"]);
    assert_eq!(ask("has_function_privilege('ola', 'app2.g()', 'EXECUTE')"), "false");
    db.check_integrity().unwrap();
    for (sql, want) in [
        ("ALTER DEFAULT PRIVILEGES GRANT SELECT (id) ON TABLES TO ola", "0LP01"),
        ("ALTER DEFAULT PRIVILEGES GRANT EXECUTE ON TABLES TO ola", "0LP01 invalid privilege type EXECUTE for relation"),
        ("ALTER DEFAULT PRIVILEGES IN SCHEMA app2 GRANT USAGE ON SCHEMAS TO ola", "0LP01"),
        ("ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO PUBLIC WITH GRANT OPTION", "0LP01"),
        ("ALTER DEFAULT PRIVILEGES FOR ROLE nope GRANT SELECT ON TABLES TO ola", "42704"),
        ("ALTER DEFAULT PRIVILEGES IN SCHEMA nope GRANT SELECT ON TABLES TO ola", "3F000"),
        ("ALTER DEFAULT PRIVILEGES GRANT SELECT ON LARGE OBJECTS TO ola", "0A000"),
        ("ALTER DEFAULT PRIVILEGES FOR ROLE own FOR ROLE own GRANT SELECT ON TABLES TO ola", "42601"),
        ("ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO ola GRANTED BY own", "42601"),
    ] {
        assert!(refused(&admin, sql).starts_with(want), "{sql}: {}", refused(&admin, sql));
    }
    assert!(refused(&acting(&db, "ola"), "ALTER DEFAULT PRIVILEGES FOR ROLE own GRANT SELECT ON TABLES TO ola").starts_with("42501"));
}

#[test]
fn owned_objects_move_and_disappear() {
    let db = Db::memory().unwrap();
    let admin = db.session();
    run(&admin, &[
        "CREATE ROLE a", "CREATE ROLE b", "CREATE ROLE c", "CREATE SCHEMA s AUTHORIZATION a", "GRANT USAGE, CREATE ON SCHEMA s TO PUBLIC",
        "CREATE TABLE s.other (id int PRIMARY KEY)", "GRANT ALL ON s.other TO a WITH GRANT OPTION", "GRANT CREATE, USAGE ON SCHEMA public TO a", "GRANT CREATE ON DATABASE jadeite TO a", "SET ROLE a",
        "GRANT SELECT ON s.other TO c", "CREATE TYPE s.e AS ENUM ('x')", "CREATE DOMAIN s.d AS int", "CREATE SEQUENCE s.q", "CREATE COLLATION s.co (provider = icu, locale = 'pl')",
        "CREATE TABLE s.t (id serial PRIMARY KEY, e s.e, d s.d)", "CREATE TABLE s.child (t_id int REFERENCES s.t)", "INSERT INTO s.t (e) VALUES ('x')",
        "CREATE FUNCTION s.f() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM s.t'", "CREATE VIEW s.v AS SELECT id, s.f() AS n FROM s.t",
        "CREATE MATERIALIZED VIEW s.m AS SELECT * FROM s.t", "CREATE TEMP TABLE tmp (id int)", "RESET ROLE",
    ]);
    for (role, sql, want) in [
        ("b", "REASSIGN OWNED BY a TO b", "42501 permission denied to reassign objects"),
        ("b", "DROP OWNED BY a", "42501 permission denied to drop objects"),
        ("a", "REASSIGN OWNED BY a TO b", "42501"),
        ("jadeite", "REASSIGN OWNED BY nope TO b", "42704"),
        ("jadeite", "DROP OWNED BY jadeite", "2BP01"),
        ("jadeite", "REASSIGN OWNED BY jadeite TO b", "2BP01"),
    ] {
        assert!(refused(&acting(&db, role), sql).starts_with(want), "{sql}");
    }
    run(&admin, &["REASSIGN OWNED BY a TO b"]);
    db.check_integrity().unwrap();
    // własność przeszła, ale nadane prawa zostały
    assert_eq!(one(&acting(&db, "b"), "SELECT n FROM s.v"), "1");
    assert_eq!(one(&acting(&db, "c"), "SELECT count(*) FROM s.other"), "0");
    assert!(refused(&admin, "DROP ROLE a").contains("privileges for"));
    run(&admin, &["DROP OWNED BY a", "DROP ROLE a"]);
    assert!(refused(&acting(&db, "c"), "SELECT count(*) FROM s.other").starts_with("42501"));

    // cudza tabela wskazuje na tabelę b
    run(&admin, &["CREATE TABLE s.mine (t_id int REFERENCES s.t, v s.e)", "INSERT INTO s.mine VALUES (1, 'x')"]);
    let e = refused(&admin, "DROP OWNED BY b");
    assert!(e.starts_with("2BP01 cannot drop desired object(s) because other objects depend on them"), "{e}");
    assert_eq!(one(&admin, "SELECT count(*) FROM s.v JOIN s.mine ON true"), "1");
    // bez cudzych obiektów wystarczy zwykłe, a zrobić to może sama rola
    run(&admin, &["DROP TABLE s.mine", "DROP TABLE s.other"]);
    run(&acting(&db, "b"), &["DROP OWNED BY CURRENT_USER"]);
    run(&admin, &["DROP ROLE b"]);
    assert_eq!(one(&admin, "SELECT count(*) FROM information_schema.schemata WHERE schema_name = 's'"), "0");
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

fn defaults_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format29_defaults.jdt")
}

#[test]
#[ignore = "writes tests/data/format29_defaults.jdt"]
fn write_format29_defaults() {
    let path = defaults_fixture();
    assert!(!path.exists(), "remove the old file first");
    let db = Db::open(&path).unwrap();
    run(&db.session(), &[
        "CREATE ROLE own", "CREATE ROLE ola", "CREATE SCHEMA app AUTHORIZATION own", "GRANT USAGE ON SCHEMA app TO PUBLIC", "SET ROLE own",
        "ALTER DEFAULT PRIVILEGES REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC", "ALTER DEFAULT PRIVILEGES IN SCHEMA app GRANT SELECT ON TABLES TO ola WITH GRANT OPTION",
        "ALTER DEFAULT PRIVILEGES IN SCHEMA app GRANT EXECUTE ON FUNCTIONS TO ola", "CREATE TABLE app.t (id int)", "INSERT INTO app.t VALUES (1)",
        "REVOKE SELECT ON app.t FROM ola", "CREATE VIEW app.i WITH (security_invoker) AS SELECT * FROM app.t", "CREATE VIEW app.v AS SELECT * FROM app.t",
        "CREATE FUNCTION app.f() RETURNS bigint LANGUAGE sql SECURITY DEFINER AS 'SELECT count(*) FROM app.t'",
    ]);
    db.close().unwrap();
}

#[test]
fn format29_defaults_open() {
    let dir = Dir::new("defaults");
    let path = dir.0.join("x.jdt");
    std::fs::copy(defaults_fixture(), &path).unwrap();
    for i in 0..2 {
        let db = Db::open_with(&path, Options::default()).unwrap();
        db.check_integrity().unwrap();
        let (own, ola) = (acting(&db, "own"), acting(&db, "ola"));
        assert_eq!(one(&ola, "SELECT id, app.f() FROM app.v"), "1|1");
        assert!(refused(&ola, "SELECT * FROM app.i").starts_with("42501 permission denied for table t"));
        run(&own, &[&format!("CREATE TABLE app.t{i} (id int)"), &format!("CREATE FUNCTION app.f{i}() RETURNS int LANGUAGE sql AS 'SELECT 1'")]);
        assert_eq!(one(&ola, &format!("SELECT count(*), app.f{i}() FROM app.t{i}")), "0|1");
        drop((own, ola));
        db.close().unwrap();
    }
}
