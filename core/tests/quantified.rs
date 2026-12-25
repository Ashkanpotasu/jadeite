//! `x op ANY/ALL (...)` dla operatorów innych niż porównania: `LIKE`, `~`, `@>`, `<<`... (0.12.0).

use jadeite::{Db, Error, Value};

fn text(v: &Value) -> String {
    if v.is_null() { "NULL".into() } else { v.to_string() }
}

/// Wiersze oddzielone `;` albo `kod treść` błędu.
fn run(db: &Db, sql: &str) -> String {
    let result = if sql.starts_with("SELECT") { db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()) } else { db.execute(sql, &[]).map(|_| Vec::new()) };
    match result {
        Ok(rows) => rows.iter().map(|r| r.values().iter().map(text).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(";"),
        Err(Error::Sql(e)) => format!("{} {}", e.code, e.message),
        Err(e) => panic!("{sql}: {e}"),
    }
}

fn check(db: &Db, cases: &[(&str, &str)]) {
    for (sql, expected) in cases {
        assert_eq!(run(db, sql), *expected, "{sql}");
    }
}

#[test]
fn arrays_on_the_right() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("SELECT 'abc' LIKE ANY (ARRAY['x%', 'a%']), 'abc' LIKE ALL (ARRAY['x%', 'a%']), 'abc' NOT LIKE ALL ('{x%,y%}'), 'abc' NOT LIKE ANY ('{a%,b%}')", "true|false|true|true"),
        ("SELECT 'ABC' ILIKE ANY ('{a%,NULL}'), 'ABC' ILIKE SOME ('{b%,NULL}'), 'ABC' NOT ILIKE ALL ('{b%,NULL}')", "true|NULL|NULL"),
        ("SELECT 'a' LIKE ANY ('{}'), 'a' LIKE ALL ('{}'), 'a' LIKE ANY (NULL::text[]), NULL LIKE ANY ('{a}')", "false|true|NULL|NULL"),
        ("SELECT 'abc' ~ ANY (ARRAY['^x', 'c$']), 'abc' !~ ALL (ARRAY['^x']), 'abc' ~* ANY ('{B}'), 'abc' ^@ ANY ('{b,ab}')", "true|true|true|true"),
        // typ elementu literału wynika z operatora
        ("SELECT inet '10.0.0.1' << ANY ('{11.0.0.0/8,10.0.0.0/8}'), '{\"a\":1}'::jsonb ? ANY ('{b,a}')", "true|true"),
        (r#"SELECT '{"a":1}'::jsonb @> ANY ('{"{\"a\":1}"}'), '{"a":1}'::jsonb @> ALL (ARRAY['{}', '{"b":1}']::jsonb[])"#, "true|false"),
        ("SELECT int4range(1,5) @> ANY (ARRAY[7,3]), int4range(1,5) && ALL ('{\"[8,9)\",\"[3,4)\"}'::int4range[])", "true|false"),
        ("SELECT to_tsvector('simple', 'cats') @@ ANY (ARRAY['dog'::tsquery, 'cats'])", "true"),
        ("SELECT 5 + ANY (ARRAY[1, 5])", "42809 op ANY/ALL (array) requires operator to yield boolean"),
        ("SELECT 5 + ANY (SELECT 1)", "42804 row comparison operator must yield type boolean, not type integer"),
        ("SELECT 5 ~ ANY (ARRAY[1, 5])", "42883 operator does not exist: integer ~ integer"),
        ("SELECT 'a' LIKE ANY ('x'::text)", "42809 op ANY/ALL (array) requires array on right side"),
        ("SELECT 'a' LIKE ANY (ARRAY['a']) ESCAPE 'x'", "42601 syntax error at or near \"'x'\""),
        ("SELECT (1, 2) LIKE ANY (ARRAY['a'])", "42883 operator does not exist: record ~~ text"),
        ("SELECT 'abc' ~ ANY (ARRAY['('])", "2201B invalid regular expression: parentheses () not balanced"),
        // operatory, którymi `pg_dump` zapisuje LIKE
        ("SELECT 'abc' ~~ 'a%', 'abc' !~~ 'a%', 'ABC' ~~* 'a%', 'ABC' !~~* 'a%', 'x' OPERATOR(pg_catalog.~~) 'x', 'a' ~~ ANY ('{a}')", "true|false|true|false|true|true"),
        ("SELECT 1 ~~ 2", "42883 operator does not exist: integer ~~ integer"),
    ]);
}

