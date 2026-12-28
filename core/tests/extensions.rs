//! Rozszerzenia: `CREATE`, `ALTER` i `DROP EXTENSION` (0.15.0, 27d) i ich funkcje.

use jadeite::{Db, ImportOptions, Session, Value};

fn run(s: &mut Session, sql: &str) {
    s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn all(s: &mut Session, list: &[&str]) {
    list.iter().for_each(|sql| run(s, sql));
}

fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    let rows = s.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows.map(|r| {
        let r = r.unwrap_or_else(|e| panic!("{sql}: {e}"));
        r.values().iter().map(|v| if v.is_null() { "NULL".into() } else { v.to_string() }).collect::<Vec<_>>().join("|")
    })
    .collect()
}

fn one(s: &mut Session, sql: &str) -> String {
    let r = rows(s, sql);
    assert_eq!(r.len(), 1, "{sql}: {r:?}");
    r[0].clone()
}

#[track_caller]
fn fails(s: &mut Session, sql: &str, code: &str, message: &str) {
    let e = if sql.starts_with("SELECT") {
        s.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map(drop).expect_err(sql)
    } else {
        s.execute(sql, &[]).expect_err(sql)
    };
    assert!(e.sqlstate() == code && e.to_string().contains(message), "{sql}: {} {e}", e.sqlstate());
}

#[test]
fn functions_exist_only_after_create() {
    let dir = std::env::temp_dir().join(format!("jadeite-ext-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.jdt");
    {
        let db = Db::open(&path).unwrap();
        let s = &mut db.session();
        fails(s, "SELECT soundex('Anne')", "42883", "soundex");
        run(s, "CREATE EXTENSION fuzzystrmatch");
        assert_eq!(one(s, "SELECT soundex('Anne'), soundex(NULL) IS NULL"), "A500|true");
        fails(s, "CREATE EXTENSION fuzzystrmatch", "42710", "already exists");
        run(s, "CREATE EXTENSION IF NOT EXISTS fuzzystrmatch");
        fails(s, "CREATE EXTENSION postgis", "0A000", "is not available");
        fails(s, "CREATE EXTENSION \"uuid-ossp\" VERSION '0.9'", "22023", "no installation script");
        fails(s, "CREATE EXTENSION \"uuid-ossp\" SCHEMA nope", "3F000", "nope");
        fails(s, "CREATE EXTENSION \"uuid-ossp\" SCHEMA public SCHEMA public", "42601", "redundant");
        db.check_integrity().unwrap();
    }
    let db = Db::open(&path).unwrap();
    let s = &mut db.session();
    assert_eq!(one(s, "SELECT soundex('Anne')"), "A500");
    run(s, "DROP EXTENSION fuzzystrmatch");
    fails(s, "SELECT soundex('Anne')", "42883", "soundex");
    fails(s, "DROP EXTENSION fuzzystrmatch", "42704", "does not exist");
    run(s, "DROP EXTENSION IF EXISTS fuzzystrmatch");
    fails(s, "DROP EXTENSION vector", "0A000", "always enabled");
    // wycofana transakcja nie zostawia funkcji
    {
        let mut tx = s.begin().unwrap();
        tx.execute("CREATE EXTENSION fuzzystrmatch", &[]).unwrap();
        assert_eq!(tx.query("SELECT levenshtein('kot', 'koty')", &[]).unwrap().next().unwrap().unwrap()[0], Value::Integer(1));
        tx.rollback();
    }
    fails(s, "SELECT levenshtein('kot', 'koty')", "42883", "levenshtein");
    db.check_integrity().unwrap();
    std::fs::remove_dir_all(&dir).ok(); // na Windowsie otwartego pliku nie da się usunąć
}

#[test]
fn dependents_and_cascade() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE EXTENSION fuzzystrmatch",
        "CREATE TABLE t (id int PRIMARY KEY, name text, code text GENERATED ALWAYS AS (soundex(name)) STORED, CHECK (levenshtein(name, 'zakazane') > 0))",
        "CREATE INDEX t_dm ON t (dmetaphone(name))",
        "CREATE VIEW v AS SELECT id, metaphone(name, 4) AS m FROM t",
        "INSERT INTO t (id, name) VALUES (1, 'Smith'), (2, 'Smyth'), (3, 'Jones')",
    ]);
    assert_eq!(rows(s, "SELECT id FROM t WHERE code = soundex('Smith') ORDER BY 1"), ["1", "2"]);
    assert!(rows(s, "EXPLAIN SELECT id FROM t WHERE dmetaphone(name) = 'SM0' ORDER BY 1").iter().any(|l| l.contains("t_dm")) || one(s, "SELECT count(*) FROM t WHERE dmetaphone(name) = 'SM0'") == "2");
    fails(s, "INSERT INTO t (id, name) VALUES (4, 'zakazane')", "23514", "check");
    let e = s.execute("DROP EXTENSION fuzzystrmatch", &[]).unwrap_err().to_string();
    assert!(e.contains("cannot drop extension fuzzystrmatch because other objects depend on it"), "{e}");
    for part in ["view v depends on function metaphone(text, integer)", "t_dm", "column code"] {
        assert!(e.contains(part), "{part}: {e}");
    }
    fails(s, "DROP FUNCTION soundex(text)", "2BP01", "because extension fuzzystrmatch requires it");
    fails(s, "CREATE OR REPLACE FUNCTION soundex(text) RETURNS text LANGUAGE sql AS 'SELECT $1'", "0A000", "belongs to extension");
    fails(s, "ALTER FUNCTION soundex(text) CALLED ON NULL INPUT", "0A000", "strict");
    db.check_integrity().unwrap();
    run(s, "DROP EXTENSION fuzzystrmatch CASCADE");
    fails(s, "SELECT * FROM v", "42P01", "v");
    fails(s, "SELECT code FROM t", "42703", "code");
    run(s, "INSERT INTO t VALUES (4, 'zakazane')");
    assert_eq!(one(s, "SELECT count(*) FROM pg_indexes WHERE indexname = 't_dm'"), "0");
    db.check_integrity().unwrap();
}

