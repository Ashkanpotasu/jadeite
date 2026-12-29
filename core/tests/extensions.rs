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

const LONG: &str = "'SELECT who, what, n FROM sale ORDER BY 1, 2'";

fn sales(s: &mut Session) {
    all(s, &[
        "CREATE EXTENSION tablefunc",
        "CREATE TABLE sale (id int PRIMARY KEY, who text, what text, n int)",
        "INSERT INTO sale VALUES (1, 'Anna', 'jan', 10), (2, 'Anna', 'feb', 20), (3, 'Ewa', 'feb', 5), (4, NULL, 'jan', 7)",
    ]);
}

#[test]
fn crosstab() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    sales(s);
    let by_name = format!("crosstab({LONG}, 'VALUES (''jan''), (''feb'')') AS c(who text, jan int, feb numeric(5,1))");
    assert_eq!(rows(s, &format!("SELECT * FROM {by_name}")), ["Anna|10|20.0", "Ewa|NULL|5.0", "NULL|7|NULL"]);
    assert_eq!(rows(s, &format!("SELECT * FROM crosstab({LONG}) AS c(who text, a int, b int)")), ["Anna|20|10", "Ewa|5|NULL", "NULL|7|NULL"]);
    // lista kolumn jest potrzebna dokładnie tam, gdzie funkcja sama ich nie zna
    fails(s, &format!("SELECT * FROM crosstab({LONG})"), "42601", "column definition list is required");
    fails(s, &format!("SELECT * FROM crosstab2({LONG}) AS c(a text, b text, c text)"), "42601", "column definition list");
    fails(s, &format!("SELECT crosstab({LONG})"), "0A000", "");
    fails(s, &format!("SELECT * FROM crosstab2({LONG})"), "42804", "integer");
    let texts = "'SELECT who, what, n::text FROM sale ORDER BY 1, 2'";
    assert_eq!(rows(s, &format!("SELECT crosstab2({texts})")), ["(Anna,20,10)", "(Ewa,5,)", "(,7,)"]);
    assert_eq!(
        rows(s, &format!("SELECT * FROM ROWS FROM (crosstab({LONG}) AS (who text, a int), generate_series(1, 4))")),
        ["Anna|20|1", "Ewa|5|2", "NULL|7|3", "NULL|NULL|4"]
    );
    // tekst zapytania jako parametr i z innego wiersza
    let sql = "SELECT count(*), sum(a) FROM crosstab($1) AS c(who text, a int)";
    for (n, want) in [(2, "1|10"), (100, "3|32")] {
        let query = format!("SELECT who, what, n FROM sale WHERE id < {n} ORDER BY 1, 2");
        let r = s.query(sql, &[Value::Text(query)]).unwrap().next().unwrap().unwrap();
        assert_eq!(format!("{}|{}", r[0], r[1]), want);
    }
    assert_eq!(
        rows(s, "SELECT x, a FROM generate_series(1, 2) x, crosstab('SELECT who, what, n FROM sale WHERE id = ' || x) AS c(who text, a int)"),
        ["1|10", "2|20"]
    );
    // zapytanie nie może zmieniać danych, a błąd w nim jest błędem całości
    fails(s, "SELECT * FROM crosstab('DELETE FROM sale RETURNING who, what, n') AS c(who text, a int)", "0A000", "");
    fails(s, "SELECT * FROM crosstab('SELECT 1, 2, 1 / 0') AS c(who int, a int)", "22012", "zero");
    assert_eq!(one(s, "SELECT count(*) FROM sale"), "4");
    // widzi zmiany własnej transakcji
    {
        let mut tx = s.begin().unwrap();
        tx.execute("INSERT INTO sale VALUES (5, 'Zofia', 'jan', 1)", &[]).unwrap();
        assert_eq!(tx.query(&format!("SELECT * FROM {by_name}"), &[]).unwrap().count(), 4);
        tx.rollback();
    }
    // widok, tabela z wyniku i funkcja nad `crosstab`
    all(s, &[
        &format!("CREATE VIEW months AS SELECT * FROM {by_name}"),
        &format!("CREATE TABLE copied AS SELECT * FROM {by_name}"),
        &format!("CREATE FUNCTION two() RETURNS SETOF tablefunc_crosstab_2 LANGUAGE sql AS $$ SELECT * FROM crosstab2({texts}) $$"),
    ]);
    assert_eq!(one(s, "SELECT jan, feb FROM months WHERE who = 'Anna'"), "10|20.0");
    assert_eq!(one(s, "SELECT count(*), sum(jan) FROM copied"), "3|17");
    assert_eq!(rows(s, "SELECT category_1 FROM two()"), ["20", "5", "7"]);
    fails(s, "DROP EXTENSION tablefunc", "2BP01", "other objects depend on it");
    db.check_integrity().unwrap();
    run(s, "DROP EXTENSION tablefunc CASCADE");
    fails(s, "SELECT * FROM months", "42P01", "months");
    fails(s, "SELECT * FROM two()", "42883", "two");
    db.check_integrity().unwrap();
}

