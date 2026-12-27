//! Własne operatory: `CREATE OPERATOR`, `ALTER OPERATOR`, `DROP OPERATOR` (0.14.0, 26f3).

use jadeite::{Db, ImportOptions, Session, Value};
use std::path::PathBuf;

fn run(s: &mut Session, sql: &str) {
    s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn all(s: &mut Session, list: &[&str]) {
    list.iter().for_each(|sql| run(s, sql));
}

fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    let rows = s.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows.map(|r| {
        let r = r.unwrap_or_else(|e| panic!("{sql}: {e}"));
        r.values().iter().map(|v| if v.is_null() { "NULL".into() } else { v.to_string() }).collect::<Vec<_>>().join("|")
    })
    .collect()
}

fn one(s: &mut Session, sql: &str) -> String {
    let r = rows(s, sql);
    assert_eq!(r.len(), 1, "{sql}: {r:?}");
    r[0].clone()
}

#[track_caller]
fn fails(s: &mut Session, sql: &str, code: &str, message: &str) {
    let e = if sql.starts_with("SELECT") {
        s.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map(drop).expect_err(sql)
    } else {
        s.execute(sql, &[]).expect_err(sql)
    };
    assert!(e.sqlstate() == code && e.to_string().contains(message), "{sql}: {} {e}", e.sqlstate());
}

fn check(db: &Db) {
    db.check_integrity().unwrap();
}

/// Funkcje `near` (różnica najwyżej 1) i operator `===` na `integer`.
const NEAR: &[&str] = &[
    "CREATE FUNCTION near(a int, b int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT abs(a - b) <= 1'",
    "CREATE FUNCTION far(a int, b int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT abs(a - b) > 1'",
    "CREATE OPERATOR === (LEFTARG = int, RIGHTARG = int, FUNCTION = near, COMMUTATOR = ===, NEGATOR = !==)",
    "CREATE OPERATOR !== (LEFTARG = int, RIGHTARG = int, FUNCTION = far, COMMUTATOR = !==, NEGATOR = ===)",
];

#[test]
fn operators_in_queries() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, NEAR);
    all(s, &[
        "CREATE FUNCTION twice(a int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a * 2'",
        "CREATE OPERATOR @#@ (RIGHTARG = int, PROCEDURE = twice)",
        "CREATE TABLE t (id int PRIMARY KEY, a int)",
        "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)",
    ]);
    assert_eq!(one(s, "SELECT 1 === 2, 1 === 3, 1 !== 3, NOT 1 === 3"), "true|false|true|true");
    assert_eq!(one(s, "SELECT @#@ 5, @#@ @#@ 5, 1 + @#@ 5"), "10|20|11");
    assert_eq!(one(s, "SELECT 1 OPERATOR(public.===) 2, OPERATOR(public.@#@) 4, 1 OPERATOR(pg_catalog.+) 2"), "true|8|3");
    // moc taka jak innych operatorów spoza standardu: słabsza niż `+`
    assert_eq!(one(s, "SELECT 1 + 1 === 1 + 2"), "true");
    assert_eq!(rows(s, "SELECT id FROM t WHERE a === 21"), ["2"]);
    assert_eq!(rows(s, "SELECT t.id FROM t JOIN (VALUES (9), (31)) v(x) ON t.a === v.x ORDER BY 1"), ["1", "3"]);
    assert_eq!(rows(s, "SELECT id FROM t WHERE a === ANY (ARRAY[11, 29]) ORDER BY 1"), ["1", "3"]);
    assert_eq!(rows(s, "SELECT id FROM t WHERE a === ANY ('{11,29}') ORDER BY 1"), ["1", "3"]);
    assert_eq!(rows(s, "SELECT id FROM t WHERE a !== ALL (SELECT 11) ORDER BY 1"), ["2", "3"]);
    assert_eq!(rows(s, "SELECT id FROM t WHERE a OPERATOR(public.===) ANY (SELECT 11)"), ["1"]);
    assert_eq!(one(s, "SELECT 5 OPERATOR(pg_catalog.=) ANY (ARRAY[1, 5])"), "true");
    assert_eq!(one(s, "SELECT '1' === 2, 1 === '2', NULL === 1"), "true|true|NULL");
    let q = s.query("SELECT $1 === $2", &[Value::Integer(4), Value::Integer(5)]).unwrap().next().unwrap().unwrap();
    assert_eq!(q[0], Value::Boolean(true));
    fails(s, "SELECT 'a'::text === 1", "42883", "operator does not exist: text === integer");
    fails(s, "SELECT 1 <=> 1", "42883", "operator does not exist: integer <=> integer");
    fails(s, "SELECT 1 OPERATOR(brak.===) 1", "3F000", "schema \"brak\" does not exist");
    check(&db);
}