#[test]
fn schemas() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE SCHEMA ext",
        "CREATE EXTENSION fuzzystrmatch WITH SCHEMA ext",
        "CREATE TABLE t (id int PRIMARY KEY, name text, CHECK (ext.levenshtein(name, 'x') > 0))",
        "CREATE VIEW v AS SELECT ext.soundex(name) AS s FROM t",
        "CREATE INDEX i ON t (ext.soundex(name))",
        "INSERT INTO t VALUES (1, 'Anne')",
    ]);
    fails(s, "SELECT soundex('Anne')", "42883", "soundex");
    run(s, "ALTER SCHEMA ext RENAME TO tools");
    assert_eq!(one(s, "SELECT s FROM v"), "A500");
    db.check_integrity().unwrap();
    run(s, "ALTER EXTENSION fuzzystrmatch SET SCHEMA public");
    assert_eq!(one(s, "SELECT s, soundex('Anne') FROM v"), "A500|A500");
    run(s, "INSERT INTO t VALUES (2, 'Bob')");
    assert_eq!(one(s, "SELECT extnamespace::regnamespace FROM pg_extension WHERE extname = 'fuzzystrmatch'"), "public");
    db.check_integrity().unwrap();
    all(s, &["DROP SCHEMA tools", "CREATE SCHEMA other", "ALTER EXTENSION fuzzystrmatch SET SCHEMA other"]);
    let e = s.execute("DROP SCHEMA other", &[]).unwrap_err().to_string();
    assert!(e.contains("extension fuzzystrmatch depends on schema other") && !e.contains("function"), "{e}");
    run(s, "DROP SCHEMA other CASCADE");
    assert_eq!(one(s, "SELECT count(*) FROM pg_extension WHERE extname = 'fuzzystrmatch'"), "0");
    fails(s, "SELECT * FROM v", "42P01", "v");
    db.check_integrity().unwrap();

    // część przeniesiona osobno
    all(s, &["CREATE SCHEMA a", "CREATE SCHEMA b", "CREATE EXTENSION fuzzystrmatch SCHEMA a", "ALTER FUNCTION a.soundex(text) SET SCHEMA b"]);
    fails(s, "ALTER EXTENSION fuzzystrmatch SET SCHEMA public", "0A000", "does not support SET SCHEMA");
    db.check_integrity().unwrap();
    run(s, "DROP SCHEMA b CASCADE");
    fails(s, "SELECT a.levenshtein('a', 'b')", "42883", "levenshtein");
    db.check_integrity().unwrap();
}

