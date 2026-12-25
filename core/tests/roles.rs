//! Role (0.13.0, 25a1): tworzenie, członkostwo, prawo nadawania, `SET ROLE` i `current_user`, także po ponownym otwarciu pliku.

use jadeite::{Db, Session, Value};
use std::path::{Path, PathBuf};

fn run(s: &Session, list: &[&str]) {
    for sql in list {
        s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

fn text(v: &Value) -> String {
    v.to_string()
}

fn one(s: &Session, sql: &str) -> String {
    let rows = s.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows.map(|r| r.unwrap().values().iter().map(text).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(";")
}

fn code(s: &Session, sql: &str) -> String {
    s.execute(sql, &[]).expect_err(sql).sqlstate().to_string()
}

struct TempDb(PathBuf);

impl TempDb {
    fn new(name: &str) -> TempDb {
        let t = TempDb(std::env::temp_dir().join(format!("jadeite-roles-{name}-{}.jdt", std::process::id())));
        t.clean();
        t
    }

    fn clean(&self) {
        for end in ["", "-wal"] {
            let _ = std::fs::remove_file(format!("{}{end}", self.0.display()));
        }
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        self.clean();
    }
}

/// `current_user` jest liczone przy każdym wykonaniu: w wartościach domyślnych, planach z pamięci, widokach, funkcjach i wyzwalaczach.
#[test]
fn current_user_follows_the_session() {
    let db = Db::memory().unwrap();
    let (admin, ola) = (db.session(), db.session());
    run(&admin, &[
        "CREATE ROLE ola",
        "CREATE ROLE jan",
        "CREATE TABLE note (id int PRIMARY KEY, who text DEFAULT current_user, via text)",
        "CREATE INDEX note_who ON note (who)",
        "CREATE VIEW mine AS SELECT id FROM note WHERE who = current_user",
        "CREATE FUNCTION me() RETURNS text LANGUAGE sql AS 'SELECT current_user || ''/'' || session_user'",
        "CREATE FUNCTION mark() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.via := current_user; RETURN NEW; END'",
        "CREATE TRIGGER t BEFORE INSERT ON note FOR EACH ROW EXECUTE FUNCTION mark()",
        "GRANT INSERT ON note TO ola",
        "GRANT SELECT ON mine TO ola",
    ]);
    ola.execute("SET ROLE ola", &[]).unwrap();
    // te same teksty z obu sesji, żeby plany z pamięci były wspólne
    for id in 0..6 {
        let s = if id % 2 == 0 { &admin } else { &ola };
        s.execute("INSERT INTO note (id) VALUES ($1)", &[Value::Integer(id)]).unwrap();
    }
    assert_eq!(one(&admin, "SELECT id, who, via FROM note ORDER BY id"), "0|jadeite|jadeite;1|ola|ola;2|jadeite|jadeite;3|ola|ola;4|jadeite|jadeite;5|ola|ola");
    for _ in 0..3 {
        assert_eq!(one(&admin, "SELECT id FROM mine ORDER BY id"), "0;2;4");
        assert_eq!(one(&ola, "SELECT id FROM mine ORDER BY id"), "1;3;5");
        assert_eq!((one(&admin, "SELECT me()"), one(&ola, "SELECT me()")), ("jadeite/jadeite".into(), "ola/jadeite".into()));
    }
    // wynik czytany po zmianie roli należy do roli, z którą zaczęto zapytanie
    let mut rows = ola.query("SELECT current_user FROM generate_series(1, 3)", &[]).unwrap();
    assert_eq!(text(&rows.next().unwrap().unwrap()[0]), "ola");
    ola.execute("SET ROLE jan", &[]).unwrap();
    assert_eq!(rows.map(|r| text(&r.unwrap()[0])).collect::<Vec<_>>(), ["ola", "ola"]);
    assert_eq!(one(&ola, "SELECT current_user"), "jan");
    // nowa nazwa jest widoczna od razu
    admin.execute("ALTER ROLE jan RENAME TO janek", &[]).unwrap();
    assert_eq!(one(&ola, "SELECT current_user"), "janek");
    admin.execute("DROP ROLE janek", &[]).unwrap();
    assert_eq!(ola.query("SELECT current_user", &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).unwrap_err().sqlstate(), "42704");
    ola.execute("RESET ROLE", &[]).unwrap();
    assert_eq!(one(&ola, "SELECT current_user"), "jadeite");
    // bez sesji zawsze administrator
    assert_eq!(text(&db.query("SELECT current_user", &[]).unwrap().next().unwrap().unwrap()[0]), "jadeite");
    assert_eq!(code(&admin, "CREATE INDEX bad ON note ((who || current_user))"), "42P17");
}

#[test]
fn role_belongs_to_the_transaction() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, &["CREATE ROLE a", "CREATE ROLE b"]);
    let mut tx = s.begin().unwrap();
    tx.execute("CREATE ROLE fresh", &[]).unwrap();
    tx.execute("SET ROLE fresh", &[]).unwrap(); // rola z tej samej transakcji
    tx.execute("SAVEPOINT p", &[]).unwrap();
    tx.execute("SET LOCAL ROLE a", &[]).unwrap();
    assert_eq!(text(&tx.query("SELECT current_user", &[]).unwrap().next().unwrap().unwrap()[0]), "a");
    tx.execute("ROLLBACK TO p", &[]).unwrap();
    assert_eq!(text(&tx.query("SELECT current_user", &[]).unwrap().next().unwrap().unwrap()[0]), "fresh");
    drop(tx);
    assert_eq!(one(&s, "SELECT current_user"), "jadeite");
    assert_eq!(code(&s, "SET ROLE fresh"), "22023");
    let mut tx = s.begin().unwrap();
    tx.execute("SET LOCAL ROLE a", &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(one(&s, "SHOW role"), "none");
    let mut tx = s.begin().unwrap();
    tx.execute("SET ROLE a", &[]).unwrap();
    tx.commit().unwrap();
    s.execute("RESET ALL", &[]).unwrap(); // nie zmienia roli
    assert_eq!(one(&s, "SHOW role"), "a");
    // transakcja bez sesji: tylko SET LOCAL
    let mut tx = db.begin().unwrap();
    tx.execute("SET LOCAL ROLE b", &[]).unwrap();
    assert_eq!(text(&tx.query("SELECT current_user", &[]).unwrap().next().unwrap().unwrap()[0]), "b");
    tx.commit().unwrap();
    assert!(db.execute("SET ROLE a", &[]).is_err());
}

#[test]
fn session_authorization_limits_set_role() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, &["CREATE ROLE a", "CREATE ROLE b", "CREATE ROLE c", "GRANT b TO a", "SET SESSION AUTHORIZATION a"]);
    assert_eq!(one(&s, "SELECT session_user, current_user"), "a|a");
    assert_eq!(one(&s, "SHOW session_authorization"), "a");
    assert_eq!(one(&s, "SHOW is_superuser"), "off");
    run(&s, &["SET ROLE b"]);
    assert_eq!(one(&s, "SELECT session_user, current_user"), "a|b");
    assert_eq!(code(&s, "SET ROLE c"), "42501");
    assert_eq!(code(&s, "SET ROLE jadeite"), "42501");
    run(&s, &["RESET ROLE"]);
    assert_eq!(one(&s, "SELECT current_user"), "a");
    run(&s, &["SET SESSION AUTHORIZATION DEFAULT"]);
    assert_eq!(one(&s, "SELECT session_user, current_user"), "jadeite|jadeite");
}

