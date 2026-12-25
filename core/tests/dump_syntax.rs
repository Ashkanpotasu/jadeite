//! Składnia z plików `pg_dump` (0.11.0, 23g2): ustawienia sesji, `OWNER TO` i inne klauzule bez skutku, `OWNED BY`, `NOT VALID`,
//! treść funkcji bez napisu, `set_config` i `current_setting`.

use jadeite::{Db, Error, Result, Session, Value, collect_notices};

fn ok(s: &Session, sql: &str) {
    s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {} {e}", e.sqlstate()));
}

fn all(s: &Session, sql: &str) -> String {
    let rows = s.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows.map(|r| r.unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join("; ")
}

fn code<T>(r: Result<T>) -> String {
    r.map(drop).unwrap_err().sqlstate().to_string()
}

fn fails(s: &Session, sql: &str, want: &str) {
    match s.execute(sql, &[]) {
        Ok(_) => panic!("{sql}: no error"),
        Err(e) => assert_eq!(e.sqlstate(), want, "{sql}: {e}"),
    }
}

/// Ostrzeżenia, które zostawia instrukcja.
fn warnings(s: &Session, sql: &str) -> Vec<String> {
    let (r, notices) = collect_notices(|| s.execute(sql, &[]));
    r.unwrap_or_else(|e| panic!("{sql}: {e}"));
    notices.into_iter().map(|n| n.message).collect()
}

#[test]
fn clauses_without_effect_warn_and_check_names() {
    let db = Db::memory().unwrap();
    let s = db.session();
    for sql in [
        "CREATE SCHEMA app", "CREATE TYPE mood AS ENUM ('a')", "CREATE DOMAIN pos AS int", "CREATE TABLE t (id int PRIMARY KEY, name text)",
        "CREATE INDEX ti ON t (name)", "CREATE VIEW v AS SELECT id FROM t", "CREATE MATERIALIZED VIEW m AS SELECT id FROM t", "CREATE SEQUENCE q",
        "CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql AS 'SELECT x'", "CREATE PROCEDURE p() LANGUAGE sql AS ''",
        "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
    ] {
        ok(&s, sql);
    }
    let owner = ["OWNER TO is ignored: role \"jan\" does not exist"];
    for what in [
        "SCHEMA app", "TYPE mood", "DOMAIN pos", "TABLE t", "TABLE ONLY public.t", "TABLE v", "TABLE m", "TABLE q", "VIEW v", "MATERIALIZED VIEW m",
        "SEQUENCE q", "FUNCTION f(integer)", "FUNCTION f", "PROCEDURE p()", "ROUTINE f(int)", "COLLATION ci",
    ] {
        assert_eq!(warnings(&s, &format!("ALTER {what} OWNER TO jan")), owner, "{what}");
    }
    for sql in ["ALTER TABLE t OWNER TO CURRENT_USER", "ALTER TABLE IF EXISTS nope OWNER TO jan", "ALTER SEQUENCE IF EXISTS nope OWNER TO jan"] {
        assert!(warnings(&s, sql).is_empty(), "{sql}");
    }
    for (what, want) in [
        ("SCHEMA nope", "3F000"), ("TYPE nope", "42704"), ("DOMAIN mood", "42809"), ("TABLE nope", "42P01"), ("VIEW t", "42809"), ("VIEW m", "42809"),
        ("MATERIALIZED VIEW t", "42809"), ("SEQUENCE t", "42809"), ("FUNCTION f(text)", "42883"), ("PROCEDURE f(int)", "42809"), ("COLLATION nope", "42704"),
    ] {
        fails(&s, &format!("ALTER {what} OWNER TO jan"), want);
    }

    for (sql, count) in [
        ("ALTER TABLE t SET (fillfactor = 70, autovacuum_enabled = false, toast.autovacuum_enabled = false)", 1),
        ("ALTER TABLE t RESET (fillfactor)", 1),
        ("ALTER TABLE t SET TABLESPACE fast, SET LOGGED, SET WITHOUT CLUSTER, SET WITHOUT OIDS", 1),
        ("ALTER TABLE t SET UNLOGGED", 1),
        ("ALTER TABLE t CLUSTER ON t_pkey", 1),
        ("ALTER TABLE t CLUSTER ON ti", 1),
        ("ALTER TABLE ONLY t REPLICA IDENTITY FULL", 1),
        ("ALTER TABLE t REPLICA IDENTITY USING INDEX ti", 1),
        ("ALTER TABLE ONLY t ALTER COLUMN name SET STATISTICS 100, ALTER name SET STATISTICS -1, ALTER name SET STORAGE EXTERNAL", 3),
        ("ALTER TABLE t ALTER name SET COMPRESSION lz4, ALTER name SET (n_distinct = 5), ALTER name RESET (n_distinct)", 3),
        ("ALTER INDEX ti SET (fillfactor = 50)", 1),
        ("ALTER INDEX ti ALTER COLUMN 1 SET STATISTICS 10", 1),
        ("CREATE STATISTICS st (ndistinct, dependencies) ON id, (lower(name)) FROM t", 1),
        ("DROP STATISTICS IF EXISTS st", 1),
        ("COMMENT ON EXTENSION plpgsql IS 'x'", 1),
        ("CREATE UNLOGGED TABLE u (id int PRIMARY KEY WITH (fillfactor = 50) USING INDEX TABLESPACE x, b text STORAGE plain COMPRESSION pglz) WITH (fillfactor = 50) TABLESPACE x", 7),
        ("CREATE TABLE u2 USING heap WITH (parallel_workers = 2) AS SELECT 1 AS a", 1),
        ("CREATE TABLE u3 (id int, UNIQUE (id) WITH (fillfactor = 9)) WITH (oids = false)", 2),
        ("CREATE TABLE u4 (id int) WITHOUT OIDS", 0),
        ("CREATE MATERIALIZED VIEW u5 WITH (autovacuum_enabled = off) AS SELECT 1 AS a", 1),
        ("CREATE VIEW u6 WITH (security_barrier = true, check_option = local) AS SELECT id FROM t WHERE id > 5", 1),
        ("CREATE INDEX ON t USING hash (name)", 1),
        ("CREATE INDEX ON t (name text_pattern_ops) WITH (fillfactor = 40) TABLESPACE x WHERE id > 1", 2),
        ("CREATE SCHEMA own AUTHORIZATION jan", 1),
        ("CREATE SCHEMA AUTHORIZATION ewa", 1),
    ] {
        let w = warnings(&s, sql);
        assert!(w.len() == count && w.iter().all(|m| m.contains(" is ignored: ")), "{sql}: {w:?}");
    }
    assert_eq!(all(&s, "SELECT schema_name FROM information_schema.schemata WHERE schema_name IN ('own', 'ewa') ORDER BY 1"), "ewa; own");
    fails(&s, "INSERT INTO u6 VALUES (1)", "44000"); // `check_option` obok pominiętej opcji dalej działa
    for (sql, want) in [
        ("ALTER TABLE t SET (nope = 1)", "22023"),
        ("ALTER TABLE t SET (oids = true)", "0A000"),
        ("ALTER TABLE t ALTER nope SET STATISTICS 5", "42703"),
        ("ALTER TABLE t CLUSTER ON nope", "42704"),
        ("ALTER TABLE v CLUSTER ON ti", "42809"),
        ("ALTER INDEX nope SET (fillfactor = 50)", "42P01"),
        ("CREATE STATISTICS st ON id, name FROM nope", "42P01"),
        ("COMMENT ON EXTENSION postgis IS 'x'", "42704"),
        ("CREATE TABLE w (id int) USING columnar", "0A000"),
        ("CREATE UNIQUE INDEX ON t USING hash (name)", "0A000"),
        ("CREATE INDEX ON t USING hash (name DESC)", "0A000"),
        ("CREATE INDEX ON t (id text_pattern_ops)", "42804"),
        ("CREATE INDEX ON t (id nope_ops)", "42704"),
        // zabezpieczeń nie wolno pominąć po cichu
        ("GRANT SELECT ON t TO jan", "42704"),
        ("REVOKE ALL ON SCHEMA nope FROM PUBLIC", "3F000"),
        ("CREATE POLICY p ON t USING (true)", "0A000"),
        ("ALTER TABLE t ENABLE ROW LEVEL SECURITY", "0A000"),
    ] {
        fails(&s, sql, want);
    }
    db.check_integrity().unwrap();
}

#[test]
fn postgres_settings_are_accepted_only_when_harmless() {
    let db = Db::memory().unwrap();
    let s = db.session();
    // to, co i tak robimy, nie zostawia ostrzeżenia
    for sql in [
        "SET statement_timeout = 0", "SET lock_timeout TO '0ms'", "SET client_encoding = 'UTF8'", "SET client_encoding TO unicode", "SET standard_conforming_strings = on",
        "SET check_function_bodies = false", "SET xmloption = content", "SET row_security = off", "SET default_tablespace = ''", "SET default_table_access_method = heap",
        "SET datestyle = 'ISO, MDY'", "SET DateStyle TO ISO, MDY", "SET intervalstyle = 'postgres'", "SET bytea_output = 'hex'", "RESET statement_timeout", "SET LOCAL lock_timeout = DEFAULT",
        "SET application_name = 'x'",
    ] {
        assert_eq!(warnings(&s, sql), [""; 0], "{sql}");
    }
    for sql in ["SET statement_timeout = 5000", "SET client_min_messages = warning", "SET work_mem = '64MB'", "SET LOCAL maintenance_work_mem = '1GB'"] {
        assert_eq!(warnings(&s, sql).len(), 1, "{sql}");
    }
    assert_eq!(all(&s, "SHOW statement_timeout"), "0"); // pokazujemy, co naprawdę obowiązuje
    assert_eq!(all(&s, "SHOW check_function_bodies"), "off");
    assert_eq!(all(&s, "SHOW application_name"), "x");
    for sql in ["SET client_encoding = 'LATIN1'", "SET standard_conforming_strings = off", "SET datestyle = 'SQL, DMY'", "SET bytea_output = escape", "SET shared_buffers = 1"] {
        fails(&s, sql, "0A000");
    }
    fails(&s, "SET check_function_bodies = maybe", "22023");
}

#[test]
fn own_parameters_and_set_config() {
    let db = Db::memory().unwrap();
    let s = db.session();
    assert_eq!(all(&s, "SELECT current_setting('app.who', true) IS NULL"), "true");
    assert_eq!(code(s.query("SELECT current_setting('app.who')", &[]).and_then(|r| r.collect::<Result<Vec<_>>>())), "42704");
    ok(&s, "SET app.who = 'jan'");
    assert_eq!(all(&s, "SELECT current_setting('APP.Who'), set_config('app.n', '5', false), current_setting('app.n')::int + 1"), "jan|5|6");
    ok(&s, "RESET app.who");
    assert_eq!(all(&s, "SHOW app.who"), ""); // jak w PostgreSQL: znany, ale pusty
    // poza transakcją zmiana lokalna znika od razu
    assert_eq!(all(&s, "SELECT set_config('app.n', '7', true)"), "7");
    assert_eq!(all(&s, "SHOW app.n"), "5");

    // transakcja: `is_local` do jej końca, zwykła zmiana cofa się przy rollbacku
    let mut tx = s.begin().unwrap();
    tx.query("SELECT set_config('app.n', '8', true), set_config('app.who', 'ewa', false)", &[]).unwrap().for_each(|r| drop(r.unwrap()));
    let seen = tx.query("SELECT current_setting('app.n') || current_setting('app.who')", &[]).unwrap().next().unwrap().unwrap();
    assert_eq!(seen[0].to_string(), "8ewa");
    tx.commit().unwrap();
    assert_eq!(all(&s, "SELECT current_setting('app.n'), current_setting('app.who')"), "5|ewa");
    let mut tx = s.begin().unwrap();
    tx.query("SELECT set_config('app.who', 'ola', false)", &[]).unwrap().for_each(|r| drop(r.unwrap()));
    tx.rollback();
    assert_eq!(all(&s, "SHOW app.who"), "ewa");

    // znane parametry idą zwykłą drogą
    assert_eq!(all(&s, "SELECT set_config('timezone', 'Europe/Warsaw', false)"), "Europe/Warsaw");
    assert_eq!(all(&s, "SHOW timezone"), "Europe/Warsaw");
    assert_eq!(all(&s, "SELECT set_config('search_path', 'a, \"B c\"', false)"), "a, \"B c\"");
    assert_eq!(all(&s, "SELECT pg_catalog.set_config('search_path', '', false)"), "");
    assert_eq!(code(s.query("SELECT * FROM t", &[])), "42P01");
    assert_eq!(all(&s, "SELECT set_config('search_path', NULL, false)"), "\"$user\", public");
    for (sql, want) in [
        ("SELECT set_config('search_path', 'a,', false)", "22023"), ("SELECT set_config(NULL, 'x', false)", "22004"),
        ("SELECT set_config('hnsw.ef_search', '0', false)", "22023"), ("SELECT set_config('a.1', 'x', false)", "42602"),
    ] {
        assert_eq!(code(s.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>>>())), want, "{sql}");
    }
    assert_eq!(code(db.query("SELECT current_setting('app.n')", &[]).and_then(|r| r.collect::<Result<Vec<_>>>())), "0A000"); // bez sesji

    // wyzwalacz czyta, kto zmienia dane; to samo zapytanie z pamięci planów widzi nową wartość
    for sql in [
        "CREATE TABLE t (id int PRIMARY KEY, who text)",
        "CREATE FUNCTION stamp() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.who := current_setting('app.who', true); RETURN NEW; END $$",
        "CREATE TRIGGER s BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION stamp()",
    ] {
        ok(&s, sql);
    }
    for (id, who) in [(1, "a"), (2, "b"), (3, "c")] {
        s.query("SELECT set_config('app.who', $1, false)", &[Value::Text(who.into())]).unwrap().for_each(|r| drop(r.unwrap()));
        s.execute("INSERT INTO t (id) VALUES ($1)", &[Value::Integer(id)]).unwrap();
        assert_eq!(all(&s, "SELECT id FROM t WHERE who = current_setting('app.who')"), id.to_string());
    }
    // w funkcji własne parametry tak, a ustawienia silnika nie, bo jej dalsze instrukcje by ich nie widziały
    ok(&s, "DO $$ BEGIN PERFORM set_config('app.who', 'do', false); END $$");
    assert_eq!(all(&s, "SHOW app.who"), "do");
    fails(&s, "DO $$ BEGIN PERFORM set_config('search_path', 'x', false); END $$", "0A000");
    // wynik zależy od sesji, więc nie do indeksu
    fails(&s, "CREATE INDEX ON t ((current_setting('app.who')))", "42P17");
}

