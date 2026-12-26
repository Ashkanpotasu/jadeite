//! `pg_catalog` (0.13.0, 25c): zapytania prawdziwych narzędzi, numery obiektów, typy `oid` i `reg*`, spójność katalogów między sobą
//! i to, czego zapisane wyrażenia nie mogą czytać. Zgodność z PostgreSQL: `tests/data/postgres/pg_catalog.sql`.

use jadeite::{Db, Error, Session, Value};

fn text(v: &Value) -> String {
    if v.is_null() { "NULL".into() } else { v.to_string() }
}

fn try_rows(s: &Session, sql: &str) -> Result<Vec<String>, Error> {
    if !["SELECT", "WITH", "TABLE", "EXPLAIN"].iter().any(|w| sql.starts_with(w)) {
        return s.execute(sql, &[]).map(|n| vec![n.to_string()]);
    }
    let rows = s.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>())?;
    Ok(rows.iter().map(|r| r.values().iter().map(text).collect::<Vec<_>>().join("|")).collect())
}

fn rows(s: &Session, sql: &str) -> String {
    try_rows(s, sql).unwrap_or_else(|e| panic!("{sql}: {e}")).join(" ; ")
}

fn error(s: &Session, sql: &str) -> String {
    match try_rows(s, sql) {
        Err(Error::Sql(e)) => format!("{} {}", e.code, e.message),
        other => panic!("expected an SQL error for {sql}, got {other:?}"),
    }
}

