//! Agregaty użytkownika (0.12.0, 24g): `CREATE AGGREGATE`. Losowy test: `JADEITE_AGGREGATE_ROUNDS` i `JADEITE_AGGREGATE_SEED`.

use jadeite::{Db, Error, Value};
use std::path::PathBuf;

fn run(db: &Db, list: &[&str]) {
    for sql in list {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    let text = |v: &Value| if v.is_null() { "NULL".into() } else { v.to_string() };
    let rows = db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows.iter().map(|r| r.values().iter().map(text).collect::<Vec<String>>().join("|")).collect()
}

fn one(db: &Db, sql: &str) -> String {
    rows(db, sql).join(";")
}

/// Kod i treść błędu albo `ok`.
fn fails(db: &Db, sql: &str) -> String {
    let done = if sql.starts_with("SELECT") { db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map(drop) } else { db.execute(sql, &[]).map(drop) };
    match done {
        Ok(()) => "ok".into(),
        Err(Error::Sql(e)) => format!("{} {}", e.code, e.message),
        Err(e) => panic!("{sql}: {e}"),
    }
}

const SETUP: &[&str] = &[
    "CREATE TABLE t (id int PRIMARY KEY, g int, n int, s text)",
    "INSERT INTO t VALUES (1, 1, 10, 'a'), (2, 1, NULL, 'b'), (3, 1, 5, NULL), (4, 2, 7, 'd'), (5, 2, 7, 'c'), (6, 3, NULL, NULL)",
    "CREATE FUNCTION add(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE STRICT AS 'SELECT a + b'",
    "CREATE FUNCTION add_loose(a int, b int) RETURNS int LANGUAGE sql AS 'SELECT coalesce(a, 100) + coalesce(b, 1)'",
    "CREATE FUNCTION weigh(state numeric[], value int, weight int) RETURNS numeric[] LANGUAGE plpgsql AS \
        'BEGIN IF value IS NULL THEN RETURN state; END IF; RETURN ARRAY[state[1] + value * weight, state[2] + weight]; END'",
    "CREATE FUNCTION divide(state numeric[]) RETURNS numeric LANGUAGE sql AS 'SELECT round(state[1] / nullif(state[2], 0), 2)'",
    "CREATE AGGREGATE total(int) (SFUNC = add, STYPE = int)",
    "CREATE AGGREGATE total0(int) (SFUNC = add, STYPE = int, INITCOND = '0')",
    "CREATE AGGREGATE loose(int) (SFUNC = add_loose, STYPE = int)",
    "CREATE AGGREGATE weighted(value int, weight int) (SFUNC = weigh, STYPE = numeric[], FINALFUNC = divide, INITCOND = '{0,0}')",
    "CREATE AGGREGATE listed(text) (SFUNC = array_append, STYPE = text[], INITCOND = '{}')",
    "CREATE AGGREGATE rows_seen(*) (SFUNC = int8inc, STYPE = bigint, INITCOND = 0)",
];

fn sample() -> Db {
    let db = Db::memory().unwrap();
    run(&db, SETUP);
    db
}

#[test]
fn groups_and_states() {
    let db = sample();
    for (sql, want) in [
        ("SELECT total(n) FROM t", "29"),
        ("SELECT g, total(n), sum(n) FROM t GROUP BY g ORDER BY g", "1|15|15;2|14|14;3|NULL|NULL"),
        ("SELECT total(n), total0(n), loose(n), rows_seen(*) FROM t WHERE false", "NULL|0|NULL|0"),
        ("SELECT g, total0(n), rows_seen(*) FROM t GROUP BY g ORDER BY g", "1|15|3;2|14|2;3|0|1"),
        // nie STRICT: woła funkcję także z NULL-em, od pustego stanu
        ("SELECT loose(n ORDER BY id) FROM t WHERE g = 1", "116"),
        ("SELECT weighted(n, g) FROM t", "7.17"),
        ("SELECT weighted(n, g) FROM t WHERE false", "NULL"),
        ("SELECT listed(s ORDER BY s DESC NULLS LAST) FROM t", "{d,c,b,a,NULL,NULL}"),
        ("SELECT total(DISTINCT n), count(DISTINCT n) FROM t", "22|3"),
        // jak w PostgreSQL: przy DISTINCT wartości przychodzą posortowane
        ("SELECT listed(DISTINCT s) FROM (VALUES ('b'), ('a'), (NULL), ('b')) v(s)", "{a,b,NULL}"),
        ("SELECT listed(DISTINCT s ORDER BY s DESC) FROM (VALUES ('b'), ('a'), ('b')) v(s)", "{b,a}"),
        ("SELECT weighted(DISTINCT n, g) FROM t", "7.25"),
        ("SELECT total(n) FILTER (WHERE g = 2) FROM t", "14"),
        ("SELECT g FROM t GROUP BY g HAVING total(n) > 14 ORDER BY total(n)", "1"),
        ("SELECT g, total(n) FROM t GROUP BY ROLLUP (g) ORDER BY g", "1|15;2|14;3|NULL;NULL|29"),
        ("SELECT total(n) + total(n) * 2 FROM t", "87"),
        ("SELECT total(g + 1) FROM t", "16"),
        ("SELECT (SELECT total(n) FROM t u WHERE u.g = t.g) FROM t ORDER BY id LIMIT 1", "15"),
        ("SELECT total('5') FROM t", "30"),
        ("SELECT pg_typeof(weighted(1, 2)), pg_typeof(total(1))", "numeric|integer"),
    ] {
        assert_eq!(one(&db, sql), want, "{sql}");
    }
}

#[test]
fn windows() {
    let db = sample();
    for (sql, want) in [
        ("SELECT id, total(n) OVER (ORDER BY id) FROM t ORDER BY id", "1|10;2|10;3|15;4|22;5|29;6|29"),
        ("SELECT id, total(n) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t ORDER BY id", "1|10;2|10;3|5;4|12;5|14;6|7"),
        ("SELECT id, total(n) OVER (ORDER BY id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM t ORDER BY id", "1|29;2|19;3|19;4|14;5|7;6|NULL"),
        ("SELECT id, public.total(n) OVER w, rows_seen(*) OVER w FROM t WINDOW w AS (PARTITION BY g) ORDER BY id", "1|15|3;2|15|3;3|15|3;4|14|2;5|14|2;6|NULL|1"),
        ("SELECT id, total(n) FILTER (WHERE id > 1) OVER (ORDER BY id ROWS UNBOUNDED PRECEDING EXCLUDE CURRENT ROW) FROM t ORDER BY id", "1|NULL;2|NULL;3|NULL;4|5;5|12;6|19"),
        ("SELECT g, total(total(n)) OVER (ORDER BY g) FROM t GROUP BY g ORDER BY g", "1|15;2|29;3|29"),
    ] {
        assert_eq!(one(&db, sql), want, "{sql}");
    }
}

#[test]
fn functions_known_to_postgres_by_internal_names() {
    let db = sample();
    run(
        &db,
        &[
            "CREATE AGGREGATE a_sum(int) (SFUNC = int4pl, STYPE = int, INITCOND = '0')",
            "CREATE AGGREGATE a_sum(bigint) (SFUNC = pg_catalog.int8pl, STYPE = bigint)",
            "CREATE AGGREGATE a_sum4(int) (SFUNC = int4_sum, STYPE = bigint)",
            "CREATE AGGREGATE a_max(int) (SFUNC = int4larger, STYPE = int, SORTOP = >, PARALLEL = SAFE, COMBINEFUNC = int4larger)",
            "CREATE AGGREGATE a_mul(numeric) (SFUNC = numeric_mul, STYPE = numeric)",
            "CREATE AGGREGATE a_cat(text) (SFUNC = textcat, STYPE = text, INITCOND = '')",
            "CREATE AGGREGATE a_all(boolean) (SFUNC = booland_statefunc, STYPE = boolean)",
            "CREATE AGGREGATE a_json(jsonb) (SFUNC = 'jsonb_concat', STYPE = jsonb, INITCOND = '{}')",
            "CREATE AGGREGATE old_style (BASETYPE = int, SFUNC = int4pl, STYPE = int)",
            "CREATE AGGREGATE old_count (basetype = 'ANY', sfunc = int8inc, stype = int8, initcond = '0')",
            "CREATE AGGREGATE sizes(int) (SFUNC = array_append, STYPE = int[], FINALFUNC = cardinality)",
        ],
    );
    let all = "SELECT a_sum(n), a_sum(n::bigint), a_sum4(n), a_max(n), a_mul(n), a_cat(s ORDER BY id), a_all(n > 5), a_json(jsonb_build_object(id, n)), \
        old_style(n), old_count(*), sizes(n) FROM t";
    assert_eq!(one(&db, all), "29|29|29|10|2450|abdc|false|{\"1\": 10, \"2\": null, \"3\": 5, \"4\": 7, \"5\": 7, \"6\": null}|29|6|6");
}

#[test]
fn variadic_and_extra_arguments() {
    let db = sample();
    run(
        &db,
        &[
            "CREATE FUNCTION add_all(s int, VARIADIC v int[]) RETURNS int LANGUAGE sql AS 'SELECT s + (SELECT sum(x) FROM unnest(v) x)::int'",
            "CREATE AGGREGATE sum_all(VARIADIC int[]) (SFUNC = add_all, STYPE = int, INITCOND = '0')",
            "CREATE TYPE mood AS ENUM ('sad', 'ok')",
            "CREATE FUNCTION fin(s text[], x mood) RETURNS text LANGUAGE sql AS 'SELECT array_to_string(s, ''+'') || coalesce(x::text, ''!'')'",
            "CREATE FUNCTION step(s text[], x mood) RETURNS text[] LANGUAGE sql AS 'SELECT s || x::text'",
            "CREATE AGGREGATE moods(mood) (SFUNC = step, STYPE = text[], INITCOND = '{}', FINALFUNC = fin, FINALFUNC_EXTRA)",
        ],
    );
    assert_eq!(one(&db, "SELECT sum_all(g, g, 1), sum_all(id), sum_all(VARIADIC ARRAY[g, 2]) FROM t"), "26|21|22");
    assert_eq!(one(&db, "SELECT moods(m ORDER BY m) FROM (VALUES ('ok'::mood), ('sad')) v(m)"), "sad+ok!");
    // typ stoi w zapisanym wyrażeniu, więc zmiana jego nazwy musi je poprawić
    run(&db, &["ALTER TYPE mood RENAME TO humour"]);
    assert_eq!(one(&db, "SELECT moods('ok')"), "ok!");
    assert_eq!(fails(&db, "DROP TYPE humour"), "2BP01 cannot drop type humour because other objects depend on it");
    db.check_integrity().unwrap();
}

#[test]
fn wrong_definitions_and_calls() {
    let db = sample();
    run(&db, &["CREATE FUNCTION nothing(a int, b int) RETURNS void LANGUAGE sql AS ''", "CREATE FUNCTION plain(int) RETURNS int LANGUAGE sql AS 'SELECT $1'"]);
    for (sql, want) in [
        ("CREATE AGGREGATE x(int) (SFUNC = add)", "42P13 aggregate stype must be specified"),
        ("CREATE AGGREGATE x(int) (STYPE = int)", "42P13 aggregate sfunc must be specified"),
        ("CREATE AGGREGATE x (SFUNC = add, STYPE = int)", "42P13 aggregate input type must be specified"),
        ("CREATE AGGREGATE x(text) (SFUNC = add, STYPE = int)", "42883 function add(integer, text) does not exist"),
        ("CREATE AGGREGATE x(smallint) (SFUNC = add, STYPE = int)", "42804 function add(integer, integer) requires run-time type coercion"),
        ("CREATE AGGREGATE x(int) (SFUNC = nothing, STYPE = int)", "42804 return type of transition function nothing is not integer"),
        ("CREATE AGGREGATE x(int) (SFUNC = numeric_add, STYPE = int)", "42804 function numeric_add requires run-time type coercion"),
        ("CREATE AGGREGATE y(int) (SFUNC = int84pl, STYPE = bigint)", "42P13 must not omit initial value when transition function is strict and transition type is not compatible with input type"),
        ("CREATE AGGREGATE y(int) (SFUNC = add, STYPE = int, INITCOND = 'abc')", "22P02 invalid input syntax for type integer: \"abc\""),
        ("CREATE AGGREGATE y(int) (SFUNC = add, STYPE = int, FINALFUNC = missing)", "42883 function missing(integer) does not exist"),
        ("CREATE AGGREGATE y(int DEFAULT 1) (SFUNC = add, STYPE = int)", "42601 aggregates cannot have default arguments"),
        ("CREATE AGGREGATE y(OUT int) (SFUNC = add, STYPE = int)", "0A000 aggregates cannot have output arguments"),
        ("CREATE AGGREGATE y(int ORDER BY int) (SFUNC = add, STYPE = int)", "0A000 an ordered-set aggregate (ORDER BY in its arguments) is not supported yet"),
        ("CREATE AGGREGATE total(int) (SFUNC = add, STYPE = int)", "42723 function \"total\" already exists with same argument types"),
        ("CREATE AGGREGATE sum(int) (SFUNC = add, STYPE = int)", "0A000 cannot create function \"sum\": built-in functions cannot be overloaded yet"),
        ("CREATE OR REPLACE AGGREGATE plain(int) (SFUNC = add, STYPE = int)", "42809 cannot change routine kind of \"plain\""),
        ("CREATE OR REPLACE FUNCTION total(int) RETURNS int LANGUAGE sql AS 'SELECT 1'", "42809 cannot change routine kind of \"total\""),
        ("CREATE OR REPLACE AGGREGATE total(int) (SFUNC = add, STYPE = int, FINALFUNC = float8)", "42P13 cannot change return type of existing function"),
        ("CREATE AGGREGATE y(anyelement) (SFUNC = array_append, STYPE = anyarray)", "0A000 type \"anyelement\" is not supported yet"),
        ("SELECT '1'::macaddr", "0A000 type \"macaddr\" is not supported yet"),
        ("DROP FUNCTION total(int)", "42809 total(integer) is an aggregate function"),
        ("DROP AGGREGATE plain(int)", "42809 function plain(integer) is not an aggregate"),
        ("DROP AGGREGATE nope(int)", "42883 aggregate nope(integer) does not exist"),
        ("DROP AGGREGATE IF EXISTS nope(int), nope(*)", "ok"),
        ("SELECT id FROM t WHERE total(n) > 1", "42803 aggregate functions are not allowed here (WHERE, GROUP BY, values or inside another aggregate)"),
        ("SELECT total(total(n)) FROM t", "42803 aggregate functions are not allowed here (WHERE, GROUP BY, values or inside another aggregate)"),
        ("SELECT * FROM total(1)", "42803 aggregate functions are not allowed here (WHERE, GROUP BY, values or inside another aggregate)"),
        ("SELECT s, total(n) FROM t", "42803 "),
        ("SELECT rows_seen() FROM t", "42809 rows_seen(*) must be used to call a parameterless aggregate function"),
        ("SELECT unknown(*) FROM t", "42883 function unknown() does not exist"),
        ("SELECT unknown(DISTINCT n) FROM t", "42883 function unknown(integer) does not exist"),
        ("SELECT total(*) FROM t", "42883 function total() does not exist"),
        ("SELECT weighted(value => n, weight => g) FROM t", "0A000 aggregates cannot use named arguments"),
        ("SELECT plain(DISTINCT n) FROM t", "42809 plain is not an aggregate function"),
        ("SELECT plain(n) OVER () FROM t", "42809 OVER specified, but plain is not a window function nor an aggregate function"),
        ("SELECT total(DISTINCT n) OVER () FROM t", "0A000 DISTINCT is not implemented for window functions"),
        ("SELECT total(DISTINCT n ORDER BY id) FROM t", "42P10 in an aggregate with DISTINCT, ORDER BY expressions must appear in argument list"),
        ("CALL total(1)", "42809 total(integer) is not a procedure"),
    ] {
        let got = fails(&db, sql);
        assert!(got.starts_with(want), "{sql}: {got}, expected {want}");
    }
}

#[test]
fn dependencies_and_names() {
    let db = sample();
    run(&db, &["CREATE VIEW v AS SELECT g, total(n) AS x FROM t GROUP BY g", "COMMENT ON AGGREGATE total(int) IS 'sum'", "COMMENT ON AGGREGATE rows_seen(*) IS 'rows'"]);
    assert_eq!(fails(&db, "DROP AGGREGATE total(int)"), "2BP01 cannot drop function total(integer) because other objects depend on it");
    assert_eq!(fails(&db, "DROP FUNCTION divide"), "2BP01 cannot drop function divide(numeric[]) because other objects depend on it");
    // funkcja kroku i sam agregat w innych schematach
    run(&db, &["CREATE SCHEMA lib", "ALTER FUNCTION add(int, int) SET SCHEMA lib", "ALTER AGGREGATE total(int) SET SCHEMA lib", "ALTER AGGREGATE total0(int) OWNER TO CURRENT_USER"]);
    assert_eq!(one(&db, "SELECT x FROM v ORDER BY g"), "15;14;NULL");
    assert_eq!(one(&db, "SELECT lib.total(n), total0(n), lib.total(DISTINCT n) FROM t"), "29|29|22");
    run(&db, &["ALTER SCHEMA lib RENAME TO tools"]);
    assert_eq!(one(&db, "SELECT tools.total(n), total0(n) FROM t"), "29|29");
    // funkcja o tej samej nazwie w `public` nie przejmuje kroku
    run(&db, &["CREATE FUNCTION add(a int, b int) RETURNS int LANGUAGE sql AS 'SELECT 0'"]);
    assert_eq!(one(&db, "SELECT tools.total(n), total0(n) FROM t"), "29|29");
    assert_eq!(
        one(&db, "SELECT routine_schema, replace(p.oid::regprocedure::text, 'tools.', ''), routine_type, data_type, external_language FROM information_schema.routines \
              JOIN pg_proc p ON specific_name = nameconcatoid(proname, p.oid) WHERE routine_type IS NULL ORDER BY 1, 2"),
        "public|listed(text)|NULL|ARRAY|INTERNAL;public|loose(integer)|NULL|integer|INTERNAL;public|rows_seen()|NULL|bigint|INTERNAL;\
         public|total0(integer)|NULL|integer|INTERNAL;public|weighted(integer,integer)|NULL|numeric|INTERNAL;tools|total(integer)|NULL|integer|INTERNAL"
    );
    db.check_integrity().unwrap();
    run(&db, &["DROP FUNCTION tools.add CASCADE"]);
    assert_eq!(one(&db, "SELECT count(*) FROM information_schema.routines WHERE routine_name IN ('total', 'total0')"), "0");
    assert_eq!(fails(&db, "SELECT * FROM v"), "42P01 relation \"v\" does not exist");
    run(&db, &["DROP AGGREGATE rows_seen(*), listed(text)", "CREATE OR REPLACE AGGREGATE loose(int) (SFUNC = add_loose, STYPE = int, INITCOND = 5)"]);
    assert_eq!(one(&db, "SELECT loose(n) FROM t WHERE false"), "5");
    db.check_integrity().unwrap();
}

#[test]
fn renaming() {
    let db = sample();
    run(&db, &[
        "CREATE VIEW v AS SELECT total(n) FROM t",
        "CREATE VIEW w AS SELECT g, total(n) OVER (ORDER BY g), total(n) OVER ()::text AS s FROM t",
        "ALTER FUNCTION add(int, int) RENAME TO plus",
        "ALTER AGGREGATE total(int) RENAME TO \"Suma\"",
    ]);
    assert_eq!(one(&db, "SELECT total FROM v"), "29");
    assert_eq!(one(&db, "SELECT max(total), min(s) FROM w"), "29|29");
    assert_eq!(one(&db, "SELECT \"Suma\"(n) FROM t"), "29");
    assert_eq!(fails(&db, "SELECT total(n) FROM t"), "42883 function total(integer) does not exist or is not supported");
    assert_eq!(fails(&db, "ALTER AGGREGATE \"Suma\"(int) RENAME TO total0"), "42723 function total0(integer) already exists in schema \"public\"");
    assert_eq!(fails(&db, "ALTER AGGREGATE plus(int, int) RENAME TO x"), "42809 function plus(integer, integer) is not an aggregate");
    assert_eq!(fails(&db, "ALTER AGGREGATE \"Suma\"(int) RENAME TO sum"), "0A000 cannot rename function Suma(integer) to \"sum\": built-in functions cannot be overloaded yet");
    db.check_integrity().unwrap();
}

/// Wartość domyślna parametru ma własny tekst; jej pozycje nie mogą się pomylić z tekstem widoku.
#[test]
fn parameter_default_inside_a_view() {
    let db = sample();
    run(
        &db,
        &[
            "CREATE SCHEMA lib",
            "CREATE FUNCTION three() RETURNS int LANGUAGE sql AS 'SELECT 3'",
            "CREATE FUNCTION plus(a int, b int DEFAULT three()) RETURNS int LANGUAGE sql AS 'SELECT a + b'",
            "CREATE VIEW p AS SELECT plus(id) AS x, three() AS y FROM t WHERE id = 1",
            "ALTER FUNCTION three() SET SCHEMA lib",
        ],
    );
    assert_eq!(one(&db, "SELECT * FROM p"), "4|3");
    run(&db, &["ALTER SCHEMA lib RENAME TO a_much_longer_name"]);
    assert_eq!(one(&db, "SELECT * FROM p"), "4|3");
    db.check_integrity().unwrap();
}

/// Krok, który zapisuje, idzie przez pisarza, a zapytanie widzi stan sprzed siebie.
#[test]
fn step_that_writes() {
    let db = sample();
    run(
        &db,
        &[
            "CREATE TABLE log (n int)",
            "CREATE FUNCTION noted(a int, b int) RETURNS int LANGUAGE plpgsql AS 'BEGIN INSERT INTO log VALUES (b); RETURN coalesce(a, 0) + coalesce(b, 0); END'",
            "CREATE AGGREGATE audited(int) (SFUNC = noted, STYPE = int)",
        ],
    );
    assert_eq!(one(&db, "SELECT audited(n) FROM t"), "29");
    assert_eq!(one(&db, "SELECT count(*), count(n) FROM log"), "6|4");
    assert_eq!(fails(&db, "SELECT audited(1 / (n - 7)) FROM t"), "22012 division by zero");
    assert_eq!(one(&db, "SELECT count(*) FROM log"), "6");
    run(&db, &["UPDATE t SET n = (SELECT audited(u.n) FROM t u WHERE u.g = t.g)"]);
    assert_eq!(one(&db, "SELECT id, n FROM t ORDER BY id"), "1|15;2|15;3|15;4|14;5|14;6|0");
}

#[test]
fn collations_and_user_types() {
    let db = Db::memory().unwrap();
    run(
        &db,
        &[
            "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
            "CREATE TABLE w (s text COLLATE ci)",
            "INSERT INTO w VALUES ('b'), ('A'), ('a'), ('B')",
            "CREATE AGGREGATE top(text) (SFUNC = text_larger, STYPE = text)",
            "CREATE AGGREGATE names(text) (SFUNC = array_append, STYPE = text[], INITCOND = '{}')",
            "CREATE TYPE span AS (low int, high int)",
            "CREATE FUNCTION widen(s span, n int) RETURNS span LANGUAGE sql AS 'SELECT ROW(least((s).low, n), greatest((s).high, n))::span'",
            "CREATE AGGREGATE span_of(int) (SFUNC = widen, STYPE = span)",
            "CREATE DOMAIN small AS int CHECK (VALUE < 100)",
            "CREATE FUNCTION add_small(s small, n int) RETURNS small LANGUAGE sql AS 'SELECT s + n'",
            "CREATE AGGREGATE sum_small(int) (SFUNC = add_small, STYPE = small, INITCOND = '1')",
        ],
    );
    assert_eq!(one(&db, "SELECT cardinality(names(DISTINCT s)), upper(top(s)) FROM w"), "2|B");
    assert_eq!(one(&db, "SELECT span_of(x), (span_of(x)).high FROM generate_series(3, 9) x"), "(3,9)|9");
    assert_eq!(one(&db, "SELECT sum_small(x) FROM generate_series(1, 5) x"), "16");
    assert!(fails(&db, "SELECT sum_small(x) FROM generate_series(1, 50) x").starts_with("23514"));
    assert_eq!(fails(&db, "CREATE AGGREGATE bad(int) (SFUNC = add_small, STYPE = small, INITCOND = '500')").split(' ').next(), Some("23514"));
    assert_eq!(fails(&db, "DROP TYPE span"), "2BP01 cannot drop type span because other objects depend on it");
    run(&db, &["DROP DOMAIN small CASCADE"]);
    assert!(fails(&db, "SELECT sum_small(1)").starts_with("42883"));
    db.check_integrity().unwrap();
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Własny odpowiednik wbudowanego agregatu daje to samo w każdym rodzaju zapytania.
#[test]
fn same_as_built_in() {
    let db = Db::memory().unwrap();
    run(
        &db,
        &[
            "CREATE TABLE r (id int PRIMARY KEY, g int, n int, s text)",
            "CREATE AGGREGATE my_sum(int) (SFUNC = int4_sum, STYPE = bigint)",
            "CREATE AGGREGATE my_max(int) (SFUNC = int4larger, STYPE = int)",
            "CREATE AGGREGATE my_array(text) (SFUNC = array_append, STYPE = text[])",
            "CREATE AGGREGATE my_count(*) (SFUNC = int8inc, STYPE = bigint, INITCOND = '0')",
            "CREATE FUNCTION joined(s text, v text, d text) RETURNS text LANGUAGE sql AS 'SELECT CASE WHEN v IS NULL THEN s WHEN s IS NULL THEN v ELSE s || d || v END'",
            "CREATE AGGREGATE my_join(text, text) (SFUNC = joined, STYPE = text)",
        ],
    );
    let mut rng = Rng(setting("JADEITE_AGGREGATE_SEED", 2424));
    for i in 0..60 {
        let n = if rng.below(4) == 0 { "NULL".into() } else { rng.below(9).to_string() };
        let s = if rng.below(4) == 0 { "NULL".into() } else { format!("'{}'", ["a", "b", "c", "d"][rng.below(4) as usize]) };
        run(&db, &[&format!("INSERT INTO r VALUES ({i}, {}, {n}, {s})", rng.below(5))]);
    }
    let pairs = [("my_sum(@n)", "sum(@n)"), ("my_max(@n)", "max(@n)"), ("my_array(@s)", "array_agg(@s)"), ("my_count(*)", "count(*)"), ("my_join(@s, '-')", "string_agg(@s, '-')")];
    for round in 0..setting("JADEITE_AGGREGATE_ROUNDS", 400) {
        let (mine, built) = pairs[rng.below(pairs.len() as u64) as usize];
        let windowed = rng.below(2) == 0;
        let distinct = !windowed && !mine.contains('*') && rng.below(3) == 0;
        let prefix = if distinct { "DISTINCT " } else { "" };
        let order = match (windowed || mine.contains('*'), distinct) {
            (true, _) => "",
            (_, true) => ["", " ORDER BY @k DESC"][rng.below(2) as usize],
            _ => " ORDER BY n NULLS FIRST, id",
        };
        let filter = ["", " FILTER (WHERE id % 3 <> 0)"][rng.below(2) as usize];
        let tail = if windowed {
            let frame = ["", " ROWS BETWEEN 2 PRECEDING AND 1 FOLLOWING", " ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING", " GROUPS 1 PRECEDING EXCLUDE CURRENT ROW"][rng.below(4) as usize];
            format!(" OVER (PARTITION BY g ORDER BY id{frame})")
        } else {
            String::new()
        };
        let end = if windowed { " ORDER BY id" } else { [" GROUP BY g ORDER BY g", "", " GROUP BY GROUPING SETS ((g), ()) ORDER BY g"][rng.below(3) as usize] };
        let cond = ["", " WHERE id < 20", " WHERE false"][rng.below(3) as usize];
        let sql = |call: &str| {
            let k = if call.contains("@n") { "n" } else { "s" };
            let call = call.replace(")", &format!("{order})")).replace("@k", k).replace("(@", &format!("({prefix}@")).replace('@', "");
            format!("SELECT {call}{filter}{tail} FROM r{cond}{end}")
        };
        assert_eq!(rows(&db, &sql(mine)), rows(&db, &sql(built)), "round {round}: {} / {}", sql(mine), sql(built));
    }
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format28_aggregates.jdt")
}

#[test]
#[ignore = "writes tests/data/format28_aggregates.jdt"]
fn write_format28_aggregates() {
    let path = fixture();
    assert!(!path.exists(), "remove the old file first");
    let db = Db::open(&path).unwrap();
    run(&db, SETUP);
    run(&db, &["COMMENT ON AGGREGATE total(int) IS 'sum'", "CREATE VIEW v AS SELECT g, total(n) AS x, weighted(n, g) AS w FROM t GROUP BY g"]);
    db.close().unwrap();
}

#[test]
fn format28_aggregates_open() {
    let path = std::env::temp_dir().join(format!("jadeite-aggregates-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(one(&db, "SELECT * FROM v ORDER BY g"), "1|15|7.50;2|14|7.00;3|NULL|NULL");
    assert_eq!(one(&db, "SELECT listed(s), rows_seen(*), total0(n), loose(n ORDER BY id) FROM t WHERE g = 1"), "{a,b,NULL}|3|15|116");
    db.close().unwrap();
    for end in ["", "-wal"] {
        let _ = std::fs::remove_file(format!("{}{end}", path.display()));
    }
}
