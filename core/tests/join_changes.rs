//! `UPDATE ... FROM`, `DELETE ... USING` i `MERGE`: szukanie par po równości (0.11.0, 23a) musi dać to samo co sprawdzenie każdej pary.

use jadeite::Db;

fn rows(db: &Db, sql: &str) -> Vec<String> {
    let mut out: Vec<String> =
        db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}")).map(|r| r.unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|")).collect();
    out.sort();
    out
}

fn run(db: &Db, sql: &[&str]) {
    for s in sql {
        db.execute(s, &[]).unwrap_or_else(|e| panic!("{s}: {e}"));
    }
}

/// Równe wartości różnych typów muszą się znaleźć, choć mają inny zapis.
#[test]
fn equal_values_of_different_types_match() {
    let db = Db::memory().unwrap();
    run(&db, &[
        "CREATE TABLE t (id int PRIMARY KEY, b bigint, n numeric, r real, d double precision, c char(5), s text, ts timestamp, tz timestamptz, v int DEFAULT 0)",
        "CREATE TABLE s (i smallint, b bigint, n numeric(9, 3), r real, d double precision, c char(8), s text, ts timestamp, tz timestamptz, dt date)",
        "INSERT INTO t VALUES (7, 7, 7.0, 7, 7, 'ab', 'ab', '2026-01-02', '2026-01-02')",
        "INSERT INTO s VALUES (7, 7, 7, 7, 7, 'ab', 'ab', '2026-01-02', '2026-01-02', '2026-01-02')",
    ]);
    let numbers = (["id", "b", "n", "r", "d"], ["i", "b", "n", "r", "d"]);
    let texts = (["c", "s"], ["c", "s"]);
    let times = (["ts", "tz"], ["ts", "tz", "dt"]);
    let mut pairs = Vec::new();
    numbers.0.iter().for_each(|a| pairs.extend(numbers.1.iter().map(|b| (*a, *b))));
    texts.0.iter().for_each(|a| pairs.extend(texts.1.iter().map(|b| (*a, *b))));
    times.0.iter().for_each(|a| pairs.extend(times.1.iter().map(|b| (*a, *b))));
    for (a, b) in pairs {
        for on in [format!("t.{a} = s.{b}"), format!("s.{b} = t.{a}")] {
            assert_eq!(db.execute(&format!("UPDATE t SET v = v + 1 FROM s WHERE {on}"), &[]).unwrap(), 1, "UPDATE {on}");
            assert_eq!(db.execute(&format!("MERGE INTO t USING s ON {on} WHEN MATCHED THEN UPDATE SET v = t.v + 1"), &[]).unwrap(), 1, "MERGE {on}");
            assert_eq!(rows(&db, &format!("DELETE FROM t USING s WHERE {on} RETURNING t.id")), ["7"], "DELETE {on}");
            run(&db, &["INSERT INTO t VALUES (7, 7, 7.0, 7, 7, 'ab', 'ab', '2026-01-02', '2026-01-02')"]);
        }
    }
}

/// Losowe tabele z powtórzeniami i NULL-ami. `=` pozwala szukać par po wartości, a `NOT (a <> b)` znaczy to samo, ale wymaga
/// sprawdzenia każdej pary, więc jest wzorcem.
#[test]
fn pairs_found_by_value_match_checking_every_pair() {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut below = move |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    for round in 0..60 {
        let db = Db::memory().unwrap();
        run(&db, &[
            "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
            "CREATE TABLE t (id int PRIMARY KEY, a int, k text COLLATE ci, n numeric, v text, g int GENERATED ALWAYS AS (a * 2) STORED)",
            "CREATE INDEX t_a ON t (a)",
            "CREATE INDEX t_ka ON t (k, a)",
            "CREATE VIEW tv AS SELECT id, a, k, n, v, a + 1 AS next FROM t WHERE id % 7 <> 0",
            "CREATE TABLE s (id bigint, a smallint, k text, n double precision, w int)",
            "CREATE TABLE s2 (w int, z int)",
            "INSERT INTO s2 SELECT g % 10, g FROM generate_series(1, 15) g",
        ]);
        let (targets, sources) = ([3, 40, 400][below(3) as usize], [0, 1, 5, 60][below(4) as usize]);
        let value = |r: u64, text: String| if r == 0 { "NULL".to_string() } else { text };
        for id in 1..=targets {
            let (a, k, n) = (below(20), below(12), below(9));
            db.execute(&format!("INSERT INTO t VALUES ({id}, {}, {}, {}, 'old')", value(a, a.to_string()), value(k, format!("'k{k}'")), value(n, format!("{n}.50"))), &[]).unwrap();
        }
        for _ in 0..sources {
            let (id, a, k, n, w) = (below(targets + 3), below(20), below(12), below(9), below(10));
            db.execute(&format!("INSERT INTO s VALUES ({id}, {}, {}, {}, {w})", value(a, a.to_string()), value(k, format!("'K{k}'")), value(n, format!("{n}.5"))), &[]).unwrap();
        }
        let joins = [("t.id", "s.id"), ("t.a", "s.a"), ("t.k", "s.k"), ("t.n", "s.n"), ("t.a + 1", "s.a"), ("t.id", "s.a + s.w"), ("abs(t.a)", "abs(s.id::int)")];
        for _ in 0..12 {
            let (one, two) = (joins[below(joins.len() as u64) as usize], joins[below(joins.len() as u64) as usize]);
            let (table, two_sources) = ([" t", " t", "tv t"][below(3) as usize], below(3) == 0);
            let extra = ["", " AND t.a > 5", " AND s.w < 5", " AND t.id < s.w * 30", " AND t.a = 3", " AND s.id::int / nullif(s.w, 0) >= 0"][below(6) as usize];
            let from = if two_sources { "s, s2" } else { "s" };
            let joined = if two_sources { " AND s.w = s2.w" } else { "" };
            let on = |fast: bool| {
                let equal = |(a, b): (&str, &str)| if fast { format!("{a} = {b}") } else { format!("NOT ({a} <> {b})") };
                match below_pair(round) {
                    true => format!("{} AND {}{extra}{joined}", equal(one), equal(two)),
                    false => format!("{}{extra}{joined}", equal(one)),
                }
            };
            // co trafi do SET, zależy od wybranej pary, a wybiera ją kolejność źródła – ta sama w obu wersjach
            let shapes: [&dyn Fn(&str) -> String; 3] = [
                &|on| format!("UPDATE {table} SET v = 'w' || s.w, a = coalesce(t.a, 0) + 1 FROM {from} WHERE {on} RETURNING t.*, s.w"),
                &|on| format!("DELETE FROM {table} USING {from} WHERE {on} RETURNING t.*, s.k"),
                &|on| format!("MERGE INTO {table} USING (SELECT DISTINCT ON (id) * FROM s ORDER BY id, a, k, n, w) s ON {} WHEN MATCHED THEN DO NOTHING WHEN NOT MATCHED THEN INSERT (id, a) VALUES (-1000 - s.id - s.w * 1000, s.a) RETURNING t.id, t.a", on.replace(" AND s.w = s2.w", "")),
            ];
            for shape in shapes {
                let result = |sql: &str| {
                    let mut tx = db.begin().unwrap();
                    let mut out: Vec<String> = match tx.query(sql, &[]).and_then(|r| r.map(|r| r.map(|r| format!("{:?}", r.values()))).collect::<Result<Vec<_>, _>>()) {
                        Ok(rows) => rows,
                        Err(e) => return vec![e.sqlstate().to_string()],
                    };
                    out.sort();
                    out.extend(tx.query("SELECT * FROM t ORDER BY id", &[]).unwrap().map(|r| format!("{:?}", r.unwrap().values())));
                    tx.rollback();
                    out
                };
                let (fast, slow) = (shape(&on(true)), shape(&on(false)));
                assert_eq!(result(&fast), result(&slow), "round {round}: {fast}");
            }
        }
        db.check_integrity().unwrap();
    }
}

