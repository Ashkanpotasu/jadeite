//! `EXPLAIN` dla każdej instrukcji czytającej i zmieniającej dane, `EXPLAIN ANALYZE` i jego opcje.

use jadeite::{Db, Error, Value};

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    for sql in setup {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db
}

fn shop() -> Db {
    db(&[
        "CREATE TABLE cat (id INT PRIMARY KEY, name TEXT)",
        "CREATE TABLE item (id INT PRIMARY KEY, cat_id INT, price INT, note TEXT)",
        "CREATE INDEX item_cat ON item (cat_id)",
        "CREATE TABLE log (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, what TEXT)",
        "INSERT INTO cat SELECT g, 'c' || g FROM generate_series(1, 20) g",
        "INSERT INTO item SELECT g, g % 25, g % 100, 'n' FROM generate_series(1, 5000) g",
    ])
}

fn lines(db: &Db, sql: &str) -> Vec<String> {
    db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}")).map(|r| r.unwrap()[0].to_string()).collect()
}

/// Opis z `ANALYZE` bez czasów, które są za każdym razem inne.
fn measured(db: &Db, sql: &str) -> Vec<String> {
    lines(db, &format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) {sql}"))
}

fn code(db: &Db, sql: &str) -> String {
    match db.query(sql, &[]).map(|mut r| r.try_for_each(|r| r.map(drop))) {
        Err(Error::Sql(e)) | Ok(Err(Error::Sql(e))) => e.code.to_string(),
        r => panic!("{sql}: {:?}", r.map(|_| ())),
    }
}

fn one(db: &Db, sql: &str) -> String {
    db.query(sql, &[]).unwrap().next().unwrap().unwrap()[0].to_string()
}

