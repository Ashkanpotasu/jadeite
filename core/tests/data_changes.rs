//! Zmiany danych i tabel z kroku 23d (0.11.0): `SET (a, b) = ...`, `RETURNING old/new`, `CREATE TABLE (LIKE ...)`, `NULLS NOT DISTINCT`
//! i drobna składnia (`BETWEEN SYMMETRIC`, `TABLE nazwa`, `0x1F`).

use std::path::PathBuf;

use jadeite::{Db, Error, Value};

fn fixture26() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format26_tables.jdt")
}

/// Tworzy plik formatu 26 z opisami tabel z 0.10.0 (uruchamiać ręcznie na kodzie sprzed formatu 27).
#[test]
#[ignore]
fn write_format26_tables_fixture() {
    let _ = std::fs::remove_file(fixture26());
    let db = Db::open(fixture26()).unwrap();
    for sql in [
        "CREATE DOMAIN positive AS int CHECK (VALUE > 0)",
        "CREATE TABLE item (a int, b int, n positive DEFAULT 1, twice int GENERATED ALWAYS AS (n * 2) STORED, \
         PRIMARY KEY (a) DEFERRABLE, CONSTRAINT item_b_key UNIQUE (b), CONSTRAINT small CHECK (a < 1000))",
        "CREATE UNIQUE INDEX item_n_idx ON item (n) INCLUDE (b)",
        "CREATE TABLE late (x int UNIQUE DEFERRABLE INITIALLY DEFERRED, y int REFERENCES item (b))",
        "COMMENT ON TABLE item IS 'items'",
        "COMMENT ON CONSTRAINT item_b_key ON item IS 'unique b'",
        "INSERT INTO item VALUES (1, 10, 1), (2, NULL, 2), (3, NULL, NULL), (4, NULL, NULL)",
        "INSERT INTO late VALUES (NULL, 10), (NULL, NULL), (5, NULL)",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture26().display()));
}

fn fixture27() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format27.jdt")
}

/// Tworzy plik formatu 27 z `NULLS NOT DISTINCT` (uruchamiać ręcznie).
#[test]
#[ignore]
fn write_format27_fixture() {
    let _ = std::fs::remove_file(fixture27());
    let db = Db::open(fixture27()).unwrap();
    for sql in [
        "CREATE TABLE t (id int PRIMARY KEY, a int, b text, CONSTRAINT ab UNIQUE NULLS NOT DISTINCT (a, b))",
        "CREATE UNIQUE INDEX lower_b ON t (lower(b) DESC) INCLUDE (a) NULLS NOT DISTINCT WHERE id > 1",
        "CREATE TABLE late (x int, CONSTRAINT late_x UNIQUE NULLS NOT DISTINCT (x) DEFERRABLE)",
        "INSERT INTO t VALUES (1, NULL, NULL), (2, 1, NULL), (3, 1, 'x')",
        "INSERT INTO late VALUES (NULL), (1)",
    ] {
        exec(&db, sql);
    }
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture27().display()));
}

