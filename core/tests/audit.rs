//! Błędy znalezione w audytach całego programu przed 0.10.0, 0.11.0 i 0.12.0 (grudzień 2026), po jednym teście na rodzaj. Wartości zgodne
//! z PostgreSQL sprawdzają pliki z `data/postgres/`, a tu są zależności między obiektami, kody błędów i odczyt opisów.

use jadeite::{Db, Error, Value};

/// Wynik instrukcji: wiersze (`a|b;c|d`), dla zmian bez wierszy `ok`, a dla błędu jego kod i treść.
fn run(db: &Db, sql: &str) -> String {
    let fail = |e: Error| format!("{} {e}", e.sqlstate());
    let is_query = ["SELECT", "WITH"].iter().any(|k| sql.starts_with(k)) || sql.contains("RETURNING");
    if !is_query {
        return db.execute(sql, &[]).map_or_else(fail, |_| "ok".into());
    }
    let show = |v: &Value| if v.is_null() { "NULL".to_string() } else { v.to_string() };
    let rows: jadeite::Result<Vec<String>> = db
        .query(sql, &[])
        .and_then(|rows| rows.map(|r| r.map(|r| r.values().iter().map(show).collect::<Vec<_>>().join("|"))).collect());
    rows.map_or_else(fail, |r| r.join(";"))
}

/// `oczekiwany` równy pięciu znakom kodu porównuje tylko kod błędu.
fn check(db: &Db, cases: &[(&str, &str)]) {
    for (sql, want) in cases {
        let got = run(db, sql);
        let is_code = want.len() == 5 && want.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase()) && want.starts_with(['0', '2', '4', '5']);
        assert!(if is_code { got.starts_with(want) } else { got == *want }, "{sql}\n  got:  {got}\n  want: {want}");
    }
    db.check_integrity().unwrap();
}

#[test]
fn collation_moves_with_everything_that_uses_it() {
    let setup = [
        ("CREATE SCHEMA s1", "ok"),
        ("CREATE COLLATION s1.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)", "ok"),
        ("CREATE DOMAIN nick AS text COLLATE s1.ci CHECK (VALUE <> 'ROOT')", "ok"),
        ("CREATE TABLE k (id int PRIMARY KEY, name text COLLATE s1.ci, n nick, other text)", "ok"),
        ("CREATE INDEX ki ON k (lower(other COLLATE s1.ci), other COLLATE s1.ci)", "ok"),
        ("CREATE FUNCTION rows_of() RETURNS SETOF k LANGUAGE sql AS 'SELECT * FROM k'", "ok"),
        ("INSERT INTO k VALUES (1, 'Ab', 'Al', 'X')", "ok"),
    ];
    for (command, moved) in [("ALTER COLLATION s1.ci SET SCHEMA public", "public"), ("ALTER SCHEMA s1 RENAME TO s2", "s2")] {
        let db = Db::memory().unwrap();
        check(&db, &setup);
        check(&db, &[
            (command, "ok"),
            ("SELECT id FROM k WHERE name = 'AB' AND n = 'AL'", "1"),
            ("SELECT count(*) FROM rows_of()", "1"),
            ("INSERT INTO k VALUES (2, 'x', 'ROOT', 'y')", "23514"),
        ]);
        assert_eq!(run(&db, &format!("SELECT count(*) FROM k WHERE other = 'x' COLLATE {moved}.ci")), "1");
    }
}

#[test]
fn dropped_collation_takes_domains_with_it() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)", "ok"),
        ("CREATE DOMAIN nick AS text COLLATE ci", "ok"),
        ("DROP COLLATION ci", "2BP01"),
        // domena, która używa sortowania tylko w warunku, traci sam warunek
        ("CREATE DOMAIN checked AS text CHECK (VALUE <> 'x' COLLATE ci)", "ok"),
        ("CREATE TABLE p (id int PRIMARY KEY, n nick UNIQUE, c checked)", "ok"),
        ("INSERT INTO p VALUES (1, 'al', 'a')", "ok"),
        ("INSERT INTO p VALUES (2, 'bo', 'X')", "23514"),
        ("DROP COLLATION ci CASCADE", "ok"),
        ("SELECT * FROM p", "1|a"),
        ("INSERT INTO p VALUES (2, 'X')", "ok"),
        ("SELECT domain_name FROM information_schema.domains", "checked"),
    ]);
}

#[test]
fn dropped_type_and_function_take_default_arguments_with_them() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE TYPE mood AS ENUM ('a', 'b')", "ok"),
        ("CREATE FUNCTION shown(t text DEFAULT ('a'::mood)::text) RETURNS text LANGUAGE sql AS 'SELECT t'", "ok"),
        ("CREATE DOMAIN d AS text CHECK (VALUE <> ('b'::mood)::text)", "ok"),
        ("CREATE TABLE q (id int, v d, w mood)", "ok"),
        ("INSERT INTO q VALUES (1, 'zz', 'a')", "ok"),
        ("DROP TYPE mood", "2BP01"),
        ("DROP TYPE mood CASCADE", "ok"),
        ("SELECT * FROM q", "1|zz"),
        ("SELECT shown()", "42883"),
        ("CREATE FUNCTION one() RETURNS int LANGUAGE sql AS 'SELECT 1'", "ok"),
        ("CREATE FUNCTION same(x int DEFAULT one()) RETURNS int LANGUAGE sql AS 'SELECT x'", "ok"),
        ("DROP FUNCTION one()", "2BP01"),
        ("DROP FUNCTION one() CASCADE", "ok"),
        ("SELECT same(1)", "42883"),
    ]);
}

#[test]
fn sequence_used_elsewhere_is_not_lost() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE TABLE a (id serial PRIMARY KEY, x int)", "ok"),
        // nazwa sekwencji w zwykłym napisie to jeszcze nie sekwencja
        ("CREATE TABLE b (id int DEFAULT nextval('a_id_seq'), t text DEFAULT 'a_id_seq')", "ok"),
        ("DROP TABLE a", "2BP01"),
        ("ALTER TABLE a DROP COLUMN id", "2BP01"),
        ("INSERT INTO b DEFAULT VALUES RETURNING id, t", "1|a_id_seq"),
        ("DROP TABLE a CASCADE", "ok"),
        ("INSERT INTO b DEFAULT VALUES RETURNING id, t", "NULL|a_id_seq"),
        ("CREATE SEQUENCE sq", "ok"),
        ("CREATE TABLE c (t text DEFAULT 'sq')", "ok"),
        ("DROP SEQUENCE sq", "ok"),
        ("CREATE SEQUENCE sq", "ok"),
        ("CREATE DOMAIN numbered AS int DEFAULT nextval('sq')", "ok"),
        ("CREATE TABLE d (n numbered, m int)", "ok"),
        ("DROP SEQUENCE sq", "2BP01"),
        ("DROP SEQUENCE sq CASCADE", "ok"),
        // jak w PostgreSQL znika cała domena, a z nią kolumna
        ("INSERT INTO d (m) VALUES (1) RETURNING n, m", "42703"),
        ("INSERT INTO d VALUES (1) RETURNING m", "1"),
        // druga kolumna tej samej tabeli
        ("CREATE TABLE e (id serial, k int DEFAULT 3)", "ok"),
        ("ALTER TABLE e ALTER COLUMN k SET DEFAULT nextval('e_id_seq')", "ok"),
        ("ALTER TABLE e DROP COLUMN id CASCADE", "ok"),
        ("INSERT INTO e DEFAULT VALUES RETURNING k", "NULL"),
        // obie tabele znikają razem, więc nikt nie zostaje bez sekwencji
        ("CREATE TABLE g (id serial)", "ok"),
        ("CREATE TABLE h (id int DEFAULT nextval('g_id_seq'))", "ok"),
        ("DROP TABLE g, h", "ok"),
    ]);
}