#[test]
fn changes_are_described_without_running() {
    let db = shop();
    db.execute("CREATE VIEW dear AS SELECT * FROM item WHERE price > 50", &[]).unwrap();
    let cases: &[(&str, &[&str])] = &[
        ("INSERT INTO cat VALUES (100, 'x')", &["Insert on cat", "  ->  Result"]),
        ("INSERT INTO cat VALUES (100, 'x'), (101, 'y')", &["Insert on cat", "  ->  Values Scan  (rows=2)"]),
        ("INSERT INTO cat SELECT id, note FROM item WHERE id < 4", &["Insert on cat", "  ->  Index Scan using item_pkey on item  (rows=3)"]),
        ("UPDATE item SET price = 0 WHERE id = 6", &["Update on item", "  ->  Index Scan using item_pkey on item  (rows=1)"]),
        ("UPDATE item SET price = 0 WHERE note = 'n'", &["Update on item", "  ->  Seq Scan on item  (rows=5000)"]),
        ("UPDATE dear SET price = 60 WHERE cat_id = 3", &["Update on item", "  ->  Index Scan using item_cat on item  (rows=200)"]),
        (
            "UPDATE item SET note = c.name FROM cat c WHERE c.id = item.cat_id AND item.id = 5",
            &["Update on item", "  ->  Index Scan using item_pkey on item  (rows=1)", "  ->  Seq Scan on cat  (rows=20)"],
        ),
        (
            "UPDATE item SET note = c.name FROM cat c WHERE c.id = item.id",
            &["Update on item", "  ->  Index Scan using item_pkey on item", "  ->  Seq Scan on cat  (rows=20)"],
        ),
        (
            "DELETE FROM cat USING item i WHERE i.cat_id = cat.id AND i.id = 5",
            &["Delete on cat", "  ->  Index Scan using cat_pkey on cat", "  ->  Index Scan using item_pkey on item  (rows=1)"],
        ),
        (
            "UPDATE item SET price = (SELECT max(id) FROM cat) WHERE id = 1",
            &["Update on item", "  ->  Index Scan using item_pkey on item  (rows=1)", "  ->  SubPlan (scalar, once)", "        ->  Aggregate", "              ->  Seq Scan on cat  (rows=20)"],
        ),
        ("DELETE FROM item WHERE cat_id = 7 RETURNING id", &["Delete on item", "  ->  Index Scan using item_cat on item  (rows=200)"]),
        ("DELETE FROM log", &["Delete on log", "  Whole Table: cleared at once"]),
        (
            "MERGE INTO item t USING cat s ON t.id = s.id WHEN MATCHED THEN DELETE",
            &["Merge on item", "  ->  Index Scan using item_pkey on item", "  ->  Seq Scan on cat  (rows=20)"],
        ),
        (
            "MERGE INTO item t USING cat s ON t.id = s.id WHEN NOT MATCHED BY SOURCE THEN DELETE",
            &["Merge on item", "  ->  Seq Scan on item  (rows=5000)", "  ->  Seq Scan on cat  (rows=20)"],
        ),
        (
            "MERGE INTO cat t USING item s ON t.id = s.id WHEN MATCHED THEN DELETE",
            &["Merge on cat", "  ->  Seq Scan on cat  (rows=20)", "  ->  Seq Scan on item  (rows=5000)"],
        ),
        (
            "WITH d AS (DELETE FROM item WHERE id < 20 RETURNING *) INSERT INTO log (what) SELECT note FROM d",
            &["Insert on log", "  ->  CTE Scan on d", "  CTE d", "  ->  Delete on item", "        ->  Index Scan using item_pkey on item  (rows=19)"],
        ),
    ];
    let count = || one(&db, "SELECT (SELECT count(*) FROM cat) || ' ' || (SELECT count(*) || ' ' || sum(price) FROM item) || ' ' || (SELECT count(*) FROM log)");
    let before = count();
    // opis nie czeka na pisarza i działa w transakcji tylko do odczytu
    let mut writer = db.begin().unwrap();
    writer.execute("INSERT INTO log (what) VALUES ('waiting')", &[]).unwrap();
    for (sql, want) in cases {
        assert_eq!(lines(&db, &format!("EXPLAIN {sql}")), *want, "{sql}");
        assert!(!db.describe(&format!("EXPLAIN {sql}")).unwrap().writes);
        let read = db.read();
        assert_eq!(read.query(&format!("EXPLAIN {sql}"), &[]).unwrap().count(), want.len());
    }
    writer.rollback();
    assert_eq!(count(), before);
    // sekwencja też zostaje nietknięta (numer 1 zużył wycofany zapis)
    assert_eq!(lines(&db, "EXPLAIN SELECT nextval('log_id_seq')"), ["Result"]);
    db.execute("INSERT INTO log (what) VALUES ('first')", &[]).unwrap();
    assert_eq!(one(&db, "SELECT id FROM log"), "2");
}