#[test]
fn user_functions_with_the_same_names() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    run(s, "CREATE FUNCTION soundex(text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT upper($1)'");
    fails(s, "CREATE EXTENSION fuzzystrmatch", "42723", "soundex");
    all(s, &["DROP FUNCTION soundex(text)", "CREATE FUNCTION levenshtein(varchar, bigint) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT 7'"]);
    run(s, "CREATE TABLE t (a int, CHECK (levenshtein('a', a) = 7))");
    run(s, "CREATE EXTENSION fuzzystrmatch");
    run(s, "INSERT INTO t VALUES (1)");
    assert_eq!(one(s, "SELECT levenshtein('a', 5), levenshtein('a', 'bc')"), "7|2");
    db.check_integrity().unwrap();
    // druga funkcja o tej nazwie jest w użyciu, więc nie wiadomo, które teksty poprawić
    run(s, "CREATE SCHEMA x");
    fails(s, "ALTER EXTENSION fuzzystrmatch SET SCHEMA x", "0A000", "other functions are named");
    run(s, "DROP TABLE t");
    run(s, "ALTER EXTENSION fuzzystrmatch SET SCHEMA x");
    assert_eq!(one(s, "SELECT x.levenshtein('a', 'bc'), levenshtein('a', 5)"), "2|7");
    db.check_integrity().unwrap();
}

#[test]
fn alter_comment_and_catalog() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    run(s, "CREATE EXTENSION \"uuid-ossp\"");
    all(s, &["ALTER EXTENSION \"uuid-ossp\" UPDATE", "ALTER EXTENSION \"uuid-ossp\" UPDATE TO '1.1'"]);
    fails(s, "ALTER EXTENSION \"uuid-ossp\" UPDATE TO '2.0'", "22023", "no update path");
    fails(s, "ALTER EXTENSION \"uuid-ossp\" ADD TABLE t", "0A000", "not supported");
    fails(s, "ALTER EXTENSION nope UPDATE", "42704", "nope");
    let description = "SELECT obj_description(oid, 'pg_extension') FROM pg_extension WHERE extname = 'uuid-ossp'";
    assert_eq!(one(s, description), "generate universally unique identifiers (UUIDs)");
    run(s, "COMMENT ON EXTENSION \"uuid-ossp\" IS 'nasze'");
    assert_eq!(one(s, description), "nasze");
    run(s, "COMMENT ON EXTENSION \"uuid-ossp\" IS NULL");
    assert_eq!(one(s, description), "NULL");
    fails(s, "COMMENT ON EXTENSION nope IS 'x'", "42704", "nope");
    run(s, "COMMENT ON EXTENSION vector IS 'x'");
    assert_eq!(one(s, "SELECT extversion, extrelocatable FROM pg_extension WHERE extname = 'uuid-ossp'"), "1.1|true");
    assert_eq!(rows(s, "SELECT name, installed_version FROM pg_available_extensions WHERE name IN ('uuid-ossp', 'fuzzystrmatch') ORDER BY 1"), ["fuzzystrmatch|NULL", "uuid-ossp|1.1"]);
    assert_eq!(
        one(s, "SELECT count(*) FROM pg_depend d JOIN pg_extension e ON d.refobjid = e.oid WHERE d.refclassid = 'pg_extension'::regclass AND d.deptype = 'e' AND e.extname = 'uuid-ossp'"),
        "10"
    );
    assert_eq!(one(s, "SELECT l.lanname, p.prosrc, p.provolatile FROM pg_proc p JOIN pg_language l ON l.oid = p.prolang WHERE proname = 'uuid_generate_v5'"), "c|uuid_generate_v5|i");
    let def = one(s, "SELECT pg_get_functiondef('uuid_generate_v4()'::regprocedure)");
    assert!(def.contains("LANGUAGE c") && def.contains("AS '$libdir/uuid-ossp', $function$uuid_generate_v4$function$"), "{def}");
    assert_eq!(one(s, "SELECT external_language, routine_body FROM information_schema.routines WHERE routine_name = 'uuid_nil'"), "C|EXTERNAL");
}

