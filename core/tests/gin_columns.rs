//! Indeks GIN na kilku kolumnach i na zwykłych typach (0.12.0, 24g). Losowy test: `JADEITE_GIN_ROUNDS` i `JADEITE_GIN_SEED`.

use jadeite::{Db, Error, IndexMethod, Value};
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

fn code(db: &Db, sql: &str) -> String {
    match db.execute(sql, &[]) {
        Ok(_) => "ok".into(),
        Err(Error::Sql(e)) => e.code.to_string(),
        Err(e) => panic!("{sql}: {e}"),
    }
}

fn uses(db: &Db, sql: &str, index: &str) -> bool {
    rows(db, &format!("EXPLAIN {sql}")).join("\n").contains(&format!("Bitmap Index Scan using {index} "))
}

const SHOP: &[&str] = &[
    "CREATE EXTENSION IF NOT EXISTS btree_gin",
    "CREATE TYPE state AS ENUM ('new', 'paid', 'sent')",
    "CREATE TABLE item (id int PRIMARY KEY, shop int, name text, tags text[], data jsonb, st state, at timestamptz)",
    "INSERT INTO item SELECT g, g % 50, 'item ' || g, ARRAY['t' || g % 40, 'u' || g % 3], jsonb_build_object('k', g % 25), \
        (ARRAY['new', 'paid', 'sent'])[g % 3 + 1]::state, timestamptz '2026-01-01 00:00+00' + g * interval '1 hour' FROM generate_series(1, 4000) g",
    "CREATE INDEX item_all ON item USING gin (shop, tags, data jsonb_path_ops, name, st, at)",
];

#[test]
fn conditions_on_any_column_use_the_index() {
    let db = Db::memory().unwrap();
    run(&db, SHOP);
    for (cond, want) in [
        ("shop = 7", "80"),
        ("tags @> '{t7}'", "100"),
        ("shop = 7 AND tags @> '{t7}'", "20"),
        ("shop = 7 AND tags && '{t7,t17}' AND data @> '{\"k\": 7}'", "40"),
        ("name = 'item 12'", "1"),
        ("name LIKE 'item 123%'", "11"),
        ("name BETWEEN 'item 1000' AND 'item 1002'", "3"),
        ("name >= 'item 998'", "2"),
        ("shop IN (3, 4, NULL)", "160"),
        ("at < '2026-01-01 05:00+00'", "4"),
        ("at > '2026-06-16 10:00+00' AND shop < 0", "0"),
        ("shop = NULL", "0"),
        // OR, gdy każda gałąź ma z czego skorzystać, także z innych kolumn
        ("shop = 7 OR tags @> '{t8}'", "180"),
        ("(shop = 7 AND st = 'new') OR name = 'item 12' OR data @> '{\"k\": 7}' AND shop = 32", "108"),
        ("tags @> '{t7}' OR tags @> '{t8}' OR tags <@ '{}'", "200"),
    ] {
        let sql = format!("SELECT count(*) FROM item WHERE {cond}");
        assert!(uses(&db, &sql, "item_all"), "{cond}: {:?}", rows(&db, &format!("EXPLAIN {sql}")));
        assert_eq!(rows(&db, &sql), [want], "{cond}");
    }
    for cond in ["shop = 7 OR id = 3", "shop <> 7", "NOT shop = 7", "st > 'new' AND st < 'sent'", "shop + 1 = 8", "tags IS NULL", "name LIKE '%5'"] {
        assert!(!uses(&db, &format!("SELECT count(*) FROM item WHERE {cond}"), "item_all"), "{cond}");
    }
    let IndexMethod::Gin { opclass } = &db.indexes().unwrap()[1].method else { panic!() };
    assert_eq!(opclass, "int4_ops, array_ops, jsonb_path_ops, text_ops, enum_ops, timestamptz_ops");
}