#[test]
fn renamed_schema_keeps_functions_that_return_its_rows() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE SCHEMA s1", "ok"),
        ("CREATE TABLE s1.t (id int)", "ok"),
        ("INSERT INTO s1.t VALUES (5)", "ok"),
        ("CREATE FUNCTION s1.all_rows() RETURNS SETOF s1.t LANGUAGE plpgsql AS $$ BEGIN RETURN QUERY SELECT 7; END $$", "ok"),
        ("CREATE FUNCTION outside() RETURNS SETOF s1.t LANGUAGE plpgsql AS $$ BEGIN RETURN QUERY SELECT 8; END $$", "ok"),
        ("ALTER SCHEMA s1 RENAME TO s2", "ok"),
        ("SELECT id FROM s2.all_rows()", "7"),
        ("SELECT id FROM outside()", "8"),
    ]);
}

#[test]
fn renamed_table_may_take_a_name_used_in_a_view() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE TABLE t (id int, u int)", "ok"),
        ("INSERT INTO t VALUES (1, 2)", "ok"),
        ("CREATE VIEW v AS WITH x AS (SELECT id FROM t) SELECT x.id, t.u FROM x JOIN t ON t.id = x.id", "ok"),
        ("ALTER TABLE t RENAME TO x", "ok"), // tak nazywa się już zapytanie z WITH
        ("SELECT * FROM v", "1|2"),
        ("ALTER TABLE x RENAME TO u", "ok"), // a tak kolumna
        ("SELECT * FROM v", "1|2"),
        ("SELECT count(*) FROM information_schema.views", "1"),
    ]);
}

#[test]
fn descriptions_with_user_types_are_readable() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE TYPE mood AS ENUM ('sad', 'ok')", "ok"),
        ("CREATE DOMAIN pos AS int CHECK (VALUE > 0)", "ok"),
        ("CREATE TABLE t (id int PRIMARY KEY, m mood DEFAULT 'ok', p pos)", "ok"),
        ("CREATE INDEX happy ON t ((p::pos)) WHERE m = 'ok'::mood", "ok"),
    ]);
    // zadziała też w wątku, który nie widział jeszcze żadnego typu użytkownika
    let names = std::thread::scope(|s| s.spawn(|| db.indexes().unwrap().into_iter().map(|i| i.name).collect::<Vec<_>>()).join().unwrap());
    assert_eq!(names, ["t_pkey", "happy"]);
    assert_eq!(db.read().indexes().unwrap().len(), 2);
    assert_eq!(db.begin().unwrap().indexes().unwrap().len(), 2);
}

#[test]
fn new_overload_does_not_take_over_a_domain_argument() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE DOMAIN pos AS int CHECK (VALUE > 0)", "ok"),
        ("CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * 2'", "ok"),
        ("CREATE TABLE t (a pos, g int GENERATED ALWAYS AS (f(a)) STORED)", "ok"),
        ("CREATE FUNCTION f(x bigint) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x - 7'", "ok"),
        ("INSERT INTO t (a) VALUES (4)", "ok"),
        ("SELECT a, g, f(a), f(4::bigint) FROM t", "4|8|8|-3"),
    ]);
}

#[test]
fn domain_with_a_user_function_works_as_a_search_key() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE FUNCTION small(x int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT x < 100'", "ok"),
        ("CREATE DOMAIN tiny AS int CHECK (small(VALUE))", "ok"),
        ("CREATE TABLE t (id int PRIMARY KEY, b text)", "ok"),
        ("INSERT INTO t VALUES (1, 'x'), (2, 'y')", "ok"),
        ("SELECT b FROM t WHERE id = 2::tiny", "y"),
        ("SELECT b FROM t WHERE id = 200::tiny", "23514"),
        ("UPDATE t SET b = 'z' WHERE id = 1::tiny", "ok"),
        ("SELECT b FROM t WHERE id IN (1::tiny, 5)", "z"),
    ]);
}

#[test]
fn codes_of_refused_statements() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE SEQUENCE sq", "ok"),
        ("CREATE TABLE t (id int PRIMARY KEY, a int)", "ok"),
        ("CREATE INDEX ON t ((nextval('sq')))", "42P17"),
        ("CREATE TABLE g (id int, n bigint GENERATED ALWAYS AS (nextval('sq')) STORED)", "42P17"),
        // HikariCP zamyka połączenie po 0A000, a zapis do takiego widoku to zwykły błąd aplikacji
        ("CREATE VIEW v AS SELECT a, count(*) AS n FROM t GROUP BY a", "ok"),
        ("INSERT INTO v VALUES (1, 2)", "55000"),
        ("UPDATE v SET a = 1", "55000"),
        ("DELETE FROM v", "55000"),
    ]);
}

#[test]
fn labels_named_like_keywords() {
    let db = Db::memory().unwrap();
    let body = "DECLARE i int := 0; BEGIN <<outer>> LOOP <<inner>> LOOP i := i + 1; CONTINUE outer WHEN i < 5; EXIT outer; END LOOP inner; END LOOP outer; RETURN i; END";
    assert_eq!(run(&db, &format!("CREATE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $$ {body} $$")), "ok");
    assert_eq!(run(&db, "SELECT f()"), "5");
}

#[test]
fn numbers_and_names_in_text_functions() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("SELECT to_char(1, 'FM0.00'), to_char(-12.5, 'S999.99'), to_char(12, 'FM999.99')", "1.00| -12.50|12."),
        ("SELECT format('%I %I %L', 'abc', 'a b', 'it''s')", "abc \"a b\" 'it''s'"),
        ("SELECT format('%2$s %s %1$s|%*s|%-5s|', 'a', 'b', 4, 'c')", "22P02"),
        ("SELECT format('|%5s|%-5s|%*s|', 'a', 'b', 4, 'c')", "|    a|b    |   c|"),
    ]);
}

