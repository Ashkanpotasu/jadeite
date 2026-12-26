//! Adresy `inet` i `cidr` oraz godzina ze strefą `timetz` (0.12.0, 24f).

use jadeite::{Db, Error, Inet, TimeTz, Value};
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
    let reads = ["SELECT", "WITH", "EXPLAIN"].iter().any(|w| sql.starts_with(w)) || sql.contains(" RETURNING ");
    if !reads {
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

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

#[test]
fn addresses_in_columns() {
    let db = db(&[
        "CREATE TABLE t (ip inet PRIMARY KEY, net cidr, list inet[], x cidr GENERATED ALWAYS AS (network(ip)) STORED, CHECK (family(ip) = 4 OR masklen(ip) > 8))",
        "INSERT INTO t VALUES ('10.1.2.3/8', '10.0.0.0/8', '{1.1.1.1,::1}'), ('10.1.2.3', '10.1/16', NULL), ('::1', '::/0', '{}')",
        "CREATE INDEX i ON t (net, ip DESC)",
        "CREATE INDEX g ON t USING gin (list)",
    ]);
    assert_eq!(rows(&db, "SELECT * FROM t"), ["10.1.2.3/8|10.0.0.0/8|{1.1.1.1,::1}|10.0.0.0/8", "10.1.2.3|10.1.0.0/16|NULL|10.1.2.3/32", "::1|::/0|{}|::1/128"]);
    assert_eq!(rows(&db, "SELECT ip FROM t WHERE ip = '10.1.2.3/32'"), ["10.1.2.3"]);
    assert_eq!(rows(&db, "SELECT ip FROM t WHERE net = inet '10.0.0.0/8'"), ["10.1.2.3/8"]);
    assert!(rows(&db, "EXPLAIN SELECT ip FROM t WHERE ip = '::1'")[0].contains("t_pkey"));
    assert_eq!(rows(&db, "SELECT ip FROM t WHERE list @> '{::1}'"), ["10.1.2.3/8"]);
    assert_eq!(rows(&db, "SELECT ip FROM t WHERE ip << '10/7'"), ["10.1.2.3/8", "10.1.2.3"]);
    // `inet` wchodzi do kolumny `cidr` bez bitów za maską, tekst z takimi bitami jest błędem
    run(&db, &["UPDATE t SET net = ip WHERE ip = '10.1.2.3/8'"]);
    assert_eq!(rows(&db, "SELECT net FROM t WHERE ip = '10.1.2.3/8'"), ["10.0.0.0/8"]);
    assert_eq!(error(&db, "UPDATE t SET net = '10.1.2.3/8'"), "22P02 invalid cidr value: \"10.1.2.3/8\" / Value has bits set to right of mask.");
    assert_eq!(error(&db, "UPDATE t SET net = 5"), "42804 column \"net\" is of type cidr but expression is of type integer");
    db.check_integrity().unwrap();
}

/// Zwykłe zapytanie z łączeniem po typach, które mogą być równe: `time` z `timetz` i `cidr` z `inet`.
#[test]
fn equal_values_of_two_types_join() {
    let db = db(&[
        "CREATE TABLE a (t time, n cidr)",
        "CREATE TABLE b (t timetz, n inet)",
        "INSERT INTO a VALUES ('10:00', '10/8'), ('11:00', '1.1.1.1')",
        "INSERT INTO b VALUES ('10:00+00', '10.0.0.0/8'), ('10:00+01', '1.1.1.1')",
    ]);
    let s = db.session();
    let count = |sql: &str| s.query(sql, &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    for index in ["", "CREATE INDEX i ON b (t)", "CREATE INDEX j ON a (t)", "CREATE INDEX k ON b (n)"] {
        if !index.is_empty() {
            run(&db, &[index]);
        }
        for (zone, stored, constant) in [("UTC", "1", "1"), ("+01", "1", "0"), ("-01", "0", "0")] {
            s.execute(&format!("SET TIME ZONE '{zone}'"), &[]).unwrap();
            assert_eq!(count("SELECT count(*) FROM a JOIN b ON a.t = b.t"), count("SELECT count(*) FROM a, b WHERE a.t::timetz = b.t"), "{index} {zone}");
            assert_eq!(count("SELECT count(*) FROM b WHERE t IN (time '10:00')"), stored, "{index} {zone}");
            assert_eq!(count("SELECT count(*) FROM a WHERE t = timetz '10:00+00'"), constant, "{index} {zone}");
        }
        assert_eq!(count("SELECT count(*) FROM a JOIN b ON a.n = b.n"), "2");
        assert_eq!(count("SELECT count(*) FROM b WHERE n = cidr '10/8'"), "1");
    }
}

/// Zapis zależny od strefy sesji nie może trafić do indeksu ani do zapisanego wyrażenia.
#[test]
fn time_with_the_zone_of_the_session() {
    let db = db(&["CREATE TABLE t (id int, a time, b timetz)", "INSERT INTO t VALUES (1, '10:00', '10:00+02')"]);
    for bad in ["((a::timetz))", "((b AT TIME ZONE 'UTC'))", "((a < b))", "((b AT LOCAL))"] {
        assert!(error(&db, &format!("CREATE INDEX i ON t ({bad})")).starts_with("42P17"), "{bad}");
    }
    run(&db, &["CREATE INDEX i ON t ((b::time))", "CREATE INDEX j ON t ((b::text))"]);
    let s = db.session();
    let one = |sql: &str| s.query(sql, &[]).unwrap().next().unwrap().unwrap()[0].to_string();
    s.execute("SET TIME ZONE '-05:30'", &[]).unwrap();
    assert_eq!(one("SELECT '10:00'::timetz"), "10:00:00+05:30");
    assert_eq!(one("SELECT b AT LOCAL FROM t"), "13:30:00+05:30");
    assert_eq!(one("SELECT timestamptz '2026-01-01 20:00+00' ::timetz"), "01:30:00+05:30");
    assert_eq!(one("SELECT time '10:00' = timetz '10:00+05:30'"), "true");
    assert_eq!(one("SELECT current_time = now()::timetz"), "true");
    for bad in ["ALTER TABLE t ADD x timetz DEFAULT '10:00'", "CREATE VIEW v AS SELECT b = '10:00' AS o FROM t"] {
        assert_eq!(s.execute(bad, &[]).unwrap_err().sqlstate(), "0A000", "{bad}");
    }
    s.execute("ALTER TABLE t ADD x timetz(0) DEFAULT '10:00:00.7+02'", &[]).unwrap();
    assert_eq!(one("SELECT x FROM t"), "10:00:01+02");
    // letni i zimowy czas: z datą w tekście liczy się ta data
    s.execute("SET TIME ZONE 'Europe/Warsaw'", &[]).unwrap();
    assert_eq!(one("SELECT ('2026-07-01 10:00'::timetz)::text || ('2026-01-01 10:00'::timetz)::text"), "10:00:00+0210:00:00+01");
}

#[test]
fn values_from_rust() {
    let db = db(&["CREATE TABLE t (i inet, c cidr, z timetz)"]);
    let ip = Inet::new("192.168.1.5".parse().unwrap(), 24).unwrap();
    assert!(Inet::new("1.1.1.1".parse().unwrap(), 33).is_none());
    let z = TimeTz { time: 3_600_000_000, offset: -7200 };
    db.execute("INSERT INTO t VALUES ($1, network($1), $2)", &[ip.into(), z.into()]).unwrap();
    let row = db.query("SELECT i, c, z FROM t WHERE i = $1 AND z = $2", &[ip.into(), z.into()]).unwrap().next().unwrap().unwrap();
    assert_eq!(row[0], Value::Inet(ip));
    let Value::Inet(net) = row[1] else { panic!("{:?}", row[1]) };
    assert_eq!((net.address().to_string(), net.prefix_len(), net.is_cidr()), ("192.168.1.0".into(), 24, true));
    assert_eq!((row[2].clone(), row[2].to_string()), (Value::TimeTz(z), "01:00:00-02".into()));
    // zła wartość z zewnątrz to błąd, a nie zapis
    assert!(db.execute("INSERT INTO t (z) VALUES ($1)", &[TimeTz { time: -1, offset: 0 }.into()]).is_err());
}

/// Tekst losowego adresu: czasem mało różnych bitów, żeby sieci się zawierały.
fn address(rng: &mut Rng, cidr: bool) -> String {
    let v6 = rng.below(3) == 0;
    let n = if v6 { 16 } else { 4 };
    let bits = rng.below(n * 8 + 1);
    let mut bytes: Vec<u8> = (0..n).map(|_| [0, 0, 255, 128, rng.below(256) as u8][rng.below(5)]).collect();
    if cidr {
        for (i, b) in bytes.iter_mut().enumerate() {
            let left = bits.saturating_sub(i * 8).min(8) as u32;
            *b &= (0xff00u32 >> left) as u8;
        }
    }
    let ip: std::net::IpAddr = if v6 { <[u8; 16]>::try_from(bytes).unwrap().into() } else { <[u8; 4]>::try_from(bytes).unwrap().into() };
    format!("{ip}/{bits}")
}

fn clock(rng: &mut Rng) -> String {
    let minutes = rng.below(1441);
    let sign = if rng.below(2) == 0 { '+' } else { '-' };
    format!("{:02}:{:02}{sign}{:02}:{:02}", minutes / 60, minutes % 60, rng.below(15), [0, 0, 30, 45][rng.below(4)])
}

/// Kolejność w indeksie, w kluczu głównym i przy sortowaniu w pamięci jest ta sama, a wyszukiwanie niczego nie gubi.
#[test]
fn keys_keep_the_order_of_values() {
    let mut rng = Rng(4711);
    for ty in ["inet", "cidr", "timetz"] {
        let mut value = || if ty == "timetz" { clock(&mut rng) } else { address(&mut rng, ty == "cidr") };
        let db = db(&[
            &format!("CREATE TABLE t (id int PRIMARY KEY, v {ty})"),
            &format!("CREATE TABLE k (v {ty}, id int, PRIMARY KEY (v, id))"),
            "CREATE TABLE plain AS SELECT * FROM t",
            "CREATE INDEX i ON t (v)",
            "CREATE INDEX j ON t (v DESC, id)",
        ]);
        for id in 0..200 {
            let v = value();
            run(&db, &[&format!("INSERT INTO t VALUES ({id}, '{v}')"), &format!("INSERT INTO k VALUES ('{v}', {id})"), &format!("INSERT INTO plain VALUES ({id}, '{v}')")]);
        }
        assert_eq!(rows(&db, "SELECT v, id FROM k"), rows(&db, "SELECT v, id FROM plain ORDER BY v, id"), "{ty}");
        assert_eq!(rows(&db, "SELECT v FROM t ORDER BY v"), rows(&db, "SELECT v FROM plain ORDER BY v"), "{ty}");
        assert_eq!(rows(&db, "SELECT v FROM t ORDER BY v DESC LIMIT 20"), rows(&db, "SELECT v FROM plain ORDER BY v DESC LIMIT 20"), "{ty}");
        for _ in 0..60 {
            let v = value();
            for op in ["=", "<", ">=", "<>"] {
                let sql = |t: &str| format!("SELECT id FROM {t} WHERE v {op} '{v}' ORDER BY id");
                assert_eq!(rows(&db, &sql("t")), rows(&db, &sql("plain")), "{ty} {op} {v}");
            }
        }
        // tekst wraca do tej samej wartości
        assert_eq!(rows(&db, &format!("SELECT count(*) FROM t WHERE v::text::{ty} IS DISTINCT FROM v")), ["0"], "{ty}");
        db.check_integrity().unwrap();
    }
}

/// Działania na sieciach porównane z modelem na bitach adresu.
#[test]
fn operators_match_bits_of_the_address() {
    let mut rng = Rng(99);
    let db = db(&[]);
    for _ in 0..1500 {
        let (a, b) = (address(&mut rng, false), address(&mut rng, false));
        let read = |s: &str| {
            let (ip, bits) = s.split_once('/').unwrap();
            let bytes = match ip.parse().unwrap() {
                std::net::IpAddr::V4(a) => a.octets().to_vec(),
                std::net::IpAddr::V6(a) => a.octets().to_vec(),
            };
            let all: Vec<bool> = bytes.iter().flat_map(|b| (0..8).map(move |i| b >> (7 - i) & 1 == 1)).collect();
            (all, bits.parse::<usize>().unwrap())
        };
        let ((x, n), (y, m)) = (read(&a), read(&b));
        let same = x.len() == y.len();
        let inside = same && n > m && x[..m] == y[..m];
        let equal = same && n == m && x[..m] == y[..m];
        let shared = same && x[..n.min(m)] == y[..n.min(m)];
        let sql = format!("SELECT x << y, x <<= y, y >> x, y >>= x, x && y, inet_same_family(x, y), network(x) = network(y) FROM (VALUES (inet '{a}', inet '{b}')) v(x, y)");
        let want = [inside, inside || equal, inside, inside || equal, shared, same, equal].map(|b| b.to_string()).join("|");
        assert_eq!(rows(&db, &sql), [want], "{a} {b}");
        if same {
            let merged = x.iter().zip(&y).take_while(|(a, b)| a == b).count().min(n).min(m);
            assert_eq!(rows(&db, &format!("SELECT masklen(inet_merge('{a}', '{b}')), inet_merge('{a}', '{b}') >>= inet '{a}'")), [format!("{merged}|true")]);
            assert_eq!(rows(&db, &format!("SELECT set_masklen(~(~x), {n}) = x, (x & y) | (x & ~y) = set_masklen(x, {}), set_masklen(broadcast(x) & netmask(x), {n}) = network(x) FROM (VALUES (inet '{a}', inet '{b}')) v(x, y)", n.max(m))), ["true|true|true"], "{a} {b}");
        }
    }
}

fn fixture() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format28_net.jdt")
}

/// Tworzy plik formatu 28 z adresami i godzinami ze strefą (uruchamiać ręcznie).
#[test]
#[ignore]
fn write_format28_net() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    run(&db, &[
        "CREATE TABLE t (i inet PRIMARY KEY, c cidr UNIQUE, z timetz, p timetz(0) UNIQUE, ia inet[], za timetz[])",
        "INSERT INTO t VALUES ('10.1.2.3/8', '10.0.0.0/8', '10:00:00.5+02', '24:00:00-03:30', '{1.1.1.1,NULL}', '{10:00+00}'), ('::ffff:1.2.3.4', '2001:db8::/32', '00:00+14', NULL, '{}', NULL),
            ('10.1.2.3', NULL, NULL, '23:00+01', NULL, NULL)",
        "CREATE INDEX t_z ON t (z DESC)",
    ]);
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format28_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-net-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    for _ in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert_eq!(rows(&db, "SELECT * FROM t"), [
            "10.1.2.3/8|10.0.0.0/8|10:00:00.5+02|24:00:00-03:30|{1.1.1.1,NULL}|{10:00:00+00}",
            "10.1.2.3|NULL|NULL|23:00:00+01|NULL|NULL",
            "::ffff:1.2.3.4|2001:db8::/32|00:00:00+14|NULL|{}|NULL",
        ]);
        assert_eq!(rows(&db, "SELECT i FROM t WHERE c = '10/8'"), ["10.1.2.3/8"]);
        assert_eq!(rows(&db, "SELECT i FROM t WHERE p > '22:00+00' ORDER BY p"), ["10.1.2.3/8"]);
        run(&db, &["UPDATE t SET z = z + interval '1 day' WHERE i = '10.1.2.3/8'", "REINDEX TABLE t"]);
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

/// Drobiazgi `timetz` znalezione porównaniem z PostgreSQL.
#[test]
fn time_zone_literals_like_postgres() {
    let db = Db::memory().unwrap();
    for (sql, want) in [
        ("SELECT (timetz '10:00+02' - time '09:00')::text", "01:00:00+02"),
        ("SELECT (time '20:00' + timetz '10:00+02')::text", "06:00:00+02"),
        ("SELECT (timetz(0) '10:00:00.5+02')::text", "10:00:01+02"),
        ("SELECT (time(0) with time zone 'T10:00:00.5+02')::text", "10:00:01+02"),
        ("SELECT (numeric(5, 2) '1.555')::text", "1.56"),
    ] {
        let rows: Vec<_> = db.query(sql, &[]).unwrap().map(Result::unwrap).collect();
        assert_eq!(rows[0][0].to_string(), want, "{sql}");
    }
    for (sql, code) in [("SELECT '10:00+16'::timetz", "22009"), ("SELECT '2024-01-01 10:00+16'::timestamptz", "22009"), ("SELECT timestamp 'T10:00'", "22007")] {
        assert_eq!(db.query(sql, &[]).err().map(|e| e.sqlstate()), Some(code), "{sql}");
    }
}

/// Adresy kart sieciowych `macaddr` i `macaddr8` (0.14.0, 26f).
#[test]
fn hardware_addresses() {
    let db = db(&[
        "CREATE TABLE d (m macaddr PRIMARY KEY, l macaddr8 UNIQUE, a macaddr[], v macaddr GENERATED ALWAYS AS (trunc(m)) STORED, EXCLUDE USING gist (m WITH =))",
        "INSERT INTO d VALUES ('08:00:2b:01:02:03', '08:00:2b:01:02:03', '{08:00:2b:01:02:03,NULL}'), ('07-00-2b-01-02-03', '08:00:2b:01:02:03:04:05', NULL)",
        "CREATE INDEX g ON d USING gin (l, a)",
        "CREATE INDEX b ON d (v DESC, l)",
    ]);
    assert_eq!(
        rows(&db, "SELECT * FROM d"),
        ["07:00:2b:01:02:03|08:00:2b:01:02:03:04:05|NULL|07:00:2b:00:00:00", "08:00:2b:01:02:03|08:00:2b:ff:fe:01:02:03|{08:00:2b:01:02:03,NULL}|08:00:2b:00:00:00"]
    );
    for text in ["08-00-2B-1-2-3", "08002b:010203", "08002b-010203", "0800.2b01.0203", "0800-2b01-0203", " 08002b010203 "] {
        assert_eq!(rows(&db, &format!("SELECT '{text}'::macaddr")), ["08:00:2b:01:02:03"]);
    }
    for text in ["08002b:0102030405", "0800.2b01.0203.0405", "08-00-2b-01-02-03-04-05"] {
        assert_eq!(rows(&db, &format!("SELECT '{text}'::macaddr8")), ["08:00:2b:01:02:03:04:05"]);
    }
    assert_eq!(rows(&db, "SELECT m FROM d WHERE m > '08:00:2b:01:02:02'"), ["08:00:2b:01:02:03"]);
    assert_eq!(rows(&db, "SELECT m FROM d WHERE l = '08:00:2b:01:02:03'"), ["08:00:2b:01:02:03"]);
    assert_eq!(rows(&db, "SELECT m FROM d WHERE a @> '{08:00:2b:01:02:03}'"), ["08:00:2b:01:02:03"]);
    assert_eq!(
        rows(&db, "SELECT m & 'ff:ff:ff:00:00:00', m | '00:00:00:00:00:ff', ~m, m::text, to_json(m), m = ANY (a), m::macaddr8, l::macaddr, pg_typeof(l) FROM d WHERE a IS NOT NULL"),
        ["08:00:2b:00:00:00|08:00:2b:01:02:ff|f7:ff:d4:fe:fd:fc|08:00:2b:01:02:03|\"08:00:2b:01:02:03\"|true|08:00:2b:ff:fe:01:02:03|08:00:2b:01:02:03|macaddr8"]
    );
    assert_eq!(rows(&db, "SELECT macaddr8_set7bit('00:34:56:ab:cd:ef'), trunc(macaddr8 '08:00:2b:01:02:03:04:05')"), ["02:34:56:ff:fe:ab:cd:ef|08:00:2b:00:00:00:00:00"]);
    // `macaddr` wchodzi do kolumny `macaddr8` i odwrotnie
    run(&db, &["UPDATE d SET (m, l) = (l, m) WHERE a IS NOT NULL"]);
    for (sql, wanted) in [
        ("SELECT '08:00:2b:01:02'::macaddr", "22P02 invalid input syntax for type macaddr: \"08:00:2b:01:02\""),
        ("SELECT '08:00:2b:01:02:103'::macaddr", "22003 invalid octet value in \"macaddr\" value: \"08:00:2b:01:02:103\""),
        ("SELECT '08-00:2b:01:02:03'::macaddr8", "22P02 invalid input syntax for type macaddr8: \"08-00:2b:01:02:03\""),
        ("INSERT INTO d (m) VALUES ('08:00:2b:01:02:03')", "23505 duplicate key value violates unique constraint \"d_pkey\" / Key (m)=(08:00:2b:01:02:03) already exists."),
    ] {
        assert_eq!(error(&db, sql), wanted, "{sql}");
    }
    assert!(error(&db, "SELECT l::macaddr FROM d WHERE a IS NULL").starts_with("22003 "));
    db.check_integrity().unwrap();
}
