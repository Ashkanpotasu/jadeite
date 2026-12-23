//! Wyzwalacze `BEFORE` i `AFTER` (0.9.0, 21e–21f). Pozostałe rodzaje: `trigger_kinds.rs`.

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

    // OLD w INSERT to NULL-e (PostgreSQL 11+), a zwrócony pomija wiersz
    db.execute("CREATE FUNCTION bad_old() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF OLD.id > 0 THEN RETURN NEW; END IF; RETURN NEW; END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER trg_bad_old BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION bad_old()", &[]).unwrap();
    assert_eq!(exec(&db, "INSERT INTO t VALUES (2, '')"), 1);
    exec(&db, "DELETE FROM t WHERE id = 2");
    exec(&db, "CREATE OR REPLACE FUNCTION bad_old() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN OLD; END $$");
    assert_eq!(exec(&db, "INSERT INTO t VALUES (2, '')"), 0);
    exec(&db, "CREATE OR REPLACE FUNCTION bad_old() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN OLD.info := 'o'; RETURN OLD; END $$");
    assert_eq!(fail(&db, "INSERT INTO t VALUES (2, '')").code, "23502");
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
    // funkcja wyzwalacza nie może mieć parametrów → 42P13
    assert_eq!(fail(&db, "CREATE FUNCTION bad_sig(x INT) RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$").code, "42P13");
    // CREATE TRIGGER z funkcją niezwracającą trigger → 42P17
    db.execute("CREATE FUNCTION non_trig() RETURNS INT LANGUAGE plpgsql AS $$ BEGIN RETURN 1; END $$", &[]).unwrap();
    assert_eq!(fail(&db, "CREATE TRIGGER trg_non_trig BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION non_trig()").code, "42P17");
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
fn enable_and_disable_trigger() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE log (seq INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, msg TEXT)",
        "CREATE FUNCTION tg_bi() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.v := NEW.v + 10; RETURN NEW; END $$",
        "CREATE FUNCTION tg_ai() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log (msg) VALUES ('AI:' || NEW.id || ':' || NEW.v); RETURN NULL; END $$",
        "CREATE FUNCTION tg_bs() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log (msg) VALUES ('BS:' || TG_OP); RETURN NULL; END $$",
        "CREATE FUNCTION tg_tr() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log (msg) VALUES ('TR:' || TG_WHEN); RETURN NULL; END $$",
        "CREATE FUNCTION tg_ct() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log (msg) VALUES ('CT:' || NEW.id); RETURN NULL; END $$",
        "CREATE TRIGGER t_bi BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION tg_bi()",
        "CREATE TRIGGER t_ai AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION tg_ai()",
        "CREATE TRIGGER t_bs BEFORE UPDATE OR DELETE ON t FOR EACH STATEMENT EXECUTE FUNCTION tg_bs()",
        "CREATE TRIGGER t_tr BEFORE TRUNCATE ON t FOR EACH STATEMENT EXECUTE FUNCTION tg_tr()",
        "CREATE CONSTRAINT TRIGGER t_ct AFTER INSERT ON t DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION tg_ct()",
        "CREATE VIEW tv AS SELECT id, v FROM t",
    ]);

    // błędy składni / trybów nieobsługiwanych
    assert_eq!(fail(&db, "ALTER TABLE t ENABLE REPLICA TRIGGER t_bi").code, "0A000");
    assert_eq!(fail(&db, "ALTER TABLE t ENABLE ALWAYS TRIGGER ALL").code, "0A000");
    assert_eq!(fail(&db, "ALTER TABLE t ENABLE REPLICA TRIGGER USER").code, "0A000");
    assert_eq!(fail(&db, "ALTER TABLE t DISABLE TRIGGER missing").code, "42704");
    assert_eq!(fail(&db, "ALTER TABLE t ENABLE TRIGGER missing").code, "42704");
    assert_eq!(fail(&db, "ALTER TABLE tv DISABLE TRIGGER ALL").code, "42809");
    assert_eq!(fail(&db, "ALTER TABLE missing DISABLE TRIGGER ALL").code, "42P01");
    exec(&db, "ALTER TABLE IF EXISTS missing DISABLE TRIGGER ALL");

    // wyłączenie pojedynczego wyzwalacza
    exec(&db, "ALTER TABLE t DISABLE TRIGGER t_bi");
    exec(&db, "INSERT INTO t VALUES (1, 5)");
    assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|5"]);
    assert_eq!(rows(&db, "SELECT msg FROM log ORDER BY seq"), ["AI:1:5", "CT:1"]);
    // wyłączony wyzwalacz nadal widnieje w information_schema.triggers (bez TRUNCATE, jak w PostgreSQL)
    assert_eq!(rows(&db, "SELECT DISTINCT trigger_name FROM information_schema.triggers ORDER BY trigger_name"), ["t_ai", "t_bi", "t_bs", "t_ct"]);

    // wiele akcji w jednym ALTER TABLE
    exec(&db, "DELETE FROM log");
    exec(&db, "ALTER TABLE t ENABLE TRIGGER t_bi, DISABLE TRIGGER t_ai");
    exec(&db, "INSERT INTO t VALUES (2, 5)");
    assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|5", "2|15"]);
    assert_eq!(rows(&db, "SELECT msg FROM log ORDER BY seq"), ["CT:2"]);

    // DISABLE TRIGGER ALL wyłącza też CONSTRAINT TRIGGER, BEFORE STATEMENT i TRUNCATE
    exec(&db, "DELETE FROM log");
    exec(&db, "ALTER TABLE t DISABLE TRIGGER ALL");
    // powtarzalne zmiany (pamięć planów SharedChange / SharedInsert) nie uruchamiają wyłączonych wyzwalaczy
    exec(&db, "INSERT INTO t VALUES (3, 1)");
    exec(&db, "UPDATE t SET v = 2 WHERE id = 3");
    exec(&db, "DELETE FROM t WHERE id = 3");
    exec(&db, "TRUNCATE t");
    assert_eq!(rows(&db, "SELECT count(*) FROM t"), ["0"]);
    assert_eq!(rows(&db, "SELECT msg FROM log ORDER BY seq"), Vec::<String>::new());

    // ENABLE TRIGGER ALL przywraca wszystkie
    exec(&db, "ALTER TABLE t ENABLE TRIGGER ALL");
    exec(&db, "INSERT INTO t VALUES (4, 1)");
    exec(&db, "UPDATE t SET v = 20 WHERE id = 4");
    exec(&db, "DELETE FROM t WHERE id = 4");
    assert_eq!(rows(&db, "SELECT msg FROM log ORDER BY seq"), ["AI:4:11", "CT:4", "BS:UPDATE", "BS:DELETE"]);

    // DISABLE / ENABLE TRIGGER USER (obejmuje też CONSTRAINT TRIGGER, jak w PostgreSQL)
    exec(&db, "DELETE FROM log");
    exec(&db, "ALTER TABLE t DISABLE TRIGGER USER");
    exec(&db, "INSERT INTO t VALUES (5, 1)");
    assert_eq!(rows(&db, "SELECT id, v FROM t WHERE id = 5"), ["5|1"]);
    assert_eq!(rows(&db, "SELECT msg FROM log ORDER BY seq"), Vec::<String>::new());
    exec(&db, "ALTER TABLE t ENABLE TRIGGER USER");
    exec(&db, "INSERT INTO t VALUES (6, 1)");
    assert_eq!(rows(&db, "SELECT id, v FROM t WHERE id = 6"), ["6|11"]);
    assert_eq!(rows(&db, "SELECT msg FROM log ORDER BY seq"), ["AI:6:11", "CT:6"]);

    db.check_integrity().unwrap();
}

