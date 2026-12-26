//! Ograniczenie `EXCLUDE` i indeks zakresów `USING gist` (0.12.0, 24d). Losowe testy: `JADEITE_EXCLUDE_ROUNDS` i `JADEITE_EXCLUDE_SEED`.

use jadeite::{Db, Error, IndexMethod, Value};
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
    if !["SELECT", "WITH", "EXPLAIN"].iter().any(|w| sql.starts_with(w)) {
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

const BOOKING: &str = "CREATE TABLE booking (id int PRIMARY KEY, room int, during daterange, CONSTRAINT no_overlap EXCLUDE USING gist (room WITH =, during WITH &&))";

#[test]
fn overlapping_rows_are_rejected() {
    let db = db(&["CREATE EXTENSION IF NOT EXISTS btree_gist", BOOKING]);
    run(&db, &["INSERT INTO booking VALUES (1, 1, '[2026-01-01,2026-01-05)'), (2, 1, '[2026-01-05,2026-01-07)'), (3, 2, '[2026-01-01,2026-02-01)')"]);
    assert_eq!(
        error(&db, "INSERT INTO booking VALUES (4, 1, '[2026-01-04,2026-01-05)')"),
        "23P01 conflicting key value violates exclusion constraint \"no_overlap\" / Key (room, during)=(1, [2026-01-04,2026-01-05)) \
         conflicts with existing key (room, during)=(1, [2026-01-01,2026-01-05))."
    );
    // konflikt w jednej instrukcji, także przy UPDATE, COPY i MERGE
    for sql in [
        "INSERT INTO booking VALUES (4, 3, '(,)'), (5, 3, '[2026-01-01,2026-01-02)')",
        "UPDATE booking SET room = 1 WHERE id = 3",
        "UPDATE booking SET during = during + '[2026-01-01,2026-01-06)' WHERE id = 1",
        "MERGE INTO booking b USING (VALUES (9)) AS s(i) ON b.id = s.i WHEN NOT MATCHED THEN INSERT VALUES (9, 2, '[2026-01-09,)')",
    ] {
        assert!(error(&db, sql).starts_with("23P01 "), "{sql}");
        db.check_integrity().unwrap();
    }
    // NULL i pusty zakres z niczym nie zachodzą, a własny wiersz sam sobie nie przeszkadza
    run(&db, &[
        "INSERT INTO booking VALUES (4, 1, 'empty'), (5, 1, 'empty'), (6, NULL, '(,)'), (7, NULL, '(,)'), (8, 1, NULL)",
        "UPDATE booking SET during = '[2026-01-02,2026-01-04)' WHERE id = 1",
        "UPDATE booking SET id = id + 100",
        "DELETE FROM booking WHERE id = 101",
        "INSERT INTO booking VALUES (1, 1, '(,2026-01-05)')",
    ]);
    db.check_integrity().unwrap();
    assert_eq!(rows(&db, "SELECT count(*) FROM booking"), ["8"]);
    assert_eq!(rows(&db, "SELECT constraint_name FROM information_schema.table_constraints WHERE table_name = 'booking'"), ["booking_pkey"]);
    assert_eq!(db.indexes().unwrap().iter().map(|i| (i.method.clone(), i.unique)).collect::<Vec<_>>(), [(IndexMethod::BTree, true), (IndexMethod::Gist, false)]);
}

#[test]
fn on_conflict() {
    let db = db(&[BOOKING, "INSERT INTO booking VALUES (1, 1, '[2026-01-01,2026-01-05)')"]);
    for target in ["", "ON CONSTRAINT no_overlap"] {
        let sql = format!("INSERT INTO booking VALUES (2, 1, '[2026-01-03,2026-01-09)') ON CONFLICT {target} DO NOTHING");
        assert_eq!(rows(&db, &sql), ["0"]);
    }
    assert_eq!(rows(&db, "INSERT INTO booking VALUES (2, 7, '(,)'), (3, 7, '(,)') ON CONFLICT DO NOTHING"), ["1"]);
    assert!(error(&db, "INSERT INTO booking VALUES (3, 1, '(,)') ON CONFLICT ON CONSTRAINT no_overlap DO UPDATE SET room = 2").starts_with("42809 "));
    assert!(error(&db, "INSERT INTO booking VALUES (3, 1, '(,)') ON CONFLICT (room, during) DO NOTHING").starts_with("42P10 "));
    assert!(error(&db, "INSERT INTO booking VALUES (3, 1, '(,)') ON CONFLICT (id) DO NOTHING").starts_with("23P01 "));
}

#[test]
fn adding_dropping_and_copying() {
    let db = db(&[
        "CREATE TABLE t (a int, r int4range, on_ boolean DEFAULT true)",
        "INSERT INTO t VALUES (1, '[1,5)'), (1, '[4,9)'), (2, '[1,5)')",
    ]);
    assert_eq!(
        error(&db, "ALTER TABLE t ADD EXCLUDE USING gist (a WITH =, r WITH &&)"),
        "23P01 could not create exclusion constraint \"t_a_r_excl\" / Key (a, r)=(1, [1,5)) conflicts with key (a, r)=(1, [4,9))."
    );
    run(&db, &[
        "UPDATE t SET on_ = false WHERE r = '[4,9)'",
        "ALTER TABLE t ADD CONSTRAINT x EXCLUDE USING gist (a gist_int4_ops WITH OPERATOR(pg_catalog.=), r range_ops WITH &&) WITH (fillfactor = 70) WHERE (on_)",
        "CREATE TABLE copy (LIKE t INCLUDING ALL)",
        "INSERT INTO copy SELECT * FROM t",
        "COMMENT ON CONSTRAINT x ON t IS 'one at a time'",
    ]);
    assert!(error(&db, "INSERT INTO copy VALUES (1, '[2,3)')").contains("\"copy_a_r_excl\""));
    assert!(error(&db, "UPDATE t SET on_ = true").starts_with("23P01 "));
    assert_eq!(error(&db, "DROP INDEX x"), "2BP01 cannot drop index x because constraint x on table t requires it");
    assert!(error(&db, "ALTER TABLE t ADD CONSTRAINT x CHECK (a > 0)").starts_with("42710 "));
    // zmiany tabeli budują indeks od nowa albo tylko poprawiają numery kolumn
    run(&db, &["ALTER TABLE t ADD COLUMN n int DEFAULT 1", "ALTER TABLE t ALTER COLUMN a TYPE bigint", "ALTER TABLE t RENAME COLUMN r TO span", "REINDEX TABLE t"]);
    assert!(error(&db, "INSERT INTO t VALUES (1, '[2,3)')").contains("Key (a, span)=(1, [2,3))"));
    assert!(error(&db, "ALTER TABLE t ALTER COLUMN span TYPE int USING 1").starts_with("42883 "));
    db.check_integrity().unwrap();
    run(&db, &["ALTER TABLE t DROP CONSTRAINT x", "INSERT INTO t VALUES (1, '[2,3)')", "ALTER TABLE copy DROP COLUMN r", "INSERT INTO copy VALUES (1), (1)"]);
    db.check_integrity().unwrap();
}

#[test]
fn definition_errors() {
    let db = db(&["CREATE TABLE t (a int, r int4range, j jsonb, v tsvector)"]);
    for (part, code) in [
        ("(r WITH &&)", "42809"),
        ("USING btree (a WITH <>)", "42809"),
        ("USING gist (r WITH <>)", "42809"),
        ("USING gist (r WITH @>)", "42809"),
        ("USING gist (a WITH &&)", "42883"),
        ("USING gist (j WITH =)", "42704"),
        ("USING gist (v WITH =)", "42809"),
        ("USING gist (a DESC WITH =)", "0A000"),
        ("USING gin (r WITH &&)", "0A000"),
        ("USING tree (r WITH &&)", "42704"),
        ("USING gist (z WITH =)", "42703"),
        ("USING gist (r text_ops WITH &&)", "42704"),
        ("USING gist (a range_ops WITH =)", "42804"),
        ("USING gist (int4range(a, (random() * 5)::int) WITH &&)", "42P17"),
        ("USING gist (r)", "42601"),
    ] {
        let sql = format!("ALTER TABLE t ADD EXCLUDE {part}");
        assert!(error(&db, &sql).starts_with(code), "{sql}: {}", error(&db, &sql));
    }
    assert!(error(&db, "ALTER TABLE t ADD EXCLUDE USING gist (r WITH &&) NOT VALID").starts_with("0A000 "));
    assert!(error(&db, "CREATE UNIQUE INDEX ON t USING gist (r)").starts_with("0A000 "));
    assert!(error(&db, "CREATE TABLE p (id int, v daterange, PRIMARY KEY (id, v WITHOUT OVERLAPS))").starts_with("0A000 "));
    // `exclude` i `period` to nadal zwykłe nazwy
    run(&db, &["CREATE TABLE named (exclude int, period int, UNIQUE (period), PRIMARY KEY (exclude))"]);
}

#[test]
fn other_operators() {
    let db = db(&[
        // jeden rodzaj zwierząt w klatce
        "CREATE TABLE zoo (cage int, animal text COLLATE \"und-x-icu\", EXCLUDE USING gist (cage WITH =, animal WITH <>))",
        "INSERT INTO zoo VALUES (1, 'lion'), (1, 'lion'), (2, 'zebra')",
        "CREATE TABLE near (r numrange, EXCLUDE USING gist (r WITH -|-))",
        "INSERT INTO near VALUES ('[1,5)'), ('[2,3]'), ('(5,6)')",
        "CREATE TABLE same (r int4range, n numeric, EXCLUDE USING gist (r WITH =), EXCLUDE USING hash (n WITH =))",
        "INSERT INTO same VALUES ('[1,5)', 1), ('[1,4)', 2), ('empty', 3), (NULL, NULL), (NULL, NULL)",
        "CREATE TABLE made (a int, len int, EXCLUDE USING gist (int4range(a, a + len) WITH &&))",
        "INSERT INTO made VALUES (1, 5), (6, 2)",
        "CREATE TABLE many (m int4multirange, EXCLUDE USING gist (m WITH &&))",
        "INSERT INTO many VALUES ('{[1,3),[7,9)}'), (multirange(int4range(3, 7))), ('{}'), ('{}')",
    ]);
    for (sql, name) in [
        ("INSERT INTO zoo VALUES (1, 'zebra')", "zoo_cage_animal_excl"),
        ("INSERT INTO near VALUES ('[5,5]')", "near_r_excl"),
        ("INSERT INTO same VALUES ('[1,4]', 9)", "same_r_excl"),
        ("INSERT INTO same VALUES ('empty', 9)", "same_r_excl"),
        ("INSERT INTO same VALUES ('[1,9]', 2.00)", "same_n_excl"),
        ("INSERT INTO made VALUES (3, 1)", "made_int4range_excl"),
        ("INSERT INTO many VALUES ('{[0,1),[8,20)}')", "many_m_excl"),
    ] {
        let e = error(&db, sql);
        assert!(e.starts_with("23P01 ") && e.contains(name), "{sql}: {e}");
    }
    db.check_integrity().unwrap();
}

#[test]
fn deferrable() {
    let db = db(&["CREATE TABLE t (id int PRIMARY KEY, r int4range, k int, CONSTRAINT x EXCLUDE USING gist (k WITH =, r WITH &&) DEFERRABLE INITIALLY DEFERRED)"]);
    run(&db, &["INSERT INTO t VALUES (1, '[1,5)', 1), (2, '[5,9)', 1)"]);
    let mut tx = db.begin().unwrap();
    tx.execute("UPDATE t SET r = '[5,9)' WHERE id = 1", &[]).unwrap();
    tx.execute("UPDATE t SET r = '[1,5)' WHERE id = 2", &[]).unwrap();
    tx.execute("INSERT INTO t VALUES (3, '(,)', 1)", &[]).unwrap();
    tx.execute("DELETE FROM t WHERE id = 3", &[]).unwrap();
    tx.commit().unwrap();
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (3, '[4,6)', 1)", &[]).unwrap();
    assert!(tx.execute("SET CONSTRAINTS x IMMEDIATE", &[]).unwrap_err().to_string().contains("conflicting key value violates exclusion constraint \"x\""));
    tx.rollback();
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (3, '[4,6)', 1)", &[]).unwrap();
    assert_eq!(tx.commit().unwrap_err().sqlstate(), "23P01");
    assert!(error(&db, "INSERT INTO t VALUES (3, '[4,6)', 1)").starts_with("23P01 "));
    assert!(error(&db, "INSERT INTO t VALUES (3, '[4,6)', 1) ON CONFLICT DO NOTHING").starts_with("55000 "));
    assert!(!db.indexes().unwrap().iter().any(|i| i.name == "x" && i.unique));
    assert_eq!(rows(&db, "SELECT id, r FROM t ORDER BY id"), ["1|[5,9)", "2|[1,5)"]);
    db.check_integrity().unwrap();
}

#[test]
fn queries_use_the_index() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, room int, r tstzrange, n numrange)",
        "INSERT INTO t SELECT g, g % 10, tstzrange('2026-01-01'::timestamptz + g * interval '1 hour', '2026-01-01'::timestamptz + (g + 2) * interval '1 hour'), numrange(g, g + 0.5) FROM generate_series(1, 5000) g",
        "CREATE INDEX by_time ON t USING gist (r)",
        "CREATE INDEX by_room ON t USING gist (room, n)",
        "CREATE INDEX part ON t USING gist (numrange(id, id + 1)) WHERE room = 3",
    ]);
    for (cond, index) in [
        ("r && '[2026-01-10 00:00+00,2026-01-10 02:00+00)'", "by_time"),
        ("r @> '2026-01-10 00:00+00'::timestamptz", "by_time"),
        ("r <@ '[2026-01-10 00:00+00,2026-01-10 05:00+00)'", "by_time"),
        ("r << '[2026-01-01 05:00+00,)'", "by_time"),
        ("r = '[2026-01-10 00:00+00,2026-01-10 02:00+00)'", "by_time"),
        ("'[2026-01-10 00:00+00,2026-01-10 02:00+00)' -|- r", "by_time"),
        ("room = 3 AND n && '[3.5,20)'", "by_room"),
        ("room = 3 AND numrange(id, id + 1) @> 43.0", "part"),
    ] {
        let plan = rows(&db, &format!("EXPLAIN SELECT id FROM t WHERE {cond}"));
        assert!(plan.iter().any(|l| l.contains(&format!("using {index} "))), "{cond}: {plan:?}");
        let found = rows(&db, &format!("SELECT id FROM t WHERE {cond} ORDER BY id"));
        assert!(!found.is_empty(), "{cond}");
        // `coalesce` zasłania kolumnę przed planerem
        let hidden = cond.replace("id, id", "id + 0, id").replace("r ", "coalesce(r) ").replace("-|- r", "-|- coalesce(r)").replace("AND n ", "AND coalesce(n) ");
        assert_eq!(found, rows(&db, &format!("SELECT id FROM t WHERE {hidden} ORDER BY id")), "{cond}");
    }
    assert!(!rows(&db, "EXPLAIN SELECT id FROM t WHERE r @> 'empty'")[0].contains("by_time"));
}

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.next(list.len() as u64) as usize]
    }
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Zakres jako literał: krótkie i długie, bez granic, puste, blisko skrajnych wartości typu.
fn range(rng: &mut Rng, ty: &str) -> String {
    let value = |rng: &mut Rng, wide: bool| -> String {
        let n = rng.next(40) as i64 - 20;
        match ty {
            "int4range" | "int4multirange" => match rng.next(30) {
                0 => "2147483646".into(),
                1 => "-2147483648".into(),
                _ => (if wide { n * 1000 } else { n }).to_string(),
            },
            "numrange" => match rng.next(30) {
                0 => format!("{n}e300"),
                1 => format!("{n}e-300"),
                // różnice, których f64 nie widzi
                2..=6 => format!("{n}.0000000000000000000{}", rng.next(4)),
                _ => format!("{n}.{}", rng.next(3) * 5),
            },
            _ => format!("2026-01-{:02} {:02}:00", rng.next(28) + 1, rng.next(24)),
        }
    };
    let one = |rng: &mut Rng| loop {
        let wide = rng.next(6) == 0;
        let (a, b) = (value(rng, wide), value(rng, wide));
        let (a, b) = (if rng.next(12) == 0 { "" } else { &a }, if rng.next(12) == 0 { "" } else { &b });
        let s = format!("{}{a},{b}{}", rng.pick(&["[", "("]), rng.pick(&[")", ")", "]"]));
        let single = ty.replace("multi", "");
        if Db::memory().unwrap().query(&format!("SELECT '{s}'::{single}"), &[]).is_ok_and(|r| r.collect::<Result<Vec<_>, _>>().is_ok()) {
            return s;
        }
    };
    match (ty, rng.next(12)) {
        ("int4multirange", 0) => "'{}'".into(),
        ("int4multirange", _) => {
            let n = rng.next(3) + 1;
            format!("'{{{}}}'", (0..n).map(|_| one(rng)).filter(|s| s != "empty").collect::<Vec<_>>().join(","))
        }
        (_, 0) => "'empty'".into(),
        (_, 1) => "NULL".into(),
        _ => format!("'{}'", one(rng)),
    }
}

