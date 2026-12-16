//! Strefa czasowa sesji (`SET TIME ZONE`, 0.6.0): ustawienie i jego zasięg, wyniki zależne od strefy, zapisane wyrażenia
//! i bezpieczeństwo indeksów (indeks liczony jest zawsze tak samo, więc zapytanie w innej strefie nie może zgubić wierszy).

use jadeite::{Db, Error, Session, Value};

fn rows(s: &Session, sql: &str) -> Vec<String> {
    let rows = s.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows.map(|r| r.unwrap_or_else(|e| panic!("{sql}: {e}")).values().iter().map(Value::to_string).collect::<Vec<_>>().join("|")).collect()
}

fn one(s: &Session, sql: &str) -> String {
    rows(s, sql).join("\n")
}

fn run(s: &Session, sql: &str) {
    s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// SQLSTATE i treść błędu.
fn error(s: &Session, sql: &str) -> String {
    match s.execute(sql, &[]).expect_err(sql) {
        Error::Sql(e) => [Some(format!("{} {}", e.code, e.message)), e.detail, e.hint].into_iter().flatten().collect::<Vec<_>>().join(" / "),
        e => panic!("{sql}: {e}"),
    }
}

const NOON: &str = "SELECT (timestamptz '2024-07-01 12:00Z')::text";

#[test]
fn values_and_names_like_postgres() {
    let db = Db::memory().unwrap();
    let s = db.session();
    for (value, name) in [
        ("'europe/WARSAW'", "Europe/Warsaw"), ("'utc'", "UTC"), ("'Etc/UTC'", "Etc/UTC"), ("utc", "UTC"), ("2", "<+02>-02"), ("-3.5", "<-03:30>+03:30"), ("'+5'", "<+05>-05"),
        ("0", "<+00>-00"), ("INTERVAL '-08:00' HOUR TO MINUTE", "<-08>+08"), ("INTERVAL '01:30:15'", "<+01:30:15>-01:30:15"),
        ("'est5edt,M3.2.0,M11.1.0'", "EST5EDT,M3.2.0,M11.1.0"), ("LOCAL", "UTC"), ("DEFAULT", "UTC"),
    ] {
        run(&s, &format!("SET TIME ZONE {value}"));
        assert_eq!(one(&s, "SHOW TIME ZONE"), name, "{value}");
    }
    run(&s, "SET timezone TO 'Asia/Tokyo'");
    assert_eq!(s.query("SHOW timezone", &[]).unwrap().columns()[0].name, "TimeZone");
    for bad in ["'CEST'", "'Europe/Nowhere'", "''", "200", "'nan'", "INTERVAL '1 day'", "INTERVAL '1 month'"] {
        assert_eq!(error(&s, &format!("SET TIME ZONE {bad}"))[..5], *"22023", "{bad}");
    }
    assert_eq!(error(&s, "SET TIME ZONE INTERVAL '3' MONTH")[..5], *"42601");
    assert_eq!(one(&s, "SHOW TIME ZONE"), "Asia/Tokyo", "a failed SET changes nothing");
    run(&s, "RESET TIME ZONE");
    assert_eq!(one(&s, "SHOW timezone"), "UTC");
}

#[test]
fn belongs_to_the_session_and_follows_the_transaction() {
    let db = Db::memory().unwrap();
    let (a, b) = (db.session(), db.session());
    run(&a, "SET TIME ZONE 'Europe/Warsaw'");
    // ten sam tekst SQL: plan z pamięci nie może przejść do sesji w innej strefie
    for _ in 0..3 {
        assert_eq!((one(&a, NOON), one(&b, NOON)), ("2024-07-01 14:00:00+02".into(), "2024-07-01 12:00:00+00".into()));
        let literal = "SELECT extract(epoch FROM '2024-07-01 12:00'::timestamptz)::bigint";
        assert_eq!((one(&a, literal), one(&b, literal)), ("1719828000".into(), "1719835200".into()));
    }
    assert_eq!(db.query(NOON, &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "2024-07-01 12:00:00+00");

    // wiersze czytane na zmianę z dwóch sesji: każda liczy w swojej strefie
    let sql = "SELECT (timestamptz '2024-07-01 12:00Z' + g * interval '1 hour')::text FROM generate_series(0, 2) g";
    let (mut x, mut y) = (a.query(sql, &[]).unwrap(), b.query(sql, &[]).unwrap());
    run(&a, "SET TIME ZONE 'Asia/Tokyo'"); // otwarty wynik zostaje przy strefie ze swojego początku
    for h in 0..3 {
        assert_eq!(x.next().unwrap().unwrap()[0].to_string(), format!("2024-07-01 {}:00:00+02", 14 + h));
        assert_eq!(y.next().unwrap().unwrap()[0].to_string(), format!("2024-07-01 {}:00:00+00", 12 + h));
    }

    let mut tx = a.begin().unwrap();
    let show = |tx: &mut jadeite::Transaction| tx.query("SHOW TIME ZONE", &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    tx.execute("SET LOCAL TIME ZONE 'America/New_York'", &[]).unwrap();
    assert_eq!(tx.query(NOON, &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "2024-07-01 08:00:00-04");
    tx.execute("SAVEPOINT s", &[]).unwrap();
    tx.execute("SET TIME ZONE 'Asia/Kolkata'", &[]).unwrap();
    assert_eq!(show(&mut tx), "Asia/Kolkata");
    tx.execute("ROLLBACK TO s", &[]).unwrap();
    assert_eq!(show(&mut tx), "America/New_York");
    tx.commit().unwrap();
    assert_eq!(one(&a, "SHOW TIME ZONE"), "Asia/Tokyo");
    let mut tx = a.begin().unwrap();
    tx.execute("SET TIME ZONE 'Asia/Kolkata'", &[]).unwrap();
    tx.rollback();
    assert_eq!(one(&a, "SHOW TIME ZONE"), "Asia/Tokyo");
    assert_eq!(a.read().query(NOON, &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "2024-07-01 21:00:00+09");
}

/// Oczekiwane wartości z dokumentacji i zasad PostgreSQL 19; szerzej sprawdza je CI (`data/postgres/session_zone.sql`).
#[test]
fn results_use_the_session_zone() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, "SET TIME ZONE 'Europe/Warsaw'");
    for (expr, want) in [
        ("'2024-03-31 02:30'::timestamptz::text", "2024-03-31 03:30:00+02"), // godzina pominięta
        ("'2024-10-27 02:30'::timestamptz::text", "2024-10-27 02:30:00+01"), // powtórzona
        ("'1800-01-01'::timestamptz::text", "1800-01-01 00:00:00+01:24"),
        ("timestamptz '2024-06-30 22:30Z'::date", "2024-07-01"),
        ("(timestamptz '2024-06-30 22:30Z')::time", "00:30:00"),
        ("(timestamptz '2024-06-30 22:30Z')::timestamp", "2024-07-01 00:30:00"),
        ("(date '2024-07-01')::timestamptz::text", "2024-07-01 00:00:00+02"),
        ("(timestamptz '2024-03-30 12:00' + interval '1 day')::text", "2024-03-31 12:00:00+02"),
        ("(timestamptz '2024-03-30 12:00' + interval '24 hours')::text", "2024-03-31 13:00:00+02"),
        ("timestamptz '2024-04-01' - timestamptz '2024-03-30'", "1 day 23:00:00"),
        ("age(timestamptz '2024-04-01', timestamptz '2024-03-30')", "2 days"),
        ("date_add(timestamptz '2024-03-30 12:00', interval '1 day')::text", "2024-03-31 12:00:00+02"),
        ("date_trunc('month', timestamptz '2024-06-30 22:30Z')::text", "2024-07-01 00:00:00+02"),
        ("extract(day FROM timestamptz '2024-06-30 22:30Z')", "1"),
        ("extract(epoch FROM timestamptz '2024-06-30 22:30Z')", "1719786600.000000"),
        ("to_char(timestamptz '2024-06-30 22:30Z', 'DD HH24:MI TZ tz TZH TZM OF')", "01 00:30 CEST cest +02 00 +02"),
        ("to_timestamp('2024-07-01 10', 'YYYY-MM-DD HH24')::text", "2024-07-01 10:00:00+02"),
        ("to_jsonb(timestamptz '2024-06-30 22:30Z')", "\"2024-07-01T00:30:00+02:00\""),
        ("concat(timestamptz '2024-06-30 22:30Z')", "2024-07-01 00:30:00+02"),
        ("(timestamp '2024-07-01 10:00' AT LOCAL)::text", "2024-07-01 10:00:00+02"),
        ("timestamp '2024-07-01 12:00' = timestamptz '2024-07-01 10:00Z'", "true"),
        ("timestamp '2024-07-01 12:00' IN (timestamptz '2024-07-01 10:00Z')", "true"),
        ("timestamptz '2024-07-01 10:00Z' = ANY (ARRAY[timestamp '2024-07-01 12:00'])", "true"),
        ("CASE timestamp '2024-07-01 12:00' WHEN timestamptz '2024-07-01 10:00Z' THEN 'same' END", "same"),
        ("timestamp '2024-07-01 12:00' - timestamptz '2024-07-01 10:00Z'", "00:00:00"),
        ("localtimestamp = now()::timestamp AND current_date = now()::date AND localtime = now()::time", "true"),
        ("ARRAY[timestamptz '2024-07-01 10:00Z']::text", "{\"2024-07-01 12:00:00+02\"}"),
        ("count(*) FROM generate_series(timestamptz '2024-03-30', '2024-04-02', interval '1 day') g WHERE g::time = '00:00'", "4"),
    ] {
        assert_eq!(one(&s, &format!("SELECT {expr}")), want, "{expr}");
    }
    run(&s, "SET TIME ZONE 'Asia/Kolkata'");
    assert_eq!(one(&s, "SELECT (timestamptz '2024-07-01 12:00 IST')::text"), "2024-07-01 12:00:00+05:30");
    run(&s, "SET TIME ZONE 'America/New_York'");
    assert_eq!(one(&s, "SELECT (timestamptz '0001-01-01 00:00Z')::text"), "0001-12-31 19:03:58-04:56:02 BC");
}

#[test]
fn columns_parameters_and_windows() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, "SET TIME ZONE 'Europe/Warsaw'");
    run(&s, "CREATE TABLE t (id int PRIMARY KEY, z timestamptz DEFAULT current_date, l timestamp)");
    run(&s, "INSERT INTO t VALUES (1, '2024-07-01 12:00', '2024-07-01 12:00'), (2, timestamp '2024-01-01 12:00', '2024-01-01 12:00')");
    run(&s, "INSERT INTO t (id) VALUES (3)");
    assert_eq!(one(&s, "SELECT count(*) FROM t WHERE z = l"), "2");
    assert_eq!(one(&s, "SELECT count(*) FROM t a JOIN t b ON a.z = b.l"), "2", "hash join across types");
    assert_eq!(one(&s, "SELECT count(*) FROM t WHERE z IN (SELECT l FROM t)"), "2");
    assert_eq!(one(&s, "SELECT z = current_date AND z::time = '00:00' FROM t WHERE id = 3"), "true");
    let ts = s.query("SELECT timestamp '2024-07-01 12:00'", &[]).unwrap().next().unwrap().unwrap()[0].clone();
    assert_eq!(s.query("SELECT id FROM t WHERE z = $1", &[ts]).unwrap().count(), 1, "timestamp parameter");
    run(&s, "ALTER TABLE t ALTER COLUMN l TYPE timestamptz");
    assert_eq!(one(&s, "SELECT count(*) FROM t WHERE z = l"), "2", "the rewrite reads old values in the session zone");
    let days = "SELECT count(*) OVER (ORDER BY g RANGE BETWEEN interval '1 day' PRECEDING AND CURRENT ROW) \
                FROM generate_series(timestamptz '2024-03-30 00:00', '2024-04-01 00:00', interval '1 day') g";
    assert_eq!(rows(&s, days), ["1", "2", "2"], "a 23-hour day is still one day");
    db.check_integrity().unwrap();
}

/// Tekst w katalogu musi znaczyć to samo w każdej sesji.
#[test]
fn stored_expressions_do_not_depend_on_the_creating_session() {
    let db = Db::memory().unwrap();
    let (utc, pl) = (db.session(), db.session());
    run(&pl, "SET TIME ZONE 'Europe/Warsaw'");
    run(&utc, "CREATE TABLE t (id int PRIMARY KEY, z timestamptz DEFAULT '2024-01-01 00:00', CONSTRAINT late CHECK (z >= '2024-01-01 00:00'))");
    run(&utc, "CREATE VIEW v AS SELECT id, z, z::date AS day FROM t WHERE z >= '2024-01-01 00:00'");
    run(&pl, "INSERT INTO t (id) VALUES (1)");
    assert_eq!(one(&pl, "SELECT z::text, day FROM v"), "2024-01-01 01:00:00+01|2024-01-01");
    assert_eq!(error(&pl, "INSERT INTO t VALUES (2, '2024-01-01 00:30')")[..5], *"23514");
    run(&pl, "INSERT INTO v (id, z) VALUES (3, '2024-01-01 23:30Z')");
    // wyrażenie (nie literał) liczy się w strefie czytającego
    assert_eq!((one(&pl, "SELECT day FROM v WHERE id = 3"), one(&utc, "SELECT day FROM v WHERE id = 3")), ("2024-01-02".into(), "2024-01-01".into()));

    for sql in [
        "CREATE VIEW w AS SELECT * FROM t WHERE z > '2024-01-01 00:00'",
        "CREATE MATERIALIZED VIEW w AS SELECT timestamptz '2024-01-01' AS z",
        "CREATE TABLE u (z timestamptz DEFAULT '2024-01-01')",
        "CREATE TABLE u (z timestamptz CHECK (z > '2024-01-01'))",
        "ALTER TABLE t ALTER COLUMN z SET DEFAULT '2024-01-01'",
        "ALTER TABLE t ADD COLUMN y timestamptz DEFAULT '2024-01-01'",
        "CREATE INDEX i ON t (id) WHERE z > '2024-01-01'",
    ] {
        let e = error(&pl, sql);
        assert!(e.starts_with("0A000 literal \"2024-01-01") && e.contains("Add an explicit offset"), "{sql}: {e}");
    }
    // z jawną strefą można
    run(&pl, "CREATE VIEW w AS SELECT id FROM t WHERE z > '2024-01-01 00:00+01'");
    run(&pl, "CREATE INDEX i ON t (id) WHERE z > '2024-01-01 00:00 Europe/Warsaw'");
    run(&pl, "CREATE MATERIALIZED VIEW m AS SELECT id, z::date AS day FROM t");
    assert_eq!(one(&utc, "SELECT day FROM m WHERE id = 3"), "2024-01-02", "computed by the session that refreshes");
    run(&utc, "REFRESH MATERIALIZED VIEW m");
    assert_eq!(one(&pl, "SELECT day FROM m WHERE id = 3"), "2024-01-01");
    db.check_integrity().unwrap();
}

#[test]
fn expressions_depending_on_the_zone_cannot_be_indexed() {
    let db = Db::memory().unwrap();
    let s = db.session();
    run(&s, "CREATE TABLE t (id int PRIMARY KEY, z timestamptz, l timestamp, d date, a timestamptz[], x text)");
    for bad in [
        "z::date", "z::time", "z::timestamp", "z::text", "l::timestamptz", "d::timestamptz", "x::timestamptz", "z + interval '1 day'",
        "l = z", "z BETWEEN d AND l", "l - z", "a::text", "a::timestamp[]", "to_jsonb(z)", "jsonb_build_array(z)", "z || 'x'", "coalesce(l, z)", "l AT LOCAL",
        "date_trunc('day', z)", "extract(hour FROM z)", "age(z, z)", "timezone('UTC', d)", "format('%s', z)", "greatest(l, z)",
        "CASE l WHEN z THEN 1 END", "nullif(l, z)", "l IN (z)", "l = ANY (a)", "l IS DISTINCT FROM z",
        "array_to_string(a, ',')", "concat(VARIADIC a)", "jsonb_build_array(VARIADIC a)", "jsonb_build_object(VARIADIC a)", "a || l",
    ] {
        assert_eq!(error(&s, &format!("CREATE INDEX ON t (({bad}))"))[..5], *"42P17", "{bad}");
    }
    assert_eq!(error(&s, "CREATE INDEX ON t (id) WHERE z::date > '2024-01-01'")[..5], *"42P17");
    for good in ["z AT TIME ZONE 'Europe/Warsaw'", "z AT TIME ZONE 'CET'", "z - z", "l::date", "l + interval '1 day'", "z > '2024-01-01'", "date_trunc('day', l)"] {
        run(&s, &format!("CREATE INDEX ON t (({good}))"));
    }
    run(&s, "CREATE INDEX ON t ((l::date))");
    assert_eq!(error(&s, "ALTER TABLE t ALTER COLUMN l TYPE timestamptz")[..5], *"42P17");
}

/// Plik z wersji sprzed 0.6.0 z indeksami, które dziś dałyby 42P17: otwiera się, a sesje w innych strefach ich nie używają.
#[test]
fn old_indexes_depending_on_the_zone_stay_correct() {
    let path = std::env::temp_dir().join(format!("jadeite-zoned-{}.jdt", std::process::id()));
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/zoned_index.jdt"), &path).unwrap();
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    let (utc, pl) = (db.session(), db.session());
    run(&pl, "SET TIME ZONE 'Europe/Warsaw'");
    let by_day = "SELECT id FROM ev WHERE ts::date = '2024-03-31' ORDER BY id";
    let same = "SELECT id FROM ev WHERE (ts::date) || '' = '2024-03-31' ORDER BY id";
    let evening = "SELECT count(*) FROM ev WHERE ts::time >= '18:00' AND id BETWEEN 0 AND 1000";
    let same_evening = "SELECT count(*) FROM ev WHERE (ts::time)::text >= '18:00' AND id BETWEEN 0 AND 1000";
    let uses = |s: &Session, name: &str| one(s, &format!("EXPLAIN {by_day}")).contains(name);
    assert!(uses(&utc, "ev_day") && !uses(&pl, "ev_day"));
    for _ in 0..2 {
        for s in [&utc, &pl] {
            assert_eq!(rows(s, by_day), rows(s, same));
            assert_eq!(one(s, evening), one(s, same_evening));
        }
        assert_ne!(rows(&utc, by_day), rows(&pl, by_day));
        // zmiany z sesji w innej strefie utrzymują indeks w UTC
        run(&pl, "UPDATE ev SET ts = ts + interval '3 hours' WHERE id % 3 = 0");
        run(&pl, "DELETE FROM ev WHERE id % 7 = 0");
        db.check_integrity().unwrap();
    }
    drop((utc, pl));
    db.close().unwrap();
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("jdt-wal"));
}