fn copy_of(fixture: PathBuf, name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("jadeite-changes-{name}-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    std::fs::copy(fixture, &path).unwrap();
    path
}

fn remove(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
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

fn try_rows(db: &Db, sql: &str) -> Result<Vec<String>, Error> {
    let rows = db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>())?;
    Ok(rows.iter().map(|r| r.values().iter().map(Value::to_string).collect::<Vec<_>>().join("|")).collect())
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    try_rows(db, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn exec(db: &Db, sql: &str) {
    db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn code(db: &Db, sql: &str) -> String {
    db.execute(sql, &[]).err().unwrap_or_else(|| panic!("{sql} should fail")).sqlstate().to_string()
}

#[test]
fn format26_tables_open() {
    let path = copy_of(fixture26(), "format26");
    for round in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        // zwykły UNIQUE dalej przyjmuje kilka NULL-i, także po przepisaniu opisu tabeli w nowej wersji
        assert_eq!(rows(&db, "SELECT count(*) FROM item WHERE b IS NULL"), [(3 + round).to_string()]);
        assert_eq!(rows(&db, "SELECT a, n, twice FROM item WHERE b = 10"), ["1|1|2"]);
        assert_eq!(code(&db, "INSERT INTO item VALUES (1, 50, 50)"), "23505");
        assert_eq!(code(&db, "INSERT INTO item VALUES (50, 50, -1)"), "23514");
        exec(&db, &format!("ALTER TABLE item ADD COLUMN extra{round} int"));
        exec(&db, &format!("INSERT INTO item (a, b, n) VALUES ({}, NULL, NULL)", 100 + round));
        exec(&db, "INSERT INTO late VALUES (NULL, 10)");
        assert_eq!(rows(&db, "SELECT nulls_distinct FROM information_schema.table_constraints WHERE constraint_name = 'item_b_key'"), ["YES"]);
        db.check_integrity().unwrap();
    }
    remove(&path);
}

#[test]
fn format27_file_opens() {
    let path = copy_of(fixture27(), "format27");
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(code(&db, "INSERT INTO t VALUES (4, NULL, NULL)"), "23505");
    assert_eq!(code(&db, "INSERT INTO t VALUES (4, 9, NULL)"), "23505"); // lower_b
    assert_eq!(code(&db, "INSERT INTO late VALUES (NULL)"), "23505");
    exec(&db, "DELETE FROM t WHERE id = 2");
    exec(&db, "INSERT INTO t VALUES (4, 9, NULL)");
    exec(&db, "REINDEX TABLE t");
    assert_eq!(code(&db, "INSERT INTO t VALUES (5, 8, NULL)"), "23505");
    db.check_integrity().unwrap();
    drop(db);
    remove(&path);
}

/// Każda droga zapisu ma dać to samo co prosty model: tabela, w której para (a, b) jest unikalna razem z NULL-ami.
#[test]
fn nulls_not_distinct_matches_a_model() {
    let mut rng = Rng(0x5EED);
    for def in ["", " DEFERRABLE"] {
        let db = Db::memory().unwrap();
        exec(&db, &format!("CREATE TABLE t (id int PRIMARY KEY, a int, b text, UNIQUE NULLS NOT DISTINCT (a, b){def})"));
        exec(&db, "CREATE UNIQUE INDEX t_expr ON t ((a + 1) DESC NULLS LAST, id) INCLUDE (b) NULLS NOT DISTINCT WHERE b IS NULL");
        let mut model: std::collections::BTreeMap<usize, (Option<usize>, Option<usize>)> = Default::default();
        let shown = |v: (Option<usize>, Option<usize>)| {
            (v.0.map_or("NULL".into(), |a| a.to_string()), v.1.map_or("NULL".into(), |b| format!("'{b}'")))
        };
        for step in 0..1200 {
            let id = rng.below(14);
            let pair = (rng.below(4).checked_sub(1), rng.below(4).checked_sub(1));
            let (a, b) = shown(pair);
            let taken = model.iter().any(|(i, v)| *i != id && *v == pair);
            match rng.below(6) {
                0 | 1 => {
                    let ok = db.execute(&format!("INSERT INTO t VALUES ({id}, {a}, {b})"), &[]).is_ok();
                    let free = !model.contains_key(&id) && !taken;
                    assert_eq!(ok, free, "insert {id} {a} {b}");
                    if free {
                        model.insert(id, pair);
                    }
                }
                2 => {
                    let ok = db.execute(&format!("UPDATE t SET (a, b) = (SELECT {a}::int, {b}) WHERE id = {id}"), &[]).is_ok();
                    assert_eq!(ok, !(taken && model.contains_key(&id)), "update {id} {a} {b}");
                    if ok && model.contains_key(&id) {
                        model.insert(id, pair);
                    }
                }
                3 if def.is_empty() => {
                    // wstawienie z numerem, którego nie ma: koliduje tylko para
                    let new = 100 + step;
                    let sql = format!("INSERT INTO t VALUES ({new}, {a}, {b}) ON CONFLICT (a, b) DO UPDATE SET id = t.id RETURNING old.id, new.id");
                    let hit = model.iter().find(|(_, v)| **v == pair).map(|(i, _)| *i);
                    let old = hit.map_or("NULL".to_string(), |i| i.to_string());
                    assert_eq!(rows(&db, &sql), [format!("{old}|{}", hit.unwrap_or(new))]);
                    model.entry(hit.unwrap_or(new)).or_insert(pair);
                }
                _ => {
                    exec(&db, &format!("DELETE FROM t WHERE id = {id} OR id >= 100"));
                    model.retain(|i, _| *i != id && *i < 100);
                }
            }
            if step % 100 == 0 {
                db.check_integrity().unwrap();
            }
        }
        let want: Vec<String> = model.iter().map(|(i, v)| format!("{i}|{}|{}", shown(*v).0, shown(*v).1.replace('\'', ""))).collect();
        assert_eq!(rows(&db, "SELECT * FROM t ORDER BY id"), want);
        db.check_integrity().unwrap();
    }
}

/// `old` i `new` na każdej drodze zapisu wobec tego, co było i jest w tabeli.
#[test]
fn returning_versions_match_the_table() {
    let mut rng = Rng(77);
    let db = Db::memory().unwrap();
    exec(&db, "CREATE TABLE t (id int PRIMARY KEY, a int, g int GENERATED ALWAYS AS (a * 2) STORED)");
    exec(&db, "CREATE TABLE s (id int, x int)");
    exec(&db, "CREATE VIEW v AS SELECT id, a, g, a + g AS sum FROM t");
    let state = |db: &Db| -> std::collections::BTreeMap<String, String> {
        rows(db, "SELECT id, id, a, g FROM t").iter().map(|r| r.split_once('|').unwrap()).map(|(k, v)| (k.into(), v.into())).collect()
    };
    for _ in 0..300 {
        exec(&db, "DELETE FROM s");
        for id in 0..8 {
            if rng.below(2) == 0 {
                exec(&db, &format!("INSERT INTO s VALUES ({id}, {})", rng.below(50)));
            }
        }
        let target = ["t", "v"][rng.below(2)];
        let ret = "RETURNING WITH (OLD AS o, NEW AS n) o.id, o.a, o.g, n.id, n.a, n.g";
        let id = rng.below(8);
        let sql = match rng.below(7) {
            0 => format!("UPDATE {target} SET a = a + 1 WHERE id = {id} {ret}"),
            1 => format!("UPDATE {target} SET (id, a) = ROW(id + 8 - 16 * (id / 8), {id}) WHERE id % 2 = 0 {ret}"),
            2 => format!("UPDATE {target} x SET a = s.x FROM s WHERE s.id = x.id {ret}"),
            3 => format!("DELETE FROM {target} x USING s WHERE s.id = x.id AND s.x < 25 {ret}"),
            4 => format!("DELETE FROM {target} WHERE id = {id} {ret}"),
            5 => format!("INSERT INTO {target} (id, a) SELECT id, x FROM s ON CONFLICT (id) DO UPDATE SET a = excluded.a + 100 {ret}"),
            _ => format!(
                "MERGE INTO {target} x USING s ON x.id = s.id WHEN MATCHED AND s.x < 10 THEN DELETE WHEN MATCHED THEN UPDATE SET a = s.x \
                 WHEN NOT MATCHED BY SOURCE AND x.id = {id} THEN DELETE WHEN NOT MATCHED THEN INSERT (id, a) VALUES (s.id, s.x) {ret}"
            ),
        };
        let before = state(&db);
        let got = rows(&db, &sql);
        let after = state(&db);
        // zmiana klucza może wstawić wiersz pod numer, który zwolnił inny, więc porównujemy całe zbiory
        let (mut old, mut new): (Vec<_>, Vec<_>) = got.iter().map(|r| {
            let at = r.match_indices('|').nth(2).unwrap().0;
            (r[..at].to_string(), r[at + 1..].to_string())
        }).unzip();
        old.retain(|r| r != "NULL|NULL|NULL");
        new.retain(|r| r != "NULL|NULL|NULL");
        let mut result = before.clone();
        for r in &old {
            assert_eq!(result.remove(r.split('|').next().unwrap()).as_ref(), Some(r), "{sql}");
        }
        for r in &new {
            assert!(result.insert(r.split('|').next().unwrap().into(), r.clone()).is_none(), "{sql}");
        }
        assert_eq!(result, after, "{sql}");
    }
    db.check_integrity().unwrap();
}

/// Podzapytanie kilku kolumn jest liczone raz na wiersz, a parametry dostają typ swojej kolumny.
#[test]
fn row_assignment_counts_and_types() {
    let db = Db::memory().unwrap();
    exec(&db, "CREATE TABLE t (id int PRIMARY KEY, a int, b text, c int[])");
    exec(&db, "CREATE SEQUENCE q");
    exec(&db, "INSERT INTO t VALUES (1, 1, 'a'), (2, 2, 'b'), (3, 3, 'c')");
    exec(&db, "UPDATE t SET (b, a, c[2]) = (SELECT v::text, v, v FROM (SELECT nextval('q')::int AS v WHERE t.id > 0) z)");
    assert_eq!(rows(&db, "SELECT b = a::text AND c[2] = a FROM t"), ["true"; 3]);
    assert_eq!(rows(&db, "SELECT nextval('q')"), ["4"]);
    // w środku nawiasu też jest podzapytanie z tą samą budową
    exec(&db, "UPDATE t SET (a, b) = (SELECT (SELECT max(id) FROM t u WHERE u.id < t.id), 'z')");
    assert_eq!(rows(&db, "SELECT a FROM t ORDER BY id"), ["NULL", "1", "2"]);
    let params = [Value::Integer(9), Value::Text("nine".into()), Value::Integer(1)];
    for sql in ["UPDATE t SET (a, b) = ($1, $2) WHERE id = $3", "UPDATE t SET (a, b) = (SELECT $1, $2) WHERE id = $3"] {
        assert_eq!(db.execute(sql, &params).unwrap(), 1);
        assert_eq!(rows(&db, "SELECT a, b FROM t WHERE id = 1"), ["9|nine"]);
        exec(&db, "UPDATE t SET (a, b) = ROW(DEFAULT, DEFAULT)");
        assert_eq!(rows(&db, "SELECT DISTINCT a, b FROM t"), ["NULL|NULL"]);
    }
}

/// Kopia opisu tabeli przyjmuje i odrzuca te same wiersze co wzór, także w innym schemacie, i żyje własnym życiem.
#[test]
fn like_copies_the_rules() {
    let db = Db::memory().unwrap();
    for sql in [
        "CREATE SCHEMA app",
        "CREATE FUNCTION twice(i int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT i * 2'",
        "CREATE TYPE size AS ENUM ('s', 'm')",
        "CREATE TABLE src (id int PRIMARY KEY, n int DEFAULT twice(2) CHECK (twice(src.n) < 100), s size DEFAULT 's', \
         g int GENERATED ALWAYS AS (twice(n)) STORED, u text UNIQUE NULLS NOT DISTINCT, k int GENERATED ALWAYS AS IDENTITY (START 7))",
        "CREATE UNIQUE INDEX ON src (twice(n) DESC, s) INCLUDE (g) WHERE src.n > 10",
        "COMMENT ON COLUMN src.n IS 'number'",
        "CREATE TABLE copy (first int, LIKE src INCLUDING ALL)",
        "CREATE TABLE app.copy (LIKE src INCLUDING ALL, last int)",
    ] {
        exec(&db, sql);
    }
    let mut rng = Rng(5);
    for _ in 0..300 {
        let (id, n, u) = (rng.below(40), rng.below(60), ["NULL", "'x'", "'y'"][rng.below(3)]);
        let n = if rng.below(4) == 0 { "DEFAULT".into() } else { n.to_string() };
        let results = ["src", "copy", "app.copy"].map(|t| {
            let sql = format!("INSERT INTO {t} (id, n, u) VALUES ({id}, {n}, {u}) RETURNING id, n, s, g, u");
            try_rows(&db, &sql).map_err(|e| e.sqlstate().to_string())
        });
        assert_eq!(results[0], results[1]);
        assert_eq!(results[0], results[2]);
        if rng.below(3) == 0 {
            ["src", "copy", "app.copy"].iter().for_each(|t| exec(&db, &format!("DELETE FROM {t} WHERE id % 3 = {}", id % 3)));
        }
    }
    db.check_integrity().unwrap();
    // zmiany nazw poprawiają też teksty w kopiach, a wzór można usunąć
    exec(&db, "ALTER FUNCTION twice(int) SET SCHEMA app");
    exec(&db, "ALTER TYPE size RENAME TO sizes");
    exec(&db, "DROP TABLE src");
    exec(&db, "DELETE FROM app.copy");
    exec(&db, "DELETE FROM copy");
    assert_eq!(rows(&db, "INSERT INTO app.copy (id) VALUES (1) RETURNING n, s, g"), ["4|s|8"]);
    assert_eq!(rows(&db, "INSERT INTO copy (id) VALUES (1) RETURNING n, s, g"), ["4|s|8"]);
    assert_eq!(code(&db, "INSERT INTO app.copy (id, n) VALUES (2, 50)"), "23514");
    exec(&db, "REINDEX TABLE app.copy");
    db.check_integrity().unwrap();
}

/// `serial` ze wzoru: kopia bierze numery z tej samej sekwencji, więc wzoru nie da się usunąć bez CASCADE (jak w PostgreSQL).
#[test]
fn like_shares_the_serial_sequence() {
    let db = Db::memory().unwrap();
    exec(&db, "CREATE TABLE src (id serial, a int)");
    exec(&db, "CREATE TABLE copy (LIKE src INCLUDING DEFAULTS)");
    assert_eq!(rows(&db, "INSERT INTO src (a) VALUES (1) RETURNING id"), ["1"]);
    assert_eq!(rows(&db, "INSERT INTO copy (a) VALUES (1) RETURNING id"), ["2"]);
    assert_eq!(code(&db, "DROP TABLE src"), "2BP01");
    exec(&db, "DROP TABLE src CASCADE");
    assert_eq!(code(&db, "INSERT INTO copy (a) VALUES (1)"), "23502");
    db.check_integrity().unwrap();
}

/// Widoki zapisane z nową składnią dają po zmianach nazw to samo.
#[test]
fn stored_queries_with_new_syntax() {
    let db = Db::memory().unwrap();
    exec(&db, "CREATE TABLE t (id int PRIMARY KEY, a int)");
    exec(&db, "INSERT INTO t VALUES (1, 5), (2, 0x1F), (3, 1_000)");
    exec(&db, "CREATE VIEW whole AS TABLE t");
    exec(&db, "CREATE VIEW mid AS SELECT id FROM t WHERE a BETWEEN SYMMETRIC 0b11_1110 / 2 AND 5");
    exec(&db, "ALTER TABLE t RENAME COLUMN a TO b");
    exec(&db, "ALTER TABLE t ADD COLUMN c int");
    exec(&db, "ALTER TABLE t RENAME TO moved");
    assert_eq!(rows(&db, "TABLE whole ORDER BY id"), ["1|5", "2|31", "3|1000"]);
    assert_eq!(rows(&db, "SELECT * FROM mid ORDER BY id"), ["1", "2"]);
    assert_eq!(rows(&db, "TABLE moved ORDER BY id DESC LIMIT 1"), ["3|1000|NULL"]);
}

/// Śmieci z literami `x`, `o`, `b` i `_` są zwykłym błędem (pierwsza wersja przepełniała na nich stos).
#[test]
fn odd_numbers_are_errors() {
    let db = Db::memory().unwrap();
    for text in ["box", "1b", "0b2", "0x", "x1", "1_x", "0x1_", "0_x1", "0b1.5", "0x1e", "_", "0__1", "1o1", "-0x-1", "0x1.0"] {
        for ty in ["int", "bigint", "numeric"] {
            let r = try_rows(&db, &format!("SELECT '{text}'::{ty}"));
            match text {
                "0x1e" => assert_eq!(r.unwrap(), ["30"]),
                _ => assert_eq!(r.unwrap_err().sqlstate(), "22P02", "{text}::{ty}"),
            }
        }
    }
}
