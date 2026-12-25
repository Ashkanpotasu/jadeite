//! Testy typów wyliczeniowych użytkownika (`CREATE TYPE ... AS ENUM`, 0.10.0, 22b1, format 26).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::{Db, Value};

fn temp(name: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("jadeite-enums-{}-{name}-{n}.jdt", std::process::id()))
}

fn remove(p: &std::path::Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(format!("{}-wal", p.display()));
}

fn open(name: &str) -> (Db, PathBuf) {
    let path = temp(name);
    remove(&path);
    (Db::open(&path).unwrap(), path)
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    let rs = db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let mut out = Vec::new();
    for r in rs {
        let r = r.unwrap_or_else(|e| panic!("{sql}: {e}"));
        let vals: Vec<String> = r.values().iter().map(|v| match v {
            Value::Null => "NULL".into(),
            other => other.to_string(),
        }).collect();
        out.push(vals.join("|"));
    }
    out
}

fn err_code(db: &Db, sql: &str) -> String {
    match db.execute(sql, &[]) {
        Ok(_) => panic!("expected error for: {sql}"),
        Err(e) => e.sqlstate().to_string(),
    }
}

fn query_err_code(db: &Db, sql: &str) -> String {
    match db.query(sql, &[]) {
        Err(e) => e.sqlstate().to_string(),
        Ok(mut rs) => match rs.next() {
            Some(Err(e)) => e.sqlstate().to_string(),
            _ => panic!("expected query error for: {sql}"),
        },
    }
}

#[test]
fn enum_crud_ordering_and_casts() {
    let (db, path) = open("crud");
    db.execute("CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')", &[]).unwrap();
    db.execute("CREATE TYPE color AS ENUM ('red', 'green', 'blue')", &[]).unwrap();
    db.execute("CREATE TYPE empty_enum AS ENUM ()", &[]).unwrap();
    assert_eq!(err_code(&db, "CREATE TYPE mood AS ENUM ('x')"), "42710");
    assert_eq!(err_code(&db, "CREATE TABLE mood (id INT)"), "42710");
    assert_eq!(err_code(&db, "CREATE TYPE dup AS ENUM ('a', 'a')"), "42710");

    let long_label = format!("'{}'", "a".repeat(64));
    assert_eq!(err_code(&db, &format!("CREATE TYPE too_long AS ENUM ({long_label})")), "22023");

    db.execute("CREATE TABLE person (id INT PRIMARY KEY, m mood NOT NULL, c color)", &[]).unwrap();
    db.execute("INSERT INTO person VALUES (1, 'happy', 'blue'), (2, 'sad', NULL), (3, 'ok', 'red')", &[]).unwrap();
    assert_eq!(err_code(&db, "INSERT INTO person VALUES (4, 'angry', 'red')"), "22P02");

    // Sortowanie według kolejności definicji (nie alfabetycznej: sad < ok < happy!)
    assert_eq!(rows(&db, "SELECT id, m FROM person ORDER BY m"), ["2|sad", "3|ok", "1|happy"]);
    assert_eq!(rows(&db, "SELECT id FROM person WHERE m > 'sad' ORDER BY m"), ["3", "1"]);
    assert_eq!(rows(&db, "SELECT mood 'happy', 'ok'::mood, CAST('sad' AS mood)"), ["happy|ok|sad"]);
    assert_eq!(rows(&db, "SELECT m::text, m::varchar(2) FROM person WHERE id = 2"), ["sad|sa"]);
    assert_eq!(rows(&db, "SELECT 'ok'::text::mood"), ["ok"]);

    // Porównanie i rzutowanie różnych enumów musi się nie udać
    assert_eq!(query_err_code(&db, "SELECT 'sad'::mood = 'red'::color"), "42883");
    assert_eq!(query_err_code(&db, "SELECT 'sad'::mood::color"), "42846");
    assert_eq!(err_code(&db, "INSERT INTO person (id, m) VALUES (5, 'red'::color)"), "42804");

    // Funkcje enum_first / enum_last / enum_range
    assert_eq!(rows(&db, "SELECT enum_first(NULL::mood), enum_last(NULL::mood)"), ["sad|happy"]);
    assert_eq!(query_err_code(&db, "SELECT enum_first(NULL::empty_enum)"), "55000");
    assert_eq!(query_err_code(&db, "SELECT enum_last(NULL::empty_enum)"), "55000");
    assert_eq!(rows(&db, "SELECT enum_range(NULL::empty_enum)"), ["{}"]);
    assert_eq!(rows(&db, "SELECT enum_range(NULL::mood)"), ["{sad,ok,happy}"]);
    assert_eq!(rows(&db, "SELECT enum_range('ok'::mood, 'happy'::mood)"), ["{ok,happy}"]);
    assert_eq!(rows(&db, "SELECT enum_range('happy'::mood, 'sad'::mood)"), ["{}"]);
    assert_eq!(rows(&db, "SELECT enum_range(NULL::mood, 'ok'::mood)"), ["{sad,ok}"]);
    assert_eq!(rows(&db, "SELECT enum_range('ok'::mood, NULL::mood)"), ["{ok,happy}"]);
    assert_eq!(query_err_code(&db, "SELECT enum_first(NULL)"), "42883");
    assert_eq!(query_err_code(&db, "SELECT enum_range(NULL)"), "42883");
    assert_eq!(query_err_code(&db, "SELECT enum_range(NULL, NULL)"), "42883");
    assert_eq!(query_err_code(&db, "SELECT enum_range('sad'::mood, 'red'::color)"), "42883");

    db.check_integrity().unwrap();
    drop(db);
    remove(&path);
}

