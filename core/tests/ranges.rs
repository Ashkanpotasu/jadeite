//! Zakresy i wielozakresy (0.12.0, 24c): `int4range`, `daterange`, `tstzrange`..., `int4multirange`...

use jadeite::{Db, Error, Value};
use std::path::PathBuf;

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    run(&db, setup);
    db
}

fn run(db: &Db, list: &[&str]) {
    for sql in list {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

fn text(v: &Value) -> String {
    if v.is_null() { "NULL".into() } else { v.to_string() }
}

fn try_rows(db: &Db, sql: &str) -> Result<Vec<String>, Error> {
    let reads = ["SELECT", "WITH", "EXPLAIN"].iter().any(|w| sql.starts_with(w)) || sql.contains(" RETURNING ");
    if !reads {
        return db.execute(sql, &[]).map(|n| vec![n.to_string()]);
    }
    let rows = db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>())?;
    Ok(rows.iter().map(|r| r.values().iter().map(text).collect::<Vec<_>>().join("|")).collect())
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    try_rows(db, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// Kod, treść i szczegóły błędu.
fn error(db: &Db, sql: &str) -> String {
    match try_rows(db, sql) {
        Err(Error::Sql(e)) => format!("{} {}{}", e.code, e.message, e.detail.iter().map(|s| format!(" / {s}")).collect::<String>()),
        other => panic!("expected an SQL error for {sql}, got {other:?}"),
    }
}
#[test]
fn columns_hold_ranges() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, r int4range, d daterange, n numrange, m int4multirange, rs int4range[])",
        "INSERT INTO t VALUES (1, '[1,5]', '[2026-01-01,2026-01-31]', '(1.5,2.50]', '{[1,3),[7,9)}', ARRAY[int4range(1,2)]), (2, 'empty', NULL, '(,3)', '{}', '{}'),
            (3, '(,4)', '[2026-01-10,)', NULL, NULL, NULL), (4, '[1,3)', 'empty', 'empty', '{(,1)}', NULL)",
        "CREATE INDEX i ON t (r)",
        "CREATE INDEX i2 ON t (lower(r))",
        "CREATE INDEX i3 ON t USING gin (rs)",
    ]);
    assert_eq!(rows(&db, "SELECT * FROM t ORDER BY r"), [
        "2|empty|NULL|(,3)|{}|{}",
        "3|(,4)|[2026-01-10,)|NULL|NULL|NULL",
        "4|[1,3)|empty|empty|{(,1)}|NULL",
        "1|[1,6)|[2026-01-01,2026-02-01)|(1.5,2.50]|{[1,3),[7,9)}|{\"[1,2)\"}",
    ]);
    assert!(rows(&db, "EXPLAIN SELECT id FROM t WHERE r = '[1,5]'")[0].contains("using i "));
    assert_eq!(rows(&db, "SELECT id FROM t WHERE r = '[1,5]'"), ["1"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE d @> date '2026-01-15'"), ["1", "3"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE rs @> ARRAY[int4range(1, 2)]"), ["1"]);
    assert_eq!(rows(&db, "SELECT unnest(m) FROM t WHERE id = 1"), ["[1,3)", "[7,9)"]);
    run(&db, &["UPDATE t SET r = r * '[2,100)', n = n + '[2.5,3)' WHERE id = 1"]);
    assert_eq!(rows(&db, "SELECT r, n FROM t WHERE id = 1"), ["[2,6)|(1.5,3)"]);
    assert_eq!(error(&db, "INSERT INTO t (id, r) VALUES (5, 7)"), "42804 column \"r\" is of type int4range but expression is of type integer");
    assert_eq!(error(&db, "INSERT INTO t (id, r) VALUES (5, int8range(1, 2))"), "42804 column \"r\" is of type int4range but expression is of type int8range");
    assert_eq!(error(&db, "INSERT INTO t (id, r) VALUES (5, '[3,1]')"), "22000 range lower bound must be less than or equal to range upper bound");
    assert_eq!(rows(&db, "SELECT column_name, data_type, udt_name FROM information_schema.columns WHERE table_name = 't' AND ordinal_position IN (3, 5, 6) ORDER BY 1"), [
        "d|daterange|daterange",
        "m|int4multirange|int4multirange",
        "rs|ARRAY|_int4range",
    ]);
    db.check_integrity().unwrap();
}

