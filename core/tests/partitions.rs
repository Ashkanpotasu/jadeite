//! Partycje (0.13.0, 25b): podział, kierowanie wierszy, zmiany schematu, które schodzą do partycji, i zgodność ze zwykłą tabelą.

use jadeite::{Db, Error, Value};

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
    let reads = ["SELECT", "WITH", "EXPLAIN", "TABLE"].iter().any(|w| sql.starts_with(w)) || sql.contains(" RETURNING ");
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

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }
}

/// Podział tabeli `t (a, k, s, n)`: klauzula i instrukcje, które tworzą partycje pokrywające wszystkie wartości.
const SHAPES: &[(&str, &[&str])] = &[
    ("RANGE (k)", &[
        "CREATE TABLE p1 PARTITION OF t FOR VALUES FROM (MINVALUE) TO (3)",
        "CREATE TABLE p2 PARTITION OF t FOR VALUES FROM (3) TO (6)",
        "CREATE TABLE p3 PARTITION OF t DEFAULT",
    ]),
    ("LIST (k)", &[
        "CREATE TABLE p1 PARTITION OF t FOR VALUES IN (1, 4)",
        "CREATE TABLE p2 PARTITION OF t FOR VALUES IN (0, 2, 3, 9)",
        "CREATE TABLE p3 PARTITION OF t DEFAULT",
    ]),
    ("HASH (k, a)", &[
        "CREATE TABLE p1 PARTITION OF t FOR VALUES WITH (MODULUS 2, REMAINDER 0)",
        "CREATE TABLE p2 PARTITION OF t FOR VALUES WITH (MODULUS 4, REMAINDER 1)",
        "CREATE TABLE p3 PARTITION OF t FOR VALUES WITH (MODULUS 4, REMAINDER 3)",
    ]),
    ("RANGE (k, a)", &[
        "CREATE TABLE p1 PARTITION OF t FOR VALUES FROM (MINVALUE, MINVALUE) TO (4, 5) PARTITION BY LIST (a)",
        "CREATE TABLE p11 PARTITION OF p1 FOR VALUES IN (1, 2, 3)",
        "CREATE TABLE p12 PARTITION OF p1 DEFAULT",
        "CREATE TABLE p2 PARTITION OF t FOR VALUES FROM (4, 5) TO (6, MAXVALUE)",
        "CREATE TABLE p3 PARTITION OF t DEFAULT PARTITION BY HASH (a)",
        "CREATE TABLE p31 PARTITION OF p3 FOR VALUES WITH (MODULUS 1, REMAINDER 0)",
    ]),
];

fn condition(rng: &mut Rng, q: &str) -> String {
    let n = rng.below(10);
    match rng.below(9) {
        0 => format!("{q}k = {n}"),
        1 => format!("{q}k BETWEEN {n} AND {}", n + 2),
        2 => format!("{q}a = {n} AND {q}k = {}", rng.below(10)),
        3 => format!("{q}k IN ({n}, {})", rng.below(10)),
        4 => format!("{q}n > {n}"),
        5 => format!("{q}s = '{}'", rng.pick(&["x", "y", "z"])),
        6 => format!("({q}k = {n} OR {q}a = {})", rng.below(10)),
        7 => format!("{q}k > {n} AND {q}n < {}", rng.below(10)),
        _ => format!("({q}k, {q}a) < ({n}, {})", rng.below(10)),
    }
}

fn row(rng: &mut Rng) -> String {
    let n = if rng.below(6) == 0 { "NULL".to_string() } else { rng.below(12).to_string() };
    format!("({}, {}, '{}', {n})", rng.below(10), rng.below(10), rng.pick(&["x", "y", "z"]))
}

fn statement(rng: &mut Rng) -> String {
    let list = |rng: &mut Rng| (0..=rng.below(4)).map(|_| row(rng)).collect::<Vec<_>>().join(", ");
    let back = rng.pick(&["", " RETURNING *", " RETURNING old.k, new.k, n"]);
    match rng.below(14) {
        0..=3 => format!("INSERT INTO t (a, k, s, n) VALUES {}{back}", list(rng)),
        4 => format!("INSERT INTO t (a, k, s, n) VALUES {} ON CONFLICT (a, k) DO UPDATE SET n = excluded.n + 1, s = t.s{back}", row(rng)),
        5 => format!("INSERT INTO t (a, k, s, n) VALUES {} ON CONFLICT DO NOTHING{back}", list(rng)),
        6 => format!("UPDATE t SET n = {} WHERE {}{back}", rng.pick(&["n + 1", "NULL", "k", "CASE WHEN n > 9 THEN -1 ELSE n END"]), condition(rng, "")),
        7 => format!("UPDATE t SET k = {} WHERE {}{back}", rng.pick(&["9 - k", "k + 1", "3", "(k + 4) % 10"]), condition(rng, "")),
        8 => format!("UPDATE t SET a = a + 1, k = (k + 1) % 10{} WHERE {}{back}", rng.pick(&["", ", s = 'w'"]), condition(rng, "")),
        9 => format!("DELETE FROM t WHERE {}{back}", condition(rng, "")),
        10 => format!("UPDATE t SET n = x.v FROM (VALUES (1, 5), (2, 6), ({}, 7)) x(q, v) WHERE t.k = x.q AND {}", rng.below(10), condition(rng, "t.")),
        11 => format!("DELETE FROM t USING (VALUES (1), ({})) x(q) WHERE t.a = x.q AND {}", rng.below(10), condition(rng, "t.")),
        12 => format!(
            "MERGE INTO t USING (VALUES ({}, {}, 4), ({}, {}, 5)) x(a, k, v) ON t.a = x.a AND t.k = x.k WHEN MATCHED AND t.n > 6 THEN DELETE WHEN MATCHED THEN UPDATE SET {} WHEN NOT MATCHED THEN INSERT (a, k, s, n) VALUES (x.a, x.k, 'm', x.v)",
            rng.below(5), rng.below(10), 5 + rng.below(5), rng.below(10), rng.pick(&["n = x.v", "k = (t.k + 5) % 10"])
        ),
        _ => format!("INSERT INTO c VALUES ({}, {}, {})", rng.below(40), rng.below(10), rng.below(10)),
    }
}

