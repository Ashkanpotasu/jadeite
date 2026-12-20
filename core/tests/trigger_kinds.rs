//! Pozostałe rodzaje wyzwalaczy (0.9.0, 21h3): `INSTEAD OF` na widokach, `CONSTRAINT TRIGGER` odkładane do końca transakcji,
//! `TRUNCATE` i tabele przejściowe (`REFERENCING`).

use jadeite::{Db, Error, SqlError, Value};

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    for s in setup {
        exec(&db, s);
    }
    db
}

fn exec(db: &Db, sql: &str) -> u64 {
    db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn text(r: jadeite::Result<jadeite::Row>) -> String {
    let text = |v: &Value| if matches!(v, Value::Null) { "NULL".to_string() } else { v.to_string() };
    r.unwrap().into_values().iter().map(text).collect::<Vec<_>>().join("|")
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}")).map(text).collect()
}

fn sql_error(e: Error) -> SqlError {
    match e {
        Error::Sql(e) => *e,
        e => panic!("{e}"),
    }
}

fn fail(db: &Db, sql: &str) -> SqlError {
    sql_error(db.execute(sql, &[]).map(|_| panic!("no error: {sql}")).unwrap_err())
}

/// Komunikaty z tabeli `log`, od razu czyszczonej.
fn log(db: &Db) -> Vec<String> {
    let all = rows(db, "SELECT msg FROM log ORDER BY seq");
    exec(db, "DELETE FROM log");
    all
}

const LOG: &str = "CREATE TABLE log (seq SERIAL PRIMARY KEY, msg TEXT)";
const NOTE: &str = "CREATE FUNCTION note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
    INSERT INTO log (msg) VALUES (concat_ws(':', TG_NAME, TG_TABLE_NAME, TG_WHEN, TG_OP, TG_LEVEL)); RETURN NULL; END $$";

#[test]
fn rules_of_create_trigger() {
    let db = db(&[
        LOG,
        NOTE,
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "CREATE VIEW v AS SELECT * FROM t",
        "CREATE MATERIALIZED VIEW m AS SELECT * FROM t",
    ]);
    for (rest, code, message) in [
        ("INSTEAD OF INSERT ON t FOR EACH ROW", "42809", "\"t\" is a table"),
        ("BEFORE INSERT ON v FOR EACH ROW", "42809", "\"v\" is a view"),
        ("AFTER INSERT ON v FOR EACH ROW", "42809", "\"v\" is a view"),
        ("BEFORE TRUNCATE ON v", "42809", "\"v\" is a view"),
        ("AFTER INSERT ON v REFERENCING NEW TABLE AS n", "42809", "\"v\" is a view"),
        ("AFTER INSERT ON m", "42809", "relation \"m\" cannot have triggers"),
        ("INSTEAD OF INSERT ON v", "0A000", "INSTEAD OF triggers must be FOR EACH ROW"),
        ("INSTEAD OF INSERT ON v FOR EACH ROW WHEN (NEW.a > 1)", "0A000", "INSTEAD OF triggers cannot have WHEN conditions"),
        ("INSTEAD OF UPDATE OF a ON v FOR EACH ROW", "0A000", "INSTEAD OF triggers cannot have column lists"),
        ("BEFORE TRUNCATE ON t FOR EACH ROW", "0A000", "TRUNCATE FOR EACH ROW triggers are not supported"),
    ] {
        let e = fail(&db, &format!("CREATE TRIGGER x {rest} EXECUTE FUNCTION note()"));
        assert_eq!((e.code, e.message.as_str()), (code, message), "{rest}");
    }
    for rest in [
        "BEFORE INSERT ON t REFERENCING NEW TABLE AS n",
        "AFTER INSERT ON t REFERENCING OLD TABLE AS o",
        "AFTER DELETE ON t REFERENCING NEW TABLE AS n",
        "AFTER INSERT OR UPDATE ON t REFERENCING NEW TABLE AS n",
        "AFTER UPDATE OF a ON t REFERENCING NEW TABLE AS n",
        "AFTER UPDATE ON t REFERENCING NEW TABLE AS n OLD TABLE AS n",
        "AFTER UPDATE ON t REFERENCING NEW TABLE AS n NEW TABLE AS k",
        "AFTER TRUNCATE ON t REFERENCING OLD TABLE AS o",
        "AFTER UPDATE ON t REFERENCING NEW ROW AS n",
    ] {
        fail(&db, &format!("CREATE TRIGGER x {rest} EXECUTE FUNCTION note()"));
    }
    for sql in [
        "CREATE CONSTRAINT TRIGGER x BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION note()",
        "CREATE CONSTRAINT TRIGGER x AFTER INSERT ON t FOR EACH STATEMENT EXECUTE FUNCTION note()",
        "CREATE OR REPLACE CONSTRAINT TRIGGER x AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION note()",
        "CREATE TRIGGER x AFTER INSERT ON t DEFERRABLE FOR EACH ROW EXECUTE FUNCTION note()",
    ] {
        fail(&db, sql);
    }
    assert!(rows(&db, "SELECT * FROM information_schema.triggers").is_empty());
    exec(&db, "CREATE CONSTRAINT TRIGGER x AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION note()");
    let e = fail(&db, "CREATE OR REPLACE TRIGGER x AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION note()");
    assert_eq!((e.code, e.message.as_str()), ("42710", "trigger \"x\" for relation \"t\" is a constraint trigger"));
}