/// `CHECK` domeny szuka funkcji w schemacie domeny, także gdy domeny używa indeks tabeli z innego schematu (przy czytaniu tabeli z pliku).
#[test]
fn index_with_a_domain_from_another_schema() {
    let db = Db::memory().unwrap();
    let s = db.session();
    for sql in [
        "CREATE SCHEMA s1",
        "CREATE SCHEMA s2",
        "CREATE DOMAIN s2.pos AS int CHECK (VALUE > 0)",
        "CREATE FUNCTION s2.f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * 2'",
        "CREATE TABLE s1.u (id int PRIMARY KEY, a int)",
        "CREATE INDEX ui ON s1.u ((a::s2.pos))",
        "ALTER DOMAIN s2.pos ADD CHECK (s2.f(VALUE) < 1000)",
        "INSERT INTO s1.u VALUES (1, 2)",
        "ALTER SCHEMA s2 RENAME TO s3",
        "INSERT INTO s1.u VALUES (2, 3)",
        "ALTER SCHEMA s1 RENAME TO s4",
    ] {
        s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    assert_eq!(s.query("SELECT count(*) FROM s4.u WHERE a::s3.pos = 3", &[]).unwrap().next().unwrap().unwrap()[0], Value::BigInt(1));
    assert_eq!(s.execute("INSERT INTO s4.u VALUES (3, 600)", &[]).unwrap_err().sqlstate(), "23514");
    db.check_integrity().unwrap();
}

/// Przeniesienie funkcji do schematu, w którym jest inny wariant o tej nazwie, nie może popsuć zapisanych wywołań.
#[test]
fn function_moved_next_to_another_variant() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let run = |sql: &str| s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let code = |sql: &str| s.execute(sql, &[]).unwrap_err().sqlstate().to_string();
    run("CREATE SCHEMA s2");
    run("CREATE FUNCTION s2.f(x bigint) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x - 7'");
    run("CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * 2'");
    run("CREATE TABLE u (id int, a int DEFAULT f(3), CHECK (f(NULL) > 0))");
    assert_eq!(code("ALTER FUNCTION f(int) SET SCHEMA s2"), "0A000"); // `f(NULL)` byłoby niejednoznaczne
    run("INSERT INTO u VALUES (1)");
    run("ALTER TABLE u DROP CONSTRAINT u_check");
    run("ALTER FUNCTION f(int) SET SCHEMA s2");
    run("INSERT INTO u VALUES (2)");
    // `s2.g(smallint)` przejąłby wywołanie `s2.g(1::smallint)`
    run("CREATE FUNCTION s2.g(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT 1'");
    run("CREATE VIEW v AS SELECT s2.g(1::smallint) AS n");
    run("CREATE FUNCTION g(x smallint) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT 2'");
    assert_eq!(code("ALTER FUNCTION g(smallint) SET SCHEMA s2"), "0A000");
    // wyzwalacz zostaje przy swojej funkcji, gdy przenosi się inny wariant o tej nazwie
    run("CREATE FUNCTION h() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.a := 99; RETURN NEW; END $$");
    run("CREATE FUNCTION h(x int) RETURNS int LANGUAGE sql AS 'SELECT x'");
    run("CREATE TRIGGER tg BEFORE INSERT ON u FOR EACH ROW EXECUTE FUNCTION h()");
    run("ALTER FUNCTION h(int) SET SCHEMA s2");
    run("INSERT INTO u VALUES (3)");
    let rows: Vec<String> = s.query("SELECT a FROM u ORDER BY id", &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
    assert_eq!(rows, ["6", "6", "99"]);
    db.check_integrity().unwrap();
}

/// Zaostrzenie domeny nie może zostawić wiersza, dla którego nie da się policzyć wpisu indeksu (nie dałoby się go nawet usunąć).
#[test]
fn stricter_domain_used_by_an_index() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let run = |sql: &str| s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let code = |sql: &str| s.execute(sql, &[]).unwrap_err().sqlstate().to_string();
    run("CREATE FUNCTION small(x int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT x < 100'");
    run("CREATE DOMAIN d AS int CHECK (small(VALUE))");
    run("CREATE TABLE t (id int PRIMARY KEY, a int)");
    run("CREATE INDEX ti ON t ((a::d))");
    run("INSERT INTO t VALUES (1, NULL), (2, 50)");
    assert_eq!(code("ALTER DOMAIN d SET NOT NULL"), "23502");
    assert_eq!(code("ALTER DOMAIN d ADD NOT NULL"), "23502");
    assert_eq!(code("ALTER DOMAIN d ADD CHECK (VALUE < 10)"), "23514");
    assert_eq!(code("CREATE OR REPLACE FUNCTION small(x int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT x < 5'"), "23514");
    run("DELETE FROM t WHERE a = 50");
    run("ALTER DOMAIN d ADD CHECK (VALUE < 10)");
    run("DELETE FROM t");
    run("ALTER DOMAIN d SET NOT NULL");
    assert_eq!(code("INSERT INTO t VALUES (1, NULL)"), "23502");
    db.check_integrity().unwrap();
}

/// Sekwencja kolumny zabiera ze sobą domenę, która bierze z niej numery, a ta – kolumny tej samej albo innej usuwanej tabeli.
#[test]
fn domain_dropped_with_a_sequence_takes_columns_along() {
    for drop in ["ALTER TABLE a DROP COLUMN id CASCADE", "ALTER TABLE a ADD COLUMN z int DEFAULT 5, DROP COLUMN id CASCADE", "DROP TABLE a CASCADE", "DROP TABLE a, b CASCADE", "DROP TABLE b, a CASCADE", "DROP SEQUENCE a_id_seq CASCADE"] {
        let db = Db::memory().unwrap();
        check(&db, &[
            ("CREATE TABLE a (x int, id serial, y int)", "ok"),
            ("CREATE DOMAIN num AS int DEFAULT nextval('a_id_seq')", "ok"),
            ("ALTER TABLE a ADD COLUMN n num", "ok"),
            ("ALTER TABLE a ADD COLUMN last text DEFAULT 'l'", "ok"),
            ("CREATE INDEX ON a (n)", "ok"),
            ("CREATE INDEX ON a (y, last)", "ok"),
            ("CREATE TABLE b (n num UNIQUE, k int, s int GENERATED ALWAYS AS (n + 1) STORED)", "ok"),
            ("INSERT INTO a (x, y) VALUES (1, 2), (3, 4)", "ok"),
            ("INSERT INTO b (k) VALUES (7)", "ok"),
            ("DROP TABLE a", "2BP01"),
            (drop, "ok"),
            ("CREATE TABLE other (x int)", "ok"),
            ("INSERT INTO other SELECT * FROM generate_series(1, 500)", "ok"),
        ]);
        if drop.starts_with("ALTER") || drop.starts_with("DROP SEQ") {
            check(&db, &[("SELECT x, y, last FROM a WHERE y = 2", "1|2|l"), ("SELECT n FROM a", "42703")]);
        }
        if !drop.contains("b") {
            check(&db, &[("SELECT * FROM b", "7"), ("SELECT n FROM b", "42703")]);
        }
        db.check_integrity().unwrap_or_else(|e| panic!("{drop}: {e}"));
    }
}

/// `COLLATE` domeny nie dotyczy jej własnego `CHECK`, dopiero domen zbudowanych na niej (jak w PostgreSQL).
#[test]
fn domain_check_compares_with_the_base_collation() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)", "ok"),
        ("CREATE DOMAIN nick AS text COLLATE ci CHECK (VALUE <> 'ROOT')", "ok"),
        ("CREATE DOMAIN nick2 AS nick CHECK (VALUE <> 'ADMIN')", "ok"),
        ("CREATE TABLE t (a nick, b nick2)", "ok"),
        ("INSERT INTO t (a) VALUES ('root')", "ok"),
        ("INSERT INTO t (a) VALUES ('ROOT')", "23514"),
        ("INSERT INTO t (b) VALUES ('admin')", "23514"),
        ("ALTER DOMAIN nick ADD CHECK (VALUE <> 'GUEST')", "ok"),
        ("INSERT INTO t (a) VALUES ('guest')", "ok"),
    ]);
}