/// `"$user"` na ścieżce to schemat o nazwie roli.
#[test]
fn user_schema_on_the_search_path() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, &[
        "CREATE ROLE ola", "CREATE SCHEMA ola", "CREATE SCHEMA jadeite",
        "CREATE TABLE ola.t (a int)", "CREATE TABLE public.t (a int)",
        "INSERT INTO ola.t VALUES (1)", "INSERT INTO public.t VALUES (2)",
        "GRANT ALL ON SCHEMA ola TO ola", "GRANT SELECT ON ola.t, public.t TO ola",
    ]);
    assert_eq!(one(&s, "SELECT a, current_schema() FROM t"), "2|public");
    run(&s, &["SET ROLE ola"]);
    assert_eq!(one(&s, "SELECT a, current_schema() FROM t"), "1|ola");
    assert_eq!(one(&s, "SHOW search_path"), "\"$user\", public");
    run(&s, &["CREATE TEMP TABLE x (a int)", "CREATE TABLE made (a int)"]);
    assert_eq!(one(&s, "SELECT table_schema FROM information_schema.tables WHERE table_name = 'made'"), "ola");
    run(&s, &["SET search_path = public"]);
    assert_eq!(one(&s, "SELECT a FROM t"), "2");
    run(&s, &["RESET search_path", "RESET ROLE"]);
    assert_eq!(one(&s, "SELECT a FROM t"), "2");
}

#[test]
fn administrator_cannot_be_lost() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, &["CREATE ROLE boss SUPERUSER"]);
    assert_eq!(code(&s, "ALTER ROLE jadeite NOSUPERUSER"), "0A000");
    assert_eq!(code(&s, "ALTER ROLE jadeite RENAME TO root"), "0A000"); // własnej nazwy zmienić się nie da
    run(&s, &["SET SESSION AUTHORIZATION boss"]);
    assert_eq!(code(&s, "DROP ROLE jadeite"), "2BP01");
    run(&s, &["ALTER ROLE jadeite RENAME TO root", "RESET SESSION AUTHORIZATION"]);
    assert_eq!(one(&s, "SELECT current_user"), "root");
    assert_eq!(one(&s, "SHOW session_authorization"), "root");
    db.check_integrity().unwrap();
}