// ---------------------------------------------------------------- INSTEAD OF

/// Widok z JOIN-em, którego PostgreSQL sam nie umie zmieniać, z wyzwalaczami rozkładającymi zmianę na dwie tabele.
fn people() -> Db {
    db(&[
        LOG,
        NOTE,
        "CREATE TABLE city (id SERIAL PRIMARY KEY, name TEXT UNIQUE)",
        "CREATE TABLE person (id INT PRIMARY KEY, name TEXT, city_id INT REFERENCES city(id))",
        "CREATE VIEW people AS SELECT p.id, p.name, c.name AS city FROM person p JOIN city c ON c.id = p.city_id",
        "CREATE FUNCTION people_io() RETURNS trigger LANGUAGE plpgsql AS $$
         DECLARE c INT;
         BEGIN
           IF TG_OP = 'DELETE' THEN
             DELETE FROM person WHERE id = OLD.id;
             RETURN OLD;
           END IF;
           IF NEW.name = 'skip' THEN RETURN NULL; END IF;
           NEW.name := upper(NEW.name);
           INSERT INTO city (name) VALUES (NEW.city) ON CONFLICT (name) DO NOTHING;
           SELECT id INTO c FROM city WHERE name = NEW.city;
           IF TG_OP = 'INSERT' THEN
             INSERT INTO person VALUES (NEW.id, NEW.name, c);
           ELSE
             UPDATE person SET id = NEW.id, name = NEW.name, city_id = c WHERE id = OLD.id;
           END IF;
           RETURN NEW;
         END $$",
        "CREATE TRIGGER io INSTEAD OF INSERT OR UPDATE OR DELETE ON people FOR EACH ROW EXECUTE FUNCTION people_io()",
    ])
}

#[test]
fn instead_of_every_statement() {
    let db = people();
    assert_eq!(exec(&db, "INSERT INTO people VALUES (1, 'ala', 'Wa'), (2, 'skip', 'Kr'), (3, 'ola', 'Kr')"), 2);
    assert_eq!(rows(&db, "INSERT INTO people (id, city) SELECT 4, 'Wa' RETURNING id, name, city"), ["4|NULL|Wa"]);
    assert_eq!(rows(&db, "SELECT * FROM people ORDER BY id"), ["1|ALA|Wa", "3|OLA|Kr", "4|NULL|Wa"]);
    // RETURNING widzi wiersz oddany przez wyzwalacz
    assert_eq!(rows(&db, "UPDATE people SET name = city || 'x', city = 'Gd' WHERE city = 'Wa' RETURNING *"), ["1|WAX|Gd", "4|WAX|Gd"]);
    assert_eq!(exec(&db, "UPDATE people SET name = 'skip'"), 0);
    assert_eq!(rows(&db, "UPDATE people p SET name = v.n FROM (VALUES (1, 'a'), (3, 'b')) v(id, n) WHERE v.id = p.id RETURNING p.id, p.name, v.n"), ["1|A|a", "3|B|b"]);
    assert_eq!(rows(&db, "DELETE FROM people USING (VALUES (3)) v(id) WHERE v.id = people.id RETURNING people.*"), ["3|B|Kr"]);
    assert_eq!(exec(&db, "DELETE FROM people WHERE id = (SELECT max(id) FROM person)"), 1);
    assert_eq!(rows(&db, "SELECT * FROM people"), ["1|A|Gd"]);
    let merge = "MERGE INTO people p USING (VALUES (1, 'm', 'Wa'), (5, 'n', 'Kr'), (6, 'skip', 'Kr')) v(id, n, c) ON p.id = v.id \
        WHEN MATCHED THEN UPDATE SET name = v.n, city = v.c WHEN NOT MATCHED THEN INSERT VALUES (v.id, v.n, v.c) RETURNING merge_action(), p.*";
    assert_eq!(rows(&db, merge), ["UPDATE|1|M|Wa", "INSERT|5|N|Kr"]);
    assert_eq!(exec(&db, "MERGE INTO people p USING (VALUES (1)) v(id) ON p.id = v.id WHEN MATCHED THEN DELETE WHEN NOT MATCHED BY SOURCE THEN UPDATE SET name = 'z'"), 2);
    assert_eq!(rows(&db, "SELECT * FROM people"), ["5|Z|Kr"]);
    // parametry i WITH
    db.execute("INSERT INTO people VALUES ($1, $2, $3)", &[Value::Integer(7), Value::Text("p".into()), Value::Text("Kr".into())]).unwrap();
    assert_eq!(rows(&db, "WITH d AS (DELETE FROM people WHERE id = 5 RETURNING *) SELECT d.name, (SELECT count(*) FROM people) FROM d"), ["Z|2"]);
    assert_eq!(rows(&db, "WITH s AS (SELECT 8 AS id) INSERT INTO people SELECT id, 'w', 'Wa' FROM s RETURNING id"), ["8"]);
    assert_eq!(rows(&db, "SELECT * FROM people ORDER BY id"), ["7|P|Kr", "8|W|Wa"]);
    // widok nie ma klucza, więc ON CONFLICT z celem nie ma do czego pasować
    assert_eq!(fail(&db, "INSERT INTO people VALUES (8, 'q', 'Wa') ON CONFLICT (id) DO NOTHING").code, "42P10");
    assert_eq!(exec(&db, "INSERT INTO people VALUES (9, 'q', 'Wa') ON CONFLICT DO NOTHING"), 1);
    // błąd z wyzwalacza wycofuje całą instrukcję
    assert_eq!(fail(&db, "INSERT INTO people VALUES (10, 'q', 'Wa'), (8, 'q', 'Wa')").code, "23505");
    assert_eq!(rows(&db, "SELECT count(*) FROM people"), ["3"]);
    db.check_integrity().unwrap();
}

