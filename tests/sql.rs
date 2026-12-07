//! Testy SQL: wyniki i kody błędów takie, jakie daje PostgreSQL.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::{DataType, Db, Error, Options, SyncMode, Value};

struct TempDb {
    path: PathBuf,
    db: Option<Db>,
}

impl TempDb {
    fn new() -> TempDb {
        static N: AtomicU64 = AtomicU64::new(0);
        let name = format!("jadeite-sql-{}-{}.jdt", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        remove(&path);
        let mut t = TempDb { path, db: None };
        t.reopen();
        t
    }

    fn with(setup: &[&str]) -> TempDb {
        let t = TempDb::new();
        for sql in setup {
            t.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        t
    }

    fn reopen(&mut self) {
        self.db = None;
        let o = Options { cache_pages: 16, sync: SyncMode::Normal, ..Options::default() };
        self.db = Some(Db::open_with(&self.path, o).unwrap());
    }
}

impl std::ops::Deref for TempDb {
    type Target = Db;
    fn deref(&self) -> &Db {
        self.db.as_ref().unwrap()
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        self.db = None;
        remove(&self.path);
    }
}

fn remove(p: &std::path::Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(format!("{}-wal", p.display()));
}

/// Wynik jako tekst: kolumny przez `|`, wiersze przez spację-średnik.
fn show(db: &Db, sql: &str) -> String {
    let rows = db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let rows: Vec<String> = rows
        .map(|r| r.unwrap_or_else(|e| panic!("{sql}: {e}")))
        .map(|r| r.values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|"))
        .collect();
    rows.join("; ")
}

/// Kod błędu instrukcji (SELECT albo zmiana).
fn code(db: &Db, sql: &str) -> String {
    let is_select = sql.trim_start().get(..6).is_some_and(|s| s.eq_ignore_ascii_case("select"));
    let r = if is_select {
        db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map(|_| 0)
    } else {
        db.execute(sql, &[])
    };
    match r {
        Ok(_) => "ok".into(),
        Err(e) => e.sqlstate().into(),
    }
}

fn sql_error(r: Result<u64, Error>) -> jadeite::SqlError {
    match r {
        Err(Error::Sql(e)) => *e,
        other => panic!("expected SQL error, got {other:?}"),
    }
}

#[test]
fn expressions() {
    let db = TempDb::new();
    for (e, want) in [
        ("1 + 2 * 3", "7"), ("(1 + 2) * 3", "9"), ("-2 - -3", "1"), ("7 / 2", "3"), ("-7 / 2", "-3"), ("-7 % 3", "-1"),
        ("7 / 2.0::float8", "3.5"), ("1 - 1 - 1", "-1"), ("'5' + 1", "6"), ("2147483647::bigint + 1", "2147483648"),
        ("-2147483648", "-2147483648"), ("- 5::smallint", "-5"), ("1=-1", "false"), ("2 -- komentarz\n + 1", "3"),
        ("/* a /* b */ c */ 4", "4"),
        // NULL i logika trójwartościowa
        ("NULL = NULL", "NULL"), ("NULL AND false", "false"), ("NULL AND true", "NULL"), ("NULL OR true", "true"),
        ("NOT NULL::bool", "NULL"), ("1 IN (2, NULL)", "NULL"), ("1 IN (1, NULL)", "true"), ("1 NOT IN (2, 3)", "true"),
        ("1 NOT IN (2, NULL)", "NULL"), ("NULL IS NULL", "true"), ("1 IS NOT NULL", "true"), ("NULL IS UNKNOWN", "true"),
        ("NULL IS NOT TRUE", "true"), ("NULL IS DISTINCT FROM 1", "true"), ("NULL IS NOT DISTINCT FROM NULL", "true"),
        ("5 BETWEEN 1 AND 5", "true"), ("5 NOT BETWEEN 1 AND NULL", "NULL"), ("0 NOT BETWEEN 1 AND NULL", "true"),
        ("NOT 1 = 2 AND true", "true"), ("1 < 2 = true", "SYNTAX"), ("(1 < 2) = true", "true"), ("1 IS NULL = false", "true"),
        ("1 = 2 OR 3 = 3 AND 1 = 1", "true"), ("a", "COLUMN"),
        // tekst
        ("'a' || 'b' || 1", "ab1"), ("'it''s'", "it's"), ("E'a\\tb\\u0105'", "a\tbą"), ("'a' || NULL", "NULL"),
        ("'z' < 'ą'", "true"), ("'a' < 'B'", "false"), ("'abc' LIKE 'a%'", "true"), ("'ABC' ILIKE '_b_'", "true"),
        ("'a%b' LIKE 'a!%b' ESCAPE '!'", "true"), ("'abc' NOT LIKE '%d'", "true"),
        // rzutowania
        ("'42'::int", "42"), ("CAST('t' AS boolean)", "true"), ("1::bool", "true"), ("true::int", "1"),
        ("2.5::float8::int", "2"), ("3.5::float8::int", "4"), ("'abcdef'::varchar(3)", "abc"), ("1e20::float8", "1e+20"),
        ("'\\x00ff'::bytea", "\\x00ff"), ("'\\x00'::bytea || '\\x01'", "\\x0001"), ("0.1::float8 + 0.2::float8", "0.30000000000000004"),
        ("'NaN'::float8 = 'NaN'::float8", "true"), ("'NaN'::float8 > 'Infinity'", "true"), ("1 = 1.0::float8", "true"),
    ] {
        match want {
            "SYNTAX" => assert_eq!(code(&db, &format!("SELECT {e}")), "42601", "{e}"),
            "COLUMN" => assert_eq!(code(&db, &format!("SELECT {e}")), "42703", "{e}"),
            _ => assert_eq!(show(&db, &format!("SELECT {e}")), want, "{e}"),
        }
    }
}

#[test]
fn error_codes() {
    let db = TempDb::with(&["CREATE TABLE t (id INT PRIMARY KEY, name VARCHAR(5) NOT NULL, n SMALLINT, d FLOAT8)"]);
    for (sql, want) in [
        ("SELEC 1", "42601"), ("SELECT", "42601"), ("SELECT 1 +", "42601"), ("SELECT 'abc", "42601"), ("SELECT 1; SELECT 2", "42601"),
        ("SELECT 1 = 1 = 1", "42601"), ("SELECT 12abc", "42601"), ("SELECT 1 FROM t WHERE", "42601"), ("SELECT a b c", "42601"),
        ("SELECT * FROM nope", "42P01"), ("SELECT x.id FROM t", "42P01"), ("SELECT t.id FROM t AS x", "42P01"),
        ("SELECT * FROM other.t", "3F000"), ("SELECT nope FROM t", "42703"), ("SELECT \"ID\" FROM t", "42703"), ("SELECT *", "42601"),
        ("SELECT 1 = 'a'", "22P02"), ("SELECT 1 = 'a'::text", "42883"), ("SELECT 1 + true", "42883"), ("SELECT 1 || 2", "42883"),
        ("SELECT 1 LIKE 'a'", "42883"), ("SELECT -'a'", "42725"), ("SELECT '1' + '2'", "42725"), ("SELECT true AND 1", "42804"),
        ("SELECT 1 FROM t WHERE id", "42804"), ("SELECT 2::bigint::bool", "42846"), ("SELECT 1::nope", "42704"),
        ("SELECT 1 / 0", "22012"), ("SELECT 1 % 0", "22012"), ("SELECT 1::float8 / 0", "22012"), ("SELECT 2147483647 + 1", "22003"),
        ("SELECT 9223372036854775807 + 1", "22003"), ("SELECT 300::smallint * 300::smallint", "22003"), ("SELECT -(-32768)::smallint", "22003"),
        ("SELECT 1e300::float8 * 1e300", "22003"), ("SELECT 'a' LIKE 'a\\'", "22025"), ("SELECT 'a' LIKE 'a' ESCAPE 'xy'", "22019"),
        ("SELECT 1.5::float8 % 2", "42883"), ("SELECT 1.5", "0A000"), ("SELECT 1 + 1.5", "0A000"), ("SELECT 99999999999999999999", "0A000"),
        ("SELECT id FROM t ORDER BY 2", "42P10"), ("SELECT id FROM t ORDER BY 'x'", "42601"), ("SELECT id AS a, n AS a FROM t ORDER BY a", "42702"),
        ("SELECT id FROM t LIMIT -1", "2201W"), ("SELECT id FROM t OFFSET -1", "2201X"), ("SELECT id FROM t LIMIT id", "42P10"),
        ("INSERT INTO t VALUES (1, 'abcdef')", "22001"), ("INSERT INTO t VALUES (1, 'abc   ')", "ok"), ("INSERT INTO t VALUES (1, 'x')", "23505"),
        ("INSERT INTO t VALUES (2)", "23502"), ("INSERT INTO t VALUES (NULL, 'x')", "23502"), ("INSERT INTO t VALUES (2, 'x', 99999)", "22003"),
        ("INSERT INTO t VALUES (2, 'x', 1, 1, 1)", "42601"), ("INSERT INTO t (id, name) VALUES (1)", "42601"),
        ("INSERT INTO t (id, id) VALUES (1, 1)", "42701"), ("INSERT INTO t (nope) VALUES (1)", "42703"), ("INSERT INTO t VALUES (true, 'x')", "42804"),
        ("INSERT INTO t VALUES (2, 'a'), (3)", "42601"), ("INSERT INTO t VALUES (2, 'x', 1, 1.5)", "ok"),
        ("UPDATE t SET nope = 1", "42703"), ("UPDATE t SET id = 1, id = 2", "42601"), ("UPDATE t SET name = NULL", "23502"),
        ("UPDATE t SET id = 7", "23505"), ("UPDATE t SET id = 1 WHERE id = 2", "23505"), ("DELETE FROM nope", "42P01"),
        ("CREATE TABLE t (id INT)", "42P07"), ("CREATE TABLE IF NOT EXISTS t (id INT)", "ok"), ("CREATE TABLE x (a INT, a INT)", "42701"),
        ("CREATE TABLE x (a INT PRIMARY KEY, b INT PRIMARY KEY)", "42P16"), ("CREATE TABLE x (a INT, PRIMARY KEY (b))", "42703"),
        ("CREATE TABLE x (a INT DEFAULT 'abc')", "22P02"), ("CREATE TABLE x (a INT DEFAULT true)", "42804"), ("CREATE TABLE x (a INT, b INT DEFAULT a)", "0A000"),
        ("CREATE TABLE x (a INT NULL NOT NULL)", "42601"), ("CREATE TABLE x (a BOOL DEFAULT NOT NULL)", "42601"), ("CREATE TABLE user (a INT)", "42601"),
        ("CREATE TABLE x (a VARCHAR(0))", "22023"), ("DROP TABLE nope", "42P01"), ("DROP TABLE IF EXISTS nope", "ok"),
        // znane PostgreSQL, u nas jeszcze nie: wyraźny błąd zamiast cichego pominięcia
        ("CREATE TABLE x (a NUMERIC(10,2))", "0A000"), ("CREATE TABLE x (a INT UNIQUE)", "0A000"), ("CREATE TABLE x (a INT CHECK (a > 0))", "0A000"),
        ("CREATE TABLE x (a INT REFERENCES t)", "0A000"), ("SELECT count(*) FROM t", "0A000"), ("SELECT * FROM t JOIN t x ON true", "0A000"),
        ("SELECT * FROM t, t x", "0A000"), ("SELECT DISTINCT id FROM t", "0A000"), ("SELECT id FROM t FOR UPDATE", "0A000"),
        ("SELECT id FROM t GROUP BY id", "0A000"), ("SELECT (SELECT 1)", "0A000"), ("SELECT CASE WHEN true THEN 1 END", "0A000"),
        ("DELETE FROM t RETURNING id", "0A000"), ("INSERT INTO t VALUES (9, 'x') ON CONFLICT DO NOTHING", "0A000"), ("BEGIN", "0A000"),
        ("ALTER TABLE t ADD x INT", "0A000"), ("CREATE INDEX i ON t (n)", "0A000"), ("SELECT '{}'::jsonb", "0A000"), ("SELECT 1 ^ 2", "0A000"),
        ("SELECT 1 UNION SELECT 2", "0A000"), ("", "ok"), ("-- nic", "ok"), (";", "ok"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    assert_eq!(show(&db, "SELECT * FROM t"), "1|abc  |NULL|NULL; 2|x|1|1.5"); // żaden błąd nic nie zmienił
    assert_eq!(db.execute("SELECT 1", &[]).unwrap_err().sqlstate(), "0100E");
    assert_eq!(db.query("DELETE FROM t", &[]).err().unwrap().sqlstate(), "02000");
    db.check_integrity().unwrap();
}

#[test]
fn error_details_like_postgres() {
    let db = TempDb::with(&["CREATE TABLE t (a INT, b TEXT, PRIMARY KEY (a, b))", "INSERT INTO t VALUES (1, 'x')"]);
    let e = sql_error(db.execute("INSERT INTO t VALUES (1, 'x')", &[]));
    assert_eq!(e.message, "duplicate key value violates unique constraint \"t_pkey\"");
    assert_eq!(e.detail.as_deref(), Some("Key (a, b)=(1, x) already exists."));
    // pozycja to numer znaku (nie bajtu), od 1
    let e = sql_error(db.execute("DELETE FROM t WHERE 'żółć' = c", &[]));
    assert_eq!((e.message.as_str(), e.position), ("column \"c\" does not exist", Some(30)));
    let e = sql_error(db.execute("DELETE FRM t", &[]));
    assert_eq!((e.message.as_str(), e.position), ("syntax error at or near \"FRM\"", Some(8)));
    let long = "k".repeat(600);
    assert_eq!(sql_error(db.execute("INSERT INTO t VALUES (1, $1)", &[long.into()])).code, "54000");
}

#[test]
fn select_order_limit_and_names() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, \"Grupa\" TEXT, n INT)",
        "INSERT INTO t VALUES (3, 'b', NULL), (1, 'a', 10), (2, 'b', 5), (4, 'a', 10)",
    ]);
    for (sql, want) in [
        ("SELECT id FROM t", "1; 2; 3; 4"),
        ("SELECT id FROM t ORDER BY id DESC", "4; 3; 2; 1"),
        ("SELECT id FROM t ORDER BY n, id DESC", "2; 4; 1; 3"),
        ("SELECT id FROM t ORDER BY n DESC, id", "3; 1; 4; 2"),
        ("SELECT id FROM t ORDER BY n DESC NULLS LAST, id", "1; 4; 2; 3"),
        ("SELECT id FROM t ORDER BY n NULLS FIRST, 1", "3; 2; 1; 4"),
        ("SELECT -id AS id FROM t ORDER BY id", "-4; -3; -2; -1"), // alias wygrywa z kolumną
        ("SELECT id FROM t ORDER BY -id LIMIT 2 OFFSET 1", "3; 2"),
        ("SELECT id FROM t OFFSET 1 ROWS FETCH NEXT 2 ROWS ONLY", "2; 3"),
        ("SELECT id FROM t LIMIT 0", ""),
        ("SELECT id FROM t LIMIT NULL OFFSET 3", "4"),
        ("SELECT x.id, x.* FROM public.t AS x WHERE x.\"Grupa\" = 'a' AND n = 10 LIMIT 1", "1|1|a|10"),
        ("SELECT 1 WHERE false", ""),
        ("SELECT id + 1 next, n IS NULL FROM t WHERE n IS NULL", "4|true"),
    ] {
        assert_eq!(show(&db, sql), want, "{sql}");
    }
    let rows = db.query("SELECT id, \"Grupa\", 1, n::bigint, 'a'::varchar(3), true, n * 2 AS dwa FROM t", &[]).unwrap();
    let cols: Vec<(String, DataType)> = rows.columns().iter().map(|c| (c.name.clone(), c.data_type)).collect();
    let want = [
        ("id", DataType::Integer), ("Grupa", DataType::Text), ("?column?", DataType::Integer), ("n", DataType::BigInt),
        ("varchar", DataType::Varchar(Some(3))), ("bool", DataType::Boolean), ("dwa", DataType::Integer),
    ];
    assert_eq!(cols, want.map(|(n, t)| (n.to_string(), t)));
    let row = db.query("SELECT id, \"Grupa\" FROM t", &[]).unwrap().next().unwrap().unwrap();
    assert_eq!((row.get("Grupa"), row.get("grupa"), &row[0]), (Some(&"a".into()), None, &Value::Integer(1)));
}

#[test]
fn insert_update_delete_defaults_and_params() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id BIGINT PRIMARY KEY, name TEXT DEFAULT 'brak' NOT NULL, n INT DEFAULT 2 + 3, b BYTEA, ok BOOL)",
    ]);
    db.reopen(); // DEFAULT wraca z katalogu na dysku
    assert_eq!(db.execute("INSERT INTO t (id) VALUES (1), (2)", &[]).unwrap(), 2);
    let params = [3i64.into(), "Zażółć".into(), Value::Null, vec![0u8, 255].into(), true.into()];
    assert_eq!(db.execute("INSERT INTO t VALUES ($1, $2, $3, $4, $5)", &params).unwrap(), 1);
    db.execute("INSERT INTO t VALUES (4, DEFAULT, 1)", &[]).unwrap();
    assert_eq!(
        show(&db, "SELECT * FROM t"),
        "1|brak|5|NULL|NULL; 2|brak|5|NULL|NULL; 3|Zażółć|NULL|\\x00ff|true; 4|brak|1|NULL|NULL"
    );
    // wszystkie wyrażenia SET widzą stary wiersz; zmiana klucza nie zderza się sama ze sobą
    assert_eq!(db.execute("UPDATE t SET id = id + 1, n = id, ok = DEFAULT", &[]).unwrap(), 4);
    assert_eq!(show(&db, "SELECT id, n, ok FROM t"), "2|1|NULL; 3|2|NULL; 4|3|NULL; 5|4|NULL");
    assert_eq!(db.execute("UPDATE t SET name = name || $1 WHERE id = $2", &["!".into(), 4.into()]).unwrap(), 1);
    assert_eq!(show(&db, "SELECT name FROM t WHERE id = 4"), "Zażółć!");
    assert_eq!(db.execute("DELETE FROM t WHERE n >= $1", &[3.into()]).unwrap(), 2);
    assert_eq!(db.execute("DELETE FROM t", &[]).unwrap(), 2);
    assert_eq!(db.execute("DELETE FROM t", &[]).unwrap(), 0);
    for (params, want) in [(vec![], "08P01"), (vec![1.into(), 2.into()], "08P01"), (vec!["1".into()], "42883")] {
        assert_eq!(db.execute("DELETE FROM t WHERE id = $1", &params).unwrap_err().sqlstate(), want);
    }
    assert_eq!(db.execute("DELETE FROM t WHERE name = $1", &["a\0b".into()]).unwrap_err().sqlstate(), "22021");
    // tabela bez klucza głównego przyjmuje powtórzenia i pamięta kolejność wstawiania
    db.execute("CREATE TABLE log (msg TEXT)", &[]).unwrap();
    db.execute("INSERT INTO log VALUES ('b'), ('a'), ('b')", &[]).unwrap();
    db.execute("DELETE FROM log WHERE msg = 'a'", &[]).unwrap();
    db.execute("INSERT INTO log DEFAULT VALUES", &[]).unwrap();
    assert_eq!(show(&db, "SELECT * FROM log"), "b; b; NULL");
    db.check_integrity().unwrap();
}