/// Zapytanie; drugie pole mówi, czy kolejność wierszy jest ustalona.
fn query(rng: &mut Rng) -> (String, bool) {
    let c = condition(rng, "t.");
    match rng.below(12) {
        0 => (format!("SELECT * FROM t WHERE {c}"), false),
        1 => (format!("SELECT * FROM t WHERE {c} ORDER BY a, k LIMIT {}", rng.below(6)), true),
        2 => (format!("SELECT * FROM t WHERE {c} ORDER BY k DESC, a LIMIT 4 OFFSET {}", rng.below(4)), true),
        3 => (format!("SELECT * FROM t WHERE {c} ORDER BY n NULLS FIRST, a, k LIMIT 5"), true),
        4 => (format!("SELECT k, count(*), sum(n), min(s) FROM t WHERE {c} GROUP BY k ORDER BY k"), true),
        5 => (format!("SELECT t.a, u.a, t.k FROM t JOIN t u ON t.k = u.k AND u.n = {} WHERE {c}", rng.below(10)), false),
        6 => (format!("SELECT x.q, t.a, t.k FROM (VALUES (1), (4), (8)) x(q) LEFT JOIN t ON t.k = x.q AND {c}"), false),
        7 => (format!("SELECT a, k, row_number() OVER (PARTITION BY s ORDER BY k, a) FROM t WHERE {c}"), false),
        8 => (format!("SELECT * FROM v WHERE {}", condition(rng, "")), false),
        9 => (format!("SELECT (SELECT count(*) FROM t WHERE t.k = c.k), id FROM c WHERE EXISTS (SELECT 1 FROM t WHERE t.a = c.a AND {c})"), false),
        10 => ("SELECT * FROM c ORDER BY id".into(), true),
        _ => ("SELECT count(*), max(n), min(a), max(k) FROM t".into(), true),
    }
}

