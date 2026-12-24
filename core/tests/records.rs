//! Wiersz jako wartość (0.11.0, 23e): `ROW(...)`, `SELECT t FROM t`, pola, porównania, JSON, funkcje z kilkoma kolumnami,
//! `ROWS FROM`, widoki, wyzwalacze i PL/pgSQL. Porównanie z prawdziwym PostgreSQL: `data/postgres/records.sql`.

use jadeite::{DataType, Db, Error, SqlError, Value};

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    for s in ["CREATE TABLE t (id int PRIMARY KEY, name text)", "INSERT INTO t VALUES (1, 'a b'), (2, NULL), (3, '')"] {
        run(&db, s);
    }
    setup.iter().for_each(|s| run(&db, s));
    db
}

fn run(db: &Db, sql: &str) {
    db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn one(db: &Db, sql: &str) -> String {
    let text = |v: &Value| if matches!(v, Value::Null) { "NULL".to_string() } else { v.to_string() };
    let all = db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let rows = all.map(|r| r.unwrap_or_else(|e| panic!("{sql}: {e}")).into_values().iter().map(text).collect::<Vec<_>>().join("|"));
    rows.collect::<Vec<_>>().join(" / ")
}

fn names(db: &Db, sql: &str) -> Vec<String> {
    db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}")).columns().iter().map(|c| c.name.clone()).collect()
}

fn fail(db: &Db, sql: &str) -> SqlError {
    let query = ["SELECT", "WITH", "VALUES"].iter().any(|w| sql.starts_with(w)) || sql.contains("RETURNING");
    let done = if query { db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map(drop) } else { db.execute(sql, &[]).map(drop) };
    match done.map(|()| panic!("no error: {sql}")).unwrap_err() {
        Error::Sql(e) => *e,
        e => panic!("{sql}: {e}"),
    }
}

fn check(db: &Db, cases: &[(&str, &str)]) {
    // dwa razy: drugi raz z pamięci planów
    for (sql, expected) in cases.iter().chain(cases) {
        assert_eq!(one(db, sql), *expected, "{sql}");
    }
}

fn fails(db: &Db, cases: &[(&str, &str, &str)]) {
    for (sql, code, message) in cases {
        let e = fail(db, sql);
        assert_eq!(e.code, *code, "{sql}: {}", e.message);
        assert!(e.message.contains(message), "{sql}: {}", e.message);
    }
}

