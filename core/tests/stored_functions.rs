//! Funkcje użytkownika w wyrażeniach zapisanych w opisie tabeli (0.9.0, 21h2): `DEFAULT`, `CHECK`, indeksy, `USING` i `WHEN`.

use jadeite::{Db, Error, SqlError, Value};

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    run(&db, setup);
    db
}

#[track_caller]
fn run(db: &Db, list: &[&str]) {
    for s in list {
        db.execute(s, &[]).unwrap_or_else(|e| panic!("{s}: {e}"));
    }
}

#[track_caller]
fn rows(db: &Db, sql: &str) -> Vec<String> {
    let text = |v: &Value| if matches!(v, Value::Null) { "NULL".to_string() } else { v.to_string() };
    let all = db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    all.map(|r| r.unwrap_or_else(|e| panic!("{sql}: {e}")).into_values().iter().map(text).collect::<Vec<_>>().join("|")).collect()
}

#[track_caller]
fn fail(db: &Db, sql: &str) -> SqlError {
    match db.execute(sql, &[]).map(|_| panic!("no error: {sql}")).unwrap_err() {
        Error::Sql(e) => *e,
        e => panic!("{sql}: {e}"),
    }
}

const NORM: &str = "CREATE FUNCTION norm(t text) RETURNS text IMMUTABLE LANGUAGE sql AS 'SELECT lower(trim(t))'";
const IS_CODE: &str = "CREATE FUNCTION is_code(t text) RETURNS boolean IMMUTABLE LANGUAGE plpgsql AS 'BEGIN RETURN length(t) = 3; END'";
/// Numeruje z tabeli-licznika: funkcja z DEFAULT, która zapisuje.
const NEXT_NO: &str = "CREATE FUNCTION next_no(kind text) RETURNS integer LANGUAGE plpgsql AS \
    'DECLARE r integer; BEGIN UPDATE counter SET n = n + 1 WHERE name = kind RETURNING n INTO r; RETURN r; END'";

#[test]
fn defaults() {
    let db = db(&[
        "CREATE TABLE counter (name TEXT PRIMARY KEY, n INT)",
        "INSERT INTO counter VALUES ('inv', 100)",
        NEXT_NO,
        "CREATE FUNCTION started() RETURNS timestamptz LANGUAGE sql AS 'SELECT now()'",
        "CREATE TABLE inv (id INT PRIMARY KEY, no INT DEFAULT next_no('inv'), at timestamptz DEFAULT started())",
    ]);
    run(&db, &["INSERT INTO inv (id) VALUES (1), (2)", "INSERT INTO inv VALUES (3, DEFAULT), (4, 7)", "INSERT INTO inv (id) SELECT id + 4 FROM inv WHERE id <= 2"]);
    assert_eq!(rows(&db, "SELECT id, no, at IS NOT NULL FROM inv ORDER BY id"), ["1|101|true", "2|102|true", "3|103|true", "4|7|true", "5|104|true", "6|105|true"]);
    assert_eq!(rows(&db, "SELECT count(DISTINCT at) FROM inv WHERE id <= 2"), ["1"], "now() jest wspólne dla instrukcji");
    run(&db, &[
        "UPDATE inv SET no = DEFAULT WHERE id = 4",
        "INSERT INTO inv (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET no = DEFAULT",
        "MERGE INTO inv USING (VALUES (10), (11)) s(id) ON inv.id = s.id WHEN NOT MATCHED THEN INSERT (id) VALUES (s.id)",
        "WITH x AS (INSERT INTO inv (id) VALUES (20) RETURNING id) INSERT INTO inv (id) SELECT id + 1 FROM x",
    ]);
    assert_eq!(rows(&db, "SELECT no FROM inv WHERE id = 4"), ["106"]);
    // wiersz z ON CONFLICT liczy najpierw swoje wartości domyślne (107), potem SET (108)
    assert_eq!(rows(&db, "SELECT no FROM inv WHERE id IN (1, 10, 11, 20, 21) ORDER BY id"), ["108", "109", "110", "111", "112"]);
    assert_eq!(rows(&db, "SELECT n FROM counter"), ["112"]);
    // błąd cofa też licznik
    assert_eq!(fail(&db, "INSERT INTO inv (id) VALUES (30), (30)").code, "23505");
    assert_eq!(rows(&db, "SELECT n FROM counter"), ["112"]);
    // nowa kolumna: osobny wynik dla każdego wiersza
    run(&db, &["ALTER TABLE inv ADD COLUMN extra INT DEFAULT next_no('inv')"]);
    assert_eq!(rows(&db, "SELECT count(DISTINCT extra), min(extra), max(extra) FROM inv"), ["10|113|122"]);
    run(&db, &["ALTER TABLE inv ALTER COLUMN extra SET DEFAULT next_no('inv') + 1000", "INSERT INTO inv (id) VALUES (40)"]);
    assert_eq!(rows(&db, "SELECT no, extra FROM inv WHERE id = 40"), ["123|1124"]);
    assert_eq!(fail(&db, "ALTER TABLE inv ALTER COLUMN extra SET DEFAULT missing()").code, "42883");
    db.check_integrity().unwrap();
}