#[test]
fn instead_of_fires_for_every_joined_pair() {
    let db = people();
    exec(&db, "INSERT INTO people VALUES (1, 'ala', 'Wa')");
    assert_eq!(exec(&db, "UPDATE people p SET name = v.n FROM (VALUES ('a'), ('b')) v(n)"), 2);
    assert_eq!(rows(&db, "SELECT name FROM person"), ["B"]);
}

#[test]
fn instead_of_with_statement_triggers_and_partial_sets() {
    let db = db(&[
        LOG,
        NOTE,
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "CREATE VIEW v AS SELECT * FROM t WHERE a > 0",
        "CREATE TRIGGER s1 BEFORE INSERT OR UPDATE ON v FOR EACH STATEMENT EXECUTE FUNCTION note()",
        "CREATE TRIGGER s2 AFTER INSERT OR UPDATE ON v FOR EACH STATEMENT EXECUTE FUNCTION note()",
    ]);
    // widok zmieniany automatycznie: wyzwalacze STATEMENT widoku nie działają, bo zmiana idzie do tabeli
    exec(&db, "INSERT INTO v VALUES (1, 1)");
    assert!(log(&db).is_empty());
    exec(&db, "CREATE TRIGGER i INSTEAD OF INSERT ON v FOR EACH ROW EXECUTE FUNCTION note()");
    assert_eq!(exec(&db, "INSERT INTO v VALUES (2, 2)"), 0); // note() oddaje NULL
    assert_eq!(log(&db), ["s1:v:BEFORE:INSERT:STATEMENT", "i:v:INSTEAD OF:INSERT:ROW", "s2:v:AFTER:INSERT:STATEMENT"]);
    assert_eq!(exec(&db, "UPDATE v SET a = 5"), 1);
    assert!(log(&db).is_empty());
    let merge = "MERGE INTO v USING (VALUES (1)) s(id) ON v.id = s.id WHEN MATCHED THEN UPDATE SET a = 6 WHEN NOT MATCHED THEN INSERT VALUES (9, 9)";
    let e = fail(&db, merge);
    assert_eq!((e.code, e.message.as_str()), ("0A000", "cannot merge into view \"v\""));
    assert_eq!(
        rows(&db, "SELECT is_updatable, is_trigger_updatable, is_trigger_deletable, is_trigger_insertable_into FROM information_schema.views"),
        ["YES|NO|NO|YES"]
    );
    exec(&db, "DROP TRIGGER i ON v");
    assert_eq!(exec(&db, merge), 1);
    db.check_integrity().unwrap();
}

#[test]
fn updatable_view_over_instead_of() {
    let db = people();
    exec(&db, "CREATE VIEW wa AS SELECT id, city, name AS who, id * 2 AS twice FROM people WHERE city = 'Wa' WITH CHECK OPTION");
    assert_eq!(rows(&db, "INSERT INTO wa (id, city, who) VALUES (1, 'Wa', 'ala') RETURNING *"), ["1|Wa|ALA|2"]);
    assert_eq!(fail(&db, "INSERT INTO wa (id, city, who) VALUES (2, 'Kr', 'ola')").code, "44000");
    exec(&db, "INSERT INTO people VALUES (3, 'x', 'Kr')");
    assert_eq!(rows(&db, "UPDATE wa SET who = 'b' WHERE twice < 100 RETURNING who, twice"), ["B|2"]);
    assert_eq!(fail(&db, "UPDATE wa SET twice = 1").code, "0A000");
    assert_eq!(exec(&db, "DELETE FROM wa"), 1);
    assert_eq!(rows(&db, "SELECT id FROM people"), ["3"]);
}