#[test]
fn analyze_measures_queries() {
    let db = shop();
    let cases: &[(&str, &[&str])] = &[
        ("SELECT 1 WHERE false", &["Result (actual rows=0.00 loops=1)", "  Rows Removed by Filter: 1"]),
        (
            "SELECT id FROM item WHERE price < 3 LIMIT 5",
            &["Limit (actual rows=5.00 loops=1)", "  ->  Seq Scan on item (actual rows=5.00 loops=1)", "        Rows Removed by Filter: 97"],
        ),
        (
            "SELECT DISTINCT price FROM item LIMIT 5 OFFSET 2",
            &["Limit (actual rows=5.00 loops=1)", "  ->  Unique (actual rows=7.00 loops=1)", "        ->  Seq Scan on item (actual rows=7.00 loops=1)"],
        ),
        (
            "SELECT * FROM cat c JOIN item i ON i.cat_id = c.id WHERE c.id < 4 AND i.price < 10",
            &[
                "Nested Loop (actual rows=150.00 loops=1)",
                "  ->  Index Scan using cat_pkey on cat (actual rows=3.00 loops=1)",
                "  ->  Index Scan using item_cat on item (actual rows=50.00 loops=3)",
                "        Rows Removed by Filter: 150",
            ],
        ),
        (
            "SELECT * FROM cat c RIGHT JOIN item i ON i.price = c.id AND c.name > i.note WHERE i.id < 10",
            &[
                "Hash Join (right) (actual rows=9.00 loops=1)",
                "  Rows Removed by Join Filter: 9",
                "  ->  Seq Scan on cat (actual rows=20.00 loops=1)",
                "  ->  Index Scan using item_pkey on item (actual rows=9.00 loops=1)",
            ],
        ),
        // złączenie układane w innej kolejności niż w tekście: pomiar trafia do właściwej linii
        (
            "SELECT count(*) FROM item i JOIN log l ON l.id = i.price JOIN cat c ON c.id = i.id WHERE c.name = 'c3'",
            &[
                "Aggregate (actual rows=1.00 loops=1)",
                "  ->  Nested Loop (actual rows=0.00 loops=1)",
                "        ->  Nested Loop (actual rows=0.00 loops=1)",
                "              ->  Seq Scan on log (actual rows=0.00 loops=1)",
                "              ->  Seq Scan on cat (never executed)",
                "        ->  Index Scan using item_pkey on item (never executed)",
            ],
        ),
        (
            "SELECT id, (SELECT max(price) FROM item i WHERE i.cat_id = c.id) FROM cat c WHERE EXISTS (SELECT 1 FROM item WHERE cat_id = c.id AND price > 500)",
            &[
                "Seq Scan on cat (actual rows=0.00 loops=1)",
                "  Rows Removed by Filter: 20",
                "  ->  SubPlan (EXISTS, for each row)",
                "        ->  Index Scan using item_cat on item (actual rows=0.00 loops=20)",
                "              Rows Removed by Filter: 200",
                "  ->  SubPlan (scalar, for each row)",
                "        ->  Aggregate (never executed)",
                "              ->  Index Scan using item_cat on item (never executed)",
            ],
        ),
        (
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10) SELECT * FROM n",
            &[
                "CTE Scan on n (actual rows=10.00 loops=1)",
                "  ->  Recursive Union (actual rows=10.00 loops=1)",
                "        ->  Result (actual rows=1.00 loops=1)",
                "        ->  WorkTable Scan (actual rows=0.90 loops=10)",
                "              Rows Removed by Filter: 0",
            ],
        ),
        (
            "SELECT * FROM cat c, LATERAL (SELECT * FROM item WHERE cat_id = c.id ORDER BY price LIMIT 2) x, generate_series(1, 4) g WHERE g > 3",
            &[
                "Nested Loop (actual rows=40.00 loops=1)",
                "  ->  Nested Loop (actual rows=40.00 loops=1)",
                "        ->  Seq Scan on cat (actual rows=20.00 loops=1)",
                "        ->  Subquery Scan (lateral) (actual rows=2.00 loops=20)",
                "              ->  Limit (actual rows=2.00 loops=20)",
                "                    ->  Sort (actual rows=200.00 loops=20)",
                "                          ->  Index Scan using item_cat on item (actual rows=200.00 loops=20)",
                "  ->  Function Scan on generate_series (actual rows=1.00 loops=1)",
                "        Rows Removed by Filter: 3",
            ],
        ),
        (
            "SELECT rank() OVER (ORDER BY price), unnest(ARRAY[1,2]) FROM item WHERE id < 5 UNION SELECT 1, 2",
            &[
                "Append (distinct) (actual rows=8.00 loops=1)",
                "  ->  ProjectSet (actual rows=8.00 loops=1)",
                "        ->  WindowAgg (actual rows=4.00 loops=1)",
                "              ->  Index Scan using item_pkey on item (actual rows=4.00 loops=1)",
                "  ->  Result (actual rows=1.00 loops=1)",
            ],
        ),
    ];
    for (sql, want) in cases {
        assert_eq!(measured(&db, sql), *want, "{sql}");
    }
}