#[test]
fn builtin_operators_come_first_only_when_exact() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE FUNCTION join_text(a text, b text) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT a || '+' || b $$",
        "CREATE OPERATOR + (LEFTARG = text, RIGHTARG = text, FUNCTION = join_text)",
        "CREATE TYPE money2 AS (amount numeric, currency text)",
        "CREATE FUNCTION add2(a money2, b money2) RETURNS money2 LANGUAGE sql IMMUTABLE AS 'SELECT ROW((a).amount + (b).amount, (a).currency)::money2'",
        "CREATE FUNCTION neg2(a money2) RETURNS money2 LANGUAGE sql IMMUTABLE AS 'SELECT ROW(-(a).amount, (a).currency)::money2'",
        "CREATE FUNCTION less2(a money2, b money2) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT (a).amount < (b).amount'",
        "CREATE OPERATOR + (LEFTARG = money2, RIGHTARG = money2, FUNCTION = add2, COMMUTATOR = +)",
        "CREATE OPERATOR - (RIGHTARG = money2, FUNCTION = neg2)",
        "CREATE OPERATOR <<< (LEFTARG = money2, RIGHTARG = money2, FUNCTION = less2)",
    ]);
    assert_eq!(one(s, "SELECT 'a'::text + 'b'::text, 1 + 2, 1 + 2.5, -5, date '2024-01-01' + 1"), "a+b|3|3.5|-5|2024-01-02");
    assert_eq!(one(s, "SELECT ROW(1.5, 'PLN')::money2 + ROW(2, 'PLN')::money2"), "(3.5,PLN)");
    assert_eq!(one(s, "SELECT -ROW(1.5, 'PLN')::money2"), "(-1.5,PLN)");
    assert_eq!(one(s, "SELECT ROW(1, 'PLN')::money2 <<< ROW(2, 'PLN')::money2"), "true");
    // typ bazowy operatora użytkownika nie zmienia zwykłych działań
    all(s, &["CREATE TABLE n (a int, b int)", "INSERT INTO n VALUES (1, 2)"]);
    assert_eq!(one(s, "SELECT a + b, sum(a + b) OVER () FROM n"), "3|3");
    check(&db);
}

/// Typ złożony z własną równością po pierwszym polu.
const FIRST: &[&str] = &[
    "CREATE TYPE pt AS (x int, y int)",
    "CREATE FUNCTION first_eq(a pt, b pt) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT (a).x = (b).x'",
    "CREATE FUNCTION first_lt(a pt, b pt) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT (a).x < (b).x'",
];