#[test]
fn sequences_owned_by_columns() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let defaults = |s: &Session| all(s, "SELECT column_name, column_default FROM information_schema.columns WHERE table_name = 't' ORDER BY ordinal_position");
    // tak zapisuje SERIAL pg_dump
    for sql in [
        "CREATE TABLE public.t (id integer NOT NULL, v text)",
        "CREATE SEQUENCE public.t_id_seq AS integer START WITH 1 INCREMENT BY 1 NO MINVALUE NO MAXVALUE CACHE 1",
        "ALTER SEQUENCE public.t_id_seq OWNED BY public.t.id",
    ] {
        ok(&s, sql);
    }
    assert_eq!(defaults(&s), "id|NULL; v|NULL");
    fails(&s, "INSERT INTO t (v) VALUES ('x')", "23502"); // sama własność nie nadaje wartości
    ok(&s, "ALTER TABLE ONLY public.t ALTER COLUMN id SET DEFAULT nextval('public.t_id_seq'::regclass)");
    assert_eq!(defaults(&s), "id|nextval('t_id_seq'::regclass); v|NULL");
    all(&s, "SELECT pg_catalog.setval('public.t_id_seq', 41, true)");
    assert_eq!(all(&s, "INSERT INTO t (v) VALUES ('x') RETURNING id"), "42");
    ok(&s, "TRUNCATE t RESTART IDENTITY");
    assert_eq!(all(&s, "INSERT INTO t (v) VALUES ('x') RETURNING id"), "1");

    // DEFAULT kolumny z własną sekwencją można zmieniać
    ok(&s, "ALTER TABLE t ALTER id SET DEFAULT 7");
    assert_eq!(all(&s, "INSERT INTO t (v) VALUES ('y') RETURNING id"), "7");
    ok(&s, "ALTER TABLE t ALTER id DROP DEFAULT");
    fails(&s, "INSERT INTO t (v) VALUES ('x')", "23502");
    ok(&s, "ALTER TABLE t ALTER id SET DEFAULT nextval('t_id_seq') * 100");
    assert_eq!(all(&s, "INSERT INTO t (v) VALUES ('z') RETURNING id"), "200");

    // własność można odebrać i oddać innej kolumnie
    ok(&s, "ALTER TABLE t ALTER id SET DEFAULT nextval('t_id_seq')");
    ok(&s, "ALTER SEQUENCE t_id_seq OWNED BY NONE");
    assert_eq!(all(&s, "INSERT INTO t (v) VALUES ('w') RETURNING id"), "3");
    ok(&s, "ALTER SEQUENCE t_id_seq OWNED BY t.v RESTART WITH 10");
    assert_eq!(all(&s, "INSERT INTO t DEFAULT VALUES RETURNING id, v IS NULL"), "10|true");
    fails(&s, "ALTER TABLE t DROP COLUMN v", "2BP01"); // z sekwencji korzysta `id`
    ok(&s, "ALTER SEQUENCE t_id_seq OWNED BY t.id");
    assert_eq!(defaults(&s), "id|nextval('t_id_seq'::regclass); v|NULL");
    ok(&s, "ALTER SEQUENCE t_id_seq OWNED BY t.id"); // drugi raz nic nie zmienia

    for sql in ["CREATE SCHEMA app", "CREATE TABLE app.x (id int)", "CREATE VIEW vw AS SELECT 1 AS id", "CREATE TABLE g (id int GENERATED ALWAYS AS IDENTITY)", "CREATE SEQUENCE free"] {
        ok(&s, sql);
    }
    for (sql, want) in [
        ("ALTER SEQUENCE free OWNED BY app.x.id", "55000"), ("ALTER SEQUENCE free OWNED BY t.nope", "42703"), ("ALTER SEQUENCE free OWNED BY nope.id", "42P01"),
        ("ALTER SEQUENCE free OWNED BY id", "42601"), ("ALTER SEQUENCE free OWNED BY vw.id", "42809"), ("ALTER SEQUENCE g_id_seq OWNED BY NONE", "0A000"),
        ("ALTER SEQUENCE free OWNED BY t.id", "0A000"),
    ] {
        fails(&s, sql, want);
    }
    ok(&s, "ALTER TABLE t SET SCHEMA app");
    assert_eq!(all(&s, "INSERT INTO app.t (v) VALUES ('w') RETURNING id"), "11");
    ok(&s, "DROP TABLE app.t"); // zabiera swoją sekwencję
    assert_eq!(all(&s, "SELECT sequence_name FROM information_schema.sequences"), "free");
    ok(&s, "CREATE SEQUENCE app.more START 5 OWNED BY app.x.id");
    ok(&s, "DROP TABLE app.x");
    fails(&s, "DROP SEQUENCE app.more", "42P01");

    // IDENTITY z podaną nazwą sekwencji
    ok(&s, "CREATE TABLE i (id bigint NOT NULL)");
    ok(&s, "ALTER TABLE i ALTER COLUMN id ADD GENERATED BY DEFAULT AS IDENTITY (SEQUENCE NAME public.numbers START WITH 5 INCREMENT BY 5 NO MINVALUE NO MAXVALUE CACHE 1)");
    assert_eq!(all(&s, "SELECT nextval('numbers')"), "5");
    assert_eq!(all(&s, "INSERT INTO i DEFAULT VALUES RETURNING id"), "10");
    ok(&s, "CREATE TABLE i2 (id bigint NOT NULL)");
    fails(&s, "ALTER TABLE i2 ALTER id ADD GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME free)", "42P07");
    fails(&s, "ALTER TABLE i2 ALTER id ADD GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME app.free)", "55000");
    fails(&s, "CREATE SEQUENCE z SEQUENCE NAME y", "42601");
    db.check_integrity().unwrap();
}