#[test]
fn view_triggers_follow_the_view() {
    let path = std::env::temp_dir().join(format!("jadeite-trigger-kinds-{}.jdt", std::process::id()));
    let clean = || [path.clone(), format!("{}-wal", path.display()).into()].iter().for_each(|f| drop(std::fs::remove_file(f)));
    clean();
    {
        let db = Db::open(&path).unwrap();
        for s in [
            LOG,
            NOTE,
            "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
            "CREATE VIEW v AS SELECT id, a FROM t",
            "CREATE TRIGGER i INSTEAD OF INSERT OR DELETE ON v FOR EACH ROW EXECUTE FUNCTION note('x')",
            "CREATE TRIGGER s AFTER UPDATE OF a ON v FOR EACH STATEMENT EXECUTE FUNCTION note()",
            "CREATE TRIGGER tr BEFORE TRUNCATE ON t EXECUTE FUNCTION note()",
            "CREATE TRIGGER n AFTER UPDATE ON t REFERENCING NEW TABLE AS fresh OLD TABLE stale EXECUTE FUNCTION note()",
            "CREATE CONSTRAINT TRIGGER c AFTER INSERT ON t DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION note()",
        ] {
            exec(&db, s);
        }
        db.close().unwrap();
    }
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    let list = "SELECT event_object_table, trigger_name, event_manipulation, action_timing, action_reference_old_table, action_reference_new_table \
        FROM information_schema.triggers ORDER BY 1, 2, 3";
    let expected = ["t|c|INSERT|AFTER|NULL|NULL", "t|n|UPDATE|AFTER|stale|fresh", "v|i|DELETE|INSTEAD OF|NULL|NULL", "v|i|INSERT|INSTEAD OF|NULL|NULL", "v|s|UPDATE|AFTER|NULL|NULL"];
    assert_eq!(rows(&db, list), expected);
    assert_eq!(rows(&db, "SELECT event_object_table, event_object_column FROM information_schema.triggered_update_columns"), ["v|a"]);
    // zmiany widoku i tabeli zostawiają wyzwalacze na miejscu
    for s in [
        "CREATE OR REPLACE VIEW v AS SELECT id, a, 1 AS b FROM t",
        "ALTER TABLE t RENAME COLUMN a TO aa",
        "ALTER TABLE t RENAME TO t2",
        "ALTER TABLE t2 RENAME TO t",
        "ALTER VIEW v RENAME TO w",
        "ALTER VIEW w RENAME TO v",
        "ALTER TRIGGER i ON v RENAME TO j",
        "ALTER TRIGGER j ON v RENAME TO i",
    ] {
        exec(&db, s);
        assert_eq!(rows(&db, "SELECT count(*) FROM information_schema.triggers"), ["5"], "{s}");
    }
    assert_eq!(rows(&db, list), expected);
    exec(&db, "INSERT INTO v VALUES (1, 1)");
    assert_eq!(log(&db), ["i:v:INSTEAD OF:INSERT:ROW"]);
    assert_eq!(fail(&db, "CREATE TRIGGER i INSTEAD OF UPDATE ON v FOR EACH ROW EXECUTE FUNCTION note()").code, "42710");
    assert_eq!(fail(&db, "DROP TRIGGER nope ON v").code, "42704");
    exec(&db, "DROP TRIGGER IF EXISTS nope ON v");
    let e = fail(&db, "DROP FUNCTION note()");
    assert_eq!(e.code, "2BP01");
    assert!(e.detail.unwrap().contains("trigger i on view v"));
    exec(&db, "DROP FUNCTION note() CASCADE");
    assert!(rows(&db, list).is_empty());
    assert_eq!(rows(&db, "SELECT count(*) FROM v"), ["0"]);
    db.check_integrity().unwrap();
    drop(db);
    clean();
}

// ---------------------------------------------------------------- TRUNCATE