#[test]
fn ranges_as_keys() {
    let db = db(&["CREATE TABLE p (r numrange PRIMARY KEY, x int)", "INSERT INTO p VALUES ('[1.0,5]', 1), ('(1,5]', 2), ('empty', 3), ('(,)', 4), ('[1,)', 5)"]);
    assert_eq!(rows(&db, "SELECT * FROM p"), ["empty|3", "(,)|4", "[1.0,5]|1", "[1,)|5", "(1,5]|2"]);
    assert_eq!(rows(&db, "SELECT x FROM p WHERE r = '[1,5.00]'"), ["1"]);
    assert_eq!(rows(&db, "SELECT x FROM p WHERE r > '[1,5]'"), ["5", "2"]);
    assert_eq!(error(&db, "INSERT INTO p VALUES ('[1,5.0]')"), "23505 duplicate key value violates unique constraint \"p_pkey\" / Key (r)=([1,5.0]) already exists.");
    run(&db, &["CREATE TABLE c (r numrange REFERENCES p ON UPDATE CASCADE)", "INSERT INTO c VALUES ('[1,5]')", "UPDATE p SET r = '[2,5]' WHERE x = 1"]);
    assert_eq!(rows(&db, "SELECT * FROM c"), ["[2,5]"]);
    run(&db, &["CREATE TABLE u (m datemultirange UNIQUE)", "INSERT INTO u VALUES ('{[2026-01-01,2026-01-03],[2026-01-04,2026-01-05]}'), (NULL), (NULL), ('{}')"]);
    assert!(error(&db, "INSERT INTO u VALUES ('{[2026-01-01,2026-01-05]}')").starts_with("23505"));
    db.check_integrity().unwrap();
}

#[test]
fn ranges_in_expressions_that_are_stored() {
    let db = db(&[
        "CREATE DOMAIN filled AS int4range CHECK (NOT isempty(VALUE))",
        "CREATE TYPE plan AS (days daterange, n int)",
        "CREATE TABLE g (id int PRIMARY KEY, r filled DEFAULT '[1,3]', len int GENERATED ALWAYS AS (upper(r) - lower(r)) STORED, p plan, CHECK (r <@ '[0,100)'::int4range))",
        "INSERT INTO g (id, p) VALUES (1, ROW('[2026-01-01,2026-01-02]', 3))",
        "CREATE VIEW v AS SELECT id, r * '[2,9)' AS c, (p).days FROM g",
        "CREATE FUNCTION len(r int4range) RETURNS int LANGUAGE sql AS 'SELECT upper(r) - lower(r)'",
        "CREATE FUNCTION grow() RETURNS int4range LANGUAGE plpgsql AS 'DECLARE r int4range := ''[1,2]''; BEGIN r := r + int4range(3, 9); IF r @> 8 THEN RETURN r; END IF; RETURN NULL; END'",
    ]);
    assert_eq!(rows(&db, "SELECT * FROM g"), ["1|[1,4)|3|(\"[2026-01-01,2026-01-03)\",3)"]);
    assert_eq!(rows(&db, "SELECT * FROM v"), ["1|[2,4)|[2026-01-01,2026-01-03)"]);
    assert_eq!(rows(&db, "SELECT len('[1,4)'), len(grow())"), ["3|8"]);
    assert!(error(&db, "INSERT INTO g (id, r) VALUES (2, 'empty')").starts_with("23514 value for domain filled"));
    assert!(error(&db, "INSERT INTO g (id, r) VALUES (2, '[1,200)')").starts_with("23514 new row"));
    assert!(error(&db, "CREATE TYPE fr AS RANGE (subtype = float8)").starts_with("0A000"));
    assert_eq!(rows(&db, "SELECT * FROM jsonb_to_record('{\"r\":\"[1,2]\"}') AS x(r int4range)"), ["[1,3)"]);
    assert_eq!(rows(&db, "SELECT to_jsonb(g) -> 'r' FROM g"), ["\"[1,4)\""]);
    run(&db, &["DROP VIEW v", "ALTER TABLE g ALTER COLUMN p TYPE text USING (p).days::text", "ALTER TABLE g ALTER COLUMN p TYPE daterange USING p::daterange"]);
    assert_eq!(rows(&db, "SELECT p FROM g"), ["[2026-01-01,2026-01-03)"]);
    db.check_integrity().unwrap();
}