fn run(s: &Session, list: &[&str]) {
    for sql in list {
        s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

const SCHEMA: &[&str] = &[
    "CREATE SCHEMA app",
    "CREATE TYPE mood AS ENUM ('ok', 'sad')",
    "CREATE TYPE pair AS (a int, b text)",
    "CREATE DOMAIN email AS varchar(20) NOT NULL CHECK (VALUE LIKE '%@%')",
    "CREATE TABLE par (id bigint GENERATED ALWAYS AS IDENTITY, k int, code varchar(10) NOT NULL DEFAULT 'x', m mood, tags text[], e email DEFAULT 'a@b', p pair, PRIMARY KEY (id, k), CONSTRAINT par_code UNIQUE (code) INCLUDE (m))",
    "CREATE TABLE app.\"Chi\" (id serial PRIMARY KEY, pid bigint, pk int CHECK (pk > 0), CONSTRAINT fk FOREIGN KEY (pid, pk) REFERENCES par ON DELETE CASCADE)",
    "CREATE INDEX chi_i ON app.\"Chi\" (pid DESC, (id + 1)) WHERE id > 5",
    "CREATE INDEX tags_i ON par USING gin (tags)",
    "CREATE TABLE part (a int, b text) PARTITION BY RANGE (a)",
    "CREATE TABLE part1 PARTITION OF part FOR VALUES FROM (1) TO (10)",
    "CREATE TABLE partd PARTITION OF part DEFAULT",
    "CREATE VIEW v AS SELECT id, code FROM par",
    "CREATE MATERIALIZED VIEW mv AS SELECT count(*) AS n FROM par",
    "CREATE FUNCTION twice(x int, y int DEFAULT 2) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT x * y'",
    "CREATE FUNCTION trf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'",
    "CREATE TRIGGER tr BEFORE INSERT ON par FOR EACH ROW EXECUTE FUNCTION trf()",
    "CREATE ROLE reader",
    "GRANT SELECT ON par TO reader",
    "ALTER TABLE par ENABLE ROW LEVEL SECURITY",
    "CREATE POLICY pol ON par FOR SELECT TO reader USING (id > 0)",
    "COMMENT ON TABLE par IS 'rodzic'",
    "COMMENT ON COLUMN par.code IS 'kod'",
    "INSERT INTO par (k, code) VALUES (1, 'q')",
];

/// Zapytania, które wysyłają psql, pgjdbc i DBeaver (skrócone listy kolumn).
#[test]
fn queries_of_real_tools() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, SCHEMA);
    for (sql, expected) in [
        // psql: \d par
        ("SELECT n.nspname, c.relname FROM pg_catalog.pg_class c LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
          WHERE c.relname OPERATOR(pg_catalog.~) '^(par)$' COLLATE pg_catalog.default AND pg_catalog.pg_table_is_visible(c.oid) ORDER BY 1, 2", "public|par"),
        ("SELECT c.relchecks, c.relkind, c.relhasindex, c.relhastriggers, c.relrowsecurity, c.relispartition, c.reltablespace, \
          CASE WHEN c.reloftype = 0 THEN '' ELSE c.reloftype::pg_catalog.regtype::pg_catalog.text END, c.relpersistence, c.relreplident, am.amname \
          FROM pg_catalog.pg_class c LEFT JOIN pg_catalog.pg_am am ON (c.relam = am.oid) WHERE c.oid = 'par'::regclass", "0|r|true|true|true|false|0||p|d|heap"),
        ("SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), (SELECT pg_catalog.pg_get_expr(d.adbin, d.adrelid, true) FROM pg_catalog.pg_attrdef d \
          WHERE d.adrelid = a.attrelid AND d.adnum = a.attnum AND a.atthasdef), a.attnotnull, a.attidentity, pg_catalog.col_description(a.attrelid, a.attnum) \
          FROM pg_catalog.pg_attribute a WHERE a.attrelid = 'par'::regclass AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
         "id|bigint|NULL|true|a|NULL ; k|integer|NULL|true||NULL ; code|character varying(10)|'x'|true||kod ; m|mood|NULL|false||NULL ; \
          tags|text[]|NULL|false||NULL ; e|email|'a@b'|false||NULL ; p|pair|NULL|false||NULL"),
        ("SELECT c2.relname, i.indisprimary, i.indisunique, pg_catalog.pg_get_indexdef(i.indexrelid, 0, true), pg_catalog.pg_get_constraintdef(con.oid, true) \
          FROM pg_catalog.pg_class c, pg_catalog.pg_class c2, pg_catalog.pg_index i LEFT JOIN pg_catalog.pg_constraint con \
          ON (conrelid = i.indrelid AND conindid = i.indexrelid AND contype IN ('p','u','x')) \
          WHERE c.oid = 'par'::regclass AND c.oid = i.indrelid AND i.indexrelid = c2.oid ORDER BY i.indisprimary DESC, c2.relname",
         "par_pkey|true|true|CREATE UNIQUE INDEX par_pkey ON par USING btree (id, k)|PRIMARY KEY (id, k) ; \
          par_code|false|true|CREATE UNIQUE INDEX par_code ON par USING btree (code) INCLUDE (m)|UNIQUE (code) INCLUDE (m) ; \
          tags_i|false|false|CREATE INDEX tags_i ON par USING gin (tags)|NULL"),
        ("SELECT conname, conrelid::pg_catalog.regclass, pg_catalog.pg_get_constraintdef(oid, true) FROM pg_catalog.pg_constraint c \
          WHERE confrelid IN (SELECT pg_catalog.pg_partition_ancestors('par'::regclass) UNION ALL VALUES ('par'::regclass)) AND contype = 'f'",
         "fk|app.\"Chi\"|FOREIGN KEY (pid, pk) REFERENCES par(id, k) ON DELETE CASCADE"),
        ("SELECT c.oid::pg_catalog.regclass, pg_catalog.pg_get_expr(c.relpartbound, c.oid), pg_catalog.pg_get_partkeydef('part'::regclass) \
          FROM pg_catalog.pg_class c, pg_catalog.pg_inherits i WHERE c.oid = i.inhrelid AND i.inhparent = 'part'::regclass ORDER BY c.relname",
         "part1|FOR VALUES FROM (1) TO (10)|RANGE (a) ; partd|DEFAULT|RANGE (a)"),
        ("SELECT pol.polname, pol.polpermissive, CASE WHEN pol.polroles = '{0}' THEN NULL ELSE pg_catalog.array_to_string(array(select rolname from pg_catalog.pg_roles \
          where oid = any (pol.polroles) order by 1),',') END, pg_catalog.pg_get_expr(pol.polqual, pol.polrelid) FROM pg_catalog.pg_policy pol WHERE pol.polrelid = 'par'::regclass",
         "pol|true|reader|(par.id > 0)"),
        // pgjdbc: getPrimaryKeys
        ("SELECT result.COLUMN_NAME, result.KEY_SEQ, result.PK_NAME FROM (SELECT ct.relname AS TABLE_NAME, a.attname AS COLUMN_NAME, \
          (information_schema._pg_expandarray(i.indkey)).n AS KEY_SEQ, ci.relname AS PK_NAME, information_schema._pg_expandarray(i.indkey) AS KEYS, a.attnum AS A_ATTNUM \
          FROM pg_catalog.pg_class ct JOIN pg_catalog.pg_attribute a ON (ct.oid = a.attrelid) JOIN pg_catalog.pg_namespace n ON (ct.relnamespace = n.oid) \
          JOIN pg_catalog.pg_index i ON (a.attrelid = i.indrelid) JOIN pg_catalog.pg_class ci ON (ci.oid = i.indexrelid) \
          WHERE true AND ct.relname = 'par' AND i.indisprimary) result where result.A_ATTNUM = (result.KEYS).x ORDER BY 2", "id|1|par_pkey ; k|2|par_pkey"),
        // pgjdbc: getIndexInfo
        ("SELECT tmp.INDEX_NAME, tmp.ORDINAL_POSITION, trim(both '\"' from pg_catalog.pg_get_indexdef(tmp.CI_OID, tmp.ORDINAL_POSITION, false)), \
          CASE tmp.I_INDOPTION[tmp.ORDINAL_POSITION - 1] & 1::smallint WHEN 1 THEN 'D' ELSE 'A' END, tmp.FILTER_CONDITION FROM (SELECT ci.relname AS INDEX_NAME, \
          (information_schema._pg_expandarray(i.indkey)).n AS ORDINAL_POSITION, pg_catalog.pg_get_expr(i.indpred, i.indrelid) AS FILTER_CONDITION, ci.oid AS CI_OID, \
          i.indoption AS I_INDOPTION FROM pg_catalog.pg_class ct JOIN pg_catalog.pg_index i ON (ct.oid = i.indrelid) JOIN pg_catalog.pg_class ci ON (ci.oid = i.indexrelid) \
          WHERE ct.relname = 'Chi') AS tmp ORDER BY 1, 2", "Chi_pkey|1|id|A|NULL ; chi_i|1|pid|D|id > 5 ; chi_i|2|(id + 1)|A|id > 5"),
        // pgjdbc: getImportedKeys
        ("SELECT pkc.relname, pka.attname, fkc.relname, fka.attname, pos.n, con.confupdtype, con.confdeltype, con.conname, pkic.relname FROM pg_catalog.pg_class pkc, \
          pg_catalog.pg_attribute pka, pg_catalog.pg_class fkc, pg_catalog.pg_attribute fka, pg_catalog.pg_constraint con, pg_catalog.generate_series(1, 32) pos(n), pg_catalog.pg_class pkic \
          WHERE pkc.oid = pka.attrelid AND pka.attnum = con.confkey[pos.n] AND con.confrelid = pkc.oid AND fkc.oid = fka.attrelid AND fka.attnum = con.conkey[pos.n] \
          AND con.conrelid = fkc.oid AND con.contype = 'f' AND pkic.relkind = 'i' AND pkic.oid = con.conindid ORDER BY pos.n",
         "par|id|Chi|pid|1|a|c|fk|par_pkey ; par|k|Chi|pk|2|a|c|fk|par_pkey"),
        // pgjdbc: typ tablicowy według nazwy
        ("SELECT typinput='pg_catalog.array_in'::regproc, typtype, typname, pg_type.oid FROM pg_catalog.pg_type LEFT JOIN (select ns.oid as nspoid, ns.nspname, r.r \
          from pg_namespace as ns join (select s.r, (current_schemas(false))[s.r] as nspname from generate_series(1, array_upper(current_schemas(false), 1)) as s(r)) as r \
          using (nspname)) as sp ON sp.nspoid = typnamespace WHERE typname = '_int4' ORDER BY sp.r, pg_type.oid DESC", "true|b|_int4|1007"),
        // funkcje opisujące obiekty
        ("SELECT pg_get_functiondef('twice'::regproc), pg_get_function_arguments('twice(int, int)'::regprocedure), pg_get_function_result('twice'::regproc)",
         "CREATE OR REPLACE FUNCTION public.twice(x integer, y integer DEFAULT 2)\n RETURNS integer\n LANGUAGE sql\n IMMUTABLE\nAS $function$SELECT x * y$function$\n|x integer, y integer DEFAULT 2|integer"),
        ("SELECT pg_get_triggerdef(oid) FROM pg_trigger WHERE NOT tgisinternal", "CREATE TRIGGER tr BEFORE INSERT ON public.par FOR EACH ROW EXECUTE FUNCTION trf()"),
        ("SELECT pg_get_serial_sequence('par', 'id'), obj_description('par'::regclass, 'pg_class'), pg_get_userbyid(relowner) FROM pg_class WHERE relname = 'par'", "public.par_id_seq|rodzic|jadeite"),
        ("SELECT tablename, rowsecurity FROM pg_tables WHERE schemaname = 'public' ORDER BY 1", "par|true ; part|false ; part1|false ; partd|false"),
        ("SELECT enumlabel FROM pg_enum WHERE enumtypid = 'mood'::regtype ORDER BY enumsortorder", "ok ; sad"),
        ("SELECT indkey, indoption, indclass::text = '' FROM pg_index WHERE indexrelid = 'app.chi_i'::regclass", "2 0|3 0|false"),
    ] {
        assert_eq!(rows(&s, sql), expected, "{sql}");
    }
}

#[test]
fn object_numbers_and_names() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, SCHEMA);
    for (sql, expected) in [
        ("SELECT 'par'::regclass, 'app.\"Chi\"'::regclass, 'int'::regtype, 'mood[]'::regtype, 'twice'::regproc, 'public'::regnamespace, 'reader'::regrole", "par|app.\"Chi\"|integer|mood[]|twice|public|reader"),
        ("SELECT 'int4'::regtype::oid, 'pg_class'::regclass::oid, 16::oid::regtype, 0::regclass, 4000000000::oid::regclass", "23|1259|boolean|-|4000000000"),
        ("SELECT (-1)::oid, '7'::oid, 7::oid = 7, 7::oid::bigint, 7::oid::text", "4294967295|7|true|7|7"),
        ("SELECT to_regclass('nope'), to_regtype('nope'), to_regclass('par') = 'par'::regclass", "NULL|NULL|true"),
        ("SELECT DISTINCT tableoid::regclass FROM par", "par"),
        ("SELECT tableoid::regclass, a FROM part ORDER BY a", ""),
        ("SELECT pg_typeof(1), pg_typeof(m), pg_typeof(pg_typeof(1)), pg_typeof(p) FROM par", "integer|mood|regtype|pair"),
        ("SELECT has_table_privilege('reader', 'par'::regclass, 'SELECT'), has_table_privilege('reader', 'app.\"Chi\"'::regclass::oid, 'SELECT')", "true|false"),
        ("SELECT nextval('app.\"Chi_id_seq\"'::regclass), currval('app.\"Chi_id_seq\"'::regclass)", "1|1"),
    ] {
        assert_eq!(rows(&s, sql), expected, "{sql}");
    }
    run(&s, &["INSERT INTO part VALUES (3, 'x'), (30, 'y')"]);
    assert_eq!(rows(&s, "SELECT tableoid::regclass, a FROM part ORDER BY a"), "part1|3 ; partd|30");
    assert_eq!(rows(&s, "SELECT p.tableoid::regclass, q.tableoid::regclass FROM part p LEFT JOIN par q ON q.id = p.a ORDER BY p.a"), "part1|NULL ; partd|NULL");
    for (sql, expected) in [
        ("SELECT 'nope'::regclass", "42P01 relation \"nope\" does not exist"),
        ("SELECT 'nope'::regtype", "42704 type \"nope\" does not exist"),
        ("SELECT 4294967296::oid", "22003"),
        ("SELECT 'x'::oid", "22P02"),
        ("SELECT 1.5::oid", "42846"),
        ("SELECT 5::oid + 1", "42883"),
        ("SELECT 'par'::regclass = 'par'", "22P02"),
        ("SELECT tableoid FROM v", "42703"),
        ("SELECT tableoid FROM (SELECT 1 AS a) x", "42703"),
        ("CREATE TABLE c (ctid int)", "42701 column name \"ctid\" conflicts with a system column name"),
        ("ALTER TABLE par RENAME COLUMN k TO xmin", "42701 column name \"xmin\" conflicts with a system column name"),
        ("ALTER TABLE par ADD tableoid int", "42701 column name \"tableoid\" conflicts with a system column name"),
        ("CREATE TABLE c AS SELECT 1 AS cmin", "42701 column name \"cmin\" conflicts with a system column name"),
        ("CREATE TABLE c (a regclass)", "0A000 type regclass is supported only in expressions, not as a stored value"),
        ("INSERT INTO pg_class (relname) VALUES ('x')", "42501 permission denied: \"pg_class\" is a system catalog"),
        ("DELETE FROM pg_catalog.pg_type", "42501 permission denied: \"pg_type\" is a system catalog"),
        ("UPDATE pg_proc SET proname = 'x'", "42501 permission denied: \"pg_proc\" is a system catalog"),
        ("CREATE TABLE pg_catalog.x (a int)", "42501"),
        ("CREATE TABLE c (a int UNIQUE INCLUDE (b), b int)", "42601"),
        ("SELECT * FROM pg_catalog.par", "42P01 relation \"pg_catalog.par\" does not exist"),
    ] {
        let e = error(&s, sql);
        assert!(e.starts_with(expected), "{sql}: {e}");
    }
}