#[test]
fn truncate_triggers() {
    let db = db(&[
        LOG,
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, pid INT REFERENCES p)",
        "CREATE FUNCTION note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
           INSERT INTO log (msg) VALUES (concat_ws(':', TG_NAME, TG_OP, TG_LEVEL, (SELECT count(*) FROM p), (SELECT count(*) FROM c))); RETURN NULL; END $$",
        "CREATE TRIGGER p1 BEFORE TRUNCATE ON p FOR EACH STATEMENT EXECUTE FUNCTION note()",
        "CREATE TRIGGER p2 AFTER TRUNCATE OR DELETE ON p EXECUTE FUNCTION note()",
        "CREATE TRIGGER c1 BEFORE TRUNCATE ON c EXECUTE FUNCTION note()",
        "CREATE TRIGGER c2 AFTER TRUNCATE ON c WHEN (1 > 0) EXECUTE FUNCTION note()",
        "INSERT INTO p VALUES (1), (2)",
        "INSERT INTO c VALUES (1, 1)",
    ]);
    exec(&db, "TRUNCATE p CASCADE");
    assert_eq!(log(&db), ["p1:TRUNCATE:STATEMENT:2:1", "c1:TRUNCATE:STATEMENT:2:1", "p2:TRUNCATE:STATEMENT:0:0", "c2:TRUNCATE:STATEMENT:0:0"]);
    exec(&db, "DELETE FROM p");
    assert_eq!(log(&db), ["p2:DELETE:STATEMENT:0:0"]);
    // TRUNCATE nie jest w standardzie, więc widać tylko DELETE
    assert_eq!(rows(&db, "SELECT trigger_name, event_manipulation FROM information_schema.triggers"), ["p2|DELETE"]);
    // wyzwalacz nie może przebudować żadnej z czyszczonych tabel
    exec(&db, "CREATE FUNCTION ddl() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN EXECUTE 'ALTER TABLE c ADD COLUMN x INT'; RETURN NULL; END $$");
    exec(&db, "CREATE TRIGGER p0 BEFORE TRUNCATE ON p EXECUTE FUNCTION ddl()");
    assert_eq!(fail(&db, "TRUNCATE p, c").code, "55006");
    // błąd w wyzwalaczu AFTER wycofuje czyszczenie
    exec(&db, "DROP TRIGGER p0 ON p");
    exec(&db, "CREATE FUNCTION boom() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'no'; END $$");
    exec(&db, "CREATE TRIGGER c3 AFTER TRUNCATE ON c EXECUTE FUNCTION boom()");
    exec(&db, "INSERT INTO p VALUES (1)");
    assert_eq!(fail(&db, "TRUNCATE p CASCADE").message, "no");
    assert_eq!(rows(&db, "SELECT count(*) FROM p"), ["1"]);
    db.check_integrity().unwrap();
}

// ---------------------------------------------------------------- REFERENCING

const SUMS: &str = "CREATE FUNCTION sums() RETURNS trigger LANGUAGE plpgsql AS $$
    DECLARE o TEXT; n TEXT;
    BEGIN
      IF TG_OP <> 'INSERT' THEN SELECT string_agg(id || '=' || a, ',' ORDER BY id) INTO o FROM old_rows; END IF;
      IF TG_OP <> 'DELETE' THEN SELECT string_agg(id || '=' || a, ',' ORDER BY id) INTO n FROM new_rows; END IF;
      INSERT INTO log (msg) VALUES (concat(TG_TABLE_NAME, ' ', TG_OP, ' ', TG_LEVEL, ' [', o, '] [', n, ']'));
      RETURN NULL;
    END $$";

fn sums(table: &str, level: &str) -> [String; 3] {
    let one = |event: &str, names: &str| {
        format!("CREATE TRIGGER {event}_{level} AFTER {event} ON {table} REFERENCING {names} FOR EACH {level} EXECUTE FUNCTION sums()")
    };
    [one("INSERT", "NEW TABLE AS new_rows"), one("UPDATE", "OLD TABLE AS old_rows NEW TABLE AS new_rows"), one("DELETE", "OLD TABLE AS old_rows")]
}

#[test]
fn transition_tables_hold_all_rows_of_the_statement() {
    let db = db(&[LOG, SUMS, "CREATE TABLE t (id INT PRIMARY KEY, a INT)"]);
    for s in &sums("t", "STATEMENT") {
        exec(&db, s);
    }
    exec(&db, "INSERT INTO t SELECT g, g * 10 FROM generate_series(1, 4) g");
    exec(&db, "UPDATE t SET a = a + 1 WHERE id < 3");
    exec(&db, "UPDATE t SET id = id + 1 WHERE id = 4");
    exec(&db, "DELETE FROM t WHERE id = 5");
    exec(&db, "DELETE FROM t WHERE id = 99");
    assert_eq!(
        log(&db),
        [
            "t INSERT STATEMENT [] [1=10,2=20,3=30,4=40]",
            "t UPDATE STATEMENT [1=10,2=20] [1=11,2=21]",
            "t UPDATE STATEMENT [4=40] [5=40]",
            "t DELETE STATEMENT [5=40] []",
            "t DELETE STATEMENT [] []",
        ]
    );
    // upsert i MERGE: osobno wstawione i zmienione, w kolejności PostgreSQL
    exec(&db, "INSERT INTO t VALUES (1, 0), (7, 0) ON CONFLICT (id) DO UPDATE SET a = 100");
    assert_eq!(log(&db), ["t UPDATE STATEMENT [1=11] [1=100]", "t INSERT STATEMENT [] [7=0]"]);
    exec(&db, "MERGE INTO t USING (VALUES (1), (2), (8)) s(id) ON t.id = s.id WHEN MATCHED AND t.id = 1 THEN DELETE \
        WHEN MATCHED THEN UPDATE SET a = 5 WHEN NOT MATCHED THEN INSERT VALUES (s.id, 8)");
    assert_eq!(log(&db), ["t DELETE STATEMENT [1=100] []", "t UPDATE STATEMENT [2=21] [2=5]", "t INSERT STATEMENT [] [8=8]"]);
    // kilka zmian tej samej tabeli w WITH: wyzwalacz raz, ze wszystkimi wierszami
    exec(&db, "WITH x AS (INSERT INTO t VALUES (20, 1) RETURNING 1) INSERT INTO t VALUES (21, 2)");
    assert_eq!(log(&db), ["t INSERT STATEMENT [] [20=1,21=2]"]);
    db.check_integrity().unwrap();
}