#[test]
fn names_with_the_schema_of_an_extension() {
    let db = Db::memory().unwrap();
    let s = db.session();
    ok(&s, "CREATE TABLE e (id int PRIMARY KEY, v public.vector(3), h public.halfvec(2)[], g int GENERATED ALWAYS AS (1) STORED)");
    ok(&s, "INSERT INTO e VALUES (1, '[1,0,0]'), (2, '[0,1,0]')");
    ok(&s, "CREATE INDEX ON public.e USING hnsw (v public.vector_l2_ops)");
    assert_eq!(all(&s, "SELECT id FROM e ORDER BY v OPERATOR(public.<->) '[0,2,0]'::public.vector LIMIT 1"), "2");
    assert_eq!(all(&s, "SELECT 1 operator(pg_catalog.+) 2 * 3, 'a' OPERATOR(||) 'b', 2 OPERATOR(pg_catalog.=) ANY (ARRAY[1, 2]), 'abc' OPERATOR(pg_catalog.^@) 'ab'"), "7|ab|true|true");
    assert_eq!(all(&s, "SELECT 1 OPERATOR(pg_catalog.+) 2 OPERATOR(pg_catalog.*) 3"), "9"); // zapis z OPERATOR ma jedną moc
    for (sql, want) in [("SELECT 1 OPERATOR(app.+) 2", "42883"), ("SELECT 1 OPERATOR(pg_catalog.) 2", "42601"), ("SELECT 1 OPERATOR(pg_catalog.+ 2", "42601")] {
        assert_eq!(code(s.query(sql, &[])), want, "{sql}");
    }
    ok(&s, "CREATE SEQUENCE q");
    fails(&s, "ALTER SEQUENCE q OWNED BY e.g", "0A000");
}

