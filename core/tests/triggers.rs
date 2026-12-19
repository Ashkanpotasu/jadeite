//! Wyzwalacze `BEFORE ... FOR EACH ROW` (0.9.0, 21e).

use jadeite::{Db, Error, SqlError, Value};

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    for s in setup {
        db.execute(s, &[]).unwrap_or_else(|e| panic!("{s}: {e}"));
    }
    db
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    let text = |v: &Value| if matches!(v, Value::Null) { "NULL".to_string() } else { v.to_string() };
    let all = db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    all.map(|r| r.unwrap_or_else(|e| panic!("{sql}: {e}")).into_values().iter().map(text).collect::<Vec<_>>().join("|")).collect()
}

fn one(db: &Db, sql: &str) -> String {
    let all = rows(db, sql);
    assert_eq!(all.len(), 1, "{sql}");
    all[0].clone()
}

fn exec(db: &Db, sql: &str) -> u64 {
    db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn fail(db: &Db, sql: &str) -> SqlError {
    let done = if sql.starts_with("SELECT") {
        db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map(drop)
    } else {
        db.execute(sql, &[]).map(drop)
    };
    match done.map(|()| panic!("no error: {sql}")).unwrap_err() {
        Error::Sql(e) => *e,
        e => panic!("{sql}: {e}"),
    }
}

#[test]
fn set_updated_at_example() {
    let db = db(&[
        "CREATE TABLE items (id INT PRIMARY KEY, name TEXT, updated_at TIMESTAMP)",
        "CREATE FUNCTION set_updated_at() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           NEW.updated_at := now();
           RETURN NEW;
         END $$",
        "CREATE TRIGGER trg_items_updated BEFORE UPDATE ON items FOR EACH ROW EXECUTE FUNCTION set_updated_at()",
        "INSERT INTO items VALUES (1, 'a', NULL), (2, 'x', NULL)",
    ]);
    assert_eq!(rows(&db, "SELECT id, updated_at FROM items ORDER BY id"), ["1|NULL", "2|NULL"]);
    assert_eq!(exec(&db, "UPDATE items SET name = 'b'"), 2);
    let ts = rows(&db, "SELECT updated_at FROM items ORDER BY id");
    assert_ne!(ts[0], "NULL");
    assert_eq!(ts[0], ts[1], "both rows in one UPDATE must share the same transaction now()");
}

#[test]
fn before_insert_modifies_before_constraints_and_indexes() {
    let db = db(&[
        "CREATE TABLE users (id INT PRIMARY KEY, email TEXT NOT NULL UNIQUE CHECK (email = lower(email)), role TEXT)",
        "CREATE INDEX users_role_ix ON users (role)",
        "CREATE FUNCTION normalize_user() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           NEW.email := lower(trim(NEW.email));
           IF NEW.role IS NULL THEN
             NEW.role := 'member';
           END IF;
           RETURN NEW;
         END $$",
        "CREATE TRIGGER trg_norm BEFORE INSERT OR UPDATE ON users FOR EACH ROW EXECUTE FUNCTION normalize_user()",
    ]);
    assert_eq!(rows(&db, "INSERT INTO users VALUES (1, '  ALICE@Example.COM  ', NULL) RETURNING id, email, role"), ["1|alice@example.com|member"]);
    assert_eq!(rows(&db, "SELECT email, role FROM users WHERE role = 'member'"), ["alice@example.com|member"]);
    // po normalizacji duplikuje się UNIQUE
    assert_eq!(fail(&db, "INSERT INTO users VALUES (2, 'alice@example.com', 'admin')").code, "23505");
    assert_eq!(fail(&db, "INSERT INTO users VALUES (2, '  ALICE@example.com  ', 'admin')").code, "23505");
    // UPDATE modyfikuje indeks i CHECK
    assert_eq!(rows(&db, "UPDATE users SET email = ' BOB@EXAMPLE.COM ', role = 'admin' WHERE id = 1 RETURNING email, role"), ["bob@example.com|admin"]);
    assert_eq!(rows(&db, "SELECT id FROM users WHERE role = 'member'"), Vec::<String>::new());
    assert_eq!(rows(&db, "SELECT id FROM users WHERE role = 'admin'"), ["1"]);
    db.check_integrity().unwrap();
}

#[test]
fn return_null_skips_row_everywhere() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE FUNCTION skip_even() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF TG_OP = 'DELETE' THEN
             IF OLD.v < 0 THEN RETURN NULL; END IF;
             RETURN OLD;
           END IF;
           IF NEW.v % 2 = 0 THEN
             RETURN NULL;
           END IF;
           RETURN NEW;
         END $$",
        "CREATE TRIGGER trg_skip BEFORE INSERT OR UPDATE OR DELETE ON t FOR EACH ROW EXECUTE FUNCTION skip_even()",
    ]);
    assert_eq!(rows(&db, "INSERT INTO t VALUES (1, 1), (2, 2), (3, 3), (4, 4) RETURNING id, v"), ["1|1", "3|3"]);
    assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|1", "3|3"]);
    // ON CONFLICT DO UPDATE: trigger BEFORE INSERT pomija wiersz z parzystym v zanim dojdzie do sprawdzenia konfliktu
    assert_eq!(exec(&db, "INSERT INTO t VALUES (1, 10) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v"), 0);
    assert_eq!(one(&db, "SELECT v FROM t WHERE id = 1"), "1");
    // gdy BEFORE INSERT przepuści, trigger BEFORE UPDATE pomija aktualizację dla parzystej nowej wartości
    assert_eq!(exec(&db, "INSERT INTO t VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v + 1"), 0);
    assert_eq!(one(&db, "SELECT v FROM t WHERE id = 1"), "1");
    assert_eq!(rows(&db, "INSERT INTO t VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v + 2 RETURNING id, v"), ["1|7"]);
    assert_eq!(one(&db, "SELECT v FROM t WHERE id = 1"), "7");
    // UPDATE
    assert_eq!(rows(&db, "UPDATE t SET v = v + 1 WHERE id = 1 RETURNING id, v"), Vec::<String>::new());
    assert_eq!(one(&db, "SELECT v FROM t WHERE id = 1"), "7");
    assert_eq!(rows(&db, "UPDATE t SET v = -5 WHERE id = 3 RETURNING id, v"), ["3|-5"]);
    // DELETE: wiersz z v < 0 zostaje pominięty, drugi usunięty
    assert_eq!(rows(&db, "DELETE FROM t RETURNING id"), ["1"]);
    assert_eq!(rows(&db, "SELECT id, v FROM t"), ["3|-5"]);
    // DELETE bez WHERE też musi uruchamiać wyzwalacze
    assert_eq!(exec(&db, "DELETE FROM t"), 0);
    assert_eq!(rows(&db, "SELECT id, v FROM t"), ["3|-5"]);
    db.check_integrity().unwrap();
}