/// Te same instrukcje na zwykłej tabeli i na partycjonowanej dają te same wiersze i kody błędów. W trakcie partycje są odłączane
/// i dołączane, a indeksy i kolumny dochodzą i znikają.
#[test]
fn partitioned_table_matches_a_plain_one() {
    let env = |name: &str, default: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
    let (rounds, seed) = (env("JADEITE_PARTITION_ROUNDS", 60), env("JADEITE_PARTITION_SEED", 1));
    for round in 0..rounds {
        let mut rng = Rng((seed + round).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let (by, parts) = SHAPES[rng.below(SHAPES.len())];
        let table = "CREATE TABLE t (a int, k int, s text NOT NULL DEFAULT 'd', n int CHECK (n < 13), PRIMARY KEY (a, k))";
        let action = rng.pick(&["", " ON DELETE CASCADE ON UPDATE CASCADE", " ON DELETE SET NULL"]);
        let rest = [
            format!("CREATE TABLE c (id int PRIMARY KEY, a int, k int, FOREIGN KEY (a, k) REFERENCES t{action})"),
            "CREATE VIEW v AS SELECT k, n, a, s FROM t WHERE a > 2".into(),
        ];
        let (plain, split) = (db(&[table]), db(&[&format!("{table} PARTITION BY {by}")]));
        run(&split, parts);
        run(&plain, &[&rest[0], &rest[1]]);
        // tabela wskazująca też bywa partycjonowana
        if rng.below(2) == 0 {
            run(&split, &[
                &format!("{} PARTITION BY RANGE (id)", rest[0]),
                "CREATE TABLE c1 PARTITION OF c FOR VALUES FROM (0) TO (15)",
                "CREATE TABLE c2 (id int NOT NULL, a int, k int)",
                "ALTER TABLE c ATTACH PARTITION c2 DEFAULT",
                &rest[1],
            ]);
        } else {
            run(&split, &[&rest[0], &rest[1]]);
        }
        let mut indexed = false;
        for step in 0..80 {
            let place = |sql: &str| format!("round {round} ({by}), step {step}: {sql}");
            if rng.below(12) == 0 {
                // zmiany, których zwykła tabela nie zna, nie mogą nic zmienić w wynikach
                match rng.below(5) {
                    0 if action.is_empty() && by != "RANGE (k, a)" => {
                        let bounds = parts[1].split_once("OF t ").unwrap().1;
                        // odłączyć można tylko partycję, na którą nic nie wskazuje
                        if try_rows(&split, "ALTER TABLE t DETACH PARTITION p2").is_ok() {
                            run(&split, &[&format!("ALTER TABLE t ATTACH PARTITION p2 {bounds}")]);
                        }
                    }
                    1 => run(&split, &[rng.pick(&["VACUUM t", "REINDEX TABLE t", "VACUUM"])]),
                    2 => {
                        let sql = if indexed { "DROP INDEX tn" } else { rng.pick(&["CREATE INDEX tn ON t (n)", "CREATE INDEX tn ON t (s, k)", "CREATE UNIQUE INDEX tn ON t (k, a DESC)"]) };
                        indexed = !indexed;
                        [&plain, &split].iter().for_each(|db| run(db, &[sql]));
                    }
                    3 => {
                        let list = ["ALTER TABLE t ADD COLUMN extra int DEFAULT 5", "ALTER TABLE t RENAME COLUMN extra TO more", "ALTER TABLE t DROP COLUMN more"];
                        for sql in list {
                            [&plain, &split].iter().for_each(|db| run(db, &[sql]));
                        }
                    }
                    _ => {
                        split.check_integrity().unwrap_or_else(|e| panic!("{}", place(&e.to_string())));
                    }
                }
                continue;
            }
            let (sql, ordered) = if rng.below(2) == 0 { (statement(&mut rng), false) } else { query(&mut rng) };
            let result = |db: &Db| {
                let mut r = try_rows(db, &sql).map_err(|e| e.sqlstate().to_string());
                if let (false, Ok(list)) = (ordered, &mut r) {
                    list.sort();
                }
                r
            };
            let (a, b) = (result(&plain), result(&split));
            assert!(!matches!(&a, Err(e) if e.starts_with("42") || e.starts_with("0A") || e.starts_with("XX")), "{}: {a:?}", place(&sql));
            assert_eq!(a, b, "{}", place(&sql));
        }
        let all = "SELECT * FROM t ORDER BY a, k";
        assert_eq!(rows(&plain, all), rows(&split, all), "round {round}");
        split.check_integrity().unwrap();
        run(&split, &["DROP TABLE t CASCADE"]);
        split.check_integrity().unwrap();
        run(&split, &["DROP TABLE c"]);
        assert_eq!(rows(&split, "SELECT table_name FROM information_schema.tables WHERE table_schema = 'public'"), [""; 0]);
    }
}

/// Sprzedaż według dat, a w 2026 roku jeszcze według rodzaju.
const SALES: &[&str] = &[
    "CREATE TABLE m (id int GENERATED BY DEFAULT AS IDENTITY, day date NOT NULL, kind text, v int, w int GENERATED ALWAYS AS (v * 2) STORED, \
     x int GENERATED ALWAYS AS (v + 1) VIRTUAL, PRIMARY KEY (id, day, kind)) PARTITION BY RANGE (day)",
    "CREATE TABLE m1 PARTITION OF m FOR VALUES FROM ('2025-01-01') TO ('2026-01-01')",
    "CREATE TABLE m2 PARTITION OF m FOR VALUES FROM ('2026-01-01') TO ('2027-01-01') PARTITION BY LIST (kind)",
    "CREATE TABLE m2a PARTITION OF m2 FOR VALUES IN ('a')",
    "CREATE TABLE m2x PARTITION OF m2 DEFAULT",
    "INSERT INTO m (day, kind, v) VALUES ('2025-05-05', 'a', 1), ('2026-05-05', 'a', 2), ('2026-06-05', 'q', 3)",
];

#[test]
fn rows_go_to_their_partition() {
    let db = db(SALES);
    assert_eq!(rows(&db, "SELECT * FROM m2a"), ["2|2026-05-05|a|2|4|3"]);
    assert_eq!(rows(&db, "INSERT INTO m1 (day, kind, v) VALUES ('2025-05-06', 'b', 4) RETURNING *"), ["4|2025-05-06|b|4|8|5"]);
    assert_eq!(
        error(&db, "INSERT INTO m (day, kind) VALUES ('2030-05-06', 'a')"),
        "23514 no partition of relation \"m\" found for row / Partition key of the failing row contains (day) = (2030-05-06)."
    );
    assert_eq!(
        error(&db, "INSERT INTO m2 (id, day, kind) VALUES (7, '2025-05-06', 'a')"),
        "23514 new row for relation \"m2\" violates partition constraint / Failing row contains (7, 2025-05-06, a, null, null, virtual)."
    );
    // z partycji zmienionej wprost wiersz nie wychodzi, a przez tabelę nad nią tak
    assert!(error(&db, "UPDATE m2a SET kind = 'b'").starts_with("23514 new row for relation \"m2a\" violates partition constraint"));
    assert_eq!(rows(&db, "UPDATE m2 SET kind = 'z' WHERE kind = 'a' RETURNING *"), ["2|2026-05-05|z|2|4|3"]);
    assert_eq!(rows(&db, "SELECT id FROM m2x ORDER BY id"), ["2", "3"]);
    assert_eq!((rows(&db, "SELECT * FROM ONLY m").len(), rows(&db, "SELECT * FROM ONLY m1").len()), (0, 2));
    db.check_integrity().unwrap();
}

#[test]
fn plans_skip_partitions_that_cannot_match() {
    let db = db(SALES);
    let scans = |sql: &str| -> Vec<String> {
        let plan = rows(&db, &format!("EXPLAIN {sql}"));
        plan.iter().filter(|l| l.contains("Scan")).map(|l| l.split(" on ").nth(1).unwrap().split(' ').next().unwrap().to_string()).collect()
    };
    assert_eq!(scans("SELECT * FROM m WHERE day = '2026-05-05' AND kind = 'z'"), ["m2x"]);
    assert_eq!(scans("SELECT * FROM m WHERE day >= '2026-01-01'"), ["m2a", "m2x"]);
    assert_eq!(scans("SELECT * FROM m WHERE kind = 'a'"), ["m1", "m2a"]);
    assert_eq!(scans("UPDATE m SET v = 1 WHERE day = '2025-05-05'"), ["m1"]);
    assert_eq!(scans("DELETE FROM m WHERE day < '2025-05-05' OR day = '2026-01-01' AND kind = 'a'").len(), 2);
    assert_eq!(rows(&db, "EXPLAIN SELECT * FROM m WHERE day = '2040-01-01'"), ["Append on m  (rows=0)"]);
    // te same reguły przy parametrach: plan jest wspólny, a partycje wybiera każde wykonanie
    let sql = "SELECT id FROM m WHERE day = $1::date";
    for _ in 0..3 {
        for (day, id) in [("2025-05-05", 1), ("2026-05-05", 2), ("2026-06-05", 3)] {
            let found = db.query(sql, &[Value::Text(day.into())]).unwrap().map(|r| r.unwrap()[0].clone()).collect::<Vec<_>>();
            assert_eq!(found, [Value::Integer(id)], "{day}");
        }
    }
    db.execute("ALTER TABLE m DETACH PARTITION m1", &[]).unwrap();
    assert_eq!(db.query(sql, &[Value::Text("2025-05-05".into())]).unwrap().count(), 0);
}

#[test]
fn changes_can_be_undone() {
    let db = db(SALES);
    let mut tx = db.begin().unwrap();
    for sql in ["SAVEPOINT s", "ALTER TABLE m DETACH PARTITION m2", "CREATE TABLE m3 PARTITION OF m DEFAULT", "INSERT INTO m (day, kind) VALUES ('2040-01-01', 'a')", "DROP TABLE m2"] {
        tx.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    assert_eq!(tx.query("SELECT * FROM m", &[]).unwrap().count(), 2);
    tx.execute("ROLLBACK TO s", &[]).unwrap();
    assert_eq!(tx.query("SELECT * FROM m", &[]).unwrap().count(), 3);
    tx.execute("UPDATE m SET day = '2026-02-02', kind = 'a'", &[]).unwrap();
    assert_eq!(tx.query("SELECT * FROM m2a", &[]).unwrap().count(), 3);
    tx.rollback();
    assert_eq!(rows(&db, "SELECT count(*) FROM m1"), ["1"]);
    db.check_integrity().unwrap();
}

#[test]
fn partitions_follow_their_table() {
    let db = db(SALES);
    run(&db, &["ALTER TABLE m ADD COLUMN y int GENERATED ALWAYS AS (v * 3) STORED", "CREATE INDEX mv ON m (v)", "ALTER TABLE m RENAME TO mm", "ALTER TABLE m1 RENAME TO mm1"]);
    assert_eq!(rows(&db, "SELECT id, y FROM mm ORDER BY id"), ["1|3", "2|6", "3|9"]);
    assert_eq!(error(&db, "ALTER TABLE m2 ALTER COLUMN y TYPE text"), "42P16 cannot alter inherited column \"y\"");
    assert_eq!(error(&db, "ALTER TABLE mm1 DROP COLUMN v"), "42P16 cannot drop inherited column \"v\"");
    assert_eq!(error(&db, "TRUNCATE ONLY mm"), "42809 cannot truncate only a partitioned table");
    assert!(error(&db, "CREATE UNIQUE INDEX ON mm (v)").starts_with("0A000 unique constraint on partitioned table must include all partitioning columns"));
    let indexes = rows(&db, "SELECT count(*) FROM information_schema.table_constraints WHERE constraint_type = 'PRIMARY KEY'");
    assert_eq!(indexes, ["5"]);
    assert_eq!(db.indexes().unwrap().iter().filter(|i| i.name.contains("_v_idx") || i.name == "mv").count(), 5);
    // usunięta partycja oddaje swoje wartości
    run(&db, &["DROP TABLE m2a", "INSERT INTO mm (day, kind) VALUES ('2026-01-01', 'a')"]);
    assert_eq!(rows(&db, "SELECT kind FROM m2x ORDER BY id"), ["q", "a"]);
    let taken = error(&db, "CREATE TABLE m2a PARTITION OF m2 FOR VALUES IN ('a')");
    assert_eq!(taken, "23514 updated partition constraint for default partition \"m2x\" would be violated by some row");
    run(&db, &["DROP TABLE mm"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public'"), ["0"]);
    db.check_integrity().unwrap();
}

#[test]
fn enum_and_domain_keys() {
    let db = db(&["CREATE TYPE mood AS ENUM ('sad', 'ok')", "CREATE DOMAIN pos AS int CHECK (VALUE > 0)", "CREATE TABLE plain (a int)"]);
    assert_eq!(error(&db, "CREATE TABLE t PARTITION OF plain DEFAULT"), "42P17 \"plain\" is not partitioned");
    // etykieta i domena mogą być kluczem, a granica idzie za zmianą nazwy etykiety
    run(&db, &[
        "CREATE TABLE t (x mood, y pos) PARTITION BY LIST (x)",
        "CREATE TABLE t1 PARTITION OF t FOR VALUES IN ('ok') PARTITION BY RANGE (y)",
        "CREATE TABLE t11 PARTITION OF t1 FOR VALUES FROM (1) TO (10)",
        "ALTER TYPE mood RENAME VALUE 'ok' TO 'fine'",
        "INSERT INTO t VALUES ('fine', 5)",
    ]);
    assert_eq!(rows(&db, "SELECT * FROM t11"), ["fine|5"]);
    assert!(error(&db, "INSERT INTO t VALUES ('sad', 5)").starts_with("23514 no partition of relation \"t\" found for row"));
}

/// Typy złożone, tablice typów użytkownika, własne sortowania i własne funkcje w kluczu podziału, także po ponownym otwarciu pliku.
#[test]
fn keys_from_user_objects() {
    let path = std::env::temp_dir().join(format!("jadeite-partkeys-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let db = Db::open(&path).unwrap();
    run(&db, &[
        "CREATE SCHEMA lib",
        "CREATE TYPE mood AS ENUM ('sad', 'ok', 'glad')",
        "CREATE TYPE duo AS (a int, m mood)",
        "CREATE COLLATION lib.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
        "CREATE FUNCTION lib.region(t text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT upper(left(t, 2))'",
        "CREATE FUNCTION wrap(x int) RETURNS duo LANGUAGE sql IMMUTABLE AS 'SELECT x / 10, NULL::mood'",
        "CREATE TABLE c (d duo, n int) PARTITION BY RANGE (d)",
        "CREATE TABLE c1 PARTITION OF c FOR VALUES FROM ('(1,sad)') TO ('(5,ok)')",
        "CREATE TABLE c2 PARTITION OF c FOR VALUES FROM ('(5,ok)') TO (MAXVALUE) PARTITION BY HASH (d)",
        "CREATE TABLE c20 PARTITION OF c2 FOR VALUES WITH (MODULUS 2, REMAINDER 0)",
        "CREATE TABLE c21 PARTITION OF c2 FOR VALUES WITH (MODULUS 2, REMAINDER 1)",
        "INSERT INTO c SELECT ROW(i, 'ok')::duo, i FROM generate_series(1, 40) i",
        "CREATE TABLE l (m mood[], n int) PARTITION BY LIST (m)",
        "CREATE TABLE l1 PARTITION OF l FOR VALUES IN ('{sad,ok}', '{}')",
        "CREATE TABLE l2 PARTITION OF l DEFAULT",
        "INSERT INTO l VALUES ('{sad,ok}', 1), ('{glad}', 2), ('{}', 3), (NULL, 4)",
        "CREATE TABLE i (t text) PARTITION BY LIST (t COLLATE lib.ci)",
        "CREATE TABLE i1 PARTITION OF i FOR VALUES IN ('Abc')",
        "CREATE TABLE i2 PARTITION OF i DEFAULT",
        "INSERT INTO i VALUES ('ABC'), ('abc'), ('x')",
        "CREATE TABLE f (id int, code text) PARTITION BY LIST (lib.region(code))",
        "CREATE TABLE f1 PARTITION OF f FOR VALUES IN ('PL', 'DE')",
        "CREATE TABLE f2 PARTITION OF f DEFAULT",
        "INSERT INTO f VALUES (1, 'pl-12'), (2, 'us-1'), (3, 'De'), (4, NULL)",
        "CREATE TABLE w (id int) PARTITION BY RANGE (wrap(id))",
        "CREATE TABLE w1 PARTITION OF w FOR VALUES FROM (MINVALUE) TO ('(3,sad)')",
        "CREATE TABLE w2 PARTITION OF w DEFAULT",
        "INSERT INTO w SELECT generate_series(1, 60)",
    ]);
    let check = |db: &Db| {
        assert_eq!(rows(db, "SELECT count(*), max(n) FROM c1"), ["4|4"]);
        assert_eq!(rows(db, "SELECT count(*) FROM c WHERE d = '(7,ok)'"), ["1"]);
        assert_eq!(rows(db, "SELECT (SELECT count(*) > 5 FROM c20), (SELECT count(*) > 5 FROM c21)"), ["true|true"]);
        assert_eq!(rows(db, "SELECT n FROM l1 ORDER BY n"), ["1", "3"]);
        assert_eq!(rows(db, "SELECT n FROM l WHERE m = '{glad}'"), ["2"]);
        assert_eq!(rows(db, "SELECT count(*) FROM i1"), ["2"]);
        assert_eq!(rows(db, "SELECT id FROM f1 ORDER BY id"), ["1", "3"]);
        assert_eq!(rows(db, "SELECT count(*) FROM w1"), ["29"]);
        assert_eq!(rows(db, "SELECT tableoid::regclass, count(*) FROM w GROUP BY 1 ORDER BY 1::text"), ["w1|29", "w2|31"]);
        db.check_integrity().unwrap();
    };
    check(&db);
    assert_eq!(rows(&db, "SELECT pg_get_partkeydef('f'::regclass), pg_get_partkeydef('i'::regclass)"), ["LIST (lib.region(code))|LIST (t COLLATE lib.ci)"]);
    // zapytanie z funkcją czyta tylko pasującą partycję
    assert!(!rows(&db, "EXPLAIN SELECT * FROM f WHERE lib.region(code) = 'PL'").join("\n").contains("f2"));
    // zapis wprost do partycji, przeniesienie wiersza i błąd z wartością klucza
    assert!(error(&db, "INSERT INTO f1 VALUES (9, 'us')").starts_with("23514 new row for relation \"f1\" violates partition constraint"));
    run(&db, &["UPDATE f SET code = 'us' WHERE id = 1", "UPDATE f SET code = 'pl' WHERE id = 1", "UPDATE f1 SET code = 'plx' WHERE id = 1"]);
    assert!(error(&db, "UPDATE f1 SET code = 'us' WHERE id = 1").starts_with("23514"));
    run(&db, &["ALTER TABLE w DETACH PARTITION w1", "ALTER TABLE w ATTACH PARTITION w1 FOR VALUES FROM (MINVALUE) TO ('(3,sad)')"]);
    assert_eq!(error(&db, "CREATE TABLE w3 PARTITION OF w FOR VALUES FROM ('(3,sad)') TO ('(4,sad)')"), "23514 updated partition constraint for default partition \"w2\" would be violated by some row");
    check(&db);
    db.close().unwrap();
    let db = Db::open(&path).unwrap();
    check(&db);
    // zmiany nazw idą za obiektami
    run(&db, &[
        "ALTER SCHEMA lib RENAME TO tools", "ALTER FUNCTION tools.region(text) RENAME TO area", "ALTER TYPE mood RENAME VALUE 'ok' TO 'fine'",
        "ALTER TYPE mood ADD VALUE 'mad' BEFORE 'sad'", "ALTER TYPE duo RENAME ATTRIBUTE a TO b", "ALTER TYPE duo RENAME TO pair", "ALTER COLLATION tools.ci SET SCHEMA public",
    ]);
    assert_eq!(rows(&db, "SELECT pg_get_partkeydef('f'::regclass), pg_get_partkeydef('i'::regclass)"), ["LIST (tools.area(code))|LIST (t COLLATE ci)"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM c WHERE d = '(7,fine)'"), ["1"]);
    db.check_integrity().unwrap();
    db.close().unwrap();
    let db = Db::open(&path).unwrap();
    assert_eq!(rows(&db, "SELECT id FROM f1 ORDER BY id"), ["1", "3"]);
    // zmiana, po której wiersze należałyby gdzie indziej, jest odrzucana
    let wrong = "CREATE OR REPLACE FUNCTION tools.area(t text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT lower(t)'";
    assert_eq!(error(&db, wrong), "55000 the partition key of table \"f\" would have a different value for some rows / A row of partition \"f1\" would belong to another partition.");
    run(&db, &["CREATE OR REPLACE FUNCTION tools.area(t text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT left(upper(t), 2)'"]);
    assert!(error(&db, "ALTER FUNCTION tools.area(text) VOLATILE").starts_with("42P17"));
    let used = "0A000 cannot alter type \"pair\" because the partition key of table \"";
    assert!(error(&db, "ALTER TYPE pair DROP ATTRIBUTE b").starts_with(used));
    assert!(error(&db, "ALTER TYPE pair ADD ATTRIBUTE z int").starts_with(used));
    db.check_integrity().unwrap();
    // bez CASCADE odmowa, z CASCADE znika cała tabela
    assert_eq!(error(&db, "DROP FUNCTION tools.area(text)"), "2BP01 cannot drop function tools.area(text) because other objects depend on it / table f depends on function tools.area(text)");
    assert!(error(&db, "DROP COLLATION ci").starts_with("2BP01"));
    assert!(error(&db, "DROP TYPE mood").starts_with("2BP01"));
    run(&db, &["DROP FUNCTION tools.area(text) CASCADE", "DROP COLLATION ci CASCADE"]);
    assert_eq!(rows(&db, "SELECT relname FROM pg_class WHERE relkind IN ('r', 'p') AND relname ~ '^[fi][12]?$'"), Vec::<String>::new());
    run(&db, &["DROP TYPE pair CASCADE", "DROP TYPE mood CASCADE"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public'"), ["0"]);
    db.check_integrity().unwrap();
    drop(db);
    std::fs::remove_file(&path).unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

#[test]
fn policies_and_grants_of_the_named_table_decide() {
    let db = db(&[
        "CREATE ROLE ola", "CREATE TABLE t (id int, who text) PARTITION BY RANGE (id)", "CREATE TABLE t1 PARTITION OF t FOR VALUES FROM (0) TO (10)",
        "CREATE TABLE t2 PARTITION OF t DEFAULT", "INSERT INTO t VALUES (1, 'ola'), (2, 'jan'), (11, 'ola'), (12, 'jan')",
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY", "CREATE POLICY own ON t USING (who = current_user)", "GRANT SELECT, INSERT, UPDATE, DELETE ON t TO ola",
    ]);
    let s = db.session();
    s.execute("SET ROLE ola", &[]).unwrap();
    let count = |sql: &str| s.query(sql, &[]).map(|r| r.count()).map_err(|e| e.sqlstate().to_string());
    assert_eq!(count("SELECT * FROM t"), Ok(2));
    assert_eq!(count("SELECT * FROM t1"), Err("42501".into()));
    assert_eq!(s.execute("UPDATE t SET id = id + 10", &[]).unwrap(), 2);
    assert_eq!(s.execute("INSERT INTO t VALUES (3, 'jan')", &[]).unwrap_err().sqlstate(), "42501");
    assert_eq!(s.execute("DELETE FROM t", &[]).unwrap(), 2);
    assert_eq!(rows(&db, "SELECT * FROM t ORDER BY id"), ["2|jan", "12|jan"]);
    // partycja ma własne uprawnienia i polityki
    run(&db, &["GRANT SELECT ON t1 TO ola"]);
    assert_eq!(count("SELECT * FROM t1"), Ok(1));
}

#[test]
fn copy_views_and_temporary_tables() {
    let db = db(SALES);
    let s = db.session();
    let run = |list: &[&str]| list.iter().for_each(|sql| { s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}")); });
    run(&[
        "CREATE TEMP TABLE tm (a int) PARTITION BY RANGE (a)", "CREATE TEMP TABLE tm1 PARTITION OF tm FOR VALUES FROM (0) TO (10)", "INSERT INTO tm VALUES (5)",
        "CREATE VIEW late AS SELECT id, day, kind FROM m WHERE day >= '2026-01-01' WITH CHECK OPTION", "INSERT INTO late VALUES (50, '2026-03-03', 'a')",
    ]);
    let wrong = s.execute("CREATE TABLE tm2 PARTITION OF tm FOR VALUES FROM (10) TO (20)", &[]).unwrap_err();
    assert_eq!(wrong.sqlstate(), "42809");
    assert_eq!(s.query("SELECT * FROM tm", &[]).unwrap().count(), 1);
    assert_eq!(rows(&db, "SELECT count(*) FROM m2a"), ["2"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM late"), ["3"]);
    let dir = std::env::temp_dir().join(format!("jadeite-partitions-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("m.txt");
    let path = file.display();
    run(&[&format!("COPY (SELECT id + 100, day, kind FROM m) TO '{path}'"), &format!("COPY m (id, day, kind) FROM '{path}'")]);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(rows(&db, "SELECT count(*), count(DISTINCT id) FROM m"), ["8|8"]);
    drop(s);
    db.check_integrity().unwrap();
}

fn fixture() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format29_partitions.jdt")
}

/// Plik wzorcowy z partycjami; uruchamiany ręcznie, raz na wersję formatu.
#[test]
#[ignore = "writes tests/data/format29_partitions.jdt"]
fn write_format29_partitions() {
    let path = fixture();
    assert!(!path.exists(), "remove the old file first");
    let db = Db::open(&path).unwrap();
    run(&db, SALES);
    run(&db, &[
        "ALTER TABLE m ADD CONSTRAINT low CHECK (v < 100)", "CREATE INDEX mv ON m (v)", "CREATE TABLE seen (id int PRIMARY KEY)", "INSERT INTO seen VALUES (1), (2)",
        "CREATE TABLE h (id int REFERENCES seen ON DELETE CASCADE, t text COLLATE \"C\") PARTITION BY HASH (id, lower(t))",
        "CREATE TABLE h0 PARTITION OF h FOR VALUES WITH (MODULUS 2, REMAINDER 0)", "CREATE TABLE h1 PARTITION OF h FOR VALUES WITH (MODULUS 2, REMAINDER 1)",
        "INSERT INTO h VALUES (1, 'A'), (1, 'b'), (2, 'c'), (NULL, NULL)",
        "CREATE FUNCTION up() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.t := upper(NEW.t); RETURN NEW; END'",
        "CREATE TRIGGER u BEFORE UPDATE ON h FOR EACH ROW EXECUTE FUNCTION up()",
    ]);
    db.close().unwrap();
}

#[test]
fn format29_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-format29-partitions-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    for i in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert_eq!(rows(&db, "SELECT id, kind, w, x FROM m WHERE day >= '2026-01-01' AND id < 4 ORDER BY id"), ["2|a|4|3", "3|q|6|4"]);
        assert_eq!(rows(&db, &format!("INSERT INTO m (day, kind, v) VALUES ('2026-07-0{}', 'a', 7) RETURNING id > 3", i + 1)), ["true"]);
        assert_eq!(rows(&db, "SELECT count(*) FROM m2a"), [(i + 2).to_string()]);
        assert_eq!(error(&db, "INSERT INTO m2a (day, kind, v) VALUES ('2026-07-01', 'a', 100)").split(" / ").next(), Some("23514 new row for relation \"m2a\" violates check constraint \"low\""));
        // granice HASH nie mogą się zmienić: wiersz musi dalej trafiać do tej samej partycji
        assert_eq!(rows(&db, "SELECT count(*) FROM h WHERE id = 1 AND lower(t) = 'a'"), ["1"]);
        assert_eq!(rows(&db, "UPDATE h SET t = 'q' WHERE id IS NULL RETURNING t"), ["Q"]);
        if i == 0 {
            run(&db, &["DELETE FROM seen WHERE id = 2"]);
        }
        assert_eq!(rows(&db, "SELECT count(*) FROM h"), ["3"]);
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    for end in ["", "-wal"] {
        let _ = std::fs::remove_file(format!("{}{end}", path.display()));
    }
}

#[test]
fn referenced_partition_needs_cascade() {
    let db = db(&[
        "CREATE TABLE p (a int, CONSTRAINT low CHECK (a < 50), PRIMARY KEY (a)) PARTITION BY RANGE (a)",
        "CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (10)",
        "CREATE TABLE p2 PARTITION OF p FOR VALUES FROM (10) TO (90)",
        "CREATE TABLE c (a int REFERENCES p)",
        "INSERT INTO p VALUES (1), (11)",
        "INSERT INTO c VALUES (11)",
    ]);
    assert!(error(&db, "DROP TABLE p1").starts_with("2BP01"));
    run(&db, &["DROP TABLE p1 CASCADE", "INSERT INTO c VALUES (99)", "DROP TABLE p2"]);
    assert_eq!(rows(&db, "SELECT a FROM c ORDER BY a"), ["11", "99"]);
    // ONLY zdejmuje warunek z tabeli głównej, a partycjom zostawia go jako własny
    run(&db, &["CREATE TABLE p3 PARTITION OF p FOR VALUES FROM (0) TO (90)", "ALTER TABLE ONLY p DROP CONSTRAINT low"]);
    assert!(error(&db, "INSERT INTO p VALUES (60)").starts_with("23514"));
    run(&db, &["ALTER TABLE p3 DROP CONSTRAINT low", "INSERT INTO p VALUES (60)", "ALTER TABLE ONLY p DROP CONSTRAINT p_pkey", "INSERT INTO p VALUES (60)"]);
    db.check_integrity().unwrap();
}

#[test]
fn drop_column_on_nested_partitioned_table_with_views() {
    let db = db(&[
        "CREATE TABLE m (id int, a int, b text, k int, PRIMARY KEY (id, k)) PARTITION BY RANGE (k)",
        "CREATE TABLE m1 PARTITION OF m FOR VALUES FROM (0) TO (10)",
        "CREATE TABLE m2 PARTITION OF m FOR VALUES FROM (10) TO (20) PARTITION BY LIST (k)",
        "CREATE TABLE m20 PARTITION OF m2 FOR VALUES IN (12)",
        "CREATE TABLE m21 PARTITION OF m2 DEFAULT",
        "INSERT INTO m VALUES (1, 10, 'x', 1), (2, 20, 'y', 12), (3, 30, 'z', 15)",
        "CREATE VIEW mv AS SELECT x.id, y.k1, z.k AS zk FROM m1 x JOIN m2 AS y(id, k1) USING (id) JOIN m21 z USING (id)",
    ]);
    run(&db, &["ALTER TABLE m DROP COLUMN b"]);
    assert_eq!(rows(&db, "SELECT id, a, k FROM m ORDER BY id"), ["1|10|1", "2|20|12", "3|30|15"]);
    assert!(rows(&db, "SELECT * FROM mv").is_empty());
    db.check_integrity().unwrap();
}