#[test]
fn disabled_trigger_persists_across_reopen() {
    let path = std::env::temp_dir().join(format!("jadeite-triggers-disabled-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    {
        let db = Db::open(&path).unwrap();
        exec(&db, "CREATE TABLE t (id INT PRIMARY KEY, v INT)");
        exec(&db, "CREATE FUNCTION dbl() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.v := NEW.v * 2; RETURN NEW; END $$");
        exec(&db, "CREATE TRIGGER tr_dbl BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION dbl()");
        exec(&db, "ALTER TABLE t DISABLE TRIGGER tr_dbl");
        exec(&db, "INSERT INTO t VALUES (1, 5)");
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    {
        let db = Db::open(&path).unwrap();
        exec(&db, "INSERT INTO t VALUES (2, 7)");
        assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|5", "2|7"]);
        exec(&db, "ALTER TABLE t ENABLE TRIGGER tr_dbl");
        exec(&db, "INSERT INTO t VALUES (3, 7)");
        assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|5", "2|7", "3|14"]);
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

#[test]
fn cached_change_invalidation_on_trigger_toggle() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE FUNCTION inc() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.v := NEW.v + 100; RETURN NEW; END $$",
        "CREATE TRIGGER tr_inc BEFORE INSERT OR UPDATE ON t FOR EACH ROW EXECUTE FUNCTION inc()",
        "ALTER TABLE t DISABLE TRIGGER tr_inc",
    ]);
    // najpierw kilka razy z wyłączonym wyzwalaczem (trafia do pamięci planów)
    for i in 1..=3 {
        db.execute("INSERT INTO t VALUES ($1, $2)", &[i.into(), i.into()]).unwrap();
        db.execute("UPDATE t SET v = $1 WHERE id = $2", &[(i * 2).into(), i.into()]).unwrap();
    }
    assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|2", "2|4", "3|6"]);
    // włączenie wyzwalacza unieważnia plan
    exec(&db, "ALTER TABLE t ENABLE TRIGGER tr_inc");
    db.execute("INSERT INTO t VALUES ($1, $2)", &[4.into(), 4.into()]).unwrap();
    db.execute("UPDATE t SET v = $1 WHERE id = $2", &[10.into(), 1.into()]).unwrap();
    assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|110", "2|4", "3|6", "4|104"]);
    // ponowne wyłączenie też unieważnia
    exec(&db, "ALTER TABLE t DISABLE TRIGGER tr_inc");
    db.execute("INSERT INTO t VALUES ($1, $2)", &[5.into(), 5.into()]).unwrap();
    db.execute("UPDATE t SET v = $1 WHERE id = $2", &[20.into(), 2.into()]).unwrap();
    assert_eq!(rows(&db, "SELECT id, v FROM t ORDER BY id"), ["1|110", "2|20", "3|6", "4|104", "5|5"]);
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

#[test]
fn after_row_triggers_all_write_paths() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE audit (seq SERIAL PRIMARY KEY, ev TEXT, old_v INT, new_v INT)",
        "CREATE VIEW vt AS SELECT id, v FROM t WHERE v >= 0",
        "CREATE FUNCTION log_row() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF TG_OP = 'INSERT' THEN
                INSERT INTO audit (ev, old_v, new_v) VALUES (TG_WHEN || ':' || TG_OP || ':' || TG_LEVEL, NULL, NEW.v);
            ELSIF TG_OP = 'DELETE' THEN
                INSERT INTO audit (ev, old_v, new_v) VALUES (TG_WHEN || ':' || TG_OP || ':' || TG_LEVEL, OLD.v, NULL);
            ELSE
                INSERT INTO audit (ev, old_v, new_v) VALUES (TG_WHEN || ':' || TG_OP || ':' || TG_LEVEL, OLD.v, NEW.v);
            END IF;
            RETURN NULL;
        END $$",
        "CREATE TRIGGER tr_after AFTER INSERT OR UPDATE OR DELETE ON t FOR EACH ROW EXECUTE FUNCTION log_row()",
    ]);
    exec(&db, "INSERT INTO t VALUES (1, 10), (2, 20)");
    exec(&db, "INSERT INTO t VALUES (1, 99) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v");
    exec(&db, "UPDATE t SET v = v + 1 WHERE id = 2");
    exec(&db, "UPDATE t SET v = t.v + s.d FROM (VALUES (1, 1), (2, 2)) AS s(id, d) WHERE t.id = s.id");
    exec(&db, "DELETE FROM t USING (VALUES (2)) AS s(id) WHERE t.id = s.id");
    exec(&db, "MERGE INTO t USING (VALUES (1, 50), (3, 30)) AS s(id, v) ON t.id = s.id
        WHEN MATCHED THEN UPDATE SET v = s.v
        WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.v)");
    exec(&db, "INSERT INTO vt VALUES (4, 40)");
    assert_eq!(one(&db, "WITH d AS (DELETE FROM t WHERE id = 4 RETURNING id) SELECT count(*) FROM d"), "1");
    exec(&db, "DELETE FROM t");
    assert_eq!(
        rows(&db, "SELECT ev, old_v, new_v FROM audit ORDER BY seq"),
        [
            "AFTER:INSERT:ROW|NULL|10",
            "AFTER:INSERT:ROW|NULL|20",
            "AFTER:UPDATE:ROW|10|99",
            "AFTER:UPDATE:ROW|20|21",
            "AFTER:UPDATE:ROW|99|100",
            "AFTER:UPDATE:ROW|21|23",
            "AFTER:DELETE:ROW|23|NULL",
            "AFTER:UPDATE:ROW|100|50",
            "AFTER:INSERT:ROW|NULL|30",
            "AFTER:INSERT:ROW|NULL|40",
            "AFTER:DELETE:ROW|40|NULL",
            "AFTER:DELETE:ROW|50|NULL",
            "AFTER:DELETE:ROW|30|NULL",
        ]
    );
}