#[test]
fn firing_order_chaining_and_short_circuit() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, s TEXT)",
        "CREATE FUNCTION step_fn() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           NEW.s := NEW.s || TG_ARGV[0];
           IF TG_ARGV[0] = 'B' AND NEW.id = 2 THEN
             RETURN NULL;
           END IF;
           RETURN NEW;
         END $$",
        "CREATE TRIGGER trg_c BEFORE INSERT ON t FOR EACH ROW WHEN (NEW.s = 'xAB') EXECUTE FUNCTION step_fn('C')",
        "CREATE TRIGGER trg_a BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION step_fn('A')",
        "CREATE TRIGGER trg_b BEFORE INSERT ON t FOR EACH ROW WHEN (NEW.s = 'xA') EXECUTE FUNCTION step_fn('B')",
    ]);
    assert_eq!(rows(&db, "INSERT INTO t VALUES (1, 'x'), (2, 'x') RETURNING id, s"), ["1|xABC"]);
    assert_eq!(rows(&db, "SELECT id, s FROM t"), ["1|xABC"]);
}

#[test]
fn row_by_row_visibility() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT, seen INT)",
        "INSERT INTO t VALUES (1, 10, 0), (2, 10, 0), (3, 10, 0)",
        "CREATE FUNCTION running_sum() RETURNS trigger LANGUAGE plpgsql AS $$
         DECLARE s int;
         BEGIN
           SELECT sum(v) INTO s FROM t;
           NEW.seen := s;
           NEW.v := NEW.v + 1;
           RETURN NEW;
         END $$",
        "CREATE TRIGGER trg_sum BEFORE UPDATE ON t FOR EACH ROW EXECUTE FUNCTION running_sum()",
    ]);
    assert_eq!(exec(&db, "UPDATE t SET v = v"), 3);
    assert_eq!(rows(&db, "SELECT id, v, seen FROM t ORDER BY id"), ["1|11|30", "2|11|31", "3|11|32"]);

    // DELETE widzi wiersze usunięte wcześniej w tej samej instrukcji
    db.execute("CREATE FUNCTION count_left() RETURNS trigger LANGUAGE plpgsql AS $$
        DECLARE n int;
        BEGIN
          SELECT count(*) INTO n FROM t;
          IF n <= 1 THEN RETURN NULL; END IF;
          RETURN OLD;
        END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER trg_keep_one BEFORE DELETE ON t FOR EACH ROW EXECUTE FUNCTION count_left()", &[]).unwrap();
    assert_eq!(exec(&db, "DELETE FROM t"), 2);
    assert_eq!(one(&db, "SELECT count(*) FROM t"), "1");
    assert_eq!(one(&db, "SELECT id FROM t"), "3");

    // INSERT widzi wiersze wstawione wcześniej w tej samej instrukcji
    db.execute("CREATE FUNCTION seq_ins() RETURNS trigger LANGUAGE plpgsql AS $$
        DECLARE n int;
        BEGIN
          SELECT count(*) INTO n FROM t;
          NEW.seen := n;
          RETURN NEW;
        END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER trg_ins BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION seq_ins()", &[]).unwrap();
    assert_eq!(rows(&db, "INSERT INTO t VALUES (10, 1, 0), (11, 1, 0), (12, 1, 0) RETURNING id, seen"), ["10|1", "11|2", "12|3"]);
}

#[test]
fn update_of_columns_checks_set_clause() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, hits INT DEFAULT 0)",
        "INSERT INTO t VALUES (1, 10, 20, 0)",
        "CREATE FUNCTION bump() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           NEW.hits := NEW.hits + 1;
           RETURN NEW;
         END $$",
        "CREATE TRIGGER trg_a BEFORE UPDATE OF a ON t FOR EACH ROW EXECUTE FUNCTION bump()",
    ]);
    // b nie jest w UPDATE OF a
    assert_eq!(exec(&db, "UPDATE t SET b = 99 WHERE id = 1"), 1);
    assert_eq!(one(&db, "SELECT hits FROM t WHERE id = 1"), "0");
    // nawet ta sama wartość kolumny `a` uruchamia wyzwalacz (jak w PostgreSQL)
    assert_eq!(exec(&db, "UPDATE t SET a = 10 WHERE id = 1"), 1);
    assert_eq!(one(&db, "SELECT hits FROM t WHERE id = 1"), "1");
    assert_eq!(exec(&db, "UPDATE t SET a = 11, b = 100 WHERE id = 1"), 1);
    assert_eq!(one(&db, "SELECT hits FROM t WHERE id = 1"), "2");
}