#[test]
fn trees_and_random_numbers() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE EXTENSION tablefunc",
        "CREATE TABLE \"Unit\" (id int PRIMARY KEY, up int, pos int)",
        "INSERT INTO \"Unit\" SELECT g, nullif(g / 2, 0), -g FROM generate_series(1, 7) g",
    ]);
    let tree = "SELECT * FROM connectby('\"Unit\"', 'id', 'up'";
    assert_eq!(
        rows(s, &format!("{tree}, 'pos', '1', 0, '/') AS t(id int, up int, level int, path text, n int)")),
        ["1|NULL|0|1|1", "3|1|1|1/3|2", "7|3|2|1/3/7|3", "6|3|2|1/3/6|4", "2|1|1|1/2|5", "5|2|2|1/2/5|6", "4|2|2|1/2/4|7"]
    );
    assert_eq!(rows(s, &format!("{tree}, '2', 1) AS t(id int, up int, level int) ORDER BY 1")), ["2|NULL|0", "4|2|1", "5|2|1"]);
    fails(s, &format!("{tree}, '2', 1) AS t(id bigint, up int, level int)"), "42804", "integer");
    run(s, "UPDATE \"Unit\" SET up = 7 WHERE id = 1");
    fails(s, &format!("{tree}, '1', 0) AS t(id int, up int, level int)"), "42P19", "infinite recursion");
    // bardzo głębokie drzewo nie zużywa stosu
    run(s, "CREATE TABLE deep AS SELECT g AS id, g - 1 AS up FROM generate_series(1, 3000) g");
    run(s, "CREATE INDEX ON deep (up)");
    assert_eq!(one(s, "SELECT count(*), max(level) FROM connectby('deep', 'id', 'up', '1', 0) AS t(id int, up int, level int)"), "3000|2999");
    assert_eq!(one(s, "SELECT count(*), abs(avg(x) - 5) < 0.5, stddev(x) BETWEEN 1.7 AND 2.3 FROM normal_rand(5000, 5, 2) x"), "5000|true|true");
    fails(s, "SELECT * FROM normal_rand(-1, 5, 2)", "22023", "cannot be negative");
}

/// Typy i słowniki rozszerzenia należą do niego tak samo jak funkcje.
#[test]
fn members_are_protected() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &["CREATE EXTENSION tablefunc", "CREATE EXTENSION unaccent", "CREATE SCHEMA ext"]);
    for sql in [
        "DROP TYPE tablefunc_crosstab_3",
        "DROP TYPE tablefunc_crosstab_3 CASCADE",
        "DROP TEXT SEARCH DICTIONARY unaccent",
        "DROP TEXT SEARCH DICTIONARY unaccent CASCADE",
        "DROP FUNCTION unaccent(text)",
    ] {
        fails(s, sql, "2BP01", "extension");
    }
    assert_eq!(rows(s, "SELECT extname, d.classid::regclass, count(*) FROM pg_depend d JOIN pg_extension e ON e.oid = refobjid WHERE deptype = 'e' GROUP BY 1, 2 ORDER BY 1, 2::text"), [
        "tablefunc|pg_proc|11",
        "tablefunc|pg_type|3",
        "unaccent|pg_proc|2",
        "unaccent|pg_ts_dict|1",
        "unaccent|pg_ts_template|1",
    ]);
    all(s, &[
        "CREATE TABLE held (id int PRIMARY KEY, v tablefunc_crosstab_2)",
        "INSERT INTO held VALUES (1, ROW('a', 'b', 'c'))",
        "CREATE TEXT SEARCH DICTIONARY own (TEMPLATE = unaccent, RuleList = 'ż zh\nł w\nø')",
        "CREATE TEXT SEARCH CONFIGURATION plain (COPY = simple)",
        "ALTER TEXT SEARCH CONFIGURATION plain ALTER MAPPING FOR word, asciiword WITH own, simple",
        "ALTER EXTENSION tablefunc SET SCHEMA ext",
        "ALTER EXTENSION unaccent SET SCHEMA ext",
    ]);
    assert_eq!(one(s, "SELECT (v).category_1, ext.unaccent('Żółw') FROM held"), "b|Zolw");
    assert_eq!(one(s, "SELECT ext.unaccent('own', 'żłøó'), to_tsvector('plain', 'Żal łąki')"), "zhwó|'wąki':2 'żal':1");
    db.check_integrity().unwrap();
    run(s, "ALTER SCHEMA ext RENAME TO more");
    assert_eq!(one(s, "SELECT more.unaccent('Żółw'), more.unaccent('own', 'ż')"), "Zolw|zh");
    db.check_integrity().unwrap();
    fails(s, "DROP SCHEMA more", "2BP01", "depend");
    fails(s, "DROP EXTENSION unaccent", "2BP01", "own");
    fails(s, "DROP EXTENSION tablefunc", "2BP01", "tablefunc_crosstab_2");
    run(s, "DROP SCHEMA more CASCADE");
    assert_eq!(one(s, "SELECT * FROM held"), "1");
    assert_eq!(one(s, "SELECT count(*) FROM pg_ts_dict WHERE dictname IN ('own', 'unaccent')"), "0");
    db.check_integrity().unwrap();
    // własny typ o tej samej nazwie blokuje rozszerzenie, a nie znika
    run(s, "CREATE TYPE tablefunc_crosstab_4 AS (a int)");
    fails(s, "CREATE EXTENSION tablefunc", "42710", "tablefunc_crosstab_4");
    fails(s, "SELECT normal_rand(1, 1, 1)", "42883", "normal_rand");
    db.check_integrity().unwrap();
}