#[test]
fn in_queries_and_stored_expressions() {
    let db = Db::memory().unwrap();
    check(&db, &[
        ("CREATE TABLE t (id int PRIMARY KEY, n varchar(10), tags text[], CHECK (n ~~ ANY (ARRAY['a%'::text, 'b%'::text])))", ""),
        ("INSERT INTO t VALUES (1, 'alfa', '{a,al%}'), (2, 'beta', '{c}'), (3, NULL, NULL)", ""),
        ("INSERT INTO t VALUES (4, 'gamma')", "23514 new row for relation \"t\" violates check constraint \"t_n_check\""),
        ("SELECT id, n LIKE ANY (SELECT s FROM (VALUES ('a%'), (NULL)) x(s)) FROM t ORDER BY id", "1|true;2|NULL;3|NULL"),
        ("SELECT id FROM t WHERE n NOT LIKE ALL (SELECT 'b%') ORDER BY id", "1"),
        ("SELECT id FROM t WHERE n LIKE ANY (tags) ORDER BY id", "1"),
        // podzapytanie zależne od wiersza
        ("SELECT id FROM t o WHERE n ~ ANY (SELECT '^' || substr(i.n, 1, 2) FROM t i WHERE i.id <> o.id + 0) ORDER BY id", ""),
        ("SELECT id FROM t o WHERE n ~ ANY (SELECT '^' || substr(i.n, 1, 2) FROM t i WHERE i.id = o.id) ORDER BY id", "1;2"),
        ("SELECT n LIKE ANY ('{a%}'), count(*) FROM t GROUP BY n LIKE ANY ('{a%}') ORDER BY 1", "false|1;true|1;NULL|1"),
        ("CREATE INDEX i ON t ((n LIKE ANY ('{a%}')))", ""),
        ("CREATE INDEX i2 ON t ((n @@ ANY ('{a}'::tsquery[])))", "42P17 functions in index expression must be marked IMMUTABLE"),
        ("CREATE VIEW v AS SELECT id FROM t WHERE n LIKE ANY (ARRAY['b%'])", ""),
        ("SELECT * FROM v", "2"),
        ("ALTER TABLE t RENAME COLUMN n TO name", ""),
        ("SELECT * FROM v", "2"),
        ("UPDATE t SET name = 'beta2' WHERE name ILIKE ANY ('{BET%}')", ""),
        ("SELECT (1, 2) LIKE ANY (SELECT 1, 2)", "42883 operator does not exist: record ~~ record"),
    ]);
    db.check_integrity().unwrap();
}

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// `x op ANY (a)` musi dać to samo, co OR z tych samych warunków zapisanych osobno, a `ALL` to samo co AND.
#[test]
fn same_as_separate_conditions() {
    let db = Db::memory().unwrap();
    run(&db, "CREATE TABLE t (id int PRIMARY KEY, x text, y text)");
    run(&db, "INSERT INTO t SELECT i, CASE WHEN i % 7 > 0 THEN chr(97 + i % 3) || chr(97 + i % 4) END, chr(97 + i % 3) || '%' FROM generate_series(1, 30) i");
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for round in 0..400 {
        let op = ["LIKE", "NOT LIKE", "ILIKE", "NOT ILIKE", "~", "!~", "~*", "!~*", "^@", "~~"][rng.next(10)];
        let items: Vec<&str> = (0..rng.next(4)).map(|_| ["'a%'", "'_b'", "'B%'", "'^a'", "NULL", "'c'", "y", "''"][rng.next(8)]).collect();
        let (word, join, empty) = if rng.next(2) == 0 { ("ANY", " OR ", "false") } else { ("ALL", " AND ", "true") };
        let separate = if items.is_empty() { empty.to_string() } else { items.iter().map(|i| format!("(x {op} {i})")).collect::<Vec<_>>().join(join) };
        let list = format!("x {op} {word} (ARRAY[{}]::text[])", items.join(", "));
        let rows = items.iter().map(|i| format!("SELECT {i}")).collect::<Vec<_>>().join(" UNION ALL ");
        let query = if items.is_empty() { format!("x {op} {word} (SELECT y FROM t WHERE false)") } else { format!("x {op} {word} ({rows})") };
        let expected = run(&db, &format!("SELECT id, {separate} FROM t ORDER BY id"));
        for c in [list, query] {
            assert_eq!(run(&db, &format!("SELECT id, {c} FROM t ORDER BY id")), expected, "round {round}: {c}");
        }
    }
}