#[test]
fn constraints_not_valid() {
    let db = Db::memory().unwrap();
    let s = db.session();
    for sql in [
        "CREATE TABLE p (id int PRIMARY KEY)", "CREATE TABLE c (id int PRIMARY KEY, p int, n int)", "INSERT INTO p VALUES (1)", "INSERT INTO c VALUES (1, 1, 5), (2, 9, -5)",
    ] {
        ok(&s, sql);
    }
    fails(&s, "ALTER TABLE c ADD CONSTRAINT fk FOREIGN KEY (p) REFERENCES p", "23503");
    ok(&s, "ALTER TABLE ONLY c ADD CONSTRAINT fk FOREIGN KEY (p) REFERENCES p(id) ON DELETE CASCADE NOT VALID");
    ok(&s, "ALTER TABLE c ADD CONSTRAINT positive CHECK ((n > 0)) NOT VALID");
    // nowe wiersze są sprawdzane od razu, stare dopiero przy VALIDATE
    fails(&s, "INSERT INTO c VALUES (3, 9, 1)", "23503");
    fails(&s, "INSERT INTO c VALUES (3, 1, -1)", "23514");
    fails(&s, "ALTER TABLE c VALIDATE CONSTRAINT fk", "23503");
    fails(&s, "ALTER TABLE c VALIDATE CONSTRAINT positive", "23514");
    db.check_integrity().unwrap(); // stare wiersze to nie uszkodzenie
    // przepisanie tabeli nie sprawdza ich przy okazji
    ok(&s, "ALTER TABLE c ALTER n TYPE bigint, ALTER p TYPE bigint");
    ok(&s, "ALTER TABLE c RENAME n TO amount");
    db.check_integrity().unwrap();
    fails(&s, "ALTER TABLE c VALIDATE CONSTRAINT positive", "23514");
    fails(&s, "UPDATE c SET amount = -7 WHERE id = 2", "23514");
    ok(&s, "ALTER TABLE c RENAME amount TO n");
    ok(&s, "UPDATE c SET p = 1, n = 1 WHERE id = 2");
    ok(&s, "ALTER TABLE c VALIDATE CONSTRAINT fk, VALIDATE CONSTRAINT positive");
    fails(&s, "ALTER TABLE c ALTER n TYPE int USING -1", "23514"); // sprawdzone ograniczenie pilnuje już wszystkich wierszy
    ok(&s, "ALTER TABLE c VALIDATE CONSTRAINT fk");
    fails(&s, "ALTER TABLE c VALIDATE CONSTRAINT nope", "42704");
    fails(&s, "ALTER TABLE c VALIDATE CONSTRAINT c_pkey", "42809");
    fails(&s, "ALTER TABLE c ADD UNIQUE (n) NOT VALID", "0A000");
    fails(&s, "ALTER TABLE c ADD COLUMN x int CHECK (x > 0) NOT VALID", "42601");
    ok(&s, "CREATE TABLE d (id int, CONSTRAINT big CHECK (id > 10) NOT VALID)");
    fails(&s, "INSERT INTO d VALUES (1)", "23514");
    db.check_integrity().unwrap();
}