/// Tekst `tstzrange` zależy od strefy sesji, więc nie wolno go użyć w indeksie ani zapisać bez przesunięcia.
#[test]
fn time_zone_of_the_session() {
    let db = db(&["CREATE TABLE t (w tstzrange)", "INSERT INTO t VALUES ('[2026-07-01 00:00,2026-08-01)')"]);
    for bad in ["(w::text)", "((tstzmultirange(w))::text)", "(date(upper(w)))"] {
        assert!(error(&db, &format!("CREATE INDEX i ON t ({bad})")).starts_with("42P17"), "{bad}");
    }
    run(&db, &["CREATE INDEX i ON t (upper(w))"]);
    let s = db.session();
    s.execute("SET TIME ZONE 'Europe/Warsaw'", &[]).unwrap();
    let got: Vec<_> = s.query("SELECT w::text FROM t WHERE w @> timestamptz '2026-07-01 02:00'", &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
    assert_eq!(got, ["[\"2026-07-01 02:00:00+02\",\"2026-08-01 02:00:00+02\")"]);
    for bad in ["ALTER TABLE t ADD x tstzrange DEFAULT '[2026-07-01,)'", "CREATE VIEW v AS SELECT w && '{[2026-07-01,)}'::tstzmultirange AS o FROM t"] {
        assert_eq!(s.execute(bad, &[]).unwrap_err().sqlstate(), "0A000", "{bad}");
    }
    s.execute("ALTER TABLE t ADD x tstzrange DEFAULT '[2026-07-01 00:00+00,)'", &[]).unwrap();
}

#[test]
fn ranges_as_parameters() {
    let db = db(&["CREATE TABLE t (r int4range, m nummultirange)"]);
    let r = db.query("SELECT int4range(3, 7), nummultirange(numrange(1, 2, '[]'))", &[]).unwrap().next().unwrap().unwrap();
    assert!(matches!((&r[0], &r[1]), (Value::Range(_), Value::Multirange(_))));
    db.execute("INSERT INTO t VALUES ($1, $2)", r.values()).unwrap();
    let hit = db.query("SELECT r, m FROM t WHERE r = $1 AND m = $2", r.values()).unwrap().next().unwrap().unwrap();
    assert_eq!(hit.values(), r.values());
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// Punkty modelu: 0, 0.5, 1 ... 12 (połówki tylko dla `numeric`) oraz dwa „nieskończone” na brzegach.
const POINTS: usize = 27;

/// Zakres jako tekst i zbiór punktów (bit na punkt).
fn range(rng: &mut Rng, whole: bool) -> (String, u32) {
    if rng.below(10) == 0 {
        return ("empty".into(), 0);
    }
    let (a, b) = (rng.below(13), rng.below(13));
    let (a, b) = (a.min(b), a.max(b));
    let (low, high) = (rng.below(8) > 0, rng.below(8) > 0);
    let (li, ui) = (rng.below(2) == 0, rng.below(2) == 0);
    let from = if low { 1 + 2 * a + usize::from(!li) } else { 0 };
    let to = if high { 1 + 2 * b + usize::from(ui) } else { POINTS };
    let set = (from..to).filter(|p| !whole || p % 2 == 1 || *p == 0 || *p == POINTS - 1).fold(0, |s, p| s | 1 << p);
    let bound = |on: bool, n: usize| if on { n.to_string() } else { String::new() };
    (format!("{}{},{}{}", if li { '[' } else { '(' }, bound(low, a), bound(high, b), if ui { ']' } else { ')' }), set)
}

fn multirange(rng: &mut Rng, whole: bool) -> (String, u32) {
    let list: Vec<_> = (0..rng.below(4)).map(|_| range(rng, whole)).collect();
    (format!("{{{}}}", list.iter().map(|r| r.0.as_str()).collect::<Vec<_>>().join(",")), list.iter().fold(0, |s, r| s | r.1))
}

/// Zbiór punktów wartości odczytanej z bazy, policzony samym `@>`.
fn points(db: &Db, sql: &str, element: &str, whole: bool) -> u32 {
    let at = |p: usize| match p {
        0 => "-1000".to_string(),
        p if p == POINTS - 1 => "1000".into(),
        p => format!("{}{}", (p - 1) / 2, if p % 2 == 0 { ".5" } else { "" }),
    };
    let list: Vec<_> = (0..POINTS).filter(|p| !whole || p % 2 == 1 || *p == 0 || *p == POINTS - 1).map(|p| (p, at(p))).collect();
    let sums = list.iter().map(|(p, v)| format!("CASE WHEN x @> ({v})::{element} THEN {} ELSE 0 END", 1u32 << p)).collect::<Vec<_>>().join(" + ");
    rows(db, &format!("SELECT {sums} FROM (SELECT {sql}) s(x)"))[0].parse().unwrap()
}

/// Operatory na losowych zakresach dają to samo co działania na zbiorach punktów.
#[test]
fn operators_match_sets_of_points() {
    let env = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let rounds = env("JADEITE_RANGE_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 300 } else { 3000 });
    let mut rng = Rng(env("JADEITE_RANGE_SEED").unwrap_or(1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let db = Db::memory().unwrap();
    for _ in 0..rounds {
        let whole = rng.below(2) == 0;
        let (name, multi, element) = if whole { ("int4range", "int4multirange", "int") } else { ("numrange", "nummultirange", "numeric") };
        let mut value = |many: bool| {
            let (t, set) = if many { multirange(&mut rng, whole) } else { range(&mut rng, whole) };
            (format!("'{t}'::{}", if many { multi } else { name }), set)
        };
        let (ka, kb) = (value(false).1 % 2 == 0, value(false).1 % 2 == 0);
        let ((a, sa), (b, sb)) = (value(ka), value(kb));
        // „przed”: ostatni punkt a leży przed pierwszym punktem b
        let (first, last) = (|s: u32| s.trailing_zeros(), |s: u32| 31 - s.leading_zeros());
        let some = sa != 0 && sb != 0;
        let want = [
            sb & !sa == 0,
            sa & !sb == 0,
            sa & sb != 0,
            some && last(sa) < first(sb),
            some && last(sb) < first(sa),
            some && last(sa) <= last(sb),
            some && first(sa) >= first(sb),
        ];
        let sql = format!("SELECT {}", ["@>", "<@", "&&", "<<", ">>", "&<", "&>"].map(|op| format!("{a} {op} {b}")).join(", "));
        assert_eq!(rows(&db, &sql)[0], want.map(|w| w.to_string()).join("|"), "{sql}");
        assert_eq!(points(&db, &a, element, whole), sa, "{a}");
        // wielozakresy mają wynik każdego działania, zakresy – tylko spójny
        let (ma, mb) = (value(true), value(true));
        for (op, set) in [("+", ma.1 | mb.1), ("*", ma.1 & mb.1), ("-", ma.1 & !mb.1)] {
            let sql = format!("{} {op} {}", ma.0, mb.0);
            assert_eq!(points(&db, &sql, element, whole), set, "{sql}");
            // równe zbiory to równe wartości: suma z pustym i ponowny odczyt tekstu nic nie zmieniają
            assert_eq!(rows(&db, &format!("SELECT ({sql})::text::{multi} = ({sql}) + '{{}}', isempty({sql})")), [format!("true|{}", set == 0)], "{sql}");
        }
        let (ra, rb) = (value(false), value(false));
        for (op, set) in [("+", ra.1 | rb.1), ("*", ra.1 & rb.1), ("-", ra.1 & !rb.1)] {
            let sql = format!("{} {op} {}", ra.0, rb.0);
            match try_rows(&db, &format!("SELECT {sql}")) {
                Ok(_) => assert_eq!(points(&db, &sql, element, whole), set, "{sql}"),
                Err(e) => {
                    // błąd tylko przy dziurze w środku
                    let step = if whole { 0x0AAA_AAAB | 1 << (POINTS - 1) } else { (1 << POINTS) - 1 };
                    let inside = (first(set)..=last(set)).fold(0u32, |s, p| s | 1 << p) & step;
                    assert!(e.sqlstate() == "22000" && inside != set, "{sql}: {e}");
                }
            }
        }
    }
}

/// Kolejność indeksu i sortowania w pamięci jest ta sama, a wyszukiwanie po kluczu niczego nie gubi.
#[test]
fn keys_keep_the_order_of_values() {
    let mut rng = Rng(77);
    for (whole, name, multi) in [(true, "int4range", "int4multirange"), (false, "numrange", "nummultirange")] {
        let db = db(&[
            &format!("CREATE TABLE t (id int PRIMARY KEY, r {name}, m {multi})"),
            &format!("CREATE TABLE k (r {name}, m {multi}, id int, PRIMARY KEY (m, r, id))"),
            "CREATE INDEX i ON t (r, m)",
            "CREATE INDEX j ON t (m DESC)",
        ]);
        for id in 0..150 {
            let (r, m) = (range(&mut rng, whole).0, multirange(&mut rng, whole).0);
            run(&db, &[&format!("INSERT INTO t VALUES ({id}, '{r}', '{m}')"), &format!("INSERT INTO k VALUES ('{r}', '{m}', {id})")]);
        }
        assert_eq!(rows(&db, "SELECT r, m FROM t ORDER BY r, m"), rows(&db, "SELECT r, m FROM t ORDER BY r + 'empty', m + '{}'"));
        assert_eq!(rows(&db, "SELECT m FROM t ORDER BY m DESC"), rows(&db, "SELECT m FROM t ORDER BY m + '{}' DESC"));
        assert_eq!(rows(&db, "SELECT * FROM k"), rows(&db, "SELECT r, m, id FROM t ORDER BY m + '{}', r + 'empty', id"));
        for _ in 0..40 {
            let r = range(&mut rng, whole).0;
            for op in ["=", "<", ">=", "<>"] {
                assert_eq!(rows(&db, &format!("SELECT id FROM t WHERE r {op} '{r}' ORDER BY id")), rows(&db, &format!("SELECT id FROM t WHERE r + 'empty' {op} '{r}' ORDER BY id")), "{op} {r}");
            }
        }
        db.check_integrity().unwrap();
    }
}

fn fixture() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format28_ranges.jdt")
}

/// Tworzy plik formatu 28 z zakresami (uruchamiać ręcznie).
#[test]
#[ignore]
fn write_format28_ranges() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    run(&db, &[
        "CREATE TABLE t (i int4range PRIMARY KEY, b int8range, n numrange UNIQUE, d daterange, ts tsrange, tz tstzrange, m nummultirange UNIQUE, a daterange[])",
        "INSERT INTO t VALUES ('[1,5]', '(,9]', '(1.50,2]', '[2026-01-01,2026-01-31]', '[2026-01-01 10:00,2026-01-01 12:30)', '[2026-01-01 10:00+00,)', '{[1,2),(3,4.5]}',
            ARRAY[daterange('2026-01-01', NULL), 'empty'])",
        "INSERT INTO t VALUES ('empty', '(,)', '(,1.5]', 'empty', NULL, '(,)', '{}', '{}'), ('(,3)', NULL, '[1,)', NULL, NULL, NULL, '{(,)}', NULL)",
    ]);
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format28_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-ranges-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    for _ in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert_eq!(rows(&db, "SELECT * FROM t"), [
            "empty|(,)|(,1.5]|empty|NULL|(,)|{}|{}",
            "(,3)|NULL|[1,)|NULL|NULL|NULL|{(,)}|NULL",
            "[1,6)|(,10)|(1.50,2]|[2026-01-01,2026-02-01)|[\"2026-01-01 10:00:00\",\"2026-01-01 12:30:00\")|[\"2026-01-01 10:00:00+00\",)|{[1,2),(3,4.5]}|{\"[2026-01-01,)\",empty}",
        ]);
        assert_eq!(rows(&db, "SELECT i FROM t ORDER BY m"), ["empty", "(,3)", "[1,6)"]);
        assert_eq!(rows(&db, "SELECT i FROM t WHERE n = '(1.5,2.0]'"), ["[1,6)"]);
        run(&db, &["UPDATE t SET d = d * '[2026-01-01,)' WHERE i = '[1,6)'", "REINDEX TABLE t"]);
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}