#[test]
fn statement_triggers() {
    let db = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE log (seq SERIAL PRIMARY KEY, msg TEXT)",
        "CREATE FUNCTION log_stmt() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            INSERT INTO log (msg) VALUES (TG_NAME || ':' || TG_WHEN || ':' || TG_OP || ':' || TG_LEVEL);
            RETURN NULL;
        END $$",
    ]);
    // WHEN on STATEMENT trigger cannot reference columns
    assert_eq!(fail(&db, "CREATE TRIGGER bad BEFORE INSERT ON t FOR EACH STATEMENT WHEN (NEW.v > 0) EXECUTE FUNCTION log_stmt()").code, "42P01");
    assert_eq!(fail(&db, "CREATE TRIGGER bad2 AFTER DELETE ON t FOR EACH STATEMENT WHEN (OLD.id > 0) EXECUTE FUNCTION log_stmt()").code, "42P01");

    // Omitted FOR defaults to STATEMENT
    exec(&db, "CREATE TRIGGER tr_bs BEFORE INSERT OR UPDATE OF v OR DELETE ON t EXECUTE FUNCTION log_stmt()");
    exec(&db, "CREATE TRIGGER tr_as AFTER INSERT OR UPDATE OR DELETE ON t FOR EACH STATEMENT EXECUTE FUNCTION log_stmt()");
    exec(&db, "CREATE TRIGGER tr_ws BEFORE INSERT ON t FOR EACH STATEMENT WHEN (1 = 1) EXECUTE FUNCTION log_stmt()");

    // 0-row ops still fire STATEMENT triggers
    exec(&db, "UPDATE t SET v = 1 WHERE id = 999");
    exec(&db, "DELETE FROM t WHERE id = 999");
    // UPDATE not touching column `v` does not fire tr_bs, only tr_as
    exec(&db, "INSERT INTO t VALUES (1, 10)");
    exec(&db, "UPDATE t SET id = 2 WHERE id = 1");
    // ON CONFLICT DO UPDATE fires INSERT and UPDATE statement triggers
    exec(&db, "INSERT INTO t VALUES (2, 20) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v");
    // MERGE fires statement triggers for clauses present
    exec(&db, "MERGE INTO t USING (VALUES (2, 99), (3, 30)) AS s(id, v) ON t.id = s.id
        WHEN MATCHED THEN UPDATE SET v = s.v
        WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.v)");
    assert_eq!(
        rows(&db, "SELECT msg FROM log ORDER BY seq"),
        [
            "tr_bs:BEFORE:UPDATE:STATEMENT",
            "tr_as:AFTER:UPDATE:STATEMENT",
            "tr_bs:BEFORE:DELETE:STATEMENT",
            "tr_as:AFTER:DELETE:STATEMENT",
            "tr_bs:BEFORE:INSERT:STATEMENT",
            "tr_ws:BEFORE:INSERT:STATEMENT",
            "tr_as:AFTER:INSERT:STATEMENT",
            "tr_as:AFTER:UPDATE:STATEMENT",
            "tr_bs:BEFORE:INSERT:STATEMENT",
            "tr_ws:BEFORE:INSERT:STATEMENT",
            "tr_bs:BEFORE:UPDATE:STATEMENT",
            "tr_as:AFTER:UPDATE:STATEMENT",
            "tr_as:AFTER:INSERT:STATEMENT",
            "tr_bs:BEFORE:INSERT:STATEMENT",
            "tr_ws:BEFORE:INSERT:STATEMENT",
            "tr_bs:BEFORE:UPDATE:STATEMENT",
            "tr_as:AFTER:UPDATE:STATEMENT",
            "tr_as:AFTER:INSERT:STATEMENT",
        ]
    );
}