#[test]
fn accents() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    fails(s, "CREATE TEXT SEARCH DICTIONARY d (TEMPLATE = unaccent, RULES = 'unaccent')", "42704", "unaccent");
    run(s, "CREATE EXTENSION unaccent");
    assert_eq!(one(s, "SELECT unaccent('Zażółć GĘŚLĄ jaźń, Ærøskøbing, Straße ½'), unaccent(NULL)"), "Zazolc GESLA jazn, AEroskobing, Strasse 1/2|NULL".replace("e 1/2", "e  1/2"));
    assert_eq!(one(s, "SELECT ts_lexize('unaccent', 'Hotel'), ts_lexize('unaccent', 'Hôtel')"), "NULL|{Hotel}");
    // słownik pełnego tekstu, który podaje zmienione słowo dalej
    all(s, &[
        "CREATE TEXT SEARCH CONFIGURATION pl (COPY = polish)",
        "ALTER TEXT SEARCH CONFIGURATION pl ALTER MAPPING FOR hword, hword_part, word, asciiword WITH unaccent, simple",
        "CREATE TABLE doc (id int PRIMARY KEY, body text)",
        "CREATE INDEX doc_body ON doc USING gin (to_tsvector('pl', body))",
        "INSERT INTO doc VALUES (1, 'Żółta łódź'), (2, 'zolta trawa'), (3, 'nic')",
    ]);
    assert_eq!(rows(s, "SELECT id FROM doc WHERE to_tsvector('pl', body) @@ to_tsquery('pl', 'żółta') ORDER BY 1"), ["1", "2"]);
    // w indeksie potrzebna jest funkcja IMMUTABLE, jak w PostgreSQL
    fails(s, "CREATE INDEX ON doc (unaccent(body))", "42P17", "IMMUTABLE");
    all(s, &[
        "CREATE FUNCTION f_unaccent(text) RETURNS text LANGUAGE sql IMMUTABLE STRICT AS $$ SELECT public.unaccent('public.unaccent', $1) $$",
        "CREATE INDEX doc_plain ON doc (f_unaccent(lower(body)))",
    ]);
    assert_eq!(one(s, "SELECT id FROM doc WHERE f_unaccent(lower(body)) = 'zolta lodz'"), "1");
    db.check_integrity().unwrap();
    // zmiana reguł buduje indeksy od nowa
    run(s, "ALTER TEXT SEARCH DICTIONARY unaccent (Rules, RuleList = 'ż z\nŻ Z\nó o\nł w')");
    assert_eq!(one(s, "SELECT unaccent('żółtą')"), "zowtą");
    assert_eq!(rows(s, "SELECT id FROM doc WHERE to_tsvector('pl', body) @@ to_tsquery('pl', 'żółta')"), ["1"]);
    assert_eq!(rows(s, "SELECT id FROM doc WHERE f_unaccent(lower(body)) = 'zowta wodź'"), ["1"]);
    assert!(rows(s, "EXPLAIN SELECT id FROM doc WHERE f_unaccent(lower(body)) = 'zowta wodź'").join(" ").contains("doc_plain"));
    run(s, "CREATE TEXT SEARCH DICTIONARY german (TEMPLATE = unaccent, RuleList = 'ä ae, ö oe, ü ue, ß ss')");
    assert_eq!(one(s, "SELECT unaccent('german', 'Müßig')"), "Muessig");
    db.check_integrity().unwrap();
    fails(s, "ALTER TEXT SEARCH DICTIONARY unaccent (nope = 'x')", "22023", "unrecognized Unaccent parameter");
    fails(s, "CREATE TEXT SEARCH DICTIONARY d (TEMPLATE = unaccent)", "22023", "missing Rules parameter");
}