/// Warunek domeny ma własny tekst: funkcja wołana w nim nie może przestawiać liter w tekście widoku, który na tę domenę rzutuje.
#[test]
fn domain_check_does_not_edit_view_text() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE SCHEMA s2", "ok"),
        ("CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * 2'", "ok"),
        ("CREATE DOMAIN pos AS int CHECK (f(VALUE) > 0)", "ok"),
        ("CREATE TABLE t (id int)", "ok"),
        ("INSERT INTO t VALUES (3)", "ok"),
        ("CREATE VIEW v AS SELECT id::pos AS x FROM t", "ok"),
        ("ALTER FUNCTION f(int) SET SCHEMA s2", "ok"),
        ("SELECT * FROM v", "3"),
        ("SELECT view_definition FROM information_schema.views WHERE table_name = 'v'", "SELECT t.id::public.pos AS x FROM public.t"),
        ("DROP FUNCTION s2.f(int)", "2BP01"),
        // wyrażenie z domeną wołającą funkcję w prostym INSERT i UPDATE
        ("INSERT INTO t VALUES ('4'::pos), (5::pos)", "ok"),
        ("INSERT INTO t VALUES ((-1)::pos)", "23514"),
        ("UPDATE t SET id = (id + 1)::pos WHERE id = 5", "ok"),
        ("SELECT id FROM t ORDER BY id", "3;4;6"),
    ]);
}

/// Indeks na `etykieta::text` pamiętał starą etykietę, więc zapytanie z indeksem nie znajdowało wierszy.
#[test]
fn renamed_label_rebuilds_expression_indexes() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE TYPE mood AS ENUM ('sad', 'ok')", "ok"),
        ("CREATE TABLE t (id int PRIMARY KEY, m mood)", "ok"),
        ("INSERT INTO t SELECT i, (CASE WHEN i % 500 = 0 THEN 'ok' ELSE 'sad' END)::mood FROM generate_series(1, 3000) i", "ok"),
        ("CREATE INDEX i ON t ((m::text))", "ok"),
        ("ALTER TYPE mood RENAME VALUE 'ok' TO 'fine'", "ok"),
        ("SELECT count(*) FROM t WHERE m::text = 'fine'", "6"),
    ]);
}

/// Nowy wariant funkcji, przez który wywołanie w indeksie jest niejednoznaczne, to błąd instrukcji, a nie „uszkodzony plik”.
#[test]
fn ambiguous_overload_is_not_corruption() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE TABLE t (id int)", "ok"),
        ("CREATE FUNCTION f(x bigint) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x - 7'", "ok"),
        ("CREATE INDEX i ON t ((f(NULL)))", "ok"),
        ("CREATE VIEW v AS SELECT id FROM t", "ok"),
        ("CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 7'", "42725"),
        ("SELECT count(*) FROM v", "0"),
    ]);
}

/// Audyt 0.11.0: `INSERT ... SELECT` i `COPY` sprawdzały domenę dopiero przy zapisie, więc wyzwalacz `BEFORE` dostawał wartość, której
/// domena nie przyjmuje, i mógł ją podmienić.
#[test]
fn domains_are_checked_before_triggers_run() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE DOMAIN pos AS int CHECK (VALUE > 0)", "ok"),
        ("CREATE DOMAIN code AS text NOT NULL CHECK (VALUE <> '')", "ok"),
        ("CREATE TABLE t (id int PRIMARY KEY, q pos, c code DEFAULT 'x')", "ok"),
        ("CREATE FUNCTION bt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.q := 5; NEW.c := 'y'; RETURN NEW; END $$", "ok"),
        ("CREATE TRIGGER b BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION bt()", "ok"),
        ("INSERT INTO t (id, q) VALUES (1, 0)", "23514"),
        ("INSERT INTO t (id, q) SELECT 1, 0", "23514"),
        ("INSERT INTO t (id, q) SELECT i, i - 1 FROM generate_series(1, 2) i", "23514"),
        ("INSERT INTO t (id, c) SELECT 1, ''", "23514"),
        ("INSERT INTO t (id, c) SELECT 1, NULL", "23502"),
        ("INSERT INTO t (id, q) SELECT i, i FROM generate_series(1, 2) i", "ok"),
        ("SELECT id * 10 + q FROM t ORDER BY id", "15;25"),
    ]);
    for (data, code) in [("3\t0\ta\n", "23514"), ("3\t1\t\n", "23514"), ("3\t1\t\\N\n", "23502")] {
        let e = db.execute("COPY t FROM STDIN", &[Value::Text(data.into())]).unwrap_err();
        assert_eq!(e.sqlstate(), code, "{e}");
        let Error::Sql(e) = e else { panic!("{e}") };
        assert!(e.context.as_ref().is_some_and(|c| c.to_string().starts_with("COPY t, line 1, column ")), "{:?}", e.context);
    }
    assert_eq!(db.execute("COPY t FROM STDIN", &[Value::Text("3\t1\ta\n4\t\\N\ta\n".into())]).unwrap(), 2);
}

/// Audyt 0.11.0: przy ścieżce bez `public` wywołanie funkcji z `public` było zapisywane bez schematu, więc funkcja utworzona później
/// w schemacie tabeli przejmowała je po cichu i indeks przestawał pasować do wierszy.
#[test]
fn new_function_does_not_take_over_stored_calls() {
    let db = Db::memory().unwrap();
    let s = db.session();
    for sql in [
        "CREATE SCHEMA s2",
        "CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * 2'",
        "CREATE TABLE s2.k (id int, a bigint)",
        "INSERT INTO s2.k SELECT i, i FROM generate_series(1, 5) i",
        "CREATE INDEX ON s2.k (a) WHERE f(id) > 3", // `f` z `public`, choć w `s2` będzie zaraz inny wariant
        "SET search_path = s2",
        "CREATE INDEX ON s2.k (f(id))",
        "CREATE INDEX ON s2.k (a) WHERE f(id) > 5",
        "ALTER TABLE k ADD CHECK (f(id) < 100)",
        "CREATE FUNCTION s2.f(x bigint) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x - 7'",
        "CREATE FUNCTION s2.f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x - 7'",
        "INSERT INTO s2.k VALUES (6, 6)",
    ] {
        s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
        db.check_integrity().unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    check(&db, &[
        ("SELECT check_clause FROM information_schema.check_constraints", "(public.f(id) < 100)"),
        ("SELECT count(*) FROM s2.k WHERE public.f(id) > 3", "5"),
        ("INSERT INTO s2.k VALUES (50, 1)", "23514"),
    ]);
}

/// Audyt 0.11.0: tabela i widok mają typ wiersza o swojej nazwie, więc nie mogą przejść do schematu, w którym jest taki typ. Widok
/// z `NULL::s1.u` nie dawał się potem odczytać.
#[test]
fn table_does_not_move_next_to_a_type_with_its_name() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE SCHEMA s1", "ok"),
        ("CREATE TABLE s1.u (id int)", "ok"),
        ("CREATE VIEW s1.w AS SELECT id FROM s1.u", "ok"),
        ("CREATE MATERIALIZED VIEW s1.m AS SELECT id FROM s1.u", "ok"),
        ("CREATE VIEW v AS SELECT id FROM jsonb_populate_recordset(NULL::s1.u, '[{\"id\": 4}]')", "ok"),
        ("CREATE TYPE u AS ENUM ('a')", "ok"),
        ("CREATE DOMAIN w AS int", "ok"),
        ("CREATE DOMAIN m AS int", "ok"),
        ("ALTER TABLE s1.u SET SCHEMA public", "42710"),
        ("ALTER VIEW s1.w SET SCHEMA public", "42710"),
        ("ALTER MATERIALIZED VIEW s1.m SET SCHEMA public", "42710"),
        ("ALTER TYPE u SET SCHEMA s1", "42710"),
        ("DROP TYPE u", "ok"),
        ("ALTER TABLE s1.u SET SCHEMA public", "ok"),
        ("SELECT * FROM v", "4"),
    ]);
}