fn fixture() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format27_not_valid.jdt")
}

/// Tworzy plik formatu 27 z ograniczeniami `NOT VALID` (uruchamiać ręcznie).
#[test]
#[ignore]
fn write_format27_not_valid_fixture() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    let s = db.session();
    for sql in [
        "CREATE TABLE p (id int PRIMARY KEY)", "CREATE TABLE c (id int PRIMARY KEY, p int, n int CHECK (n <> 0))", "INSERT INTO p VALUES (1)", "INSERT INTO c VALUES (1, 1, 5), (2, 9, -5)",
        "ALTER TABLE c ADD CONSTRAINT fk FOREIGN KEY (p) REFERENCES p NOT VALID", "ALTER TABLE c ADD CONSTRAINT positive CHECK (n > 0) NOT VALID",
        "ALTER TABLE c ADD CONSTRAINT self FOREIGN KEY (id) REFERENCES c", "CREATE SEQUENCE q START 7 OWNED BY c.n",
    ] {
        ok(&s, sql);
    }
    db.check_integrity().unwrap();
    drop(s);
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format27_not_valid_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-not-valid-{}.jdt", std::process::id()));
    let clean = || [path.clone(), path.with_extension("jdt-wal")].map(|p| drop(std::fs::remove_file(p)));
    clean();
    std::fs::copy(fixture(), &path).unwrap();
    let db = Db::open(&path).unwrap();
    let s = db.session();
    db.check_integrity().unwrap();
    fails(&s, "ALTER TABLE c VALIDATE CONSTRAINT fk", "23503");
    fails(&s, "ALTER TABLE c VALIDATE CONSTRAINT positive", "23514");
    ok(&s, "INSERT INTO p VALUES (9)");
    ok(&s, "ALTER TABLE c VALIDATE CONSTRAINT fk, ALTER n SET DEFAULT nextval('q')");
    assert_eq!(all(&s, "INSERT INTO c (id) VALUES (3) RETURNING n"), "7");
    db.check_integrity().unwrap();
    drop(s);
    drop(db);
    clean();
}

