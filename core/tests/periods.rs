//! Klucze z okresem ważności (0.14.0, 26e): `PRIMARY KEY`/`UNIQUE (..., okres WITHOUT OVERLAPS)` i `FOREIGN KEY (..., PERIOD okres)`.
//! Losowe testy: `JADEITE_PERIOD_ROUNDS` i `JADEITE_PERIOD_SEED`.

use jadeite::{Db, Error, IndexMethod, Options, Value};
use std::path::PathBuf;
use std::time::Duration;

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

const PRICE: &str = "CREATE TABLE price (item int, valid daterange, amount int, PRIMARY KEY (item, valid WITHOUT OVERLAPS))";
const SALE: &str = "CREATE TABLE sale (id int PRIMARY KEY, item int, during daterange, CONSTRAINT priced FOREIGN KEY (item, PERIOD during) REFERENCES price (item, PERIOD valid))";

#[test]
fn key_without_overlaps() {
    let db = db(&[PRICE, "INSERT INTO price VALUES (1, '[2026-01-01,2026-02-01)', 10), (1, '[2026-02-01,)', 12), (2, '(,)', 5)"]);
    assert_eq!(
        error(&db, "INSERT INTO price VALUES (1, '[2026-01-31,2026-02-02)', 0)"),
        "23P01 conflicting key value violates exclusion constraint \"price_pkey\" / Key (item, valid)=(1, [2026-01-31,2026-02-02)) \
         conflicts with existing key (item, valid)=(1, [2026-01-01,2026-02-01))."
    );
    let empty = "23514 empty WITHOUT OVERLAPS value found in column \"valid\" in relation \"price\"";
    for (sql, expected) in [
        ("INSERT INTO price VALUES (3, 'empty', 0)", empty),
        ("UPDATE price SET valid = 'empty' WHERE item = 2", empty),
        ("INSERT INTO price VALUES (3, 'empty', 0) ON CONFLICT DO NOTHING", empty),
        ("INSERT INTO price VALUES (NULL, '(,)', 0)", "23502 null value in column \"item\""),
        ("INSERT INTO price VALUES (3, NULL, 0)", "23502 null value in column \"valid\""),
        ("UPDATE price SET item = 1 WHERE item = 2", "23P01 "),
        ("INSERT INTO price VALUES (1, '(,)', 0) ON CONFLICT (item, valid) DO NOTHING", "42P10 "),
        ("INSERT INTO price VALUES (1, '(,)', 0) ON CONFLICT ON CONSTRAINT price_pkey DO UPDATE SET amount = 1", "42809 "),
        ("ALTER TABLE price ALTER COLUMN valid DROP NOT NULL", "42P16 column \"valid\" is in a primary key"),
        ("ALTER TABLE price ADD PRIMARY KEY (amount)", "42P16 multiple primary keys"),
        ("DROP INDEX price_pkey", "2BP01 "),
    ] {
        assert!(error(&db, sql).starts_with(expected), "{sql}: {}", error(&db, sql));
        db.check_integrity().unwrap();
    }
    assert_eq!(rows(&db, "INSERT INTO price VALUES (1, '(,)', 0) ON CONFLICT ON CONSTRAINT price_pkey DO NOTHING"), ["0"]);
    // zmiana wszystkich wierszy naraz liczy się dopiero na końcu, a indeks szuka okresu
    run(&db, &["UPDATE price SET item = item + 1"]);
    assert_eq!(rows(&db, "SELECT amount FROM price WHERE item = 2 AND valid @> date '2026-05-05'"), ["12"]);
    assert_eq!(rows(&db, "SELECT constraint_name, constraint_type FROM information_schema.table_constraints WHERE table_name = 'price'"), ["price_pkey|PRIMARY KEY"]);
    assert_eq!(rows(&db, "SELECT column_name, ordinal_position FROM information_schema.key_column_usage WHERE table_name = 'price'"), ["item|1", "valid|2"]);
    // klucz wyznacza resztę wiersza, ale nie sama część bez okresu
    assert_eq!(rows(&db, "SELECT amount, count(*) FROM price GROUP BY valid, item ORDER BY amount"), ["5|1", "10|1", "12|1"]);
    assert!(error(&db, "SELECT amount FROM price GROUP BY item").starts_with("42803 "));
    let ix = db.indexes().unwrap().remove(0);
    assert_eq!((ix.method, ix.unique, ix.primary), (IndexMethod::Gist, true, true));
}