#[test]
fn tg_variables_and_return_semantics() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, info TEXT)",
        "CREATE FUNCTION meta() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           NEW.info := TG_NAME || ':' || TG_WHEN || ':' || TG_LEVEL || ':' || TG_OP || ':' ||
                       TG_RELNAME || ':' || TG_TABLE_NAME || ':' || TG_TABLE_SCHEMA || ':' ||
                       TG_NARGS::text || ':' || coalesce(TG_ARGV[0], 'NONE') || ':' || coalesce(TG_ARGV[1], 'NONE');
           IF TG_RELID <= 0 THEN RAISE EXCEPTION 'bad relid'; END IF;
           RETURN NEW;
         END $$",
        "CREATE TRIGGER trg_meta BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION meta('foo', 42)",
        "CREATE FUNCTION meta_no_args() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           NEW.info := TG_NARGS::text || ':' || CASE WHEN TG_ARGV IS NULL THEN 'NULL' ELSE 'NOTNULL' END;
           RETURN NEW;
         END $$",
        "CREATE TRIGGER trg_no_args BEFORE UPDATE ON t FOR EACH ROW EXECUTE FUNCTION meta_no_args()",
    ]);
    assert_eq!(one(&db, "INSERT INTO t VALUES (1, '') RETURNING info"), "trg_meta:BEFORE:ROW:INSERT:t:t:public:2:foo:42");
    assert_eq!(one(&db, "UPDATE t SET info = 'x' WHERE id = 1 RETURNING info"), "0:NULL");

    // RETURN OLD na UPDATE przywraca stary wiersz
    db.execute("CREATE FUNCTION freeze_row() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN OLD; END $$", &[]).unwrap();
    db.execute("DROP TRIGGER trg_no_args ON t", &[]).unwrap();
    db.execute("CREATE TRIGGER trg_freeze BEFORE UPDATE ON t FOR EACH ROW EXECUTE FUNCTION freeze_row()", &[]).unwrap();
    assert_eq!(rows(&db, "UPDATE t SET info = 'changed' WHERE id = 1 RETURNING id, info"), ["1|0:NULL"]);

    // odwołanie do OLD w INSERT → 55000
    db.execute("CREATE FUNCTION bad_old() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF OLD.id > 0 THEN RETURN NEW; END IF; RETURN NEW; END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER trg_bad_old BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION bad_old()", &[]).unwrap();
    assert_eq!(fail(&db, "INSERT INTO t VALUES (2, '')").code, "55000");
    db.execute("DROP TRIGGER trg_bad_old ON t", &[]).unwrap();

    // brak RETURN → 2F005
    db.execute("CREATE FUNCTION no_ret() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NULL; END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER trg_no_ret BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION no_ret()", &[]).unwrap();
    assert_eq!(fail(&db, "INSERT INTO t VALUES (2, '')").code, "2F005");
    db.execute("DROP TRIGGER trg_no_ret ON t", &[]).unwrap();

    // niezgodny kształt rekordu → 42804
    db.execute("CREATE TABLE other (x INT)", &[]).unwrap();
    db.execute("CREATE FUNCTION bad_shape() RETURNS trigger LANGUAGE plpgsql AS $$ DECLARE r other%ROWTYPE; BEGIN r.x := 1; RETURN r; END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER trg_bad_shape BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION bad_shape()", &[]).unwrap();
    assert_eq!(fail(&db, "INSERT INTO t VALUES (2, '')").code, "42804");
    db.execute("DROP TRIGGER trg_bad_shape ON t", &[]).unwrap();

    // bezpośrednie wywołanie funkcji wyzwalacza → 0A000
    assert_eq!(fail(&db, "SELECT meta()").code, "0A000");
    // funkcja SQL nie może zwracać trigger → 42P13
    assert_eq!(fail(&db, "CREATE FUNCTION sql_trig() RETURNS trigger LANGUAGE sql AS 'SELECT 1'").code, "42P13");
}