#[test]
fn fk_cascades_and_triggers() {
    let db = db(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c_del (id INT PRIMARY KEY, pid INT REFERENCES p(id) ON DELETE CASCADE ON UPDATE CASCADE)",
        "CREATE TABLE c_null (id INT PRIMARY KEY, pid INT REFERENCES p(id) ON DELETE SET NULL ON UPDATE CASCADE)",
        "CREATE TABLE c_def (id INT PRIMARY KEY, pid INT DEFAULT 0 REFERENCES p(id) ON DELETE SET DEFAULT ON UPDATE CASCADE)",
        "CREATE TABLE gc (id INT PRIMARY KEY, cid INT REFERENCES c_del(id) ON DELETE CASCADE)",
        "CREATE TABLE log (seq SERIAL PRIMARY KEY, msg TEXT)",
        "CREATE FUNCTION log_child() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF TG_OP = 'DELETE' THEN
                INSERT INTO log (msg) VALUES (TG_TABLE_NAME || ':' || TG_WHEN || ':' || TG_OP || ':' || TG_LEVEL || ':' || coalesce(OLD.pid::text, 'N') || '->N');
                IF TG_WHEN = 'BEFORE' THEN RETURN OLD; END IF;
            ELSE
                INSERT INTO log (msg) VALUES (TG_TABLE_NAME || ':' || TG_WHEN || ':' || TG_OP || ':' || TG_LEVEL || ':' || coalesce(OLD.pid::text, 'N') || '->' || coalesce(NEW.pid::text, 'N'));
                IF TG_WHEN = 'BEFORE' THEN RETURN NEW; END IF;
            END IF;
            RETURN NULL;
        END $$",
        "CREATE FUNCTION log_gc() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            INSERT INTO log (msg) VALUES ('gc:' || TG_WHEN || ':' || TG_OP || ':' || OLD.id);
            IF TG_WHEN = 'BEFORE' THEN RETURN OLD; END IF;
            RETURN NULL;
        END $$",
        "CREATE TRIGGER cd_br BEFORE UPDATE OR DELETE ON c_del FOR EACH ROW EXECUTE FUNCTION log_child()",
        "CREATE TRIGGER cd_ar AFTER UPDATE OR DELETE ON c_del FOR EACH ROW EXECUTE FUNCTION log_child()",
        "CREATE TRIGGER cd_as AFTER UPDATE OR DELETE ON c_del FOR EACH STATEMENT EXECUTE FUNCTION log_child()",
        "CREATE TRIGGER cn_ar AFTER UPDATE ON c_null FOR EACH ROW EXECUTE FUNCTION log_child()",
        "CREATE TRIGGER cf_ar AFTER UPDATE ON c_def FOR EACH ROW EXECUTE FUNCTION log_child()",
        "CREATE TRIGGER gc_ar AFTER DELETE ON gc FOR EACH ROW EXECUTE FUNCTION log_gc()",
    ]);
    exec(&db, "INSERT INTO p VALUES (0), (1), (2)");
    exec(&db, "INSERT INTO c_del VALUES (10, 1)");
    exec(&db, "INSERT INTO c_null VALUES (20, 1)");
    exec(&db, "INSERT INTO c_def VALUES (30, 1)");
    exec(&db, "INSERT INTO gc VALUES (100, 10)");

    // ON UPDATE CASCADE: wyzwalacze wierszowe i STATEMENT tabeli wskazującej, jak w PostgreSQL
    exec(&db, "UPDATE p SET id = 11 WHERE id = 1");
    let upd_log = rows(&db, "SELECT msg FROM log ORDER BY seq");
    assert_eq!(upd_log.len(), 5);
    let br = upd_log.iter().position(|s| s == "c_del:BEFORE:UPDATE:ROW:1->11").unwrap();
    let ar = upd_log.iter().position(|s| s == "c_del:AFTER:UPDATE:ROW:1->11").unwrap();
    assert!(br < ar, "{upd_log:?}");
    assert_eq!(
        rows(&db, "SELECT msg FROM log ORDER BY msg"),
        [
            "c_def:AFTER:UPDATE:ROW:1->11",
            "c_del:AFTER:UPDATE:ROW:1->11",
            "c_del:AFTER:UPDATE:STATEMENT:N->N",
            "c_del:BEFORE:UPDATE:ROW:1->11",
            "c_null:AFTER:UPDATE:ROW:1->11",
        ]
    );
    exec(&db, "DELETE FROM log");
    // ON DELETE CASCADE (3 levels) + SET NULL + SET DEFAULT
    exec(&db, "DELETE FROM p WHERE id = 11");
    let del_log = rows(&db, "SELECT msg FROM log ORDER BY seq");
    let br = del_log.iter().position(|s| s == "c_del:BEFORE:DELETE:ROW:11->N").unwrap();
    let ar = del_log.iter().position(|s| s == "c_del:AFTER:DELETE:ROW:11->N").unwrap();
    assert!(br < ar, "{del_log:?}");
    assert_eq!(
        rows(&db, "SELECT msg FROM log ORDER BY msg"),
        [
            "c_def:AFTER:UPDATE:ROW:11->0",
            "c_del:AFTER:DELETE:ROW:11->N",
            "c_del:AFTER:DELETE:STATEMENT:N->N",
            "c_del:BEFORE:DELETE:ROW:11->N",
            "c_null:AFTER:UPDATE:ROW:11->N",
            "gc:AFTER:DELETE:100",
        ]
    );

    // Child BEFORE trigger returning NULL skips cascade -> FK check fails with 23503
    let db2 = db_fresh(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, pid INT REFERENCES p(id) ON DELETE CASCADE)",
        "CREATE FUNCTION veto() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NULL; END $$",
        "CREATE TRIGGER c_veto BEFORE DELETE ON c FOR EACH ROW EXECUTE FUNCTION veto()",
        "INSERT INTO p VALUES (1)",
        "INSERT INTO c VALUES (10, 1)",
    ]);
    assert_eq!(fail(&db2, "DELETE FROM p WHERE id = 1").code, "23503");

    // AFTER DELETE trigger manually removing NO ACTION child succeeds
    let db3 = db_fresh(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, pid INT REFERENCES p(id))",
        "CREATE FUNCTION clean_c() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN DELETE FROM c WHERE pid = OLD.id; RETURN NULL; END $$",
        "CREATE TRIGGER p_clean AFTER DELETE ON p FOR EACH ROW EXECUTE FUNCTION clean_c()",
        "INSERT INTO p VALUES (1)",
        "INSERT INTO c VALUES (10, 1)",
    ]);
    exec(&db3, "DELETE FROM p WHERE id = 1");
    assert_eq!(one(&db3, "SELECT count(*) FROM c"), "0");

    // DEFERRABLE INITIALLY DEFERRED FK violated inside a trigger/function waits until COMMIT
    let db4 = db_fresh(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, pid INT REFERENCES p(id) DEFERRABLE INITIALLY DEFERRED)",
        "CREATE TABLE ev (id INT PRIMARY KEY)",
        "CREATE FUNCTION ins_child() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO c VALUES (NEW.id, NEW.id); RETURN NULL; END $$",
        "CREATE TRIGGER ev_ai AFTER INSERT ON ev FOR EACH ROW EXECUTE FUNCTION ins_child()",
    ]);
    let mut tx = db4.begin().unwrap();
    tx.execute("INSERT INTO ev VALUES (1)", &[]).unwrap();
    tx.execute("INSERT INTO p VALUES (1)", &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(one(&db4, "SELECT pid FROM c WHERE id = 1"), "1");

    let mut tx = db4.begin().unwrap();
    tx.execute("INSERT INTO ev VALUES (2)", &[]).unwrap();
    assert_eq!(tx.commit().err().unwrap().sqlstate(), "23503");
}