#[test]
fn dumps() {
    let db = Db::memory().unwrap();
    let dump = "CREATE EXTENSION IF NOT EXISTS \"uuid-ossp\" WITH SCHEMA public;\n\
        COMMENT ON EXTENSION \"uuid-ossp\" IS 'generate universally unique identifiers (UUIDs)';\n\
        CREATE EXTENSION IF NOT EXISTS unaccent WITH SCHEMA public;\n\
        CREATE EXTENSION IF NOT EXISTS tablefunc WITH SCHEMA public;\n\
        CREATE TABLE public.t (id uuid DEFAULT public.uuid_generate_v4() NOT NULL, a integer);\n\
        INSERT INTO public.t (a) VALUES (1);\n";
    let s = &mut db.session();
    s.import_dump(dump.as_bytes(), ImportOptions::default()).unwrap();
    assert_eq!(one(s, "SELECT count(id) FROM t"), "1");
    db.check_integrity().unwrap();
}

/// `citext` ma dawać to samo co mała kopia tekstu w zwykłej kolumnie, każdą drogą odczytu i po każdej zmianie.
#[test]
fn citext_matches_lowered_text() {
    let env = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let rounds = env("JADEITE_CITEXT_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 60 } else { 600 });
    let mut state = env("JADEITE_CITEXT_SEED").unwrap_or(1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE EXTENSION citext",
        "CREATE TABLE k (c citext PRIMARY KEY, l text)",
        "CREATE TABLE t (id int PRIMARY KEY, c citext, l text, a citext[], al text[], f citext REFERENCES k ON UPDATE CASCADE ON DELETE SET NULL)",
        "CREATE INDEX t_c ON t (c)",
        "CREATE INDEX t_cd ON t (c DESC, id)",
        "CREATE INDEX t_a ON t USING gin (a)",
        "CREATE INDEX t_f ON t (f)",
    ]);
    let letters = ["a", "A", "b", "B", "ż", "Ż", "Σ", "σ", "ς", "z", " ", "_", "%"];
    let mut word = move || (0..next(4)).map(|_| letters[next(letters.len())]).collect::<String>();
    let mut other = 7u64;
    let mut pick = move |n: usize| {
        other = other.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
        (other >> 33) as usize % n
    };
    let low = |w: &str| w.chars().flat_map(char::to_lowercase).collect::<String>();
    for round in 0..rounds {
        let (x, y, id) = (word(), word(), pick(60));
        let write = match pick(6) {
            0 | 1 => format!("INSERT INTO t VALUES ({id}, '{x}', '{}', ARRAY['{x}', '{y}']::citext[], ARRAY['{}', '{}']) ON CONFLICT (id) DO UPDATE SET c = excluded.c, l = excluded.l", low(&x), low(&x), low(&y)),
            2 => format!("UPDATE t SET c = '{x}', l = '{}' WHERE c = '{y}'", low(&x)),
            3 => format!("DELETE FROM t WHERE c < '{x}' AND id > {id}"),
            4 => format!("INSERT INTO k VALUES ('{x}', '{}') ON CONFLICT (c) DO UPDATE SET c = excluded.c", low(&x)),
            _ => format!("UPDATE t SET f = (SELECT c FROM k WHERE c = '{x}') WHERE id = {id}"),
        };
        run(s, &write);
        if pick(9) == 0 {
            // zmiana samej wielkości liter i usunięcie wskazywanego wiersza
            run(s, &format!("UPDATE k SET c = upper(c) WHERE c = '{y}' AND upper(c)::citext = c"));
            run(s, &format!("DELETE FROM k WHERE c = '{x}'"));
        }
        let op = ["=", "<>", "<", "<=", ">", ">="][pick(6)];
        let (lx, ly) = (low(&x), low(&y));
        for (ours, plain) in [
            (format!("c {op} '{x}'"), format!("l {op} '{lx}'")),
            (format!("c IN ('{x}', '{y}')"), format!("l IN ('{lx}', '{ly}')")),
            (format!("c BETWEEN '{x}' AND '{y}'"), format!("l BETWEEN '{lx}' AND '{ly}'")),
            (format!("a @> ARRAY['{x}']::citext[]"), format!("al @> ARRAY['{lx}']")),
            (format!("a && ARRAY['{x}', '{y}']::citext[]"), format!("al && ARRAY['{lx}', '{ly}']")),
            (format!("a <@ ARRAY['{x}', '{y}']::citext[]"), format!("al <@ ARRAY['{lx}', '{ly}']")),
            (format!("a = ARRAY['{x}', '{y}']::citext[]"), format!("al = ARRAY['{lx}', '{ly}']")),
            (format!("'{x}' = ANY (a)"), format!("'{lx}' = ANY (al)")),
        ] {
            for tail in ["ORDER BY id", "ORDER BY {}, id", "ORDER BY {} DESC, id LIMIT 5"] {
                let q = |cond: &str, col: &str| format!("SELECT id FROM t WHERE {cond} {}", tail.replace("{}", col));
                assert_eq!(rows(s, &q(&ours, "c")), rows(s, &q(&plain, "l")), "round {round}: {ours}");
            }
        }
        if round % 20 == 0 {
            let same = |s: &mut Session, ours: &str, plain: &str| assert_eq!(rows(s, ours), rows(s, plain), "round {round}: {ours}");
            same(s, "SELECT min(l), count(*) FROM t GROUP BY c ORDER BY c", "SELECT l, count(*) FROM t GROUP BY l ORDER BY l");
            same(s, "SELECT count(DISTINCT c), lower(min(c)), lower(max(c)) FROM t", "SELECT count(DISTINCT l), min(l), max(l) FROM t");
            same(s, "SELECT x.id, y.id FROM t x JOIN t y ON x.c = y.c ORDER BY 1, 2", "SELECT x.id, y.id FROM t x JOIN t y ON x.l = y.l ORDER BY 1, 2");
            same(s, "SELECT id, rank() OVER (ORDER BY c) FROM t ORDER BY id", "SELECT id, rank() OVER (ORDER BY l) FROM t ORDER BY id");
            assert_eq!(one(s, "SELECT count(*) FROM t WHERE f IS NOT NULL AND NOT EXISTS (SELECT 1 FROM k WHERE k.c = t.f)"), "0");
            db.check_integrity().unwrap();
        }
    }
}