#[test]
fn shared_function_across_different_schemas() {
    let db = db(&[
        "CREATE TABLE a (id INT PRIMARY KEY, tag TEXT)",
        "CREATE TABLE b (tag TEXT, id INT PRIMARY KEY, extra INT)",
        "CREATE FUNCTION stamp() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           NEW.tag := TG_TABLE_NAME || ':' || NEW.id::text;
           RETURN NEW;
         END $$",
        "CREATE TRIGGER ta BEFORE INSERT ON a FOR EACH ROW EXECUTE FUNCTION stamp()",
        "CREATE TRIGGER tb BEFORE INSERT ON b FOR EACH ROW EXECUTE FUNCTION stamp()",
    ]);
    assert_eq!(rows(&db, "INSERT INTO a VALUES (1, '') RETURNING id, tag"), ["1|a:1"]);
    assert_eq!(rows(&db, "INSERT INTO b VALUES ('', 2, 99) RETURNING tag, id, extra"), ["b:2|2|99"]);
}

#[test]
fn when_validation_and_semantics() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE FUNCTION mark() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF TG_OP = 'DELETE' THEN RAISE EXCEPTION 'blocked'; END IF;
           NEW.v := NEW.v * 10;
           RETURN NEW;
         END $$",
    ]);
    // ograniczenia OLD/NEW w WHEN
    assert_eq!(fail(&db, "CREATE TRIGGER bad1 BEFORE INSERT ON t FOR EACH ROW WHEN (OLD.v > 0) EXECUTE FUNCTION mark()").code, "42P01");
    assert_eq!(fail(&db, "CREATE TRIGGER bad2 BEFORE DELETE ON t FOR EACH ROW WHEN (NEW.v > 0) EXECUTE FUNCTION mark()").code, "42P01");
    assert_eq!(fail(&db, "CREATE TRIGGER bad3 BEFORE UPDATE ON t FOR EACH ROW WHEN (v > 0) EXECUTE FUNCTION mark()").code, "42703");
    assert_eq!(fail(&db, "CREATE TRIGGER bad4 BEFORE UPDATE ON t FOR EACH ROW WHEN (EXISTS (SELECT 1 FROM t)) EXECUTE FUNCTION mark()").code, "0A000");

    db.execute("CREATE TRIGGER tw BEFORE UPDATE ON t FOR EACH ROW WHEN (OLD.v IS DISTINCT FROM NEW.v) EXECUTE FUNCTION mark()", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, 5), (2, NULL)", &[]).unwrap();
    assert_eq!(rows(&db, "UPDATE t SET v = 5 WHERE id = 1 RETURNING id, v"), ["1|5"]);
    assert_eq!(rows(&db, "UPDATE t SET v = 6 WHERE id = 1 RETURNING id, v"), ["1|60"]);
    assert_eq!(rows(&db, "UPDATE t SET v = 3 WHERE id = 2 RETURNING id, v"), ["2|30"]);
}

