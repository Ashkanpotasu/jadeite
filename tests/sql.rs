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
        ("SELECT 1.5::float8 % 2", "42883"), ("SELECT 1.5 / 0", "22012"), ("SELECT 99999999999999999999::bigint", "22003"),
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
        ("CREATE TABLE x (a INT REFERENCES t)", "0A000"), ("SELECT * FROM t JOIN t x ON true", "0A000"),
        ("SELECT * FROM t, t x", "0A000"), ("SELECT id FROM t FOR UPDATE", "0A000"),
        ("SELECT (SELECT 1)", "0A000"), ("SELECT CASE WHEN true THEN 1 END", "0A000"),
        ("INSERT INTO t VALUES (9, 'x') ON CONFLICT DO NOTHING", "0A000"), ("BEGIN", "0A000"),
        ("ALTER TABLE t ADD x INT", "0A000"), ("SELECT now() - now()", "0A000"), ("SELECT '{}'::jsonb", "0A000"), ("SELECT 1 ^ 2", "0A000"),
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
    // indeksy muszą nadążać za każdą zmianą; u = id w innej postaci, więc jest unikalne jak id
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v TEXT, n INT, u NUMERIC(9,1) UNIQUE)",
        "CREATE INDEX ON t (n)",
        "CREATE INDEX ON t (n, u)",
    ]);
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
                let r = db.execute("INSERT INTO t VALUES ($1, $2, $3, -$1 / 2.0)", &[id.into(), v.as_str().into(), n.into()]);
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
                let c = db.execute("UPDATE t SET id = id + 7, u = -(id + 7) / 2.0 WHERE id >= $1 AND id <= $2", &[id.into(), hi.into()]);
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
        if step % 5 == 0 {
            let by_n = format!("{:?}", model.iter().filter(|(_, x)| x.1 == n).map(|(k, _)| *k).collect::<Vec<_>>());
            let got = show(&db, &format!("SELECT id FROM t WHERE n = {n} ORDER BY id"));
            assert_eq!(format!("[{}]", got.replace(';', ",")), by_n);
            let by_u = if model.contains_key(&id) { id.to_string() } else { String::new() };
            assert_eq!(show(&db, &format!("SELECT id FROM t WHERE u = -{id} / 2.0")), by_u);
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
    assert_eq!(s.entries, 1); // w katalogu został tylko licznik obiektów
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
        "DELETE FROM t", "RETURNING", "GROUP", "HAVING", "count(*)", "sum(", "max(", "coalesce(", "round(", "now()", "numeric(3,1)", "date", "'2024-01-31'", "timestamptz", "true", "-9223372036854775808", "99999999999999999999", "E'\\x", "\"", "$1", "ż", ".", ";", "--", "/*", "smallint", "id = id",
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
        // porzucone transakcje = bez zmian w danych
        let mut tx = db.begin().unwrap();
        let executed = tx.execute(&sql, &[]).map(drop);
        drop(tx);
        let mut tx = db.begin().unwrap();
        let queried = tx.query(&sql, &[]).map(drop);
        drop(tx);
        let results = [
            executed,
            queried,
            db.read().query(&sql, &[]).and_then(|mut r| r.try_for_each(|r| r.map(drop))),
        ];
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
                assert_eq!(db.check_integrity().unwrap().entries, 1499 - i as u64 + 3); // + 3 wpisy katalogu
            }
        }
        assert_eq!(show(&db, "SELECT k FROM t"), "");
    }
}