#[test]
fn unique_without_overlaps() {
    let db = db(&[
        "CREATE DOMAIN span AS int4range CHECK (upper(VALUE) < 100)",
        "CREATE TABLE t (a int, b text, r span, m int4multirange, UNIQUE (a, b, r WITHOUT OVERLAPS), CONSTRAINT late UNIQUE (a, m WITHOUT OVERLAPS) DEFERRABLE INITIALLY DEFERRED)",
        "INSERT INTO t VALUES (1, 'x', '[1,5)', '{[1,2),[8,9)}'), (1, NULL, '[1,5)', NULL), (1, NULL, '[1,5)', NULL), (NULL, 'x', '[1,5)', '{[1,2)}')",
    ]);
    assert!(error(&db, "INSERT INTO t VALUES (1, 'x', '[4,9)', NULL)").contains("\"t_a_b_r_key\""));
    // pusty okres jest błędem także wtedy, gdy przez NULL wiersz nie ma wpisu w indeksie
    assert!(error(&db, "INSERT INTO t VALUES (1, NULL, 'empty', NULL)").starts_with("23514 "));
    assert!(error(&db, "UPDATE t SET r = 'empty' WHERE b IS NULL").starts_with("23514 "));
    assert!(error(&db, "INSERT INTO t VALUES (NULL, NULL, NULL, '{}')").starts_with("23514 "));
    assert!(error(&db, "INSERT INTO t VALUES (1, 'y', '[1,2)', '{[1,9)}')").starts_with("23P01 "));
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (1, 'y', '[1,2)', '{[1,9)}')", &[]).unwrap();
    tx.execute("UPDATE t SET m = '{[9,10)}' WHERE b = 'x' AND a = 1", &[]).unwrap();
    tx.commit().unwrap();
    db.check_integrity().unwrap();
    run(&db, &["CREATE TABLE copy (LIKE t INCLUDING ALL)", "ALTER TABLE t DROP CONSTRAINT late", "ALTER TABLE t ADD COLUMN n int DEFAULT 1", "ALTER TABLE t RENAME COLUMN a TO c", "REINDEX TABLE t"]);
    let defs = "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = 'copy'::regclass AND contype = 'u' ORDER BY 1";
    assert_eq!(rows(&db, defs), ["UNIQUE (a, b, r WITHOUT OVERLAPS)", "UNIQUE (a, m WITHOUT OVERLAPS) DEFERRABLE INITIALLY DEFERRED"]);
    assert_eq!(rows(&db, "SELECT pg_get_indexdef(indexrelid) FROM pg_index WHERE indrelid = 't'::regclass"), ["CREATE UNIQUE INDEX t_a_b_r_key ON public.t USING gist (c, b, r)"]);
    db.check_integrity().unwrap();
}

