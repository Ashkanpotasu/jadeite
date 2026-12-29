//! Wiele schematów, `search_path`, `ALTER ... SET SCHEMA`, `ALTER SCHEMA ... RENAME TO`, `DROP SCHEMA`,
//! `REINDEX SCHEMA`, zależności między schematami, blokady wierszy i zgodność formatów 24/25.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::{Db, Error, Value};

fn temp(name: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("jadeite-schemas-{}-{name}-{n}.jdt", std::process::id()))
}

struct TempDb {
    path: PathBuf,
    db: Option<Db>,
}

impl TempDb {
    fn new(name: &str) -> TempDb {
        let path = temp(name);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let db = Db::open(&path).unwrap();
        TempDb { path, db: Some(db) }
    }

    fn db(&self) -> &Db {
        self.db.as_ref().unwrap()
    }

    fn reopen(&mut self) {
        self.db = None;
        self.db = Some(Db::open(&self.path).unwrap());
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        self.db = None;
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(format!("{}-wal", self.path.display()));
    }
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    db.query(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .map(|r| {
            r.unwrap()
                .into_values()
                .iter()
                .map(|v| if matches!(v, Value::Null) { "NULL".to_string() } else { v.to_string() })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

fn rows_s(s: &jadeite::Session<'_>, sql: &str) -> Vec<String> {
    s.query(sql, &[])
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .map(|r| {
            r.unwrap()
                .into_values()
                .iter()
                .map(|v| if matches!(v, Value::Null) { "NULL".to_string() } else { v.to_string() })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

fn one(s: &jadeite::Session<'_>, sql: &str) -> String {
    rows_s(s, sql).join("; ")
}

fn code(res: Result<u64, Error>) -> &'static str {
    match res {
        Err(Error::Sql(e)) => e.code,
        other => panic!("expected SQL error, got {other:?}"),
    }
}

fn qcode(s: &jadeite::Session<'_>, sql: &str) -> &'static str {
    match s.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()) {
        Err(Error::Sql(e)) => e.code,
        other => panic!("{sql}: expected SQL error, got {other:?}"),
    }
}

#[test]
fn create_drop_and_reserved_schemas() {
    let t = TempDb::new("create-drop");
    let db = t.db();

    db.execute("CREATE SCHEMA app", &[]).unwrap();
    db.execute("CREATE SCHEMA IF NOT EXISTS app", &[]).unwrap();
    assert_eq!(code(db.execute("CREATE SCHEMA app", &[])), "42P06");
    db.execute("CREATE SCHEMA \"My Schema\"", &[]).unwrap();

    // nazwy zastrzeżone
    assert_eq!(code(db.execute("CREATE SCHEMA pg_custom", &[])), "42939");
    assert_eq!(code(db.execute("CREATE SCHEMA information_schema", &[])), "42P06");
    db.execute("CREATE SCHEMA IF NOT EXISTS information_schema", &[]).unwrap();
    assert_eq!(code(db.execute("DROP SCHEMA pg_catalog", &[])), "2BP01");
    assert_eq!(code(db.execute("DROP SCHEMA information_schema", &[])), "2BP01");
    assert_eq!(code(db.execute("ALTER SCHEMA information_schema RENAME TO x", &[])), "42501");

    // nieistniejący schemat
    assert_eq!(code(db.execute("DROP SCHEMA missing", &[])), "3F000");
    db.execute("DROP SCHEMA IF EXISTS missing", &[]).unwrap();

    // RESTRICT vs CASCADE
    db.execute("CREATE TABLE app.t (id INT PRIMARY KEY)", &[]).unwrap();
    db.execute("CREATE VIEW app.v AS SELECT id FROM app.t", &[]).unwrap();
    db.execute("CREATE SEQUENCE app.seq START 10", &[]).unwrap();
    db.execute("CREATE FUNCTION app.f() RETURNS INT LANGUAGE sql AS 'SELECT 1'", &[]).unwrap();
    db.execute("CREATE COLLATION app.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)", &[]).unwrap();
    assert_eq!(code(db.execute("DROP SCHEMA app", &[])), "2BP01");
    assert_eq!(code(db.execute("DROP SCHEMA app RESTRICT", &[])), "2BP01");
    db.execute("DROP SCHEMA app CASCADE", &[]).unwrap();
    assert_eq!(
        rows(db, "SELECT schema_name FROM information_schema.schemata ORDER BY 1"),
        ["My Schema", "information_schema", "public"]
    );

    // DROP SCHEMA public i ponowne utworzenie public
    db.execute("CREATE TABLE public.p (id INT PRIMARY KEY)", &[]).unwrap();
    assert_eq!(code(db.execute("DROP SCHEMA public", &[])), "2BP01");
    db.execute("DROP SCHEMA public CASCADE", &[]).unwrap();
    assert_eq!(rows(db, "SELECT schema_name FROM information_schema.schemata ORDER BY 1"), ["My Schema", "information_schema"]);
    assert_eq!(rows(db, "SELECT current_schema()"), ["NULL"]);
    assert_eq!(code(db.execute("CREATE TABLE stray (id INT)", &[])), "3F000");
    db.execute("CREATE SCHEMA public", &[]).unwrap();
    db.execute("CREATE TABLE public.p (id INT PRIMARY KEY)", &[]).unwrap();
    assert_eq!(rows(db, "SELECT current_schema()"), ["public"]);

    db.check_integrity().unwrap();
}

#[test]
fn search_path_transactions_savepoints_and_caching() {
    let t = TempDb::new("search-path");
    let db = t.db();
    db.execute("CREATE SCHEMA s1", &[]).unwrap();
    db.execute("CREATE SCHEMA s2", &[]).unwrap();
    db.execute("CREATE SCHEMA \"Sp, Case\"", &[]).unwrap();
    db.execute("CREATE TABLE public.t (id INT PRIMARY KEY, v TEXT)", &[]).unwrap();
    db.execute("CREATE TABLE s1.t (id INT PRIMARY KEY, v TEXT)", &[]).unwrap();
    db.execute("CREATE TABLE s2.t (id INT PRIMARY KEY, v TEXT)", &[]).unwrap();
    db.execute("CREATE TABLE \"Sp, Case\".t (id INT PRIMARY KEY, v TEXT)", &[]).unwrap();
    db.execute("INSERT INTO public.t VALUES (1, 'public')", &[]).unwrap();
    db.execute("INSERT INTO s1.t VALUES (1, 's1')", &[]).unwrap();
    db.execute("INSERT INTO s2.t VALUES (1, 's2')", &[]).unwrap();
    db.execute("INSERT INTO \"Sp, Case\".t VALUES (1, 'sp')", &[]).unwrap();

    let s = db.session();
    assert_eq!(one(&s, "SHOW search_path"), "\"$user\", public");
    assert_eq!(one(&s, "SELECT current_schema()"), "public");
    assert_eq!(one(&s, "SELECT current_schemas(false)"), "{public}");
    assert_eq!(one(&s, "SELECT current_schemas(true)"), "{pg_catalog,public}");
    assert_eq!(one(&s, "SELECT current_schemas(NULL)"), "NULL");

    // ten sam tekst zapytania pod różnymi search_path nie może mieszać planów z cache
    assert_eq!(one(&s, "SELECT v FROM t WHERE id = 1"), "public");
    s.execute("SET search_path = s1, s2", &[]).unwrap();
    assert_eq!(one(&s, "SELECT current_schema()"), "s1");
    assert_eq!(one(&s, "SELECT current_schemas(false)"), "{s1,s2}");
    assert_eq!(one(&s, "SELECT v FROM t WHERE id = 1"), "s1");
    // pojedynczy literał w apostrofach to jedna nazwa schematu (jak w PostgreSQL 19: "s2, s1")
    s.execute("SET search_path = 's2, s1'", &[]).unwrap();
    assert_eq!(one(&s, "SELECT current_schema()"), "NULL");
    s.execute("SET search_path = 's2', 's1'", &[]).unwrap();
    assert_eq!(one(&s, "SELECT v FROM t WHERE id = 1"), "s2");
    s.execute("SET search_path = 's1', 'Sp, Case'", &[]).unwrap();
    assert_eq!(one(&s, "SHOW search_path"), "s1, \"Sp, Case\"");
    s.execute("SET search_path = \"Sp, Case\", public", &[]).unwrap();
    assert_eq!(one(&s, "SELECT v FROM t WHERE id = 1"), "sp");

    // UPDATE/DELETE/MERGE pod niedomyślnym search_path
    s.execute("UPDATE t SET v = 'sp2' WHERE id = 1", &[]).unwrap();
    assert_eq!(one(&s, "SELECT v FROM \"Sp, Case\".t"), "sp2");
    assert_eq!(one(&s, "SELECT v FROM s1.t"), "s1");
    s.execute("MERGE INTO t USING (VALUES (1, 'sp3')) AS src(id, v) ON t.id = src.id WHEN MATCHED THEN UPDATE SET v = src.v", &[]).unwrap();
    assert_eq!(one(&s, "SELECT v FROM \"Sp, Case\".t"), "sp3");
    s.execute("DELETE FROM t WHERE id = 1", &[]).unwrap();
    assert_eq!(one(&s, "SELECT count(*) FROM \"Sp, Case\".t"), "0");
    assert_eq!(one(&s, "SELECT count(*) FROM s1.t"), "1");

    // SET SCHEMA 'x' oraz pusta/nieistniejąca ścieżka
    s.execute("SET SCHEMA 's1'", &[]).unwrap();
    assert_eq!(one(&s, "SELECT current_schema()"), "s1");
    s.execute("SET search_path = nope, s2", &[]).unwrap();
    assert_eq!(one(&s, "SELECT current_schema()"), "s2");
    assert_eq!(one(&s, "SELECT current_schemas(false)"), "{s2}");
    s.execute("SET search_path = ''", &[]).unwrap();
    assert_eq!(one(&s, "SELECT current_schema()"), "NULL");
    assert_eq!(one(&s, "SELECT current_schemas(false)"), "{}");
    assert_eq!(qcode(&s, "SELECT * FROM t"), "42P01");
    assert_eq!(code(s.execute("SET search_path = 'a\0b', public", &[])), "22021");

    // information_schema chronione także bez kwalifikacji
    s.execute("SET search_path = information_schema", &[]).unwrap();
    assert_eq!(code(s.execute("DELETE FROM tables", &[])), "42501");

    // RESET / RESET ALL
    s.execute("RESET search_path", &[]).unwrap();
    assert_eq!(one(&s, "SELECT current_schema()"), "public");
    s.execute("SET search_path = s2", &[]).unwrap();
    s.execute("RESET ALL", &[]).unwrap();
    assert_eq!(one(&s, "SELECT current_schema()"), "public");

    // SET LOCAL i SAVEPOINT
    let mut tx = s.begin().unwrap();
    tx.execute("SET LOCAL search_path = s1", &[]).unwrap();
    let v: String = tx.query("SELECT v FROM t", &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    assert_eq!(v, "s1");
    tx.savepoint("sp").unwrap();
    tx.execute("SET search_path = s2", &[]).unwrap();
    let v2: String = tx.query("SELECT v FROM t", &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    assert_eq!(v2, "s2");
    tx.rollback_to("sp").unwrap();
    let v3: String = tx.query("SELECT v FROM t", &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    assert_eq!(v3, "s1");
    tx.commit().unwrap();
    assert_eq!(one(&s, "SELECT current_schema()"), "public");

    // dwie sesje mają niezależny search_path
    let s_other = db.session();
    s.execute("SET search_path = s1", &[]).unwrap();
    assert_eq!(one(&s, "SELECT current_schema()"), "s1");
    assert_eq!(one(&s_other, "SELECT current_schema()"), "public");
    db.check_integrity().unwrap();
}

#[test]
fn shadowing_views_fks_triggers_and_routines_across_schemas() {
    let t = TempDb::new("cross-schema");
    let db = t.db();
    let s = db.session();

    db.execute("CREATE SCHEMA s1", &[]).unwrap();
    db.execute("CREATE SCHEMA s2", &[]).unwrap();
    db.execute("CREATE COLLATION s1.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)", &[]).unwrap();
    db.execute("CREATE COLLATION s2.ci (provider = icu, locale = 'und-u-ks-level1', deterministic = false)", &[]).unwrap();

    // widok przesłania tabelę i odwrotnie w zależności od kolejności w search_path
    db.execute("CREATE VIEW s1.shadow AS SELECT 'view_s1' AS src", &[]).unwrap();
    db.execute("CREATE TABLE s2.shadow (src TEXT)", &[]).unwrap();
    db.execute("INSERT INTO s2.shadow VALUES ('table_s2')", &[]).unwrap();
    s.execute("SET search_path = s1, s2", &[]).unwrap();
    assert_eq!(one(&s, "SELECT src FROM shadow"), "view_s1");
    s.execute("SET search_path = s2, s1", &[]).unwrap();
    assert_eq!(one(&s, "SELECT src FROM shadow"), "table_s2");

    // widok przypina schematy z chwili utworzenia
    db.execute("CREATE TABLE s1.items (id INT PRIMARY KEY, label TEXT)", &[]).unwrap();
    db.execute("CREATE TABLE s2.items (id INT PRIMARY KEY, label TEXT)", &[]).unwrap();
    db.execute("INSERT INTO s1.items VALUES (1, 'from_s1')", &[]).unwrap();
    db.execute("INSERT INTO s2.items VALUES (1, 'from_s2')", &[]).unwrap();
    s.execute("SET search_path = s1", &[]).unwrap();
    s.execute("CREATE VIEW s1.pinned_v AS SELECT label FROM items", &[]).unwrap();
    s.execute("CREATE MATERIALIZED VIEW s1.pinned_mv AS SELECT label FROM items", &[]).unwrap();
    s.execute("SET search_path = s2", &[]).unwrap();
    assert_eq!(one(&s, "SELECT label FROM s1.pinned_v"), "from_s1");
    assert_eq!(one(&s, "SELECT label FROM s1.pinned_mv"), "from_s1");

    // klucze obce między schematami
    db.execute("CREATE TABLE s1.parent (id INT PRIMARY KEY)", &[]).unwrap();
    db.execute("INSERT INTO s1.parent VALUES (1), (2)", &[]).unwrap();
    db.execute("CREATE TABLE s2.child (id INT PRIMARY KEY, pid INT REFERENCES s1.parent(id) ON DELETE CASCADE)", &[]).unwrap();
    db.execute("INSERT INTO s2.child VALUES (10, 1), (20, 2)", &[]).unwrap();
    db.execute("DELETE FROM s1.parent WHERE id = 1", &[]).unwrap();
    assert_eq!(rows(db, "SELECT id FROM s2.child ORDER BY id"), ["20"]);

    // wyzwalacz z funkcją w innym schemacie i TG_TABLE_SCHEMA
    db.execute("CREATE TABLE s1.audit (sch TEXT, tbl TEXT, row_id INT)", &[]).unwrap();
    db.execute(
        "CREATE FUNCTION s1.log_row() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO s1.audit VALUES (TG_TABLE_SCHEMA, TG_TABLE_NAME, NEW.id); RETURN NEW; END $$",
        &[],
    ).unwrap();
    db.execute("CREATE TRIGGER log_child AFTER INSERT ON s2.child FOR EACH ROW EXECUTE FUNCTION s1.log_row()", &[]).unwrap();
    db.execute("INSERT INTO s2.child VALUES (30, 2)", &[]).unwrap();
    assert_eq!(rows(db, "SELECT sch, tbl, row_id FROM s1.audit"), ["s2|child|30"]);

    // sekwencje i funkcje w różnych schematach
    db.execute("CREATE SEQUENCE s1.seq START 10", &[]).unwrap();
    db.execute("CREATE SEQUENCE s2.seq START 200", &[]).unwrap();
    s.execute("SET search_path = s1, s2", &[]).unwrap();
    assert_eq!(one(&s, "SELECT nextval('seq')"), "10");
    s.execute("SET search_path = s2, s1", &[]).unwrap();
    assert_eq!(one(&s, "SELECT nextval('seq')"), "200");

    db.execute("CREATE FUNCTION s1.tag(x TEXT) RETURNS TEXT IMMUTABLE LANGUAGE sql AS 'SELECT ''s1:'' || x'", &[]).unwrap();
    db.execute("CREATE FUNCTION s2.tag(x TEXT) RETURNS TEXT IMMUTABLE LANGUAGE sql AS 'SELECT ''s2:'' || x'", &[]).unwrap();
    assert_eq!(one(&s, "SELECT tag('k'), s1.tag('k'), s2.tag('k')"), "s2:k|s1:k|s2:k");
    assert_eq!(one(&s, "SELECT 'A' = 'a' COLLATE s1.ci"), "true");
    assert_eq!(one(&s, "SELECT 'a' = 'ą' COLLATE s2.ci"), "true");

    // row_of z innego schematu
    db.execute("CREATE FUNCTION s2.first_s1() RETURNS s1.items LANGUAGE sql AS 'SELECT id, label FROM s1.items LIMIT 1'", &[]).unwrap();
    assert_eq!(rows(db, "SELECT id, label FROM s2.first_s1()"), ["1|from_s1"]);

    db.check_integrity().unwrap();
}

#[test]
fn alter_set_schema_and_rename_schema() {
    let mut t = TempDb::new("alter-schema");
    let db = t.db();

    db.execute("CREATE SCHEMA a", &[]).unwrap();
    db.execute("CREATE SCHEMA b", &[]).unwrap();
    db.execute("CREATE TABLE a.parent (id INT PRIMARY KEY, note TEXT)", &[]).unwrap();
    db.execute("CREATE INDEX parent_note_idx ON a.parent (note)", &[]).unwrap();
    db.execute("INSERT INTO a.parent VALUES (1, 'one'), (2, 'two')", &[]).unwrap();
    db.execute("CREATE TABLE b.child (id INT PRIMARY KEY, pid INT REFERENCES a.parent(id))", &[]).unwrap();
    db.execute("INSERT INTO b.child VALUES (10, 1)", &[]).unwrap();
    db.execute("CREATE VIEW a.parent_v AS SELECT id, note FROM a.parent", &[]).unwrap();
    db.execute("CREATE MATERIALIZED VIEW a.parent_mv AS SELECT id, note FROM a.parent", &[]).unwrap();
    db.execute("CREATE SEQUENCE a.seq START 50", &[]).unwrap();
    db.execute("CREATE COLLATION a.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)", &[]).unwrap();
    db.execute("CREATE FUNCTION a.dbl(x INT) RETURNS INT IMMUTABLE LANGUAGE sql AS 'SELECT x * 2'", &[]).unwrap();
    db.execute("CREATE FUNCTION a.pick() RETURNS a.parent LANGUAGE sql AS 'SELECT id, note FROM a.parent ORDER BY id LIMIT 1'", &[]).unwrap();
    db.execute("CREATE PROCEDURE a.add_p(p_id INT, p_note TEXT) LANGUAGE sql AS 'INSERT INTO a.parent VALUES (p_id, p_note)'", &[]).unwrap();

    // kolizja nazwy przy przeniesieniu
    db.execute("CREATE TABLE b.parent (id INT PRIMARY KEY)", &[]).unwrap();
    assert_eq!(code(db.execute("ALTER TABLE a.parent SET SCHEMA b", &[])), "42P07");
    db.execute("DROP TABLE b.parent", &[]).unwrap();

    // przeniesienie obiektów z `a` do `b`
    db.execute("ALTER TABLE a.parent SET SCHEMA b", &[]).unwrap();
    assert_eq!(
        db.query("SELECT id FROM a.parent", &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).err().map(|e| e.sqlstate()),
        Some("42P01")
    );
    assert_eq!(rows(db, "SELECT id, note FROM b.parent ORDER BY id"), ["1|one", "2|two"]);
    assert_eq!(rows(db, "SELECT id, note FROM a.parent_v ORDER BY id"), ["1|one", "2|two"]);
    assert_eq!(rows(db, "SELECT id, note FROM a.parent_mv ORDER BY id"), ["1|one", "2|two"]);
    db.execute("ALTER VIEW a.parent_v SET SCHEMA b", &[]).unwrap();
    db.execute("ALTER MATERIALIZED VIEW a.parent_mv SET SCHEMA b", &[]).unwrap();
    db.execute("ALTER SEQUENCE a.seq SET SCHEMA b", &[]).unwrap();
    db.execute("ALTER COLLATION a.ci SET SCHEMA b", &[]).unwrap();
    db.execute("ALTER FUNCTION a.dbl(INT) SET SCHEMA b", &[]).unwrap();
    db.execute("ALTER PROCEDURE a.add_p(INT, TEXT) SET SCHEMA b", &[]).unwrap();
    db.execute("ALTER TABLE b.parent SET SCHEMA b", &[]).unwrap(); // no-op

    assert_eq!(rows(db, "SELECT nextval('b.seq')"), ["50"]);
    assert_eq!(rows(db, "SELECT b.dbl(21)"), ["42"]);
    assert_eq!(rows(db, "SELECT 'X' = 'x' COLLATE b.ci"), ["true"]);
    // ciało funkcji SQL jest przechowywane jako tekst, więc po przeniesieniu tabeli `a.parent` do `b.parent`
    // stara kwalifikowana referencja daje 42P01 (jak w PostgreSQL)
    assert_eq!(code(db.execute("CALL b.add_p(3, 'three')", &[])), "42P01");
    db.execute("INSERT INTO b.parent VALUES (3, 'three')", &[]).unwrap();
    assert_eq!(rows(db, "SELECT count(*) FROM b.parent_v"), ["3"]);
    db.execute("REFRESH MATERIALIZED VIEW b.parent_mv", &[]).unwrap();
    assert_eq!(rows(db, "SELECT count(*) FROM b.parent_mv"), ["3"]);

    // zmiana nazwy schematu `b` -> `c`
    assert_eq!(code(db.execute("ALTER SCHEMA b RENAME TO a", &[])), "42P06");
    db.execute("ALTER SCHEMA b RENAME TO c", &[]).unwrap();
    assert_eq!(rows(db, "SELECT id, note FROM c.parent_v ORDER BY id"), ["1|one", "2|two", "3|three"]);
    assert_eq!(rows(db, "SELECT id FROM c.child"), ["10"]);
    // typ wyniku `row_of` przeniósł się na `c.parent`, a treść SQL jako tekst nadal wskazuje `a.parent`
    assert_eq!(
        rows(db, "SELECT type_udt_schema, type_udt_name FROM information_schema.routines WHERE routine_schema = 'a' AND routine_name = 'pick'"),
        ["c|parent"]
    );
    assert_eq!(
        db.query("SELECT id, note FROM a.pick()", &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).err().map(|e| e.sqlstate()),
        Some("42P01")
    );
    db.execute("CREATE OR REPLACE FUNCTION a.pick() RETURNS c.parent LANGUAGE sql AS 'SELECT id, note FROM c.parent ORDER BY id LIMIT 1'", &[]).unwrap();
    assert_eq!(rows(db, "SELECT id, note FROM a.pick()"), ["1|one"]);
    assert_eq!(rows(db, "SELECT c.dbl(5)"), ["10"]);
    assert_eq!(rows(db, "SELECT nextval('c.seq')"), ["51"]);
    assert_eq!(rows(db, "SELECT 'X' = 'x' COLLATE c.ci"), ["true"]);
    db.execute("REINDEX SCHEMA c", &[]).unwrap();
    db.check_integrity().unwrap();

    // po ponownym otwarciu wszystko zostaje
    t.reopen();
    let db = t.db();
    db.check_integrity().unwrap();
    assert_eq!(rows(db, "SELECT count(*) FROM c.parent_mv"), ["3"]);
    assert_eq!(rows(db, "SELECT id, note FROM a.pick()"), ["1|one"]);
}

#[test]
fn row_locks_are_isolated_by_schema_table_id() {
    let t = TempDb::new("locks");
    let db = t.db();
    db.execute("CREATE SCHEMA s1", &[]).unwrap();
    db.execute("CREATE SCHEMA s2", &[]).unwrap();
    db.execute("CREATE TABLE s1.items (id INT PRIMARY KEY, v INT)", &[]).unwrap();
    db.execute("CREATE TABLE s2.items (id INT PRIMARY KEY, v INT)", &[]).unwrap();
    db.execute("INSERT INTO s1.items VALUES (1, 10)", &[]).unwrap();
    db.execute("INSERT INTO s2.items VALUES (1, 20)", &[]).unwrap();

    // Dwa połączenia blokują wiersz o tym samym kluczu `id = 1` w `s1.items` i `s2.items` — nie kolidują.
    let h1 = jadeite::__ffi::SessionHandle::default();
    let h2 = jadeite::__ffi::SessionHandle::default();
    let s1 = db.attach(&h1);
    let s2 = db.attach(&h2);
    s1.open_block();
    s2.open_block();
    let r1: Vec<_> = s1.lock_rows("SELECT v FROM s1.items WHERE id = 1 FOR UPDATE", &[]).unwrap().unwrap().map(|r| r.unwrap()).collect();
    assert_eq!(r1.len(), 1);
    // Sprawdź, że ta sama tabela `s1.items` jest zablokowana...
    let blocked = s2.lock_rows("SELECT v FROM s1.items WHERE id = 1 FOR UPDATE NOWAIT", &[]).and_then(|o| o.unwrap().collect::<Result<Vec<_>, _>>());
    assert_eq!(blocked.err().map(|e| e.sqlstate()), Some("55P03"));
    // ...a `s2.items` z tym samym `id = 1` nie koliduje.
    let r2 = s2.lock_rows("SELECT v FROM s2.items WHERE id = 1 FOR UPDATE NOWAIT", &[]).unwrap().unwrap().next().unwrap().unwrap();
    assert_eq!(r2[0], Value::Integer(20));
    s1.close_block(true);
    s2.close_block(true);
}

fn fixture() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format25.jdt")
}

/// Tworzy plik formatu 25 z wieloma schematami (uruchamiać ręcznie: `cargo test -p jadeite --test schemas write_format25_fixture -- --ignored`).
#[test]
#[ignore]
fn write_format25_fixture() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    for sql in [
        "CREATE SCHEMA app",
        "CREATE SCHEMA audit",
        "CREATE COLLATION app.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
        "CREATE SEQUENCE app.item_seq START 10",
        "CREATE TABLE app.item (id INT PRIMARY KEY, name TEXT COLLATE app.ci UNIQUE)",
        "CREATE INDEX item_name_idx ON app.item (name)",
        "INSERT INTO app.item VALUES (1, 'Alpha'), (2, 'Beta')",
        "CREATE TABLE audit.log (id INT PRIMARY KEY, item_id INT REFERENCES app.item(id) ON DELETE CASCADE, msg TEXT)",
        "CREATE FUNCTION audit.on_item() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO audit.log VALUES (NEW.id, NEW.id, TG_TABLE_SCHEMA || '.' || TG_TABLE_NAME); RETURN NEW; END $$",
        "CREATE TRIGGER item_log AFTER INSERT ON app.item FOR EACH ROW EXECUTE FUNCTION audit.on_item()",
        "CREATE FUNCTION app.label(x INT) RETURNS TEXT IMMUTABLE LANGUAGE sql AS 'SELECT ''item-'' || x'",
        "CREATE PROCEDURE app.add_item(p_id INT, p_name TEXT) LANGUAGE sql AS 'INSERT INTO app.item VALUES (p_id, p_name)'",
        "CREATE VIEW app.item_v AS SELECT id, name, app.label(id) AS lbl FROM app.item",
        "CREATE MATERIALIZED VIEW app.item_mv AS SELECT id, name FROM app.item",
        "CALL app.add_item(3, 'Gamma')",
        "REFRESH MATERIALIZED VIEW app.item_mv",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format25_file_opens() {
    let path = temp("format25");
    std::fs::copy(fixture(), &path).unwrap();
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(rows(&db, "SELECT id, name, lbl FROM app.item_v ORDER BY id"), ["1|Alpha|item-1", "2|Beta|item-2", "3|Gamma|item-3"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM app.item_mv"), ["3"]);
    assert_eq!(rows(&db, "SELECT id, msg FROM audit.log"), ["3|app.item"]);
    assert_eq!(rows(&db, "SELECT nextval('app.item_seq')"), ["10"]);
    assert_eq!(rows(&db, "SELECT id FROM app.item WHERE name = 'alpha'"), ["1"]);
    db.execute("DELETE FROM app.item WHERE id = 3", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT count(*) FROM audit.log"), ["0"]);
    db.check_integrity().unwrap();
    drop(db);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

/// Sekwencja używana przed przeniesieniem: jej numer zostaje, a schemat się zmienia, także po rollbacku.
#[test]
fn moved_sequence_is_dropped_and_altered_where_it_is() {
    let db = Db::memory().unwrap();
    let run = |sql: &str| db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let one = |sql: &str| db.query(sql, &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    let left = "SELECT count(*) || COALESCE(min(sequence_schema), '') FROM information_schema.sequences";
    run("CREATE SCHEMA s");
    run("CREATE SEQUENCE seq");
    assert_eq!(one("SELECT nextval('seq')"), "1");
    let mut tx = db.begin().unwrap();
    tx.execute("ALTER SEQUENCE seq SET SCHEMA s", &[]).unwrap();
    assert_eq!(tx.query("SELECT nextval('s.seq')", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "2");
    tx.rollback();
    assert_eq!(one("SELECT nextval('seq')"), "3");
    run("ALTER SEQUENCE seq SET SCHEMA s");
    run("ALTER SEQUENCE s.seq INCREMENT 10");
    assert_eq!((one(left), one("SELECT nextval('s.seq')")), ("1s".into(), "13".into()));
    run("ALTER SCHEMA s RENAME TO z");
    assert_eq!(one("SELECT nextval('z.seq')"), "23");
    run("DROP SEQUENCE z.seq");
    assert_eq!(one(left), "0");
    run("DROP SCHEMA z");
    db.check_integrity().unwrap();
}

/// CHECK, DEFAULT, kolumny generowane, indeksy, WHEN, domeny i parametry funkcji zapisują nazwy tekstem. Po przeniesieniu albo zmianie nazwy
/// tego, czego używają (i ich samych), mają działać jak przedtem, w sesji z dowolną `search_path`.
#[test]
fn stored_expressions_survive_moving_what_they_use() {
    let setup = [
        "CREATE SCHEMA app",
        "CREATE SCHEMA other",
        "CREATE SCHEMA third",
        "SET search_path = app, public",
        "CREATE FUNCTION f(n int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT n * 2'",
        "CREATE FUNCTION suffix(m text) RETURNS text IMMUTABLE LANGUAGE sql AS $$ SELECT m || 'x' $$",
        "CREATE TYPE mood AS ENUM ('a', 'b')",
        "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
        "CREATE SEQUENCE sq",
        "CREATE FUNCTION tr() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'",
    ];
    let uses: [&[&str]; 14] = [
        &["CREATE TABLE t (a INT, CHECK (f(a) > 0))"],
        &["CREATE TABLE t (a INT, b INT DEFAULT f(4))"],
        &["CREATE TABLE t (a INT, b INT GENERATED ALWAYS AS (f(a)) STORED)"],
        &["CREATE TABLE t (a INT)", "CREATE INDEX i ON t (f(a))"],
        &["CREATE TABLE t (a INT)", "CREATE INDEX i ON t (a) WHERE f(a) > 1"],
        &["CREATE TABLE t (a INT)", "CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW WHEN (f(NEW.a) > 1) EXECUTE FUNCTION tr()"],
        &["CREATE TABLE b (a INT)", "CREATE VIEW t AS SELECT * FROM b", "CREATE TRIGGER g BEFORE INSERT ON t FOR EACH STATEMENT WHEN (f(1) > 1) EXECUTE FUNCTION tr()"],
        &["CREATE DOMAIN d AS int CHECK (f(value) > 0)", "CREATE TABLE t (a d)"],
        &["CREATE TABLE t (a INT, m mood DEFAULT 'a'::mood)"],
        &["CREATE TABLE t (a INT, m text DEFAULT 'a', CHECK (m::mood <> 'b'), CHECK (CAST(m AS mood) <> 'b'))"],
        &["CREATE TABLE t (a INT, m text DEFAULT 'a', CHECK (m COLLATE ci <> 'b'))"],
        &["CREATE TABLE t (a INT, m text)", "CREATE INDEX i ON t (suffix(m)) WHERE m COLLATE ci <> 'b'"],
        &["CREATE TABLE t (a INT, n bigint DEFAULT nextval('sq'), s SERIAL)"],
        &["CREATE FUNCTION g(a int DEFAULT f(3)) RETURNS int LANGUAGE sql AS 'SELECT a'", "CREATE TABLE t (a INT)"],
    ];
    let changes = [
        "SELECT 1",
        "ALTER FUNCTION f(int) SET SCHEMA other",
        "ALTER TYPE mood SET SCHEMA other",
        "ALTER TYPE mood RENAME TO mood2",
        "ALTER COLLATION ci SET SCHEMA other",
        "ALTER SEQUENCE sq SET SCHEMA other",
        "ALTER TABLE t SET SCHEMA other",
        "ALTER VIEW t SET SCHEMA other",
        "ALTER DOMAIN d SET SCHEMA other",
        "ALTER DOMAIN d RENAME TO d2",
        "ALTER SCHEMA app RENAME TO app2",
        "ALTER SCHEMA third RENAME TO third2",
    ];
    for used in uses {
        // tabela w schemacie funkcji albo w innym, który jest na ścieżce przed nim
        for home in ["app", "third"] {
            for change in changes {
                let what = format!("{used:?} in {home}, {change}");
                let db = Db::memory().unwrap();
                let s = db.session();
                setup.iter().for_each(|sql| {
                    s.execute(sql, &[]).unwrap();
                });
                if home == "third" {
                    s.execute("SET search_path = third, app, public", &[]).unwrap();
                }
                used.iter().for_each(|sql| {
                    s.execute(sql, &[]).unwrap_or_else(|e| panic!("{what}: {e}"));
                });
                let mut home = home.to_string();
                if change.starts_with("ALTER") {
                    match s.execute(change, &[]) {
                        Ok(_) if change == format!("ALTER SCHEMA {home} RENAME TO {home}2") => home.push('2'),
                        Ok(_) => {}
                        // ten zestaw nie ma domeny albo `t` jest czymś innym
                        Err(e) => assert!(["42704", "42809", "42P01"].contains(&e.sqlstate()), "{what}: {e}"),
                    }
                }
                let moved = db.query("SELECT table_schema FROM information_schema.tables WHERE table_name = 't'", &[]).unwrap().next().unwrap().unwrap();
                for path in ["\"$user\", public", "third, app, public", "other"] {
                    let s = db.session();
                    s.execute(&format!("SET search_path = {path}"), &[]).unwrap();
                    s.execute(&format!("INSERT INTO {}.t (a) VALUES (2)", moved[0]), &[]).unwrap_or_else(|e| panic!("{what}, path {path}: {e}"));
                    if used[0].contains("FUNCTION g(") {
                        let row = s.query(&format!("SELECT {home}.g()"), &[]).and_then(|mut r| r.next().unwrap()).unwrap_or_else(|e| panic!("{what}, path {path}: {e}"));
                        assert_eq!(row[0], Value::Integer(6), "{what}");
                    }
                }
                db.check_integrity().unwrap_or_else(|e| panic!("{what}: {e}"));
            }
        }
    }
}

/// Zapisana nazwa znaczy to samo co w chwili tworzenia, choć później pojawi się funkcja, która by ją przesłoniła.
#[test]
fn stored_names_are_not_taken_over() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let run = |sql: &str| {
        s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    };
    let code = |sql: &str| s.execute(sql, &[]).unwrap_err().sqlstate().to_string();
    let one = |sql: &str| s.query(sql, &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    for sql in [
        "CREATE SCHEMA app",
        "CREATE SCHEMA lib",
        "CREATE FUNCTION f(n int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT 1'",
        "CREATE FUNCTION lib.g(n int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT 2'",
        "SET search_path = app, lib, public",
        "CREATE TABLE t (a INT, b INT DEFAULT f(0), c INT DEFAULT g(0), d TEXT DEFAULT lower('X'))",
        "CREATE INDEX i ON t (g(a))",
        "CREATE FUNCTION f(n int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT 10'",
        "CREATE FUNCTION g(n int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT 20'",
        "INSERT INTO t (a) VALUES (1)",
    ] {
        run(sql);
    }
    assert_eq!(one("SELECT b || ',' || c || ',' || d FROM t"), "1,2,x");
    assert_eq!(
        one("SELECT string_agg(column_default, ' ' ORDER BY column_name) FROM information_schema.columns WHERE table_name = 't'"),
        "public.f(0) lib.g(0) lower('X')"
    );
    // zależności widać mimo dopisanego schematu
    assert_eq!(code("DROP FUNCTION lib.g(int)"), "2BP01");
    assert_eq!(code("DROP FUNCTION public.f(int)"), "2BP01");
    run("DROP FUNCTION app.g(int)");
    // nazwa nie mówi, który z wariantów trzeba by poprawić; nieużywany wariant wolno przenieść
    run("CREATE FUNCTION lib.g(a text, b text) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT 3'");
    assert_eq!(code("ALTER FUNCTION lib.g(int) SET SCHEMA app"), "0A000");
    run("ALTER FUNCTION lib.g(text, text) SET SCHEMA app");
    run("INSERT INTO t (a) VALUES (2)");
    run("DROP FUNCTION lib.g(int) CASCADE");
    db.check_integrity().unwrap();
    assert_eq!(one("SELECT count(*) FROM t"), "2");
}

/// `pg_dump` zawsze pisze w indeksach nazwy ze schematem (0.10.0, 22j).
#[test]
fn qualified_functions_and_operator_classes_in_indexes() {
    let db = Db::memory().unwrap();
    for sql in [
        "CREATE SCHEMA s",
        "CREATE FUNCTION s.up(x text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT upper(x)'",
        "CREATE TABLE s.t (id int PRIMARY KEY, a text, v vector(2), arr int[])",
        "CREATE UNIQUE INDEX i1 ON s.t (s.up(a))",
        "CREATE INDEX i2 ON s.t (pg_catalog.lower(a) DESC, id)",
        "CREATE INDEX i3 ON s.t USING hnsw (v public.vector_l2_ops)",
        "CREATE INDEX i4 ON s.t USING gin (arr pg_catalog.array_ops)",
        "INSERT INTO s.t (id, a) VALUES (1, 'q')",
        "INSERT INTO s.t (id, a) VALUES (2, 'Q') ON CONFLICT (s.up(a)) DO UPDATE SET a = 'z'",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    let found = db.query("SELECT id FROM s.t WHERE s.up(a) = 'Z'", &[]).unwrap().map(|r| r.unwrap()[0].clone()).collect::<Vec<_>>();
    assert_eq!(found, [jadeite::Value::Integer(1)]);
    for (sql, code) in [("CREATE INDEX x ON s.t (a.b)", "42601"), ("CREATE INDEX x ON s.t USING hnsw (v s.vector_l2_ops)", "42704")] {
        assert_eq!(db.execute(sql, &[]).unwrap_err().sqlstate(), code, "{sql}");
    }
}

/// Typ podany przed literałem (`mood 'ok'`) też idzie w zapisanych wyrażeniach za zmianą nazwy i schematu typu.
#[test]
fn type_before_a_literal_follows_the_type() {
    let db = Db::memory().unwrap();
    let run = |sql: &str| db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    for sql in [
        "CREATE SCHEMA app",
        "CREATE TYPE mood AS ENUM ('ok', 'bad')",
        "CREATE TYPE zone AS ENUM ('UTC')",
        "CREATE TABLE app.t (id int PRIMARY KEY, m mood DEFAULT mood 'ok', at timestamptz, CHECK (m <> mood 'bad'), CHECK (at AT TIME ZONE 'UTC' > timestamp '2000-01-01'))",
        "CREATE VIEW v AS SELECT id, mood 'ok' AS k FROM app.t",
        "ALTER TYPE mood RENAME TO feeling",
        "INSERT INTO app.t (id) VALUES (1)",
        "ALTER TYPE feeling SET SCHEMA app",
        "ALTER TYPE zone RENAME TO area",
        "INSERT INTO app.t (id, at) VALUES (2, now())",
        "ALTER TYPE app.feeling RENAME VALUE 'bad' TO 'awful'",
        "INSERT INTO app.t (id) VALUES (3)",
    ] {
        run(sql);
    }
    let e = db.execute("INSERT INTO app.t VALUES (4, 'awful')", &[]).unwrap_err();
    assert_eq!(e.sqlstate(), "23514");
    assert_eq!(db.query("SELECT * FROM v WHERE k = 'ok'", &[]).unwrap().count(), 3);
    // typ użyty tylko w ten sposób też trzyma zależność
    run("CREATE TYPE lone AS ENUM ('x')");
    run("CREATE TABLE w (a text CHECK (a <> (lone 'x')::text))");
    assert_eq!(db.execute("DROP TYPE lone", &[]).unwrap_err().sqlstate(), "2BP01");
    db.check_integrity().unwrap();
}