/// Zapisane wyrażenie nie zna numerów obiektów; `pg_typeof` i `nextval('...'::regclass)` działają dalej.
#[test]
fn stored_expressions_do_not_read_the_catalog() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, SCHEMA);
    let refused = "0A000 cannot read the system catalogs in a stored expression";
    for sql in [
        "CREATE TABLE c (a int CHECK (tableoid > 0))",
        "CREATE TABLE c (a int CHECK (to_regclass('par') IS NOT NULL))",
        "CREATE TABLE c (a text DEFAULT 'par'::regclass::text)",
        "CREATE TABLE c (a oid, b text GENERATED ALWAYS AS (pg_get_userbyid(a)) STORED)",
        "CREATE INDEX ON par (code) WHERE tableoid > 0",
        "CREATE DOMAIN d AS text DEFAULT 'par'::regclass::text",
        "CREATE TRIGGER t2 BEFORE INSERT ON par FOR EACH ROW WHEN (NEW.tableoid > 0) EXECUTE FUNCTION trf()",
        "CREATE FUNCTION f(a text DEFAULT 'par'::regclass::text) RETURNS text LANGUAGE sql AS 'SELECT a'",
        "CREATE TABLE c (a int) PARTITION BY LIST ((a + 'par'::regclass::oid::bigint))",
        "ALTER TABLE par ALTER code SET DEFAULT 'par'::regclass::text",
    ] {
        assert_eq!(error(&s, sql), refused, "{sql}");
    }
    assert!(error(&s, "CREATE VIEW w AS SELECT 'par'::regclass").starts_with("0A000 a view cannot name an object"));
    run(&s, &[
        "CREATE SEQUENCE sq",
        "CREATE TABLE c (a int DEFAULT nextval('sq'::regclass), m mood CHECK (pg_typeof(m)::text = 'mood'), t text DEFAULT pg_typeof(1)::text)",
        "CREATE INDEX ci ON c ((pg_typeof(m)::text))",
        "INSERT INTO c (m) VALUES ('ok')",
        "CREATE VIEW w AS SELECT tableoid AS o, 'pg_class'::regclass AS r, pg_typeof(a) AS t FROM c",
        "CREATE FUNCTION rel() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.t := TG_RELID::regclass::text; RETURN NEW; END'",
        "CREATE TRIGGER rel BEFORE INSERT ON c FOR EACH ROW EXECUTE FUNCTION rel()",
        "INSERT INTO c (m) VALUES ('sad')",
    ]);
    assert_eq!(rows(&s, "SELECT * FROM c ORDER BY a"), "1|ok|integer ; 2|sad|c");
    assert_eq!(rows(&s, "SELECT o = 'c'::regclass, r, t FROM w"), "true|pg_class|integer ; true|pg_class|integer");
    // zmiana nazwy tabeli zmienia jej numer, a widok liczy go od nowa
    run(&s, &["ALTER TABLE c RENAME TO d"]);
    assert_eq!(rows(&s, "SELECT o::regclass FROM w"), "d ; d");
    db.check_integrity().unwrap();
}