#[test]
fn uuids() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    run(s, "CREATE EXTENSION \"uuid-ossp\"");
    // przykłady z RFC 4122 i z testów PostgreSQL
    assert_eq!(one(s, "SELECT uuid_generate_v3(uuid_ns_dns(), 'www.widgets.com')"), "3d813cbb-47fb-32ba-91df-831e1593ac29");
    assert_eq!(one(s, "SELECT uuid_generate_v5(uuid_ns_dns(), 'www.widgets.com')"), "21f7f8de-8051-5b89-8680-0195ef798b6a");
    assert_eq!(one(s, "SELECT uuid_nil(), uuid_ns_x500()"), "00000000-0000-0000-0000-000000000000|6ba7b814-9dad-11d1-80b4-00c04fd430c8");
    for (f, version) in [("uuid_generate_v1()", "1"), ("uuid_generate_v1mc()", "1"), ("uuid_generate_v4()", "4")] {
        let list = rows(s, &format!("SELECT {f}::text FROM generate_series(1, 500)"));
        assert_eq!(list.iter().collect::<std::collections::HashSet<_>>().len(), 500, "{f}");
        assert!(list.iter().all(|u| &u[14..15] == version && "89ab".contains(&u[19..20])), "{f}: {}", list[0]);
    }
    run(s, "CREATE TABLE t (id uuid DEFAULT uuid_generate_v4() PRIMARY KEY, a int)");
    run(s, "INSERT INTO t (a) SELECT g FROM generate_series(1, 100) g");
    // plan z pamięci też losuje za każdym razem
    for i in 0..50 {
        s.execute("INSERT INTO t (a) VALUES ($1)", &[Value::Integer(i)]).unwrap();
    }
    assert_eq!(one(s, "SELECT count(DISTINCT id) FROM t"), "150");
    fails(s, "CREATE INDEX i ON t ((uuid_generate_v4()))", "42P17", "IMMUTABLE");
    fails(s, "DROP EXTENSION \"uuid-ossp\"", "2BP01", "default");
    run(s, "DROP EXTENSION \"uuid-ossp\" CASCADE");
    fails(s, "INSERT INTO t (a) VALUES (1)", "23502", "id");
    db.check_integrity().unwrap();
}