/// Losowe zapisy: ograniczenie odrzuca wiersz dokładnie wtedy, gdy warunek policzony wprost na wszystkich wierszach znajduje konflikt,
/// a zapytania z indeksem dają to samo co bez niego.
#[test]
fn constraint_and_index_match_a_full_scan() {
    let mut rng = Rng(env("JADEITE_EXCLUDE_SEED", 0x9E37_79B9_7F4A_7C15) | 1);
    for round in 0..env("JADEITE_EXCLUDE_ROUNDS", if cfg!(debug_assertions) { 6 } else { 24 }) {
        let ty = ["int4range", "numrange", "tsrange", "int4multirange"][round as usize % 4];
        let op = rng.pick(&["&&", "&&", "&&", "-|-", "="]);
        let kop = rng.pick(&["=", "=", "<>"]);
        let on = rng.next(4) == 0;
        let db = db(&[
            &format!("CREATE TABLE plain (id int PRIMARY KEY, k int, r {ty}, ok boolean)"),
            &format!("CREATE TABLE t (id int PRIMARY KEY, k int, r {ty}, ok boolean, CONSTRAINT x EXCLUDE USING gist (k WITH {kop}, r WITH {op}){})", if on { " WHERE (ok)" } else { "" }),
            &format!("CREATE TABLE idx (id int PRIMARY KEY, k int, r {ty}, ok boolean)"),
            "CREATE INDEX i1 ON idx USING gist (r)",
            "CREATE INDEX i2 ON idx USING gist (k, r)",
        ]);
        let (mut accepted, mut refused) = (0, 0);
        for id in 0..120 {
            let (r, k, ok) = (range(&mut rng, ty), rng.pick(&["1", "1", "2", "NULL"]), rng.pick(&["true", "true", "false"]));
            run(&db, &[&format!("INSERT INTO idx VALUES ({id}, {k}, {r}, {ok})")]);
            let old = if rng.next(4) == 0 && accepted > 0 { rows(&db, "SELECT id FROM plain ORDER BY id DESC LIMIT 1").pop() } else { None };
            let part = if on { format!("ok AND {ok}") } else { "true".into() };
            let clash = format!("SELECT count(*) > 0 FROM plain WHERE k {kop} {k} AND r {op} {r}::{ty} AND {part} AND id <> {}", old.as_deref().unwrap_or("-1"));
            let clash = rows(&db, &clash) == ["t"] || rows(&db, &clash) == ["true"];
            let write = |t: &str| match &old {
                Some(old) => format!("UPDATE {t} SET k = {k}, r = {r}, ok = {ok} WHERE id = {old}"),
                None => format!("INSERT INTO {t} VALUES ({id}, {k}, {r}, {ok})"),
            };
            match try_rows(&db, &write("t")) {
                Ok(_) => assert!(!clash, "round {round}: {} should have failed", write("t")),
                Err(Error::Sql(e)) if e.code == "23P01" => assert!(clash, "round {round}: {}: {e:?}", write("t")),
                Err(e) => panic!("{}: {e}", write("t")),
            }
            if clash {
                refused += 1;
            } else {
                accepted += 1;
                run(&db, &[&write("plain")]);
            }
            if id % 5 == 0 {
                let c = range(&mut rng, ty);
                for o in ["&&", "@>", "<@", "=", "<<", ">>", "&<", "&>", "-|-"] {
                    for (a, b) in [("r".to_string(), format!("{c}::{ty}")), (format!("{c}::{ty}"), "r".to_string())] {
                        for and in ["", " AND k = 1"] {
                            let with = format!("SELECT id FROM idx WHERE {a} {o} {b}{and} ORDER BY id");
                            let (a, b) = (a.replace('r', "coalesce(r)").replace("coalesce(r)ange", "range"), b.replace('r', "coalesce(r)").replace("coalesce(r)ange", "range"));
                            let without = format!("SELECT id FROM idx WHERE {a} {o} {b}{} ORDER BY id", and.replace(" k ", " k + 0 "));
                            assert_eq!(rows(&db, &with), rows(&db, &without.replace("multicoalesce(r)", "multir")), "round {round}: {with}");
                        }
                    }
                }
            }
        }
        assert!(accepted > 3 && (refused > 0 || op != "&&"), "round {round}: {ty} {kop} {op}: {accepted}/{refused}");
        assert_eq!(rows(&db, "SELECT * FROM t ORDER BY id"), rows(&db, "SELECT * FROM plain ORDER BY id"));
        db.check_integrity().unwrap();
    }
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format28_exclusion.jdt")
}