#[test]
fn definition_errors() {
    let db = db(&[PRICE, "CREATE TABLE plain (id int PRIMARY KEY, r daterange, UNIQUE (id, r))", "CREATE TABLE late (id int, r daterange, UNIQUE (id, r WITHOUT OVERLAPS) DEFERRABLE)"]);
    let wrong_side = "42830 foreign key uses PERIOD on the referenced table but not the referencing table";
    for (part, expected) in [
        ("PRIMARY KEY (r WITHOUT OVERLAPS)", "42601 constraint using WITHOUT OVERLAPS needs at least two columns"),
        ("PRIMARY KEY (a, z WITHOUT OVERLAPS)", "42703 column \"z\" named in key does not exist"),
        ("UNIQUE (r, a WITHOUT OVERLAPS)", "42804 column \"a\" in WITHOUT OVERLAPS is not a range or multirange type"),
        ("UNIQUE (r WITHOUT OVERLAPS, a)", "42601 "),
        ("UNIQUE (j, r WITHOUT OVERLAPS)", "42704 "),
        ("UNIQUE NULLS NOT DISTINCT (a, r WITHOUT OVERLAPS)", "0A000 "),
        ("UNIQUE (a, r WITHOUT OVERLAPS) INCLUDE (j)", "0A000 "),
        ("PRIMARY KEY USING INDEX x", "0A000 "),
        ("FOREIGN KEY (PERIOD r) REFERENCES price", "42601 "),
        ("FOREIGN KEY (PERIOD r, a) REFERENCES price", "42601 "),
        ("FOREIGN KEY (a, r) REFERENCES price (item, PERIOD valid)", wrong_side),
        ("FOREIGN KEY (a, r) REFERENCES price", wrong_side),
        ("FOREIGN KEY (a, PERIOD r) REFERENCES price (item, valid)", "42830 foreign key uses PERIOD on the referencing table but not the referenced table"),
        ("FOREIGN KEY (a, r) REFERENCES price (item, valid)", "42830 foreign key must use PERIOD when referencing a primary key using WITHOUT OVERLAPS"),
        ("FOREIGN KEY (a, PERIOD a) REFERENCES price (item, PERIOD item)", "42830 foreign key referenced-columns list must not contain duplicates"),
        ("FOREIGN KEY (a, PERIOD r) REFERENCES price (valid, PERIOD item)", "42830 there is no unique constraint"),
        ("FOREIGN KEY (a, PERIOD r) REFERENCES plain (id, PERIOD r)", "42830 there is no unique constraint"),
        ("FOREIGN KEY (a, PERIOD r) REFERENCES plain", "42830 there is no unique constraint"),
        ("FOREIGN KEY (a, PERIOD r) REFERENCES late (id, PERIOD r)", "55000 "),
        ("FOREIGN KEY (a, PERIOD i) REFERENCES price", "42804 "),
        ("FOREIGN KEY (a, PERIOD r) REFERENCES price ON DELETE CASCADE", "0A000 unsupported ON DELETE action for foreign key constraint using PERIOD"),
        ("FOREIGN KEY (a, PERIOD r) REFERENCES price ON UPDATE RESTRICT ON DELETE SET NULL", "0A000 unsupported ON UPDATE action"),
    ] {
        let sql = format!("CREATE TABLE t (a int, r daterange, i int4range, j json, {part})");
        assert!(error(&db, &sql).starts_with(expected), "{sql}: {}", error(&db, &sql));
    }
    assert!(error(&db, "ALTER TABLE plain ADD FOREIGN KEY (id, PERIOD r) REFERENCES price NOT VALID DEFERRABLE").starts_with("42601 "));
    // to nadal zwykłe nazwy
    run(&db, &["CREATE TABLE named (period int, without int, x int, PRIMARY KEY (period, without), FOREIGN KEY (x, period) REFERENCES named (period, without))"]);
    // istniejące wiersze
    run(&db, &["CREATE TABLE old (a int, r int4range)", "INSERT INTO old VALUES (1, '[1,5)'), (1, '[4,9)'), (2, 'empty')"]);
    assert!(error(&db, "ALTER TABLE old ADD PRIMARY KEY (a, r WITHOUT OVERLAPS)").starts_with("23P01 could not create exclusion constraint \"old_pkey\""));
    run(&db, &["DELETE FROM old WHERE r = '[4,9)'"]);
    assert!(error(&db, "ALTER TABLE old ADD PRIMARY KEY (a, r WITHOUT OVERLAPS)").starts_with("23514 empty "));
    run(&db, &["DELETE FROM old WHERE a = 2", "ALTER TABLE old ADD PRIMARY KEY (a, r WITHOUT OVERLAPS)", "ALTER TABLE old DROP CONSTRAINT old_pkey", "INSERT INTO old VALUES (1, '[1,5)')"]);
    db.check_integrity().unwrap();
}