/// Etykieta dodana w środku zmienia kolejność etykiet, ale nie wpisy indeksu.
#[test]
fn enum_labels_and_schema_changes() {
    let db = Db::memory().unwrap();
    run(&db, SHOP);
    run(&db, &["ALTER TYPE state ADD VALUE 'packed' BEFORE 'paid'", "UPDATE item SET st = 'packed' WHERE id <= 3", "ALTER TYPE state RENAME VALUE 'packed' TO 'boxed'"]);
    db.check_integrity().unwrap();
    let sql = "SELECT id FROM item WHERE st = 'boxed' ORDER BY id";
    assert!(uses(&db, sql, "item_all"));
    assert_eq!(rows(&db, sql), ["1", "2", "3"]);
    run(&db, &["ALTER TABLE item ALTER COLUMN shop TYPE bigint", "ALTER TABLE item RENAME COLUMN shop TO store", "REINDEX INDEX item_all", "VACUUM"]);
    db.check_integrity().unwrap();
    assert_eq!(rows(&db, "SELECT count(*) FROM item WHERE store = 7 AND tags @> '{t7}'"), ["20"]);
    assert_eq!(code(&db, "ALTER TABLE item ALTER COLUMN name TYPE jsonb USING to_jsonb(name)"), "42704");
    assert_eq!(code(&db, "ALTER TABLE item ALTER COLUMN data TYPE text"), "42804");
    run(&db, &["CREATE TABLE copy (LIKE item INCLUDING ALL)", "INSERT INTO copy SELECT * FROM item WHERE id < 100"]);
    db.check_integrity().unwrap();
    assert_eq!(rows(&db, "SELECT id FROM copy WHERE store = 7 AND st = 'sent'"), rows(&db, "SELECT id FROM item WHERE store = 7 AND st = 'sent' AND id < 100"));
    run(&db, &["ALTER TABLE item DROP COLUMN tags"]);
    assert_eq!(db.indexes().unwrap().iter().filter(|i| i.table == "item").count(), 1);
    db.check_integrity().unwrap();
}

#[test]
fn definition_errors() {
    let db = Db::memory().unwrap();
    run(&db, &["CREATE TYPE pair AS (a int, b int)", "CREATE TABLE t (id int PRIMARY KEY, a int, s text, v varchar(5), tags int[], p pair, r int4range, n inet)"]);
    let many = (0..33).map(|i| format!("(a + {i})")).collect::<Vec<_>>().join(", ");
    for (parts, want) in [
        ("a int4_ops, tags array_ops, s text_ops, v text_ops, n inet_ops", "ok"),
        ("lower(s), tags", "ok"),
        ("a, a, tags", "ok"),
        ("v varchar_ops, s COLLATE \"en-x-icu\"", "ok"),
        ("a int8_ops", "42804"),
        ("a, tags int4_ops", "42804"),
        ("a gin_trgm_ops", "42704"),
        ("a, p", "42704"),
        ("r", "42704"),
        ("a DESC, tags", "0A000"),
        ("a, tags COLLATE \"C\"", "42804"),
        (many.as_str(), "54011"),
    ] {
        assert_eq!(code(&db, &format!("CREATE INDEX ON t USING gin ({parts})")), want, "{parts}");
    }
    assert_eq!(code(&db, "CREATE UNIQUE INDEX ON t USING gin (a, tags)"), "0A000");
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len() as u64) as usize]
    }
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Wartości każdej kolumny: krótkie, puste, NULL-e, z bajtem zero i dłuższe niż zapamiętany początek termu.
fn value(r: &mut Rng, column: &str) -> String {
    let long = "x".repeat(199);
    let list: Vec<String> = match column {
        "n" => ["0", "1", "-1", "300", "-70000", "2147483647", "5"].map(String::from).into(),
        "s" => vec!["''".into(), "'a'".into(), "'ab'".into(), "'B'".into(), "'ż'".into(), format!("'{long}a'"), format!("'{long}ab'"), format!("'{long}b'")],
        "b" => ["'\\x'", "'\\x00'", "'\\x0000'", "'\\x00ff'", "'\\x01'", "'\\xff'"].map(String::from).into(),
        "d" => ["0", "1.50", "1.5", "-3", "1e20", "0.001"].map(String::from).into(),
        "c" => ["'a'", "'A'", "'b'", "'ab'", "'Ż'"].map(String::from).into(),
        "t" => ["'{}'", "'{1}'", "'{1,2}'", "'{NULL}'", "'{2,NULL,3}'"].map(String::from).into(),
        _ => ["'{}'", "'{\"a\": 1}'", "'[1, \"a\"]'", "'{\"a\": {\"b\": null}}'", "'\"a\"'"].map(String::from).into(),
    };
    if r.below(8) == 0 { "NULL".into() } else { list[r.below(list.len() as u64) as usize].clone() }
}