/// Audyt 0.11.0: `trunc` z ogromną liczbą cyfr próbowało je wszystkie wypisać (gigabajty pamięci, a potem panika).
#[test]
fn trunc_accepts_any_number_of_digits() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("SELECT trunc(1.5, 2147483647) = 1.5", "true"),
        ("SELECT scale(trunc(1.5, 2147483647))", "16383"),
        ("SELECT trunc(1.5, -2147483647)", "0"),
        ("SELECT trunc(-9223372036854775807, 2147483647) < 0", "true"),
    ]);
}

/// Audyt 0.11.0: `@?` na liczbach był liczony jak `%` (`7 @? 2` = 1), a z zerem kończył się paniką.
#[test]
fn jsonpath_exists_operator_needs_jsonb() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("SELECT 7 @? 2", "42883"),
        ("SELECT 7 @? 0", "42883"),
        ("SELECT 1.5 @? 1.0", "42883"),
        ("SELECT '[1]'::jsonb @? '$[0]'", "true"),
        ("SELECT '[1]' @? '$[1]'", "false"),
    ]);
}

/// Zmienna typu `ENUM` nie ma pól: `e.x` to kolumna tabeli `e`, a nie sama zmienna.
#[test]
fn enum_variable_has_no_fields() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE TYPE mood AS ENUM ('sad', 'ok')", "ok"),
        ("CREATE TABLE t (x int)", "ok"),
        ("INSERT INTO t VALUES (42)", "ok"),
        ("DO $$ DECLARE e mood := 'ok'; n int; BEGIN SELECT e.x INTO n FROM t e; UPDATE t e SET x = e.x + n; END $$", "ok"),
        ("SELECT x FROM t", "84"),
        ("DO $$ DECLARE e mood := 'ok'; BEGIN e.x := 'sad'; END $$", "42601 \"e.x\" is not a known variable (SQLSTATE 42601)"),
        ("DO $$ <<b>> DECLARE e mood := 'ok'; BEGIN b.e.x := 'sad'; END $$", "42601"),
        ("DO $$ DECLARE e mood := 'ok'; BEGIN SELECT 'sad' INTO e.x; END $$", "42601"),
        ("DO $$ DECLARE e mood := 'ok'; BEGIN RAISE '%', e.x; END $$", "42P01"),
    ]);
}

/// `NEW.pole.atrybut := ...`: zmiana w głąb zmiennej, także z etykietą bloku i indeksem tablicy.
#[test]
fn assignment_deep_inside_a_variable() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE TYPE geo AS (lat int, tags text[])", "ok"),
        ("CREATE TYPE place AS (a int, b int[], g geo)", "ok"),
        ("CREATE TABLE t (id int, x place, xs place[])", "ok"),
        ("CREATE SEQUENCE s", "ok"),
        ("CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.x.b := ARRAY[NEW.id]; NEW.x.g.tags[2] = 'z'; NEW.xs[2].a := 5; RETURN NEW; END $$", "ok"),
        ("CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f()", "ok"),
        ("INSERT INTO t (id) VALUES (7) RETURNING *", "7|(,{7},\"(,[2:2]={z})\")|[2:2]={\"(5,,)\"}"),
        ("DO $$ <<b>> DECLARE r place; BEGIN b.r.g.lat := 3; b.r.a := 1; r.b[nextval('s')] := 9; r.g.tags[(SELECT 1)] := 'q'; \
          IF r::text <> '(1,{9},\"(3,{q})\")' THEN RAISE '%', r; END IF; END $$", "ok"),
        ("DO $$ DECLARE r place; BEGIN r.g.nope := 3; END $$", "42703"),
        ("DO $$ DECLARE r place; BEGIN r.a.nope := 3; END $$", "42804"),
        ("DO $$ DECLARE r place; BEGIN r.g.lat := true; END $$", "42804"),
        ("SELECT nextval('s')", "2"),
    ]);
}

/// Klucz obcy łączy domenę z jej typem bazowym, a komunikaty podają prawdziwe nazwy typów.
#[test]
fn foreign_keys_between_a_domain_and_its_base() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE TYPE mood AS ENUM ('sad', 'ok')", "ok"),
        ("CREATE DOMAIN good AS mood CHECK (VALUE <> 'sad')", "ok"),
        ("CREATE TABLE p (m mood PRIMARY KEY)", "ok"),
        ("CREATE TABLE c (m good REFERENCES p)", "42804"),
        ("CREATE TABLE pg (m good PRIMARY KEY)", "ok"),
        ("CREATE TABLE cg (m good REFERENCES pg)", "ok"),
        ("CREATE DOMAIN few AS int[] CHECK (cardinality(VALUE) < 3)", "ok"),
        ("CREATE TABLE pa (a int[] PRIMARY KEY)", "ok"),
        ("CREATE TABLE ca (a few REFERENCES pa ON UPDATE CASCADE)", "ok"),
        ("INSERT INTO pa VALUES ('{1,2}')", "ok"),
        ("INSERT INTO ca VALUES ('{1,2}')", "ok"),
        ("UPDATE pa SET a = '{1,2,3}'", "23514"),
        ("DELETE FROM pa", "23503"),
        ("CREATE DOMAIN hours AS int4range", "ok"),
        ("CREATE TABLE pr (h hours PRIMARY KEY)", "ok"),
        ("CREATE TABLE cr (h int4range REFERENCES pr ON UPDATE CASCADE)", "ok"),
        ("INSERT INTO pr VALUES ('[1,5)')", "ok"),
        ("INSERT INTO cr VALUES ('[1,4]')", "ok"),
        ("INSERT INTO cr VALUES ('[1,5]')", "23503"),
        ("UPDATE pr SET h = '[2,3)'", "ok"),
        ("SELECT h FROM cr", "[2,3)"),
        ("SELECT 'ok'::mood + 1", "42883 operator does not exist: mood + integer (SQLSTATE 42883)"),
        ("SELECT inet '1.1.1.1' << ANY (ARRAY[cidr '1.1.1.0/24'])", "true"),
    ]);
    match db.execute("CREATE TABLE bad (m mood REFERENCES pr)", &[]) {
        Err(Error::Sql(e)) => assert_eq!(e.detail.as_deref(), Some("Key columns \"m\" of the referencing table and \"h\" of the referenced table are of incompatible types: mood and hours.")),
        r => panic!("{r:?}"),
    }
}