/// Zakresy klucza głównego muszą dawać to samo, co pełny skan (wymuszony przez `+ 0`).
#[test]
fn key_ranges_match_full_scan() {
    let db = TempDb::with(&["CREATE TABLE t (a BIGINT, b INT, v INT, PRIMARY KEY (a, b))", "CREATE TABLE s (a BIGINT PRIMARY KEY)"]);
    let values = ["-9223372036854775808", "-1", "0", "1", "2", "9223372036854775807"];
    for a in values {
        db.execute(&format!("INSERT INTO s VALUES ({a})"), &[]).unwrap();
        db.execute(&format!("INSERT INTO t VALUES ({a}, 1, 1), ({a}, 2, 2), ({a}, 3, 3)"), &[]).unwrap();
    }
    let mut checked = 0;
    for a in values.iter().chain(&["NULL", "'1'", "1.5::float8", "1::smallint", "1 + 1"]) {
        for op in ["=", "<", "<=", ">", ">=", "<>"] {
            for tail in ["", "AND @b = 2", "AND @b > 1 AND @b <= 3", "AND 2 < @b", "AND @b BETWEEN 2 AND 9", "AND @b IN (1, 3)", "OR @b = 1"] {
                for cond in [format!("@a {op} {a} {tail}"), format!("{a} {op} @a {tail}")] {
                    let fast = cond.replace('@', "");
                    let slow = cond.replace("@a", "(a + 0)").replace("@b", "(b + 0)");
                    let q = |c: &str| show(&db, &format!("SELECT a, b FROM t WHERE {c} ORDER BY a, b"));
                    assert_eq!(q(&fast), q(&slow), "{fast}");
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 900);
    assert_eq!(show(&db, "SELECT a FROM s WHERE a IN (2, 1, NULL, 2, 77, -1)"), "-1; 1; 2");
    assert_eq!(show(&db, "SELECT a FROM s WHERE a IN (2, 1.0::float8)"), "1; 2");
    assert_eq!(show(&db, "SELECT b FROM t WHERE a = 1 ORDER BY b LIMIT 2"), "1; 2");
}

#[test]
fn transactions_and_schema_changes() {
    let db = TempDb::with(&["CREATE TABLE t (id INT PRIMARY KEY)", "INSERT INTO t VALUES (1)"]);
    // rollback cofa też CREATE i DROP; numer wersji schematu użyty ponownie nie myli pamięci podręcznej
    let mut tx = db.begin().unwrap();
    tx.execute("DROP TABLE t", &[]).unwrap();
    tx.execute("CREATE TABLE t (other TEXT)", &[]).unwrap();
    tx.execute("INSERT INTO t VALUES ('x')", &[]).unwrap();
    assert_eq!(tx.query("SELECT other FROM t", &[]).unwrap().count(), 1);
    assert_eq!(show(&db, "SELECT id FROM t"), "1");
    tx.rollback();
    assert_eq!(show(&db, "SELECT id FROM t"), "1");

    // czytelnik ze starym snapshotem widzi starą tabelę po jej usunięciu i odtworzeniu
    let r = db.read();
    db.execute("DROP TABLE t", &[]).unwrap();
    assert_eq!(code(&db, "SELECT * FROM t"), "42P01");
    db.execute("CREATE TABLE t (name TEXT)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES ('nowa')", &[]).unwrap();
    assert_eq!(show(&db, "SELECT * FROM t"), "nowa");
    let old: Vec<_> = r.query("SELECT id FROM t", &[]).unwrap().map(|x| x.unwrap()[0].clone()).collect();
    assert_eq!(old, [Value::Integer(1)]);
    r.check_integrity().unwrap();
    drop(r);

    // błąd przerywa transakcję, jak w PostgreSQL
    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES ('a')", &[]).unwrap();
    for row in tx.query("SELECT name FROM t", &[]).unwrap() {
        tx.execute("INSERT INTO t VALUES ($1)", &[row.unwrap()[0].clone()]).unwrap();
    }
    assert_eq!(tx.query("SELECT 1 / 0", &[]).err().unwrap().sqlstate(), "22012");
    assert!(matches!(tx.execute("INSERT INTO t VALUES ('b')", &[]), Err(Error::TransactionAborted)));
    assert!(matches!(tx.commit(), Err(Error::TransactionAborted)));
    assert_eq!(show(&db, "SELECT * FROM t"), "nowa");

    // dane klucz–wartość i tabele w jednej transakcji, ale w osobnych drzewach
    let mut tx = db.begin().unwrap();
    tx.put(b"k", b"v").unwrap();
    tx.execute("DELETE FROM t", &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(db.iter().count(), 1);
    assert_eq!(show(&db, "SELECT * FROM t"), "");
    db.check_integrity().unwrap();
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D) % n
    }
}

/// Losowe instrukcje porównywane z `BTreeMap`; mały cache i ponowne otwieranie pliku.
#[test]
fn random_statements_match_reference_model() {
    let mut db = TempDb::with(&["CREATE TABLE t (id INT PRIMARY KEY, v TEXT, n INT)"]);
    let mut model: BTreeMap<i32, (String, i32)> = BTreeMap::new();
    let mut rng = Rng(0xC0FFEE);
    for step in 0..6000 {
        let id = rng.below(800) as i32;
        let hi = id + rng.below(60) as i32;
        let n = rng.below(100) as i32;
        let len = if rng.below(20) == 0 { 6000 } else { rng.below(300) };
        let v: String = (0..len).map(|_| (b'a' + rng.below(26) as u8) as char).collect();
        match rng.below(100) {
            0..60 => {
                let r = db.execute("INSERT INTO t VALUES ($1, $2, $3)", &[id.into(), v.as_str().into(), n.into()]);
                match r {
                    Ok(1) => assert!(model.insert(id, (v, n)).is_none()),
                    Err(e) if e.sqlstate() == "23505" => assert!(model.contains_key(&id)),
                    other => panic!("{other:?}"),
                }
            }
            60..75 => {
                let c = db.execute("UPDATE t SET v = $1 WHERE id BETWEEN $2 AND $3 AND n < 50", &[v.as_str().into(), id.into(), hi.into()]);
                let hits: Vec<_> = model.range_mut(id..=hi).filter(|(_, x)| x.1 < 50).collect();
                assert_eq!(c.unwrap(), hits.len() as u64);
                hits.into_iter().for_each(|(_, x)| x.0 = v.clone());
            }
            75..85 => {
                // przesunięcie kluczy: może się zderzyć z istniejącymi i wtedy nic się nie zmienia
                let c = db.execute("UPDATE t SET id = id + 7 WHERE id >= $1 AND id <= $2", &[id.into(), hi.into()]);
                let moved: Vec<_> = model.range(id..=hi).map(|(k, x)| (*k, x.clone())).collect();
                let mut next = model.clone();
                moved.iter().for_each(|(k, _)| drop(next.remove(k)));
                let clash = moved.iter().any(|(k, _)| next.contains_key(&(k + 7)));
                assert_eq!(c.is_err(), clash);
                if !clash {
                    next.extend(moved.into_iter().map(|(k, x)| (k + 7, x)));
                    model = next;
                }
            }
            85..99 => {
                let c = db.execute("DELETE FROM t WHERE id > $1 AND id < $2", &[id.into(), hi.into()]).unwrap();
                let before = model.len();
                model.retain(|k, _| !(*k > id && *k < hi));
                assert_eq!(c, (before - model.len()) as u64);
            }
            _ if rng.below(8) == 0 => {
                assert_eq!(db.execute("DELETE FROM t", &[]).unwrap(), model.len() as u64);
                model.clear();
            }
            _ => db.reopen(),
        }
        if step % 500 == 499 {
            db.check_integrity().unwrap();
            let rows = db.query("SELECT id, v, n FROM t", &[]).unwrap().map(|r| {
                let r = r.unwrap();
                (r[0].as_i64().unwrap() as i32, (r[1].as_str().unwrap().to_string(), r[2].as_i64().unwrap() as i32))
            });
            assert!(rows.eq(model.clone()), "step {step}");
        }
    }
    db.execute("DROP TABLE t", &[]).unwrap();
    let s = db.check_integrity().unwrap();
    assert_eq!(s.entries, 1); // w katalogu został tylko licznik tabel
    assert_eq!(s.free_pages + 2, s.total_pages); // wszystko inne wróciło na listę wolnych
}

/// Rosnące ID w kilku tabelach naraz: każda ma własne drzewo, więc każda wypełnia strony do końca.
#[test]
fn interleaved_tables_keep_pages_full() {
    let db = TempDb::with(&["CREATE TABLE a (id INT PRIMARY KEY, v TEXT)", "CREATE TABLE b (id INT PRIMARY KEY, v TEXT)"]);
    let mut tx = db.begin().unwrap();
    for i in 0..5000 {
        for t in ["a", "b"] {
            tx.execute(&format!("INSERT INTO {t} VALUES ($1, 'abcdefghijklmnopqrstuvwxyz')"), &[i.into()]).unwrap();
        }
    }
    tx.commit().unwrap();
    let s = db.check_integrity().unwrap();
    assert!(s.leaf_fill > 0.95, "{s:?}");
}

/// Losowo poskładane i zepsute zapytania: wynik albo błąd SQL, nigdy panika.
#[test]
fn garbage_sql_never_panics() {
    let db = TempDb::with(&["CREATE TABLE t (id INT PRIMARY KEY, v TEXT)", "INSERT INTO t VALUES (1, 'ą'), (2, NULL)"]);
    let words = [
        "SELECT", "FROM", "t", "WHERE", "id", "v", "*", ",", "(", ")", "=", "<", "-", "+", "/", "%", "||", "1", "0", "2.5", "'a'", "''",
        "NULL", "NOT", "AND", "OR", "IN", "BETWEEN", "LIKE", "ESCAPE", "IS", "DISTINCT", "::", "int", "text", "varchar(1)", "float8", "bytea",
        "CAST", "AS", "ORDER", "BY", "LIMIT", "OFFSET", "FETCH", "FIRST", "ROWS", "ONLY", "INSERT INTO t", "VALUES", "DEFAULT", "UPDATE t SET",
        "DELETE FROM t", "true", "-9223372036854775808", "99999999999999999999", "E'\\x", "\"", "$1", "ż", ".", ";", "--", "/*", "smallint", "id = id",
    ];
    let starts = ["SELECT", "SELECT id FROM t WHERE", "SELECT v, id FROM t ORDER BY", "UPDATE t SET v =", "DELETE FROM t WHERE", "INSERT INTO t VALUES (3,", ""];
    let mut rng = Rng(77);
    let mut ok = 0;
    for _ in 0..60_000 {
        let mut sql = starts[rng.below(starts.len() as u64) as usize].to_string();
        for _ in 0..1 + rng.below(9) {
            sql.push(' ');
            sql.push_str(words[rng.below(words.len() as u64) as usize]);
        }
        let mut tx = db.begin().unwrap(); // porzucona = bez zmian w danych
        let results = [tx.execute(&sql, &[]).map(|_| ()), db.query(&sql, &[]).and_then(|mut r| r.try_for_each(|r| r.map(drop)))];
        for r in results {
            match r {
                Ok(()) => ok += 1,
                Err(Error::Sql(_)) => {}
                Err(e) => panic!("{sql}: {e}"),
            }
        }
    }
    assert!(ok > 500, "too few valid statements: {ok}");
    assert_eq!(show(&db, "SELECT * FROM t"), "1|ą; 2|NULL");
}

#[test]
fn deep_expressions_fail_cleanly_and_long_ones_work() {
    let db = TempDb::with(&["CREATE TABLE t (id INT PRIMARY KEY)", "INSERT INTO t VALUES (777)"]);
    // Wątek z małym stosem (domyślny w Javie to 1 MiB). Bez optymalizacji ramki stosu są dużo większe.
    let stack = if cfg!(debug_assertions) { 2 << 20 } else { 512 << 10 };
    let run = || {
        for sql in [
            format!("SELECT {}1{}", "(".repeat(100_000), ")".repeat(100_000)),
            format!("SELECT {} true", "NOT ".repeat(100_000)),
            format!("SELECT {}1", "- ".repeat(100_000)),
            format!("SELECT 1{}", " + 1".repeat(100_000)),
            format!("SELECT 1{}", "::int".repeat(100_000)),
        ] {
            assert_eq!(code(&db, &sql), "54001");
        }
        assert_eq!(show(&db, &format!("SELECT {}1{}", "(".repeat(90), ")".repeat(90))), "1");
        assert_eq!(show(&db, &format!("SELECT {} true", "NOT ".repeat(90))), "true");
        assert_eq!(show(&db, &format!("SELECT 1{}", " + 1".repeat(90))), "91");
        let ids: Vec<String> = (0..5000).map(|i| format!("id = {i}")).collect();
        assert_eq!(show(&db, &format!("SELECT id FROM t WHERE {}", ids.join(" OR "))), "777");
    };
    std::thread::scope(|s| {
        std::thread::Builder::new().stack_size(stack).spawn_scoped(s, run).unwrap().join().unwrap();
    });
}

/// Przelewy z wielu wątków: suma w każdym snapshocie SQL jest stała, także gdy ktoś zmienia schemat.
#[test]
fn concurrent_sql_keeps_snapshots_consistent() {
    let db = TempDb::with(&["CREATE TABLE acc (id INT PRIMARY KEY, n INT NOT NULL)"]);
    for i in 0..20 {
        db.execute("INSERT INTO acc VALUES ($1, 100)", &[i.into()]).unwrap();
    }
    let db = &*db;
    std::thread::scope(|s| {
        for seed in 1..4u64 {
            s.spawn(move || {
                let mut rng = Rng(seed * 7919);
                for i in 0..300 {
                    let (a, b) = (rng.below(20) as i32, rng.below(20) as i32);
                    let mut tx = db.begin().unwrap();
                    tx.execute("UPDATE acc SET n = n - 1 WHERE id = $1", &[a.into()]).unwrap();
                    tx.execute("UPDATE acc SET n = n + 1 WHERE id = $1", &[b.into()]).unwrap();
                    if i % 10 == 0 {
                        tx.execute(&format!("CREATE TABLE tmp{seed} (x INT)"), &[]).unwrap();
                        tx.execute(&format!("DROP TABLE tmp{seed}"), &[]).unwrap();
                    }
                    tx.commit().unwrap();
                }
            });
            s.spawn(move || {
                for _ in 0..300 {
                    let sum: i64 = db.query("SELECT n FROM acc", &[]).unwrap().map(|r| r.unwrap()[0].as_i64().unwrap()).sum();
                    assert_eq!(sum, 2000);
                }
            });
        }
    });
    db.check_integrity().unwrap();
}

/// Drzewo tabeli rośnie do kilku poziomów i kurczy się do zera, usuwane po jednym wierszu
/// z różnych stron. Korzeń zostaje na swojej stronie, żadna strona nie ginie.
#[test]
fn table_tree_grows_and_shrinks_row_by_row() {
    let db = TempDb::with(&["CREATE TABLE t (k TEXT PRIMARY KEY, n INT)"]);
    let key = |i: i32| format!("{}{i:05}", "x".repeat(300)); // długi wspólny początek = wysokie drzewo
    for round in 0..3 {
        let mut tx = db.begin().unwrap();
        for i in 0..1500 {
            tx.execute("INSERT INTO t VALUES ($1, $2)", &[key(i * 7 % 1500).into(), i.into()]).unwrap();
        }
        tx.commit().unwrap();
        assert!(db.check_integrity().unwrap().depth >= 3);
        for i in 0..1500 {
            let k = match round {
                0 => i,                                              // od początku
                1 => 1499 - i,                                       // od końca
                _ => if i % 2 == 0 { i / 2 } else { 1499 - i / 2 },  // z obu stron do środka
            };
            assert_eq!(db.execute("DELETE FROM t WHERE k = $1", &[key(k).into()]).unwrap(), 1);
            if i % 50 == 0 || i > 1480 {
                assert_eq!(db.check_integrity().unwrap().entries, 1499 - i as u64 + 2); // + 2 wpisy katalogu
            }
        }
        assert_eq!(show(&db, "SELECT k FROM t"), "");
    }
}