/// Losowe zmiany członkostwa wobec prostego modelu: odpowiedzi `pg_has_role`, zakaz cykli i spójność pliku.
#[test]
fn random_memberships_match_a_model() {
    let get = |k: &str, d: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let (rounds, mut seed) = (get("JADEITE_ROLE_ROUNDS", 400), get("JADEITE_ROLE_SEED", 0x9E37_79B9));
    let mut below = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    const N: usize = 6;
    let db = Db::memory().unwrap();
    let s = db.session();
    (0..N).for_each(|i| run(&s, &[&format!("CREATE ROLE r{i}")]));
    // edges[rola][członek] = (dziedziczy, może przyjąć)
    let mut edges = [[None::<(bool, bool)>; N]; N];
    let reach = |edges: &[[Option<(bool, bool)>; N]; N], from: usize, to: usize, ok: &dyn Fn((bool, bool)) -> bool| {
        let (mut seen, mut stack) = ([false; N], vec![from]);
        while let Some(m) = stack.pop() {
            if !std::mem::replace(&mut seen[m], true) {
                stack.extend((0..N).filter(|&r| edges[r][m].is_some_and(ok)));
            }
        }
        seen[to]
    };
    for round in 0..rounds {
        let (role, member) = (below(N as u64) as usize, below(N as u64) as usize);
        match below(3) {
            0 | 1 => {
                let new = (below(2) == 0, below(2) == 0);
                let sql = format!("GRANT r{role} TO r{member} WITH INHERIT {}, SET {}", new.0, new.1);
                if reach(&edges, role, member, &|_| true) {
                    assert_eq!(code(&s, &sql), "0LP01", "round {round}: {sql}");
                } else {
                    run(&s, &[&sql]);
                    edges[role][member] = Some(new);
                }
            }
            _ => {
                run(&s, &[&format!("REVOKE r{role} FROM r{member}")]);
                edges[role][member] = None;
            }
        }
        for _ in 0..4 {
            let (a, b) = (below(N as u64) as usize, below(N as u64) as usize);
            let got = one(&s, &format!("SELECT pg_has_role('r{a}', 'r{b}', 'MEMBER'), pg_has_role('r{a}', 'r{b}', 'USAGE'), pg_has_role('r{a}', 'r{b}', 'SET')"));
            let want = [reach(&edges, a, b, &|_| true), reach(&edges, a, b, &|e| e.0), reach(&edges, a, b, &|e| e.1)];
            assert_eq!(got, want.map(|b| b.to_string()).join("|"), "round {round}: r{a} r{b} {edges:?}");
        }
    }
    db.check_integrity().unwrap();
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format29_roles.jdt")
}

#[test]
#[ignore = "writes tests/data/format29_roles.jdt"]
fn write_format29_roles() {
    let path = fixture();
    assert!(!path.exists(), "remove the old file first");
    let db = Db::open(&path).unwrap();
    run(&db.session(), &[
        "CREATE ROLE readers",
        "CREATE USER ola PASSWORD 'secret' VALID UNTIL '2030-01-01' CONNECTION LIMIT 3 IN ROLE readers",
        "CREATE ROLE boss SUPERUSER CREATEROLE ADMIN ola",
        "ALTER ROLE ola SET search_path = app, public",
        "COMMENT ON ROLE ola IS 'reads'",
        "CREATE TABLE t (who text DEFAULT current_user)",
    ]);
    db.close().unwrap();
}

#[test]
fn format29_file_opens() {
    let t = TempDb::new("format29");
    std::fs::copy(fixture(), &t.0).unwrap();
    let bytes = std::fs::read(&t.0).unwrap();
    assert!(!bytes.windows(6).any(|w| w == b"secret"), "the password is in the file");
    let db = Db::open(&t.0).unwrap();
    db.check_integrity().unwrap();
    let s = db.session();
    assert_eq!(one(&s, "SELECT grantee, role_name, is_grantable FROM information_schema.applicable_roles ORDER BY 1, 2"), "ola|boss|YES;ola|readers|NO");
    run(&s, &["GRANT INSERT ON t TO ola", "SET ROLE ola", "INSERT INTO t DEFAULT VALUES", "RESET ROLE"]);
    assert_eq!(one(&s, "SELECT who FROM t"), "ola");
    // numery nowych ról nie wracają do starych
    run(&s, &["CREATE ROLE next", "GRANT next TO readers", "DROP ROLE boss"]);
    drop(s);
    db.close().unwrap();
    let db = Db::open(&t.0).unwrap();
    assert_eq!(one(&db.session(), "SELECT pg_has_role('ola', 'next', 'USAGE'), pg_has_role('next', 'ola', 'USAGE')"), "true|false");
    db.check_integrity().unwrap();
}