#[test]
fn implicit_uses_need_builtin_operators() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, FIRST);
    all(s, &["CREATE TABLE t (p pt)", "INSERT INTO t VALUES ((1, 2)), ((1, 3))"]);
    assert_eq!(one(s, "SELECT count(*) FROM t WHERE p = ROW(1, 9)::pt"), "0");
    run(s, "CREATE OPERATOR = (LEFTARG = pt, RIGHTARG = pt, FUNCTION = first_eq, COMMUTATOR = =)");
    assert_eq!(one(s, "SELECT count(*) FROM t WHERE p = ROW(1, 9)::pt"), "2");
    assert_eq!(one(s, "SELECT count(*) FROM t WHERE p OPERATOR(pg_catalog.=) ROW(1, 9)::pt"), "0");
    assert_eq!(one(s, "SELECT count(*) FROM t WHERE p = ANY (ARRAY[ROW(1, 9)::pt])"), "2");
    // GROUP BY i DISTINCT porównują zawsze po swojemu
    assert_eq!(one(s, "SELECT count(DISTINCT p) FROM t"), "2");
    for sql in [
        "SELECT p IN (ROW(1, 9)::pt, ROW(2, 9)::pt) FROM t",
        "SELECT nullif(p, ROW(1, 9)::pt) FROM t",
        "SELECT CASE p WHEN ROW(1, 9)::pt THEN 1 END FROM t",
        "SELECT p IS DISTINCT FROM ROW(1, 9)::pt FROM t",
        "SELECT 1 FROM t JOIN t u USING (p)",
    ] {
        fails(s, sql, "0A000", "=");
    }
    check(&db);
}

#[test]
fn definition_errors() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, NEAR);
    all(s, &["CREATE FUNCTION plain(a int, b int) RETURNS int LANGUAGE sql AS 'SELECT a'", "CREATE FUNCTION many(a int, b int) RETURNS SETOF int LANGUAGE sql AS 'SELECT a'"]);
    fails(s, "CREATE OPERATOR === (LEFTARG = int, RIGHTARG = int, FUNCTION = near)", "42723", "operator === already exists");
    fails(s, "CREATE OPERATOR ==> (LEFTARG = int, RIGHTARG = int)", "42P13", "operator function must be specified");
    fails(s, "CREATE OPERATOR ==> (FUNCTION = near)", "42P13", "operator argument types must be specified");
    fails(s, "CREATE OPERATOR ==> (LEFTARG = int, FUNCTION = near)", "42P13", "operator right argument type must be specified");
    fails(s, "CREATE OPERATOR ==> (LEFTARG = text, RIGHTARG = text, FUNCTION = near)", "42883", "function near(text, text) does not exist");
    fails(s, "CREATE OPERATOR ==> (LEFTARG = int, RIGHTARG = int, FUNCTION = plain, NEGATOR = <==)", "42P13", "only boolean operators can have negators");
    fails(s, "CREATE OPERATOR ==> (LEFTARG = int, RIGHTARG = int, FUNCTION = plain, HASHES)", "42P13", "only boolean operators can hash");
    fails(s, "CREATE OPERATOR ==> (LEFTARG = int, RIGHTARG = int, FUNCTION = many)", "0A000", "");
    fails(s, "CREATE OPERATOR => (LEFTARG = int, RIGHTARG = int, FUNCTION = near)", "42601", "");
    fails(s, "DROP OPERATOR ==> (int, int)", "42883", "operator does not exist: integer ==> integer");
    run(s, "DROP OPERATOR IF EXISTS ==> (int, int)");
    fails(s, "DROP OPERATOR + (int, int)", "0A000", "built-in operator");
    fails(s, "DROP FUNCTION near(int, int)", "2BP01", "other objects depend on it");
    run(s, "DROP FUNCTION near(int, int) CASCADE");
    fails(s, "SELECT 1 === 1", "42883", "operator does not exist");
    // połączenie z usuniętym operatorem zniknęło razem z nim
    assert_eq!(one(s, "SELECT oprcom <> 0, oprnegate FROM pg_operator WHERE oprname = '!=='"), "true|0");
    check(&db);
}