#[test]
fn transition_tables_in_row_triggers_and_cascades() {
    let db = db(&[
        LOG,
        SUMS,
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "CREATE TABLE c (id INT PRIMARY KEY, a INT REFERENCES t ON DELETE CASCADE ON UPDATE CASCADE)",
        "INSERT INTO t VALUES (1, 1), (2, 2), (3, 3)",
        "INSERT INTO c VALUES (10, 1), (11, 2), (12, 2)",
    ]);
    for s in sums("t", "ROW").iter().chain(&sums("c", "STATEMENT")) {
        exec(&db, s);
    }
    exec(&db, "DELETE FROM t WHERE id < 3");
    assert_eq!(log(&db), ["t DELETE ROW [1=1,2=2] []", "t DELETE ROW [1=1,2=2] []", "c DELETE STATEMENT [10=1,11=2,12=2] []"]);
    // kaskada bez pasujących wierszy to dla wyzwalaczy STATEMENT nadal instrukcja
    exec(&db, "UPDATE t SET id = 4");
    assert_eq!(log(&db), ["t UPDATE ROW [3=3] [4=3]", "c UPDATE STATEMENT [] []"]);
}

#[test]
fn transition_tables_behave_like_tables() {
    let db = db(&[LOG, "CREATE TABLE t (id INT PRIMARY KEY, a TEXT COLLATE \"pl-x-icu\")", "CREATE TABLE n (id INT PRIMARY KEY, a TEXT)", "INSERT INTO n VALUES (0, 'real')"]);
    // nazwa zasłania prawdziwą tabelę `n`, także w EXECUTE, WITH, podzapytaniu, pętli i DML-u
    exec(
        &db,
        "CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$
         DECLARE r RECORD; k INT;
         BEGIN
           FOR r IN SELECT * FROM n ORDER BY a LOOP INSERT INTO log (msg) VALUES (r.a); END LOOP;
           EXECUTE 'SELECT count(*) FROM n' INTO k;
           INSERT INTO log (msg) VALUES ('execute ' || k);
           WITH w AS (SELECT * FROM n WHERE id > 1) SELECT count(*) INTO k FROM w;
           INSERT INTO log (msg) SELECT 'with ' || k || ' ' || x.id FROM n x JOIN n y ON x.id = y.id WHERE x.id = (SELECT max(id) FROM n);
           UPDATE t SET a = t.a || '!' FROM n WHERE n.id = t.id;
           IF EXISTS (SELECT 1 FROM n WHERE a = 'real') THEN RAISE EXCEPTION 'wrong table'; END IF;
           RETURN NULL;
         END $$",
    );
    exec(&db, "CREATE TRIGGER x AFTER INSERT ON t REFERENCING NEW TABLE AS n EXECUTE FUNCTION f()");
    for _ in 0..2 {
        exec(&db, "INSERT INTO t VALUES (1, 'ż'), (2, 'ą'), (3, 'b')");
        assert_eq!(log(&db), ["ą", "b", "ż", "execute 3", "with 2 3"]);
        assert_eq!(rows(&db, "SELECT a FROM t ORDER BY id"), ["ż!", "ą!", "b!"]);
        exec(&db, "DELETE FROM t");
    }
    // tabeli przejściowej nie wolno zmieniać, a poza wyzwalaczem jej nie ma
    exec(&db, "CREATE OR REPLACE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN DELETE FROM n; RETURN NULL; END $$");
    let e = fail(&db, "INSERT INTO t VALUES (1, 'a')");
    assert_eq!((e.code, e.message.as_str()), ("42809", "relation \"n\" cannot be the target of a modifying statement"));
    assert_eq!(rows(&db, "SELECT a FROM n"), ["real"]);
    // ta sama funkcja w wyzwalaczu bez REFERENCING czyta prawdziwą tabelę (plan nie może pochodzić z poprzedniego)
    exec(&db, "CREATE OR REPLACE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$ DECLARE r TEXT; BEGIN \
        SELECT string_agg(a, ',') INTO r FROM n; INSERT INTO log (msg) VALUES (r); RETURN NULL; END $$");
    exec(&db, "CREATE TRIGGER y AFTER INSERT ON t EXECUTE FUNCTION f()");
    exec(&db, "INSERT INTO t VALUES (1, 'a')");
    exec(&db, "INSERT INTO t VALUES (2, 'b')");
    assert_eq!(log(&db), ["a", "real", "b", "real"]);
}

// ---------------------------------------------------------------- CONSTRAINT TRIGGER