#[test]
fn oid_columns() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, &[
        "CREATE TABLE o (id oid PRIMARY KEY, x oid[], n name, c \"char\")",
        "INSERT INTO o VALUES (4294967295, '{1,2}', repeat('n', 63), 'a'), (2, NULL, 'b', 'z'), (10, '{}', '', '')",
        "CREATE INDEX ox ON o (x)",
        "CREATE INDEX oc ON o (n DESC, id)",
    ]);
    assert_eq!(rows(&s, "SELECT id, x, length(n), c FROM o ORDER BY id"), "2|NULL|1|z ; 10|{}|0| ; 4294967295|{1,2}|63|a");
    assert_eq!(rows(&s, "SELECT id FROM o WHERE id > 2 ORDER BY id DESC"), "4294967295 ; 10");
    assert_eq!(rows(&s, "SELECT id FROM o WHERE id = 10::bigint"), "10");
    assert_eq!(s.query("SELECT id FROM o WHERE id = $1", &[Value::BigInt(10)]).unwrap().count(), 1);
    assert_eq!(rows(&s, "SELECT data_type, udt_name FROM information_schema.columns WHERE table_name = 'o' AND column_name = 'id'"), "oid|oid");
    assert_eq!(rows(&s, "SELECT min(id), max(id), count(DISTINCT id) FROM o"), "2|4294967295|3");
    db.check_integrity().unwrap();
}