fn condition(r: &mut Rng, depth: u32) -> String {
    if depth > 0 && r.below(3) == 0 {
        let op = r.pick(&["AND", "OR"]);
        return format!("({} {op} {})", condition(r, depth - 1), condition(r, depth - 1));
    }
    let c = r.pick(&["n", "s", "b", "d", "c", "t", "j"]);
    let (v, w) = (value(r, c), value(r, c));
    match c {
        "t" => format!("t {} {v}", r.pick(&["@>", "<@", "&&", "="])),
        "j" => format!("j {} {v}", r.pick(&["@>", "="])),
        c => match r.below(6) {
            0 | 1 => format!("{c} = {v}"),
            2 => format!("{c} IN ({v}, {w})"),
            3 => format!("{c} BETWEEN {v} AND {w}"),
            4 if c == "s" => format!("s LIKE '{}%'", r.pick(&["", "a", "x", "ż"])),
            _ => format!("{c} {} {v}", r.pick(&["<", "<=", ">", ">=", "<>"])),
        },
    }
}

/// Te same losowe zmiany i zapytania na tabeli z indeksami i bez nich: wyniki równe, a indeksy zgodne z wierszami.
#[test]
fn random_queries_match_a_plain_table() {
    let db = Db::memory().unwrap();
    let columns = "id int PRIMARY KEY, n int, s text, b bytea, d numeric, c text COLLATE nocase, t int[], j jsonb";
    run(&db, &[
        "CREATE COLLATION nocase (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
        &format!("CREATE TABLE a ({columns})"),
        &format!("CREATE TABLE b ({columns})"),
        "CREATE INDEX i1 ON b USING gin (n, s, b, d, c, t, j)",
        "CREATE INDEX i2 ON b USING gin (s)",
        "CREATE INDEX i3 ON b USING gin (j jsonb_path_ops, n) WHERE n > 0",
        "CREATE INDEX i4 ON b USING gin (c)",
    ]);
    let r = &mut Rng(env("JADEITE_GIN_SEED", 0x6111));
    let mut by_index = 0;
    for round in 0..env("JADEITE_GIN_ROUNDS", 1500) {
        let id = r.below(120);
        let values: Vec<String> = ["n", "s", "b", "d", "c", "t", "j"].iter().map(|c| value(r, c)).collect();
        let change = match r.below(4) {
            0..=2 => format!("INSERT INTO {{t}} VALUES ({id}, {}) ON CONFLICT (id) DO UPDATE SET (n, s, b, d, c, t, j) = (excluded.n, excluded.s, excluded.b, excluded.d, excluded.c, excluded.t, excluded.j)", values.join(", ")),
            _ => format!("DELETE FROM {{t}} WHERE id = {id}"),
        };
        for t in ["a", "b"] {
            assert_eq!(code(&db, &change.replace("{t}", t)), "ok", "{change}");
        }
        let query = format!("SELECT id FROM {{t}} WHERE {} ORDER BY id", condition(r, 2));
        assert_eq!(rows(&db, &query.replace("{t}", "a")), rows(&db, &query.replace("{t}", "b")), "{query}");
        by_index += u64::from(rows(&db, &format!("EXPLAIN {}", query.replace("{t}", "b"))).join("").contains("Bitmap Index Scan"));
        if round % 300 == 0 {
            db.check_integrity().unwrap();
        }
    }
    db.check_integrity().unwrap();
    assert!(by_index > 100, "{by_index}");
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format28_gin.jdt")
}