/// Konto nie może zejść poniżej zera, ale dopiero na końcu transakcji.
fn accounts(defer: &str) -> Db {
    db(&[
        LOG,
        "CREATE TABLE acc (id INT PRIMARY KEY, sum INT)",
        "INSERT INTO acc VALUES (1, 10), (2, 0)",
        "CREATE FUNCTION positive() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
           IF (SELECT sum FROM acc WHERE id = NEW.id) < 0 THEN RAISE EXCEPTION 'negative %', NEW.id USING ERRCODE = '23514'; END IF;
           INSERT INTO log (msg) VALUES (concat_ws(':', TG_NAME, OLD.sum, NEW.sum)); RETURN NULL; END $$",
        &format!("CREATE CONSTRAINT TRIGGER pos AFTER UPDATE ON acc {defer} FOR EACH ROW WHEN (NEW.sum <> OLD.sum) EXECUTE FUNCTION positive()"),
    ])
}

#[test]
fn constraint_triggers_wait_for_commit() {
    let db = accounts("DEFERRABLE INITIALLY DEFERRED");
    let mut tx = db.begin().unwrap();
    tx.execute("UPDATE acc SET sum = sum - 15 WHERE id = 1", &[]).unwrap();
    tx.execute("UPDATE acc SET sum = sum + 15 WHERE id = 1", &[]).unwrap();
    tx.execute("UPDATE acc SET sum = sum WHERE id = 2", &[]).unwrap(); // WHEN od razu odrzuca
    assert_eq!(tx.query("SELECT count(*) FROM log", &[]).unwrap().map(text).next().unwrap(), "0");
    tx.commit().unwrap();
    assert_eq!(log(&db), ["pos:10:-5", "pos:-5:10"]);

    let mut tx = db.begin().unwrap();
    tx.execute("UPDATE acc SET sum = -1 WHERE id = 1", &[]).unwrap();
    assert_eq!(sql_error(tx.commit().unwrap_err()).code, "23514");
    assert_eq!(rows(&db, "SELECT sum FROM acc WHERE id = 1"), ["10"]);

    // autocommit: koniec instrukcji jest końcem transakcji, także gdy zmiana jest w funkcji
    assert_eq!(fail(&db, "UPDATE acc SET sum = -1 WHERE id = 1").code, "23514");
    exec(&db, "CREATE FUNCTION move(n INT) RETURNS INT LANGUAGE plpgsql AS $$ BEGIN \
        UPDATE acc SET sum = sum - n WHERE id = 1; UPDATE acc SET sum = sum + n WHERE id = 1; RETURN 1; END $$");
    assert_eq!(rows(&db, "SELECT move(50)"), ["1"]);
    assert_eq!(log(&db), ["pos:10:-40", "pos:-40:10"]);
    exec(&db, "DO $$ BEGIN PERFORM move(60); END $$");
    assert_eq!(log(&db).len(), 2);
    db.check_integrity().unwrap();
}

#[test]
fn constraint_triggers_and_set_constraints() {
    let db = accounts("DEFERRABLE");
    // INITIALLY IMMEDIATE
    let mut tx = db.begin().unwrap();
    assert_eq!(sql_error(tx.execute("UPDATE acc SET sum = -1 WHERE id = 1", &[]).unwrap_err()).code, "23514");
    drop(tx);
    let mut tx = db.begin().unwrap();
    tx.execute("SET CONSTRAINTS pos DEFERRED", &[]).unwrap();
    tx.execute("UPDATE acc SET sum = -1 WHERE id = 1", &[]).unwrap();
    // z czekającym wywołaniem tabeli nie wolno zmienić, ale nowy wyzwalacz wolno dodać
    tx.execute("CREATE TRIGGER other AFTER DELETE ON acc FOR EACH ROW EXECUTE FUNCTION positive()", &[]).unwrap();
    tx.execute("SAVEPOINT s", &[]).unwrap();
    for sql in ["ALTER TABLE acc ADD COLUMN x INT", "DROP TRIGGER pos ON acc", "TRUNCATE acc", "DROP TABLE acc"] {
        assert_eq!(sql_error(tx.execute(sql, &[]).unwrap_err()).code, "55006", "{sql}");
        tx.execute("ROLLBACK TO s", &[]).unwrap();
    }
    assert_eq!(sql_error(tx.execute("SET CONSTRAINTS ALL IMMEDIATE", &[]).unwrap_err()).code, "23514");
    tx.execute("ROLLBACK TO s", &[]).unwrap();
    tx.execute("UPDATE acc SET sum = 3 WHERE id = 1", &[]).unwrap();
    tx.execute("SET CONSTRAINTS pos IMMEDIATE", &[]).unwrap();
    assert_eq!(tx.query("SELECT count(*) FROM log", &[]).unwrap().map(text).next().unwrap(), "2");
    tx.commit().unwrap();
    assert_eq!(log(&db).len(), 2);

    // powrót do savepointu porzuca późniejsze wywołania, wcześniejsze zostają
    let mut tx = db.begin().unwrap();
    tx.execute("SET CONSTRAINTS ALL DEFERRED", &[]).unwrap();
    tx.execute("UPDATE acc SET sum = 4 WHERE id = 1", &[]).unwrap();
    tx.execute("SAVEPOINT s", &[]).unwrap();
    tx.execute("UPDATE acc SET sum = -4 WHERE id = 1", &[]).unwrap();
    tx.execute("ROLLBACK TO s", &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(log(&db), ["pos:3:4"]);

    let plain = accounts("");
    let mut tx = plain.begin().unwrap();
    let e = sql_error(tx.execute("SET CONSTRAINTS pos DEFERRED", &[]).unwrap_err());
    assert_eq!((e.code, e.message.as_str()), ("42809", "constraint \"pos\" is not deferrable"));
}

#[test]
fn deferred_triggers_can_queue_more_work() {
    let db = db(&[
        LOG,
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, pid INT REFERENCES p DEFERRABLE INITIALLY DEFERRED)",
        // każde odłożone wywołanie odkłada następne, a klucz obcy z wyzwalacza też czeka na swoją kolej
        "CREATE FUNCTION next() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
           INSERT INTO log (msg) VALUES (concat(NEW.id, ' ', now() = (SELECT started FROM clock)));
           IF NEW.id < 4 THEN INSERT INTO t VALUES (NEW.id + 1); INSERT INTO c VALUES (NEW.id, NEW.id);
           ELSE INSERT INTO p SELECT id FROM t; END IF;
           RETURN NULL; END $$",
        "CREATE TABLE clock (started TIMESTAMPTZ)",
        "CREATE CONSTRAINT TRIGGER n AFTER INSERT ON t INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION next()",
    ]);
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO clock VALUES (now())", &[]).unwrap();
    tx.execute("INSERT INTO t VALUES (3)", &[]).unwrap();
    assert_eq!(tx.query("SELECT count(*) FROM t", &[]).unwrap().map(text).next().unwrap(), "1");
    // 3 wstawia c(3, 3) i 4; klucze sprawdzane są po wywołaniach z tej samej rundy, więc brakuje jeszcze p(3)
    let done = tx.commit();
    assert!(done.is_ok(), "{done:?}");
    assert_eq!(log(&db), ["3 t", "4 t"]);
    db.check_integrity().unwrap();
}