#[test]
fn citext_uses_indexes() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE EXTENSION citext",
        "CREATE TABLE t (id int PRIMARY KEY, c citext, a citext[])",
        "INSERT INTO t SELECT g, 'Word' || g, ARRAY['Tag' || g]::citext[] FROM generate_series(1, 3000) g",
        "CREATE UNIQUE INDEX t_c ON t (c)",
        "CREATE INDEX t_a ON t USING gin (a)",
    ]);
    let plan = |s: &mut Session, sql: &str| rows(s, &format!("EXPLAIN {sql}")).join("\n");
    for (sql, index) in [
        ("SELECT id FROM t WHERE c = 'WORD77'", "t_c"),
        ("SELECT id FROM t WHERE c IN ('WORD77', 'word78')", "t_c"),
        ("SELECT id FROM t ORDER BY c LIMIT 3", "t_c"),
        ("SELECT id FROM t WHERE a @> '{TAG77}'", "t_a"),
    ] {
        let p = plan(s, sql);
        assert!(p.contains(index), "{sql}: {p}");
    }
    // tekst obok `citext` rozróżnia wielkość liter, więc ten indeks nic by nie dał
    assert!(!plan(s, "SELECT id FROM t WHERE c = 'Word77'::text").contains("t_c"));
    assert_eq!(rows(s, "SELECT id FROM t WHERE c = 'Word77'::text"), ["77"]);
    // tak samo parametr z typem
    let count = |s: &Session, v: &str| s.query("SELECT id FROM t WHERE c = $1", &[Value::Text(v.into())]).unwrap().count();
    assert_eq!((count(s, "Word77"), count(s, "WORD77")), (1, 0));
    run(s, "UPDATE t SET c = 'WORD5' WHERE id = 5");
    assert_eq!(one(s, "SELECT c FROM t WHERE c = 'word5'"), "WORD5");
}