/// `ALTER FUNCTION ... RENAME TO` poprawia zapisane wywołania, a widok zachowuje nazwy swoich kolumn.
#[test]
fn renamed_function_is_followed() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE FUNCTION f(a int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT a + 1'", "ok"),
        ("CREATE FUNCTION pair(a int, OUT x int, OUT y int) LANGUAGE sql AS 'SELECT a, a * 2'", "ok"),
        ("CREATE FUNCTION many(n int, d int DEFAULT f(0)) RETURNS SETOF int LANGUAGE sql AS 'SELECT generate_series(d, n)'", "ok"),
        ("CREATE FUNCTION tr() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.b := 100; RETURN NEW; END'", "ok"),
        ("CREATE TABLE t (id int PRIMARY KEY, a int DEFAULT f(1) CHECK (f(a) > 0), g int GENERATED ALWAYS AS (f(id)) STORED, b int)", "ok"),
        ("CREATE INDEX i ON t (f(a))", "ok"),
        ("CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION tr()", "ok"),
        ("CREATE DOMAIN d AS int CHECK (f(VALUE) < 10)", "ok"),
        ("CREATE VIEW v1 AS SELECT f(id), f(a) AS b FROM t", "ok"),
        ("CREATE VIEW v2 AS SELECT * FROM f(5)", "ok"),
        ("CREATE VIEW v3 AS SELECT * FROM many(3) WITH ORDINALITY", "ok"),
        ("CREATE VIEW v4 AS SELECT s.f + 1 AS z, (SELECT f(1)) FROM (SELECT f(7)) s", "ok"),
        ("CREATE VIEW v5 AS SELECT * FROM pair((2)) JOIN many(2) m ON m = pair.x", "ok"),
        ("CREATE VIEW v6 AS SELECT * FROM ROWS FROM (f(1), pair(2)) q", "ok"),
        ("ALTER FUNCTION f(int) RENAME TO g", "0A000 renaming function \"f\" is not supported yet: view \"v6\" uses it in ROWS FROM (SQLSTATE 0A000)"),
        ("DROP VIEW v6", "ok"),
        ("ALTER FUNCTION f(int) RENAME TO \"Nowa nazwa\"", "ok"),
        ("ALTER FUNCTION many RENAME TO several", "ok"),
        ("ALTER ROUTINE pair(int) RENAME TO two", "ok"),
        ("ALTER FUNCTION tr() RENAME TO tr2", "ok"),
        ("INSERT INTO t (id) VALUES (1)", "ok"),
        ("SELECT * FROM t", "1|2|2|100"),
        ("SELECT v1.f, v1.b, v2.f, v4.z, v4.f FROM v1, v2, v4", "2|3|6|9|2"),
        ("SELECT max(many), max(ordinality) FROM v3", "3|3"),
        ("SELECT x, y, m FROM v5", "2|4|2"),
        ("SELECT 9::d", "23514"),
    ]);
}

/// Znalezione przy 25a3: przeniesiony wariant funkcji albo agregatu szukał swoich funkcji w nowym schemacie.
#[test]
fn moved_overload_keeps_its_own_expressions() {
    let db = Db::memory().unwrap();
    let s = db.session();
    for sql in [
        "CREATE SCHEMA s1", "CREATE FUNCTION s1.plus(s int, x int) RETURNS int LANGUAGE sql AS 'SELECT s + x'",
        "CREATE AGGREGATE s1.a(int) (SFUNC = plus, STYPE = int, INITCOND = 7)", "CREATE AGGREGATE s1.a(int, int) (SFUNC = s1.plus3, STYPE = int, INITCOND = 7)",
    ] {
        // drugi wariant potrzebuje własnej funkcji kroku
        if sql.contains("plus3") {
            s.execute("CREATE FUNCTION s1.plus3(s int, x int, y int) RETURNS int LANGUAGE sql AS 'SELECT s + x + y'", &[]).unwrap();
        }
        s.execute(sql, &[]).unwrap();
    }
    s.execute("ALTER AGGREGATE s1.a(int) SET SCHEMA public", &[]).unwrap();
    let row = s.query("SELECT a(1)", &[]).unwrap().next().unwrap().unwrap();
    assert_eq!(row[0].to_string(), "8");
    s.execute("DROP FUNCTION s1.plus(int, int) CASCADE", &[]).unwrap();
    db.check_integrity().unwrap();
}

/// Znalezione przy 25a3: tabela usuwana tą samą instrukcją brała numery z sekwencji, której już nie było.
#[test]
fn tables_sharing_a_sequence_are_dropped_together() {
    for order in ["g, u", "u, g"] {
        let db = Db::memory().unwrap();
        let s = db.session();
        for sql in [
            "CREATE SEQUENCE sq", "CREATE TABLE g (id int)", "CREATE TABLE u (id int DEFAULT nextval('sq') PRIMARY KEY, n int DEFAULT nextval('sq'))",
            "ALTER SEQUENCE sq OWNED BY g.id", "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'", "ALTER TABLE u ADD CHECK (f() > 0)",
            &format!("DROP TABLE {order}"),
        ] {
            s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        db.check_integrity().unwrap();
    }
}

/// Audyt 0.14.0: `DROP CONSTRAINT` klucza głównego zostawiał widok, który czyta kolumny spoza `GROUP BY` dzięki temu kluczowi, więc widok przestawał działać.
#[test]
fn views_grouped_by_a_key_depend_on_it() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let run = |sql: &str| s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let refused = |sql: &str, detail: &str| match s.execute(sql, &[]) {
        Err(jadeite::Error::Sql(e)) => {
            assert_eq!(e.code, "2BP01", "{sql}: {e:?}");
            assert_eq!(e.detail.as_deref(), Some(detail), "{sql}");
        }
        other => panic!("{sql}: {other:?}"),
    };
    run("CREATE TABLE t (id int PRIMARY KEY, a int, b int)");
    run("CREATE TABLE u (id int, t int)");
    run("CREATE VIEW free AS SELECT id, count(*) AS n FROM t GROUP BY id");
    run("CREATE VIEW whole AS SELECT id, a, b FROM t GROUP BY id, a, b");
    run("ALTER TABLE t DROP CONSTRAINT t_pkey");
    run("ALTER TABLE t ADD PRIMARY KEY (id)");
    for (body, kind) in [
        ("SELECT id, a FROM t GROUP BY id", "VIEW"),
        ("SELECT count(*) AS n FROM t GROUP BY id HAVING t.a > 1", "VIEW"),
        ("SELECT id FROM t GROUP BY id ORDER BY b", "VIEW"),
        ("SELECT id, rank() OVER (ORDER BY a) AS r FROM t GROUP BY id", "VIEW"),
        ("SELECT id, (SELECT count(*) FROM u WHERE u.t = x.a) AS n FROM t x GROUP BY id", "VIEW"),
        ("SELECT id, generate_series(1, a) AS g FROM t GROUP BY id", "VIEW"),
        ("SELECT q.a FROM (SELECT id, a FROM t GROUP BY id) q", "MATERIALIZED VIEW"),
        ("SELECT t.id, a, sum(u.id) AS s FROM t JOIN u ON u.t = t.id GROUP BY t.id", "VIEW"),
    ] {
        run(&format!("CREATE {kind} v AS {body}"));
        run("CREATE VIEW over AS SELECT * FROM v");
        let shown = kind.to_lowercase();
        refused("ALTER TABLE t DROP CONSTRAINT t_pkey", &format!("{shown} v depends on constraint t_pkey on table t"));
        run("ALTER TABLE t DROP CONSTRAINT t_pkey CASCADE");
        let left = s.query("SELECT count(*) FROM pg_class WHERE relname IN ('v', 'over')", &[]).unwrap().next().unwrap().unwrap();
        assert_eq!(left[0].to_string(), "0", "{body}");
        run("ALTER TABLE t ADD PRIMARY KEY (id)");
    }
    // partycje, klucz z okresem i polityka
    run("CREATE TABLE p (id int PRIMARY KEY, a int) PARTITION BY RANGE (id)");
    run("CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (10)");
    run("CREATE VIEW vp AS SELECT id, a FROM p1 GROUP BY id");
    refused("ALTER TABLE p DROP CONSTRAINT p_pkey", "view vp depends on constraint p1_pkey on table p1");
    run("ALTER TABLE p DROP CONSTRAINT p_pkey CASCADE");
    run("CREATE TABLE w (id int, d daterange, a int, PRIMARY KEY (id, d WITHOUT OVERLAPS))");
    run("CREATE POLICY po ON u USING (t IN (SELECT a FROM w GROUP BY id, d))");
    refused("ALTER TABLE w DROP CONSTRAINT w_pkey", "policy po on table u depends on constraint w_pkey on table w");
    run("ALTER TABLE w DROP CONSTRAINT w_pkey CASCADE");
    db.check_integrity().unwrap();
}

