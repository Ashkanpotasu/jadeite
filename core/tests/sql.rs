//! Testy SQL: wyniki i kody błędów takie, jakie daje PostgreSQL.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::{DataType, Db, Error, IndexInfo, IndexMethod, IndexPart, KeyOpt, Options, SyncMode, Value};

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
        let o = Options::new().cache_pages(16).sync(SyncMode::Normal);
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

/// `UPDATE ... FROM` i `DELETE ... USING`: semantyka jak w PostgreSQL (złączenie z celem, każdy wiersz celu
/// zmieniany co najwyżej raz, przy wielu pasujących wybór dowolny). Testy integracyjne – harness zgodności
/// (`tests/postgres.rs`) wykonuje same wyrażenia, nie instrukcje.
#[test]
fn update_from_delete_using() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT, tag TEXT)",
        "CREATE TABLE s (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10, 'a'), (2, 20, 'b'), (3, 30, 'c')",
        "INSERT INTO s VALUES (1, 100), (2, 200), (4, 400)",
    ]);
    // tylko dopasowane wiersze; WHERE czyta obie strony
    assert_eq!(db.execute("UPDATE t SET n = s.n FROM s WHERE t.id = s.id", &[]).unwrap(), 2);
    assert_eq!(show(&db, "SELECT id, n FROM t ORDER BY id"), "1|100; 2|200; 3|30");
    // RETURNING z kolumnami źródła
    assert_eq!(show(&db, "UPDATE t SET n = s.n FROM s WHERE t.id = s.id RETURNING t.id, s.n"), "1|100; 2|200");
    // brak dopasowania → zero zmian
    assert_eq!(db.execute("UPDATE t SET n = 99 FROM s WHERE t.id = 999", &[]).unwrap(), 0);
    // wiele pasujących wierszy: wiersz celu zmienia się co najwyżej raz (PostgreSQL: wybór dowolny)
    db.execute("CREATE TABLE m (id INT, n INT)", &[]).unwrap();
    db.execute("INSERT INTO m VALUES (3, 1), (3, 2)", &[]).unwrap();
    assert_eq!(db.execute("UPDATE t SET n = m.n FROM m WHERE t.id = m.id", &[]).unwrap(), 1);
    let n = show(&db, "SELECT n FROM t WHERE id = 3");
    assert!(n == "1" || n == "2", "expected one of the matching rows, got {n}");
    // alias celu i self-join z aliasem
    assert_eq!(db.execute("UPDATE t AS a SET n = a.n + x.n FROM t x WHERE a.id = 1 AND x.id = 2", &[]).unwrap(), 1);
    assert_eq!(show(&db, "SELECT n FROM t WHERE id = 1"), "300");
    // podzapytanie i złączenie w FROM
    assert_eq!(db.execute("UPDATE t SET n = x.n FROM (SELECT n FROM s WHERE id = 2) x WHERE t.id = 3", &[]).unwrap(), 1);
    assert_eq!(show(&db, "SELECT n FROM t WHERE id = 3"), "200");
    assert_eq!(db.execute("UPDATE t SET n = a.n + b.n FROM s a JOIN s b ON a.id = b.id WHERE t.id = a.id AND t.id = 2", &[]).unwrap(), 1);
    assert_eq!(show(&db, "SELECT n FROM t WHERE id = 2"), "400");
    // część WHERE czytająca tylko cel (może użyć indeksu)
    db.execute("CREATE INDEX t_n ON t (n)", &[]).unwrap();
    assert_eq!(db.execute("UPDATE t SET n = s.n FROM s WHERE t.id = s.id AND t.n > 350", &[]).unwrap(), 1);
    assert_eq!(show(&db, "SELECT n FROM t WHERE id = 2"), "200");
    // przypisanie do elementu tablicy z wartością ze źródła
    db.execute("CREATE TABLE arr (id INT PRIMARY KEY, a INT[])", &[]).unwrap();
    db.execute("INSERT INTO arr VALUES (1, '{1,2,3}')", &[]).unwrap();
    assert_eq!(db.execute("UPDATE arr SET a[1] = s.n FROM s WHERE arr.id = s.id AND s.id = 1", &[]).unwrap(), 1);
    assert_eq!(show(&db, "SELECT a FROM arr"), "{100,2,3}");
    // DELETE ... USING
    assert_eq!(show(&db, "DELETE FROM t USING s WHERE t.id = s.id RETURNING t.id, s.n"), "1|100; 2|200");
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY id"), "3");
    db.execute("INSERT INTO t VALUES (1, 10, 'a'), (2, 20, 'b')", &[]).unwrap();
    db.execute("CREATE TABLE m2 (id INT, n INT)", &[]).unwrap();
    db.execute("INSERT INTO m2 VALUES (1, 9), (1, 8)", &[]).unwrap();
    assert_eq!(db.execute("DELETE FROM t USING m2 WHERE t.id = m2.id", &[]).unwrap(), 1); // usuwa się raz
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY id"), "2; 3");
    // błędy jak w PostgreSQL
    for (sql, want) in [
        ("UPDATE t SET n = 1 FROM t", "42712"),
        ("DELETE FROM t USING t", "42712"),
        ("UPDATE t SET n = 1 FROM (SELECT t.id) x", "42P01"),
        ("UPDATE t SET n = nope FROM s", "42703"),
        ("UPDATE t SET n = id FROM s", "42702"),
        ("DELETE FROM t USING nope", "42P01"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    let e = sql_error(db.execute("UPDATE t SET n = 1 FROM (SELECT t.id) x", &[]));
    assert!(e.message.contains("invalid reference to FROM-clause entry for table \"t\""), "{}", e.message);
    assert!(e.hint.unwrap().contains("cannot be referenced from this part of the query"));
    // widok prosty i widok z kolumną liczoną (wiersz rozszerzony dłuższy niż kolumny widoku)
    db.execute("CREATE VIEW v AS SELECT id, n FROM t WHERE id <= 2", &[]).unwrap();
    assert_eq!(db.execute("UPDATE v SET n = s.n FROM s WHERE v.id = s.id AND s.id = 2", &[]).unwrap(), 1);
    assert_eq!(show(&db, "SELECT n FROM t WHERE id = 2"), "200");
    db.execute("CREATE VIEW vc AS SELECT id, n, n * 2 AS d FROM t", &[]).unwrap();
    assert_eq!(show(&db, "UPDATE vc SET n = s.n FROM s WHERE vc.id = s.id AND s.id = 2 RETURNING vc.d, s.n"), "400|200");
    assert_eq!(show(&db, "SELECT d FROM vc WHERE id = 2"), "400");
    assert_eq!(db.execute("DELETE FROM vc USING s WHERE vc.id = s.id AND s.id = 2", &[]).unwrap(), 1);
    // klucz obcy z ON UPDATE CASCADE: zmiana klucza przez FROM ciągnie dzieci
    db.execute("CREATE TABLE p (id INT PRIMARY KEY)", &[]).unwrap();
    db.execute("CREATE TABLE c (id INT PRIMARY KEY, p INT REFERENCES p (id) ON UPDATE CASCADE)", &[]).unwrap();
    db.execute("INSERT INTO p VALUES (1)", &[]).unwrap();
    db.execute("INSERT INTO c VALUES (10, 1)", &[]).unwrap();
    db.execute("CREATE TABLE q (id INT, new_id INT)", &[]).unwrap();
    db.execute("INSERT INTO q VALUES (1, 5)", &[]).unwrap();
    assert_eq!(db.execute("UPDATE p SET id = q.new_id FROM q WHERE p.id = q.id", &[]).unwrap(), 1);
    assert_eq!(show(&db, "SELECT p FROM c"), "5");
}

/// `to_char` interwału i `time`; reguły wzorca (`FM` tylko na następne pole, `TH` tylko na poprzednie) wspólne z chwilami.
#[test]
fn to_char_of_intervals() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY, d INTERVAL)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, '1 year 2 mons 3 days 04:05:06.789'), (2, '-15:02:03'), (3, NULL)", &[]).unwrap();
    let rows: Vec<String> =
        db.query("SELECT to_char(d, 'YYYY-MM-DD HH24:MI:SS.FF3') FROM t ORDER BY id", &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
    assert_eq!(rows, ["0001-02-03 04:05:06.789", "0000-00-00 -15:-02:-03.000", "NULL"]);
    for (expr, want) in [
        ("to_char(interval '123 hours 4 min', 'HH24:MI')", "123:04"), ("to_char(interval '36 hours', 'HH12 AM')", "12 PM"),
        ("to_char(interval '14 mons', 'MM Q RM|')", "02 1 II  |"), ("to_char(interval '-1 mons', 'MM FMRM')", "-01 XII"),
        ("to_char(interval '5 days', 'DD FMDD DDth')", "05 5 05th"), ("to_char(interval '7 years', 'Y,YYY CC')", "0,007 00"),
        ("to_char(interval '3 days 4 hours', 'FMDD \"days\" HH24')", "3 days 04"), ("to_char(interval '1 day', '')", "NULL"),
        ("to_char(time '13:05:09', 'HH12:MI PM')", "01:05 PM"), ("to_char(time '13:05:09', 'YYYY-MM-DD')", "0000-00-00"),
        ("to_char(timestamp '2024-03-05', 'FMDD MM')", "5 03"), ("to_char(timestamp '2024-03-05', 'TMMonth|AD|IYY')", "March|AD|024"),
        ("to_char(timestamp '2024-03-05 04:05:06.789', 'SS.FF1 TZH:TZM SSSSS')", "06.7 +00:00 14706"),
        ("to_char(timestamp '2024-03-05', 'Dd MOn')", "33 MOn"), ("to_char(timestamp '2024-03-05', 'DDSP')", "05"),
    ] {
        let row = db.query(&format!("SELECT {expr}"), &[]).unwrap().next().unwrap().unwrap();
        assert_eq!(row[0].to_string(), want, "{expr}");
    }
    for word in ["Day", "DY", "D", "ID", "Month", "mon", "AD", "b.c.", "TZ", "TZH", "TZM", "OF"] {
        for value in ["interval '1 day'", "time '10:00'"] {
            assert_eq!(code(&db, &format!("SELECT to_char({value}, '{word}')")), "22007", "{value} {word}");
        }
    }
    // jak w PostgreSQL funkcja STABLE, więc nie do indeksu
    let e = db.execute("CREATE INDEX i ON t ((to_char(d, 'DD')))", &[]).unwrap_err();
    assert_eq!(e.sqlstate(), "42P17");
}

/// `to_char`, `to_date`, `to_timestamp`, `format` – wyniki i kody błędów jak w PostgreSQL.
/// Szerszy zestaw wyrażeń (też brzegowych) liczy zadanie CI `postgres` w `data/postgres/format.sql`.
#[test]
fn to_char_to_date_format() {
    let db = TempDb::new();
    db.execute("CREATE TABLE moments (id INT PRIMARY KEY, s TEXT)", &[]).unwrap();
    for (e, want) in [
        // to_char chwili
        ("to_char(timestamp '2024-02-29 13:05:09.123456', 'YYYY-MM-DD HH24:MI:SS')", "2024-02-29 13:05:09"),
        ("to_char(timestamp '2024-02-29 13:05:09', 'YYYY-MM-DD HH12:MI:SS AM')", "2024-02-29 01:05:09 PM"),
        ("to_char(timestamp '2024-02-29 00:05:09', 'HH12 AM')", "12 AM"),
        ("to_char(timestamp '2024-02-29 13:05:09', 'FMDay, FMDD FMMonth YYYY')", "Thursday, 29 February 2024"),
        ("to_char(timestamp '2024-02-29', 'Day')", "Thursday "),
        ("to_char(timestamp '2024-02-29', 'Month')", "February "),
        ("to_char(timestamp '2024-02-29', 'Mon DY')", "Feb THU"),
        ("to_char(timestamp '2024-02-29', 'DDTH')", "29TH"),
        ("to_char(timestamp '2024-02-01', 'FMDDTH')", "1ST"),
        ("to_char(timestamp '2024-02-29', 'FMMM/DD/YYYY')", "2/29/2024"),
        ("to_char(timestamp '2024-02-29', 'Y,YYY')", "2,024"),
        ("to_char(timestamp '2024-02-29', 'Q WW IW DDD J CC')", "1 09 09 060 2460370 21"),
        ("to_char(timestamp '2024-02-29 13:05:09.123456', 'MS US')", "123 123456"),
        ("to_char(timestamp '2024-02-29 13:05:09', 'SSSS')", "47109"),
        ("to_char(timestamp '2024-02-29', 'TZ OF')", " +00"),
        ("to_char(timestamptz '2024-02-29 13:05:09+00', 'TZ')", "UTC"),
        ("to_char(timestamp '2024-02-29', 'RM rm')", "II   ii  "),
        ("to_char(timestamp '2024-02-29', 'YYYY\"rok\"')", "2024rok"),
        ("to_char(timestamp '2024-02-29', 'YYYY\\MM\\DD')", "2024\\02\\29"),
        ("to_char(timestamp '2024-02-29 13:05:09', 'hh:mi p.m.')", "01:05 p.m."),
        ("to_char(date '2024-02-29', 'YYYY-MM-DD')", "2024-02-29"),
        ("to_char(time '13:05:09', 'HH24:MI:SS')", "13:05:09"),
        ("to_char(timestamptz '2024-02-29 13:05:09+00', 'YYYY-MM-DD HH24:MI:SS')", "2024-02-29 13:05:09"),
        // to_char liczby (wartości prawdziwe z PostgreSQL, CI `postgres`)
        ("to_char(123, '999')", " 123"),
        ("to_char(123, '000')", " 123"),
        ("to_char(1234, '999')", " ###"),
        ("to_char(123.456, '999.99')", " 123.46"),
        ("to_char(0, '9')", " 0"),
        ("to_char(0, '0')", " 0"),
        ("to_char(0, '9.9')", "  .0"),
        ("to_char(-123, '999')", "-123"),
        ("to_char(123, 'S999')", "+123"),
        ("to_char(123, '999S')", "123+"),
        ("to_char(123, 'FM999')", "123"),
        ("to_char(123.40, 'FM999.99')", "123.4"),
        ("to_char(123.00, 'FM999.99')", "123."),
        ("to_char(0, 'FM999')", "0"),
        ("to_char(123, 'FM999MI')", "123"),
        ("to_char(1234567, '9,999,999')", " 1,234,567"),
        ("to_char(12, 'RN')", "            XII"),
        ("to_char(12, 'rn')", "            xii"),
        ("to_char(4000, 'RN')", "###############"),
        ("to_char(123, '999MI')", "123 "),
        ("to_char(-123, '999MI')", "123-"),
        ("to_char(-123, '999PR')", "<123>"),
        ("to_char(123, '999PR')", " 123 "),
        ("to_char(0, 'B999')", "   0"),
        ("to_char(0, 'B000')", " 000"),
        ("to_char(12.34, '99V9')", " 123"),
        ("to_char(1234, '9.99EEEE')", " 1.23e+03"),
        ("to_char(0, '9.99EEEE')", " 0.00e+00"),
        ("to_char(0.1, '.9')", " .#"),
        ("to_char(999.995, '999.99')", " ###.##"),
        ("to_char(-0.5, '9')", "-1"),
        ("to_char(123.45::numeric(10,2), '999.99')", " 123.45"),
        // to_date
        ("to_date('2024-02-29', 'YYYY-MM-DD')", "2024-02-29"),
        ("to_date('29 Feb 2024', 'DD Mon YYYY')", "2024-02-29"),
        ("to_date('2024/02/29', 'YYYY-MM-DD')", "2024-02-29"),
        ("to_date('20240229', 'YYYYMMDD')", "2024-02-29"),
        ("to_date('2024-060', 'YYYY-DDD')", "2024-02-29"),
        ("to_date('24', 'YY')", "2024-01-01"),
        ("to_date('69', 'YY')", "2069-01-01"),
        ("to_date('99', 'YY')", "1999-01-01"),
        ("to_date('2024-02-29', 'FXYYYY-MM-DD')", "2024-02-29"),
        ("to_date('2024-2-29', 'FXYYYY-MM-DD')", "2024-02-29"),
        ("to_date('2024-01-01xyz', 'YYYY-MM-DD')", "2024-01-01"),
        ("to_date('2024-00-10', 'YYYY-MM-DD')", "2024-01-10"),
        // to_timestamp
        ("to_timestamp('2024-02-29 13:05:09', 'YYYY-MM-DD HH24:MI:SS')", "2024-02-29 13:05:09+00"),
        ("to_timestamp('2024-02-29 01:05:09 PM', 'YYYY-MM-DD HH12:MI:SS AM')", "2024-02-29 13:05:09+00"),
        ("to_timestamp('2024-02-29 13:05:09+02', 'YYYY-MM-DD HH24:MI:SSOF')", "2024-02-29 11:05:09+00"),
        // ułamki sekund: `5` to pół sekundy; `FFn` zaokrągla do n cyfr
        ("to_timestamp('2024-01-02 03:04:05.678912', 'YYYY-MM-DD HH24:MI:SS.FF3')", "2024-01-02 03:04:05.679+00"),
        ("to_timestamp('20240102030405678', 'YYYYMMDDHH24MISSFF3')", "2024-01-02 03:04:05.678+00"),
        ("to_timestamp('2024-01-02 03:04:05.5', 'YYYY-MM-DD HH24:MI:SS.MS')", "2024-01-02 03:04:05.5+00"),
        ("to_timestamp('2024-01-02 03:04:05.05', 'YYYY-MM-DD HH24:MI:SS.US')", "2024-01-02 03:04:05.05+00"),
        // tekst krótszy niż wzorzec, rok dłuższy niż YYYY, tydzień roku, rok z jednej cyfry
        ("to_date('2024', 'YYYY-MM-DD')", "2024-01-01"), ("to_date('12345-01-02', 'YYYY-MM-DD')", "12345-01-02"),
        ("to_date('2024 10', 'YYYY WW')", "2024-03-04"), ("to_date('5', 'Y')", "2005-01-01"), ("to_date('995', 'YYY')", "1995-01-01"),
        ("to_timestamp('2024-05-06 03:04 EST', 'YYYY-MM-DD HH24:MI TZ')", "2024-05-06 08:04:00+00"),
        ("timestamptz '2024-05-06 03:04:05 cest'", "2024-05-06 01:04:05+00"), ("timestamp '2024-05-06 03:04:05 EST'", "2024-05-06 03:04:05"),
        ("to_timestamp('2024-05-06 03:04-05:30', 'YYYY-MM-DD HH24:MITZH:TZM')", "2024-05-06 08:34:00+00"),
        ("to_timestamp(1709211909)", "2024-02-29 13:05:09+00"),
        ("to_timestamp('29 Feb 2024 13:05', 'DD Mon YYYY HH24:MI')", "2024-02-29 13:05:00+00"),
        // format
        ("format('Hello %s', 'world')", "Hello world"),
        ("format('%s %s', 'a', 'b')", "a b"),
        ("format('%2$s %1$s', 'a', 'b')", "b a"),
        ("format('%I', 'my table')", "\"my table\""),
        ("format('%L', 'it''s')", "'it''s'"),
        ("format('%L', NULL)", "NULL"),
        ("format('[%s]', NULL)", "[]"),
        ("format('%10s|', 'abc')", "       abc|"),
        ("format('%-10s|', 'abc')", "abc       |"),
        ("format('%%')", "%"),
        ("format('%s', 42)", "42"),
        ("format('%s', true)", "t"),
    ] {
        assert_eq!(show(&db, &format!("SELECT {e}")), want, "{e}");
    }
    for (sql, want) in [
        ("SELECT timestamptz '2024-01-01 03:04 XYZ'", "22007"),
        ("SELECT to_timestamp('2024-01-01 03:04 XYZ', 'YYYY-MM-DD HH24:MI TZ')", "22007"),
        ("SELECT to_timestamp('2024-01-01 13:00', 'YYYY-MM-DD HH12:MI')", "22007"),
        ("SELECT to_date('2024-10-05', 'YYYY-IW-DD')", "22007"), ("SELECT to_date('44 BC', 'YYYY BC')", "22008"),
        ("CREATE INDEX i ON moments ((to_date(s, 'YYYY')))", "42P17"),
        ("SELECT to_date('2024-02-31', 'YYYY-MM-DD')", "22008"),
        ("SELECT to_date('2024-13-01', 'YYYY-MM-DD')", "22008"),
        ("SELECT to_date('02', 'MM')", "22008"), // PostgreSQL: 0001-02-01 BC – Jadeite nie ma lat BC
        ("SELECT format('%I', NULL)", "22004"),
        ("SELECT format('%s %s', 'a')", "22023"),
        ("SELECT format('%q', 1)", "22023"),
        ("SELECT to_char(123)", "42883"),
        ("SELECT to_date('2024-01-01')", "42883"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
}

/// `AT TIME ZONE` i strefy w funkcjach; wartości samych wyrażeń sprawdza też `data/postgres/at_time_zone.sql`.
#[test]
fn time_zones() {
    let db = TempDb::with(&[
        "CREATE TABLE sale (id INT PRIMARY KEY, at TIMESTAMPTZ, zone TEXT, amount INT)",
        "INSERT INTO sale VALUES (1, '2024-06-30 21:59+00', 'Europe/Warsaw', 1), (2, '2024-06-30 22:00+00', 'America/New_York', 2), \
         (3, '2024-07-01 21:59+00', 'MSK', 4), (4, NULL, 'UTC', 8)",
    ]);
    // raport według polskiej doby i strefa z kolumny
    let daily = "SELECT (at AT TIME ZONE 'Europe/Warsaw')::date AS day, sum(amount) FROM sale GROUP BY day ORDER BY day";
    assert_eq!(show(&db, daily), "2024-06-30|1; 2024-07-01|6; NULL|8");
    assert_eq!(show(&db, "SELECT at AT TIME ZONE zone FROM sale ORDER BY id"), "2024-06-30 23:59:00; 2024-06-30 18:00:00; 2024-07-02 00:59:00; NULL");
    let rows = db.query("SELECT $1::timestamptz AT TIME ZONE $2", &["2024-07-01 12:00Z".into(), "Europe/Warsaw".into()]).unwrap();
    assert_eq!(rows.columns()[0].name, "timezone");
    assert_eq!(rows.map(|r| r.unwrap()[0].to_string()).collect::<Vec<_>>(), ["2024-07-01 14:00:00"]);
    // wynik ze strefą podaną wprost jest niezmienny, więc wolno go indeksować; zależny od strefy sesji – nie
    db.execute("CREATE INDEX sale_day ON sale ((at AT TIME ZONE 'Europe/Warsaw'))", &[]).unwrap();
    let by_day = "SELECT id FROM sale WHERE at AT TIME ZONE 'Europe/Warsaw' = '2024-07-01 00:00'";
    assert_eq!(show(&db, by_day), "2");
    assert!(show(&db, &format!("EXPLAIN {by_day}")).contains("sale_day"));
    db.execute("CREATE VIEW local_sale AS SELECT id, at AT TIME ZONE 'Europe/Warsaw' AS here FROM sale", &[]).unwrap();
    assert_eq!(show(&db, "SELECT here FROM local_sale WHERE id = 2"), "2024-07-01 00:00:00");
    // doba ze zmianą czasu ma 23 albo 25 godzin
    let series = "SELECT d FROM generate_series('2024-03-30 00:00 Europe/Warsaw', '2024-04-01 00:00 Europe/Warsaw', '1 day', 'Europe/Warsaw') d";
    assert_eq!(show(&db, series), "2024-03-29 23:00:00+00; 2024-03-30 23:00:00+00; 2024-03-31 22:00:00+00");
    assert_eq!(show(&db, "SELECT time '12:00' AT TIME ZONE interval '2 hours', time '12:00' AT LOCAL"), "14:00:00+02|12:00:00+00");
    for (sql, want) in [
        ("SELECT at AT TIME ZONE 'Europe/Nowhere' FROM sale", "22023"),
        ("SELECT 1 AT TIME ZONE 'UTC'", "42883"),
        ("SELECT at AT TIME ZONE FROM sale", "42601"),
        ("CREATE INDEX i ON sale ((date_trunc('day', at, 'Europe/Warsaw')))", "42P17"),
        ("SELECT * FROM generate_series(1, 2, 1, 'UTC')", "42883"),
        ("SELECT timestamptz '294246-12-31 23:00+00' AT TIME ZONE 'Asia/Tokyo'", "22008"),
        ("SELECT timestamp '0001-01-01 00:00' AT TIME ZONE 'Asia/Tokyo'", "22008"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
}

/// `LATERAL` przed podzapytaniem: widzi tabele po lewej, liczone od nowa dla każdego lewego wiersza.
#[test]
fn lateral_subqueries() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)",
        "CREATE TABLE u (id INT, v INT)",
        "INSERT INTO u VALUES (1, 100), (1, 200), (2, 300)",
    ]);
    assert_eq!(show(&db, "SELECT t.id, x.d FROM t, LATERAL (SELECT t.n * 2 AS d) x ORDER BY t.id"), "1|20; 2|40; 3|60");
    // wiele wierszy z podzapytania (złączenie)
    assert_eq!(show(&db, "SELECT t.id, x.v FROM t, LATERAL (SELECT v FROM u WHERE u.id = t.id) x ORDER BY t.id, x.v"), "1|100; 1|200; 2|300");
    // LEFT JOIN LATERAL: brak dopasowania → NULL
    assert_eq!(show(&db, "SELECT t.id, x.v FROM t LEFT JOIN LATERAL (SELECT v FROM u WHERE u.id = t.id AND v > 250) x ON true ORDER BY t.id"), "1|NULL; 2|300; 3|NULL");
    // odwołania do kilku tabel po lewej
    assert_eq!(show(&db, "SELECT x.s FROM t, u, LATERAL (SELECT t.n + u.v AS s) x WHERE t.id = 1 AND u.id = 2"), "310");
    // agregat wewnątrz LATERAL
    assert_eq!(show(&db, "SELECT t.id, x.c FROM t, LATERAL (SELECT count(*) AS c FROM u WHERE u.id = t.id) x ORDER BY t.id"), "1|2; 2|1; 3|0");
    // EXISTS wewnątrz LATERAL czytający lewą tabelę
    assert_eq!(show(&db, "SELECT t.id FROM t, LATERAL (SELECT 1 AS one WHERE EXISTS (SELECT 1 FROM u WHERE u.id = t.id)) x ORDER BY t.id"), "1; 2");
    // LATERAL czytający wcześniejszy LATERAL
    assert_eq!(show(&db, "SELECT z.y FROM t, LATERAL (SELECT t.n + 1 AS a) x, LATERAL (SELECT x.a * 2 AS y) z ORDER BY z.y"), "22; 42; 62");
    // bez odwołań – zwykłe podzapytanie
    assert_eq!(show(&db, "SELECT t.id, x.c FROM t, LATERAL (SELECT 1 AS c) x ORDER BY t.id"), "1|1; 2|1; 3|1");
    // funkcje SRF nadal niejawnie lateral (regresja)
    assert_eq!(show(&db, "SELECT t.id, g.n FROM t, generate_series(1, 2) g(n) WHERE t.id = 1 ORDER BY g.n"), "1|1; 1|2");
    // EXPLAIN pokazuje lateralne podzapytanie
    assert!(show(&db, "EXPLAIN SELECT t.id, x.d FROM t, LATERAL (SELECT t.n AS d) x").contains("Subquery Scan (lateral)"));
    for (sql, want) in [
        // bez LATERAL podzapytanie nie widzi tabel po lewej
        ("SELECT * FROM t, (SELECT t.n) x", "42P01"),
        // RIGHT/FULL JOIN z odwołaniem lateralnym
        ("SELECT * FROM t RIGHT JOIN LATERAL (SELECT t.n) x ON true", "42P10"),
        ("SELECT * FROM t FULL JOIN LATERAL (SELECT t.n) x ON true", "42P10"),
        // odwołanie do zapytania zewnętrznego (dalej niż tabele po lewej) – jeszcze nie
        ("SELECT id FROM t WHERE EXISTS (SELECT 1 FROM LATERAL (SELECT t.id) x)", "0A000"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
}

/// Indeksy DESC/NULLS FIRST/LAST (0.5.0, 16d1): kodowanie klucza, dopasowanie ORDER BY,
/// próbkowanie (równość/zakresy), unikalność, klucze obce, trwałość.
#[test]
fn index_desc_nulls() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, b TEXT)",
        "INSERT INTO t VALUES (1, 10, 'x'), (2, 20, 'y'), (3, NULL, 'z'), (4, 10, 'w'), (5, 30, NULL)",
    ]);
    // DESC: domyślnie NULLS FIRST (NULL jest „największy”, jak w PostgreSQL)
    db.execute("CREATE INDEX t_a_desc ON t (a DESC)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY a DESC, id"), "3; 5; 2; 1; 4");
    let plan = show(&db, "EXPLAIN SELECT id FROM t ORDER BY a DESC, id LIMIT 3");
    assert!(plan.contains("Index Scan"), "{plan}");
    assert!(!plan.contains("Sort"), "{plan}");
    // ASC na indeksie DESC = skan od końca
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY a ASC, id"), "1; 4; 2; 5; 3");
    // jawne NULLS
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY a DESC NULLS LAST, id"), "5; 2; 1; 4; 3");
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY a ASC NULLS FIRST, id"), "3; 1; 4; 2; 5");
    // próbkowanie: równość, zakresy, BETWEEN, IN na indeksie DESC
    assert_eq!(show(&db, "SELECT id FROM t WHERE a = 10 ORDER BY id"), "1; 4");
    assert_eq!(show(&db, "SELECT id FROM t WHERE a > 10 ORDER BY id"), "2; 5");
    assert_eq!(show(&db, "SELECT id FROM t WHERE a >= 20 AND a < 30 ORDER BY id"), "2");
    assert_eq!(show(&db, "SELECT id FROM t WHERE a BETWEEN 10 AND 20 ORDER BY id"), "1; 2; 4");
    assert_eq!(show(&db, "SELECT id FROM t WHERE a IN (10, 30) ORDER BY id"), "1; 4; 5");
    // zakres na indeksie DESC wybiera ścieżkę indeksową, gdy jest selektywny (duża tabela)
    db.execute("CREATE TABLE big (id INT PRIMARY KEY, a INT)", &[]).unwrap();
    db.execute("INSERT INTO big SELECT g, g FROM generate_series(1, 1000) g", &[]).unwrap();
    db.execute("CREATE INDEX big_a ON big (a DESC)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT count(*) FROM big WHERE a > 990"), "10");
    assert!(show(&db, "EXPLAIN SELECT id FROM big WHERE a > 990").contains("Index Scan"));
    assert_eq!(show(&db, "SELECT id FROM big WHERE a BETWEEN 990 AND 995 ORDER BY id"), "990; 991; 992; 993; 994; 995");
    assert_eq!(show(&db, "SELECT id FROM big WHERE a = 500"), "500");
    // mieszany ASC/DESC: prosto i od końca
    db.execute("CREATE INDEX t_mix ON t (a ASC, b DESC)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY a, b DESC, id"), "1; 4; 2; 5; 3");
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY a DESC, b ASC"), "3; 5; 2; 4; 1");
    // NULLS FIRST na indeksie ASC
    db.execute("CREATE INDEX t_a_nf ON t (a NULLS FIRST)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY a NULLS FIRST, id"), "3; 1; 4; 2; 5");
    // unikalność na DESC: duplikat wykryty, wiele NULL-i dozwolone
    assert_eq!(code(&db, "CREATE UNIQUE INDEX t_a_uniq ON t (a DESC)"), "23505");
    db.execute("CREATE UNIQUE INDEX t_b_uniq ON t (b DESC)", &[]).unwrap();
    assert_eq!(code(&db, "INSERT INTO t VALUES (6, 40, 'x')"), "23505");
    db.execute("INSERT INTO t VALUES (6, 40, NULL)", &[]).unwrap();
    db.execute("DELETE FROM t WHERE id = 6", &[]).unwrap();
    // klucz obcy do rodzica z unikalnym indeksem DESC
    db.execute("CREATE TABLE p (k INT)", &[]).unwrap();
    db.execute("CREATE UNIQUE INDEX p_k ON p (k DESC)", &[]).unwrap();
    db.execute("INSERT INTO p VALUES (1), (2)", &[]).unwrap();
    db.execute("CREATE TABLE c (id INT PRIMARY KEY, k INT REFERENCES p (k) ON UPDATE CASCADE)", &[]).unwrap();
    db.execute("INSERT INTO c VALUES (10, 1)", &[]).unwrap();
    assert_eq!(code(&db, "INSERT INTO c VALUES (11, 99)"), "23503");
    db.execute("UPDATE p SET k = 9 WHERE k = 1", &[]).unwrap();
    assert_eq!(show(&db, "SELECT k FROM c"), "9");
    // wyrażenie DESC
    db.execute("CREATE INDEX t_lower ON t (lower(b) DESC)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM t WHERE lower(b) = 'x'"), "1");
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY lower(b) DESC, id"), "5; 3; 2; 1; 4");
    // GIN/HNSW nie mają kierunku
    db.execute("CREATE TABLE g (j JSONB)", &[]).unwrap();
    assert_eq!(code(&db, "CREATE INDEX g_j ON g USING gin (j DESC)"), "0A000");
    db.execute("CREATE TABLE v (x VECTOR(2))", &[]).unwrap();
    assert_eq!(code(&db, "CREATE INDEX v_x ON v USING hnsw (x DESC)"), "0A000");
    // trwałość: ponowne otwarcie pliku (format 20)
    db.reopen();
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY a DESC, id"), "3; 5; 2; 1; 4");
    assert_eq!(show(&db, "SELECT id FROM t WHERE a > 10 ORDER BY id"), "2; 5");
    assert_eq!(show(&db, "SELECT k FROM c"), "9");
    db.check_integrity().unwrap();
}

/// INCLUDE (0.5.0, 16d2): kolumny przechowywane we wpisie, unikalność tylko na kluczu.
#[test]
fn index_include() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, b TEXT, c INT)",
        "INSERT INTO t VALUES (1, 10, 'x', 100), (2, 20, 'y', 200), (3, NULL, 'z', 300)",
    ]);
    db.execute("CREATE INDEX t_inc ON t (a) INCLUDE (b, c)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id, b, c FROM t WHERE a = 10"), "1|x|100");
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY a, id"), "1; 2; 3");
    // unikalność tylko na kluczu: ten sam a, inne INCLUDE → duplikat
    db.execute("CREATE UNIQUE INDEX t_u ON t (a) INCLUDE (b)", &[]).unwrap();
    assert_eq!(code(&db, "INSERT INTO t VALUES (4, 10, 'inne', 400)"), "23505");
    db.execute("INSERT INTO t VALUES (4, 30, 'x', 400)", &[]).unwrap();
    // wiele NULL-i w kluczu unikalnym z INCLUDE
    db.execute("INSERT INTO t VALUES (5, NULL, 'q', 500)", &[]).unwrap();
    // wyrażenie + INCLUDE
    db.execute("CREATE INDEX t_expr ON t (lower(b)) INCLUDE (c)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM t WHERE lower(b) = 'X'"), "");
    assert_eq!(show(&db, "SELECT id FROM t WHERE lower(b) = 'x' ORDER BY id"), "1; 4");
    // UPDATE/DELETE przebudowują wpisy
    db.execute("UPDATE t SET b = 'nowe', c = 999 WHERE id = 1", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM t WHERE lower(b) = 'nowe'"), "1");
    db.execute("DELETE FROM t WHERE id = 4", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM t WHERE a = 30"), "");
    // błędy
    assert_eq!(code(&db, "CREATE INDEX bad1 ON t (a) INCLUDE (a, a)"), "42701");
    assert_eq!(code(&db, "CREATE INDEX bad2 ON t (a) INCLUDE (nope)"), "42703");
    db.execute("CREATE TABLE g (j JSONB)", &[]).unwrap();
    assert_eq!(code(&db, "CREATE INDEX g_inc ON g USING gin (j) INCLUDE (j)"), "0A000");
    // trwałość
    db.reopen();
    assert_eq!(show(&db, "SELECT id, b, c FROM t WHERE a = 10"), "1|nowe|999");
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY a, id"), "1; 2; 3; 5");
    db.check_integrity().unwrap();
}

/// Plik zapisany przez wersję z formatem 20 (DESC/NULLS w indeksach) otwiera się i działa dalej.
#[test]
fn desc_format_20_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format20.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    check(&db, &[
        ("SELECT id FROM t ORDER BY a DESC, id", "3; 5; 2; 1; 4"),
        ("SELECT id FROM t ORDER BY a, b DESC NULLS LAST, id", "1; 4; 2; 5; 3"),
        ("SELECT id FROM t WHERE a > 10 ORDER BY id", "2; 5"),
        ("SELECT k FROM c", "1"),
        ("SELECT id, b FROM inc WHERE a = 10", "1|x"),
        ("SELECT id FROM inc ORDER BY a DESC, id", "2; 1"),
    ]);
    db.execute("UPDATE p SET k = 9 WHERE k = 1", &[]).unwrap();
    check(&db, &[("SELECT k FROM c", "9")]);
    db.reopen();
    check(&db, &[("SELECT id FROM t ORDER BY a DESC, id", "3; 5; 2; 1; 4")]);
    db.check_integrity().unwrap();
}

#[test]
#[ignore]
fn write_format20_fixture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format20.jdt");
    remove(&path);
    let db = Db::open(&path).unwrap();
    for sql in [
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, b TEXT)",
        "INSERT INTO t VALUES (1, 10, 'x'), (2, 20, 'y'), (3, NULL, 'z'), (4, 10, 'w'), (5, 30, NULL)",
        "CREATE INDEX t_a_desc ON t (a DESC)",
        "CREATE INDEX t_mix ON t (a, b DESC NULLS LAST)",
        "CREATE UNIQUE INDEX t_b_uniq ON t (b DESC)",
        "CREATE TABLE p (k INT)",
        "CREATE UNIQUE INDEX p_k ON p (k DESC)",
        "INSERT INTO p VALUES (1), (2)",
        "CREATE TABLE c (id INT PRIMARY KEY, k INT REFERENCES p (k) ON UPDATE CASCADE)",
        "INSERT INTO c VALUES (10, 1)",
        "CREATE TABLE inc (id INT PRIMARY KEY, a INT, b TEXT)",
        "CREATE INDEX inc_a ON inc (a DESC) INCLUDE (b)",
        "INSERT INTO inc VALUES (1, 10, 'x'), (2, NULL, 'y')",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

/// Operatory wyrażeń regularnych `~`, `~*`, `!~`, `!~*` (0.5.0, 16e1).
#[test]
fn regex_operators() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, s TEXT)",
        "INSERT INTO t VALUES (1, 'abc'), (2, 'ABC'), (3, NULL), (4, 'a1b2')",
    ]);
    check(&db, &[
        ("SELECT 'abc' ~ 'a.c'", "true"),
        ("SELECT 'abc' ~ '^b'", "false"),
        ("SELECT 'ABC' ~* 'abc'", "true"),
        ("SELECT 'ABC' ~ 'abc'", "false"),
        ("SELECT 'abc' !~ 'x'", "true"),
        ("SELECT 'ABC' !~* 'abc'", "false"),
        ("SELECT 'aa' ~ '(a|b)\\1'", "true"),
        ("SELECT 'ab' ~ '(a|b)\\1'", "false"),
        ("SELECT 'ab' ~ 'a(?=b)'", "true"),
        ("SELECT 'ac' ~ 'a(?!b)'", "true"),
        ("SELECT 'x abc y' ~ '\\yabc\\y'", "true"),
        ("SELECT 'xabc y' ~ '\\yabc\\y'", "false"),
        ("SELECT 'a1b2' ~ '\\d+'", "true"),
        ("SELECT 'abc' ~ '[[:digit:]]'", "false"),
        ("SELECT 'abc' ~ NULL", "NULL"),
        ("SELECT NULL ~ 'x'", "NULL"),
        ("SELECT NULL !~* 'x'", "NULL"),
        ("SELECT 'a'::char(3) ~ 'a'", "true"),
        ("SELECT id FROM t WHERE s ~* '^a' ORDER BY id", "1; 2; 4"),
        ("SELECT id FROM t WHERE s !~ '\\d' ORDER BY id", "1; 2"),
        ("SELECT id FROM t WHERE s ~ NULL ORDER BY id", ""),
    ]);
    for (sql, want) in [
        ("SELECT 'a' ~ '('", "2201B"),
        ("SELECT 'a' ~ '['", "2201B"),
        ("SELECT 'a' ~ 'a{2,1}'", "2201B"),
        ("SELECT 'a' ~ '\\q'", "2201B"),
        ("SELECT 1 ~ 'a'", "42883"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    // parametr i prepared
    let rows = db.query("SELECT id FROM t WHERE s ~ $1 ORDER BY id", &[Value::Text("^A".into())])
        .unwrap().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(rows.len(), 1);
    // po reopen
    db.reopen();
    assert_eq!(show(&db, "SELECT 'abc' ~ 'b'"), "true");
}

/// Funkcje `regexp_*` i `substring(x FROM wzorzec)` (0.5.0, 16e2).
#[test]
fn regexp_functions() {
    let db = TempDb::new();
    check(&db, &[
        ("SELECT regexp_replace('abcabc', 'b', 'X')", "aXcabc"),
        ("SELECT regexp_replace('abcabc', 'b', 'X', 'g')", "aXcaXc"),
        ("SELECT regexp_replace('AbC', 'b', 'X', 'i')", "AXC"),
        ("SELECT regexp_replace('abc', '(b)', '[\\1]')", "a[b]c"),
        ("SELECT regexp_replace('abc', 'b', '\\&!')", "ab!c"),
        ("SELECT regexp_replace('abc', '', 'X', 'g')", "XaXbXcX"),
        ("SELECT regexp_replace('abc', '', 'X')", "Xabc"),
        ("SELECT regexp_replace('abc', 'x', 'Y')", "abc"),
        ("SELECT regexp_replace('a1b2', '\\d', 'N', 'g')", "aNbN"),
        ("SELECT regexp_replace('abc', 'b', '\\\\')", "a\\c"),
        ("SELECT regexp_replace('abc', 'b', '\\2')", "ac"),
        ("SELECT regexp_replace('abc', 'b', '\\q')", "a\\qc"),
        ("SELECT regexp_replace('abc', 'b', '\\')", "a\\c"),
        ("SELECT regexp_match('abcabc', 'b(c)')", "{c}"),
        ("SELECT regexp_match('abc', 'b')", "{b}"),
        ("SELECT regexp_match('abc', 'x')", "NULL"),
        ("SELECT regexp_match('ABC', 'b', 'i')", "{B}"),
        ("SELECT regexp_match('a1b2', '(\\d)')", "{1}"),
        ("SELECT regexp_match('abc', '(x)?')", "{NULL}"),
        ("SELECT regexp_split_to_array('a,b,c', ',')", "{a,b,c}"),
        ("SELECT regexp_split_to_array('a1b2c', '\\d')", "{a,b,c}"),
        ("SELECT regexp_split_to_array('abc', '')", "{a,b,c}"),
        ("SELECT regexp_split_to_array('abc', 'x')", "{abc}"),
        ("SELECT regexp_split_to_array('', '')", "{\"\"}"),
        ("SELECT regexp_split_to_array('bab', 'a*')", "{b,b}"),
        ("SELECT regexp_count('a1b2c3', '\\d')", "3"),
        ("SELECT regexp_count('a1b2c3', '\\d', 3)", "2"),
        ("SELECT regexp_instr('a1b2', '\\d')", "2"),
        ("SELECT regexp_instr('a1b2', '\\d', 1, 1)", "2"),
        ("SELECT regexp_instr('a1b2', '\\d', 3)", "4"),
        ("SELECT regexp_instr('abc', 'x')", "0"),
        ("SELECT regexp_instr('abc', 'b', 1, 2)", "0"),
        ("SELECT regexp_like('ABC', 'b', 'i')", "true"),
        ("SELECT regexp_like('abc', 'x')", "false"),
        ("SELECT regexp_substr('a1b2c3', '\\d', 1, 2)", "2"),
        ("SELECT regexp_substr('abc', 'x')", "NULL"),
        ("SELECT substring('abcdef' from 'b.d')", "bcd"),
        ("SELECT substring('abc' from '(b)')", "b"),
        ("SELECT substring('abc', 'b')", "b"),
        ("SELECT substring('abc' from 'x')", "NULL"),
        ("SELECT substring('Thomas' from '%#\"o_a#\"_' for '#')", "oma"),
        ("SELECT 'abc' SIMILAR TO 'a%'", "true"),
        ("SELECT 'abc' SIMILAR TO 'a_'", "false"),
        ("SELECT 'abc' NOT SIMILAR TO 'x%'", "true"),
        ("SELECT 'Thomas' SIMILAR TO '%o_a%'", "true"),
        ("SELECT 'a%b' SIMILAR TO 'a!%b' ESCAPE '!'", "true"),
        ("SELECT 'axb' SIMILAR TO 'a!%b' ESCAPE '!'", "false"),
        ("SELECT 'a(b)' SIMILAR TO 'a!(b!)' ESCAPE '!'", "true"),
        ("SELECT 'a\\b' SIMILAR TO 'a\\b' ESCAPE ''", "true"),
        ("SELECT 'ab' ~ '(?<=a)b'", "true"),
        ("SELECT 'cb' ~ '(?<=a)b'", "false"),
        ("SELECT 'ab' ~ '(?<!a)b'", "false"),
        ("SELECT 'cb' ~ '(?<!a)b'", "true"),
        ("SELECT 'b' ~ '(?<!a)b'", "true"),
        ("SELECT 'aab' ~ '(?<=a+)b'", "true"),
        ("SELECT 'a.b' ~ '***:a\\.b'", "true"),
        ("SELECT 'axb' ~ '***:a\\.b'", "false"),
        ("SELECT 'a\\.b' ~ '***=a\\.b'", "true"),
        ("SELECT 'a.b' ~ '***=a\\.b'", "false"),
        ("SELECT 'ab' ~ 'a(?#comment)b'", "true"),
        ("SELECT 'ab' ~ 'a(?#unclosed'", "true"),
        ("SELECT 'ac' ~ 'a(?#comment)b'", "false"),
        ("SELECT 'a{' ~ 'a{'", "true"),
        ("SELECT 'aa' ~ 'a{2}'", "true"),
        ("SELECT 'a' ~ 'a{2}'", "false"),
        ("SELECT 'a{x}' ~ 'a{x}'", "true"),
        ("SELECT substring('Thomas' from 'o_a' for '#')", "NULL"),
        ("SELECT substring('Thomas' from 'T%' for '')", "Thomas"),
        ("SELECT substring('Thomas' from '%#\"o_a#\"%' for '#')", "oma"),
        ("SELECT substring('a!b' from '%#\"!b#\"%' for '!')", "NULL"),
        ("SELECT substring('a!b' from '%!\"!b!\"%' for '!')", "b"),
        ("SELECT regexp_instr('a1b2c3', '\\d', 1, 2)", "4"),
        ("SELECT regexp_instr('a1b2c3', '\\d', 1, 3)", "6"),
        ("SELECT regexp_instr('a1b2c3', '\\d', 1, 4)", "0"),
        ("SELECT regexp_instr('a1b2c3', '\\d', 1, 2, 1)", "5"),
        ("SELECT regexp_instr('ABC', 'b', 1, 1, 0, 'i')", "2"),
        ("SELECT regexp_instr('a1b2', '(\\w)(\\d)', 1, 2, 0, '', 2)", "4"),
        ("SELECT regexp_instr('a1b2', '(\\w)(\\d)', 1, 2, 1, '', 2)", "5"),
        ("SELECT regexp_instr('a1b2', '(\\w)(\\d)', 1, 1, 0, '', 5)", "0"),
        ("SELECT regexp_replace('a1b2', '(\\w)(\\d)', '\\1-\\2', 'g')", "a-1b-2"),
        ("SELECT regexp_replace('abc', 'b', '\\0')", "a\\0c"),
        ("SELECT regexp_replace('abc', '(b)', '\\1\\2')", "abc"),
        ("SELECT regexp_replace('a1b2', '(\\w)(\\d)', '\\2:\\1|\\&', 'g')", "1:a|a12:b|b2"),
        ("SELECT substring('abc', 2, 2)", "bc"),
        ("SELECT regexp_replace(NULL, 'b', 'X')", "NULL"),
        ("SELECT regexp_match('abc', NULL)", "NULL"),
        ("SELECT * FROM regexp_matches('a1b2', '(\\d)', 'g')", "{1}; {2}"),
        ("SELECT * FROM regexp_matches('a1b2', '(\\d)')", "{1}"),
        ("SELECT * FROM regexp_matches('abc', 'x')", ""),
        ("SELECT * FROM regexp_matches('a1b2', '(\\d)', 'g') WITH ORDINALITY", "{1}|1; {2}|2"),
        ("SELECT * FROM regexp_split_to_table('a,b,c', ',')", "a; b; c"),
        ("SELECT t.id, m[1] FROM (VALUES (1, 'a1'), (2, 'b2')) t(id, s), regexp_matches(t.s, '(\\d)') m", "1|1; 2|2"),
    ]);
    for (sql, want) in [
        ("SELECT regexp_replace('abc', 'b', 'X', 'z')", "22023"),
        ("SELECT regexp_count('abc', 'b', 0)", "22023"),
        ("SELECT regexp_substr('abc', 'b', 1, 0)", "22023"),
        ("SELECT regexp_split_to_array('a1b2', '\\d', 'g')", "22023"),
        ("SELECT regexp_count('a1b2', '\\d', 1, 'g')", "22023"),
        ("SELECT regexp_instr('a1b2', '\\d', 1, 1, 'g')", "22P02"),
        ("SELECT regexp_instr('a1b2', '\\d', 1, 1, 0, 'g')", "22023"),
        ("SELECT regexp_instr('a1b2', '\\d', 1, 1, 2)", "22023"),
        ("SELECT regexp_instr('a1b2', '\\d', 1, 1, 0, '', -1)", "22023"),
        ("SELECT regexp_like('a1b2', '\\d', 'g')", "22023"),
        ("SELECT regexp_substr('a1b2', '\\d', 1, 1, 'g')", "22023"),
        ("SELECT substring('abc' from 'b' for '##')", "22025"),
        ("SELECT 'abc' SIMILAR TO 'a!' ESCAPE '!'", "22025"),
        ("SELECT 'abc' SIMILAR TO 'a' ESCAPE '!!'", "22025"),
        ("SELECT 'a{1' ~ 'a{1'", "2201B"),
        ("SELECT regexp_match('abc', 1)", "42883"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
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
        ("SELECT * FROM other.t", "42P01"), ("CREATE TABLE other.t (id INT)", "3F000"), ("SELECT nope FROM t", "42703"), ("SELECT \"ID\" FROM t", "42703"), ("SELECT *", "42601"),
        ("SELECT 1 = 'a'", "22P02"), ("SELECT 1 = 'a'::text", "42883"), ("SELECT 1 + true", "42883"), ("SELECT 1 || 2", "42883"),
        ("SELECT 1 LIKE 'a'", "42883"), ("SELECT -'a'", "42725"), ("SELECT '1' + '2'", "42725"), ("SELECT true AND 1", "42804"),
        ("SELECT 1 FROM t WHERE id", "42804"), ("SELECT 2::bigint::bool", "42846"), ("SELECT 1::nope", "42704"),
        ("SELECT 1 / 0", "22012"), ("SELECT 1 % 0", "22012"), ("SELECT 1::float8 / 0", "22012"), ("SELECT 2147483647 + 1", "22003"),
        ("SELECT 9223372036854775807 + 1", "22003"), ("SELECT 300::smallint * 300::smallint", "22003"), ("SELECT -(-32768)::smallint", "22003"),
        ("SELECT 1e300::float8 * 1e300", "22003"), ("SELECT 'ab' LIKE 'a\\'", "22025"), ("SELECT 'a' LIKE 'a' ESCAPE 'xy'", "22019"),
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
        ("SELECT * FROM t NATURAL JOIN t x", "ok"),
        ("UPDATE t SET n = 1 FROM t", "42712"), ("DELETE FROM t USING t", "42712"), ("SELECT 1 = ANY ('{1}')", "ok"),
        ("CREATE TABLE x (a INT DEFAULT (SELECT 1))", "0A000"), ("CREATE TABLE x (a INT CHECK (a IN (SELECT 1)))", "0A000"),
        ("DELETE FROM t RETURNING (SELECT 1)", "0A000"),
        // JOIN-y i podzapytania
        ("SELECT * FROM t, t", "42712"), ("SELECT id FROM t, t x", "42702"), ("SELECT * FROM t JOIN t x", "42601"), ("SELECT * FROM t CROSS JOIN t x ON true", "42601"),
        ("SELECT * FROM t JOIN t x USING (nope)", "42703"), ("SELECT * FROM t JOIN t x ON y.id = 1", "42P01"), ("SELECT * FROM t JOIN t x ON 1", "42804"),
        ("SELECT * FROM t a JOIN t b ON a.id = c.id JOIN t c ON true", "42P01"), ("SELECT * FROM t JOIN t x ON count(*) = 1", "42803"),
        ("SELECT * FROM t, (SELECT t.id) x", "42P01"), ("SELECT * FROM (SELECT id FROM t) x(a, b)", "42P10"), ("SELECT (SELECT 1, 2)", "42601"),
        ("SELECT 1 IN (SELECT 1, 2)", "42601"), ("SELECT (SELECT 1 FROM nope)", "42P01"), ("SELECT 1 IN (SELECT 'a'::text)", "42883"),
        ("SELECT CASE WHEN 1 THEN 2 END", "42804"), ("SELECT CASE WHEN true THEN 1 ELSE 'a'::text END", "42804"), ("SELECT CASE END", "42601"),
        ("SELECT (SELECT x FROM (SELECT 1 AS x) a JOIN (SELECT 2 AS y) b ON true)", "ok"),
        ("INSERT INTO t VALUES (9, 'x') ON CONFLICT (id text_pattern_ops) DO NOTHING", "0A000"), ("BEGIN", "0A000"),
        ("ALTER TABLE t ENABLE ROW LEVEL SECURITY", "ok"), ("SELECT '1'::macaddr", "22P02"), ("SELECT '<'::xml", "2200N"), ("SELECT 1 ^@ 2", "42883"),
        ("", "ok"), ("-- nic", "ok"), (";", "ok"),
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
    assert_eq!(s.entries, 2); // w katalogu zostały tylko dwa liczniki: obiektów i ich numerów (`oid`)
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
    let db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v TEXT)",
        "CREATE INDEX t_lower ON t (lower(v), (id % 3)) WHERE id > 0",
        "INSERT INTO t VALUES (1, 'ą'), (2, NULL)",
    ]);
    let words = [
        "lower(v)", "lower(", "(id % 3)", "CREATE INDEX ON t (", "CREATE UNIQUE INDEX ON t ((", "random()", "gen_random_uuid()",
        "SELECT", "FROM", "t", "WHERE", "id", "v", "*", ",", "(", ")", "=", "<", "-", "+", "/", "%", "||", "1", "0", "2.5", "'a'", "''",
        "NULL", "NOT", "AND", "OR", "IN", "BETWEEN", "LIKE", "ESCAPE", "IS", "DISTINCT", "::", "int", "text", "varchar(1)", "float8", "bytea",
        "CAST", "AS", "ORDER", "BY", "LIMIT", "OFFSET", "FETCH", "FIRST", "ROWS", "ONLY", "INSERT INTO t", "VALUES", "DEFAULT", "UPDATE t SET",
        "DELETE FROM t", "RETURNING", "GROUP", "HAVING", "count(*)", "sum(", "max(", "coalesce(", "round(", "now()", "numeric(3,1)", "date", "'2024-01-31'", "timestamptz", "true", "-9223372036854775808", "99999999999999999999", "E'\\x", "\"", "$1", "ż", ".", ";", "--", "/*", "smallint", "id = id",
        "JOIN", "LEFT JOIN", "FULL JOIN", "RIGHT JOIN", "CROSS JOIN", "ON", "USING (id)", "t a", "t b", "a.id", "b.v", "(SELECT", "(SELECT id FROM t", "EXISTS", "ANY", "ALL", "EXPLAIN SELECT", "CASE", "WHEN", "THEN", "ELSE", "END",
        "->", "->>", "#>", "#>>", "@>", "<@", "?", "?|", "?&", "#-", "'{\"a\": [1, {}]}'::jsonb", "'[1, \"a\"]'::json", "'{a,0}'",
        "generate_series(", "unnest(", "ARRAY[", "]", "::int[]", "LATERAL", "WITH ORDINALITY", "jsonb_each(", "json_array_elements(",
        "jsonb_set(", "jsonb_build_object(", "to_jsonb(", "jsonb_agg(", "jsonb_object_agg(", "jsonb_typeof(", "json_build_array(",
        "UNION", "UNION ALL SELECT 1", "INTERSECT SELECT", "EXCEPT (", "VALUES (1, 2), (3,", "WITH c AS (SELECT", "c", "r", "OVER (", "OVER ()", "OVER w", "WINDOW w AS (", "PARTITION BY", "ROWS 1", "PRECEDING", "FOLLOWING", "row_number()", "lag(", "ntile(2)",
        "real", "float4", "float(3)", "char(2)", "character", "bpchar", "'1e39'", "'NaN'", "1e-40", "FOR UPDATE", "FOR SHARE OF t", "NOWAIT",
        "SKIP LOCKED", "extract(", "year FROM", "substring(", "trim(BOTH", "position(", "date_trunc(", "lpad(", "greatest(",
    ];
    let starts = ["SELECT", "SELECT id FROM t WHERE", "SELECT v, id FROM t ORDER BY", "SELECT * FROM t a JOIN t b", "SELECT id FROM t WHERE id IN (SELECT", "SELECT CASE WHEN", "SELECT * FROM t WHERE EXISTS (SELECT 1 FROM t b WHERE", "UPDATE t SET v =", "DELETE FROM t WHERE", "INSERT INTO t VALUES (3,", "SELECT id FROM t UNION SELECT", "WITH c(id) AS (SELECT id FROM t) SELECT * FROM c", "WITH RECURSIVE r(id) AS (SELECT 1 UNION SELECT id FROM r WHERE", "SELECT row_number() OVER (", "SELECT sum(id) OVER (ORDER BY id ROWS", "CREATE INDEX ON t (", "CREATE UNIQUE INDEX i ON t ((", "CREATE INDEX ON t (v) WHERE", "SELECT id FROM t WHERE lower(v) =", ""];
    let mut rng = Rng(77);
    let mut ok = 0;
    for _ in 0..90_000 {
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
    let joins = |n: usize| (0..n).map(|i| format!(" LEFT JOIN t t{i} ON t{i}.id = t.id")).collect::<String>();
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
        for (start, end) in [("(SELECT ", ")"), ("(SELECT x FROM (SELECT ", " AS x) q)"), ("CASE WHEN true THEN ", " END")] {
            let nested = |n: usize| format!("SELECT {}1{}", start.repeat(n), end.repeat(n));
            assert_eq!(code(&db, &nested(10_000)), "54001");
            let most = (1..100).take_while(|&n| code(&db, &nested(n)) == "ok").count();
            assert!(most >= 5, "{start}: only {most} levels");
        }
        // argument CASE liczony raz, inaczej 2^40 obliczeń
        let nested = format!("SELECT {}1{}", "CASE ".repeat(40), " WHEN 5 THEN 5 WHEN 1 THEN 1 END".repeat(40));
        assert_eq!(show(&db, &nested), "1");
        let most = (1..200).step_by(8).take_while(|n| code(&db, &format!("SELECT 1 FROM t{}", joins(*n))) == "ok").count();
        assert!(most >= 5, "only {most} joins");
        assert_eq!(code(&db, &format!("SELECT 1 FROM t{}", joins(10_000))), "54001");
        let wide = (0..60).fold("t".to_string(), |f, _| format!("({f}{})", " CROSS JOIN t".repeat(60)));
        assert_eq!(code(&db, &format!("SELECT 1 FROM {wide}")), "54001");
        assert_eq!(code(&db, &format!("SELECT 1 FROM t{}", ", t".repeat(10_000))), "54001");
        assert_eq!(code(&db, &format!("SELECT 1 FROM {}t", "(".repeat(100_000))), "54001");
        // zapytania złożone
        assert_eq!(code(&db, &format!("SELECT 1{}", " UNION SELECT 1 EXCEPT SELECT 2".repeat(10_000))), "54001");
        assert_eq!(code(&db, &format!("SELECT 1 FROM {}SELECT 1", "(".repeat(100_000))), "54001");
        assert_eq!(show(&db, &format!("SELECT count(*) FROM (SELECT 1{}) x", " UNION ALL SELECT 1".repeat(3000))), "3001");
        assert_eq!(show(&db, &format!("SELECT 1{}", " EXCEPT SELECT 2".repeat(3000))), "1");
        for item in ["SELECT * FROM (WITH x AS (@) SELECT * FROM x) q", "(@ UNION SELECT 2) EXCEPT SELECT 2", "SELECT (SELECT n FROM (@) w LIMIT 1) AS n"] {
            let nested = |n: usize| (0..n).fold("SELECT 1 AS n".to_string(), |q, _| item.replace('@', &q));
            let most = (1..100).take_while(|&n| code(&db, &format!("SELECT count(*) FROM ({}) z", nested(n))) == "ok").count();
            assert!((2..50).contains(&most), "{item}: {most} levels");
        }
        // łańcuch WITH: każde używa poprzedniego, razem z najgłębszym dozwolonym wyrażeniem
        for (body, hint) in [("SELECT n + 1 AS n FROM c@", ""), ("SELECT a.n FROM c@ a JOIN c@ b ON a.n = b.n", ""), ("SELECT n FROM c@ WHERE n = (SELECT max(n) FROM c@)", "MATERIALIZED "), ("SELECT count(*) OVER () AS n FROM c@", "")] {
            let chain = |n: usize| {
                let list: Vec<String> = (1..=n).map(|i| format!("c{i} AS {hint}({})", body.replace('@', &(i - 1).to_string()))).collect();
                format!("SELECT {}(WITH c0 AS (SELECT 1 AS n), {} SELECT n FROM c{n})", "- ".repeat(60), list.join(", "))
            };
            let most = (1..100).take_while(|&n| code(&db, &chain(n)) == "ok").count();
            assert!((5..50).contains(&most), "{body}: {most} levels");
        }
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
                assert_eq!(db.check_integrity().unwrap().entries, 1499 - i as u64 + 4); // + 4 wpisy katalogu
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
        ("'NaN'::numeric::int", "0A000"), ("DATE '2024-01-01' + 2000000000", "22008"), ("nextval('nope')", "42P01"), ("sum(1) + sum(sum(1))", "42803"),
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
fn scalar_functions_like_postgres() {
    let db = TempDb::new();
    // oczekiwane wyniki z przykładów w dokumentacji PostgreSQL
    for (e, want) in [
        // tekst
        ("substring('Thomas' from 2 for 3)", "hom"), ("substring('Thomas' from 3)", "omas"), ("substring('Thomas' for 2)", "Th"),
        ("substring('Thomas', 0, 3)", "Th"), ("substr('alphabet', 3, 2)", "ph"), ("substring('abc', 5)", ""), ("substring('żółw', 2, 2)", "ół"),
        ("position('om' in 'Thomas')", "3"), ("strpos('high', 'ig')", "2"), ("position('' in 'abc')", "1"), ("position('x' in 'abc')", "0"),
        ("position('w' in 'żółw')", "4"),
        ("trim(both 'xyz' from 'yxTomxx')", "Tom"), ("trim(leading 'xyz' from 'zzzytest')", "test"), ("trim(trailing from 'a  ')", "a"),
        ("trim('  a  ')", "a"), ("btrim('xyxtrimyyx', 'xyz')", "trim"), ("ltrim('zzzytest', 'xyz')", "test"), ("rtrim('testxxzx', 'xyz')", "test"),
        ("left('abcde', 2)", "ab"), ("left('abcde', -2)", "abc"), ("right('abcde', 2)", "de"), ("right('abcde', -2)", "cde"), ("left('ab', 9)", "ab"),
        ("lpad('hi', 5, 'xy')", "xyxhi"), ("rpad('hi', 5, 'xy')", "hixyx"), ("lpad('hello', 3)", "hel"), ("lpad('hi', 4)", "  hi"),
        ("lpad('hi', 5, '')", "hi"), ("lpad('hi', -1)", ""), ("repeat('Pg', 4)", "PgPgPgPg"), ("repeat('x', -1)", ""), ("reverse('żółw')", "włóż"),
        ("initcap('hi THOMAS')", "Hi Thomas"), ("initcap('a-b c1d')", "A-B C1d"),
        ("concat('abcde', 2, NULL, 22)", "abcde222"), ("concat(NULL)", ""), ("concat_ws(',', 'abcde', 2, NULL, 22)", "abcde,2,22"),
        ("concat_ws(NULL, 'a')", "NULL"), ("concat(true, 1.50, DATE '2024-01-02')", "t1.502024-01-02"),
        ("split_part('abc~@~def~@~ghi', '~@~', 2)", "def"), ("split_part('abc,def,ghi,jkl', ',', -2)", "ghi"), ("split_part('a,b', ',', 5)", ""),
        ("split_part('a,b', '', 1)", "a,b"), ("starts_with('alphabet', 'alph')", "true"), ("chr(65)", "A"), ("chr(261)", "ą"), ("ascii('x')", "120"),
        ("ascii('')", "0"), ("octet_length('jóse')", "5"), ("octet_length('\\x0102'::bytea)", "2"), ("bit_length('jose')", "32"),
        ("overlay('Txxxxas' placing 'hom' from 2 for 4)", "Thomas"), ("overlay('Txxxxas' placing 'hom' from 2)", "Thomxas"),
        ("replace('abcdefabcdef', 'cd', 'XX')", "abXXefabXXef"), ("replace('abc', '', 'X')", "abc"), ("substring(NULL, 1)", "NULL"),
        ("lpad('a', NULL)", "NULL"),
        // liczby
        ("greatest(1, 5, NULL, 3)", "5"), ("least(2.5, 1, 7)", "1"), ("greatest('a', 'c', 'b')", "c"), ("greatest(NULL::int, NULL)", "NULL"),
        ("least(DATE '2024-01-02', TIMESTAMP '2024-01-01 10:00')", "2024-01-01 10:00:00"),
        ("ceil(42.2)", "43"), ("ceiling(-42.8)", "-42"), ("floor(-42.8)", "-43"), ("floor(42.8::numeric)", "42"), ("floor(-42.8::float8)", "-43"),
        ("trunc(42.8)", "42"), ("trunc(-42.8)", "-42"), ("trunc(42.4382, 2)", "42.43"), ("trunc(-1234.5678, -2)", "-1200"), ("trunc(1.5::float8)", "1"),
        ("sign(-8.4)", "-1"), ("sign(0::numeric)", "0"), ("sign(3)", "1"), ("ceil(5)", "5"), ("floor(1.000)", "1"),
        ("mod(9, 4)", "1"), ("mod(-9, 4)", "-1"), ("mod(10.5, 3)", "1.5"), ("mod(NULL, 2)", "NULL"),
        ("power(2, 10)", "1024"), ("pow(9, 0.5::float8)", "3"), ("power(-8, 1.0/3)", "ERR"), ("sqrt(2)", "1.4142135623730951"), ("cbrt(64)", "4"),
        ("exp(1)", "2.718281828459045"), ("ln(2)", "0.6931471805599453"), ("log(100)", "2"), ("log10(1000)", "3"), ("pi()", "3.141592653589793"),
        ("degrees(0.5)", "28.64788975654116"), ("radians(180)", "3.141592653589793"), ("atan2(1, 1) * 4", "3.141592653589793"),
        ("cos(0)", "1"), ("random() < 1 AND random() >= 0", "true"), ("random() = random()", "false"),
        // daty
        ("extract(year from timestamp '2001-02-16 20:38:40.12')", "2001"), ("extract(second from timestamp '2001-02-16 20:38:40.12')", "40.120000"),
        ("extract(epoch from timestamptz '2001-02-16 20:38:40.12+00')", "982355920.120000"), ("extract(dow from date '2001-02-18')", "0"),
        ("extract(isodow from date '2001-02-18')", "7"), ("extract(week from date '2001-02-16')", "7"), ("extract(century from date '2000-12-16')", "20"),
        ("extract(century from date '2001-02-16')", "21"), ("extract(millennium from date '2001-02-16')", "3"), ("extract(decade from date '2001-02-16')", "200"),
        ("extract(milliseconds from time '17:12:28.5')", "28500.000"), ("extract(microseconds from time '17:12:28.5')", "28500000"),
        ("extract(epoch from date '2001-02-16')", "982281600"), ("extract(doy from date '2001-02-16')", "47"), ("extract(quarter from date '2001-08-16')", "3"),
        ("extract(isoyear from date '2006-01-01')", "2005"), ("extract(week from date '2006-01-01')", "52"), ("extract(week from date '2008-12-29')", "1"),
        ("extract(MONTH from date '2001-02-16')", "2"), ("extract('day' from date '2001-02-16')", "16"), ("extract(hour from time '13:30')", "13"),
        ("extract(epoch from timestamp '1969-12-31 23:59:59.5')", "-0.500000"), ("extract(timezone from timestamptz '2001-02-16 20:38:40+00')", "0"),
        ("date_part('hour', timestamp '2001-02-16 20:38:40')", "20"), ("date_part('epoch', time '01:00:00.5')", "3600.5"),
        ("date_part('seconds', timestamp '2001-02-16 20:38:40.25')", "40.25"),
        ("date_trunc('hour', timestamp '2001-02-16 20:38:40')", "2001-02-16 20:00:00"), ("date_trunc('year', timestamp '2001-02-16 20:38:40')", "2001-01-01 00:00:00"),
        ("date_trunc('week', date '2001-02-16')", "2001-02-12 00:00:00+00"), ("date_trunc('century', timestamp '2001-02-16 20:38:40')", "2001-01-01 00:00:00"),
        ("date_trunc('decade', timestamp '2001-02-16 20:38:40')", "2000-01-01 00:00:00"), ("date_trunc('quarter', timestamp '2001-05-16')", "2001-04-01 00:00:00"),
        ("date_trunc('milliseconds', timestamp '2001-02-16 20:38:40.123456')", "2001-02-16 20:38:40.123"),
        ("date_trunc('day', timestamptz '2001-02-16 20:38:40+00')", "2001-02-16 00:00:00+00"),
        ("localtime(0) <= TIME '23:59:59'", "true"),
    ] {
        if want == "ERR" {
            assert_ne!(code(&db, &format!("SELECT {e}")), "ok", "{e}");
        } else {
            assert_eq!(show(&db, &format!("SELECT {e}")), want, "{e}");
        }
    }
    for (e, want) in [
        ("substring('abc', 1, -1)", "22011"), ("substring('abc' from 'b' for '##')", "22025"), ("substring(5, 1)", "42883"), ("sqrt(-1)", "2201F"),
        ("ln(0)", "2201E"), ("log(-1)", "2201E"), ("power(0, -1)", "2201F"), ("power(-8, 0.5::float8)", "2201F"), ("exp(1000)", "22003"),
        ("split_part('a', ',', 0)", "22023"), ("chr(0)", "54000"), ("repeat('ab', 1000000000)", "54000"),
        ("extract(hour from date '2001-02-16')", "0A000"), ("extract(year from time '10:00')", "0A000"),
        ("extract(foo from date '2001-02-16')", "22023"), ("extract(timezone from timestamp '2001-02-16')", "0A000"),
        ("date_trunc('dow', timestamp '2001-02-16')", "0A000"), ("date_trunc('x', time '10:00')", "42883"), ("mod(1.5::float8, 1)", "42883"),
        ("greatest(1, 'x'::text)", "42804"), ("greatest('{}'::json)", "42883"), ("asin(2)", "22003"), ("left('a', 'b')", "22P02"),
    ] {
        assert_eq!(code(&db, &format!("SELECT {e}")), want, "{e}");
    }
    // na kolumnach, w WHERE, GROUP BY i w indeksach (tylko funkcje IMMUTABLE, jak w PostgreSQL)
    db.execute("CREATE TABLE t (id INT PRIMARY KEY, name TEXT, at TIMESTAMP, atz TIMESTAMPTZ, price NUMERIC(8,2))", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, '  Ala ', '2024-01-15 10:00', '2024-01-15 10:00Z', 10.55), (2, 'bob', '2024-03-02 11:30', NULL, 3.10),
        (3, 'Cezary', '2024-03-20', '2024-03-20 00:00Z', NULL)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT extract(month from at) AS m, count(*), sum(floor(price)) FROM t GROUP BY m ORDER BY m"), "1|1|10; 3|2|3");
    assert_eq!(show(&db, "SELECT id FROM t WHERE upper(substring(trim(name), 1, 1)) IN ('A', 'C') ORDER BY 1"), "1; 3");
    assert_eq!(show(&db, "SELECT lpad(id::text, 3, '0'), coalesce(round(price), -1) FROM t ORDER BY 1"), "001|11; 002|3; 003|-1");
    db.execute("CREATE INDEX t_month ON t (date_trunc('month', at))", &[]).unwrap();
    db.execute("CREATE INDEX t_name ON t (lower(trim(name)))", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM t WHERE date_trunc('month', at) = '2024-03-01' ORDER BY 1"), "2; 3");
    assert_eq!(show(&db, "SELECT id FROM t WHERE lower(trim(name)) = 'ala'"), "1");
    assert!(show(&db, "EXPLAIN SELECT id FROM t WHERE lower(trim(name)) = 'ala'").contains("t_name"));
    for bad in ["CREATE INDEX x ON t (random())", "CREATE INDEX x ON t (concat(name, 'x'))", "CREATE INDEX x ON t (date_trunc('day', atz))",
        "CREATE INDEX x ON t (extract(year from atz))", "CREATE INDEX x ON t ((localtime))"] {
        assert_eq!(code(&db, bad), "42P17", "{bad}");
    }
    db.execute("CREATE INDEX t_year ON t (extract(year from at))", &[]).unwrap();
    // parametry i plan z pamięci: ten sam tekst, różne wartości
    for (s, k, want) in [("Thomas", 2, "homas"), ("ab", 1, "ab")] {
        let rows: Vec<_> = db.query("SELECT substring($1 from $2), left($1, $2)", &[s.into(), Value::Integer(k)]).unwrap().collect();
        assert_eq!(rows[0].as_ref().unwrap()[0], Value::Text(want.into()));
    }
    db.check_integrity().unwrap();
}

#[test]
fn select_for_update_takes_the_writer() {
    let db = TempDb::with(&[
        "CREATE TABLE acc (id INT PRIMARY KEY, owner TEXT, balance INT)",
        "CREATE TABLE note (id INT PRIMARY KEY, acc INT, body TEXT)",
        "INSERT INTO acc VALUES (1, 'ala', 100), (2, 'bob', 50)",
        "INSERT INTO note VALUES (1, 1, 'x')",
    ]);
    // składnia jak w PostgreSQL; wynik taki sam jak bez blokady
    for sql in [
        "SELECT * FROM acc WHERE id = 1 FOR UPDATE",
        "SELECT * FROM acc WHERE id = 1 FOR NO KEY UPDATE OF acc",
        "SELECT * FROM acc a WHERE id = 1 FOR SHARE OF a NOWAIT",
        "SELECT * FROM acc WHERE id = 1 FOR KEY SHARE SKIP LOCKED",
        "SELECT * FROM acc WHERE id >= 1 ORDER BY id LIMIT 1 FOR UPDATE",
        "SELECT * FROM acc WHERE id >= 1 ORDER BY id FOR UPDATE OFFSET 0 ROWS FETCH FIRST 1 ROWS ONLY",
        "SELECT a.* FROM acc a JOIN note n ON n.acc = a.id FOR UPDATE OF a FOR SHARE OF n",
        "SELECT a.* FROM acc a LEFT JOIN note n ON n.acc = a.id WHERE a.id = 1 FOR UPDATE OF a",
        "SELECT * FROM (SELECT * FROM acc WHERE id = 1 FOR UPDATE) s",
        "SELECT * FROM acc WHERE id IN (SELECT acc FROM note FOR UPDATE)",
    ] {
        assert_eq!(show(&db, sql), "1|ala|100", "{sql}");
    }
    assert_eq!(show(&db, "SELECT 1 FOR UPDATE"), "1");
    let info = db.describe("SELECT * FROM acc FOR UPDATE NOWAIT").unwrap();
    assert!(info.writes && info.lock().is_some_and(|l| l.nowait && l.clause == "FOR UPDATE"));
    let info = db.describe("EXPLAIN SELECT * FROM acc FOR UPDATE").unwrap();
    assert!(!info.writes && info.lock().is_none());

    // ograniczenia i komunikaty jak w PostgreSQL
    for (sql, want) in [
        ("SELECT DISTINCT owner FROM acc FOR UPDATE", "0A000"),
        ("SELECT owner FROM acc GROUP BY owner FOR UPDATE", "0A000"),
        ("SELECT count(*) FROM acc FOR UPDATE", "0A000"),
        ("SELECT 1 FROM acc HAVING true FOR SHARE", "0A000"),
        ("SELECT row_number() OVER () FROM acc FOR UPDATE", "0A000"),
        ("SELECT id FROM acc UNION SELECT id FROM note FOR UPDATE", "0A000"),
        ("SELECT * FROM acc FOR UPDATE OF note", "42P01"),
        ("SELECT * FROM acc a FOR UPDATE OF acc", "42P01"),
        ("SELECT * FROM acc FOR UPDATE OF public.acc", "42601"),
        ("SELECT * FROM generate_series(1, 2) g FOR UPDATE OF g", "0A000"),
        ("SELECT * FROM acc a LEFT JOIN note n ON n.acc = a.id FOR UPDATE", "0A000"),
        ("SELECT * FROM acc a LEFT JOIN note n ON n.acc = a.id FOR UPDATE OF n", "0A000"),
        ("SELECT * FROM acc FOR UPDATE WAIT", "42601"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    let e = sql_error(db.query("SELECT * FROM acc FOR NO KEY UPDATE OF nope", &[]).map(|_| 0));
    assert_eq!(e.message, "relation \"nope\" in FOR NO KEY UPDATE clause not found in FROM clause");
    let e = sql_error(db.query("WITH c AS (SELECT 1 AS x) SELECT * FROM c, c c2 FOR UPDATE OF c", &[]).map(|_| 0));
    assert_eq!(e.message, "FOR UPDATE cannot be applied to a WITH query");
    let e = sql_error(db.query("SELECT DISTINCT owner FROM acc FOR UPDATE", &[]).map(|_| 0));
    assert_eq!(e.message, "FOR UPDATE is not allowed with DISTINCT clause");

    // snapshot tylko do odczytu nie może blokować; EXPLAIN niczego nie blokuje
    let r = db.read();
    let e = sql_error(r.query("SELECT * FROM acc FOR SHARE", &[]).map(|_| 0));
    assert_eq!((e.code, e.message.as_str()), ("25006", "cannot execute SELECT FOR SHARE in a read-only transaction"));
    assert!(r.query("EXPLAIN SELECT * FROM acc FOR UPDATE", &[]).is_ok());
    drop(r);

    // blokadą jest pisarz: NOWAIT nie czeka, zwykłe FOR UPDATE czeka na koniec cudzej transakcji
    let tx = db.begin().unwrap();
    let start = std::time::Instant::now();
    assert_eq!(code(&db, "SELECT * FROM acc FOR UPDATE NOWAIT"), "55P03");
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
    drop(tx);
    let (ready, go) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut tx = db.begin().unwrap();
            let rows: Vec<_> = tx.query("SELECT balance FROM acc WHERE id = 1 FOR UPDATE", &[]).unwrap().collect();
            assert_eq!(rows[0].as_ref().unwrap()[0], Value::Integer(100));
            ready.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
            tx.execute("UPDATE acc SET balance = balance - 30 WHERE id = 1", &[]).unwrap();
            tx.commit().unwrap();
        });
        go.recv().unwrap();
        // czeka, aż tamta transakcja się skończy, i widzi jej wynik (brak „zgubionej aktualizacji”)
        assert_eq!(show(&db, "SELECT balance FROM acc WHERE id = 1 FOR UPDATE"), "70");
    });
    db.check_integrity().unwrap();
}

#[test]
fn real_and_char_like_postgres() {
    let mut db = TempDb::new();
    for (e, want) in [
        // real: najkrótszy zapis f32, wykładnik od 10^6 (jak float4out)
        ("0.1::real", "0.1"), ("1234567::real", "1.234567e+06"), ("123456::real", "123456"), ("1e-5::real", "1e-05"),
        ("3.4e38::real", "3.4e+38"), ("1e-40::real", "1e-40"), ("'NaN'::real", "NaN"), ("'-Infinity'::float4", "-Infinity"),
        ("16777217::real", "1.6777216e+07"), ("2.5::real::int", "2"), ("3.5::real::int", "4"),
        ("0.1::real = 0.1", "false"), ("0.1::real = 0.1::real", "true"), ("0.1::real = '0.1'", "true"),
        ("0.1::real::numeric", "0.1"), ("1.2345678::real::numeric", "1.23457"), ("0.1::real::float8", "0.10000000149011612"),
        ("1.5::real + 1.5::real", "3"), ("1::real / 3::real", "0.33333334"), ("1::real / 3", "0.3333333333333333"),
        ("-(1.5::real)", "-1.5"), ("abs(-1.5::real)", "1.5"), ("ceil(1.5::real)", "2"), ("round(2.5::real)", "2"),
        ("sqrt(4::real)", "2"), ("greatest(1::real, 2)", "2"), ("coalesce(NULL, 1.5::real)", "1.5"), ("to_jsonb(0.1::real)", "0.1"),
        ("CAST(1.5 AS float(24))", "1.5"), ("1.5::float(25)::text", "1.5"),
        // char(n): dopełnienie spacjami, porównanie i rzutowanie na text bez spacji na końcu
        ("'ab'::char(5) || '|'", "ab|"), ("concat('ab'::char(4), '|')", "ab  |"), ("'ab'::char(5)", "ab   "),
        ("length('ab'::char(5))", "2"), ("octet_length('ab'::char(5))", "5"), ("'ab'::char(5) = 'ab   '::char(3)", "true"),
        ("'ab'::char(5) = 'ab  '", "true"), ("'ab '::text = 'ab'::char(3)", "false"), ("'abcdef'::char(3)", "abc"),
        ("'a'::char(3) < 'a' || chr(1)", "true"), ("'ab'::char(5) LIKE 'ab'", "true"), ("upper('ab'::char(4)) || '|'", "AB|"),
        ("'x'::character", "x"), ("'xyz'::char", "x"), ("'ab '::bpchar || '|'", "ab|"), ("to_jsonb('a'::char(3))", "\"a  \""),
        ("'ab'::char(4)::varchar(10) || '|'", "ab|"),
    ] {
        assert_eq!(show(&db, &format!("SELECT {e}")), want, "{e}");
    }
    for (e, want) in [
        ("'1e39'::real", "22003"), ("1e300::float8::real", "22003"), ("1e-300::float8::real", "22003"), ("3e38::real * 10::real", "22003"),
        ("1::real / 0::real", "22012"), ("5::real % 2", "42883"), ("round(1.5::real, 1)", "42883"), ("'x'::real", "22P02"),
        ("''::char(0)", "22023"), ("'a'::char(10485761)", "22023"), ("* FROM generate_series(1::real, 2)", "42883"),
    ] {
        assert_eq!(code(&db, &format!("SELECT {e}")), want, "{e}");
    }
    let e = sql_error(db.query("SELECT '1e39'::real", &[]).map(|_| 0));
    assert_eq!(e.message, "\"1e39\" is out of range for type real");

    db.execute("CREATE TABLE t (id char(4) PRIMARY KEY, r real, c character, b bpchar, n text)", &[]).unwrap();
    db.execute("CREATE INDEX t_r ON t (r)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES ('ab', 1.5, 'x', 'y  ', 'ab'), ('cd  ', 0.1, NULL, NULL, 'zz'), ('e', 'NaN', 'z', 'w', 'e   ')", &[]).unwrap();
    db.execute("INSERT INTO t VALUES ($1, $2, 'q', NULL, NULL)", &[Value::Text("f".into()), Value::Real(-0.0)]).unwrap();
    for (sql, want) in [
        ("INSERT INTO t VALUES ('abcde', 1, 'x', 'y', NULL)", "23001"), // przekracza char(4): 22001 (niżej)
        ("INSERT INTO t VALUES ('ab  ', 1, 'x', 'y', NULL)", "23505"), // ten sam klucz co 'ab'
        ("INSERT INTO t VALUES ('g', 1e40, 'x', 'y', NULL)", "22003"),
        ("INSERT INTO t VALUES ('g', 1, 'xy', 'y', NULL)", "22001"),
    ] {
        let want = if want == "23001" { "22001" } else { want };
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    db.execute("INSERT INTO t VALUES ('abcd    ', 2, 'x', NULL, NULL)", &[]).unwrap(); // nadmiar to spacje: obcięty
    for _ in 0..2 {
        check(&db, &[
            ("SELECT id || '#', r, c, b || '#' FROM t ORDER BY id", "ab#|1.5|x|y#; abcd#|2|x|NULL; cd#|0.1|NULL|NULL; e#|NaN|z|w#; f#|-0|q|NULL"),
            ("SELECT id FROM t WHERE id = 'ab'", "ab  "),
            ("SELECT id FROM t WHERE id = 'ab  '", "ab  "),
            ("SELECT count(*) FROM t WHERE id > 'ab' AND id < 'cd'", "1"),
            // klucz real tylko ze stałej typu real: r > 0.1 (double) obejmuje 0.1::real, które jest większe od 0.1
            ("SELECT id FROM t WHERE r > 0.1 ORDER BY r", "cd  ; ab  ; abcd; e   "),
            ("SELECT id FROM t WHERE r >= 0.1::real AND r < 2 ORDER BY r", "cd  ; ab  "),
            ("SELECT id FROM t WHERE r = 0 ", "f   "),
            ("SELECT id FROM t WHERE r = 'NaN'", "e   "),
            ("SELECT t.id, u.n FROM t JOIN t u ON u.n = t.id ORDER BY 1", "ab  |ab"), // text = char: char bez spacji, text bez zmian
            ("SELECT sum(r), avg(r) FROM t WHERE r <> 'NaN'", "3.6|0.900000000372529"), // sum w real, avg w double
            ("SELECT min(id) || '#', max(c), count(DISTINCT c) FROM t", "ab#|z|3"),
            ("SELECT c, count(*) FROM t WHERE c IS NOT NULL GROUP BY c ORDER BY c", "q|1; x|2; z|1"),
        ]);
        // parametr ma typ text: char traci spacje, a tekst parametru zostaje bez zmian (jak texteq w PostgreSQL)
        for (param, n) in [("ab", 1), ("ab  ", 0)] {
            assert_eq!(db.query("SELECT id FROM t WHERE id = $1", &[param.into()]).unwrap().count(), n, "{param:?}");
        }
        db.check_integrity().unwrap();
        db.reopen();
    }
    let rows: Vec<_> = db.query("SELECT id, r FROM t WHERE id = 'ab'", &[]).unwrap().collect();
    let row = rows[0].as_ref().unwrap();
    assert_eq!((&row[0], &row[1]), (&Value::Char("ab  ".into()), &Value::Real(1.5)));
    check(&db, &[(
        "SELECT column_name, data_type, character_maximum_length, numeric_precision, udt_name FROM information_schema.columns \
         WHERE table_name = 't' ORDER BY ordinal_position",
        "id|character|4|NULL|bpchar; r|real|NULL|24|float4; c|character|1|NULL|bpchar; b|character|NULL|NULL|bpchar; n|text|NULL|NULL|text",
    )]);
    // zmiana typu kolumny przepisuje tabelę: real → double, char → varchar (bez spacji)
    db.execute("ALTER TABLE t ALTER COLUMN r TYPE double precision, ALTER COLUMN c TYPE varchar(3)", &[]).unwrap();
    check(&db, &[("SELECT r, c || '#' FROM t WHERE id = 'cd'", "0.10000000149011612|NULL")]);
    db.execute("ALTER TABLE t ALTER COLUMN id TYPE char(6)", &[]).unwrap();
    check(&db, &[("SELECT id || '#', id FROM t WHERE id = 'ab'", "ab#|ab    ")]);
    db.check_integrity().unwrap();
}

#[test]
fn real_and_char_format_11_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format11.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    check(&db, &[
        // -0.0 w VALUES to numeric (bez ujemnego zera), więc w pliku jest 0 – jak w PostgreSQL
        ("SELECT r, c || '#', c, b || '#', f FROM m ORDER BY r",
         "-Infinity|a#|a   |x#|1.5; 0|żó#|żó  |NULL|NULL; 0.1|abcd#|abcd|y#|3; NaN|#|    |#|0.25"),
        ("SELECT r FROM m WHERE c = 'żó'", "0"),
        ("SELECT code || '#', w, note FROM k ORDER BY code", "a#|1.25|x; ab#|2.5|NULL; ą#|-3|y"),
        ("SELECT code FROM k WHERE w = 2.5::real", "ab "),
        ("SELECT data_type FROM information_schema.columns WHERE table_name = 'm' AND column_name = 'f'", "real"),
    ]);
    assert!(show(&db, "EXPLAIN SELECT r FROM m WHERE c = 'żó'").contains("m_c"));
    db.execute("INSERT INTO k VALUES ('b', 9, 'z')", &[]).unwrap();
    assert_eq!(code(&db, "INSERT INTO k VALUES ('c', 9, 'z')"), "23505");
    db.check_integrity().unwrap();
}

#[test]
fn interval_format_12_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format12.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    check(&db, &[
        ("SELECT id, d, h, s FROM iv ORDER BY id",
         "1|1 year 2 mons 3 days 04:05:06.789|25:00:00|1 day 00:00:01.235; 2|-1 mons +2 days -00:00:01|NULL|-7 days; \
          3|00:00:00|-03:00:00|NULL; 4|30 days|01:00:00|24:00:00"),
        ("SELECT id FROM iv WHERE d = interval '1 mon' ORDER BY id", "4"),
        ("SELECT iv, n FROM k ORDER BY iv", "-02:00:00|2; 1 day|1; 1 mon|3; 1 year|4"),
        ("SELECT n FROM k WHERE iv = '720 hours'", "3"),
    ]);
    assert!(show(&db, "EXPLAIN SELECT id FROM iv WHERE d = interval '1 mon'").contains("iv_d"));
    assert_eq!(code(&db, "INSERT INTO k VALUES ('24 hours', 9)"), "23505");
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
    // CASCADE zabiera wartości domyślne (także SERIAL), ale nie kolumnę IDENTITY
    db.execute("CREATE SEQUENCE s", &[]).unwrap();
    db.execute("CREATE TABLE c (id SERIAL PRIMARY KEY, n BIGINT DEFAULT nextval('s'), m INT DEFAULT 5)", &[]).unwrap();
    for (sql, want) in [
        ("DROP SEQUENCE c_id_seq", "2BP01"), ("DROP SEQUENCE s RESTRICT", "2BP01"), ("DROP SEQUENCE a_id_seq CASCADE", "2BP01"),
        ("INSERT INTO c VALUES (DEFAULT, DEFAULT)", "ok"), ("DROP SEQUENCE s, c_id_seq CASCADE", "ok"),
        ("INSERT INTO c (n) VALUES (1)", "23502"), ("INSERT INTO c (id) VALUES (7)", "ok"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    assert_eq!(show(&db, "SELECT * FROM c"), "1|1|5; 7|NULL|5");
    db.reopen();
    assert_eq!(show(&db, "INSERT INTO c (id) VALUES (8) RETURNING *"), "8|NULL|5");
    db.check_integrity().unwrap();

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
    assert_eq!((s.entries, s.free_pages + 2), (2, s.total_pages)); // zostały dwa liczniki katalogu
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

#[test]
fn alter_table() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name VARCHAR(5) UNIQUE, n INT CHECK (n > 0 AND t.n < 100))",
        "INSERT INTO t (name, n) VALUES ('a', 1), ('b', 2), ('c', NULL)",
        "ALTER TABLE t ADD COLUMN note TEXT", // bez przepisywania wierszy
        "INSERT INTO t (name, note) VALUES ('d', 'x')",
        "ALTER TABLE t ADD code INT NOT NULL DEFAULT 7, ADD COLUMN IF NOT EXISTS note INT",
        "ALTER TABLE t ADD seq BIGSERIAL",
    ]);
    db.reopen();
    assert_eq!(show(&db, "SELECT * FROM t"), "1|a|1|NULL|7|1; 2|b|2|NULL|7|2; 3|c|NULL|NULL|7|3; 4|d|NULL|x|7|4");
    db.check_integrity().unwrap();
    for (sql, want) in [
        ("ALTER TABLE t ADD note INT", "42701"), ("ALTER TABLE t ADD y INT NOT NULL", "23502"), ("ALTER TABLE nope ADD y INT", "42P01"),
        ("ALTER TABLE IF EXISTS nope ADD y INT", "ok"), ("ALTER TABLE t DROP nope", "42703"), ("ALTER TABLE t DROP COLUMN IF EXISTS nope", "ok"),
        ("ALTER TABLE t ALTER n SET NOT NULL", "23502"), ("ALTER TABLE t ALTER id DROP NOT NULL", "42P16"), ("ALTER TABLE t ADD PRIMARY KEY (n)", "42P16"),
        ("ALTER TABLE t ADD UNIQUE (code)", "23505"), ("ALTER TABLE t ADD CHECK (id < 3)", "23514"), ("ALTER TABLE t ADD CONSTRAINT t_n_check CHECK (id > 0)", "42710"),
        ("ALTER TABLE t DROP CONSTRAINT nope", "42704"), ("ALTER TABLE t ALTER name TYPE INT", "42804"), ("ALTER TABLE t ALTER name TYPE INT USING name::int", "22P02"),
        ("ALTER TABLE t ALTER id SET DEFAULT 1", "42601"), ("ALTER TABLE t ALTER n SET DEFAULT 'x'", "22P02"), ("ALTER TABLE t RENAME name TO note", "42701"),
        ("ALTER TABLE t RENAME TO t_pkey", "42P07"), ("ALTER TABLE t ALTER id TYPE TEXT", "22023"), ("ALTER TABLE t ADD COLUMN CHECK (n > 1)", "42601"),
        // poprawne zmiany
        ("ALTER TABLE t ALTER name TYPE VARCHAR(10)", "ok"), ("INSERT INTO t (name) VALUES ('1234567')", "ok"), ("ALTER TABLE t ALTER name TYPE VARCHAR(3)", "22001"),
        ("ALTER TABLE t ALTER n TYPE NUMERIC(5,1) USING n * 1.5, ALTER n SET DEFAULT 9", "ok"), ("ALTER TABLE t ALTER id TYPE BIGINT", "ok"),
        ("ALTER TABLE t RENAME COLUMN n TO \"Order\"", "ok"), ("INSERT INTO t (\"Order\") VALUES (-1)", "23514"), ("ALTER TABLE t RENAME TO u", "ok"),
        ("SELECT * FROM t", "42P01"), ("INSERT INTO u (\"Order\") VALUES (100)", "23514"), ("ALTER TABLE u RENAME CONSTRAINT u_x TO y", "42704"),
        ("ALTER TABLE u RENAME CONSTRAINT t_name_key TO un", "ok"), ("DROP INDEX un", "2BP01"), ("ALTER TABLE u DROP CONSTRAINT un", "ok"), ("DROP INDEX un", "42704"),
        ("ALTER TABLE u DROP note, DROP COLUMN seq", "ok"), ("SELECT nextval('t_seq_seq')", "42P01"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
        db.check_integrity().unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.reopen();
    assert_eq!(show(&db, "INSERT INTO u DEFAULT VALUES RETURNING *"), "6|NULL|9.0|7"); // numery z nieudanych INSERT-ów nie przetrwały otwarcia
    assert_eq!(show(&db, "SELECT name, \"Order\" FROM u WHERE id < 4"), "a|1.5; b|3.0; c|NULL");
    // klucz główny: zdjęcie, dodanie na innej kolumnie, usunięcie kolumny klucza
    db.execute("ALTER TABLE u DROP CONSTRAINT t_pkey", &[]).unwrap();
    db.execute("INSERT INTO u (name) VALUES ('z')", &[]).unwrap();
    db.execute("UPDATE u SET name = 'n' || id WHERE name IS NULL", &[]).unwrap();
    db.execute("ALTER TABLE u ADD CONSTRAINT pk PRIMARY KEY (name)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT name FROM u"), "1234567; a; b; c; d; n6; z");
    db.execute("ALTER TABLE u DROP COLUMN name", &[]).unwrap();
    assert_eq!(show(&db, "SELECT count(*), max(id) FROM u"), "7|7");
    db.check_integrity().unwrap();
    // rollback cofa także zmiany schematu
    let mut tx = db.begin().unwrap();
    tx.execute("ALTER TABLE u DROP COLUMN id", &[]).unwrap();
    tx.execute("ALTER TABLE u RENAME TO w", &[]).unwrap();
    tx.rollback();
    assert_eq!(show(&db, "SELECT max(id) FROM u"), "7");

    db.execute("CREATE SEQUENCE s", &[]).unwrap();
    assert_eq!(show(&db, "SELECT nextval('s')"), "1");
    db.execute("ALTER SEQUENCE s INCREMENT BY 50", &[]).unwrap();
    assert_eq!(show(&db, "SELECT nextval('s')"), "51");
    let mut tx = db.begin().unwrap();
    tx.execute("ALTER SEQUENCE s RESTART WITH 7", &[]).unwrap();
    tx.rollback();
    assert_eq!(show(&db, "SELECT nextval('s')"), "101");
    db.execute("ALTER SEQUENCE s RESTART", &[]).unwrap();
    assert_eq!(show(&db, "SELECT nextval('s')"), "1");
    db.execute("DROP TABLE u", &[]).unwrap();
    db.execute("DROP SEQUENCE s", &[]).unwrap();
    let s = db.check_integrity().unwrap();
    assert_eq!((s.entries, s.free_pages + 2), (2, s.total_pages)); // zostały dwa liczniki katalogu
}

/// Zmiana typu dużej tabeli z indeksami i długimi wartościami przy małym cache.
#[test]
fn alter_rebuilds_large_table() {
    let db = TempDb::with(&["CREATE TABLE t (id INT PRIMARY KEY, n INT UNIQUE, v TEXT)", "CREATE INDEX ON t (v)"]);
    let mut tx = db.begin().unwrap();
    for i in 0..3000 {
        tx.execute("INSERT INTO t VALUES ($1, $2, $3)", &[i.into(), (i * 7919 % 3001).into(), format!("v{}", i % 10).into()]).unwrap();
    }
    tx.commit().unwrap();
    let old = db.read();
    db.execute("ALTER TABLE t ALTER n TYPE TEXT USING 'k' || n, ADD big TEXT DEFAULT 'abc', DROP id", &[]).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(show(&db, "SELECT count(*), count(DISTINCT n), min(big) FROM t"), "3000|3000|abc");
    assert_eq!(show(&db, "SELECT count(*) FROM t WHERE v = 'v3'"), "300");
    // czytelnik sprzed zmiany dalej widzi starą tabelę
    let r = old.query("SELECT id, n FROM t WHERE id = 1", &[]).unwrap().next().unwrap().unwrap();
    assert_eq!(r.values(), [Value::Integer(1), Value::Integer(7919 % 3001)]);
}

#[test]
fn foreign_keys() {
    let mut db = TempDb::with(&[
        "CREATE TABLE p (id BIGINT PRIMARY KEY, a INT, b TEXT, UNIQUE (a, b))",
        "INSERT INTO p VALUES (1, 1, 'x'), (2, 2, 'y'), (3, 3, 'z'), (4, 4, 'q')",
        "CREATE TABLE c (id INT PRIMARY KEY, p INT DEFAULT 4 REFERENCES p, b TEXT, a INT, FOREIGN KEY (b, a) REFERENCES p (b, a) ON UPDATE CASCADE ON DELETE SET NULL)",
    ]);
    let e = sql_error(db.execute("INSERT INTO c VALUES (1, 9)", &[]));
    assert_eq!((e.code, e.message.as_str()), ("23503", "insert or update on table \"c\" violates foreign key constraint \"c_p_fkey\""));
    assert_eq!(e.detail.as_deref(), Some("Key (p)=(9) is not present in table \"p\"."));
    db.execute("INSERT INTO c VALUES (1, 1, NULL, 1), (2, NULL, 'y', 2), (3, NULL, 'nope', NULL)", &[]).unwrap(); // NULL wyłącza sprawdzanie
    db.reopen();
    let e = sql_error(db.execute("DELETE FROM p", &[]));
    assert_eq!((e.code, e.message.as_str()), ("23503", "update or delete on table \"p\" violates foreign key constraint \"c_p_fkey\" on table \"c\""));
    assert_eq!(e.detail.as_deref(), Some("Key (id)=(1) is still referenced from table \"c\"."));
    db.execute("UPDATE p SET a = a * 10, b = b || '!' WHERE id = 2", &[]).unwrap();
    assert_eq!(show(&db, "SELECT a, b FROM c WHERE id = 2"), "20|y!");
    db.execute("DELETE FROM p WHERE id = 2", &[]).unwrap();
    assert_eq!(show(&db, "SELECT * FROM c"), "1|1|NULL|1; 2|NULL|NULL|NULL; 3|NULL|nope|NULL");
    db.check_integrity().unwrap();

    for (sql, want) in [
        ("UPDATE p SET id = id + 10", "23503"), ("UPDATE p SET id = 5 - id WHERE id IN (1, 4)", "ok"), // klucz 1 nadal istnieje
        ("UPDATE c SET p = 77", "23503"), ("DROP TABLE p", "2BP01"), ("ALTER TABLE p DROP COLUMN id", "2BP01"), ("ALTER TABLE p DROP CONSTRAINT p_pkey", "2BP01"),
        ("CREATE TABLE x (a INT REFERENCES nope)", "42P01"), ("CREATE TABLE x (a INT REFERENCES p (a))", "42830"), ("CREATE TABLE x (a TEXT REFERENCES p)", "42804"),
        ("CREATE TABLE x (a NUMERIC REFERENCES p)", "0A000"), ("CREATE TABLE x (a INT REFERENCES p (a, b))", "42830"), ("CREATE TABLE x (a INT REFERENCES p (zz))", "42703"),
        ("ALTER TABLE c ADD FOREIGN KEY (id) REFERENCES p", "23503"),
        ("CREATE UNIQUE INDEX pu ON p (b)", "ok"), ("CREATE TABLE x (b TEXT REFERENCES p (b))", "ok"), ("DROP INDEX pu", "2BP01"), ("DROP TABLE x", "ok"), ("DROP INDEX pu", "ok"),
        ("ALTER TABLE p ALTER id TYPE INT", "ok"), ("ALTER TABLE p ALTER id TYPE TEXT", "0A000"),
        ("ALTER TABLE p RENAME id TO pid", "ok"), ("ALTER TABLE p RENAME TO parent", "ok"), ("INSERT INTO c VALUES (9, 99)", "23503"), ("INSERT INTO c VALUES (9, 3)", "ok"),
        ("ALTER TABLE c DROP CONSTRAINT c_p_fkey", "ok"), ("INSERT INTO c VALUES (10, 99)", "ok"), ("DROP TABLE parent", "2BP01"), ("DROP TABLE parent CASCADE", "ok"),
        ("INSERT INTO c VALUES (11, 99, 'a', 1)", "ok"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
        db.check_integrity().unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    // drzewo wskazujące samo na siebie, RESTRICT i SET DEFAULT
    let db = TempDb::with(&[
        "CREATE TABLE tree (id INT PRIMARY KEY, up INT REFERENCES tree ON DELETE CASCADE ON UPDATE CASCADE)",
        "INSERT INTO tree VALUES (3, 2), (2, 1), (1, NULL), (4, 4), (5, 4)", // rodzic może być dalej w tej samej instrukcji
        "CREATE TABLE r (t INT REFERENCES tree ON DELETE RESTRICT)",
        "CREATE TABLE d (t INT DEFAULT 5 REFERENCES tree ON DELETE SET DEFAULT)",
        "INSERT INTO r VALUES (3)",
        "INSERT INTO d VALUES (4), (1)",
    ]);
    assert_eq!(code(&db, "DELETE FROM tree WHERE id = 1"), "23503"); // kaskada dochodzi do 3, a tam RESTRICT
    db.execute("DELETE FROM r", &[]).unwrap();
    db.execute("UPDATE tree SET id = id + 100 WHERE id < 3", &[]).unwrap_err(); // d: ON UPDATE NO ACTION
    assert_eq!(db.execute("DELETE FROM tree WHERE id = 1", &[]).unwrap(), 1);
    assert_eq!(show(&db, "SELECT * FROM tree"), "4|4; 5|4");
    assert_eq!(show(&db, "SELECT t FROM d ORDER BY t"), "4; 5");
    assert_eq!(code(&db, "DELETE FROM tree WHERE id = 4"), "23503"); // domyślna 5 też znika
    assert_eq!(code(&db, "DELETE FROM tree WHERE id = 5"), "23503"); // domyślna = właśnie usuwana
    db.execute("DELETE FROM d", &[]).unwrap();
    db.execute("UPDATE tree SET id = id + 1", &[]).unwrap();
    assert_eq!(show(&db, "SELECT * FROM tree"), "5|5; 6|5");
    assert_eq!(db.execute("DELETE FROM tree", &[]).unwrap(), 2);
    db.execute("DROP TABLE tree, r, d", &[]).unwrap();
    db.check_integrity().unwrap();
}

/// Losowe zmiany rodziców i dzieci (kaskada, SET NULL, NO ACTION) porównywane z modelem.
#[test]
fn random_foreign_keys_match_model() {
    let mut db = TempDb::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c0 (id INT PRIMARY KEY, p INT REFERENCES p ON DELETE CASCADE ON UPDATE CASCADE)",
        "CREATE TABLE c1 (id INT PRIMARY KEY, p INT REFERENCES p ON DELETE SET NULL ON UPDATE SET NULL)",
        "CREATE TABLE c2 (id INT PRIMARY KEY, p INT REFERENCES p)",
        "CREATE INDEX ON c0 (p)",
    ]);
    let mut parents = std::collections::BTreeSet::new();
    let mut kids: [BTreeMap<i32, Option<i32>>; 3] = Default::default();
    let mut rng = Rng(0xF00D);
    for step in 0..4000 {
        let (id, p) = (rng.below(300) as i32, rng.below(60) as i32);
        let k = if rng.below(8) == 0 { 2 } else { rng.below(2) as usize };
        match rng.below(10) {
            0..3 => assert_eq!(db.execute("INSERT INTO p VALUES ($1)", &[p.into()]).is_ok(), parents.insert(p)),
            3..7 => {
                let ok = parents.contains(&p) && !kids[k].contains_key(&id);
                assert_eq!(db.execute(&format!("INSERT INTO c{k} VALUES ($1, $2)"), &[id.into(), p.into()]).is_ok(), ok);
                if ok {
                    kids[k].insert(id, Some(p));
                }
            }
            7 => {
                let n = db.execute(&format!("DELETE FROM c{k} WHERE id BETWEEN $1 AND $1 + 5"), &[id.into()]).unwrap();
                let before = kids[k].len();
                kids[k].retain(|i, _| !(id..=id + 5).contains(i));
                assert_eq!(n as usize, before - kids[k].len());
            }
            8 => {
                let hit = |x: &i32| (p..p + 3).contains(x);
                let ok = !kids[2].values().flatten().any(hit);
                assert_eq!(db.execute("DELETE FROM p WHERE id >= $1 AND id < $1 + 3", &[p.into()]).is_ok(), ok);
                if ok {
                    parents.retain(|x| !hit(x));
                    kids[0].retain(|_, x| !x.as_ref().is_some_and(hit));
                    kids[1].values_mut().filter(|x| x.as_ref().is_some_and(hit)).for_each(|x| *x = None);
                }
            }
            _ if rng.below(20) == 0 => db.reopen(),
            _ => {
                let to = p + 1 + rng.below(9) as i32;
                let ok = parents.contains(&p) && !parents.contains(&to) && !kids[2].values().any(|x| *x == Some(p));
                let r = db.execute("UPDATE p SET id = $2 WHERE id = $1", &[p.into(), to.into()]);
                assert_eq!(r.unwrap_or(0) == 1, ok);
                if ok {
                    parents.remove(&p);
                    parents.insert(to);
                    kids[0].values_mut().filter(|x| **x == Some(p)).for_each(|x| *x = Some(to));
                    kids[1].values_mut().filter(|x| **x == Some(p)).for_each(|x| *x = None);
                }
            }
        }
        if step % 100 == 99 {
            db.check_integrity().unwrap();
            for (k, kids) in kids.iter().enumerate() {
                let want: Vec<String> = kids.iter().map(|(i, p)| format!("{i}|{}", p.map_or("NULL".into(), |p| p.to_string()))).collect();
                assert_eq!(show(&db, &format!("SELECT * FROM c{k}")), want.join("; "), "step {step}");
            }
        }
    }
    assert!(kids.iter().all(|k| k.len() > 5));
}

#[test]
fn information_schema() {
    let db = TempDb::with(&[
        "CREATE SEQUENCE s START 10 INCREMENT 50",
        "CREATE TABLE p (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name VARCHAR(20) NOT NULL DEFAULT 'x' UNIQUE, price NUMERIC(8,2) CHECK (price > 0))",
        "CREATE TABLE c (n SERIAL, at TIMESTAMP(3), p BIGINT, CONSTRAINT fk FOREIGN KEY (p) REFERENCES p ON DELETE CASCADE)",
    ]);
    for (sql, want) in [
        ("SELECT table_name, table_type FROM information_schema.tables WHERE table_schema = current_schema() ORDER BY 1", "c|BASE TABLE; p|BASE TABLE"),
        ("SELECT column_name, ordinal_position, column_default, is_nullable, data_type, udt_name FROM information_schema.columns c WHERE c.table_name = 'p' ORDER BY ordinal_position",
            "id|1|NULL|NO|bigint|int8; name|2|'x'|NO|character varying|varchar; price|3|NULL|YES|numeric|numeric"),
        ("SELECT character_maximum_length, numeric_precision, numeric_scale, is_identity, identity_generation, identity_start FROM information_schema.columns WHERE table_name = 'p'",
            "NULL|64|0|YES|BY DEFAULT|1; 20|NULL|NULL|NO|NULL|NULL; NULL|8|2|NO|NULL|NULL"),
        ("SELECT column_default, datetime_precision FROM information_schema.columns WHERE table_name = 'c'", "nextval('c_n_seq'::regclass)|NULL; NULL|3; NULL|NULL"),
        ("SELECT table_name, constraint_name, constraint_type FROM information_schema.table_constraints",
            "c|fk|FOREIGN KEY; p|p_pkey|PRIMARY KEY; p|p_name_key|UNIQUE; p|p_price_check|CHECK"),
        ("SELECT constraint_name, column_name, ordinal_position, position_in_unique_constraint FROM information_schema.key_column_usage", "fk|p|1|1; p_pkey|id|1|NULL; p_name_key|name|1|NULL"),
        ("SELECT table_name, column_name FROM information_schema.constraint_column_usage WHERE constraint_name = 'fk'", "p|id"),
        ("SELECT constraint_name, unique_constraint_name, update_rule, delete_rule FROM information_schema.referential_constraints", "fk|p_pkey|NO ACTION|CASCADE"),
        ("SELECT constraint_name, check_clause FROM information_schema.check_constraints", "p_price_check|(price > 0)"),
        ("SELECT sequence_name, start_value, increment FROM information_schema.sequences", "c_n_seq|1|1; s|10|50"),
        ("SELECT count(*) FROM information_schema.schemata", "2"), ("SELECT current_schema, current_database()", "public|jadeite"),
        ("SELECT information_schema.tables.table_name FROM information_schema.tables LIMIT 1", "c"),
    ] {
        assert_eq!(show(&db, sql), want, "{sql}");
    }
    for (sql, want) in [
        ("SELECT * FROM information_schema.nope", "42P01"), ("DELETE FROM information_schema.tables", "42501"), ("SELECT * FROM tables", "42P01"),
        ("SELECT nope FROM information_schema.tables", "42703"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    // widok należy do transakcji: widać własne zmiany, snapshot widzi stare
    let old = db.read();
    let mut tx = db.begin().unwrap();
    tx.execute("DROP TABLE c", &[]).unwrap();
    let count = |r: jadeite::Rows| r.count();
    assert_eq!(count(tx.query("SELECT 1 FROM information_schema.tables WHERE table_schema = 'public'", &[]).unwrap()), 1);
    tx.commit().unwrap();
    assert_eq!(count(old.query("SELECT 1 FROM information_schema.tables WHERE table_schema = 'public'", &[]).unwrap()), 2);
}

/// Plik zapisany przez prawdziwą wersję z formatem 5 (faza 5b).
#[test]
fn format_5_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format5.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    assert_eq!(show(&db, "SELECT * FROM t"), "1|a|1.50|2024-02-29; 2|b|NULL|NULL");
    assert_eq!(show(&db, "SELECT nextval('s')"), "6");
    db.execute("CREATE TABLE c (t INT REFERENCES t ON DELETE CASCADE, code TEXT REFERENCES t (code))", &[]).unwrap();
    db.execute("ALTER TABLE t ADD COLUMN extra TEXT", &[]).unwrap();
    db.execute("INSERT INTO c VALUES (2, 'a')", &[]).unwrap();
    db.reopen();
    assert_eq!(code(&db, "DELETE FROM t WHERE id = 1"), "23503");
    db.execute("DELETE FROM t WHERE d IS NULL", &[]).unwrap();
    assert_eq!(show(&db, "INSERT INTO t (n) VALUES (2) RETURNING *"), "3|NULL|2.00|NULL|NULL");
    assert_eq!(show(&db, "SELECT count(*) FROM c"), "0");
    db.check_integrity().unwrap();
}

/// Plik zapisany przez prawdziwą wersję z formatem 6 (fazy 5c–6).
#[test]
fn format_6_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format6.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    assert_eq!(show(&db, "SELECT * FROM p JOIN c ON c.p = p.id"), "1|a|NULL|10|1; 2|b|NULL|20|2");
    db.execute("DELETE FROM p WHERE id = 1", &[]).unwrap();
    db.execute("CREATE INDEX ON p (v)", &[]).unwrap();
    db.reopen();
    assert_eq!(show(&db, "SELECT id FROM c"), "20");
    assert_eq!(db.get(b"k").unwrap(), Some(b"v".to_vec()));
    db.check_integrity().unwrap();
}

/// Zaszyfrowany plik w formacie 7: układ i algorytmy nie mogą się zmienić niepostrzeżenie.
#[test]
fn encrypted_format_7_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format7-encrypted.jdt")).unwrap();
    let opened = Db::open_with(&db.path, Options::new().password("zażółć")).unwrap();
    assert_eq!(show(&opened, "SELECT * FROM t"), "1|a; 2|NULL");
    opened.check_integrity().unwrap();
}

/// Plik w formacie 8 ze skompresowanymi wartościami: w liściu (id 1), w łańcuchu (id 2)
/// i nieskompresowanym łańcuchem obok (klucz `noise`).
#[test]
fn compressed_format_8_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format8.jdt")).unwrap();
    db.reopen();
    let stats = db.check_integrity().unwrap();
    assert_eq!((stats.entries, stats.overflow_pages), (8, 10));
    let big: String = (0..5000).map(|i| format!("{i};")).collect();
    let rows = db.query("SELECT doc FROM t ORDER BY id", &[]).unwrap();
    let docs: Vec<Value> = rows.map(|r| r.unwrap()[0].clone()).collect();
    assert_eq!(docs, [Value::Text("ab".repeat(1500)), Value::Text(big), Value::Text("x".into())]);
    let mut x = 1u64;
    let noise: Vec<u8> = (0..20_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    assert_eq!(db.get(b"noise").unwrap(), Some(noise));
    assert_eq!(db.get(b"k").unwrap(), Some(b"v".to_vec()));
}

#[test]
fn json_format_9_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format9.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    let big: String = format!("[{}]", (0..800).map(|i| format!("{{\"n\": {i}, \"name\": \"item\"}}")).collect::<Vec<_>>().join(", "));
    check(&db, &[
        ("SELECT j, t FROM d ORDER BY id", r#"{"a": [1, 2.50, null], "b": {"c": "ż"}}|{"z": 1,  "z": 2}; "x"|[]; NULL|NULL"#),
        ("SELECT id FROM d WHERE j = '\"x\"'", "2"),
        ("SELECT n FROM k ORDER BY doc", "3; 2; 1"),
        ("SELECT n FROM k WHERE doc = '1'", "3"),
        ("SELECT jsonb_array_length(j), j->799->>'n' FROM big", "800|799"),
    ]);
    let t = show(&db, "SELECT t FROM big");
    assert_eq!(t, big);
    assert_eq!(show(&db, "SELECT j FROM big"), big);
}

#[test]
fn expression_index_format_10_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format10.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    check(&db, &[
        ("SELECT id FROM u WHERE lower(email) = 'user3@x.org' AND deleted_at IS NULL", "301"),
        ("SELECT count(*) FROM u WHERE n * 2 = 4", "30"),
        ("SELECT count(*) FROM d WHERE doc->>'kind' = 'k2' AND doc ? 'kind'", "10"),
    ]);
    assert!(show(&db, "EXPLAIN SELECT id FROM u WHERE lower(email) = 'a' AND deleted_at IS NULL").contains("u_email_ci"));
    assert!(show(&db, "EXPLAIN SELECT id FROM u WHERE n * 2 = 4").contains("u_calc"));
    assert!(show(&db, "EXPLAIN SELECT id FROM d WHERE doc->>'kind' = 'k2' AND doc ? 'kind'").contains("d_kind"));
    assert_eq!(code(&db, "INSERT INTO u VALUES (302, 'USER4@x.org', 0, NULL)"), "23505");
    db.execute("INSERT INTO u VALUES (302, 'USER6@x.org', 0, NULL)", &[]).unwrap();
    db.check_integrity().unwrap();
}

/// Starszy plik dostaje numer bieżącego formatu (od 8) w tej samej transakcji, w której pojawia się
/// pierwsza skompresowana wartość (starsza wersja programu nie otworzy go wtedy omyłkowo).
#[test]
fn older_file_is_upgraded_by_first_compressed_value() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format6.jdt")).unwrap();
    let version = |p: &std::path::Path| {
        let bytes = std::fs::read(p).unwrap();
        u32::from_le_bytes(bytes[16..20].try_into().unwrap())
    };
    assert_eq!(version(&db.path), 6);
    db.reopen();
    db.execute("INSERT INTO p VALUES (3, $1)", &[Value::Text("abc".repeat(1000))]).unwrap();
    db.db = None;
    assert_eq!(version(&db.path), 32);
    db.reopen();
    assert_eq!(show(&db, "SELECT length(v) FROM p WHERE id = 3"), "3000");
    db.check_integrity().unwrap();
}

fn check(db: &Db, cases: &[(&str, &str)]) {
    for (sql, want) in cases {
        assert_eq!(show(db, sql), *want, "{sql}");
    }
}

#[test]
fn joins() {
    let db = TempDb::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, k INT, s TEXT)",
        "CREATE TABLE b (id BIGINT PRIMARY KEY, k NUMERIC, a_id INT)",
        "CREATE TABLE d (k FLOAT8, day DATE)",
        "CREATE INDEX ON b (a_id)",
        "INSERT INTO a VALUES (1, 10, 'x'), (2, 20, 'y'), (3, NULL, 'z')",
        "INSERT INTO b VALUES (1, 10.0, 1), (2, 10, 2), (4, 40, NULL), (5, NULL, 1)",
        "INSERT INTO d VALUES (10, '2024-01-01'), ('-0', '2024-01-02')",
    ]);
    check(&db, &[
        // przez klucz główny, indeks, tablicę skrótów (różne typy liczb) i bez równości
        ("SELECT a.id, b.id FROM a JOIN b ON b.id = a.id ORDER BY 1", "1|1; 2|2"),
        ("SELECT a.id, b.id FROM a LEFT JOIN b ON b.a_id = a.id ORDER BY 1, 2", "1|1; 1|5; 2|2; 3|NULL"),
        ("SELECT a.id, b.id FROM a JOIN b ON a.k = b.k ORDER BY 2", "1|1; 1|2"),
        ("SELECT b.id, d.day FROM b JOIN d USING (k) ORDER BY 1", "1|2024-01-01; 2|2024-01-01"),
        ("SELECT d.k FROM (SELECT 0 AS z) o JOIN d ON d.k = o.z", "-0"),
        ("SELECT d.k FROM d JOIN (SELECT '2024-01-01 00:00'::timestamp AS t) o ON d.day = o.t", "10"),
        ("SELECT a.id, b.id FROM a JOIN b ON a.id > b.id ORDER BY 1, 2", "2|1; 3|1; 3|2"),
        ("SELECT count(*) FROM a, b CROSS JOIN d", "24"),
        ("SELECT id FROM b WHERE a_id IN (1, 2) ORDER BY id", "1; 2; 5"), // indeks daje 1, 5, 2
        // NULL nie pasuje do NULL; strony bez pary
        ("SELECT a.id, b.id FROM a RIGHT JOIN b ON a.k = b.k ORDER BY 2", "1|1; 1|2; NULL|4; NULL|5"),
        ("SELECT a.id, b.id FROM a FULL JOIN b ON a.k = b.k ORDER BY 1, 2", "1|1; 1|2; 2|NULL; 3|NULL; NULL|4; NULL|5"),
        ("SELECT a.id, b.id FROM a FULL OUTER JOIN b ON false WHERE a.id IS NULL ORDER BY 2", "NULL|1; NULL|2; NULL|4; NULL|5"),
        // warunek w ON to nie to samo, co w WHERE
        ("SELECT a.id, b.id FROM a LEFT JOIN b ON b.id = a.id AND a.id = 1 ORDER BY 1", "1|1; 2|NULL; 3|NULL"),
        ("SELECT a.id, b.id FROM a LEFT JOIN b ON b.id = a.id AND b.k = 10 AND b.a_id = 2 ORDER BY 1", "1|NULL; 2|2; 3|NULL"),
        ("SELECT a.id, b.id FROM a LEFT JOIN b ON b.id = a.id WHERE b.id IS NULL", "3|NULL"),
        ("SELECT a.id FROM a LEFT JOIN b ON b.id = a.id WHERE b.id = 2 AND a.s = 'y'", "2"),
        // USING: jedna kolumna, na początku
        ("SELECT * FROM a JOIN b USING (id) ORDER BY id", "1|10|x|10.0|1; 2|20|y|10|2"),
        ("SELECT * FROM a FULL JOIN b USING (id) WHERE id > 2 ORDER BY id", "3|NULL|z|NULL|NULL; 4|NULL|NULL|40|NULL; 5|NULL|NULL|NULL|1"),
        ("SELECT id, a.id, b.id FROM a RIGHT JOIN b USING (id) ORDER BY 1 DESC LIMIT 2", "5|NULL|5; 4|NULL|4"),
        ("SELECT * FROM (SELECT 7 AS z) o CROSS JOIN (a JOIN b USING (id, k))", "7|1|10|x|1"),
        ("SELECT b.*, a.s FROM a JOIN b USING (id) WHERE a.id = 1", "1|10.0|1|x"),
        ("SELECT x.id, y.id, c.id FROM a x JOIN a y ON y.id = x.id + 1 JOIN b c ON c.id = y.id", "1|2|2"),
        ("SELECT a.id, b.id, d.k FROM a LEFT JOIN (b JOIN d ON d.k = b.k) ON b.a_id = a.id ORDER BY 1", "1|1|10; 2|2|10; 3|NULL|NULL"),
        ("SELECT a.id, a.s, count(b.id), sum(b.k) FROM a LEFT JOIN b ON b.a_id = a.id GROUP BY a.id ORDER BY a.id", "1|x|2|10.0; 2|y|1|10; 3|z|0|NULL"),
        ("SELECT n, m FROM (SELECT id, s FROM a WHERE id < 3) AS q(n, m) ORDER BY n DESC", "2|y; 1|x"),
        ("SELECT max(c) FROM (SELECT a_id, count(*) AS c FROM b GROUP BY a_id) q", "2"),
        ("SELECT c.column_name FROM information_schema.tables t JOIN information_schema.columns c USING (table_name) WHERE t.table_name = 'd' ORDER BY c.ordinal_position", "k; day"),
    ]);
    assert_eq!(code(&db, "SELECT a.s, b.k FROM a JOIN b USING (id) GROUP BY a.id"), "42803");
    let rows = db.query("SELECT * FROM a JOIN b USING (id)", &[]).unwrap();
    let names: Vec<_> = rows.columns().iter().map(|c| (c.name.as_str(), c.data_type)).collect();
    assert_eq!(names[..2], [("id", DataType::BigInt), ("k", DataType::Integer)]);
}

#[test]
fn subqueries_and_case() {
    let db = TempDb::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, k INT)",
        "CREATE TABLE b (id INT PRIMARY KEY, a_id INT, v INT)",
        "CREATE INDEX ON b (a_id)",
        "INSERT INTO a VALUES (1, 10), (2, 20), (3, NULL)",
        "INSERT INTO b VALUES (1, 1, 5), (2, 1, 7), (3, 2, NULL), (4, NULL, 9)",
    ]);
    check(&db, &[
        ("SELECT (SELECT max(v) FROM b), (SELECT v FROM b WHERE id = 99)", "9|NULL"),
        ("SELECT id, (SELECT sum(v) FROM b WHERE a_id = a.id) FROM a ORDER BY 2, 1", "1|12; 2|NULL; 3|NULL"),
        ("SELECT id FROM a WHERE EXISTS (SELECT * FROM b WHERE b.a_id = a.id)", "1; 2"),
        ("SELECT id FROM a WHERE NOT EXISTS (SELECT 1 FROM b WHERE b.a_id = a.id)", "3"),
        ("SELECT id FROM a WHERE id IN (SELECT a_id FROM b)", "1; 2"),
        ("SELECT id FROM a WHERE id NOT IN (SELECT a_id FROM b)", ""), // NULL w wyniku podzapytania
        ("SELECT id FROM a WHERE id NOT IN (SELECT a_id FROM b WHERE a_id IS NOT NULL)", "3"),
        ("SELECT k NOT IN (SELECT 1 FROM b WHERE false), k IN (SELECT 10), k IN (SELECT v FROM b) FROM a", "true|true|NULL; true|false|NULL; true|NULL|NULL"),
        ("SELECT 3 IN (SELECT 3.0), 2.5 IN (SELECT id FROM a), 1 = ANY (SELECT 2), 1 = SOME (SELECT 1)", "true|false|false|true"),
        ("SELECT id FROM a WHERE id >= ALL (SELECT id FROM a)", "3"),
        ("SELECT id FROM a WHERE id < ANY (SELECT id FROM a x WHERE x.id <> 3)", "1"),
        ("SELECT 1 > ALL (SELECT v FROM b), 100 > ALL (SELECT v FROM b), 8 > ANY (SELECT v FROM b)", "false|NULL|true"),
        ("SELECT id FROM a WHERE id = (SELECT min(a_id) FROM b)", "1"),
        ("SELECT id FROM b WHERE a_id IN (SELECT id FROM a WHERE k < 15) ORDER BY id", "1; 2"),
        // dwa poziomy wyżej, nazwa zasłonięta, w FROM podzapytania
        ("SELECT id FROM a WHERE EXISTS (SELECT 1 FROM b WHERE b.a_id = a.id AND EXISTS (SELECT 1 FROM b c WHERE c.v > b.v AND c.a_id = a.id))", "1"),
        ("SELECT id FROM a WHERE 2 = (SELECT count(*) FROM (SELECT id FROM b WHERE b.a_id = a.id) q)", "1"),
        ("SELECT (SELECT id FROM b WHERE id = 4) FROM a WHERE id = 1", "4"),
        ("SELECT a.id, (SELECT count(*) FROM b x LEFT JOIN b y ON y.id = x.id AND y.v > a.k WHERE y.id IS NULL) FROM a ORDER BY 1", "1|4; 2|4; 3|4"),
        // podzapytania a grupowanie
        ("SELECT a_id, (SELECT k FROM a WHERE a.id = b.a_id) FROM b GROUP BY a_id ORDER BY a_id", "1|10; 2|20; NULL|NULL"),
        ("SELECT sum((SELECT k FROM a WHERE a.id = b.a_id)) FROM b", "40"),
        ("SELECT a_id FROM b GROUP BY a_id HAVING count(*) > (SELECT 1)", "1"),
        ("SELECT id FROM a ORDER BY (SELECT count(*) FROM b WHERE a_id = a.id), id DESC", "3; 2; 1"),
        ("SELECT CASE WHEN id = 1 THEN 'one' WHEN id = 2 THEN 'two' END FROM a", "one; two; NULL"),
        ("SELECT CASE k WHEN 10 THEN 1 WHEN NULL THEN 2 ELSE 3.5 END FROM a", "1; 3.5; 3.5"),
        ("SELECT CASE WHEN id = 1 THEN 0 ELSE 1 / (id - 1) END FROM a", "0; 1; 0"),
        ("SELECT CASE 'a' WHEN 'a' THEN 1 END, CASE 1.0 WHEN 1 THEN 'x' ELSE 'y' END", "1|x"),
        ("SELECT sum(CASE WHEN k > 10 THEN 1 ELSE 0 END) FROM a", "1"),
    ]);
    assert_eq!(code(&db, "SELECT (SELECT id FROM a)"), "21000");
    assert_eq!(code(&db, "SELECT id FROM a WHERE id = (SELECT b.id FROM b WHERE b.a_id = a.id)"), "21000");
    assert_eq!(code(&db, "SELECT (SELECT k FROM a WHERE a.id = b.v) FROM b GROUP BY a_id"), "42803");
    let rows = db.query("SELECT CASE WHEN true THEN 1 END, EXISTS (SELECT 1), (SELECT k FROM a LIMIT 1)", &[]).unwrap();
    assert_eq!(rows.columns().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["case", "exists", "k"]);

    // zmiany danych: podzapytania widzą stan sprzed instrukcji
    for (sql, n) in [
        ("INSERT INTO a SELECT id + 10, k FROM a", 3),
        ("INSERT INTO a (k, id) SELECT NULL, max(id) + 1 FROM a", 1),
        ("INSERT INTO a VALUES ((SELECT max(id) + 1 FROM a), 1), ((SELECT max(id) + 2 FROM a), 2)", 2),
        ("UPDATE a SET k = (SELECT count(*) FROM b WHERE a_id = a.id) WHERE id < 4", 3),
        ("UPDATE a SET k = (SELECT max(k) FROM a) + 1 WHERE id IN (SELECT id FROM a WHERE id > 12)", 4),
        ("DELETE FROM a WHERE id = (SELECT max(id) FROM a) OR NOT EXISTS (SELECT 1 FROM b WHERE b.a_id = a.id AND a.id < 3) AND id < 12", 3),
    ] {
        assert_eq!(db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}")), n, "{sql}");
    }
    assert_eq!(show(&db, "SELECT * FROM a"), "1|2; 2|1; 12|20; 13|21; 14|21; 15|21");
    db.execute("CREATE TABLE t (id INT GENERATED ALWAYS AS IDENTITY, d DATE, s VARCHAR(3))", &[]).unwrap();
    assert_eq!(db.execute("INSERT INTO t (d, s) SELECT '2024-01-31', 'abc' FROM a", &[]).unwrap(), 6);
    assert_eq!(show(&db, "SELECT max(id), min(d) FROM t"), "6|2024-01-31");
    for (sql, want) in [
        ("INSERT INTO t SELECT 1", "428C9"), ("INSERT INTO t (s) SELECT 'abcd'::text", "22001"), ("INSERT INTO t (d) SELECT 1", "42804"),
        ("INSERT INTO t (d) SELECT now(), 1", "42601"), ("INSERT INTO t (d, s) SELECT now()", "42601"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    db.check_integrity().unwrap();
}

/// Losowe JOIN-y trzech tabel porównane z najprostszą możliwą implementacją.
#[test]
fn random_joins_match_model() {
    type R = [Option<i64>; 2];
    let db = TempDb::with(&[
        "CREATE TABLE t0 (x INT, y INT)",
        "CREATE TABLE t1 (x BIGINT PRIMARY KEY, y INT)",
        "CREATE TABLE t2 (x INT, y NUMERIC)",
        "CREATE INDEX ON t2 (x)",
    ]);
    let mut rng = Rng(0xBEEF);
    let mut data: [Vec<R>; 3] = Default::default();
    for (t, rows) in data.iter_mut().enumerate() {
        for i in 0..25 {
            let mut value = |null: bool| if null && rng.below(5) == 0 { None } else { Some(rng.below(12) as i64) };
            let row = if t == 1 { [Some(i), value(true)] } else { [value(true), value(true)] };
            rows.push(row);
            let v = row.map(|v| v.map_or(Value::Null, Value::from));
            db.execute(&format!("INSERT INTO t{t} VALUES ($1, $2)"), &v).unwrap();
        }
    }
    // warunek: (kolumna, operator, kolumna albo liczba)
    type Cond = (usize, usize, Result<usize, i64>);
    let names = ["t0.x", "t0.y", "t1.x", "t1.y", "t2.x", "t2.y"];
    let holds = |c: &Cond, row: &[Option<i64>]| {
        let right = match c.2 {
            Ok(i) => row[i],
            Err(n) => Some(n),
        };
        match (c.1, row[c.0], right) {
            (3, l, _) => l.is_none(),
            (_, None, _) | (_, _, None) => false,
            (0, Some(l), Some(r)) => l == r,
            (1, Some(l), Some(r)) => l < r,
            (_, Some(l), Some(r)) => l != r,
        }
    };
    let text = |c: &Cond| match (c.1, c.2) {
        (3, _) => format!("{} IS NULL", names[c.0]),
        (op, r) => format!("{} {} {}", names[c.0], ["=", "<", "<>"][op], r.map_or_else(|n| n.to_string(), |i| names[i].into())),
    };
    let all = |list: &[Cond]| if list.is_empty() { "true".into() } else { list.iter().map(text).collect::<Vec<_>>().join(" AND ") };
    for _ in 0..4000 {
        let mut conds = |columns: u64, max: u64| -> Vec<Cond> {
            (0..rng.below(max + 1))
                .map(|_| {
                    let op = [0, 0, 0, 1, 2, 3][rng.below(6) as usize];
                    let right = if rng.below(3) == 0 { Err(rng.below(12) as i64) } else { Ok(rng.below(columns) as usize) };
                    (rng.below(columns) as usize, op, right)
                })
                .collect()
        };
        let (on, filter) = ([conds(4, 3), conds(6, 3)], conds(6, 2));
        let kinds = [rng.below(4) as usize, rng.below(4) as usize];
        let mut rows: Vec<Vec<Option<i64>>> = data[0].iter().map(|r| r.to_vec()).collect();
        let mut sql = "SELECT * FROM t0".to_string();
        for j in 0..2 {
            sql += &format!(" {} JOIN t{} ON {}", ["INNER", "LEFT", "RIGHT", "FULL"][kinds[j]], j + 1, all(&on[j]));
            let mut out = Vec::new();
            let mut used = vec![false; 25];
            for l in &rows {
                let before = out.len();
                for (i, r) in data[j + 1].iter().enumerate() {
                    let row = [&l[..], r].concat();
                    if on[j].iter().all(|c| holds(c, &row)) {
                        used[i] = true;
                        out.push(row);
                    }
                }
                if out.len() == before && kinds[j] % 2 == 1 {
                    out.push([&l[..], &[None; 2]].concat());
                }
            }
            if kinds[j] >= 2 {
                let alone = data[j + 1].iter().zip(&used).filter(|(_, used)| !**used);
                out.extend(alone.map(|(r, _)| [&vec![None; 2 * (j + 1)][..], r].concat()));
            }
            rows = out;
        }
        rows.retain(|r| filter.iter().all(|c| holds(c, r)));
        sql += &format!(" WHERE {}", all(&filter));
        let show_value = |v: &Option<i64>| v.map_or("NULL".into(), |n| n.to_string());
        let mut want: Vec<String> = rows.iter().map(|r| r.iter().map(show_value).collect::<Vec<_>>().join("|")).collect();
        let mut got: Vec<String> = show(&db, &sql).split("; ").filter(|s| !s.is_empty()).map(String::from).collect();
        want.sort();
        got.sort();
        assert_eq!(got, want, "{sql}");
    }
}

/// Każdy warunek daje to samo z indeksami i bez nich.
#[test]
fn index_ranges_match_full_scan() {
    let mut db = TempDb::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, x INT, y NUMERIC, s TEXT, d DATE, f FLOAT8)",
        "CREATE TABLE b (id INT PRIMARY KEY, x INT, y NUMERIC, s TEXT, d DATE, f FLOAT8)",
        "CREATE INDEX ON b (x, y)",
        "CREATE INDEX ON b (s)",
        "CREATE INDEX ON b (d, x)",
        "CREATE UNIQUE INDEX ON b (f, id)",
    ]);
    let mut rng = Rng(0x1DEA);
    let mut value = |col: usize| {
        let n = rng.below(40) as i64 - 20;
        match (rng.below(8), col) {
            (0, _) => "NULL".to_string(),
            (_, 0) => n.to_string(),
            (_, 1) => format!("{}.{}", n / 4, rng.below(3) * 5),
            (_, 2) => format!("'{}'", ["", "a", "ab", "b", "ż", "zz", "a b"][rng.below(7) as usize]),
            (_, 3) => format!("'2024-01-{:02}'", 1 + rng.below(28)),
            _ => format!("'{}'", ["-Infinity", "-1.5", "0", "-0", "2.25", "Infinity", "NaN"][rng.below(7) as usize]),
        }
    };
    for i in 0..1500 {
        let row: Vec<String> = (0..5).map(&mut value).collect();
        for t in ["a", "b"] {
            db.execute(&format!("INSERT INTO {t} VALUES ({i}, {})", row.join(", ")), &[]).unwrap();
        }
    }
    for t in ["a", "b"] {
        db.execute(&format!("DELETE FROM {t} WHERE id BETWEEN 400 AND 600 OR id % 7 = 0"), &[]).unwrap();
        db.execute(&format!("UPDATE {t} SET x = x + 1, id = id + 5000 WHERE id % 5 = 0"), &[]).unwrap();
    }
    db.reopen();
    let mut pick = Rng(0x5EED);
    let (mut by_index, mut backward, mut no_sort) = (0, 0, 0);
    for _ in 0..4000 {
        let conditions: Vec<String> = (0..1 + pick.below(3))
            .map(|_| {
                let c = pick.below(5) as usize;
                let name = ["x", "y", "s", "d", "f"][c];
                match pick.below(8) {
                    0 => format!("{name} BETWEEN {} AND {}", value(c), value(c)),
                    1 => format!("{name} IN ({}, {})", value(c), value(c)),
                    2 => format!("{} > {name}", value(c)),
                    n => format!("{name} {} {}", ["=", "=", "<", "<=", ">", ">="][n as usize - 2], value(c)),
                }
            })
            .collect();
        let mut order = String::new();
        let dir = pick.below(2) as usize;
        for _ in 0..pick.below(3) {
            let dir = if pick.below(8) == 0 { 1 - dir } else { dir };
            let nulls = ["", "", "", " NULLS FIRST", " NULLS LAST"][pick.below(5) as usize];
            order += &format!("{}{}{nulls}, ", ["x", "y", "s", "d", "f"][pick.below(5) as usize], ["", " DESC"][dir]);
        }
        order += ["id", "id DESC"][dir];
        if pick.below(2) == 0 {
            order += &format!(" LIMIT {} OFFSET {}", pick.below(30), pick.below(3) * 5);
        }
        let filter = if pick.below(4) == 0 { "true".into() } else { conditions.join(" AND ") };
        let sql = |t: &str| format!("SELECT id FROM {t} WHERE {filter} ORDER BY {order}");
        assert_eq!(show(&db, &sql("a")), show(&db, &sql("b")), "{}", sql("b"));
        let plan = show(&db, &format!("EXPLAIN {}", sql("b")));
        by_index += usize::from(plan.contains("idx"));
        backward += usize::from(plan.contains("Backward using b_"));
        no_sort += usize::from(plan.contains("idx") && !plan.contains("Sort"));
    }
    assert!(by_index > 300 && backward > 100 && no_sort > 50, "{by_index} {backward} {no_sort}");
}

#[test]
fn explain_and_plan_choice() {
    let db = TempDb::with(&[
        "CREATE TABLE customer (id INT PRIMARY KEY, name TEXT)",
        "CREATE TABLE orders (id INT PRIMARY KEY, customer_id INT, status TEXT, total INT)",
        "CREATE TABLE line (order_id INT, no INT, item TEXT, PRIMARY KEY (order_id, no))",
        "CREATE INDEX ON orders (customer_id)",
        "CREATE INDEX ON orders (status)",
        "CREATE INDEX ON orders (total)",
    ]);
    let mut tx = db.begin().unwrap();
    for i in 0..3000 {
        if i % 10 == 0 {
            tx.execute("INSERT INTO customer VALUES ($1, 'c')", &[(i / 10).into()]).unwrap();
        }
        let status = if i % 100 == 0 { "new" } else { "done" };
        tx.execute("INSERT INTO orders VALUES ($1, $2, $3, $1)", &[i.into(), (i % 300).into(), status.into()]).unwrap();
        tx.execute("INSERT INTO line VALUES ($1, 1, 'x'), ($1, 2, 'y')", &[i.into()]).unwrap();
    }
    tx.commit().unwrap();
    let plan = |sql: &str| {
        let rows = db.query(&format!("EXPLAIN {sql}"), &[]).unwrap();
        assert_eq!(rows.columns()[0].name, "QUERY PLAN");
        let text = rows.map(|r| r.unwrap()[0].to_string()).collect::<Vec<_>>().join("\n");
        // dużą liczbę wierszy baza tylko szacuje: ±10% uznajemy za 3000
        (2700..3300).fold(text, |t, n| t.replace(&format!("rows={n})"), "rows=3000)"))
    };
    for (sql, want) in [
        ("SELECT 1", "Result"),
        ("SELECT * FROM orders WHERE id = 5", "Index Scan using orders_pkey on orders  (rows=1)"),
        ("SELECT * FROM orders WHERE id < 10", "Index Scan using orders_pkey on orders  (rows=10)"),
        ("SELECT * FROM orders WHERE total BETWEEN 10 AND 19 LIMIT 3", "Limit\n  ->  Index Scan using orders_total_idx on orders  (rows=10)"),
        // stronicowanie: od końca, bez sortowania
        ("SELECT * FROM orders ORDER BY id DESC LIMIT 20", "Limit\n  ->  Index Scan Backward using orders_pkey on orders  (rows=3000)"),
        ("SELECT * FROM orders ORDER BY total DESC, id DESC LIMIT 20", "Limit\n  ->  Index Scan Backward using orders_total_idx on orders  (rows=3000)"),
        ("SELECT * FROM orders WHERE customer_id = 5 ORDER BY customer_id, id DESC LIMIT 2", "Limit\n  ->  Index Scan Backward using orders_customer_id_idx on orders  (rows=10)"),
        ("SELECT * FROM orders ORDER BY total DESC", "Sort\n  ->  Seq Scan on orders  (rows=3000)"),
        ("SELECT * FROM orders ORDER BY total DESC NULLS LAST LIMIT 5", "Limit\n  ->  Sort\n        ->  Seq Scan on orders  (rows=3000)"),
        // indeks tylko wtedy, gdy wybiera mało wierszy
        ("SELECT * FROM orders WHERE status = 'new'", "Index Scan using orders_status_idx on orders  (rows=30)"),
        ("SELECT id FROM customer ORDER BY name", "Sort\n  ->  Seq Scan on customer  (rows=300)"),
        ("SELECT id FROM customer ORDER BY id", "Seq Scan on customer  (rows=300)"),
        (
            "SELECT name FROM customer c WHERE EXISTS (SELECT 1 FROM orders WHERE customer_id = c.id)",
            "Seq Scan on customer  (rows=300)\n  ->  SubPlan (EXISTS, for each row)\n        ->  Index Scan using orders_customer_id_idx on orders",
        ),
        // zaczynamy od jednego zamówienia, choć zapisane jest jako ostatnie
        (
            "SELECT * FROM line l JOIN customer c ON true JOIN orders o ON o.customer_id = c.id AND l.order_id = o.id WHERE o.total = 7",
            "Nested Loop\n  ->  Nested Loop\n        ->  Index Scan using orders_total_idx on orders  (rows=1)\n        \
             ->  Index Scan using customer_pkey on customer  (rows=1)\n  ->  Index Scan using line_pkey on line",
        ),
        (
            "SELECT * FROM customer c LEFT JOIN orders o ON o.total = c.id + 1 AND o.status = 'new'",
            "Nested Loop (left)\n  ->  Seq Scan on customer  (rows=300)\n  ->  Index Scan using orders_total_idx on orders",
        ),
        ("SELECT * FROM customer a FULL JOIN customer b ON a.id = b.id", "Hash Join (full)\n  ->  Seq Scan on customer  (rows=300)\n  ->  Seq Scan on customer  (rows=300)"),
    ] {
        assert_eq!(plan(sql), want, "{sql}");
    }
    check(&db, &[
        ("SELECT id FROM orders WHERE id IN (5, 2900, 70) ORDER BY id DESC", "2900; 70; 5"),
        ("SELECT id FROM orders WHERE id >= 998 AND id < 1001 ORDER BY id DESC", "1000; 999; 998"),
        ("SELECT id FROM orders WHERE id > 2997 ORDER BY id DESC", "2999; 2998"),
        ("SELECT no, order_id FROM line WHERE order_id = 9 ORDER BY order_id, no DESC", "2|9; 1|9"),
        ("SELECT DISTINCT total / 1000 FROM orders ORDER BY total / 1000 LIMIT 3", "0; 1; 2"),
        ("SELECT total FROM orders ORDER BY total % 1000 DESC, id LIMIT 2 OFFSET 2", "2999; 998"),
    ]);
    assert!(plan("SELECT * FROM orders WHERE status = 'done'").starts_with("Seq Scan"));
    assert!(plan("SELECT * FROM orders WHERE total > 100").starts_with("Seq Scan"));
    // po zmianie kolejności kolumny `*` i wyniki zostają takie same
    let sql = "SELECT * FROM line l JOIN customer c ON true JOIN orders o ON o.customer_id = c.id AND l.order_id = o.id WHERE o.total = 307 ORDER BY no";
    assert_eq!(show(&db, sql), "307|1|x|7|c|307|7|done|307; 307|2|y|7|c|307|7|done|307");
    assert_eq!(show(&db, &sql.replace("307", "307 AND gen_random_uuid() IS NULL")), "");
    for (sql, want) in [("EXPLAIN SELECT nope", "42703"), ("EXPLAIN", "42601")] {
        assert_eq!(db.query(sql, &[]).err().unwrap().sqlstate(), want, "{sql}");
    }
    assert_eq!(db.execute("EXPLAIN SELECT 1", &[]).unwrap_err().sqlstate(), "0100E");
    assert_eq!(db.begin().unwrap().query("EXPLAIN SELECT 1", &[]).unwrap().count(), 1);
}

/// Ten sam tekst zapytania z różnymi typami parametrów i po zmianach schematu.
#[test]
fn reused_plans() {
    let db = TempDb::with(&["CREATE TABLE t (id INT PRIMARY KEY, v TEXT)", "INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, NULL)"]);
    let run = |sql: &str, params: &[Value]| -> String {
        match db.query(sql, params).and_then(|r| r.collect::<Result<Vec<_>, _>>()) {
            Ok(rows) => rows.iter().map(|r| r.values().iter().map(Value::to_string).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join("; "),
            Err(e) => e.sqlstate().to_string(),
        }
    };
    let by_id = "SELECT * FROM t WHERE id = $1";
    for _ in 0..2 {
        assert_eq!(run(by_id, &[2.into()]), "2|b");
        assert_eq!(run(by_id, &[1.into()]), "1|a");
        assert_eq!(run(by_id, &[3i64.into()]), "3|NULL");
        assert_eq!(run(by_id, &[Value::Null]), "");
        assert_eq!(run(by_id, &[1.0.into()]), "1|a");
        assert_eq!(run(by_id, &["1".into()]), "42883");
    }
    let page = "SELECT id, $3 FROM t WHERE v IS NULL OR v >= $4 ORDER BY id LIMIT $1 OFFSET $2";
    assert_eq!(run(page, &[2.into(), 0.into(), "x".into(), "a".into()]), "1|x; 2|x");
    assert_eq!(run(page, &[1.into(), 1.into(), "y".into(), "b".into()]), "3|y");
    assert_eq!(run(page, &[Value::Null, 1.into(), "y".into(), "a".into()]), "2|y; 3|y");
    assert_eq!(run(page, &[0.into(), 0.into(), "y".into(), "a".into()]), "");
    assert_eq!(run(page, &[(-1).into(), 0.into(), "y".into(), "a".into()]), "2201W");
    assert_eq!(run(page, &[1.into(), (-1).into(), "y".into(), "a".into()]), "2201X");
    assert_eq!(run("SELECT sum(id + $1) FROM t GROUP BY id + $1 HAVING count(*) < $2 ORDER BY 1", &[10.into(), 5.into()]), "11; 12; 13");
    // podzapytanie i now() nie mogą zapamiętać poprzedniego wyniku
    let max = "SELECT id FROM t WHERE id = (SELECT max(id) FROM t)";
    let now = "SELECT now()::text";
    let before = run(now, &[]);
    assert_eq!(run(max, &[]), "3");
    db.execute("INSERT INTO t VALUES (4, 'd')", &[]).unwrap();
    assert_eq!(run(max, &[]), "4");
    std::thread::sleep(std::time::Duration::from_millis(2));
    assert_ne!(run(now, &[]), before);
    // zmiana schematu, także niezatwierdzona
    let all = "SELECT * FROM t WHERE id < $1";
    assert_eq!(run(all, &[2.into()]), "1|a");
    let mut tx = db.begin().unwrap();
    tx.execute("ALTER TABLE t ADD COLUMN n INT DEFAULT 7", &[]).unwrap();
    assert_eq!(tx.query(all, &[2.into()]).unwrap().next().unwrap().unwrap().values().len(), 3);
    assert_eq!(run(all, &[2.into()]), "1|a");
    tx.rollback();
    db.execute("ALTER TABLE t DROP COLUMN v", &[]).unwrap();
    assert_eq!(run(all, &[2.into()]), "1");
    let old = db.read();
    db.execute("DROP TABLE t", &[]).unwrap();
    assert_eq!(run(all, &[2.into()]), "42P01");
    assert_eq!(old.query(all, &[2.into()]).unwrap().count(), 1);
    assert_eq!(run(all, &[2.into()]), "42P01");
}

#[test]
fn set_operations() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v TEXT)", "INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, NULL)",
        "CREATE TABLE d (day DATE, n NUMERIC(6,2))",
    ]);
    check(&db, &[
        ("SELECT 1 UNION SELECT 2 UNION SELECT 1 ORDER BY 1", "1; 2"), ("SELECT 1 UNION ALL SELECT 1", "1; 1"),
        ("SELECT NULL UNION SELECT NULL", "NULL"), ("SELECT NULL UNION SELECT 5 ORDER BY 1", "5; NULL"),
        ("SELECT 1 UNION ALL SELECT 2.5", "1; 2.5"), ("SELECT 1.0 UNION SELECT 1", "1.0"), ("SELECT '7' UNION ALL SELECT 8", "7; 8"),
        // INTERSECT wiąże mocniej, UNION i EXCEPT od lewej
        ("SELECT 1 UNION SELECT 2 INTERSECT SELECT 2 ORDER BY 1", "1; 2"), ("(SELECT 1 UNION SELECT 2) INTERSECT SELECT 2", "2"),
        ("SELECT 1 EXCEPT SELECT 1 UNION SELECT 1", "1"), ("SELECT 1 EXCEPT (SELECT 1 UNION SELECT 1)", ""),
        ("SELECT 1 UNION ALL SELECT 1 UNION SELECT 1", "1"), ("SELECT 1 UNION SELECT 1 UNION ALL SELECT 1", "1; 1"),
        ("VALUES (1), (1), (1), (2) EXCEPT ALL VALUES (1), (3)", "1; 1; 2"), ("VALUES (1), (1), (2) EXCEPT VALUES (2)", "1"),
        ("VALUES (1), (1), (1), (2) EXCEPT ALL VALUES (1) EXCEPT ALL VALUES (1)", "1; 2"),
        ("VALUES (1), (1), (1), (2) INTERSECT ALL VALUES (1), (1), (3)", "1; 1"), ("VALUES (1), (1) INTERSECT VALUES (1)", "1"),
        ("SELECT v FROM t INTERSECT SELECT NULL", "NULL"),
        // ORDER BY i LIMIT: całego wyniku albo części w nawiasie
        ("SELECT id AS x FROM t UNION ALL SELECT 9 ORDER BY x DESC LIMIT 2", "9; 3"),
        ("(SELECT id FROM t ORDER BY id DESC LIMIT 1) UNION ALL (SELECT id FROM t ORDER BY id LIMIT 1)", "3; 1"),
        ("(SELECT id FROM t) ORDER BY v DESC LIMIT 1", "3"), ("((SELECT 1))", "1"), ("(SELECT id FROM t ORDER BY id) LIMIT 1", "1"),
        // VALUES
        ("VALUES (1, 'a'), (2, NULL)", "1|a; 2|NULL"), ("VALUES (3), (1) ORDER BY column1 + 1", "1; 3"),
        ("SELECT b, a FROM (VALUES (1, 'x'), (2, 'y')) AS q(a, b) WHERE a > 1", "y|2"), ("SELECT (VALUES (7))", "7"),
        // podzapytania i JOIN-y
        ("SELECT id FROM t WHERE id IN (SELECT 1 UNION SELECT 3)", "1; 3"), ("SELECT id FROM t WHERE id IN ((SELECT id FROM t WHERE id > 1))", "2; 3"),
        ("SELECT id FROM t WHERE id IN ((SELECT 1), 2)", "1; 2"), ("SELECT id FROM t WHERE id = ANY (VALUES (2), (9))", "2"),
        ("SELECT id FROM t WHERE id IN (VALUES (2), (3))", "2; 3"), ("SELECT ((SELECT 1) + 1), ((SELECT 1) UNION (SELECT 1))", "2|1"),
        ("SELECT * FROM ((SELECT 1 AS a) x JOIN (SELECT 1 AS b) y ON a = b)", "1|1"), ("SELECT * FROM ((SELECT 1 AS a) UNION SELECT 2) x ORDER BY a", "1; 2"),
        ("SELECT id, (SELECT count(*) FROM (SELECT 1 AS n UNION ALL SELECT t.id) q WHERE n = 1) FROM t", "1|2; 2|1; 3|1"),
        ("SELECT id FROM t WHERE EXISTS (SELECT t.id INTERSECT SELECT 2)", "2"),
        ("SELECT q.id, t.v FROM (SELECT 2 AS id UNION SELECT 1) q JOIN t ON t.id = q.id ORDER BY 1", "1|a; 2|b"),
        ("EXPLAIN SELECT 1 UNION SELECT 2", "Append (distinct);   ->  Result;   ->  Result"),
    ]);
    let rows = db.query("SELECT id AS first, 'x' FROM t UNION SELECT 1, v FROM t", &[]).unwrap();
    assert_eq!(rows.columns().iter().map(|c| (c.name.as_str(), c.data_type)).collect::<Vec<_>>(), [("first", DataType::Integer), ("?column?", DataType::Text)]);
    db.execute("INSERT INTO d SELECT DATE '2024-01-31', 1 UNION ALL SELECT '2024-02-01', 2.345", &[]).unwrap();
    db.execute("INSERT INTO d (VALUES ('2024-03-01', 3), (NULL, NULL) ORDER BY 1)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT * FROM d"), "2024-01-31|1.00; 2024-02-01|2.35; 2024-03-01|3.00; NULL|NULL");
    for (sql, want) in [
        ("SELECT 1 UNION SELECT 1, 2", "42601"), ("SELECT 1 UNION SELECT true", "42804"), ("SELECT 1 UNION SELECT 'a'", "22P02"),
        ("SELECT 1 AS a UNION SELECT 2 ORDER BY a + 1", "0A000"), ("SELECT id FROM t UNION SELECT 2 ORDER BY v", "42703"),
        ("SELECT * FROM (VALUES (1), (2, 3)) x", "42601"), ("SELECT 1 UNION", "42601"), ("SELECT 1 LIMIT 1 UNION SELECT 2", "42601"),
        ("SELECT * FROM ((SELECT 1 LIMIT 1) LIMIT 1) x", "42601"), ("SELECT * FROM ((SELECT 1 ORDER BY 1) ORDER BY 1) x", "42601"),
        ("INSERT INTO d VALUES (NULL, 1) UNION SELECT NULL, 2", "0A000"), ("INSERT INTO d (SELECT '2024-01-01', 1 UNION SELECT '2024-01-02', 2)", "42804"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
}

#[test]
fn with_queries() {
    let db = TempDb::with(&[
        "CREATE TABLE emp (id INT PRIMARY KEY, boss INT, name TEXT)",
        "INSERT INTO emp VALUES (1, NULL, 'Ala'), (2, 1, 'Bob'), (3, 1, 'Cyd'), (4, 2, 'Dan'), (5, 4, 'Ewa')",
    ]);
    check(&db, &[
        ("WITH a AS (SELECT 1 AS x), b(y) AS (SELECT x + 1 FROM a) SELECT x, y FROM a, b", "1|2"),
        ("WITH emp AS (SELECT id FROM emp WHERE id > 3) SELECT * FROM emp", "4; 5"), ("WITH emp AS (SELECT 1) SELECT count(*) FROM public.emp", "5"),
        ("WITH a AS (SELECT 1 AS x) SELECT * FROM (WITH a AS (SELECT 2 AS x) SELECT * FROM a) q, a", "2|1"),
        ("WITH a AS (SELECT gen_random_uuid() AS u) SELECT x.u = y.u FROM a x, a y", "true"),
        ("SELECT (WITH r AS (SELECT gen_random_uuid() AS u, id) SELECT x.u = y.u AND x.id = emp.id FROM r x, r y) FROM emp WHERE id < 3", "true; true"),
        ("SELECT id, (WITH w AS (SELECT * FROM emp b WHERE b.boss = emp.id) SELECT count(*) FROM w) FROM emp ORDER BY 1", "1|2; 2|1; 3|0; 4|1; 5|0"),
        ("WITH a AS (SELECT id FROM emp) SELECT name FROM emp WHERE id IN (SELECT id FROM a WHERE id > 4)", "Ewa"),
        ("WITH a AS MATERIALIZED (SELECT 1 AS x), b AS NOT MATERIALIZED (SELECT 2 AS y) SELECT a.x, b.y, c.y FROM a, b, b c", "1|2|2"),
        ("WITH a AS (VALUES (1), (2)) SELECT * FROM a UNION ALL SELECT * FROM a", "1; 2; 1; 2"),
        // użyte kilka razy, czytane na zmianę i po skończeniu
        ("WITH a AS (SELECT id FROM emp WHERE id < 4) SELECT count(*), (SELECT count(*) FROM a), (SELECT max(id) FROM a) FROM a x, a y", "9|3|3"),
        // rekurencja
        ("WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 5) SELECT sum(n) FROM r", "15"),
        ("WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r) SELECT n FROM r LIMIT 3", "1; 2; 3"),
        ("WITH RECURSIVE r AS (SELECT 1 AS n UNION SELECT (n + 1) % 4 FROM r) SELECT n FROM r ORDER BY 1", "0; 1; 2; 3"),
        ("WITH RECURSIVE tree AS (SELECT id, name AS path, 0 AS depth FROM emp WHERE boss IS NULL UNION ALL SELECT e.id, t.path || '/' || e.name, depth + 1 FROM emp e JOIN tree t ON e.boss = t.id) SELECT path, depth FROM tree ORDER BY path", "Ala|0; Ala/Bob|1; Ala/Bob/Dan|2; Ala/Bob/Dan/Ewa|3; Ala/Cyd|1"),
        ("WITH RECURSIVE f(a, b) AS (VALUES (0::bigint, 1::bigint) UNION ALL SELECT b, a + b FROM f WHERE b < 50) SELECT max(a) FROM f", "34"),
        ("WITH RECURSIVE x AS (SELECT 1 AS n), y AS (SELECT n FROM x UNION ALL SELECT 2) SELECT * FROM y", "1; 2"),
        ("WITH RECURSIVE a(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM a WHERE n < 3), b(m) AS (SELECT n FROM a UNION ALL SELECT m * 10 FROM b WHERE m < 30) SELECT m FROM b ORDER BY 1", "1; 2; 3; 10; 20; 30; 100; 200"),
        ("SELECT id, (WITH RECURSIVE up(b) AS (SELECT emp.boss UNION ALL SELECT e.boss FROM emp e JOIN up ON e.id = up.b) SELECT count(b) FROM up) FROM emp ORDER BY id", "1|0; 2|1; 3|1; 4|2; 5|3"),
        ("WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT r.n + 1 FROM r LEFT JOIN emp ON emp.id = r.n WHERE emp.id IS NOT NULL) SELECT max(n) FROM r", "6"),
        // warunek wchodzi do środka, więc działa klucz główny
        ("EXPLAIN WITH a AS (SELECT id + 0 AS k, id, name FROM emp) SELECT * FROM a WHERE id = 2", "Subquery Scan;   ->  Index Scan using emp_pkey on emp  (rows=1)"),
        ("WITH a AS (SELECT id AS i, name AS n FROM emp) SELECT * FROM a WHERE i = 2 AND n LIKE 'B%'", "2|Bob"),
        ("SELECT * FROM (SELECT id FROM emp ORDER BY id LIMIT 2) q WHERE id > 1", "2"),
        ("SELECT * FROM (SELECT DISTINCT boss FROM emp) q WHERE boss > 1 ORDER BY 1", "2; 4"),
        ("SELECT e.id, q.s FROM emp e LEFT JOIN (SELECT id, name AS s FROM emp) q ON q.id = e.id AND q.id = 2 WHERE q.s IS NULL ORDER BY 1", "1|NULL; 3|NULL; 4|NULL; 5|NULL"),
    ]);
    db.execute("INSERT INTO emp WITH n AS (SELECT max(id) + 1 AS id FROM emp) SELECT id, 1, 'Fil' FROM n", &[]).unwrap();
    db.execute("UPDATE emp SET name = 'x' WHERE id IN (WITH m AS (SELECT max(id) AS id FROM emp) SELECT id FROM m)", &[]).unwrap();
    db.execute("DELETE FROM emp WHERE name = 'x'", &[]).unwrap();
    assert_eq!(show(&db, "SELECT count(*) FROM emp"), "5");
    // ten sam tekst dwa razy: wynik WITH nie może zostać w pamięci planów
    let sql = "WITH a AS MATERIALIZED (SELECT count(*) AS n FROM emp) SELECT n FROM a";
    assert_eq!(show(&db, sql), "5");
    db.execute("DELETE FROM emp WHERE id = 5", &[]).unwrap();
    assert_eq!(show(&db, sql), "4");
    for n in [1, 2] {
        let mut rows = db.query("WITH a AS MATERIALIZED (VALUES ($1)) SELECT * FROM a", &[n.into()]).unwrap();
        assert_eq!(rows.next().unwrap().unwrap()[0].as_i64(), Some(n.into()));
    }
    for (sql, want) in [
        ("WITH a AS (SELECT 1), a AS (SELECT 2) SELECT 1", "42712"), ("WITH a AS (SELECT * FROM a) SELECT * FROM a", "42P01"),
        ("WITH a(x, y) AS (SELECT 1) SELECT * FROM a", "42P10"), ("WITH a AS (DELETE FROM emp) SELECT * FROM a", "0A000"),
        ("WITH RECURSIVE r AS (SELECT * FROM r) SELECT * FROM r", "42P19"), ("WITH RECURSIVE r AS (SELECT n FROM r UNION SELECT 1) SELECT * FROM r", "42P19"),
        ("WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT a.n FROM r a, r b) SELECT * FROM r", "42P19"),
        ("WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT 2 WHERE EXISTS (SELECT 1 FROM r)) SELECT * FROM r", "42P19"),
        ("WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT r.n FROM emp LEFT JOIN r ON true) SELECT * FROM r", "42P19"),
        ("WITH RECURSIVE r AS (SELECT 1::bigint AS n UNION ALL SELECT max(n) FROM r) SELECT * FROM r", "42P19"),
        ("WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL (SELECT 1 EXCEPT SELECT n FROM r)) SELECT * FROM r", "42P19"),
        ("WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 0.5 FROM r) SELECT * FROM r", "42804"),
        ("WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n FROM r LIMIT 5) SELECT * FROM r", "0A000"),
        ("WITH RECURSIVE a AS (SELECT * FROM b), b AS (SELECT 1) SELECT * FROM a", "0A000"),
    ] {
        match db.query(sql, &[]) {
            Err(e) => assert_eq!(e.sqlstate(), want, "{sql}: {e}"),
            Ok(_) => panic!("{sql}: no error"),
        }
    }
}

#[test]
fn window_functions() {
    let db = TempDb::with(&[
        "CREATE TABLE s (id INT PRIMARY KEY, g TEXT, n INT, x NUMERIC)",
        "INSERT INTO s VALUES (1, 'a', 10, 1.5), (2, 'a', 20, 2), (3, 'a', 20, NULL), (4, 'b', 5, 1.25), (5, 'b', NULL, 3)",
    ]);
    check(&db, &[
        ("SELECT id, row_number() OVER (PARTITION BY g ORDER BY n DESC, id) FROM s ORDER BY id", "1|3; 2|1; 3|2; 4|2; 5|1"),
        ("SELECT id, rank() OVER w, dense_rank() OVER w FROM s WINDOW w AS (ORDER BY n) ORDER BY id", "1|2|2; 2|3|3; 3|3|3; 4|1|1; 5|5|4"),
        ("SELECT id, percent_rank() OVER (ORDER BY n), cume_dist() OVER (ORDER BY n) FROM s ORDER BY id", "1|0.25|0.4; 2|0.5|0.8; 3|0.5|0.8; 4|0|0.2; 5|1|1"),
        ("SELECT sum(n) OVER (ORDER BY id), count(*) OVER () FROM s ORDER BY id", "10|5; 30|5; 50|5; 55|5; 55|5"),
        ("SELECT sum(n) OVER (ORDER BY n) FROM s WHERE g = 'a' ORDER BY id", "10; 50; 50"),
        ("SELECT sum(x) OVER (ORDER BY id ROWS 1 PRECEDING) FROM s ORDER BY id", "1.5; 3.5; 2; 1.25; 4.25"),
        ("SELECT avg(n) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)::int FROM s ORDER BY id", "15; 17; 15; 13; 5"),
        ("SELECT max(n) OVER (ORDER BY id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM s ORDER BY id", "20; 20; 20; 5; NULL"),
        ("SELECT count(*) OVER (ORDER BY id ROWS BETWEEN 3 FOLLOWING AND 9 FOLLOWING) FROM s ORDER BY id", "2; 1; 0; 0; 0"),
        ("SELECT lag(id) OVER w, lead(id, 2, -1) OVER w, first_value(id) OVER w, last_value(id) OVER w, nth_value(id, 2) OVER w FROM s WINDOW w AS (ORDER BY id) ORDER BY id", "NULL|3|1|1|NULL; 1|4|1|2|2; 2|5|1|3|2; 3|-1|1|4|2; 4|-1|1|5|2"),
        ("SELECT ntile(3) OVER (ORDER BY id) FROM s ORDER BY id", "1; 1; 2; 2; 3"), ("SELECT ntile(9) OVER (ORDER BY id) FROM s ORDER BY id", "1; 2; 3; 4; 5"),
        // okno na wyniku GROUP BY, w ORDER BY, w wyrażeniu, z DISTINCT i LIMIT
        ("SELECT g, sum(n), rank() OVER (ORDER BY sum(n) DESC), sum(sum(n)) OVER () FROM s GROUP BY g ORDER BY g", "a|50|1|55; b|5|2|55"),
        ("SELECT id FROM s ORDER BY row_number() OVER (ORDER BY id DESC) LIMIT 2", "5; 4"), ("SELECT DISTINCT count(*) OVER (PARTITION BY g) FROM s ORDER BY 1", "2; 3"),
        ("SELECT id, n * 100 / sum(n) OVER (PARTITION BY g) FROM s WHERE n IS NOT NULL ORDER BY id", "1|20; 2|40; 3|40; 4|100"),
        ("SELECT * FROM (SELECT id, row_number() OVER (PARTITION BY g ORDER BY id) AS rn FROM s) q WHERE rn = 1 ORDER BY id", "1|1; 4|1"),
        // DOUBLE jest dodawany w kolejności wierszy, bez odejmowania
        ("SELECT sum(x) OVER (ORDER BY i ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM (VALUES (1, 1e16::float8), (2, -1e16), (3, 1)) q(i, x) ORDER BY i LIMIT 1", "1"),
        ("SELECT sum(x) OVER (ORDER BY i ROWS 1 PRECEDING) FROM (VALUES (1, 1e16::float8), (2, 1), (3, 1)) q(i, x) ORDER BY i DESC LIMIT 1", "2"),
        ("SELECT row_number() OVER ()", "1"), ("SELECT sum(1) OVER () FROM s WHERE false", ""),
        ("SELECT id, (SELECT sum(b.n) OVER () FROM s b WHERE b.id = s.id) FROM s WHERE id < 3 ORDER BY 1", "1|10; 2|20"),
        ("SELECT (SELECT sum(s.id) OVER () FROM s b LIMIT 1) FROM s WHERE id = 2", "10"),
        ("EXPLAIN SELECT rank() OVER (ORDER BY n) FROM s ORDER BY id", "Sort;   ->  WindowAgg;         ->  Seq Scan on s  (rows=5)"),
    ]);
    assert_eq!(db.query("SELECT rank() OVER () FROM s", &[]).unwrap().columns()[0].name, "rank");
    for frame in [0, 1, 4] {
        let rows = db.query("SELECT count(*) OVER (ORDER BY id ROWS $1 PRECEDING) FROM s ORDER BY id DESC LIMIT 1", &[frame.into()]).unwrap();
        assert_eq!(rows.map(|r| r.unwrap()[0].as_i64().unwrap()).collect::<Vec<_>>(), [i64::from(frame) + 1]);
    }
    for (sql, want) in [
        ("SELECT id FROM s WHERE rank() OVER () = 1", "42P20"), ("SELECT g FROM s GROUP BY g HAVING count(*) OVER () = 1", "42P20"),
        ("SELECT rank() OVER () AS r FROM s GROUP BY r", "42P20"), ("SELECT sum(rank() OVER ()) FROM s", "42803"),
        ("SELECT sum(rank() OVER ()) OVER () FROM s", "42P20"), ("SELECT a.id FROM s a JOIN s b ON rank() OVER () = 1", "42P20"),
        ("UPDATE s SET n = rank() OVER ()", "42P20"), ("SELECT rank() FROM s", "42809"), ("SELECT lower(g) OVER () FROM s", "42809"),
        ("SELECT rank() OVER w FROM s", "42704"), ("SELECT 1 FROM s WINDOW w AS (), w AS ()", "42P20"), ("SELECT 1 FROM s WINDOW w AS (ORDER BY zz)", "42703"),
        ("SELECT g, rank() OVER (ORDER BY n) FROM s GROUP BY g", "42803"), ("SELECT count(DISTINCT n) OVER () FROM s", "0A000"),
        ("SELECT ntile(0) OVER () FROM s", "22014"), ("SELECT nth_value(n, 0) OVER () FROM s", "22016"), ("SELECT ntile('a'::text) OVER () FROM s", "42883"),
        ("SELECT sum(n) OVER (ROWS -1 PRECEDING) FROM s", "22013"), ("SELECT sum(n) OVER (ROWS NULL PRECEDING) FROM s", "22004"),
        ("SELECT sum(n) OVER (ROWS n PRECEDING) FROM s", "42P10"), ("SELECT sum(n) OVER (ROWS 1 FOLLOWING) FROM s", "42P20"),
        ("SELECT sum(n) OVER (ROWS UNBOUNDED FOLLOWING) FROM s", "42P20"), ("SELECT sum(n) OVER (ORDER BY n RANGE 1 PRECEDING) FROM s", "ok"),
        ("SELECT sum(n) OVER (ORDER BY n GROUPS CURRENT ROW) FROM s", "ok"), ("SELECT sum(n) OVER (w ORDER BY n) FROM s WINDOW w AS ()", "ok"),
        ("SELECT lag(n, 1, 'x'::text) OVER () FROM s", "42804"), ("SELECT sum(n) OVER (ROWS 9223372036854775807 PRECEDING) FROM s", "ok"),
        ("SELECT lag(n, -2147483648) OVER () FROM s", "ok"), ("SELECT lead(n, 2147483647) OVER () FROM s", "ok"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
}

/// Losowe ramki okien i operacje na zbiorach porównane z prostym liczeniem w Ruście.
#[test]
fn random_windows_and_sets_match_model() {
    let db = TempDb::with(&["CREATE TABLE t (id INT PRIMARY KEY, g INT, k INT, v INT)"]);
    let mut rng = Rng(4242);
    let mut rows: Vec<(i32, i32, i32, Option<i32>)> = Vec::new();
    for id in 0..120 {
        let v = (rng.below(5) > 0).then(|| rng.below(9) as i32 - 4);
        rows.push((id, rng.below(4) as i32, rng.below(12) as i32, v));
        let (_, g, k, v) = rows[id as usize];
        db.execute("INSERT INTO t VALUES ($1, $2, $3, $4)", &[id.into(), g.into(), k.into(), v.map_or(Value::Null, Value::from)]).unwrap();
    }
    let text = |v: Option<i64>| v.map_or("NULL".to_string(), |v| v.to_string());
    for _ in 0..400 {
        let range = rng.below(4) == 0;
        // brzeg jako przesunięcie względem wiersza; ±1000 = UNBOUNDED
        let mut edge = || match rng.below(if range { 2 } else { 4 }) {
            0 => 0,
            1 => 1000,
            _ => rng.below(7) as i64 - 3,
        };
        let (a, b) = (edge(), edge());
        let (from, to) = (if a == 1000 { -1000 } else { a }, b);
        if from > to || (from > 0 && to <= 0) || (from == 0 && to < 0) {
            continue;
        }
        let name = |e: i64| match e {
            -1000 => "UNBOUNDED PRECEDING".to_string(),
            1000 => "UNBOUNDED FOLLOWING".to_string(),
            0 => "CURRENT ROW".to_string(),
            e if e < 0 => format!("{} PRECEDING", -e),
            e => format!("{e} FOLLOWING"),
        };
        let (mode, order) = if range { ("RANGE", "k") } else { ("ROWS", "k, id") };
        let over = format!("OVER (PARTITION BY g ORDER BY {order} {mode} BETWEEN {} AND {})", name(from), name(to));
        let sql = format!("SELECT id, sum(v) {over}, count(v) {over}, min(v) {over}, max(v) {over}, sum(v::numeric) {over}, sum(v::float8) {over}, count(*) {over} FROM t ORDER BY id");
        let want: Vec<String> = rows
            .iter()
            .map(|r| {
                let mut part: Vec<_> = rows.iter().filter(|o| o.1 == r.1).collect();
                part.sort_by_key(|o| (o.2, o.0));
                let at = part.iter().position(|o| o.0 == r.0).unwrap() as i64;
                let inside = |(i, o): (usize, &&(i32, i32, i32, Option<i32>))| match range {
                    true => (from == -1000 || o.2 >= r.2) && (to == 1000 || o.2 <= r.2),
                    false => (from..=to).contains(&(i as i64 - at)),
                };
                let frame: Vec<_> = part.iter().enumerate().filter(|x| inside((x.0, x.1))).map(|x| x.1.3).collect();
                let vs: Vec<i64> = frame.iter().flatten().map(|v| i64::from(*v)).collect();
                let sum = text((!vs.is_empty()).then(|| vs.iter().sum()));
                let (min, max) = (text(vs.iter().min().copied()), text(vs.iter().max().copied()));
                format!("{}|{sum}|{}|{min}|{max}|{sum}|{sum}|{}", r.0, vs.len(), frame.len())
            })
            .collect();
        assert_eq!(show(&db, &sql).replace("|-0|", "|0|"), want.join("; "), "{sql}");
    }
    for _ in 0..600 {
        let mut sql = String::new();
        let mut total: Vec<i64> = Vec::new();
        for i in 0..1 + rng.below(4) {
            let (g, k) = (rng.below(4), rng.below(12));
            let list: Vec<i64> = rows.iter().filter(|r| r.1 as u64 == g && r.2 as u64 <= k).map(|r| r.3.map_or(99, i64::from)).collect();
            let part = format!("SELECT v FROM t WHERE g = {g} AND k <= {k}");
            if i == 0 {
                (sql, total) = (part, list);
                continue;
            }
            let (op, all) = (["UNION", "INTERSECT", "EXCEPT"][rng.below(3) as usize], rng.below(2) == 0);
            sql = format!("({sql}) {op}{} {part}", if all { " ALL" } else { "" });
            let mut rest = list.clone();
            let mut take = |v: &i64| match (all, rest.iter().position(|o| o == v)) {
                (_, None) => false,
                (true, Some(i)) => {
                    rest.remove(i);
                    true
                }
                _ => true,
            };
            match op {
                "UNION" => total.extend(&list),
                "INTERSECT" => total.retain(|v| take(v)),
                _ => total.retain(|v| !take(v)),
            }
            total.sort_unstable();
            if !all {
                total.dedup();
            }
        }
        total.sort_unstable();
        let want: Vec<String> = total.iter().map(|v| text((*v != 99).then_some(*v))).collect();
        assert_eq!(show(&db, &format!("{sql} ORDER BY v")), want.join("; "), "{sql}");
    }
}

#[test]
fn json_and_jsonb() {
    let mut db = TempDb::with(&[
        "CREATE TABLE d (id INT PRIMARY KEY, j JSONB, t JSON)",
        r#"INSERT INTO d VALUES
            (1, '{"name": "Ala", "tags": ["a", "b"], "age": 30, "addr": {"city": "Kraków"}}', '{"b": 1, "a": 2, "a": 3}'),
            (2, '{"name": "Ola", "tags": [], "age": 25.50, "x": null}', '[1, 2,   3]'),
            (3, '[1, "two", null, true]', '"tekst"'),
            (4, NULL, NULL)"#,
    ]);
    check(&db, &[
        // zapis tekstowy: jsonb porządkuje klucze i usuwa duplikaty, json zachowuje tekst
        ("SELECT j FROM d WHERE id = 1", r#"{"age": 30, "addr": {"city": "Kraków"}, "name": "Ala", "tags": ["a", "b"]}"#),
        ("SELECT t FROM d WHERE id = 1", r#"{"b": 1, "a": 2, "a": 3}"#),
        ("SELECT t::jsonb FROM d WHERE id = 1", r#"{"a": 3, "b": 1}"#),
        ("SELECT j->'age', j->>'age', j->'addr'->>'city' FROM d WHERE id = 2", "25.50|25.50|NULL"),
        ("SELECT j->>'name' FROM d WHERE j->>'age' = '30'", "Ala"),
        ("SELECT j->0, j->-1, j->>1, j->9 FROM d WHERE id = 3", "1|true|two|NULL"),
        ("SELECT j#>'{addr,city}', j#>>'{tags,1}' FROM d WHERE id = 1", r#""Kraków"|b"#),
        ("SELECT t->1, t->>0 FROM d WHERE id = 2", "2|1"),
        ("SELECT t->'a' FROM d WHERE id = 1", "3"),
        // zawieranie i istnienie kluczy
        (r#"SELECT id FROM d WHERE j @> '{"tags": ["b"]}' ORDER BY id"#, "1"),
        (r#"SELECT id FROM d WHERE '{"age": 25.5}' <@ j"#, "2"),
        ("SELECT id FROM d WHERE j ? 'x' ORDER BY id", "2"),
        ("SELECT id FROM d WHERE j ? 'two'", "3"),
        ("SELECT id FROM d WHERE j ?| '{x,addr}' ORDER BY id", "1; 2"),
        ("SELECT id FROM d WHERE j ?& '{name,addr}'", "1"),
        // zmiany dokumentu
        (r#"SELECT '{"a": 1}'::jsonb || '{"b": [2]}', '[1]'::jsonb || '2', '{"a": 1, "b": 2}'::jsonb - 'a'"#, r#"{"a": 1, "b": [2]}|[1, 2]|{"b": 2}"#),
        (r#"SELECT '[1, 2, 3]'::jsonb - 1, '{"a": {"b": 1, "c": 2}}'::jsonb #- '{a,b}'"#, r#"[1, 3]|{"a": {"c": 2}}"#),
        (r#"SELECT jsonb_set('{"a": [1, 2]}', '{a,0}', '"x"'), jsonb_insert('[1, 2]', '{1}', '9')"#, r#"{"a": ["x", 2]}|[1, 9, 2]"#),
        (r#"SELECT jsonb_set('{"a": 1}', '{b}', '2', false), jsonb_strip_nulls('{"a": null, "b": [null]}')"#, r#"{"a": 1}|{"b": [null]}"#),
        // budowanie i opis
        ("SELECT jsonb_build_object('a', 1, 'b', 'x', 'c', NULL), jsonb_build_array(1, 'a', true, NULL)", r#"{"a": 1, "b": "x", "c": null}|[1, "a", true, null]"#),
        ("SELECT json_build_object('b', 1, 'a', 2)", r#"{"b" : 1, "a" : 2}"#),
        ("SELECT to_jsonb(1.50), to_jsonb('a\"b'::text), to_jsonb(DATE '2026-12-09'), to_jsonb(NULL::int)", r#"1.50|"a\"b"|"2026-12-09"|NULL"#),
        ("SELECT jsonb_typeof(j), jsonb_array_length(j->'tags') FROM d ORDER BY id", "object|2; object|0; array|NULL; NULL|NULL"),
        ("SELECT json_typeof(t) FROM d WHERE id = 3", "string"),
        ("SELECT jsonb_extract_path(j, 'addr', 'city'), jsonb_extract_path_text(j, 'tags', '0') FROM d WHERE id = 1", r#""Kraków"|a"#),
        (r#"SELECT jsonb_pretty('{"a": [1]}')"#, "{\n    \"a\": [\n        1\n    ]\n}"),
        // rzutowania
        (r#"SELECT ('{"n": 12}'::jsonb->'n')::int + 1, ('true'::jsonb)::boolean"#, "13|true"),
        ("SELECT '1e2'::jsonb, '-0.0'::jsonb, '\"\\u00e9\"'::jsonb", "100|0.0|\"é\""),
        // agregaty
        ("SELECT jsonb_agg(id) FROM d", "[1, 2, 3, 4]"),
        ("SELECT jsonb_agg(j->'age') FROM d WHERE id IN (1, 4)", "[30, null]"),
        ("SELECT jsonb_object_agg(id, j->>'name') FROM d WHERE id < 3", r#"{"1": "Ala", "2": "Ola"}"#),
        ("SELECT jsonb_agg(id) FROM d WHERE id > 10", "NULL"),
        // kolejność i równość jsonb jak w PostgreSQL
        ("SELECT id FROM d ORDER BY j DESC NULLS LAST", "2; 1; 3; 4"),
        (r#"SELECT '{"a": 1.0}'::jsonb = '{"a": 1}', '[1, 2]'::jsonb < '[1, 3]'"#, "true|true"),
        ("SELECT count(DISTINCT j) FROM d", "3"),
    ]);
    // json nie ma równości ani kolejności
    for (sql, want) in [
        ("SELECT t FROM d ORDER BY t", "42883"),
        ("SELECT DISTINCT t FROM d", "42883"),
        ("SELECT t = t FROM d", "42883"),
        ("CREATE TABLE e (k JSON PRIMARY KEY)", "42704"),
        ("SELECT '{\"a\": 1'::jsonb", "22P02"),
        ("SELECT '\"\\u0000\"'::jsonb", "22P05"),
        ("SELECT ('\"x\"'::jsonb)::int", "22023"),
        ("SELECT jsonb_array_length('{}')", "22023"),
        ("SELECT jsonb_build_object('a')", "22023"),
        ("SELECT jsonb_set('[1]', '{a}', '1')", "22P02"),
        ("SELECT '{}'::jsonb -> true", "42883"),
        ("SELECT min(j) FROM d", "42883"),
        ("SELECT t FROM d GROUP BY t", "42883"),
        ("SELECT t FROM d UNION SELECT t FROM d", "42883"),
        ("SELECT t FROM d UNION ALL SELECT t FROM d", "ok"),
        ("SELECT count(DISTINCT t) FROM d", "42883"),
        ("SELECT row_number() OVER (PARTITION BY t) FROM d", "42883"),
        ("CREATE INDEX ON d (t)", "42704"),
        ("SELECT jsonb_agg(t) FROM d", "ok"),
        ("SELECT jsonb_agg(j->'age' ORDER BY id) FROM d", "ok"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    // jsonb w kluczu głównym, indeksie i UNIQUE
    db.execute("CREATE TABLE k (doc JSONB PRIMARY KEY, other JSONB UNIQUE)", &[]).unwrap();
    db.execute(r#"INSERT INTO k VALUES ('{"a": 1}', '1'), ('[2]', '2.0'), ('null', NULL)"#, &[]).unwrap();
    assert_eq!(code(&db, r#"INSERT INTO k VALUES ('{"a": 1.00}', '3')"#), "23505");
    assert_eq!(code(&db, "INSERT INTO k VALUES ('5', '2')"), "23505");
    check(&db, &[
        ("SELECT doc FROM k ORDER BY doc", r#"null; [2]; {"a": 1}"#),
        (r#"SELECT other FROM k WHERE doc = '{"a": 1.0}'"#, "1"),
        ("SELECT doc FROM k WHERE other = '2'", "[2]"),
    ]);
    // parametry i API
    let v = Value::Jsonb(jadeite::Jsonb::parse(r#"{"z": [1, {"y": true}]}"#).unwrap());
    db.execute("INSERT INTO d VALUES (5, $1, $2)", &[v.clone(), Value::Json(jadeite::Json::parse("[ 1 ]").unwrap())]).unwrap();
    let row = db.query("SELECT j, t, j->'z' FROM d WHERE id = 5", &[]).unwrap().next().unwrap().unwrap();
    assert_eq!((row[0].clone(), row[1].to_string(), row[2].to_string()), (v, "[ 1 ]".to_string(), r#"[1, {"y": true}]"#.to_string()));
    let rows = db.query("SELECT j ->> $1, j -> $2 FROM d WHERE id = 1", &[Value::Text("name".into()), Value::Integer(0)]).unwrap();
    assert_eq!(rows.map(|r| r.unwrap().values().iter().map(Value::to_string).collect::<Vec<_>>()).collect::<Vec<_>>(), [["Ala", "NULL"]]);
    db.reopen();
    check(&db, &[
        ("SELECT j->'z'->1->>'y', t FROM d WHERE id = 5", "true|[ 1 ]"),
        ("SELECT data_type FROM information_schema.columns WHERE table_name = 'd' ORDER BY ordinal_position", "integer; jsonb; json"),
    ]);
    db.check_integrity().unwrap();
}

/// Losowy dokument JSON jako tekst: małe słowniki kluczy i liczb, żeby często wypadały
/// równe wartości (także `1` i `1.0`) i podobne struktury.
fn random_json(r: &mut Rng, depth: u32) -> String {
    let leaf = depth == 0 || r.below(3) > 0;
    match r.below(if leaf { 5 } else { 7 }) {
        0 => "null".into(),
        1 => ["true", "false"][r.below(2) as usize].into(),
        2 => ["0", "1", "1.0", "-2", "2.50", "1e1", "10", "-0.5", "123456789012345678901"][r.below(9) as usize].into(),
        3 | 4 => ["\"\"", "\"a\"", "\"b\"", "\"ab\"", "\"\\u00e9\"", "\"a\\\"b\""][r.below(6) as usize].into(),
        5 => {
            let items: Vec<String> = (0..r.below(4)).map(|_| random_json(r, depth - 1)).collect();
            format!("[{}]", items.join(", "))
        }
        _ => {
            let items: Vec<String> = (0..r.below(4))
                .map(|_| format!("{}: {}", ["\"a\"", "\"b\"", "\"aa\"", "\"c\""][r.below(4) as usize], random_json(r, depth - 1)))
                .collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

/// Kolejność i równość `jsonb` są takie same przez indeks (klucz z `push_key`) i w pamięci (`compare`),
/// a zapis tekstowy wraca do tej samej wartości.
#[test]
fn random_jsonb_ordering_is_consistent() {
    let mut db = TempDb::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, j JSONB)",
        "CREATE TABLE b (id INT PRIMARY KEY, j JSONB)",
        "CREATE INDEX b_j ON b (j)",
    ]);
    let mut r = Rng(0x5eed_1234);
    let docs: Vec<String> = (0..400).map(|_| random_json(&mut r, 3)).collect();
    for (i, d) in docs.iter().enumerate() {
        for t in ["a", "b"] {
            db.execute(&format!("INSERT INTO {t} VALUES ($1, $2::jsonb)"), &[Value::Integer(i as i32), Value::Text(d.clone())])
                .map_err(|e| format!("{d}: {e}"))
                .unwrap();
        }
    }
    for round in 0..2 {
        let order = |t: &str| show(&db, &format!("SELECT id FROM {t} ORDER BY j, id LIMIT 1000"));
        let sorted = order("a");
        assert_eq!(sorted, order("b"));
        let plan = show(&db, "EXPLAIN SELECT id FROM b ORDER BY j, id LIMIT 10");
        assert!(!plan.contains("Sort"), "{plan}");
        // pozycja w kolejności zgadza się z `<` i `=` dla losowych par
        let rank: Vec<usize> = sorted.split("; ").map(|s| s.parse().unwrap()).collect();
        let pos = |id: usize| rank.iter().position(|&x| x == id).unwrap();
        for _ in 0..300 {
            let (x, y) = (r.below(400) as usize, r.below(400) as usize);
            let got = show(&db, &format!("SELECT x.j < y.j, x.j = y.j FROM a x, a y WHERE x.id = {x} AND y.id = {y}"));
            let (less, equal) = got.split_once('|').unwrap();
            if equal == "false" {
                assert_eq!(less == "true", pos(x) < pos(y), "{} vs {}", docs[x], docs[y]);
            }
            // równe wartości mają ten sam klucz w indeksie
            let count = |t: &str| show(&db, &format!("SELECT count(*) FROM {t} WHERE j = (SELECT j FROM a WHERE id = {x})"));
            assert_eq!(count("a"), count("b"));
        }
        assert_eq!(show(&db, "SELECT count(*) FROM a WHERE j::text::jsonb = j AND j @> j AND j <@ j"), "400");
        assert_eq!(show(&db, "SELECT count(DISTINCT j) FROM a"), show(&db, "SELECT count(*) FROM (SELECT DISTINCT j FROM b) s"));
        if round == 0 {
            db.reopen();
        }
    }
    db.check_integrity().unwrap();
}

#[test]
fn set_returning_functions_in_from() {
    let db = TempDb::with(&[
        "CREATE TABLE d (id INT PRIMARY KEY, j JSONB, n INT)",
        r#"INSERT INTO d VALUES (1, '{"tags": ["a", "b"]}', 2), (2, '{"tags": []}', 0), (3, '{}', 1), (4, NULL, NULL)"#,
        "CREATE TABLE nums (id INT PRIMARY KEY, sq BIGINT)",
        "INSERT INTO nums SELECT g, g * g FROM generate_series(1, 1000) g",
        "CREATE TABLE many (id INT PRIMARY KEY, k INT)",
        "INSERT INTO many SELECT g, g % 3 FROM generate_series(1, 3000) g",
    ]);
    check(&db, &[
        // generate_series
        ("SELECT * FROM generate_series(1, 3)", "1; 2; 3"),
        ("SELECT g FROM generate_series(1, 10, 3) g", "1; 4; 7; 10"),
        ("SELECT * FROM generate_series(5, 1, -2)", "5; 3; 1"),
        ("SELECT * FROM generate_series(3, 1)", ""),
        ("SELECT * FROM generate_series(1.5, 3)", "1.5; 2.5"),
        ("SELECT * FROM generate_series(0, 1, 0.25)", "0; 0.25; 0.50; 0.75; 1.00"),
        ("SELECT * FROM generate_series(2147483646, 2147483647)", "2147483646; 2147483647"),
        ("SELECT * FROM generate_series(2147483600, 2147483647, 40)", "2147483600; 2147483640"),
        ("SELECT * FROM generate_series(9223372036854775806, 9223372036854775807)", "9223372036854775806; 9223372036854775807"),
        ("SELECT * FROM generate_series(-9223372036854775807, -9223372036854775808, -1)", "-9223372036854775807; -9223372036854775808"),
        ("SELECT * FROM generate_series(2.5, 1, -0.5)", "2.5; 2.0; 1.5; 1.0"),
        ("SELECT * FROM generate_series(1, 1000000000000) LIMIT 3", "1; 2; 3"),
        ("SELECT * FROM generate_series(1, NULL)", ""),
        ("SELECT * FROM generate_series(1, '3')", "1; 2; 3"),
        ("SELECT generate_series.generate_series FROM generate_series(1, 2)", "1; 2"),
        ("SELECT * FROM generate_series(1, 3) WITH ORDINALITY AS t(v, n)", "1|1; 2|2; 3|3"),
        ("SELECT t.* FROM generate_series(4, 5) WITH ORDINALITY t", "4|1; 5|2"),
        ("SELECT * FROM generate_series(1, 10) g WHERE g > 8", "9; 10"),
        ("SELECT sum(g), count(*) FROM generate_series(1, 100000) g", "5000050000|100000"),
        ("SELECT count(*), sum(sq) FROM nums", "1000|333833500"),
        // unnest
        ("SELECT * FROM unnest(ARRAY[1, 2, NULL])", "1; 2; NULL"),
        (r#"SELECT u FROM unnest('{a,"b c",NULL, "NULL"}'::text[]) AS u"#, "a; b c; NULL; NULL"),
        ("SELECT * FROM unnest(ARRAY[1, 2], ARRAY['x']) AS t(n, s)", "1|x; 2|NULL"),
        ("SELECT * FROM unnest(ARRAY[]::int[])", ""),
        ("SELECT * FROM unnest(NULL::int[])", ""),
        ("SELECT * FROM unnest(CAST('{3,4}' AS bigint[])) WITH ORDINALITY", "3|1; 4|2"),
        ("SELECT x + 1 FROM unnest(ARRAY[1.5, 2]) x", "2.5; 3"),
        // jsonb i json
        (r#"SELECT value FROM jsonb_array_elements('[1, "a", null, {"b": 2}]')"#, r#"1; "a"; null; {"b": 2}"#),
        (r#"SELECT * FROM jsonb_array_elements_text('[1, "a", null, [2]]')"#, "1; a; NULL; [2]"),
        (r#"SELECT * FROM jsonb_each('{"b": 1, "aa": [2], "c": null}')"#, "b|1; c|null; aa|[2]"),
        (r#"SELECT key, value FROM jsonb_each_text('{"a": "x", "b": null}')"#, "a|x; b|NULL"),
        (r#"SELECT * FROM jsonb_object_keys('{"b": 1, "a": 2}')"#, "a; b"),
        (r#"SELECT * FROM json_each('{"b": 1, "a" : [2,  3], "b": 3}')"#, "b|1; a|[2,  3]; b|3"),
        (r#"SELECT * FROM json_array_elements('[1, {"x" :1}]') WITH ORDINALITY"#, r#"1|1; {"x" :1}|2"#),
        (r#"SELECT * FROM json_array_elements_text('["a", null]')"#, "a; NULL"),
        (r#"SELECT * FROM json_object_keys('{"b": 1, "a": 2, "b": 3}')"#, "b; a; b"),
        ("SELECT * FROM jsonb_array_elements(NULL)", ""),
        // LATERAL: argumenty z tabel po lewej
        ("SELECT d.id, e.value FROM d, jsonb_array_elements(d.j->'tags') e ORDER BY 1, 2", r#"1|"a"; 1|"b""#),
        ("SELECT d.id, t.value FROM d LEFT JOIN LATERAL jsonb_array_elements_text(j->'tags') t ON true ORDER BY 1, 2", "1|a; 1|b; 2|NULL; 3|NULL; 4|NULL"),
        ("SELECT id, x FROM d CROSS JOIN LATERAL generate_series(1, d.n) x ORDER BY 1, 2", "1|1; 1|2; 3|1"),
        ("SELECT id, x FROM d JOIN generate_series(1, d.n) x ON x > 1", "1|2"),
        ("SELECT a.id, b.x FROM d a, d c, generate_series(a.n, c.n) b(x) WHERE a.id = 1 AND c.id = 3", ""),
        ("SELECT a.id, c.id, x FROM d a, d c, generate_series(c.n, a.n) x WHERE a.id = 1 AND c.id = 3", "1|3|1; 1|3|2"),
        ("SELECT id, (SELECT count(*) FROM jsonb_array_elements(d.j->'tags')) FROM d ORDER BY id", "1|2; 2|0; 3|0; 4|0"),
        // funkcja w JOIN-ie, którego lewa strona nie zaczyna się od pierwszej kolumny wiersza
        ("SELECT x.id, a.id, g FROM d x JOIN (d a CROSS JOIN generate_series(1, a.n) g) ON x.id = a.id ORDER BY 1, 3", "1|1|1; 1|1|2; 3|3|1"),
        // duża tabela po lewej: funkcja wydaje się tańsza, ale nie może iść przed nią
        ("SELECT count(*), sum(g) FROM many m, generate_series(1, m.k) g", "3000|4000"),
        ("SELECT count(*) FROM many m JOIN generate_series(1, m.k) g ON g = m.k JOIN nums n ON n.id = m.id", "667"),
        // funkcja po lewej, tabela po prawej (szukanie po kluczu)
        ("SELECT n.sq FROM generate_series(10, 12) s JOIN nums n ON n.id = s", "100; 121; 144"),
        ("WITH s AS (SELECT * FROM generate_series(1, 3) v) SELECT sum(v) FROM s", "6"),
        ("SELECT * FROM generate_series(1, 2) UNION ALL SELECT * FROM unnest(ARRAY[7])", "1; 2; 7"),
    ]);
    // parametry i plan używany ponownie
    for n in [2, 4] {
        let rows = db.query("SELECT count(*) FROM generate_series(1, $1)", &[Value::Integer(n)]).unwrap();
        assert_eq!(rows.map(|r| r.unwrap()[0].clone()).collect::<Vec<_>>(), [Value::BigInt(n as i64)]);
    }
    let plan = show(&db, "EXPLAIN SELECT * FROM d, jsonb_array_elements(d.j) e");
    assert!(plan.contains("Function Scan on jsonb_array_elements"), "{plan}");
    // złączenie LATERAL to zawsze pętla, także gdy jest równość
    let plan = show(&db, "EXPLAIN SELECT * FROM d, generate_series(1, d.n) g WHERE g = d.id");
    assert!(plan.starts_with("Nested Loop") && !plan.contains("Hash"), "{plan}");
    for (sql, want) in [
        ("SELECT * FROM generate_series(1, 3, 0)", "22023"),
        ("SELECT * FROM generate_series('1', '3')", "42725"),
        ("SELECT * FROM generate_series(1.5::float8, 3)", "42883"),
        ("SELECT * FROM generate_series(1)", "42883"),
        // jak w PostgreSQL: dla dat krok (interval) jest obowiązkowy
        ("SELECT * FROM generate_series(DATE '2026-01-01', DATE '2026-02-01')", "42883"),
        ("SELECT * FROM unnest('{1}')", "42725"),
        ("SELECT * FROM unnest(ARRAY[])", "42P18"),
        ("SELECT * FROM d, unnest(d.n::int[])", "42846"),
        ("SELECT * FROM unnest(1)", "42883"),
        ("SELECT * FROM unnest('{1,x}'::int[])", "22P02"),
        ("SELECT * FROM jsonb_array_elements('{}')", "22023"),
        ("SELECT * FROM jsonb_array_elements('1')", "22023"),
        ("SELECT * FROM jsonb_each('[1]')", "22023"),
        ("SELECT * FROM jsonb_object_keys('[1]')", "22023"),
        ("SELECT * FROM json_each('[1]')", "22023"),
        ("SELECT * FROM jsonb_array_elements('[1]'::json)", "42883"),
        ("SELECT * FROM json_each('{\"a\": 1')", "22P02"),
        ("SELECT * FROM d RIGHT JOIN generate_series(1, d.n) x ON true", "42P10"),
        ("SELECT * FROM generate_series(1, x.n) g, d x", "42P01"),
        ("SELECT * FROM generate_series(1, 2) AS t(a, b)", "42P10"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    db.check_integrity().unwrap();
}

/// LATERAL `generate_series` z losowymi granicami, krokiem, rodzajem JOIN-a i warunkami,
/// porównane z wynikiem policzonym wprost.
#[test]
fn random_lateral_functions_match_model() {
    let mut db = TempDb::with(&["CREATE TABLE t (id INT PRIMARY KEY, lo INT, hi INT, step INT)"]);
    let mut r = Rng(0xfeed_beef);
    type Bounds = (i32, Option<i64>, Option<i64>, Option<i64>);
    let mut rows: Vec<Bounds> = Vec::new();
    let nullable = |r: &mut Rng, v: i64| if r.below(10) == 0 { None } else { Some(v) };
    for id in 0..150 {
        let (lo, hi, step) = (r.below(20) as i64 - 5, r.below(20) as i64 - 5, [-3, -1, 1, 2, 5][r.below(5) as usize]);
        let (lo, hi, step) = (nullable(&mut r, lo), nullable(&mut r, hi), nullable(&mut r, step));
        rows.push((id, lo, hi, step));
        let v = |x: Option<i64>| x.map_or(Value::Null, |x| Value::Integer(x as i32));
        db.execute("INSERT INTO t VALUES ($1, $2, $3, $4)", &[Value::Integer(id), v(lo), v(hi), v(step)]).unwrap();
    }
    for round in 0..300 {
        if round == 150 {
            db.reopen();
        }
        let left = r.below(2) == 0;
        let even = r.below(2) == 0;
        let min_v = r.below(15) as i64 - 5;
        let max_id = r.below(160) as i32;
        let join = if left { "LEFT JOIN" } else { "JOIN" };
        let on = if even { "g.v % 2 = 0" } else { "true" };
        let sql = format!(
            "SELECT t.id, g.v, g.o FROM t {join} generate_series(t.lo, t.hi, t.step) WITH ORDINALITY g(v, o) ON {on} \
             WHERE t.id < {max_id} AND (g.v IS NULL OR g.v >= {min_v}) ORDER BY 1, 3"
        );
        let mut want = Vec::new();
        for &(id, lo, hi, step) in rows.iter().filter(|r| r.0 < max_id) {
            let mut found = Vec::new();
            if let (Some(lo), Some(hi), Some(step)) = (lo, hi, step) {
                let mut v = lo;
                let mut o = 0;
                while (step > 0 && v <= hi) || (step < 0 && v >= hi) {
                    o += 1;
                    if !even || v % 2 == 0 {
                        found.push(format!("{id}|{v}|{o}"));
                    }
                    v += step;
                }
            }
            if found.is_empty() && left {
                found.push(format!("{id}|NULL|NULL"));
            }
            // WHERE po złączeniu: wiersz z NULL-ami przechodzi, reszta tylko z v >= min_v
            want.extend(found.into_iter().filter(|s| {
                let v = s.split('|').nth(1).unwrap();
                v == "NULL" || v.parse::<i64>().unwrap() >= min_v
            }));
        }
        assert_eq!(show(&db, &sql), want.join("; "), "{sql}");
    }
}

#[test]
fn expression_and_partial_indexes() {
    let mut db = TempDb::with(&[
        "CREATE TABLE u (id INT PRIMARY KEY, email TEXT, n INT)",
        "INSERT INTO u SELECT g, 'User' || g || '@X.com', g % 10 FROM generate_series(1, 2000) g",
        "CREATE UNIQUE INDEX u_email_ci ON u (lower(email))",
        "CREATE INDEX ON u ((n * 2), id)",
        "CREATE TABLE doc (id INT PRIMARY KEY, body JSONB)",
        r#"INSERT INTO doc SELECT g, jsonb_build_object('email', 'd' || g, 'n', g % 50, 'tags', jsonb_build_array('t' || (g % 3))) FROM generate_series(1, 2000) g"#,
        "CREATE INDEX doc_email ON doc ((body->>'email'))",
        "CREATE INDEX ON doc (((body->>'n')::int))",
        "CREATE TABLE acct (id INT PRIMARY KEY, email TEXT, deleted_at DATE, status TEXT)",
        "CREATE UNIQUE INDEX ON acct (email) WHERE deleted_at IS NULL",
        "CREATE INDEX open_acct ON acct (id) WHERE status = 'open'",
        "INSERT INTO acct SELECT g, 'a' || (g % 500), CASE WHEN g > 500 THEN DATE '2026-01-01' END, CASE WHEN g % 100 = 0 THEN 'open' ELSE 'closed' END FROM generate_series(1, 2000) g",
    ]);
    fn plan(db: &Db, sql: &str) -> String {
        show(db, &format!("EXPLAIN {sql}"))
    }
    fn uses(db: &Db, sql: &str, index: &str) {
        let p = plan(db, sql);
        assert!(p.contains(&format!("using {index}")), "{sql}: {p}");
    }
    // nazwy jak w PostgreSQL
    check(&db, &[("SELECT 1", "1")]);
    assert_eq!(code(&db, "DROP INDEX u_expr_id_idx"), "ok");
    db.execute("CREATE INDEX ON u ((n * 2), id)", &[]).unwrap();
    for (sql, want) in [
        ("SELECT id FROM u WHERE lower(email) = 'user7@x.com'", "7"),
        ("SELECT count(*) FROM u WHERE n * 2 = 8", "200"),
        ("SELECT id FROM u WHERE n * 2 = 8 AND id < 30", "4; 14; 24"),
        ("SELECT id FROM doc WHERE body->>'email' = 'd42'", "42"),
        ("SELECT count(*) FROM doc WHERE (body->>'n')::int BETWEEN 3 AND 4", "80"),
        ("SELECT id FROM acct WHERE email = 'a7' AND deleted_at IS NULL", "7"),
        ("SELECT id FROM acct WHERE status = 'open' AND id > 1500", "1600; 1700; 1800; 1900; 2000"),
    ] {
        assert_eq!(show(&db, sql), want, "{sql}");
    }
    uses(&db, "SELECT id FROM u WHERE lower(email) = 'user7@x.com'", "u_email_ci");
    uses(&db, "SELECT id FROM u WHERE n * 2 = 8 AND id < 30", "u_expr_id_idx");
    uses(&db, "SELECT id FROM doc WHERE body->>'email' = 'd42'", "doc_email");
    uses(&db, "SELECT count(*) FROM doc WHERE (body->>'n')::int BETWEEN 3 AND 4", "doc_int4_idx");
    uses(&db, "SELECT id FROM acct WHERE email = 'a7' AND deleted_at IS NULL", "acct_email_idx");
    uses(&db, "SELECT id FROM acct WHERE 'open' = status AND id > 1500", "open_acct");
    // indeks częściowy tylko, gdy warunek zapytania gwarantuje jego warunek
    assert!(!plan(&db, "SELECT id FROM acct WHERE email = 'a7'").contains("acct_email_idx"));
    assert!(!plan(&db, "SELECT id FROM acct WHERE id > 1500").contains("open_acct"));
    // ORDER BY wyrażenia z indeksu bez sortowania
    let p = plan(&db, "SELECT id FROM u ORDER BY lower(email) LIMIT 3");
    assert!(p.contains("u_email_ci") && !p.contains("Sort"), "{p}");
    check(&db, &[("SELECT id FROM u ORDER BY lower(email) LIMIT 3", "1000; 1001; 1002")]);
    // unikalność wyrażenia i indeksu częściowego
    let e = sql_error(db.execute("INSERT INTO u VALUES (9999, 'USER5@x.COM', 1)", &[]));
    assert_eq!((e.code, e.message.as_str()), ("23505", "duplicate key value violates unique constraint \"u_email_ci\""));
    assert_eq!(e.detail.as_deref(), Some("Key (lower(email))=(user5@x.com) already exists."));
    assert_eq!(code(&db, "INSERT INTO acct VALUES (3000, 'a1', DATE '2026-02-01', 'x')"), "ok");
    assert_eq!(code(&db, "INSERT INTO acct VALUES (3001, 'a1', NULL, 'x')"), "23505");
    assert_eq!(code(&db, "UPDATE acct SET deleted_at = NULL WHERE id = 3000"), "23505");
    assert_eq!(code(&db, "UPDATE acct SET deleted_at = DATE '2026-03-01' WHERE id = 1"), "ok");
    assert_eq!(code(&db, "UPDATE acct SET deleted_at = NULL WHERE id = 3000"), "ok");
    check(&db, &[("SELECT id FROM acct WHERE email = 'a1' AND deleted_at IS NULL", "3000")]);
    assert_eq!(code(&db, "CREATE UNIQUE INDEX ON acct (email)"), "23505");
    let e = sql_error(db.execute("CREATE UNIQUE INDEX bad ON u ((n % 3))", &[]));
    assert_eq!((e.code, e.detail.as_deref()), ("23505", Some("Key (n % 3)=(0) is duplicated.")));
    // błędy jak w PostgreSQL
    for (sql, want) in [
        ("CREATE INDEX ON u ((now()))", "42P17"),
        ("CREATE INDEX ON u (gen_random_uuid())", "42P17"),
        ("CREATE INDEX ON u (id) WHERE n > extract_nothing(1)", "42883"),
        ("CREATE INDEX ON u (((SELECT 1)))", "0A000"),
        ("CREATE INDEX ON u (id) WHERE id > (SELECT 1)", "0A000"),
        ("CREATE INDEX ON u ((email::json))", "42704"),
        ("CREATE INDEX ON u (nosuch(email))", "42883"),
        ("CREATE INDEX ON u ((email || x))", "42703"),
        ("CREATE INDEX ON u (id) WHERE n", "42804"),
        ("CREATE INDEX ON u (id) WHERE now() > DATE '2020-01-01'", "42P17"),
        ("CREATE INDEX ON u ((sum(n)))", "42803"),
        ("CREATE INDEX ON doc (((body->>'email')::int))", "22P02"),
        ("CREATE TABLE r (e TEXT REFERENCES acct (email))", "42830"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    // nowy wiersz, dla którego wyrażenie indeksu daje błąd
    assert_eq!(code(&db, r#"INSERT INTO doc VALUES (5000, '{"n": "x"}')"#), "22P02");
    // zmiana nazwy i typu kolumny, ponowne otwarcie
    db.execute("ALTER TABLE u RENAME COLUMN email TO mail", &[]).unwrap();
    db.execute("ALTER TABLE u ALTER COLUMN n TYPE bigint", &[]).unwrap();
    db.reopen();
    uses(&db, "SELECT id FROM u WHERE lower(mail) = 'user7@x.com'", "u_email_ci");
    check(&db, &[("SELECT id FROM u WHERE lower(mail) = 'user7@x.com'", "7"), ("SELECT count(*) FROM u WHERE n * 2 = 8", "200")]);
    let e = sql_error(db.execute("INSERT INTO u VALUES (9999, 'USER5@x.COM', 1)", &[]));
    assert_eq!(e.detail.as_deref(), Some("Key (lower(mail))=(user5@x.com) already exists."));
    // usunięcie kolumny usuwa indeksy, które jej używają
    db.execute("ALTER TABLE u DROP COLUMN mail", &[]).unwrap();
    assert_eq!(code(&db, "DROP INDEX u_email_ci"), "42704");
    uses(&db, "SELECT id FROM u WHERE n * 2 = 8 AND id < 30", "u_expr_id_idx");
    check(&db, &[("SELECT id FROM u WHERE n * 2 = 8 AND id < 30", "4; 14; 24")]);
    db.execute("DELETE FROM acct WHERE id % 3 = 0", &[]).unwrap();
    db.execute("UPDATE doc SET body = body || '{\"n\": 7}' WHERE id < 100", &[]).unwrap();
    check(&db, &[("SELECT count(*) FROM doc WHERE (body->>'n')::int = 7", "137")]);
    db.check_integrity().unwrap();
}

/// Warunek indeksu częściowego jak WHERE: NULL = fałsz (wiersz bez wpisu), a zapytanie może użyć
/// indeksu tylko wtedy, gdy jego warunek naprawdę gwarantuje warunek indeksu.
#[test]
fn partial_index_predicates_follow_three_valued_logic() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, x INT, y INT, flag BOOLEAN)",
        "CREATE UNIQUE INDEX t_once ON t (x) WHERE flag",
        "CREATE INDEX t_y ON t (y) WHERE x IS NOT NULL",
        "CREATE INDEX t_known ON t (y) WHERE flag IS NOT NULL",
        "INSERT INTO t VALUES (1, 5, 1, NULL), (2, 5, 1, NULL), (3, 5, 1, true), (4, NULL, 1, false), (5, 7, 1, false)",
        "INSERT INTO t SELECT g, g, g, g % 2 = 0 FROM generate_series(100, 2100) g",
    ]);
    // flag = NULL nie spełnia warunku, więc nie ma wpisu i nie łamie UNIQUE
    assert_eq!(code(&db, "INSERT INTO t VALUES (6, 5, 2, true)"), "23505");
    db.execute("INSERT INTO t VALUES (6, 5, 2, NULL)", &[]).unwrap();
    check(&db, &[
        // porównanie y nie mówi nic o x
        ("SELECT id FROM t WHERE y = 1 ORDER BY id", "1; 2; 3; 4; 5"),
        ("SELECT id FROM t WHERE y = 1 AND x > 0 ORDER BY id", "1; 2; 3; 5"),
        // IS NOT TRUE przepuszcza NULL, IS TRUE – nie
        ("SELECT id FROM t WHERE y = 1 AND flag IS NOT TRUE ORDER BY id", "1; 2; 4; 5"),
        ("SELECT id FROM t WHERE y = 1 AND flag IS FALSE ORDER BY id", "4; 5"),
    ]);
    let uses = |db: &Db, sql: &str, index: &str| show(db, &format!("EXPLAIN {sql}")).contains(&format!("using {index}"));
    assert!(!uses(&db, "SELECT id FROM t WHERE y = 1", "t_y"));
    assert!(uses(&db, "SELECT id FROM t WHERE y = 1 AND x > 0", "t_y"));
    assert!(!uses(&db, "SELECT id FROM t WHERE y = 1 AND flag IS NOT TRUE", "t_known"));
    assert!(uses(&db, "SELECT id FROM t WHERE y = 1 AND flag IS FALSE", "t_known"));
    db.check_integrity().unwrap();
}

/// Indeks częściowy przydaje się też wtedy, gdy warunek zapytania jest ostrzejszy niż warunek indeksu.
#[test]
fn partial_index_follows_from_a_stronger_condition() {
    let cases: &[(&str, &[&str], &[&str])] = &[
        (
            "x > 5",
            &["x > 10", "x > 5", "x >= 6", "x = 7", "10 < x", "x IN (6, 7)", "x BETWEEN 6 AND 9", "x > 5.5", "x = 6 OR x > 100", "(x > 7 AND y > 0)", "x = 2 + 5"],
            &["x > 4", "x >= 5", "x < 10", "x <> 7", "x IN (5, 6)", "x BETWEEN 5 AND 9", "y > 10", "x = 6 OR y = 1", "x > NULL", "NOT (x > 10)", "x IS NOT NULL"],
        ),
        ("x <= 5", &["x < 5", "x <= 5", "x < 3", "x = 5", "x BETWEEN 1 AND 5"], &["x < 6", "x <= 6", "x = 6", "x > 1"]),
        ("x <> 5", &["x > 5", "x < 5", "x = 4", "5 <> x", "x IN (4, 6)", "x >= 6"], &["x >= 5", "x <= 5", "x > 4", "x <> 4", "x IN (4, 5)"]),
        ("x IN (1, 2, 3)", &["x = 2", "x IN (1, 3)", "x = 1 OR x = 3"], &["x = 4", "x IN (1, 4)", "x < 3", "x >= 1 AND x <= 3"]),
        ("x NOT IN (1, 2)", &["x = 3", "x > 2", "x < 1", "x IN (3, 4)"], &["x > 1", "x = 2", "x <> 1"]),
        ("x BETWEEN 1 AND 10", &["x BETWEEN 2 AND 9", "x > 1 AND x < 5", "x = 10"], &["x > 1", "x BETWEEN 0 AND 9"]),
        ("x > 5 AND y > 0", &["x > 6 AND y > 1", "x = 6 AND y = 1"], &["x > 6", "y > 1"]),
        ("x < 0 OR x > 5", &["x < -1", "x > 6", "x = 6 OR x = -3"], &["x > 4", "x = 0 OR x = 6"]),
        ("s > 'b'", &["s > 'c'", "s = 'bb'", "s >= 'c'"], &["s > 'a'", "s COLLATE \"pl-x-icu\" > 'c'"]),
        ("lower(s) = 'a'", &["lower(s) = 'a'"], &["s = 'a'", "lower(s) = 'b'"]),
        ("big > 9007199254740992", &["big > 9007199254740995"], &["big > 9007199254740993::float8"]),
    ];
    for (condition, yes, no) in cases {
        let db = TempDb::with(&[
            "CREATE TABLE t (id INT PRIMARY KEY, x INT, y INT, s TEXT, big BIGINT, k INT)",
            &format!("CREATE INDEX part ON t (k) WHERE {condition}"),
            "INSERT INTO t SELECT g, g % 20 - 5, g % 7, chr(97 + g % 5) || CASE g % 3 WHEN 0 THEN '' ELSE 'b' END, 9007199254740990 + g % 10, g FROM generate_series(1, 2000) g",
        ]);
        for (list, want) in [(yes, true), (no, false)] {
            for q in *list {
                let sql = format!("SELECT id FROM t WHERE k = 40 AND ({q})");
                assert_eq!(show(&db, &format!("EXPLAIN {sql}")).contains("using part"), want, "WHERE {condition} <- {q}");
                assert_eq!(show(&db, &sql), show(&db, &sql.replace("k = 40", "k + 0 = 40")), "{sql}");
            }
        }
    }
    // wartość parametru jest znana dopiero przy wykonaniu, a plan z pamięci nie może zapamiętać wyboru
    let db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, x INT, k INT)",
        "CREATE INDEX part ON t (k) WHERE x > 5",
        "INSERT INTO t SELECT g, g % 10, g % 100 FROM generate_series(1, 3000) g",
    ]);
    for (limit, want) in [(7, 30), (3, 30), (8, 30), (9, 0)] {
        for _ in 0..3 {
            let n = db.query("SELECT id FROM t WHERE k = 19 AND x > $1", &[Value::Integer(limit)]).unwrap().count();
            assert_eq!(n, if want == 30 { 30 } else { 0 }, "{limit}");
        }
    }
}

/// Losowe zmiany i zapytania na dwóch takich samych tabelach: z indeksami na wyrażeniach
/// i częściowymi oraz bez indeksów. Wyniki muszą być równe, a indeksy zgodne z wierszami.
/// `real` i `char(n)` w kluczach i indeksach: te same zmiany i zapytania na tabeli bez indeksów i z nimi.
#[test]
fn random_real_and_char_keys_match_plain_table() {
    let mut db = TempDb::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, r REAL, c CHAR(3))",
        "CREATE TABLE b (id INT PRIMARY KEY, r REAL, c CHAR(3))",
        "CREATE INDEX b_r ON b (r)",
        "CREATE INDEX b_c ON b (c, r)",
        "CREATE TABLE k (c CHAR(3) PRIMARY KEY, r REAL)",
    ]);
    let reals = ["0.1", "0.5", "-0.0", "1e-40", "'NaN'", "'Infinity'", "'-Infinity'", "1", "2.5", "16777217", "NULL", "0.1::real"];
    let chars = ["''", "'a'", "'a '", "'ab'", "'ą'", "'b'", "'a'||chr(1)", "NULL", "'abc'"];
    let bounds = ["0.1", "0.1::real", "'0.1'", "0.5::float8", "1", "0", "'NaN'", "16777216", "2.5::numeric"];
    let mut r = Rng(0x5eed_f10a7);
    let mut by_index = 0;
    for round in 0..2000 {
        if round % 700 == 699 {
            db.reopen();
        }
        let pick = |r: &mut Rng, list: &[&'static str]| list[r.below(list.len() as u64) as usize];
        let (id, real, ch) = (r.below(200), pick(&mut r, &reals), pick(&mut r, &chars));
        let change = match r.below(4) {
            0 | 1 => format!("INSERT INTO {{t}} VALUES ({id}, {real}, {ch})"),
            2 => format!("UPDATE {{t}} SET r = {real}, c = {ch} WHERE id % 11 = {}", r.below(11)),
            _ => format!("DELETE FROM {{t}} WHERE id = {id}"),
        };
        assert_eq!(code(&db, &change.replace("{t}", "a")), code(&db, &change.replace("{t}", "b")), "{change}");
        // klucz główny char(3): 'a' i 'a ' to ten sam klucz
        let key_change = format!("INSERT INTO k VALUES ({}, {real})", if ch == "NULL" { "'z'" } else { ch });
        let _ = code(&db, &key_change);
        let (op, bound) = (pick(&mut r, &["<", "<=", "=", ">=", ">", "<>"]), pick(&mut r, &bounds));
        let query = match r.below(5) {
            0 => format!("SELECT id FROM {{t}} WHERE r {op} {bound} ORDER BY id"),
            1 => format!("SELECT id FROM {{t}} WHERE c {op} {ch} ORDER BY id"),
            2 => format!("SELECT id FROM {{t}} WHERE c = {ch} AND r {op} {bound} ORDER BY id"),
            3 => format!("SELECT r, id FROM {{t}} ORDER BY r DESC, id LIMIT {}", 1 + r.below(5)),
            _ => format!("SELECT c, id FROM {{t}} WHERE c IS NOT NULL ORDER BY c, id LIMIT {}", 1 + r.below(5)),
        };
        let (qa, qb) = (query.replace("{t}", "a"), query.replace("{t}", "b"));
        assert_eq!(show(&db, &qa), show(&db, &qb), "{query}");
        by_index += usize::from(show(&db, &format!("EXPLAIN {qb}")).contains("Index Scan"));
        if round % 400 == 0 {
            db.check_integrity().unwrap();
            // k: klucz równy dla 'a' i 'a ', kolejność jak porównanie char (bez spacji na końcu)
            let keys = show(&db, "SELECT c || '#' FROM k ORDER BY c");
            let by_value = show(&db, "SELECT c || '#' FROM (SELECT c FROM k) s ORDER BY c || ''");
            assert_eq!(keys, by_value);
        }
    }
    db.check_integrity().unwrap();
    assert!(by_index > 300, "{by_index}");
}

#[test]
fn random_expression_indexes_match_plain_table() {
    let mut db = TempDb::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, x INT, s TEXT, flag BOOLEAN, j JSONB)",
        "CREATE TABLE b (id INT PRIMARY KEY, x INT, s TEXT, flag BOOLEAN, j JSONB)",
        "CREATE INDEX b_mod ON b ((x % 7), id)",
        "CREATE INDEX b_lower ON b (lower(s))",
        "CREATE INDEX b_flag ON b (x) WHERE flag",
        "CREATE INDEX b_notnull ON b (s) WHERE x IS NOT NULL",
        "CREATE INDEX b_json ON b ((j->>'k'), ((j->>'n')::int))",
        "CREATE UNIQUE INDEX b_once ON b (x) WHERE s = 'one'",
    ]);
    let mut r = Rng(0xabc_def);
    let mut by_index = 0;
    for round in 0..1500 {
        if round % 500 == 499 {
            db.reopen();
        }
        let id = r.below(300);
        let x = if r.below(8) == 0 { "NULL".to_string() } else { (r.below(60) as i64 - 10).to_string() };
        let s = ["'one'", "'Two'", "'TWO'", "'three'", "NULL", "'x'"][r.below(6) as usize];
        let flag = ["true", "false", "NULL"][r.below(3) as usize];
        let j = format!("'{{\"k\": \"{}\", \"n\": {}}}'", ["a", "b", "c"][r.below(3) as usize], r.below(5));
        let change = match r.below(4) {
            0 | 1 => format!("INSERT INTO {{t}} VALUES ({id}, {x}, {s}, {flag}, {j})"),
            2 => format!("UPDATE {{t}} SET x = {x}, s = {s}, flag = {flag} WHERE id % 13 = {}", r.below(13)),
            _ => format!("DELETE FROM {{t}} WHERE id = {id}"),
        };
        let (ra, rb) = (code(&db, &change.replace("{t}", "a")), code(&db, &change.replace("{t}", "b")));
        // b ma dodatkowo UNIQUE (x) dla s = 'one' – jedyny dopuszczalny powód różnicy
        if ra != rb {
            assert_eq!((ra.as_str(), rb.as_str()), ("ok", "23505"), "{change}");
            let undo = change.replace("{t}", "a");
            assert!(undo.starts_with("INSERT") || undo.starts_with("UPDATE"), "{undo}");
            // przywróć zgodność: powtórz zmianę w b nie da się, więc cofnij w a przez skopiowanie b
            db.execute("DELETE FROM a", &[]).unwrap();
            db.execute("INSERT INTO a SELECT * FROM b", &[]).unwrap();
        }
        let k = r.below(60) as i64 - 10;
        let query = match r.below(6) {
            0 => format!("SELECT id FROM {{t}} WHERE x % 7 = {} ORDER BY id", k % 7),
            1 => format!("SELECT id FROM {{t}} WHERE lower(s) = {} ORDER BY id", ["'two'", "'one'", "'x'"][r.below(3) as usize]),
            2 => format!("SELECT id, x FROM {{t}} WHERE flag AND x > {k} ORDER BY x, id"),
            3 => format!("SELECT id FROM {{t}} WHERE s = 'TWO' AND x IS NOT NULL AND x < {k} ORDER BY id"),
            4 => format!("SELECT id FROM {{t}} WHERE j->>'k' = 'b' AND (j->>'n')::int >= {} ORDER BY id", k.rem_euclid(5)),
            _ => format!("SELECT id FROM {{t}} WHERE x = {k} AND s = 'one'"),
        };
        assert_eq!(show(&db, &query.replace("{t}", "a")), show(&db, &query.replace("{t}", "b")), "{query}");
        by_index += usize::from(show(&db, &format!("EXPLAIN {}", query.replace("{t}", "b"))).contains("Index Scan"));
        if round % 250 == 0 {
            db.check_integrity().unwrap();
        }
    }
    db.check_integrity().unwrap();
    assert!(by_index > 500, "{by_index}");
}

#[test]
fn indexes_are_listed_with_parts_and_predicates() {
    let db = TempDb::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, e TEXT UNIQUE, n INT)",
        "CREATE INDEX a_lower ON a (lower(e), n) WHERE n > 0",
        "CREATE TABLE b (x INT)",
        "CREATE TABLE g (id INT PRIMARY KEY, v TSVECTOR, j JSONB)",
        "CREATE INDEX g_v ON g USING gin (v)",
        "CREATE INDEX g_j ON g USING gin ((j->'o') jsonb_path_ops) WHERE id > 0",
    ]);
    let col = |c: &str| IndexPart::Column(c.into());
    let view = |list: Vec<IndexInfo>| {
        list.into_iter()
            .map(|i| (i.schema, i.table, i.name, i.unique, i.primary, i.parts, i.options, i.predicate, i.method))
            .collect::<Vec<_>>()
    };
    let expected = vec![
        ("public".into(), "a".into(), "a_pkey".into(), true, true, vec![col("id")], vec![KeyOpt::ASC], None, IndexMethod::BTree),
        ("public".into(), "a".into(), "a_e_key".into(), true, false, vec![col("e")], vec![KeyOpt::ASC], None, IndexMethod::BTree),
        (
            "public".into(),
            "a".into(),
            "a_lower".into(),
            false,
            false,
            vec![IndexPart::Expression("lower(e)".into()), col("n")],
            vec![KeyOpt::ASC; 2],
            Some("n > 0".into()),
            IndexMethod::BTree,
        ),
        ("public".into(), "g".into(), "g_pkey".into(), true, true, vec![col("id")], vec![KeyOpt::ASC], None, IndexMethod::BTree),
        (
            "public".into(),
            "g".into(),
            "g_v".into(),
            false,
            false,
            vec![col("v")],
            vec![KeyOpt::ASC],
            None,
            IndexMethod::Gin { opclass: "tsvector_ops".into() },
        ),
        (
            "public".into(),
            "g".into(),
            "g_j".into(),
            false,
            false,
            vec![IndexPart::Expression("j->'o'".into())],
            vec![KeyOpt::ASC],
            Some("id > 0".into()),
            IndexMethod::Gin { opclass: "jsonb_path_ops".into() },
        ),
    ];
    assert_eq!(view(db.indexes().unwrap()), expected);
    assert_eq!(view(db.read().indexes().unwrap()), expected);

    // transakcja widzi własne zmiany schematu, inni – dopiero po commit
    let mut tx = db.begin().unwrap();
    tx.execute("CREATE INDEX b_x ON b (x)", &[]).unwrap();
    assert_eq!(tx.indexes().unwrap().len(), 7);
    assert_eq!(db.indexes().unwrap().len(), 6);
    tx.rollback();
    assert_eq!(view(db.indexes().unwrap()), expected);
}

#[test]
fn intervals_like_postgres() {
    let db = TempDb::new();
    for (sql, out) in [
        ("SELECT interval '1 day' + interval '2 hours'", "1 day 02:00:00"),
        ("SELECT '1 year 2 months 3 days 04:05:06.5'::interval", "1 year 2 mons 3 days 04:05:06.5"),
        ("SELECT interval 'P1DT2H', interval '2 weeks ago', interval '1-2'", "1 day 02:00:00|-14 days|1 year 2 mons"),
        ("SELECT interval '5' hour, interval '1:30' minute to second, '1.5'::interval(0)", "05:00:00|00:01:30|00:00:02"),
        // 31 stycznia + miesiąc = koniec lutego; data + interwał to timestamp
        ("SELECT date '2024-01-31' + interval '1 month'", "2024-02-29 00:00:00"),
        ("SELECT timestamp '2024-03-31 10:00' - interval '1 month'", "2024-02-29 10:00:00"),
        ("SELECT interval '1 day' + timestamptz '2024-01-01 00:00+00'", "2024-01-02 00:00:00+00"),
        ("SELECT timestamp '2024-01-01 10:00' + '90 minutes'", "2024-01-01 11:30:00"),
        ("SELECT timestamptz '2024-03-01 01:00+00' - timestamptz '2024-01-01 00:00+00'", "60 days 01:00:00"),
        ("SELECT timestamp '2024-01-01' - date '2024-01-03'", "-2 days"),
        ("SELECT date '2024-03-01' - date '2024-01-01'", "60"),
        ("SELECT time '23:00' + interval '2 hours', time '10:00' - time '08:30'", "01:00:00|01:30:00"),
        ("SELECT interval '1 hour' * 2.5, 2 * interval '1 mon', interval '1 day' / 3", "02:30:00|2 mons|08:00:00"),
        ("SELECT -interval '1 day 2 hours', +interval '1 day'", "-1 days -02:00:00|1 day"),
        ("SELECT interval '1 day' = interval '24 hours', interval '1 mon' > interval '29 days'", "true|true"),
        ("SELECT interval '25 hours'::time, time '10:00'::interval, interval '1 day'::text", "01:00:00|10:00:00|1 day"),
        ("SELECT justify_hours(interval '27 hours'), justify_days(interval '35 days'), justify_interval(interval '1 mon -1 hour')",
         "1 day 03:00:00|1 mon 5 days|29 days 23:00:00"),
        ("SELECT age(timestamp '2001-04-10', timestamp '1957-06-13')", "43 years 9 mons 27 days"),
        ("SELECT extract(epoch FROM interval '1 day 1 hour'), extract(hour FROM interval '25 hours'), date_part('second', interval '1.5 seconds')",
         "90000.000000|25|1.5"),
        ("SELECT extract(month FROM interval '14 months'), extract(year FROM interval '14 months'), extract(epoch FROM interval '1 year')",
         "2|1|31557600.000000"),
        ("SELECT date_trunc('hour', interval '1 day 02:34:56'), date_trunc('year', interval '14 months 3 days')", "1 day 02:00:00|1 year"),
        ("SELECT make_interval(1, 2, 3, 4, 5, 6, 7.5), make_interval(), make_interval(0, 0, 0, 1)",
         "1 year 2 mons 25 days 05:06:07.5|00:00:00|1 day"),
        ("SELECT to_jsonb(interval '1 day 02:00')", "\"1 day 02:00:00\""),
        ("SELECT count(*) FROM generate_series(timestamp '2024-01-01', timestamp '2024-01-03', interval '1 day')", "3"),
        ("SELECT g FROM generate_series(timestamp '2024-01-31', timestamp '2024-04-30', interval '1 month') g",
         "2024-01-31 00:00:00; 2024-02-29 00:00:00; 2024-03-29 00:00:00; 2024-04-29 00:00:00"),
        ("SELECT g FROM generate_series(date '2024-01-02', date '2024-01-01', interval '-1 day') g", "2024-01-02 00:00:00+00; 2024-01-01 00:00:00+00"),
    ] {
        assert_eq!(show(&db, sql), out, "{sql}");
    }
    for (sql, err) in [
        ("SELECT timestamp '2024-01-01' - '1 day'", "22007"),
        ("SELECT interval '1 day' + 1", "42883"),
        ("SELECT interval 'yesterday-ish'", "22007"),
        ("SELECT interval '1 day' / 0", "22012"),
        ("SELECT date_trunc('week', interval '1 day')", "0A000"),
        ("SELECT extract(dow FROM interval '1 day')", "0A000"),
        ("SELECT interval '2147483647 months' + interval '1 month'", "22008"),
        ("SELECT timestamp '294246-12-31' + interval '1 day'", "22008"),
        ("SELECT * FROM generate_series(timestamp '2024-01-01', timestamp '2024-01-02', interval '0 days')", "22023"),
        ("SELECT interval '1' day to year", "42601"),
    ] {
        assert_eq!(code(&db, sql), err, "{sql}");
    }

    // kolumna: pola i dokładność obcinają wartość, '1 day' i '24 hours' to ta sama wartość w kluczu i grupowaniu
    db.execute("CREATE TABLE t (id INT PRIMARY KEY, d interval day to second(3), h interval hour, any_iv interval)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, '1 day 1.23456 seconds', '1 day 02:34', '1 mon'), (2, '24 hours', '5', '30 days'), (3, NULL, NULL, '-1 day')", &[])
        .unwrap();
    assert_eq!(show(&db, "SELECT d, h FROM t ORDER BY id"), "1 day 00:00:01.235|1 day 02:00:00; 24:00:00|05:00:00; NULL|NULL");
    assert_eq!(show(&db, "SELECT count(DISTINCT any_iv), sum(d), avg(d), min(any_iv), max(any_iv) FROM t"),
        "2|1 day 24:00:01.235|24:00:00.6175|-1 days|1 mon");
    assert_eq!(show(&db, "SELECT id FROM t WHERE any_iv = interval '720 hours' ORDER BY id"), "1; 2");
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY any_iv, id"), "3; 1; 2");
    db.execute("CREATE INDEX t_iv ON t (any_iv)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM t WHERE any_iv > interval '1 day' ORDER BY id"), "1; 2");
    db.execute("CREATE TABLE k (iv interval PRIMARY KEY, n INT)", &[]).unwrap();
    db.execute("INSERT INTO k VALUES ('1 day', 1)", &[]).unwrap();
    assert_eq!(code(&db, "INSERT INTO k VALUES ('24 hours', 2)"), "23505");
    assert_eq!(show(&db, "SELECT iv FROM k WHERE iv = '24 hours'"), "1 day");
    assert_eq!(
        show(&db, "SELECT data_type, datetime_precision, interval_type FROM information_schema.columns WHERE table_name = 't' AND column_name <> 'id' ORDER BY ordinal_position"),
        "interval|3|DAY TO SECOND; interval|6|HOUR; interval|6|NULL"
    );
    // parametr typu Interval, tekst i API
    let iv = jadeite::Interval::new(1, 2, 3_000_000);
    assert_eq!(iv.to_string(), "1 mon 2 days 00:00:03");
    let row = db.query("SELECT $1::interval + interval '1 day'", &[iv.into()]).unwrap().next().unwrap().unwrap();
    assert_eq!(row[0], jadeite::Value::Interval(jadeite::Interval::new(1, 3, 3_000_000)));
    assert_eq!("2 hours".parse::<jadeite::Interval>().unwrap(), jadeite::Interval::new(0, 0, 7_200_000_000));
    db.check_integrity().unwrap();
}

/// Typy wyszukiwania pełnotekstowego: tekst jak w PostgreSQL, zapis w tabeli, klucz i indeks.
#[test]
fn tsvector_and_tsquery_types() {
    let mut db = TempDb::with(&[
        "CREATE TABLE doc (id INT PRIMARY KEY, v TSVECTOR, q tsquery)",
        "CREATE TABLE k (v tsvector PRIMARY KEY, n INT)",
        "CREATE INDEX doc_q ON doc (q)",
    ]);
    check(&db, &[
        ("SELECT 'b a:3B,1 a:2'::tsvector", "'a':1,2,3B 'b'"),
        ("SELECT '''it''''s'' ''a\\ b'''::tsvector", "'a b' 'it''s'"),
        ("SELECT 'a & !(b | c:*AB) <2> d'::tsquery", "'a' & !( 'b' | 'c':*AB ) <2> 'd'"),
        ("SELECT 'a & b'::tsquery = 'a&b'::tsquery, 'a b'::tsvector = 'b a'::tsvector", "true|true"),
        ("SELECT ''::tsvector IS NULL, ''::tsquery::text", "false|"),
    ]);
    assert_eq!(code(&db, "SELECT 'a:0'::tsvector"), "42601");
    assert_eq!(code(&db, "SELECT 'a &'::tsquery"), "42601");
    db.execute("INSERT INTO doc VALUES (1, 'kot:1 pies:2', 'kot & pies'), (2, 'ala:1A', '!ala'), (3, NULL, NULL)", &[]).unwrap();
    db.execute("INSERT INTO k VALUES ('z y', 1), ('a', 2), ('a:1', 3)", &[]).unwrap();
    assert_eq!(code(&db, "INSERT INTO k VALUES ('y z', 4)"), "23505");
    db.reopen();
    db.check_integrity().unwrap();
    check(&db, &[
        ("SELECT id, v, q FROM doc ORDER BY id", "1|'kot':1 'pies':2|'kot' & 'pies'; 2|'ala':1A|!'ala'; 3|NULL|NULL"),
        ("SELECT id FROM doc WHERE q = 'pies&kot'::tsquery", ""),
        ("SELECT id FROM doc WHERE q = 'kot & pies'", "1"),
        ("SELECT n FROM k WHERE v = 'y z'", "1"),
        ("SELECT count(*) FROM k", "3"),
    ]);
    assert!(show(&db, "EXPLAIN SELECT id FROM doc WHERE q = 'kot & pies'").contains("doc_q"));
    db.execute("UPDATE doc SET v = v WHERE id = 1", &[]).unwrap();
    db.check_integrity().unwrap();
}

#[test]
fn text_search_format_13_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format13.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    check(&db, &[
        ("SELECT id, v, q FROM doc ORDER BY id",
         "1|'kot':1 'pies':2,5B|'kot' & !'pies' <-> 'ryba':*A; 2|'it''s':3C|'a' | 'b'; 3|NULL|NULL"),
        ("SELECT id FROM doc WHERE q = 'a|b'", "2"),
        ("SELECT n FROM k ORDER BY n", "1; 2; 3"),
        ("SELECT n FROM k WHERE v = 'y z'", "1"),
    ]);
    assert!(show(&db, "EXPLAIN SELECT id FROM doc WHERE q = 'a|b'").contains("doc_q"));
    assert_eq!(code(&db, "INSERT INTO k VALUES ('a:1', 9)"), "23505");
    db.check_integrity().unwrap();
}

#[test]
fn gin_format_14_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format14.jdt")).unwrap();
    db.reopen();
    // check_integrity przelicza wpisy z klas operatorów zapisanych w katalogu (jsonb_ops i jsonb_path_ops dają różne)
    db.check_integrity().unwrap();
    check(&db, &[
        ("SELECT id FROM doc WHERE v @@ 'kot:*' ORDER BY id", "1; 100"),
        ("SELECT id FROM doc WHERE j ? 'kot'", "2"),
        ("SELECT id FROM doc WHERE j @> '{\"a\": 1}'", "1"),
        ("SELECT id FROM doc WHERE j->'o' @> '{\"x\": [true]}' AND id < 100", "1"),
    ]);
    db.execute("INSERT INTO doc VALUES (4, 'kot:5', '{\"a\": 1}')", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM doc WHERE j @> '{\"a\": 1}' ORDER BY id"), "1; 4");
    db.check_integrity().unwrap();
}

/// Wyszukiwanie pełnotekstowe przez SQL: dokumenty w tabeli, `@@`, ranking, indeks na wyrażeniu.
#[test]
fn full_text_search() {
    let mut db = TempDb::with(&[
        "CREATE TABLE doc (id INT PRIMARY KEY, title TEXT, body TEXT, v TSVECTOR)",
        "INSERT INTO doc (id, title, body) VALUES \
           (1, 'Cats', 'The fat cat sat on the mat'), \
           (2, 'Rats', 'A fat rat ate the cheese and the cat watched'), \
           (3, 'Dogs', 'Dogs are running in the park'), \
           (4, 'Empty', NULL)",
        "UPDATE doc SET v = setweight(to_tsvector('english', title), 'A') || to_tsvector('english', coalesce(body, ''))",
        "CREATE INDEX doc_fts ON doc (to_tsvector('english', body))",
    ]);
    check(&db, &[
        ("SELECT id FROM doc WHERE v @@ to_tsquery('english', 'cat') ORDER BY id", "1; 2"),
        ("SELECT id FROM doc WHERE v @@ to_tsquery('english', 'cat:A') ORDER BY id", "1"),
        ("SELECT id FROM doc WHERE v @@ websearch_to_tsquery('english', 'fat -cheese') ORDER BY id", "1"),
        ("SELECT id FROM doc WHERE v @@ phraseto_tsquery('english', 'fat rat') ORDER BY id", "2"),
        ("SELECT id FROM doc WHERE to_tsvector('english', body) @@ 'run & park'", "3"),
        ("SELECT id FROM doc WHERE body @@ 'running' ORDER BY id", "3"),
        ("SELECT id FROM doc WHERE v @@ to_tsquery('english', 'dog | rat') ORDER BY id", "2; 3"),
        ("SELECT id, ts_rank(v, q) > 0 FROM doc, to_tsquery('english', 'cat') q WHERE v @@ q ORDER BY ts_rank(v, q) DESC, id",
         "1|true; 2|true"),
        ("SELECT length(v), numnode(to_tsquery('english', 'a & b | c')) FROM doc WHERE id = 1", "4|3"),
        ("SELECT to_tsvector('english', body) @@ to_tsquery('english', 'cat') FROM doc WHERE id = 4", "NULL"),
        ("SELECT ts_headline('english', body, to_tsquery('english', 'cheese'), 'MaxWords=4, MinWords=2') FROM doc WHERE id = 2",
         "<b>cheese</b> and the cat"),
        ("SELECT 'english'::regconfig::text, to_tsvector('simple'::regconfig, 'Ab cD')", "english|'ab':1 'cd':2"),
        ("SELECT !! 'a'::tsquery, 'a'::tsquery && 'b' <-> 'c', 'a'::tsquery || 'b'::tsquery", "!'a'|( 'a' & 'b' ) <-> 'c'|'a' | 'b'"),
        ("SELECT 5 & 3, 5 | 3, 5 # 3, 1 << 4, -16 >> 2, 1::smallint | 2::smallint", "1|7|6|16|-4|3"),
        ("SELECT 1 | 2 & 3, 3::bigint << 40", "3|3298534883328"),
        // polski stemmer i własna lista stop-słów
        ("SELECT websearch_to_tsquery('polish', 'tanie laptopy -używany')", "'tan' & 'laptop' & !'używan'"),
        ("SELECT to_tsvector('polish', 'Sprzedam tani laptop, prawie nieużywany') @@ websearch_to_tsquery('polish', 'tanie laptopy -używany')", "true"),
        // zwykła funkcja w FROM: jeden wiersz, kolumna nazwana jak funkcja albo jak alias
        ("SELECT * FROM lower('AbC')", "abc"),
        ("SELECT x, t.y FROM upper('a') x, abs(-2) AS t(y)", "A|2"),
        ("SELECT n, o FROM nullif(1, 1) WITH ORDINALITY AS f(n, o)", "NULL|1"),
        ("SELECT d.id, l FROM doc d, length(d.title) l WHERE d.id < 3 ORDER BY d.id", "1|4; 2|4"),
    ]);
    let q = |sql: &str, p: &str| {
        db.query(sql, &[Value::Text(p.into())]).unwrap().map(|r| r.unwrap()[0].to_string()).collect::<Vec<_>>().join("; ")
    };
    assert_eq!(q("SELECT id FROM doc WHERE v @@ plainto_tsquery('english', $1) ORDER BY id", "the cats"), "1; 2");
    // indeks na wyrażeniu: dwuargumentowe to_tsvector tak, jednoargumentowe (konfiguracja z sesji) nie
    assert!(show(&db, "EXPLAIN SELECT id FROM doc WHERE to_tsvector('english', body) = 'park:5'").contains("doc_fts"));
    assert_eq!(code(&db, "CREATE INDEX bad ON doc (to_tsvector(body))"), "42P17");
    for (sql, want) in [
        ("SELECT to_tsvector('klingon', 'x')", "42704"),
        ("SELECT to_tsvector(title, body) FROM doc", "42883"),
        ("SELECT 1.5 & 1", "42883"),
        ("SELECT tsquery_phrase('a', 'b', 20000)", "22023"),
        ("SELECT ts_headline('x', 'x'::tsquery, 'MaxWords=1, MinWords=2')", "22023"),
        ("SELECT ts_headline('x', 'x'::tsquery, 'Foo=1')", "22023"),
        ("SELECT ts_rank('{1,1}', 'a'::tsvector, 'a'::tsquery)", "2202E"),
        ("SELECT ts_rank('{1,1,1,2}', 'a'::tsvector, 'a'::tsquery)", "22023"),
        ("SELECT setweight('a'::tsvector, 'x')", "22023"),
        ("SELECT array_to_tsvector('{a,NULL}')", "22004"),
        ("SELECT * FROM count(1)", "42803"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    db.reopen();
    db.check_integrity().unwrap();
    assert_eq!(show(&db, "SELECT count(*) FROM doc WHERE v @@ 'fat'"), "2");
}

/// Indeksy GIN (8c2): `tsvector` i `jsonb`, utrzymanie przy zmianach, wybór przez planer, błędy jak w PostgreSQL.
#[test]
fn gin_indexes() {
    let mut db = TempDb::with(&[
        "CREATE TABLE doc (id INT PRIMARY KEY, body TEXT, v TSVECTOR, j JSONB)",
        "CREATE INDEX doc_v ON doc USING gin (v)",
        "CREATE INDEX doc_fts ON doc USING gin (to_tsvector('english', body))",
        "CREATE INDEX doc_j ON doc USING GIN (j)",
        "CREATE INDEX doc_jp ON doc USING gin (j jsonb_path_ops) WHERE id > 0",
        "INSERT INTO doc SELECT g, 'number ' || g || CASE WHEN g % 100 = 0 THEN ' rare cats' ELSE ' dogs' END, \
         to_tsvector('simple', 'w' || (g % 7) || ' x' || (g % 3) || ' id' || g), \
         jsonb_build_object('n', g % 5, 'tags', jsonb_build_array('t' || (g % 4), g % 2 = 0), 'name', 'n' || g) \
         FROM generate_series(1, 2000) g",
        "INSERT INTO doc VALUES (5000, NULL, NULL, NULL), (5001, '', '', '\"top\"'), (5002, 'cat', 'id1', '[1, \"a\", {\"b\": null}]')",
    ]);
    let uses = |db: &Db, sql: &str, index: &str| show(db, &format!("EXPLAIN {sql}")).contains(&format!("using {index} "));
    let cases = [
        ("SELECT id FROM doc WHERE v @@ 'id17'", "17", "doc_v"),
        ("SELECT id FROM doc WHERE v @@ 'id17 | id1999 | id199:*' ORDER BY id LIMIT 4", "17; 199; 1990; 1991", "doc_v"),
        ("SELECT count(*) FROM doc WHERE v @@ 'id5 & w5 & !x1'", "1", "doc_v"),
        ("SELECT id FROM doc WHERE v @@ 'x2 <-> id5'", "5", "doc_v"),
        ("SELECT id FROM doc WHERE v @@ 'id5 <-> x2'", "", "doc_v"),
        ("SELECT id FROM doc WHERE to_tsvector('english', body) @@ to_tsquery('english', 'cat') ORDER BY id DESC LIMIT 3",
         "5002; 2000; 1900", "doc_fts"),
        ("SELECT id FROM doc WHERE j @> '{\"n\": 3, \"name\": \"n13\", \"tags\": [\"t1\"]}'", "13", "doc_j"),
        ("SELECT id FROM doc WHERE j @> '{\"n\": 3, \"name\": \"n13\", \"tags\": [\"t2\"]}'", "", "doc_j"),
        ("SELECT id FROM doc WHERE j @> '{\"name\": \"n42\"}'", "42", "doc_j"),
        ("SELECT id FROM doc WHERE j @> '\"top\"'", "5001", "doc_j"),
        ("SELECT id FROM doc WHERE j @> '[{\"b\": null}]'", "5002", "doc_j"),
        ("SELECT id FROM doc WHERE '{\"name\": \"n7\", \"n\": 2, \"x\": 1}' <@ j", "", "doc_j"),
        ("SELECT id FROM doc WHERE j ? 'top'", "5001", "doc_j"),
        ("SELECT id FROM doc WHERE j ? 'a'", "5002", "doc_j"),
        ("SELECT count(*) FROM doc WHERE j ?| '{top,nothing}'", "1", "doc_j"),
        ("SELECT count(*) FROM doc WHERE j ?& '{a,b}'", "0", "doc_j"),
        ("SELECT id FROM doc WHERE j ?& '{a}'", "5002", "doc_j"),
    ];
    for (sql, want, index) in cases {
        assert_eq!(show(&db, sql), want, "{sql}");
        assert!(uses(&db, sql, index), "{sql}: {}", show(&db, &format!("EXPLAIN {sql}")));
    }
    // jsonb_path_ops: tylko @>, a indeks częściowy – gdy warunek zapytania go obejmuje
    let path = "SELECT id FROM doc WHERE j @> '{\"tags\": [true]}' AND id > 0 AND j @> '{\"name\": \"n14\"}'";
    assert_eq!(show(&db, path), "14");
    assert!(show(&db, &format!("EXPLAIN {path}")).contains("using doc_j"));
    // częste słowa (co 7. wiersz): indeks droższy niż skan, wynik ten sam
    assert_eq!(show(&db, "SELECT count(*) FROM doc WHERE v @@ 'w3 & x2 & !id17'"), "94");
    assert_eq!(show(&db, "SELECT count(*) FROM doc WHERE v @@ 'w3 <-> x2'"), "95");
    assert_eq!(show(&db, "SELECT count(*) FROM doc WHERE j ?& '{n,name}'"), "2000");
    // `j <@ stała` – jak w PostgreSQL GIN tu nie pomaga
    let within = "SELECT id FROM doc WHERE j <@ '{\"name\": \"n7\", \"n\": 2, \"tags\": [\"t3\", false, 1]}'";
    assert_eq!(show(&db, within), "7");
    assert!(!uses(&db, within, "doc_j"));
    // `@@` bez słów do szukania i samo NOT – indeks nic nie da
    assert!(!uses(&db, "SELECT id FROM doc WHERE v @@ '!w1'", "doc_v"));
    assert_eq!(show(&db, "SELECT count(*) FROM doc WHERE v @@ '!w1'"), "1716");

    // utrzymanie: zmiany i usunięcia, ponowne otwarcie
    db.execute("UPDATE doc SET v = 'nowe slowo', j = '{\"n\": 99}' WHERE id IN (17, 42)", &[]).unwrap();
    db.execute("DELETE FROM doc WHERE id % 100 = 0", &[]).unwrap();
    db.check_integrity().unwrap();
    db.reopen();
    check(&db, &[
        ("SELECT id FROM doc WHERE v @@ 'id17'", ""),
        ("SELECT id FROM doc WHERE v @@ 'slowo' ORDER BY id", "17; 42"),
        ("SELECT id FROM doc WHERE j @> '{\"n\": 99}' ORDER BY id", "17; 42"),
        ("SELECT id FROM doc WHERE to_tsvector('english', body) @@ 'cat'", "5002"),
    ]);
    db.execute("ALTER TABLE doc ADD COLUMN extra INT DEFAULT 1", &[]).unwrap();
    db.execute("ALTER TABLE doc RENAME COLUMN j TO data", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM doc WHERE data @> '{\"n\": 99}' ORDER BY id"), "17; 42");
    assert!(uses(&db, "SELECT id FROM doc WHERE data @> '{\"n\": 99}'", "doc_j"));
    db.check_integrity().unwrap();

    // błędy jak w PostgreSQL
    for (sql, want) in [
        ("CREATE UNIQUE INDEX x ON doc USING gin (v)", "0A000"),
        ("CREATE INDEX x ON doc USING gin (v jsonb_ops)", "42804"),
        ("CREATE INDEX x ON doc USING gin (data no_such_ops)", "42704"),
        ("CREATE INDEX x ON doc USING btree (data jsonb_path_ops)", "42704"),
        ("CREATE INDEX x ON doc USING hash (id, body)", "0A000"),
        ("CREATE INDEX x ON doc USING fancy (id)", "42704"),
        ("CREATE INDEX x ON doc USING gin ((data::json))", "42704"),
        ("CREATE INDEX x ON doc USING gin (to_tsvector(body))", "42P17"),
        ("ALTER TABLE doc ALTER COLUMN data TYPE TEXT", "42804"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    assert_eq!(show(&db, "SELECT count(*) FROM doc WHERE data ? 'n'"), "1980");
    db.execute("DROP INDEX doc_j", &[]).unwrap();
    let path = "SELECT id FROM doc WHERE data @> '{\"name\": \"n14\"}'";
    assert!(!uses(&db, path, "doc_jp"));
    assert!(uses(&db, &format!("{path} AND id > 0"), "doc_jp"));
    assert!(!uses(&db, "SELECT id FROM doc WHERE data ? 'name' AND id > 0", "doc_jp"));
    assert_eq!(show(&db, &format!("{path} AND id > 0")), "14");
    db.execute("ALTER TABLE doc DROP COLUMN v", &[]).unwrap();
    assert_eq!(show(&db, "SELECT count(*) FROM doc WHERE data ? 'n'"), "1980");
    db.check_integrity().unwrap();
}

/// Te same losowe zmiany i zapytania na tabeli z indeksami GIN i bez nich: wyniki równe, indeksy zgodne z wierszami.
#[test]
fn random_gin_queries_match_plain_table() {
    let mut db = TempDb::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, v TSVECTOR, j JSONB)",
        "CREATE TABLE b (id INT PRIMARY KEY, v TSVECTOR, j JSONB)",
        "CREATE INDEX b_v ON b USING gin (v)",
        "CREATE INDEX b_j ON b USING gin (j)",
        "CREATE INDEX b_jp ON b USING gin ((j->'o') jsonb_path_ops)",
        "CREATE INDEX b_half ON b USING gin (v) WHERE id % 2 = 0",
    ]);
    let words = ["kot", "pies", "ryba", "ko", "kotek", "a", "b"];
    let docs = ["1", "\"kot\"", "null", "true", "[]", "{}", "[1, 2]", "[\"kot\", [\"a\"]]", "{\"a\": 1}", "{\"a\": [1, \"b\"]}", "{\"b\": {\"a\": null}}", "{\"o\": {\"a\": 1, \"b\": [true]}}", "{\"o\": [1, {\"a\": 1}]}"];
    let mut r = Rng(0x617_cafe);
    let mut by_index = 0;
    for round in 0..1500 {
        if round % 500 == 499 {
            db.reopen();
        }
        let pick = |r: &mut Rng, list: &[&'static str]| list[r.below(list.len() as u64) as usize];
        let id = r.below(150);
        let n = r.below(4);
        let v: Vec<String> = (0..n).map(|_| format!("{}:{}", pick(&mut r, &words), 1 + r.below(5))).collect();
        let v = if r.below(10) == 0 { "NULL".to_string() } else { format!("'{}'", v.join(" ")) };
        let j = if r.below(10) == 0 { "NULL".to_string() } else { format!("'{}'", pick(&mut r, &docs)) };
        let change = match r.below(4) {
            0 | 1 => format!("INSERT INTO {{t}} VALUES ({id}, {v}, {j})"),
            2 => format!("UPDATE {{t}} SET v = {v}, j = {j} WHERE id % 7 = {}", r.below(7)),
            _ => format!("DELETE FROM {{t}} WHERE id = {id}"),
        };
        assert_eq!(code(&db, &change.replace("{t}", "a")), code(&db, &change.replace("{t}", "b")), "{change}");
        let (w1, w2) = (pick(&mut r, &words), pick(&mut r, &words));
        let doc = pick(&mut r, &docs);
        let query = match r.below(9) {
            0 => format!("v @@ '{w1}'"),
            1 => format!("v @@ '{w1}:* & !{w2}'"),
            2 => format!("v @@ '{w1} | {w2}:*' AND id % 2 = 0"),
            3 => format!("v @@ '{w1} <-> {w2}'"),
            4 => format!("j @> '{doc}'"),
            5 => format!("j <@ '{doc}'"),
            6 => format!("j ? '{w1}' OR j ?| '{{a,b}}'"),
            7 => format!("j ?& '{{a,{w2}}}' AND j @> '{doc}'"),
            _ => format!("j->'o' @> '{doc}'"),
        };
        let query = format!("SELECT id FROM {{t}} WHERE {query} ORDER BY id");
        let (qa, qb) = (query.replace("{t}", "a"), query.replace("{t}", "b"));
        assert_eq!(show(&db, &qa), show(&db, &qb), "{query}");
        by_index += usize::from(show(&db, &format!("EXPLAIN {qb}")).contains("Bitmap Index Scan"));
        if round % 300 == 0 {
            db.check_integrity().unwrap();
        }
    }
    db.check_integrity().unwrap();
    assert!(by_index > 300, "{by_index}");
}

/// Wektory i ciągi bitów (8d1): kolumny, klucze, indeksy, najbliżsi sąsiedzi, agregaty, ponowne otwarcie.
#[test]
fn vectors_and_bits() {
    let mut db = TempDb::with(&[
        "CREATE TABLE item (id INT PRIMARY KEY, v VECTOR(3), h HALFVEC(3), s SPARSEVEC(5), b BIT(4), vb BIT VARYING(8), cat TEXT)",
        "INSERT INTO item VALUES \
           (1, '[1,0,0]', '[1,0,0]', '{1:1}/5', B'1000', B'1', 'a'), \
           (2, '[0,1,0]', '[0,1,0]', '{2:1}/5', B'0100', B'10', 'a'), \
           (3, '[1,1,0]', '[1,1,0]', '{1:1,2:1}/5', B'1100', B'110', 'b'), \
           (4, '[3,4,0]', '[3,4,0]', '{1:3,2:4}/5', B'1110', NULL, 'b'), \
           (5, NULL, NULL, NULL, NULL, NULL, 'c')",
        "CREATE TABLE key (v VECTOR PRIMARY KEY, n INT)",
        "INSERT INTO key VALUES ('[1,2]', 1), ('[1]', 2), ('[-0,5]', 3), ('[0.5,1,2]', 4)",
        "CREATE INDEX item_v ON item (v)",
        "CREATE UNIQUE INDEX item_s ON item (s)",
        "CREATE INDEX item_vb ON item (vb)",
    ]);
    let cases = [
        ("SELECT id FROM item ORDER BY v <-> '[1,1,1]', id LIMIT 3", "3; 1; 2"),
        ("SELECT id, v <=> '[1,1,0]' FROM item WHERE id < 3 ORDER BY id", "1|0.29289321881345254; 2|0.29289321881345254"),
        ("SELECT id FROM item ORDER BY h <#> '[1,1,0]' LIMIT 1", "4"),
        ("SELECT id FROM item ORDER BY s <+> '{3:1}/5', id LIMIT 2", "1; 2"),
        ("SELECT id FROM item ORDER BY b <~> B'1111', id", "4; 3; 1; 2; 5"),
        ("SELECT id, round((vb <%> B'110')::numeric, 3) FROM item WHERE vb IS NOT NULL AND length(vb) = 3", "3|0.000"),
        ("SELECT id FROM item WHERE v = '[3,4,0]'", "4"),
        ("SELECT id FROM item WHERE s = '{1:1,2:1}/5'", "3"),
        ("SELECT id FROM item WHERE vb = B'10'", "2"),
        ("SELECT cat, avg(v), sum(h) FROM item GROUP BY cat ORDER BY cat", "a|[0.5,0.5,0]|[1,1,0]; b|[2,2.5,0]|[4,5,0]; c|NULL|NULL"),
        ("SELECT id, sum(v) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM item WHERE id < 4 ORDER BY id",
         "1|[1,0,0]; 2|[1,1,0]; 3|[1,2,0]"),
        ("SELECT n FROM key ORDER BY v", "3; 4; 2; 1"),
        ("SELECT v FROM key WHERE v = '[0,5]'", "[-0,5]"),
        ("SELECT vector_dims(v), l2_normalize(v) FROM key WHERE n = 4", "3|[0.2182179,0.4364358,0.8728716]"),
        ("SELECT binary_quantize(v) FROM item WHERE id = 3", "110"),
        ("SELECT v::halfvec, h::sparsevec, s::vector FROM item WHERE id = 4", "[3,4,0]|{1:3,2:4}/3|[3,4,0,0,0]"),
        ("SELECT b & B'0110', b || vb, ~b, b >> 1 FROM item WHERE id = 3", "0100|1100110|0011|0110"),
        ("SELECT data_type, udt_name, character_maximum_length FROM information_schema.columns \
          WHERE table_name = 'item' AND column_name IN ('v', 'b', 'vb') ORDER BY ordinal_position",
         "USER-DEFINED|vector|NULL; bit|bit|4; bit varying|varbit|8"),
    ];
    check(&db, &cases);
    for (sql, want) in [
        ("INSERT INTO item (id, v) VALUES (9, '[1,2]')", "22000"),
        ("INSERT INTO item (id, b) VALUES (9, B'1')", "22026"),
        ("INSERT INTO item (id, vb) VALUES (9, B'111111111')", "22001"),
        ("INSERT INTO item (id, s) VALUES (9, '{1:1}/5')", "23505"),
        ("INSERT INTO item (id, h) VALUES (9, '[1,2,70000]')", "22003"),
        ("CREATE TABLE bad (v VECTOR(0))", "22023"),
        ("CREATE TABLE bad (v VECTOR(16001))", "22023"),
        ("CREATE TABLE bad (b BIT(0))", "22023"),
        ("SELECT v <-> h FROM item", "ok"),
        ("SELECT v + s FROM item", "42883"),
        ("SELECT l2_distance('[1]', '[2]')", "42725"),
        ("SELECT v <-> '[1,2]' FROM item", "22000"),
        ("SELECT b & vb FROM item", "22026"),
        ("SELECT avg(v) FROM (VALUES ('[1]'::vector), ('[1,2]')) t(v)", "22000"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    db.reopen();
    check(&db, &cases);
    db.check_integrity().unwrap();
}

/// Kolejność, równość przez indeks i najbliżsi sąsiedzi na losowych danych porównane z modelem w pamięci.
#[test]
fn vectors_match_reference_model() {
    use std::cmp::Ordering;
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v VECTOR, s SPARSEVEC, b VARBIT)",
        "CREATE INDEX t_v ON t (v)",
        "CREATE INDEX t_s ON t (s)",
        "CREATE INDEX t_b ON t (b)",
    ]);
    // kolejność pgvector: elementy po kolei, potem wymiar; bity: bajty wspólnej długości, potem długość
    let cmp_vec = |a: &Vec<f32>, b: &Vec<f32>| {
        a.iter().zip(b).map(|(x, y)| x.partial_cmp(y).unwrap()).find(|o| o.is_ne()).unwrap_or(a.len().cmp(&b.len()))
    };
    let cmp_bits = |a: &Vec<bool>, b: &Vec<bool>| {
        let bytes = |v: &Vec<bool>| v.chunks(8).map(|c| c.iter().enumerate().fold(0u8, |x, (i, b)| x | (u8::from(*b) << (7 - i)))).collect::<Vec<_>>();
        let (x, y) = (bytes(a), bytes(b));
        let n = x.len().min(y.len());
        x[..n].cmp(&y[..n]).then(a.len().cmp(&b.len()))
    };
    let text = |v: &Vec<f32>| format!("[{}]", v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(","));
    let bits = |v: &Vec<bool>| v.iter().map(|b| if *b { '1' } else { '0' }).collect::<String>();
    let mut rng = Rng(0x05EE_D8D1);
    type Entry = (Vec<f32>, Vec<bool>);
    let mut model: std::collections::BTreeMap<i32, Entry> = Default::default();
    for round in 0..300 {
        let id = rng.below(60) as i32;
        match rng.below(3) {
            0 => {
                db.execute("DELETE FROM t WHERE id = $1", &[id.into()]).unwrap();
                model.remove(&id);
            }
            _ => {
                let dim = 1 + rng.below(3) as usize;
                let v: Vec<f32> = (0..dim).map(|_| rng.below(5) as f32 - 2.0).collect();
                let b: Vec<bool> = (0..rng.below(11)).map(|_| rng.below(2) == 1).collect();
                db.execute("DELETE FROM t WHERE id = $1", &[id.into()]).unwrap();
                db.execute(
                    "INSERT INTO t VALUES ($1, $2::text::vector, $2::text::vector::sparsevec, $3::text::varbit)",
                    &[id.into(), text(&v).into(), bits(&b).into()],
                )
                .unwrap();
                model.insert(id, (v, b));
            }
        }
        if round % 25 != 0 {
            continue;
        }
        let ids = |mut rows: Vec<(&i32, &Entry)>, f: &dyn Fn(&Entry, &Entry) -> Ordering| {
            rows.sort_by(|a, b| f(a.1, b.1).then(a.0.cmp(b.0)));
            rows.iter().map(|r| r.0.to_string()).collect::<Vec<_>>().join("; ")
        };
        let all: Vec<_> = model.iter().collect();
        assert_eq!(show(&db, "SELECT id FROM t ORDER BY v, id"), ids(all.clone(), &|a, b| cmp_vec(&a.0, &b.0)));
        assert_eq!(show(&db, "SELECT id FROM t ORDER BY s, id"), ids(all.clone(), &|a, b| cmp_vec(&a.0, &b.0)));
        assert_eq!(show(&db, "SELECT id FROM t ORDER BY b, id"), ids(all.clone(), &|a, b| cmp_bits(&a.1, &b.1)));
        let probe: Vec<f32> = (0..2).map(|_| rng.below(5) as f32 - 2.0).collect();
        let same: Vec<_> = model.iter().filter(|r| r.1.0 == probe).collect();
        let sql = format!("SELECT id FROM t WHERE v = '{}' ORDER BY id", text(&probe));
        assert_eq!(show(&db, &sql), ids(same.clone(), &|_, _| Ordering::Equal), "{sql}");
        let sql = format!("SELECT id FROM t WHERE s = '{}'::vector::sparsevec ORDER BY id", text(&probe));
        assert_eq!(show(&db, &sql), ids(same, &|_, _| Ordering::Equal), "{sql}");
        // najbliżsi sąsiedzi wśród wektorów o wymiarze 2 (odległość L2 liczona jak w pgvector: suma w f32)
        let l2 = |v: &Vec<f32>| v.iter().zip(&probe).fold(0f32, |s, (x, y)| s + (x - y) * (x - y));
        let near: Vec<_> = model.iter().filter(|r| r.1.0.len() == 2).collect();
        let want = ids(near, &|a, b| l2(&a.0).partial_cmp(&l2(&b.0)).unwrap());
        let want: Vec<&str> = want.split("; ").filter(|s| !s.is_empty()).take(5).collect();
        let sql = format!("SELECT id FROM t WHERE vector_dims(v) = 2 ORDER BY v <-> '{}', id LIMIT 5", text(&probe));
        assert_eq!(show(&db, &sql), want.join("; "), "{sql}");
        if round % 100 == 0 {
            db.reopen();
        }
        db.check_integrity().unwrap();
    }
}

/// Plik zapisany przez wersję z formatem 15 (wektory i ciągi bitów, także w kluczach i indeksach).
#[test]
fn vector_format_15_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format15.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    check(&db, &[
        ("SELECT * FROM emb ORDER BY id", "1|[1,2,3]|[0.5,-1]|{1:1,1000:-2.5}/1000|10101|1; 2|[-0,0.25,0.001]|[65504,0]|{}/1000|00000|; 3|NULL|NULL|NULL|NULL|NULL"),
        ("SELECT v, b FROM vkey ORDER BY v", "[-0,5]|1111111111111111; [1]|1; [1,2]|10"),
        ("SELECT id FROM emb WHERE s = '{}/1000'", "2"),
        ("SELECT id FROM emb WHERE h = '[0.5,-1]'", "1"),
        ("SELECT b FROM vkey WHERE v = '[0,5]'", "1111111111111111"),
    ]);
    db.execute("INSERT INTO vkey VALUES ('[2]', B'0')", &[]).unwrap();
    assert_eq!(show(&db, "SELECT count(*) FROM vkey WHERE b < B'1'"), "1");
    db.check_integrity().unwrap();
}

/// Sesja i `SET` (8d2a): zasięg jak w PostgreSQL – sesja, transakcja (`SET LOCAL`), rollback przywraca.
#[test]
fn session_settings_like_postgres() {
    let db = TempDb::new();
    let s = db.session();
    let get = |s: &jadeite::Session, name: &str| -> String {
        let mut rows = s.query(&format!("SHOW {name}"), &[]).unwrap();
        assert_eq!(rows.columns()[0].name, name.to_lowercase());
        rows.next().unwrap().unwrap()[0].to_string()
    };
    assert_eq!(get(&s, "hnsw.ef_search"), "40");
    assert_eq!(get(&s, "hnsw.iterative_scan"), "off");
    assert_eq!(get(&s, "hnsw.max_scan_tuples"), "20000");
    assert_eq!(get(&s, "HNSW.scan_mem_multiplier"), "1");

    // SET w sesji, różne zapisy wartości
    s.execute("SET hnsw.ef_search = 100", &[]).unwrap();
    s.execute("set session hnsw.iterative_scan to 'relaxed_order'", &[]).unwrap();
    s.execute("SET hnsw.scan_mem_multiplier TO 2.5", &[]).unwrap();
    assert_eq!(get(&s, "hnsw.ef_search"), "100");
    assert_eq!(get(&s, "hnsw.iterative_scan"), "relaxed_order");
    assert_eq!(get(&s, "hnsw.scan_mem_multiplier"), "2.5");
    // druga sesja ma własne ustawienia, klon – wspólne
    assert_eq!(get(&db.session(), "hnsw.ef_search"), "40");
    assert_eq!(get(&s.clone(), "hnsw.ef_search"), "100");

    // SET LOCAL poza transakcją nic nie zmienia
    s.execute("SET LOCAL hnsw.ef_search = 7", &[]).unwrap();
    assert_eq!(get(&s, "hnsw.ef_search"), "100");

    // SET LOCAL do końca transakcji, SET zostaje po commit
    let mut tx = s.begin().unwrap();
    tx.execute("SET LOCAL hnsw.ef_search = 200", &[]).unwrap();
    tx.execute("SET hnsw.max_scan_tuples = 5", &[]).unwrap();
    assert_eq!(tx.query("SHOW hnsw.ef_search", &[]).unwrap().next().unwrap().unwrap()[0], Value::Text("200".into()));
    assert_eq!(get(&s, "hnsw.ef_search"), "200"); // sesja widzi blok transakcji
    tx.commit().unwrap();
    assert_eq!(get(&s, "hnsw.ef_search"), "100");
    assert_eq!(get(&s, "hnsw.max_scan_tuples"), "5");

    // SET po SET LOCAL wygrywa i zostaje; SET LOCAL po SET znika
    let mut tx = s.begin().unwrap();
    tx.execute("SET LOCAL hnsw.ef_search = 1", &[]).unwrap();
    tx.execute("SET hnsw.ef_search = 2", &[]).unwrap();
    tx.execute("SET hnsw.max_scan_tuples = 6", &[]).unwrap();
    tx.execute("SET LOCAL hnsw.max_scan_tuples = 7", &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(get(&s, "hnsw.ef_search"), "2");
    assert_eq!(get(&s, "hnsw.max_scan_tuples"), "6");

    // rollback (także porzucenie i błąd) przywraca stan sprzed transakcji
    let mut tx = s.begin().unwrap();
    tx.execute("SET hnsw.ef_search = 300", &[]).unwrap();
    tx.rollback();
    assert_eq!(get(&s, "hnsw.ef_search"), "2");
    let mut tx = s.begin().unwrap();
    tx.execute("RESET ALL", &[]).unwrap();
    assert_eq!(code_of(tx.execute("SET hnsw.ef_search = 0", &[])), "22023");
    assert!(matches!(tx.commit(), Err(Error::TransactionAborted)));
    assert_eq!(get(&s, "hnsw.ef_search"), "2");

    // RESET
    s.execute("RESET hnsw.ef_search", &[]).unwrap();
    assert_eq!(get(&s, "hnsw.ef_search"), "40");
    s.execute("SET hnsw.ef_search = DEFAULT", &[]).unwrap();
    s.execute("RESET ALL", &[]).unwrap();
    assert_eq!(get(&s, "hnsw.max_scan_tuples"), "20000");
    assert_eq!(get(&s, "hnsw.iterative_scan"), "off");

    // błędy jak w PostgreSQL; błąd nic nie zmienia
    s.execute("SET hnsw.ef_search = 50", &[]).unwrap();
    let e = sql_error(s.execute("SET hnsw.ef_search = 1001", &[]));
    assert_eq!((e.code, e.message.as_str()), ("22023", "1001 is outside the valid range for parameter \"hnsw.ef_search\" (1 .. 1000)"));
    assert_eq!(code_of(s.execute("SET hnsw.iterative_scan = on", &[])), "22023");
    assert_eq!(code_of(s.execute("SET hnsw.ef_search = 1, 2", &[])), "22023");
    let e = sql_error(s.execute("SET hnsw.nope = 1", &[]));
    assert_eq!((e.code, e.detail.as_deref()), ("42602", Some("\"hnsw\" is a reserved prefix.")));
    assert_eq!(code_of(s.execute("SET shared_buffers = '4MB'", &[])), "0A000");
    assert_eq!(code_of(s.execute("SHOW ALL", &[])), "0100E");
    assert_eq!(code_of(s.execute("SHOW hnsw.ef_search", &[])), "0100E"); // wiersze przez execute
    assert!(s.query("SET hnsw.ef_search = 3", &[]).is_err());
    assert_eq!(get(&s, "hnsw.ef_search"), "50");

    // bez sesji: SET → czytelny błąd, SHOW daje wartości domyślne
    let e = sql_error(db.execute("SET hnsw.ef_search = 10", &[]));
    assert_eq!(e.code, "0A000");
    assert!(e.message.contains("Db::session()"), "{}", e.message);
    assert_eq!(show(&db, "SHOW hnsw.ef_search"), "40");
    assert_eq!(show(&db, "show hnsw.ef_search"), "40");
    // transakcja bez sesji: tylko SET LOCAL
    let mut tx = db.begin().unwrap();
    tx.execute("SET LOCAL hnsw.ef_search = 11", &[]).unwrap();
    assert_eq!(tx.query("SHOW hnsw.ef_search", &[]).unwrap().next().unwrap().unwrap()[0], Value::Text("11".into()));
    assert_eq!(code_of(tx.execute("SET hnsw.ef_search = 12", &[])), "0A000");
    drop(tx);
    // transakcja czytająca z sesji widzi jej ustawienia
    assert_eq!(s.read().query("SHOW hnsw.ef_search", &[]).unwrap().next().unwrap().unwrap()[0], Value::Text("50".into()));
    assert!(s.read().query("SET hnsw.ef_search = 3", &[]).is_err());

    // describe: SET/SHOW nie wymagają pisarza
    let info = db.describe("SET hnsw.ef_search = 5").unwrap();
    assert!(info.session() && !info.writes && !info.returns_rows);
    let info = db.describe("SHOW hnsw.ef_search").unwrap();
    assert!(info.session() && !info.writes && info.returns_rows);
    assert!(!db.describe("SELECT 1").unwrap().session());

    // zwykły SQL przez sesję
    s.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[]).unwrap();
    let mut tx = s.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(s.query("SELECT count(*) FROM t", &[]).unwrap().next().unwrap().unwrap()[0], Value::BigInt(1));
}

fn code_of<T: std::fmt::Debug>(r: Result<T, Error>) -> String {
    match r {
        Ok(v) => format!("ok {v:?}"),
        Err(e) => e.sqlstate().into(),
    }
}

/// Wektory `dim`-wymiarowe z deterministycznego generatora, jako tekst pgvector.
fn random_vectors(rng: &mut Rng, n: usize, dim: usize) -> Vec<Vec<f32>> {
    (0..n).map(|_| (0..dim).map(|_| rng.below(2001) as f32 / 1000.0 - 1.0).collect()).collect()
}

fn vector_text(v: &[f32]) -> String {
    format!("[{}]", v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(","))
}

fn ids(rows: jadeite::Rows) -> Vec<i32> {
    rows.map(|r| match r.unwrap()[0] {
        Value::Integer(i) => i,
        ref v => panic!("{v:?}"),
    })
    .collect()
}

/// HNSW (8d2b): plan, trafność względem dokładnego wyniku, ustawienia sesji, utrzymanie przy zmianach.
#[test]
fn hnsw_index_finds_nearest_neighbors() {
    let db = TempDb::new();
    db.execute("CREATE TABLE item (id INT PRIMARY KEY, v VECTOR(8), tag INT)", &[]).unwrap();
    let mut rng = Rng(0x8D2B);
    let data = random_vectors(&mut rng, 1500, 8);
    let mut tx = db.begin().unwrap();
    for (i, v) in data.iter().enumerate().take(700) {
        tx.execute("INSERT INTO item VALUES ($1, $2::vector, $3)", &[(i as i32).into(), vector_text(v).into(), (i as i32 % 10).into()]).unwrap();
    }
    tx.commit().unwrap();
    // indeks na istniejących wierszach, potem wstawiane przez INSERT
    db.execute("CREATE INDEX item_v ON item USING hnsw (v vector_l2_ops) WITH (m = 8, ef_construction = 32)", &[]).unwrap();
    let mut tx = db.begin().unwrap();
    for (i, v) in data.iter().enumerate().skip(700) {
        tx.execute("INSERT INTO item VALUES ($1, $2::vector, $3)", &[(i as i32).into(), vector_text(v).into(), (i as i32 % 10).into()]).unwrap();
    }
    tx.commit().unwrap();
    db.check_integrity().unwrap();
    let plan = show(&db, "EXPLAIN SELECT id FROM item ORDER BY v <-> '[0,0,0,0,0,0,0,0]' LIMIT 5");
    assert!(plan.contains("Index Scan using item_v on item"), "{plan}");
    // funkcja zamiast operatora, DESC, brak LIMIT – bez indeksu (jak w pgvector)
    for sql in [
        "EXPLAIN SELECT id FROM item ORDER BY l2_distance(v, '[0,0,0,0,0,0,0,0]') LIMIT 5",
        "EXPLAIN SELECT id FROM item ORDER BY v <-> '[0,0,0,0,0,0,0,0]' DESC LIMIT 5",
        "EXPLAIN SELECT id FROM item ORDER BY v <-> '[0,0,0,0,0,0,0,0]'",
        "EXPLAIN SELECT id FROM item ORDER BY v <=> '[0,0,0,0,0,0,0,0]' LIMIT 5",
    ] {
        assert!(!show(&db, sql).contains("item_v"), "{sql}");
    }
    // trafność: indeks vs dokładnie (funkcja nie używa indeksu)
    let s = db.session();
    let mut hits = 0;
    let queries = random_vectors(&mut rng, 30, 8);
    for q in &queries {
        let q = Value::from(vector_text(q));
        let approx = ids(s.query("SELECT id FROM item ORDER BY v <-> $1::vector LIMIT 10", std::slice::from_ref(&q)).unwrap());
        let exact = ids(s.query("SELECT id FROM item ORDER BY l2_distance(v, $1::vector) LIMIT 10", std::slice::from_ref(&q)).unwrap());
        assert_eq!(approx.len(), 10);
        hits += approx.iter().filter(|i| exact.contains(i)).count();
    }
    assert!(hits >= 270, "recall {hits}/300");
    // ef_search ogranicza liczbę wierszy (bez iterative_scan), jak w pgvector
    s.execute("SET hnsw.ef_search = 15", &[]).unwrap();
    let many = ids(s.query("SELECT id FROM item ORDER BY v <-> '[0,0,0,0,0,0,0,0]' LIMIT 100", &[]).unwrap());
    assert_eq!(many.len(), 15);
    // filtr odrzuca część wyników: bez iterative_scan mniej wierszy, ze strict_order – komplet, po kolei
    let filtered = "SELECT id FROM item WHERE tag = 3 ORDER BY v <-> '[0,0,0,0,0,0,0,0]' LIMIT 20";
    assert!(ids(s.query(filtered, &[]).unwrap()).len() < 20);
    s.execute("SET hnsw.iterative_scan = strict_order", &[]).unwrap();
    let got = ids(s.query(filtered, &[]).unwrap());
    assert_eq!(got.len(), 20);
    let distances: Vec<f64> = got
        .iter()
        .map(|i| match db.query("SELECT v <-> '[0,0,0,0,0,0,0,0]' FROM item WHERE id = $1", &[(*i).into()]).unwrap().next().unwrap().unwrap()[0] {
            Value::Double(d) => d,
            ref v => panic!("{v:?}"),
        })
        .collect();
    assert!(distances.windows(2).all(|w| w[0] <= w[1]), "{distances:?}");
    s.execute("SET hnsw.iterative_scan = relaxed_order", &[]).unwrap();
    assert_eq!(ids(s.query(filtered, &[]).unwrap()).len(), 20);
    s.execute("SET hnsw.max_scan_tuples = 30", &[]).unwrap();
    assert!(ids(s.query(filtered, &[]).unwrap()).len() < 20);
    s.execute("RESET ALL", &[]).unwrap();

    // zmiany: DELETE i UPDATE naprawiają graf od razu
    db.execute("DELETE FROM item WHERE id % 3 = 0", &[]).unwrap();
    db.execute("UPDATE item SET v = '[1,1,1,1,1,1,1,1]' WHERE id % 3 = 1 AND id < 300", &[]).unwrap();
    db.execute("UPDATE item SET tag = 99 WHERE id % 3 = 2", &[]).unwrap(); // wektor bez zmian
    db.check_integrity().unwrap();
    let near = ids(db.query("SELECT id FROM item ORDER BY v <-> '[1,1,1,1,1,1,1,1]' LIMIT 5", &[]).unwrap());
    assert!(near.iter().all(|i| i % 3 == 1 && *i < 300), "{near:?}");
    let mut hits = 0;
    for q in &queries {
        let q = Value::from(vector_text(q));
        let approx = ids(db.query("SELECT id FROM item ORDER BY v <-> $1::vector LIMIT 10", std::slice::from_ref(&q)).unwrap());
        let exact = ids(db.query("SELECT id FROM item ORDER BY l2_distance(v, $1::vector) LIMIT 10", std::slice::from_ref(&q)).unwrap());
        hits += approx.iter().filter(|i| exact.contains(i)).count();
    }
    assert!(hits >= 250, "recall after changes {hits}/300");

    // NULL nie trafia do indeksu; wszystko usunięte = pusty graf
    db.execute("INSERT INTO item VALUES (5000, NULL, 0)", &[]).unwrap();
    assert!(!ids(db.query("SELECT id FROM item ORDER BY v <-> '[0,0,0,0,0,0,0,0]' LIMIT 2000", &[]).unwrap()).contains(&5000));
    db.execute("DELETE FROM item", &[]).unwrap();
    db.check_integrity().unwrap();
    assert!(ids(db.query("SELECT id FROM item ORDER BY v <-> '[0,0,0,0,0,0,0,0]' LIMIT 5", &[]).unwrap()).is_empty());
    db.execute("INSERT INTO item VALUES (1, '[1,2,3,4,5,6,7,8]', 0)", &[]).unwrap();
    assert_eq!(ids(db.query("SELECT id FROM item ORDER BY v <-> '[0,0,0,0,0,0,0,0]' LIMIT 5", &[]).unwrap()), [1]);
    // wymiar zapytania jak przy pełnym skanie
    assert_eq!(code(&db, "SELECT id FROM item ORDER BY v <-> '[1,2]' LIMIT 5"), "22000");
    // ALTER (przepisanie tabeli), DROP INDEX, DROP TABLE – żadna strona nie ginie
    db.execute("ALTER TABLE item ADD COLUMN extra INT DEFAULT 7", &[]).unwrap();
    db.check_integrity().unwrap();
    db.execute("DROP INDEX item_v", &[]).unwrap();
    db.check_integrity().unwrap();
    db.execute("CREATE INDEX ON item USING hnsw (v vector_cosine_ops)", &[]).unwrap();
    db.execute("DROP TABLE item", &[]).unwrap();
    db.check_integrity().unwrap();
}

/// HNSW: błędy `CREATE INDEX` i `WITH (...)` jak w pgvector.
#[test]
fn hnsw_index_errors_like_pgvector() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v VECTOR(3), h HALFVEC(3), s SPARSEVEC(5), b BIT(8), vb BIT VARYING(8), u VECTOR, big VECTOR(2001), x TEXT)",
    ]);
    for (sql, want, message) in [
        ("CREATE INDEX ON t USING hnsw (x)", "42704", "data type text has no default operator class for access method \"hnsw\""),
        ("CREATE INDEX ON t USING hnsw (v)", "42704", "data type vector has no default operator class for access method \"hnsw\""),
        ("CREATE INDEX ON t USING hnsw (b)", "42704", "data type bit has no default operator class for access method \"hnsw\""),
        ("CREATE INDEX ON t USING hnsw (v foo_ops)", "42704", "operator class \"foo_ops\" does not exist for access method \"hnsw\""),
        ("CREATE INDEX ON t USING hnsw (v halfvec_l2_ops)", "42804", "operator class \"halfvec_l2_ops\" does not accept data type vector"),
        ("CREATE UNIQUE INDEX ON t USING hnsw (v vector_l2_ops)", "0A000", "access method \"hnsw\" does not support unique indexes"),
        ("CREATE INDEX ON t USING hnsw (v vector_l2_ops, h halfvec_l2_ops)", "0A000", "access method \"hnsw\" does not support multicolumn indexes"),
        ("CREATE INDEX ON t USING hnsw (vb bit_hamming_ops)", "XX000", "type not supported for hnsw index"),
        ("CREATE INDEX ON t USING hnsw (u vector_l2_ops)", "XX000", "column does not have dimensions"),
        ("CREATE INDEX ON t USING hnsw (big vector_l2_ops)", "XX000", "column cannot have more than 2000 dimensions for hnsw index"),
        ("CREATE INDEX ON t USING hnsw (v vector_l2_ops) WITH (foo = 1)", "22023", "unrecognized parameter \"foo\""),
        ("CREATE INDEX ON t USING hnsw (v vector_l2_ops) WITH (m = 4, m = 5)", "22023", "parameter \"m\" specified more than once"),
        ("CREATE INDEX ON t USING hnsw (v vector_l2_ops) WITH (m = abc)", "22023", "invalid value for integer option \"m\": abc"),
        ("CREATE INDEX ON t USING hnsw (v vector_l2_ops) WITH (m = 1)", "22023", "value 1 out of bounds for option \"m\""),
        ("CREATE INDEX ON t USING hnsw (v vector_l2_ops) WITH (ef_construction = 1001)", "22023", "value 1001 out of bounds for option \"ef_construction\""),
        ("CREATE INDEX ON t USING hnsw (v vector_l2_ops) WITH (m = 40)", "22023", "ef_construction must be greater than or equal to 2 * m"),
        ("CREATE INDEX ON t USING btree (v) WITH (m = 4)", "22023", "unrecognized parameter \"m\""),
        ("CREATE INDEX ON t USING ivfflat (v vector_l2_ops)", "0A000", ""),
    ] {
        let e = sql_error(db.execute(sql, &[]));
        assert_eq!((e.code, e.message.as_str()), (want, if message.is_empty() { e.message.as_str() } else { message }), "{sql}");
    }
    let e = sql_error(db.execute("CREATE INDEX ON t USING hnsw (v vector_l2_ops) WITH (m = 1)", &[]));
    assert_eq!(e.detail.as_deref(), Some("Valid values are between \"2\" and \"100\"."));
    // poprawne: wartości jak w PostgreSQL (`0x10`, napis), sparsevec z wymiarem, bity
    for sql in [
        "CREATE INDEX ON t USING hnsw (v vector_l2_ops) WITH (m = '16', ef_construction = 64.4)",
        "CREATE INDEX ON t USING hnsw (h halfvec_cosine_ops)",
        "CREATE INDEX ON t USING hnsw (s sparsevec_l1_ops)",
        "CREATE INDEX ON t USING hnsw (b bit_jaccard_ops)",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    // sparsevec ponad 1000 niezerowych elementów nie wejdzie do indeksu
    db.execute("CREATE TABLE sp (id INT PRIMARY KEY, s SPARSEVEC(2000))", &[]).unwrap();
    db.execute("CREATE INDEX ON sp USING hnsw (s sparsevec_l2_ops)", &[]).unwrap();
    let many = format!("{{{}}}/2000", (1..=1001).map(|i| format!("{i}:1")).collect::<Vec<_>>().join(","));
    let e = sql_error(db.execute("INSERT INTO sp VALUES (1, $1::sparsevec)", &[many.into()]));
    assert_eq!((e.code, e.message.as_str()), ("XX000", "sparsevec cannot have more than 1000 non-zero elements for hnsw index"));
    // ALTER COLUMN TYPE na typ bez tej klasy
    assert_eq!(code(&db, "ALTER TABLE t ALTER COLUMN h TYPE vector(3)"), "42804");
    db.check_integrity().unwrap();
}

/// HNSW: każda klasa operatorów; przy `ef_search` ≥ liczbie wierszy wynik jest dokładny.
#[test]
fn hnsw_index_all_operator_classes() {
    let db = TempDb::new();
    let s = db.session();
    s.execute("SET hnsw.ef_search = 1000", &[]).unwrap();
    let mut rng = Rng(0x0A5E_8D2B);
    for (ty, cast, ops, op) in [
        ("vector(4)", "::vector", "vector_l2_ops", "<->"),
        ("vector(4)", "::vector", "vector_ip_ops", "<#>"),
        ("vector(4)", "::vector", "vector_cosine_ops", "<=>"),
        ("vector(4)", "::vector", "vector_l1_ops", "<+>"),
        ("halfvec(4)", "::vector::halfvec", "halfvec_l2_ops", "<->"),
        ("halfvec(4)", "::vector::halfvec", "halfvec_ip_ops", "<#>"),
        ("halfvec(4)", "::vector::halfvec", "halfvec_cosine_ops", "<=>"),
        ("halfvec(4)", "::vector::halfvec", "halfvec_l1_ops", "<+>"),
        ("sparsevec(4)", "::vector::sparsevec", "sparsevec_l2_ops", "<->"),
        ("sparsevec(4)", "::vector::sparsevec", "sparsevec_ip_ops", "<#>"),
        ("sparsevec(4)", "::vector::sparsevec", "sparsevec_cosine_ops", "<=>"),
        ("sparsevec(4)", "::vector::sparsevec", "sparsevec_l1_ops", "<+>"),
        ("bit(16)", "::bit(16)", "bit_hamming_ops", "<~>"),
        ("bit(16)", "::bit(16)", "bit_jaccard_ops", "<%>"),
    ] {
        let bits = ty.starts_with("bit");
        let value = |rng: &mut Rng| -> String {
            if bits {
                (0..16).map(|_| if rng.below(2) == 0 { '0' } else { '1' }).collect()
            } else {
                // część elementów zerowa – sparsevec ma wtedy mniej wpisów
                vector_text(&(0..4).map(|_| if rng.below(3) == 0 { 0.0 } else { rng.below(201) as f32 / 100.0 - 1.0 }).collect::<Vec<_>>())
            }
        };
        db.execute(&format!("CREATE TABLE k (id INT PRIMARY KEY, v {ty})"), &[]).unwrap();
        db.execute(&format!("CREATE INDEX k_v ON k USING hnsw (v {ops}) WITH (m = 4, ef_construction = 8)"), &[]).unwrap();
        // wektor zerowy i NULL: w indeksie cosinusowym ich nie ma
        let zero = if bits { "0".repeat(16) } else { "[0,0,0,0]".into() };
        db.execute(&format!("INSERT INTO k VALUES (0, $1{cast}), (1, NULL)"), &[zero.into()]).unwrap();
        for id in 2..80 {
            db.execute(&format!("INSERT INTO k VALUES ($1, $2{cast})"), &[id.into(), value(&mut rng).into()]).unwrap();
        }
        db.check_integrity().unwrap();
        for _ in 0..5 {
            let q = Value::from(value(&mut rng));
            let approx = format!("SELECT id, (v {op} $1{cast})::text FROM k ORDER BY v {op} $1{cast} LIMIT 10");
            let plan = show(&db, &format!("EXPLAIN {}", approx.replace("$1", &format!("'{q}'"))));
            assert!(plan.contains("Index Scan using k_v"), "{ops}: {plan}");
            let exact = format!("SELECT id, (v {op} $1{cast})::text FROM k WHERE v IS NOT NULL ORDER BY (v {op} $1{cast}) * 1, id LIMIT 10");
            let got: Vec<(i32, String)> = s
                .query(&approx, std::slice::from_ref(&q))
                .unwrap()
                .map(|r| r.unwrap())
                .map(|r| (r[0].to_string().parse().unwrap(), r[1].to_string()))
                .collect();
            let want: Vec<String> = s.query(&exact, std::slice::from_ref(&q)).unwrap().map(|r| r.unwrap()[1].to_string()).collect();
            let got_d: Vec<String> = got.iter().map(|(_, d)| d.clone()).collect();
            if ops.contains("cosine") {
                assert!(got.iter().all(|(id, _)| *id >= 2), "{ops}: {got:?}");
                let want: Vec<String> = want.into_iter().filter(|d| d != "NaN").collect();
                assert_eq!(got_d[..want.len().min(10)], want[..want.len().min(10)], "{ops} {q}");
            } else {
                assert_eq!(got_d, want, "{ops} {q}");
            }
        }
        db.execute("DROP TABLE k", &[]).unwrap();
        db.check_integrity().unwrap();
    }
}

/// HNSW na wyrażeniu i częściowy (planer jak dla B+drzewa: część i warunek muszą pasować).
#[test]
fn hnsw_expression_and_partial_index() {
    let db = TempDb::with(&[
        "CREATE TABLE d (id INT PRIMARY KEY, v VECTOR(4), kind INT)",
        "INSERT INTO d SELECT i, ('[' || (i % 7) || ',' || (i % 5) || ',' || (i % 3) || ',' || (i % 2) || ']')::vector, i % 2 FROM generate_series(1, 200) i",
        "CREATE INDEX d_bq ON d USING hnsw ((binary_quantize(v)::bit(4)) bit_hamming_ops)",
        "CREATE INDEX d_part ON d USING hnsw (v vector_l2_ops) WHERE kind = 1",
    ]);
    db.check_integrity().unwrap();
    let plan = show(&db, "EXPLAIN SELECT id FROM d ORDER BY binary_quantize(v)::bit(4) <~> B'1111' LIMIT 5");
    assert!(plan.contains("d_bq"), "{plan}");
    let plan = show(&db, "EXPLAIN SELECT id FROM d WHERE kind = 1 ORDER BY v <-> '[1,1,1,1]' LIMIT 5");
    assert!(plan.contains("d_part"), "{plan}");
    let plan = show(&db, "EXPLAIN SELECT id FROM d ORDER BY v <-> '[1,1,1,1]' LIMIT 5");
    assert!(!plan.contains("d_part"), "{plan}");
    let near = |db: &Db, col: &str| {
        let q = format!("SELECT id FROM d WHERE kind = 1 ORDER BY {col} <-> '[1,1,1,1]' LIMIT 3");
        let exact = format!("SELECT id FROM d WHERE kind = 1 ORDER BY ({col} <-> '[1,1,1,1]') * 1, id LIMIT 3");
        // przy remisach kolejność z grafu może być inna – porównujemy odległości
        let d = |sql: &str| show(db, &format!("SELECT {col} <-> '[1,1,1,1]' FROM ({sql}) s JOIN d USING (id)"));
        assert_eq!(d(&q), d(&exact), "{q}");
        show(db, &q)
    };
    let before = near(&db, "v");
    // wiersz przestaje spełniać warunek – znika z indeksu częściowego
    let first: i32 = before.split("; ").next().unwrap().parse().unwrap();
    db.execute("UPDATE d SET kind = 0 WHERE id = $1", &[first.into()]).unwrap();
    assert!(!near(&db, "v").split("; ").any(|i| i == first.to_string()));
    // RENAME COLUMN i przepisanie tabeli zachowują indeksy
    db.execute("ALTER TABLE d RENAME COLUMN v TO w", &[]).unwrap();
    db.execute("ALTER TABLE d ALTER COLUMN kind TYPE BIGINT", &[]).unwrap();
    db.check_integrity().unwrap();
    assert!(show(&db, "EXPLAIN SELECT id FROM d WHERE kind = 1 ORDER BY w <-> '[1,1,1,1]' LIMIT 5").contains("d_part"));
    near(&db, "w");
    // DROP COLUMN usuwa oba indeksy
    db.execute("ALTER TABLE d DROP COLUMN w", &[]).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(show(&db, "SELECT count(*) FROM d"), "200");
}

/// HNSW: losowe zmiany porównywane z dokładnym wynikiem, z ponownym otwieraniem bazy i małym cache.
#[test]
fn hnsw_index_matches_exact_model() {
    let mut db = TempDb::with(&[
        "CREATE TABLE m (id INT PRIMARY KEY, v VECTOR(3))",
        "CREATE INDEX m_v ON m USING hnsw (v vector_l2_ops) WITH (m = 4, ef_construction = 16)",
    ]);
    let mut rng = Rng(0x40DE_8D2B);
    let mut model: std::collections::BTreeMap<i32, Option<Vec<f32>>> = Default::default();
    let random = |rng: &mut Rng| (0..3).map(|_| rng.below(21) as f32 / 10.0 - 1.0).collect::<Vec<f32>>();
    for step in 0..1500 {
        let id = rng.below(400) as i32;
        let r = rng.below(10);
        let mut tx = db.begin().unwrap();
        if r < 6 {
            let v = (rng.below(10) != 0).then(|| random(&mut rng));
            let text = v.as_deref().map(vector_text).map(Value::from).unwrap_or(Value::Null);
            if model.contains_key(&id) {
                tx.execute("UPDATE m SET v = $2::vector WHERE id = $1", &[id.into(), text]).unwrap();
            } else {
                tx.execute("INSERT INTO m VALUES ($1, $2::vector)", &[id.into(), text]).unwrap();
            }
            model.insert(id, v);
        } else if r < 8 {
            tx.execute("DELETE FROM m WHERE id = $1", &[id.into()]).unwrap();
            model.remove(&id);
        } else {
            // kilka zmian i rollback – graf musi wrócić do stanu sprzed transakcji
            tx.execute("DELETE FROM m WHERE id < $1", &[id.into()]).unwrap();
            tx.execute("INSERT INTO m VALUES (1000, '[0,0,0]')", &[]).unwrap();
            tx.rollback();
            continue;
        }
        tx.commit().unwrap();
        if step % 300 == 299 {
            db.reopen();
        }
        if step % 10 == 9 {
            db.check_integrity().unwrap();
            // indeks (koszt ef_search × odczyt < skan); relaxed_order przechodzi cały graf, więc każdy wiersz
            // z wektorem musi być osiągalny – usuwanie naprawia sąsiedztwa od razu
            let s = db.session();
            s.execute("SET hnsw.ef_search = 10", &[]).unwrap();
            s.execute("SET hnsw.iterative_scan = relaxed_order", &[]).unwrap();
            let q = vector_text(&random(&mut rng));
            let sql = "SELECT id FROM m ORDER BY v <-> $1::vector LIMIT 100000";
            let plan: Vec<String> = s.query(&format!("EXPLAIN {}", sql.replace("$1", &format!("'{q}'"))), &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
            let want: Vec<i32> = model.iter().filter(|m| m.1.is_some()).map(|m| *m.0).collect();
            if !plan.concat().contains("Index Scan using m_v") {
                assert!(want.len() < 100, "{plan:?}");
                continue;
            }
            let mut got = ids(s.query(sql, &[q.into()]).unwrap());
            got.sort_unstable();
            assert_eq!(got, want, "step {step}");
        }
    }
}


/// UPDATE podmieniający kolumny w zapisanym wierszu (tabela bez CHECK) musi dać to samo co droga z rozpakowaniem całego wiersza
/// (ta sama tabela z CHECK-iem, który zawsze przechodzi): dane, liczby wierszy i błędy z ich szczegółami.
#[test]
fn update_in_place_matches_the_full_rewrite() {
    let columns = "a INT, t TEXT, n NUMERIC, v VARCHAR(5) NOT NULL, j JSONB, r REAL, c CHAR(4), b BYTEA, d INTERVAL, l INT[], u INT";
    for key in ["id INT PRIMARY KEY", "id INT NOT NULL", "id INT, k TEXT DEFAULT 'k', PRIMARY KEY (k, id)"] {
        let db = TempDb::with(&[
            &format!("CREATE TABLE fast ({key}, {columns})"),
            &format!("CREATE TABLE slow ({key}, {columns}, CHECK (id IS NOT NULL))"),
            "CREATE INDEX ON fast (u)",
            "CREATE INDEX ON slow (u)",
        ]);
        let both = |sql: &str, params: &[Value]| {
            let run = |t: &str| db.execute(&sql.replace("tab", t), params).map_err(|e| e.to_string().replace(t, "tab"));
            let (fast, slow) = (run("fast"), run("slow"));
            assert_eq!(fast, slow, "{sql} {params:?}");
            fast
        };
        let same = |what: &str| {
            let rows = |t: &str| -> Vec<String> {
                db.query(&format!("SELECT * FROM {t} ORDER BY id"), &[]).unwrap().map(|r| format!("{:?}", r.unwrap())).collect()
            };
            assert_eq!(rows("fast"), rows("slow"), "{key}: {what}");
        };
        for id in 0..60 {
            let row = match id % 3 {
                0 => format!("({id}, {id}, 'text {id}', {id}.50, 'v{id}', '{{\"x\": {id}}}', {id}.5, 'c', '\\x0{}', '{id} days', '{{1,NULL,{id}}}', {id})", id % 10),
                1 => format!("({id}, NULL, NULL, NULL, '', NULL, NULL, NULL, NULL, NULL, NULL, NULL)"),
                _ => format!("({id}, -{id}, repeat('długi ', {}), 1e30, 'x', '[]', 'NaN', 'abcd', '\\x', '1 mon', '{{}}', 7)", id * 10),
            };
            both(&format!("INSERT INTO tab (id, a, t, n, v, j, r, c, b, d, l, u) VALUES {row}"), &[]).unwrap();
        }
        // wiersze zapisane przed ADD COLUMN mają mniej kolumn; od teraz jest ich więcej niż 8, więc też dłuższa mapa NULL-i
        for c in ["x1 INT", "x2 TEXT", "x3 INT", "x4 INT", "x5 INT", "x6 TEXT"] {
            both(&format!("ALTER TABLE tab ADD COLUMN {c}"), &[]).unwrap();
        }
        let mut rng = Rng(0x0020_4B01);
        let sets = [
            "a = a + 1", "t = t || $2", "t = NULL", "n = n * 1.10", "v = left(t, 5)", "v = t", "v = NULL", "j = j || '{\"y\": 1}'", "r = a, a = n",
            "c = 'zz', t = $2", "b = NULL, d = d * 2", "l[2] = 5", "x6 = $2", "x1 = a, x3 = 3", "x6 = NULL, a = 1 / (id - 7)", "x2 = v, v = 'q', a = NULL",
            "t = repeat($2, 900)", "u = u + 1", "x5 = u", "a = DEFAULT",
        ];
        for step in 0..600 {
            let set = sets[rng.below(sets.len() as u64) as usize];
            let filter = ["id = $1", "id = $1", "id < $1", "a > $1 AND t IS NOT NULL", "u = $1", "x6 IS NULL AND id % 5 = $1"][rng.below(6) as usize];
            let sql = format!("UPDATE tab SET {set} WHERE {filter} AND $2 <> ''");
            let text = ["ą", "abc", "x"][rng.below(3) as usize];
            let _ = both(&sql, &[Value::Integer(rng.below(60) as i32), text.into()]);
            if step % 20 == 0 {
                same(&sql);
                db.check_integrity().unwrap();
            }
        }
        same("end");
        let err = both("UPDATE tab SET v = NULL WHERE id = $1", &[Value::Integer(4)]).unwrap_err();
        assert!(err.contains("violates not-null constraint"), "{err}");
    }
    // ponad 64 kolumny: zbiór potrzebnych kolumn się nie mieści
    let many: Vec<String> = (0..80).map(|i| format!("c{i} INT DEFAULT {i}")).collect();
    let db = TempDb::with(&[&format!("CREATE TABLE wide (id INT PRIMARY KEY, {})", many.join(", ")), "INSERT INTO wide (id) VALUES (1), (2)"]);
    assert_eq!(db.execute("UPDATE wide SET c79 = c78 + c0 + $1 WHERE id = 2", &[5.into()]).unwrap(), 1);
    check(&db, &[("SELECT c0, c77, c78, c79 FROM wide ORDER BY id", "0|77|78|79; 0|77|78|83")]);
}

/// UPDATE kolumny spoza klucza `UNIQUE DEFERRABLE` czytał stary wiersz, którego szybka droga nie zachowała (panika).
#[test]
fn update_next_to_a_deferrable_unique_key() {
    let db = TempDb::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, u INT UNIQUE DEFERRABLE, p INT CHECK (p > 0))",
        "INSERT INTO a VALUES (1, 1, 1), (2, 2, 2)",
    ]);
    for _ in 0..2 {
        assert_eq!(db.execute("UPDATE a SET p = p + 1 WHERE id = 1", &[]).unwrap(), 1);
    }
    check(&db, &[("SELECT u, p FROM a ORDER BY id", "1|3; 2|2")]);
}

/// Kilka jednakowych wektorów daleko od reszty: indeks musi do nich prowadzić po `CREATE INDEX`, po `REINDEX` i po usunięciu
/// wierszy leżących najbliżej nich (dawniej krawędź do takiej grupy potrafiła zniknąć z grafu).
#[test]
fn hnsw_finds_a_small_distant_group() {
    let db = TempDb::with(&["CREATE TABLE m (id INT PRIMARY KEY, v VECTOR(3))"]);
    let mut rng = Rng(0x20_0A11);
    let mut tx = db.begin().unwrap();
    for id in 0..3000 {
        let v: Vec<f32> = if id < 5 { vec![30.0; 3] } else { (0..3).map(|_| rng.below(2001) as f32 / 1000.0 - 1.0).collect() };
        tx.execute("INSERT INTO m VALUES ($1, $2::vector)", &[id.into(), vector_text(&v).into()]).unwrap();
    }
    tx.commit().unwrap();
    let sql = "SELECT id FROM m ORDER BY v <-> '[29,29,29]' LIMIT 5";
    for step in [
        "CREATE INDEX m_v ON m USING hnsw (v vector_l2_ops)",
        "REINDEX INDEX m_v",
        "DELETE FROM m WHERE id >= 5 AND v <-> '[30,30,30]' < 51.5",
    ] {
        assert!(db.execute(step, &[]).is_ok(), "{step}");
        let plan: Vec<String> = db.query(&format!("EXPLAIN {sql}"), &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
        assert!(plan.concat().contains("Index Scan using m_v"), "{step}: {plan:?}");
        let mut got = ids(db.query(sql, &[]).unwrap());
        got.sort_unstable();
        assert_eq!(got, [0, 1, 2, 3, 4], "{step}");
        db.check_integrity().unwrap();
    }
    let left = ids(db.query("SELECT id FROM m", &[]).unwrap()).len();
    assert!((1500..2900).contains(&left), "{left}");
}

/// Plik zapisany przez wersję z formatem 16 (indeksy HNSW: wszystkie rodzaje wektorów, częściowy, na wyrażeniu,
/// wektor w łańcuchu przepełnienia, wiersze usunięte i zmienione). Plik tworzy `write_format16_fixture`.
#[test]
fn hnsw_format_16_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format16.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    let big = |x: u32| format!("[{}{x}]", format!("{x},").repeat(1099));
    check(&db, &[
        ("SELECT count(*) FROM doc", "26"),
        ("SELECT id FROM doc ORDER BY v <-> '[5,2,-5]' LIMIT 3", "5; 4; 6"),
        ("SELECT id FROM doc ORDER BY s <#> '{5:1,6:1}/100' LIMIT 2", "5; 4"),
        ("SELECT id FROM doc ORDER BY b::bit(4) <%> B'1111' LIMIT 3", "15; 11; 13"),
        (&format!("SELECT id FROM doc ORDER BY big <+> '{}' LIMIT 3", big(2)), "2; 1; 3"),
    ]);
    // tyle wierszy, że planer wybiera indeksy; nowe wektory leżą daleko od starych
    db.execute(
        &format!("INSERT INTO doc SELECT i, ('[' || i || ',0,0]')::vector, NULL, NULL, B'0001', \
         CASE WHEN i < 104 THEN '{}'::vector END, 1 FROM generate_series(100, 499) i", big(9)),
        &[],
    )
    .unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    for (sql, ix, want) in [
        ("SELECT id FROM doc ORDER BY v <-> '[5,2,-5]' LIMIT 3", "doc_v", "5; 4; 6".to_string()),
        ("SELECT id FROM doc ORDER BY v <-> '[300.2,0,0]' LIMIT 3", "doc_v", "300; 301; 299".into()),
        ("SELECT id FROM doc ORDER BY s <#> '{5:1,6:1}/100' LIMIT 2", "doc_s", "5; 4".into()),
        ("SELECT h FROM doc WHERE kind = 1 ORDER BY h <=> '[0,1]' LIMIT 2", "doc_h", "[1,1]; [1,1]".into()),
        (&format!("SELECT id FROM doc ORDER BY big <+> '{}' LIMIT 3", big(2)), "doc_big", "2; 1; 3".into()),
    ] {
        let plan = show(&db, &format!("EXPLAIN {sql}"));
        assert!(plan.contains(&format!("Index Scan using {ix}")), "{sql}: {plan}");
        assert_eq!(show(&db, sql), want, "{sql}");
    }
    db.execute("DELETE FROM doc WHERE id % 2 = 0", &[]).unwrap();
    db.execute("DROP INDEX doc_big", &[]).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(show(&db, "SELECT id FROM doc ORDER BY v <-> '[300.2,0,0]' LIMIT 3"), "301; 299; 303");
}

/// Uszkodzone strony HNSW (z poprawną sumą kontrolną, więc psucie dociera do kodu grafu) dają błąd
/// albo poprawny wynik – nigdy panikę ani pętlę bez końca.
#[test]
fn corrupted_hnsw_pages_never_panic() {
    let original = include_bytes!("data/format16.jdt");
    let pages: Vec<usize> = (0..original.len() / 4096).filter(|&p| matches!(original[p * 4096 + 4], 7 | 8)).collect();
    assert!(pages.len() >= 10, "{pages:?}");
    let mut rng = Rng(0xBAD_8D2B);
    // najpierw po kolei pola, którym ufa wstawianie: liczba slotów, początek rekordów, bajty w dziurach
    let fields: Vec<(usize, usize, u16)> = pages
        .iter()
        .filter(|&&p| original[p * 4096 + 4] == 8)
        .flat_map(|&p| [6, 16, 18].map(|field| (p, field)))
        .flat_map(|(p, field)| [0xFF99, 4090, 41, 0].map(|value| (p, field, value)))
        .collect();
    let rounds = 1 + fields.len() + if cfg!(debug_assertions) { 25 } else { 120 };
    for round in 0..rounds {
        let mut bytes = original.to_vec();
        if round == 0 {
            // bez uszkodzeń: zapytania testu idą przez indeksy
            let mut db = TempDb::new();
            db.db = None;
            std::fs::write(&db.path, &bytes).unwrap();
            db.reopen();
            let s = db.session();
            s.execute("SET hnsw.ef_search = 1", &[]).unwrap();
            let plan: Vec<String> = s.query("EXPLAIN SELECT id FROM doc ORDER BY s <#> '{5:1}/100' LIMIT 50", &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
            assert!(plan.concat().contains("Index Scan using doc_s"), "{plan:?}");
        }
        let forced = round.checked_sub(1).and_then(|i| fields.get(i));
        let page = forced.map_or_else(|| pages[rng.below(pages.len() as u64) as usize], |f| f.0);
        let buf = &mut bytes[page * 4096..(page + 1) * 4096];
        if let Some(&(_, field, value)) = forced {
            buf[field..field + 2].copy_from_slice(&value.to_le_bytes());
        }
        for _ in 0..if forced.is_some() { 0 } else { 1 + rng.below(4) } {
            // głównie nagłówek strony, sloty i nagłówki rekordów (liczniki sąsiadów, długości)
            let pos = if rng.below(3) == 0 { 5 + rng.below(4091) } else { 5 + rng.below(200) };
            let pos = if rng.below(2) == 0 && buf[16] != 0 {
                // albo początek obszaru rekordów
                (usize::from(u16::from_le_bytes([buf[16], buf[17]])) + rng.below(64) as usize).min(4095)
            } else {
                pos as usize
            };
            buf[pos] = rng.below(256) as u8;
        }
        let seed = crc32c::crc32c(&(page as u64).to_le_bytes());
        let crc = crc32c::crc32c_append(seed, &buf[4..]);
        buf[..4].copy_from_slice(&crc.to_le_bytes());
        let mut db = TempDb::new();
        db.db = None;
        remove(&db.path);
        std::fs::write(&db.path, &bytes).unwrap();
        db.reopen();
        let _ = db.check_integrity();
        let s = db.session();
        s.execute("SET hnsw.ef_search = 1", &[]).unwrap(); // koszt indeksu < skanu 26 wierszy
        s.execute("SET hnsw.iterative_scan = relaxed_order", &[]).unwrap();
        for sql in [
            "SELECT id FROM doc ORDER BY v <-> '[5,2,-5]' LIMIT 50",
            "SELECT id FROM doc WHERE kind = 1 ORDER BY h <=> '[0,1]' LIMIT 50",
            "SELECT id FROM doc ORDER BY s <#> '{5:1}/100' LIMIT 50",
            "SELECT id FROM doc ORDER BY b::bit(4) <%> B'1111' LIMIT 50",
        ] {
            if let Ok(rows) = s.query(sql, &[]) {
                rows.for_each(drop);
            }
        }
        let _ = db.execute("INSERT INTO doc (id, v, h, s, b, kind) VALUES (1000, '[1,1,1]', '[1,2]', '{3:1}/100', B'1010', 1)", &[]);
        let _ = db.execute("DELETE FROM doc WHERE id < 12", &[]);
        let _ = db.execute("UPDATE doc SET v = '[9,9,9]', s = '{9:9}/100' WHERE id > 20", &[]);
    }
}

#[test]
#[ignore]
fn write_format16_fixture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format16.jdt");
    remove(&path);
    let db = Db::open(&path).unwrap();
    for sql in [
        "CREATE TABLE doc (id INT PRIMARY KEY, v VECTOR(3), h HALFVEC(2), s SPARSEVEC(100), b BIT(4), big VECTOR(1100), kind INT)",
        "CREATE INDEX doc_v ON doc USING hnsw (v vector_l2_ops) WITH (m = 4, ef_construction = 10)",
        "CREATE INDEX doc_h ON doc USING hnsw (h halfvec_cosine_ops) WHERE kind = 1",
        "CREATE INDEX doc_s ON doc USING hnsw (s sparsevec_ip_ops)",
        "CREATE INDEX doc_b ON doc USING hnsw ((b::bit(4)) bit_jaccard_ops)",
        "CREATE INDEX doc_big ON doc USING hnsw (big vector_l1_ops)",
        "INSERT INTO doc SELECT i, ('[' || i || ',' || (i % 3) || ',' || -i || ']')::vector, ('[' || (i % 4) || ',1]')::halfvec, \
         ('{' || (i % 100 + 1) || ':' || i || '}/100')::sparsevec, (i % 16)::bit(4), \
         CASE WHEN i <= 3 THEN ('[' || repeat(i || ',', 1099) || i || ']')::vector END, i % 2 FROM generate_series(1, 30) i",
        "DELETE FROM doc WHERE id % 7 = 0",
        "UPDATE doc SET v = '[0,0,0]', big = NULL WHERE id = 10",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}


/// Baza z niezcheckpointowanym WAL-em w wersji 1 (zapisana przez wersję z formatem 16) i 2 (format 17): odtwarzanie po
/// „awarii” bierze wszystkie zatwierdzone transakcje, a numery transakcji (8e) idą dalej bez przerw.
#[test]
fn wal_versions_1_and_2_are_recovered() {
    let files: [(&[u8], &[u8], u64); 2] = [
        (include_bytes!("data/wal1.jdt"), include_bytes!("data/wal1.jdt-wal"), 0),
        (include_bytes!("data/wal2.jdt"), include_bytes!("data/wal2.jdt-wal"), 6),
    ];
    for (base, wal, commit) in files {
        let mut db = TempDb::new();
        db.db = None;
        remove(&db.path);
        std::fs::write(&db.path, base).unwrap();
        let mut wal_path = db.path.clone().into_os_string();
        wal_path.push("-wal");
        std::fs::write(&wal_path, wal).unwrap();
        db.reopen();
        db.check_integrity().unwrap();
        check(&db, &[("SELECT count(*), sum(id), max(length(v)) FROM t", "72|2880|79")]);
        assert_eq!(db.get(b"klucz").unwrap(), Some(b"wartosc".to_vec()));
        assert_eq!(db.last_commit(), commit);
        db.execute("INSERT INTO t VALUES (100, 'z')", &[]).unwrap();
        db.reopen();
        assert_eq!(db.last_commit(), commit + 1);
        assert_eq!(std::fs::metadata(&wal_path).unwrap().len(), 32, "WAL po checkpoincie ma sam nagłówek");
        let header = std::fs::read(&db.path).unwrap();
        assert_eq!(u32::from_le_bytes(header[16..20].try_into().unwrap()), 32);
    }
}

/// SQL na bazie w pamięci: schemat, indeksy, klucze obce, sekwencje, rollback i duże wiersze.
#[test]
fn sql_on_memory_database() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE author (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name TEXT NOT NULL UNIQUE)", &[])
        .unwrap();
    db.execute("CREATE TABLE book (id INT PRIMARY KEY, author BIGINT REFERENCES author ON DELETE CASCADE, body TEXT)", &[])
        .unwrap();
    db.execute("CREATE INDEX book_author ON book (author)", &[]).unwrap();
    db.execute("INSERT INTO author (name) VALUES ('Ala'), ('Ola')", &[]).unwrap();
    for i in 0..2_000 {
        let body = if i % 100 == 0 { "x".repeat(20_000) } else { format!("b{i}") };
        db.execute("INSERT INTO book VALUES ($1, $2, $3)", &[i.into(), (1 + i64::from(i % 2)).into(), body.into()]).unwrap();
    }
    let mut tx = db.begin().unwrap();
    tx.execute("DELETE FROM author WHERE name = 'Ala'", &[]).unwrap();
    tx.rollback();
    assert_eq!(show(&db, "SELECT count(*), sum(length(body)) FROM book WHERE author = 1"), "1000|404357");
    db.execute("DELETE FROM author WHERE name = 'Ala'", &[]).unwrap();
    assert_eq!(show(&db, "SELECT count(*) FROM book"), "1000");
    assert_eq!(code(&db, "INSERT INTO author (name) VALUES ('Ola')"), "23505");
    db.checkpoint().unwrap();
    assert_eq!(show(&db, "SELECT id, name FROM author ORDER BY id"), "2|Ola");
    db.check_integrity().unwrap();
}

/// Savepointy jak w PostgreSQL: powrót, zwolnienie, powtórzone nazwy, błąd i powrót po nim, schemat, ustawienia.
#[test]
fn savepoints() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[]).unwrap();
    let state = |e: Result<u64, Error>| e.map(|_| "ok".to_string()).unwrap_or_else(|e| e.sqlstate().to_string());

    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    tx.execute("SAVEPOINT a", &[]).unwrap();
    tx.execute("INSERT INTO t VALUES (2)", &[]).unwrap();
    tx.execute("SAVEPOINT b", &[]).unwrap();
    tx.execute("INSERT INTO t VALUES (3)", &[]).unwrap();
    tx.execute("ROLLBACK TO SAVEPOINT b", &[]).unwrap();
    tx.execute("INSERT INTO t VALUES (4)", &[]).unwrap();
    tx.execute("ROLLBACK TO b", &[]).unwrap(); // savepoint zostaje po powrocie
    tx.execute("RELEASE SAVEPOINT a", &[]).unwrap(); // zwalnia też b
    assert_eq!(state(tx.execute("ROLLBACK TO b", &[])), "3B001");
    // błąd bez savepointu przerwał transakcję
    assert_eq!(state(tx.execute("INSERT INTO t VALUES (5)", &[])), "25P02");
    assert_eq!(tx.commit().unwrap_err().sqlstate(), "25P02");
    assert_eq!(show(&db, "SELECT count(*) FROM t"), "0");

    let mut tx = db.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    tx.savepoint("a").unwrap();
    tx.execute("INSERT INTO t VALUES (2)", &[]).unwrap();
    tx.savepoint("a").unwrap(); // ta sama nazwa: działa nowszy
    tx.execute("INSERT INTO t VALUES (3)", &[]).unwrap();
    assert_eq!(state(tx.execute("INSERT INTO t VALUES (3)", &[])), "23505");
    // po błędzie tylko ROLLBACK TO
    for sql in ["SELECT 1", "SAVEPOINT c", "RELEASE a", "INSERT INTO t VALUES (9)", "nonsense"] {
        assert_eq!(state(tx.execute(sql, &[])), "25P02", "{sql}");
    }
    assert_eq!(tx.query("SELECT 1", &[]).err().unwrap().sqlstate(), "25P02");
    tx.execute("ROLLBACK WORK TO SAVEPOINT a", &[]).unwrap();
    assert_eq!(tx.query("SELECT 1 / 0", &[]).err().unwrap().sqlstate(), "22012"); // kolejny błąd...
    tx.rollback_to("a").unwrap(); // ...i znowu powrót
    tx.execute("RELEASE a", &[]).unwrap(); // zwalnia nowszy, starszy „a” zostaje
    tx.execute("INSERT INTO t VALUES (4)", &[]).unwrap();
    tx.execute("ROLLBACK TO a", &[]).unwrap(); // starszy: znika 2 i 4
    // DDL po savepoincie i powrót: tabela znika, numer wersji schematu wraca
    tx.execute("SAVEPOINT ddl", &[]).unwrap();
    tx.execute("CREATE TABLE u (a INT PRIMARY KEY, b TEXT)", &[]).unwrap();
    tx.execute("INSERT INTO u VALUES (1, 'x')", &[]).unwrap();
    tx.rollback_to("ddl").unwrap();
    assert_eq!(state(tx.execute("INSERT INTO u VALUES (1, 'x')", &[])), "42P01");
    tx.rollback_to("ddl").unwrap();
    tx.execute("CREATE TABLE u (c BIGINT)", &[]).unwrap();
    tx.execute("INSERT INTO u VALUES (7)", &[]).unwrap();
    tx.release("ddl").unwrap();
    assert_eq!(tx.release("ddl").unwrap_err().sqlstate(), "3B001");
    tx.rollback_to("a").unwrap(); // błąd 3B001 przerwał transakcję, ale „a” istnieje
    tx.execute("INSERT INTO t VALUES (5)", &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY id"), "1; 5");
    assert_eq!(code(&db, "SELECT * FROM u"), "42P01");

    // poza transakcją: 25P01; składnia
    assert_eq!(code(&db, "SAVEPOINT a"), "25P01");
    assert_eq!(code(&db, "ROLLBACK TO SAVEPOINT a"), "25P01");
    assert_eq!(code(&db, "RELEASE a"), "25P01");
    assert_eq!(code(&db, "ROLLBACK TO"), "42601");
    assert_eq!(code(&db, "ROLLBACK"), "0A000");
    let info = db.describe("rollback transaction to savepoint \"X y\"").unwrap();
    assert_eq!(info.savepoint(), Some(&jadeite::__ffi::SavepointCommand::RollbackTo("X y".into())));
    assert!(!info.writes && !info.returns_rows);
    assert_eq!(db.describe("SAVEPOINT Abc").unwrap().savepoint(), Some(&jadeite::__ffi::SavepointCommand::Create("abc".into())));

    // ustawienia: SET po savepoincie znika po powrocie (także w sesji), zostaje po RELEASE
    let s = db.session();
    let mut tx = s.begin().unwrap();
    tx.execute("SET hnsw.ef_search = 50", &[]).unwrap();
    tx.savepoint("a").unwrap();
    tx.execute("SET hnsw.ef_search = 60", &[]).unwrap();
    tx.execute("SET LOCAL hnsw.max_scan_tuples = 100", &[]).unwrap();
    tx.rollback_to("a").unwrap();
    let get = |tx: &mut jadeite::Transaction, name: &str| tx.query(&format!("SHOW {name}"), &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    assert_eq!(get(&mut tx, "hnsw.ef_search"), "50");
    assert_eq!(get(&mut tx, "hnsw.max_scan_tuples"), "20000");
    tx.execute("SET hnsw.ef_search = 70", &[]).unwrap();
    tx.release("a").unwrap();
    tx.commit().unwrap();
    assert_eq!(s.query("SHOW hnsw.ef_search", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "70");
}

#[test]
fn truncate_like_postgres() {
    let db = Db::memory().unwrap();
    for sql in [
        "CREATE TABLE parent (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name TEXT UNIQUE)",
        "CREATE TABLE child (id SERIAL PRIMARY KEY, p INT REFERENCES parent ON DELETE CASCADE)",
        "CREATE TABLE grandchild (c INT REFERENCES child)",
        "CREATE TABLE other (v TEXT, doc TSVECTOR)",
        "CREATE INDEX ON other USING gin (doc)",
        "CREATE INDEX ON other (v)",
        "INSERT INTO parent (name) SELECT 'p' || g FROM generate_series(1, 500) g",
        "INSERT INTO child (p) SELECT id FROM parent",
        "INSERT INTO grandchild SELECT id FROM child WHERE id <= 10",
        "INSERT INTO other SELECT 'v' || g, to_tsvector('simple', 'kot ' || g) FROM generate_series(1, 300) g",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    // tabela wskazywana przez inną spoza listy
    let e = sql_error(db.execute("TRUNCATE parent", &[]));
    assert_eq!((e.code, e.message.as_str()), ("0A000", "cannot truncate a table referenced in a foreign key constraint"));
    assert_eq!(e.detail.as_deref(), Some("Table \"child\" references \"parent\"."));
    assert_eq!(code(&db, "TRUNCATE parent, child"), "0A000"); // grandchild wskazuje child
    assert_eq!(code(&db, "TRUNCATE nothing"), "42P01");
    assert_eq!(code(&db, "TRUNCATE other, nothing"), "42P01");
    assert_eq!(show(&db, "SELECT count(*) FROM other"), "300"); // błąd nie zmienił niczego

    // ONLY, *, TABLE, powtórzona nazwa, CONTINUE IDENTITY; indeksy (B-drzewo i GIN) też puste
    assert_eq!(db.execute("TRUNCATE TABLE ONLY other, other * CONTINUE IDENTITY RESTRICT", &[]).unwrap(), 0);
    assert_eq!(show(&db, "SELECT count(*) FROM other"), "0");
    assert_eq!(show(&db, "SELECT count(*) FROM other WHERE v = 'v1'"), "0");
    assert_eq!(show(&db, "SELECT count(*) FROM other WHERE doc @@ 'kot'"), "0");
    db.execute("INSERT INTO other VALUES ('v1', 'kot')", &[]).unwrap();
    assert_eq!(show(&db, "SELECT v FROM other WHERE doc @@ 'kot' AND v = 'v1'"), "v1");

    // rollback przywraca wiersze i sekwencję
    let mut tx = db.begin().unwrap();
    tx.execute("TRUNCATE grandchild, child, parent RESTART IDENTITY", &[]).unwrap();
    tx.rollback();
    assert_eq!(show(&db, "SELECT count(*) FROM child"), "500");

    // CASCADE przez dwa poziomy; ON DELETE się nie uruchamia (nic do kaskady), sekwencje bez RESTART idą dalej
    db.execute("TRUNCATE parent CASCADE", &[]).unwrap();
    assert_eq!(show(&db, "SELECT (SELECT count(*) FROM parent), (SELECT count(*) FROM child), (SELECT count(*) FROM grandchild)"), "0|0|0");
    db.execute("INSERT INTO parent (name) VALUES ('a')", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM parent"), "501");
    db.execute("INSERT INTO child (p) VALUES (501)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM child"), "501");

    // RESTART IDENTITY zeruje IDENTITY i SERIAL (sekwencje należące do kolumn)
    db.execute("TRUNCATE parent, child RESTART IDENTITY CASCADE", &[]).unwrap();
    db.execute("INSERT INTO parent (name) VALUES ('a'), ('b')", &[]).unwrap();
    db.execute("INSERT INTO child (p) VALUES (2)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id, name FROM parent ORDER BY id"), "1|a; 2|b");
    assert_eq!(show(&db, "SELECT id, p FROM child"), "1|2");
    // klucz obcy nadal sprawdzany, UNIQUE nadal działa
    assert_eq!(code(&db, "INSERT INTO child (p) VALUES (7)"), "23503");
    assert_eq!(code(&db, "INSERT INTO parent (name) VALUES ('a')"), "23505");

    // samoodwołanie nie przeszkadza
    db.execute("CREATE TABLE tree (id INT PRIMARY KEY, up INT REFERENCES tree)", &[]).unwrap();
    db.execute("INSERT INTO tree VALUES (1, NULL), (2, 1)", &[]).unwrap();
    db.execute("TRUNCATE tree", &[]).unwrap();
    assert_eq!(show(&db, "SELECT count(*) FROM tree"), "0");
    db.check_integrity().unwrap();

    // tylko do odczytu
    assert_eq!(db.read().query("TRUNCATE tree", &[]).err().unwrap().sqlstate(), "25006");
}


#[test]
fn views_like_postgres() {
    let db = Db::memory().unwrap();
    let run = |sql: &str| db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let err = |sql: &str| sql_error(db.execute(sql, &[]));
    let definition = |name: &str| show(&db, &format!("SELECT view_definition FROM information_schema.views WHERE table_name = '{name}'"));
    for sql in [
        "CREATE TABLE t (id INT PRIMARY KEY, a TEXT, b INT)",
        "CREATE TABLE u (id INT PRIMARY KEY, t_id INT, c TEXT)",
        "INSERT INTO t VALUES (1, 'x', 10), (2, 'y', 20), (3, 'z', 1)",
        "INSERT INTO u VALUES (1, 1, 'p'), (2, 1, 'q'), (3, 2, 'r')",
    ] {
        run(sql);
    }

    // `*` rozwinięte przy tworzeniu, kolumny z nazwą tabeli; lista nazw kolumn
    run("CREATE VIEW v AS SELECT * FROM t WHERE b > 5");
    assert_eq!(definition("v"), "SELECT t.id, t.a, t.b FROM public.t WHERE t.b > 5");
    run("CREATE VIEW w (ident, label) AS SELECT t.id, c FROM t JOIN u ON u.t_id = t.id");
    assert_eq!(definition("w"), "SELECT t.id, u.c FROM public.t JOIN public.u ON u.t_id = t.id");
    run("CREATE VIEW j AS SELECT * FROM t JOIN u USING (id)");
    assert_eq!(definition("j"), "SELECT id, t.a, t.b, u.t_id, u.c FROM public.t JOIN public.u USING (id)");
    run("CREATE VIEW vv AS SELECT count(*) AS n, max(id) FROM v");
    assert_eq!(show(&db, "SELECT * FROM v ORDER BY id"), "1|x|10; 2|y|20");
    assert_eq!(show(&db, "SELECT label, ident FROM w ORDER BY label"), "p|1; q|1; r|2");
    assert_eq!(show(&db, "SELECT * FROM j ORDER BY id"), "1|x|10|1|p; 2|y|20|1|q; 3|z|1|2|r");
    assert_eq!(show(&db, "SELECT * FROM vv"), "2|2");
    // widok w zapytaniu jak tabela: JOIN, WHERE, podzapytanie, alias, schemat
    assert_eq!(show(&db, "SELECT x.a, w.label FROM public.v x JOIN w ON w.ident = x.id WHERE x.b < 15 ORDER BY 2"), "x|p; x|q");
    assert_eq!(show(&db, "SELECT a FROM t WHERE id IN (SELECT ident FROM w) ORDER BY a"), "x; y");
    // nazwa z WITH zapytania nie przesłania tabeli w widoku
    assert_eq!(show(&db, "WITH t AS (SELECT 99 AS id) SELECT count(*) FROM v"), "2");
    assert_eq!(show(&db, "SELECT column_name, data_type FROM information_schema.columns WHERE table_name = 'vv' ORDER BY ordinal_position"), "n|bigint; max|integer");
    assert_eq!(show(&db, "SELECT table_name, table_type FROM information_schema.tables WHERE table_name IN ('t', 'v') ORDER BY 1"), "t|BASE TABLE; v|VIEW");
    assert_eq!(show(&db, "SELECT table_name, column_name FROM information_schema.view_column_usage WHERE view_name = 'w' ORDER BY 1, 2"), "t|id; u|c; u|t_id");
    assert_eq!(show(&db, "SELECT table_name FROM information_schema.view_table_usage WHERE view_name = 'vv'"), "v");
    assert!(show(&db, "EXPLAIN SELECT * FROM v WHERE id = 1").contains("t"));
    assert_eq!(show(&db, "SELECT a FROM v WHERE id = 1 FOR UPDATE"), "x");

    // nowa kolumna nie zmienia widoku; kolumna o tej samej nazwie w innej tabeli nie zmienia znaczenia
    run("CREATE VIEW k AS SELECT b FROM t JOIN u ON u.t_id = t.id WHERE u.id = 3");
    run("ALTER TABLE t ADD COLUMN z INT DEFAULT 7");
    run("ALTER TABLE u ADD COLUMN b INT");
    assert_eq!(show(&db, "SELECT * FROM v ORDER BY id"), "1|x|10; 2|y|20");
    assert_eq!(show(&db, "SELECT * FROM k"), "20");
    assert_eq!(err("CREATE VIEW bad AS SELECT b FROM t JOIN u ON true").code, "42702");

    // zmiany nazw poprawiają widoki; nazwy kolumn widoku zostają
    run("ALTER TABLE t RENAME COLUMN a TO aa");
    run("ALTER TABLE t RENAME TO tt");
    // jak w PostgreSQL (`aa AS a`): tekst widoku nadal daje kolumnę o starej nazwie
    assert_eq!(definition("v"), "SELECT tt.id, tt.aa AS a, tt.b FROM public.tt WHERE tt.b > 5");
    assert_eq!(show(&db, "SELECT a FROM v ORDER BY id"), "x; y");
    assert_eq!(show(&db, "SELECT * FROM j ORDER BY id"), "1|x|10|1|p; 2|y|20|1|q; 3|z|1|2|r");
    run("ALTER VIEW v RENAME TO v2");
    run("ALTER TABLE v2 RENAME COLUMN a TO letter");
    assert_eq!(definition("vv"), "SELECT count(*) AS n, max(v2.id) FROM public.v2");
    assert_eq!(show(&db, "SELECT letter FROM v2 ORDER BY 1"), "x; y");
    run("CREATE VIEW al AS SELECT q.letter FROM v2 AS q");
    run("ALTER VIEW v2 RENAME COLUMN letter TO l");
    run("ALTER VIEW v2 RENAME TO v");
    assert_eq!(definition("al"), "SELECT q.l AS letter FROM public.v AS q");
    assert_eq!(show(&db, "SELECT * FROM al ORDER BY 1"), "x; y");
    assert_eq!(err("ALTER VIEW v RENAME COLUMN nope TO x").code, "42703");
    assert_eq!(err("ALTER VIEW v RENAME COLUMN l TO id").code, "42701");
    assert_eq!(err("ALTER VIEW v RENAME TO u").code, "42P07");
    assert_eq!(err("ALTER VIEW tt RENAME TO x").code, "42809");
    assert_eq!(err("ALTER TABLE v ADD COLUMN x INT").code, "42809");
    run("ALTER VIEW IF EXISTS nope RENAME TO x");

    // zależności blokują DROP i zmianę typu
    let e = err("DROP TABLE tt");
    assert_eq!((e.code, e.message.as_str()), ("2BP01", "cannot drop table tt because other objects depend on it"));
    assert!(e.detail.as_deref().unwrap().contains("view v depends on table tt"), "{e:?}");
    let e = err("ALTER TABLE tt DROP COLUMN aa");
    assert_eq!(e.message, "cannot drop column aa of table tt because other objects depend on it");
    assert!(e.detail.as_deref().unwrap().starts_with("view j depends on column aa of table tt"), "{e:?}");
    let e = err("ALTER TABLE tt ALTER COLUMN b TYPE BIGINT");
    assert_eq!((e.code, e.detail.as_deref()), ("0A000", Some("rule _RETURN on view j depends on column \"b\"")));
    run("ALTER TABLE tt DROP COLUMN z"); // nieużywana
    run("ALTER TABLE tt ALTER COLUMN aa SET NOT NULL");
    assert_eq!(err("DROP VIEW v").code, "2BP01");
    assert_eq!(err("DROP TABLE v").code, "42809");
    assert_eq!(err("DROP VIEW tt").code, "42809");
    assert_eq!(err("DROP VIEW nope").code, "42P01");
    run("DROP VIEW IF EXISTS nope");
    assert_eq!(err("TRUNCATE v").code, "42809");
    assert_eq!(err("CREATE INDEX ON v (id)").code, "42809");
    assert_eq!(err("CREATE TABLE f (x INT REFERENCES v)").code, "42809");
    assert_eq!(err("CREATE TABLE v (x INT)").code, "42P07");
    assert_eq!(err("CREATE VIEW tt AS SELECT 1").code, "42P07");
    assert_eq!(err("CREATE OR REPLACE VIEW tt AS SELECT 1").code, "42809");
    // zależności usuwane tą samą instrukcją nie przeszkadzają
    run("DROP VIEW al, vv, v");
    // CASCADE usuwa widoki zależne, też pośrednio
    run("CREATE VIEW a1 AS SELECT id FROM tt");
    run("CREATE VIEW a2 AS SELECT id FROM a1");
    run("ALTER TABLE tt DROP COLUMN aa CASCADE");
    assert_eq!(show(&db, "SELECT table_name FROM information_schema.views ORDER BY 1"), "a1; a2; k; w");
    run("DROP TABLE tt CASCADE");
    assert_eq!(show(&db, "SELECT table_name FROM information_schema.views ORDER BY 1"), "");
    assert_eq!(show(&db, "SELECT count(*) FROM u"), "3");
    db.check_integrity().unwrap();
}

#[test]
fn view_definitions_like_postgres() {
    let db = Db::memory().unwrap();
    let run = |sql: &str| db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let code = |sql: &str| code(&db, sql);
    run("CREATE TABLE t (id INT PRIMARY KEY, a TEXT, b INT)");
    run("INSERT INTO t VALUES (1, 'x', 10), (2, 'y', 20)");
    // OR REPLACE: kolumny można tylko dopisać na końcu
    run("CREATE VIEW v AS SELECT id, a FROM t");
    run("CREATE OR REPLACE VIEW v AS SELECT id, a, b FROM t WHERE id > 1");
    assert_eq!(show(&db, "SELECT * FROM v"), "2|y|20");
    let e = sql_error(db.execute("CREATE OR REPLACE VIEW v AS SELECT id FROM t", &[]));
    assert_eq!((e.code, e.message.as_str()), ("42P16", "cannot drop columns from view"));
    let e = sql_error(db.execute("CREATE OR REPLACE VIEW v AS SELECT id, b, a FROM t", &[]));
    assert_eq!(e.message, "cannot change name of view column \"a\" to \"b\"");
    let e = sql_error(db.execute("CREATE OR REPLACE VIEW v AS SELECT id::bigint AS id, a, b FROM t", &[]));
    assert_eq!(e.message, "cannot change data type of view column \"id\" from integer to bigint");
    // cykl przez OR REPLACE
    run("CREATE VIEW v2 AS SELECT id FROM v");
    assert_eq!(code("CREATE OR REPLACE VIEW v AS SELECT id, 'a'::text AS a, 1 AS b FROM v2"), "42P17");
    assert_eq!(code("CREATE OR REPLACE VIEW v AS SELECT * FROM v"), "42P17");
    // błędy jak w PostgreSQL
    assert_eq!(code("CREATE VIEW c (x, y, z, q) AS SELECT id, a, b FROM t"), "42601");
    assert_eq!(code("CREATE VIEW c (x, x) AS SELECT id, a FROM t"), "42701");
    assert_eq!(code("CREATE VIEW c AS SELECT id, id FROM t"), "42701");
    assert_eq!(code("CREATE VIEW c AS SELECT * FROM nope"), "42P01");
    assert_eq!(code("CREATE VIEW c AS SELECT $1"), "42P02");
    assert_eq!(code("CREATE VIEW c AS SELECT nextval('s')"), "0A000");
    assert_eq!(code("CREATE VIEW c AS SELECT * FROM t FOR UPDATE"), "0A000");
    assert_eq!(code("CREATE VIEW c AS SELECT DISTINCT a FROM t WITH CHECK OPTION"), "0A000");
    assert_eq!(code("CREATE TEMP VIEW c AS SELECT 1"), "0A000"); // bez sesji; w sesji działa (`temp_tables.rs`)
    assert_eq!(code("CREATE OR REPLACE FUNCTION f() RETURNS int AS 'x'"), "42P13");
    // literał bez typu to tekst; nazwy kolumn z cudzysłowem; WITH, UNION, GROUP BY, okna, podzapytania
    run(r#"CREATE VIEW "Big View" AS SELECT 'lit' AS "Col A", t.id AS "select" FROM t"#);
    assert_eq!(show(&db, r#"SELECT "Col A", "select" FROM "Big View" ORDER BY 2"#), "lit|1; lit|2");
    assert_eq!(show(&db, "SELECT data_type FROM information_schema.columns WHERE table_name = 'Big View' ORDER BY ordinal_position"), "text; integer");
    run("CREATE VIEW c AS WITH x AS (SELECT * FROM t) SELECT x.id, (SELECT max(b) FROM t) AS m, row_number() OVER (ORDER BY a DESC) AS r FROM x \
         UNION ALL SELECT 0, NULL, 0 ORDER BY 1");
    assert_eq!(show(&db, "SELECT * FROM c"), "0|NULL|0; 1|20|2; 2|20|1");
    run("CREATE VIEW g AS SELECT b > 15 AS big, count(*) AS n FROM t GROUP BY b > 15");
    assert_eq!(show(&db, "SELECT * FROM g ORDER BY big"), "false|1; true|1");
    run("CREATE VIEW e AS SELECT a FROM t WHERE EXISTS (SELECT * FROM t AS t2 WHERE t2.b > t.b)");
    assert_eq!(show(&db, "SELECT * FROM e"), "x");
    // plan zapytania z widokiem, który liczy podzapytanie, nie trafia do pamięci planów
    assert_eq!(show(&db, "SELECT DISTINCT m FROM c WHERE m IS NOT NULL"), "20");
    run("INSERT INTO t VALUES (3, 'z', 30)");
    assert_eq!(show(&db, "SELECT DISTINCT m FROM c WHERE m IS NOT NULL"), "30");
    // za głęboko
    for i in 0..32 {
        let from = if i == 0 { "t".to_string() } else { format!("d{}", i - 1) };
        run(&format!("CREATE VIEW d{i} AS SELECT id FROM {from}"));
    }
    assert_eq!(show(&db, "SELECT count(*) FROM d31"), "3");
    assert_eq!(code("CREATE VIEW d32 AS SELECT id FROM d31"), "54001");
    // w transakcji: rollback usuwa widok
    let mut tx = db.begin().unwrap();
    tx.execute("CREATE VIEW tmp AS SELECT 1 AS one", &[]).unwrap();
    assert_eq!(tx.query("SELECT one FROM tmp", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "1");
    tx.rollback();
    assert_eq!(code("SELECT * FROM tmp"), "42P01");
    db.check_integrity().unwrap();
}


/// Losowe zapytania przez widoki dają to samo, co te same zapytania z treścią widoku wpisaną jako podzapytanie
/// (warunki spychane do widoku, JOIN-y z widokiem, widok na widoku); w trakcie zmiany danych i nazw.
#[test]
fn random_queries_through_views_match_inlined_queries() {
    let db = Db::memory().unwrap();
    let run = |sql: &str| db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    run("CREATE TABLE a (id INT PRIMARY KEY, g INT, x INT, s TEXT)");
    run("CREATE TABLE b (id INT PRIMARY KEY, a_id INT, y INT)");
    run("CREATE INDEX a_g ON a (g)");
    run("CREATE INDEX b_a ON b (a_id)");
    let mut rng = Rng(0x5eed_1234);
    for i in 0..300 {
        run(&format!("INSERT INTO a VALUES ({i}, {}, {}, 's{}')", rng.below(10), rng.below(100), rng.below(5)));
        run(&format!("INSERT INTO b VALUES ({i}, {}, {})", rng.below(320), rng.below(50)));
    }
    // (nazwa, treść) – treść dla porównania wstawiana jako podzapytanie
    let mut views: Vec<(String, String)> = Vec::new();
    for (name, body) in [
        ("va", "SELECT id, g, x FROM a WHERE x % 3 <> 0"),
        ("vb", "SELECT b.id, b.y, a.g FROM b JOIN a ON a.id = b.a_id"),
        ("vl", "SELECT a.id, b.y FROM a LEFT JOIN b ON b.a_id = a.id AND b.y > 25"),
        ("vg", "SELECT g, count(*) AS n, sum(x) AS total FROM a GROUP BY g"),
        ("vv", "SELECT va.id, va.g, vg.n FROM va JOIN vg ON vg.g = va.g"),
        ("vu", "SELECT id, x AS v FROM a WHERE g < 3 UNION ALL SELECT id, y FROM b WHERE y < 5"),
    ] {
        run(&format!("CREATE VIEW {name} AS {body}"));
        views.push((name.into(), body.into()));
    }
    let inline = |sql: &str, views: &[(String, String)]| {
        // widoki od końca: vv korzysta z va i vg
        let mut out = sql.to_string();
        for (name, body) in views.iter().rev() {
            let mut body = body.clone();
            for (inner, inner_body) in views.iter() {
                body = body.replace(&format!(" {inner} "), &format!(" ({inner_body}) AS {inner} "));
                if body.ends_with(&format!(" {inner}")) {
                    body = format!("{}({inner_body}) AS {inner}", &body[..body.len() - inner.len()]);
                }
            }
            out = out.replace(&format!("FROM {name} "), &format!("FROM ({body}) AS {name} "));
            out = out.replace(&format!("JOIN {name} "), &format!("JOIN ({body}) AS {name} "));
        }
        out
    };
    let ops = ["=", "<", ">", "<=", "<>"];
    for round in 0..400 {
        let v = rng.below(views.len() as u64) as usize;
        let name = views[v].0.clone();
        let column = match name.as_str() {
            "vg" => "g",
            "vu" => "v",
            "vl" => "y",
            _ => "id",
        };
        let op = ops[rng.below(ops.len() as u64) as usize];
        let value = rng.below(300);
        let sql = match rng.below(3) {
            0 => format!("SELECT * FROM {name} WHERE {column} {op} {value} ORDER BY 1, 2"),
            1 => format!("SELECT count(*), min({column}) FROM {name} WHERE {column} {op} {value} "),
            _ => format!("SELECT {name}.{column}, a.s FROM {name} JOIN a ON a.id = {name}.{column} WHERE a.x {op} {} ORDER BY 1, 2", value % 100),
        };
        let expected = show(&db, &inline(&sql, &views));
        assert_eq!(show(&db, &sql), expected, "{sql}");
        if round % 50 == 49 {
            // zmiany danych i nazw w trakcie
            run(&format!("UPDATE a SET x = x + 1 WHERE g = {}", rng.below(10)));
            run(&format!("DELETE FROM b WHERE y = {}", rng.below(50)));
            run("ALTER TABLE a RENAME COLUMN s TO s2");
            run("ALTER TABLE a RENAME COLUMN s2 TO s");
        }
    }
    db.check_integrity().unwrap();
}

/// Plik zapisany przez wersję z formatem 18 (widoki) otwiera się i działa dalej.
#[test]
fn views_format_18_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format18.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    check(&db, &[
        ("SELECT * FROM cheap ORDER BY id", "1|kawa|9.50; 3|herbata|7.00"),
        ("SELECT * FROM summary", "2|16.50"),
        ("SELECT view_definition FROM information_schema.views WHERE table_name = 'cheap'", "SELECT product.id, product.name, product.price FROM product WHERE product.price < 10"),
    ]);
    assert_eq!(code(&db, "DROP TABLE product"), "2BP01");
    db.execute("ALTER TABLE product RENAME COLUMN name TO title", &[]).unwrap();
    db.execute("INSERT INTO product VALUES (4, 'woda', 2)", &[]).unwrap();
    db.reopen();
    check(&db, &[("SELECT name FROM cheap ORDER BY id", "kawa; herbata; woda"), ("SELECT * FROM summary", "3|18.50")]);
    db.check_integrity().unwrap();
}

#[test]
#[ignore]
fn write_format18_fixture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format18.jdt");
    remove(&path);
    let db = Db::open(&path).unwrap();
    for sql in [
        "CREATE TABLE product (id INT PRIMARY KEY, name TEXT, price NUMERIC(6,2))",
        "INSERT INTO product VALUES (1, 'kawa', 9.5), (2, 'wino', 40), (3, 'herbata', 7)",
        "CREATE VIEW cheap AS SELECT * FROM product WHERE price < 10",
        "CREATE VIEW summary (n, total) AS SELECT count(*), sum(price) FROM cheap",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}


/// Zapis przez widoki jak w PostgreSQL: INSERT, UPDATE i DELETE na prostym widoku zmieniają jego tabelę.
#[test]
fn writing_through_views_like_postgres() {
    let db = Db::memory().unwrap();
    let run = |sql: &str| db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let err = |sql: &str| sql_error(db.execute(sql, &[]));
    let fails = |sql: &str, code: &str, message: &str, detail: Option<&str>| {
        let e = err(sql);
        assert_eq!((e.code, e.message.as_str(), e.detail.as_deref()), (code, message, detail), "{sql}");
    };
    run("CREATE TABLE t (id INT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, a TEXT NOT NULL DEFAULT 'def', b INT CHECK (b < 1000), c INT)");
    run("CREATE VIEW v AS SELECT id, a AS name, b, b * 2 AS double FROM t WHERE b > 0");

    // INSERT: brakujące kolumny z DEFAULT tabeli; bez CHECK OPTION wiersz nie musi być widoczny w widoku
    assert_eq!(run("INSERT INTO v (name, b) VALUES ('x', 5)"), 1);
    run("INSERT INTO v (b) VALUES (-1)");
    assert_eq!(show(&db, "SELECT * FROM t ORDER BY id"), "1|x|5|NULL; 2|def|-1|NULL");
    assert_eq!(show(&db, "SELECT * FROM v"), "1|x|5|10");
    assert_eq!(show(&db, "INSERT INTO v (name, b) VALUES ('y', 7) RETURNING *"), "3|y|7|14");
    // kolumna liczona: wolno ją pominąć, nie wolno do niej pisać
    let computed = Some("View columns that are not columns of their base relation are not updatable.");
    fails("INSERT INTO v (id, double) VALUES (9, 1)", "0A000", "cannot insert into column \"double\" of view \"v\"", computed);
    fails("INSERT INTO v VALUES (11, 'z', 1, 2)", "0A000", "cannot insert into column \"double\" of view \"v\"", computed);
    run("INSERT INTO v VALUES (10, 'z', 1)");
    run("INSERT INTO v SELECT 20, 'w', 3");
    // typ i nazwa kolumny widoku w komunikacie
    run("CREATE VIEW rn AS SELECT b AS num FROM t");
    assert_eq!(err("INSERT INTO rn VALUES (true)").message, "column \"num\" is of type integer but expression is of type boolean");
    run("DROP VIEW rn");
    assert_eq!(err("INSERT INTO v (nope) VALUES (1)").message, "column \"nope\" of relation \"v\" does not exist");
    assert_eq!(err("INSERT INTO v (name, b) VALUES ('q', 5000)").code, "23514");

    // UPDATE i DELETE widzą tylko wiersze widoku
    assert_eq!(run("UPDATE v SET b = b + 1"), 4);
    assert_eq!(show(&db, "SELECT b FROM t ORDER BY id"), "6; -1; 8; 2; 4");
    fails("UPDATE v SET double = 1", "0A000", "cannot update column \"double\" of view \"v\"", computed);
    assert_eq!(show(&db, "UPDATE v SET name = 'big' WHERE double > 15 RETURNING id, name, double"), "3|big|16");
    assert_eq!(show(&db, "DELETE FROM v WHERE name = 'big' RETURNING id, double"), "3|16");
    assert_eq!(show(&db, "DELETE FROM v WHERE id = 2 RETURNING id"), ""); // poza widokiem
    assert_eq!(run("DELETE FROM v"), 3);
    assert_eq!(show(&db, "SELECT * FROM t"), "2|def|-1|NULL");
    // alias celu; podzapytanie w warunku
    run("INSERT INTO t (b) VALUES (1), (2)");
    assert_eq!(run("UPDATE v AS x SET b = x.b + 10 WHERE x.id IN (SELECT max(id) FROM t)"), 1);
    assert_eq!(show(&db, "SELECT id, b FROM v ORDER BY id"), "5|1; 6|12"); // 4 zużył nieudany INSERT

    // dwie kolumny widoku na tę samą kolumnę tabeli
    run("CREATE VIEW twice AS SELECT id, b, b AS b2 FROM t");
    assert_eq!(err("UPDATE twice SET b = 1, b2 = 2").message, "multiple assignments to same column \"b\"");
    assert_eq!(err("INSERT INTO twice (b, b2) VALUES (1, 2)").message, "multiple assignments to same column \"b\"");

    // widoki, przez które nie da się zmieniać danych – komunikaty jak w PostgreSQL
    for (view, sql, message, detail) in [
        ("d", "SELECT DISTINCT b FROM t", "insert into", "Views containing DISTINCT are not automatically updatable."),
        ("g", "SELECT b, count(*) AS n FROM t GROUP BY b", "update", "Views containing GROUP BY are not automatically updatable."),
        ("h", "SELECT b FROM t GROUP BY b HAVING b > 1", "delete from", "Views containing GROUP BY are not automatically updatable."),
        ("j", "SELECT t.id FROM t JOIN t AS t2 USING (id)", "delete from", "Views that do not select from a single table or view are not automatically updatable."),
        ("n", "SELECT 1 AS x", "delete from", "Views that do not select from a single table or view are not automatically updatable."),
        ("s", "SELECT q.id FROM (SELECT id FROM t) AS q", "update", "Views that do not select from a single table or view are not automatically updatable."),
        ("i", "SELECT table_name FROM information_schema.tables", "delete from", "Views that do not select from a single table or view are not automatically updatable."),
        ("l", "SELECT id FROM t LIMIT 5", "update", "Views containing LIMIT or OFFSET are not automatically updatable."),
        ("u", "SELECT id FROM t UNION SELECT 1", "insert into", "Views containing UNION, INTERSECT, or EXCEPT are not automatically updatable."),
        ("w", "WITH x AS (SELECT id FROM t) SELECT x.id FROM x", "update", "Views containing WITH are not automatically updatable."),
        ("agg", "SELECT count(*) AS n FROM t", "delete from", "Views that return aggregate functions are not automatically updatable."),
        ("win", "SELECT id, row_number() OVER () AS r FROM t", "update", "Views that return window functions are not automatically updatable."),
        ("k", "SELECT 1 AS one, b + 1 AS c FROM t", "insert into", "Views that have no updatable columns are not automatically updatable."),
    ] {
        run(&format!("CREATE VIEW {view} AS {sql}"));
        let statement = match message {
            "insert into" => format!("INSERT INTO {view} VALUES (1)"),
            "update" => format!("UPDATE {view} SET id = 1"),
            _ => format!("DELETE FROM {view}"),
        };
        fails(&statement, "55000", &format!("cannot {message} view \"{view}\""), Some(detail));
    }
    // podpowiedzi jak w PostgreSQL
    let hint = |sql: &str| sql_error(db.execute(sql, &[])).hint;
    assert_eq!(hint("INSERT INTO d VALUES (1)").as_deref(), Some("To enable inserting into the view, provide an INSTEAD OF INSERT trigger or an unconditional ON INSERT DO INSTEAD rule."));
    assert_eq!(hint("UPDATE d SET b = 1").as_deref(), Some("To enable updating the view, provide an INSTEAD OF UPDATE trigger or an unconditional ON UPDATE DO INSTEAD rule."));
    assert_eq!(hint("DELETE FROM d").as_deref(), Some("To enable deleting from the view, provide an INSTEAD OF DELETE trigger or an unconditional ON DELETE DO INSTEAD rule."));
    assert_eq!(hint("UPDATE v SET double = 1"), None);
    assert_eq!(hint("DROP TABLE t").as_deref(), Some("Use DROP ... CASCADE to drop the dependent objects too."));
    assert_eq!(hint("DROP TABLE v").as_deref(), Some("Use DROP VIEW to remove a view."));
    assert_eq!(hint("DROP VIEW t").as_deref(), Some("Use DROP TABLE to remove a table."));
    assert_eq!(hint("CREATE VIEW bad AS SELECT DISTINCT b FROM t WITH CHECK OPTION").as_deref(), Some("Views containing DISTINCT are not automatically updatable."));
    // ...ale bez kolumn do zmiany da się usuwać (jak w PostgreSQL)
    assert_eq!(run("DELETE FROM k WHERE c = 2"), 1);
    assert_eq!(show(&db, "SELECT id FROM t"), "2; 6");
    // widok na widoku: kolumna liczona głębiej
    run("CREATE VIEW v2 AS SELECT id AS key, double FROM v WHERE id > 0");
    fails("UPDATE v2 SET double = 1", "0A000", "cannot update column \"double\" of view \"v\"", computed);
    assert_eq!(run("UPDATE v2 SET key = 30 WHERE double = 24"), 1);
    assert_eq!(show(&db, "SELECT * FROM v2"), "30|24");
    fails("INSERT INTO d2 VALUES (1)", "42P01", "relation \"d2\" does not exist", None);
    run("CREATE VIEW d2 AS SELECT b FROM d");
    fails("INSERT INTO d2 VALUES (1)", "55000", "cannot insert into view \"d\"", Some("Views containing DISTINCT are not automatically updatable."));

    // information_schema
    assert_eq!(
        show(&db, "SELECT table_name, is_updatable, is_insertable_into, check_option FROM information_schema.views WHERE table_name IN ('v', 'v2', 'd', 'd2', 'k') ORDER BY 1"),
        "d|NO|NO|NONE; d2|NO|NO|NONE; k|YES|YES|NONE; v|YES|YES|NONE; v2|YES|YES|NONE"
    );
    assert_eq!(show(&db, "SELECT is_insertable_into FROM information_schema.tables WHERE table_name IN ('t', 'v', 'd') ORDER BY table_name"), "NO; YES; YES");
    assert_eq!(show(&db, "SELECT column_name, is_updatable FROM information_schema.columns WHERE table_name = 'v' ORDER BY ordinal_position"), "id|YES; name|YES; b|YES; double|NO");
    db.check_integrity().unwrap();
}

/// `WITH [LOCAL | CASCADED] CHECK OPTION` jak w PostgreSQL.
#[test]
fn view_check_option_like_postgres() {
    let mut db = TempDb::new();
    let run = |db: &TempDb, sql: &str| db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let violates = |db: &TempDb, sql: &str, view: &str, row: &str| {
        let e = sql_error(db.execute(sql, &[]));
        let expected = (format!("new row violates check option for view \"{view}\""), Some(format!("Failing row contains ({row}).")));
        assert_eq!((e.code, (e.message, e.detail)), ("44000", expected), "{sql}");
    };
    run(&db, "CREATE TABLE n (x INT, note TEXT)");
    run(&db, "CREATE VIEW pos AS SELECT x FROM n WHERE x > 0");
    run(&db, "CREATE VIEW small AS SELECT x FROM pos WHERE x < 10 WITH LOCAL CHECK OPTION");
    run(&db, "CREATE VIEW small2 AS SELECT x FROM pos WHERE x < 10 WITH CHECK OPTION");
    run(&db, "CREATE VIEW top AS SELECT x FROM small WHERE x <> 7");
    run(&db, "CREATE VIEW opt WITH (check_option = 'cascaded') AS SELECT x FROM pos");
    run(&db, "INSERT INTO small VALUES (5)");
    violates(&db, "INSERT INTO small VALUES (20)", "small", "20, null");
    run(&db, "INSERT INTO small VALUES (-5)"); // LOCAL: warunek `pos` (bez CHECK OPTION) nie jest sprawdzany
    violates(&db, "INSERT INTO small2 VALUES (-5)", "pos", "-5, null"); // CASCADED: najpierw najgłębszy
    violates(&db, "INSERT INTO small2 VALUES (20)", "small2", "20, null");
    run(&db, "INSERT INTO top VALUES (7)"); // `top` bez CHECK OPTION, ale `small` pod nim ma
    violates(&db, "INSERT INTO top VALUES (50)", "small", "50, null");
    violates(&db, "INSERT INTO opt VALUES (0)", "pos", "0, null");
    violates(&db, "UPDATE small SET x = 30 WHERE x = 5", "small", "30, null");
    assert_eq!(run(&db, "UPDATE small SET x = 6 WHERE x = 5"), 1);
    assert_eq!(show(&db, "SELECT x FROM n ORDER BY x"), "-5; 6; 7");
    // INSERT ... SELECT i błąd w środku: nic nie zostaje zapisane
    violates(&db, "INSERT INTO small SELECT g FROM generate_series(8, 11) AS g", "small", "10, null");
    assert_eq!(show(&db, "SELECT count(*) FROM n"), "3");
    // składnia i błędy
    for (sql, expected) in [
        ("CREATE VIEW bad AS SELECT DISTINCT x FROM n WITH CHECK OPTION", "0A000"),
        ("CREATE VIEW bad AS SELECT x + 1 AS y FROM n WITH LOCAL CHECK OPTION", "0A000"),
        ("CREATE VIEW bad WITH (check_option = other) AS SELECT x FROM n", "22023"),
        ("CREATE VIEW bad WITH (check_option) AS SELECT x FROM n", "22023"),
        ("CREATE VIEW bad WITH (fill = 1) AS SELECT x FROM n", "22023"),
        ("CREATE VIEW bad WITH (check_option = local) AS SELECT x FROM n WITH CHECK OPTION", "22023"),
    ] {
        assert_eq!(code(&db, sql), expected, "{sql}");
    }
    let e = sql_error(db.execute("CREATE VIEW bad AS SELECT DISTINCT x FROM n WITH CHECK OPTION", &[]));
    assert_eq!(e.message, "WITH CHECK OPTION is supported only on automatically updatable views");
    // widok pod nim nie musi się dać zmieniać przy tworzeniu (sprawdzane przy zapisie)
    run(&db, "CREATE VIEW dist AS SELECT DISTINCT x FROM n");
    run(&db, "CREATE VIEW over_dist AS SELECT x FROM dist WITH CHECK OPTION");
    assert_eq!(sql_error(db.execute("INSERT INTO over_dist VALUES (1)", &[])).message, "cannot insert into view \"dist\"");
    // OR REPLACE zmienia CHECK OPTION; zmiana nazwy i ponowne otwarcie pliku go zachowują
    run(&db, "CREATE OR REPLACE VIEW opt AS SELECT x FROM pos WITH LOCAL CHECK OPTION");
    run(&db, "ALTER VIEW small RENAME TO tiny");
    db.reopen();
    assert_eq!(
        show(&db, "SELECT table_name, check_option FROM information_schema.views ORDER BY 1"),
        "dist|NONE; opt|LOCAL; over_dist|CASCADED; pos|NONE; small2|CASCADED; tiny|LOCAL; top|NONE"
    );
    violates(&db, "INSERT INTO tiny VALUES (20)", "tiny", "20, null");
    run(&db, "INSERT INTO opt VALUES (0)"); // LOCAL bez własnego warunku: nic do sprawdzenia
    db.check_integrity().unwrap();
}

/// Losowe zmiany przez widoki (także widok na widoku, kolumna liczona, indeks) dają to samo, co te same zmiany
/// na tabeli z warunkami widoków wpisanymi w WHERE.
#[test]
fn random_writes_through_views_match_writes_to_table() {
    let through = Db::memory().unwrap();
    let direct = Db::memory().unwrap();
    for db in [&through, &direct] {
        for sql in [
            "CREATE TABLE a (id INT PRIMARY KEY, g INT, x INT, s TEXT)",
            "CREATE INDEX a_x ON a (x)",
            "CREATE VIEW va AS SELECT id, g, x, s, x + g AS total FROM a WHERE g < 7",
            "CREATE VIEW vb AS SELECT id, x AS y, s, total FROM va WHERE x > 20",
        ] {
            db.execute(sql, &[]).unwrap();
        }
    }
    let mut rng = Rng(0x5eed_f00d);
    let mut next = 1;
    for step in 0..400 {
        let k = rng.below(40);
        let s = format!("s{}", rng.below(4));
        let (via, plain) = match rng.below(7) {
            0 | 1 => {
                next += 1;
                let (g, x) = (rng.below(10), rng.below(60));
                (format!("INSERT INTO va (id, g, x, s) VALUES ({next}, {g}, {x}, '{s}') RETURNING id, total"),
                 format!("INSERT INTO a (id, g, x, s) VALUES ({next}, {g}, {x}, '{s}') RETURNING id, x + g"))
            }
            2 => {
                next += 1;
                let y = rng.below(60);
                (format!("INSERT INTO vb (id, y, s) VALUES ({next}, {y}, '{s}') RETURNING *"),
                 format!("INSERT INTO a (id, x, s) VALUES ({next}, {y}, '{s}') RETURNING id, x, s, x + g"))
            }
            3 => (format!("UPDATE va SET x = x + 1, s = '{s}' WHERE total > {k} RETURNING id, x, total"),
                  format!("UPDATE a SET x = x + 1, s = '{s}' WHERE g < 7 AND x + g > {k} RETURNING id, x, x + g")),
            4 => (format!("UPDATE vb SET y = y - {k} WHERE s = '{s}' RETURNING id, y"),
                  format!("UPDATE a SET x = x - {k} WHERE g < 7 AND x > 20 AND s = '{s}' RETURNING id, x")),
            5 => (format!("DELETE FROM vb WHERE y % 5 = {} RETURNING id, total", k % 5),
                  format!("DELETE FROM a WHERE g < 7 AND x > 20 AND x % 5 = {} RETURNING id, x + g", k % 5)),
            _ => (format!("UPDATE va SET g = g + 1 WHERE x BETWEEN {k} AND {} RETURNING id, g", k + 10),
                  format!("UPDATE a SET g = g + 1 WHERE g < 7 AND x BETWEEN {k} AND {} RETURNING id, g", k + 10)),
        };
        let sorted = |db: &Db, sql: &str| {
            let mut rows: Vec<String> = db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"))
                .map(|r| r.unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|"))
                .collect();
            rows.sort();
            rows.join("; ")
        };
        assert_eq!(sorted(&through, &via), sorted(&direct, &plain), "step {step}: {via}");
        if step % 50 == 0 {
            assert_eq!(show(&through, "SELECT * FROM a ORDER BY id"), show(&direct, "SELECT * FROM a ORDER BY id"));
        }
    }
    assert_eq!(show(&through, "SELECT * FROM a ORDER BY id"), show(&direct, "SELECT * FROM a ORDER BY id"));
    through.check_integrity().unwrap();
}


/// 42883 z podpowiedzią o rzutowaniu, jak w PostgreSQL.
#[test]
fn missing_function_and_operator_hints() {
    let db = Db::memory().unwrap();
    let hint = |sql: &str| {
        let e = sql_error(db.query(sql, &[]).map(|_| 0));
        assert_eq!(e.code, "42883", "{sql}");
        e.hint
    };
    let function = Some("No function matches the given name and argument types. You might need to add explicit type casts.".to_string());
    let operator = Some("No operator matches the given name and argument types. You might need to add explicit type casts.".to_string());
    assert_eq!(hint("SELECT lower(1)"), function);
    assert_eq!(hint("SELECT * FROM generate_series(1, 'a'::text)"), function);
    assert_eq!(hint("SELECT 1 + 'a'::text"), operator);
    assert_eq!(hint("SELECT - 'a'::text"), operator);
    // bez podpowiedzi tam, gdzie PostgreSQL jej nie daje
    let e = sql_error(db.query("SELECT 1 FROM nope", &[]).map(|_| 0));
    assert_eq!((e.code, e.hint), ("42P01", None));
}

#[test]
fn materialized_views_like_postgres() {
    let mut db = TempDb::new();
    let run = |db: &TempDb, sql: &str| db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let fails = |db: &TempDb, sql: &str, code: &str, message: &str, hint: Option<&str>| {
        let e = sql_error(db.execute(sql, &[]));
        assert_eq!((e.code, e.message.as_str(), e.hint.as_deref()), (code, message, hint), "{sql}");
    };
    let select_fails = |db: &TempDb, sql: &str| match db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()) {
        Err(Error::Sql(e)) => *e,
        other => panic!("{sql}: expected an error, got {other:?}"),
    };
    run(&db, "CREATE TABLE t (id INT PRIMARY KEY, g TEXT, n INT)");
    run(&db, "INSERT INTO t VALUES (1, 'a', 10), (2, 'a', 20), (3, 'b', 5)");
    run(&db, "CREATE MATERIALIZED VIEW m AS SELECT g, sum(n) AS total, count(*) FROM t GROUP BY g");
    assert_eq!(show(&db, "SELECT * FROM m ORDER BY g"), "a|30|2; b|5|1");
    // dane są kopią: zmiana tabeli nie zmienia widoku do REFRESH
    run(&db, "INSERT INTO t VALUES (4, 'c', 1)");
    assert_eq!(show(&db, "SELECT count(*) FROM m"), "2");
    run(&db, "REFRESH MATERIALIZED VIEW m");
    assert_eq!(show(&db, "SELECT g, total FROM m ORDER BY g"), "a|30; b|5; c|1");
    assert_eq!(show(&db, "SELECT m.total + 1 FROM m JOIN t ON t.g = m.g WHERE t.id = 4"), "2");

    // WITH NO DATA: nie wolno czytać do pierwszego REFRESH
    run(&db, "CREATE MATERIALIZED VIEW IF NOT EXISTS empty (x, y) AS SELECT id, g FROM t WITH NO DATA");
    run(&db, "CREATE MATERIALIZED VIEW IF NOT EXISTS empty AS SELECT 1"); // już jest – bez błędu
    let e = select_fails(&db, "SELECT * FROM empty");
    assert_eq!((e.code, e.message.as_str()), ("55000", "materialized view \"empty\" has not been populated"));
    assert_eq!(e.hint.as_deref(), Some("Use the REFRESH MATERIALIZED VIEW command."));
    run(&db, "CREATE VIEW over_empty AS SELECT x FROM empty"); // widok na niewypełnionym wolno utworzyć
    let concurrently = "CONCURRENTLY cannot be used when the materialized view is not populated";
    fails(&db, "REFRESH MATERIALIZED VIEW CONCURRENTLY empty", "0A000", concurrently, None);
    run(&db, "REFRESH MATERIALIZED VIEW empty WITH DATA");
    assert_eq!(show(&db, "SELECT * FROM over_empty ORDER BY x"), "1; 2; 3; 4");
    run(&db, "REFRESH MATERIALIZED VIEW empty WITH NO DATA");
    assert_eq!(select_fails(&db, "SELECT * FROM over_empty").code, "55000");
    run(&db, "REFRESH MATERIALIZED VIEW empty");

    // CONCURRENTLY: reguły PostgreSQL
    fails(&db, "REFRESH MATERIALIZED VIEW CONCURRENTLY m WITH NO DATA", "42601", "CONCURRENTLY and WITH NO DATA options cannot be used together", None);
    let hint = Some("Create a unique index with no WHERE clause on one or more columns of the materialized view.");
    fails(&db, "REFRESH MATERIALIZED VIEW CONCURRENTLY m", "55000", "cannot refresh materialized view \"public.m\" concurrently", hint);
    run(&db, "CREATE UNIQUE INDEX m_g_part ON m (g) WHERE total > 0");
    run(&db, "CREATE UNIQUE INDEX m_lower ON m (lower(g))");
    fails(&db, "REFRESH MATERIALIZED VIEW CONCURRENTLY m", "55000", "cannot refresh materialized view \"public.m\" concurrently", hint);
    run(&db, "CREATE UNIQUE INDEX m_g ON m (g)");
    run(&db, "UPDATE t SET n = 100 WHERE id = 3");
    run(&db, "REFRESH MATERIALIZED VIEW CONCURRENTLY m");
    assert_eq!(show(&db, "SELECT total FROM m WHERE g = 'b'"), "100");
    assert!(show(&db, "EXPLAIN SELECT total FROM m WHERE g = 'b'").contains("m_g"));
    // powtórzone wiersze; indeks unikalny pilnuje danych także przy zwykłym REFRESH
    run(&db, "CREATE MATERIALIZED VIEW dup AS SELECT g FROM t");
    run(&db, "CREATE UNIQUE INDEX dup_g ON dup (g) WHERE g = 'zzz'");
    let e = sql_error(db.execute("REFRESH MATERIALIZED VIEW CONCURRENTLY dup", &[]));
    assert_eq!(e.code, "21000");
    assert_eq!(e.message, "new data for materialized view \"dup\" contains duplicate rows without any null columns");
    assert_eq!(e.detail.as_deref(), Some("Row: (a)"));
    run(&db, "DROP INDEX dup_g");
    assert_eq!(sql_error(db.execute("CREATE UNIQUE INDEX dup_g ON dup (g)", &[])).code, "23505");
    run(&db, "DROP MATERIALIZED VIEW dup");

    // zmiany danych i DDL tabel
    fails(&db, "INSERT INTO m VALUES ('x', 1, 1)", "42809", "cannot change materialized view \"m\"", None);
    fails(&db, "UPDATE m SET total = 0", "42809", "cannot change materialized view \"m\"", None);
    fails(&db, "DELETE FROM m", "42809", "cannot change materialized view \"m\"", None);
    fails(&db, "TRUNCATE m", "42809", "\"m\" is not a table", None);
    fails(&db, "ALTER TABLE m ADD COLUMN z INT", "42809", "\"m\" is not a table", None);
    fails(&db, "DROP TABLE m", "42809", "\"m\" is not a table", Some("Use DROP MATERIALIZED VIEW to remove a materialized view."));
    fails(&db, "DROP VIEW m", "42809", "\"m\" is not a view", Some("Use DROP MATERIALIZED VIEW to remove a materialized view."));
    fails(&db, "DROP MATERIALIZED VIEW over_empty", "42809", "\"over_empty\" is not a materialized view", Some("Use DROP VIEW to remove a view."));
    fails(&db, "DROP MATERIALIZED VIEW t", "42809", "\"t\" is not a materialized view", Some("Use DROP TABLE to remove a table."));
    fails(&db, "DROP MATERIALIZED VIEW nope", "42P01", "materialized view \"nope\" does not exist", None);
    run(&db, "DROP MATERIALIZED VIEW IF EXISTS nope");
    fails(&db, "REFRESH MATERIALIZED VIEW t", "42809", "\"t\" is not a materialized view", None);
    fails(&db, "REFRESH MATERIALIZED VIEW over_empty", "42809", "\"over_empty\" is not a materialized view", None);
    fails(&db, "REFRESH MATERIALIZED VIEW nope", "42P01", "relation \"nope\" does not exist", None);
    fails(&db, "ALTER VIEW m RENAME TO m2", "42809", "\"m\" is not a view", None);
    fails(&db, "ALTER MATERIALIZED VIEW over_empty RENAME TO x", "42809", "\"over_empty\" is not a materialized view", None);
    fails(&db, "CREATE TABLE child (g TEXT REFERENCES m (g))", "42809", "referenced relation \"m\" is not a table", None);
    fails(&db, "CREATE MATERIALIZED VIEW m AS SELECT 1", "42P07", "relation \"m\" already exists", None);
    fails(&db, "CREATE MATERIALIZED VIEW c (a, b) AS SELECT 1", "42601", "too many column names were specified", None);
    assert_eq!(code(&db, "CREATE OR REPLACE MATERIALIZED VIEW x AS SELECT 1"), "42601");
    assert_eq!(code(&db, "CREATE MATERIALIZED VIEW x WITH (fill = 70) AS SELECT 1"), "22023");
    assert_eq!(code(&db, "CREATE MATERIALIZED VIEW x AS SELECT $1::int"), "0A000");
    // przez widok na widoku zmaterializowanym też nie
    run(&db, "CREATE VIEW over_m AS SELECT g, total FROM m");
    let e = sql_error(db.execute("UPDATE over_m SET total = 1", &[]));
    assert_eq!((e.code, e.detail.as_deref()), ("55000", Some("Views that do not select from a single table or view are not automatically updatable.")));

    // zależności jak w PostgreSQL
    let e = sql_error(db.execute("DROP TABLE t", &[]));
    assert_eq!(e.code, "2BP01");
    assert_eq!(
        e.detail.as_deref(),
        Some("materialized view empty depends on table t\nmaterialized view m depends on table t\nview over_m depends on materialized view m\nview over_empty depends on materialized view empty")
    );
    let e = sql_error(db.execute("ALTER TABLE t ALTER COLUMN n TYPE BIGINT", &[]));
    assert_eq!(e.detail.as_deref(), Some("rule _RETURN on materialized view m depends on column \"n\""));
    // zmiana nazwy: tabela pod spodem, sam widok i jego kolumna
    run(&db, "ALTER TABLE t RENAME COLUMN g TO grp");
    run(&db, "ALTER MATERIALIZED VIEW m RENAME TO sums");
    run(&db, "ALTER MATERIALIZED VIEW sums RENAME COLUMN total TO sum_n");
    run(&db, "ALTER TABLE sums RENAME COLUMN count TO cnt");
    run(&db, "ALTER MATERIALIZED VIEW IF EXISTS nope RENAME TO x");
    assert_eq!(show(&db, "SELECT * FROM over_m ORDER BY g"), "a|30; b|100; c|1");
    run(&db, "INSERT INTO t VALUES (5, 'a', 1)");
    run(&db, "REFRESH MATERIALIZED VIEW CONCURRENTLY sums");
    assert_eq!(show(&db, "SELECT g, sum_n, cnt FROM sums ORDER BY g"), "a|31|3; b|100|1; c|1|1");
    db.check_integrity().unwrap();

    // information_schema jak w PostgreSQL: bez widoków zmaterializowanych
    let names = "SELECT table_name FROM information_schema.tables WHERE table_schema = 'public' ORDER BY 1";
    assert_eq!(show(&db, names), "over_empty; over_m; t");
    assert_eq!(show(&db, "SELECT count(*) FROM information_schema.columns WHERE table_name = 'sums'"), "0");
    assert_eq!(show(&db, "SELECT table_name FROM information_schema.views ORDER BY 1"), "over_empty; over_m");
    assert_eq!(show(&db, "SELECT count(*) FROM information_schema.view_table_usage"), "0");
    // … poza trybem katalogu sterownika JDBC
    let catalog = jadeite::__ffi::catalog_scope(|| show(&db, "SELECT table_name, table_type FROM information_schema.tables WHERE table_name IN ('sums', 't') ORDER BY 1"));
    assert_eq!(catalog, "sums|MATERIALIZED VIEW; t|BASE TABLE");
    let columns = jadeite::__ffi::catalog_scope(|| show(&db, "SELECT column_name, data_type, is_updatable FROM information_schema.columns WHERE table_name = 'sums'"));
    assert_eq!(columns, "g|text|NO; sum_n|bigint|NO; cnt|bigint|NO");

    // trwałość i rollback
    db.reopen();
    assert_eq!(show(&db, "SELECT g, sum_n FROM sums ORDER BY g"), "a|31; b|100; c|1");
    assert_eq!(show(&db, "SELECT count(*) FROM empty"), "4");
    let mut tx = db.begin().unwrap();
    tx.execute("REFRESH MATERIALIZED VIEW empty WITH NO DATA", &[]).unwrap();
    tx.execute("DROP MATERIALIZED VIEW sums CASCADE", &[]).unwrap();
    drop(tx);
    assert_eq!(show(&db, "SELECT count(*) FROM empty"), "4");
    assert_eq!(show(&db, "SELECT count(*) FROM over_m"), "3");
    // CASCADE z tabeli usuwa widoki zmaterializowane razem z ich danymi i indeksami
    run(&db, "DROP TABLE t CASCADE");
    assert_eq!(show(&db, "SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public'"), "0");
    assert_eq!(code(&db, "SELECT * FROM sums"), "42P01");
    run(&db, "CREATE TABLE sums (x INT)"); // nazwa i indeksy zwolnione
    run(&db, "CREATE INDEX m_g ON sums (x)");
    db.check_integrity().unwrap();
    db.reopen();
    db.check_integrity().unwrap();
}

/// Losowe zmiany tabeli i odświeżenia: widok zmaterializowany (także czytany przez swoje indeksy) zawsze
/// równy swojemu zapytaniu z chwili ostatniego REFRESH.
#[test]
fn random_refreshes_match_query() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, g INT, n INT)",
        "CREATE MATERIALIZED VIEW m AS SELECT g, count(*) AS c, sum(n) AS s FROM t GROUP BY g",
        "CREATE UNIQUE INDEX m_g ON m (g)",
        "CREATE INDEX m_c ON m (c)",
        "CREATE MATERIALIZED VIEW big AS SELECT id, n FROM t WHERE n > 50 WITH NO DATA",
        "CREATE INDEX big_n ON big (n)",
    ]);
    let query = "SELECT g, count(*) AS c, sum(n) AS s FROM t GROUP BY g ORDER BY g";
    let mut rng = Rng(0x0dd_ba11);
    let (mut expected, mut big) = (show(&db, query), None::<String>);
    for step in 0..400 {
        let id = rng.below(60);
        let sql = match rng.below(10) {
            0..=3 => format!("INSERT INTO t VALUES ({id}, {}, {})", rng.below(8), rng.below(100)),
            4 | 5 => format!("UPDATE t SET n = {}, g = {} WHERE id = {id}", rng.below(100), rng.below(8)),
            6 => format!("DELETE FROM t WHERE id = {id}"),
            7 => {
                expected = show(&db, query);
                let concurrently = if rng.below(2) == 0 { "CONCURRENTLY " } else { "" };
                format!("REFRESH MATERIALIZED VIEW {concurrently}m")
            }
            8 => {
                let data = rng.below(3) != 0;
                big = data.then(|| show(&db, "SELECT id, n FROM t WHERE n > 50 ORDER BY id"));
                format!("REFRESH MATERIALIZED VIEW big WITH {}DATA", if data { "" } else { "NO " })
            }
            _ => {
                db.reopen();
                continue;
            }
        };
        let outcome = code(&db, &sql);
        assert!(outcome == "ok" || (outcome == "23505" && sql.starts_with("INSERT")), "{sql}: {outcome}");
        assert_eq!(show(&db, "SELECT * FROM m ORDER BY g"), expected, "krok {step}");
        let g = rng.below(8);
        let by_index: String = show(&db, &format!("SELECT * FROM m WHERE g = {g}"));
        let all = show(&db, &format!("SELECT * FROM m WHERE g + 0 = {g}"));
        assert_eq!(by_index, all, "krok {step}");
        match &big {
            Some(rows) => {
                assert_eq!(&show(&db, "SELECT * FROM big ORDER BY id"), rows, "krok {step}");
                assert_eq!(show(&db, "SELECT count(*) FROM big WHERE n > 75"), show(&db, "SELECT count(*) FROM big WHERE n + 0 > 75"));
            }
            None => assert_eq!(code(&db, "SELECT * FROM big"), "55000"),
        }
    }
    db.check_integrity().unwrap();
}

/// Losowe zmiany nazw tabel, kolumn, widoków i kolumn widoków (także dziwne nazwy) nie zmieniają wyników widoków –
/// ani przed ponownym otwarciem pliku, ani po nim (tekst widoku jest wtedy czytany i wiązany od nowa).
#[test]
fn random_renames_keep_views_working() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t1 (id INT PRIMARY KEY, a INT, b TEXT)",
        "CREATE TABLE t2 (id INT PRIMARY KEY, t1_id INT, c INT)",
        "INSERT INTO t1 VALUES (1, 10, 'x'), (2, 20, 'y'), (3, NULL, 'x'), (4, 5, NULL)",
        "INSERT INTO t2 VALUES (1, 1, 5), (2, 1, 7), (3, 2, 9), (4, 4, NULL)",
    ]);
    // {t1}, {t2} = tabele; {t1.a} = kolumna (nazwy z cudzysłowem, jeśli trzeba)
    let templates = [
        "SELECT * FROM {t1}",
        "SELECT s.* FROM (SELECT * FROM {t1}) s",
        "SELECT x.* FROM {t1} x WHERE x.{t1.id} > 1",
        "SELECT {t1.a}, {t1.b} FROM {t1} ORDER BY {t1.a} NULLS FIRST LIMIT 3",
        "SELECT {t1.a} AS {t1.b}, {t1.b} AS {t1.a} FROM {t1} ORDER BY {t1.b}",
        "WITH w AS (SELECT {t1.a}, {t1.b} FROM {t1}) SELECT * FROM w WHERE {t1.a} > 0",
        "SELECT {t1.a}, (SELECT max({t2.c}) FROM {t2} WHERE {t2.t1_id} = {t1}.{t1.id}) FROM {t1}",
        "SELECT (SELECT {t2.c} FROM {t2} WHERE {t2.id} = 1), {t1.a}::text FROM {t1}",
        "SELECT {t1.b}, count(*), sum({t1.a}) FROM {t1} GROUP BY {t1.b}",
        "SELECT {t1.a} FROM {t1} UNION SELECT {t2.c} FROM {t2}",
        "SELECT u.* FROM (SELECT {t1.a} FROM {t1} UNION ALL SELECT {t2.c} FROM {t2}) u",
        "SELECT {t1.a}, row_number() OVER (PARTITION BY {t1.b} ORDER BY {t1.id}) FROM {t1}",
        "SELECT {t1}.*, {t2.c} FROM {t1} JOIN {t2} ON {t2.t1_id} = {t1}.{t1.id}",
        "SELECT {t1.a}, g FROM {t1}, generate_series(1, {t1}.{t1.id}) g",
        "SELECT {t1.a} FROM {t1} WHERE EXISTS (SELECT 1 FROM {t2} WHERE {t2.t1_id} = {t1}.{t1.id})",
        "SELECT CAST({t2.c} AS bigint), {t2.c} + 1 FROM {t2} LEFT JOIN {t1} ON {t1}.{t1.id} = {t2.t1_id}",
        "WITH RECURSIVE r(n) AS (SELECT {t1.id} FROM {t1} WHERE {t1.id} = 1 UNION ALL SELECT n + 1 FROM r WHERE n < 3) SELECT n FROM r",
    ];
    // nazwy logiczne → bieżące
    let mut tables = vec![("t1".to_string(), vec!["id", "a", "b"]), ("t2".to_string(), vec!["id", "t1_id", "c"])];
    let mut columns: Vec<Vec<String>> = tables.iter().map(|(_, c)| c.iter().map(|s| s.to_string()).collect()).collect();
    let fill = |template: &str, tables: &[(String, Vec<&str>)], columns: &[Vec<String>]| {
        let mut out = template.to_string();
        for (i, (name, logical)) in tables.iter().enumerate() {
            let t = format!("t{}", i + 1);
            for (j, l) in logical.iter().enumerate() {
                out = out.replace(&format!("{{{t}.{l}}}"), &quote(&columns[i][j]));
            }
            out = out.replace(&format!("{{{t}}}"), &quote(name));
        }
        out
    };
    fn quote(s: &str) -> String {
        format!("\"{}\"", s.replace('"', "\"\""))
    }
    let sorted = |db: &Db, view: &str| -> String {
        let rows = db.query(&format!("SELECT * FROM {}", quote(view)), &[]).unwrap_or_else(|e| panic!("{view}: {e}"));
        let mut rows: Vec<String> = rows.map(|r| r.unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|")).collect();
        rows.sort();
        rows.join("; ")
    };
    // widoki: (bieżąca nazwa, oczekiwany wynik)
    let mut views: Vec<(String, String)> = Vec::new();
    for (i, t) in templates.iter().enumerate() {
        let name = format!("v{i}");
        db.execute(&format!("CREATE VIEW {name} AS {}", fill(t, &tables, &columns)), &[]).unwrap_or_else(|e| panic!("{t}: {e}"));
        let expected = sorted(&db, &name);
        views.push((name, expected));
    }
    // widoki na widokach i widok zmaterializowany
    for (name, sql) in [("w_over", "SELECT * FROM v2 WHERE id > 2"), ("w_over2", "SELECT * FROM w_over")] {
        db.execute(&format!("CREATE VIEW {name} AS {sql}"), &[]).unwrap();
        let expected = sorted(&db, name);
        views.push((name.to_string(), expected));
    }
    db.execute("CREATE MATERIALIZED VIEW m AS SELECT * FROM v12", &[]).unwrap();
    db.execute("CREATE VIEW over_m AS SELECT m.c FROM m", &[]).unwrap();
    for name in ["m", "over_m"] {
        let expected = sorted(&db, name);
        views.push((name.to_string(), expected));
    }
    let bases = ["Mixed Case", "select", "a", "żółw", "q\"q", "order by", "x"];
    let mut rng = Rng(0x7e57_ab1e);
    let mut fresh = 0;
    let mut next_name = |rng: &mut Rng| {
        fresh += 1;
        format!("{}{fresh}", bases[rng.below(bases.len() as u64) as usize])
    };
    for step in 0..120 {
        let sql = match rng.below(9) {
            0..=3 => {
                let t = rng.below(2) as usize;
                let c = rng.below(3) as usize;
                let new = next_name(&mut rng);
                let sql = format!("ALTER TABLE {} RENAME COLUMN {} TO {}", quote(&tables[t].0), quote(&columns[t][c]), quote(&new));
                columns[t][c] = new;
                sql
            }
            4 => {
                let t = rng.below(2) as usize;
                let new = next_name(&mut rng);
                let sql = format!("ALTER TABLE {} RENAME TO {}", quote(&tables[t].0), quote(&new));
                tables[t].0 = new;
                sql
            }
            5 => {
                let v = rng.below(views.len() as u64) as usize;
                let new = next_name(&mut rng);
                let kind = if v == views.len() - 2 { "MATERIALIZED VIEW" } else { "VIEW" };
                let sql = format!("ALTER {kind} {} RENAME TO {}", quote(&views[v].0), quote(&new));
                views[v].0 = new;
                sql
            }
            6 => {
                // kolumna zwykłego widoku (bez widoku zmaterializowanego – jego kolumn nie ma w information_schema)
                let v = rng.below(views.len() as u64) as usize;
                if v == views.len() - 2 {
                    continue;
                }
                let names: Vec<String> = db
                    .query("SELECT column_name FROM information_schema.columns WHERE table_name = $1 ORDER BY ordinal_position", &[Value::Text(views[v].0.clone())])
                    .unwrap()
                    .map(|r| r.unwrap()[0].to_string())
                    .collect();
                let old = &names[rng.below(names.len() as u64) as usize];
                format!("ALTER VIEW {} RENAME COLUMN {} TO {}", quote(&views[v].0), quote(old), quote(&next_name(&mut rng)))
            }
            7 => {
                let t = rng.below(2) as usize;
                format!("ALTER TABLE {} ADD COLUMN {} INT DEFAULT 1", quote(&tables[t].0), quote(&next_name(&mut rng)))
            }
            _ => {
                db.reopen();
                db.check_integrity().unwrap();
                continue;
            }
        };
        db.execute(&sql, &[]).unwrap_or_else(|e| panic!("krok {step}: {sql}: {e}"));
        for (name, expected) in &views {
            assert_eq!(&sorted(&db, name), expected, "krok {step}: {sql}; widok {name}");
        }
    }
    db.check_integrity().unwrap();
    db.reopen();
    for (name, expected) in &views {
        assert_eq!(&sorted(&db, name), expected, "po ponownym otwarciu; widok {name}");
    }
}

/// Zmiana nazwy kolumny pod widokiem zachowuje nazwy kolumn podzapytań i CTE (jak w PostgreSQL, który pokazuje
/// wtedy `t.nowa AS stara`); kolumny z `JOIN ... USING` jeszcze nie da się przemianować.
#[test]
fn renaming_columns_under_views_keeps_output_names() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "CREATE TABLE u (id INT PRIMARY KEY, c INT)",
        "INSERT INTO t VALUES (1, 10)",
        "INSERT INTO u VALUES (1, 5)",
        "CREATE VIEW sub AS SELECT s.a FROM (SELECT * FROM t) s ORDER BY a",
        "CREATE VIEW cte AS WITH w AS (SELECT a, a::text FROM t) SELECT count(*) AS n FROM w",
        "CREATE VIEW joined AS SELECT * FROM t JOIN u USING (id)",
    ]);
    db.execute("ALTER TABLE t RENAME COLUMN a TO amount", &[]).unwrap();
    let definition = |v: &str| show(&db, &format!("SELECT view_definition FROM information_schema.views WHERE table_name = '{v}'"));
    assert_eq!(definition("sub"), "SELECT s.a FROM (SELECT t.id, t.amount AS a FROM public.t) s ORDER BY a");
    assert_eq!(definition("cte"), "WITH w AS (SELECT t.amount AS a, t.amount::text AS a FROM public.t) SELECT count(*) AS n FROM w");
    assert_eq!(show(&db, "SELECT * FROM sub"), "10");
    assert_eq!(show(&db, "SELECT * FROM cte"), "1");
    // kolumna z `USING` zachowuje w widoku starą nazwę dzięki liście nazw za aliasem
    db.execute("ALTER TABLE u RENAME COLUMN id TO uid", &[]).unwrap();
    assert_eq!(definition("joined"), "SELECT id, t.amount AS a, u.c FROM public.t JOIN public.u AS u(id) USING (id)");
    db.execute("ALTER TABLE u RENAME COLUMN c TO cc", &[]).unwrap();
    assert_eq!(show(&db, "SELECT * FROM joined"), "1|10|5");
}

/// Najgłębsze dozwolone wejścia mieszczą się na małym stosie. Biblioteka jest wołana z wątków JVM (zwykle 1 MiB
/// stosu, a część zajmują już ramki Javy), a przepełnienie stosu kończy cały proces – także JVM. W release 512 KiB
/// (najgłębsze z tych zapytań potrzebuje ~360 KiB); debug ma kilka razy większe ramki. W wersji release dodajemy
/// 96 KiB zapasu (`HARD_RESERVE` z `routine.rs`), który zostaje u dołu prawdziwego stosu wątku. Na Macu z ARM próg
/// użytkowy jest niższy (400 KiB zamiast 512 KiB), bo na Windows x64 to samo wiązanie wyrażeń zajmuje o ok. 1/3 więcej:
/// zapas ma się skończyć tutaj, a nie dopiero w CI.
#[test]
fn deepest_inputs_fit_on_a_small_stack() {
    let stack = match () {
        _ if cfg!(debug_assertions) => 8 << 20,
        _ if cfg!(all(target_os = "macos", target_arch = "aarch64")) => 496 << 10,
        _ => 608 << 10,
    };
    let nest = |n: usize, open: &str, inner: &str, close: &str| format!("{}{inner}{}", open.repeat(n), close.repeat(n));
    let deep = nest(999, "[", "{\"a\": 1}", "]"); // głębokość 1000 = MAX_DEPTH
    let mut queries = vec![
        "CREATE TABLE j (v jsonb, w json)".to_string(),
        "CREATE INDEX ON j USING gin (v)".to_string(),
        "CREATE INDEX ON j USING gin (v jsonb_path_ops)".to_string(),
        format!("INSERT INTO j VALUES ('{deep}', '{deep}')"),
        "SELECT v::text, w::text, v = v, v @> v, v <@ v, jsonb_set(v, '{0}', '1')::text, (v || v)::text, jsonb_pretty(v), \
         w -> 0, v #> '{0,0}', jsonb_strip_nulls(v), jsonb_typeof(v) FROM j"
            .to_string(),
        "SELECT v FROM j ORDER BY v".to_string(),
        format!("SELECT 'a'{} < 'b'", " COLLATE \"en-x-icu\"".repeat(98)),
        format!("SELECT '{}' COLLATE \"en-x-icu\" < 'b'", "ą".repeat(100_000)),
        "SELECT jsonb_agg(v)::text FROM j".to_string(),
        "SELECT to_jsonb(v)::text FROM j".to_string(),
        "UPDATE j SET v = jsonb_set(v, '{0}', '2') RETURNING v::text".to_string(),
        format!("SELECT '{deep}'::jsonb = '{deep}'::jsonb, '{deep}'::json -> 0"),
        format!("SELECT {}", nest(99, "(", "1", ")")),
        format!("SELECT {}", nest(99, "lower(", "'a'", ")")),
        format!("SELECT {}", nest(99, "coalesce(", "1", ", 1)")),
        format!("SELECT {}", nest(49, "CASE WHEN true THEN ", "1", " END")),
        format!("SELECT {}", nest(11, "(SELECT ", "1", ")")),
        format!("SELECT {}", nest(99, "generate_series(1, ", "1", ")")),
        format!("SELECT 1 FROM j t0{}", (1..99).map(|i| format!(" JOIN j t{i} ON true")).collect::<String>()),
        format!("SELECT {0}, {0} = {0}, row_to_json({0}), to_jsonb({0})", nest(20, "ROW(", "1", ")")),
        "SELECT JSON_VALUE(v, '$[*]' DEFAULT 1 ON ERROR), JSON_QUERY(v, '$' RETURNING int[] NULL ON ERROR), w IS JSON WITH UNIQUE KEYS, JSON_QUERY(v, '$[*]' WITH WRAPPER), json_strip_nulls(w), JSON_ARRAY(v, w RETURNING jsonb) FROM j".to_string(),
        format!("SELECT * FROM jsonb_to_recordset('[{{\"a\": {}}}]') AS x(a jsonb)", &deep[2..deep.len() - 2]),
        format!("SELECT {}", nest(99, "JSON_ARRAY(", "1", ")")),
        format!("SELECT {}", nest(49, "JSON_VALUE(JSON_SCALAR(", "1", "), '$')")),
        format!("SELECT {}", nest(49, "JSON_VALUE(jsonb '1', '$' DEFAULT ", "'1'", " ON ERROR)")),
        format!("SELECT * FROM JSON_TABLE(jsonb '[]', '$' COLUMNS ({}a int{})) t", "NESTED PATH '$' COLUMNS (".repeat(90), ")".repeat(90)),
        format!("SELECT * FROM jsonb_to_record('{{\"a\": {}}}') AS x(a text)", &deep[2..deep.len() - 2]),
        format!("SELECT q, 'a'::tsvector @@ q FROM (SELECT '{}'::tsquery AS q) s", nest(199, "a & (", "a", ")")),
    ];
    // pełny tekst: wędrówka po dokumencie i przepisywanie najgłębszego zapytania
    queries.insert(8, "SELECT json_to_tsvector(w, '\"all\"'), to_tsvector(v), ts_headline(w, 'a'), ts_headline(v, 'a') FROM j".into());
    queries.push(format!("SELECT ts_rewrite('{0}', 'b', 'c'), ts_rewrite('{0}', 'a & a', '{0}')", nest(199, "a & (", "b", ")")));
    queries.push(format!("SELECT ts_rewrite('{}', 'b', '')", nest(99, "!(a | ", "b", ")")));
    // zapytanie rosnące w pętli dochodzi do limitu wysokości drzewa i kończy się błędem 54001
    for step in ["ts_rewrite(q, ''b'', ''!(a | b)'')", "ts_rewrite(q, ''b'', q)", "!!(q || ''a'')", "(''a'' || q) <-> ''b''", "!!(q && ''a'')"] {
        queries.push(format!(
            "DO 'DECLARE q tsquery := ''!(a | b)''; p tsquery; BEGIN BEGIN FOR i IN 1..1200 LOOP p := {step}; q := p; END LOOP; EXCEPTION WHEN statement_too_complex THEN NULL; END; \
             CREATE TABLE grown (g tsquery); INSERT INTO grown VALUES (q); PERFORM g @@ ''a''::tsvector, g::text, g = g, numnode(g), querytree(g), ts_rewrite(g, ''zz'', ''z''), ts_headline(''a b'', g), \
             ts_rank(''a:1 b:2'', g), ts_rank_cd(''a:1 b:2'', g) FROM grown; DROP TABLE grown; END'"
        ));
    }
    // XML: najgłębszy dokument, najgłębsza ścieżka i najwięcej zagnieżdżonych wywołań
    let xml = nest(256, "<a>", "1", "</a>");
    queries.push("CREATE TABLE jx (x xml)".into());
    queries.push(format!("INSERT INTO jx VALUES ('{xml}')"));
    queries.push("SELECT x, xpath('//a[1]', x), xmlserialize(document x as text indent), x IS DOCUMENT, xmlconcat(x, x), xmlelement(name b, x) FROM jx".into());
    queries.push(format!("SELECT xpath('{}', x) FROM jx", nest(28, "a[", "1", "]")));
    queries.push(format!("SELECT xpath('{}', x) FROM jx", nest(55, "(", "1", ")")));
    queries.push(format!("SELECT t.* FROM jx, xmltable('//a' passing x columns n for ordinality, a xml path '.', b text path '{}') t LIMIT 1", "a/".repeat(100) + "a"));
    queries.push(format!("SELECT {}", nest(49, "xmlelement(name a, ", "1", ")")));
    queries.push(format!("SELECT {}", nest(49, "xmlforest(", "1", " AS a)")));
    // jsonpath: limit 64 poziomów, każdy filtr kosztuje jeden, a kroki liczą się do tego samego limitu
    let filters = format!("${}", nest(30, " ? (@", "", " > 1)"));
    let exists = format!("$ ? ({})", nest(30, "exists (@ ? (", "@ > 1", "))"));
    for path in [filters, exists, format!("${}", "[0]".repeat(60)), format!("${}.abs()", ".**".repeat(3)), nest(60, "(", "1", ")"), format!("{}1", "- ".repeat(50))] {
        queries.push(format!("SELECT '{path}'::jsonpath::text, jsonb_path_query_array('{deep}', '{path}', '{{}}', true)"));
    }
    queries.push("DELETE FROM j".to_string());
    // funkcja wołająca samą siebie ma własny limit stosu, a jej treść może być najgłębszym dozwolonym wyrażeniem
    queries.push("CREATE FUNCTION endless(n integer) RETURNS integer LANGUAGE sql AS 'SELECT CASE WHEN n > 0 THEN endless(n + 1) END'".into());
    queries.push(format!("CREATE FUNCTION wide(n integer) RETURNS integer LANGUAGE sql AS 'SELECT {} + endless(n)'", nest(94, "coalesce(", "n", ", 1)")));
    queries.push("SELECT wide(0)".to_string());
    // PL/pgSQL: najgłębiej zagnieżdżone instrukcje, w nich najgłębsze wyrażenie albo następne wywołanie
    let blocks = |inner: &str| format!("BEGIN {} {inner} {} END", "FOR i IN 1..1 LOOP ".repeat(49), "END LOOP; ".repeat(49));
    let inner = format!("n := {};", nest(45, "coalesce(", "n", ", 1)"));
    queries.push(format!("CREATE FUNCTION blocks(n integer) RETURNS void LANGUAGE plpgsql AS '{}'", blocks(&inner)));
    queries.push("SELECT blocks(0)".to_string());
    queries.push(format!("CREATE FUNCTION spiral(n integer) RETURNS void LANGUAGE plpgsql AS '{}'", blocks("PERFORM spiral(n); PERFORM wide(1);")));
    queries.push("CREATE FUNCTION chain(n integer) RETURNS integer LANGUAGE plpgsql AS 'DECLARE r record; BEGIN FOR r IN SELECT chain(n + 1) AS v LOOP RETURN r.v; END LOOP; END'".into());
    queries.push(format!("CREATE FUNCTION wide_chain(n integer) RETURNS integer LANGUAGE plpgsql AS 'BEGIN RETURN {}; END'", nest(94, "coalesce(", "wide_chain(n)", ", 1)")));
    // pierwsze planowanie ciężkiej treści wypada dopiero na dnie rekurencji
    for (name, language) in [("late", "sql"), ("later", "plpgsql")] {
        let body = if language == "sql" { format!("SELECT {}", nest(94, "coalesce(", "n", ", 1)")) } else { blocks(&inner) };
        queries.push(format!("CREATE FUNCTION heavy_{name}(n integer) RETURNS {} LANGUAGE {language} AS '{body}'", if language == "sql" { "integer" } else { "void" }));
        queries.push(format!("CREATE FUNCTION {name}(n integer) RETURNS integer LANGUAGE plpgsql AS 'BEGIN IF n = 0 THEN PERFORM heavy_{name}(1); RETURN 0; END IF; RETURN {name}(n - 1); END'"));
    }
    // partycje partycji, do granicy poziomów, z najgłębszym wyrażeniem w kluczu i wyzwalaczem
    queries.push("CREATE TABLE z0 (a int, b text) PARTITION BY RANGE (a)".into());
    for i in 1..31 {
        let key = if i < 30 { format!(" PARTITION BY RANGE ({})", if i % 2 == 0 { "a".to_string() } else { nest(94, "coalesce(", "a", ", 1)") }) } else { String::new() };
        queries.push(format!("CREATE TABLE z{i} PARTITION OF z{} DEFAULT{key}", i - 1));
    }
    queries.extend(["CREATE INDEX zi ON z0 (a)", "INSERT INTO z0 VALUES (1, 'x')", "UPDATE z0 SET a = 2", "SELECT * FROM z0 WHERE a = 2", "ALTER TABLE z0 ADD c int", "DROP TABLE z0"].map(String::from));
    // wywołanie w głębi innego wyrażenia: stos sprzed funkcji też się liczy
    let outside = format!("SELECT {}", nest(94, "coalesce(", "wide_chain(1)", ", 1)"));
    queries.push("CREATE TABLE trig_t (id INT PRIMARY KEY)".into());
    queries.push("CREATE FUNCTION trig_f() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM endless(1); RETURN NEW; END'".into());
    queries.push("CREATE TRIGGER trig_t_bi BEFORE INSERT ON trig_t FOR EACH ROW EXECUTE FUNCTION trig_f()".into());
    queries.push("CREATE TABLE trig_rec_b (id SERIAL PRIMARY KEY)".into());
    queries.push("CREATE FUNCTION trig_rec_bf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO trig_rec_b DEFAULT VALUES; RETURN NEW; END'".into());
    queries.push("CREATE TRIGGER trig_rec_b_bi BEFORE INSERT ON trig_rec_b FOR EACH ROW EXECUTE FUNCTION trig_rec_bf()".into());
    queries.push("CREATE TABLE trig_rec_a (id SERIAL PRIMARY KEY)".into());
    queries.push("CREATE FUNCTION trig_rec_af() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO trig_rec_a DEFAULT VALUES; RETURN NULL; END'".into());
    queries.push("CREATE TRIGGER trig_rec_a_ai AFTER INSERT ON trig_rec_a FOR EACH ROW EXECUTE FUNCTION trig_rec_af()".into());
    queries.push("CREATE FUNCTION exc_ok() RETURNS int LANGUAGE plpgsql AS 'BEGIN BEGIN PERFORM 1 / 0; EXCEPTION WHEN division_by_zero THEN RETURN 7; END; END'".into());
    queries.push("SELECT exc_ok()".into());
    queries.push("CREATE PROCEDURE proc_rec(n int) LANGUAGE plpgsql AS 'BEGIN CALL proc_rec(n + 1); END'".into());
    // EXCEPTION na każdym poziomie, EXECUTE i DO, których treść jest czytana dopiero na dnie rekurencji
    let guarded = |inner: &str| format!("BEGIN {} {inner} {} END", "BEGIN ".repeat(49), "EXCEPTION WHEN division_by_zero THEN n := 0; END; ".repeat(49));
    queries.push(format!("CREATE FUNCTION guarded(n integer) RETURNS void LANGUAGE plpgsql AS '{}'", guarded(&inner)));
    queries.push("SELECT guarded(0)".into());
    queries.push(format!("CREATE FUNCTION guarded_rec(n integer) RETURNS void LANGUAGE plpgsql AS '{}'", guarded("PERFORM guarded_rec(n + 1);")));
    queries.push("CREATE FUNCTION exec_rec(n integer) RETURNS void LANGUAGE plpgsql AS 'BEGIN EXECUTE ''SELECT exec_rec($1)'' USING n + 1; END'".into());
    queries.push("CREATE FUNCTION loop_rec(n integer) RETURNS void LANGUAGE plpgsql AS 'DECLARE r record; BEGIN FOR r IN EXECUTE ''SELECT loop_rec(1)'' LOOP END LOOP; END'".into());
    queries.push("CREATE FUNCTION cursor_rec(n integer) RETURNS void LANGUAGE plpgsql AS 'DECLARE c CURSOR FOR SELECT cursor_rec(1); BEGIN OPEN c; END'".into());
    queries.push(format!("CREATE PROCEDURE do_rec() LANGUAGE plpgsql AS $p$ BEGIN DO $d$ {} $d$; END $p$", blocks("CALL do_rec();")));
    // Na Linuksie glibc potrafi oddać dla 608 KiB stos 2 MiB z cache (4× więcej), gdzie 150 zagnieżdżonych `DO` się mieści;
    // 600 przekracza zarówno 2 MiB w release, jak i 8 MiB w debug.
    let nested_do = (0..600)
        .fold("BEGIN END".to_string(), |body, i| format!("BEGIN DO $d{i}$ {body} $d{i}$; END"));
    let nested_do = format!("DO $top$ {nested_do} $top$");
    let rows = format!("SELECT {}", nest(99, "ROW(", "1", ")"));
    let overflow = [
        rows.as_str(),
        "SELECT guarded_rec(1)",
        "SELECT exec_rec(1)",
        "SELECT loop_rec(1)",
        "SELECT cursor_rec(1)",
        "SELECT endless(1)",
        "SELECT wide(1)",
        "SELECT spiral(1)",
        "SELECT chain(1)",
        "SELECT wide_chain(1)",
        &outside,
        "INSERT INTO trig_t VALUES (1) RETURNING id",
        "INSERT INTO trig_rec_b DEFAULT VALUES RETURNING id",
        "INSERT INTO trig_rec_a DEFAULT VALUES RETURNING id",
    ];
    let db = Db::memory().unwrap();
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn_scoped(s, || {
                for sql in &queries {
                    if !sql.starts_with("SELECT") && !sql.contains("RETURNING") {
                        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{}…: {e}", &sql[..sql.len().min(60)]));
                        continue;
                    }
                    let rows = db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>());
                    let rows = rows.unwrap_or_else(|e| panic!("{}…: {e}", &sql[..sql.len().min(60)]));
                    // tekst wyniku też (sterownik JDBC wysyła jsonb jako tekst)
                    rows.iter().for_each(|r| r.values().iter().for_each(|v| drop(v.to_string())));
                    for explain in ["EXPLAIN", "EXPLAIN ANALYZE"] {
                        db.query(&format!("{explain} {sql}"), &[]).unwrap_or_else(|e| panic!("{explain} {}…: {e}", &sql[..sql.len().min(60)]));
                    }
                }
                for (n, f) in (1..60).flat_map(|n| [(n, "late"), (n, "later")]) {
                    let fresh = Db::memory().unwrap(); // bez zapamiętanych planów
                    queries.iter().filter(|q| q.contains(f)).for_each(|q| assert!(fresh.execute(q, &[]).is_ok()));
                    let sql = format!("SELECT {f}({n})");
                    let done = fresh.query(&sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>());
                    assert!(done.as_ref().map_or_else(|e| e.sqlstate() == "54001", |_| true), "{sql}: {done:?}");
                }
                for sql in overflow {
                    let e = db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).unwrap_err();
                    assert_eq!(e.sqlstate(), "54001", "{sql}: {e}");
                }
                for sql in ["CALL proc_rec(1)", "CALL do_rec()", nested_do.as_str()] {
                    let e = db.execute(sql, &[]).unwrap_err();
                    assert_eq!(e.sqlstate(), "54001", "{}: {e}", &sql[..sql.len().min(60)]);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    });
}

#[test]
fn arrays_like_postgres() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT[], b TEXT ARRAY, c VARCHAR(3)[][], d BIGINT ARRAY[4])",
        "INSERT INTO t VALUES (1, '{1,2,3}', '{x,\"y z\",NULL}', '{{ab,cd},{ef,gh}}', ARRAY[10,20])",
        "INSERT INTO t VALUES (2, ARRAY[4,NULL,6], ARRAY['a'], NULL, '[0:1]={7,8}')",
        "INSERT INTO t VALUES (3, '{}', '{}', '{}', NULL)",
    ]);
    // tekst wyjścia jak w PostgreSQL
    assert_eq!(show(&db, "SELECT a, b, c, d FROM t ORDER BY id"),
        "{1,2,3}|{x,\"y z\",NULL}|{{ab,cd},{ef,gh}}|{10,20}; {4,NULL,6}|{a}|NULL|[0:1]={7,8}; {}|{}|{}|NULL");
    // indeksy i wycinki
    assert_eq!(show(&db, "SELECT a[1], a[3], a[4], a[0], c[2][1], c[1], d[0] FROM t WHERE id = 1"), "1|3|NULL|NULL|ef|NULL|NULL");
    assert_eq!(show(&db, "SELECT d[0], d[1], d[2] FROM t WHERE id = 2"), "7|8|NULL");
    assert_eq!(show(&db, "SELECT a[2:3], a[:2], a[2:], a[5:9], c[1:2][2:2], c[2:2][1:], c[1:2][2] FROM t WHERE id = 1"),
        "{2,3}|{1,2}|{2,3}|{}|{{cd},{gh}}|{{ef,gh}}|{{ab,cd},{ef,gh}}");
    assert_eq!(show(&db, "SELECT a[NULL], a[NULL:2] FROM t WHERE id = 1"), "NULL|NULL");
    // ARRAY[...] i ARRAY(SELECT ...)
    assert_eq!(show(&db, "SELECT ARRAY[1,2], ARRAY[[1,2],[3,4]], ARRAY[ARRAY['a'],ARRAY['b']], ARRAY[1, 2.5], ARRAY[]::int[]"),
        "{1,2}|{{1,2},{3,4}}|{{a},{b}}|{1,2.5}|{}");
    assert_eq!(show(&db, "SELECT ARRAY(SELECT id FROM t ORDER BY id DESC), ARRAY(SELECT id FROM t WHERE false)"), "{3,2,1}|{}");
    assert_eq!(show(&db, "SELECT ARRAY(SELECT a FROM t WHERE id < 3 ORDER BY id)"), "{{1,2,3},{4,NULL,6}}");
    assert_eq!(show(&db, "SELECT ARRAY['1','2']::int[], '{1,2}'::int[]::bigint[] = ARRAY[1,2]::bigint[], '{abcd}'::varchar(2)[]"), "{1,2}|true|{ab}");
    // ANY / ALL
    assert_eq!(show(&db, "SELECT id FROM t WHERE 2 = ANY(a) OR 'a' = ANY(b) ORDER BY id"), "1; 2");
    assert_eq!(show(&db, "SELECT 5 = ANY(a), 5 <> ALL(a), 4 < ALL(a), 1 = ANY('{1,2}') FROM t ORDER BY id"),
        "false|true|false|true; NULL|NULL|false|true; false|true|true|true");
    // porównania i sortowanie (array_cmp)
    assert_eq!(show(&db, "SELECT ARRAY[1,2] < ARRAY[1,3], ARRAY[1,2] < ARRAY[1,2,0], ARRAY[1,NULL] > ARRAY[1,5], ARRAY[1,NULL] = ARRAY[1,NULL]"),
        "true|true|true|true");
    assert_eq!(show(&db, "SELECT id FROM t ORDER BY a DESC"), "2; 1; 3");
    assert_eq!(show(&db, "SELECT count(DISTINCT x) FROM (VALUES (ARRAY[1]), (ARRAY[1]), (ARRAY[2])) v(x)"), "2");
    // przypisanie do elementów
    db.execute("UPDATE t SET a[2] = 20, a[5] = 50, b[0] = 'zero' WHERE id = 1", &[]).unwrap();
    assert_eq!(show(&db, "SELECT a, b FROM t WHERE id = 1"), "{1,20,3,NULL,50}|[0:3]={zero,x,\"y z\",NULL}");
    db.execute("UPDATE t SET a[1:2] = ARRAY[8,9], c[1][2] = 'zz' WHERE id = 1", &[]).unwrap();
    assert_eq!(show(&db, "SELECT a, c FROM t WHERE id = 1"), "{8,9,3,NULL,50}|{{ab,zz},{ef,gh}}");
    db.execute("UPDATE t SET c[1] = 'q' WHERE id = 2", &[]).unwrap();
    assert_eq!(show(&db, "SELECT c FROM t WHERE id = 2"), "{q}");
    // unnest kolumny
    assert_eq!(show(&db, "SELECT x FROM t, unnest(t.a) x WHERE id = 2"), "4; NULL; 6");
    assert_eq!(show(&db, "SELECT * FROM unnest(ARRAY[1,2], '{a}'::text[])"), "1|a; 2|NULL");
    // klucz główny i indeks na tablicy
    db.execute("CREATE TABLE k (a INT[] PRIMARY KEY)", &[]).unwrap();
    db.execute("INSERT INTO k VALUES ('{2}'), ('{1,2}'), ('{1}'), ('{1,NULL}'), ('[0:0]={1}')", &[]).unwrap();
    assert_eq!(show(&db, "SELECT a FROM k ORDER BY a"), "[0:0]={1}; {1}; {1,2}; {1,NULL}; {2}");
    assert_eq!(code(&db, "INSERT INTO k VALUES (ARRAY[1,2])"), "23505");
    assert_eq!(show(&db, "SELECT a FROM k WHERE a = '{1,2}'"), "{1,2}");
    db.execute("CREATE INDEX t_b ON t (b)", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM t WHERE b = '{a}'"), "2");
    // information_schema
    assert_eq!(show(&db, "SELECT column_name, data_type, udt_name FROM information_schema.columns WHERE table_name = 't' AND column_name <> 'id' ORDER BY ordinal_position"),
        "a|ARRAY|_int4; b|ARRAY|_text; c|ARRAY|_varchar; d|ARRAY|_int8");
    // błędy jak w PostgreSQL
    for (sql, expected) in [
        ("SELECT ARRAY[]", "42P18"),
        ("SELECT '{1,a}'::int[]", "22P02"),
        ("SELECT '{{1},{2,3}}'::int[]", "22P02"),
        ("SELECT ARRAY[[1,2],[3]]", "2202E"),
        ("SELECT a['x'] FROM t", "22P02"),
        ("SELECT id[1] FROM t", "42804"),
        ("SELECT 1 = ANY(1)", "42809"),
        ("SELECT ARRAY[1] = ARRAY['a'::text]", "42883"),
        ("UPDATE t SET a[NULL] = 1", "22004"),
        ("UPDATE t SET c[1][1] = 'abcd' WHERE id = 1", "22001"),
        ("UPDATE t SET c[5][5] = 'a' WHERE id = 1", "2202E"),
        ("UPDATE t SET a[1] = 1, a = '{}'", "42601"),
        ("INSERT INTO t (id, a) VALUES (9, ARRAY['x'])", "42804"),
        ("INSERT INTO t (id, a) VALUES (9, ARRAY[true])", "42804"),
        ("SELECT ARRAY(SELECT a FROM t)", "2202E"),
    ] {
        assert_eq!(code(&db, sql), expected, "{sql}");
    }
    db.check_integrity().unwrap();
}

#[test]
fn array_functions_and_operators() {
    let db = Db::memory().unwrap();
    // operatory ||, @>, <@, &&
    assert_eq!(
        show(&db, "SELECT ARRAY[1,2] || ARRAY[3,4], ARRAY[1,2] || 3, 0 || ARRAY[1,2], ARRAY['a'] || 'b'::text, 'x'::text || ARRAY['a']"),
        "{1,2,3,4}|{1,2,3}|{0,1,2}|{a,b}|{x,a}"
    );
    assert_eq!(
        show(&db, "SELECT ARRAY[1,2] || 3::bigint, ARRAY[1,2] || NULL::int, ARRAY[1,2] || NULL::int[], NULL::int[] || 5"),
        "{1,2,3}|{1,2,NULL}|{1,2}|{5}"
    );
    assert_eq!(
        show(&db, "SELECT ARRAY[[1,2],[3,4]] || ARRAY[5,6], ARRAY[5,6] || ARRAY[[1,2],[3,4]], '[0:1]={1,2}'::int[] || 3, 0 || '[2:3]={1,2}'::int[]"),
        "{{1,2},{3,4},{5,6}}|{{5,6},{1,2},{3,4}}|[0:2]={1,2,3}|[2:4]={0,1,2}"
    );
    assert_eq!(
        show(&db, "SELECT ARRAY[1,2,3] @> ARRAY[1,1,3], ARRAY[1,3] <@ ARRAY[1,2,3], ARRAY[1,2] && ARRAY[2,3], ARRAY[1,2] && ARRAY[3,4]"),
        "true|true|true|false"
    );
    assert_eq!(
        show(&db, "SELECT ARRAY[1,NULL] @> ARRAY[NULL]::int[], ARRAY[1,NULL] @> ARRAY[1], ARRAY[NULL]::int[] && ARRAY[NULL]::int[], ARRAY[1] @> '{}'::int[]"),
        "false|true|false|true"
    );
    // funkcje wymiarów, wyszukiwania, modyfikacji i tekstu
    assert_eq!(
        show(&db, "SELECT array_ndims(ARRAY[[1,2],[3,4]]), array_ndims('{}'::int[]), array_dims('[0:2]={a,b,c}'::text[]), array_lower('[0:2]={a,b,c}'::text[], 1), array_upper('[0:2]={a,b,c}'::text[], 1), array_length(ARRAY[[1,2,3],[4,5,6]], 2), cardinality(ARRAY[[1,2,3],[4,5,6]]), cardinality('{}'::int[])"),
        "2|NULL|[0:2]|0|2|3|6|0"
    );
    assert_eq!(
        show(&db, "SELECT array_position(ARRAY['a','b','c','b'], 'b'), array_position(ARRAY['a','b','c','b'], 'b', 3), array_position(ARRAY[1,NULL,3], NULL), array_positions('[0:2]={10,20,10}'::int[], 10)"),
        "2|4|2|{0,2}"
    );
    assert_eq!(
        show(&db, "SELECT array_remove(ARRAY[1,2,3,2], 2), array_remove(ARRAY[1,NULL,2], NULL), array_replace(ARRAY[1,NULL,3], NULL, 9), array_replace('[0:1][1:2]={{1,2},{2,3}}'::int[], 2, 0)"),
        "{1,3}|{1,2}|{1,9,3}|[0:1][1:2]={{1,0},{0,3}}"
    );
    assert_eq!(
        show(&db, "SELECT array_to_string(ARRAY[1,NULL,3], ','), array_to_string(ARRAY[1,NULL,3], ',', '*'), string_to_array('a,,c', ',', ''), string_to_array('abc', NULL), string_to_array('', ',')"),
        "1,3|1,*,3|{a,NULL,c}|{a,b,c}|{}"
    );
    assert_eq!(
        show(&db, "SELECT array_fill(7, ARRAY[2,2], ARRAY[0,5]), trim_array(ARRAY[1,2,3,4], 2), array_reverse(ARRAY[[1,2],[3,4]]), array_sort(ARRAY[3,1,NULL,2]), array_sort(ARRAY[3,1,NULL,2], true), array_sort(ARRAY[3,1,NULL,2], false, true)"),
        "[0:1][5:6]={{7,7},{7,7}}|{1,2}|{{3,4},{1,2}}|{1,2,3,NULL}|{NULL,3,2,1}|{NULL,1,2,3}"
    );
    assert_eq!(
        show(&db, "SELECT array_sort(array_shuffle(ARRAY[3,1,2,4])), cardinality(array_sample(ARRAY[1,2,3,4,5], 3)), array_sample(ARRAY[1,2], 0)"),
        "{1,2,3,4}|3|{}"
    );
    // VARIADIC
    assert_eq!(
        show(&db, "SELECT concat(VARIADIC ARRAY['a',NULL,'b']), concat_ws('-', VARIADIC ARRAY[1,NULL,3]), jsonb_build_array(VARIADIC ARRAY[1,2]), jsonb_build_object(VARIADIC ARRAY['k','v']), jsonb_extract_path_text('{\"a\":{\"b\":\"ok\"}}'::jsonb, VARIADIC ARRAY['a','b'])"),
        "ab|1-3|[1, 2]|{\"k\": \"v\"}|ok"
    );
    // array_agg, GROUP BY, okna, generate_subscripts, wieloargumentowy unnest WITH ORDINALITY
    db.execute("CREATE TABLE items (grp INT, v INT, arr INT[])", &[]).unwrap();
    db.execute("INSERT INTO items VALUES (1, 10, ARRAY[1,2]), (1, NULL, NULL), (1, 20, ARRAY[3,4]), (2, 5, ARRAY[9,8])", &[]).unwrap();
    assert_eq!(
        show(&db, "SELECT grp, array_agg(v) FROM items GROUP BY grp ORDER BY grp"),
        "1|{10,NULL,20}; 2|{5}"
    );
    assert_eq!(
        show(&db, "SELECT grp, array_agg(arr) FROM items WHERE arr IS NOT NULL GROUP BY grp ORDER BY grp"),
        "1|{{1,2},{3,4}}; 2|{{9,8}}"
    );
    assert_eq!(code(&db, "SELECT array_agg(arr) FROM items WHERE grp = 1"), "22004");
    assert_eq!(
        show(&db, "SELECT array_agg(v) FROM items WHERE false"),
        "NULL"
    );
    assert_eq!(
        show(&db, "SELECT grp, v, array_agg(v) OVER (PARTITION BY grp ORDER BY v ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) FROM items WHERE v IS NOT NULL ORDER BY grp, v"),
        "1|10|{10}; 1|20|{10,20}; 2|5|{5}"
    );
    assert_eq!(
        show(&db, "SELECT grp, s, arr[s] FROM items, generate_subscripts(arr, 1, true) s WHERE grp = 2 ORDER BY s DESC"),
        "2|2|8; 2|1|9"
    );
    assert_eq!(
        show(&db, "SELECT a, b, ord FROM unnest(ARRAY[10,20], ARRAY['x','y','z']) WITH ORDINALITY u(a, b, ord) ORDER BY ord"),
        "10|x|1; 20|y|2; NULL|z|3"
    );
    // błędy (w tym VOLATILE w indeksie)
    for (sql, expected) in [
        ("SELECT ARRAY[[1,2]] || 3", "22000"),
        ("SELECT ARRAY[[1,2],[3,4]] || ARRAY[5,6,7]", "2202E"),
        ("SELECT ARRAY[1] @> ARRAY[1::bigint]", "42883"),
        ("SELECT array_position(ARRAY[[1,2]], 1)", "0A000"),
        ("SELECT array_remove(ARRAY[[1,2]], 1)", "0A000"),
        ("SELECT array_fill(1, ARRAY[-1])", "54000"),
        ("SELECT array_fill(1, ARRAY[2,NULL])", "22004"),
        ("SELECT trim_array(ARRAY[1,2], 3)", "2202E"),
        ("SELECT array_sample(ARRAY[1,2], -1)", "22023"),
        ("SELECT concat(VARIADIC ARRAY['a'], 'b')", "42601"),
        ("SELECT concat(VARIADIC 1)", "42804"),
        ("CREATE INDEX bad_vol ON items ((array_shuffle(arr)))", "42P17"),
    ] {
        assert_eq!(code(&db, sql), expected, "{sql}");
    }
    db.check_integrity().unwrap();
}

#[test]
fn arrays_in_json_fts_and_vectors() {
    use jadeite::Array;
    let db = Db::memory().unwrap();
    // JSON: to_jsonb/to_json, ścieżki i klucze z kolumny, parametru $1 i wyrażeń tablicowych
    assert_eq!(
        show(&db, "SELECT to_jsonb(ARRAY[1,NULL,3]), to_jsonb(ARRAY[[1,2],[3,4]]), to_json(ARRAY[[1,2],[3,4]]), to_jsonb('{}'::int[])"),
        "[1, null, 3]|[[1, 2], [3, 4]]|[[1,2],[3,4]]|[]"
    );
    db.execute("CREATE TABLE docs (id INT PRIMARY KEY, body JSONB, p TEXT[])", &[]).unwrap();
    db.execute(
        r#"INSERT INTO docs VALUES (1, '{"a":{"b":42,"c":1},"x":true}', ARRAY['a','b']), (2, '{"a":1,"y":2}', ARRAY['a'])"#,
        &[],
    )
    .unwrap();
    assert_eq!(show(&db, "SELECT id, body #> p, body #>> p FROM docs ORDER BY id"), "1|42|42; 2|1|1");
    assert_eq!(
        show(&db, "SELECT body - ARRAY['x','missing'], body #- p, jsonb_set(body, p, '99'::jsonb) FROM docs WHERE id = 1"),
        r#"{"a": {"b": 42, "c": 1}}|{"a": {"c": 1}, "x": true}|{"a": {"b": 99, "c": 1}, "x": true}"#
    );
    assert_eq!(
        show(&db, r#"SELECT '["a","b","c"]'::jsonb - ARRAY['a','c'], jsonb_insert('{"a":[1,2]}'::jsonb, ARRAY['a','1'], '9'::jsonb)"#),
        r#"["b"]|{"a": [1, 9, 2]}"#
    );
    // parametr $1 jako text[] oraz indeks GIN z ?| i ?& (100 wierszy, żeby planer wybrał GIN)
    db.execute("INSERT INTO docs SELECT i, '{\"z\":1}', NULL FROM generate_series(10, 109) i", &[]).unwrap();
    db.execute("CREATE INDEX docs_gin ON docs USING gin (body)", &[]).unwrap();
    let param = Value::from(Array::new(DataType::Text, vec![Value::Text("x".into()), Value::Text("y".into())]));
    let plan: String = db
        .query("EXPLAIN SELECT id FROM docs WHERE body ?| $1", std::slice::from_ref(&param))
        .unwrap()
        .map(|r| r.unwrap()[0].to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(plan.contains("docs_gin"), "{plan}");
    let ids: Vec<String> = db
        .query("SELECT id FROM docs WHERE body ?| $1 ORDER BY id", &[param])
        .unwrap()
        .map(|r| r.unwrap()[0].to_string())
        .collect();
    assert_eq!(ids, vec!["1", "2"]);
    assert_eq!(show(&db, "SELECT id FROM docs WHERE body ?& ARRAY['a','y']"), "2");

    // pełny tekst z kolumną tablicową i parametrem
    db.execute("CREATE TABLE fts (id INT PRIMARY KEY, v TSVECTOR, words TEXT[], w REAL[])", &[]).unwrap();
    db.execute(
        "INSERT INTO fts VALUES (1, 'a:1A b:2B c:3D'::tsvector, ARRAY['a','c'], ARRAY[0.1,0.2,0.4,1.0]::real[])",
        &[],
    )
    .unwrap();
    assert_eq!(
        show(&db, "SELECT tsvector_to_array(v), array_to_tsvector(words), ts_delete(v, words), setweight(v, 'A', words), ts_filter(v, ARRAY['a','b']::char[]) FROM fts"),
        "{a,b,c}|'a' 'c'|'b':2B|'a':1A 'b':2B 'c':3A|'a':1A 'b':2B"
    );
    assert_eq!(
        show(&db, "SELECT ts_rank(w, v, 'a'::tsquery) = ts_rank('{0.1,0.2,0.4,1.0}', v, 'a'::tsquery) FROM fts"),
        "true"
    );

    // wektory: rzutowanie w obie strony i przypisanie tablicy liczb do kolumny wektorowej
    db.execute("CREATE TABLE vecs (id INT PRIMARY KEY, v VECTOR(3), h HALFVEC(2), a INT[])", &[]).unwrap();
    db.execute("INSERT INTO vecs VALUES (1, ARRAY[1,2,3], ARRAY[1.5,2.5], ARRAY[4,5,6])", &[]).unwrap();
    assert_eq!(
        show(&db, "SELECT v::real[], h::real[], a::vector, a::vector::real[] FROM vecs"),
        "{1,2,3}|{1.5,2.5}|[4,5,6]|{4,5,6}"
    );
    for (sql, expected) in [
        ("SELECT '[1,2]'::vector::int[]", "42846"),
        ("SELECT '{1:1}/2'::sparsevec::real[]", "42846"),
        ("SELECT jsonb_build_object(ARRAY[1], 2)", "22023"),
        ("SELECT array_to_tsvector(ARRAY['a',NULL])", "22004"),
        ("SELECT array_to_tsvector(ARRAY['a',''])", "2200F"),
    ] {
        assert_eq!(code(&db, sql), expected, "{sql}");
    }
    db.check_integrity().unwrap();
}

#[test]
fn gin_array_ops() {
    use jadeite::Array;
    let mut db = TempDb::new();
    let long = "x".repeat(1200);
    {
        db.execute("CREATE TABLE plain (id INT PRIMARY KEY, tags TEXT[], nums NUMERIC[], ch CHAR(4)[], body TEXT)", &[]).unwrap();
        db.execute("CREATE TABLE indexed (id INT PRIMARY KEY, tags TEXT[], nums NUMERIC[], ch CHAR(4)[], body TEXT)", &[]).unwrap();
        // ~150 wierszy tła, żeby planer kosztowy zawsze wybierał GIN
        let rows: Vec<(&str, &str, &str, &str)> = vec![
            ("ARRAY['rust','db']", "ARRAY[1.0, 2.5]", "ARRAY['ab','cd']", "alpha beta"),
            ("ARRAY['rust','sql',NULL]", "ARRAY[1.00, 3]", "ARRAY['ab  ']", "beta gamma"),
            ("ARRAY['java','jdbc']", "ARRAY[2.50, 4]", "ARRAY['ef']", "gamma delta"),
            ("'{}'::text[]", "'{}'::numeric[]", "'{}'::char(4)[]", "empty"),
            ("ARRAY[NULL]::text[]", "ARRAY[NULL]::numeric[]", "ARRAY[NULL]::char(4)[]", "onlynull"),
            ("NULL", "NULL", "NULL", "allnull"),
            ("'[0:1]={rust,go}'::text[]", "ARRAY[10, 20]", "ARRAY['xy']", "custom"),
            ("ARRAY[['a','b'],['c','d']]", "ARRAY[[1,2],[3,4]]", "ARRAY['ab','xy']", "matrix"),
        ];
        for (i, (t, n, c, b)) in rows.iter().enumerate() {
            let id = i + 1;
            for tbl in ["plain", "indexed"] {
                db.execute(&format!("INSERT INTO {tbl} VALUES ({id}, {t}, {n}, {c}, '{b}')"), &[]).unwrap();
            }
        }
        // długi element (> 512 B) – term ma stałe 9 B, więc mieści się w kluczu B+drzewa
        for tbl in ["plain", "indexed"] {
            db.execute(
                &format!("INSERT INTO {tbl} VALUES (9, $1, ARRAY[99], ARRAY['zz'], 'long')"),
                &[Value::from(Array::new(DataType::Text, vec![Value::Text(long.clone()), Value::Text("needle".into())]))],
            )
            .unwrap();
            db.execute(
                &format!("INSERT INTO {tbl} SELECT i, ARRAY['filler' || i], ARRAY[i::numeric], ARRAY['f'], 'filler' FROM generate_series(10, 160) i"),
                &[],
            )
            .unwrap();
        }
        db.execute("CREATE INDEX ix_tags ON indexed USING gin (tags)", &[]).unwrap();
        db.execute("CREATE INDEX ix_nums ON indexed USING gin (nums array_ops)", &[]).unwrap();
        db.execute("CREATE INDEX ix_ch ON indexed USING gin (ch)", &[]).unwrap();
        db.execute("CREATE INDEX ix_words ON indexed USING gin ((string_to_array(body, ' '))) WHERE id < 50", &[]).unwrap();

        let ix = db.indexes().unwrap();
        assert!(ix.iter().any(|i| i.name == "ix_tags" && i.method == IndexMethod::Gin { opclass: "array_ops".into() }));

        let explain = |sql: &str, params: &[Value]| -> String {
            db.query(&format!("EXPLAIN {sql}"), params)
                .unwrap()
                .map(|r| r.unwrap()[0].to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        // planer wybiera GIN dla @>, <@, &&, = (także w odwrotnej kolejności i dla wyrażeń/częściowego)
        for q in [
            "SELECT id FROM indexed WHERE tags @> ARRAY['rust']",
            "SELECT id FROM indexed WHERE tags <@ ARRAY['rust','db']",
            "SELECT id FROM indexed WHERE tags && ARRAY['rust','jdbc']",
            "SELECT id FROM indexed WHERE tags = ARRAY['rust','db']",
            "SELECT id FROM indexed WHERE tags = '{}'::text[]",
            "SELECT id FROM indexed WHERE ARRAY['rust','db'] @> tags",
            "SELECT id FROM indexed WHERE ARRAY['rust'] <@ tags",
            "SELECT id FROM indexed WHERE nums @> ARRAY[1.00]",
            "SELECT id FROM indexed WHERE ch @> ARRAY['ab'::char(4)]",
            "SELECT id FROM indexed WHERE string_to_array(body, ' ') @> ARRAY['beta'] AND id < 50",
        ] {
            let plan = explain(q, &[]);
            assert!(plan.contains("Bitmap Index Scan"), "{q}\n{plan}");
        }
        let p_long = Value::from(Array::new(DataType::Text, vec![Value::Text(long.clone())]));
        assert!(explain("SELECT id FROM indexed WHERE tags @> $1", std::slice::from_ref(&p_long)).contains("ix_tags"));

        // porównanie z tabelą bez indeksów dla każdego operatora i przypadków brzegowych
        for cond in [
            "tags @> ARRAY['rust']",
            "tags @> ARRAY['rust','db']",
            "tags @> ARRAY['rust',NULL]",
            "tags @> '{}'::text[]",
            "tags @> NULL::text[]",
            "tags <@ ARRAY['rust','db']",
            "tags <@ ARRAY['rust','sql',NULL]",
            "tags <@ '{}'::text[]",
            "tags && ARRAY['rust','jdbc']",
            "tags && ARRAY['a','needle']",
            "tags && '{}'::text[]",
            "tags && ARRAY[NULL]::text[]",
            "tags = ARRAY['rust','db']",
            "tags = '{}'::text[]",
            "tags = ARRAY[NULL]::text[]",
            "tags = '[0:1]={rust,go}'::text[]",
            "tags = ARRAY[['a','b'],['c','d']]",
            "ARRAY['rust','db'] @> tags",
            "ARRAY['rust'] <@ tags",
            "ARRAY['rust','jdbc'] && tags",
            "tags @> ARRAY['rust'] AND tags && ARRAY['db','go']",
            "nums @> ARRAY[1.00]",
            "nums && ARRAY[2.50, 99]",
            "nums <@ ARRAY[1, 2.5, 3, 4]",
            "ch @> ARRAY['ab'::char(4)]",
            "ch @> ARRAY['ab  '::char(4)]",
            "string_to_array(body, ' ') @> ARRAY['beta'] AND id < 50",
        ] {
            let got = show(&db, &format!("SELECT id FROM indexed WHERE {cond} ORDER BY id"));
            let want = show(&db, &format!("SELECT id FROM plain WHERE {cond} ORDER BY id"));
            assert_eq!(got, want, "WHERE {cond}");
        }
        let got_long: Vec<String> = db
            .query("SELECT id FROM indexed WHERE tags @> $1 ORDER BY id", &[p_long])
            .unwrap()
            .map(|r| r.unwrap()[0].to_string())
            .collect();
        assert_eq!(got_long, vec!["9"]);

        // UPDATE, DELETE, check_integrity i błędy DDL
        db.execute("UPDATE indexed SET tags = ARRAY['rust','new'] WHERE id = 4", &[]).unwrap();
        db.execute("UPDATE plain SET tags = ARRAY['rust','new'] WHERE id = 4", &[]).unwrap();
        db.execute("DELETE FROM indexed WHERE id = 1", &[]).unwrap();
        db.execute("DELETE FROM plain WHERE id = 1", &[]).unwrap();
        assert_eq!(
            show(&db, "SELECT id FROM indexed WHERE tags @> ARRAY['rust'] ORDER BY id"),
            show(&db, "SELECT id FROM plain WHERE tags @> ARRAY['rust'] ORDER BY id")
        );
        assert_eq!(
            show(&db, "SELECT id FROM indexed WHERE tags = '{}'::text[] ORDER BY id"),
            show(&db, "SELECT id FROM plain WHERE tags = '{}'::text[] ORDER BY id")
        );

        db.execute("CREATE TABLE bad (id INT PRIMARY KEY, j JSON[])", &[]).unwrap();
        assert_eq!(code(&db, "CREATE INDEX ON bad USING gin (j)"), "42704");
        assert_eq!(code(&db, "CREATE INDEX ON bad USING gin (id array_ops)"), "42804");
        assert_eq!(code(&db, "CREATE INDEX ON indexed USING gin (tags jsonb_ops)"), "42804");
        assert_eq!(code(&db, "CREATE UNIQUE INDEX ON indexed USING gin (tags)"), "0A000");
        db.check_integrity().unwrap();
    }
    // ponowne otwarcie z dysku: opis array_ops i wpisy GIN przeżywają restart
    db.reopen();
    assert_eq!(show(&db, "SELECT id FROM indexed WHERE tags @> ARRAY['rust','new']"), "4");
    db.check_integrity().unwrap();
}

/// Plik zapisany przez wersję z formatem 19 (kolumny tablicowe, klucze B-drzewa i GIN array_ops) otwiera się i działa dalej.
#[test]
fn arrays_format_19_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format19.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    check(&db, &[
        ("SELECT id, tags, nums, grid FROM item ORDER BY id",
         "1|{rust,db}|{1.00,2.50}|{{1,2},{3,4}}; 2|[0:2]={a,NULL,c}|{}|NULL; 3|{}|{1.00}|NULL; 4|NULL|NULL|NULL"),
        ("SELECT array_dims(tags), array_lower(tags, 1) FROM item WHERE id = 2", "[0:2]|0"),
        ("SELECT id FROM item WHERE tags @> ARRAY['rust'] ORDER BY id", "1"),
        ("SELECT id FROM item WHERE tags <@ ARRAY['a','c'] ORDER BY id", "3"),
        ("SELECT id FROM item WHERE tags && ARRAY['c','db'] ORDER BY id", "1; 2"),
        ("SELECT id FROM item WHERE tags = '{}'::text[] ORDER BY id", "3"),
        ("SELECT id FROM item WHERE nums @> ARRAY[1.0] ORDER BY id", "1; 3"),
        ("SELECT id FROM item ORDER BY tags NULLS LAST, id", "3; 2; 1; 4"),
        ("SELECT k, label FROM arr_pk ORDER BY k", "{1,2}|first; {1,2,3}|second"),
    ]);
    assert!(show(&db, "EXPLAIN SELECT id FROM item WHERE tags @> ARRAY['rust']").contains("Bitmap Index Scan"));
    assert!(show(&db, "EXPLAIN SELECT id FROM item WHERE nums @> ARRAY[2.5]").contains("Bitmap Index Scan"));
    db.execute("UPDATE item SET tags[2] = 'sql' WHERE id = 1", &[]).unwrap();
    db.execute("INSERT INTO item VALUES (5, ARRAY['rust','gin'], ARRAY[3.00], NULL)", &[]).unwrap();
    db.execute("DELETE FROM item WHERE id = 3", &[]).unwrap();
    db.reopen();
    check(&db, &[
        ("SELECT id, tags FROM item WHERE tags @> ARRAY['rust'] ORDER BY id", "1|{rust,sql}; 5|{rust,gin}"),
        ("SELECT id FROM item WHERE tags = '{}'::text[] ORDER BY id", ""),
        ("SELECT id FROM item WHERE nums @> ARRAY[1.0] ORDER BY id", "1"),
    ]);
    db.check_integrity().unwrap();
}

#[test]
#[ignore]
fn write_format19_fixture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format19.jdt");
    remove(&path);
    let db = Db::open(&path).unwrap();
    for sql in [
        "CREATE TABLE item (id INT PRIMARY KEY, tags TEXT[], nums NUMERIC(6,2)[], grid INT[][])",
        "CREATE INDEX item_tags_btree ON item (tags)",
        "CREATE INDEX item_tags_gin ON item USING gin (tags)",
        "CREATE INDEX item_nums_gin ON item USING gin (nums)",
        "INSERT INTO item VALUES (1, ARRAY['rust','db'], ARRAY[1.00, 2.50], ARRAY[[1,2],[3,4]])",
        "INSERT INTO item VALUES (2, '[0:2]={a,NULL,c}', '{}', NULL)",
        "INSERT INTO item VALUES (3, '{}', ARRAY[1.00], NULL)",
        "INSERT INTO item VALUES (4, NULL, NULL, NULL)",
        "CREATE TABLE arr_pk (k INT[] PRIMARY KEY, label TEXT)",
        "INSERT INTO arr_pk VALUES (ARRAY[1,2,3], 'second'), (ARRAY[1,2], 'first')",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

/// Poprawki z audytu 0.3.0: json[] w B-drzewie, typmody w @>/<@/&&, varchar[] @> text[], okna UNBOUNDED FOLLOWING,
/// jsonb ?& z NULL, VARIADIC NULL, ARRAY(VALUES ($1)), array_agg z pustą tablicą, set_slice na NULL i 2D,
/// rzutowania na halfvec/sparsevec, ścieżki JSON z NULL po brakującym prefiksie, FTS 2D, parser tekstu i limity pamięci.
#[test]
fn arrays_audit_fixes() {
    let db = Db::memory().unwrap();
    // 1. json[] nie może być w PK, UNIQUE, B-drzewie ani po ALTER COLUMN TYPE na PK
    assert_eq!(code(&db, "CREATE TABLE bad_pk (a JSON[] PRIMARY KEY)"), "42704");
    db.execute("CREATE TABLE j_tbl (id INT PRIMARY KEY, j JSON[])", &[]).unwrap();
    assert_eq!(code(&db, "CREATE INDEX ON j_tbl (j)"), "42704");
    assert_eq!(code(&db, "CREATE TABLE j_uq (a JSON[] UNIQUE)"), "42704");
    assert_eq!(code(&db, "ALTER TABLE j_tbl ALTER COLUMN id TYPE JSON[] USING ARRAY['1'::json]"), "42704");

    // 2. varchar(n)[] @> text[] (Hibernate!) oraz nietypowane literały bez obcinania typmodem
    db.execute("CREATE TABLE vc (id INT PRIMARY KEY, tags VARCHAR(3)[], n NUMERIC(4,2)[], ts TIMESTAMP(0)[])", &[]).unwrap();
    db.execute("CREATE INDEX ON vc USING gin (tags)", &[]).unwrap();
    db.execute("CREATE INDEX ON vc USING gin (n)", &[]).unwrap();
    db.execute("INSERT INTO vc VALUES (1, ARRAY['abc'], ARRAY[1.23], ARRAY['2020-01-01 00:00:00'::timestamp])", &[]).unwrap();
    check(&db, &[
        ("SELECT id FROM vc WHERE tags @> ARRAY['abc']", "1"),
        ("SELECT id FROM vc WHERE tags && ARRAY['abc','xyz']", "1"),
        ("SELECT id FROM vc WHERE tags @> '{abcd}'", ""),
        ("SELECT id FROM vc WHERE n @> '{1.234}'", ""),
        ("SELECT id FROM vc WHERE n @> '{1.23}'", "1"),
        ("SELECT id FROM vc WHERE ts @> '{2020-01-01 00:00:00.4}'", ""),
    ]);

    // 3. array_agg / jsonb_agg / jsonb_object_agg w oknach z UNBOUNDED FOLLOWING zachowują kolejność
    check(&db, &[
        ("SELECT x, array_agg(x) OVER (ORDER BY x ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM (VALUES (1),(2),(3)) t(x)",
         "1|{1,2,3}; 2|{2,3}; 3|{3}"),
        ("SELECT x, jsonb_agg(x) OVER (ORDER BY x ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM (VALUES (1),(2),(3)) t(x)",
         "1|[1, 2, 3]; 2|[2, 3]; 3|[3]"),
    ]);

    // 4. jsonb ?& z NULL (także przez GIN) i json(b)_build_array/object(VARIADIC NULL)
    db.execute("CREATE TABLE docs (id INT PRIMARY KEY, b JSONB)", &[]).unwrap();
    db.execute("CREATE INDEX ON docs USING gin (b)", &[]).unwrap();
    db.execute("INSERT INTO docs VALUES (1, '{\"a\": 1}')", &[]).unwrap();
    check(&db, &[
        ("SELECT '{\"a\": 1}'::jsonb ?& ARRAY['a', NULL]", "false"),
        ("SELECT '{\"a\": 1}'::jsonb ?& ARRAY[NULL::text]", "false"),
        ("SELECT id FROM docs WHERE b ?& ARRAY['a', NULL]", ""),
        ("SELECT id FROM docs WHERE b ?| '{}'::text[]", ""),
        ("SELECT id FROM docs WHERE b ?| ARRAY[NULL::text]", ""),
        ("SELECT jsonb_build_array(VARIADIC NULL::int[])", "NULL"),
        ("SELECT json_build_array(VARIADIC NULL::int[])", "NULL"),
        ("SELECT jsonb_build_object(VARIADIC NULL::text[])", "NULL"),
        ("SELECT json_build_object(VARIADIC NULL::text[])", "NULL"),
    ]);

    // 5. ARRAY(VALUES ($1), ($2)) nie może zwracać starych parametrów z cache planu
    let q1: Vec<String> = db.query("SELECT ARRAY(VALUES ($1), ($2))", &[1.into(), 2.into()]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
    let q2: Vec<String> = db.query("SELECT ARRAY(VALUES ($1), ($2))", &[3.into(), 4.into()]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
    assert_eq!(q1, vec!["{1,2}"]);
    assert_eq!(q2, vec!["{3,4}"]);

    // 6. array_agg(tablica) nie gubi początkowej pustej tablicy
    assert_eq!(code(&db, "SELECT array_agg(a) FROM (VALUES (ARRAY[]::int[]), (ARRAY[1,2])) t(a)"), "2202E");

    // 7. UPDATE SET a[1:2] = NULL zostawia NULL; 2D slice na NULL i na 2D z pominiętym końcowym wymiarem
    db.execute("CREATE TABLE sl (id INT PRIMARY KEY, a INT[])", &[]).unwrap();
    db.execute("INSERT INTO sl VALUES (1, NULL), (2, ARRAY[[1,2],[3,4]])", &[]).unwrap();
    db.execute("UPDATE sl SET a[1:2] = NULL WHERE id = 1", &[]).unwrap();
    check(&db, &[("SELECT a IS NULL FROM sl WHERE id = 1", "true")]);
    db.execute("UPDATE sl SET a[1:2][1:2] = '{{10,20},{30,40}}' WHERE id = 1", &[]).unwrap();
    db.execute("UPDATE sl SET a[1:1] = '{{9,8}}' WHERE id = 2", &[]).unwrap();
    check(&db, &[
        ("SELECT a FROM sl WHERE id = 1", "{{10,20},{30,40}}"),
        ("SELECT a FROM sl WHERE id = 2", "{{9,8},{3,4}}"),
    ]);

    // 8. ARRAY[...]::sparsevec > 16000 i nazwy typów w błędach halfvec
    check(&db, &[("SELECT array_fill(0.0::real, ARRAY[20000])::sparsevec", "{}/20000")]);
    let e = sql_error(db.query("SELECT ARRAY[]::int[]::halfvec", &[]).and_then(|rows| rows.collect::<Result<Vec<_>, _>>()).map(|_| 0));
    assert_eq!(e.code, "22000");
    assert!(e.message.contains("halfvec"), "got: {}", e.message);

    // 9. ARRAY['{1,2}'::int[], '{3,4}']::int[] oraz NULL
    check(&db, &[("SELECT ARRAY['{1,2}'::int[], '{3,4}']::int[]", "{{1,2},{3,4}}")]);
    assert_eq!(code(&db, "SELECT ARRAY['{1,2}'::int[], NULL]::int[]"), "2202E");

    // 10. #- / jsonb_set / jsonb_insert z NULL po brakującym prefiksie
    assert_eq!(code(&db, "SELECT '{\"a\": 1}'::jsonb #- ARRAY['missing', NULL]"), "22004");
    assert_eq!(code(&db, "SELECT jsonb_set('{\"a\": 1}'::jsonb, ARRAY['missing', NULL], '2'::jsonb)"), "22004");
    assert_eq!(code(&db, "SELECT jsonb_insert('{\"a\": 1}'::jsonb, ARRAY['missing', NULL], '2'::jsonb)"), "22004");

    // 11. FTS odrzuca tablice 2D i NULL w wagach po indeksie 3
    assert_eq!(code(&db, "SELECT ts_rank(ARRAY[[0.1,0.2],[0.3,0.4]], to_tsvector('a'), to_tsquery('a'))"), "2202E");
    assert_eq!(code(&db, "SELECT ts_rank(ARRAY[0.1,0.2,0.3,0.4,NULL], to_tsvector('a'), to_tsquery('a'))"), "22004");
    assert_eq!(code(&db, "SELECT array_to_tsvector(ARRAY[['a','b'],['c','d']])"), "2202E");
    assert_eq!(code(&db, "SELECT ts_delete(to_tsvector('a b'), ARRAY[['a'],['b']])"), "2202E");
    assert_eq!(code(&db, "SELECT setweight(to_tsvector('a'), 'A', ARRAY[['a'],['b']])"), "2202E");
    assert_eq!(code(&db, "SELECT ts_filter(to_tsvector('a'), ARRAY[['a'],['b']])"), "2202E");

    // 12. array_position/array_fill z NULL, array_fill z 0 na końcu, CHAR(n) w array_to_string/string_to_array
    assert_eq!(code(&db, "SELECT array_position(ARRAY[1,2,3], 2, NULL)"), "22004");
    assert_eq!(code(&db, "SELECT array_fill(1, NULL)"), "22004");
    assert_eq!(code(&db, "SELECT array_fill(1, ARRAY[2], NULL)"), "22004");
    check(&db, &[
        ("SELECT array_fill(1, ARRAY[2147483647, 0])", "{}"),
        ("SELECT array_to_string(ARRAY[1,2], ','::char(3))", "1,2"),
        ("SELECT string_to_array('a,b'::char(5), ','::char(3))", "{a,b}"),
    ]);

    // 13. Parser tekstu: przekroczenie i32 w [MIN:MAX]={} oraz puste podtablice {{}}
    assert_eq!(code(&db, "SELECT '[-2147483648:2147483647]={}'::int[]"), "54000");
    assert_eq!(code(&db, "SELECT '{{}}'::int[]"), "22P02");
    assert_eq!(code(&db, "SELECT '{{},{}}'::int[]"), "22P02");
    assert_eq!(code(&db, "SELECT '{{},1}'::int[]"), "22P02");

    // 14. Ochrona przed OOM: ogromne array_fill / rozszerzenie tablicy dają błąd 54000
    assert_eq!(code(&db, "SELECT array_fill(1, ARRAY[134217727])"), "54000");
    assert_eq!(code(&db, "SELECT array_fill(repeat('a', 10000), ARRAY[100000])"), "54000");
    db.execute("CREATE TABLE big (a INT[])", &[]).unwrap();
    db.execute("INSERT INTO big VALUES ('{1}')", &[]).unwrap();
    assert_eq!(code(&db, "UPDATE big SET a[134217727] = 1"), "54000");
    db.check_integrity().unwrap();
}

/// Metody dat i czasu w `jsonpath` (0.6.0, 18m); reszta przypadków w `data/postgres/jsonpath_datetime.sql`.
#[test]
fn jsonpath_dates() {
    let db = TempDb::with(&[
        "CREATE TABLE e (id INT PRIMARY KEY, j JSONB, p JSONPATH)",
        r#"INSERT INTO e VALUES (1, '{"at": "2026-12-15"}', '$.at.datetime("yyyy-mm-dd").type()'), (2, '{"at": "2026-12-17 08:00:00"}', '$.at.time(0)'), (3, '{"at": "soon"}', '$.date.time')"#,
    ]);
    check(&db, &[
        // ścieżka zapisana w kolumnie wraca w tej samej postaci i działa
        ("SELECT p FROM e WHERE id = 1", r#"$."at".datetime("yyyy-mm-dd").type()"#),
        ("SELECT p FROM e WHERE id = 3", r#"$."date"."time""#),
        ("SELECT jsonb_path_query_first(j, p) FROM e WHERE id = 1", "\"date\""),
        ("SELECT jsonb_path_query_first(j, p) FROM e WHERE id = 2", "\"08:00:00\""),
        // zły tekst w filtrze to „nie wiadomo”, a nie błąd
        (r#"SELECT id FROM e WHERE j @? '$.at ? (@.datetime() > "2026-12-16".datetime())'"#, "2"),
        (r#"SELECT jsonb_path_query_array('["2026-12-15", "x"]', '$[*] ? ((@.date() > "2000-01-01".date()) is unknown)')"#, r#"["x"]"#),
        (r#"SELECT jsonb_path_exists('"2026-12-15 10:00"', '$.datetime("yyyy-mm-dd")', '{}', true)"#, "NULL"),
        (r#"SELECT jsonb_path_query_array('"2026-12-15"', '$.datetime().**')"#, r#"["2026-12-15"]"#),
        (r#"SELECT jsonb_path_query_array('"2026-12-15"', '$.datetime()[*]')"#, r#"["2026-12-15"]"#),
    ]);
    assert_eq!(code(&db, r#"SELECT jsonb_path_query_first('"0"', '$.datetime("ab")', '{}', true)"#), "22007");
    let Err(Error::Sql(e)) = db.query(r#"SELECT jsonb_path_query_first('"x"', '$.datetime()')"#, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()) else {
        panic!("expected an error");
    };
    assert_eq!(e.hint.as_deref(), Some("Use a datetime template argument to specify the input data format."));
    let Err(Error::Sql(e)) = db.query(r#"SELECT jsonb_path_query_first('"2026-12-15"', '$.timestamp_tz()')"#, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()) else {
        panic!("expected an error");
    };
    assert_eq!(e.hint.as_deref(), Some("Use *_tz() function for time zone support."));
}

/// Ścieżki SQL/JSON: typ `jsonpath`, operatory `@?`/`@@` i funkcje `jsonb_path_*` (0.5.0, 16f).
#[test]
fn jsonpath() {
    let mut db = TempDb::with(&[
        "CREATE TABLE d (id INT PRIMARY KEY, j JSONB)",
        r#"INSERT INTO d VALUES (1, '{"a": [1, 2, 3], "b": {"c": "x"}}'), (2, '[{"a": 1}, {"a": 2}]'), (3, NULL)"#,
    ]);
    check(&db, &[
        // operatory @? / @@
        (r#"SELECT '{"a": [1, 2, 3]}'::jsonb @? '$.a[*] ? (@ > 2)'"#, "true"),
        (r#"SELECT '{"a": [1, 2, 3]}'::jsonb @? '$.a[*] ? (@ > 5)'"#, "false"),
        (r#"SELECT '{"a": [1, 2, 3, 4, 5]}'::jsonb @@ '$.a[*] > 2'"#, "true"),
        (r#"SELECT '{"a": [1, 2, 3, 4, 5]}'::jsonb @@ '$.a[*] > 5'"#, "false"),
        ("SELECT j @? '$.a[0]' FROM d WHERE id = 1", "true"),
        ("SELECT j @? '$.a[0]' FROM d WHERE id = 3", "NULL"),
        ("SELECT j @@ '$.a[0] == 1' FROM d WHERE id = 1", "true"),
        // funkcje jsonb_path_*
        (r#"SELECT jsonb_path_exists('{"a": [1, 2, 3]}', '$.a[*] ? (@ > 2)')"#, "true"),
        (r#"SELECT jsonb_path_exists('{"a": [1, 2, 3]}', '$.a[*] ? (@ > 5)')"#, "false"),
        (r#"SELECT jsonb_path_match('{"a": [1, 2, 3]}', '$.a[0] == 1')"#, "true"),
        (r#"SELECT jsonb_path_query_first('{"a": [1, 2, 3]}', '$.a[*]')"#, "1"),
        (r#"SELECT jsonb_path_query_array('{"a": [1, 2, 3]}', '$.a[*] ? (@ > 1)')"#, "[2, 3]"),
        (r#"SELECT jsonb_path_query_array('{"a": [1, 2, 3]}', '$.a[*] ? (@ > 5)')"#, "[]"),
        (r#"SELECT jsonb_path_query_first('{"a": [1, 2, 3]}', '$.a[*] ? (@ > 5)')"#, "NULL"),
        // zmienne
        (r#"SELECT jsonb_path_exists('{"a": [1, 2, 3]}', '$.a[*] ? (@ > $x)', '{"x": 2}')"#, "true"),
        (r#"SELECT jsonb_path_query_array('{"a": [1, 2, 3]}', '$.a[*] ? (@ >= $lo && @ <= $hi)', '{"lo": 2, "hi": 3}')"#, "[2, 3]"),
        // lax: automatyczne rozwijanie tablic
        (r#"SELECT jsonb_path_query_array('[{"a": 1}, {"a": 2}]', '$.a')"#, "[1, 2]"),
        (r#"SELECT jsonb_path_query_array('[1, 2, 3]', '$ ? (@ > 1)')"#, "[2, 3]"),
        // last / zakres
        (r#"SELECT jsonb_path_query_first('{"a": [1, 2, 3]}', '$.a[last]')"#, "3"),
        (r#"SELECT jsonb_path_query_array('{"a": [1, 2, 3]}', '$.a[1 to last]')"#, "[2, 3]"),
        (r#"SELECT jsonb_path_query_array('[1, 2, 3]', '$[1 to 5]')"#, "[2, 3]"),
        (r#"SELECT jsonb_path_query_array('[1, 2, 3]', '$[5]')"#, "[]"),
        // metody
        (r#"SELECT jsonb_path_query_first('{"a": [1, 2, 3]}', '$.a.size()')"#, "3"),
        (r#"SELECT jsonb_path_query_first('{"a": 1.5}', '$.a.floor()')"#, "1"),
        (r#"SELECT jsonb_path_query_first('{"a": 1.5}', '$.a.ceiling()')"#, "2"),
        (r#"SELECT jsonb_path_query_first('{"a": -1.5}', '$.a.abs()')"#, "1.5"),
        (r#"SELECT jsonb_path_query_first('{"a": "1.5"}', '$.a.double()')"#, "1.5"),
        (r#"SELECT jsonb_path_query_first('{"a": 1}', '$.a.type()')"#, "\"number\""),
        // filtry: exists / like_regex / starts with
        (r#"SELECT jsonb_path_exists('{"a": {"b": 1}}', '$.a ? (exists(@.b))')"#, "true"),
        (r#"SELECT jsonb_path_exists('{"a": "abc"}', '$.a ? (@ like_regex "^a")')"#, "true"),
        (r#"SELECT jsonb_path_exists('{"a": "abc"}', '$.a ? (@ starts with "ab")')"#, "true"),
        // arytmetyka
        (r#"SELECT jsonb_path_query_first('{"a": 2}', '$.a + 3')"#, "5"),
        (r#"SELECT jsonb_path_query_first('{"a": 2}', '$.a * 3')"#, "6"),
        // porównania z null i trójwartościowość
        (r#"SELECT jsonb_path_query_first('{"a": null}', '$.a == null')"#, "true"),
        (r#"SELECT jsonb_path_query_first('{"a": null}', '$.a != 1')"#, "true"),
        (r#"SELECT jsonb_path_query_first('{"a": null}', '$.a > 1')"#, "false"),
        (r#"SELECT jsonb_path_query_first('{"a": "x"}', '($.a > 1) is unknown')"#, "true"),
        (r#"SELECT '{"a": "x"}'::jsonb @@ '$.a > 1'"#, "NULL"),
        // SRF jsonb_path_query
        (r#"SELECT * FROM jsonb_path_query('{"a": [1, 2, 3]}', '$.a[*]')"#, "1; 2; 3"),
        (r#"SELECT q FROM jsonb_path_query('{"a": [1, 2, 3]}', '$.a[*] ? (@ > 1)') q ORDER BY q DESC"#, "3; 2"),
        // typ jsonpath: postać kanoniczna
        ("SELECT '$.a[*]'::jsonpath", "$.\"a\"[*]"),
        ("SELECT 'strict $.a'::jsonpath", "strict $.\"a\""),
        ("SELECT 'lax $.a'::jsonpath", "$.\"a\""),
        (r#"SELECT '$."a b"'::jsonpath"#, "$.\"a b\""),
        ("SELECT '$.a ? (@ > 1 && @ < 3)'::jsonpath", "$.\"a\"?(@ > 1 && @ < 3)"),
    ]);
    // błędy składni i wykonania
    for (sql, want) in [
        (r#"SELECT '{}'::jsonb @? '$.'"#, "42601"),
        (r#"SELECT '{}'::jsonb @@ '$.a =='"#, "42601"),
        (r#"SELECT jsonb_path_exists('{}', '$.a', '[]')"#, "22023"),
        (r#"SELECT * FROM jsonb_path_query('{"a": 1}', '$.a / 0')"#, "22012"),
        (r#"SELECT jsonb_path_match('{}', '$.a[*]')"#, "22038"),
        (r#"SELECT jsonb_path_query_array('{}', 'strict $.a')"#, "2203A"),
        (r#"SELECT jsonb_path_query_array('{"a": [1,2,3]}', 'strict $.a[5]')"#, "22033"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    // silent: błędy tłumione
    check(&db, &[
        (r#"SELECT '{}'::jsonb @? '$.a.b'"#, "false"),
        (r#"SELECT jsonb_path_query_array('{"a": 1}', '$.a / 0', '{}', true)"#, "[]"),
        (r#"SELECT jsonb_path_exists('{"a": 1}', '$.a / 0', '{}', true)"#, "NULL"),
        (r#"SELECT '{"a": 1}'::jsonb @? '$.a / 0'"#, "NULL"),
        (r#"SELECT jsonb_path_match('{"a": 1}', '$.a / 0', '{}', true)"#, "NULL"),
        (r#"SELECT jsonb_path_query_array('{}', 'strict $.a', '{}', true)"#, "[]"),
    ]);
    // kolumna typu jsonpath i parametr
    db.execute("CREATE TABLE jp (id INT PRIMARY KEY, p JSONPATH)", &[]).unwrap();
    db.execute("INSERT INTO jp VALUES (1, '$.a[*]'), (2, 'strict $.b')", &[]).unwrap();
    check(&db, &[
        ("SELECT p FROM jp ORDER BY id", "$.\"a\"[*]; strict $.\"b\""),
        ("SELECT j @? p FROM d, jp WHERE d.id = 1 AND jp.id = 1", "true"),
    ]);
    let rows = db.query("SELECT j @? $1 FROM d WHERE id = 1", &[Value::Jsonpath("$.a[0]".into())])
        .unwrap().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(rows[0].values()[0].to_string(), "true");
    // trwałość po ponownym otwarciu
    db.reopen();
    check(&db, &[
        ("SELECT p FROM jp ORDER BY id", "$.\"a\"[*]; strict $.\"b\""),
        ("SELECT j @? '$.a[0]' FROM d WHERE id = 1", "true"),
    ]);
    db.check_integrity().unwrap();
}

/// Poziomy, metody i kolejność wykonania (0.7.0, 19c). Wyniki z testów regresji PostgreSQL 19 i jego kodu; więcej przypadków
/// w `data/postgres/jsonpath_methods.sql`.
#[test]
fn jsonpath_methods() {
    let db = Db::memory().unwrap();
    let doc = r#"{"a": {"b": [1, {"c": 2}]}, "d": 3}"#;
    let all = |doc: &str, path: &str| {
        let sql = "SELECT jsonb_path_query_array($1::jsonb, $2::jsonpath)::text";
        let rows = db.query(sql, &[Value::Text(doc.into()), Value::Text(path.into())]).and_then(|r| r.collect::<Result<Vec<_>, _>>());
        rows.map_or_else(|e| e.sqlstate().to_string(), |rows| rows[0][0].to_string())
    };
    for (doc, path, want) in [
        (doc, "$.**{0}", r#"[{"a": {"b": [1, {"c": 2}]}, "d": 3}]"#),
        (doc, "$.**{1}", r#"[{"b": [1, {"c": 2}]}, 3]"#),
        (doc, "$.**{2 to 3}", r#"[[1, {"c": 2}], 1, {"c": 2}]"#),
        (doc, "$.**{last}", "[1, 2, 3]"),
        (doc, "$.**{3 to 2}", "[]"),
        ("5", "$.**{last}", "[]"),
        // za `.**` brak klucza nie jest błędem nawet w strict, przed nim – tak
        (doc, "strict $.**.c", "[2]"),
        (doc, "strict $.x.**", "2203A"),
        // tablica rozwija się o jeden poziom
        (r#"[[{"a": 1}], {"a": 2}]"#, "$.a", "[2]"),
        ("[10, 11, 12, 13]", "$[0, 2 to last, 1]", "[10, 12, 13, 11]"),
        ("[10, 11]", "$[10000000000]", "22033"),
        ("[1.5, \"12\"]", "$.bigint()", "[2, 12]"),
        ("3000000000", "$.integer()", "22036"),
        ("1234.5678", "$.decimal(6, 2)", "[1234.57]"),
        ("1234.5678", "$.decimal(2, -2)", "[1200]"),
        ("1234.5678", "$.decimal(4, 2)", "22036"),
        ("1", "$.decimal(0)", "22023"),
        ("1.234567890123456789012345", "$.double()", "[1.234567890123456789012345]"),
        ("true", "$.double()", "22036"),
        ("null", "$.string()", "22036"),
        ("[1, \"off\", true]", "$.boolean()", "[true, false, true]"),
        ("1", "$.keyvalue()", "2203C"),
        ("\"aXbXc\"", r#"$.lower().replace("x", "-").split_part("-", -1).upper()"#, r#"["C"]"#),
        ("\"xyabyx\"", r#"$.btrim("xy")"#, r#"["ab"]"#),
        ("1", "$.lower()", "22023"),
        (r#"["ab\ncd", "abcd"]"#, r#"$[*] ? (@ like_regex "^ab.*d")"#, r#"["abcd"]"#),
        (r#"["ab\ncd", "abcd"]"#, r#"$[*] ? (@ like_regex "^ab.*d" flag "s")"#, r#"["ab\ncd", "abcd"]"#),
        // strict: jeden nieporównywalny element psuje cały warunek
        (r#"["abc", 1]"#, r#"strict $ ? (@[*] starts with "ab")"#, "[]"),
        (r#"{"żółć": 1}"#, "$.żółć + 0x1F + 1_000", "[1032]"),
    ] {
        assert_eq!(all(doc, path), want, "{path} na {doc}");
    }
    // `silent` zostawia to, co było przed błędem; samo istnienie kończy się na pierwszym elemencie
    check(&db, &[
        ("SELECT jsonb_path_query_array('[1, \"x\", 2]', '$[*].double().abs()', '{}', true)", "[1]"),
        ("SELECT jsonb_path_exists('[1, \"x\"]', '$[*].double().abs()')", "true"),
        ("SELECT '[\"1\", 2]'::jsonb @? '-$[*]'", "true"),
    ]);
}

/// Plik zapisany przez wersję z formatem 21 (typ jsonpath) otwiera się i działa dalej.
#[test]
fn jsonpath_format_21_file_still_works() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format21.jdt")).unwrap();
    db.reopen();
    db.check_integrity().unwrap();
    check(&db, &[
        ("SELECT p FROM jp ORDER BY id", "$.\"a\"[*]; strict $.\"b\""),
        ("SELECT j @? p FROM d, jp WHERE d.id = 1 AND jp.id = 1", "true"),
        ("SELECT jsonb_path_query_array(j, '$.a[*] ? (@ > 1)') FROM d WHERE id = 1", "[2, 3]"),
    ]);
    db.execute("INSERT INTO jp VALUES (3, '$.a[0]')", &[]).unwrap();
    db.reopen();
    check(&db, &[("SELECT p FROM jp ORDER BY id", "$.\"a\"[*]; strict $.\"b\"; $.\"a\"[0]")]);
    db.check_integrity().unwrap();
}

#[test]
#[ignore]
fn write_format21_fixture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format21.jdt");
    remove(&path);
    let db = Db::open(&path).unwrap();
    for sql in [
        "CREATE TABLE d (id INT PRIMARY KEY, j JSONB)",
        r#"INSERT INTO d VALUES (1, '{"a": [1, 2, 3]}'), (2, '[{"a": 1}, {"a": 2}]')"#,
        "CREATE TABLE jp (id INT PRIMARY KEY, p JSONPATH)",
        "INSERT INTO jp VALUES (1, '$.a[*]'), (2, 'strict $.b')",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

/// Tabele z każdym rodzajem indeksu B+drzewa, w którym zmienił się zapis klucza (format 22).
const INDEXED_TABLES: &[&str] = &[
    "CREATE TABLE a (id INT PRIMARY KEY, cat INT, big BIGINT, s TEXT, d DATE, ts TIMESTAMP, n NUMERIC, UNIQUE (big))",
    "INSERT INTO a SELECT g, CASE WHEN g % 10 = 0 THEN NULL ELSE g % 7 - 3 END, (g - 100) * 10000000000, 'name ' || g % 40, \
     DATE '1970-01-01' + (g - 100) * 50, TIMESTAMP '1970-01-01' + (g - 100) * INTERVAL '7 hours', g % 13 / 4.0 FROM generate_series(1, 200) g",
    "CREATE INDEX a_cat ON a (cat, id)",
    "CREATE INDEX a_cat_desc ON a (cat DESC NULLS LAST, s)",
    "CREATE INDEX a_s ON a (s)",
    "CREATE INDEX a_d ON a (d DESC, ts)",
    "CREATE INDEX a_inc ON a (cat) INCLUDE (s, n)",
    "CREATE UNIQUE INDEX a_uinc ON a (id DESC, cat) INCLUDE (n)",
    "CREATE INDEX a_expr ON a ((id % 5), lower(s))",
    "CREATE INDEX a_part ON a (n) WHERE cat > 0",
    "CREATE TABLE b (x TEXT, y INT, z BIGINT, v INT, PRIMARY KEY (x, y, z))",
    "INSERT INTO b SELECT 'k' || g % 3, g, -g, g % 11 FROM generate_series(1, 100) g",
    "CREATE INDEX b_v ON b (v)",
    "CREATE INDEX b_yx ON b (y DESC, x DESC)",
    "CREATE UNIQUE INDEX b_z ON b (z)",
    "CREATE TABLE h (v INT, w INT)",
    "INSERT INTO h SELECT g % 9, g FROM generate_series(1, 100) g",
    "CREATE INDEX h_v ON h (v)",
    "CREATE UNIQUE INDEX h_w ON h (w)",
    "CREATE TABLE f (id INT PRIMARY KEY, big BIGINT REFERENCES a (big) ON UPDATE CASCADE ON DELETE CASCADE)",
    "INSERT INTO f SELECT g, (g - 100) * 10000000000 FROM generate_series(1, 50) g",
    "CREATE INDEX f_big ON f (big)",
];

/// Zapytania i zmiany na [`INDEXED_TABLES`]: wynik z indeksami musi być taki sam jak po ich usunięciu.
fn check_indexed_tables(db: &TempDb) {
    let queries = [
        "SELECT id FROM a WHERE cat = -2 ORDER BY id",
        "SELECT id FROM a WHERE cat = 2 AND id > 60 ORDER BY id DESC LIMIT 5",
        "SELECT id, cat FROM a WHERE cat > 1 ORDER BY id",
        "SELECT id, cat FROM a WHERE cat <= -1 ORDER BY id",
        "SELECT id, cat FROM a ORDER BY cat, id",
        "SELECT id, cat FROM a ORDER BY cat DESC NULLS LAST, s, id",
        "SELECT id FROM a WHERE cat IS NULL ORDER BY id",
        "SELECT id FROM a WHERE s = 'name 7' ORDER BY id",
        "SELECT id FROM a WHERE d BETWEEN DATE '1969-01-01' AND DATE '1972-01-01' ORDER BY d DESC, ts, id",
        "SELECT id, s, n FROM a WHERE cat = 3 ORDER BY id",
        "SELECT id FROM a WHERE id % 5 = 2 AND lower(s) = 'name 7' ORDER BY id",
        "SELECT id, n FROM a WHERE cat > 0 AND n = 0.75 ORDER BY id",
        "SELECT big FROM a WHERE big = -10000000000",
        "SELECT big FROM a WHERE big < -900000000000 ORDER BY big",
        "SELECT x, y, z FROM b WHERE v = 4 ORDER BY x, y",
        "SELECT x, y FROM b WHERE y < 8 ORDER BY y DESC, x DESC",
        "SELECT x, y FROM b WHERE z = -77",
        "SELECT w FROM h WHERE v = 5 ORDER BY w",
        "SELECT v FROM h WHERE w = 40",
        "SELECT f.id, a.s FROM f JOIN a ON a.big = f.big WHERE f.id < 5 ORDER BY f.id",
        "SELECT count(*), sum(big) FROM f",
    ];
    let answers = |db: &TempDb| -> Vec<String> { queries.iter().map(|q| show(db, q)).collect() };
    let with_indexes = answers(db);
    let copy = TempDb::new();
    for sql in INDEXED_TABLES.iter().filter(|s| s.starts_with("CREATE TABLE")) {
        copy.execute(&sql.replace(" REFERENCES a (big) ON UPDATE CASCADE ON DELETE CASCADE", "").replace(", UNIQUE (big)", ""), &[]).unwrap();
    }
    for t in ["a", "b", "h", "f"] {
        for row in db.query(&format!("SELECT * FROM {t}"), &[]).unwrap() {
            let row = row.unwrap();
            let values = row.values().to_vec();
            let holes: Vec<String> = (1..=values.len()).map(|i| format!("${i}")).collect();
            copy.execute(&format!("INSERT INTO {t} VALUES ({})", holes.join(", ")), &values).unwrap();
        }
    }
    for ((q, a), b) in queries.iter().zip(with_indexes).zip(answers(&copy)) {
        assert_eq!(a, b, "{q}");
    }
}

/// Zmiany na każdym indeksie: klucze główne, wartości części i INCLUDE, NULL-e, kaskady i usuwanie.
const INDEXED_CHANGES: &[&str] = &[
    "INSERT INTO a SELECT g, g % 7 - 3, g * 10000000000, 'new ' || g, DATE '2020-01-01' + g, NULL, g FROM generate_series(201, 260) g",
    "UPDATE a SET cat = cat * 1000 WHERE id % 3 = 0",
    "UPDATE a SET cat = NULL, s = NULL WHERE id % 17 = 0",
    "UPDATE a SET n = n + 1, d = d - 30000 WHERE id % 4 = 0",
    "UPDATE a SET id = id + 70000 WHERE id % 5 = 0",
    "UPDATE a SET big = -big - 1 WHERE id < 20",
    "DELETE FROM a WHERE id % 11 = 0",
    "UPDATE b SET y = y * 300, z = z - 300 WHERE v = 3",
    "DELETE FROM b WHERE y = 7 OR x = 'k2' AND v = 5",
    "UPDATE h SET v = v - 5, w = w + 1000",
    "DELETE FROM h WHERE w % 3 = 0",
];

/// Pliki z indeksami w starym (format 21) i krótkim zapisie (22): odczyt, zmiany i indeksy dobudowane obok starych.
#[test]
fn old_and_short_index_keys_work_side_by_side() {
    let files = [
        (&include_bytes!("data/format21_indexes.jdt")[..], 21u32),
        (&include_bytes!("data/format22.jdt")[..], 22),
    ];
    for (bytes, version) in files {
        assert_eq!(bytes[16..20], version.to_le_bytes());
        let mut db = TempDb::new();
        db.db = None;
        remove(&db.path);
        std::fs::write(&db.path, bytes).unwrap();
        db.reopen();
        db.check_integrity().unwrap();
        check_indexed_tables(&db);
        assert_eq!(code(&db, "INSERT INTO a (id, big) VALUES (999, 0)"), "23505");
        assert_eq!(code(&db, "INSERT INTO h VALUES (1, 100)"), "23505");
        for (i, sql) in INDEXED_CHANGES.iter().enumerate() {
            db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
            db.check_integrity().unwrap_or_else(|e| panic!("{version}: {sql}: {e}"));
            if i == 4 {
                // nowe indeksy obok starych i tabela przepisana w całości
                for sql in ["DROP INDEX a_cat", "CREATE INDEX a_cat ON a (cat, id)", "CREATE INDEX f_both ON f (big, id DESC)",
                            "ALTER TABLE h ALTER COLUMN v TYPE BIGINT", "ALTER TABLE h ALTER COLUMN w TYPE NUMERIC"] {
                    db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
                }
                db.reopen();
            }
            check_indexed_tables(&db);
        }
        db.execute("TRUNCATE h", &[]).unwrap();
        db.execute("INSERT INTO h VALUES (5, 1), (NULL, 2)", &[]).unwrap();
        db.reopen();
        check_indexed_tables(&db);
        db.check_integrity().unwrap();
    }
}

/// `ALTER COLUMN ... RESTART`, `SET GENERATED`, `SET INCREMENT` (typowe w migracjach z danymi początkowymi).
#[test]
fn alter_identity_column() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 0), (2, 0)",
        "ALTER TABLE t ALTER COLUMN id RESTART WITH 100",
    ]);
    check(&db, &[("INSERT INTO t (v) VALUES (1), (2) RETURNING id", "100; 101")]);
    db.execute("ALTER TABLE t ALTER id SET GENERATED ALWAYS SET INCREMENT BY 5 RESTART 200, ALTER v SET NOT NULL", &[]).unwrap();
    assert_eq!(code(&db, "INSERT INTO t VALUES (7, 7)"), "428C9");
    check(&db, &[("INSERT INTO t (v) VALUES (1), (2) RETURNING id", "200; 205")]);
    // wycofanie oddaje stary stan sekwencji
    let mut tx = db.begin().unwrap();
    tx.execute("ALTER TABLE t ALTER COLUMN id SET GENERATED BY DEFAULT RESTART WITH 5", &[]).unwrap();
    tx.rollback();
    db.reopen();
    check(&db, &[("INSERT INTO t (v) VALUES (1) RETURNING id", "210")]);
    db.execute("DELETE FROM t", &[]).unwrap();
    db.execute("ALTER TABLE t ALTER COLUMN id RESTART", &[]).unwrap();
    check(&db, &[("INSERT INTO t (v) VALUES (1) RETURNING id", "1")]);
    for (sql, want) in [
        ("ALTER TABLE t ALTER COLUMN v RESTART WITH 5", "55000"),
        ("ALTER TABLE t ALTER COLUMN nope RESTART", "42703"),
        ("ALTER TABLE t ALTER COLUMN id SET INCREMENT 0", "22023"),
        ("ALTER TABLE t ALTER COLUMN id SET MAXVALUE 5", "0A000"),
        ("ALTER TABLE t ALTER COLUMN id RESTART WITH 'x'", "42601"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    db.check_integrity().unwrap();
}

/// `REINDEX`: stary indeks (także z ograniczenia UNIQUE) maleje do krótkiego zapisu, dane i działanie bez zmian.
#[test]
fn reindex_rebuilds_old_indexes() {
    let mut db = TempDb::new();
    db.db = None;
    remove(&db.path);
    std::fs::write(&db.path, include_bytes!("data/format21_indexes.jdt")).unwrap();
    db.reopen();
    let pages = |db: &TempDb| {
        let s = db.check_integrity().unwrap();
        s.leaf_pages + s.internal_pages
    };
    let before = pages(&db);
    db.execute("REINDEX INDEX a_big_key", &[]).unwrap();
    check_indexed_tables(&db);
    db.execute("REINDEX TABLE CONCURRENTLY a", &[]).unwrap();
    db.execute("REINDEX (VERBOSE, CONCURRENTLY off) SCHEMA public;", &[]).unwrap();
    check_indexed_tables(&db);
    let after = pages(&db);
    assert!(after * 4 < before * 3, "{before} -> {after} pages");
    for sql in INDEXED_CHANGES {
        db.execute(sql, &[]).unwrap();
    }
    for sql in ["REINDEX INDEX a_pkey", "REINDEX DATABASE", "REINDEX DATABASE jadeite", "REINDEX SYSTEM"] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    assert_eq!(code(&db, "INSERT INTO h VALUES (1, 1001), (1, 1001)"), "23505");
    db.reopen();
    check_indexed_tables(&db);
    db.check_integrity().unwrap();

    for sql in [
        "CREATE TABLE d (id INT PRIMARY KEY, j JSONB, e VECTOR(2))",
        "INSERT INTO d SELECT g, jsonb_build_array(g), ('[' || g || ',0]')::vector FROM generate_series(1, 50) g",
        "CREATE INDEX d_j ON d USING gin (j)",
        "CREATE INDEX d_e ON d USING hnsw (e vector_l2_ops)",
        "CREATE MATERIALIZED VIEW m AS SELECT id FROM d",
        "CREATE INDEX m_id ON m (id)",
        "CREATE VIEW v AS SELECT id FROM d",
        "REINDEX TABLE d",
        "REINDEX TABLE m",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    check(&db, &[
        ("SELECT id FROM d WHERE j @> '[7]'", "7"),
        ("SELECT id FROM d ORDER BY e <-> '[30,0]' LIMIT 1", "30"),
        ("SELECT id FROM m WHERE id = 9", "9"),
    ]);
    // wycofanie przywraca stare drzewo
    let mut tx = db.begin().unwrap();
    tx.execute("REINDEX DATABASE", &[]).unwrap();
    tx.rollback();
    db.check_integrity().unwrap();
    for (sql, want) in [
        ("REINDEX INDEX nope", "42P01"),
        ("REINDEX TABLE nope", "42P01"),
        ("REINDEX INDEX d", "42809"),
        ("REINDEX TABLE d_j", "42809"),
        ("REINDEX TABLE v", "42809"),
        ("REINDEX SCHEMA nope", "3F000"),
        ("REINDEX DATABASE nope", "0A000"),
        ("REINDEX (nope) TABLE d", "42601"),
        ("REINDEX (TABLESPACE x) TABLE d", "0A000"),
        ("REINDEX d", "42601"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
}

/// Kluczem głównym może być każdy typ: indeks składa go z własnych części (także DESC) i z tego, co zostało.
#[test]
fn short_index_keys_rebuild_every_primary_key() {
    let keys = [
        ("SMALLINT", ["-3", "0", "237", "238"]),
        ("BIGINT", ["-9223372036854775808", "-257", "-256", "9223372036854775807"]),
        ("BOOLEAN", ["false", "true", "", ""]),
        ("DOUBLE PRECISION", ["-1.5", "0", "2e300", "'NaN'"]),
        ("REAL", ["-1.5", "0", "2.5", "'NaN'"]),
        ("NUMERIC", ["-10.50", "0", "1e30", "1.0"]),
        ("TEXT", ["''", "'a'", "'ab'", "'ąę'"]),
        ("CHAR(3)", ["''", "'a'", "'ab'", "'abc'"]),
        ("BYTEA", ["''", "'\\x00'", "'\\x00ff'", "'\\xff00'"]),
        ("DATE", ["'0001-01-01'", "'1969-12-31'", "'2026-12-18'", "'9999-12-31'"]),
        ("TIME", ["'00:00'", "'00:00:00.000237'", "'12:00'", "'24:00'"]),
        ("TIMESTAMPTZ", ["'1960-01-01 00:00Z'", "'1970-01-01 00:00Z'", "'2026-12-18 10:00Z'", "'9999-01-01 00:00Z'"]),
        ("UUID", ["'00000000-0000-0000-0000-000000000000'", "'00000000-0000-0000-0000-0000000000ff'", "'ffffffff-ffff-ffff-ffff-ffffffffffff'", ""]),
        ("INTERVAL", ["'-1 day'", "'0'", "'1 mon'", "'1 year'"]),
        ("JSONB", ["'null'", "'[1]'", "'{\"a\": 1.0}'", "'\"x\"'"]),
        ("INT[]", ["'{}'", "'{1,NULL}'", "'{1,2}'", "'[2:3]={1,2}'"]),
        ("BIT(9)", ["B'000000000'", "B'000000001'", "B'100000000'", "B'111111111'"]),
        ("VARCHAR(80)", ["'x'", "repeat('y', 63)", "repeat('y', 64)", "repeat('z', 80)"]),
    ];
    let db = TempDb::new();
    for (n, (ty, values)) in keys.iter().enumerate() {
        let values: Vec<&&str> = values.iter().filter(|v| !v.is_empty()).collect();
        let mut sql = vec![format!("CREATE TABLE k{n} (k {ty}, j INT, v INT, PRIMARY KEY (k, j))")];
        for (i, v) in values.iter().enumerate() {
            sql.extend((0..3).map(|j| format!("INSERT INTO k{n} VALUES ({v}, {j}, {})", i + 10 * j)));
        }
        for (i, parts) in ["v", "v, k", "v, k DESC", "j DESC, v", "v, j", "k DESC, v, j", "v DESC, j, k"].iter().enumerate() {
            sql.push(format!("CREATE INDEX k{n}_{i} ON k{n} ({parts})"));
            sql.push(format!("CREATE UNIQUE INDEX k{n}_u{i} ON k{n} ({parts}) INCLUDE (v)"));
            for (i, v) in values.iter().enumerate() {
                for j in 0..3 {
                    sql.push(format!("? SELECT count(*) FROM k{n} WHERE v = {} AND k = {v} AND j = {j}", i + 10 * j));
                }
            }
            sql.push(format!("DROP INDEX k{n}_u{i}"));
            if i != 3 {
                sql.push(format!("DROP INDEX k{n}_{i}"));
            }
        }
        for s in sql {
            match s.strip_prefix("? ") {
                Some(q) => assert_eq!(show(&db, &q.replace("count(*)", "j")), q.rsplit(' ').next().unwrap(), "{ty}: {q}"),
                None => {
                    db.execute(&s, &[]).unwrap_or_else(|e| panic!("{s}: {e}"));
                }
            }
        }
        db.check_integrity().unwrap_or_else(|e| panic!("{ty}: {e}"));
    }
}

#[test]
#[ignore]
fn write_format22_fixture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format22.jdt");
    remove(&path);
    let db = Db::open(&path).unwrap();
    for sql in INDEXED_TABLES {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

/// Testy regresji dla błędów wykrytych w audycie przed wydaniem 0.5.0.
#[test]
fn audit_050_fixes() {
    let mut db = TempDb::new();

    // 1. UPDATE ... FROM ... RETURNING, przypisanie tablicowe i widoki w UPDATE ... FROM / DELETE ... USING
    for sql in [
        "CREATE TABLE ut (id INT PRIMARY KEY, v INT, a INT[])",
        "CREATE TABLE us (id INT PRIMARY KEY, dv INT, a INT[])",
        "INSERT INTO ut VALUES (1, 10, ARRAY[1, 2]), (2, 20, ARRAY[3, 4])",
        "INSERT INTO us VALUES (1, 5, ARRAY[9]), (2, 7, ARRAY[8])",
        "CREATE VIEW uv AS SELECT id, v, v + 100 AS v100, v AS v_dup FROM ut",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    check(&db, &[
        (
            "UPDATE ut SET v = ut.v + us.dv FROM us WHERE ut.id = us.id RETURNING ut.id, ut.v, us.dv",
            "1|15|5; 2|27|7",
        ),
        (
            "UPDATE ut SET a[1] = us.dv FROM us WHERE ut.id = us.id RETURNING ut.id, ut.a",
            "1|{5,2}; 2|{7,4}",
        ),
        (
            "UPDATE uv SET v = uv.v + us.dv FROM us WHERE uv.id = us.id AND uv.v100 = 115 RETURNING uv.id, uv.v, uv.v_dup, uv.v100, us.dv",
            "1|20|20|120|5",
        ),
        (
            "DELETE FROM uv USING us WHERE uv.id = us.id AND uv.v100 = 127 RETURNING uv.id, uv.v_dup, us.dv",
            "2|27|7",
        ),
        ("SELECT id, v FROM ut ORDER BY id", "1|20"),
    ]);

    // 2. ALTER TABLE DROP COLUMN przy kolumnach INCLUDE indeksu
    for sql in [
        "CREATE TABLE inc_t (id INT PRIMARY KEY, k INT, drop_me INT, extra INT, keep_me INT)",
        "INSERT INTO inc_t VALUES (1, 10, 1, 2, 3), (2, 20, 4, 5, 6)",
        "CREATE INDEX inc_t_k ON inc_t (k) INCLUDE (extra, keep_me)",
        "ALTER TABLE inc_t DROP COLUMN drop_me",
        "ALTER TABLE inc_t DROP COLUMN extra",
        "INSERT INTO inc_t VALUES (3, 30, 9)",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    check(&db, &[
        ("SELECT id, k, keep_me FROM inc_t WHERE k >= 10 ORDER BY k", "1|10|3; 2|20|6; 3|30|9"),
    ]);

    // 3. LATERAL: zagnieżdżony, CTE, RIGHT/FULL JOIN bez referencji, FOR UPDATE, rekurencja, zmienność
    for sql in [
        "CREATE TABLE lt (id INT PRIMARY KEY, n INT)",
        "INSERT INTO lt VALUES (1, 10), (2, 20)",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    check(&db, &[
        (
            "SELECT lt.id, x.v FROM lt, LATERAL (SELECT lt.n + y.k AS v FROM (SELECT 3 AS a) z, LATERAL (SELECT z.a * 2 AS k) y) x ORDER BY lt.id",
            "1|16; 2|26",
        ),
        (
            "SELECT lt.id, x.v FROM lt, LATERAL (WITH c AS (SELECT 100 AS base) SELECT lt.n + c.base AS v FROM c) x ORDER BY lt.id",
            "1|110; 2|120",
        ),
        (
            "SELECT lt.id, x.k FROM lt RIGHT JOIN LATERAL (SELECT 1 AS k UNION ALL SELECT 3 AS k) x ON lt.id = x.k ORDER BY x.k",
            "1|1; NULL|3",
        ),
        (
            "SELECT lt.id, x.k FROM lt FULL JOIN LATERAL (SELECT 1 AS k UNION ALL SELECT 3 AS k) x ON lt.id = x.k ORDER BY COALESCE(lt.id, x.k)",
            "1|1; 2|NULL; NULL|3",
        ),
        (
            "SELECT lt.id, x.v, lt2.n FROM (lt CROSS JOIN LATERAL (SELECT lt.n AS v) x) JOIN lt lt2 ON lt2.id = lt.id ORDER BY lt.id",
            "1|10|10; 2|20|20",
        ),
        (
            "SELECT count(*) FROM (SELECT x.r FROM lt, LATERAL (SELECT random() AS r) x) q",
            "2",
        ),
    ]);
    for (sql, want) in [
        ("SELECT lt.id, x.v FROM lt, LATERAL (SELECT lt.n + y.k AS v FROM LATERAL (SELECT lt.id * 2 AS k) y) x", "0A000"),
        ("SELECT * FROM lt, (LATERAL (SELECT lt.n AS v) x JOIN lt lt2 ON lt2.id = x.v)", "0A000"),
        ("SELECT lt.id FROM lt LEFT JOIN LATERAL (SELECT lt.n AS v) x ON true FOR UPDATE", "0A000"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    let rec_lat = "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT x.m FROM (SELECT 1 AS a) t LEFT JOIN LATERAL (SELECT r.n + t.a AS m FROM r WHERE r.n < 3) x ON true) SELECT * FROM r";
    assert_eq!(db.query(rec_lat, &[]).err().map(|e| e.sqlstate().to_string()).as_deref(), Some("42P19"), "{rec_lat}");

    // 4. format / to_char / to_date / to_timestamp
    check(&db, &[
        ("SELECT to_char(-5, 'RN')", "###############"),
        ("SELECT to_char(9.999, '9.99EEEE')", " 1.00e+01"),
        ("SELECT to_char(0.5, 'V99')", " 50"),
    ]);
    for (sql, want) in [
        ("SELECT format('%999999999s', 'a')", "54000"),
        ("SELECT to_timestamp('9999,999', 'Y,YYY')", "22008"),
        ("SELECT to_date('2024-400', 'YYYY-DDD')", "22008"),
        // 0 = pole niepodane, a dzień tygodnia ponad 7 to niedziela – jak w kodzie PostgreSQL
        ("SELECT to_date('2024-00', 'IYYY-IW')", "ok"),
        ("SELECT to_date('2024-08', 'IYYY-ID')", "ok"),
        ("SELECT to_timestamp('2024-01-01 13:00 AM', 'YYYY-MM-DD HH12:MI AM')", "22007"),
        ("SELECT to_timestamp('2024-01-01 24:59:60', 'YYYY-MM-DD HH24:MI:SS')", "22008"),
        ("SELECT to_timestamp('2024-01-01 12:00 +16:00', 'YYYY-MM-DD HH24:MI OF')", "22009"),
        ("SELECT to_date('2024-J-01', 'YYYY-MON-DD')", "22007"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }

    // 5. Silnik regex, substring, SIMILAR TO
    let deep_parens = format!("SELECT 'a' ~ '{}a{}'", "(".repeat(200), ")".repeat(200));
    check(&db, &[
        ("SELECT repeat('a', 50000) ~ 'a+'", "true"),
        ("SELECT regexp_replace('a', 'a', '\\99999999999999999999')", "9999999999999999999"),
        ("SELECT (E'\\n' ~ '(?n)[^a]')", "false"),
        ("SELECT (E'\\n' ~ '(?n)\\s')", "true"),
        ("SELECT '' ~ '(a*)+'", "true"),
        ("SELECT regexp_match('', '(a*)?')", "{\"\"}".trim()),
        ("SELECT 'a*' ~ '(?q)a*'", "true"),
        ("SELECT 'a)' ~ '(?q)a)'", "true"),
        ("SELECT 'a.b' ~ '***=a.b'", "true"),
        ("SELECT 'axb' ~ '***=a.b'", "false"),
        ("SELECT substring('abcdef', NULL::int, 2)", "NULL"),
        ("SELECT regexp_match('ab', '(?=(a))ab')", "{a}"),
        ("SELECT regexp_match('xb', '(?:(?<=(a))|(?<=(x)))b')", "{NULL,x}"),
        ("SELECT '5' SIMILAR TO '[[:digit:]%]'", "true"),
        ("SELECT '%' SIMILAR TO '[[:digit:]%]'", "true"),
        ("SELECT 'a' SIMILAR TO '[[:digit:]%]'", "false"),
        ("SELECT substring(E'\\\\' FROM E'[\\\\]' FOR '#')", "\\"),
        ("SELECT '_' ~* '[A-z]'", "true"),
        ("SELECT regexp_count('abc', '$', 100)", "0"),
        ("SELECT 'a' ~ '(a\\1)'", "false"),
    ]);
    for (sql, want) in [
        (deep_parens.as_str(), "2201B"),
        ("SELECT repeat('a', 30) ~ '(a+)+b'", "54000"),
        ("SELECT 'a' ~ 'a{1,99999999999}'", "2201B"),
        ("SELECT regexp_match('a', 'a', 'g')", "22023"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }

    // 6. jsonpath i integracja typów
    let deep_jp = format!("SELECT '{}'::jsonpath", "(".repeat(300) + "1" + &")".repeat(300));
    let long_chain = format!("SELECT '${}'::jsonpath", ".a".repeat(300));
    check(&db, &[
        (r#"SELECT jsonb_path_query_first('{"s": "😀"}', '$.s == "\uD83D\uDE00"')"#, "true"),
        (r#"SELECT jsonb_path_query_first('{"s": "😀"}', '$.s == "\u{1F600}"')"#, "true"),
        (r#"SELECT ('(!($.a > 1)).type() == "boolean"'::jsonpath)::text::jsonpath"#, "((!($.\"a\" > 1)).type() == \"boolean\")"),
        (r#"SELECT '{}'::jsonb @@ '$.a'"#, "NULL"),
        (r#"SELECT jsonb_path_query_first('{"a": 3}', '$.* * 2')"#, "6"),
        (r#"SELECT jsonb_path_query_array('[{"a": [10, 20], "i": 1}, {"a": [10, 30], "i": 1}]', '$[*] ? (@.a[@.i] == 20)')"#, r#"[{"a": [10, 20], "i": 1}]"#),
        (r#"SELECT jsonb_path_query_first('{"a": null}', '$.a <= null')"#, "true"),
        (r#"SELECT '{"a": null}'::jsonb @@ '$.a <= null'"#, "true"),
        (r#"SELECT jsonb_path_query_array('{"a": [1.5, 2.7]}', '$.a.floor()')"#, "[1, 2]"),
        (r#"SELECT jsonb_path_query_array('[{"a": 1}, {"b": 2}]', '$.keyvalue()')"#, r#"[{"id": 0, "key": "a", "value": 1}, {"id": 1, "key": "b", "value": 2}]"#),
        (r#"SELECT jsonb_path_query_first('{"a": 1}', '$.a <> 2')"#, "true"),
        (r#"SELECT jsonb_path_exists('"abc"', '$ ? (@ like_regex "a" flag "")')"#, "true"),
    ]);
    for (sql, want) in [
        (r#"SELECT '"\u0000"'::jsonpath"#, "22P05"),
        (deep_jp.as_str(), "54001"),
        (long_chain.as_str(), "54001"),
        (r#"SELECT '{}'::jsonb @? '$ ? (@ == $missing)'"#, "42704"),
        (r#"SELECT '{}'::jsonb @@ '$ ? (@ == $missing)'"#, "42704"),
        (r#"SELECT '{}'::jsonb @? '$ ? (exists($missing))'"#, "42704"),
        (r#"SELECT '"a"'::jsonb @? '$ ? (@ like_regex "[")'"#, "2201B"),
        (r#"SELECT min('$.a'::jsonpath)"#, "42883"),
        (r#"SELECT max(ARRAY['{}'::json])"#, "42883"),
        (r#"SELECT min(ARRAY['$.a'::jsonpath])"#, "42883"),
        (r#"SELECT jsonb_path_exists('{}', '$.')"#, "42601"),
        (r#"SELECT jsonb_path_query_first('"x"', '$.floor()')"#, "22036"),
        (r#"SELECT jsonb_path_query_first('null', '$.string()')"#, "22036"),
        (r#"SELECT jsonb_path_query_first('[1]', 'strict $.string()')"#, "22036"),
        (r#"SELECT jsonb_path_query_first('{"a":1}', '$.string()')"#, "22036"),
        (r#"SELECT jsonb_path_query_first('"1e400"', '$.double()')"#, "22036"),
        (r#"SELECT '$.size(1)'::jsonpath"#, "42601"),
        (r#"SELECT '("a" like_regex "a") == true'::jsonpath"#, "42601"),
        (r#"SELECT '$."size"()'::jsonpath"#, "42601"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }

    db.reopen();
    db.check_integrity().unwrap();
}

/// `INSERT ... ON CONFLICT` (upsert): DO NOTHING, DO UPDATE, EXCLUDED, indeksy częściowe i wyrażeniowe,
/// ON CONSTRAINT, 21000, widoki, klucze obce i RETURNING – zgodne z PostgreSQL.
/// `sqrt`, `exp`, `ln`, `log`, `power` na `numeric`: wybór wariantu, skala wyniku i błędy (wartości: `numeric/math.rs`).
#[test]
fn numeric_math_functions() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY, n NUMERIC(10,2), d DOUBLE PRECISION, r REAL)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES (1, 2.25, 2, 2), (2, 9, 4, 4), (3, NULL, NULL, NULL)", &[]).unwrap();
    for (e, want) in [
        ("sqrt(n)", "1.500000000000000"), ("exp(n - 2.25)", "1.0000000000000000"), ("ln(n - 1.25)", "0.0000000000000000"),
        ("log(n * 100 - 125)", "2.0000000000000000"), ("log10(n - 1.25)", "0.0000000000000000"), ("log(2, 64)", "6.0000000000000000"),
        ("log(n, n)", "1.0000000000000000"), ("power(n, 2)", "5.0625000000000000"), ("pow(2, n - 0.25)", "4.0000000000000000"),
        // jeden argument zmiennoprzecinkowy = całość na double precision
        ("power(n, d)", "5.0625"), ("power(r, n - 0.25)", "4"), ("power(2, 10)", "1024"), ("power('2', '3')", "8"), ("sqrt(4)", "2"),
        ("round(exp(1.0), 3)", "2.718"), ("sqrt(NULL::numeric)", "NULL"), ("power(n, NULL)", "NULL"), ("trunc(n, 1)", "2.2"),
        ("round(n, 1)", "2.3"),
    ] {
        assert_eq!(show(&db, &format!("SELECT {e} FROM t WHERE id = 1")), want, "{e}");
    }
    for (e, want) in [
        ("sqrt(-1.0)", "2201F"), ("ln(0.0)", "2201E"), ("ln(-1.0)", "2201E"), ("log(0.0)", "2201E"), ("log(1, 5)", "22012"), ("log(-2, 5)", "2201E"),
        ("power(0.0, -1)", "2201F"), ("power(-8.0, 0.5)", "2201F"), ("exp(10000.0)", "22003"), ("power(10.0, 1000000)", "22003"),
        ("log(2::float8, 8)", "42883"), ("log('x', 8)", "22P02"),
    ] {
        assert_eq!(code(&db, &format!("SELECT {e}")), want, "{e}");
    }
    // operatory: `^` łączy od lewej i wiąże mocniej niż `*`, a słabiej niż minus; `|/` i `||/` słabiej niż `+`
    for (e, want) in [
        ("2 ^ 10", "1024"), ("2 ^ 3 ^ 2", "64"), ("-2 ^ 2", "4"), ("2 * 3 ^ 2", "18"), ("2 ^ -1", "0.5"), ("n ^ 2", "5.0625000000000000"),
        ("n ^ d", "5.0625"), ("'2' ^ '3'", "8"), ("2 ^ 3::numeric", "8.0000000000000000"), ("|/ 25", "5"), ("|/ 25 + 11", "6"), ("||/ 27", "3"),
        ("width_bucket('NaN'::float8, 3::float8, 4::float8, 8)", "9"), ("width_bucket('NaN'::float8, 4::float8, 3::float8, 8)", "0"),
        ("|/ n", "1.5"), ("2 ^ NULL", "NULL"), ("2 ^ 2 = 4", "true"),
        ("width_bucket(5.35, 0.024, 10.06, 5)", "3"), ("width_bucket(5.35::float8, 0.024, 10.06, 5)", "3"), ("width_bucket(0, 1, 10, 3)", "0"),
        ("width_bucket(10, 1, 10, 3)", "4"), ("width_bucket(9.5, 10, 0, 10)", "1"), ("width_bucket(10, 10, 0, 10)", "1"), ("width_bucket(0.0, 10, 0, 10)", "11"),
        ("width_bucket(5, ARRAY[1, 3, 4, 6])", "3"), ("width_bucket(0, '{1,3}'::int[])", "0"), ("width_bucket(3.5, ARRAY[1, 3, 4])", "2"),
        ("width_bucket('b', ARRAY['a', 'b', 'c'])", "2"), ("width_bucket(1, '{}'::int[])", "0"), ("width_bucket(NULL, ARRAY[1])", "NULL"),
        ("width_bucket(n, 0, 10, 10)", "3"),
    ] {
        assert_eq!(show(&db, &format!("SELECT {e} FROM t WHERE id = 1")), want, "{e}");
    }
    for (e, want) in [
        ("width_bucket(5.0, 3.0, 4.0, 0)", "2201G"), ("width_bucket(5.0, 3.0, 3.0, 1)", "2201G"), ("width_bucket(5::float8, 3, 3, 1)", "2201G"),
        ("width_bucket(3, 'NaN'::float8, 4, 1)", "2201G"), ("width_bucket(1, 0, 'infinity', 4)", "2201G"), ("width_bucket(9, 1, 2, 2147483647)", "22003"),
        ("width_bucket(5, ARRAY[3, 4, NULL])", "22004"), ("width_bucket(5, ARRAY[[1, 2], [3, 4]])", "2202E"), ("width_bucket(5, 1)", "42883"), ("width_bucket(5, 0, 10, 5::bigint)", "42883"),
        ("'a'::text ^ 2", "42883"), ("|/ true", "42883"), ("|/ (-1)", "2201F"), ("0 ^ -1", "2201F"),
    ] {
        assert_eq!(code(&db, &format!("SELECT {e}")), want, "{e}");
    }
    let name = |q: &str| db.query(q, &[]).unwrap().columns()[0].name.clone();
    assert_eq!((name("SELECT |/ 4"), name("SELECT 2 ^ 2"), name("SELECT ~ 1")), ("?column?".into(), "?column?".into(), "?column?".into()));
    // funkcje niezmienne: wolno ich użyć w indeksie na wyrażeniu
    db.execute("CREATE INDEX t_ln ON t (ln(n))", &[]).unwrap();
    assert_eq!(show(&db, "SELECT id FROM t WHERE ln(n) = ln(9.00)"), "2");
    assert_eq!(code(&db, "INSERT INTO t VALUES (4, 0, 0, 0)"), "2201E");
    db.check_integrity().unwrap();
}

#[test]
fn insert_on_conflict_like_postgres() {
    let mut db = TempDb::new();
    for sql in [
        "CREATE TABLE kv (id INT PRIMARY KEY, k TEXT CONSTRAINT kv_k_uniq UNIQUE, v INT NOT NULL DEFAULT 0 CHECK (v >= 0), tags INT[])",
        "INSERT INTO kv VALUES (1, 'a', 10, ARRAY[1, 2]), (2, 'b', 20, ARRAY[3, 4])",
    ] {
        db.execute(sql, &[]).unwrap();
    }

    // 1. DO NOTHING bez targetu (PK, UNIQUE, duplikaty w tej samej komendzie, NULL w UNIQUE)
    assert_eq!(db.execute("INSERT INTO kv VALUES (1, 'z', 5, NULL), (3, 'b', 5, NULL), (4, 'd', 40, NULL), (4, 'e', 50, NULL) ON CONFLICT DO NOTHING", &[]).unwrap(), 1);
    check(&db, &[
        ("SELECT id, k, v FROM kv ORDER BY id", "1|a|10; 2|b|20; 4|d|40"),
        // NULL w kolumnie UNIQUE nigdy nie koliduje
        ("INSERT INTO kv VALUES (5, NULL, 50, NULL), (6, NULL, 60, NULL) ON CONFLICT DO NOTHING RETURNING id, k", "5|NULL; 6|NULL"),
    ]);
    // NOT NULL i CHECK są sprawdzane przed wykryciem konfliktu (jak w PostgreSQL)
    assert_eq!(code(&db, "INSERT INTO kv VALUES (1, 'a', NULL, NULL) ON CONFLICT DO NOTHING"), "23502");
    assert_eq!(code(&db, "INSERT INTO kv VALUES (1, 'a', -1, NULL) ON CONFLICT DO NOTHING"), "23514");

    // 2. DO NOTHING na tabeli bez ograniczeń PK/UNIQUE działa i po prostu wstawia wiersze
    db.execute("CREATE TABLE plain (x INT)", &[]).unwrap();
    assert_eq!(db.execute("INSERT INTO plain VALUES (1), (1) ON CONFLICT DO NOTHING", &[]).unwrap(), 2);

    // 3. DO UPDATE: EXCLUDED (w tym DEFAULT), alias tabeli, WHERE, RETURNING, przypisanie tablicowe i podzapytanie
    check(&db, &[
        (
            "INSERT INTO kv (id, k, v) VALUES (1, 'a', 7), (7, 'g', 70) ON CONFLICT (id) DO UPDATE SET v = kv.v + EXCLUDED.v RETURNING id, k, v",
            "1|a|17; 7|g|70",
        ),
        (
            // pominięta kolumna v dostaje DEFAULT 0 i tak trafia do EXCLUDED.v
            "INSERT INTO kv AS x (id, k) VALUES (1, 'a') ON CONFLICT (id) DO UPDATE SET v = x.v + EXCLUDED.v + 1 RETURNING x.id, x.v",
            "1|18",
        ),
        (
            // DO UPDATE WHERE: fałszywy warunek pomija wiersz (brak w RETURNING i count)
            "INSERT INTO kv VALUES (1, 'a', 5, NULL), (2, 'b', 99, NULL) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v WHERE EXCLUDED.v > kv.v RETURNING id, v",
            "2|99",
        ),
        (
            // przypisanie elementu tablicy i podzapytanie w DO UPDATE SET
            "INSERT INTO kv VALUES (1, 'a', 1, ARRAY[100]) ON CONFLICT (id) DO UPDATE SET tags[2] = EXCLUDED.tags[1], v = (SELECT max(v) FROM kv) RETURNING id, v, tags",
            "1|99|{1,100}",
        ),
        (
            // INSERT ... SELECT ... ON CONFLICT DO UPDATE
            "INSERT INTO kv (id, k, v) SELECT id, k, 1 FROM kv WHERE id <= 2 ON CONFLICT (id) DO UPDATE SET v = kv.v + EXCLUDED.v RETURNING id, v",
            "1|100; 2|100",
        ),
    ]);
    // konflikt na innym (nie-arbitrowym) ograniczeniu nadal daje 23505
    assert_eq!(code(&db, "INSERT INTO kv VALUES (99, 'a', 1, NULL) ON CONFLICT (id) DO NOTHING"), "23505");
    assert_eq!(code(&db, "INSERT INTO kv VALUES (1, 'b', 1, NULL) ON CONFLICT (id) DO UPDATE SET k = EXCLUDED.k"), "23505");

    // 4. ON CONSTRAINT (PK i nazwany UNIQUE, ale NIE zwykły CREATE UNIQUE INDEX)
    db.execute("CREATE UNIQUE INDEX kv_v_idx ON kv (v) WHERE v > 500", &[]).unwrap();
    check(&db, &[
        ("INSERT INTO kv VALUES (1, 'x', 5, NULL) ON CONFLICT ON CONSTRAINT kv_pkey DO UPDATE SET v = 101 RETURNING id, v", "1|101"),
        ("INSERT INTO kv VALUES (99, 'b', 5, NULL) ON CONFLICT ON CONSTRAINT kv_k_uniq DO UPDATE SET v = 202 RETURNING id, k, v", "2|b|202"),
    ]);
    assert_eq!(code(&db, "INSERT INTO kv VALUES (1, 'x', 600, NULL) ON CONFLICT ON CONSTRAINT kv_v_idx DO NOTHING"), "42704");
    assert_eq!(code(&db, "INSERT INTO kv VALUES (1, 'x', 5, NULL) ON CONFLICT ON CONSTRAINT nope DO NOTHING"), "42704");

    // 5. Złożony PK (odwrócona kolejność / duplikat kolumny), indeks wyrażeniowy i częściowy
    for sql in [
        "CREATE TABLE items (a INT, b INT, email TEXT, code TEXT, active BOOL, val INT, PRIMARY KEY (a, b))",
        "CREATE UNIQUE INDEX items_email_u ON items (lower(email))",
        "CREATE UNIQUE INDEX items_code_active_u ON items (code) WHERE active",
        "INSERT INTO items VALUES (1, 2, 'Alice@Example.com', 'C1', true, 10)",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    check(&db, &[
        ("INSERT INTO items VALUES (1, 2, 'other', 'C2', false, 5) ON CONFLICT (b, a) DO UPDATE SET val = items.val + EXCLUDED.val RETURNING a, b, val", "1|2|15"),
        ("INSERT INTO items VALUES (9, 9, 'alice@example.com', 'C3', false, 7) ON CONFLICT (lower(email)) DO UPDATE SET val = EXCLUDED.val RETURNING a, b, val", "1|2|7"),
        // częściowy indeks: wiersz z active=false nie koliduje, a active=true koliduje przy dopasowanym WHERE
        ("INSERT INTO items VALUES (2, 1, 'bob@example.com', 'C1', false, 20) ON CONFLICT (code) WHERE active DO UPDATE SET val = 999 RETURNING a, b, val", "2|1|20"),
        ("INSERT INTO items VALUES (3, 1, 'carl@example.com', 'C1', true, 30) ON CONFLICT (code) WHERE active DO UPDATE SET val = EXCLUDED.val RETURNING a, b, val", "1|2|30"),
        // pełny PK pasuje także z dodatkowym WHERE w target
        ("INSERT INTO items VALUES (1, 2, 'd', 'C9', false, 31) ON CONFLICT (a, b) WHERE a > 0 DO UPDATE SET val = EXCLUDED.val RETURNING val", "31"),
    ]);
    // częściowy indeks bez WHERE nie pasuje → 42P10
    assert_eq!(code(&db, "INSERT INTO items VALUES (4, 1, 'x', 'C1', true, 1) ON CONFLICT (code) DO NOTHING"), "42P10");

    // 6. Błąd 21000 (ten sam wiersz zmieniany drugi raz w jednej komendzie) + atomowość
    assert_eq!(code(&db, "INSERT INTO kv VALUES (1, 'a', 1, NULL), (1, 'a', 2, NULL) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v"), "21000");
    assert_eq!(code(&db, "INSERT INTO kv VALUES (80, 'u80', 1, NULL), (80, 'u80', 2, NULL) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v"), "21000");
    // nowy wiersz wstawiony w tej samej komendzie → 21000 nawet przy WHERE false; istniejący wcześniej bez zmiany przez WHERE false → 0 wierszy
    assert_eq!(code(&db, "INSERT INTO kv VALUES (80, 'u80', 1, NULL), (80, 'u80', 2, NULL) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v WHERE false"), "21000");
    assert_eq!(db.execute("INSERT INTO kv VALUES (1, 'a', 1, NULL), (1, 'a', 2, NULL) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v WHERE false", &[]).unwrap(), 0);
    // wycofanie: 80 nie zostało wstawione, 1 nadal ma v = 101
    check(&db, &[("SELECT id, v FROM kv WHERE id IN (1, 80) ORDER BY id", "1|101")]);

    // 7. Błędy składni, wiązania i kolumn IDENTITY
    for (sql, want) in [
        ("INSERT INTO kv VALUES (1, 'a', 1, NULL) ON CONFLICT DO UPDATE SET v = 1", "42601"),
        ("INSERT INTO kv VALUES (1, 'a', 1, NULL) ON CONFLICT (v) DO NOTHING", "42P10"),
        ("INSERT INTO kv VALUES (1, 'a', 1, NULL) ON CONFLICT (nope) DO NOTHING", "42703"),
        ("INSERT INTO kv VALUES (1, 'a', 1, NULL) ON CONFLICT (id) DO UPDATE SET v = v + 1", "42702"),
        ("INSERT INTO kv AS x VALUES (1, 'a', 1, NULL) ON CONFLICT (id) DO UPDATE SET v = kv.v + 1", "42P01"),
        ("INSERT INTO kv VALUES (1, 'a', 1, NULL) ON CONFLICT (id) DO UPDATE SET v = 1, v = 2", "42601"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    db.execute("CREATE TABLE id_t (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, u TEXT UNIQUE, v INT)", &[]).unwrap();
    db.execute("INSERT INTO id_t (u, v) VALUES ('a', 1)", &[]).unwrap();
    assert_eq!(code(&db, "INSERT INTO id_t (u, v) VALUES ('a', 2) ON CONFLICT (u) DO UPDATE SET id = 99"), "428C9");
    check(&db, &[
        ("INSERT INTO id_t (u, v) VALUES ('a', 2) ON CONFLICT (u) DO UPDATE SET v = EXCLUDED.v RETURNING id, u, v", "1|a|2"),
    ]);

    // 8. DEFAULT VALUES z ON CONFLICT
    db.execute("CREATE TABLE def_t (id INT PRIMARY KEY DEFAULT 1, v INT DEFAULT 10)", &[]).unwrap();
    assert_eq!(db.execute("INSERT INTO def_t DEFAULT VALUES ON CONFLICT DO NOTHING", &[]).unwrap(), 1);
    assert_eq!(db.execute("INSERT INTO def_t DEFAULT VALUES ON CONFLICT DO NOTHING", &[]).unwrap(), 0);
    check(&db, &[
        ("INSERT INTO def_t DEFAULT VALUES ON CONFLICT (id) DO UPDATE SET v = def_t.v + EXCLUDED.v RETURNING id, v", "1|20"),
    ]);

    // 9. Widok z kolumną obliczaną, WHERE i WITH CHECK OPTION
    for sql in [
        "CREATE TABLE vt (id INT PRIMARY KEY, v INT)",
        "INSERT INTO vt VALUES (1, 10), (2, -5)",
        "CREATE VIEW vv AS SELECT id, v, v * 2 AS v2 FROM vt WHERE v > 0 WITH CHECK OPTION",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    check(&db, &[
        ("INSERT INTO vv (id, v) VALUES (1, 15) ON CONFLICT (id) DO UPDATE SET v = vv.v2 + EXCLUDED.v RETURNING id, v, v2", "1|35|70"),
        // wiersz id=2 jest poza WHERE widoku (v = -5), więc DO UPDATE przez widok go nie zmienia
        ("INSERT INTO vv (id, v) VALUES (2, 10) ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v RETURNING id, v", ""),
    ]);
    assert_eq!(code(&db, "INSERT INTO vv (id, v) VALUES (1, -1) ON CONFLICT (id) DO UPDATE SET v = -3"), "44000");
    check(&db, &[("SELECT id, v FROM vt ORDER BY id", "1|35; 2|-5")]);

    // 10. Klucze obce (ON UPDATE CASCADE i naruszenie FK w DO UPDATE)
    for sql in [
        "CREATE TABLE parent (id INT PRIMARY KEY, code INT UNIQUE)",
        "CREATE TABLE child (id INT PRIMARY KEY, pcode INT REFERENCES parent(code) ON UPDATE CASCADE)",
        "INSERT INTO parent VALUES (1, 100)",
        "INSERT INTO child VALUES (1, 100)",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    assert_eq!(db.execute("INSERT INTO parent VALUES (1, 200) ON CONFLICT (id) DO UPDATE SET code = EXCLUDED.code", &[]).unwrap(), 1);
    check(&db, &[("SELECT id, pcode FROM child", "1|200")]);
    assert_eq!(code(&db, "INSERT INTO child VALUES (1, 999) ON CONFLICT (id) DO UPDATE SET pcode = EXCLUDED.pcode"), "23503");

    db.reopen();
    db.check_integrity().unwrap();
}

/// Losowe operacje INSERT / ON CONFLICT DO NOTHING / ON CONFLICT DO UPDATE porównane z modelem BTreeMap.
#[test]
fn random_on_conflict_matches_model() {
    use std::collections::BTreeMap;
    let mut db = TempDb::new();
    db.execute("CREATE TABLE m (id INT PRIMARY KEY, u INT UNIQUE, v INT NOT NULL)", &[]).unwrap();
    let mut model: BTreeMap<i32, (Option<i32>, i32)> = BTreeMap::new();
    let mut seed = 0x51a7_c0ff_ee01_2345u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    for step in 0..250 {
        let id = (next() % 20) as i32;
        let u = if next() % 5 == 0 { None } else { Some((next() % 25) as i32) };
        let v = (next() % 100) as i32;
        let u_sql = u.map_or_else(|| "NULL".into(), |x| x.to_string());
        match next() % 4 {
            0 => {
                // ON CONFLICT DO NOTHING (dowolny konflikt)
                let sql = format!("INSERT INTO m VALUES ({id}, {u_sql}, {v}) ON CONFLICT DO NOTHING");
                let got = db.execute(&sql, &[]).unwrap();
                let clash = model.contains_key(&id) || u.is_some_and(|uv| model.values().any(|(mu, _)| *mu == Some(uv)));
                let want = if clash { 0 } else { model.insert(id, (u, v)); 1 };
                assert_eq!(got, want, "step {step}: {sql}");
            }
            1 => {
                // ON CONFLICT (id) DO UPDATE SET v = m.v + EXCLUDED.v WHERE EXCLUDED.v >= 25
                let sql = format!(
                    "INSERT INTO m VALUES ({id}, {u_sql}, {v}) ON CONFLICT (id) DO UPDATE SET v = m.v + EXCLUDED.v WHERE EXCLUDED.v >= 25"
                );
                let res = db.execute(&sql, &[]);
                if let Some((_, cur_v)) = model.get_mut(&id) {
                    let want = if v >= 25 { *cur_v += v; 1 } else { 0 };
                    assert_eq!(res.unwrap(), want, "step {step}: {sql}");
                } else if u.is_some_and(|uv| model.values().any(|(mu, _)| *mu == Some(uv))) {
                    assert_eq!(res.unwrap_err().sqlstate(), "23505", "step {step}: {sql}");
                } else {
                    model.insert(id, (u, v));
                    assert_eq!(res.unwrap(), 1, "step {step}: {sql}");
                }
            }
            2 => {
                // ON CONFLICT (u) DO UPDATE SET v = EXCLUDED.v
                let sql = format!("INSERT INTO m VALUES ({id}, {u_sql}, {v}) ON CONFLICT (u) DO UPDATE SET v = EXCLUDED.v");
                let res = db.execute(&sql, &[]);
                let u_hit = u.and_then(|uv| model.iter().find(|(_, (mu, _))| *mu == Some(uv)).map(|(&k, _)| k));
                if let Some(hit_id) = u_hit {
                    model.get_mut(&hit_id).unwrap().1 = v;
                    assert_eq!(res.unwrap(), 1, "step {step}: {sql}");
                } else if let std::collections::btree_map::Entry::Vacant(e) = model.entry(id) {
                    e.insert((u, v));
                    assert_eq!(res.unwrap(), 1, "step {step}: {sql}");
                } else {
                    assert_eq!(res.unwrap_err().sqlstate(), "23505", "step {step}: {sql}");
                }
            }
            _ => {
                // ON CONFLICT (id) DO UPDATE ze zmianą kolumny u (może wywołać 23505 na u)
                let sql = format!("INSERT INTO m VALUES ({id}, {u_sql}, {v}) ON CONFLICT (id) DO UPDATE SET u = EXCLUDED.u, v = EXCLUDED.v");
                let res = db.execute(&sql, &[]);
                let u_other = u.is_some_and(|uv| model.iter().any(|(&k, (mu, _))| k != id && *mu == Some(uv)));
                if u_other {
                    assert_eq!(res.unwrap_err().sqlstate(), "23505", "step {step}: {sql}");
                } else {
                    model.insert(id, (u, v));
                    assert_eq!(res.unwrap(), 1, "step {step}: {sql}");
                }
            }
        }
        if step % 60 == 59 {
            db.reopen();
            db.check_integrity().unwrap();
        }
    }
    let expected: String = model
        .iter()
        .map(|(id, (u, v))| format!("{id}|{}|{v}", u.map_or_else(|| "NULL".into(), |x| x.to_string())))
        .collect::<Vec<_>>()
        .join("; ");
    assert_eq!(show(&db, "SELECT id, u, v FROM m ORDER BY id"), expected);
    db.reopen();
    db.check_integrity().unwrap();
}

/// `MERGE` (PostgreSQL 17+): WHEN MATCHED, WHEN NOT MATCHED [BY TARGET], WHEN NOT MATCHED BY SOURCE,
/// DO NOTHING, RETURNING + merge_action(), 21000, aliasy, podzapytania/VALUES w USING, widoki i klucze obce.
#[test]
fn merge_like_postgres() {
    let mut db = TempDb::new();
    for sql in [
        "CREATE TABLE inv (id INT PRIMARY KEY, name TEXT NOT NULL, qty INT NOT NULL DEFAULT 0, tags INT[])",
        "CREATE TABLE feed (id INT, name TEXT, delta INT, op TEXT)",
        "INSERT INTO inv VALUES (1, 'apple', 10, ARRAY[1, 2]), (2, 'banana', 20, ARRAY[3, 4]), (3, 'cherry', 30, ARRAY[5])",
        "INSERT INTO feed VALUES (1, 'apple', 5, 'add'), (2, 'banana', -20, 'del'), (4, 'date', 40, 'add'), (5, 'skip', 0, 'ignore')",
    ] {
        db.execute(sql, &[]).unwrap();
    }

    // 1. Pełna synchronizacja: MATCHED (DELETE / UPDATE / DO NOTHING), NOT MATCHED BY TARGET (DO NOTHING / INSERT),
    //    NOT MATCHED BY SOURCE (UPDATE), RETURNING z merge_action()
    check(&db, &[
        (
            "MERGE INTO inv AS t \
             USING feed AS s ON t.id = s.id \
             WHEN MATCHED AND s.op = 'del' THEN DELETE \
             WHEN MATCHED AND s.op = 'add' THEN UPDATE SET qty = t.qty + s.delta, tags[2] = s.delta \
             WHEN NOT MATCHED AND s.op = 'ignore' THEN DO NOTHING \
             WHEN NOT MATCHED BY TARGET THEN INSERT (id, name, qty) VALUES (s.id, s.name, s.delta) \
             WHEN NOT MATCHED BY SOURCE THEN UPDATE SET qty = 0 \
             RETURNING merge_action(), t.id, t.name, t.qty, t.tags, s.op",
            "UPDATE|1|apple|15|{1,5}|add; DELETE|2|banana|20|{3,4}|del; INSERT|4|date|40|NULL|add; UPDATE|3|cherry|0|{5}|NULL",
        ),
        ("SELECT id, name, qty FROM inv ORDER BY id", "1|apple|15; 3|cherry|0; 4|date|40"),
    ]);

    // 2. USING (VALUES ...) AS s(...) oraz WHEN NOT MATCHED BY SOURCE THEN DELETE + brak kolizji dla DO NOTHING
    check(&db, &[
        (
            "MERGE INTO inv t \
             USING (VALUES (1, 100), (6, 60)) AS s(id, q) ON t.id = s.id \
             WHEN MATCHED THEN UPDATE SET qty = s.q \
             WHEN NOT MATCHED THEN INSERT (id, name, qty) VALUES (s.id, 'new', s.q) \
             WHEN NOT MATCHED BY SOURCE AND t.qty = 0 THEN DELETE \
             RETURNING merge_action(), t.id, t.qty",
            "UPDATE|1|100; INSERT|6|60; DELETE|3|0",
        ),
        ("SELECT id, name, qty FROM inv ORDER BY id", "1|apple|100; 4|date|40; 6|new|60"),
    ]);

    // 3. Niejednoznaczny ON bez równości (pętla bez hash-indeksu) + self-merge (ta sama tabela z aliasem)
    assert_eq!(
        db.execute(
            "MERGE INTO inv t USING inv s ON t.id = s.id AND s.qty >= 60 \
             WHEN MATCHED THEN UPDATE SET qty = t.qty + 1",
            &[],
        )
        .unwrap(),
        2
    );
    check(&db, &[("SELECT id, qty FROM inv ORDER BY id", "1|101; 4|40; 6|61")]);

    // 4. Wielokrotne dopasowanie tego samego wiersza celu w jednym MERGE:
    //    - jeśli jedna akcja to DO NOTHING, druga nadal może zmodyfikować
    assert_eq!(
        db.execute(
            "MERGE INTO inv t USING (VALUES (1, 'skip'), (1, 'go')) AS s(id, op) ON t.id = s.id \
             WHEN MATCHED AND s.op = 'skip' THEN DO NOTHING \
             WHEN MATCHED AND s.op = 'go' THEN UPDATE SET qty = 200",
            &[],
        )
        .unwrap(),
        1
    );
    check(&db, &[("SELECT qty FROM inv WHERE id = 1", "200")]);
    //    - dwie modyfikacje tego samego wiersza celu → 21000 i wycofanie całej komendy
    assert_eq!(
        code(
            &db,
            "MERGE INTO inv t USING (VALUES (1, 1), (1, 2)) AS s(id, d) ON t.id = s.id \
             WHEN MATCHED THEN UPDATE SET qty = t.qty + s.d"
        ),
        "21000"
    );
    assert_eq!(
        code(
            &db,
            "MERGE INTO inv t USING (VALUES (1, 1), (1, 2)) AS s(id, d) ON t.id = s.id \
             WHEN MATCHED THEN DELETE"
        ),
        "21000"
    );
    check(&db, &[("SELECT qty FROM inv WHERE id = 1", "200")]);

    // 5. DEFAULT VALUES w WHEN NOT MATCHED THEN INSERT + IDENTITY GENERATED ALWAYS
    db.execute("CREATE TABLE mid (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, v INT DEFAULT 7)", &[]).unwrap();
    check(&db, &[
        (
            "MERGE INTO mid t USING (VALUES (1), (2)) AS s(x) ON t.id = s.x \
             WHEN NOT MATCHED THEN INSERT DEFAULT VALUES \
             RETURNING merge_action(), t.id, t.v",
            "INSERT|1|7; INSERT|2|7",
        ),
    ]);
    assert_eq!(
        code(&db, "MERGE INTO mid t USING (VALUES (9)) AS s(x) ON t.id = s.x WHEN NOT MATCHED THEN INSERT (id, v) VALUES (9, 1)"),
        "428C9"
    );
    check(&db, &[
        (
            "MERGE INTO mid t USING (VALUES (9)) AS s(x) ON t.id = s.x \
             WHEN NOT MATCHED THEN INSERT (id, v) OVERRIDING SYSTEM VALUE VALUES (s.x, 99) \
             RETURNING merge_action(), t.id, t.v",
            "INSERT|9|99",
        ),
    ]);

    // 6. Błędy składni, widoczności i merge_action() poza MERGE ... RETURNING
    for (sql, want) in [
        ("SELECT merge_action()", "42601"),
        ("INSERT INTO inv VALUES (99, 'x', 1, NULL) RETURNING merge_action()", "42601"),
        ("MERGE INTO inv t USING feed s ON t.id = s.id", "42601"),
        ("MERGE INTO inv t USING feed s ON t.id = s.id WHEN MATCHED THEN INSERT VALUES (1, 'a', 1, NULL)", "42601"),
        ("MERGE INTO inv t USING feed s ON t.id = s.id WHEN NOT MATCHED THEN DELETE", "42601"),
        ("MERGE INTO inv t USING feed s ON t.id = s.id WHEN NOT MATCHED BY TARGET AND t.qty > 0 THEN DO NOTHING", "42P01"),
        ("MERGE INTO inv t USING feed s ON t.id = s.id WHEN NOT MATCHED BY SOURCE AND s.delta > 0 THEN DO NOTHING", "42P01"),
        ("MERGE INTO inv USING inv ON inv.id = inv.id WHEN MATCHED THEN DO NOTHING", "42712"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }

    // 7. Widok z kolumną obliczaną, WHERE i WITH CHECK OPTION
    for sql in [
        "CREATE TABLE mvt (id INT PRIMARY KEY, v INT)",
        "INSERT INTO mvt VALUES (1, 10), (2, -5)",
        "CREATE VIEW mvv AS SELECT id, v, v * 10 AS v10 FROM mvt WHERE v > 0 WITH CHECK OPTION",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    check(&db, &[
        (
            "MERGE INTO mvv t USING (VALUES (1, 20), (3, 30)) AS s(id, v) ON t.id = s.id \
             WHEN MATCHED THEN UPDATE SET v = t.v10 + s.v \
             WHEN NOT MATCHED THEN INSERT (id, v) VALUES (s.id, s.v) \
             RETURNING merge_action(), t.id, t.v, t.v10",
            "UPDATE|1|120|1200; INSERT|3|30|300",
        ),
    ]);
    assert_eq!(
        code(&db, "MERGE INTO mvv t USING (VALUES (1, -9)) AS s(id, v) ON t.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v"),
        "44000"
    );
    check(&db, &[("SELECT id, v FROM mvt ORDER BY id", "1|120; 2|-5; 3|30")]);

    // 8. Klucze obce (ON DELETE CASCADE i ON UPDATE CASCADE)
    for sql in [
        "CREATE TABLE mp (id INT PRIMARY KEY, code INT UNIQUE)",
        "CREATE TABLE mc (id INT PRIMARY KEY, pcode INT REFERENCES mp(code) ON UPDATE CASCADE ON DELETE CASCADE)",
        "INSERT INTO mp VALUES (1, 10), (2, 20)",
        "INSERT INTO mc VALUES (1, 10), (2, 20)",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    assert_eq!(
        db.execute(
            "MERGE INTO mp t USING (VALUES (1, 11)) AS s(id, code) ON t.id = s.id \
             WHEN MATCHED THEN UPDATE SET code = s.code \
             WHEN NOT MATCHED BY SOURCE THEN DELETE",
            &[],
        )
        .unwrap(),
        2
    );
    check(&db, &[("SELECT id, pcode FROM mc ORDER BY id", "1|11")]);

    db.reopen();
    db.check_integrity().unwrap();
}

/// Losowe operacje MERGE (MATCHED UPDATE/DELETE/DO NOTHING, NOT MATCHED INSERT, NOT MATCHED BY SOURCE DELETE/UPDATE)
/// porównane z modelem BTreeMap.
#[test]
fn random_merge_matches_model() {
    use std::collections::BTreeMap;
    let mut db = TempDb::new();
    db.execute("CREATE TABLE mt (id INT PRIMARY KEY, v INT NOT NULL)", &[]).unwrap();
    let mut model: BTreeMap<i32, i32> = BTreeMap::new();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    for step in 0..120 {
        // budujemy losową paczkę 1..6 unikalnych kluczy źródłowych
        let n = (next() % 6 + 1) as usize;
        let mut batch: Vec<(i32, i32, i32)> = Vec::new();
        while batch.len() < n {
            let id = (next() % 20) as i32;
            if batch.iter().any(|&(k, _, _)| k == id) {
                continue;
            }
            let v = (next() % 100) as i32;
            let op = (next() % 3) as i32; // 0 = update, 1 = delete, 2 = do nothing
            batch.push((id, v, op));
        }
        let values_sql: String = batch.iter().map(|(id, v, op)| format!("({id}, {v}, {op})")).collect::<Vec<_>>().join(", ");
        let prune = next() % 3 == 0;
        let sql = if prune {
            format!(
                "MERGE INTO mt t USING (VALUES {values_sql}) AS s(id, v, op) ON t.id = s.id \
                 WHEN MATCHED AND s.op = 1 THEN DELETE \
                 WHEN MATCHED AND s.op = 0 THEN UPDATE SET v = t.v + s.v \
                 WHEN MATCHED THEN DO NOTHING \
                 WHEN NOT MATCHED AND s.op <> 1 THEN INSERT (id, v) VALUES (s.id, s.v) \
                 WHEN NOT MATCHED BY SOURCE AND t.v >= 150 THEN DELETE \
                 WHEN NOT MATCHED BY SOURCE THEN UPDATE SET v = t.v + 1"
            )
        } else {
            format!(
                "MERGE INTO mt t USING (VALUES {values_sql}) AS s(id, v, op) ON t.id = s.id \
                 WHEN MATCHED AND s.op = 1 THEN DELETE \
                 WHEN MATCHED AND s.op = 0 THEN UPDATE SET v = s.v \
                 WHEN MATCHED THEN DO NOTHING \
                 WHEN NOT MATCHED AND s.op <> 1 THEN INSERT (id, v) VALUES (s.id, s.v)"
            )
        };
        let got = db.execute(&sql, &[]).unwrap();

        // model referencyjny
        let mut want = 0u64;
        let mut matched_ids = std::collections::HashSet::new();
        for &(id, v, op) in &batch {
            if let Some(cur) = model.get(&id).copied() {
                matched_ids.insert(id);
                if op == 1 {
                    model.remove(&id);
                    want += 1;
                } else if op == 0 {
                    model.insert(id, if prune { cur + v } else { v });
                    want += 1;
                }
            } else if op != 1 {
                model.insert(id, v);
                matched_ids.insert(id); // nowo wstawiony nie wpada do NOT MATCHED BY SOURCE
                want += 1;
            }
        }
        if prune {
            let unmatched: Vec<i32> = model.keys().copied().filter(|k| !matched_ids.contains(k)).collect();
            for id in unmatched {
                let cur = model[&id];
                if cur >= 150 {
                    model.remove(&id);
                } else {
                    model.insert(id, cur + 1);
                }
                want += 1;
            }
        }
        assert_eq!(got, want, "step {step}: {sql}");
        if step % 30 == 29 {
            db.reopen();
            db.check_integrity().unwrap();
        }
    }
    let expected: String = model.iter().map(|(id, v)| format!("{id}|{v}")).collect::<Vec<_>>().join("; ");
    assert_eq!(show(&db, "SELECT id, v FROM mt ORDER BY id"), expected);
    db.reopen();
    db.check_integrity().unwrap();
}

/// `WITH` ze zmianą danych (18c): CTE modyfikujące z izolacją snapshotu jak w PostgreSQL.
#[test]
fn with_data_modifying() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v TEXT)",
        "INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'c')",
    ]);
    // DELETE ... RETURNING jako CTE; główne zapytanie czyta wiersze CTE
    check(&db, &[
        ("WITH d AS (DELETE FROM t WHERE id = 2 RETURNING *) SELECT id, v FROM d", "2|b"),
        // izolacja: główne zapytanie czyta stan sprzed DELETE (wiersz 2 wciąż widoczny)
        ("WITH d AS (DELETE FROM t WHERE id = 1 RETURNING *) SELECT id, v FROM t ORDER BY id", "1|a; 3|c"),
    ]);
    // po instrukcji zapisy CTE są zastosowane (wiersze 1 i 2 usunięte)
    check(&db, &[("SELECT id, v FROM t ORDER BY id", "3|c")]);
    db.reopen();
    check(&db, &[("SELECT id, v FROM t ORDER BY id", "3|c")]);

    // UPDATE ... RETURNING jako CTE
    db.execute("INSERT INTO t VALUES (1, 'a'), (2, 'b')", &[]).unwrap();
    check(&db, &[
        ("WITH u AS (UPDATE t SET v = 'x' WHERE id = 1 RETURNING *) SELECT id, v FROM u", "1|x"),
        ("WITH u AS (UPDATE t SET v = 'y' WHERE id = 2 RETURNING *) SELECT id, v FROM t ORDER BY id", "1|x; 2|b; 3|c"),
    ]);
    check(&db, &[("SELECT id, v FROM t ORDER BY id", "1|x; 2|y; 3|c")]);

    // INSERT ... RETURNING jako CTE; izolacja odczytu celu
    check(&db, &[
        ("WITH i AS (INSERT INTO t VALUES (4, 'd') RETURNING *) SELECT id, v FROM i", "4|d"),
        ("WITH i AS (INSERT INTO t VALUES (5, 'e') RETURNING *) SELECT count(*) FROM t", "4"),
    ]);
    check(&db, &[("SELECT count(*) FROM t", "5")]);

    // wiele CTE modyfikujących; każde czyta stan sprzed instrukcji
    check(&db, &[
        ("WITH d AS (DELETE FROM t WHERE id = 3 RETURNING *), u AS (UPDATE t SET v = 'z' WHERE id = 1 RETURNING *) SELECT (SELECT count(*) FROM d) + (SELECT count(*) FROM u)", "2"),
    ]);
    check(&db, &[("SELECT id, v FROM t ORDER BY id", "1|z; 2|y; 4|d; 5|e")]);

    // CTE bez RETURNING wykonuje się, ale nie można go referencjonować
    let e = db.query("WITH d AS (DELETE FROM t WHERE id = 4) SELECT * FROM d", &[]).expect_err("CTE without RETURNING cannot be referenced");
    assert_eq!(e.sqlstate(), "0A000");
    // główne zapytanie widzi stan sprzed DELETE (izolacja), ale zapis CTE jest zastosowany
    check(&db, &[("WITH d AS (DELETE FROM t WHERE id = 4) SELECT count(*) FROM t", "4")]);
    check(&db, &[("SELECT count(*) FROM t", "3")]);

    // CTE modyfikujący wykonuje się nawet, gdy główne zapytanie go nie czyta
    check(&db, &[("WITH d AS (DELETE FROM t WHERE id = 5 RETURNING *) SELECT 1", "1")]);
    check(&db, &[("SELECT count(*) FROM t", "2")]);

    // kolejność: CTE czytany w FROM i w podzapytaniu
    check(&db, &[
        ("WITH d AS (DELETE FROM t WHERE id = 2 RETURNING *) SELECT d.id, d.v FROM d ORDER BY d.id", "2|y"),
    ]);

    // sekwencje w CTE modyfikującym (nextval jest w pamięci, snapshot stron go nie cofa)
    db.execute("CREATE TABLE sq (id INT PRIMARY KEY, n BIGINT)", &[]).unwrap();
    db.execute("CREATE SEQUENCE s START 10", &[]).unwrap();
    check(&db, &[
        ("WITH i AS (INSERT INTO sq VALUES (1, nextval('s')) RETURNING *) SELECT n FROM i", "10"),
        ("WITH i AS (INSERT INTO sq VALUES (2, nextval('s')) RETURNING *) SELECT n FROM i", "11"),
    ]);
    check(&db, &[("SELECT n FROM sq ORDER BY id", "10; 11")]);

    // CTE niemodyfikujący czytający CTE modyfikujący
    db.execute("INSERT INTO t VALUES (9, 'z')", &[]).unwrap();
    check(&db, &[
        ("WITH d AS (DELETE FROM t WHERE id = 9 RETURNING *), c AS (SELECT id FROM d) SELECT count(*) FROM c", "1"),
    ]);
    db.check_integrity().unwrap();
}

/// `NATURAL JOIN` (0.6.0): wspólne kolumny obu stron, scalone jak w `USING`.
#[test]
fn natural_join() {
    let db = TempDb::with(&[
        "CREATE TABLE t1 (id INT, name TEXT, x INT)",
        "INSERT INTO t1 VALUES (1, 'a', 10), (2, 'b', 20)",
        "CREATE TABLE t2 (id INT, name TEXT, y INT)",
        "INSERT INTO t2 VALUES (1, 'a', 100), (2, 'x', 200)",
        "CREATE TABLE t3 (a INT, b INT)",
        "INSERT INTO t3 VALUES (5, 6)",
    ]);
    check(&db, &[
        // wspólne kolumny id, name; wynik: id, name, x, y (wspólne najpierw)
        ("SELECT * FROM t1 NATURAL JOIN t2 ORDER BY id, name", "1|a|10|100"),
        ("SELECT * FROM t1 NATURAL INNER JOIN t2 ORDER BY id, name", "1|a|10|100"),
        ("SELECT * FROM t1 NATURAL LEFT JOIN t2 ORDER BY id, name", "1|a|10|100; 2|b|20|NULL"),
        ("SELECT * FROM t1 NATURAL LEFT OUTER JOIN t2 ORDER BY id, name", "1|a|10|100; 2|b|20|NULL"),
        ("SELECT * FROM t1 NATURAL RIGHT JOIN t2 ORDER BY id, name", "1|a|10|100; 2|x|NULL|200"),
        ("SELECT * FROM t1 NATURAL FULL JOIN t2 ORDER BY id, name", "1|a|10|100; 2|b|20|NULL; 2|x|NULL|200"),
        // wspólna kolumna bez kwalifikatora
        ("SELECT id, name FROM t1 NATURAL JOIN t2 ORDER BY id", "1|a"),
        // brak wspólnych kolumn = iloczyn kartezjański
        ("SELECT count(*) FROM t1 NATURAL JOIN t3", "2"),
        ("SELECT * FROM t1 NATURAL JOIN t3 ORDER BY id", "1|a|10|5|6; 2|b|20|5|6"),
        // podzapytanie po prawej
        ("SELECT * FROM t1 NATURAL JOIN (SELECT id, name, y FROM t2) s ORDER BY id, name", "1|a|10|100"),
        // VALUES z aliasami kolumn (jak sondy CI)
        ("SELECT count(*) FROM (VALUES (1,'a'),(2,'b')) a(id,name) NATURAL JOIN (VALUES (1,'a'),(2,'x')) b(id,name)", "1"),
        ("SELECT count(*) FROM (VALUES (1,'a'),(2,'b')) a(id,name) NATURAL LEFT JOIN (VALUES (1,'a'),(2,'x')) b(id,name)", "2"),
    ]);
    // NATURAL nie pozwala na ON ani USING
    for (sql, want) in [
        ("SELECT * FROM t1 NATURAL JOIN t2 ON t1.id = t2.id", "42601"),
        ("SELECT * FROM t1 NATURAL JOIN t2 USING (id)", "42601"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    // wspólna kolumna dwuznaczna po jednej stronie (id z t1 i t2) → błąd jak w USING
    db.execute("CREATE TABLE t4 (id INT)", &[]).unwrap();
    db.execute("INSERT INTO t4 VALUES (1)", &[]).unwrap();
    assert_eq!(code(&db, "SELECT * FROM (t1 JOIN t2 ON t1.x = t2.y) NATURAL JOIN t4"), "42702");
    db.check_integrity().unwrap();
}

/// Ramki okien `RANGE` i `GROUPS` (0.6.0), obok istniejących `ROWS`.
#[test]
fn window_frames_range_groups() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, x INT)",
        "INSERT INTO t VALUES (1,1),(2,2),(3,2),(4,3),(5,5)",
    ]);
    check(&db, &[
        // ROWS: przesunięcia liczą wiersze
        ("SELECT sum(x) OVER (ORDER BY x ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM t ORDER BY id", "3; 5; 7; 10; 8"),
        // RANGE: przesunięcia liczą wartości (grupy równe wchodzą całe)
        ("SELECT sum(x) OVER (ORDER BY x RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM t ORDER BY id", "5; 8; 8; 7; 5"),
        // GROUPS: przesunięcia liczą grupy równe
        ("SELECT sum(x) OVER (ORDER BY x GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM t ORDER BY id", "5; 8; 8; 12; 8"),
        ("SELECT sum(x) OVER (ORDER BY x GROUPS BETWEEN CURRENT ROW AND 1 FOLLOWING) FROM t ORDER BY id", "5; 7; 7; 8; 5"),
        ("SELECT sum(x) OVER (ORDER BY x GROUPS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t ORDER BY id", "1; 5; 5; 7; 8"),
        // domyślna ramka z ORDER BY = RANGE UNBOUNDED PRECEDING .. CURRENT ROW
        ("SELECT sum(x) OVER (ORDER BY x) FROM t ORDER BY id", "1; 5; 5; 8; 13"),
        ("SELECT sum(x) OVER (ORDER BY x RANGE UNBOUNDED PRECEDING) FROM t ORDER BY id", "1; 5; 5; 8; 13"),
        ("SELECT sum(x) OVER (ORDER BY x GROUPS UNBOUNDED PRECEDING) FROM t ORDER BY id", "1; 5; 5; 8; 13"),
        // RANGE/GROUPS bez ORDER BY: cała partycja jedną grupą
        ("SELECT sum(x) OVER (GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM t ORDER BY id", "13; 13; 13; 13; 13"),
        // first_value/last_value na ramce GROUPS
        ("SELECT first_value(x) OVER (ORDER BY x GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM t ORDER BY id", "1; 1; 1; 2; 3"),
        ("SELECT last_value(x) OVER (ORDER BY x GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM t ORDER BY id", "2; 3; 3; 5; 5"),
        // RANGE malejąco
        ("SELECT sum(x) OVER (ORDER BY x DESC RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM t ORDER BY id", "5; 8; 8; 7; 5"),
        // GROUPS malejąco
        ("SELECT sum(x) OVER (ORDER BY x DESC GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM t ORDER BY id", "5; 8; 8; 12; 8"),
    ]);
    // błędy ramek
    for (sql, want) in [
        // RANGE z offsetem wymaga dokładnie jednej kolumny ORDER BY
        ("SELECT sum(x) OVER (ORDER BY x, id RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t", "42P20"),
        ("SELECT sum(x) OVER (RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t", "42P20"),
        // ujemne przesunięcie
        ("SELECT sum(x) OVER (ORDER BY x RANGE BETWEEN -1 PRECEDING AND CURRENT ROW) FROM t", "22013"),
        ("SELECT sum(x) OVER (ORDER BY x GROUPS BETWEEN -1 PRECEDING AND CURRENT ROW) FROM t", "22013"),
        // niedozwolone kombinacje brzegów
        ("SELECT sum(x) OVER (ORDER BY x GROUPS BETWEEN CURRENT ROW AND 1 PRECEDING) FROM t", "42P20"),
        ("SELECT sum(x) OVER (ORDER BY x RANGE BETWEEN UNBOUNDED FOLLOWING AND CURRENT ROW) FROM t", "42P20"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    db.check_integrity().unwrap();
}

/// Ramki `RANGE` z przesunięciem interwałowym/data oraz wartościami NULL (0.6.0).
#[test]
fn window_frames_range_datetime_null() {
    let db = TempDb::with(&[
        "CREATE TABLE ts (id INT PRIMARY KEY, t TIMESTAMP)",
        "INSERT INTO ts VALUES (1,'2026-01-01'),(2,'2026-01-02'),(3,'2026-01-02'),(4,'2026-01-04'),(5,'2026-01-08')",
        "CREATE TABLE d (id INT PRIMARY KEY, dt DATE)",
        "INSERT INTO d VALUES (1,'2026-01-01'),(2,'2026-01-02'),(3,'2026-01-04')",
        "CREATE TABLE n (id INT PRIMARY KEY, x INT)",
        "INSERT INTO n VALUES (1,NULL),(2,NULL),(3,1),(4,2)",
    ]);
    check(&db, &[
        ("SELECT sum(id) OVER (ORDER BY t RANGE BETWEEN '1 day' PRECEDING AND '1 day' FOLLOWING) FROM ts ORDER BY id", "6; 6; 6; 4; 5"),
        ("SELECT sum(id) OVER (ORDER BY dt RANGE BETWEEN '1 day' PRECEDING AND '1 day' FOLLOWING) FROM d ORDER BY id", "3; 3; 3"),
        // NULL: GROUPS traktuje NULL-e jako grupę równych
        ("SELECT sum(x) OVER (ORDER BY x GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM n ORDER BY id", "2; 2; 3; 3"),
        // NULL z przesunięciem RANGE zostaje w grupie NULL
        ("SELECT sum(x) OVER (ORDER BY x RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM n ORDER BY id", "NULL; NULL; 3; 3"),
        ("SELECT count(*) OVER (ORDER BY x RANGE BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) FROM n ORDER BY id", "4; 4; 4; 4"),
    ]);
    db.check_integrity().unwrap();
}

/// Granice `RANGE` liczone jak funkcje `in_range` w PostgreSQL: każdy rodzaj typu, nieskończoności, NaN, krańce zakresu.
#[test]
fn window_range_offsets_of_every_type() {
    let db = TempDb::with(&[]);
    for (frame, values, want) in [
        ("1 PRECEDING AND 1 FOLLOWING", "(1::float8), (2), (1e300), ('NaN'), ('Infinity'), ('-Infinity')", "1; 2; 2; 1; 1; 1"),
        ("0.5 PRECEDING AND CURRENT ROW", "(1::real), (1.5), (2.25)", "1; 2; 1"),
        ("'Infinity' PRECEDING AND 'Infinity' FOLLOWING", "(1::real), (2), ('NaN'), ('Infinity'), ('-Infinity')", "4; 4; 4; 4; 1"),
        ("'Infinity' FOLLOWING AND 'Infinity' FOLLOWING", "(1::float8), ('NaN'), ('Infinity'), ('-Infinity')", "3; 1; 1; 1"),
        ("1.5 PRECEDING AND CURRENT ROW", "(1.5), (2), (3), (3.5)", "1; 2; 3; 3"),
        ("1 PRECEDING AND 1 FOLLOWING", "(2147483647), (2147483646), (-2147483648)", "1; 2; 2"),
        ("1 FOLLOWING AND 9223372036854775807 FOLLOWING", "(9223372036854775807), (0), (-9223372036854775808)", "0; 1; 0"),
        ("'1 month' PRECEDING AND CURRENT ROW", "(date '2024-03-31'), ('2024-02-29'), ('2024-02-28')", "1; 2; 2"),
        ("'1 hour' PRECEDING AND '1 hour' FOLLOWING", "(time '00:30'), ('00:40'), ('23:30'), ('23:45')", "2; 2; 2; 2"),
        ("'1 mon 1 hour' PRECEDING AND CURRENT ROW", "(time '00:30'), ('02:00')", "1; 1"),
        ("'1 day' PRECEDING AND CURRENT ROW", "(interval '1 day'), ('48:00'), ('1 mon')", "1; 2; 1"),
    ] {
        check(&db, &[(&format!("SELECT count(*) OVER (ORDER BY x RANGE BETWEEN {frame}) FROM (VALUES {values}) v(x) ORDER BY x"), want)]);
    }
    for (frame, values, want) in [
        ("1 PRECEDING", "(date '2024-01-01')", "0A000"),
        ("1.5 PRECEDING", "(1)", "0A000"),
        ("1.5::float8 PRECEDING", "(1.5)", "0A000"),
        ("1 PRECEDING", "('a')", "0A000"),
        ("'NaN' PRECEDING", "(1::float8)", "22013"),
        ("'-1 day' PRECEDING", "(date '2024-01-01')", "22013"),
        ("'-1 second' PRECEDING", "(time '10:00')", "22013"),
        ("NULL PRECEDING", "(1)", "22004"),
    ] {
        assert_eq!(code(&db, &format!("SELECT count(*) OVER (ORDER BY x RANGE {frame}) FROM (VALUES {values}) v(x)")), want, "{frame} {values}");
    }
}

/// Zmiana danych w WITH widzi wcześniejsze zapytania z tej samej listy (zwykłe i zmieniające dane), ale nie późniejsze.
#[test]
fn data_modifying_ctes_read_earlier_ctes() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id int PRIMARY KEY, a int)",
        "CREATE TABLE arch (id int, a int)",
        "CREATE TABLE tag (name text UNIQUE)",
        "CREATE VIEW v AS SELECT * FROM t WHERE id IN (SELECT id FROM arch) OR id > 2",
        "INSERT INTO t SELECT g, g * 10 FROM generate_series(1, 5) g",
    ]);
    let upsert = |names: &str| format!(
        "WITH src(n) AS (VALUES {names}), ins AS (INSERT INTO tag SELECT n FROM src ON CONFLICT DO NOTHING RETURNING name) \
         SELECT name FROM ins UNION ALL SELECT name FROM tag WHERE name IN (SELECT n FROM src)"
    );
    check(&db, &[
        ("WITH moved AS (DELETE FROM t WHERE id <= 2 RETURNING *), i AS (INSERT INTO arch SELECT * FROM moved RETURNING id) \
          SELECT count(*) FROM i", "2"),
        ("SELECT id, a FROM arch ORDER BY id", "1|10; 2|20"),
        (&upsert("('x'), ('y')"), "x; y"),
        (&upsert("('y'), ('z')"), "z; y"),
        ("WITH k AS (SELECT 3 id), u AS (UPDATE t SET a = 0 FROM k WHERE t.id = k.id RETURNING t.id), \
          d AS (DELETE FROM t USING u WHERE t.id = u.id + 1 RETURNING t.*) SELECT u.id, d.id, d.a FROM u, d", "3|4|40"),
        ("WITH k AS (SELECT max(id) m FROM t), u AS (UPDATE t SET a = (SELECT m FROM k) WHERE id = (SELECT m FROM k) RETURNING *) \
          SELECT * FROM u", "5|5"),
        // zapytanie widoku czyta swoją tabelę `arch`, a nie WITH o tej samej nazwie
        ("WITH arch AS (SELECT 1000 id), d AS (UPDATE v SET a = 7 RETURNING id, a) SELECT * FROM d", "3|7; 5|7"),
    ]);
    let sql = "WITH a AS (INSERT INTO arch SELECT * FROM b RETURNING *), b AS (SELECT 1, 2) SELECT * FROM a";
    assert_eq!(db.query(sql, &[]).err().map(|e| e.sqlstate()), Some("42P01"));
}

/// Kilka zmian danych w jednym WITH: wiersz zmienia tylko pierwsza (jak w PostgreSQL), a klucze obce są sprawdzane na końcu.
#[test]
fn several_changes_in_one_with_touch_a_row_once() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id int PRIMARY KEY, a int, b text)",
        "CREATE INDEX t_a ON t (a)",
        "CREATE TABLE log (a int)",
        "CREATE TABLE p (id int PRIMARY KEY)",
        "CREATE TABLE c (id int PRIMARY KEY, pid int REFERENCES p)",
        "CREATE TABLE r (id int PRIMARY KEY, pid int REFERENCES p ON DELETE RESTRICT)",
        "INSERT INTO t SELECT g, g * 10, 'x' FROM generate_series(1, 6) g",
        "INSERT INTO p VALUES (1), (2), (3)",
        "INSERT INTO c VALUES (1, 1)",
        "INSERT INTO r VALUES (1, 2)",
    ]);
    let two = |first: &str, second: &str| {
        let sql = format!("WITH x AS ({first} RETURNING *), y AS ({second} RETURNING *) SELECT (SELECT count(*) FROM x), (SELECT count(*) FROM y)");
        let result = db.query(&sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>());
        db.check_integrity().unwrap();
        result.map_or_else(|e| e.sqlstate().to_string(), |rows| format!("{}|{}", rows[0][0], rows[0][1]))
    };
    // druga zmiana nie czyta indeksowanej kolumny: dawniej cofała wartość w wierszu, a indeks zostawał przy nowej
    assert_eq!(two("UPDATE t SET a = 99 WHERE id = 1", "UPDATE t SET b = 'y' WHERE id = 1"), "1|0");
    assert_eq!(two("UPDATE t SET a = 98 WHERE id = 2", "DELETE FROM t WHERE id IN (2, 3)"), "1|1");
    assert_eq!(two("DELETE FROM t WHERE id = 4", "UPDATE t SET a = a + 1 FROM p WHERE t.id = 4"), "1|0");
    assert_eq!(two("UPDATE t SET id = 50 WHERE id = 5", "DELETE FROM t USING p WHERE t.id IN (5, 50)"), "1|0");
    assert_eq!(two("DELETE FROM t WHERE id = 6", "INSERT INTO t VALUES (6, 1, 'new')"), "1|1");
    check(&db, &[("SELECT * FROM t ORDER BY id", "1|99|x; 2|98|x; 6|1|new; 50|50|x"), ("SELECT id FROM t WHERE a = 99", "1")]);
    // wiersz wstawiony przed chwilą też jest konfliktem
    assert_eq!(two("INSERT INTO t VALUES (7, 1, 'a')", "INSERT INTO t VALUES (7, 2, 'b') ON CONFLICT DO NOTHING"), "1|0");
    assert_eq!(two("INSERT INTO t VALUES (8, 1, 'a')", "INSERT INTO t VALUES (8, 2, 'b') ON CONFLICT (id) DO UPDATE SET a = 3"), "21000");
    assert_eq!(two("INSERT INTO t VALUES (8, 1, 'a')", "INSERT INTO t VALUES (8, 2, 'b')"), "23505");
    // tabela bez klucza głównego: oba INSERT-y numerują wiersze dalej
    assert_eq!(two("INSERT INTO log VALUES (1), (2)", "INSERT INTO log VALUES (3)"), "2|1");
    check(&db, &[("SELECT a FROM log ORDER BY a", "1; 2; 3")]);
    // klucze obce: kolejność zmian nie ma znaczenia
    assert_eq!(two("DELETE FROM p WHERE id = 1", "DELETE FROM c"), "1|1");
    assert_eq!(two("DELETE FROM p WHERE id = 2", "DELETE FROM r"), "1|1");
    assert_eq!(two("INSERT INTO c VALUES (5, 5)", "INSERT INTO p VALUES (5)"), "1|1");
    assert_eq!(two("DELETE FROM p WHERE id = 3", "INSERT INTO c VALUES (6, 3)"), "23503");
    db.query("WITH x AS (DELETE FROM log), y AS (INSERT INTO log VALUES (9)) SELECT 1", &[]).unwrap().for_each(drop);
    check(&db, &[("SELECT a FROM log", "9")]);
}

/// `WITH ... INSERT | UPDATE | DELETE | MERGE` jako główna instrukcja i MERGE na liście WITH.
#[test]
fn with_before_a_data_change() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id int PRIMARY KEY, a int)",
        "CREATE INDEX t_a ON t (a)",
        "CREATE TABLE arch (id int PRIMARY KEY, a int)",
        "CREATE SEQUENCE s",
        "INSERT INTO t SELECT g, g * 10 FROM generate_series(1, 9) g",
    ]);
    let count = |sql: &str| {
        let n = db.execute(sql, &[]);
        db.check_integrity().unwrap();
        n.map_or_else(|e| e.sqlstate().to_string(), |n| n.to_string())
    };
    assert_eq!(count("WITH old AS (DELETE FROM t WHERE id <= 2 RETURNING *) INSERT INTO arch SELECT * FROM old"), "2");
    assert_eq!(count("WITH k(n) AS (VALUES (3), (4)) UPDATE t SET a = n FROM k WHERE id = n"), "2");
    assert_eq!(count("WITH k AS (SELECT max(id) m FROM t) DELETE FROM t WHERE id = (SELECT m FROM k)"), "1");
    assert_eq!(count("WITH x(id, a) AS (VALUES (2, 5), (3, 6)) MERGE INTO arch USING x ON arch.id = x.id WHEN MATCHED THEN UPDATE SET a = x.a \
        WHEN NOT MATCHED THEN INSERT VALUES (x.id, x.a)"), "2");
    check(&db, &[
        ("SELECT * FROM arch ORDER BY id", "1|10; 2|5; 3|6"),
        ("SELECT * FROM t ORDER BY id", "3|3; 4|4; 5|50; 6|60; 7|70; 8|80"),
        ("WITH RECURSIVE r(n) AS (SELECT 20 UNION ALL SELECT n + 1 FROM r WHERE n < 22) INSERT INTO t SELECT n, nextval('s') FROM r RETURNING *", "20|1; 21|2; 22|3"),
        ("SELECT nextval('s')", "4"),
        ("WITH RECURSIVE r(n) AS (SELECT 20 UNION ALL SELECT n + 1 FROM r WHERE n < 22), d AS (DELETE FROM t WHERE id IN (SELECT n FROM r) RETURNING id) \
          SELECT id FROM d ORDER BY id", "20; 21; 22"),
        // główna instrukcja czyta stan sprzed zmian z listy
        ("WITH d AS (DELETE FROM t WHERE id = 3 RETURNING id) UPDATE arch SET a = (SELECT count(*) FROM t) FROM d WHERE arch.id = d.id RETURNING arch.*", "3|6"),
        // WITH na zmianę tej samej tabeli; nazwa z WITH nie zasłania celu
        ("WITH t AS (SELECT 4 AS id) UPDATE t SET a = 44 WHERE id = (SELECT id FROM t) RETURNING *", "4|44"),
        // MERGE na liście
        ("WITH m AS (MERGE INTO t USING (VALUES (5), (30)) v(n) ON id = n WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN INSERT VALUES (n, 1) RETURNING merge_action() what, id) \
          INSERT INTO arch SELECT id, length(what) FROM m RETURNING *", "5|6; 30|6"),
        ("SELECT * FROM t ORDER BY id", "4|44; 6|60; 7|70; 8|80; 30|1"),
    ]);
    // wiersz zmienia tylko jedna część; to, czego główna instrukcja nie czyta, wykonuje się po niej (jak w PostgreSQL)
    assert_eq!(count("WITH x AS (UPDATE t SET a = 1 WHERE id = 6) UPDATE t SET a = 2 WHERE id = 6"), "1");
    assert_eq!(count("WITH x AS (UPDATE t SET a = 1 WHERE id = 7 RETURNING id) UPDATE t SET a = 2 WHERE id IN (SELECT id FROM x)"), "0");
    check(&db, &[("SELECT * FROM t WHERE id IN (6, 7) ORDER BY id", "6|2; 7|1")]);
    assert_eq!(count("WITH x AS (DELETE FROM t WHERE id = 6) INSERT INTO t VALUES (6, 0)"), "23505");
    assert_eq!(count("WITH x AS (DELETE FROM t WHERE id = 6 RETURNING id), y AS (SELECT id FROM x) INSERT INTO t SELECT id, 0 FROM y"), "1");
    for sql in [
        "WITH x AS (UPDATE t SET a = 1 WHERE id = 6 RETURNING *) MERGE INTO t USING x ON t.id = x.id WHEN MATCHED THEN DELETE",
        "WITH x AS (UPDATE t SET a = 1 WHERE id = 6 RETURNING *) MERGE INTO t USING x ON t.id = 0 WHEN NOT MATCHED BY SOURCE THEN UPDATE SET a = 0",
        "WITH x AS (MERGE INTO t USING arch ON t.id = arch.id + 5 WHEN MATCHED THEN UPDATE SET a = 0 RETURNING t.id) INSERT INTO t SELECT id, 1 FROM x ON CONFLICT (id) DO UPDATE SET a = 9",
    ] {
        assert_eq!(count(sql), "21000", "{sql}");
    }
    // MERGE pozwala ominąć wiersz zmieniony wcześniej
    assert_eq!(count("WITH x AS (UPDATE t SET a = 1 WHERE id = 6 RETURNING *) MERGE INTO t USING x ON t.id = x.id WHEN MATCHED THEN DO NOTHING"), "0");
    for (sql, want) in [
        ("WITH RECURSIVE x AS (DELETE FROM t WHERE id IN (SELECT id FROM x) RETURNING id) INSERT INTO arch SELECT id, 1 FROM x", "42P19"),
        ("WITH x AS (DELETE FROM t) INSERT INTO arch SELECT * FROM x", "0A000"),
        ("WITH x AS (SELECT 1), x AS (SELECT 2) DELETE FROM t", "42712"),
        ("WITH x AS (SELECT nope FROM t) DELETE FROM t", "42703"),
        ("CREATE VIEW w AS WITH x AS (SELECT 1) DELETE FROM t", "0A000"),
        ("WITH x AS (SELECT 1) TRUNCATE t", "42601"),
        ("WITH x AS (SELECT 1) INSERT INTO nowhere SELECT * FROM x", "42P01"),
    ] {
        assert_eq!(count(sql), want, "{sql}");
    }
    let info = db.describe("WITH x AS (SELECT 1) DELETE FROM t RETURNING *").unwrap();
    assert!(info.returns_rows && info.writes);
    assert!(!db.describe("WITH x AS (DELETE FROM t RETURNING *) INSERT INTO arch SELECT * FROM x").unwrap().returns_rows);
    assert_eq!(db.read().query("WITH x AS (SELECT 1) DELETE FROM t", &[]).err().unwrap().sqlstate(), "25006");
}

/// Podzapytania liczone już w trakcie zapisów (`ON CONFLICT DO UPDATE`, MERGE, warunek widoku) widzą stan sprzed instrukcji.
#[test]
fn late_subqueries_see_the_state_before_the_statement() {
    let db = TempDb::with(&[
        "CREATE TABLE t (id int PRIMARY KEY, v int)",
        "CREATE TABLE u (id int)",
        "CREATE VIEW empty AS SELECT id FROM u WHERE (SELECT count(*) FROM u) < 2 WITH CHECK OPTION",
        "INSERT INTO t VALUES (1, 0), (2, 0)",
    ]);
    check(&db, &[
        ("INSERT INTO t VALUES (10, 0), (1, 5) ON CONFLICT (id) DO UPDATE SET v = (SELECT count(*) FROM t) RETURNING *", "10|0; 1|2"),
        ("WITH c AS (SELECT count(*) n FROM t) INSERT INTO t VALUES (11, 0), (1, 5) ON CONFLICT (id) DO UPDATE SET v = (SELECT n FROM c) RETURNING *", "11|0; 1|3"),
        ("MERGE INTO t USING (VALUES (1), (2), (20)) s(id) ON t.id = s.id WHEN MATCHED THEN UPDATE SET v = (SELECT sum(x.v) FROM t x WHERE x.id <= t.id) + 100 \
          WHEN NOT MATCHED THEN INSERT VALUES (s.id, (SELECT count(*) FROM t)) RETURNING t.*", "1|103; 2|103; 20|4"),
        ("INSERT INTO empty VALUES (1), (2), (3) RETURNING id", "1; 2; 3"),
    ]);
    db.execute("DELETE FROM u WHERE id > 1", &[]).unwrap();
    check(&db, &[("UPDATE empty SET id = id + 1 RETURNING id", "2")]);
    db.check_integrity().unwrap();
}

/// Kolejność kolumn `*`: w `NATURAL JOIN` jak pokazuje je lewa strona, w `MERGE ... RETURNING` najpierw źródło.
#[test]
fn star_order_of_natural_join_and_merge() {
    let db = TempDb::with(&[
        "CREATE TABLE l (a int, b int)",
        "CREATE TABLE r (b int, c int)",
        "INSERT INTO l VALUES (1, 2), (3, 4)",
        "INSERT INTO r VALUES (2, 5)",
    ]);
    check(&db, &[
        ("SELECT * FROM l x NATURAL LEFT JOIN r NATURAL JOIN l z ORDER BY b", "2|1|5; 4|3|NULL"),
        ("MERGE INTO l USING r ON l.b = r.b WHEN MATCHED THEN UPDATE SET a = 8 RETURNING *", "2|5|8|2"),
        ("MERGE INTO l USING r ON l.b = r.b WHEN MATCHED THEN UPDATE SET a = 9 RETURNING l.*, merge_action()", "9|2|UPDATE"),
    ]);
    assert_eq!(code(&db, "MERGE INTO l USING r ON l.b = r.b WHEN MATCHED THEN DO NOTHING WHEN MATCHED THEN DELETE"), "42601");
    check(&db, &[("MERGE INTO l USING r ON l.b = r.b WHEN MATCHED AND c > 9 THEN DELETE WHEN MATCHED THEN UPDATE SET a = 0 RETURNING l.a", "0")]);
}

/// `ORDER BY ... LIMIT` nad JOIN-em: kolejność z indeksu pierwszej tabeli zamiast sortowania całości.
#[test]
fn join_takes_order_from_an_index() {
    let db = Db::memory().unwrap();
    for sql in [
        "CREATE TABLE cat (id INT PRIMARY KEY, title TEXT NOT NULL)",
        "CREATE TABLE item (id INT PRIMARY KEY, cat_id INT NOT NULL, price INT, v vector(2))",
        "CREATE INDEX item_cat ON item (cat_id, id)",
        "CREATE INDEX item_price ON item (price)",
        "INSERT INTO cat SELECT g, 'c' || g FROM generate_series(0, 49) g",
        "INSERT INTO item SELECT g, g * 7 % 50, CASE WHEN g % 10 = 0 THEN NULL ELSE g * 7919 % 1000 END, ('[' || g || ',1]')::vector FROM generate_series(1, 20000) g",
        "CREATE INDEX item_v ON item USING hnsw (v vector_l2_ops)",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    let text = |sql: &str| -> Vec<String> {
        db.query(sql, &[]).unwrap().map(|r| r.unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|")).collect()
    };
    // (FROM i WHERE, ORDER BY, czy bez sortowania)
    let cases = [
        ("item i JOIN cat c ON c.id = i.cat_id WHERE i.cat_id = 5", "i.id", true),
        ("item i JOIN cat c ON c.id = i.cat_id WHERE i.cat_id = 5", "i.id DESC", true),
        ("item i LEFT JOIN cat c ON c.id = i.cat_id AND c.id > 10", "i.id DESC", true),
        // mała tabela na początku byłaby tańsza bez LIMIT-u
        ("cat c JOIN item i ON c.id = i.cat_id", "i.id DESC", true),
        ("item i JOIN cat c ON c.id = i.cat_id", "i.price DESC NULLS LAST, i.id DESC", false),
        ("item i JOIN cat c ON c.id = i.cat_id", "i.price DESC, i.id DESC", true),
        ("item i JOIN cat c ON c.id = i.cat_id JOIN cat d ON d.id = c.id", "i.price, i.id", true),
        ("(item i LEFT JOIN cat c ON c.id = i.cat_id) LEFT JOIN cat d ON d.id = i.price", "i.id", true),
        // kolumna innej tabeli, także za całym kluczem głównym
        ("item i JOIN cat c ON c.id < i.cat_id AND c.id > 45", "i.id, c.id DESC", false),
        // wiersze bez pary z prawej strony idą na końcu
        ("cat c FULL JOIN item i ON c.id = i.price", "i.id, c.id", false),
        ("item i JOIN cat c ON c.id = i.cat_id", "i.v <-> '[3,1]', i.id", false),
        ("item i JOIN cat c ON c.id = i.cat_id", "i.v <-> '[3,1]'", false),
    ];
    for (from, order, streamed) in cases {
        let select = if order.contains("c.id") { "i.id, c.id" } else { "i.id" };
        let sql = format!("SELECT {select} FROM {from} ORDER BY {order} LIMIT 20 OFFSET 3");
        let plan = text(&format!("EXPLAIN {sql}")).join("\n");
        assert_eq!(!plan.contains("Sort"), streamed, "{sql}\n{plan}");
        // okno liczy na wszystkich wierszach, więc kolejność z indeksu go nie dotyczy
        let all = text(&format!("SELECT {select} FROM (SELECT i.id AS i, row_number() OVER (ORDER BY {order}) AS n{} FROM {from}) q WHERE n BETWEEN 4 AND 23 ORDER BY n"
            , if select == "i.id" { "" } else { ", c.id AS c" }).replace("SELECT i.id, c.id FROM (", "SELECT i, c FROM (").replace("SELECT i.id FROM (", "SELECT i FROM ("));
        assert_eq!(text(&sql), all, "{sql}\n{plan}");
    }
    // FULL i RIGHT JOIN: wiersze bez pary mają NULL w pierwszej tabeli i przy DESC idą na początek
    for kind in ["FULL", "RIGHT"] {
        let sql = format!("SELECT c.id FROM cat c {kind} JOIN item i ON c.id = i.price ORDER BY c.id DESC LIMIT 2");
        assert_eq!(text(&sql), ["NULL", "NULL"], "{sql}");
    }
    // warunek, którego prawie nic nie spełnia, po drugiej stronie: sortowanie garstki wierszy jest tańsze niż cały indeks
    let sql = "SELECT i.id FROM item i JOIN cat c ON c.id = i.cat_id WHERE c.id = 7 ORDER BY i.price, i.id LIMIT 20";
    assert!(text(&format!("EXPLAIN {sql}"))[1].contains("Sort"), "{:?}", text(&format!("EXPLAIN {sql}")));
    assert_eq!(text(sql).len(), 20);
    // LIMIT z zapytania zewnętrznego nie ma wartości w EXPLAIN
    text("EXPLAIN SELECT (SELECT i.id FROM item i JOIN cat c ON c.id = i.cat_id ORDER BY i.id LIMIT 1) FROM cat o");
    let _ = db.query("EXPLAIN SELECT (SELECT i.id FROM item i JOIN cat c ON c.id = i.cat_id ORDER BY i.id LIMIT o.id) FROM cat o", &[]).map(|r| r.count());
    db.check_integrity().unwrap();
}

/// Krótka droga bez szukania kolejności JOIN-ów (mały LIMIT, kolejność z indeksu, dołączanie po całym kluczu): te same wiersze
/// co po sortowaniu całości, także bez pary, z dodatkowymi warunkami i przy różnych sortowaniach klucza.
#[test]
fn short_ordered_joins_match_full_sort() {
    let db = Db::memory().unwrap();
    for sql in [
        "CREATE TABLE cat (id INT PRIMARY KEY, title TEXT NOT NULL, grp INT)",
        "CREATE TABLE grp (id INT PRIMARY KEY, name TEXT)",
        "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
        "CREATE TABLE named (name TEXT COLLATE ci PRIMARY KEY, n INT)",
        "CREATE TABLE item (id INT PRIMARY KEY, shop INT NOT NULL, cat_id INT, price INT, name TEXT)",
        "CREATE INDEX item_shop ON item (shop, id)",
        // co trzecia kategoria nie istnieje, część nie ma grupy
        "INSERT INTO cat SELECT g, 'kategoria ' || g, nullif(g % 5, 0) FROM generate_series(1, 60) g WHERE g % 3 <> 0",
        "INSERT INTO grp SELECT g, 'grupa ' || g FROM generate_series(1, 3) g",
        "INSERT INTO named VALUES ('A', 1), ('b', 2)",
        "INSERT INTO item SELECT g, g % 10, nullif(g * 7 % 61, 0), g * 7919 % 1000, CASE g % 4 WHEN 0 THEN 'a' WHEN 1 THEN 'B' WHEN 2 THEN 'b' END FROM generate_series(1, 5000) g",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    let text = |sql: &str| -> Vec<String> {
        db.query(sql, &[]).unwrap().map(|r| r.unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|")).collect()
    };
    let item_cat = "item i JOIN cat c ON c.id = i.cat_id";
    for (select, from) in [
        ("i.id, i.name, c.title", item_cat.to_string()),
        ("i.id, i.name, c.title", "item i LEFT JOIN cat c ON c.id = i.cat_id".into()),
        ("i.id, i.name, c.title", "item i LEFT JOIN cat c ON c.id = i.cat_id AND c.id > i.price % 40".into()),
        ("i.id, i.name, c.title", format!("{item_cat} AND c.id > i.price % 40")),
        ("i.id, i.name, c.title, g.name", format!("{item_cat} JOIN grp g ON g.id = c.grp")),
        ("i.id, i.name, c.title, g.name", format!("{item_cat} LEFT JOIN grp g ON g.id = c.grp")),
        ("i.id, i.name, n.n", "item i JOIN named n ON n.name = i.name".into()),
        ("i.id, i.name, n.n", "item i JOIN named n ON n.name = i.name COLLATE \"C\"".into()),
        // kilka par na wiersz: lewy wiersz wolno przenieść dopiero przy ostatniej
        ("i.id, i.name, o.id", "item i JOIN item o ON o.shop = i.shop AND o.id < 40".into()),
        ("i.id, i.name, o.id", "item i LEFT JOIN item o ON o.shop = i.price AND o.id < i.id AND o.id < 60".into()),
    ] {
        let rest = if select.ends_with("o.id") { ", o.id" } else { "" };
        for filter in ["i.shop = 3", "i.shop = 3 AND i.price > 900", "i.shop = 99", "i.shop IN (2, 3)", "i.id > 4950"] {
            let all = text(&format!("SELECT {select} FROM {from} WHERE {filter} ORDER BY i.id + 0{rest}"));
            for (limit, offset) in [(1, 0), (20, 0), (20, 7), (100, 0), (101, 0)] {
                let sql = format!("SELECT {select} FROM {from} WHERE {filter} ORDER BY i.id{rest} LIMIT {limit} OFFSET {offset}");
                let expected: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
                assert_eq!(text(&sql), expected, "{sql}");
            }
        }
    }
    // warunek na dołączanej tabeli: kolejność nadal jest liczona, więc garstka wierszy idzie od kategorii
    let plan = text("EXPLAIN SELECT i.id FROM item i JOIN item o ON o.id = i.cat_id WHERE o.price = 1 AND o.id = 7 ORDER BY i.id LIMIT 20").join("\n");
    assert!(plan.contains("Sort"), "{plan}");
}

/// Zapytanie czyta z wiersza tylko potrzebne kolumny: pozostałe, dowolnego typu, muszą być poprawnie przeskoczone.
#[test]
fn unused_columns_are_skipped() {
    let db = Db::memory().unwrap();
    let columns = [
        ("k", "char(4)", "'ab'"),
        ("a", "int", "-7"),
        ("b", "text", "'zażółć'"),
        ("c", "varchar(5)", "NULL"),
        ("d", "numeric", "12.340"),
        ("e", "jsonb", "'{\"a\": [1, 2]}'"),
        ("f", "json", "'[1, 2]'"),
        ("g", "bytea", "'\\x00ff'"),
        ("h", "boolean", "true"),
        ("i", "real", "0.1"),
        ("j", "double precision", "1e100"),
        ("l", "interval", "'1 mon 2 days 03:00:00'"),
        ("m", "timestamptz", "'2026-12-17 10:00:00+00'"),
        ("n", "uuid", "'00000000-0000-0000-0000-000000000001'"),
        ("o", "int[]", "'{1,NULL,3}'"),
        ("p", "text[]", "'{a,\"b c\"}'"),
        ("q", "vector(2)", "'[1,2]'"),
        ("r", "sparsevec(3)", "'{1:2}/3'"),
        ("s", "bit(5)", "'10101'"),
        ("t", "tsvector", "'a:1 b:2A'"),
        ("u", "tsquery", "'a & b'"),
        ("v", "jsonpath", "'$.a'"),
        ("w", "date", "'2026-12-17'"),
    ];
    let list = |f: &dyn Fn(&(&str, &str, &str)) -> String| columns.iter().map(f).collect::<Vec<_>>().join(", ");
    db.execute(&format!("CREATE TABLE t ({}, PRIMARY KEY (k, a))", list(&|c| format!("{} {}", c.0, c.1))), &[]).unwrap();
    db.execute(&format!("INSERT INTO t VALUES ({})", list(&|c| c.2.into())), &[]).unwrap();
    db.execute("ALTER TABLE t ADD COLUMN late text", &[]).unwrap(); // w pliku tego wiersza jej nie ma
    let row = db.query("SELECT * FROM t", &[]).unwrap().next().unwrap().unwrap();
    let all: Vec<String> = row.values().iter().map(|v| format!("{v:?}")).collect();
    let names: Vec<&str> = columns.iter().map(|c| c.0).chain(["late"]).collect();
    for (i, a) in names.iter().enumerate() {
        for (j, b) in names.iter().enumerate() {
            for sql in [format!("SELECT {a}, {b} FROM t"), format!("SELECT x.{a}, y.{b} FROM t x JOIN t y ON x.a = y.a")] {
                let row = db.query(&sql, &[]).unwrap().next().unwrap().unwrap();
                assert_eq!([format!("{:?}", row[0]), format!("{:?}", row[1])], [all[i].clone(), all[j].clone()], "{sql}");
            }
        }
    }
    // klucz GROUP BY z losowością jest liczony raz na wiersz
    db.execute("CREATE SEQUENCE s", &[]).unwrap();
    db.query("SELECT nextval('s') n, count(*) FROM t GROUP BY 1", &[]).unwrap().for_each(|r| assert_eq!(r.unwrap()[0].as_i64(), Some(1)));
    assert_eq!(db.query("SELECT nextval('s')", &[]).unwrap().next().unwrap().unwrap()[0].as_i64(), Some(2));
}

/// Wiele wierszy z tym samym kluczem: planer zna liczbę wierszy na klucz, a JOIN pamięta znalezione wiersze.
#[test]
fn join_with_repeated_keys() {
    let db = Db::memory().unwrap();
    for sql in [
        "CREATE TABLE cat (id INT PRIMARY KEY, title TEXT)",
        "CREATE TABLE item (id INT PRIMARY KEY, cat_id INT, price INT)",
        "CREATE INDEX item_cat ON item (cat_id, id)",
        "INSERT INTO cat SELECT g, repeat('x', g) FROM generate_series(1, 100) g",
        // 25 000 wierszy: klucze powtarzają się, mają też NULL i wartości bez kategorii (101)
        "INSERT INTO item SELECT g, nullif(g % 102, 0), g % 1000 FROM generate_series(1, 25500) g",
        // klucze prawie bez powtórzeń i wiersze ponad limit pamięci
        "CREATE TABLE big (id INT PRIMARY KEY, body TEXT)",
        "INSERT INTO big SELECT g, repeat(chr(97 + g % 26), 40000) FROM generate_series(1, 600) g",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    let text = |sql: &str| -> Vec<String> {
        db.query(sql, &[]).unwrap().map(|r| r.unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|")).collect()
    };
    let plan = text("EXPLAIN SELECT c.id, sum(i.price) FROM cat c JOIN item i ON c.id = i.cat_id GROUP BY c.id").join("\n");
    assert!(plan.contains("Seq Scan on item") && plan.contains("cat_pkey"), "{plan}");
    // mało kategorii: indeks na produktach nadal wygrywa
    let plan = text("EXPLAIN SELECT i.price FROM item i JOIN cat c ON c.id = i.cat_id WHERE c.id = 5").join("\n");
    assert!(plan.contains("item_cat"), "{plan}");

    assert_eq!(text("SELECT count(*), count(c.id), sum(length(c.title)) FROM item i LEFT JOIN cat c ON c.id = i.cat_id"), ["25500|25000|1262500"]);
    assert_eq!(text("SELECT count(*), sum(length(c.title)) FROM item i JOIN cat c ON c.id = i.cat_id AND c.id > i.price % 50"), {
        let n: Vec<i64> = (1..=25500).filter_map(|g| Some(g % 102).filter(|&c| (1..=100).contains(&c) && c > g % 1000 % 50)).collect();
        [format!("{}|{}", n.len(), n.iter().sum::<i64>())]
    });
    // kilka wierszy na klucz
    assert_eq!(text("SELECT count(*), count(DISTINCT b.id) FROM item a JOIN item b ON b.cat_id = a.price WHERE a.id <= 2000"), [{
        let per = |c: i64| (1..=25500).filter(|g| g % 102 == c).count() as i64;
        let n: i64 = (1..=2000).map(|g| g % 1000).filter(|&p| (1..=101).contains(&p)).map(per).sum();
        format!("{n}|25250")
    }]);
    for _ in 0..2 {
        let sql = "SELECT count(*), sum(length(b.body)), count(DISTINCT left(b.body, 1)) FROM item i JOIN big b ON b.id = i.id % 600 + 1";
        assert_eq!(text(sql), ["25500|1020000000|26"]);
    }
    assert_eq!(text("SELECT count(*) FROM item a JOIN item b ON b.id = a.id"), ["25500"]);
    // warunek z losowością liczony dla każdej pary od nowa
    let n: i64 = text("SELECT count(*) FROM item i JOIN (SELECT 1) o ON true JOIN cat c ON c.id = i.cat_id AND random() < 0.5")[0].parse().unwrap();
    assert!((11_000..14_000).contains(&n), "{n}");
}

/// Te same teksty UPDATE i DELETE (plany z pamięci) na dwóch tabelach o tych samych kluczach, porównane z modelem:
/// wiersze zmieniają długość (podziały liści, łańcuchy przepełnienia), a indeksy czytają różne kolumny.
#[test]
fn repeated_changes_match_reference_model() {
    type Rows = std::collections::BTreeMap<i64, (Option<i64>, i64, String)>;
    let db = TempDb::new(); // mały cache: strony transakcji są wypychane do WAL
    for t in ["a", "b"] {
        db.execute(&format!("CREATE TABLE {t} (id BIGINT PRIMARY KEY, cat BIGINT, price BIGINT NOT NULL, body TEXT NOT NULL)"), &[]).unwrap();
    }
    for sql in [
        "CREATE INDEX a_cat ON a (cat)",
        "CREATE INDEX a_include ON a (id) INCLUDE (price)",
        "CREATE INDEX b_len ON b ((length(body)), id)",
        "CREATE INDEX b_cheap ON b (cat DESC) WHERE price < 50",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    let mut rng = Rng(0x7a3d_91c5_0f21_88e7);
    let mut model = [Rows::new(), Rows::new()];
    let mut tx = db.begin().unwrap();
    let mut saved: Option<[Rows; 2]> = None;
    for step in 0..12_000 {
        let i = rng.below(2) as usize;
        let t = ["a", "b"][i];
        let id = rng.below(400) as i64;
        let n = rng.below(100) as i64;
        let cat = (n % 7 != 0).then_some(n % 10);
        let size = [3, 40, 300, 900, 5000][(rng.below(100) as usize).saturating_sub(75) / 5] + rng.below(30) as usize;
        let body: String = (0..size).map(|_| (b'a' + rng.below(26) as u8) as char).collect();
        let rows = &mut model[i];
        let mut run = |sql: &str, p: &[Value]| tx.execute(&sql.replace("{t}", t), p).unwrap();
        let hit = u64::from(rows.contains_key(&id));
        match rng.below(13) {
            12 => {
                let p = [id.into(), n.into()];
                assert_eq!(run("INSERT INTO {t} VALUES ($1, NULL, $2, '') ON CONFLICT (id) DO UPDATE SET price = EXCLUDED.price", &p), 1);
                rows.entry(id).or_insert((None, n, String::new())).1 = n;
            }
            0..=2 => {
                let p = [id.into(), cat.map_or(Value::Null, Value::from), n.into(), body.as_str().into()];
                let changed = run("INSERT INTO {t} VALUES ($1, $2, $3, $4) ON CONFLICT (id) DO NOTHING", &p);
                assert_eq!(changed, 1 - hit);
                rows.entry(id).or_insert((cat, n, body));
            }
            3..=5 => {
                assert_eq!(run("UPDATE {t} SET price = price + $1 WHERE id = $2", &[n.into(), id.into()]), hit);
                rows.entry(id).and_modify(|r| r.1 += n);
            }
            6 => {
                assert_eq!(run("UPDATE {t} SET body = $1 WHERE id = $2", &[body.as_str().into(), id.into()]), hit);
                rows.entry(id).and_modify(|r| r.2 = body);
            }
            7 => {
                // kolumny czytają nawzajem swoje stare wartości
                assert_eq!(run("UPDATE {t} SET cat = price, price = coalesce(cat, 0) WHERE id = $1", &[id.into()]), hit);
                rows.entry(id).and_modify(|r| *r = (Some(r.1), r.0.unwrap_or(0), std::mem::take(&mut r.2)));
            }
            8 => {
                let to = id + 13;
                if !rows.contains_key(&to) {
                    assert_eq!(run("UPDATE {t} SET id = id + $2 WHERE id = $1", &[id.into(), 13i64.into()]), hit);
                    if let Some(r) = rows.remove(&id) {
                        rows.insert(to, r);
                    }
                }
            }
            9 => {
                // kilkanaście sąsiednich wierszy naraz
                let changed = run("UPDATE {t} SET price = $3 WHERE id >= $1 AND id < $2", &[id.into(), (id + 15).into(), n.into()]);
                let near: Vec<i64> = rows.range(id..id + 15).map(|r| *r.0).collect();
                assert_eq!(changed, near.len() as u64);
                near.iter().for_each(|k| rows.get_mut(k).unwrap().1 = n);
            }
            10 => {
                assert_eq!(run("DELETE FROM {t} WHERE id = $1", &[id.into()]), hit);
                rows.remove(&id);
            }
            _ => {
                let near: Vec<i64> = rows.range(id..id + 4).map(|r| *r.0).collect();
                assert_eq!(run("DELETE FROM {t} WHERE id >= $1 AND id < $2", &[id.into(), (id + 4).into()]), near.len() as u64);
                near.iter().for_each(|k| drop(rows.remove(k)));
            }
        }
        match step % 400 {
            100 => {
                tx.savepoint("s").unwrap();
                saved = Some(model.clone());
            }
            150 if rng.below(2) == 0 => {
                tx.rollback_to("s").unwrap();
                model = saved.clone().unwrap();
            }
            399 => {
                tx.commit().unwrap();
                db.check_integrity().unwrap();
                for (t, rows) in ["a", "b"].iter().zip(&model) {
                    let found: Rows = db
                        .query(&format!("SELECT id, cat, price, body FROM {t}"), &[])
                        .unwrap()
                        .map(|r| r.unwrap().into_values())
                        .map(|v| (v[0].as_i64().unwrap(), (v[1].as_i64(), v[2].as_i64().unwrap(), v[3].as_str().unwrap().to_string())))
                        .collect();
                    assert!(found == *rows, "{t}, step {step}");
                }
                tx = db.begin().unwrap();
            }
            _ => {}
        }
    }
}

/// Zapamiętany plan UPDATE i DELETE przestaje obowiązywać, gdy zmieni się schemat, typ parametru albo strefa.
#[test]
fn repeated_changes_follow_the_schema() {
    let db = Db::memory().unwrap();
    let run = |sql: &str| db.execute(sql, &[]).unwrap();
    let add = |by: Value| db.execute("UPDATE t SET price = price + $1 WHERE id = 1", &[by]);
    run("CREATE TABLE t (id INT PRIMARY KEY, price INT, at TIMESTAMPTZ)");
    run("INSERT INTO t VALUES (1, 10, NULL), (2, 20, NULL)");
    assert_eq!(add(1.into()).unwrap(), 1);
    // inne typy parametru
    assert_eq!(add(2i64.into()).unwrap(), 1);
    assert_eq!(add(Value::Double(1.4)).unwrap(), 1);
    assert_eq!(show(&db, "SELECT price FROM t ORDER BY id"), "14; 20");
    assert_eq!(add(Value::Null).unwrap(), 1);
    assert_eq!(show(&db, "SELECT price FROM t ORDER BY id"), "NULL; 20");
    run("UPDATE t SET price = 14 WHERE id = 1");
    // nowy indeks na zmienianej kolumnie, potem CHECK
    run("CREATE INDEX t_price ON t (price)");
    assert_eq!(add(1.into()).unwrap(), 1);
    assert_eq!(show(&db, "SELECT id FROM t WHERE price = 15"), "1");
    db.check_integrity().unwrap();
    run("ALTER TABLE t ADD CONSTRAINT small CHECK (price < 100)");
    assert_eq!(sql_error(add(1000.into())).code, "23514");
    // klucz obcy do zmienianej kolumny
    run("ALTER TABLE t ADD CONSTRAINT t_price_key UNIQUE (price)");
    run("CREATE TABLE child (p INT REFERENCES t (price) ON UPDATE CASCADE)");
    run("INSERT INTO child VALUES (15)");
    assert_eq!(add(1.into()).unwrap(), 1);
    assert_eq!(show(&db, "SELECT p FROM child"), "16");
    run("DROP TABLE child");
    // ta sama nazwa, inna tabela; potem widok
    let delete = |id: i32| db.execute("DELETE FROM t WHERE id = $1", &[id.into()]);
    assert_eq!(delete(2).unwrap(), 1);
    run("DROP TABLE t");
    assert_eq!(sql_error(add(1.into())).code, "42P01");
    run("CREATE TABLE base (price BIGINT, id BIGINT, hidden BOOLEAN)");
    run("INSERT INTO base VALUES (5, 1, false), (6, 1, true), (7, 2, true)");
    run("ALTER TABLE base RENAME TO t");
    assert_eq!(add(1.into()).unwrap(), 2);
    run("ALTER TABLE t RENAME TO base");
    run("CREATE VIEW t AS SELECT id, price FROM base WHERE NOT hidden");
    assert_eq!(add(1.into()).unwrap(), 1);
    assert_eq!(delete(2).unwrap(), 0);
    assert_eq!(show(&db, "SELECT price FROM base ORDER BY price"), "7; 7; 7");

    // numer wersji schematu z wycofanej transakcji dostaje potem inna zmiana
    run("CREATE TABLE w (id INT PRIMARY KEY, a INT, b INT)");
    run("INSERT INTO w VALUES (1, 0, 0)");
    let set = "UPDATE w SET a = 5 WHERE id = 1";
    let mut tx = db.begin().unwrap();
    tx.execute("ALTER TABLE w DROP COLUMN b", &[]).unwrap();
    tx.execute(set, &[]).unwrap();
    tx.rollback();
    run("CREATE INDEX w_a ON w (a)");
    run(set);
    db.check_integrity().unwrap();
    assert_eq!(show(&db, "SELECT * FROM w"), "1|5|0");

    // literał czasu zależy od strefy sesji
    run("CREATE TABLE z (id INT PRIMARY KEY, at TIMESTAMPTZ)");
    run("INSERT INTO z VALUES (1, NULL)");
    let s = db.session();
    let mut seen = Vec::new();
    for zone in ["UTC", "Europe/Warsaw", "UTC"] {
        s.execute(&format!("SET TIME ZONE '{zone}'"), &[]).unwrap();
        s.execute("UPDATE z SET at = '2026-01-01 12:00' WHERE id = 1", &[]).unwrap();
        seen.push(show(&db, "SELECT extract(hour FROM at) FROM z"));
    }
    assert_eq!(seen, ["12", "11", "12"]);

    // wartości liczone przy każdym wykonaniu od nowa
    run("CREATE TABLE d (id INT PRIMARY KEY, n INT DEFAULT 7, u UUID, at TIMESTAMPTZ)");
    run("CREATE SEQUENCE sq");
    run("INSERT INTO d VALUES (1, 0, NULL, NULL)");
    let one = |sql: &str| show(&db, sql);
    for n in 1..=2 {
        run("UPDATE d SET n = nextval('sq') WHERE id = 1");
        assert_eq!(one("SELECT n FROM d"), n.to_string());
    }
    run("UPDATE d SET n = DEFAULT WHERE id = 1");
    assert_eq!(one("SELECT n FROM d"), "7");
    run("ALTER TABLE d ALTER COLUMN at SET DEFAULT now()");
    let mut values = std::collections::HashSet::new();
    for _ in 0..3 {
        run("UPDATE d SET at = DEFAULT WHERE id = 1");
        assert!(values.insert(one("SELECT at FROM d")));
        std::thread::sleep(std::time::Duration::from_millis(2));
        run("UPDATE d SET u = gen_random_uuid(), at = now() WHERE id = 1");
        assert!(values.insert(one("SELECT at FROM d")));
        run("UPDATE d SET u = gen_random_uuid() WHERE id = 1");
        assert!(values.insert(one("SELECT u FROM d")));
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// Często powtarzane zapytania mają kopię z planem osobno dla każdej części wątków; żadna nie może przeżyć zmiany schematu.
/// Zapytań jest więcej, niż mieści jedna część, więc kopie się też wymieniają.
#[test]
fn hot_statements_in_many_threads_follow_the_schema() {
    let db = Db::memory().unwrap();
    let run = |sql: &str| db.execute(sql, &[]).unwrap();
    run("CREATE TABLE t (id INT PRIMARY KEY, a INT, b TEXT)");
    run("INSERT INTO t SELECT g, g * 10, 'b' || g FROM generate_series(1, 50) g");
    let check = |rounds: i32, column: &str| {
        std::thread::scope(|s| {
            for thread in 0..6 {
                let db = &db;
                s.spawn(move || {
                    for i in 0..rounds {
                        let (id, n) = ((i + thread) % 50 + 1, i % 80);
                        let sql = format!("SELECT *, {n} FROM t WHERE id = $1");
                        let row = db.query(&sql, &[id.into()]).unwrap().next().unwrap().unwrap();
                        assert_eq!(row[row.values().len() - 1], Value::Integer(n));
                        assert_eq!(row.get("id"), Some(&Value::Integer(id)));
                        assert_eq!(row.get("a"), Some(&Value::Integer(id * 10)));
                        assert_eq!(row.get(column), Some(&Value::Text(format!("b{id}"))), "{sql}");
                    }
                });
            }
        });
    };
    check(20_000, "b");
    run("ALTER TABLE t RENAME COLUMN b TO c");
    check(1_000, "c");
    run("ALTER TABLE t ADD COLUMN d INT DEFAULT 7");
    check(1_000, "c");
    // ta sama nazwa, inna kolejność kolumn
    run("CREATE TABLE u (c TEXT, a INT, id INT PRIMARY KEY)");
    run("INSERT INTO u SELECT c, a, id FROM t");
    run("DROP TABLE t");
    assert_eq!(sql_error(db.query("SELECT *, 1 FROM t WHERE id = $1", &[1.into()]).map(|_| 0)).code, "42P01");
    run("ALTER TABLE u RENAME TO t");
    check(1_000, "c");
}

/// Same kolumny w rosnącej kolejności są przenoszone z wiersza do wyniku, a nie liczone jak każde inne wyrażenie.
#[test]
fn moved_columns_match_computed_ones() {
    let db = Db::memory().unwrap();
    let names: Vec<String> = (0..9).map(|i| format!("c{i}")).collect();
    db.execute(&format!("CREATE TABLE t (id INT PRIMARY KEY, {} TEXT)", names.join(" TEXT, ")), &[]).unwrap();
    for id in 0..30 {
        let values: Vec<String> = (0..9).map(|i| if (id + i) % 7 == 0 { "NULL".into() } else { format!("'{}'", (id * i) % 11) }).collect();
        db.execute(&format!("INSERT INTO t VALUES ({id}, {})", values.join(", ")), &[]).unwrap();
    }
    let tails = [
        "", " WHERE t.id = 12", " ORDER BY t.id DESC LIMIT 5 OFFSET 3", " ORDER BY t.c3, t.id", " WHERE t.c2 > '3' ORDER BY t.c8 NULLS FIRST, t.id LIMIT 4",
    ];
    for from in ["t", "t JOIN t u ON u.id = t.id + 1", "t LEFT JOIN t u ON u.c1 = t.c2 AND u.id < 9", "(SELECT c5, id, c3, c8, c2, c1 FROM t) t"] {
        for columns in ["id", "c3", "c1, c2", "c1, c8", "c2, c1", "c3, c3", "id, c1, c2, c3, c5, c8", "c8, id"] {
            for tail in tails {
                for distinct in ["", "DISTINCT "] {
                    if !distinct.is_empty() && tail.contains("ORDER") {
                        continue;
                    }
                    let list = |f: &str| columns.split(", ").map(|c| f.replace('?', c)).collect::<Vec<_>>().join(", ");
                    let plain = format!("SELECT {distinct}{} FROM {from}{tail}", list("t.?"));
                    let computed = format!("SELECT {distinct}{} FROM {from}{tail}", list("coalesce(t.?, NULL)"));
                    assert_eq!(show(&db, &plain), show(&db, &computed), "{plain}");
                }
            }
        }
    }
    assert_eq!(show(&db, "SELECT c1, c8 FROM t WHERE id = 3"), "3|2");
}

/// Krotki: klucz złożony tak, jak pyta o niego Hibernate, stronicowanie po dwóch kolumnach i podzapytania.
/// Samą logikę (NULL-e, błędy) porównuje z PostgreSQL `data/postgres/rows.sql`.
#[test]
fn row_comparisons() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (a INT, b TEXT, c INT, PRIMARY KEY (a, b))", &[]).unwrap();
    db.execute("CREATE INDEX t_c ON t (c, a)", &[]).unwrap();
    db.execute("INSERT INTO t SELECT x / 10, 'k' || x % 10, x % 50 FROM generate_series(0, 1999) x", &[]).unwrap();

    let found = |sql: &str, params: &[Value]| -> Vec<String> {
        db.query(sql, params).unwrap().map(|r| r.unwrap()).map(|r| format!("{}/{}", r[0], r[1])).collect()
    };
    let keys = [1.into(), "k2".into(), 150.into(), "k0".into()];
    assert_eq!(found("SELECT a, b FROM t WHERE (a, b) IN (($1, $2))", &keys[..2]), ["1/k2"]);
    assert_eq!(found("SELECT a, b FROM t WHERE (a, b) IN (($1, $2), ($3, $4), (1, 'k2'), (7, NULL))", &keys), ["1/k2", "150/k0"]);
    assert_eq!(found("SELECT a, b FROM t WHERE (a, b) > (3, 'k8') ORDER BY a, b LIMIT 3", &[]), ["3/k9", "4/k0", "4/k1"]);
    assert_eq!(found("SELECT a, b FROM t WHERE (a, b) IN (SELECT a, b FROM t WHERE c = 7 AND a < 12)", &[]), ["0/k7", "5/k7", "10/k7"]);
    assert_eq!(found("SELECT a, b FROM t o WHERE a < 2 AND (b, c) IN (SELECT i.b, i.a + 2 FROM t i WHERE i.a = o.a)", &[]), ["0/k2"]);
    assert_eq!(show(&db, "SELECT count(*) FROM t WHERE (a, b) NOT IN (SELECT a, b FROM t WHERE a > 1)"), "20");
    assert_eq!(show(&db, "SELECT count(*) FROM t WHERE (a, b) NOT IN (SELECT a, NULL::text FROM t WHERE a > 1)"), "20");

    // klucz główny i indeks, nie pełny skan
    for (filter, plan) in [
        ("(a, b) = (1, 'k1')", "t_pkey"),
        ("(a, b) IN ((1, 'k1'), (2, 'k2'))", "t_pkey"),
        ("a = 1 AND b = 'k1' OR a = 2 AND b = 'k2'", "t_pkey"),
        ("(a, b) > (197, 'k3')", "t_pkey"),
        ("(a, b) IN (SELECT c, b FROM t WHERE a = 3)", "t_pkey"),
        ("(c, a) = (1, 5)", "t_c"),
        ("(c, b) IN ((1, 'k1'), (2, 'k2'))", "t_c"),
    ] {
        let explain = show(&db, &format!("EXPLAIN SELECT a FROM t WHERE {filter}"));
        assert!(explain.lines().any(|l| l.contains("Index Scan") && l.contains(plan)), "{filter}: {explain}");
    }
    assert_eq!(db.execute("UPDATE t SET c = -1 WHERE (a, b) IN ((1, 'k1'), (2, 'k2'))", &[]).unwrap(), 2);
    // krotka równa podzapytaniu: najwyżej jeden wiersz, brak wiersza = NULL
    let one = "(SELECT a, b FROM t WHERE c = 7 AND a = 5)";
    assert_eq!(found(&format!("SELECT a, b FROM t WHERE (a, b) = {one}"), &[]), ["5/k7"]);
    assert!(show(&db, &format!("EXPLAIN SELECT a, b FROM t WHERE (a, b) = {one}")).contains("t_pkey"));
    assert_eq!(show(&db, &format!("SELECT count(*) FROM t WHERE (a, b) <> {one}")), "1999");
    assert_eq!(show(&db, &format!("SELECT count(*) FROM t WHERE (a, b) < {one}")), "57");
    assert_eq!(show(&db, "SELECT count(*) FROM t WHERE (a, b) = (SELECT a, b FROM t WHERE a = -1)"), "0");
    assert_eq!(show(&db, "SELECT ((1, 2) = (SELECT 1, 2 WHERE false)) IS NULL"), "true");
    assert_eq!(show(&db, "SELECT (1, 'x') = (SELECT 1, 'x')"), "true");
    // zależna od wiersza zewnętrznego
    assert_eq!(found("SELECT x.a, x.b FROM t x WHERE (x.a, x.b) = (SELECT max(a), 'k3' FROM t y WHERE y.c = x.c)", &[]).len(), 5);
    assert_eq!(db.execute("DELETE FROM t WHERE (a, b) IN (SELECT a, b FROM t WHERE c = -1)", &[]).unwrap(), 2);
    db.check_integrity().unwrap();

    for (sql, expected) in [
        ("SELECT (1, 2)", "ok"),
        ("SELECT a FROM t GROUP BY (a, b)", "ok"),
        ("SELECT (1, 2) = (SELECT 1)", "42601"),
        ("SELECT (1, 2) = (SELECT 1, 2, 3)", "42601"),
        ("SELECT (SELECT 1, 2) = (1, 2)", "42601"),
        ("SELECT (1, 2) + (SELECT 1, 2)", "42804"),
        ("SELECT (1, 2) = (SELECT a, c FROM t)", "21000"),
        ("SELECT b FROM t WHERE (a, b) = (SELECT a, b FROM t)", "21000"),
        ("SELECT x.b FROM t x WHERE (x.c, x.a) = (SELECT c, a FROM t y WHERE y.c = x.c)", "21000"),
        ("SELECT (1, 2) = (1, 2, 3)", "42601"),
        ("SELECT (1, 2) IN (SELECT 1)", "42601"),
        ("SELECT (1, 2) = 1", "42883"),
        ("SELECT (1, 2", "42601"),
    ] {
        assert_eq!(code(&db, sql), expected, "{sql}");
    }
    // długa krotka w `<` zagnieżdża warunki, więc ma limit; w `=` i krótsza działa
    let long = |n: usize| (0..n).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
    assert_eq!(show(&db, &format!("SELECT ({0}) <= ({0})", long(40))), "true");
    assert_eq!(code(&db, &format!("SELECT ({0}) < ({0})", long(500))), "54001");
}

#[test]
fn synchronous_commit_is_a_session_setting() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[]).unwrap();
    let s = db.session();
    let shown = |s: &jadeite::Session| s.query("SHOW synchronous_commit", &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    assert_eq!(shown(&s), "on");
    for (value, want) in [("off", "off"), ("TRUE", "on"), ("local", "local"), ("0", "off"), ("remote_apply", "remote_apply")] {
        s.execute(&format!("SET synchronous_commit TO {value}"), &[]).unwrap();
        assert_eq!(shown(&s), want, "{value}");
    }
    let e = sql_error(s.execute("SET synchronous_commit = sometimes", &[]));
    assert_eq!((e.code, e.message.as_str()), ("22023", "invalid value for parameter \"synchronous_commit\": \"sometimes\""));
    assert_eq!(e.hint.as_deref(), Some("Available values: local, remote_write, remote_apply, on, off."));
    assert_eq!(shown(&s), "remote_apply");
    s.execute("RESET synchronous_commit", &[]).unwrap();
    assert_eq!(shown(&s), "on");

    // SET LOCAL: do końca transakcji, commit od razu widoczny dla innych
    let mut tx = s.begin().unwrap();
    tx.execute("SET LOCAL synchronous_commit TO OFF", &[]).unwrap();
    assert_eq!(shown(&s), "off");
    tx.execute("INSERT INTO t VALUES (1)", &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(shown(&s), "on");
    assert_eq!(show(&db, "SELECT count(*) FROM t"), "1");

    // domyślna wartość to tryb, z którym otwarto bazę
    let relaxed = Db::memory_with(jadeite::Options::new().sync(jadeite::SyncMode::Normal)).unwrap();
    assert_eq!(shown(&relaxed.session()), "off");
    assert_eq!(show(&relaxed, "SHOW synchronous_commit"), "off");
}

/// Wątki na przemian czekają na dysk i nie: każdy od razu widzi własny commit, nic nie ginie.
#[test]
fn commits_with_and_without_waiting_mix_across_threads() {
    let path = std::env::temp_dir().join(format!("jadeite-sync-commit-{}.jdt", std::process::id()));
    let wal = path.with_extension("jdt-wal");
    for p in [&path, &wal] {
        let _ = std::fs::remove_file(p);
    }
    let db = Db::open(&path).unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY)", &[]).unwrap();
    std::thread::scope(|scope| {
        for n in 0..4 {
            let db = &db;
            scope.spawn(move || {
                let s = db.session();
                for i in 0..40 {
                    s.execute(&format!("SET synchronous_commit = {}", if (i + n) % 2 == 0 { "off" } else { "on" }), &[]).unwrap();
                    let id = Value::Integer(n * 1000 + i);
                    s.execute("INSERT INTO t VALUES ($1)", std::slice::from_ref(&id)).unwrap();
                    assert_eq!(s.query("SELECT id FROM t WHERE id = $1", &[id]).unwrap().count(), 1);
                }
            });
        }
    });
    db.check_integrity().unwrap();
    db.close().unwrap();
    let db = Db::open(&path).unwrap();
    assert_eq!(show(&db, "SELECT count(*) FROM t"), "160");
    drop(db);
    for p in [&path, &wal] {
        let _ = std::fs::remove_file(p);
    }
}

/// `string_agg`, `json_agg`, `json_object_agg`, `FILTER (WHERE ...)` i `ORDER BY` wewnątrz agregatu (krok 20a).
#[test]
fn aggregates_string_json_filter_order() {
    let mut db = TempDb::new();
    for sql in [
        "CREATE TABLE agg_t (id INT PRIMARY KEY, grp INT, k TEXT, s TEXT, n INT, b BYTEA, j JSON, pad INT)",
        r#"INSERT INTO agg_t VALUES
            (1, 1, 'k1', 'b',  10, E'\\x62', '{"z": 1, "a":  2}', 100),
            (2, 1, 'k2', 'a',   5, E'\\x61', '[ 1,  2 ]',        200),
            (3, 1, 'k1', NULL, 20, NULL,     NULL,               300),
            (4, 1, 'k3', 'a',   0, E'\\x61', '{"dup":true}',     400),
            (5, 2, NULL, 'x',   7, E'\\x78', '{"x": 1}',         500),
            (6, 2, 'only', NULL, 8, NULL,    NULL,               600)"#,
    ] {
        db.execute(sql, &[]).unwrap();
    }

    // 1. string_agg(text, text) i string_agg(bytea, bytea)
    check(&db, &[
        ("SELECT string_agg(s, ',' ORDER BY id) FROM agg_t WHERE grp = 1", "b,a,a"),
        ("SELECT string_agg(s, NULL ORDER BY id) FROM agg_t WHERE grp = 1", "baa"),
        ("SELECT string_agg(s, '-' ORDER BY s DESC NULLS FIRST, id) FROM agg_t WHERE grp = 1", "b-a-a"),
        ("SELECT string_agg(DISTINCT s, ',' ORDER BY s) FROM agg_t WHERE grp = 1", "a,b"),
        ("SELECT string_agg(DISTINCT s, ',' ORDER BY s DESC) FROM agg_t WHERE grp = 1", "b,a"),
        ("SELECT string_agg(s, ',') FROM agg_t WHERE id = 3", "NULL"),
        ("SELECT string_agg(s, ',') FROM agg_t WHERE id > 999", "NULL"),
        ("SELECT string_agg(s::varchar(1), ':') FROM agg_t WHERE id IN (1, 2)", "b:a"),
        ("SELECT string_agg(s, CASE WHEN id = 1 THEN '|' ELSE ':' END ORDER BY id) FROM agg_t WHERE grp = 1", "b:a:a"),
        ("SELECT string_agg(DISTINCT k, k ORDER BY k) FROM agg_t WHERE grp = 1", "k1k2k2k3k3"),
        ("SELECT string_agg(b, E'\\\\x2d' ORDER BY id) FROM agg_t WHERE grp = 1", "\\x622d612d61"),
        ("SELECT string_agg(b, NULL ORDER BY id) FROM agg_t WHERE grp = 1", "\\x626161"),
        ("SELECT string_agg(DISTINCT b, E'\\\\x2c' ORDER BY b DESC) FROM agg_t WHERE grp = 1", "\\x622c61"),
    ]);

    // 2. json_agg i json_object_agg (w tym zachowanie formatu json, kolejności i NULL-i)
    check(&db, &[
        ("SELECT json_agg(j ORDER BY id) FROM agg_t WHERE grp = 1", r#"[{"z": 1, "a":  2}, [ 1,  2 ], null, {"dup":true}]"#),
        ("SELECT json_agg(n ORDER BY id) FILTER (WHERE grp = 1 AND n > 0) FROM agg_t", "[10, 5, 20]"),
        ("SELECT json_agg(id) FROM agg_t WHERE id > 999", "NULL"),
        (
            "SELECT json_object_agg(k, j ORDER BY id) FROM agg_t WHERE grp = 1",
            r#"{ "k1" : {"z": 1, "a":  2}, "k2" : [ 1,  2 ], "k1" : null, "k3" : {"dup":true} }"#,
        ),
        (
            "SELECT jsonb_object_agg(k, n ORDER BY id) FROM agg_t WHERE grp = 1",
            r#"{"k1": 20, "k2": 5, "k3": 0}"#,
        ),
        (
            "SELECT json_object_agg(k, n ORDER BY id) FILTER (WHERE k IS NOT NULL) FROM agg_t WHERE grp = 2",
            r#"{ "only" : 8 }"#,
        ),
        ("SELECT json_object_agg(k, n) FROM agg_t WHERE id > 999", "NULL"),
    ]);
    assert_eq!(code(&db, "SELECT json_object_agg(k, n) FROM agg_t WHERE grp = 2"), "22004");
    assert_eq!(code(&db, "SELECT jsonb_object_agg(k, n) FROM agg_t WHERE grp = 2"), "22023");
    assert_eq!(code(&db, "SELECT json_object_agg(DISTINCT k, n) FROM agg_t WHERE grp = 2"), "22004");

    // 3. FILTER (WHERE ...) i ORDER BY w pozostałych agregatach + okna + pruning + widoki
    check(&db, &[
        ("SELECT count(*) FILTER (WHERE s IS NOT NULL), count(*) FILTER (WHERE grp = 9) FROM agg_t", "4|0"),
        ("SELECT sum(100 / n) FILTER (WHERE n > 0), max(n) FILTER (WHERE grp = 9) FROM agg_t", "61|NULL"),
        (
            "SELECT array_agg(DISTINCT n ORDER BY n DESC) FILTER (WHERE grp = 1) FROM agg_t",
            "{20,10,5,0}",
        ),
        ("SELECT grp, sum(n) FILTER (WHERE pad >= 200) FROM agg_t GROUP BY grp HAVING count(*) FILTER (WHERE s IS NOT NULL) >= 2 ORDER BY grp", "1|25"),
        (
            "SELECT id, sum(n) FILTER (WHERE s IS NOT NULL) OVER (PARTITION BY grp ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM agg_t WHERE grp = 1 ORDER BY id",
            "1|10; 2|15; 3|5; 4|0",
        ),
        // pruning: kolumna `pad` użyta wyłącznie w FILTER oraz ORDER BY agregatu
        ("SELECT string_agg(s, ',' ORDER BY pad DESC) FILTER (WHERE pad <= 200) FROM agg_t", "a,b"),
    ]);

    // 4. Widok z FILTER i ORDER BY + ALTER TABLE RENAME COLUMN (visit_columns)
    db.execute("CREATE VIEW agg_v AS SELECT grp, string_agg(s, ',' ORDER BY pad DESC) FILTER (WHERE pad >= 100) AS list FROM agg_t GROUP BY grp", &[]).unwrap();
    db.execute("ALTER TABLE agg_t RENAME COLUMN pad TO weight", &[]).unwrap();
    check(&db, &[("SELECT grp, list FROM agg_v ORDER BY grp", "1|a,a,b; 2|x")]);

    db.execute("CREATE TABLE agg_c (id INT PRIMARY KEY, c CHAR(3), sep CHAR(2))", &[]).unwrap();
    db.execute("INSERT INTO agg_c VALUES (1, 'a', ','), (2, 'b', ';'), (3, 'a ', ',')", &[]).unwrap();
    check(&db, &[
        ("SELECT string_agg(c, sep ORDER BY id) FROM agg_c", "a;b,a"),
        ("SELECT string_agg(DISTINCT c, ',' ORDER BY c DESC) FROM agg_c", "b,a"),
    ]);

    // 5. Błędy składni, typów i ograniczeń
    for (sql, want) in [
        ("SELECT string_agg(n, ',') FROM agg_t", "42883"),
        ("SELECT string_agg(b, ','::text) FROM agg_t", "42883"),
        ("SELECT string_agg(DISTINCT s, ',' ORDER BY id) FROM agg_t", "42P10"),
        ("SELECT json_agg(DISTINCT j) FROM agg_t", "42883"),
        ("SELECT string_agg(s, ',' ORDER BY j) FROM agg_t", "42883"),
        ("SELECT upper(s) FILTER (WHERE true) FROM agg_t", "42809"),
        ("SELECT lower(s ORDER BY id) FROM agg_t", "42809"),
        ("SELECT row_number() FILTER (WHERE true) OVER () FROM agg_t", "0A000"),
        ("SELECT row_number(ORDER BY id) OVER () FROM agg_t", "42601"),
        ("SELECT lag(n ORDER BY id) OVER () FROM agg_t", "0A000"),
        ("SELECT sum(n ORDER BY id) OVER () FROM agg_t", "0A000"),
        ("SELECT count(*) FILTER (WHERE sum(n) > 0) FROM agg_t", "42803"),
        ("SELECT count(* ORDER BY id) FROM agg_t", "42601"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }

    db.reopen();
    db.check_integrity().unwrap();
}

/// Losowe zapytania agregujące z FILTER (WHERE ...), ORDER BY i oknami porównane z modelem w Ruście.
#[test]
fn random_aggregates_filter_order_matches_model() {
    let mut db = TempDb::new();
    db.execute("CREATE TABLE ra (id INT PRIMARY KEY, g INT, k TEXT, v TEXT, n INT)", &[]).unwrap();
    let mut rows = Vec::new();
    let mut seed = 0x71e3_9a45_bc01_89ab_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    for id in 1..=60i32 {
        let g = (next() % 4) as i32;
        let k = format!("k{}", next() % 5);
        let v = if next() % 5 == 0 { None } else { Some(format!("v{}", next() % 6)) };
        let n = if next() % 6 == 0 { None } else { Some((next() % 30) as i32) };
        let vsql = v.as_ref().map_or_else(|| "NULL".into(), |s| format!("'{s}'"));
        let nsql = n.map_or_else(|| "NULL".into(), |x| x.to_string());
        db.execute(&format!("INSERT INTO ra VALUES ({id}, {g}, '{k}', {vsql}, {nsql})"), &[]).unwrap();
        rows.push((id, g, k, v, n));
    }

    for step in 0..40 {
        let thresh = (next() % 20) as i32;
        let desc = next() % 2 == 0;
        let nulls_first = next() % 2 == 0;
        let order_sql = format!("n {} {}", if desc { "DESC" } else { "ASC" }, if nulls_first { "NULLS FIRST" } else { "NULLS LAST" });
        let sql = format!(
            "SELECT g, \
                    count(*) FILTER (WHERE coalesce(n, 0) >= {thresh}), \
                    sum(n) FILTER (WHERE v IS NOT NULL), \
                    string_agg(v, '|' ORDER BY {order_sql}, id) FILTER (WHERE coalesce(n, 0) >= {thresh}), \
                    json_agg(v ORDER BY {order_sql}, id) FILTER (WHERE id % 2 = 0), \
                    json_object_agg(k, n ORDER BY id) FILTER (WHERE coalesce(n, 0) >= {thresh}) \
             FROM ra GROUP BY g ORDER BY g"
        );
        let got = show(&db, &sql);

        let cmp_row = |a: &(i32, i32, String, Option<String>, Option<i32>), b: &(i32, i32, String, Option<String>, Option<i32>)| {
            let ord = match (a.4, b.4) {
                (None, None) => std::cmp::Ordering::Equal,
                (None, Some(_)) => if nulls_first { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater },
                (Some(_), None) => if nulls_first { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less },
                (Some(x), Some(y)) => if desc { y.cmp(&x) } else { x.cmp(&y) },
            };
            ord.then(a.0.cmp(&b.0))
        };

        let mut want_rows = Vec::new();
        for g in 0..4i32 {
            let mut grp: Vec<_> = rows.iter().filter(|r| r.1 == g).cloned().collect();
            let c_filt = grp.iter().filter(|r| r.4.unwrap_or(0) >= thresh).count();
            let sum_vals: Vec<i64> = grp.iter().filter(|r| r.3.is_some()).filter_map(|r| r.4.map(i64::from)).collect();
            let sum_str = if sum_vals.is_empty() { "NULL".into() } else { sum_vals.iter().sum::<i64>().to_string() };

            let mut sorted = grp.clone();
            sorted.sort_by(cmp_row);
            let s_items: Vec<String> = sorted
                .iter()
                .filter(|r| r.4.unwrap_or(0) >= thresh)
                .filter_map(|r| r.3.clone())
                .collect();
            let s_str = if s_items.is_empty() { "NULL".into() } else { s_items.join("|") };

            let j_items: Vec<String> = sorted
                .iter()
                .filter(|r| r.0 % 2 == 0)
                .map(|r| r.3.as_ref().map_or_else(|| "null".into(), |s| format!("\"{s}\"")))
                .collect();
            let j_str = if j_items.is_empty() { "NULL".into() } else { format!("[{}]", j_items.join(", ")) };

            grp.sort_by_key(|r| r.0);
            let jo_items: Vec<String> = grp
                .iter()
                .filter(|r| r.4.unwrap_or(0) >= thresh)
                .map(|r| format!("\"{}\" : {}", r.2, r.4.map_or_else(|| "null".into(), |x| x.to_string())))
                .collect();
            let jo_str = if jo_items.is_empty() { "NULL".into() } else { format!("{{ {} }}", jo_items.join(", ")) };

            want_rows.push(format!("{g}|{c_filt}|{sum_str}|{s_str}|{j_str}|{jo_str}"));
        }
        assert_eq!(got, want_rows.join("; "), "step {step}: {sql}");
    }

    // oknowy sum(...) FILTER (...) OVER (ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)
    let win_got = show(
        &db,
        "SELECT id, sum(n) FILTER (WHERE v IS NOT NULL AND n >= 5) OVER (PARTITION BY g ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM ra ORDER BY id",
    );
    let mut sorted_ra = rows.clone();
    sorted_ra.sort_by_key(|r| r.0);
    let win_want: Vec<String> = sorted_ra
        .iter()
        .map(|cur| {
            let part: Vec<_> = sorted_ra.iter().filter(|r| r.1 == cur.1).collect();
            let pos = part.iter().position(|r| r.0 == cur.0).unwrap();
            let lo = pos.saturating_sub(1);
            let hi = (pos + 2).min(part.len());
            let vals: Vec<i64> = part[lo..hi]
                .iter()
                .filter(|r| r.3.is_some() && r.4.unwrap_or(i32::MIN) >= 5)
                .filter_map(|r| r.4.map(i64::from))
                .collect();
            let val = if vals.is_empty() { "NULL".into() } else { vals.iter().sum::<i64>().to_string() };
            format!("{}|{val}", cur.0)
        })
        .collect();
    assert_eq!(win_got, win_want.join("; "));

    db.reopen();
    db.check_integrity().unwrap();
}


/// `VACUUM` łączy prawie puste strony (B+drzewa, HNSW, GIN, overflow, KV) i skraca plik, także przy MVCC, szyfrowaniu i PITR.
#[test]
fn vacuum_like_postgres() {
    // 1. Masowe i rozproszone usuwanie: B+drzewo, UNIQUE, indeks częściowy, GIN, HNSW, wartości overflow i KV
    let mut db = TempDb::with(&[
        "CREATE TABLE v (id INT PRIMARY KEY, k INT UNIQUE, tag TEXT, j JSONB, emb VECTOR(3), body TEXT)",
        "CREATE INDEX v_part ON v (k) WHERE k > 0",
        "CREATE INDEX v_gin ON v USING gin (j)",
        "CREATE INDEX v_hnsw ON v USING hnsw (emb vector_l2_ops)",
        "CREATE TABLE keep (id INT PRIMARY KEY, note TEXT)",
        "CREATE MATERIALIZED VIEW mv AS SELECT id, body FROM v WHERE id % 2 = 0",
    ]);
    {
        let mut tx = db.begin().unwrap();
        for i in 1..=200i32 {
            let tag = format!("t{}", i % 10);
            let j = format!(r#"{{"n": {}, "tags": ["{tag}"]}}"#, i % 5);
            let emb = format!("[{},{},{}]", i as f32 * 0.1, (i % 7) as f32, 1.0);
            let body = if i % 10 == 0 {
                format!("big-{i}-{}", "a".repeat(2500))
            } else {
                format!("row-{i}-{}", "b".repeat(120))
            };
            tx.execute("INSERT INTO v VALUES ($1, $2, $3, $4::jsonb, $5::vector, $6)", &[
                i.into(),
                i.into(),
                tag.into(),
                j.into(),
                emb.into(),
                body.into(),
            ])
            .unwrap();
        }
        for i in 1..=40i32 {
            tx.execute("INSERT INTO keep VALUES ($1, $2)", &[i.into(), format!("keep-{i}").into()]).unwrap();
        }
        for i in 0..80u32 {
            tx.put(format!("k{i:03}").as_bytes(), &vec![b'z'; if i % 8 == 0 { 2200 } else { 150 }]).unwrap();
        }
        tx.commit().unwrap();
    }
    db.execute("REFRESH MATERIALIZED VIEW mv", &[]).unwrap();
    db.checkpoint().unwrap();

    let full_size = std::fs::metadata(&db.path).unwrap().len();
    let full_stats = db.check_integrity().unwrap();
    assert!(full_size > 120_000, "unexpectedly small setup file: {full_size}");

    // Usuwamy 90% wierszy (co 10. zostaje – mocno pofragmentowane liście)
    db.execute("DELETE FROM v WHERE id % 10 <> 0", &[]).unwrap();
    db.execute("REFRESH MATERIALIZED VIEW mv", &[]).unwrap();
    for i in 0..80u32 {
        if i % 8 != 0 {
            db.delete(format!("k{i:03}").as_bytes()).unwrap();
        }
    }
    db.checkpoint().unwrap();
    let after_del_size = std::fs::metadata(&db.path).unwrap().len();
    assert_eq!(after_del_size, full_size, "DELETE alone does not shrink the file yet");

    // VACUUM (TRUNCATE false): pakuje bez skracania pliku, ale zmniejsza liczbę używanych liści i zwiększa ich wypełnienie
    let frag_stats = db.check_integrity().unwrap();
    db.execute("VACUUM (TRUNCATE false) v", &[]).unwrap();
    let after_no_trunc = std::fs::metadata(&db.path).unwrap().len();
    assert_eq!(after_no_trunc, full_size);
    let compacted_stats = db.check_integrity().unwrap();
    assert!(compacted_stats.leaf_pages < frag_stats.leaf_pages, "{} vs {}", compacted_stats.leaf_pages, frag_stats.leaf_pages);
    assert!(compacted_stats.free_pages > frag_stats.free_pages);

    // Zwykły VACUUM całej bazy: zmniejsza plik i oddaje wszystkie wolne strony
    db.execute("VACUUM", &[]).unwrap();
    let after_vac_size = std::fs::metadata(&db.path).unwrap().len();
    let vac_stats = db.check_integrity().unwrap();
    assert_eq!(vac_stats.free_pages, 0);
    assert_eq!(after_vac_size, vac_stats.total_pages * 4096);
    assert!(after_vac_size * 3 < full_size, "expected >3x shrink: {full_size} -> {after_vac_size}");
    assert!(vac_stats.leaf_pages * 2 < full_stats.leaf_pages, "leaves: {} -> {}", full_stats.leaf_pages, vac_stats.leaf_pages);
    assert!(vac_stats.leaf_fill > frag_stats.leaf_fill, "leaf_fill: {} -> {}", frag_stats.leaf_fill, vac_stats.leaf_fill);

    // Wszystkie dane, indeksy (B+drzewo, UNIQUE, częściowy, GIN, HNSW), widok i KV muszą działać po resecie/reopen
    db.reopen();
    db.check_integrity().unwrap();
    check(&db, &[
        ("SELECT count(*), min(id), max(id), sum(length(body)) FROM v", "20|10|200|50151"),
        ("SELECT count(*) FROM v WHERE k > 0", "20"),
        ("SELECT count(*) FROM v WHERE j @> '{\"tags\": [\"t0\"]}'", "20"),
        ("SELECT count(*) FROM (SELECT id FROM v ORDER BY emb <-> '[1,0,1]' LIMIT 5) z", "5"),
        ("SELECT count(*) FROM mv", "20"),
        ("SELECT count(*) FROM keep", "40"),
    ]);
    for i in 0..80u32 {
        let got = db.get(format!("k{i:03}").as_bytes()).unwrap();
        assert_eq!(got.is_some(), i % 8 == 0);
    }

    // Ponowny wzrost po VACUUM (sprawdza też wyczyszczenie starych stron z cache przez remove_above)
    db.execute("INSERT INTO v VALUES (999, 999, 'new', '{\"tags\": [\"new\"]}'::jsonb, '[9,9,9]'::vector, $1)", &[
        "z".repeat(5000).into(),
    ])
    .unwrap();
    db.checkpoint().unwrap();
    check(&db, &[("SELECT length(body) FROM v WHERE id = 999", "5000")]);
    db.execute("DELETE FROM v WHERE id = 999", &[]).unwrap();
    db.execute("VACUUM v, keep, mv", &[]).unwrap();
    db.execute("VACUUM FULL", &[]).unwrap();
    db.execute("VACUUM (FULL, VERBOSE, ANALYZE, FREEZE) v", &[]).unwrap();
    assert_eq!(db.check_integrity().unwrap().free_pages, 0);

    // 2. Opcje składni i kody błędów
    {
        let mut tx = db.begin().unwrap();
        assert_eq!(tx.execute("VACUUM", &[]).unwrap_err().sqlstate(), "25001");
    }
    for (sql, want) in [
        ("VACUUM nonexistent", "42P01"),
        ("VACUUM v_part", "42809"),
        ("VACUUM (UNKNOWN_OPT)", "42601"),
        ("VACUUM v (id)", "42601"),
        ("VACUUM ANALYZE v (id)", "ok"),
    ] {
        let got = db.execute(sql, &[]).map(|_| "ok".to_string()).unwrap_or_else(|e| e.sqlstate().to_string());
        assert_eq!(got, want, "{sql}");
    }
    let _ = db.execute("CREATE VIEW pv AS SELECT id FROM v", &[]).unwrap();
    assert_eq!(db.execute("VACUUM pv", &[]).unwrap_err().sqlstate(), "42809");

    // 3. Aktywny czytelnik MVCC opóźnia fizyczne skrócenie aż do zamknięcia czytelnika i następnego checkpointu
    db.execute("INSERT INTO keep SELECT g + 100, g::text || '-' || gen_random_uuid()::text FROM generate_series(1, 400) g", &[]).unwrap();
    db.checkpoint().unwrap();
    let big_size = std::fs::metadata(&db.path).unwrap().len();
    assert!(big_size > after_vac_size, "expected file growth before vacuum: {after_vac_size} -> {big_size}");
    let snap = db.read();
    db.execute("DELETE FROM keep WHERE id > 100", &[]).unwrap();
    db.execute("VACUUM", &[]).unwrap();
    assert_eq!(std::fs::metadata(&db.path).unwrap().len(), big_size, "reader holds old snapshot");
    assert_eq!(snap.query("SELECT count(*) FROM keep", &[]).unwrap().next().unwrap().unwrap()[0], Value::BigInt(440));
    drop(snap);
    db.checkpoint().unwrap();
    let shrunk_size = std::fs::metadata(&db.path).unwrap().len();
    assert!(shrunk_size < big_size, "expected shrink after reader dropped: {big_size} -> {shrunk_size}");
    assert_eq!(db.check_integrity().unwrap().free_pages, 0);

    // 4. Szyfrowana baza: rozmiar na dysku to 8192 + total_pages * 4136
    let enc_path = std::env::temp_dir().join(format!("jadeite-vac-enc-{}.jdt", std::process::id()));
    remove(&enc_path);
    {
        let enc = Db::open_with(&enc_path, Options::new().password("sekret").sync(SyncMode::Normal)).unwrap();
        enc.execute("CREATE TABLE e (id INT PRIMARY KEY, body TEXT)", &[]).unwrap();
        for i in 1..=120i32 {
            enc.execute("INSERT INTO e VALUES ($1, $2)", &[i.into(), format!("e-{i}-{}", "y".repeat(600)).into()]).unwrap();
        }
        enc.checkpoint().unwrap();
        let before = std::fs::metadata(&enc_path).unwrap().len();
        enc.execute("DELETE FROM e WHERE id > 10", &[]).unwrap();
        enc.execute("VACUUM", &[]).unwrap();
        let after = std::fs::metadata(&enc_path).unwrap().len();
        let st = enc.check_integrity().unwrap();
        assert_eq!(st.free_pages, 0);
        assert_eq!(after, 8192 + st.total_pages * 4136);
        assert!(after < before / 2, "encrypted db did not shrink: {before} -> {after}");
        drop(enc);
        let reopened = Db::open_with(&enc_path, Options::new().password("sekret")).unwrap();
        assert_eq!(reopened.check_integrity().unwrap().free_pages, 0);
        assert_eq!(reopened.query("SELECT count(*) FROM e", &[]).unwrap().next().unwrap().unwrap()[0], Value::BigInt(10));
    }
    remove(&enc_path);

    // 5. Baza w pamięci
    let mem = Db::memory().unwrap();
    mem.execute("CREATE TABLE m (id INT PRIMARY KEY, s TEXT)", &[]).unwrap();
    mem.execute("INSERT INTO m SELECT g, repeat('m', 400) FROM generate_series(1, 100) g", &[]).unwrap();
    mem.execute("DELETE FROM m WHERE id > 5", &[]).unwrap();
    mem.execute("VACUUM", &[]).unwrap();
    assert_eq!(mem.check_integrity().unwrap().free_pages, 0);
    assert_eq!(mem.query("SELECT count(*) FROM m", &[]).unwrap().next().unwrap().unwrap()[0], Value::BigInt(5));

    // 6. PITR z kopią zapasową przed VACUUM i odtwarzaniem po VACUUM
    let dir = std::env::temp_dir().join(format!("jadeite-vac-pitr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pitr_db = dir.join("live.jdt");
    let arch = dir.join("archive");
    let bak = dir.join("bak.jdt");
    let rest = dir.join("restored.jdt");
    std::fs::create_dir_all(&arch).unwrap();
    let want_pitr: String;
    let live_len: u64;
    {
        let p = Db::open_with(&pitr_db, Options::new().wal_archive(arch.clone()).sync(SyncMode::Normal)).unwrap();
        p.execute("CREATE TABLE p (id INT PRIMARY KEY, s TEXT)", &[]).unwrap();
        p.execute("INSERT INTO p SELECT g, repeat('p', 500) FROM generate_series(1, 100) g", &[]).unwrap();
        p.checkpoint().unwrap();
        p.backup_to(&bak).unwrap();
        p.execute("DELETE FROM p WHERE id % 5 <> 0", &[]).unwrap();
        p.execute("VACUUM", &[]).unwrap();
        p.execute("INSERT INTO p VALUES (1000, repeat('n', 2200))", &[]).unwrap();
        p.checkpoint().unwrap();
        want_pitr = show(&p, "SELECT count(*), sum(length(s)) FROM p");
        live_len = std::fs::metadata(&pitr_db).unwrap().len();
    }
    jadeite::restore(
        &rest,
        jadeite::RestoreOptions::new(bak, arch),
    )
    .unwrap();
    let r = Db::open(&rest).unwrap();
    let rst = r.check_integrity().unwrap();
    assert_eq!(rst.free_pages, 0);
    assert_eq!(show(&r, "SELECT count(*), sum(length(s)) FROM p"), want_pitr);
    assert_eq!(std::fs::metadata(&rest).unwrap().len(), live_len);
    drop(r);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `ALTER INDEX ... RENAME TO` (0.8.0, krok 20d): zwykłe indeksy, indeksy ograniczeń, błędy, rollback.
#[test]
fn alter_index_rename() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a TEXT, b INT UNIQUE)",
        "CREATE TABLE r (id INT REFERENCES t, b INT REFERENCES t (b))",
        "CREATE INDEX ta ON t (a)",
        "CREATE VIEW v AS SELECT a FROM t",
        "CREATE MATERIALIZED VIEW m AS SELECT a FROM t",
        "CREATE INDEX ma ON m (a)",
        "INSERT INTO t SELECT g, 'x' || g, g FROM generate_series(1, 3000) g",
        "ALTER INDEX ta RENAME TO ta2",
        "ALTER INDEX IF EXISTS public.ma RENAME TO \"Mój indeks\"",
        "ALTER INDEX IF EXISTS nope RENAME TO x",
        "ALTER INDEX t_pkey RENAME TO klucz",
        "ALTER INDEX t_b_key RENAME TO jedyny",
        "ALTER TABLE ta2 RENAME TO ta3",
    ]);
    for _ in 0..2 {
        db.check_integrity().unwrap();
        assert!(show(&db, "EXPLAIN SELECT id FROM t WHERE a = 'x7'").contains("ta3"));
        let names: Vec<String> = db.indexes().unwrap().into_iter().map(|i| i.name).collect();
        assert_eq!(names, ["Mój indeks", "klucz", "jedyny", "ta3"]);
        check(&db, &[(
            "SELECT constraint_name FROM information_schema.table_constraints WHERE table_name = 't' AND constraint_type <> 'CHECK' ORDER BY 1",
            "jedyny; klucz",
        )]);
        db.reopen();
    }
    for (sql, want) in [
        ("ALTER INDEX ta3 RENAME TO klucz", "42P07"),
        ("ALTER INDEX ta3 RENAME TO t", "42P07"),
        ("ALTER INDEX klucz RENAME TO v", "42P07"),
        ("ALTER INDEX nope RENAME TO x", "42P01"),
        ("ALTER INDEX t RENAME TO x", "42809"),
        ("ALTER INDEX v RENAME TO x", "42809"),
        ("ALTER INDEX ta3 SET (fill = 70)", "22023"),
        ("ALTER INDEX ta3 RENAME x", "42601"),
        ("DROP INDEX ta", "42704"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    let mut tx = db.begin().unwrap();
    tx.execute("ALTER INDEX ta3 RENAME TO inny", &[]).unwrap();
    tx.rollback();
    db.execute("INSERT INTO t VALUES (5000, 'q', 5000) ON CONFLICT ON CONSTRAINT jedyny DO NOTHING", &[]).unwrap();
    db.execute("DROP INDEX ta3", &[]).unwrap();
    db.execute("ALTER TABLE t DROP CONSTRAINT jedyny CASCADE", &[]).unwrap();
    db.check_integrity().unwrap();
}

/// Argumenty z nazwą także w indeksach, widokach i z parametrami.
#[test]
fn named_arguments() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, j JSONB, h INT, data BYTEA)",
        "INSERT INTO t VALUES (1, '{\"a\": 1}', 5, '\\x0001')",
        "CREATE VIEW v AS SELECT make_interval(days => h) AS i, jsonb_set(j, '{b}', '2', create_if_missing := true) AS j FROM t",
        "CREATE INDEX t_i ON t ((make_interval(hours => h)))",
        "CREATE INDEX t_d ON t ((encode(data, 'hex')))",
        "ALTER TABLE t RENAME COLUMN h TO hh",
    ]);
    db.reopen();
    check(&db, &[
        ("SELECT * FROM v", "5 days|{\"a\": 1, \"b\": 2}"),
        ("SELECT id FROM t WHERE make_interval(0, 0, 0, 0, hh) = '5 hours'", "1"),
        ("SELECT id FROM t WHERE encode(data, 'hex') = '0001'", "1"),
    ]);
    let rows = db.query("SELECT make_interval(secs => $2, days => $1)::text", &[Value::Integer(2), Value::Double(1.5)]).unwrap();
    assert_eq!(rows.map(|r| r.unwrap()[0].to_string()).collect::<Vec<_>>(), ["2 days 00:00:01.5"]);
    db.check_integrity().unwrap();
}

/// Funkcje zwracające wiersze w liście SELECT (0.8.0, krok 20e); reguły PostgreSQL sprawdza `data/postgres/srf.sql`.
#[test]
fn set_returning_functions_in_select() {
    let mut db = TempDb::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, tags TEXT[], n INT)",
        "INSERT INTO t SELECT g, ARRAY['a' || g % 3, 'b' || g % 2], g % 4 FROM generate_series(1, 1000) g",
        "CREATE INDEX t_n ON t (n)",
        "CREATE VIEW v AS SELECT id, unnest(tags) AS tag, n FROM t",
        "CREATE MATERIALIZED VIEW m AS SELECT DISTINCT unnest(tags) AS tag FROM t",
        "CREATE TABLE s (a BIGINT, b TEXT DEFAULT 'd')",
        // jeden wiersz VALUES działa jak SELECT, jak w PostgreSQL
        "INSERT INTO s VALUES (generate_series(1, 3), 'x')",
        "INSERT INTO s (a) VALUES (generate_series(10, 11)) ON CONFLICT DO NOTHING",
        "INSERT INTO s SELECT generate_series(20, 22), unnest(ARRAY['p', 'q'])",
        "INSERT INTO s VALUES ((SELECT max(g) FROM generate_series(1, 5) g), DEFAULT)",
    ]);
    db.reopen();
    check(&db, &[
        ("SELECT * FROM s", "1|x; 2|x; 3|x; 10|d; 11|d; 20|p; 21|q; 22|NULL; 5|d"),
        ("SELECT * FROM v WHERE id = 7", "7|a1|3; 7|b1|3"),
        ("SELECT * FROM v WHERE tag = 'a0' ORDER BY id LIMIT 2", "3|a0|3; 6|a0|2"),
        ("SELECT tag FROM m ORDER BY 1", "a0; a1; a2; b0; b1"),
        ("SELECT unnest(tags) AS tag, count(*) FROM t GROUP BY tag ORDER BY count(*) DESC, tag", "b0|500; b1|500; a1|334; a0|333; a2|333"),
        ("SELECT id, (SELECT string_agg(x, '+') FROM (SELECT unnest(t.tags)) q(x)) FROM t WHERE id < 3", "1|a1+b1; 2|a2+b0"),
        ("SELECT id FROM t WHERE id < 10 AND 'a1' IN (SELECT unnest(tags)) ORDER BY id", "1; 4; 7"),
        ("SELECT id, l.x FROM t, LATERAL (SELECT generate_series(1, t.n) * 10) l(x) WHERE id IN (1, 2, 4)", "1|10; 2|10; 2|20"),
        ("WITH RECURSIVE r AS (SELECT 1 AS i UNION ALL SELECT i + generate_series(1, 2) FROM r WHERE i < 3) SELECT * FROM r ORDER BY 1", "1; 2; 3; 3; 4"),
        // wyrażenia z losowością i sekwencją liczą się dla każdego wiersza wyniku
        ("SELECT count(DISTINCT u) FROM (SELECT generate_series(1, 5), gen_random_uuid() AS u) q", "5"),
    ]);
    // warunek na zwykłej kolumnie wchodzi do podzapytania, na wyniku funkcji – nie
    let explain = show(&db, "EXPLAIN SELECT * FROM (SELECT id, unnest(tags) AS x FROM t) q WHERE id = 5 AND x = 'b1'");
    assert!(explain.contains("ProjectSet") && explain.contains("t_pkey"), "{explain}");
    // kolejność z klucza głównego: LIMIT czyta tylko początek tabeli i nie sortuje
    let explain = show(&db, "EXPLAIN SELECT id, unnest(tags) FROM t ORDER BY id DESC LIMIT 3");
    assert!(!explain.contains("Sort"), "{explain}");
    check(&db, &[("SELECT id, unnest(tags) FROM t ORDER BY id DESC LIMIT 3", "1000|a1; 1000|b0; 999|a0")]);
    let explain = show(&db, "EXPLAIN SELECT id, unnest(tags) AS x FROM t ORDER BY x LIMIT 3");
    assert!(explain.find("Sort") < explain.find("ProjectSet"), "{explain}");
    // funkcja po sortowaniu może nie dać nic dla pierwszych wierszy, więc LIMIT nie może uciąć ich za wcześnie
    check(&db, &[("SELECT id, generate_series(1, id - 998) FROM t ORDER BY n + 0 - n, id LIMIT 2", "999|1; 1000|1")]);

    let params = [Value::Integer(3)];
    let rows = db.query("SELECT generate_series(1, $1) AS g, $1", &params).unwrap();
    assert_eq!(rows.columns()[0].name, "g");
    assert_eq!(rows.map(|r| r.unwrap()[0].clone()).collect::<Vec<_>>(), [1, 2, 3].map(Value::Integer));
    for _ in 0..3 {
        // ten sam tekst z pamięci planów, inny parametr
        assert_eq!(db.query("SELECT generate_series(1, $1) AS g, $1", &[Value::Integer(2)]).unwrap().count(), 2);
    }

    for (sql, want) in [
        ("INSERT INTO s VALUES (generate_series(1, 3), DEFAULT)", "0A000"),
        ("INSERT INTO s VALUES (generate_series(1, 3)), (1)", "0A000"),
        ("UPDATE s SET a = generate_series(1, 3)", "0A000"),
        ("DELETE FROM s WHERE a = generate_series(1, 3)", "0A000"),
        ("DELETE FROM s WHERE a = 1 RETURNING generate_series(1, 3)", "0A000"),
        ("INSERT INTO v VALUES (1)", "55000"),
        ("CREATE TABLE x (a INT DEFAULT generate_series(1, 2))", "0A000"),
        ("CREATE TABLE x (a INT CHECK (a = generate_series(1, 2)))", "0A000"),
        ("CREATE INDEX ON s ((generate_series(1, a)))", "0A000"),
        ("SELECT id, unnest(tags) FROM t FOR UPDATE", "0A000"),
    ] {
        assert_eq!(code(&db, sql), want, "{sql}");
    }
    db.check_integrity().unwrap();
}

#[test]
fn shared_insert_and_patch_pk_parity() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE parent (pid INT PRIMARY KEY)", &[]).unwrap();
    db.execute("INSERT INTO parent VALUES (1), (2)", &[]).unwrap();
    db.execute(
        "CREATE TABLE items (
            id INT PRIMARY KEY,
            pid INT REFERENCES parent(pid),
            code TEXT NOT NULL UNIQUE,
            price INT NOT NULL CHECK (price >= 0),
            note TEXT
        )",
        &[],
    )
    .unwrap();
    db.execute("CREATE TABLE no_pk (a INT, b TEXT)", &[]).unwrap();
    db.execute("CREATE TABLE gen (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, v INT)", &[]).unwrap();
    db.execute("CREATE TABLE def_t (id INT PRIMARY KEY, d INT DEFAULT 42)", &[]).unwrap();
    db.execute("CREATE TABLE comp (k1 INT, k2 TEXT, a INT NOT NULL, b INT NOT NULL, PRIMARY KEY (k1, k2))", &[]).unwrap();

    // SharedInsert: zwykłe wstawienia, pominięta kolumna nullable, wiele wierszy, błędy ograniczeń
    let ins = "INSERT INTO items (id, pid, code, price) VALUES ($1, $2, $3, $4)";
    db.execute(ins, &[1.into(), 1.into(), "c1".into(), 100.into()]).unwrap();
    db.execute(ins, &[2.into(), 2.into(), "c2".into(), 200.into()]).unwrap();
    assert_eq!(db.execute(ins, &[1.into(), 1.into(), "c9".into(), 10.into()]).unwrap_err().sqlstate(), "23505");
    assert_eq!(db.execute(ins, &[3.into(), 1.into(), "c1".into(), 10.into()]).unwrap_err().sqlstate(), "23505");
    assert_eq!(db.execute(ins, &[3.into(), 1.into(), "c3".into(), (-5).into()]).unwrap_err().sqlstate(), "23514");
    assert_eq!(db.execute(ins, &[3.into(), 1.into(), Value::Null, 10.into()]).unwrap_err().sqlstate(), "23502");
    assert_eq!(db.execute(ins, &[3.into(), 99.into(), "c3".into(), 10.into()]).unwrap_err().sqlstate(), "23503");
    // zmiana typu parametru w tym samym zapytaniu
    db.execute(ins, &[3.into(), 1.into(), "c3".into(), 300i64.into()]).unwrap();
    // multi-row VALUES
    let multi = "INSERT INTO items VALUES ($1, $2, $3, $4, $5), ($6, $7, $8, $9, $10)";
    db.execute(
        multi,
        &[4.into(), 1.into(), "c4".into(), 40.into(), "n4".into(), 5.into(), 2.into(), "c5".into(), 50.into(), Value::Null],
    )
    .unwrap();
    // tabela bez PK
    let ins_nopk = "INSERT INTO no_pk VALUES ($1, $2)";
    db.execute(ins_nopk, &[10.into(), "x".into()]).unwrap();
    db.execute(ins_nopk, &[20.into(), "y".into()]).unwrap();
    // direct_row z VARCHAR(4): ASCII w limicie, wielobajtowy UTF-8 (8 B, 4 znaki), spacje na końcu, przepełnienie, NULL
    db.execute("CREATE TABLE vc (id INT PRIMARY KEY, s VARCHAR(4))", &[]).unwrap();
    let ins_vc = "INSERT INTO vc VALUES ($1, $2)";
    db.execute(ins_vc, &[1.into(), "abcd".into()]).unwrap();
    db.execute(ins_vc, &[2.into(), "ąęćż".into()]).unwrap();
    db.execute(ins_vc, &[3.into(), "ab    ".into()]).unwrap();
    assert_eq!(db.execute(ins_vc, &[4.into(), "abcde".into()]).unwrap_err().sqlstate(), "22001");
    db.execute(ins_vc, &[5.into(), Value::Null]).unwrap();
    check(&db, &[("SELECT id, s FROM vc ORDER BY id", "1|abcd; 2|ąęćż; 3|ab  ; 5|NULL")]);
    // GENERATED ALWAYS bez OVERRIDING -> 428C9
    assert_eq!(db.execute("INSERT INTO gen (id, v) VALUES ($1, $2)", &[1.into(), 1.into()]).unwrap_err().sqlstate(), "428C9");
    // pominięta kolumna z DEFAULT idzie wolną drogą i dostaje 42
    let ins_def = "INSERT INTO def_t (id) VALUES ($1)";
    db.execute(ins_def, &[1.into()]).unwrap();
    db.execute(ins_def, &[2.into()]).unwrap();
    check(&db, &[("SELECT id, d FROM def_t ORDER BY id", "1|42; 2|42")]);
    check(&db, &[("SELECT count(*) FROM items", "5"), ("SELECT count(*) FROM no_pk", "2")]);

    // patch_pk_one: złożony klucz, brak wiersza, NULL w kluczu, extra AND, NOT NULL, SET a=b, b=a, porównanie float z int PK
    let ins_comp = "INSERT INTO comp VALUES ($1, $2, $3, $4)";
    db.execute(ins_comp, &[1.into(), "a".into(), 10.into(), 20.into()]).unwrap();
    db.execute(ins_comp, &[2.into(), "b".into(), 30.into(), 40.into()]).unwrap();
    let upd_swap = "UPDATE comp SET a = b, b = a WHERE k1 = $1 AND k2 = $2";
    assert_eq!(db.execute(upd_swap, &[1.into(), "a".into()]).unwrap(), 1);
    assert_eq!(db.execute(upd_swap, &[9.into(), "a".into()]).unwrap(), 0);
    assert_eq!(db.execute(upd_swap, &[Value::Null, "a".into()]).unwrap(), 0);
    assert_eq!(db.execute("UPDATE comp SET a = $1 WHERE k1 = $2 AND k2 = $3", &[Value::Null, 1.into(), "a".into()]).unwrap_err().sqlstate(), "23502");
    assert_eq!(db.execute("UPDATE comp SET a = a + 1 WHERE k1 = $1 AND k2 = $2 AND b > $3", &[1.into(), "a".into(), 100.into()]).unwrap(), 0);
    assert_eq!(db.execute("UPDATE comp SET a = a + 1 WHERE k1 = $1 AND k2 = $2 AND b > $3", &[1.into(), "a".into(), 5.into()]).unwrap(), 1);
    assert_eq!(db.execute("UPDATE comp SET a = a + 1 WHERE k1 = $1 AND k2 = $2", &[Value::Double(2.5), "b".into()]).unwrap(), 0);
    assert_eq!(db.execute("UPDATE comp SET a = a + 1 WHERE k1 = $1 AND k2 = $2", &[Value::Double(2.0), "b".into()]).unwrap(), 1);
    check(&db, &[("SELECT k1, k2, a, b FROM comp ORDER BY k1, k2", "1|a|21|10; 2|b|31|40")]);

    // unieważnienie planu przez CREATE TRIGGER i ALTER TABLE DISABLE/ENABLE TRIGGER
    db.execute("CREATE FUNCTION bump_a() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.a := NEW.a + 100; RETURN NEW; END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER tr_bump BEFORE UPDATE ON comp FOR EACH ROW EXECUTE FUNCTION bump_a()", &[]).unwrap();
    assert_eq!(db.execute(upd_swap, &[1.into(), "a".into()]).unwrap(), 1);
    check(&db, &[("SELECT a, b FROM comp WHERE k1 = 1 AND k2 = 'a'", "110|21")]);
    db.execute("ALTER TABLE comp DISABLE TRIGGER tr_bump", &[]).unwrap();
    assert_eq!(db.execute(upd_swap, &[1.into(), "a".into()]).unwrap(), 1);
    check(&db, &[("SELECT a, b FROM comp WHERE k1 = 1 AND k2 = 'a'", "21|110")]);
    db.execute("ALTER TABLE comp ENABLE TRIGGER tr_bump", &[]).unwrap();
    assert_eq!(db.execute(upd_swap, &[1.into(), "a".into()]).unwrap(), 1);
    check(&db, &[("SELECT a, b FROM comp WHERE k1 = 1 AND k2 = 'a'", "210|21")]);

    db.check_integrity().unwrap();
}

#[test]
fn cached_insert_values_edge_cases() {
    let db = Db::memory().unwrap();
    db.execute("CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR)", &[]).unwrap();
    db.execute("INSERT INTO t VALUES ($1, $2)", &[1.into(), Value::Null]).unwrap();
    db.execute("INSERT INTO t VALUES ($1, $2)", &[2.into(), "hello".into()]).unwrap();
    db.execute("INSERT INTO t VALUES ($1, $2)", &[3.into(), Value::Null]).unwrap();
    // bezpośrednie rzutowanie do nieograniczonego VARCHAR + podzapytanie VALUES
    let sub_ins = "INSERT INTO t VALUES ($1, (VALUES ($2)))";
    db.execute(sub_ins, &[4.into(), "first".into()]).unwrap();
    db.execute(sub_ins, &[5.into(), "second".into()]).unwrap();
    check(
        &db,
        &[(
            "SELECT id, s FROM t ORDER BY id",
            "1|NULL; 2|hello; 3|NULL; 4|first; 5|second",
        )],
    );

    // SELECT * FROM (VALUES ($1)) nie może zamrozić wartości parametru
    let sel_vals = "SELECT * FROM (VALUES ($1)) AS v(x)";
    assert_eq!(db.query(sel_vals, &["alpha".into()]).unwrap().next().unwrap().unwrap().get("x"), Some(&"alpha".into()));
    assert_eq!(db.query(sel_vals, &["beta".into()]).unwrap().next().unwrap().unwrap().get("x"), Some(&"beta".into()));

    // CHECK zależny od zegara (`current_date`, `now()`) nie może zamrozić chwili w planie
    db.execute("CREATE TABLE dated (id INT PRIMARY KEY, d DATE CHECK (d <= current_date))", &[]).unwrap();
    let ins_dated = "INSERT INTO dated VALUES ($1, $2::date)";
    db.execute(ins_dated, &[1.into(), Value::Text("2000-01-01".into())]).unwrap();
    assert_eq!(
        db.execute(ins_dated, &[2.into(), Value::Text("2999-12-31".into())]).unwrap_err().sqlstate(),
        "23514"
    );
    db.execute("CREATE TABLE stamped (id INT PRIMARY KEY, ts TIMESTAMP CHECK (ts <= now()))", &[]).unwrap();
    let ins_ts = "INSERT INTO stamped VALUES ($1, $2::timestamp)";
    db.execute(ins_ts, &[1.into(), Value::Text("2000-01-01 00:00:00".into())]).unwrap();
    assert_eq!(
        db.execute(ins_ts, &[2.into(), Value::Text("2999-12-31 00:00:00".into())]).unwrap_err().sqlstate(),
        "23514"
    );

    // INSERT z wyzwalaczem włączonym i wyłączonym (unieważnienie SharedChange)
    db.execute("CREATE TABLE tr_t (id INT PRIMARY KEY, v INT)", &[]).unwrap();
    db.execute("CREATE FUNCTION add_ten() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.v := NEW.v + 10; RETURN NEW; END $$", &[]).unwrap();
    db.execute("CREATE TRIGGER tr_add BEFORE INSERT ON tr_t FOR EACH ROW EXECUTE FUNCTION add_ten()", &[]).unwrap();
    let ins_tr = "INSERT INTO tr_t VALUES ($1, $2)";
    db.execute(ins_tr, &[1.into(), 5.into()]).unwrap();
    db.execute("ALTER TABLE tr_t DISABLE TRIGGER ALL", &[]).unwrap();
    db.execute(ins_tr, &[2.into(), 5.into()]).unwrap();
    db.execute("ALTER TABLE tr_t ENABLE TRIGGER ALL", &[]).unwrap();
    db.execute(ins_tr, &[3.into(), 5.into()]).unwrap();
    check(&db, &[("SELECT id, v FROM tr_t ORDER BY id", "1|15; 2|5; 3|15")]);

    // multi-row INSERT z powtarzanym zapytaniem i różnymi parametrami
    db.execute("CREATE TABLE mr (id INT PRIMARY KEY, name VARCHAR(4))", &[]).unwrap();
    let ins_mr = "INSERT INTO mr VALUES ($1, $2), ($3, $4)";
    db.execute(ins_mr, &[1.into(), "ab".into(), 2.into(), "ąęćż".into()]).unwrap();
    db.execute(ins_mr, &[3.into(), "cd  ".into(), 4.into(), Value::Null]).unwrap();
    assert_eq!(db.execute(ins_mr, &[5.into(), "toolong".into(), 6.into(), "ok".into()]).unwrap_err().sqlstate(), "22001");
    check(&db, &[("SELECT id, name FROM mr ORDER BY id", "1|ab; 2|ąęćż; 3|cd  ; 4|NULL")]);

    db.check_integrity().unwrap();
}

#[test]
fn audit_090_exec_and_regex_fixes() {
    let db = Db::memory().unwrap();
    // A3 #2: execute_prepared sprawdza liczbę parametrów i Value::validate (bajt NUL)
    db.execute("CREATE TABLE ep (id INT PRIMARY KEY, s TEXT)", &[]).unwrap();
    let mut tx = db.begin().unwrap();
    let p = tx.prepare_for_batch("INSERT INTO ep VALUES ($1, $2)", &[1.into(), "ok".into()]).unwrap().unwrap();
    tx.execute_prepared(&p, "INSERT INTO ep VALUES ($1, $2)", &[1.into(), "ok".into()]).unwrap();
    assert_eq!(tx.execute_prepared(&p, "INSERT INTO ep VALUES ($1, $2)", &[2.into()]).unwrap_err().sqlstate(), "08P01");
    tx.rollback();

    let mut tx = db.begin().unwrap();
    let p = tx.prepare_for_batch("INSERT INTO ep VALUES ($1, $2)", &[1.into(), "ok".into()]).unwrap().unwrap();
    assert_eq!(tx.execute_prepared(&p, "INSERT INTO ep VALUES ($1, $2)", &[2.into(), "bad\0nul".into()]).unwrap_err().sqlstate(), "22021");
    tx.rollback();

    // A4 #5: collect_calls widzi funkcje zapisujące w indeksie tablicy po SET i w warunku ON CONFLICT
    db.execute("CREATE TABLE wt (id INT PRIMARY KEY, arr INT[])", &[]).unwrap();
    db.execute("INSERT INTO wt VALUES (1, ARRAY[1, 2])", &[]).unwrap();
    db.execute("CREATE TABLE wlog (n INT)", &[]).unwrap();
    db.execute("CREATE FUNCTION w_step() RETURNS INT VOLATILE LANGUAGE plpgsql AS $$ BEGIN INSERT INTO wlog VALUES (1); RETURN 1; END $$", &[]).unwrap();
    db.execute("UPDATE wt SET arr[w_step()] = 99 WHERE id = 1", &[]).unwrap();
    assert_eq!(db.query("SELECT count(*) FROM wlog", &[]).unwrap().next().unwrap().unwrap()[0].to_string(), "1");
    check(&db, &[("SELECT arr FROM wt WHERE id = 1", "{99,2}")]);

    // A4 #9: komentarz (?#...) przed kwantyfikatorem
    check(&db, &[("SELECT 'aaa' ~ 'a(?#comment)+'", "true")]);
    check(&db, &[("SELECT 'abc' ~ 'a(?#unclosed'", "true")]);
    db.check_integrity().unwrap();
}

/// Zwykłe zapytanie ma krótszą drogę niż to samo pod `EXPLAIN ANALYZE` (`Query::is_plain`): liczba wierszy i błędy muszą być te same,
/// a `LIMIT` i `OFFSET` mają wybrać dokładnie wycinek pełnego wyniku.
#[test]
fn plain_queries_match_the_general_path() {
    let db = Db::memory().unwrap();
    for sql in [
        "CREATE DOMAIN small AS integer CHECK (VALUE < 1000)",
        "CREATE TABLE t (id bigint PRIMARY KEY, a integer, b text, c small, d varchar(20), e bigint, f numeric)",
        "INSERT INTO t SELECT i, i % 7, CASE WHEN i % 5 = 0 THEN NULL ELSE repeat('ż', i % 90) END, i % 300, 'x' || i, i * 9007199254740993 - 4611686018427387904, i / 3.0 FROM generate_series(1, 900) i",
        "INSERT INTO t VALUES (-9223372036854775808, -2147483648, '', -1, '', 9223372036854775807, NULL), (9223372036854775807, 2147483647, 'z', NULL, NULL, -9223372036854775808, 0)",
        "CREATE TABLE empty (x integer)",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    let run = |sql: &str| -> Result<Vec<String>, String> {
        let rows = db.query(sql, &[]).map_err(|e| e.to_string())?;
        rows.map(|r| r.map(|r| format!("{:?}", r.values())).map_err(|e| e.to_string())).collect()
    };
    for sql in [
        "SELECT * FROM t",
        "SELECT a, d FROM t",
        "SELECT d, a, a + 1, upper(b) FROM t WHERE c > 20",
        "SELECT * FROM t ORDER BY b NULLS FIRST, id",
        "SELECT id FROM t ORDER BY id DESC",
        "SELECT a, count(*), sum(e::numeric) FROM t GROUP BY a ORDER BY a",
        "SELECT id, row_number() OVER (PARTITION BY a ORDER BY id) FROM t",
        "SELECT t.id, u.d FROM t JOIN t u ON u.id = t.a ORDER BY 1",
        "SELECT t.id, u.d FROM t LEFT JOIN t u ON u.id = t.c WHERE t.a = 3 ORDER BY 1",
        "SELECT DISTINCT a FROM t ORDER BY a",
        "SELECT DISTINCT ON (a) a, id FROM t ORDER BY a, id DESC",
        "SELECT id, generate_series(1, a) FROM t WHERE a BETWEEN 0 AND 3 ORDER BY id",
        "SELECT a FROM t UNION SELECT c FROM t ORDER BY 1",
        "SELECT * FROM (SELECT id, a FROM t) q WHERE a = 2",
        "WITH w AS (SELECT id FROM t WHERE a = 1) SELECT * FROM w, (VALUES (1), (2)) v (n)",
        "SELECT x FROM empty",
        "SELECT count(*) FROM empty",
        "SELECT 1, 'a'",
        "SELECT 1 WHERE false",
        "SELECT 10 / (a - 3) FROM t WHERE id > 0", // błąd dopiero po kilku wierszach
    ] {
        let plain = run(sql);
        assert_eq!(plain, run(&format!("{sql} LIMIT 1000000 OFFSET 0")), "{sql}");
        for (limit, offset) in [(0, 0), (1, 0), (3, 2), (5, 1000), (1000, 7)] {
            let part = run(&format!("{sql} LIMIT {limit} OFFSET {offset}"));
            match &plain {
                Ok(rows) => assert_eq!(part.unwrap(), rows.iter().skip(offset).take(limit).cloned().collect::<Vec<_>>(), "{sql} LIMIT {limit} OFFSET {offset}"),
                // błąd z dalszego wiersza nie dotyczy tego, kto skończył czytać wcześniej
                Err(e) => assert!(part.as_ref().map_or_else(|p| p == e, |p| p.len() == limit), "{sql} LIMIT {limit} OFFSET {offset}: {part:?}"),
            }
        }
        let analyzed = run(&format!("EXPLAIN (ANALYZE, TIMING FALSE, SUMMARY FALSE, COSTS FALSE) {sql}"));
        match (&plain, &analyzed) {
            (Ok(rows), Ok(lines)) => assert!(lines[0].contains(&format!("rows={} ", rows.len())) || lines[0].contains(&format!("rows={}.00 ", rows.len())), "{sql}: {} for {} rows", lines[0], rows.len()),
            (a, b) => assert_eq!(a.as_ref().err(), b.as_ref().err(), "{sql}"),
        }
    }
}