#[test]
fn write_paths_from_using_merge_views_cte_and_cache() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE s (id INT, delta INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)",
        "INSERT INTO s VALUES (1, 5), (2, 6), (4, 40)",
        "CREATE VIEW tv AS SELECT id, v FROM t WHERE v >= 10 WITH CHECK OPTION",
        "CREATE FUNCTION cap() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF TG_OP = 'DELETE' THEN
             IF OLD.id = 2 THEN RETURN NULL; END IF;
             RETURN OLD;
           END IF;
           IF NEW.v > 100 THEN NEW.v := 100; END IF;
           RETURN NEW;
         END $$",
    ]);
    // najpierw uruchamiamy powtarzalne UPDATE/DELETE (zapamiętany plan SharedChange)
    assert_eq!(exec(&db, "UPDATE t SET v = 150 WHERE id = 1"), 1);
    assert_eq!(one(&db, "SELECT v FROM t WHERE id = 1"), "150");
    // dodajemy wyzwalacz — ten sam UPDATE musi teraz ominąć SharedChange
    db.execute("CREATE TRIGGER tc BEFORE INSERT OR UPDATE OR DELETE ON t FOR EACH ROW EXECUTE FUNCTION cap()", &[]).unwrap();
    assert_eq!(exec(&db, "UPDATE t SET v = 150 WHERE id = 1"), 1);
    assert_eq!(one(&db, "SELECT v FROM t WHERE id = 1"), "100");
    // UPDATE ... FROM ... RETURNING
    assert_eq!(rows(&db, "UPDATE t SET v = t.v + s.delta FROM s WHERE t.id = s.id RETURNING t.id, t.v, s.delta"), ["1|100|5", "2|26|6"]);
    // DELETE ... USING ... RETURNING (id=2 pominięty)
    assert_eq!(rows(&db, "DELETE FROM t USING s WHERE t.id = s.id RETURNING t.id"), ["1"]);
    assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["2|26", "3|30"]);
    // MERGE
    assert_eq!(
        rows(&db, "MERGE INTO t USING s ON t.id = s.id
                   WHEN MATCHED AND s.id = 2 THEN DELETE
                   WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.delta + 90)
                   RETURNING merge_action(), t.id, t.v"),
        ["INSERT|1|95", "INSERT|4|100"]
    );
    assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|95", "2|26", "3|30", "4|100"]);
    // widok z CHECK OPTION: trigger zmienia v na 5, co narusza WHERE v >= 10
    assert_eq!(fail(&db, "UPDATE tv SET v = 5 WHERE id = 1").code, "44000");
    assert_eq!(one(&db, "SELECT v FROM t WHERE id = 1"), "95");
    // CTE modyfikujący z RETURNING
    assert_eq!(rows(&db, "WITH ins AS (INSERT INTO t VALUES (5, 200) RETURNING id, v) SELECT id, v FROM ins"), ["5|100"]);
    // po usunięciu wyzwalacza znowu działa bez ograniczania
    db.execute("DROP TRIGGER tc ON t", &[]).unwrap();
    assert_eq!(exec(&db, "UPDATE t SET v = 150 WHERE id = 1"), 1);
    assert_eq!(one(&db, "SELECT v FROM t WHERE id = 1"), "150");
    db.check_integrity().unwrap();
}