/// Zapisane wyrażenie znaczy to samo w każdej sesji, także gdy rozszerzenie leży poza jej ścieżką.
#[test]
fn citext_in_another_schema() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE SCHEMA ext",
        "CREATE EXTENSION citext SCHEMA ext",
        "SET search_path = public, ext",
        "CREATE TABLE t (id int PRIMARY KEY, c citext CHECK (replace(c, 'B', 'x') <> 'axc'), plain text CHECK (replace(plain, 'B', 'x') <> 'axc'), r text GENERATED ALWAYS AS (replace(c, 'B', 'x')) STORED)",
        "CREATE INDEX t_r ON t ((split_part(c, 'X', 1)), citext('q' || id))",
        "CREATE VIEW v AS SELECT id, replace(c, 'B', '-') AS r, strpos(c, 'B') AS p, regexp_split_to_table(c, 'B') AS w FROM t",
        "CREATE FUNCTION same(a citext, b citext) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT a = b'",
        "RESET search_path",
        "INSERT INTO t VALUES (1, 'abd', 'abc')",
    ]);
    fails(s, "INSERT INTO t VALUES (2, 'abc', '')", "23514", "t_c_check");
    fails(s, "INSERT INTO t VALUES (2, '', 'aBc')", "23514", "t_plain_check");
    fails(s, "SELECT 'a'::citext", "42704", "citext");
    let expected = ["1|a-d|2|a", "1|a-d|2|d"];
    assert_eq!(rows(s, "SELECT * FROM v ORDER BY w"), expected);
    assert_eq!(one(s, "SELECT r, same('A', 'a') FROM t"), "axd|true");
    for to in ["public", "ext"] {
        run(s, &format!("ALTER EXTENSION citext SET SCHEMA {to}"));
        assert_eq!(rows(s, "SELECT * FROM v ORDER BY w"), expected);
        run(s, &format!("UPDATE t SET c = 'aBd' WHERE replace(c, 'B', 'x') = 'axd' AND c = 'ABD'::{to}.citext"));
        fails(s, "UPDATE t SET c = 'aBc'", "23514", "t_c_check");
        db.check_integrity().unwrap();
    }
    run(s, "ALTER SCHEMA ext RENAME TO other");
    assert_eq!(rows(s, "SELECT * FROM v ORDER BY w"), expected);
    fails(s, "DROP EXTENSION citext", "2BP01", "other objects depend");
    fails(s, "DROP SCHEMA other", "2BP01", "depend");
    run(s, "DROP SCHEMA other CASCADE");
    assert_eq!(one(s, "SELECT * FROM t"), "1|abc");
    db.check_integrity().unwrap();
}