#[test]
fn stored_expressions_keep_their_operator() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, NEAR);
    all(s, &[
        "CREATE TABLE t (id int PRIMARY KEY, a int, b int CHECK (b === 5), c boolean DEFAULT (1 === 2), g boolean GENERATED ALWAYS AS (a === 10) STORED)",
        "CREATE INDEX near_ten ON t ((a === 10))",
        "INSERT INTO t (id, a, b) VALUES (1, 9, 4), (2, 50, 6)",
        "CREATE VIEW v AS SELECT id, a === 9 AS near_nine FROM t WHERE b === 5",
        "CREATE DOMAIN small AS int CHECK (VALUE === 0)",
    ]);
    assert_eq!(rows(s, "SELECT * FROM t ORDER BY id"), ["1|9|4|true|true", "2|50|6|true|false"]);
    fails(s, "INSERT INTO t (id, b) VALUES (3, 9)", "23514", "");
    assert_eq!(rows(s, "SELECT * FROM v ORDER BY id"), ["1|true", "2|false"]);
    assert_eq!(rows(s, "SELECT id FROM t WHERE a === 10"), ["1"]);
    assert!(one(s, "SELECT pg_get_viewdef('v'::regclass)").contains("OPERATOR(public.===)"));
    fails(s, "SELECT 5::small", "23514", "");
    for (sql, what) in [("DROP OPERATOR === (int, int)", "view v"), ("DROP FUNCTION near(int, int)", "operator ===(integer,integer)")] {
        let Err(jadeite::Error::Sql(e)) = s.execute(sql, &[]) else { panic!("{sql}") };
        assert!(e.code == "2BP01" && e.detail.as_deref().unwrap_or("").contains(what), "{sql}: {e:?}");
    }
    // zmiana nazwy i schematu funkcji oraz operatora niczego nie psuje
    all(s, &[
        "ALTER FUNCTION near(int, int) RENAME TO close_to",
        "CREATE SCHEMA lib",
        "ALTER OPERATOR === (int, int) SET SCHEMA lib",
        "ALTER FUNCTION close_to(int, int) SET SCHEMA lib",
        "ALTER SCHEMA lib RENAME TO tools",
        "INSERT INTO t (id, a, b) VALUES (4, 11, 5)",
    ]);
    assert_eq!(rows(s, "SELECT * FROM v ORDER BY id"), ["1|true", "2|false", "4|false"]);
    assert!(one(s, "SELECT pg_get_viewdef('v'::regclass)").contains("OPERATOR(tools.===)"));
    fails(s, "SELECT 1 === 1", "42883", "");
    assert_eq!(one(s, "SELECT 1 OPERATOR(tools.===) 1"), "true");
    check(&db);
    fails(s, "DROP SCHEMA tools", "2BP01", "");
    run(s, "DROP SCHEMA tools CASCADE");
    assert_eq!(one(s, "SELECT count(*) FROM information_schema.columns WHERE table_name = 't'"), "4");
    assert_eq!(one(s, "SELECT count(*) FROM pg_views WHERE viewname = 'v'"), "0");
    run(s, "INSERT INTO t (id, b) VALUES (9, 99)");
    check(&db);
}

/// Nowy operator o znaku wbudowanego nie zmienia tego, co już zapisane.
#[test]
fn stored_texts_are_not_captured() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, FIRST);
    all(s, &[
        "CREATE TABLE t (id int, a pt, b pt CHECK (a < b))",
        "CREATE VIEW v AS SELECT id, a < b AS less FROM t",
        "INSERT INTO t VALUES (1, (1, 1), (1, 2))",
        "CREATE OPERATOR < (LEFTARG = pt, RIGHTARG = pt, FUNCTION = first_lt)",
        "INSERT INTO t VALUES (2, (3, 1), (3, 2))",
    ]);
    assert_eq!(rows(s, "SELECT * FROM v ORDER BY id"), ["1|true", "2|true"]);
    assert_eq!(rows(s, "SELECT a < b FROM t"), ["false", "false"]);
    // a nowy widok zapisuje operator, którego użył
    run(s, "CREATE VIEW w AS SELECT id, a < b AS less, (a < b) IS NULL AS n FROM t");
    assert_eq!(rows(s, "SELECT * FROM w ORDER BY id"), ["1|false|false", "2|false|false"]);
    fails(s, "CREATE TABLE u (a pt, b pt CHECK (a < b))", "0A000", "must be written with its schema");
    run(s, "CREATE TABLE u (a pt, b pt CHECK (a OPERATOR(public.<) b))");
    fails(s, "INSERT INTO u VALUES ((1, 1), (1, 2))", "23514", "");
    check(&db);
    // zapis `OPERATOR(...)` ma inną moc niż `*`, więc bez nawiasów znaczyłby co innego
    all(s, &["CREATE FUNCTION scale(a pt, b int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT (a).x * b'", "CREATE OPERATOR * (LEFTARG = pt, RIGHTARG = int, FUNCTION = scale)"]);
    assert_eq!(rows(s, "SELECT a * 2 + 1 FROM t ORDER BY id"), ["3", "7"]);
    fails(s, "CREATE VIEW x AS SELECT a * 2 + 1 AS s FROM t", "0A000", "parentheses");
    run(s, "CREATE VIEW x AS SELECT (a * 2) + 1 AS s FROM t");
    assert_eq!(rows(s, "SELECT s FROM x ORDER BY s"), ["3", "7"]);
}