/// Krok 31c: `ADD COLUMN` na tabeli partycjonowanej, gdy widok albo polityka czyta ją razem z jej własną partycją.
#[test]
fn add_column_with_a_view_over_table_and_its_partition() {
    for body in [
        "SELECT x.id, y.m FROM p2 x JOIN p20 y USING (id)",
        "SELECT x.id, y.m FROM p x JOIN p20 y USING (id)",
        "SELECT x.id, y.m FROM p3 x, p y",
        "SELECT p2.id, p3.m, p.n FROM p2, p3, p",
        "SELECT * FROM p2 NATURAL JOIN p20",
        "SELECT x.id, y.m FROM p20 x JOIN p3 y ON x.id < y.id",
    ] {
        for column in ["z int", "z int DEFAULT 5", "z int GENERATED ALWAYS AS (n + 1) STORED"] {
            let db = Db::memory().unwrap();
            let s = db.session();
            let run = |sql: &str| s.execute(sql, &[]).unwrap_or_else(|e| panic!("{body} | {column} | {sql}: {e}"));
            let rows = || s.query("SELECT * FROM v ORDER BY 1, 2", &[]).unwrap().map(|r| format!("{:?}", r.unwrap())).collect::<Vec<_>>();
            run("CREATE TABLE p (id int, m text, n int) PARTITION BY RANGE (id)");
            run("CREATE TABLE p2 PARTITION OF p FOR VALUES FROM (0) TO (100) PARTITION BY RANGE (id)");
            run("CREATE TABLE p20 PARTITION OF p2 FOR VALUES FROM (0) TO (50)");
            run("CREATE TABLE p3 PARTITION OF p FOR VALUES FROM (100) TO (200)");
            run("INSERT INTO p VALUES (1, 'a', 2), (2, 'b', 3), (150, 'c', 4)");
            run(&format!("CREATE VIEW v AS {body}"));
            run("CREATE TABLE q (id int)");
            run("CREATE POLICY po ON q USING (id IN (SELECT p.id FROM p JOIN p20 USING (id)))");
            let before = rows();
            run(&format!("ALTER TABLE p ADD COLUMN {column}, ADD COLUMN zz text"));
            assert_eq!(rows(), before, "{body} | {column}");
            run("ALTER TABLE p DROP COLUMN zz");
            assert_eq!(rows(), before, "{body} | {column}");
            db.check_integrity().unwrap();
        }
    }
}

/// Krok 31d: jawne rzutowanie na domenę bez warunków nie ginie przy zapisie do kolumny tej domeny.
#[test]
fn cast_to_a_domain_survives_assignment() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE TYPE pair AS (x int, y int)", "ok"),
        ("CREATE DOMAIN pairs AS pair[]", "ok"),
        ("CREATE DOMAIN short AS varchar(4)", "ok"),
        ("CREATE TABLE q (id int PRIMARY KEY, d pairs DEFAULT array[row(0,0)]::pairs, s short, l short[], UNIQUE (d))", "ok"),
        ("INSERT INTO q VALUES (1, array[row(1,2)]::pairs, 'abcdef'::short, array['abcdef']::short[])", "ok"),
        ("INSERT INTO q VALUES (2, array[row(3,4)]::pairs, 'abcdef'::short), (3, array[row(5,6)]::pairs, 'x')", "ok"),
        ("INSERT INTO q (id) VALUES (4)", "ok"),
        ("SELECT * FROM q ORDER BY id", "1|{\"(1,2)\"}|abcd|{abcd};2|{\"(3,4)\"}|abcd|NULL;3|{\"(5,6)\"}|x|NULL;4|{\"(0,0)\"}|NULL|NULL"),
        ("UPDATE q SET d = array[row(7,8)]::pairs, s = 'zyxwvu'::short WHERE id = 3", "ok"),
        ("UPDATE q SET d[2] = row(d[1].y, d[1].x)", "ok"),
        ("SELECT d, s FROM q WHERE id = 3", "{\"(7,8)\",\"(8,7)\"}|zyxw"),
        ("INSERT INTO q (id, s) VALUES (5, 'abcdef')", "22001"),
    ]);
}

/// Krok 31d: zapytanie z `WITH`, które czyta wiersz z zewnątrz, użyte w głębszym podzapytaniu.
#[test]
fn outer_row_in_a_with_query_read_from_a_deeper_subquery() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE TABLE t (a int, b int)", "ok"),
        ("INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)", "ok"),
        ("SELECT a, (WITH c AS (SELECT b AS foo) SELECT (SELECT foo FROM c)) FROM t", "1|10;2|20;3|30"),
        ("SELECT a, (WITH c AS (SELECT b AS foo) SELECT foo + (SELECT foo FROM c) FROM c) FROM t", "1|20;2|40;3|60"),
        ("SELECT a, (WITH c AS (SELECT b AS foo) SELECT sum(x.b) FROM t x WHERE x.b IN (SELECT foo FROM c)) FROM t", "1|10;2|20;3|30"),
        ("SELECT a FROM t WHERE EXISTS (WITH c AS (SELECT b AS foo) SELECT 1 FROM t x WHERE x.b > (SELECT foo FROM c))", "1;2"),
        ("SELECT a, (WITH c AS (SELECT b AS foo), d AS (SELECT (SELECT foo FROM c) + 1 AS z) SELECT (SELECT z FROM d)) FROM t", "1|11;2|21;3|31"),
        ("SELECT a, z FROM t, LATERAL (WITH c AS (SELECT t.b AS foo) SELECT (SELECT foo FROM c) AS z) s", "1|10;2|20;3|30"),
        ("SELECT (VALUES ((WITH c(foo) AS (VALUES (t.a)) VALUES ((SELECT foo FROM c))))) FROM t", "1;2;3"),
        ("SELECT (SELECT (WITH c AS (SELECT t.b + s.z AS foo) SELECT (SELECT (SELECT foo + s.z + t.a FROM c))) FROM (SELECT 5 AS z) s) FROM t", "21;32;43"),
        ("SELECT a, (WITH RECURSIVE c(n) AS (SELECT b UNION ALL SELECT n - 1 FROM c WHERE n > t.b - 3) SELECT sum(x.a) FROM t x WHERE x.b IN (SELECT n FROM c)) FROM t", "1|1;2|2;3|3"),
        // losowa wartość jest jedna dla wiersza, bez względu na poziom, z którego jest czytana
        ("SELECT (WITH c AS (SELECT random() AS r, b) SELECT r = (SELECT r FROM c) AND r = (SELECT (SELECT r FROM c)) FROM c) FROM t", "true;true;true"),
        ("SELECT count(DISTINCT x) FROM (SELECT (WITH c AS (SELECT random() AS r, b) SELECT r + (SELECT 0 * r FROM c) FROM c) AS x FROM t) s", "3"),
        ("WITH RECURSIVE x(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM x FOR UPDATE) SELECT * FROM x", "0A000"),
        ("UPDATE t SET b = (WITH c AS (SELECT t.b AS foo) SELECT (SELECT foo + 1 FROM c)) RETURNING *", "1|11;2|21;3|31"),
    ]);
}