#[test]
fn ddl_dependencies_and_information_schema() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, b TEXT COLLATE \"en-x-icu\")",
        "CREATE COLLATION my_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
        "ALTER TABLE t ADD COLUMN c TEXT COLLATE my_ci",
        "CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
        "CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql AS 'SELECT x'",
        "CREATE TRIGGER tr1 BEFORE UPDATE OF a ON t FOR EACH ROW WHEN (NEW.a > 0) EXECUTE FUNCTION f('arg1')",
        "CREATE TRIGGER tr2 BEFORE DELETE ON t FOR EACH ROW WHEN (OLD.c = 'x') EXECUTE FUNCTION f()",
    ]);
    // CREATE OR REPLACE TRIGGER
    assert_eq!(fail(&db, "CREATE TRIGGER tr1 BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f()").code, "42710");
    exec(&db, "CREATE OR REPLACE TRIGGER tr1 BEFORE INSERT OR UPDATE OF a ON t FOR EACH ROW WHEN (NEW.a > 0) EXECUTE FUNCTION f('arg1')");
    // DROP FUNCTION blokowane przez wyzwalacze, ale tylko dla wariantu f()
    assert_eq!(fail(&db, "DROP FUNCTION f()").code, "2BP01");
    exec(&db, "DROP FUNCTION f(int)");
    // ALTER TRIGGER RENAME TO
    exec(&db, "ALTER TRIGGER tr1 ON t RENAME TO tr0");
    // ALTER TABLE RENAME COLUMN przepisuje WHEN
    exec(&db, "ALTER TABLE t RENAME COLUMN a TO aa");
    assert_eq!(
        rows(&db, "SELECT trigger_name, event_manipulation, action_order, action_timing, action_orientation, action_condition FROM information_schema.triggers ORDER BY event_manipulation, action_order"),
        [
            "tr2|DELETE|1|BEFORE|ROW|OLD.c = 'x'",
            "tr0|INSERT|1|BEFORE|ROW|NEW.aa > 0",
            "tr0|UPDATE|1|BEFORE|ROW|NEW.aa > 0",
        ]
    );
    assert_eq!(
        rows(&db, "SELECT trigger_name, event_object_column FROM information_schema.triggered_update_columns"),
        ["tr0|aa"]
    );
    assert_eq!(
        rows(&db, "SELECT routine_name, data_type, type_udt_name FROM information_schema.routines WHERE routine_name = 'f'"),
        ["f|trigger|trigger"]
    );
    // ALTER COLUMN TYPE na kolumnie z WHEN → 0A000
    assert_eq!(fail(&db, "ALTER TABLE t ALTER COLUMN aa TYPE bigint").code, "0A000");
    // DROP COLUMN z zależnym wyzwalaczem (bez i z CASCADE) + przenumerowanie UPDATE OF
    db.execute("CREATE TRIGGER tr_b BEFORE UPDATE OF b ON t FOR EACH ROW EXECUTE FUNCTION f()", &[]).unwrap();
    assert_eq!(fail(&db, "ALTER TABLE t DROP COLUMN aa").code, "2BP01");
    exec(&db, "ALTER TABLE t DROP COLUMN aa CASCADE");
    assert_eq!(rows(&db, "SELECT trigger_name, event_object_column FROM information_schema.triggered_update_columns"), ["tr_b|b"]);
    // DROP COLLATION z zależnym wyzwalaczem
    assert_eq!(fail(&db, "DROP COLLATION my_ci").code, "2BP01");
    exec(&db, "DROP COLLATION my_ci CASCADE");
    assert_eq!(rows(&db, "SELECT DISTINCT trigger_name FROM information_schema.triggers"), ["tr_b"]);
    // DROP FUNCTION CASCADE usuwa wyzwalacz
    exec(&db, "DROP FUNCTION f() CASCADE");
    assert_eq!(rows(&db, "SELECT trigger_name FROM information_schema.triggers"), Vec::<String>::new());
    db.check_integrity().unwrap();
}