#[test]
fn changing_and_describing() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, NEAR);
    all(s, &[
        "COMMENT ON OPERATOR === (int, int) IS 'blisko'",
        "ALTER OPERATOR === (int, int) SET (RESTRICT = eqsel, JOIN = eqjoinsel, HASHES)",
        "CREATE ROLE ola",
        "GRANT CREATE ON SCHEMA public TO ola",
        "ALTER OPERATOR === (int, int) OWNER TO ola",
    ]);
    let sql = "SELECT oprname, oprkind, oprcanhash, oprcode::text, oprrest::text, oprowner::regrole::text, obj_description(o.oid, 'pg_operator'), pg_operator_is_visible(oid) \
               FROM pg_operator o WHERE oprname = '==='";
    assert_eq!(one(s, sql), "===|b|true|near|eqsel|ola|blisko|true");
    let link = "SELECT n.oprname, c.oprname FROM pg_operator o JOIN pg_operator n ON n.oid = o.oprnegate JOIN pg_operator c ON c.oid = o.oprcom WHERE o.oprname = '==='";
    assert_eq!(one(s, link), "!==|===");
    assert_eq!(one(s, "SELECT oprcode::text, oprresult::regtype::text FROM pg_operator WHERE oprname = '||' AND oprleft = 'text'::regtype AND oprright = 'text'::regtype"), "textcat|text");
    fails(s, "DROP ROLE ola", "2BP01", "");
    run(s, "SET ROLE ola");
    fails(s, "DROP OPERATOR !== (int, int)", "42501", "must be owner of operator !==");
    fails(s, "SELECT 1 === 1; SELECT 2", "42601", "");
    assert_eq!(one(s, "SELECT 1 === 1"), "true");
    all(s, &["DROP OPERATOR === (int, int)", "RESET ROLE", "DROP OWNED BY ola", "DROP ROLE ola"]);
    check(&db);
}

#[test]
fn operators_run_their_function() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE TABLE log (x int)",
        "CREATE FUNCTION note(a int, b int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log VALUES (a); RETURN a + b; END $$",
        "CREATE OPERATOR ==> (LEFTARG = int, RIGHTARG = int, FUNCTION = note)",
        "CREATE FUNCTION uses(a int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN a ==> 1; END $$",
        "CREATE FUNCTION undone() RETURNS text LANGUAGE plpgsql AS $$ DECLARE x int; BEGIN x := 7 ==> 1; x := 1 / 0; RETURN 'no'; EXCEPTION WHEN division_by_zero THEN RETURN 'yes'; END $$",
    ]);
    // zapisująca funkcja za operatorem dostaje pisarza
    assert_eq!(one(s, "SELECT 5 ==> 6"), "11");
    assert_eq!(one(s, "SELECT uses(3)"), "4");
    assert_eq!(one(s, "SELECT undone()"), "yes");
    assert_eq!(rows(s, "SELECT x FROM log ORDER BY x"), ["3", "5"]);
    all(s, &[
        "CREATE OR REPLACE FUNCTION note(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a * b'",
        "CREATE TABLE t (a int)",
        "INSERT INTO t VALUES (3)",
        "CREATE INDEX i ON t ((a ==> 2))",
        "CREATE OR REPLACE FUNCTION note(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a - b'",
    ]);
    // indeks jest zbudowany od nowa dla nowej treści
    check(&db);
    assert_eq!(rows(s, "SELECT a FROM t WHERE a ==> 2 = 1"), ["3"]);
}