/// Wszystko, co porównuje, układa albo haszuje wartości kolumny, ma pomijać wielkość liter.
#[test]
fn citext_everywhere() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE EXTENSION citext",
        // partycje
        "CREATE TABLE h (c citext, n int, PRIMARY KEY (c, n)) PARTITION BY HASH (c)",
        "CREATE TABLE h0 PARTITION OF h FOR VALUES WITH (MODULUS 2, REMAINDER 0)",
        "CREATE TABLE h1 PARTITION OF h FOR VALUES WITH (MODULUS 2, REMAINDER 1)",
        "INSERT INTO h SELECT CASE n WHEN 1 THEN 'Word' || g ELSE 'wORD' || g END, n FROM generate_series(1, 20) g, generate_series(1, 2) n",
        "CREATE TABLE l (c citext) PARTITION BY LIST (c)",
        "CREATE TABLE l1 PARTITION OF l FOR VALUES IN ('Yes')",
        "CREATE TABLE l2 PARTITION OF l FOR VALUES IN ('no')",
        "INSERT INTO l VALUES ('YES'), ('No')",
        "CREATE TABLE r (c citext) PARTITION BY RANGE (c)",
        "CREATE TABLE r1 PARTITION OF r FOR VALUES FROM ('A') TO ('m')",
        "CREATE TABLE r2 PARTITION OF r FOR VALUES FROM ('M') TO (MAXVALUE)",
        "INSERT INTO r VALUES ('b'), ('B'), ('M'), ('z')",
    ]);
    assert_eq!(one(s, "SELECT count(*), count(DISTINCT tableoid) FROM h WHERE c = 'WORD7'"), "2|1");
    assert_eq!(rows(s, "SELECT tableoid::regclass, c FROM l ORDER BY c"), ["l2|No", "l1|YES"]);
    assert_eq!(rows(s, "SELECT tableoid::regclass, count(*) FROM r GROUP BY 1 ORDER BY 2, 1"), ["r1|2", "r2|2"]);
    fails(s, "CREATE TABLE l3 PARTITION OF l FOR VALUES IN ('NO')", "42P17", "overlap");
    // ograniczenia
    all(s, &[
        "CREATE TABLE u (id int, c citext UNIQUE DEFERRABLE, n citext, UNIQUE NULLS NOT DISTINCT (n))",
        "INSERT INTO u VALUES (1, 'a', 'x'), (2, 'b', NULL)",
        "UPDATE u SET c = CASE id WHEN 1 THEN 'B' ELSE 'A' END",
    ]);
    // PostgreSQL też nie ma klasy `gist` dla tego typu
    fails(s, "CREATE TABLE e (c citext, d int4range, EXCLUDE USING gist (c WITH =, d WITH &&))", "42704", "gist");
    fails(s, "INSERT INTO u VALUES (3, 'a', 'y')", "23505", "u_c_key");
    fails(s, "INSERT INTO u VALUES (3, 'c', 'X')", "23505", "u_n_key");
    // zapis
    run(s, "MERGE INTO u USING (VALUES ('A'::citext, 7), ('q', 8)) v(c, id) ON u.c = v.c WHEN MATCHED THEN UPDATE SET id = v.id WHEN NOT MATCHED THEN INSERT VALUES (v.id, v.c, 'new')");
    run(s, "UPDATE u SET id = u.id + 100 FROM (VALUES ('Q'::citext)) v(c) WHERE u.c = v.c");
    assert_eq!(rows(s, "SELECT id, c FROM u ORDER BY c"), ["7|A", "1|B", "108|q"]);
    // kolumna wirtualna nie liczy funkcji rozszerzenia (ani po cichu wersji dla tekstu)
    for e in ["replace(c, 'A', 'x')", "lower(c)", "c = 'A'", "t || c", "t = 'A'::citext", "t::citext = t"] {
        let sql = format!("CREATE TABLE w (c citext, t text, v text GENERATED ALWAYS AS (({e})::text) VIRTUAL)");
        fails(s, &sql, "0A000", "generation expression uses user-defined type");
    }
    fails(s, "CREATE TABLE w (t text, v citext GENERATED ALWAYS AS (t) VIRTUAL)", "0A000", "cannot have a user-defined type");
    // kursor, przygotowana instrukcja, PL/pgSQL
    all(s, &["PREPARE p(citext) AS SELECT id FROM u WHERE c = $1", "CREATE FUNCTION f(a citext, b text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE v citext := b; BEGIN IF a = v THEN RETURN 'same'; END IF; RETURN 'other'; END $$"]);
    assert_eq!(one(s, "EXECUTE p('Q')"), "108");
    assert_eq!(one(s, "SELECT f('Abc', 'aBC'), f('Abc', 'aB')"), "same|other");
    db.check_integrity().unwrap();
}