/// Losowe warunki na kolumnach `timestamp`, `timestamptz` i `date` w losowej strefie: tabela z indeksami musi dać to samo co bez nich.
#[test]
fn indexes_agree_with_full_scans_in_every_zone() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut below = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let db = Db::memory().unwrap();
    let s = db.session();
    for (name, key) in [("i", "PRIMARY KEY"), ("p", "")] {
        run(&s, &format!("CREATE TABLE {name} (id int {key}, z timestamptz, l timestamp, d date)"));
        // co 25 minut wokół jesiennej i wiosennej zmiany czasu
        run(&s, &format!("INSERT INTO {name} SELECT g, timestamptz '2024-10-26 12:00Z' + m, timestamp '2024-10-26 12:00' + m, (timestamp '2024-10-26 12:00' + m)::date \
             FROM (SELECT g, CASE WHEN g < 200 THEN g * interval '25 minutes' ELSE g * interval '25 minutes' + interval '150 days' END AS m FROM generate_series(1, 400) g) x"));
    }
    for part in ["z", "l", "d", "(z AT TIME ZONE 'Europe/Warsaw')", "(z AT TIME ZONE 'CET')", "z DESC, l"] {
        run(&s, &format!("CREATE INDEX ON i ({part})"));
    }
    const ZONES: [&str; 6] = ["UTC", "Europe/Warsaw", "America/New_York", "Asia/Kolkata", "Australia/Lord_Howe", "Etc/UTC"];
    let moments = ["2024-10-27 02:30", "2024-10-27 01:10", "2024-10-27", "2024-10-28 00:00", "2025-03-30 02:30", "2025-03-30 03:10", "2025-03-31", "2024-10-27 01:00+02", "2024-10-27 01:00Z"];
    for _ in 0..if cfg!(debug_assertions) { 300 } else { 3000 } {
        let zone = ZONES[below(ZONES.len())];
        run(&s, &format!("SET TIME ZONE '{zone}'"));
        let col = ["z", "l", "d", "z AT TIME ZONE 'Europe/Warsaw'", "z AT TIME ZONE 'CET'"][below(5)];
        let op = ["=", "<", "<=", ">", ">=", "BETWEEN"][below(6)];
        let mut constant = || {
            let ty = ["timestamp", "timestamptz", "date", ""][below(4)];
            let m = moments[below(moments.len())];
            format!("{ty} '{}'", if ty == "date" || col == "d" && ty.is_empty() { &m[..10] } else { m })
        };
        let (a, b) = (constant(), constant());
        let right = if op == "BETWEEN" { format!("{a} AND {b}") } else { a };
        let query = match below(3) {
            0 => format!("SELECT id FROM T WHERE {col} {op} {right} ORDER BY id"),
            1 => format!("SELECT id FROM T WHERE {col} {op} {right} ORDER BY {col}, id LIMIT 7"),
            _ => format!("SELECT a.id, b.id FROM T a JOIN T b ON a.z = b.{} WHERE a.{} {op} {right} ORDER BY 1, 2", ["z", "l", "d"][below(3)], col),
        };
        let on = |t: &str| rows(&s, &query.replace("FROM T", &format!("FROM {t}")).replace("JOIN T", &format!("JOIN {t}")));
        assert_eq!(on("i"), on("p"), "{zone}: {query}");
    }
    db.check_integrity().unwrap();
}