#[test]
fn numeric_dates_uuid_and_functions() {
    let db = TempDb::new();
    for (e, want) in [
        ("1.5", "1.5"), ("1 + 1.50", "2.50"), ("99999999999999999999 + 1", "100000000000000000000"), ("1.10 * 2.0", "2.200"),
        ("10 / 4.0", "2.5000000000000000"), ("1 / 3.0", "0.33333333333333333333"), ("7.5 % 2", "1.5"), ("-(1.5)", "-1.5"),
        ("2.5::int", "3"), ("2.5::float8::int", "2"), ("1.005::numeric(10,2)", "1.01"), ("1e3", "1000"), ("1.0 = 1.00", "true"),
        ("0.1 + 0.2 = 0.3", "true"), ("1.5 + 1::float8", "2.5"), ("'12.50'::numeric(5,1)", "12.5"), ("1 = 1.0", "true"),
        ("round(2.567, 2)", "2.57"), ("round(1250, -2)", "1300"), ("round(-1250.5, -2)", "-1300"), ("round(1249, -2)", "1200"), ("round(-2.5)", "-3"),
        ("round(2.5::float8)", "2"), ("abs(-5)", "5"), ("abs(-1.20)", "1.20"), ("round(5, -200000)", "0"),
        ("'2024-02-29'::date + 1", "2024-03-01"), ("DATE '2024-03-01' - DATE '2024-02-28'", "2"), ("1 + DATE '1999-12-31'", "2000-01-01"),
        ("'2024-01-01'::timestamp", "2024-01-01 00:00:00"), ("TIMESTAMPTZ '2024-01-01 10:00+02'", "2024-01-01 08:00:00+00"),
        ("'2024-01-01 10:00:00.1234567'::timestamp", "2024-01-01 10:00:00.123457"), ("'2024-05-06 07:08:09.6'::timestamp(0)", "2024-05-06 07:08:10"),
        ("TIME '23:59:59.5'", "23:59:59.5"), ("DATE '2024-01-01' < TIMESTAMP '2024-01-01 00:00:01'", "true"),
        ("'2024-05-06 07:08:09'::timestamp::date", "2024-05-06"), ("now() = current_timestamp", "true"), ("current_date = now()::date", "true"),
        ("'A0EEBC99-9c0b-4ef8-bb6d-6bb9bd380a11'::uuid", "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"), ("length(gen_random_uuid()::text)", "36"),
        ("gen_random_uuid() = gen_random_uuid()", "false"),
        ("coalesce(NULL, 2, 3.5)", "2"), ("coalesce(NULL, 'x')", "x"), ("coalesce(NULL, NULL)", "NULL"), ("nullif(1, 1)", "NULL"), ("nullif(1, 2)", "1"),
        ("lower('ŻÓŁĆ') || upper('ß')", "żółćß"), ("length('żółć')", "4"), ("length(NULL)", "NULL"),
    ] {
        assert_eq!(show(&db, &format!("SELECT {e}")), want, "{e}");
    }
    for (e, want) in [
        ("'2023-02-29'::date", "22008"), ("'abc'::date", "22007"), ("'x'::uuid", "22P02"), ("'1.x'::numeric", "22P02"), ("1000::numeric(3,0)", "22003"),
        ("nope(1)", "42883"), ("lower(1)", "42883"), ("round(1.5::float8, 1)", "42883"), ("coalesce(1, true)", "42804"), ("true + 1.5", "42883"),
        ("'NaN'::numeric", "0A000"), ("DATE '2024-01-01' + 2000000000", "22008"), ("nextval('nope')", "42P01"), ("sum(1) + sum(sum(1))", "42803"),
    ] {
        assert_eq!(code(&db, &format!("SELECT {e}")), want, "{e}");
    }
    // wartości wracają z pliku i działają jako klucz główny oraz indeks
    let mut db = TempDb::with(&[
        "CREATE TABLE t (n NUMERIC(12,3), d DATE, ts TIMESTAMPTZ, u UUID UNIQUE, tm TIME, PRIMARY KEY (n, d, ts))",
        "INSERT INTO t VALUES (10, '2024-01-02', '2024-01-02 03:04:05.678Z', 'a0eebc999c0b4ef8bb6d6bb9bd380a11', '01:02')",
        "INSERT INTO t VALUES (-2.5, '0001-01-01', '1969-12-31 23:59:59+00', NULL, NULL), (9.75, '2024-01-02', '2024-01-01', NULL, NULL)",
    ]);
    db.reopen();
    assert_eq!(show(&db, "SELECT n, d FROM t"), "-2.500|0001-01-01; 9.750|2024-01-02; 10.000|2024-01-02");
    assert_eq!(show(&db, "SELECT * FROM t WHERE u = 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'"),
        "10.000|2024-01-02|2024-01-02 03:04:05.678+00|a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11|01:02:00");
    for (w, want) in [("n = 10", "1"), ("n = 10.0001", "0"), ("n = 10::float8", "1"), ("n > 9.7", "2"), ("n = 9.75 AND d = '2024-01-02'::timestamp", "1"),
        ("n = 9.75 AND d >= '2024-01-01 12:00'::timestamp", "1"), ("n = 10 AND d = '2024-01-02' AND ts > DATE '2024-01-02'", "1")] {
        assert_eq!(show(&db, &format!("SELECT count(*) FROM t WHERE {w}")), want, "{w}");
    }
    let now = std::time::SystemTime::now();
    assert_eq!(db.query("SELECT $1 <= now()", &[now.into()]).unwrap().next().unwrap().unwrap()[0], Value::Boolean(true));
    db.check_integrity().unwrap();
}