#[test]
fn default_that_writes_to_the_same_table() {
    // tabela bez klucza głównego: ukryty numer wiersza musi uwzględnić wiersz dodany przez funkcję
    let db = db(&[
        "CREATE TABLE t (a INT, b INT)",
        "CREATE FUNCTION spawn() RETURNS integer LANGUAGE plpgsql AS 'BEGIN INSERT INTO t VALUES (0, 0); RETURN 1; END'",
        "ALTER TABLE t ALTER COLUMN b SET DEFAULT spawn()",
        "INSERT INTO t (a) VALUES (1), (2)",
        "MERGE INTO t USING (VALUES (3), (4)) s(a) ON false WHEN NOT MATCHED THEN INSERT (a) VALUES (s.a)",
    ]);
    assert_eq!(rows(&db, "SELECT a, count(*) FROM t GROUP BY a ORDER BY a"), ["0|4", "1|1", "2|1", "3|1", "4|1"]);
    assert_eq!(fail(&db, "ALTER TABLE t ADD COLUMN c INT DEFAULT spawn()").code, "55006");
    assert_eq!(rows(&db, "SELECT count(*) FROM t"), ["8"]);
    // funkcja, która bez końca woła samą siebie przez DEFAULT
    run(&db, &[
        "CREATE TABLE r (a INT, b INT)",
        "CREATE FUNCTION again() RETURNS integer LANGUAGE plpgsql AS 'BEGIN INSERT INTO r (a) VALUES (1); RETURN 1; END'",
        "ALTER TABLE r ALTER COLUMN b SET DEFAULT again()",
    ]);
    assert_eq!(fail(&db, "INSERT INTO r (a) VALUES (1)").code, "54001");
    assert_eq!(rows(&db, "SELECT count(*) FROM r"), ["0"]);
    // to samo przez wyzwalacz BEFORE
    run(&db, &[
        "CREATE TABLE u (a INT)",
        "CREATE FUNCTION twice() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN IF NEW.a > 0 THEN INSERT INTO u VALUES (-NEW.a); END IF; RETURN NEW; END'",
        "CREATE TRIGGER tw BEFORE INSERT ON u FOR EACH ROW EXECUTE FUNCTION twice()",
        "INSERT INTO u VALUES (1), (2)",
    ]);
    assert_eq!(rows(&db, "SELECT a FROM u ORDER BY a"), ["-2", "-1", "1", "2"]);
    db.check_integrity().unwrap();
}

