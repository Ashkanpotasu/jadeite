//! Testy domen użytkownika (`CREATE DOMAIN`, `ALTER DOMAIN`, `DROP DOMAIN`, 0.10.0, 22b2, format 26).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::{Db, Value};

fn temp(name: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("jadeite-domains-{}-{name}-{n}.jdt", std::process::id()))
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

fn err_code_params(db: &Db, sql: &str, params: &[Value]) -> String {
    match db.execute(sql, params) {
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
fn domain_crud_casts_and_defaults() {
    let (db, path) = open("crud");
    db.execute("CREATE DOMAIN posint AS integer CHECK (VALUE > 0)", &[]).unwrap();
    db.execute("CREATE DOMAIN posint_def integer DEFAULT 7 CHECK (VALUE > 0)", &[]).unwrap();
    db.execute("CREATE DOMAIN posint_nn AS integer NOT NULL CHECK (VALUE > 0)", &[]).unwrap();
    db.execute("CREATE DOMAIN short5 AS varchar(5) CONSTRAINT len_ok CHECK (length(VALUE) >= 2)", &[]).unwrap();

    // Rzutowania i wyrażenia
    assert_eq!(rows(&db, "SELECT 5::posint, NULL::posint"), ["5|NULL"]);
    assert_eq!(query_err_code(&db, "SELECT 0::posint"), "23514");
    assert_eq!(query_err_code(&db, "SELECT (-1)::posint"), "23514");
    assert_eq!(query_err_code(&db, "SELECT NULL::posint_nn"), "23502");
    assert_eq!(rows(&db, "SELECT 'abcdef'::short5"), ["abcde"]);
    assert_eq!(query_err_code(&db, "SELECT 'a'::short5"), "23514");
    assert_eq!(rows(&db, "SELECT COALESCE(NULL, 5::posint)"), ["5"]);
    assert_eq!(rows(&db, "SELECT 5::posint + 3, abs((-5)::int::integer)"), ["8|5"]);

    // Błąd przy konflikcie NULL / NOT NULL i duplikacie
    assert_eq!(err_code(&db, "CREATE DOMAIN bad_nn AS int NULL NOT NULL"), "42601");
    assert_eq!(err_code(&db, "CREATE DOMAIN posint AS int"), "42710");

    // Tabela, domyślne, cached shared_insert, UPDATE, LEFT JOIN NULL rzutowany na NOT NULL domenę
    db.execute("CREATE TABLE items (id int PRIMARY KEY, n posint, d posint_def, s short5)", &[]).unwrap();
    db.execute("INSERT INTO items (id, n, s) VALUES (1, 10, 'hello')", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id, n, d, s FROM items"), ["1|10|7|hello"]);

    // Wielokrotny cached insert z parametrami
    db.execute("INSERT INTO items VALUES ($1, $2, $3, $4)", &[Value::Integer(2), Value::Integer(3), Value::Integer(4), Value::Text("abc".into())]).unwrap();
    assert_eq!(err_code_params(&db, "INSERT INTO items VALUES ($1, $2, $3, $4)", &[Value::Integer(3), Value::Integer(-1), Value::Integer(4), Value::Text("abc".into())]), "23514");
    assert_eq!(err_code_params(&db, "INSERT INTO items VALUES ($1, $2, $3, $4)", &[Value::Integer(3), Value::Integer(1), Value::Integer(4), Value::Text("toolong".into())]), "22001");

    // INSERT ... SELECT
    assert_eq!(err_code(&db, "INSERT INTO items (id, n) SELECT 9, -2"), "23514");

    // UPDATE po PK i wielowierszowy
    assert_eq!(err_code(&db, "UPDATE items SET n = 0 WHERE id = 1"), "23514");
    db.execute("UPDATE items SET d = DEFAULT WHERE id = 2", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id, d FROM items WHERE id = 2"), ["2|7"]);

    // LEFT JOIN NULL::posint_nn
    db.execute("CREATE TABLE l (id int PRIMARY KEY)", &[]).unwrap();
    db.execute("INSERT INTO l VALUES (1)", &[]).unwrap();
    assert_eq!(query_err_code(&db, "SELECT i.n::posint_nn FROM l LEFT JOIN items i ON i.id = 999"), "23502");

    // MERGE
    db.execute("CREATE TABLE src (id int PRIMARY KEY, n int)", &[]).unwrap();
    db.execute("INSERT INTO src VALUES (1, -9), (10, 5)", &[]).unwrap();
    assert_eq!(err_code(&db, "MERGE INTO items t USING src s ON t.id = s.id WHEN MATCHED THEN UPDATE SET n = s.n WHEN NOT MATCHED THEN INSERT (id, n) VALUES (s.id, s.n)"), "23514");

    // ON CONFLICT DO UPDATE
    assert_eq!(err_code(&db, "INSERT INTO items (id, n) VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET n = -1"), "23514");

    // Indeks B-drzewa i UNIQUE na kolumnie domenowej
    db.execute("CREATE INDEX items_n_idx ON items (n)", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id FROM items WHERE n = 10"), ["1"]);

    // Trwałość po ponownym otwarciu
    db.check_integrity().unwrap();
    drop(db);
    let db = Db::open(&path).unwrap();
    assert_eq!(rows(&db, "SELECT id, n, d, s FROM items ORDER BY id"), ["1|10|7|hello", "2|3|7|abc"]);
    assert_eq!(err_code(&db, "INSERT INTO items (id, n) VALUES (5, -5)"), "23514");
    db.check_integrity().unwrap();
    drop(db);
    remove(&path);
}

#[test]
fn domain_nesting_collation_enum_and_arrays() {
    let (db, path) = open("nested");
    db.execute("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)", &[]).unwrap();
    db.execute("CREATE DOMAIN d1 AS integer DEFAULT 10 CHECK (VALUE > 0)", &[]).unwrap();
    db.execute("CREATE DOMAIN d2 AS d1 CHECK (VALUE <= 100)", &[]).unwrap();
    db.execute("CREATE DOMAIN d3 AS d2 NOT NULL CHECK (VALUE % 2 = 0)", &[]).unwrap();

    db.execute("CREATE TABLE nt (id int PRIMARY KEY, v d3)", &[]).unwrap();
    db.execute("INSERT INTO nt (id) VALUES (1)", &[]).unwrap(); // dziedziczy DEFAULT 10 z d1
    assert_eq!(rows(&db, "SELECT id, v FROM nt"), ["1|10"]);
    assert_eq!(err_code(&db, "INSERT INTO nt VALUES (2, NULL)"), "23502");
    assert_eq!(err_code(&db, "INSERT INTO nt VALUES (2, -2)"), "23514");
    assert_eq!(err_code(&db, "INSERT INTO nt VALUES (2, 102)"), "23514");
    assert_eq!(err_code(&db, "INSERT INTO nt VALUES (2, 11)"), "23514");

    // Dziedziczenie COLLATE
    db.execute("CREATE DOMAIN ci_text AS text COLLATE ci CHECK (VALUE <> '')", &[]).unwrap();
    db.execute("CREATE TABLE ct (id int PRIMARY KEY, s ci_text)", &[]).unwrap();
    db.execute("INSERT INTO ct VALUES (1, 'Hello'), (2, 'world')", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id FROM ct WHERE s = 'hello'"), ["1"]);

    // Domena nad ENUM (jak w PG 19, funkcje enum_* wymagają jawnego rzutowania na enum)
    db.execute("CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')", &[]).unwrap();
    db.execute("CREATE DOMAIN good_mood AS mood CHECK (VALUE >= 'ok'::mood)", &[]).unwrap();
    assert_eq!(query_err_code(&db, "SELECT enum_first(NULL::good_mood)"), "42883");
    assert_eq!(query_err_code(&db, "SELECT enum_last(NULL::good_mood)"), "42883");
    assert_eq!(query_err_code(&db, "SELECT enum_range(NULL::good_mood)"), "42883");
    assert_eq!(rows(&db, "SELECT 'happy'::good_mood, enum_first(NULL::good_mood::mood), enum_last(NULL::good_mood::mood), enum_range(NULL::good_mood::mood)"), ["happy|sad|happy|{sad,ok,happy}"]);
    assert_eq!(query_err_code(&db, "SELECT 'sad'::good_mood"), "23514");

    // Domena nad tablicą + GIN
    db.execute("CREATE DOMAIN int_arr AS integer[] CHECK (cardinality(VALUE) >= 1)", &[]).unwrap();
    db.execute("CREATE TABLE at (id int PRIMARY KEY, a int_arr)", &[]).unwrap();
    db.execute("CREATE INDEX at_gin ON at USING gin (a)", &[]).unwrap();
    db.execute("INSERT INTO at VALUES (1, ARRAY[1, 2, 3])", &[]).unwrap();
    assert_eq!(err_code(&db, "INSERT INTO at VALUES (2, ARRAY[]::int[])"), "23514");
    assert_eq!(rows(&db, "SELECT id FROM at WHERE a @> ARRAY[2]"), ["1"]);
    // Tablica domen nad tablicą jest odrzucana (0A000)
    assert_eq!(err_code(&db, "CREATE TABLE bad_arr (a int_arr[])"), "0A000");

    // Tablica domen (posint[])
    db.execute("CREATE DOMAIN p_nn AS integer NOT NULL CHECK (VALUE > 0)", &[]).unwrap();
    db.execute("CREATE TABLE ad (id int PRIMARY KEY, a p_nn[])", &[]).unwrap();
    db.execute("INSERT INTO ad VALUES (1, ARRAY[1, 2])", &[]).unwrap();
    db.execute("INSERT INTO ad VALUES (2, NULL)", &[]).unwrap();
    assert_eq!(err_code(&db, "INSERT INTO ad VALUES (3, ARRAY[1, -2])"), "23514");
    assert_eq!(err_code(&db, "INSERT INTO ad VALUES (3, ARRAY[1, NULL])"), "23502");
    assert_eq!(err_code(&db, "UPDATE ad SET a[5] = 1 WHERE id = 1"), "23502");

    // Domena nad tablicą domen
    db.execute("CREATE DOMAIN p_list AS p_nn[] CHECK (cardinality(VALUE) >= 1)", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT ARRAY[1, 2]::p_list"), ["{1,2}"]);
    assert_eq!(query_err_code(&db, "SELECT ARRAY[]::p_list"), "23514");
    assert_eq!(query_err_code(&db, "SELECT ARRAY[1, -1]::p_list"), "23514");

    // information_schema: domeny i kolumny rozpakowują domenę o jeden poziom (jak PG 19)
    assert_eq!(
        rows(&db, "SELECT domain_name, data_type, udt_name FROM information_schema.domains WHERE domain_name IN ('d2', 'int_arr') ORDER BY domain_name"),
        ["d2|USER-DEFINED|d1", "int_arr|integer[]|_int4"]
    );
    assert_eq!(
        rows(&db, "SELECT data_type, domain_name, udt_name FROM information_schema.columns WHERE table_name = 'nt' AND column_name = 'v'"),
        ["USER-DEFINED|d3|d2"]
    );

    // Jadeite nadal waliduje ALTER DOMAIN na tabelach z kolumną tablicy domen (p_nn[])
    assert_eq!(err_code(&db, "ALTER DOMAIN p_nn ADD CONSTRAINT p_nn_max CHECK (VALUE <= 1)"), "23514");
    db.execute("ALTER DOMAIN p_nn ADD CONSTRAINT p_nn_max CHECK (VALUE <= 1) NOT VALID", &[]).unwrap();
    assert_eq!(err_code(&db, "ALTER DOMAIN p_nn VALIDATE CONSTRAINT p_nn_max"), "23514");
    db.execute("ALTER DOMAIN p_nn DROP CONSTRAINT p_nn_max", &[]).unwrap();

    db.check_integrity().unwrap();
    drop(db);
    remove(&path);
}

#[test]
fn domain_alter_drop_schemas_triggers_and_fk() {
    let (db, path) = open("alter");
    db.execute("CREATE DOMAIN pos AS integer CHECK (VALUE > 0)", &[]).unwrap();
    db.execute("CREATE TABLE t (id int PRIMARY KEY, x pos)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, 10), (2, 20)", &[]).unwrap();

    // ADD CONSTRAINT [NOT VALID] + VALIDATE + RENAME + DROP
    assert_eq!(err_code(&db, "ALTER DOMAIN pos ADD CONSTRAINT lt15 CHECK (VALUE < 15)"), "23514");
    db.execute("ALTER DOMAIN pos ADD CONSTRAINT lt15 CHECK (VALUE < 15) NOT VALID", &[]).unwrap();
    assert_eq!(err_code(&db, "INSERT INTO t VALUES (3, 18)"), "23514");
    assert_eq!(err_code(&db, "ALTER DOMAIN pos VALIDATE CONSTRAINT lt15"), "23514");
    db.execute("ALTER DOMAIN pos RENAME CONSTRAINT lt15 TO under_15", &[]).unwrap();
    db.execute("ALTER DOMAIN pos DROP CONSTRAINT under_15", &[]).unwrap();
    db.execute("ALTER DOMAIN pos DROP CONSTRAINT IF EXISTS no_such", &[]).unwrap();
    assert_eq!(err_code(&db, "ALTER DOMAIN pos DROP CONSTRAINT no_such"), "42704");

    // SET/DROP NOT NULL i SET/DROP DEFAULT
    db.execute("INSERT INTO t VALUES (3, NULL)", &[]).unwrap();
    assert_eq!(err_code(&db, "ALTER DOMAIN pos SET NOT NULL"), "23502");
    db.execute("DELETE FROM t WHERE id = 3", &[]).unwrap();
    db.execute("ALTER DOMAIN pos SET NOT NULL", &[]).unwrap();
    assert_eq!(err_code(&db, "INSERT INTO t VALUES (4, NULL)"), "23502");
    db.execute("ALTER DOMAIN pos DROP NOT NULL", &[]).unwrap();
    db.execute("ALTER DOMAIN pos SET DEFAULT 99", &[]).unwrap();
    db.execute("INSERT INTO t (id) VALUES (5)", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id, x FROM t WHERE id = 5"), ["5|99"]);
    db.execute("ALTER DOMAIN pos DROP DEFAULT", &[]).unwrap();

    // ALTER TABLE ADD COLUMN z NULL na niepustej tabeli + domena NOT NULL
    db.execute("CREATE DOMAIN req_i AS int NOT NULL", &[]).unwrap();
    assert_eq!(err_code(&db, "ALTER TABLE t ADD COLUMN r req_i"), "23502");
    // ALTER TABLE ALTER COLUMN TYPE z text na domenę z ograniczeniem
    db.execute("CREATE TABLE raw_t (id int PRIMARY KEY, v text)", &[]).unwrap();
    db.execute("INSERT INTO raw_t VALUES (1, '-3')", &[]).unwrap();
    assert_eq!(err_code(&db, "ALTER TABLE raw_t ALTER COLUMN v TYPE pos USING v::int"), "23514");

    // BEFORE trigger zmieniający NEW na niepoprawną wartość domeny
    db.execute("CREATE FUNCTION bad_trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.x := -1; RETURN NEW; END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER t_bad BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION bad_trg()", &[]).unwrap();
    assert_eq!(err_code(&db, "INSERT INTO t VALUES (10, 5)"), "23514");
    db.execute("DROP TRIGGER t_bad ON t", &[]).unwrap();

    // FK ON DELETE SET DEFAULT na domenie
    db.execute("CREATE TABLE parent (id int PRIMARY KEY)", &[]).unwrap();
    db.execute("INSERT INTO parent VALUES (1)", &[]).unwrap();
    db.execute("CREATE DOMAIN fk_dom AS int DEFAULT 1 CHECK (VALUE > 0)", &[]).unwrap();
    db.execute("CREATE TABLE child (id int PRIMARY KEY, pid fk_dom REFERENCES parent(id) ON DELETE SET DEFAULT)", &[]).unwrap();
    db.execute("INSERT INTO child VALUES (1, 1)", &[]).unwrap();
    db.execute("ALTER DOMAIN fk_dom SET DEFAULT -5", &[]).unwrap();
    assert_eq!(err_code(&db, "DELETE FROM parent WHERE id = 1"), "23514");

    // Zły rodzaj obiektu (42809)
    db.execute("CREATE TYPE e_only AS ENUM ('a')", &[]).unwrap();
    assert_eq!(err_code(&db, "ALTER DOMAIN e_only SET NOT NULL"), "42809");
    assert_eq!(err_code(&db, "DROP DOMAIN e_only"), "42809");
    assert_eq!(err_code(&db, "ALTER TYPE pos ADD VALUE 'x'"), "42809");

    // Schematy, widoki, RENAME TO, SET SCHEMA, DROP DOMAIN CASCADE
    db.execute("CREATE SCHEMA dsch", &[]).unwrap();
    db.execute("CREATE VIEW v_t AS SELECT id, x FROM t", &[]).unwrap();
    db.execute("ALTER DOMAIN pos RENAME TO positive_int", &[]).unwrap();
    db.execute("ALTER DOMAIN positive_int SET SCHEMA dsch", &[]).unwrap();
    assert_eq!(err_code(&db, "DROP DOMAIN dsch.positive_int"), "2BP01");
    assert_eq!(rows(&db, "SELECT domain_schema, domain_name FROM information_schema.column_domain_usage WHERE table_name = 't' AND column_name = 'x'"), ["dsch|positive_int"]);
    assert_eq!(rows(&db, "SELECT domain_schema, domain_name, udt_name FROM information_schema.columns WHERE table_name = 'v_t' AND column_name = 'x'"), ["dsch|positive_int|int4"]);
    db.execute("DROP SCHEMA dsch CASCADE", &[]).unwrap();
    db.check_integrity().unwrap();
    drop(db);
    remove(&path);
}

#[test]
fn domain_functions_plpgsql_and_info_schema() {
    let (db, path) = open("funcs");
    db.execute("CREATE DOMAIN age_d AS integer DEFAULT 18 CHECK (VALUE >= 0 AND VALUE <= 150)", &[]).unwrap();
    db.execute("CREATE DOMAIN nn_d AS integer NOT NULL CHECK (VALUE > 0)", &[]).unwrap();
    db.execute("CREATE FUNCTION check_age(a age_d) RETURNS age_d LANGUAGE sql AS $$ SELECT a $$", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT check_age(25)"), ["25"]);
    assert_eq!(query_err_code(&db, "SELECT check_age(-1)"), "23514");

    // PL/pgSQL: domyślna wartość domeny i NOT NULL przy wejściu do bloku
    db.execute(
        "CREATE FUNCTION pl_dom_default() RETURNS integer LANGUAGE plpgsql AS $$ DECLARE x age_d; BEGIN RETURN x; END $$",
        &[],
    )
    .unwrap();
    assert_eq!(rows(&db, "SELECT pl_dom_default()"), ["18"]);

    db.execute(
        "CREATE FUNCTION pl_dom_nn() RETURNS integer LANGUAGE plpgsql AS $$ DECLARE x nn_d; BEGIN RETURN x; END $$",
        &[],
    )
    .unwrap();
    assert_eq!(query_err_code(&db, "SELECT pl_dom_nn()"), "23502");

    db.execute(
        "CREATE FUNCTION pl_dom_assign(v int) RETURNS age_d LANGUAGE plpgsql AS $$ DECLARE x age_d; BEGIN x := v; RETURN x; END $$",
        &[],
    )
    .unwrap();
    assert_eq!(rows(&db, "SELECT pl_dom_assign(30)"), ["30"]);
    assert_eq!(query_err_code(&db, "SELECT pl_dom_assign(200)"), "23514");

    // Funkcja użytkownika w CHECK domeny + zależność DROP FUNCTION
    db.execute("CREATE FUNCTION is_even_fn(n int) RETURNS boolean IMMUTABLE LANGUAGE sql AS $$ SELECT n % 2 = 0 $$", &[]).unwrap();
    db.execute("CREATE DOMAIN even_d AS integer CONSTRAINT even_chk CHECK (is_even_fn(VALUE))", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT 4::even_d"), ["4"]);
    assert_eq!(query_err_code(&db, "SELECT 3::even_d"), "23514");
    assert_eq!(err_code(&db, "DROP FUNCTION is_even_fn(int)"), "2BP01");

    // information_schema
    assert_eq!(
        rows(&db, "SELECT domain_name, data_type, domain_default, udt_name FROM information_schema.domains ORDER BY domain_name"),
        [
            "age_d|integer|18|int4",
            "even_d|integer|NULL|int4",
            "nn_d|integer|NULL|int4",
        ]
    );
    assert_eq!(
        rows(&db, "SELECT constraint_name, domain_name FROM information_schema.domain_constraints ORDER BY domain_name"),
        ["age_d_check|age_d", "even_chk|even_d", "nn_d_check|nn_d"]
    );
    assert_eq!(
        rows(&db, "SELECT constraint_name, check_clause FROM information_schema.check_constraints WHERE constraint_name = 'even_chk'"),
        ["even_chk|(is_even_fn(VALUE))"]
    );

    db.execute("DROP FUNCTION is_even_fn(int) CASCADE", &[]).unwrap();
    db.check_integrity().unwrap();
    drop(db);
    remove(&path);
}
