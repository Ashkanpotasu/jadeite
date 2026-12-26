//! `NaN` i nieskończoność w `numeric`, `infinity` w datach i interwałach oraz daty zapisane inaczej niż w ISO (0.14.0, 26c).
//! Zgodność z PostgreSQL sprawdzają `data/postgres/{infinity,date_input}.sql`; tu jest to, czego nie widać z zewnątrz: plik,
//! indeksy, plany z pamięci, transakcje i strefa sesji.

use jadeite::{Db, Error, Value};
use std::path::PathBuf;

fn run(db: &Db, list: &[&str]) {
    for sql in list {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

fn db(setup: &[&str]) -> Db {
    let db = Db::memory().unwrap();
    run(&db, setup);
    db
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    let rows = db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let text = |v: &Value| if v.is_null() { "NULL".into() } else { v.to_string() };
    rows.iter().map(|r| r.values().iter().map(text).collect::<Vec<_>>().join("|")).collect()
}

fn code(db: &Db, sql: &str) -> String {
    let done = if sql.starts_with("SELECT") { db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map(drop) } else { db.execute(sql, &[]).map(drop) };
    done.map_or_else(|e| e.sqlstate().to_string(), |()| "ok".into())
}

#[test]
fn special_values_are_keys() {
    let db = db(&[
        "CREATE TABLE t (n numeric PRIMARY KEY, d date UNIQUE, ts timestamp, i interval)",
        "CREATE INDEX ON t (ts DESC)",
        "CREATE INDEX ON t (i)",
        "INSERT INTO t VALUES ('NaN', 'infinity', 'infinity', 'infinity'), ('Infinity', '-infinity', '-infinity', '-infinity'), ('-Infinity', '2024-01-01', '2024-01-01', '1 day'), (0, '9999-12-31', NULL, '100000000 years')",
        "INSERT INTO t (n) SELECT x FROM generate_series(1, 2000) x",
    ]);
    assert_eq!(rows(&db, "SELECT n FROM t WHERE n > 1999 ORDER BY n"), ["2000", "Infinity", "NaN"]);
    assert_eq!(rows(&db, "SELECT n FROM t WHERE n < 1"), ["-Infinity", "0"]);
    assert_eq!(rows(&db, "SELECT n FROM t WHERE n IN ('NaN', '-inf')"), ["-Infinity", "NaN"]);
    assert_eq!(rows(&db, "SELECT d FROM t WHERE d IS NOT NULL ORDER BY d"), ["-infinity", "2024-01-01", "9999-12-31", "infinity"]);
    assert_eq!(rows(&db, "SELECT ts FROM t WHERE ts >= '2024-01-01' ORDER BY ts DESC"), ["infinity", "2024-01-01 00:00:00"]);
    assert_eq!(rows(&db, "SELECT i FROM t WHERE i IS NOT NULL ORDER BY i DESC LIMIT 2"), ["infinity", "100000000 years"]);
    assert_eq!(code(&db, "INSERT INTO t VALUES ('nan')"), "23505");
    assert_eq!(code(&db, "INSERT INTO t VALUES (-5, 'infinity')"), "23505");
    db.check_integrity().unwrap();
    // NaN jest większe od każdej liczby, także przy podziale zakresu w dół
    assert_eq!(rows(&db, "SELECT width_bucket('NaN'::numeric, 0, 10, 5), width_bucket('NaN'::numeric, 10, 0, 5)"), ["6|0"]);
}

/// `infinity` jako granica zakresu to co innego niż brak granicy.
#[test]
fn infinite_values_in_ranges_and_exclusion() {
    let db = db(&[
        "CREATE TABLE r (id int PRIMARY KEY, during daterange, EXCLUDE USING gist (during WITH &&))",
        "INSERT INTO r VALUES (1, '[2024-01-01,infinity)'), (2, '[-infinity,2024-01-01)'), (3, '[infinity,infinity]')",
        "CREATE TABLE n (id int PRIMARY KEY, x numrange)",
        "CREATE INDEX ON n USING gist (x)",
        "INSERT INTO n SELECT i, numrange(i, i + 1) FROM generate_series(1, 500) i",
        "INSERT INTO n VALUES (0, '[-Infinity,0]'), (1000, '[600,Infinity]'), (1001, '[Infinity,NaN]')",
    ]);
    assert_eq!(code(&db, "INSERT INTO r VALUES (4, '[2030-01-01,2030-01-02)')"), "23P01");
    assert_eq!(rows(&db, "SELECT id FROM r WHERE during @> 'infinity'::date"), ["3"]);
    assert_eq!(rows(&db, "SELECT id FROM n WHERE x && '[Infinity,Infinity]' ORDER BY id"), ["1000", "1001"]);
    assert_eq!(rows(&db, "SELECT id FROM n WHERE x @> 'NaN'::numeric"), ["1001"]);
    assert_eq!(rows(&db, "SELECT id FROM n WHERE x && numrange('-Infinity', 1) ORDER BY id"), ["0"]);
    db.check_integrity().unwrap();
}

/// `infinity` w oknach: ramka, z której wychodzi nieskończoność, i przesunięcia bez końca.
#[test]
fn infinite_values_in_windows() {
    let db = db(&[]);
    let sum = "SELECT sum(i) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM (VALUES (1, interval '1 day'), (2, 'infinity'), (3, '2 days'), (4, '3 days'), (5, '-infinity'), (6, NULL), (7, '1 hour')) v(id, i)";
    assert_eq!(rows(&db, sum), ["1 day", "infinity", "infinity", "5 days", "-infinity", "-infinity", "01:00:00"]);
    let numbers = "SELECT sum(n) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM (VALUES (1, 1::numeric), (2, 'NaN'), (3, 2), (4, 3), (5, 'inf'), (6, '-inf'), (7, 4), (8, 5)) v(id, n)";
    assert_eq!(rows(&db, numbers), ["1", "NaN", "NaN", "5", "Infinity", "NaN", "-Infinity", "9"]);
    let frame = |by: &str| format!("SELECT count(*) OVER (ORDER BY t RANGE BETWEEN interval '{by}' PRECEDING AND interval '{by}' FOLLOWING) FROM (VALUES (timestamp '-infinity'), ('2024-01-01'), ('2024-01-02'), ('infinity'), ('infinity')) v(t)");
    assert_eq!(rows(&db, &frame("1 day")), ["1", "2", "2", "2", "2"]);
    assert_eq!(rows(&db, &frame("infinity")), ["5", "5", "5", "5", "5"]);
    assert_eq!(code(&db, &frame("-infinity")), "22013");
}

/// `now` i `today` znaczą początek transakcji, a zapamiętany plan ich nie zatrzymuje.
#[test]
fn clock_words() {
    let db = db(&["CREATE TABLE t (id int, at timestamptz, s text)", "CREATE FUNCTION f() RETURNS timestamptz LANGUAGE plpgsql AS $$ DECLARE x timestamptz := 'now'; BEGIN RETURN x; END $$"]);
    let now = |sql: &str| rows(&db, sql).remove(0);
    for sql in ["SELECT 'now'::timestamptz", "SELECT timestamptz 'NOW'", "SELECT f()", "SELECT ('n' || 'ow')::timestamptz", "SELECT '{now}'::timestamptz[]"] {
        let first = now(sql);
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_ne!(first, now(sql), "{sql}");
    }
    for _ in 0..3 {
        run(&db, &["INSERT INTO t VALUES (1, 'now', 'now')"]);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(rows(&db, "SELECT count(DISTINCT at) FROM t"), ["3"]);

    let mut tx = db.begin().unwrap();
    let mut ask = |sql: &str| tx.query(sql, &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect::<Vec<_>>().remove(0);
    assert_eq!(ask("SELECT 'now'::timestamptz = now() AND f() = now()"), "true");
    std::thread::sleep(std::time::Duration::from_millis(2));
    assert_eq!(ask("SELECT 'now'::timestamptz = now() AND f() = now() AND 'today'::date = current_date"), "true");
    assert_eq!(ask("SELECT bool_and(s::timestamptz = now()) FROM t"), "true");
    tx.rollback();

    // na zawsze zapisany `today` byłby jutro wczorajszy
    for sql in [
        "CREATE TABLE x (d date DEFAULT 'today')", "CREATE TABLE x (d date CHECK (d >= 'yesterday'))", "CREATE VIEW x AS SELECT * FROM t WHERE at > 'today'",
        "CREATE INDEX ON t (id) WHERE at > 'now'", "ALTER TABLE t ADD d date DEFAULT 'tomorrow'::date",
    ] {
        assert_eq!(code(&db, sql), "0A000", "{sql}");
    }
    // tekst z kolumny może być takim słowem
    for sql in ["CREATE INDEX ON t ((s::date))", "CREATE TABLE x (s text, d date GENERATED ALWAYS AS (s::date) STORED)"] {
        assert_eq!(code(&db, sql), "42P17", "{sql}");
    }
    run(&db, &["CREATE TABLE d (d date DEFAULT 'infinity', t text DEFAULT 'today')", "INSERT INTO d DEFAULT VALUES", "CREATE VIEW v AS SELECT 'today' AS word, date 'epoch' AS e"]);
    assert_eq!(rows(&db, "SELECT * FROM d, v"), ["infinity|today|today|1970-01-01"]);
}

/// Dzień i godzina na zegarze sesji.
#[test]
fn words_in_the_session_zone() {
    let db = db(&[]);
    let s = db.session();
    for zone in ["Asia/Tokyo", "America/Los_Angeles", "Pacific/Kiritimati", "UTC"] {
        s.execute(&format!("SET TIME ZONE '{zone}'"), &[]).unwrap();
        let sql = "SELECT 'today'::date = current_date, 'today'::timestamptz = date_trunc('day', now()), 'now'::timestamp = localtimestamp, 'now'::timestamptz = now(), \
                   'now'::time = localtime, 'infinity'::timestamptz::date = 'infinity', 'infinity'::date::timestamptz = 'infinity', 'infinity'::timestamptz AT TIME ZONE 'Asia/Tokyo' = 'infinity', \
                   'epoch'::timestamptz = to_timestamp(0), 'January 8, 1999 04:05 PM'::timestamptz = '1999-01-08 16:05'::timestamptz";
        let row = s.query(sql, &[]).unwrap().next().unwrap().unwrap();
        assert!(row.values().iter().all(|v| *v == Value::Boolean(true)), "{zone}: {:?}", row.values());
    }
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format30.jdt")
}

#[test]
#[ignore = "writes tests/data/format30.jdt"]
fn write_format30_fixture() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    run(&db, &[
        "CREATE TABLE t (n numeric, d date, ts timestamp, tz timestamptz, i interval, r daterange, a numeric[], PRIMARY KEY (n, d))",
        "CREATE INDEX t_all ON t (i, tz DESC, ts)",
        "CREATE INDEX t_range ON t USING gist (r)",
        "INSERT INTO t VALUES ('NaN', 'infinity', 'infinity', 'infinity', 'infinity', '[2024-01-01,infinity]', '{NaN,1}'), ('Infinity', '-infinity', '-infinity', '-infinity', '-infinity', '[-infinity,infinity)', '{Infinity}'), ('-Infinity', '2024-01-01', NULL, NULL, '1 day', 'empty', '{-Infinity}'), (1.50, '2024-01-01', '2024-01-01', '2024-01-01', '0', '(,)', '{}')",
    ]);
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format30_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-format30-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    for round in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert_eq!(rows(&db, "SELECT * FROM t WHERE n > 1 AND i IS NOT NULL ORDER BY n DESC LIMIT 2"), [
            "NaN|infinity|infinity|infinity|infinity|[2024-01-01,infinity]|{NaN,1}",
            "Infinity|-infinity|-infinity|-infinity|-infinity|[-infinity,infinity)|{Infinity}",
        ]);
        assert_eq!(rows(&db, "SELECT n FROM t WHERE i = '-infinity'"), ["Infinity"]);
        assert_eq!(rows(&db, "SELECT n FROM t WHERE r && '[infinity,infinity]' ORDER BY n"), ["1.50", "NaN"]);
        run(&db, &[&format!("INSERT INTO t VALUES ('NaN', '2020-01-0{}')", round + 1), "REINDEX TABLE t"]);
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

/// Zwykła zmiana danych daje starszemu plikowi numer 30, bo wiersz może mieć `NaN`, a wtedy poprzednia wersja nie może go otworzyć.
#[test]
fn older_file_gets_the_new_number_with_the_first_change() {
    let path = std::env::temp_dir().join(format!("jadeite-upgrade30-{}.jdt", std::process::id()));
    std::fs::copy(fixture().with_file_name("format29_numbers.jdt"), &path).unwrap();
    let version = || u32::from_le_bytes(std::fs::read(&path).unwrap()[16..20].try_into().unwrap());
    let db = Db::open(&path).unwrap();
    db.close().unwrap();
    assert_eq!(version(), 29, "samo otwarcie niczego nie zmienia");
    let db = Db::open(&path).unwrap();
    db.put(b"k", b"v").unwrap();
    db.close().unwrap();
    assert_eq!(version(), 30);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

/// Losowe daty zapisane na wiele sposobów dają ten sam dzień co zapis ISO.
#[test]
fn random_dates_in_every_notation() {
    let rounds = std::env::var("JADEITE_DATES_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(300u32);
    let mut seed: u64 = std::env::var("JADEITE_DATES_SEED").ok().and_then(|n| n.parse().ok()).unwrap_or(0x9E37_79B9_7F4A_7C15);
    let mut below = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let db = db(&[]);
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    for _ in 0..rounds {
        let (y, m, d) = (1970 + below(99), 1 + below(12), 1 + below(28));
        let (h, min, s) = (below(24), below(60), below(60));
        let name = MONTHS[m as usize - 1];
        let short = &name[..3];
        let dates = [
            format!("{name} {d}, {y}"), format!("{d} {short} {y}"), format!("{y} {short} {d}"), format!("{y}-{short}-{d:02}"), format!("{d:02}-{short}-{y}"), format!("{short}-{d:02}-{y}"),
            format!("{m}/{d}/{y}"), format!("{m:02}-{d:02}-{y}"), format!("{m}.{d}.{y}"), format!("{y}/{m}/{d}"), format!("{y}{m:02}{d:02}"), format!("{m}/{d}/{:02}", y % 100), format!("{short} {d} {y} AD"),
        ];
        let (hour, half) = (if h % 12 == 0 { 12 } else { h % 12 }, if h < 12 { "am" } else { "PM" });
        let times = [format!("{h:02}:{min:02}:{s:02}"), format!("{hour}:{min:02}:{s:02} {half}"), format!("{h:02}{min:02}{s:02}"), format!("T{h:02}:{min:02}:{s:02}")];
        let iso = format!("{y}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}");
        for date in &dates {
            let time = &times[below(4) as usize];
            let sql = format!("SELECT '{date}'::date = '{iso}'::date, '{date} {time}'::timestamp = '{iso}', '{date} {time}+02'::timestamptz = '{iso}+02'");
            assert_eq!(rows(&db, &sql), ["true|true|true"], "{sql}");
        }
    }
}

#[test]
fn errors_name_the_reason() {
    let db = db(&[]);
    let message = |sql: &str| match db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()) {
        Err(Error::Sql(e)) => format!("{} {}", e.code, e.message),
        other => panic!("{sql}: {other:?}"),
    };
    assert_eq!(message("SELECT '13/13/2024'::date"), "22008 date/time field value out of range: \"13/13/2024\"");
    assert_eq!(message("SELECT '8 1999'::date"), "22008 date/time field value out of range: \"8 1999\"");
    assert_eq!(message("SELECT '13 5'::date"), "22008 date/time field value out of range: \"13 5\"");
    assert_eq!(message("SELECT '1/8'::date"), "22007 invalid input syntax for type date: \"1/8\"");
    assert_eq!(message("SELECT '10:00 Nowhere/City'::timetz"), "22023 time zone \"nowhere/city\" not recognized");
    assert_eq!(message("SELECT 'NaN'::numeric::smallint"), "0A000 cannot convert NaN to smallint");
}