/// Metody dat w `jsonpath`: strefa sesji tylko w funkcjach `*_tz`, a indeks nigdy nie daje innego wyniku niż pełny skan.
#[test]
fn jsonpath_dates_and_the_session_zone() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let time_tz = r#"SELECT jsonb_path_query_first('"2026-12-16 12:00Z"', '$.datetime("yyyy-mm-dd HH24:MITZ").string().time_tz()')"#;
    let day = r#"SELECT jsonb_path_query_first_tz('"2026-12-16 23:30:00+00"', '$.date()')"#;
    // ten sam tekst zapytania w różnych strefach (pamięć planów nie może zapamiętać wyniku)
    for (zone, time, date) in [("UTC", "12:00:00+00:00", "2026-12-16"), ("Europe/Warsaw", "13:00:00+01:00", "2026-12-17"), ("UTC", "12:00:00+00:00", "2026-12-16")] {
        run(&s, &format!("SET TIME ZONE '{zone}'"));
        assert_eq!(one(&s, time_tz), format!("\"{time}\""), "{zone}");
        assert_eq!(one(&s, day), format!("\"{date}\""), "{zone}");
    }

    run(&s, "SET TIME ZONE 'Europe/Warsaw'");
    assert_eq!(
        rows(&s, r#"SELECT v FROM jsonb_path_query_tz('["2026-07-01", "2026-12-01 10:00:00"]', '$[*].timestamp_tz()') AS v"#),
        ["\"2026-07-01T00:00:00+02:00\"", "\"2026-12-01T10:00:00+01:00\""],
    );
    let silent = r#"SELECT v FROM jsonb_path_query('"2026-07-01"', '$.timestamp_tz()', '{}', true) AS v"#;
    let e = s.query(silent, &[]).and_then(|r| r.collect::<jadeite::Result<Vec<_>>>()).unwrap_err();
    assert_eq!(e.sqlstate(), "0A000");
    run(&s, r#"CREATE TABLE t (id int PRIMARY KEY, j jsonb, p jsonpath)"#);
    run(&s, r#"INSERT INTO t SELECT g, jsonb_build_object('at', to_char(timestamp '2026-12-16' + g * interval '37 minutes', 'YYYY-MM-DD HH24:MI:SS') || '+00'), '$.at.time_tz()' FROM generate_series(1, 1440) g"#);

    // `*_tz` zależą od strefy, więc nie trafią do indeksu
    for sql in ["CREATE INDEX ON t ((jsonb_path_query_first_tz(j, '$.at.date()')))", "CREATE INDEX ON t (id) WHERE jsonb_path_exists_tz(j, '$.at.date()')"] {
        assert!(error(&s, sql).starts_with("42P17"), "{sql}");
    }
    // pozostałe wolno indeksować, jak w PostgreSQL; indeks jest liczony w UTC i używany tylko przez sesje w UTC
    let queries = [
        ("jsonb_path_query_first(j, '$.at.time_tz()')", "\"10:20:00+00:00\""),
        ("jsonb_path_query_first(j, '$.at.time_tz()')", "\"11:20:00+01:00\""),
        ("jsonb_path_query_first(j, p)", "\"10:20:00+00:00\""),
        ("jsonb_path_query_first(j, p)", "\"11:20:00+01:00\""),
    ];
    let results = |s: &Session| -> Vec<Vec<String>> {
        queries.iter().map(|(e, v)| rows(s, &format!("SELECT id FROM t WHERE {e} = '{v}' ORDER BY id"))).collect()
    };
    let collect = |s: &Session| {
        ["UTC", "Europe/Warsaw", "Asia/Kolkata"].map(|zone| {
            run(s, &format!("SET TIME ZONE '{zone}'"));
            results(s)
        })
    };
    let before = collect(&s);
    assert!(!before[0][0].is_empty() && before[0][1].is_empty() && before[1][0].is_empty() && !before[1][1].is_empty(), "{before:?}");
    run(&s, "CREATE INDEX ON t ((jsonb_path_query_first(j, '$.at.time_tz()')))");
    run(&s, "CREATE INDEX ON t ((jsonb_path_query_first(j, p)))");
    assert_eq!(collect(&s), before);
    db.check_integrity().unwrap();

    // ścieżka bez dat nie zależy od strefy: indeks działa w każdej sesji
    run(&s, "CREATE INDEX plain ON t ((jsonb_path_query_first(j, '$.at')))");
    let plan = rows(&s, "EXPLAIN SELECT id FROM t WHERE jsonb_path_query_first(j, '$.at') = '\"x\"'").join("\n");
    assert!(plan.contains("plain"), "{plan}");
}