/// Każdy katalog i widok da się przeczytać w całości, a jego opis w `pg_attribute` zgadza się z kolumnami.
#[test]
fn every_catalog_is_readable() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, SCHEMA);
    let names = try_rows(&s, "SELECT n.nspname || '.' || c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE nspname IN ('pg_catalog', 'information_schema')").unwrap();
    assert!(names.len() > 180, "{}", names.len());
    for name in names {
        let got = s.query(&format!("SELECT * FROM {name}"), &[]).unwrap_or_else(|e| panic!("{name}: {e}"));
        let columns: Vec<_> = got.columns().iter().map(|c| c.name.clone()).collect();
        got.collect::<Result<Vec<_>, _>>().unwrap_or_else(|e| panic!("{name}: {e}"));
        let listed = rows(&s, &format!("SELECT string_agg(attname, ',' ORDER BY attnum) FROM pg_attribute WHERE attrelid = '{name}'::regclass AND attnum > 0"));
        assert_eq!(listed, columns.join(","), "{name}");
    }
}

#[test]
fn what_a_role_and_a_session_see() {
    let db = Db::memory().unwrap();
    let (s, other) = (db.session(), db.session());
    run(&s, SCHEMA);
    run(&s, &["CREATE TEMP TABLE mine (a int)", "ALTER ROLE reader PASSWORD 'sekret'"]);
    assert_eq!(rows(&s, "SELECT count(*) FROM pg_class WHERE relname = 'mine'"), "1");
    assert_eq!(rows(&other, "SELECT count(*) FROM pg_class WHERE relname = 'mine'"), "0");
    assert_eq!(rows(&s, "SELECT rolpassword FROM pg_roles WHERE rolname = 'reader'"), "********");
    run(&other, &["SET ROLE reader"]);
    assert!(error(&other, "SELECT * FROM pg_authid").starts_with("42501"));
    assert!(error(&other, "SELECT * FROM pg_shadow").starts_with("42501"));
    assert_eq!(rows(&other, "SELECT relname FROM pg_class WHERE relname = 'par'"), "par");
    // ścieżka sesji decyduje, które nazwy są widoczne bez schematu
    run(&s, &["SET search_path = app"]);
    assert_eq!(rows(&s, "SELECT 'public.par'::regclass, '\"Chi\"'::regclass, pg_table_is_visible('public.par'::regclass)"), "public.par|\"Chi\"|false");
}