#[test]
fn constraint_trigger_in_a_procedure_with_commit() {
    let db = accounts("DEFERRABLE INITIALLY DEFERRED");
    exec(&db, "CREATE PROCEDURE p(bad BOOLEAN) LANGUAGE plpgsql AS $$ BEGIN \
        UPDATE acc SET sum = -5 WHERE id = 2; UPDATE acc SET sum = 5 WHERE id = 2; COMMIT; \
        IF bad THEN UPDATE acc SET sum = -5 WHERE id = 2; END IF; END $$");
    exec(&db, "CALL p(false)");
    assert_eq!(log(&db), ["pos:0:-5", "pos:-5:5"]);
    assert_eq!(fail(&db, "CALL p(true)").code, "23514");
    assert_eq!(rows(&db, "SELECT sum FROM acc WHERE id = 2"), ["5"]); // pierwsza część była już zatwierdzona
}

#[test]
fn savepoints_inside_functions_drop_queued_triggers() {
    let db = accounts("DEFERRABLE INITIALLY DEFERRED");
    exec(&db, "DO $$ BEGIN UPDATE acc SET sum = 11 WHERE id = 1; \
        BEGIN UPDATE acc SET sum = -11 WHERE id = 1; RAISE EXCEPTION 'x'; EXCEPTION WHEN OTHERS THEN NULL; END; END $$");
    assert_eq!(log(&db), ["pos:10:11"]);
}

#[test]
fn instead_of_triggers_and_schema_changes() {
    let db = db(&[
        LOG,
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
        "CREATE FUNCTION seen(n INT) RETURNS INT LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log (msg) VALUES ('seen ' || n); RETURN n; END $$",
        "CREATE VIEW v AS SELECT seen(id) AS id, a FROM t",
        "CREATE FUNCTION io() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
           IF OLD.a = 100 THEN EXECUTE 'DROP VIEW v'; ELSE UPDATE t SET a = a * 2; END IF; RETURN NEW; END $$",
        "CREATE TRIGGER io INSTEAD OF UPDATE ON v FOR EACH ROW EXECUTE FUNCTION io()",
    ]);
    // widok czyta stan sprzed instrukcji i jest liczony raz, choć wyzwalacz zmienia jego tabelę
    assert_eq!(rows(&db, "UPDATE v SET a = a + 1 RETURNING id, a"), ["1|2", "2|3"]);
    assert_eq!(log(&db), ["seen 1", "seen 2"]);
    assert_eq!(rows(&db, "SELECT a FROM t ORDER BY id"), ["4", "8"]);
    exec(&db, "UPDATE t SET a = 100 WHERE id = 1");
    assert_eq!(fail(&db, "UPDATE v SET a = 0").code, "55006");
    assert_eq!(rows(&db, "SELECT count(*) FROM information_schema.views"), ["1"]);
    db.check_integrity().unwrap();
}