fn below_pair(round: u64) -> bool {
    round.is_multiple_of(2)
}

/// Warunek tylko na źródle jest sprawdzany przed liczeniem wartości do porównania, a kilka źródeł łączy się po swoich równościach.
#[test]
fn conditions_on_the_source_go_first() {
    let db = Db::memory().unwrap();
    run(&db, &[
        "CREATE TABLE t (id int PRIMARY KEY, v text)",
        "INSERT INTO t SELECT g, 'old' FROM generate_series(1, 100) g",
        "CREATE TABLE s (kind text, txt text)",
        "INSERT INTO s VALUES ('n', '5'), ('x', 'five'), ('n', '7')",
    ]);
    assert_eq!(rows(&db, "UPDATE t SET v = s.txt FROM s WHERE t.id = s.txt::int AND s.kind = 'n' RETURNING t.id"), ["5", "7"]);
    assert_eq!(rows(&db, "DELETE FROM t USING s WHERE s.kind = 'n' AND t.id = s.txt::int RETURNING t.id"), ["5", "7"]);
}

/// Dwie duże tabele: przy porównywaniu każdej pary byłoby 4 mld porównań.
#[test]
fn large_tables_join_quickly() {
    let db = Db::memory().unwrap();
    run(&db, &[
        "CREATE TABLE t (id int PRIMARY KEY, code text, v int DEFAULT 0)",
        "CREATE TABLE s (code text, extra int, v int)",
        "INSERT INTO t (id, code) SELECT g, 'c' || g FROM generate_series(1, 60000) g",
        "INSERT INTO s SELECT 'c' || g, g, g FROM generate_series(1, 60000) g",
    ]);
    assert_eq!(db.execute("UPDATE t SET v = s.v FROM s WHERE t.code = s.code", &[]).unwrap(), 60000);
    assert_eq!(db.execute("UPDATE t SET v = t.v + b.v FROM s a, s b WHERE t.code = a.code AND a.extra = b.extra", &[]).unwrap(), 60000);
    assert_eq!(rows(&db, "SELECT sum(v) FROM t"), ["3600060000"]);
    assert_eq!(db.execute("DELETE FROM t USING s WHERE t.code = s.code AND s.v > 100", &[]).unwrap(), 59900);
}

/// Bez równości trzeba sprawdzić każdą parę, a tego nie widać po odczycie stron, więc limit czasu musi działać w samej pętli.
#[test]
fn comparing_pairs_can_be_interrupted() {
    let db = Db::memory().unwrap();
    run(&db, &["CREATE TABLE t (id int PRIMARY KEY, v int)", "INSERT INTO t SELECT g, 0 FROM generate_series(1, 100000) g"]);
    for sql in [
        "UPDATE t SET v = 1 FROM t s WHERE t.id + s.id < 0",
        "DELETE FROM t USING t s WHERE t.id + s.id < 0",
        "MERGE INTO t USING t s ON t.id + s.id < 0 WHEN MATCHED THEN DELETE",
    ] {
        let start = std::time::Instant::now();
        let limit = std::time::Duration::from_millis(300);
        let e = std::sync::Arc::new(jadeite::Interrupt::default()).run(Some(limit), || db.execute(sql, &[])).unwrap_err();
        assert_eq!(e.sqlstate(), "57014", "{sql}");
        assert!(start.elapsed().as_secs() < 5, "{sql}: {:?}", start.elapsed());
    }
}