/// Uruchamiane ręcznie, gdy zmienia się format: `cargo test --test exclusion write_format28 -- --ignored`.
#[test]
#[ignore]
fn write_format28_exclusion() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    run(&db, &[
        "CREATE TABLE t (id int PRIMARY KEY, room text, r tsrange, n numrange, m int4multirange, CONSTRAINT x EXCLUDE USING gist (room WITH =, r WITH &&) WHERE (id < 100),
            CONSTRAINT y EXCLUDE USING gist (m WITH &&) DEFERRABLE)",
        "INSERT INTO t VALUES (1, 'a', '[2026-01-01 10:00,2026-01-01 12:00)', '[1.5,2]', '{[1,3)}'), (2, 'a', '[2026-01-01 12:00,)', '(,-1)', '{[5,8),[10,12)}'),
            (3, 'b', '(,2027-01-01 00:00)', '(,)', '{}'), (4, NULL, '(,)', 'empty', NULL)",
        "CREATE INDEX z ON t USING gist (n)",
    ]);
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format28_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-exclusion-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    for _ in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert!(error(&db, "INSERT INTO t VALUES (9, 'a', '[2026-01-01 11:00,2026-01-01 11:30)')").contains("\"x\""));
        assert!(error(&db, "INSERT INTO t VALUES (9, 'a', NULL, NULL, '{[7,8)}')").contains("\"y\""));
        assert_eq!(rows(&db, "SELECT id FROM t WHERE n && '[1.9,1.95]' ORDER BY id"), ["1", "3"]);
        run(&db, &["INSERT INTO t VALUES (100, 'a', '[2026-01-01 11:00,2026-01-01 11:30)')", "DELETE FROM t WHERE id = 100", "REINDEX TABLE t", "VACUUM"]);
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