#[test]
fn set_default_of_a_foreign_key() {
    let db = db(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "INSERT INTO p VALUES (1), (2), (3)",
        "CREATE FUNCTION fallback() RETURNS integer LANGUAGE sql AS 'SELECT min(id) FROM p'",
        "CREATE TABLE c (id INT PRIMARY KEY, p INT DEFAULT fallback() REFERENCES p ON DELETE SET DEFAULT)",
        "INSERT INTO c VALUES (1, 3), (2, 2)",
        "DELETE FROM p WHERE id = 3",
    ]);
    assert_eq!(rows(&db, "SELECT id, p FROM c ORDER BY id"), ["1|1", "2|2"]);
    db.check_integrity().unwrap();
}

#[test]
fn checks() {
    let db = db(&[
        IS_CODE,
        "CREATE TABLE t (id INT PRIMARY KEY, code TEXT CHECK (is_code(code)))",
        "INSERT INTO t VALUES (1, 'abc'), (2, NULL)",
    ]);
    for sql in [
        "INSERT INTO t VALUES (3, 'toolong')",
        "INSERT INTO t SELECT 3, 'x'",
        "UPDATE t SET code = 'x' WHERE id = 1",
        "UPDATE t SET code = 'x'",
        "INSERT INTO t VALUES (1, 'abc') ON CONFLICT (id) DO UPDATE SET code = 'x'",
        "MERGE INTO t USING (VALUES (1)) s(id) ON t.id = s.id WHEN MATCHED THEN UPDATE SET code = 'x'",
    ] {
        let e = fail(&db, sql);
        assert_eq!((e.code, e.message.contains("violates check constraint \"t_code_check\"")), ("23514", true), "{sql}: {}", e.message);
    }
    run(&db, &["UPDATE t SET code = 'xyz' WHERE id = 1", "UPDATE t SET code = 'xyz' WHERE id = 1"]);
    // istniejące wiersze
    run(&db, &["CREATE FUNCTION small(n integer) RETURNS boolean LANGUAGE sql AS 'SELECT n < 2'"]);
    assert_eq!(fail(&db, "ALTER TABLE t ADD CONSTRAINT s CHECK (small(id))").code, "23514");
    run(&db, &["DELETE FROM t WHERE id = 2", "ALTER TABLE t ADD CONSTRAINT s CHECK (small(id))"]);
    assert_eq!(fail(&db, "INSERT INTO t VALUES (5, NULL)").message, "new row for relation \"t\" violates check constraint \"s\"");
    // przepisanie tabeli też sprawdza
    assert_eq!(fail(&db, "ALTER TABLE t ALTER COLUMN code TYPE text USING code || 'q'").code, "23514");
    // funkcja w CHECK może czytać, ale nie pisać
    run(&db, &[
        "CREATE TABLE allowed (v TEXT)",
        "INSERT INTO allowed VALUES ('ok')",
        "CREATE FUNCTION is_allowed(x text) RETURNS boolean LANGUAGE sql AS 'SELECT EXISTS (SELECT 1 FROM allowed WHERE v = x)'",
        "CREATE TABLE u (v TEXT CHECK (is_allowed(v)))",
        "INSERT INTO u VALUES ('ok')",
        "CREATE FUNCTION logs(x text) RETURNS boolean LANGUAGE plpgsql AS 'BEGIN INSERT INTO allowed VALUES (x); RETURN true; END'",
        "CREATE TABLE z (v TEXT CHECK (logs(v)))",
    ]);
    assert_eq!(fail(&db, "INSERT INTO u VALUES ('no')").code, "23514");
    assert_eq!(fail(&db, "INSERT INTO z VALUES ('no')").code, "0A000");
    db.check_integrity().unwrap();
}