#[test]
fn enum_alter_add_value_renumber_and_rename() {
    let (db, path) = open("alter");
    db.execute("CREATE TYPE prio AS ENUM ('low', 'high')", &[]).unwrap();
    db.execute("CREATE TABLE task (id INT PRIMARY KEY, p prio NOT NULL, tags prio[])", &[]).unwrap();
    db.execute("CREATE INDEX task_p_idx ON task (p)", &[]).unwrap();
    db.execute("CREATE INDEX task_tags_gin ON task USING gin (tags)", &[]).unwrap();
    db.execute("CREATE TABLE prio_pk (p prio PRIMARY KEY, note TEXT)", &[]).unwrap();
    db.execute("INSERT INTO task VALUES (1, 'low', ARRAY['low']::prio[]), (2, 'high', ARRAY['low','high']::prio[])", &[]).unwrap();
    db.execute("INSERT INTO prio_pk VALUES ('low', 'L'), ('high', 'H')", &[]).unwrap();

    // Wstawianie >26 razy dokładnie przed 'high' wymusza wyczerpanie precyzji float32 i przeindeksowanie
    let mut expected = vec!["low".to_string()];
    let mut prev = "low".to_string();
    for i in 0..30 {
        let lbl = format!("m{i:02}");
        db.execute(&format!("ALTER TYPE prio ADD VALUE '{lbl}' AFTER '{prev}'"), &[]).unwrap();
        db.execute(&format!("INSERT INTO task VALUES ({}, '{lbl}', ARRAY['{lbl}']::prio[])", 10 + i), &[]).unwrap();
        db.execute(&format!("INSERT INTO prio_pk VALUES ('{lbl}', 'M{i}')"), &[]).unwrap();
        expected.push(lbl.clone());
        prev = lbl;
    }
    expected.push("high".to_string());

    // IF NOT EXISTS i duplikat
    db.execute("ALTER TYPE prio ADD VALUE IF NOT EXISTS 'high'", &[]).unwrap();
    assert_eq!(err_code(&db, "ALTER TYPE prio ADD VALUE 'high'"), "42710");
    assert_eq!(err_code(&db, "ALTER TYPE prio ADD VALUE 'x' BEFORE 'missing'"), "22023");

    // Kolejność w tabeli, indeksie B-tree i PK po przeindeksowaniu sort_order
    assert_eq!(rows(&db, "SELECT p FROM prio_pk ORDER BY p"), expected);
    assert_eq!(rows(&db, "SELECT p FROM task ORDER BY p"), expected);
    assert_eq!(rows(&db, "SELECT count(*) FROM task WHERE p > 'low' AND p < 'high'"), ["30"]);
    // GIN array_ops haszuje label_id – nadal trafia dokładnie
    assert_eq!(rows(&db, "SELECT id FROM task WHERE tags @> ARRAY['low']::prio[] ORDER BY id"), ["1", "2"]);
    assert_eq!(rows(&db, "SELECT id FROM task WHERE tags @> ARRAY['m29']::prio[]"), ["39"]);

    // RENAME VALUE nie przepisuje wierszy i nie psuje indeksów
    db.execute("ALTER TYPE prio RENAME VALUE 'm15' TO 'middle'", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id FROM task WHERE p = 'middle'"), ["25"]);
    assert_eq!(rows(&db, "SELECT note FROM prio_pk WHERE p = 'middle'"), ["M15"]);
    assert_eq!(rows(&db, "SELECT id FROM task WHERE tags @> ARRAY['middle']::prio[]"), ["25"]);
    assert_eq!(err_code(&db, "ALTER TYPE prio RENAME VALUE 'missing' TO 'z'"), "22023");
    assert_eq!(err_code(&db, "ALTER TYPE prio RENAME VALUE 'low' TO 'high'"), "42710");

    db.check_integrity().unwrap();
    drop(db);
    remove(&path);
}

#[test]
fn enum_schemas_views_functions_and_drop() {
    let (db, path) = open("deps");
    db.execute("CREATE SCHEMA app", &[]).unwrap();
    db.execute("CREATE SCHEMA other", &[]).unwrap();
    db.execute("CREATE TYPE app.status AS ENUM ('draft', 'open', 'closed')", &[]).unwrap();
    db.execute("CREATE TABLE app.ticket (id INT PRIMARY KEY, st app.status DEFAULT 'draft'::app.status)", &[]).unwrap();
    db.execute("INSERT INTO app.ticket VALUES (1, 'draft'), (2, 'open')", &[]).unwrap();
    db.execute("CREATE VIEW app.open_tickets AS SELECT id, st FROM app.ticket WHERE st = 'open'::app.status", &[]).unwrap();
    db.execute("CREATE FUNCTION app.is_closed(s app.status) RETURNS bool IMMUTABLE LANGUAGE sql AS 'SELECT s = ''closed''::app.status'", &[]).unwrap();
    db.execute("CREATE FUNCTION app.next_status(s app.status) RETURNS app.status LANGUAGE plpgsql AS $$ DECLARE r app.status; BEGIN r := s; RETURN r; END $$", &[]).unwrap();
    db.execute("CREATE TABLE app.ticket_log (id INT PRIMARY KEY, st app.status REFERENCES app.ticket(id))", &[]).ok(); // ignore FK type mismatch
    assert_eq!(rows(&db, "SELECT id FROM app.open_tickets"), ["2"]);
    assert_eq!(rows(&db, "SELECT app.is_closed('closed'::app.status), app.next_status('open'::app.status)"), ["true|open"]);

    // RENAME TO i SET SCHEMA aktualizują widoki
    db.execute("ALTER TYPE app.status RENAME TO state", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id, st FROM app.open_tickets"), ["2|open"]);
    db.execute("ALTER TYPE app.state SET SCHEMA other", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id, st FROM app.open_tickets"), ["2|open"]);

    // information_schema: normalny SQL nie widzi user_defined_types (zgodnie z PG 19)
    assert_eq!(rows(&db, "SELECT count(*) FROM information_schema.user_defined_types"), ["0"]);
    assert_eq!(rows(&db, "SELECT data_type, udt_schema, udt_name FROM information_schema.columns WHERE table_name = 'ticket' AND column_name = 'st'"), ["USER-DEFINED|other|state"]);
    assert_eq!(rows(&db, "SELECT data_type, type_udt_schema, type_udt_name FROM information_schema.routines WHERE routine_name = 'next_status'"), ["USER-DEFINED|other|state"]);

    // DROP TYPE bez CASCADE jest blokowane; z CASCADE usuwa zależne kolumny, widoki i funkcje
    assert_eq!(err_code(&db, "DROP TYPE other.state"), "2BP01");
    assert_eq!(err_code(&db, "DROP SCHEMA other"), "2BP01");
    db.execute("DROP TYPE other.state CASCADE", &[]).unwrap();
    db.execute("DROP TYPE IF EXISTS other.state", &[]).unwrap();
    assert_eq!(query_err_code(&db, "SELECT id FROM app.open_tickets"), "42P01");
    assert_eq!(rows(&db, "SELECT column_name FROM information_schema.columns WHERE table_name = 'ticket'"), ["id"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM information_schema.routines WHERE routine_name = 'next_status'"), ["0"]);

    db.check_integrity().unwrap();
    drop(db);
    remove(&path);
}

#[test]
fn enum_overloaded_functions() {
    let (db, path) = open("overload");
    db.execute("CREATE TYPE a_enum AS ENUM ('x')", &[]).unwrap();
    db.execute("CREATE TYPE b_enum AS ENUM ('y')", &[]).unwrap();
    db.execute("CREATE FUNCTION f(v a_enum) RETURNS text LANGUAGE sql AS 'SELECT ''a:'' || v::text'", &[]).unwrap();
    db.execute("CREATE FUNCTION f(v b_enum) RETURNS text LANGUAGE sql AS 'SELECT ''b:'' || v::text'", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT f('x'::a_enum), f('y'::b_enum)"), ["a:x|b:y"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM information_schema.routines WHERE routine_name = 'f'"), ["2"]);
    db.execute("DROP FUNCTION f(a_enum)", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT f('y'::b_enum)"), ["b:y"]);
    db.check_integrity().unwrap();
    drop(db);
    remove(&path);
}

#[test]
fn enum_starts_with_underscore() {
    let (db, path) = open("underscore");
    db.execute("CREATE TYPE _kind AS ENUM ('one', 'two')", &[]).unwrap();
    db.execute("CREATE TABLE t (k _kind, ks _kind[])", &[]).unwrap();
    db.execute("INSERT INTO t VALUES ('one', ARRAY['one','two']::_kind[])", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT data_type, udt_name FROM information_schema.columns WHERE table_name = 't' ORDER BY ordinal_position"), ["USER-DEFINED|_kind", "ARRAY|__kind"]);
    db.check_integrity().unwrap();
    drop(db);
    remove(&path);
}

fn fixture26() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format26.jdt")
}

/// Tworzy plik formatu 26 z typami `ENUM` (uruchamiać ręcznie: `cargo test -p jadeite --test enums write_format26_fixture -- --ignored`).
#[test]
#[ignore]
fn write_format26_fixture() {
    let _ = std::fs::remove_file(fixture26());
    let db = Db::open(fixture26()).unwrap();
    for sql in [
        "CREATE SCHEMA domain",
        "CREATE TYPE domain.mood AS ENUM ('sad', 'ok', 'happy')",
        "CREATE TABLE domain.entry (id INT PRIMARY KEY, m domain.mood NOT NULL, tags domain.mood[])",
        "CREATE INDEX entry_m_idx ON domain.entry (m)",
        "CREATE INDEX entry_tags_gin ON domain.entry USING gin (tags)",
        "INSERT INTO domain.entry VALUES (1, 'sad', ARRAY['sad']::domain.mood[]), (2, 'happy', ARRAY['ok','happy']::domain.mood[])",
        "ALTER TYPE domain.mood ADD VALUE 'ecstatic' AFTER 'happy'",
        "CREATE VIEW domain.happy_entries AS SELECT id, m FROM domain.entry WHERE m >= 'happy'::domain.mood",
        "CREATE FUNCTION domain.mood_text(x domain.mood) RETURNS text IMMUTABLE LANGUAGE sql AS 'SELECT x::text'",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture26().display()));
}

#[test]
fn format26_file_opens() {
    let path = temp("format26");
    std::fs::copy(fixture26(), &path).unwrap();
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(rows(&db, "SELECT id, m FROM domain.happy_entries"), ["2|happy"]);
    assert_eq!(rows(&db, "SELECT enum_range(NULL::domain.mood)"), ["{sad,ok,happy,ecstatic}"]);
    assert_eq!(rows(&db, "SELECT id FROM domain.entry WHERE tags @> ARRAY['ok']::domain.mood[]"), ["2"]);
    assert_eq!(rows(&db, "SELECT domain.mood_text('ecstatic'::domain.mood)"), ["ecstatic"]);
    db.check_integrity().unwrap();
    drop(db);
    remove(&path);
}

/// Zmiana etykiety poprawia zapisane wyrażenia: inaczej tabeli z `CHECK (a <> 'g')` nie dałoby się już otworzyć (0.10.0, 22j).
#[test]
fn renamed_label_in_stored_expressions() {
    let (db, path) = open("rename-stored");
    for sql in [
        "CREATE TYPE c AS ENUM ('r', 'g', 'b')",
        "CREATE DOMAIN dc AS c DEFAULT 'g' CHECK (VALUE <> 'b')",
        "CREATE TABLE t (id int PRIMARY KEY, a c DEFAULT 'g', d dc, arr c[] DEFAULT '{g,NULL,r}', \
         is_g boolean GENERATED ALWAYS AS (a = 'g') STORED, n text DEFAULT 'g', \
         CONSTRAINT ch CHECK (a <> 'g' OR id < 100), CONSTRAINT txt CHECK (a::text <> 'g' OR n = 'g'))",
        "CREATE INDEX t_part ON t (id) WHERE a = 'g'",
        "CREATE INDEX t_expr ON t ((a = 'g'))",
        "CREATE VIEW v AS SELECT id, CASE a WHEN 'g' THEN 'g' ELSE 'other' END AS name FROM t WHERE a >= 'g'",
        "CREATE MATERIALIZED VIEW m AS SELECT id FROM t WHERE a = ANY ('{g}')",
        "CREATE FUNCTION keep() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.n := NEW.n || '!'; RETURN NEW; END $$",
        "CREATE TRIGGER tr BEFORE UPDATE ON t FOR EACH ROW WHEN (NEW.a = 'g') EXECUTE FUNCTION keep()",
        "CREATE FUNCTION def(x c DEFAULT 'g') RETURNS text LANGUAGE sql AS 'SELECT x::text'",
        "INSERT INTO t (id) VALUES (1)",
        "ALTER TYPE c RENAME VALUE 'g' TO 'it''s'",
        "INSERT INTO t (id, a) VALUES (2, 'b')",
        "INSERT INTO t (id) VALUES (3)",
        "UPDATE t SET d = d",
        "REFRESH MATERIALIZED VIEW m",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    assert_eq!(err_code(&db, "INSERT INTO t (id) VALUES (100)"), "23514");
    assert_eq!(err_code(&db, "INSERT INTO t (id, d) VALUES (9, 'b')"), "23514");
    db.check_integrity().unwrap();
    db.close().unwrap();
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    let all = "SELECT id, a, d, arr, is_g, n FROM t ORDER BY id";
    assert_eq!(rows(&db, all), ["1|it's|it's|{it's,NULL,r}|true|g!", "2|b|it's|{it's,NULL,r}|false|g", "3|it's|it's|{it's,NULL,r}|true|g!"]);
    assert_eq!(rows(&db, "SELECT * FROM v ORDER BY id"), ["1|g", "2|other", "3|g"]);
    assert_eq!(rows(&db, "SELECT * FROM m ORDER BY id"), ["1", "3"]);
    assert_eq!(rows(&db, "SELECT def()"), ["it's"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE a = 'it''s' AND id < 9 ORDER BY id"), ["1", "3"]);
    let checks = "SELECT check_clause FROM information_schema.check_constraints WHERE constraint_name IN ('ch', 'txt') ORDER BY constraint_name";
    assert_eq!(rows(&db, checks), ["(a <> 'it''s' OR id < 100)", "(a::text <> 'g' OR n = 'g')"]);
    drop(db);
    remove(&path);
}

/// Etykieta w środku zapisanego literału typu złożonego (błąd znaleziony w 24c).
#[test]
fn renamed_label_inside_stored_composites() {
    let db = Db::memory().unwrap();
    for sql in [
        "CREATE TYPE c AS ENUM ('r', 'g', 'b')",
        "CREATE TYPE p AS (x int, c c, s text, list c[])",
        "CREATE TYPE q AS (one p, many p[])",
        "CREATE TABLE t (id int PRIMARY KEY, a p DEFAULT '(1,g,g,\"{g,r}\")', b q DEFAULT '(\"(2,g,,)\",\"{\"\"(3,g,g,)\"\"}\")', n text DEFAULT '(1,g,g,\"{g,r}\")', arr p[] DEFAULT '{\"(4,g,,)\"}')",
        "CREATE VIEW v AS SELECT id, a = '(1,g,g,\"{g,r}\")' AS same, '(1,g,g,)' AS txt FROM t",
        "ALTER TYPE c RENAME VALUE 'g' TO 'it''s, (new)'",
        "INSERT INTO t (id) VALUES (1)",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    let one = |sql: &str| db.query(sql, &[]).unwrap().next().unwrap().unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|");
    assert_eq!(one("SELECT (a).c, (a).s, (a).list[1], (b).one.c, ((b).many[1]).c, ((b).many[1]).s, n, (arr[1]).c FROM t"),
        "it's, (new)|g|it's, (new)|it's, (new)|it's, (new)|g|(1,g,g,\"{g,r}\")|it's, (new)");
    assert_eq!(one("SELECT * FROM v"), "1|true|(1,g,g,)");
    db.check_integrity().unwrap();
}