/// Wiersz z NULL-em w jednej części nie ma wpisu, więc warunek tylko na drugiej nie może iść przez indeks.
#[test]
fn rows_without_an_entry_are_found() {
    let db = Db::memory().unwrap();
    for sql in [
        "CREATE TABLE t (id int PRIMARY KEY, a int, r int4range)",
        "INSERT INTO t SELECT g, g % 50, CASE WHEN g % 2 = 0 THEN int4range(g, g + 1) END FROM generate_series(1, 5000) g",
        "CREATE INDEX i ON t USING gist (a, r)",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    let one = |sql: &str| db.query(sql, &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    assert_eq!(one("SELECT count(*) FROM t WHERE a = 1"), "100");
    assert_eq!(one("SELECT count(*) FROM t WHERE a = 2 AND r IS NOT NULL"), "100");
    assert!(one("EXPLAIN SELECT id FROM t WHERE a = 2 AND r IS NOT NULL").contains("using i "));
    assert!(!one("EXPLAIN SELECT id FROM t WHERE a = 2").contains("using i "));
    // kolumna NOT NULL: każdy wiersz ma wpis
    db.execute("DELETE FROM t WHERE r IS NULL", &[]).unwrap();
    db.execute("ALTER TABLE t ALTER r SET NOT NULL", &[]).unwrap();
    assert!(one("EXPLAIN SELECT id FROM t WHERE a = 2").contains("using i "));
    assert_eq!(one("SELECT count(*) FROM t WHERE a = 2"), "100");
}