#[test]
fn function_bodies_without_quotes() {
    let db = Db::memory().unwrap();
    let s = db.session();
    ok(&s, "CREATE TABLE t (id int PRIMARY KEY, v text)");
    ok(&s, "CREATE FUNCTION plus(x int, y int DEFAULT 1) RETURNS int LANGUAGE sql IMMUTABLE RETURN x + $2");
    ok(&s, "CREATE FUNCTION twice(x int) RETURNS int IMMUTABLE STRICT RETURN (x * 2)"); // bez LANGUAGE
    assert_eq!(all(&s, "SELECT plus(1), plus(1, 5), twice(4)"), "2|6|8");
    ok(&s, "CREATE PROCEDURE fill(n int) LANGUAGE sql BEGIN ATOMIC INSERT INTO t VALUES (n, CASE WHEN n > 1 THEN 'many' ELSE 'one' END); UPDATE t SET v = v || '!' WHERE id = n; END");
    ok(&s, "CALL fill(1)");
    ok(&s, "CALL fill(2)");
    assert_eq!(all(&s, "SELECT * FROM t ORDER BY id"), "1|one!; 2|many!");
    ok(&s, "CREATE FUNCTION rows() RETURNS SETOF t BEGIN ATOMIC SELECT * FROM t ORDER BY id DESC; END");
    assert_eq!(all(&s, "SELECT id FROM rows()"), "2; 1");
    ok(&s, "CREATE FUNCTION nothing() RETURNS void BEGIN ATOMIC END");
    for (sql, want) in [
        ("CREATE FUNCTION b() RETURNS int LANGUAGE plpgsql RETURN 1", "42P13"),
        ("CREATE FUNCTION b() RETURNS int LANGUAGE sql AS 'SELECT 1' RETURN 1", "42P13"),
        ("CREATE FUNCTION b() RETURNS int BEGIN ATOMIC SELECT 1 END", "42601"),
        ("CREATE FUNCTION b() RETURNS int BEGIN ATOMIC CREATE TABLE x (a int); END", "0A000"),
        ("CREATE FUNCTION b() RETURNS int RETURN nope", "42703"),
        ("CREATE FUNCTION b() RETURNS int", "42P13"),
    ] {
        fails(&s, sql, want);
    }

    // pg_dump tworzy funkcje przed tabelami
    fails(&s, "CREATE FUNCTION early() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM later'", "42P01");
    ok(&s, "SET check_function_bodies = off");
    ok(&s, "CREATE FUNCTION early() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM later'");
    ok(&s, "CREATE FUNCTION early2() RETURNS int LANGUAGE plpgsql AS $$ DECLARE r later%ROWTYPE; BEGIN SELECT * INTO r FROM later; RETURN r.id; END $$");
    ok(&s, "CREATE FUNCTION wrong() RETURNS int LANGUAGE sql AS $$ SELECT 'x'::text $$");
    fails(&s, "CREATE FUNCTION atomic() RETURNS int RETURN (SELECT max(id) FROM later)", "42P01"); // ta treść jest sprawdzana zawsze
    let run = |sql: &str| s.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>>>());
    assert_eq!(code(run("SELECT early()")), "42P01");
    assert_eq!(code(run("SELECT wrong()")), "42P13");
    ok(&s, "CREATE TABLE later (id int)");
    ok(&s, "INSERT INTO later VALUES (4)");
    assert_eq!(all(&s, "SELECT early(), early2()"), "1|4");
    db.check_integrity().unwrap();
}