#[test]
fn text_and_fields() {
    let db = db(&[]);
    check(&db, &[
        ("SELECT (1, 'a'), ROW(1), ROW(), ROW(NULL, '', 'x,y', 'q\"b', 'b\\s', ' s ', true, '{1,2}'::int[])", "(1,a)|(1)|()|(,\"\",\"x,y\",\"q\"\"b\",\"b\\\\s\",\" s \",t,\"{1,2}\")"),
        ("SELECT t FROM t ORDER BY id", "(1,\"a b\") / (2,) / (3,\"\")"),
        ("SELECT ROW(t.*, 5), ROW(t, 5) FROM t WHERE id = 1", "(1,\"a b\",5)|(\"(1,\"\"a b\"\")\",5)"),
        ("SELECT ARRAY[ROW(1, 'a b')]", "{\"(1,\\\"a b\\\")\"}"),
        ("SELECT (t).name, (t).* FROM t WHERE id = 1", "a b|1|a b"),
        ("SELECT (ROW(1, 'x')).f2, (ROW(1, 'x')).*", "x|1|x"),
        ("SELECT (array_agg(t ORDER BY id DESC))[3].name, (min(t)).id FROM t", "a b|1"),
        ("SELECT ((SELECT x FROM t x WHERE id = 1)).name", "a b"),
        ("SELECT (q.v).id FROM (SELECT t AS v FROM t) q ORDER BY 1", "1 / 2 / 3"),
        ("SELECT id, (SELECT x) FROM t x WHERE id = 2", "2|(2,)"),
        ("SELECT t FROM (SELECT 7 AS t) t", "7"),
        ("SELECT NULL::record IS NULL, (t::record).id FROM t WHERE id = 3", "true|3"),
        ("SELECT v FROM jsonb_array_elements('[1]') v", "1"),
        ("VALUES (1, (ROW(2, 3)).*), (4, 5, 6)", "1|2|3 / 4|5|6"),
        // wiersz tabeli, której nie ma po stronie uzupełnianej NULL-ami, to brak wiersza
        ("SELECT a.id, b, b IS NULL, count(b) OVER () FROM t a LEFT JOIN t b ON b.id = a.id + 1 ORDER BY 1", "1|(2,)|false|2 / 2|(3,\"\")|false|2 / 3|NULL|true|2"),
    ]);
    assert_eq!(names(&db, "SELECT (t).* AS x FROM t"), ["id", "name"]);
    assert_eq!(names(&db, "SELECT t, ROW(1), (t).*, (t).name FROM t"), ["t", "row", "id", "name", "name"]);
    let rows = db.query("SELECT t, ARRAY[t] FROM t", &[]).unwrap();
    assert_eq!(rows.columns()[0].data_type, DataType::Record);
    let row = rows.map(|r| r.unwrap()).next().unwrap();
    let Value::Record(r) = &row[0] else { panic!("{:?}", row[0]) };
    assert_eq!(r.fields().collect::<Vec<_>>(), [("id", &Value::Integer(1)), ("name", &Value::Text("a b".into()))]);
    fails(&db, &[
        ("SELECT nope FROM t", "42703", "does not exist"),
        ("SELECT (t).nope FROM t", "42703", "nope"),
        ("SELECT (ROW(1)).f2", "42703", "could not identify column \"f2\""),
        ("SELECT (id).x FROM t", "42809", "not a composite type"),
        ("SELECT (id).* FROM t", "42809", "not a composite type"),
        ("SELECT '(1)'::record", "0A000", "anonymous composite"),
        ("SELECT ROW(1)::int", "42846", "cannot cast"),
        ("SELECT sum(t) FROM t", "42883", "sum(record)"),
    ]);
}

#[test]
fn comparisons() {
    let db = db(&["CREATE TABLE r (a int, b int)", "INSERT INTO r VALUES (1, 2), (1, NULL), (NULL, NULL), (1, 2), (0, 5)"]);
    check(&db, &[
        // porównanie wierszy wprost: NULL rozstrzyga; wierszy jako wartości: NULL równy NULL i największy
        ("SELECT ROW(1, NULL) = ROW(1, 2), ROW(1, 2) IN (ROW(1, 2)), (1, 2) BETWEEN (SELECT 1, 1) AND (SELECT 1, 3)", "NULL|true|true"),
        ("SELECT count(*) FROM r x JOIN r y ON x = y", "7"),
        ("SELECT count(*) FROM r x JOIN r y ON x.* IS NOT DISTINCT FROM y.*", "7"),
        ("SELECT r FROM r ORDER BY r", "(0,5) / (1,2) / (1,2) / (1,) / (,)"),
        ("SELECT r, count(*) FROM r GROUP BY r ORDER BY r DESC", "(,)|1 / (1,)|1 / (1,2)|2 / (0,5)|1"),
        ("SELECT count(DISTINCT r), max(r), min(r) FROM r", "4|(,)|(0,5)"),
        ("SELECT DISTINCT (a, 1) FROM r ORDER BY 1", "(0,1) / (1,1) / (,1)"),
        ("SELECT ROW(1, 2) UNION SELECT ROW(1, 2) UNION SELECT ROW(1, 3) ORDER BY 1", "(1,2) / (1,3)"),
        ("SELECT id FROM t WHERE t IN (SELECT x FROM t x WHERE id < 3) ORDER BY id", "1 / 2"),
        ("SELECT id FROM t ORDER BY (id % 2, -id)", "2 / 3 / 1"),
        ("SELECT ROW(NULL, 1) IS NULL, ROW(NULL, 1) IS NOT NULL, ROW(ROW(NULL)) IS NULL, ROW() IS NULL", "false|false|false|true"),
        ("SELECT nullif(ROW(1), ROW(1)), greatest(ROW(1, 2), ROW(1, 3)), ROW(1) = ANY(ARRAY[ROW(1)])", "NULL|(1,3)|true"),
        ("SELECT id, lag(t) OVER (ORDER BY id) FROM t ORDER BY id", "1|NULL / 2|(1,\"a b\") / 3|(2,)"),
        ("SELECT ROW('a' COLLATE \"en-x-icu\") < ROW('B'), (SELECT ROW('a' COLLATE \"en-x-icu\")) < (SELECT ROW('B'))", "true|true"),
    ]);
    fails(&db, &[
        ("SELECT ROW(1, 2) = ROW(1, 2, 3)", "42601", "unequal number"),
        ("SELECT t = ROW(1) FROM t", "42804", "different numbers of columns"),
        ("SELECT t = ROW('x'::text, 1) FROM t", "42804", "dissimilar column types"),
        ("SELECT t = 5 FROM t", "42883", "record = integer"),
        ("SELECT DISTINCT ROW('1'::json)", "42883", "type json"),
        ("SELECT ROW(1) UNION SELECT 1", "42804", "record and integer"),
    ]);
}