#[test]
fn words() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    run(s, "CREATE EXTENSION fuzzystrmatch");
    for (sql, expected) in [
        ("soundex('hello world!')", "H464"),
        ("difference('Anne', 'Andrew')", "2"),
        ("difference('', '')", "4"),
        ("text_soundex('Margaret')", "M626"),
        ("levenshtein('GUMBO', 'GAMBOL')", "2"),
        ("levenshtein('GUMBO', 'GAMBOL', 2, 1, 1)", "3"),
        ("levenshtein('GUMBO', 'GAMBOL', 1, 1, 2000000000)", "3"),
        ("levenshtein('żółw', 'żółty')", "2"),
        ("levenshtein_less_equal('extensive', 'exhaustive', 2)", "3"),
        ("levenshtein_less_equal('extensive', 'exhaustive', 4)", "4"),
        ("levenshtein_less_equal('aaa', 'aaaaa', 1073741824, 0, 1073741824, 10)", "11"),
        ("metaphone('GUMBO', 4)", "KM"),
        ("dmetaphone('gumbo')", "KMP"),
        ("dmetaphone_alt('gumbo')", "KMP"),
        ("daitch_mokotoff('Augsburg')", "{054795}"),
        ("daitch_mokotoff('Halberstadt')", "{587943,587433}"),
        ("daitch_mokotoff('Nowy Targ')", "{673950}"),
        ("daitch_mokotoff('Rosochowaciec')", "{945755,945754,945745,945744,944755,944754,944745,944744}"),
        ("daitch_mokotoff('O''Brien')", "{079600}"),
        ("daitch_mokotoff('CJC')", "{550000,540000,545000,450000,400000,440000}"),
        ("daitch_mokotoff('BESST')", "{743000}"),
        ("daitch_mokotoff('HANNMANN')", "{566600}"),
        ("daitch_mokotoff('MCCOYJR')", "{651900,654900,654190,654490,645190,645490,641900,644900}"),
        ("daitch_mokotoff('ACCURSO')", "{059400,054000,054940,054400,045940,045400,049400,044000}"),
        ("daitch_mokotoff('BIERSCHBACH')", "{794575,794574,794750,794740,745750,745740,747500,747400}"),
    ] {
        assert_eq!(one(s, &format!("SELECT {sql}")), expected, "{sql}");
    }
    fails(s, "SELECT levenshtein('GUMBO', 'GAMBOL', 2000000000, 2000000000, 2000000000)", "22003", "levenshtein distance out of range");
    fails(s, "SELECT levenshtein(repeat('a', 256), 'b')", "22023", "255");
    fails(s, "SELECT metaphone('a', 0)", "2200F", "output cannot be empty string");
    assert_eq!(rows(s, "SELECT unnest(daitch_mokotoff('Przemysl'))"), ["794648", "746480"]);
    let mut q = s.query("SELECT levenshtein($1, $2)", &[Value::Text("kot".into()), Value::Text("pies".into())]).unwrap();
    assert_eq!(q.next().unwrap().unwrap()[0], Value::Integer(4));
}

#[test]
fn privileges() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &["CREATE ROLE ala LOGIN", "CREATE ROLE ola LOGIN", "SET ROLE ala"]);
    fails(s, "CREATE EXTENSION fuzzystrmatch", "42501", "permission denied to create extension");
    all(s, &["RESET ROLE", "GRANT CREATE ON DATABASE jadeite TO ala", "SET ROLE ala", "CREATE EXTENSION fuzzystrmatch SCHEMA public"]);
    assert_eq!(one(s, "SELECT soundex('Anne')"), "A500");
    fails(s, "ALTER FUNCTION soundex(text) RENAME TO x", "42501", "owner");
    all(s, &["RESET ROLE", "SET ROLE ola"]);
    for sql in ["DROP EXTENSION fuzzystrmatch", "COMMENT ON EXTENSION fuzzystrmatch IS 'x'", "ALTER EXTENSION fuzzystrmatch UPDATE"] {
        fails(s, sql, "42501", "must be owner of extension fuzzystrmatch");
    }
    // IF NOT EXISTS nie wymaga prawa, gdy rozszerzenie już jest
    run(s, "CREATE EXTENSION IF NOT EXISTS fuzzystrmatch");
    all(s, &["RESET ROLE", "REVOKE EXECUTE ON FUNCTION soundex(text) FROM PUBLIC", "SET ROLE ola"]);
    fails(s, "SELECT soundex('Anne')", "42501", "soundex");
    run(s, "RESET ROLE");
    assert_eq!(one(s, "SELECT rolname FROM pg_extension e JOIN pg_roles r ON r.oid = e.extowner WHERE extname = 'fuzzystrmatch'"), "ala");
    db.check_integrity().unwrap();
    all(s, &["REASSIGN OWNED BY ala TO ola", "DROP OWNED BY ala", "DROP ROLE ala", "CREATE VIEW v AS SELECT levenshtein('a', 'b')"]);
    fails(s, "DROP OWNED BY ola", "2BP01", "v");
    run(s, "DROP OWNED BY ola CASCADE");
    fails(s, "SELECT soundex('Anne')", "42883", "soundex");
    run(s, "DROP ROLE ola");
    db.check_integrity().unwrap();
}