fn db_fresh(setup: &[&str]) -> Db {
    db(setup)
}

#[test]
fn recursion_depth_limit() {
    // Self-inserting BEFORE trigger
    let db1 = db(&[
        "CREATE TABLE t (id SERIAL PRIMARY KEY)",
        "CREATE FUNCTION loop_i() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO t DEFAULT VALUES; RETURN NEW; END $$",
        "CREATE TRIGGER tr_loop BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION loop_i()",
    ]);
    assert_eq!(fail(&db1, "INSERT INTO t DEFAULT VALUES").code, "54001");

    // Self-inserting AFTER trigger
    let db2 = db(&[
        "CREATE TABLE t (id SERIAL PRIMARY KEY)",
        "CREATE FUNCTION loop_a() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO t DEFAULT VALUES; RETURN NULL; END $$",
        "CREATE TRIGGER tr_loop AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION loop_a()",
    ]);
    assert_eq!(fail(&db2, "INSERT INTO t DEFAULT VALUES").code, "54001");

    // Mutual recursion a <-> b
    let db3 = db(&[
        "CREATE TABLE a (id SERIAL PRIMARY KEY)",
        "CREATE TABLE b (id SERIAL PRIMARY KEY)",
        "CREATE FUNCTION fa() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO b DEFAULT VALUES; RETURN NULL; END $$",
        "CREATE FUNCTION fb() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO a DEFAULT VALUES; RETURN NULL; END $$",
        "CREATE TRIGGER ta AFTER INSERT ON a FOR EACH ROW EXECUTE FUNCTION fa()",
        "CREATE TRIGGER tb AFTER INSERT ON b FOR EACH ROW EXECUTE FUNCTION fb()",
    ]);
    assert_eq!(fail(&db3, "INSERT INTO a DEFAULT VALUES").code, "54001");

    // Cascade-mediated recursion (ON UPDATE CASCADE toggles parent id back and forth)
    let db4 = db(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, pid INT REFERENCES p(id) ON UPDATE CASCADE)",
        "CREATE FUNCTION re_upd() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN UPDATE p SET id = id + 1 WHERE id = NEW.pid; RETURN NULL; END $$",
        "CREATE TRIGGER tc AFTER UPDATE ON c FOR EACH ROW EXECUTE FUNCTION re_upd()",
        "INSERT INTO p VALUES (1)",
        "INSERT INTO c VALUES (10, 1)",
    ]);
    assert_eq!(fail(&db4, "UPDATE p SET id = 2 WHERE id = 1").code, "54001");
}