/// Krok 31d: długość dopasowania według pierwszego kwantyfikatora, a podział między grupy jak w PostgreSQL.
#[test]
fn regular_expression_preferences() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("SELECT regexp_replace('<b>x</b> <i>y</i>', '<.*?>', '', 'g')", "x y"),
        ("SELECT substring('XY1234Z', 'Y*([0-9]{1,3})'), substring('XY1234Z', 'Y*?([0-9]{1,3})')", "123|1"),
        (r"SELECT regexp_match('abc01234xyz', '(.*)(\d+)(.*)'), regexp_match('abc01234xyz', '(.*?)(\d+)(.*)'), regexp_match('abc01234xyz', '(?:(.*?)(\d+)(.*)){1,1}')", "{abc0123,4,xyz}|{abc,0,\"\"}|{abc,01234,xyz}"),
        (r"SELECT regexp_matches('Programmer', '(\w)(.*?\1)', 'g')", "{r,ogr};{m,m}"),
        ("SELECT regexp_match('abcd', '(a|ab)(c|bcd)(d*)'), regexp_match('foo', '(a|o|fo)+'), regexp_match('b', '(a*)*')", "{ab,c,d}|{o}|{\"\"}"),
        // o długości jednego powtórzenia decyduje to, co jest w nawiasie, nie kwantyfikator za nim
        (r"SELECT regexp_match('foo', '(\w+?)*'), regexp_match('foo', '(\w+)*')", "{o}|{foo}"),
        // granica w grupie dotyczy jej miejsca, nie miejsca powtórzenia
        (r"SELECT regexp_match('abc abcd abd', '(^\w+\M).*\1'), 'a' ~ '(a*)*b'", "{abc}|false"),
        (r"SELECT 'aAb' ~ 'a\101b', E'a\033' ~ 'a\e', 'a' ~ '[[:<:]]a[[:>:]]', 'a5' ~ 'a[0-[.9.]]', 'abc' ~ '(?x)ab{ 1 , 2 }c'", "true|true|true|true|true"),
        ("SELECT 'a' ~ '^*'", "2201B"),
        ("SELECT 'a' ~ 'a[a-b-c]'", "2201B"),
        ("SELECT 'a' ~ 'a[0-[:digit:]]'", "2201B"),
        (r"SELECT 'a' ~ 'x(\w)(?=\1)'", "2201B"),
        (r"SELECT regexp_split_to_array('abc', ''), regexp_split_to_array('', ''), regexp_split_to_array('ab ', '\s*'), regexp_split_to_array(' ab', '\s*'), regexp_split_to_array('abc', '(?=b)')", "{a,b,c}|{\"\"}|{a,b,\"\"}|{\"\",a,b}|{a,bc}"),
        ("SELECT regexp_replace('abcabcabc', 'b', 'X', 3), regexp_replace('abcabcabc', 'b', 'X', 1, 2), regexp_replace('abcabcabc', 'B', 'X', 3, 0, 'i')", "abcaXcabc|abcaXcabc|abcaXcaXc"),
        ("SELECT regexp_replace('a', 'b', 'X', 1, -1)", "22023"),
        ("SELECT regexp_replace('a', 'b', 'X', '1')", "22023"),
        ("SELECT regexp_substr('1234567890', '(123)(4(56)(78))', 1, 1, 'i', 4), regexp_substr('1234567890', '(123)', 1, 1, '', 2)", "78|NULL"),
    ]);
}

/// Krok 31d: drobne różnice znalezione testami regresji PostgreSQL.
#[test]
fn small_differences_found_by_postgres_tests() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("SELECT strip('wa:1A'::tsvector) @@ '!w:*A', strip('wa:1A'::tsvector) @@ 'w:*A', strip('wa:1 wb:2'::tsvector) @@ 'wa <-> wb'", "false|true|false"),
        ("CREATE TYPE pair AS (x int, y int)", "ok"),
        ("CREATE DOMAIN ordered AS pair CHECK ((VALUE).x <= (VALUE).y)", "ok"),
        ("SELECT jsonb_populate_record(NULL::ordered, '{\"x\": 0, \"y\": 1}')", "(0,1)"),
        ("SELECT jsonb_populate_record(ROW(1, 2)::ordered, '{\"y\": 0}')", "23514"),
        ("SELECT * FROM json_populate_recordset(NULL::ordered, '[{\"x\": 0, \"y\": 1}, {\"x\": 1, \"y\": 0}]')", "23514"),
        ("SELECT covar_pop(x, 5), covar_samp(5, x) FROM (VALUES (1::float8), ('inf')) t(x)", "NaN|NaN"),
        ("SELECT log(0.5, 'inf'::numeric), log(2, 'inf'::numeric)", "-Infinity|Infinity"),
        ("SELECT log(1, 'inf'::numeric)", "22012"),
        ("SELECT decode('YQ==', 'base64url'), decode('YQ', 'base64url'), decode('11=', 'base32hex')", r"\x61|\x61|\x08"),
        ("SELECT decode('YQ=', 'base64url')", "22023"),
        ("SELECT decode('YQ==YQ==', 'base64url')", "22023"),
        ("SELECT decode('2=', 'base32hex')", "22023"),
        ("SELECT array_length(array_sample(ARRAY[1, 2, 3], 3), 1)", "3"),
        ("SELECT array_sample(ARRAY[1, 2, 3], 4)", "22023"),
        ("SELECT array_agg(a) FROM (VALUES ('{}'::int[])) t(a)", "2202E"),
        ("SELECT '[]'::jsonb #- '{a}', '{}'::jsonb #- '{a}'", "[]|{}"),
        ("CREATE TABLE foo (a int)", "ok"),
    ]);
    for change in ["INSERT INTO foo VALUES (1), (2) RETURNING a INTO x", "UPDATE foo SET a = a RETURNING a INTO x", "DELETE FROM foo RETURNING a INTO x"] {
        let db = Db::memory().unwrap();
        db.execute("CREATE TABLE foo (a int)", &[]).unwrap();
        db.execute("INSERT INTO foo VALUES (7), (8)", &[]).unwrap();
        let error = db.execute(&format!("DO $$ DECLARE x int; BEGIN {change}; END $$"), &[]).unwrap_err();
        assert_eq!(error.sqlstate(), "P0003", "{change}: {error}");
        assert_eq!(run(&db, "SELECT * FROM foo"), "7;8");
    }
}
