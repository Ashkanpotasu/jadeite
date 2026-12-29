//! `COMMENT ON` (0.10.0, 22e): każdy rodzaj obiektu, zmiany nazw, przeniesienia, przebudowy i usuwanie.
//! Komentarze czytamy tak jak sterownik JDBC: z ukrytej tabeli `information_schema.comments`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::__ffi::catalog_scope;
use jadeite::{BackupOptions, Db, Error};

struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str) -> TempFile {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let f = TempFile(std::env::temp_dir().join(format!("jadeite-comments-{}-{name}-{n}.jdt", std::process::id())));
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

fn run(db: &Db, sql: &str) {
    db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn code(db: &Db, sql: &str) -> String {
    match db.execute(sql, &[]) {
        Err(Error::Sql(e)) => format!("{} {}", e.code, e.message),
        other => panic!("{sql}: {other:?}"),
    }
}

/// `rodzaj schemat.obiekt[/część]=tekst`, w kolejności alfabetycznej.
fn comments(db: &Db) -> Vec<String> {
    let sql = "SELECT object_kind || ' ' || object_schema || '.' || object_name || COALESCE('/' || part_name, '') || '=' || comment \
               FROM information_schema.comments ORDER BY 1";
    catalog_scope(|| db.query(sql, &[])).unwrap().map(|r| r.unwrap()[0].to_string()).collect()
}

/// Jedna baza ze wszystkimi rodzajami obiektów, każdy z komentarzem.
const SETUP: &[&str] = &[
    "CREATE SCHEMA s",
    "CREATE TYPE mood AS ENUM ('sad', 'ok')",
    "CREATE DOMAIN qty AS int CONSTRAINT positive CHECK (VALUE > 0)",
    "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
    "CREATE SEQUENCE seq",
    "CREATE TABLE p (id int CONSTRAINT p_key PRIMARY KEY)",
    "CREATE TABLE t (id int PRIMARY KEY, a int CONSTRAINT a_unique UNIQUE, b text, p int CONSTRAINT to_p REFERENCES p, CONSTRAINT a_small CHECK (a < 100))",
    "CREATE INDEX t_b ON t (b)",
    "CREATE FUNCTION trg() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'",
    "CREATE FUNCTION f(int) RETURNS int LANGUAGE sql AS 'SELECT $1'",
    "CREATE FUNCTION f(text) RETURNS text LANGUAGE sql AS 'SELECT $1'",
    "CREATE PROCEDURE pr(int) LANGUAGE sql AS 'INSERT INTO p VALUES ($1)'",
    "CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION trg()",
    "CREATE VIEW v AS SELECT id, a FROM t",
    "CREATE TRIGGER vtr INSTEAD OF INSERT ON v FOR EACH ROW EXECUTE FUNCTION trg()",
    "CREATE MATERIALIZED VIEW m AS SELECT id, b FROM t",
    "COMMENT ON SCHEMA s IS 'c-schema'",
    "COMMENT ON TYPE mood IS 'c-type'",
    "COMMENT ON DOMAIN qty IS 'c-domain'",
    "COMMENT ON CONSTRAINT positive ON DOMAIN qty IS 'c-domain-check'",
    "COMMENT ON COLLATION ci IS 'c-collation'",
    "COMMENT ON SEQUENCE seq IS 'c-sequence'",
    "COMMENT ON TABLE t IS 'c-table'",
    "COMMENT ON COLUMN t.a IS 'c-a'",
    "COMMENT ON COLUMN public.t.b IS 'c-b'",
    "COMMENT ON INDEX t_b IS 'c-index'",
    "COMMENT ON INDEX a_unique IS 'c-unique-index'",
    "COMMENT ON INDEX t_pkey IS 'c-pk-index'",
    "COMMENT ON CONSTRAINT t_pkey ON t IS 'c-pk'",
    "COMMENT ON CONSTRAINT a_unique ON t IS 'c-unique'",
    "COMMENT ON CONSTRAINT to_p ON t IS 'c-foreign'",
    "COMMENT ON CONSTRAINT a_small ON t IS 'c-check'",
    "COMMENT ON TRIGGER tr ON t IS 'c-trigger'",
    "COMMENT ON VIEW v IS 'c-view'",
    "COMMENT ON COLUMN v.a IS 'c-view-a'",
    "COMMENT ON TRIGGER vtr ON v IS 'c-view-trigger'",
    "COMMENT ON MATERIALIZED VIEW m IS 'c-matview'",
    "COMMENT ON COLUMN m.b IS 'c-matview-b'",
    "COMMENT ON FUNCTION f(int) IS 'c-function'",
    "COMMENT ON PROCEDURE pr IS 'c-procedure'",
];

fn all() -> Vec<&'static str> {
    vec![
        "COLLATION public.ci=c-collation",
        "COLUMN public.m/b=c-matview-b",
        "COLUMN public.t/a=c-a",
        "COLUMN public.t/b=c-b",
        "COLUMN public.v/a=c-view-a",
        "CONSTRAINT public.t/a_small=c-check",
        "CONSTRAINT public.t/a_unique=c-unique",
        "CONSTRAINT public.t/t_pkey=c-pk",
        "CONSTRAINT public.t/to_p=c-foreign",
        "DOMAIN CONSTRAINT public.qty/positive=c-domain-check",
        "INDEX public.a_unique=c-unique-index",
        "INDEX public.t_b=c-index",
        "INDEX public.t_pkey=c-pk-index",
        "RELATION public.m=c-matview",
        "RELATION public.seq=c-sequence",
        "RELATION public.t=c-table",
        "RELATION public.v=c-view",
        "ROUTINE public.f(integer)=c-function",
        "ROUTINE public.pr(integer)=c-procedure",
        "SCHEMA s.s=c-schema",
        "TRIGGER public.t/tr=c-trigger",
        "TRIGGER public.v/vtr=c-view-trigger",
        "TYPE public.mood=c-type",
        "TYPE public.qty=c-domain",
    ]
}

fn setup() -> Db {
    let db = Db::memory().unwrap();
    SETUP.iter().for_each(|sql| run(&db, sql));
    db
}

#[test]
fn every_object_keeps_its_comment_in_the_file() {
    let (file, copy) = (TempFile::new("all"), TempFile::new("copy"));
    let db = Db::open(&file.0).unwrap();
    SETUP.iter().for_each(|sql| run(&db, sql));
    assert_eq!(comments(&db), all());
    db.backup_with(&copy.0, BackupOptions::default()).unwrap();
    db.close().unwrap();
    for path in [&file.0, &copy.0] {
        let db = Db::open(path).unwrap();
        assert_eq!(comments(&db), all());
        db.check_integrity().unwrap();
    }
}

#[test]
fn replacing_and_removing() {
    let db = setup();
    run(&db, "COMMENT ON TABLE t IS 'zażółć ''gęślą'' jaźń'");
    assert!(comments(&db).contains(&"RELATION public.t=zażółć 'gęślą' jaźń".to_string()));
    // NULL i pusty tekst usuwają komentarz; brak komentarza to nie błąd
    for sql in SETUP.iter().filter(|s| s.starts_with("COMMENT")) {
        let (object, _) = sql.rsplit_once(" IS ").unwrap();
        run(&db, &format!("{object} IS NULL"));
        run(&db, &format!("{object} IS ''"));
    }
    assert_eq!(comments(&db), Vec::<String>::new());
    db.check_integrity().unwrap();
}

#[test]
fn comments_follow_renamed_objects() {
    let db = setup();
    for sql in [
        "ALTER TABLE t RENAME COLUMN a TO a2",
        "ALTER TABLE t RENAME CONSTRAINT a_unique TO unique2",
        "ALTER TABLE t RENAME CONSTRAINT a_small TO small2",
        "ALTER TABLE t RENAME CONSTRAINT to_p TO to_p2",
        "ALTER INDEX t_pkey RENAME TO pkey2",
        "ALTER INDEX t_b RENAME TO b2",
        "ALTER TRIGGER tr ON t RENAME TO tr2",
        "ALTER TABLE t RENAME TO t2",
        "ALTER VIEW v RENAME COLUMN a TO va2",
        "ALTER VIEW v RENAME TO v2",
        "ALTER MATERIALIZED VIEW m RENAME COLUMN b TO mb2",
        "ALTER MATERIALIZED VIEW m RENAME TO m2",
        "ALTER TYPE mood RENAME TO mood2",
        "ALTER DOMAIN qty RENAME CONSTRAINT positive TO positive2",
        "ALTER DOMAIN qty RENAME TO qty2",
        "ALTER SCHEMA s RENAME TO s2",
    ] {
        run(&db, sql);
    }
    let mut want = vec![
        "COLLATION public.ci=c-collation",
        "COLUMN public.m2/mb2=c-matview-b",
        "COLUMN public.t2/a2=c-a",
        "COLUMN public.t2/b=c-b",
        "COLUMN public.v2/va2=c-view-a",
        "CONSTRAINT public.t2/pkey2=c-pk",
        "CONSTRAINT public.t2/small2=c-check",
        "CONSTRAINT public.t2/to_p2=c-foreign",
        "CONSTRAINT public.t2/unique2=c-unique",
        "DOMAIN CONSTRAINT public.qty2/positive2=c-domain-check",
        "INDEX public.b2=c-index",
        "INDEX public.pkey2=c-pk-index",
        "INDEX public.unique2=c-unique-index",
        "RELATION public.m2=c-matview",
        "RELATION public.seq=c-sequence",
        "RELATION public.t2=c-table",
        "RELATION public.v2=c-view",
        "ROUTINE public.f(integer)=c-function",
        "ROUTINE public.pr(integer)=c-procedure",
        "SCHEMA s2.s2=c-schema",
        "TRIGGER public.t2/tr2=c-trigger",
        "TRIGGER public.v2/vtr=c-view-trigger",
        "TYPE public.mood2=c-type",
        "TYPE public.qty2=c-domain",
    ];
    want.sort();
    assert_eq!(comments(&db), want);
    db.check_integrity().unwrap();
}

#[test]
fn comments_follow_objects_to_another_schema() {
    let moved = |to: &str| all().iter().map(|c| if c.starts_with("SCHEMA") { c.to_string() } else { c.replace("public.", to) }).collect::<Vec<_>>();
    let db = setup();
    for sql in [
        "ALTER MATERIALIZED VIEW m SET SCHEMA s",
        "ALTER VIEW v SET SCHEMA s",
        "ALTER TABLE t SET SCHEMA s",
        "ALTER SEQUENCE seq SET SCHEMA s",
        "ALTER TYPE mood SET SCHEMA s",
        "ALTER DOMAIN qty SET SCHEMA s",
        "ALTER COLLATION ci SET SCHEMA s",
        "ALTER FUNCTION f(int) SET SCHEMA s",
        "ALTER PROCEDURE pr SET SCHEMA s",
    ] {
        run(&db, sql);
    }
    assert_eq!(comments(&db), moved("s."));
    // zmiana nazwy schematu przenosi wszystko naraz
    run(&db, "ALTER SCHEMA s RENAME TO z");
    let renamed: Vec<String> = moved("z.").iter().map(|c| c.replace("SCHEMA s.s", "SCHEMA z.z")).collect();
    assert_eq!(comments(&db), renamed);
    db.check_integrity().unwrap();
    run(&db, "DROP SCHEMA z CASCADE");
    assert_eq!(comments(&db), Vec::<String>::new());
}

#[test]
fn rebuilding_and_replacing_keep_comments() {
    let db = setup();
    run(&db, "INSERT INTO p VALUES (1)");
    run(&db, "INSERT INTO t VALUES (1, 1, 'x', 1)");
    for sql in [
        "CREATE OR REPLACE VIEW v AS SELECT id, a, b FROM t",
        "CREATE OR REPLACE FUNCTION f(int) RETURNS int LANGUAGE sql AS 'SELECT $1 + 1'",
        "CREATE OR REPLACE TRIGGER tr AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION trg()",
        "ALTER TABLE t ADD COLUMN extra int DEFAULT 5",
        "ALTER TABLE p ALTER COLUMN id TYPE bigint",
        "ALTER SEQUENCE seq INCREMENT 5 RESTART",
        "ALTER TYPE mood ADD VALUE 'happy' BEFORE 'ok'",
        "ALTER DOMAIN qty SET DEFAULT 1",
        "REFRESH MATERIALIZED VIEW m",
        "REINDEX TABLE t",
        "VACUUM",
        "TRUNCATE t RESTART IDENTITY",
    ] {
        run(&db, sql);
        assert_eq!(comments(&db), all(), "{sql}");
    }
    db.check_integrity().unwrap();
}

#[test]
fn dropped_parts_take_their_comments_with_them() {
    let db = Db::memory().unwrap();
    for sql in [
        "CREATE TABLE t (id int PRIMARY KEY, a int UNIQUE, b int, c int CHECK (c > 0), d int)",
        "COMMENT ON COLUMN t.a IS 'a'",
        "COMMENT ON COLUMN t.d IS 'd'",
        "COMMENT ON CONSTRAINT t_a_key ON t IS 'unique'",
        "COMMENT ON INDEX t_a_key IS 'index'",
        "COMMENT ON CONSTRAINT t_c_check ON t IS 'check'",
        "COMMENT ON CONSTRAINT t_pkey ON t IS 'pk'",
        "COMMENT ON INDEX t_pkey IS 'pk index'",
        "ALTER TABLE t DROP COLUMN a",
    ] {
        run(&db, sql);
    }
    let rest = ["COLUMN public.t/d=d", "CONSTRAINT public.t/t_c_check=check", "CONSTRAINT public.t/t_pkey=pk", "INDEX public.t_pkey=pk index"];
    assert_eq!(comments(&db), rest);
    // nowy obiekt o tej samej nazwie nie dziedziczy komentarza
    run(&db, "ALTER TABLE t DROP CONSTRAINT t_pkey, ADD PRIMARY KEY (id), DROP COLUMN d, ADD COLUMN d int");
    assert_eq!(comments(&db), rest[1..2]);
    run(&db, "ALTER TABLE t DROP COLUMN c");
    run(&db, "COMMENT ON TABLE t IS 't'");
    run(&db, "DROP TABLE t");
    run(&db, "CREATE TABLE t (id int)");
    assert_eq!(comments(&db), Vec::<String>::new());
    db.check_integrity().unwrap();
}

#[test]
fn collation_made_from_another_has_no_comment() {
    let db = setup();
    run(&db, "CREATE COLLATION ci2 FROM ci");
    assert_eq!(comments(&db), all());
}

#[test]
fn rollback_savepoints_and_functions() {
    let db = Db::memory().unwrap();
    run(&db, "CREATE TABLE t (id int)");
    let mut tx = db.begin().unwrap();
    tx.execute("COMMENT ON TABLE t IS 'one'", &[]).unwrap();
    tx.savepoint("a").unwrap();
    tx.execute("COMMENT ON TABLE t IS 'two'", &[]).unwrap();
    tx.rollback_to("a").unwrap();
    tx.commit().unwrap();
    assert_eq!(comments(&db), ["RELATION public.t=one"]);
    let mut tx = db.begin().unwrap();
    tx.execute("COMMENT ON TABLE t IS 'three'", &[]).unwrap();
    tx.rollback();
    assert_eq!(comments(&db), ["RELATION public.t=one"]);
    // w PL/pgSQL i w pętli po tej samej tabeli: komentarz nie zmienia jej budowy
    run(&db, "INSERT INTO t VALUES (1), (2)");
    run(&db, "DO 'DECLARE r record; BEGIN FOR r IN SELECT id FROM t LOOP COMMENT ON COLUMN t.id IS ''in a block''; END LOOP; END'");
    assert_eq!(comments(&db), ["COLUMN public.t/id=in a block", "RELATION public.t=one"]);
}

#[test]
fn temporary_objects() {
    let db = Db::memory().unwrap();
    let (a, b) = (db.session(), db.session());
    a.execute("CREATE TEMP TABLE t (id int)", &[]).unwrap();
    a.execute("COMMENT ON TABLE t IS 'mine'", &[]).unwrap();
    a.execute("COMMENT ON COLUMN pg_temp.t.id IS 'my id'", &[]).unwrap();
    let count = |s: &jadeite::Session| {
        let mut rows = catalog_scope(|| s.query("SELECT count(*) FROM information_schema.comments", &[])).unwrap();
        rows.next().unwrap().unwrap()[0].to_string()
    };
    assert_eq!((count(&a), count(&b)), ("2".into(), "0".into()));
    drop(a);
    run(&db, "CREATE TABLE after_cleanup (id int)");
    db.check_integrity().unwrap();
}

#[test]
fn errors() {
    let db = setup();
    for (sql, want) in [
        ("COMMENT ON TABLE nope IS 'x'", "42P01 relation \"nope\" does not exist"),
        ("COMMENT ON TABLE nope.t IS 'x'", "3F000 schema \"nope\" does not exist"),
        ("COMMENT ON TABLE v IS 'x'", "42809 \"v\" is not a table"),
        ("COMMENT ON TABLE m IS 'x'", "42809 \"m\" is not a table"),
        ("COMMENT ON TABLE t_b IS 'x'", "42809 \"t_b\" is not a table"),
        ("COMMENT ON VIEW t IS 'x'", "42809 \"t\" is not a view"),
        ("COMMENT ON VIEW m IS 'x'", "42809 \"m\" is not a view"),
        ("COMMENT ON MATERIALIZED VIEW v IS 'x'", "42809 \"v\" is not a materialized view"),
        ("COMMENT ON INDEX t IS 'x'", "42809 \"t\" is not an index"),
        ("COMMENT ON SEQUENCE t IS 'x'", "42809 \"t\" is not a sequence"),
        ("COMMENT ON COLUMN t.nope IS 'x'", "42703 column \"nope\" of relation \"t\" does not exist"),
        ("COMMENT ON COLUMN v.nope IS 'x'", "42703 column \"nope\" of relation \"v\" does not exist"),
        ("COMMENT ON COLUMN seq.last_value IS 'x'", "42809 cannot set comment on relation \"seq\""),
        ("COMMENT ON COLUMN t_b.b IS 'x'", "42809 cannot set comment on relation \"t_b\""),
        ("COMMENT ON COLUMN a IS 'x'", "42601 column name must be qualified"),
        ("COMMENT ON CONSTRAINT nope ON t IS 'x'", "42704 constraint \"nope\" for table \"t\" does not exist"),
        ("COMMENT ON CONSTRAINT t_b ON t IS 'x'", "42704 constraint \"t_b\" for table \"t\" does not exist"),
        ("COMMENT ON CONSTRAINT nope ON DOMAIN qty IS 'x'", "42704 constraint \"nope\" for domain qty does not exist"),
        ("COMMENT ON TRIGGER nope ON t IS 'x'", "42704 trigger \"nope\" for table \"t\" does not exist"),
        ("COMMENT ON TRIGGER nope ON m IS 'x'", "42704 trigger \"nope\" for table \"m\" does not exist"),
        ("COMMENT ON SCHEMA nope IS 'x'", "3F000 schema \"nope\" does not exist"),
        ("COMMENT ON TYPE nope IS 'x'", "42704 type \"nope\" does not exist"),
        ("COMMENT ON DOMAIN mood IS 'x'", "42809 \"mood\" is not a domain"),
        ("COMMENT ON FUNCTION f IS 'x'", "42725 function name \"f\" is not unique"),
        ("COMMENT ON FUNCTION f(bigint) IS 'x'", "42883 function f(bigint) does not exist"),
        ("COMMENT ON FUNCTION pr(int) IS 'x'", "42809 pr(integer) is a procedure"),
        ("COMMENT ON EXTENSION postgis IS 'x'", "42704 extension \"postgis\" does not exist"),
        ("COMMENT ON COLLATION \"C\" IS 'x'", "0A000 cannot set a comment on built-in collation \"C\""),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    for sql in ["COMMENT ON TABLE t IS 5", "COMMENT ON TABLE t", "COMMENT ON TABLE t IS 'a' || 'b'", "COMMENT ON nothing t IS 'x'", "COMMENT TABLE t IS 'x'"] {
        assert_eq!(code(&db, sql).split(' ').next(), Some("42601"), "{sql}");
    }
    assert_eq!(comments(&db), all());
}

/// Zwykłe zapytanie nie widzi naszej tabeli z komentarzami: w PostgreSQL jej nie ma.
#[test]
fn the_comments_table_is_hidden() {
    let db = setup();
    match db.query("SELECT * FROM information_schema.comments", &[]) {
        Err(Error::Sql(e)) => assert_eq!(e.code, "42P01"),
        other => panic!("{:?}", other.map(|_| ())),
    }
}

/// Stary plik (sprzed komentarzy) przyjmuje je bez przebudowy, także na schemacie `public`, którego nie ma jeszcze na liście.
#[test]
fn old_files_accept_comments() {
    for version in ["format22", "format24", "format26"] {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/{version}.jdt"));
        let file = TempFile::new(version);
        std::fs::copy(&source, &file.0).unwrap();
        let db = Db::open(&file.0).unwrap();
        let sql = "SELECT table_schema, table_name FROM information_schema.tables WHERE table_type = 'BASE TABLE' AND table_schema <> 'pg_catalog' ORDER BY 1, 2 LIMIT 1";
        let table = db.query(sql, &[]).unwrap().next().unwrap().unwrap();
        run(&db, &format!("COMMENT ON TABLE {}.{} IS 'old'", table[0], table[1]));
        run(&db, "COMMENT ON SCHEMA public IS 'standard public schema'");
        db.close().unwrap();
        let db = Db::open(&file.0).unwrap();
        assert_eq!(comments(&db), [format!("RELATION {}.{}=old", table[0], table[1]), "SCHEMA public.public=standard public schema".into()]);
        db.check_integrity().unwrap();
    }
}