/// Sprzątanie po typie, partycje, polityki i wyzwalacze z operatorem użytkownika.
#[test]
fn operators_in_other_objects() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, NEAR);
    all(s, &[
        "CREATE TABLE p (a int, b int) PARTITION BY LIST ((a === 0))",
        "CREATE TABLE p1 PARTITION OF p FOR VALUES IN (true)",
        "CREATE TABLE p2 PARTITION OF p FOR VALUES IN (false)",
        "INSERT INTO p VALUES (0, 1), (1, 2), (5, 3)",
        "CREATE POLICY near ON p USING (b === 1)",
        "CREATE FUNCTION tr() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.b := 100; RETURN NEW; END $$",
        "CREATE TABLE q (a int, b int)",
        "CREATE TRIGGER tt BEFORE INSERT ON q FOR EACH ROW WHEN (NEW.a === 7) EXECUTE FUNCTION tr()",
        "INSERT INTO q VALUES (8, 1), (9, 1)",
        "CREATE MATERIALIZED VIEW m AS SELECT a FROM q WHERE a === 8",
        "CREATE FUNCTION d(x boolean DEFAULT 1 === 2) RETURNS boolean LANGUAGE sql AS 'SELECT x'",
    ]);
    assert_eq!(rows(s, "SELECT tableoid::regclass::text, a FROM p ORDER BY a"), ["p1|0", "p1|1", "p2|5"]);
    assert_eq!(rows(s, "SELECT * FROM q ORDER BY a"), ["8|100", "9|1"]);
    assert_eq!(one(s, "SELECT d()"), "true");
    run(s, "REFRESH MATERIALIZED VIEW m");
    assert_eq!(rows(s, "SELECT a FROM m ORDER BY a"), ["8", "9"]);
    all(s, &["CREATE SCHEMA lib", "ALTER OPERATOR === (int, int) SET SCHEMA lib", "INSERT INTO p VALUES (1, 9)", "INSERT INTO q VALUES (6, 1)", "REFRESH MATERIALIZED VIEW m"]);
    check(&db);
    let Err(jadeite::Error::Sql(e)) = s.execute("DROP OPERATOR lib.=== (int, int)", &[]) else { panic!() };
    let detail = e.detail.unwrap();
    for what in ["policy near on table p", "trigger tt on table q", "materialized view m", "function d(boolean)", "table p"] {
        assert!(detail.contains(what), "{what}: {detail}");
    }
    run(s, "DROP OPERATOR lib.=== (int, int) CASCADE");
    assert_eq!(one(s, "SELECT count(*) FROM information_schema.tables WHERE table_name IN ('p', 'p1', 'm')"), "0");
    all(s, &[
        "CREATE TYPE pt AS (x int, y int)",
        "CREATE FUNCTION eq(pt, pt) RETURNS boolean LANGUAGE sql AS 'SELECT ($1).x = ($2).x'",
        "CREATE OPERATOR ~== (LEFTARG = pt, RIGHTARG = pt, FUNCTION = eq)",
    ]);
    fails(s, "DROP TYPE pt", "2BP01", "");
    run(s, "DROP TYPE pt CASCADE");
    assert_eq!(one(s, "SELECT count(*) FROM pg_operator WHERE oprname = '~=='"), "0");
    check(&db);
}