#[test]
fn foreign_key_with_period() {
    let db = db(&[
        PRICE,
        SALE,
        "INSERT INTO price VALUES (1, '[2026-01-01,2026-02-01)', 10), (1, '[2026-02-01,2026-03-01)', 12), (2, '(,)', 5)",
        // okres może pokrywać kilka wierszy razem; NULL nie jest sprawdzany
        "INSERT INTO sale VALUES (1, 1, '[2026-01-20,2026-02-10)'), (2, NULL, '(,)'), (3, 7, NULL)",
    ]);
    for (sql, expected) in [
        (
            "INSERT INTO sale VALUES (4, 1, '[2026-02-20,2026-03-02)')",
            "23503 insert or update on table \"sale\" violates foreign key constraint \"priced\" / Key (item, during)=(1, [2026-02-20,2026-03-02)) is not present in table \"price\".",
        ),
        ("INSERT INTO sale VALUES (4, 2, 'empty')", "23503 insert"),
        ("INSERT INTO sale VALUES (4, 3, '[2026-01-01,2026-01-02)')", "23503 insert"),
        (
            "DELETE FROM price WHERE amount = 12",
            "23503 update or delete on table \"price\" violates foreign key constraint \"priced\" on table \"sale\" / Key (item, valid)=(1, [2026-02-01,2026-03-01)) is still referenced from table \"sale\".",
        ),
        ("UPDATE price SET item = 9 WHERE amount = 10", "23503 update"),
        ("UPDATE price SET valid = '[2026-01-21,2026-02-01)' WHERE amount = 10", "23503 update"),
        ("DELETE FROM price", "23503 update"),
        ("TRUNCATE price", "0A000 "),
        ("DROP TABLE price", "2BP01 "),
        ("ALTER TABLE price DROP CONSTRAINT price_pkey", "2BP01 "),
        ("ALTER TABLE price DROP COLUMN valid", "2BP01 "),
        ("ALTER TABLE price ALTER COLUMN valid TYPE datemultirange USING valid::datemultirange", "0A000 "),
    ] {
        assert!(error(&db, sql).starts_with(expected), "{sql}: {}", error(&db, sql));
        db.check_integrity().unwrap();
    }
    run(&db, &[
        // ucięcie tego, czego nikt nie używa, i przesunięcie granicy między dwoma wierszami w jednej instrukcji
        "UPDATE price SET valid = '[2026-01-15,2026-02-01)' WHERE amount = 10",
        "UPDATE price SET valid = CASE amount WHEN 10 THEN daterange('2026-01-15', '2026-01-25') ELSE daterange('2026-01-25', '2026-03-01') END WHERE item = 1",
        // skrócenie okresu, także do pustego, niczego nie sprawdza (jak w PostgreSQL)
        "UPDATE sale SET during = 'empty' WHERE id = 1",
        "DELETE FROM price WHERE item = 1",
    ]);
    db.check_integrity().unwrap();
    assert_eq!(
        rows(&db, "SELECT pg_get_constraintdef(oid), conperiod FROM pg_constraint WHERE conname = 'priced'"),
        ["FOREIGN KEY (item, PERIOD during) REFERENCES price(item, PERIOD valid)|true"]
    );
    assert_eq!(rows(&db, "SELECT unique_constraint_name, delete_rule FROM information_schema.referential_constraints"), ["price_pkey|NO ACTION"]);
    run(&db, &["ALTER TABLE price DROP CONSTRAINT price_pkey CASCADE", "INSERT INTO sale VALUES (9, 99, '(,)')"]);
    assert!(error(&db, "ALTER TABLE sale ADD FOREIGN KEY (item, PERIOD during) REFERENCES price").starts_with("42704 "));
    run(&db, &["ALTER TABLE price ADD PRIMARY KEY (item, valid WITHOUT OVERLAPS)", "ALTER TABLE sale ADD CONSTRAINT x FOREIGN KEY (item, PERIOD during) REFERENCES price NOT VALID"]);
    db.check_integrity().unwrap();
    assert!(error(&db, "ALTER TABLE sale VALIDATE CONSTRAINT x").starts_with("23503 insert"));
    run(&db, &["DELETE FROM sale WHERE id IN (1, 9)", "ALTER TABLE sale VALIDATE CONSTRAINT x"]);
    db.check_integrity().unwrap();
}

/// Kolumny klucza w innej kolejności i różne rodzaje liczb całkowitych po obu stronach.
#[test]
fn columns_in_other_order() {
    let db = db(&[
        "CREATE TABLE p (a bigint, b text, r int4multirange, UNIQUE (a, b, r WITHOUT OVERLAPS))",
        "CREATE TABLE c (y int, x varchar(5), r int4multirange, FOREIGN KEY (x, y, PERIOD r) REFERENCES p (b, a, PERIOD r))",
        "INSERT INTO p VALUES (1, 'x', '{[1,5),[7,9)}'), (1, 'x', '{[5,7)}')",
        "INSERT INTO c VALUES (1, 'x', '{[1,2),[3,8)}')",
    ]);
    assert!(error(&db, "INSERT INTO c VALUES (1, 'x', '{[1,2),[3,10)}')").starts_with("23503 "));
    assert!(error(&db, "UPDATE p SET r = '{[5,6)}' WHERE r = '{[5,7)}'").starts_with("23503 "));
    run(&db, &["UPDATE p SET r = '{[1,2),[3,5),[7,8)}' WHERE r @> 1"]);
    db.check_integrity().unwrap();
}