#[test]
fn after_and_statement_persistence_and_metadata() {
    let path = std::env::temp_dir().join(format!("jadeite-triggers-21f-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    {
        let db = Db::open(&path).unwrap();
        exec(&db, "CREATE TABLE t (id INT PRIMARY KEY, v INT)");
        exec(&db, "CREATE TABLE log (msg TEXT)");
        exec(&db, "CREATE FUNCTION lf() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log VALUES (TG_NAME || ':' || TG_WHEN || ':' || TG_LEVEL); RETURN NULL; END $$");
        exec(&db, "CREATE TRIGGER tr_a AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION lf()");
        exec(&db, "CREATE TRIGGER tr_s BEFORE INSERT ON t FOR EACH STATEMENT EXECUTE FUNCTION lf()");
        exec(&db, "CREATE TRIGGER tr_as AFTER INSERT ON t FOR EACH STATEMENT EXECUTE FUNCTION lf()");
        exec(&db, "INSERT INTO t VALUES (1, 10)");
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert_eq!(
            rows(&db, "SELECT trigger_name, action_timing, action_orientation, action_order FROM information_schema.triggers ORDER BY trigger_name"),
            [
                "tr_a|AFTER|ROW|1",
                "tr_as|AFTER|STATEMENT|2",
                "tr_s|BEFORE|STATEMENT|1",
            ]
        );
        exec(&db, "INSERT INTO t VALUES (2, 20)");
        assert_eq!(
            rows(&db, "SELECT msg FROM log"),
            [
                "tr_s:BEFORE:STATEMENT",
                "tr_a:AFTER:ROW",
                "tr_as:AFTER:STATEMENT",
                "tr_s:BEFORE:STATEMENT",
                "tr_a:AFTER:ROW",
                "tr_as:AFTER:STATEMENT",
            ]
        );
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(&path);
}

/// Wyzwalacz `BEFORE` albo funkcja, która zmienia ten sam wiersz co instrukcja: 27000 jak w PostgreSQL, a nie zgubiona zmiana.
#[test]
fn row_changed_by_its_own_statement() {
    let db = Db::memory().unwrap();
    for s in [
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "CREATE INDEX i ON t (a)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
        "CREATE FUNCTION self() RETURNS trigger LANGUAGE plpgsql AS \
         'BEGIN IF TG_OP = ''DELETE'' THEN UPDATE t SET a = 500 WHERE id = OLD.id; RETURN OLD; END IF; \
         IF NEW.a < 100 THEN UPDATE t SET a = 500 WHERE id = OLD.id; END IF; RETURN NEW; END'",
        "CREATE FUNCTION bump(n int) RETURNS integer LANGUAGE sql AS 'UPDATE t SET a = a + 1 WHERE id = n RETURNING a'",
    ] {
        db.execute(s, &[]).unwrap();
    }
    for sql in ["UPDATE t SET a = bump(id)", "DELETE FROM t WHERE bump(id) > 0"] {
        assert_eq!(fail(&db, sql).code, "27000", "{sql}");
    }
    db.execute("CREATE TRIGGER x BEFORE UPDATE OR DELETE ON t FOR EACH ROW EXECUTE FUNCTION self()", &[]).unwrap();
    for sql in [
        "UPDATE t SET a = 5 WHERE id = 1",
        "DELETE FROM t WHERE id = 1",
        "INSERT INTO t VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET a = 3",
        "MERGE INTO t USING (VALUES (1)) s(id) ON t.id = s.id WHEN MATCHED THEN DELETE",
        "MERGE INTO t USING (VALUES (1)) s(id) ON t.id = s.id WHEN MATCHED THEN UPDATE SET a = 4",
    ] {
        assert_eq!(fail(&db, sql).code, "27000", "{sql}");
    }
    let all: Vec<_> = db.query("SELECT a FROM t ORDER BY id", &[]).unwrap().map(|r| r.unwrap()[0].clone()).collect();
    assert_eq!(all, [jadeite::Value::Integer(1), jadeite::Value::Integer(2)]);
    db.check_integrity().unwrap();
}

#[test]
fn trigger_error_context_includes_line() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[]).unwrap();
    db.execute(
        "CREATE FUNCTION bad_tg() RETURNS trigger LANGUAGE plpgsql AS $$\nBEGIN\n  RAISE EXCEPTION 'bad row %', NEW.id;\n  RETURN NEW;\nEND $$",
        &[],
    )
    .unwrap();
    db.execute("CREATE TRIGGER tg BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION bad_tg()", &[]).unwrap();
    let e = fail(&db, "INSERT INTO t VALUES (7)");
    assert_eq!(e.code, "P0001");
    assert_eq!(e.context.as_deref(), Some("PL/pgSQL function bad_tg() line 3"));
}