/// Spis jest pamiętany między instrukcjami, więc każda zmiana schematu (także niezatwierdzona i wycofana) musi go unieważnić.
#[test]
fn catalog_follows_changes() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let count = |s: &Session| rows(s, "SELECT count(*) FROM pg_class WHERE relname LIKE 'z%'");
    assert_eq!(count(&s), "0");
    run(&s, &["CREATE TABLE z1 (a int)"]);
    assert_eq!(count(&s), "1");
    let mut tx = db.begin().unwrap();
    tx.execute("CREATE TABLE z2 (a int)", &[]).unwrap();
    let n = |r: jadeite::Rows| r.map(|r| r.unwrap()[0].to_string()).collect::<String>();
    assert_eq!(n(tx.query("SELECT count(*) FROM pg_class WHERE relname LIKE 'z%'", &[]).unwrap()), "2");
    assert_eq!(count(&s), "1");
    tx.rollback();
    assert_eq!(count(&s), "1");
    run(&s, &["CREATE SEQUENCE zs", "INSERT INTO z1 SELECT nextval('zs')"]);
    assert_eq!(rows(&s, "SELECT last_value FROM pg_sequences"), "1");
    run(&s, &["INSERT INTO z1 SELECT nextval('zs')"]);
    assert_eq!(rows(&s, "SELECT last_value FROM pg_sequences"), "2");
}

/// Wszystkie numery obiektów użytkownika poza NOT NULL, które nie ma u nas nazwy.
const NUMBERS: &str = "SELECT 'c', oid, relkind::text FROM pg_class WHERE oid > 16383 UNION ALL SELECT 't', oid, typtype::text FROM pg_type WHERE oid > 16383 \
    UNION ALL SELECT 'p', oid, '' FROM pg_proc WHERE oid > 16383 UNION ALL SELECT 'r', oid, contype::text FROM pg_constraint WHERE contype <> 'n' \
    UNION ALL SELECT 'g', oid, '' FROM pg_trigger UNION ALL SELECT 'n', oid, '' FROM pg_namespace UNION ALL SELECT 'l', oid, '' FROM pg_collation \
    UNION ALL SELECT 'y', oid, '' FROM pg_policy ORDER BY 1, 2";

/// Numer obiektu zostaje po zmianie nazwy, schematu i definicji, a nowy obiekt o starej nazwie dostaje inny.
#[test]
fn numbers_survive_renames() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, SCHEMA);
    run(&s, &["CREATE COLLATION ci (provider = icu, locale = 'und', deterministic = true)", "CREATE CONSTRAINT TRIGGER late AFTER INSERT ON par DEFERRABLE FOR EACH ROW EXECUTE FUNCTION trf()"]);
    let before = rows(&s, NUMBERS);
    let par = rows(&s, "SELECT 'par'::regclass::oid");
    run(&s, &[
        "ALTER TABLE par RENAME TO people",
        "ALTER TABLE people RENAME COLUMN code TO kod",
        "ALTER TABLE people RENAME CONSTRAINT par_code TO people_code",
        "ALTER TABLE people ALTER COLUMN k TYPE bigint",
        "ALTER INDEX tags_i RENAME TO tags_index",
        "ALTER TRIGGER tr ON people RENAME TO first",
        "ALTER POLICY pol ON people RENAME TO policy",
        "ALTER TYPE mood RENAME TO feeling",
        "ALTER TYPE pair SET SCHEMA app",
        "ALTER DOMAIN email RENAME TO mail",
        "ALTER FUNCTION twice(int, int) RENAME TO times",
        "CREATE OR REPLACE FUNCTION times(x int, y int DEFAULT 2) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT y * x'",
        "CREATE OR REPLACE TRIGGER first BEFORE INSERT ON people FOR EACH ROW EXECUTE FUNCTION trf()",
        "ALTER VIEW v RENAME TO v2",
        "CREATE OR REPLACE VIEW v2 AS SELECT id, kod AS code, 1 AS one FROM people",
        "ALTER MATERIALIZED VIEW mv RENAME TO mv2",
        "REFRESH MATERIALIZED VIEW mv2",
        "ALTER COLLATION ci SET SCHEMA app",
        "ALTER SEQUENCE app.\"Chi_id_seq\" RESTART WITH 5",
        "ALTER TABLE app.\"Chi\" SET SCHEMA public",
        "ALTER SCHEMA app RENAME TO app2",
        "COMMENT ON SCHEMA app2 IS 'x'",
        "ALTER TABLE partd RENAME TO rest",
        "TRUNCATE people RESTART IDENTITY CASCADE",
        "REINDEX TABLE people",
        "VACUUM",
    ]);
    assert_eq!(rows(&s, NUMBERS), before);
    assert_eq!(rows(&s, &format!("SELECT {par}::oid::regclass, 'people'::regclass::oid = {par}")), "people|true");
    run(&s, &["DROP TABLE rest", "CREATE TABLE rest (a int)", "CREATE TABLE par (a int)"]);
    assert_eq!(rows(&s, &format!("SELECT count(*) FROM pg_class WHERE oid = {par}")), "1");
    let last = "SELECT max(oid::bigint) = 'par'::regclass::oid::bigint FROM pg_class";
    assert_eq!(rows(&s, last), "true");
    // wycofane utworzenie nic nie zmienia
    let mut tx = s.begin().unwrap();
    tx.execute("CREATE TABLE lost (a int PRIMARY KEY)", &[]).unwrap();
    tx.rollback();
    assert_eq!(rows(&s, last), "true");
}