/// Typ użytkownika o tej nazwie działa jak dotąd i nie pozwala włączyć rozszerzenia obok.
#[test]
fn citext_of_the_user() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &["CREATE DOMAIN citext AS text COLLATE \"und-x-icu\"", "CREATE TABLE t (c citext)", "INSERT INTO t VALUES ('a')"]);
    fails(s, "CREATE EXTENSION citext", "42710", "already exists");
    assert_eq!(one(s, "SELECT count(*) FROM t WHERE c = 'A'"), "0");
    all(s, &["CREATE SCHEMA ext", "CREATE EXTENSION citext SCHEMA ext"]);
    assert_eq!(one(s, "SELECT 'a'::citext = 'A', 'a'::ext.citext = 'A'"), "false|true");
    fails(s, "ALTER EXTENSION citext SET SCHEMA public", "42710", "already exists");
    fails(s, "COMMENT ON TYPE ext.nope IS 'x'", "42704", "nope");
    run(s, "COMMENT ON TYPE ext.citext IS 'mine'");
    assert_eq!(one(s, "SELECT obj_description('ext.citext'::regtype, 'pg_type')"), "mine");
    fails(s, "CREATE TABLE x (c ext.citext COLLATE \"und-x-icu\")", "0A000", "citext");
    // sortowanie po bajtach nic nie zmienia: porównuje małe litery
    all(s, &["CREATE TABLE x (c ext.citext COLLATE \"C\" UNIQUE)", "CREATE INDEX ON x (c COLLATE \"C\")", "INSERT INTO x VALUES ('a')"]);
    assert_eq!(one(s, "SELECT count(*) FROM x WHERE c COLLATE \"C\" = 'A'"), "1");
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
        "CREATE EXTENSION tablefunc SCHEMA ext",
        "CREATE EXTENSION unaccent SCHEMA ext",
        "CREATE EXTENSION pgcrypto SCHEMA ext",
        "CREATE TABLE secret (id int PRIMARY KEY, w text, h bytea GENERATED ALWAYS AS (ext.digest(w, 'sha256')) STORED)",
        "CREATE INDEX secret_h ON secret (ext.hmac(w, 'key', 'sha1'))",
        "CREATE VIEW headers AS SELECT key, value FROM ext.pgp_armor_headers(ext.armor('x', '{a}', '{b}'))",
        "INSERT INTO secret VALUES (1, 'abc'), (2, 'def')",
        "CREATE TEXT SEARCH DICTIONARY few (TEMPLATE = ext.unaccent, RuleList = 'ł l')",
        "CREATE TABLE held (id int PRIMARY KEY, v ext.tablefunc_crosstab_2)",
        "INSERT INTO held VALUES (1, ROW('a', 'b', 'c'))",
        "CREATE EXTENSION citext SCHEMA ext",
        "CREATE TABLE people (nick ext.citext PRIMARY KEY, tags ext.citext[], r text GENERATED ALWAYS AS (replace(nick, 'A', 'x')) STORED)",
        "CREATE INDEX people_t ON people USING gin (tags)",
        "INSERT INTO people VALUES ('Ala', '{Kot,Pies}'), ('ola', '{KOT}')",
        "CREATE EXTENSION pg_trgm SCHEMA ext",
        "CREATE TABLE near (id int PRIMARY KEY, w text CHECK (w OPERATOR(ext.<->) 'never' > 0), n int)",
        "CREATE INDEX near_w ON near USING gin (w gin_trgm_ops, n)",
        "INSERT INTO near SELECT g, 'word ' || g, g FROM generate_series(1, 300) g",
        "CREATE VIEW like_word AS SELECT id FROM near WHERE w OPERATOR(ext.%) '77'",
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
        assert_eq!(one(s, "SELECT (v).category_2, ext.unaccent('Łoś'), ext.unaccent('few', 'łoś') FROM held"), "c|Los|loś");
        assert_eq!(one(s, "SELECT * FROM ext.crosstab('SELECT 1, 2, 3') AS c(a int, b int)"), "1|3");
        assert_eq!(one(s, "SELECT id, h = sha256('abc') FROM secret WHERE ext.hmac(w, 'key', 'sha1') = ext.hmac('abc', 'key', 'sha1')"), "1|true");
        assert_eq!(one(s, "SELECT * FROM headers"), "a|b");
        assert_eq!(rows(s, "SELECT nick, r FROM people WHERE nick >= 'ALA' AND tags @> '{kOt}' ORDER BY nick"), ["Ala|xlx", "ola|olx"]);
        assert_eq!(rows(s, "SELECT id FROM near WHERE w LIKE '%d 77%'"), ["77"]);
        assert!(rows(s, "EXPLAIN SELECT id FROM near WHERE w LIKE '%d 77%'").concat().contains("Bitmap Index Scan using near_w"));
        assert_eq!(rows(s, "SELECT id FROM like_word"), ["77"]);
        fails(s, "INSERT INTO near VALUES (0, 'Never')", "23514", "near_w_check");
        fails(s, "INSERT INTO people VALUES ('OLA')", "23505", "people");
        fails(s, "INSERT INTO t (id, w) VALUES (3, 'never')", "23514", "check");
        run(s, "DROP EXTENSION fuzzystrmatch CASCADE");
        db.check_integrity().unwrap();
    }
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn normal_rand_row_limit() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    run(s, "CREATE EXTENSION tablefunc");
    fails(s, "SELECT count(*) FROM normal_rand(2147483647, 0, 1)", "54000", "normal_rand row count exceeds limit");
}

#[test]
fn extension_index_opclasses_exist_in_pg_opclass() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    for ext in ["citext", "hstore", "ltree", "pg_trgm"] {
        run(s, &format!("CREATE EXTENSION {ext}"));
    }
    run(s, "CREATE TABLE ext_ix (id int PRIMARY KEY, c citext, h hstore, p ltree, pa ltree[], t text)");
    run(s, "CREATE INDEX ON ext_ix (c)");
    run(s, "CREATE INDEX ON ext_ix (h)");
    run(s, "CREATE INDEX ON ext_ix USING gin (h)");
    run(s, "CREATE INDEX ON ext_ix (p)");
    run(s, "CREATE INDEX ON ext_ix USING gist (p)");
    run(s, "CREATE INDEX ON ext_ix USING gist (pa)");
    run(s, "CREATE INDEX ON ext_ix USING gin (t gin_trgm_ops)");
    let bad = rows(
        s,
        "SELECT indexrelid FROM pg_index WHERE EXISTS (SELECT 1 FROM unnest(indclass) c WHERE c NOT IN (SELECT oid FROM pg_opclass))",
    );
    assert!(bad.is_empty(), "missing pg_opclass entries for extension indexes: {bad:?}");
}
