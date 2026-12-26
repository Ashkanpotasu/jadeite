//! SQL/JSON ze standardu (0.11.0, 23f): `JSON_VALUE`, `JSON_QUERY`, `JSON_EXISTS`, `JSON_TABLE`, `IS JSON`, budowanie dokumentów, dokument
//! jako wiersz i rzutowanie na typ wiersza tabeli. Porównanie z prawdziwym PostgreSQL: `data/postgres/sql_json.sql`.

use jadeite::{DataType, Db, Error, SqlError, Value};

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    setup.iter().for_each(|s| run(&db, s));
    db
}

fn run(db: &Db, sql: &str) {
    db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn with(db: &Db, sql: &str, params: &[Value]) -> String {
    let text = |v: &Value| if matches!(v, Value::Null) { "NULL".to_string() } else { v.to_string() };
    let all = db.query(sql, params).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let rows = all.map(|r| r.unwrap_or_else(|e| panic!("{sql}: {e}")).into_values().iter().map(text).collect::<Vec<_>>().join("|"));
    rows.collect::<Vec<_>>().join(" / ")
}

fn one(db: &Db, sql: &str) -> String {
    with(db, sql, &[])
}

fn fail(db: &Db, sql: &str) -> SqlError {
    let done = if sql.starts_with("SELECT") { db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map(drop) } else { db.execute(sql, &[]).map(drop) };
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
fn json_value() {
    let db = db(&[]);
    check(&db, &[
        ("SELECT JSON_VALUE('{\"a\": \"x y\"}', '$.a'), JSON_VALUE(jsonb 'true', '$'), JSON_VALUE(jsonb '1.50', '$'), JSON_VALUE(jsonb 'null', '$')", "x y|t|1.50|NULL"),
        ("SELECT JSON_VALUE(jsonb '[4, 5]', p), JSON_VALUE(jsonb '1', '$'::varchar) FROM (VALUES ('$[0]'), ('$[1]')) v(p)", "4|1 / 5|1"),
        ("SELECT JSON_VALUE(NULL::jsonb, '$'), JSON_VALUE(jsonb '1', NULL), JSON_VALUE(json '{\"a\": 5}', '$.a' RETURNING int) + 1", "NULL|NULL|6"),
        ("SELECT JSON_VALUE(jsonb '\"2026-01-02\"', '$' RETURNING date) + 1", "2026-01-03"),
        ("SELECT JSON_VALUE(jsonb '{}', '$.a'), JSON_VALUE(jsonb '{}', '$.a' DEFAULT 'z' ON EMPTY), JSON_VALUE(jsonb '{}', 'strict $.a' DEFAULT 'z' ON EMPTY DEFAULT 'e' ON ERROR)", "NULL|z|e"),
        ("SELECT JSON_VALUE(jsonb '[1, 2]', '$[*]'), JSON_VALUE(jsonb '[1, 2]', '$'), JSON_VALUE(jsonb '\"q\"', '$' RETURNING int DEFAULT 2 + 3 ON ERROR)", "NULL|NULL|5"),
        ("SELECT JSON_VALUE(jsonb '1', '$ + $x' PASSING 41 AS x), JSON_VALUE(jsonb '1', '$\"X\"' PASSING 'a' AS x, 'b' AS \"X\")", "42|b"),
        ("SELECT JSON_VALUE(jsonb '1', '$d.type()' PASSING date '2026-01-02' AS d), JSON_VALUE(jsonb '1', '$d' PASSING timestamp '2026-01-02 03:04' AS d)", "date|2026-01-02 03:04:00"),
        ("SELECT JSON_VALUE(jsonb '{\"a\": 1}', '$.a' RETURNING jsonb), JSON_VALUE(jsonb '\"a\"', '$' RETURNING json)", "1|\"a\""),
    ]);
    fails(&db, &[
        ("SELECT JSON_VALUE(jsonb '[1, 2]', '$[*]' ERROR ON ERROR)", "22034", "JSON path expression in JSON_VALUE must return single scalar item"),
        ("SELECT JSON_VALUE(jsonb '[1, 2]', '$' ERROR ON ERROR)", "2203F", "JSON path expression in JSON_VALUE must return single scalar item"),
        ("SELECT JSON_VALUE(jsonb '{}', '$.a' ERROR ON EMPTY)", "22035", "no SQL/JSON item found for specified path"),
        ("SELECT JSON_VALUE(jsonb '\"q\"', '$' RETURNING int ERROR ON ERROR)", "22P02", "invalid input syntax for type integer"),
        ("SELECT JSON_VALUE(jsonb '1', '$x')", "42704", "could not find jsonpath variable \"x\""),
        ("SELECT JSON_VALUE(1, '$')", "42846", "cannot cast type integer to jsonb"),
        ("SELECT JSON_VALUE(jsonb '1', 1)", "42804", "JSON path expression must be of type jsonpath, not of type integer"),
        ("SELECT JSON_VALUE(jsonb '1', '$' EMPTY ARRAY ON ERROR)", "42601", "invalid ON ERROR behavior"),
        ("SELECT JSON_VALUE(jsonb '1', '$' DEFAULT x ON ERROR) FROM generate_series(1, 2) x", "42804", "can only specify a constant"),
        ("SELECT JSON_VALUE(jsonb '1', '$' DEFAULT x + 1 ON ERROR) FROM generate_series(1, 2) x", "42804", "must not contain column references"),
        ("SELECT JSON_VALUE('{', '$')", "22P02", "invalid input syntax for type json"),
    ]);
    // twardego błędu (przerwanie, brak zmiennej) nie zastąpi ON ERROR, a DEFAULT liczy się tylko w razie potrzeby
    assert_eq!(one(&db, "SELECT JSON_VALUE(jsonb '1', '$' RETURNING int DEFAULT 1 / (length('') + 0) ON ERROR)"), "1");
    assert_eq!(fail(&db, "SELECT JSON_VALUE(jsonb '\"a\"', '$' RETURNING int DEFAULT 1 / (length('') + 0) ON ERROR)").code, "22012");
}

#[test]
fn json_query_and_exists() {
    let db = db(&[]);
    check(&db, &[
        ("SELECT JSON_QUERY(jsonb '{\"a\": [1, 2]}', '$.a'), JSON_QUERY(jsonb '[1, 2]', '$[*]'), JSON_QUERY(jsonb '[1, 2]', '$[*]' WITH WRAPPER)", "[1, 2]|NULL|[1, 2]"),
        ("SELECT JSON_QUERY(jsonb '[1]', '$[*]' WITH CONDITIONAL WRAPPER), JSON_QUERY(jsonb '[1]', '$[*]' WITH UNCONDITIONAL WRAPPER), JSON_QUERY(jsonb '[1]', '$[*]' WITHOUT WRAPPER)", "1|[1]|1"),
        ("SELECT JSON_QUERY(jsonb '\"aaa\"', '$' RETURNING text), JSON_QUERY(jsonb '\"aaa\"', '$' RETURNING text KEEP QUOTES), JSON_QUERY(jsonb '\"aaa\"', '$' RETURNING text OMIT QUOTES)", "\"aaa\"|\"aaa\"|aaa"),
        ("SELECT JSON_QUERY(jsonb '[[1, 2], [3, null]]', '$' RETURNING int[]), JSON_QUERY(jsonb '{}', '$.a' EMPTY ARRAY ON EMPTY), JSON_QUERY(jsonb '{}', 'strict $.a' EMPTY OBJECT ON ERROR)", "{{1,2},{3,NULL}}|[]|{}"),
        ("SELECT JSON_EXISTS(jsonb '{\"a\": 1}', '$.a'), JSON_EXISTS(jsonb '{\"a\": 1}', '$.b'), JSON_EXISTS(jsonb '{}', 'strict $.b'), JSON_EXISTS(jsonb '{}', 'strict $.b' TRUE ON ERROR), JSON_EXISTS(jsonb '{}', 'strict $.b' UNKNOWN ON ERROR)", "true|false|false|true|NULL"),
        ("SELECT JSON_EXISTS(jsonb '[1, 5]', '$[*] ? (@ > $min)' PASSING 3 AS min), JSON_EXISTS(NULL::jsonb, '$')", "true|NULL"),
    ]);
    fails(&db, &[
        ("SELECT JSON_QUERY(jsonb '[1, 2]', '$[*]' ERROR ON ERROR)", "22034", "must return single item when no wrapper is requested"),
        ("SELECT JSON_QUERY(jsonb '\"a\"', '$' RETURNING int[] ERROR ON ERROR)", "22P02", "expected JSON array"),
        ("SELECT JSON_QUERY(jsonb '[[1, 2], [3]]', '$' RETURNING int[] ERROR ON ERROR)", "22P02", "malformed JSON array"),
        ("SELECT JSON_QUERY(jsonb '[]', '$[*]' RETURNING int EMPTY ARRAY ON EMPTY)", "42804", "could not coerce ON EMPTY expression (EMPTY ARRAY) to the RETURNING type"),
        ("SELECT JSON_EXISTS(jsonb '{}', 'strict $.b' ERROR ON ERROR)", "2203A", "does not contain key"),
        ("SELECT JSON_EXISTS(jsonb '{}', '$' NULL ON ERROR)", "42601", "invalid ON ERROR behavior"),
    ]);
}

#[test]
fn is_json() {
    let db = db(&["CREATE TABLE w (id int, s text)", "INSERT INTO w VALUES (1, '{\"a\": {\"b\": 1, \"b\": 2}}'), (2, '[1]'), (3, '\"x\"'), (4, 'x'), (5, NULL), (6, ''), (7, '{\"a\": 1, \"a\": 1}')"]);
    check(&db, &[
        (
            "SELECT id, s IS JSON, s IS JSON OBJECT, s IS JSON ARRAY, s IS JSON SCALAR, s IS JSON WITH UNIQUE KEYS, s IS NOT JSON VALUE FROM w ORDER BY id",
            "1|true|true|false|false|false|false / 2|true|false|true|false|true|false / 3|true|false|false|true|true|false / 4|false|false|false|false|false|true / \
             5|NULL|NULL|NULL|NULL|NULL|NULL / 6|false|false|false|false|false|true / 7|true|true|false|false|false|false",
        ),
        ("SELECT jsonb '[]' IS JSON ARRAY, json '{}' IS JSON SCALAR, '{}'::bytea IS JSON, '\\xff'::bytea IS JSON", "true|false|true|false"),
        ("SELECT count(*) FROM w WHERE s IS JSON AND s IS NOT JSON OBJECT", "2"),
    ]);
    fails(&db, &[("SELECT id IS JSON FROM w", "42804", "cannot use type integer in IS JSON predicate")]);
}

#[test]
fn constructors() {
    let db = db(&["CREATE TABLE n (k text, v int)", "INSERT INTO n VALUES ('a', 1), ('b', NULL), ('c', 3)"]);
    check(&db, &[
        ("SELECT JSON_OBJECT(), JSON_OBJECT('a': 1, 'b' VALUE NULL), JSON_OBJECT('a': 1, 'b': NULL ABSENT ON NULL), JSON_OBJECT('b': 1, 'a': 'x' RETURNING jsonb)", "{}|{\"a\" : 1, \"b\" : null}|{\"a\" : 1}|{\"a\": \"x\", \"b\": 1}"),
        ("SELECT JSON_ARRAY(), JSON_ARRAY(1, 'a', NULL), JSON_ARRAY(1, NULL NULL ON NULL), JSON_ARRAY('[1]', '[1]' FORMAT JSON RETURNING jsonb)", "[]|[1, \"a\"]|[1, null]|[\"[1]\", [1]]"),
        ("SELECT JSON_ARRAY(SELECT v FROM n ORDER BY k DESC), JSON_ARRAY(SELECT v FROM n WHERE false)", "[3, 1]|[]"),
        ("SELECT JSON('{\"a\" : 1, \"a\" : 2}'), JSON_SCALAR(1.50), JSON_SCALAR('a\"b'), JSON_SCALAR(NULL), JSON_SERIALIZE('{ \"a\" : 1 }'), JSON_SERIALIZE(jsonb '{ \"a\" : 1 }' RETURNING varchar)", "{\"a\" : 1, \"a\" : 2}|1.50|\"a\\\"b\"|NULL|{ \"a\" : 1 }|{\"a\": 1}"),
        ("SELECT JSON_ARRAYAGG(v ORDER BY k DESC), JSON_ARRAYAGG(v ORDER BY k NULL ON NULL), JSON_OBJECTAGG(k: v), JSON_OBJECTAGG(k VALUE v ABSENT ON NULL RETURNING jsonb) FROM n", "[3, 1]|[1, null, 3]|{ \"a\" : 1, \"b\" : null, \"c\" : 3 }|{\"a\": 1, \"c\": 3}"),
        ("SELECT json_agg_strict(v), jsonb_agg_strict(v) FILTER (WHERE k = 'b'), json_object_agg_strict(k, v) FILTER (WHERE k = 'b'), jsonb_object_agg_unique_strict(k, v) FROM n", "[1, 3]|[]|{  }|{\"a\": 1, \"c\": 3}"),
        ("SELECT k, JSON_ARRAYAGG(v) OVER (ORDER BY k) FROM n ORDER BY k", "a|[1] / b|[1] / c|[1, 3]"),
        ("SELECT json_object('{a, 1, b, NULL}'), jsonb_object('{{a, 1}, {b, 2}}'), json_object('{a, b}', '{x, y}'), json_object('{}')", "{\"a\" : \"1\", \"b\" : null}|{\"a\": \"1\", \"b\": \"2\"}|{\"a\" : \"x\", \"b\" : \"y\"}|{}"),
        ("SELECT json_strip_nulls('{\"b\": null, \"a\": [1.0, null, {\"x\": null}]}'), jsonb_strip_nulls('{\"a\": [1, null]}', true)", "{\"a\":[1.0,null,{}]}|{\"a\": [1]}"),
    ]);
    fails(&db, &[
        ("SELECT JSON_OBJECT('a': 1, 'a': NULL ABSENT ON NULL WITH UNIQUE KEYS)", "22030", "duplicate JSON object key value: \"a\""),
        ("SELECT JSON_OBJECT(NULL: 1)", "22004", "null value not allowed for object key"),
        ("SELECT JSON('{\"a\": 1, \"a\": 2}' WITH UNIQUE KEYS)", "22030", "duplicate JSON object key value"),
        ("SELECT JSON_OBJECTAGG('a': v WITH UNIQUE KEYS) FROM n", "22030", "duplicate JSON object key value"),
        ("SELECT jsonb_object_agg_unique('a', v) FROM n", "22030", "duplicate JSON object key value"),
        ("SELECT JSON_SERIALIZE('{}' RETURNING int)", "42804", "cannot use type integer in RETURNING clause of JSON_SERIALIZE()"),
        ("SELECT json_object('{a}')", "2202E", "array must have even number of elements"),
        ("SELECT json_object('{a, b}', '{a}')", "2202E", "mismatched array dimensions"),
    ]);
    let names = |sql: &str| db.query(sql, &[]).unwrap().columns().iter().map(|c| format!("{} {}", c.name, c.data_type)).collect::<Vec<_>>().join(", ");
    assert_eq!(
        names("SELECT JSON_VALUE('1', '$' RETURNING int), JSON_QUERY('1', '$'), JSON_EXISTS('1', '$'), JSON_OBJECT(), JSON_ARRAYAGG(k RETURNING jsonb), '1' IS JSON FROM n"),
        "json_value integer, json_query jsonb, json_exists boolean, json_object json, json_arrayagg jsonb, ?column? boolean"
    );
}

#[test]
fn json_table() {
    let doc = r#"[{"id": 1, "n": "ab", "p": [{"x": 1, "y": [7, 8]}, {"x": 2, "y": []}], "q": ["u"]}, {"id": "z", "p": [], "q": ["v", "w"]}]"#;
    let db = db(&["CREATE TABLE d (k int, doc jsonb)", &format!("INSERT INTO d VALUES (1, '{doc}'), (2, NULL), (3, '[]'), (4, '[{{\"id\": 9}}]')")]);
    check(&db, &[
        ("SELECT t.* FROM d, JSON_TABLE(doc, '$[*]' COLUMNS (n FOR ORDINALITY, id int, s text PATH '$.n' DEFAULT '-' ON EMPTY, e boolean EXISTS PATH '$.p[0]', q jsonb)) t WHERE k = 1",
         "1|1|ab|true|[\"u\"] / 2|NULL|-|false|[\"v\", \"w\"]"),
        // zagnieżdżone: dwie ścieżki obok siebie jak UNION, a każda jak LEFT JOIN
        ("SELECT t.* FROM d, JSON_TABLE(doc, '$[*]' COLUMNS (id text, NESTED '$.p[*]' COLUMNS (o FOR ORDINALITY, x int, NESTED PATH '$.y[*]' COLUMNS (y int PATH '$')), NESTED '$.q[*]' COLUMNS (q text PATH '$'))) t WHERE k = 1",
         "1|1|1|7|NULL / 1|1|1|8|NULL / 1|2|2|NULL|NULL / 1|NULL|NULL|NULL|u / z|NULL|NULL|NULL|v / z|NULL|NULL|NULL|w"),
        ("SELECT k, id FROM d LEFT JOIN JSON_TABLE(doc, '$[*]' COLUMNS (id int)) t ON true ORDER BY k, id", "1|1 / 1|NULL / 2|NULL / 3|NULL / 4|9"),
        ("SELECT * FROM JSON_TABLE('[1, 2, 3]', '$[*] ? (@ > $m)' PASSING 1 AS m COLUMNS (v int PATH '$', w int PATH '$ + $m')) WHERE v < 3", "2|3"),
        ("SELECT a, b, c, d FROM JSON_TABLE(jsonb '{\"a\": \"x\", \"b\": [1, 2], \"c\": true}', '$' COLUMNS (a text FORMAT JSON, b int[], c int EXISTS, d text PATH '$.b' WITH WRAPPER)) t", "\"x\"|{1,2}|1|[[1, 2]]"),
        ("SELECT * FROM JSON_TABLE(jsonb '{}', 'strict $.a' COLUMNS (a int)) t", ""),
        ("SELECT t FROM JSON_TABLE(jsonb '{\"a\": 1}', '$' COLUMNS (a int)) t", "(1)"),
    ]);
    fails(&db, &[
        ("SELECT * FROM JSON_TABLE(jsonb '{}', 'strict $.a' COLUMNS (a int) ERROR ON ERROR) t", "2203A", "does not contain key"),
        ("SELECT * FROM JSON_TABLE(jsonb '{\"a\": \"x\"}', '$' COLUMNS (a int ERROR ON ERROR)) t", "22P02", "invalid input syntax for type integer"),
        ("SELECT * FROM JSON_TABLE(jsonb '{}', '$' COLUMNS (a int ERROR ON EMPTY)) t", "22035", "no SQL/JSON item found for specified path of column \"a\""),
        ("SELECT * FROM JSON_TABLE(jsonb '{}', '$' COLUMNS (a int, a text)) t", "42712", "duplicate JSON_TABLE column or path name: a"),
        ("SELECT * FROM JSON_TABLE(jsonb '{}', '$' COLUMNS (a FOR ORDINALITY, b FOR ORDINALITY)) t", "42601", "only one FOR ORDINALITY column is allowed"),
        ("SELECT * FROM JSON_TABLE(jsonb '{}', '$' COLUMNS (a int PATH '$.')) t", "42601", ""),
        ("SELECT * FROM JSON_TABLE(jsonb '{}', '$' COLUMNS (a int) NULL ON ERROR) t", "42601", "invalid ON ERROR behavior"),
    ]);
    let e = fail(&db, "SELECT * FROM JSON_TABLE(jsonb '{\"a\": [1]}', '$' COLUMNS (a int ERROR ON ERROR)) t");
    assert_eq!((e.code, &*e.message), ("2203F", "JSON path expression for column \"a\" must return single scalar item"));
}

#[test]
fn documents_as_rows() {
    let db = db(&[
        "CREATE DOMAIN pos AS int CHECK (VALUE > 0)",
        "CREATE TABLE t (a int, b varchar(3), c numeric(5, 2), d int[], e pos)",
        "INSERT INTO t VALUES (1, 'x', 1.5, '{1}', 2)",
    ]);
    for p in ["json", "jsonb"] {
        let sql = |s: &str| s.replace("J_", &format!("{p}_"));
        for (q, expected) in [
            ("SELECT * FROM J_to_record('{\"a\": 1, \"b\": \"q\", \"d\": [[1], [2]]}') AS x(b text, a bigint, d int[], z int)", "q|1|{{1},{2}}|NULL"),
            ("SELECT * FROM J_to_record(NULL) AS x(a int, b int)", "NULL|NULL"),
            ("SELECT * FROM J_to_recordset('[{\"a\": 1}, {\"b\": \"q\"}]') AS x(a int, b text)", "1|NULL / NULL|q"),
            ("SELECT * FROM J_to_recordset(NULL) AS x(a int)", ""),
            ("SELECT J_populate_record(NULL::t, '{\"a\": 5, \"c\": 1.239, \"e\": 3}')", "(5,,1.24,,3)"),
            ("SELECT J_populate_record(t, '{\"a\": 5, \"b\": null}') FROM t", "(5,,1.50,{1},2)"),
            ("SELECT (J_populate_record(t, '{\"a\": 5}')).a, (J_populate_record(t, NULL)).b FROM t", "5|x"),
            ("SELECT a, d FROM J_populate_recordset(NULL::t, '[{\"a\": 1, \"e\": 1}, {\"d\": [3], \"e\": 1}]')", "1|NULL / NULL|{3}"),
            ("SELECT J_populate_recordset(ROW(1, 2), '[{\"f1\": 3}, {}]')", "(3,2) / (1,2)"),
        ] {
            assert_eq!(one(&db, &sql(q)), expected, "{}", sql(q));
        }
        for (q, code, message) in [
            ("SELECT * FROM J_to_record('{}')", "42601", "a column definition list is required for functions returning \"record\""),
            ("SELECT * FROM J_populate_record(NULL::t, '{}') AS x(a int)", "42601", "a column definition list is redundant"),
            ("SELECT * FROM J_to_record('{}') WITH ORDINALITY AS x(a int)", "42601", "WITH ORDINALITY cannot be used with a column definition list"),
            ("SELECT * FROM J_to_record('{}') AS x(a int, a int)", "42701", "specified more than once"),
            ("SELECT * FROM J_populate_record(1, '{}')", "42804", "first argument of J_populate_record must be a row type"),
            ("SELECT * FROM J_to_record('[]') AS x(a int)", "22023", "cannot call populate_composite on an array"),
            ("SELECT * FROM J_to_recordset('[1]') AS x(a int)", "22023", "argument of J_to_recordset must be an array of objects"),
            ("SELECT * FROM J_populate_record(NULL::t, '{\"b\": \"abcd\"}')", "22001", "value too long"),
            ("SELECT * FROM J_populate_record(NULL::t, '{\"e\": -1}')", "23514", "violates check constraint"),
            ("SELECT * FROM J_to_record('{\"a\": [[1, 2], [3]]}') AS x(a int[])", "22P02", "malformed JSON array"),
            ("SELECT J_to_record('{}')", "0A000", "function returning record called in context that cannot accept type record"),
        ] {
            fails(&db, &[(&sql(q), code, &sql(message))]);
        }
    }
    check(&db, &[
        ("SELECT jsonb_populate_record_valid(NULL::t, '{\"a\": 1}'), jsonb_populate_record_valid(NULL::t, '{\"a\": \"x\"}'), jsonb_populate_record_valid(NULL::t, '{\"e\": 0}')", "true|false|false"),
        ("SELECT * FROM ROWS FROM (json_to_recordset('[{\"a\": 1}, {\"a\": 2}]') AS (a int), generate_series(5, 7)) AS q(x, y)", "1|5 / 2|6 / NULL|7"),
        // `json` oddaje tekst z wejścia, `jsonb` własny zapis
        ("SELECT * FROM json_to_record('{\"a\": {\"b\":  1.0}}') AS x(a json)", "{\"b\":  1.0}"),
    ]);
    fails(&db, &[("SELECT * FROM generate_series(1, 2) AS x(a int)", "42601", "a column definition list is only allowed for functions returning \"record\"")]);
    run(&db, "INSERT INTO t SELECT * FROM jsonb_populate_recordset(NULL::t, '[{\"a\": 7, \"e\": 1}]')");
    assert_eq!(one(&db, "SELECT a FROM t ORDER BY a"), "1 / 7");
}

#[test]
fn casts_to_a_row_type() {
    let db = db(&["CREATE TABLE t (a int, b varchar(3), c numeric(5, 2))", "CREATE VIEW v AS SELECT a, b FROM t"]);
    check(&db, &[
        ("SELECT ROW(1, 'abcdef', 2)::t, (ROW(1, 'x', 2)::t).b, NULL::t IS NULL, '(5,\"a,\"\"\",)'::t, CAST(ROW('7', 1) AS v)", "(1,abc,2.00)|x|true|(5,\"a,\"\"\",)|(7,1)"),
        ("SELECT (x::t).a FROM (SELECT ' (1,,2) '::text AS x) s", "1"),
        ("SELECT ROW(1, 'a', 2)::t = ROW(1, 'a', 2.00)::t, row_to_json(ROW(1, 'a', 2)::t)", "true|{\"a\":1,\"b\":\"a\",\"c\":2.00}"),
    ]);
    fails(&db, &[
        ("SELECT ROW(1, 2)::t", "42846", "cannot cast type record to t"),
        ("SELECT 5::t", "42846", "cannot cast type integer to t"),
        ("SELECT '(1,2)'::t", "22P02", "malformed record literal"),
        ("SELECT '(1,2,3,4)'::t", "22P02", "malformed record literal"),
        ("SELECT '(1,2,3) x'::t", "22P02", "malformed record literal"),
        ("SELECT '(1,abcd,3)'::t", "22001", "value too long"),
        ("SELECT ROW(1)::nothing", "42704", "type \"nothing\" does not exist"),
        ("CREATE TABLE d (a int DEFAULT (NULL::t).a)", "0A000", "row type is not supported in this expression"),
        ("CREATE TABLE d (a int, CHECK ((ROW(a, 'x', 1)::t).a > 0))", "0A000", "row type is not supported in this expression"),
        ("CREATE VIEW w AS SELECT ROW(1, 'a', 2)::t AS r", "0A000", "not supported in a view"),
    ]);
}

#[test]
fn stored_expressions_and_views() {
    let path = std::env::temp_dir().join(format!("jadeite-sqljson-{}.jdt", std::process::id()));
    let remove = || ["", "-wal"].iter().for_each(|s| drop(std::fs::remove_file(format!("{}{s}", path.display()))));
    remove();
    {
        let db = Db::open(&path).unwrap();
        for s in [
            "CREATE TYPE mood AS ENUM ('sad', 'ok')",
            "CREATE TABLE j (id int PRIMARY KEY, doc jsonb CHECK (JSON_EXISTS(doc, '$.a')), m mood GENERATED ALWAYS AS (JSON_VALUE(doc, '$.m' RETURNING mood DEFAULT 'sad' ON EMPTY)) STORED)",
            "CREATE INDEX ji ON j (JSON_VALUE(doc, '$.a' RETURNING int))",
            "INSERT INTO j SELECT i, JSON_OBJECT('a': i, 'm': CASE WHEN i % 2 = 0 THEN 'ok' END ABSENT ON NULL RETURNING jsonb) FROM generate_series(1, 2000) i",
            "CREATE VIEW jt AS SELECT j.id, x.* FROM j, JSON_TABLE(doc, '$' COLUMNS (a int, m mood)) x",
            "CREATE VIEW jr AS SELECT r.* FROM jsonb_populate_record(NULL::j, '{\"id\": 7}') r",
            "ALTER TYPE mood RENAME VALUE 'sad' TO 'gloomy'",
            "ALTER TYPE mood RENAME TO feeling",
            "ALTER TABLE j RENAME COLUMN id TO nr",
        ] {
            match db.execute(s, &[]) {
                Err(e) if s.contains("RENAME COLUMN") => assert_eq!(e.sqlstate(), "0A000", "{e}"),
                r => {
                    r.unwrap_or_else(|e| panic!("{s}: {e}"));
                }
            }
        }
        run(&db, "ALTER TABLE j RENAME TO jj");
        assert_eq!(fail(&db, "INSERT INTO jj VALUES (0, '{}')").code, "23514");
        assert_eq!(fail(&db, "DROP TYPE feeling").code, "2BP01");
        assert_eq!(fail(&db, "DROP TABLE jj").code, "2BP01");
    }
    let db = Db::open(&path).unwrap();
    check(&db, &[
        ("SELECT id, m FROM jj WHERE JSON_VALUE(doc, '$.a' RETURNING int) = 17", "17|gloomy"),
        ("SELECT * FROM jt WHERE id < 3 ORDER BY id", "1|1|NULL / 2|2|ok"),
        ("SELECT id, doc FROM jr", "7|NULL"),
    ]);
    assert!(one(&db, "EXPLAIN SELECT id FROM jj WHERE JSON_VALUE(doc, '$.a' RETURNING int) = 17").contains("ji"));
    db.check_integrity().unwrap();
    drop(db);
    remove();
}

/// Indeksu z datą zależną od strefy nie da się utworzyć, a z samą chwilą bez strefy tak.
#[test]
fn session_zone_and_indexes() {
    let db = db(&["CREATE TABLE z (doc jsonb, ts timestamptz)"]);
    fails(&db, &[
        ("CREATE INDEX ON z (JSON_VALUE(doc, '$.t' RETURNING timestamptz))", "42P17", "IMMUTABLE"),
        ("CREATE INDEX ON z (JSON_VALUE(doc, '$.t' RETURNING text DEFAULT now()::text ON EMPTY))", "42P17", "IMMUTABLE"),
    ]);
    fails(&db, &[("CREATE INDEX ON z (JSON_VALUE(doc, '$.t' RETURNING timestamp))", "42P17", "IMMUTABLE")]); // napis może być słowem `today`
    run(&db, "CREATE INDEX ON z (JSON_VALUE(doc, '$.t' RETURNING int))");
    let s = db.session();
    s.execute("SET TIME ZONE 'Europe/Warsaw'", &[]).unwrap();
    let mut rows = s.query("SELECT JSON_VALUE(jsonb '\"2026-07-01T10:00:00Z\"', '$.datetime()'), JSON_VALUE(jsonb '1', '$x' PASSING timestamptz '2026-07-01 12:00+02' AS x)", &[]).unwrap();
    let zone = rows.zone();
    let row = rows.next().unwrap().unwrap();
    zone.scope(|| assert_eq!((row[0].to_string(), row[1].to_string()), ("2026-07-01 12:00:00+02".into(), "2026-07-01 12:00:00+02".into())));
}

#[test]
fn parameters() {
    let db = db(&["CREATE TABLE p (id int, doc jsonb)", "INSERT INTO p VALUES (1, '{\"a\": 1}'), (2, '{\"a\": 2}')"]);
    let text = |s: &str| Value::Text(s.into());
    assert_eq!(with(&db, "SELECT JSON_VALUE($1, '$.a' RETURNING int)", &[text("{\"a\": 4}")]), "4");
    assert_eq!(with(&db, "SELECT id FROM p WHERE JSON_EXISTS(doc, '$.a ? (@ > $m)' PASSING $1 AS m)", &[Value::Integer(1)]), "2");
    assert_eq!(with(&db, "SELECT x.v FROM JSON_TABLE($1, '$[*]' COLUMNS (v int PATH '$' DEFAULT $2 ON ERROR)) x", &[text("[1, \"q\"]"), Value::Integer(9)]), "1 / 9");
    assert_eq!(with(&db, "SELECT * FROM jsonb_to_recordset($1::jsonb) AS x(a int)", &[text("[{\"a\": 1}]")]), "1");
    assert_eq!(db.query("SELECT JSON_VALUE('1', '$' RETURNING numeric(4, 1))", &[]).unwrap().columns()[0].data_type, DataType::Numeric(Some((4, 1))));
}

/// Indeks na `JSON_VALUE` zależy od etykiet i warunków typu, więc po ich zmianie musi powstać od nowa.
#[test]
fn indexes_follow_type_changes() {
    let db = db(&[
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE DOMAIN pos AS int CONSTRAINT small CHECK (VALUE < 10) CHECK (VALUE > 0)",
        "CREATE TABLE i (id int PRIMARY KEY, doc jsonb)",
        "INSERT INTO i VALUES (1, '{\"m\": \"ok\", \"p\": 5}'), (2, '{\"m\": \"new\", \"p\": 50}'), (3, '{\"p\": -1}')",
        "CREATE INDEX im ON i (JSON_VALUE(doc, '$.m' RETURNING mood))",
        "CREATE INDEX ip ON i (JSON_VALUE(doc, '$.p' RETURNING pos))",
    ]);
    let both = |expected: &str| {
        db.check_integrity().unwrap();
        assert_eq!(one(&db, "SELECT id, JSON_VALUE(doc, '$.m' RETURNING mood), JSON_VALUE(doc, '$.p' RETURNING pos) FROM i ORDER BY id"), expected);
    };
    both("1|ok|5 / 2|NULL|NULL / 3|NULL|NULL");
    run(&db, "ALTER TYPE mood ADD VALUE 'new'");
    both("1|ok|5 / 2|new|NULL / 3|NULL|NULL");
    run(&db, "ALTER TYPE mood RENAME VALUE 'ok' TO 'fine'");
    both("1|NULL|5 / 2|new|NULL / 3|NULL|NULL");
    run(&db, "ALTER DOMAIN pos DROP CONSTRAINT small");
    both("1|NULL|5 / 2|new|50 / 3|NULL|NULL");
    run(&db, "ALTER DOMAIN pos ADD CONSTRAINT big CHECK (VALUE > 20) NOT VALID");
    both("1|NULL|NULL / 2|new|50 / 3|NULL|NULL");
}

/// Ten sam dokument czytany czterema drogami musi dać te same wiersze.
#[test]
fn every_way_gives_the_same_rows() {
    let db = db(&["CREATE TABLE r (id int PRIMARY KEY, doc jsonb)"]);
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for id in 0..150 {
        let mut items = Vec::new();
        for _ in 0..next(5) {
            let mut fields = Vec::new();
            if next(4) > 0 {
                fields.push(format!("\"a\": {}", ["1", "-7", "null", "\"12\""][next(4) as usize]));
            }
            if next(4) > 0 {
                fields.push(format!("\"b\": {}", ["\"x\"", "\"\"", "null", "\"it, \\\"q\\\"\"", "5", "true"][next(6) as usize]));
            }
            if next(3) > 0 {
                fields.push(format!("\"c\": [{}]", (0..next(3)).map(|i| i.to_string()).collect::<Vec<_>>().join(", ")));
            }
            items.push(format!("{{{}}}", fields.join(", ")));
        }
        db.execute("INSERT INTO r VALUES ($1, $2::jsonb)", &[Value::Integer(id), Value::Text(format!("[{}]", items.join(", ")))]).unwrap();
    }
    let expected = one(&db, "SELECT id, n, (e ->> 'a')::int, CASE e ->> 'b' WHEN 'true' THEN 't' ELSE e ->> 'b' END, e -> 'c' FROM r, jsonb_array_elements(doc) WITH ORDINALITY x(e, n) ORDER BY id, n");
    assert!(expected.len() > 1000);
    for sql in [
        "SELECT id, n, a, b, c FROM r, JSON_TABLE(doc, '$[*]' COLUMNS (n FOR ORDINALITY, a int, b text, c jsonb)) x ORDER BY id, n",
        "SELECT id, n, a, CASE b WHEN 'true' THEN 't' ELSE b END, c FROM r, ROWS FROM (jsonb_to_recordset(doc) AS (a int, b text, c jsonb)) WITH ORDINALITY x(a, b, c, n) ORDER BY id, n",
        "SELECT id, n, a, CASE b WHEN 'true' THEN 't' ELSE b END, c FROM r, ROWS FROM (json_to_recordset(doc::text::json) AS (a int, b text, c jsonb)) WITH ORDINALITY x(a, b, c, n) ORDER BY id, n",
        "SELECT id, n, JSON_VALUE(e, '$.a' RETURNING int), JSON_VALUE(e, '$.b'), JSON_QUERY(e, '$.c') FROM r, jsonb_array_elements(doc) WITH ORDINALITY x(e, n) ORDER BY id, n",
    ] {
        assert_eq!(one(&db, sql), expected, "{sql}");
    }
}