/// Operator utworzony w pliku działa po ponownym otwarciu.
#[test]
fn operators_survive_reopening() {
    let dir = std::env::temp_dir().join(format!("jadeite-operators-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.jdt");
    let _ = std::fs::remove_file(&path);
    {
        let db = Db::open(&path).unwrap();
        let s = &mut db.session();
        all(s, NEAR);
        all(s, &["CREATE TABLE t (a int CHECK (a === 1))", "CREATE INDEX i ON t ((a === 1))", "INSERT INTO t VALUES (2)"]);
        db.backup_to(dir.join("b.jdt")).unwrap();
    }
    for name in ["a.jdt", "b.jdt"] {
        let db = Db::open(dir.join(name)).unwrap();
        let s = &mut db.session();
        fails(s, "INSERT INTO t VALUES (5)", "23514", "");
        assert_eq!(rows(s, "SELECT a FROM t WHERE a === 1"), ["2"]);
        check(&db);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Tabela operatorów wbudowanych zgadza się z tym, co naprawdę działa: `NULL::lewy op NULL::prawy` ma podany typ.
#[test]
fn builtin_table_matches_the_engine() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    let list = rows(s, "SELECT oprname, oprleft::regtype, oprright::regtype, oprresult::regtype, oprleft FROM pg_operator ORDER BY oid");
    assert!(list.len() > 500, "{}", list.len());
    let mut wrong = Vec::new();
    for line in &list {
        // znak może sam zawierać `|`
        let mut parts: Vec<&str> = line.rsplitn(5, '|').collect();
        parts.reverse();
        let [sign, left, right, result, number] = parts[..] else { panic!("{line}") };
        let sql = match number {
            "0" => format!("SELECT pg_typeof({sign} NULL::{right})::text"),
            _ => format!("SELECT pg_typeof(NULL::{left} {sign} NULL::{right})::text"),
        };
        match s.query(&sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()) {
            Ok(r) if r[0][0].to_string() == result => {}
            Ok(r) => wrong.push(format!("{sql} = {} zamiast {result}", r[0][0])),
            // typy, których nie mamy, pseudotypy i operatory, o których wiemy, że ich nie ma
            Err(e) if ["0A000", "42704"].contains(&e.sqlstate()) => {}
            Err(_) if sign.trim_start_matches('!') == "~~" && left == "bytea" || left == "tsquery" => {}
            Err(e) => wrong.push(format!("{sql}: {e}")),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Zapis operatora z `pg_dump`.
#[test]
fn operators_from_pg_dump() {
    let dump = "SELECT pg_catalog.set_config('search_path', '', false);\n\
        CREATE FUNCTION public.near(a integer, b integer) RETURNS boolean\n    LANGUAGE sql IMMUTABLE\n    AS $$SELECT abs(a - b) <= 1$$;\n\
        ALTER FUNCTION public.near(a integer, b integer) OWNER TO postgres;\n\
        CREATE OPERATOR public.=== (\n    FUNCTION = public.near,\n    LEFTARG = integer,\n    RIGHTARG = integer,\n    COMMUTATOR = OPERATOR(public.===),\n    MERGES,\n    HASHES,\n    \
        RESTRICT = eqsel,\n    JOIN = eqjoinsel\n);\n\
        ALTER OPERATOR public.=== (integer, integer) OWNER TO postgres;\n\
        COMMENT ON OPERATOR public.=== (integer, integer) IS 'near';\n\
        CREATE TABLE public.t (a integer, CONSTRAINT c CHECK ((a OPERATOR(public.===) 1)));\n\
        COPY public.t (a) FROM stdin;\n2\n\\.\n\
        CREATE INDEX i ON public.t USING btree (((a OPERATOR(public.===) 1)));\n";
    let db = Db::memory().unwrap();
    db.import_dump(dump.as_bytes(), ImportOptions::default()).unwrap();
    let s = &mut db.session();
    assert_eq!(rows(s, "SELECT a FROM t WHERE a === 1"), ["2"]);
    fails(s, "INSERT INTO t VALUES (5)", "23514", "");
    check(&db);
}

/// Operator utworzony w transakcji widać tylko w niej, a cofnięcie zabiera go razem z planami, które go używały.
#[test]
fn operators_follow_transactions() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, NEAR);
    all(s, &["CREATE TABLE t (a int)", "INSERT INTO t VALUES (1), (2), (5)", "CREATE FUNCTION yes(int, int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT true'"]);
    let sql = "SELECT count(*) FROM t WHERE a === 1";
    for _ in 0..3 {
        assert_eq!(one(s, sql), "2");
        let mut tx = db.begin().unwrap();
        let count = |tx: &mut jadeite::Transaction| tx.query(sql, &[]).map(|mut r| r.next().unwrap().unwrap()[0].to_string());
        tx.execute("SAVEPOINT p", &[]).unwrap();
        tx.execute("DROP OPERATOR === (int, int)", &[]).unwrap();
        tx.execute("CREATE OPERATOR === (LEFTARG = int, RIGHTARG = int, FUNCTION = yes)", &[]).unwrap();
        assert_eq!(count(&mut tx).unwrap(), "3");
        tx.execute("ROLLBACK TO p", &[]).unwrap();
        assert_eq!(count(&mut tx).unwrap(), "2");
        tx.execute("DROP OPERATOR === (int, int)", &[]).unwrap();
        assert_eq!(count(&mut tx).unwrap_err().sqlstate(), "42883");
        tx.rollback();
    }
    // operatora użytkownika nie wolno użyć tam, gdzie wolno tylko funkcji wbudowanych
    fails(s, "CREATE TABLE w (a int, g boolean GENERATED ALWAYS AS (a === 1) VIRTUAL)", "0A000", "");
    fails(s, "CREATE TABLE w (a int, EXCLUDE USING gist (a WITH ===))", "0A000", "");
    check(&db);
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format30_operators.jdt")
}

/// Plik wzorcowy z operatorami; uruchamiany ręcznie, raz na wersję formatu.
#[test]
#[ignore = "writes tests/data/format30_operators.jdt"]
fn write_format30_operators() {
    assert!(!fixture().exists(), "remove the old file first");
    let db = Db::open(fixture()).unwrap();
    let s = &mut db.session();
    all(s, NEAR);
    all(s, &[
        "CREATE SCHEMA lib",
        "CREATE OPERATOR lib.@#@ (RIGHTARG = int, FUNCTION = int4um)",
        "ALTER OPERATOR === (int, int) SET (RESTRICT = eqsel, HASHES)",
        "COMMENT ON OPERATOR === (int, int) IS 'near'",
        "CREATE TABLE t (a int PRIMARY KEY, b int CHECK (b === 5), c int DEFAULT (OPERATOR(lib.@#@) 7))",
        "CREATE INDEX i ON t ((a === 1))",
        "INSERT INTO t VALUES (1, 4), (9, 6)",
        "CREATE VIEW v AS SELECT a FROM t WHERE a !== 9",
    ]);
    db.checkpoint().unwrap();
}

#[test]
fn format30_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-format30-operators-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    {
        let db = Db::open(&path).unwrap();
        check(&db);
        let s = &mut db.session();
        assert_eq!(rows(s, "SELECT * FROM t ORDER BY a"), ["1|4|-7", "9|6|-7"]);
        assert_eq!(rows(s, "SELECT a FROM t WHERE a === 1"), ["1"]);
        assert_eq!(rows(s, "SELECT * FROM v"), ["1"]);
        assert_eq!(one(s, "SELECT oprrest::text, oprcanhash, obj_description(oid, 'pg_operator') FROM pg_operator WHERE oprname = '==='"), "eqsel|true|near");
        fails(s, "INSERT INTO t VALUES (2, 9)", "23514", "");
        fails(s, "DROP OPERATOR !== (int, int)", "2BP01", "view v");
    }
    std::fs::remove_file(&path).unwrap();
    let _ = std::fs::remove_file(path.with_extension("jdt-wal"));
}