#[test]
fn pattern_and_hash_indexes_are_used() {
    let db = Db::memory().unwrap();
    let s = db.session();
    ok(&s, "CREATE TABLE t (id int PRIMARY KEY, a text, p text COLLATE \"pl-x-icu\")");
    ok(&s, "INSERT INTO t SELECT g, 'n' || g, 'n' || g FROM generate_series(1, 5000) g");
    ok(&s, "CREATE INDEX by_hash ON t USING hash (a)");
    ok(&s, "CREATE INDEX by_pattern ON t (p text_pattern_ops)");
    for (filter, index) in [("a = 'n77'", "by_hash"), ("p LIKE 'n77%'", "by_pattern"), ("p = 'n77'", "by_pattern"), ("p LIKE 'n\\_7'", "by_pattern")] {
        let plan = all(&s, &format!("EXPLAIN SELECT id FROM t WHERE {filter}"));
        assert!(plan.contains(index), "{filter}: {plan}");
    }
    assert_eq!(all(&s, "SELECT count(*), min(id) FROM t WHERE p LIKE 'n77%'"), "11|77");
    // kolejność z tego indeksu nie jest polska, więc sortowanie musi zostać
    ok(&s, "INSERT INTO t VALUES (9001, 'x', 'ą'), (9002, 'x', 'b'), (9003, 'x', 'a')");
    assert_eq!(all(&s, "SELECT p FROM t WHERE id > 9000 ORDER BY p"), "a; ą; b");
    assert_eq!(all(&s, "SELECT p FROM t ORDER BY p LIMIT 3"), "a; ą; b");
    db.check_integrity().unwrap();
}