/// Pliki sprzed numerów: numer pochodzi z nazwy i zostaje na stałe przy pierwszej zmianie obiektu.
#[test]
fn older_files_keep_their_numbers() {
    for name in ["format24.jdt", "format25.jdt", "format26.jdt", "format29_partitions.jdt", "format29_policies.jdt"] {
        let source = fixture().with_file_name(name);
        assert!(source.exists(), "{name}");
        let path = std::env::temp_dir().join(format!("jadeite-numbers-{}-{name}", std::process::id()));
        std::fs::copy(source, &path).unwrap();
        let open = || Db::open(&path).unwrap();
        let db = open();
        let before = rows(&db.session(), NUMBERS);
        db.close().unwrap();
        let db = open();
        {
            let s = db.session();
            assert_eq!(rows(&s, NUMBERS), before, "{name}");
            let tables = try_rows(&s, "SELECT oid::regclass::text FROM pg_class WHERE relkind IN ('r', 'p') AND oid > 16383 ORDER BY oid").unwrap();
            assert!(!tables.is_empty(), "{name}");
            for (i, t) in tables.iter().enumerate() {
                run(&s, &[&format!("ALTER TABLE {t} RENAME TO renamed_{i}")]);
            }
            run(&s, &["ALTER SCHEMA public RENAME TO old", "CREATE SCHEMA public"]);
            // jak w PostgreSQL: stały numer zostaje przy dawnym `public`, a nowy dostaje własny
            assert_eq!(rows(&s, "SELECT 'old'::regnamespace::oid, 'public'::regnamespace::oid >= 16384"), "2200|true", "{name}");
            let now = rows(&s, NUMBERS);
            let left: Vec<_> = now.split(" ; ").filter(|l| !before.split(" ; ").any(|b| b == *l)).collect();
            assert_eq!((left.len(), now.split(" ; ").count()), (1, before.split(" ; ").count() + 1), "{name}: {left:?}");
        }
        db.check_integrity().unwrap();
        let before = rows(&db.session(), NUMBERS);
        db.close().unwrap();
        let db = open();
        assert_eq!(rows(&db.session(), NUMBERS), before, "{name}");
        db.close().unwrap();
        std::fs::remove_file(&path).unwrap();
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    }
}

fn fixture() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format29_oids.jdt")
}