#[test]
#[ignore = "tworzy plik wzorcowy"]
fn write_format28_gin() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    run(&db, &[
        "CREATE TYPE mood AS ENUM ('ok', 'sad')",
        "CREATE TABLE t (id int PRIMARY KEY, a int, s text, m mood, tags int[], z timetz)",
        "INSERT INTO t VALUES (1, -5, 'abc', 'ok', '{1,2}', '10:00+02'), (2, 70000, 'abd', 'sad', '{}', '08:00+00'), (3, NULL, NULL, NULL, '{2}', NULL)",
        "INSERT INTO t SELECT g, g, 'x' || g, 'ok', ARRAY[g], '00:00+00' FROM generate_series(10, 300) g",
        "CREATE INDEX t_all ON t USING gin (a, s, m, tags, z)",
        "CREATE INDEX t_s ON t USING gin (s)",
    ]);
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format28_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-gin-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    for _ in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        for (cond, want) in [("a = -5", "1"), ("a > 60000", "2"), ("s LIKE 'ab%' AND m = 'sad'", "2"), ("tags @> '{2}' AND a IS NULL", "3"), ("z = '10:00+02'", "1")] {
            let sql = format!("SELECT id FROM t WHERE {cond}");
            assert!(uses(&db, &sql, "t_all") || uses(&db, &sql, "t_s"), "{cond}");
            assert_eq!(rows(&db, &sql), [want], "{cond}");
        }
        run(&db, &["UPDATE t SET tags = tags || 7 WHERE id < 4"]);
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    for p in [path.clone(), PathBuf::from(format!("{}-wal", path.display()))] {
        let _ = std::fs::remove_file(p);
    }
}

/// Warunki z AND o bardzo różnej częstości: krótkie listy są czytane od razu, długie szacowane albo pomijane. Wynik nie może od tego zależeć.
#[test]
fn rare_and_common_words_together() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id int PRIMARY KEY, tags text[])", &[]).unwrap();
    // słowo `wN` ma co N-ty wiersz: od wszystkich 6000 do jednego; listy po 255, 256 i 257 wierszy leżą na granicy
    let steps = [1, 2, 7, 23, 60, 600, 6000];
    let words: Vec<String> = steps.iter().map(|n| format!("CASE WHEN g % {n} = 0 THEN 'w{n}' END")).collect();
    db.execute(
        &format!(
            "INSERT INTO t SELECT g, ARRAY[{}, CASE WHEN g <= 255 THEN 'a' END, CASE WHEN g <= 256 THEN 'b' END, CASE WHEN g <= 257 THEN 'c' END] \
             FROM generate_series(1, 6000) g",
            words.join(", ")
        ),
        &[],
    )
    .unwrap();
    db.execute("CREATE TABLE plain AS SELECT * FROM t", &[]).unwrap();
    db.execute("CREATE INDEX ON t USING gin (tags)", &[]).unwrap();
    let mut names: Vec<String> = steps.iter().map(|n| format!("w{n}")).collect();
    names.extend(["a", "b", "c", "none"].map(String::from));
    let ids = |table: &str, condition: &str| -> Vec<String> {
        let sql = format!("SELECT id FROM {table} WHERE {condition} ORDER BY id");
        db.query(&sql, &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect()
    };
    for x in &names {
        for y in &names {
            for z in &names {
                let condition = format!("tags @> ARRAY['{x}', '{y}'] AND tags && ARRAY['{z}', 'w600']");
                assert_eq!(ids("t", &condition), ids("plain", &condition), "{condition}");
            }
        }
    }
    db.check_integrity().unwrap();
}