#[test]
fn json() {
    let db = db(&[]);
    check(&db, &[
        ("SELECT row_to_json(t) FROM t WHERE id < 3 ORDER BY id", r#"{"id":1,"name":"a b"} / {"id":2,"name":null}"#),
        ("SELECT row_to_json(ROW(1, ROW(2, 'x'), ARRAY[1, 2]))", r#"{"f1":1,"f2":{"f1":2,"f2":"x"},"f3":[1,2]}"#),
        ("SELECT row_to_json(t, true) FROM t WHERE id = 1", "{\"id\":1,\n \"name\":\"a b\"}"),
        ("SELECT to_jsonb(t), jsonb_build_object('t', t) FROM t WHERE id = 1", r#"{"id": 1, "name": "a b"}|{"t": {"id": 1, "name": "a b"}}"#),
        ("SELECT json_agg(s) FROM (SELECT id FROM t ORDER BY id LIMIT 2) s", "[{\"id\":1}, \n {\"id\":2}]"),
        ("SELECT jsonb_agg(t ORDER BY id) FROM t WHERE id > 1", r#"[{"id": 2, "name": null}, {"id": 3, "name": ""}]"#),
        ("SELECT array_to_json(ARRAY[[1, 2], [3, 4]]), array_to_json('{1,2}'::int[], true), row_to_json(NULL)", "[[1,2],[3,4]]|[1,\n 2]|NULL"),
    ]);
    fails(&db, &[
        ("SELECT row_to_json(1)", "42883", "row_to_json(integer)"),
        ("SELECT array_to_json(1)", "42883", "array_to_json(integer)"),
        ("SELECT jsonb_build_object(t, 1) FROM t", "22023", "key must be scalar"),
    ]);
}

#[test]
fn functions_and_rows_from() {
    let db = db(&[
        "CREATE FUNCTION two(a int, OUT b int, OUT c text) LANGUAGE sql AS $$ SELECT a + 1, 'x' || a $$",
        "CREATE FUNCTION many(n int) RETURNS TABLE (b int, c text) LANGUAGE sql AS $$ SELECT g, 'x' || g FROM generate_series(1, n) g $$",
        "CREATE FUNCTION by_id(int) RETURNS t LANGUAGE sql AS $$ SELECT t FROM t WHERE id = $1 $$",
        "CREATE FUNCTION from_id(int) RETURNS SETOF t LANGUAGE sql AS $$ SELECT * FROM t WHERE id >= $1 ORDER BY id $$",
    ]);
    check(&db, &[
        ("SELECT two(1), (two(1)).*, (two(1)).c, row_to_json(two(5))", "(2,x1)|2|x1|x1|{\"b\":6,\"c\":\"x5\"}"),
        ("SELECT id, many(id) FROM t WHERE id < 3 ORDER BY id", "1|(1,x1) / 2|(1,x1) / 2|(2,x2)"),
        ("SELECT (many(2)).*, generate_series(1, 3)", "1|x1|1 / 2|x2|2 / NULL|NULL|3"),
        ("SELECT by_id(1), (by_id(1)).name, by_id(9) IS NULL", "(1,\"a b\")|a b|true"),
        ("SELECT * FROM by_id(9)", "NULL|NULL"),
        ("SELECT from_id(2)", "(2,) / (3,\"\")"),
        ("SELECT x FROM from_id(3) x", "(3,\"\")"),
        ("SELECT jsonb_each('{\"a\": 1}'), (jsonb_each_text('{\"b\": 2}')).value", "(a,1)|2"),
        ("SELECT * FROM ROWS FROM (generate_series(1, 2), many(1), upper('a')) WITH ORDINALITY AS x(a, b, c, d, o)", "1|1|x1|A|1 / 2|NULL|NULL|NULL|2"),
        ("SELECT id, a, b FROM t, ROWS FROM (generate_series(1, t.id), unnest(ARRAY[t.name])) AS z(a, b) WHERE id < 3 ORDER BY id, a", "1|1|a b / 2|1|NULL / 2|2|NULL"),
        ("SELECT t.id, z FROM t LEFT JOIN ROWS FROM (generate_series(2, t.id), generate_series(3, t.id)) z ON true ORDER BY 1, 2", "1|NULL / 2|(2,) / 3|(2,3) / 3|(3,)"),
        ("SELECT count(*) FROM ROWS FROM (generate_series(1, 0), generate_series(1, 0)) x", "0"),
        ("SELECT x FROM ROWS FROM (generate_series(1, 1000000000), generate_series(1, 2)) x LIMIT 1", "(1,1)"),
    ]);
    fails(&db, &[
        ("SELECT a FROM ROWS FROM (generate_series(1, 2), generate_series(1, 2)) AS x(a, a)", "42702", "ambiguous"),
        ("SELECT a FROM (SELECT 1 AS a, 2 AS a) x", "42702", "ambiguous"),
        ("SELECT x.a FROM (SELECT 1 AS a, 2 AS a) x", "42702", "ambiguous"),
        ("CREATE FUNCTION f(r record) RETURNS int LANGUAGE sql AS 'SELECT 1'", "0A000", "type record"),
        ("CREATE FUNCTION f(OUT r record) LANGUAGE sql AS 'SELECT ROW(1)'", "0A000", "type record"),
    ]);
}

#[test]
fn stored_objects_and_returning() {
    let db = db(&["CREATE VIEW good AS SELECT id, row_to_json(t) AS r, (t).name AS n FROM t WHERE t IS NOT NULL"]);
    fails(&db, &[
        ("CREATE TABLE bad (r record)", "42P16", "pseudo-type record"),
        ("CREATE TABLE bad (r record[])", "42P16", "pseudo-type record[]"),
        ("CREATE TABLE bad AS SELECT t FROM t", "42P16", "pseudo-type record"),
        ("CREATE VIEW bad AS SELECT ROW(1) AS r", "42P16", "pseudo-type record"),
        ("CREATE DOMAIN d AS record", "42804", "not a valid base type"),
        ("ALTER TABLE t DROP COLUMN name", "2BP01", "cannot drop column"),
        ("CREATE TABLE c (a int, b int, CHECK (c IS NOT NULL))", "0A000", "whole-row reference"),
    ]);
    assert_eq!(one(&db, "SELECT * FROM good"), r#"1|{"id":1,"name":"a b"}|a b / 3|{"id":3,"name":""}|"#);
    run(&db, "ALTER TABLE t RENAME COLUMN name TO title");
    run(&db, "ALTER TABLE t RENAME TO t2");
    assert_eq!(one(&db, "SELECT * FROM good"), r#"1|{"id":1,"title":"a b"}|a b / 3|{"id":3,"title":""}|"#);
    db.check_integrity().unwrap();

    // pole czytane z wartości: tekstu widoku nie umiemy tu poprawić
    run(&db, "CREATE VIEW deep AS SELECT (x.y).title FROM (SELECT t2 AS y FROM t2) x");
    fails(&db, &[
        ("ALTER TABLE t2 RENAME COLUMN title TO name", "0A000", "whole-row value"),
        ("ALTER TABLE t2 DROP COLUMN title", "2BP01", "cannot drop column"),
    ]);
    run(&db, "ALTER TABLE t2 DROP COLUMN title CASCADE");
    db.check_integrity().unwrap();

    run(&db, "CREATE TABLE u (id int PRIMARY KEY, n int)");
    assert_eq!(one(&db, "INSERT INTO u VALUES (1, 2) RETURNING u, old, new, old IS NULL"), "(1,2)|NULL|(1,2)|true");
    assert_eq!(one(&db, "UPDATE u SET n = 3 RETURNING old, new, row_to_json(new), old = new"), "(1,2)|(1,3)|{\"id\":1,\"n\":3}|false");
    assert_eq!(one(&db, "INSERT INTO u VALUES (1, 9) ON CONFLICT (id) DO UPDATE SET n = excluded.n RETURNING old, new"), "(1,3)|(1,9)");
    assert_eq!(one(&db, "MERGE INTO u USING (SELECT 1 AS k) s ON u.id = s.k WHEN MATCHED THEN UPDATE SET n = 0 RETURNING s, old, new"), "(1)|(1,9)|(1,0)");
    assert_eq!(one(&db, "DELETE FROM u WHERE u = ROW(1, 0) RETURNING old, new"), "(1,0)|NULL");
    run(&db, "INSERT INTO u VALUES ((ROW(5, 6)).*)");
    run(&db, "INSERT INTO u SELECT (ROW(7, 8)).*");
    assert_eq!(one(&db, "SELECT u FROM u ORDER BY u"), "(5,6) / (7,8)");
}

#[test]
fn plpgsql_and_triggers() {
    let db = db(&["CREATE TABLE log (what jsonb, r text)", "CREATE TABLE copy (id int, name text)"]);
    let call = |returns: &str, body: &str| {
        run(&db, &format!("CREATE OR REPLACE FUNCTION f() RETURNS {returns} LANGUAGE plpgsql AS $$ {body} $$"));
        let out = one(&db, "SELECT * FROM f()");
        run(&db, "DROP FUNCTION f()");
        out
    };
    assert_eq!(call("t", "BEGIN RETURN (1, 'q'::text); END"), "1|q");
    assert_eq!(call("t", "BEGIN RETURN NULL; END"), "NULL|NULL");
    assert_eq!(
        call("SETOF t", "DECLARE r t; q record; BEGIN RETURN NEXT (1, 'q'::text); r := (5, 'z'); RETURN NEXT r; \
                         SELECT * INTO q FROM t WHERE id = 1; r := q; r.id := 77; RETURN NEXT r; RETURN NEXT (SELECT t FROM t WHERE id = 2); END"),
        "1|q / 5|z / 77|a b / 2|NULL"
    );
    let body = "DECLARE r record; s record := ROW(1, 2); BEGIN IF r IS NULL THEN r := ROW(1, 'x'); END IF; RETURN r::text || s::text || row_to_json(r)::text || r.f2; END";
    assert_eq!(call("text", body), "(1,x)(1,2){\"f1\":1,\"f2\":\"x\"}x");
    assert_eq!(call("text", "DECLARE r t; s t; BEGIN r := s; RETURN r IS NULL; END"), "true");
    let error = |returns: &str, body: &str| {
        let sql = format!("CREATE FUNCTION f() RETURNS {returns} LANGUAGE plpgsql AS $$ {body} $$");
        let Err(e) = db.execute(&sql, &[]) else {
            let e = fail(&db, "SELECT f()");
            run(&db, "DROP FUNCTION f()");
            return e.code.to_string();
        };
        e.sqlstate().to_string()
    };
    assert_eq!(error("t", "BEGIN RETURN (1, 2, 3); END"), "42804");
    assert_eq!(error("t", "DECLARE n int = 5; BEGIN RETURN (n + 1); END"), "42804");
    assert_eq!(error("text", "DECLARE r record; BEGIN r := 5; RETURN r::text; END"), "0A000");
    assert_eq!(error("t", "BEGIN RETURN 5; END"), "42804");
    assert_eq!(error("SETOF t", "DECLARE i int = 1; BEGIN RETURN NEXT i; END"), "42804");
    assert_eq!(error("SETOF t", "BEGIN RETURN NEXT 1; END"), "42804");
    assert_eq!(error("text", "DECLARE r record; BEGIN r := ROW(1, 2); RETURN r.f3; END"), "42703");
    // pętla, która zagnieżdża wiersz w wierszu, kończy się błędem, a nie brakiem pamięci
    assert_eq!(error("text", "DECLARE r record; BEGIN r := ROW(1); FOR i IN 1..150 LOOP r := ROW(r); END LOOP; RETURN 'x'; END"), "54001");
    assert_eq!(error("text", "DECLARE r record; BEGIN r := ROW(1); FOR i IN 1..150 LOOP r := ROW(ARRAY[r]); END LOOP; RETURN 'x'; END"), "54001");

    run(&db, "CREATE FUNCTION tg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
        IF TG_OP = 'UPDATE' AND NEW.* IS NOT DISTINCT FROM OLD.* THEN RETURN NULL; END IF;
        INSERT INTO log VALUES (to_jsonb(NEW), OLD::text);
        IF TG_OP = 'UPDATE' THEN INSERT INTO copy VALUES (OLD.*); RETURN ROW(NEW.id, 'changed'::text); END IF;
        RETURN COALESCE(NEW, OLD); END $$");
    run(&db, "CREATE TRIGGER tr BEFORE INSERT OR UPDATE OR DELETE ON t FOR EACH ROW EXECUTE FUNCTION tg()");
    run(&db, "INSERT INTO t VALUES (4, 'n')");
    assert_eq!(db.execute("UPDATE t SET name = 'n' WHERE id = 4", &[]).unwrap(), 0);
    assert_eq!(db.execute("UPDATE t SET name = 'm' WHERE id = 4", &[]).unwrap(), 1);
    run(&db, "DELETE FROM t WHERE id = 4");
    assert_eq!(one(&db, "SELECT * FROM log"), r#"{"id": 4, "name": "n"}|NULL / {"id": 4, "name": "m"}|(4,n) / NULL|(4,changed)"#);
    assert_eq!(one(&db, "SELECT copy FROM copy"), "(4,n)");
    run(&db, "CREATE TRIGGER w AFTER UPDATE ON copy FOR EACH ROW WHEN (OLD.* IS DISTINCT FROM NEW.*) EXECUTE FUNCTION tg()");
    db.check_integrity().unwrap();
}

/// Wiersz podany jako parametr nie może trafić do tabeli ani wywołać paniki.
#[test]
fn row_as_parameter() {
    let db = db(&[]);
    let row = db.query("SELECT t FROM t WHERE id = 1", &[]).unwrap().next().unwrap().unwrap().into_values().remove(0);
    for sql in ["SELECT $1::text", "INSERT INTO t VALUES (9, $1)"] {
        let e = db.execute(sql, std::slice::from_ref(&row)).unwrap_err();
        assert_eq!(e.sqlstate(), "0A000", "{sql}");
    }
    db.check_integrity().unwrap();
}