#[test]
fn operators_and_functions_over_an_extension() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE EXTENSION fuzzystrmatch",
        "CREATE OPERATOR <~> (LEFTARG = text, RIGHTARG = text, FUNCTION = levenshtein)",
    ]);
    assert_eq!(one(s, "SELECT 'kot'::text <~> 'koty'::text"), "1");
    fails(s, "DROP EXTENSION fuzzystrmatch", "2BP01", "operator");
    run(s, "CREATE FUNCTION near(a text, b text) RETURNS boolean LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN levenshtein(a, b) < 2; END'");
    assert_eq!(one(s, "SELECT near('kot', 'kos')"), "true");
    db.check_integrity().unwrap();
    run(s, "DROP EXTENSION fuzzystrmatch CASCADE");
    fails(s, "SELECT near('kot', 'kos')", "42883", "levenshtein");
    db.check_integrity().unwrap();
}

#[test]
fn dumps() {
    let db = Db::memory().unwrap();
    let dump = "CREATE EXTENSION IF NOT EXISTS \"uuid-ossp\" WITH SCHEMA public;\n\
        COMMENT ON EXTENSION \"uuid-ossp\" IS 'generate universally unique identifiers (UUIDs)';\n\
        CREATE TABLE public.t (id uuid DEFAULT public.uuid_generate_v4() NOT NULL, a integer);\n\
        INSERT INTO public.t (a) VALUES (1);\n";
    let s = &mut db.session();
    s.import_dump(dump.as_bytes(), ImportOptions::default()).unwrap();
    assert_eq!(one(s, "SELECT count(id) FROM t"), "1");
    db.check_integrity().unwrap();
}

fn fixture() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format31_extensions.jdt")
}

/// Uruchamiane ręcznie, gdy zmienia się format: `cargo test --test extensions write_format31 -- --ignored`.
#[test]
#[ignore = "writes tests/data/format31_extensions.jdt"]
fn write_format31_extensions() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    all(&mut db.session(), &[
        "CREATE SCHEMA ext",
        "CREATE EXTENSION \"uuid-ossp\" SCHEMA ext",
        "CREATE EXTENSION fuzzystrmatch",
        "COMMENT ON EXTENSION fuzzystrmatch IS 'words'",
        "CREATE TABLE t (id int PRIMARY KEY, w text CHECK (levenshtein(w, 'never') > 0), u uuid DEFAULT ext.uuid_generate_v5(ext.uuid_ns_dns(), 'x'))",
        "CREATE INDEX t_m ON t (metaphone(w, 4))",
        "INSERT INTO t (id, w) VALUES (1, 'Smith'), (2, 'Jones')",
    ]);
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format31_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-extensions-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        let s = &mut db.session();
        assert_eq!(one(s, "SELECT id FROM t WHERE metaphone(w, 4) = metaphone('Smyth', 4) AND u = ext.uuid_generate_v5(ext.uuid_ns_dns(), 'x')"), "1");
        assert_eq!(rows(s, "SELECT extname, extnamespace::regnamespace, obj_description(oid, 'pg_extension') FROM pg_extension WHERE extname IN ('uuid-ossp', 'fuzzystrmatch') ORDER BY 1"), [
            "fuzzystrmatch|public|words",
            "uuid-ossp|ext|generate universally unique identifiers (UUIDs)",
        ]);
        fails(s, "INSERT INTO t (id, w) VALUES (3, 'never')", "23514", "check");
        run(s, "DROP EXTENSION fuzzystrmatch CASCADE");
        db.check_integrity().unwrap();
    }
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(&path);
}