#[test]
fn analyze_runs_changes() {
    let db = shop();
    for sql in [
        "CREATE FUNCTION note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log (what) SELECT name FROM cat WHERE id = NEW.id; RETURN NEW; END $$",
        "CREATE TRIGGER t AFTER INSERT ON cat FOR EACH ROW EXECUTE FUNCTION note()",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    // instrukcje z wyzwalacza nie mieszają się do opisu
    assert_eq!(measured(&db, "INSERT INTO cat VALUES (100, 'x'), (101, 'y')"), ["Insert on cat (actual rows=0.00 loops=1)", "  Tuples: inserted=2", "  ->  Values Scan"]);
    assert_eq!(one(&db, "SELECT count(*) FROM log"), "2");
    assert_eq!(
        measured(&db, "INSERT INTO cat VALUES (100, 'z') ON CONFLICT (id) DO UPDATE SET name = 'z'"),
        ["Insert on cat (actual rows=0.00 loops=1)", "  Tuples: inserted or updated=1", "  ->  Result"]
    );
    assert_eq!(
        measured(&db, "UPDATE item SET price = -1 WHERE cat_id = 7 AND price > 90 RETURNING id"),
        ["Update on item (actual rows=0.00 loops=1)", "  ->  Index Scan using item_cat on item (actual rows=0.00 loops=1)", "        Rows Removed by Filter: 200"]
    );
    assert_eq!(
        measured(&db, "DELETE FROM item WHERE id <= 3 RETURNING id"),
        ["Delete on item (actual rows=3.00 loops=1)", "  Tuples: deleted=3", "  ->  Index Scan using item_pkey on item (actual rows=3.00 loops=1)"]
    );
    assert_eq!(one(&db, "SELECT count(*) FROM item"), "4997");
    assert_eq!(
        measured(
            &db,
            "MERGE INTO item t USING (SELECT id FROM cat WHERE id < 6) s ON t.id = s.id WHEN MATCHED AND t.id = 4 THEN DELETE WHEN MATCHED THEN UPDATE SET price = 0 \
             WHEN NOT MATCHED THEN INSERT VALUES (s.id, 1, 1, 'new')"
        ),
        [
            "Merge on item (actual rows=0.00 loops=1)",
            "  Tuples: inserted=3 updated=1 deleted=1",
            "  ->  Index Scan using item_pkey on item (actual rows=2.00 loops=1)",
            "  ->  Subquery Scan (actual rows=5.00 loops=1)",
            "        ->  Index Scan using cat_pkey on cat (actual rows=5.00 loops=1)",
        ]
    );
    // dopiero wykonanie wie, ile wierszy ma jeden klucz: tu taniej jest przeczytać całą tabelę
    let many = "MERGE INTO item t USING cat s ON t.cat_id = s.id WHEN MATCHED AND t.price > 1000 THEN DELETE";
    assert_eq!(measured(&db, many)[1], "  ->  Seq Scan on item (actual rows=4999.00 loops=1)");
    assert_eq!(
        measured(&db, "WITH d AS (DELETE FROM item WHERE id < 20 RETURNING *), i AS (INSERT INTO log (what) SELECT note FROM d RETURNING id) SELECT count(*) FROM i"),
        [
            "Aggregate (actual rows=1.00 loops=1)",
            "  ->  CTE Scan on i (actual rows=18.00 loops=1)",
            "  CTE d",
            "  ->  Delete on item (actual rows=18.00 loops=1)",
            "        Tuples: deleted=18",
            "        ->  Index Scan using item_pkey on item (actual rows=18.00 loops=1)",
            "  CTE i",
            "  ->  Insert on log (actual rows=18.00 loops=1)",
            "        Tuples: inserted=18",
            "        ->  CTE Scan on d (actual rows=18.00 loops=1)",
        ]
    );
    assert_eq!(measured(&db, "DELETE FROM log"), ["Delete on log (actual rows=0.00 loops=1)", "  Tuples: deleted=20", "  Whole Table: cleared at once"]);
    assert_eq!(one(&db, "SELECT count(*) FROM log"), "0");
    db.check_integrity().unwrap();
}

/// Widok z wyzwalaczami `INSTEAD OF`: wiersze daje jego zapytanie.
#[test]
fn instead_of_views_describe_their_query() {
    let db = shop();
    for sql in [
        "CREATE VIEW v AS SELECT c.id, i.price FROM cat c JOIN item i ON i.id = c.id",
        "CREATE FUNCTION skip() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
        "CREATE TRIGGER t INSTEAD OF UPDATE ON v FOR EACH ROW EXECUTE FUNCTION skip()",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    let sql = "UPDATE v SET price = 1 WHERE id = 3";
    let plan = lines(&db, &format!("EXPLAIN {sql}"));
    assert_eq!(plan[..2], ["Update on v", "  ->  Subquery Scan on v"]);
    let real = measured(&db, sql);
    assert_eq!(real[..3], ["Update on v (actual rows=0.00 loops=1)", "  Tuples: updated=1", "  ->  Subquery Scan on v (actual rows=1.00 loops=1)"]);
    assert!(real.iter().all(|l| !l.contains("never")), "{real:?}");
}

#[test]
fn options() {
    let db = shop();
    let q = "SELECT * FROM cat WHERE id = 1";
    let plain = ["Index Scan using cat_pkey on cat  (rows=1)"];
    assert_eq!(lines(&db, &format!("EXPLAIN (FORMAT TEXT) {q}")), plain);
    assert_eq!(lines(&db, &format!("EXPLAIN (ANALYZE false, COSTS on) {q}")), plain);
    assert_eq!(lines(&db, &format!("EXPLAIN (COSTS off) {q}")), ["Index Scan using cat_pkey on cat"]);
    let summary = lines(&db, &format!("EXPLAIN (SUMMARY) {q}"));
    assert!(summary.len() == 2 && summary[1].starts_with("Planning Time: ") && summary[1].ends_with(" ms"), "{summary:?}");
    for form in ["ANALYZE", "ANALYSE", "(ANALYZE)", "(analyze 1, timing 'on')"] {
        let out = lines(&db, &format!("EXPLAIN {form} {q}"));
        assert!(out[0].starts_with("Index Scan using cat_pkey on cat  (rows=1) (actual time=") && out[0].ends_with(" rows=1.00 loops=1)"), "{out:?}");
        assert!(out[1].starts_with("Planning Time: ") && out[2].starts_with("Execution Time: ") && out.len() == 3, "{out:?}");
    }
    for (sql, want) in [
        ("EXPLAIN (NOPE) SELECT 1", "42601"),
        ("EXPLAIN (ANALYZE maybe) SELECT 1", "42601"),
        ("EXPLAIN (TIMING) SELECT 1", "22023"),
        ("EXPLAIN (FORMAT JSON) SELECT 1", "0A000"),
        ("EXPLAIN (FORMAT word) SELECT 1", "22023"),
        ("EXPLAIN (BUFFERS) SELECT 1", "0A000"),
        ("EXPLAIN VERBOSE SELECT 1", "0A000"),
        ("EXPLAIN ANALYZE VERBOSE SELECT 1", "0A000"),
        ("EXPLAIN CREATE TABLE x (a INT)", "42601"),
        ("EXPLAIN ANALYZE EXPLAIN SELECT 1", "42601"),
        ("EXPLAIN DELETE FROM nope", "42P01"),
        ("EXPLAIN UPDATE cat SET nope = 1", "42703"),
        ("EXPLAIN ANALYZE INSERT INTO cat VALUES (1, 'x')", "23505"),
        ("EXPLAIN ANALYZE SELECT 1 / (id - 1) FROM cat", "22012"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    // po błędzie zwykłe zapytanie nie jest już mierzone, a następny opis zaczyna od zera
    assert_eq!(one(&db, "SELECT count(*) FROM cat"), "20");
    assert_eq!(lines(&db, &format!("EXPLAIN {q}")), plain);
}

#[test]
fn analyze_follows_transaction_rules() {
    let db = shop();
    let read_only = |sql: &str| match db.read().query(sql, &[]) {
        Err(Error::Sql(e)) => e.code.to_string(),
        r => panic!("{sql}: {:?}", r.map(|_| ())),
    };
    assert_eq!(read_only("EXPLAIN ANALYZE DELETE FROM cat"), "25006");
    assert_eq!(read_only("EXPLAIN ANALYZE WITH d AS (DELETE FROM cat RETURNING id) SELECT * FROM d"), "25006");
    assert_eq!(read_only("EXPLAIN ANALYZE SELECT * FROM cat FOR UPDATE"), "25006");
    assert_eq!(db.read().query("EXPLAIN ANALYZE SELECT * FROM cat", &[]).unwrap().count(), 3);
    for (sql, writes) in [("EXPLAIN ANALYZE SELECT 1", false), ("EXPLAIN ANALYZE DELETE FROM cat", true), ("EXPLAIN ANALYZE SELECT nextval('log_id_seq')", true)] {
        let info = db.describe(sql).unwrap();
        assert!(info.returns_rows && info.writes == writes, "{sql}");
    }

    // w transakcji widać jej zmiany, a rollback cofa także to, co zmienił EXPLAIN ANALYZE
    let mut tx = db.begin().unwrap();
    tx.query("EXPLAIN ANALYZE DELETE FROM item WHERE id = $1", &[Value::Integer(5)]).unwrap();
    assert_eq!(tx.query("EXPLAIN (ANALYZE, TIMING off) SELECT * FROM item WHERE id = 5", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "Index Scan using item_pkey on item  (rows=1) (actual rows=0.00 loops=1)");
    tx.rollback();
    assert_eq!(one(&db, "SELECT count(*) FROM item WHERE id = 5"), "1");

    // `execute` nie oddaje wierszy, więc odmawia i niczego nie zmienia
    assert_eq!(db.execute("EXPLAIN ANALYZE DELETE FROM item", &[]).unwrap_err().sqlstate(), "0100E");
    assert_eq!(one(&db, "SELECT count(*) FROM item"), "5000");

    // funkcja, która zapisuje, i sekwencja działają naprawdę
    db.execute("CREATE FUNCTION put() RETURNS int LANGUAGE sql AS $$ INSERT INTO log (what) VALUES ('f') RETURNING id $$", &[]).unwrap();
    assert_eq!(measured(&db, "SELECT put()"), ["Result (actual rows=1.00 loops=1)"]);
    assert_eq!(lines(&db, "EXPLAIN SELECT put()"), ["Result"]);
    measured(&db, "SELECT nextval('log_id_seq')");
    db.execute("INSERT INTO log (what) VALUES ('last')", &[]).unwrap();
    assert_eq!(one(&db, "SELECT string_agg(id::text, ',') FROM log"), "1,3");
}

/// `MERGE` z małym źródłem nie czyta całej tabeli.
#[test]
fn merge_reads_only_matching_keys() {
    let db = shop();
    for sql in ["CREATE UNIQUE INDEX item_pair ON item (price, id)", "CREATE INDEX item_low ON item (note) WHERE price < 5", "UPDATE item SET note = 'k' || id"] {
        db.execute(sql, &[]).unwrap();
    }
    for (on, want) in [
        ("t.id = s.id", "  ->  Index Scan using item_pkey on item (actual rows=2.00 loops=1)"),
        ("t.id = s.id AND t.price = s.id", "  ->  Index Scan using item_pkey on item (actual rows=2.00 loops=1)"),
        ("t.price = 3 AND t.note = 'k' || s.id", "  ->  Index Scan using item_low on item (actual rows=2.00 loops=1)"),
        ("t.note = 'k' || s.id", "  ->  Seq Scan on item (actual rows=5000.00 loops=1)"),
        ("t.id < s.id", "  ->  Seq Scan on item (actual rows=5000.00 loops=1)"),
    ] {
        let sql = format!("MERGE INTO item t USING (VALUES (3), (4), (3), (NULL)) s(id) ON {on} WHEN MATCHED THEN DO NOTHING");
        assert_eq!(measured(&db, &sql)[1], want, "{on}");
    }
}