#[test]
fn indexes() {
    let db = db(&[
        NORM,
        IS_CODE,
        "CREATE TABLE t (id INT PRIMARY KEY, name TEXT)",
        "INSERT INTO t SELECT n, '  Name' || n || ' ' FROM generate_series(1, 2000) n",
        "CREATE UNIQUE INDEX t_norm ON t (norm(name))",
        "CREATE INDEX t_code ON t (id DESC) WHERE is_code(name)",
    ]);
    let plan = rows(&db, "EXPLAIN SELECT id FROM t WHERE norm(name) = 'name77'").join("\n");
    assert!(plan.contains("t_norm"), "{plan}");
    let plan = rows(&db, "EXPLAIN SELECT id FROM t WHERE is_code(name) ORDER BY id DESC LIMIT 3").join("\n");
    assert!(plan.contains("t_code"), "{plan}");
    assert_eq!(rows(&db, "SELECT id FROM t WHERE norm(name) = 'name77'"), ["77"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE norm(name) = norm(' NAME78')"), ["78"]);
    let e = fail(&db, "INSERT INTO t VALUES (3000, 'NAME5')");
    assert_eq!((e.code, e.detail.as_deref()), ("23505", Some("Key (norm(name))=(name5) already exists.")));
    run(&db, &[
        "INSERT INTO t VALUES (3000, 'NAME5') ON CONFLICT (norm(name)) DO UPDATE SET name = 'abc'",
        "UPDATE t SET name = 'Other' WHERE id = 77",
        "UPDATE t SET id = id + 10000 WHERE id = 78",
        "DELETE FROM t WHERE id = 79",
        "MERGE INTO t USING (VALUES (80, 'm80'), (9000, 'm9000')) s(id, n) ON t.id = s.id WHEN MATCHED THEN UPDATE SET name = n WHEN NOT MATCHED THEN INSERT VALUES (s.id, n)",
    ]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE is_code(name) ORDER BY id DESC LIMIT 3"), ["80", "5"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE norm(name) IN ('abc', 'other', 'name78', 'name79', 'm9000') ORDER BY id"), ["5", "77", "9000", "10078"]);
    db.check_integrity().unwrap();
    run(&db, &["REINDEX TABLE t", "ALTER TABLE t RENAME COLUMN name TO title", "ALTER TABLE t ADD COLUMN x INT DEFAULT 1", "VACUUM"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE norm(title) = 'other'"), ["77"]);
    db.check_integrity().unwrap();
    // inne rodzaje indeksów
    run(&db, &[
        "CREATE FUNCTION tags(t text) RETURNS text[] IMMUTABLE LANGUAGE sql AS $$ SELECT string_to_array(t, ' ') $$",
        "CREATE TABLE g (id INT PRIMARY KEY, t TEXT)",
        "CREATE INDEX g_tags ON g USING gin (tags(t))",
        "INSERT INTO g VALUES (1, 'a b'), (2, 'b c')",
        "UPDATE g SET t = 'c d' WHERE id = 1",
        "CREATE FUNCTION point(a real, b real) RETURNS vector IMMUTABLE LANGUAGE sql AS 'SELECT ARRAY[a, b]::vector'",
        "CREATE TABLE h (id INT PRIMARY KEY, a REAL, b REAL)",
        "CREATE INDEX h_point ON h USING hnsw ((point(a, b)::vector(2)) vector_l2_ops)",
        "INSERT INTO h VALUES (1, 0, 0), (2, 5, 5)",
        "UPDATE h SET a = 9 WHERE id = 1",
        "DELETE FROM h WHERE id = 2",
    ]);
    assert_eq!(rows(&db, "SELECT id FROM g WHERE tags(t) @> ARRAY['c'] ORDER BY id"), ["1", "2"]);
    db.check_integrity().unwrap();
    // zasady
    run(&db, &["CREATE FUNCTION stable(t text) RETURNS text STABLE LANGUAGE sql AS 'SELECT t'", "CREATE FUNCTION day(t timestamptz) RETURNS text IMMUTABLE LANGUAGE sql AS 'SELECT 1::text'"]);
    for (sql, code) in [
        ("CREATE INDEX bad ON t (stable(title))", "42P17"),
        ("CREATE INDEX bad ON t (id) WHERE stable(title) = 'a'", "42P17"),
        ("CREATE INDEX bad ON t (day(now()))", "42P17"),
        ("CREATE INDEX bad ON t (missing(title))", "42883"),
    ] {
        assert_eq!(fail(&db, sql).code, code, "{sql}");
    }
}

#[test]
fn replacing_a_function_rebuilds_indexes() {
    let db = db(&[
        NORM,
        "CREATE FUNCTION outer_norm(t text) RETURNS text IMMUTABLE LANGUAGE plpgsql AS 'BEGIN RETURN norm(t) || ''!''; END'",
        "CREATE TABLE t (id INT PRIMARY KEY, a TEXT)",
        "INSERT INTO t VALUES (1, ' A'), (2, 'b')",
        "CREATE UNIQUE INDEX i1 ON t (norm(a))",
        "CREATE INDEX i2 ON t (id) WHERE outer_norm(a) = 'a!'",
    ]);
    let replace = |body: &str, kind: &str| format!("CREATE OR REPLACE FUNCTION norm(t text) RETURNS text {kind} LANGUAGE sql AS '{body}'");
    run(&db, &[&replace("SELECT upper(trim(t))", "IMMUTABLE")]);
    db.check_integrity().unwrap();
    assert_eq!(rows(&db, "SELECT id FROM t WHERE norm(a) = 'A'"), ["1"]);
    run(&db, &["UPDATE t SET a = 'c' WHERE id = 1", "DELETE FROM t WHERE id = 1", "INSERT INTO t VALUES (3, 'q')"]);
    db.check_integrity().unwrap();
    // nowa treść łamie unikalność albo funkcja przestaje nadawać się do indeksu
    assert_eq!(fail(&db, &replace("SELECT ''x''::text", "IMMUTABLE")).code, "23505");
    assert_eq!(fail(&db, &replace("SELECT upper(trim(t))", "STABLE")).code, "42P17");
    db.check_integrity().unwrap();
    // funkcja oszukuje (czyta tabelę, która się zmienia): czytelny błąd, nie uszkodzenie bazy
    run(&db, &[
        "CREATE TABLE cfg (v TEXT)",
        "INSERT INTO cfg VALUES ('x')",
        "CREATE FUNCTION cheat(a text) RETURNS text IMMUTABLE LANGUAGE sql AS 'SELECT a || v FROM cfg'",
        "CREATE INDEX i3 ON t (cheat(a))",
        "UPDATE cfg SET v = 'y'",
    ]);
    let e = fail(&db, "DELETE FROM t WHERE id = 2");
    assert_eq!((e.code, e.hint.unwrap().starts_with("Run REINDEX INDEX i3")), ("55000", true));
    run(&db, &["REINDEX INDEX i3", "DELETE FROM t WHERE id = 2"]);
    db.check_integrity().unwrap();
}

#[test]
fn using_and_when() {
    let db = db(&[
        NORM,
        "CREATE TABLE t (id INT PRIMARY KEY, a TEXT)",
        "INSERT INTO t VALUES (1, ' A'), (2, 'b')",
        "ALTER TABLE t ALTER COLUMN a TYPE varchar(10) USING norm(a)",
        "CREATE TABLE log (x TEXT)",
        "CREATE FUNCTION note() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO log VALUES (TG_NAME || NEW.id); RETURN NEW; END'",
        "CREATE TRIGGER b BEFORE INSERT OR UPDATE ON t FOR EACH ROW WHEN (norm(NEW.a) = 'x') EXECUTE FUNCTION note()",
        "CREATE TRIGGER c AFTER INSERT OR UPDATE ON t FOR EACH ROW WHEN (norm(NEW.a) = 'x') EXECUTE FUNCTION note()",
        "INSERT INTO t VALUES (3, ' X'), (4, 'y')",
        "UPDATE t SET a = 'X ' WHERE id = 4",
    ]);
    assert_eq!(rows(&db, "SELECT a FROM t WHERE id < 3 ORDER BY id"), ["a", "b"]);
    assert_eq!(rows(&db, "SELECT x FROM log"), ["b3", "c3", "b4", "c4"]);
    let e = fail(&db, "DROP FUNCTION norm");
    assert_eq!(e.detail.as_deref(), Some("trigger b on table t depends on function norm(text)\ntrigger c on table t depends on function norm(text)"));
    db.check_integrity().unwrap();
}

#[test]
fn dependencies() {
    let db = db(&[
        NORM,
        IS_CODE,
        "CREATE FUNCTION first() RETURNS text LANGUAGE sql AS $$ SELECT 'abc' $$",
        "CREATE TABLE t (id INT PRIMARY KEY, a TEXT DEFAULT first() CHECK (is_code(a)))",
        "CREATE INDEX i ON t (norm(a))",
        "INSERT INTO t (id) VALUES (1)",
    ]);
    for (f, detail) in [
        ("first", "default value for column a of table t depends on function first()"),
        ("is_code", "constraint t_a_check on table t depends on function is_code(text)"),
        ("norm", "index i depends on function norm(text)"),
    ] {
        let e = fail(&db, &format!("DROP FUNCTION {f}"));
        assert_eq!((e.code, e.detail.as_deref()), ("2BP01", Some(detail)));
        run(&db, &[&format!("DROP FUNCTION {f} CASCADE")]);
    }
    run(&db, &["INSERT INTO t (id, a) VALUES (2, 'long')", "INSERT INTO t (id) VALUES (3)"]);
    assert_eq!(rows(&db, "SELECT a FROM t ORDER BY id"), ["abc", "long", "NULL"]);
    assert_eq!(fail(&db, "DROP INDEX i").code, "42704");
    db.check_integrity().unwrap();
    // nowy wariant nie może po cichu przejąć wywołania
    run(&db, &[
        "CREATE FUNCTION f(a bigint) RETURNS bigint IMMUTABLE LANGUAGE sql AS 'SELECT a'",
        "CREATE TABLE u (a INT CHECK (f(a) > 0))",
        "CREATE FUNCTION f(a text) RETURNS text LANGUAGE sql AS 'SELECT a'",
    ]);
    let e = fail(&db, "CREATE FUNCTION f(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a'");
    assert_eq!(e.message, "cannot create function f(integer): constraint u_a_check on table u would start to use it");
    run(&db, &["CREATE FUNCTION f(a integer, b integer) RETURNS integer LANGUAGE sql AS 'SELECT a'"]);
    let e = fail(&db, "CREATE OR REPLACE FUNCTION f(a integer, b integer DEFAULT 1) RETURNS integer LANGUAGE sql AS 'SELECT a'");
    assert_eq!(e.code, "0A000", "{}", e.message);
    // funkcja zwracająca wiersze tabeli, której indeks woła inny jej wariant: wczytanie nie może się zapętlić
    run(&db, &["CREATE INDEX ui ON u (f(a))", "CREATE FUNCTION f() RETURNS SETOF u LANGUAGE sql AS 'SELECT * FROM u'", "INSERT INTO u VALUES (5)"]);
    assert_eq!(rows(&db, "SELECT a FROM f()"), ["5"]);
    db.check_integrity().unwrap();
}

#[test]
fn transactions_and_reopening() {
    let path = std::env::temp_dir().join(format!("jadeite-stored-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    {
        let db = Db::open(&path).unwrap();
        // wszystko w jednej transakcji, która zmienia schemat (opisy czytane za każdym razem z pliku)
        let mut tx = db.begin().unwrap();
        for s in [
            "CREATE TABLE counter (name TEXT PRIMARY KEY, n INT)",
            "INSERT INTO counter VALUES ('t', 0)",
            NEXT_NO,
            NORM,
            IS_CODE,
            "CREATE TABLE t (id INT PRIMARY KEY DEFAULT next_no('t'), a TEXT CHECK (is_code(a)))",
            "CREATE UNIQUE INDEX i ON t (norm(a)) WHERE is_code(a)",
            "INSERT INTO t (a) VALUES ('Abc'), ('Def')",
            "SAVEPOINT s",
            "INSERT INTO t (a) VALUES ('zzz')",
            "ROLLBACK TO s",
            "INSERT INTO t (a) VALUES ('Ghi')",
        ] {
            tx.execute(s, &[]).unwrap_or_else(|e| panic!("{s}: {e}"));
        }
        tx.commit().unwrap();
        db.check_integrity().unwrap();
    }
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(rows(&db, "SELECT id, a FROM t WHERE norm(a) = 'ghi'"), ["3|Ghi"]);
    assert_eq!(fail(&db, "INSERT INTO t (a) VALUES ('GHI')").code, "23505");
    assert_eq!(fail(&db, "INSERT INTO t (a) VALUES ('GHIJ')").code, "23514");
    run(&db, &["INSERT INTO t (a) VALUES ('new')"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE a = 'new'"), ["4"]);
    drop(db);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

/// Ten sam ciąg zmian na tabeli z wyrażeniami przez funkcje i na takiej samej z funkcjami wbudowanymi daje ten sam stan.
#[test]
fn random_changes_match_built_in_expressions() {
    let db = db(&[
        "CREATE FUNCTION low(t text) RETURNS text IMMUTABLE LANGUAGE sql AS 'SELECT lower(t)'",
        "CREATE FUNCTION third(n integer) RETURNS integer IMMUTABLE STRICT LANGUAGE plpgsql AS 'BEGIN RETURN n % 3; END'",
        "CREATE TABLE f (id INT PRIMARY KEY, a TEXT, n INT DEFAULT third(5), CHECK (third(n) < 2 OR n > 4))",
        "CREATE UNIQUE INDEX fu ON f (low(a), third(n)) WHERE third(id) <> 0",
        "CREATE INDEX fi ON f (third(n) DESC, id)",
        "CREATE TABLE b (id INT PRIMARY KEY, a TEXT, n INT DEFAULT 5 % 3, CHECK (n % 3 < 2 OR n > 4))",
        "CREATE UNIQUE INDEX bu ON b (lower(a), (n % 3)) WHERE id % 3 <> 0",
    ]);
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    for step in 0..1500 {
        let (id, n, a) = (next(60), next(12), ["aa", "AA", "b", "B", "cc"][next(5) as usize]);
        let sql = match next(7) {
            0 | 1 => format!("INSERT INTO $ VALUES ({id}, '{a}', {n})"),
            2 => format!("INSERT INTO $ (id, a) VALUES ({id}, '{a}') ON CONFLICT DO NOTHING"),
            3 => format!("UPDATE $ SET n = n + {n} WHERE id = {id}"),
            4 => format!("UPDATE $ SET a = '{a}{n}', id = id + 60 WHERE id BETWEEN {id} AND {id} + 3"),
            5 => format!("DELETE FROM $ WHERE id = {id} OR id > 100"),
            _ => format!("INSERT INTO $ VALUES ({id}, '{a}', {n}) ON CONFLICT (id) DO UPDATE SET a = EXCLUDED.a, n = $.n + 1"),
        };
        let code = |t: &str| db.execute(&sql.replace('$', t), &[]).map_err(|e| e.sqlstate().to_string());
        assert_eq!(code("f"), code("b"), "{step}: {sql}");
        if step % 100 == 99 {
            db.check_integrity().unwrap();
            assert_eq!(rows(&db, "SELECT * FROM f ORDER BY id"), rows(&db, "SELECT * FROM b ORDER BY id"));
            let by = |t: &str, e: &str| rows(&db, &format!("SELECT id FROM {t} WHERE {e} = 1 ORDER BY id"));
            assert_eq!(by("f", "third(n)"), by("b", "n % 3"));
        }
    }
}