#[test]
fn deferred_check() {
    let db = db(&[
        PRICE,
        &SALE.replace("PERIOD valid)", "PERIOD valid) DEFERRABLE INITIALLY DEFERRED"),
        "INSERT INTO price VALUES (1, '[2026-01-01,2026-02-01)', 10)",
        "INSERT INTO sale VALUES (1, 1, '[2026-01-05,2026-01-10)')",
    ]);
    // lista instrukcji i czy commit się uda
    for (list, ok) in [
        (&["DELETE FROM price", "INSERT INTO price VALUES (1, '[2026-01-04,2026-01-12)', 11)"][..], true),
        (&["DELETE FROM price"], false),
        (&["UPDATE price SET valid = '[2026-01-06,2026-01-12)'"], false),
        (&["INSERT INTO sale VALUES (2, 1, '[2026-01-05,2026-05-01)')", "UPDATE sale SET during = '[2026-01-05,2026-01-07)' WHERE id = 2"], true),
        // skrócony okres wiersza dodanego w tej samej transakcji nadal nie ma pokrycia
        (&["INSERT INTO sale VALUES (3, 1, '[2026-03-01,2026-05-01)')", "UPDATE sale SET during = '[2026-03-01,2026-03-02)' WHERE id = 3"], false),
        (&["INSERT INTO sale VALUES (3, 1, '[2026-03-01,2026-05-01)')", "DELETE FROM sale WHERE id = 3"], true),
        (&["DELETE FROM price", "DELETE FROM sale"], true),
    ] {
        let mut tx = db.begin().unwrap();
        for sql in list {
            tx.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        match tx.commit() {
            Ok(()) => assert!(ok, "{list:?}"),
            Err(e) => assert!(!ok && e.sqlstate() == "23503", "{list:?}: {e}"),
        }
        db.check_integrity().unwrap();
    }
}

#[test]
fn partitions() {
    let db = db(&[
        "CREATE TABLE p (id int, r int4range, PRIMARY KEY (id, r WITHOUT OVERLAPS)) PARTITION BY RANGE (id)",
        "CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (10)",
        "CREATE TABLE p2 PARTITION OF p DEFAULT",
        "CREATE TABLE c (id bigint, p bigint, r int4range, FOREIGN KEY (p, PERIOD r) REFERENCES p, UNIQUE (id, r WITHOUT OVERLAPS)) PARTITION BY HASH (id)",
        "CREATE TABLE c0 PARTITION OF c FOR VALUES WITH (MODULUS 2, REMAINDER 0)",
        "CREATE TABLE c1 (id bigint, p bigint, r int4range, UNIQUE (id, r WITHOUT OVERLAPS))",
        "ALTER TABLE c ATTACH PARTITION c1 FOR VALUES WITH (MODULUS 2, REMAINDER 1)",
        "INSERT INTO p VALUES (1, '[1,5)'), (1, '[5,9)'), (20, '[1,5)')",
        "INSERT INTO c SELECT n, 1, int4range(n, 8) FROM generate_series(1, 7) n",
    ]);
    assert_eq!(rows(&db, "SELECT count(*) FROM pg_constraint WHERE contype = 'p' AND conperiod"), ["3"]);
    assert!(error(&db, "INSERT INTO p VALUES (1, '[8,9)')").contains("\"p1_pkey\""));
    assert!(error(&db, "INSERT INTO c VALUES (8, 20, '[1,7)')").starts_with("23503 "));
    assert!(error(&db, "INSERT INTO c VALUES (8, 9999999999, '[1,7)')").starts_with("23503 "));
    assert!(error(&db, "DELETE FROM p WHERE r @> 6").starts_with("23503 "));
    assert!(error(&db, "UPDATE p SET id = 30 WHERE r @> 6").starts_with("23503 "));
    assert!(error(&db, "ALTER TABLE p DETACH PARTITION p1").starts_with("23503 "));
    assert!(error(&db, "ALTER TABLE p1 ALTER COLUMN r DROP NOT NULL").starts_with("42P16 "));
    let lacks = "CREATE TABLE q (id int, r int4range, x int, UNIQUE (id, r WITHOUT OVERLAPS)) PARTITION BY LIST (x)";
    assert!(error(&db, lacks).contains("UNIQUE constraint on table \"q\" lacks column \"x\""));
    assert!(error(&db, &lacks.replace("LIST (x)", "LIST (r)")).contains("cannot match partition key to index on column \"r\" using non-equal operator \"&&\""));
    run(&db, &["ALTER TABLE p DETACH PARTITION p2", "DELETE FROM c", "DELETE FROM p"]);
    db.check_integrity().unwrap();
}

/// Opis kluczy przeżywa zamknięcie pliku.
#[test]
fn survives_reopening() {
    let path = std::env::temp_dir().join(format!("jadeite-periods-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    create_file(&path);
    check_file(&path);
    std::fs::remove_file(&path).unwrap();
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format30_periods.jdt")
}

/// Plik wzorcowy z kluczami z okresem; uruchamiany ręcznie, raz na wersję formatu.
#[test]
#[ignore = "writes tests/data/format30_periods.jdt"]
fn write_format30_periods() {
    assert!(!fixture().exists(), "remove the old file first");
    create_file(&fixture());
}

#[test]
fn format30_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-format30-periods-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    check_file(&path);
    std::fs::remove_file(&path).unwrap();
}

fn create_file(path: &PathBuf) {
    let db = Db::open(path).unwrap();
    run(&db, &[
        PRICE,
        SALE,
        "CREATE TABLE late (a int, r int4range, PRIMARY KEY (a, r WITHOUT OVERLAPS) DEFERRABLE)",
        "INSERT INTO price VALUES (1, '(,)', 1)",
        "INSERT INTO sale VALUES (1, 1, '(,)')",
        "INSERT INTO late VALUES (1, '[1,5)')",
    ]);
    db.close().unwrap();
}

fn check_file(path: &PathBuf) {
    let db = Db::open(path).unwrap();
    db.check_integrity().unwrap();
    assert!(error(&db, "INSERT INTO price VALUES (1, '(,)', 1)").starts_with("23P01 "));
    assert!(error(&db, "DELETE FROM price").starts_with("23503 "));
    assert!(error(&db, "INSERT INTO late VALUES (1, 'empty')").starts_with("23514 "));
    assert!(error(&db, "INSERT INTO late VALUES (1, '[4,5)')").starts_with("23P01 "));
    assert_eq!(
        rows(&db, "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE contype IN ('p', 'f') AND (conperiod) ORDER BY 1"),
        ["FOREIGN KEY (item, PERIOD during) REFERENCES price(item, PERIOD valid)", "PRIMARY KEY (a, r WITHOUT OVERLAPS) DEFERRABLE", "PRIMARY KEY (item, valid WITHOUT OVERLAPS)"]
    );
}

// ---------------------------------------------------------------- losowo

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
    fn chance(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

/// Okres jako zbiór dni 0..16; `None` = NULL.
type Days = Option<u16>;

#[derive(Clone, Copy, PartialEq, Debug)]
struct Row {
    n: u64,
    id: Option<u64>,
    days: Days,
}

/// Dni zapisane jako wielozakres albo zakres (wtedy zawsze jeden ciągły kawałek).
fn literal(days: Days, multi: bool) -> String {
    let Some(d) = days else { return "NULL".into() };
    let mut parts = Vec::new();
    let mut at = 0;
    while at < 16 {
        let len = (d >> at).trailing_ones();
        if len > 0 {
            parts.push(format!("[{at},{})", at + len));
        }
        at += len.max(1);
    }
    match (multi, parts.is_empty()) {
        (true, _) => format!("'{{{}}}'", parts.join(",")),
        (false, true) => "'empty'".into(),
        (false, false) => format!("'{}'", parts[0]),
    }
}

fn days(rng: &mut Rng, multi: bool, empty: bool) -> u16 {
    if empty && rng.chance(12) {
        return 0;
    }
    let mut one = || {
        let (from, len) = (rng.below(15), 1 + rng.below(6));
        ((((1u32 << len) - 1) << from) & 0xffff) as u16
    };
    let first = one();
    if multi { first | one() } else { first }
}

struct Model {
    parents: Vec<Row>,
    children: Vec<Row>,
}

impl Model {
    fn covered(&self, id: u64, days: u16) -> bool {
        let all = self.parents.iter().filter(|p| p.id == Some(id)).fold(0, |a, p| a | p.days.unwrap_or(0));
        days & !all == 0
    }

    fn valid_keys(&self) -> bool {
        self.parents.iter().enumerate().all(|(i, p)| {
            p.id.is_some() && p.days.is_some_and(|d| d != 0) && self.parents[..i].iter().all(|q| q.id != p.id || q.days.unwrap_or(0) & p.days.unwrap_or(0) == 0)
        })
    }

    /// Czy klucz obcy jest spełniony po zmianie z `old`?
    fn valid_references(&self, old: &Model) -> bool {
        self.children.iter().all(|c| {
            let (Some(id), Some(d)) = (c.id, c.days) else { return true };
            if d != 0 {
                return self.covered(id, d);
            }
            // pusty okres wolno zostawić albo zrobić ze starego, ale nie wstawić ani przenieść pod inny klucz
            old.children.iter().any(|o| o.n == c.n && o.id == c.id && o.days.is_some())
        })
    }
}

fn change(rng: &mut Rng, m: &Model, next: &mut u64, multi: bool, empty: bool) -> (String, Model) {
    let mut new = Model { parents: m.parents.clone(), children: m.children.clone() };
    let parent = rng.chance(2);
    let table = if parent { "p" } else { "c" };
    let list = if parent { &mut new.parents } else { &mut new.children };
    let nullable = |rng: &mut Rng, v: u64| if !parent && rng.chance(10) { None } else { Some(v) };
    let number = |v: Option<u64>| v.map_or("NULL".to_string(), |v| v.to_string());
    let sql = match rng.below(6) {
        0..=2 if list.len() < 14 => {
            let mut values = Vec::new();
            for _ in 0..1 + rng.below(3) {
                *next += 1;
                let id = rng.below(3);
                let row = Row { n: *next, id: nullable(rng, id), days: Some(days(rng, multi, empty)) };
                values.push(format!("({}, {}, {})", row.n, number(row.id), literal(row.days, multi)));
                list.push(row);
            }
            format!("INSERT INTO {table} VALUES {}", values.join(", "))
        }
        3 => {
            // kilka wierszy naraz, każdy z własnym nowym okresem
            let id = rng.below(3);
            let mut cases = String::new();
            for r in list.iter_mut().filter(|r| r.id == Some(id)) {
                if rng.chance(2) {
                    r.days = Some(days(rng, multi, empty));
                }
                cases += &format!(" WHEN {} THEN {}", r.n, literal(r.days, multi));
            }
            if cases.is_empty() {
                format!("DELETE FROM {table} WHERE id = {id}")
            } else {
                let ty = if multi { "int4multirange" } else { "int4range" };
                format!("UPDATE {table} SET r = (CASE n{cases} END)::{ty} WHERE id = {id}")
            }
        }
        4 => {
            let (from, to) = (rng.below(3), rng.below(3));
            let to = nullable(rng, to);
            let pick = rng.below(16);
            list.iter_mut().filter(|r| r.id == Some(from) && r.days.is_some_and(|d| d >> pick & 1 == 1)).for_each(|r| r.id = to);
            format!("UPDATE {table} SET id = {} WHERE id = {from} AND r @> {pick}", number(to))
        }
        _ => {
            let (id, pick) = (rng.below(3), rng.below(16));
            list.retain(|r| !(r.id == Some(id) && r.days.is_some_and(|d| d >> pick & 1 == 1)));
            format!("DELETE FROM {table} WHERE id = {id} AND r @> {pick}")
        }
    };
    (sql, new)
}

fn env(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.parse().ok()
}

#[test]
fn random_changes_match_model() {
    let seed = env("JADEITE_PERIOD_SEED").unwrap_or(0x9e37_79b9);
    for round in 0..env("JADEITE_PERIOD_ROUNDS").unwrap_or(60) {
        let mut rng = Rng(seed ^ (round + 1).wrapping_mul(0x2545_f491_4f6c_dd1d));
        let (multi, late, split) = (rng.chance(2), rng.chance(2), rng.chance(3));
        let ty = if multi { "int4multirange" } else { "int4range" };
        let by = if split { " PARTITION BY LIST (id)" } else { "" };
        let mut setup = vec![format!("CREATE TABLE p (n int, id int, r {ty}, {} (id, r WITHOUT OVERLAPS)){by}", if rng.chance(2) { "PRIMARY KEY" } else { "UNIQUE" })];
        // UNIQUE pozwala na NULL-e, ale model ich w `p` nie wstawia
        if split {
            setup.push("CREATE TABLE p0 PARTITION OF p FOR VALUES IN (0, 2)".into());
            setup.push("CREATE TABLE p1 PARTITION OF p DEFAULT".into());
        }
        let own = ["", "", ", EXCLUDE USING gist (n WITH =, r WITH &&)"][rng.below(3) as usize];
        setup.push(format!(
            "CREATE TABLE c (n int, id bigint, r {ty}{own}, FOREIGN KEY (id, PERIOD r) REFERENCES p (id, PERIOD r){})",
            if late { " DEFERRABLE INITIALLY DEFERRED" } else { "" }
        ));
        setup.extend(match rng.below(4) {
            0 => Some("CREATE INDEX ON c (id)".to_string()),
            1 => Some("CREATE INDEX ON c USING gist (id, r)".to_string()),
            _ => None,
        });
        let db = Db::memory().unwrap();
        run(&db, &setup.iter().map(String::as_str).collect::<Vec<_>>());
        let mut m = Model { parents: Vec::new(), children: Vec::new() };
        let (mut next, mut log) = (0, setup);
        for _ in 0..60 {
            let together = late && rng.chance(3);
            if together {
                // odłożony klucz obcy: liczy się dopiero stan na końcu transakcji
                let mut tx = db.begin().unwrap();
                let mut now = Model { parents: m.parents.clone(), children: m.children.clone() };
                let mut failed = false;
                log.push("BEGIN".into());
                for _ in 0..1 + rng.below(4) {
                    let (sql, new) = change(&mut rng, &now, &mut next, multi, false);
                    log.push(sql.clone());
                    let result = tx.execute(&sql, &[]);
                    assert_eq!(result.is_ok(), new.valid_keys(), "round {round}: {result:?}\n{}", log.join(";\n"));
                    if result.is_err() {
                        failed = true;
                        break;
                    }
                    now = new;
                }
                log.push("COMMIT".into());
                if failed {
                    tx.rollback();
                } else {
                    let ok = now.valid_references(&m);
                    let result = tx.commit();
                    assert_eq!(result.is_ok(), ok, "round {round}: {result:?}\n{}", log.join(";\n"));
                    if ok {
                        m = now;
                    }
                }
            } else {
                let (sql, new) = change(&mut rng, &m, &mut next, multi, true);
                log.push(sql.clone());
                let result = db.execute(&sql, &[]);
                let ok = new.valid_keys() && new.valid_references(&m);
                assert_eq!(result.is_ok(), ok, "round {round}: {result:?}\n{}", log.join(";\n"));
                if ok {
                    m = new;
                } else {
                    let code = result.unwrap_err().sqlstate().to_string();
                    assert!(["23P01", "23514", "23503", "23502"].contains(&&code[..]), "{sql}: {code}");
                }
            }
            db.check_integrity().unwrap_or_else(|e| panic!("round {round}: {e}\n{}", log.join(";\n")));
        }
        let count = |t: &str| rows(&db, &format!("SELECT count(*) FROM {t}"))[0].parse::<usize>().unwrap();
        assert_eq!((count("p"), count("c")), (m.parents.len(), m.children.len()));
    }
}

/// Kilku piszących naraz: jeden usuwa albo skraca cenę, drugi w tym czasie wstawia sprzedaż, która jej potrzebuje.
#[test]
fn concurrent_changes_keep_references() {
    for (round, concurrent) in [(1, true), (2, true), (3, false)] {
        let db = Db::memory_with(Options { concurrent_writes: concurrent, busy_timeout: Duration::from_secs(20), ..Options::default() }).unwrap();
        run(&db, &[
            "CREATE TABLE p (id int, r int4range, PRIMARY KEY (id, r WITHOUT OVERLAPS))",
            "CREATE TABLE c (id int, r int4range, FOREIGN KEY (id, PERIOD r) REFERENCES p)",
            "INSERT INTO p SELECT i, int4range(n * 5, n * 5 + 5) FROM generate_series(1, 3) i, generate_series(0, 3) n",
        ]);
        std::thread::scope(|s| {
            for worker in 0..4u64 {
                let db = &db;
                s.spawn(move || {
                    let mut rng = Rng(0x1234_5678 + worker * 977 + round * 31);
                    let session = db.session();
                    for _ in 0..60 {
                        let mut tx = session.begin_concurrent().unwrap();
                        let mut ok = true;
                        for _ in 0..1 + rng.below(3) {
                            let (id, a) = (1 + rng.below(3), rng.below(18));
                            let sql = match rng.below(6) {
                                0 => format!("DELETE FROM p WHERE id = {id} AND r @> {a}"),
                                1 => format!("UPDATE p SET r = int4range(lower(r), upper(r) - 1) WHERE id = {id} AND r @> {a} AND upper(r) - lower(r) > 1"),
                                2 => format!("INSERT INTO p VALUES ({id}, int4range({a}, {a} + 3))"),
                                3 => format!("DELETE FROM c WHERE id = {id} AND r @> {a}"),
                                _ => format!("INSERT INTO c VALUES ({id}, int4range({a}, {a} + 4))"),
                            };
                            if let Err(e) = tx.execute(&sql, &[]) {
                                assert!(["23P01", "23503", "40P01", "55P03", "40001"].contains(&e.sqlstate()), "{sql}: {e}");
                                ok = false;
                                break;
                            }
                        }
                        if ok {
                            tx.commit().unwrap();
                        } else {
                            tx.rollback();
                        }
                    }
                });
            }
        });
        db.check_integrity().unwrap();
    }
}