#[test]
fn audit_090_trigger_and_fk_fixes() {
    let db = Db::memory().unwrap();
    // A2 #1: pętla nieskończona w odroczonym CONSTRAINT TRIGGER kończy się 54001
    db.execute("CREATE TABLE cyc (id int)", &[]).unwrap();
    db.execute("CREATE FUNCTION self_ins() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO cyc VALUES (NEW.id + 1); RETURN NULL; END $$", &[]).unwrap();
    db.execute("CREATE CONSTRAINT TRIGGER ct_cyc AFTER INSERT ON cyc DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION self_ins()", &[]).unwrap();
    assert_eq!(fail(&db, "INSERT INTO cyc VALUES (1)").code, "54001");

    // A2 #2: odroczony wyzwalacz nie może usunąć innej tabeli z oczekującym sprawdzeniem (55006, nie Corruption)
    db.execute("CREATE TABLE dt1 (id int)", &[]).unwrap();
    db.execute("CREATE TABLE dt2 (id int UNIQUE DEFERRABLE INITIALLY DEFERRED)", &[]).unwrap();
    db.execute("CREATE FUNCTION drop_dt2() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN EXECUTE 'DROP TABLE dt2'; RETURN NULL; END $$", &[]).unwrap();
    db.execute("CREATE CONSTRAINT TRIGGER ct_drop AFTER INSERT ON dt1 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION drop_dt2()", &[]).unwrap();
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO dt1 VALUES (1)", &[]).unwrap();
    tx.execute("INSERT INTO dt2 VALUES (1)", &[]).unwrap();
    assert_eq!(tx.commit().unwrap_err().sqlstate(), "55006");

    // A2 #4: BEFORE UPDATE przy ON UPDATE CASCADE przywracający OLD.pid nie omija FK (23503)
    db.execute("CREATE TABLE fp (id int PRIMARY KEY)", &[]).unwrap();
    db.execute("CREATE TABLE fc (id int PRIMARY KEY, pid int REFERENCES fp(id) ON UPDATE CASCADE)", &[]).unwrap();
    db.execute("INSERT INTO fp VALUES (1)", &[]).unwrap();
    db.execute("INSERT INTO fc VALUES (10, 1)", &[]).unwrap();
    db.execute("CREATE FUNCTION keep_pid() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.pid := OLD.pid; RETURN NEW; END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER tr_keep BEFORE UPDATE ON fc FOR EACH ROW EXECUTE FUNCTION keep_pid()", &[]).unwrap();
    assert_eq!(fail(&db, "UPDATE fp SET id = 2 WHERE id = 1").code, "23503");

    // A2 #6: MERGE INTO nieaktualizowalny widok ... DO NOTHING daje błąd (55000, jak w PostgreSQL)
    db.execute("CREATE VIEW v_agg AS SELECT count(*) AS n FROM fp", &[]).unwrap();
    assert_eq!(fail(&db, "MERGE INTO v_agg USING (VALUES (0)) s(n) ON v_agg.n = s.n WHEN MATCHED THEN DO NOTHING").code, "55000");

    // A2 #7: WITH z dwoma UPDATE odpala oba wyzwalacze statement UPDATE OF a i UPDATE OF b
    db.execute("CREATE TABLE mt (id int PRIMARY KEY, a int, b int)", &[]).unwrap();
    db.execute("CREATE TABLE mlog (msg text)", &[]).unwrap();
    db.execute("INSERT INTO mt VALUES (1, 1, 1), (2, 2, 2)", &[]).unwrap();
    db.execute("CREATE FUNCTION ml() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO mlog VALUES (TG_NAME); RETURN NULL; END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER tr_a AFTER UPDATE OF a ON mt FOR EACH STATEMENT EXECUTE FUNCTION ml()", &[]).unwrap();
    db.execute("CREATE TRIGGER tr_b AFTER UPDATE OF b ON mt FOR EACH STATEMENT EXECUTE FUNCTION ml()", &[]).unwrap();
    db.execute("WITH u1 AS (UPDATE mt SET a = 10 WHERE id = 1) UPDATE mt SET b = 20 WHERE id = 2", &[]).unwrap();
    let seen: Vec<String> = db.query("SELECT msg FROM mlog ORDER BY msg", &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
    assert_eq!(seen, ["tr_a", "tr_b"]);

    // A2 #12: SET CONSTRAINTS ... DEFERRED działa po ALTER TABLE / TRIGGER RENAME
    db.execute("CREATE TABLE rt (id int)", &[]).unwrap();
    db.execute("CREATE FUNCTION check_rt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.id < 0 THEN RAISE EXCEPTION 'neg'; END IF; RETURN NULL; END $$", &[]).unwrap();
    db.execute("CREATE CONSTRAINT TRIGGER ct_rt AFTER INSERT ON rt DEFERRABLE INITIALLY IMMEDIATE FOR EACH ROW EXECUTE FUNCTION check_rt()", &[]).unwrap();
    let mut tx = db.begin().unwrap();
    tx.execute("SET CONSTRAINTS ct_rt DEFERRED", &[]).unwrap();
    tx.execute("ALTER TABLE rt RENAME TO rt2", &[]).unwrap();
    tx.execute("ALTER TRIGGER ct_rt ON rt2 RENAME TO ct_rt2", &[]).unwrap();
    tx.execute("INSERT INTO rt2 VALUES (-1)", &[]).unwrap();
    tx.execute("DELETE FROM rt2", &[]).unwrap();
    assert_eq!(tx.commit().unwrap_err().sqlstate(), "P0001");

    // A4 #2: WITH DML + SELECT z funkcją zapisującą działa (cx_rw)
    db.execute("CREATE TABLE wl (id int)", &[]).unwrap();
    db.execute("CREATE FUNCTION w_fn(x int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN INSERT INTO wl VALUES (x); RETURN x; END $$", &[]).unwrap();
    db.query("WITH ins AS (INSERT INTO fp VALUES (9) RETURNING id) SELECT w_fn(id) FROM ins", &[]).unwrap().count();
    assert_eq!(db.query("SELECT count(*) FROM wl", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "1");

    // A4 #3: UPDATE przez widok z funkcją zapisującą w kolumnie liczonej daje 27000 zamiast Corruption
    db.execute("CREATE TABLE vt (id int PRIMARY KEY, v int)", &[]).unwrap();
    db.execute("CREATE INDEX vt_v ON vt(v)", &[]).unwrap();
    db.execute("INSERT INTO vt VALUES (1, 10)", &[]).unwrap();
    db.execute("CREATE FUNCTION mut_vt(x int) RETURNS int VOLATILE LANGUAGE plpgsql AS $$ BEGIN UPDATE vt SET v = 999 WHERE id = x; RETURN x; END $$", &[]).unwrap();
    db.execute("CREATE VIEW vv AS SELECT id, v, mut_vt(id) AS m FROM vt", &[]).unwrap();
    assert_eq!(fail(&db, "UPDATE vv SET v = 20 WHERE id = 1").code, "27000");

    // A4 #4: MERGE odpala BEFORE STATEMENT przed skanowaniem celu
    db.execute("CREATE TABLE mgt (id int PRIMARY KEY, v int)", &[]).unwrap();
    db.execute("CREATE TABLE mgt_done (x int)", &[]).unwrap();
    db.execute("INSERT INTO mgt VALUES (1, 10)", &[]).unwrap();
    db.execute("CREATE FUNCTION prep_mgt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NOT EXISTS (SELECT 1 FROM mgt_done) THEN INSERT INTO mgt_done VALUES (1); UPDATE mgt SET v = 99 WHERE id = 1; END IF; RETURN NULL; END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER tr_prep BEFORE UPDATE ON mgt FOR EACH STATEMENT EXECUTE FUNCTION prep_mgt()", &[]).unwrap();
    db.execute("MERGE INTO mgt USING (VALUES (1, 100)) s(id, v) ON mgt.id = s.id WHEN MATCHED THEN UPDATE SET v = mgt.v + s.v", &[]).unwrap();
    assert_eq!(db.query("SELECT v FROM mgt WHERE id = 1", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "199");

    // A2 #8: CREATE OR REPLACE VIEW i ALTER VIEW RENAME w wyzwalaczu dają 55006
    db.execute("CREATE TABLE bv (id int PRIMARY KEY)", &[]).unwrap();
    db.execute("CREATE VIEW v_io AS SELECT id FROM bv", &[]).unwrap();
    db.execute("CREATE FUNCTION bad_vddl() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN EXECUTE 'ALTER VIEW v_io RENAME TO v_io2'; RETURN NEW; END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER tr_vddl INSTEAD OF INSERT ON v_io FOR EACH ROW EXECUTE FUNCTION bad_vddl()", &[]).unwrap();
    assert_eq!(fail(&db, "INSERT INTO v_io VALUES (1)").code, "55006");

    db.check_integrity().unwrap();
}