#[test]
fn owned_sequences_and_atomic_functions_survive_reopening() {
    let path = std::env::temp_dir().join(format!("jadeite-dump-{}.jdt", std::process::id()));
    let wal = path.with_extension("jdt-wal");
    let clean = || [&path, &wal].map(|p| drop(std::fs::remove_file(p)));
    clean();
    {
        let db = Db::open(&path).unwrap();
        let s = db.session();
        for sql in [
            "CREATE TABLE t (id int, n int)", "CREATE SEQUENCE q OWNED BY t.id", "CREATE SEQUENCE r OWNED BY t.n", "ALTER TABLE t ALTER n SET DEFAULT nextval('r'), ALTER id SET DEFAULT 3",
            "CREATE FUNCTION f(x int) RETURNS int IMMUTABLE RETURN x + 1", "CREATE FUNCTION g() RETURNS int BEGIN ATOMIC SELECT 5; SELECT 6; END", "INSERT INTO t DEFAULT VALUES",
        ] {
            ok(&s, sql);
        }
        drop(s);
        db.close().unwrap();
    }
    let db = Db::open(&path).unwrap();
    let s = db.session();
    assert_eq!(all(&s, "INSERT INTO t DEFAULT VALUES RETURNING id, n, f(n)"), "3|2|3");
    assert_eq!(all(&s, "SELECT g()"), "6");
    db.check_integrity().unwrap();
    ok(&s, "DROP TABLE t");
    assert_eq!(all(&s, "SELECT count(*) FROM information_schema.sequences"), "0");
    let e: Result<u64> = s.execute("DROP SEQUENCE q", &[]);
    assert!(matches!(e, Err(Error::Sql(_))));
    drop(s);
    drop(db);
    clean();
}