#[test]
fn unsupported_syntax_fails_with_0a000() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
    ]);
    for sql in [
        "CREATE TRIGGER a AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION f()",
        "CREATE TRIGGER a INSTEAD OF INSERT ON t FOR EACH ROW EXECUTE FUNCTION f()",
        "CREATE TRIGGER a BEFORE INSERT ON t FOR EACH STATEMENT EXECUTE FUNCTION f()",
        "CREATE TRIGGER a BEFORE INSERT ON t EXECUTE FUNCTION f()",
        "CREATE CONSTRAINT TRIGGER a AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION f()",
        "CREATE TRIGGER a BEFORE TRUNCATE ON t FOR EACH STATEMENT EXECUTE FUNCTION f()",
        "CREATE TRIGGER a BEFORE INSERT ON t REFERENCING NEW TABLE AS n FOR EACH ROW EXECUTE FUNCTION f()",
        "ALTER TABLE t DISABLE TRIGGER ALL",
        "CREATE FUNCTION bad() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO t VALUES (1); RETURN NEW; END $$",
    ] {
        assert_eq!(fail(&db, sql).code, "0A000", "{sql}");
    }
}

#[test]
fn persistence_across_reopen() {
    let path = std::env::temp_dir().join(format!("jadeite-triggers-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    {
        let db = Db::open(&path).unwrap();
        exec(&db, "CREATE TABLE t (id INT PRIMARY KEY, v INT)");
        exec(&db, "CREATE FUNCTION dbl() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.v := NEW.v * 2; RETURN NEW; END $$");
        exec(&db, "CREATE TRIGGER tr_dbl BEFORE INSERT OR UPDATE OF v ON t FOR EACH ROW WHEN (NEW.v > 0) EXECUTE FUNCTION dbl()");
        exec(&db, "INSERT INTO t VALUES (1, 5), (2, -3)");
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|10", "2|-3"]);
        exec(&db, "UPDATE t SET v = 7 WHERE id = 2");
        assert_eq!(one(&db, "SELECT v FROM t WHERE id = 2"), "14");
        exec(&db, "ALTER TABLE t RENAME TO t2");
        exec(&db, "INSERT INTO t2 VALUES (3, 4)");
        assert_eq!(one(&db, "SELECT v FROM t2 WHERE id = 3"), "8");
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(&path);
}