#[test]
fn sequences_and_identity() {
    let mut db = TempDb::with(&[
        "CREATE SEQUENCE s START 10 INCREMENT BY 50",
        "CREATE TABLE a (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, v TEXT)",
        "CREATE TABLE b (id SERIAL, v TEXT, n BIGINT DEFAULT nextval('s'))",
    ]);
    assert_eq!(show(&db, "SELECT nextval('s'), nextval('public.s')"), "10|60");
    // wydane numery nie wracają po rollbacku (Hibernate używa ich dalej)
    let mut tx = db.begin().unwrap();
    assert_eq!(tx.query("SELECT nextval('s')", &[]).unwrap().next().unwrap().unwrap()[0], Value::BigInt(110));
    tx.rollback();
    assert_eq!(show(&db, "SELECT nextval('s')"), "160");
    db.reopen();
    assert_eq!(show(&db, "SELECT nextval('s')"), "210");

    assert_eq!(show(&db, "INSERT INTO a (v) VALUES ('x'), ('y') RETURNING id, v"), "1|x; 2|y");
    assert_eq!(code(&db, "INSERT INTO a VALUES (5, 'z')"), "428C9");
    assert_eq!(code(&db, "UPDATE a SET id = 5"), "428C9");
    assert_eq!(show(&db, "INSERT INTO a OVERRIDING SYSTEM VALUE VALUES (7, 'z') RETURNING *"), "7|z");
    assert_eq!(show(&db, "INSERT INTO a VALUES (DEFAULT, 'q') RETURNING id"), "3");
    assert_eq!(show(&db, "INSERT INTO b (v) VALUES ('x') RETURNING *"), "1|x|260");
    assert_eq!(show(&db, "INSERT INTO b VALUES (40, 'y', 0) RETURNING id"), "40");

    db.reopen();
    assert_eq!(show(&db, "INSERT INTO a (v) VALUES ('po otwarciu') RETURNING id"), "4");

    let r = db.read();
    assert_eq!(r.query("SELECT nextval('s')", &[]).err().unwrap().sqlstate(), "25006");
    drop(r);
    for (sql, want) in [
        ("DROP SEQUENCE s", "2BP01"), ("DROP SEQUENCE a_id_seq", "2BP01"), ("DROP SEQUENCE nope", "42P01"), ("CREATE SEQUENCE a", "42P07"),
        ("CREATE SEQUENCE z INCREMENT BY 0", "22023"), ("CREATE SEQUENCE small MINVALUE 0 MAXVALUE 1 START 1", "ok"), ("SELECT nextval('small')", "ok"),
        ("SELECT nextval('small')", "2200H"), ("CREATE SEQUENCE z MAXVALUE 1", "22023"), ("SELECT setval('small', 5)", "22003"), ("SELECT setval('small', 1, false)", "ok"),
        ("SELECT nextval('small')", "ok"), ("DROP TABLE b", "ok"), ("DROP SEQUENCE s, small", "ok"), ("SELECT nextval('s')", "42P01"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    // sekwencja utworzona na nowo pod tą samą nazwą zaczyna od początku, także po rollbacku
    let mut tx = db.begin().unwrap();
    tx.execute("CREATE SEQUENCE s START 500", &[]).unwrap();
    tx.query("SELECT nextval('s')", &[]).unwrap();
    tx.rollback();
    db.execute("CREATE SEQUENCE s", &[]).unwrap();
    assert_eq!(show(&db, "SELECT nextval('s')"), "1");
    db.check_integrity().unwrap();

    // numery z wielu wątków są różne (ręcznie wstawione 7 zderzyłoby się z sekwencją)
    db.execute("DELETE FROM a", &[]).unwrap();
    let ids = std::thread::scope(|s| {
        let db = &*db;
        let t: Vec<_> = (0..4).map(|_| s.spawn(move || (0..50).map(|_| show(db, "INSERT INTO a (v) VALUES ('t') RETURNING id")).collect::<Vec<_>>())).collect();
        t.into_iter().flat_map(|t| t.join().unwrap()).collect::<Vec<_>>()
    });
    assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 200);
}

#[test]
fn unique_check_indexes_and_returning() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, email TEXT UNIQUE, a INT, b INT, CONSTRAINT ab UNIQUE (a, b), CHECK (a <> b), n INT CHECK (n > 0))",
        "INSERT INTO t VALUES (1, 'x', 1, 2, 5), (2, NULL, 1, NULL, NULL), (3, NULL, 1, NULL, 7)", // NULL-e się nie powtarzają
    ]);
    let e = sql_error(db.execute("INSERT INTO t VALUES (4, 'x')", &[]));
    assert_eq!((e.code, e.message.as_str()), ("23505", "duplicate key value violates unique constraint \"t_email_key\""));
    assert_eq!(e.detail.as_deref(), Some("Key (email)=(x) already exists."));
    assert!(sql_error(db.execute("INSERT INTO t VALUES (4, 'y', 1, 2)", &[])).message.contains("\"ab\""));
    let e = sql_error(db.execute("INSERT INTO t VALUES (4, 'y', 3, 3)", &[]));
    assert_eq!((e.code, e.message.as_str()), ("23514", "new row for relation \"t\" violates check constraint \"t_check\""));
    assert_eq!(e.detail.as_deref(), Some("Failing row contains (4, y, 3, 3, null)."));
    assert!(sql_error(db.execute("UPDATE t SET n = n - 5", &[])).message.contains("\"t_n_check\""));
    // zamiana wartości unikalnych w jednej instrukcji
    db.execute("UPDATE t SET email = 'y' WHERE id = 2", &[]).unwrap();
    assert_eq!(db.execute("UPDATE t SET b = id * 10", &[]).unwrap(), 3);
    assert_eq!(db.execute("UPDATE t SET b = 40 - b, id = 4 - id", &[]).unwrap(), 3);
    db.check_integrity().unwrap();
    assert_eq!(code(&db, "UPDATE t SET email = 'x' WHERE email = 'y'"), "23505");
    assert_eq!(show(&db, "SELECT id, b FROM t WHERE email IN ('x', 'y', 'x') ORDER BY id DESC"), "3|30; 2|20");

    for (sql, want) in [
        ("CREATE INDEX i ON t (n)", "ok"), ("CREATE INDEX i ON t (a)", "42P07"), ("CREATE INDEX IF NOT EXISTS i ON t (a)", "ok"),
        ("CREATE UNIQUE INDEX u ON t (a)", "23505"), ("CREATE UNIQUE INDEX u ON t (b, a)", "ok"), ("CREATE INDEX ON t (nope)", "42703"),
        ("CREATE INDEX ON nope (a)", "42P01"), ("DROP INDEX t_email_key", "2BP01"), ("DROP INDEX t_pkey", "2BP01"), ("DROP INDEX nope", "42704"),
        ("CREATE TABLE i (a INT)", "42P07"), ("CREATE TABLE x (a INT, UNIQUE (a, a))", "42701"), ("CREATE TABLE x (a INT CHECK (a))", "42804"),
        ("CREATE TABLE x (a INT CHECK (sum(a) > 1))", "42803"), ("DROP INDEX u", "ok"), ("DROP INDEX IF EXISTS u", "ok"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    assert_eq!(sql_error(db.execute("UPDATE t SET email = $1 WHERE id = 1", &["k".repeat(600).into()])).code, "54000");
    db.reopen();
    assert_eq!(show(&db, "SELECT id FROM t WHERE n = 7"), "1");
    assert_eq!(show(&db, "UPDATE t AS x SET n = 1 WHERE n = 7 RETURNING x.id, n + 1 AS m"), "1|2");
    assert_eq!(show(&db, "DELETE FROM t WHERE id < 3 RETURNING id"), "1; 2");
    assert_eq!(code(&db, "DELETE FROM t RETURNING count(*)"), "42803");
    assert_eq!(db.execute("DELETE FROM t RETURNING id", &[]).unwrap(), 1);
    db.execute("INSERT INTO t VALUES (1, 'x')", &[]).unwrap();
    db.execute("DELETE FROM t", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, 'x')", &[]).unwrap();
    db.check_integrity().unwrap();
    db.execute("DROP TABLE t", &[]).unwrap();
    let s = db.check_integrity().unwrap();
    assert_eq!((s.entries, s.free_pages + 2), (1, s.total_pages));
}

#[test]
fn grouping_and_aggregates() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, g TEXT, n INT, p NUMERIC(8,2), f FLOAT8, ok BOOL)",
        "INSERT INTO t VALUES (1,'a',10,1.50,0.5,true), (2,'b',20,2.25,1.5,false), (3,'a',NULL,NULL,NULL,NULL), (4,NULL,10,1,2,true), (5,NULL,30,4,4,true)",
    ]);
    for (sql, want) in [
        ("SELECT count(*), count(n), count(DISTINCT n), sum(n), avg(n), min(g), max(n) FROM t", "5|4|3|70|17.5000000000000000|a|30"),
        ("SELECT sum(p), avg(p), sum(f), avg(f), bool_and(ok), bool_or(ok) FROM t", "8.75|2.1875000000000000|8|2|false|true"),
        ("SELECT count(*), sum(n), max(g) FROM t WHERE id > 99", "0|NULL|NULL"),
        ("SELECT g, count(*) FROM t WHERE id > 99 GROUP BY g", ""),
        ("SELECT g, count(*), sum(n) FROM t GROUP BY g ORDER BY g", "a|2|10; b|1|20; NULL|2|40"),
        ("SELECT g, count(*) AS c FROM t GROUP BY 1 HAVING count(*) > 1 ORDER BY c, g DESC", "NULL|2; a|2"),
        ("SELECT n / 10 AS k, count(*) FROM t GROUP BY n / 10 ORDER BY k NULLS FIRST", "NULL|1; 1|2; 2|1; 3|1"),
        ("SELECT n + 1, sum(id) + 1 FROM t GROUP BY n ORDER BY max(id) DESC LIMIT 2", "31|6; 11|6"),
        ("SELECT g, n FROM t GROUP BY id ORDER BY id LIMIT 2", "a|10; b|20"), // id to klucz główny
        ("SELECT ok, g, count(*) FROM t GROUP BY ok, g ORDER BY ok, g", "false|b|1; true|a|1; true|NULL|2; NULL|a|1"),
        ("SELECT DISTINCT n FROM t ORDER BY n", "10; 20; 30; NULL"),
        ("SELECT DISTINCT n FROM t ORDER BY n DESC OFFSET 1 LIMIT 2", "30; 20"),
        ("SELECT 1 FROM t HAVING count(*) > 4", "1"), ("SELECT count(*)", "1"),
        ("SELECT DISTINCT count(*) FROM t GROUP BY g ORDER BY count(*)", "1; 2"),
    ] {
        assert_eq!(show(&db, sql), want, "{sql}");
    }
    for (sql, want) in [
        ("SELECT g, count(*) FROM t", "42803"), ("SELECT n FROM t GROUP BY g", "42803"), ("SELECT * FROM t WHERE count(*) > 1", "42803"),
        ("SELECT sum(count(*)) FROM t", "42803"), ("SELECT sum(g) FROM t", "42883"), ("SELECT count(*) FROM t GROUP BY count(*)", "42803"),
        ("SELECT DISTINCT n FROM t ORDER BY id", "42P10"), ("SELECT count(*) AS c FROM t GROUP BY c", "42803"), ("SELECT g FROM t GROUP BY 2", "42P10"),
        ("SELECT max(ok) FROM t", "42883"), ("SELECT lower(DISTINCT g) FROM t", "42809"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    let types: Vec<_> = db.query("SELECT count(*), sum(n), avg(n), sum(f) FROM t", &[]).unwrap().columns().iter().map(|c| (c.name.clone(), c.data_type)).collect();
    let want = [("count", DataType::BigInt), ("sum", DataType::BigInt), ("avg", DataType::Numeric(None)), ("sum", DataType::Double)];
    assert!(types.iter().map(|(n, t)| (n.as_str(), *t)).eq(want), "{types:?}");
}

/// Plik zapisany przez prawdziwą wersję z formatem 4 (faza 5a) otwiera się i działa dalej.
#[test]
fn format_4_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format4.jdt")).unwrap();
    for round in 0..2 {
        db.reopen();
        db.check_integrity().unwrap();
        assert_eq!(db.get(b"k").unwrap().unwrap(), b"v");
        assert_eq!(show(&db, "SELECT * FROM t WHERE id < 3"), "1|x|1.5; 2|abc|NULL");
        assert_eq!(show(&db, "SELECT * FROM f"), "-1; 2.5");
        assert_eq!(show(&db, "SELECT v FROM n"), "a; b");
        if round == 0 {
            assert!(sql_error(db.execute("INSERT INTO t VALUES (1)", &[])).message.contains("t_pkey"));
            db.execute("CREATE INDEX ON t (name)", &[]).unwrap();
            db.execute("INSERT INTO t (id) VALUES (3)", &[]).unwrap();
            db.execute("INSERT INTO f VALUES (9)", &[]).unwrap();
            db.execute("DELETE FROM f WHERE d = 9", &[]).unwrap();
        }
    }
    assert_eq!(show(&db, "SELECT id FROM t WHERE name = 'abc' ORDER BY id"), "2; 3");
    db.execute("DROP TABLE t, n, f", &[]).unwrap();
    db.check_integrity().unwrap();
}