#[test]
fn format29_oids_open() {
    let path = std::env::temp_dir().join(format!("jadeite-oids-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    let db = Db::open(&path).unwrap();
    let s = db.session();
    assert_eq!(rows(&s, "SELECT * FROM o ORDER BY id"), "2|{4294967295,NULL}|a ; 4294967295|NULL|b");
    assert_eq!(rows(&s, "SELECT id FROM o WHERE x = '{4294967295,NULL}'"), "2");
    assert_eq!(rows(&s, "SELECT * FROM w"), "pg_class|{text}|text ; pg_class|{text}|text");
    drop(s);
    db.check_integrity().unwrap();
    db.close().unwrap();
    std::fs::remove_file(&path).unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

#[test]
#[ignore = "zapisuje plik wzorcowy; uruchamiać tylko przy zmianie formatu"]
fn write_format29_oids() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    run(&db.session(), &[
        "CREATE TABLE o (id oid PRIMARY KEY, x oid[], t text)",
        "CREATE INDEX ox ON o (x)",
        "INSERT INTO o VALUES (2, '{4294967295,NULL}', 'a'), (4294967295, NULL, 'b')",
        "CREATE VIEW w AS SELECT 'pg_class'::regclass AS r, '{text}'::regtype[]::text AS a, pg_typeof(t) AS t FROM o",
    ]);
    db.close().unwrap();
}

fn numbers_fixture() -> std::path::PathBuf {
    fixture().with_file_name("format29_numbers.jdt")
}

#[test]
fn format29_numbers_open() {
    let path = std::env::temp_dir().join(format!("jadeite-numbers29-{}.jdt", std::process::id()));
    std::fs::copy(numbers_fixture(), &path).unwrap();
    let db = Db::open(&path).unwrap();
    let s = db.session();
    // tabela, jej klucz główny i widok; `b` powstała jako `a`, a druga `a` później
    let list = "SELECT relname, oid FROM pg_class WHERE relkind IN ('r', 'v') AND oid > 16383 ORDER BY oid";
    assert_eq!(rows(&s, list), "b|16384 ; v|16390 ; a|16394");
    assert_eq!(rows(&s, "SELECT 'a[]'::regtype::oid, 'mood'::regtype::oid, 'mood[]'::regtype::oid, 'late'::regnamespace::oid, 'public'::regnamespace::oid"), "16395|16396|16397|16392|2200");
    run(&s, &["CREATE TABLE c (a int)"]);
    assert_eq!(rows(&s, "SELECT 'c'::regclass::oid"), "16398");
    drop(s);
    db.check_integrity().unwrap();
    db.close().unwrap();
    std::fs::remove_file(&path).unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

#[test]
#[ignore = "zapisuje plik wzorcowy; uruchamiać tylko przy zmianie formatu"]
fn write_format29_numbers() {
    let _ = std::fs::remove_file(numbers_fixture());
    let db = Db::open(numbers_fixture()).unwrap();
    run(&db.session(), &[
        "CREATE TABLE a (id int PRIMARY KEY)",
        "ALTER TABLE a RENAME TO b",
        "CREATE VIEW v AS SELECT * FROM b",
        "CREATE SCHEMA late",
        "CREATE TABLE a (id int)",
        "CREATE TYPE mood AS ENUM ('ok')",
    ]);
    db.close().unwrap();
}

/// `UNIQUE (...) INCLUDE (...)`: kolumny z INCLUDE są w indeksie, ale nie pilnuje się ich unikalności.
#[test]
fn unique_with_included_columns() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, &[
        "CREATE TABLE u (id int PRIMARY KEY, a int, b text, c int, UNIQUE (a) INCLUDE (b), CONSTRAINT uc UNIQUE NULLS NOT DISTINCT (c) INCLUDE (b, a) DEFERRABLE)",
        "INSERT INTO u VALUES (1, 1, 'x', 1), (2, 2, 'x', NULL)",
        "ALTER TABLE u ADD d int DEFAULT 5, ADD UNIQUE (id, d) INCLUDE (c)",
        "CREATE TABLE k (a int REFERENCES u (a) ON UPDATE CASCADE)",
        "INSERT INTO k VALUES (1)",
    ]);
    assert_eq!(rows(&s, "SELECT conname, pg_get_constraintdef(oid), conkey FROM pg_constraint WHERE conrelid = 'u'::regclass AND contype = 'u' ORDER BY 1"),
        "u_a_b_key|UNIQUE (a) INCLUDE (b)|{2} ; u_id_d_c_key|UNIQUE (id, d) INCLUDE (c)|{1,5} ; uc|UNIQUE NULLS NOT DISTINCT (c) INCLUDE (b, a) DEFERRABLE|{4}");
    assert!(rows(&s, "EXPLAIN SELECT b FROM u WHERE a = 1").contains("u_a_b_key"));
    assert_eq!(rows(&s, "SELECT b FROM u WHERE a = 1"), "x");
    for (sql, expected) in [
        ("INSERT INTO u VALUES (3, 1, 'other', 7)", "23505 duplicate key value violates unique constraint \"u_a_b_key\""),
        ("INSERT INTO u VALUES (3, 3, 'y', NULL)", "23505 duplicate key value violates unique constraint \"uc\""),
        ("CREATE TABLE w (a int, UNIQUE (a) INCLUDE (nope))", "42703 column \"nope\""),
        ("CREATE TABLE w (a int, b int, PRIMARY KEY (a) INCLUDE (b))", "0A000"),
        ("INSERT INTO u VALUES (4, 4, 'y', 4) ON CONFLICT (a, b) DO NOTHING", "42P10"),
    ] {
        let e = error(&s, sql);
        assert!(e.starts_with(expected), "{sql}: {e}");
    }
    assert_eq!(rows(&s, "INSERT INTO u VALUES (5, 1, 'new', 9) ON CONFLICT (a) DO UPDATE SET b = excluded.b, a = 11"), "1");
    assert_eq!(rows(&s, "SELECT a FROM k"), "11");
    run(&s, &[
        "CREATE TABLE l (LIKE u INCLUDING INDEXES)",
        "ALTER TABLE u DROP COLUMN b CASCADE",
        "CREATE TABLE p (a int, b int, UNIQUE (a) INCLUDE (b)) PARTITION BY RANGE (a)",
        "CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (10)",
        "INSERT INTO p VALUES (1, 1)",
    ]);
    assert_eq!(rows(&s, "SELECT pg_get_indexdef('l_a_b_key'::regclass)"), "CREATE UNIQUE INDEX l_a_b_key ON public.l USING btree (a) INCLUDE (b)");
    // kolumna z INCLUDE usunięta: razem z nią ograniczenie, jak w PostgreSQL
    assert_eq!(rows(&s, "SELECT conname FROM pg_constraint WHERE conrelid = 'u'::regclass AND contype = 'u'"), "u_id_d_c_key");
    assert!(error(&s, "INSERT INTO p VALUES (1, 2)").contains("p1_a_b_key"));
    db.check_integrity().unwrap();
}
