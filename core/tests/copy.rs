//! `COPY` (0.11.0, 23g1): formaty, opcje, błędy z miejscem w danych, pliki i zgodność z drogą `INSERT`.

use std::path::PathBuf;

use jadeite::{Db, Error, Result, Session, Value};

fn load(s: &Session, sql: &str, data: &str) -> Result<u64> {
    s.execute(sql, &[Value::Bytea(data.as_bytes().to_vec())])
}

/// Dane z `COPY ... TO STDOUT` i liczba wierszy.
fn dump(s: &Session, sql: &str) -> Result<(String, i64)> {
    let (mut out, mut count) = (Vec::new(), 0);
    for r in s.query(sql, &[])? {
        let r = r?;
        out.extend_from_slice(r[0].as_bytes().unwrap());
        count += r[1].as_i64().unwrap();
    }
    Ok((String::from_utf8(out).unwrap(), count))
}

fn all(s: &Session, sql: &str) -> String {
    let rows = s.query(sql, &[]).unwrap().map(|r| r.unwrap().values().iter().map(|v| v.to_string()).collect::<Vec<_>>().join("|"));
    rows.collect::<Vec<_>>().join("\n")
}

fn failed<T: std::fmt::Debug>(r: Result<T>) -> (String, String, Option<String>) {
    match r.unwrap_err() {
        Error::Sql(e) => (e.code.to_string(), e.message.clone(), e.context.clone()),
        e => panic!("{e}"),
    }
}

/// Katalog testu, kasowany na końcu.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("jadeite-copy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d.canonicalize().unwrap())
    }

    fn file(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_string()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn text_escapes_nulls_and_end_marker() {
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("CREATE TABLE t (id int PRIMARY KEY, v text, b boolean, n numeric(6,2))", &[]).unwrap();
    let data = "1\ta\\tb\\nc\\\\d\\x41\\101\\q\tt\t1.5\n2\t\\N\tf\t\\N\n3\t\t\\N\t7\n4\tx\\\ny\tt\t0\n\\.\nthis is ignored\n";
    assert_eq!(load(&s, "COPY t FROM STDIN", data).unwrap(), 4);
    assert_eq!(all(&s, "SELECT id, v, b, n FROM t"), "1|a\tb\nc\\dAAq|true|1.50\n2|NULL|false|NULL\n3||NULL|7.00\n4|x\ny|true|0.00");
    let (text, n) = dump(&s, "COPY t TO STDOUT").unwrap();
    assert_eq!((text.as_str(), n), ("1\ta\\tb\\nc\\\\dAAq\tt\t1.50\n2\t\\N\tf\t\\N\n3\t\t\\N\t7.00\n4\tx\\ny\tt\t0.00\n", 4));
    // wynik wczytuje się z powrotem bez zmian
    s.execute("CREATE TABLE u (LIKE t)", &[]).unwrap();
    assert_eq!(load(&s, "COPY u FROM STDIN", &text).unwrap(), 4);
    assert_eq!(all(&s, "SELECT count(*) FROM (TABLE t EXCEPT TABLE u) x"), "0");
    // inny separator i zapis NULL-a, starszy zapis opcji
    assert_eq!(dump(&s, "COPY t (id, v) TO STDOUT WITH DELIMITER '|' NULL 'brak'").unwrap().0, "1|a\\tb\\nc\\\\dAAq\n2|brak\n3|\n4|x\\ny\n");
    assert_eq!(dump(&s, "COPY (SELECT 'a|b' AS x, 1) TO STDOUT (DELIMITER '|', HEADER)").unwrap(), ("x|?column?\na\\|b|1\n".into(), 1));
    db.check_integrity().unwrap();
}

#[test]
fn csv_quotes_headers_and_force_options() {
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("CREATE TABLE t (a text, b text, c int)", &[]).unwrap();
    let data = "a,b,c\r\n\"x, \"\"y\"\"\",,1\r\n\"line\nbreak\",\"\",2\r\npl\"a i\"n,z,\r\n";
    assert_eq!(load(&s, "COPY t FROM STDIN WITH (FORMAT csv, HEADER match)", data).unwrap(), 3);
    assert_eq!(all(&s, "SELECT * FROM t"), "x, \"y\"|NULL|1\nline\nbreak||2\npla in|z|NULL");
    assert_eq!(dump(&s, "COPY t TO STDOUT CSV HEADER").unwrap().0, "a,b,c\n\"x, \"\"y\"\"\",,1\n\"line\nbreak\",\"\",2\npla in,z,\n");
    assert_eq!(dump(&s, "COPY t (b, c) TO STDOUT (FORMAT csv, FORCE_QUOTE (c), NULL '-')").unwrap().0, "-,\"1\"\n,\"2\"\nz,-\n");
    assert_eq!(dump(&s, "COPY (SELECT 'it''s \\ ok' AS q) TO STDOUT (FORMAT csv, QUOTE '''', ESCAPE '\\', FORCE_QUOTE *)").unwrap().0, "'it\\'s \\\\ ok'\n");
    s.execute("TRUNCATE t", &[]).unwrap();
    load(&s, "COPY t FROM STDIN (FORMAT csv, FORCE_NOT_NULL (a), FORCE_NULL (b))", ",\"\",1\n").unwrap();
    assert_eq!(all(&s, "SELECT a IS NULL, b IS NULL FROM t"), "false|true");
    // jedno pole `\.` jest daną, a `COPY TO` bierze je w cudzysłów
    s.execute("CREATE TABLE one (x text)", &[]).unwrap();
    assert_eq!(load(&s, "COPY one FROM STDIN CSV", "\\.\n\n\"\"\nk\n").unwrap(), 4);
    assert_eq!(dump(&s, "COPY one TO STDOUT CSV").unwrap().0, "\"\\.\"\n\n\"\"\nk\n");
    let e = failed(load(&s, "COPY t FROM STDIN (FORMAT csv, HEADER match)", "a,x,c\n"));
    assert_eq!((e.0.as_str(), e.1.as_str()), ("22P04", "column name mismatch in header line field 2: got \"x\", expected \"b\""));
    assert_eq!(e.2.as_deref(), Some("COPY t, line 1: \"a,x,c\""));
    assert_eq!(load(&s, "COPY one FROM STDIN (FORMAT csv, HEADER 2)", "1\n2\n3\n").unwrap(), 1);
}

#[test]
fn json_output() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let q = "(SELECT * FROM (VALUES (1, 'a\"b', ARRAY[1,2]), (2, NULL, NULL)) v(id, t, l))";
    assert_eq!(dump(&s, &format!("COPY {q} TO STDOUT (FORMAT json)")).unwrap().0, "{\"id\":1,\"t\":\"a\\\"b\",\"l\":[1,2]}\n{\"id\":2,\"t\":null,\"l\":null}\n");
    assert_eq!(
        dump(&s, &format!("COPY {q} TO STDOUT (FORMAT json, FORCE_ARRAY)")).unwrap(),
        ("[\n {\"id\":1,\"t\":\"a\\\"b\",\"l\":[1,2]}\n,{\"id\":2,\"t\":null,\"l\":null}\n]\n".into(), 2)
    );
    assert_eq!(dump(&s, "COPY (SELECT 1 WHERE false) TO STDOUT (FORMAT json, FORCE_ARRAY)").unwrap().0, "[\n]\n");
    assert_eq!(dump(&s, "COPY (SELECT 1 WHERE false) TO STDOUT").unwrap(), (String::new(), 0));
}

#[test]
fn bad_data_names_its_place() {
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("CREATE TABLE t (a int, b varchar(3))", &[]).unwrap();
    for (options, data, code, message, context) in [
        ("", "1\tx\n2\n", "22P04", "missing data for column \"b\"", "COPY t, line 2: \"2\""),
        ("", "1\tx\ty\n", "22P04", "extra data after last expected column", "COPY t, line 1: \"1\tx\ty\""),
        ("", "1\tx\nz\ty\n", "22P02", "invalid input syntax for type integer: \"z\"", "COPY t, line 2, column a: \"z\""),
        ("", "1\tabcd\n", "22001", "value too long for type character varying(3)", "COPY t, line 1, column b: \"abcd\""),
        ("", "1\tx\n2\ty\r\n", "22P04", "literal carriage return found in data", "COPY t, line 2: \"2\ty\""),
        ("", "1\tx\r\n2\ty\n", "22P04", "literal newline found in data", "COPY t, line 2: \"2\ty\""),
        ("", "1\tx\\.\n", "22P04", "end-of-copy marker is not alone on its line", "COPY t, line 1: \"1\tx\""),
        ("", "1\t\\xff\n", "22021", "invalid byte sequence for encoding \"UTF8\": 0xff", "COPY t, line 1: \"1\t\\xff\""),
        ("", "1\t\\0\n", "22021", "invalid byte sequence for encoding \"UTF8\": 0x00", "COPY t, line 1: \"1\t\\0\""),
        ("CSV", "1,\"x\n", "22P04", "unterminated CSV quoted field", "COPY t, line 1: \"1,\"x\n\""),
    ] {
        let e = failed(load(&s, &format!("COPY t FROM STDIN {options}"), data));
        assert_eq!((e.0.as_str(), e.1.as_str()), (code, message), "{data:?}");
        // liczba linii liczy też linie w środku cudzysłowu
        if options.is_empty() {
            assert_eq!(e.2.as_deref(), Some(context), "{data:?}");
        }
    }
    let raw = s.execute("COPY t FROM STDIN", &[Value::Bytea(b"1\t\xc3\x28\n".to_vec())]);
    assert_eq!(failed(raw).1, "invalid byte sequence for encoding \"UTF8\": 0xc3");
    assert_eq!(all(&s, "SELECT count(*) FROM t"), "0", "nieudane COPY niczego nie zostawia");
    assert_eq!(failed(s.execute("COPY t FROM STDIN", &[])).0, "0A000");
}

#[test]
fn bad_values_can_be_skipped() {
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("CREATE DOMAIN small AS int CHECK (VALUE < 10)", &[]).unwrap();
    s.execute("CREATE TABLE t (a int, b small)", &[]).unwrap();
    let data = "1\t1\nx\t2\n3\t30\n4\t4\n";
    let (n, notices) = jadeite::collect_notices(|| load(&s, "COPY t FROM STDIN (ON_ERROR ignore, LOG_VERBOSITY verbose)", data).unwrap());
    assert_eq!(n, 2);
    let texts: Vec<_> = notices.iter().map(|n| n.message.as_str()).collect();
    assert_eq!(texts, [
        "skipping row due to data type incompatibility at line 2 for column \"a\": \"x\"",
        "skipping row due to data type incompatibility at line 3 for column \"b\": \"30\"",
        "2 rows were skipped due to data type incompatibility",
    ]);
    assert_eq!(load(&s, "COPY t FROM STDIN (ON_ERROR set_null)", data).unwrap(), 4);
    assert_eq!(all(&s, "SELECT * FROM t"), "1|1\n4|4\n1|1\nNULL|2\n3|NULL\n4|4");
    assert_eq!(failed(load(&s, "COPY t FROM STDIN (ON_ERROR ignore, REJECT_LIMIT 1)", data)).1, "skipped more than REJECT_LIMIT (1) rows due to data type incompatibility");
    assert_eq!(failed(load(&s, "COPY t FROM STDIN", data)).0, "22P02");
    assert_eq!(failed(load(&s, "COPY t FROM STDIN", "3\t30\n")).0, "23514");
}

#[test]
fn rows_take_the_same_path_as_insert() {
    let db = Db::memory().unwrap();
    let s = db.session();
    let run = |sql: &str| s.execute(sql, &[]).unwrap();
    run("CREATE TABLE p (id int PRIMARY KEY)");
    run("INSERT INTO p VALUES (1), (2)");
    run("CREATE TABLE log (n int GENERATED ALWAYS AS IDENTITY, m text)");
    run("CREATE TABLE t (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, p int REFERENCES p, v int DEFAULT 7 CHECK (v > 0), d int GENERATED ALWAYS AS (v * 2) STORED, u text UNIQUE)");
    run("CREATE FUNCTION bi() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.v = 99 THEN RETURN NULL; END IF; NEW.v := NEW.v + 1; RETURN NEW; END $$");
    run("CREATE FUNCTION af() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log (m) SELECT TG_LEVEL || ':' || count(*) FROM fresh; RETURN NULL; END $$");
    run("CREATE FUNCTION ar() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log (m) VALUES (NEW.id || ':' || NEW.d); RETURN NULL; END $$");
    run("CREATE TRIGGER a BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION bi()");
    run("CREATE TRIGGER b AFTER INSERT ON t REFERENCING NEW TABLE AS fresh FOR EACH STATEMENT EXECUTE FUNCTION af()");
    run("CREATE TRIGGER c AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION ar()");
    // wiersz z 99 pomija wyzwalacz, a z 50 – warunek WHERE
    assert_eq!(load(&s, "COPY t (p, v, u) FROM STDIN WHERE v <> 50", "1\t1\ta\n2\t99\tb\n1\t50\tc\n\\N\t3\t\\N\n").unwrap(), 2);
    // numer IDENTITY zużywa też wiersz odrzucony, jak w PostgreSQL
    assert_eq!(all(&s, "SELECT id, p, v, d, u FROM t"), "1|1|2|4|a\n4|NULL|4|8|NULL");
    assert_eq!(all(&s, "SELECT m FROM log ORDER BY n"), "1:4\n4:8\nSTATEMENT:2");
    // dane dla IDENTITY ALWAYS są przyjmowane bez OVERRIDING
    assert_eq!(load(&s, "COPY t (id, u) FROM STDIN (DEFAULT '\\D')", "10\tx\n").unwrap(), 1);
    assert_eq!(load(&s, "COPY t (id, v, u) FROM STDIN (DEFAULT '\\D')", "\\D\t\\D\ty\n").unwrap(), 1);
    assert_eq!(all(&s, "SELECT id, v, u FROM t WHERE u IN ('x', 'y') ORDER BY id"), "5|8|y\n10|8|x");
    for (data, code) in [("3\t1\tz\n", "23503"), ("1\t-5\tz\n", "23514"), ("1\t1\ta\n", "23505")] {
        assert_eq!(failed(load(&s, "COPY t (p, v, u) FROM STDIN", data)).0, code);
    }
    assert_eq!(failed(load(&s, "COPY t (id, v, u) FROM STDIN (DEFAULT 'u')", "1\t1\tu\n")).1, "unexpected default marker in COPY data");
    assert_eq!(dump(&s, "COPY t TO STDOUT").unwrap().0, "1\t1\t2\ta\n4\t\\N\t4\t\\N\n5\t\\N\t8\ty\n10\t\\N\t8\tx\n");
    db.check_integrity().unwrap();
}

#[test]
fn wrong_targets_and_options() {
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("CREATE TABLE t (a int, b int GENERATED ALWAYS AS (a) STORED)", &[]).unwrap();
    s.execute("CREATE VIEW v AS SELECT a FROM t", &[]).unwrap();
    for (sql, code) in [
        ("COPY nope FROM STDIN", "42P01"),
        ("COPY v FROM STDIN", "42809"),
        ("COPY v TO STDOUT", "42809"),
        ("COPY t (x) TO STDOUT", "42703"),
        ("COPY t (a, a) TO STDOUT", "42701"),
        ("COPY t (b) FROM STDIN", "42P10"),
        ("COPY t FROM STDIN WHERE b > 1", "42P10"),
        ("COPY t FROM STDIN WHERE a IN (SELECT 1)", "0A000"),
        ("COPY t FROM STDIN WHERE a = $1", "0A000"),
        ("COPY t TO STDOUT WHERE a > 1", "42601"),
        ("COPY (SELECT 1) FROM STDIN", "42601"),
        ("COPY (DELETE FROM t) TO STDOUT", "0A000"),
        ("COPY t FROM PROGRAM 'ls'", "0A000"),
        ("COPY t FROM STDIN (FORMAT xml)", "22023"),
        ("COPY t FROM STDIN (FORMAT binary)", "0A000"),
        ("COPY t FROM STDIN (FORMAT csv, FORMAT csv)", "42601"),
        ("COPY t FROM STDIN (nope)", "42601"),
        ("COPY t FROM STDIN (DELIMITER 'ab')", "0A000"),
        ("COPY t FROM STDIN (DELIMITER 'a')", "22023"),
        ("COPY t FROM STDIN (QUOTE 'x')", "0A000"),
        ("COPY t FROM STDIN (FORMAT csv, FORCE_QUOTE *)", "0A000"),
        ("COPY t TO STDOUT (FORMAT csv, FORCE_QUOTE (z))", "42703"),
        ("COPY t (a) TO STDOUT (FORMAT csv, FORCE_QUOTE (b))", "42P10"),
        ("COPY t FROM STDIN (REJECT_LIMIT 5)", "22023"),
        ("COPY t FROM STDIN (ENCODING 'LATIN2')", "0A000"),
        ("COPY t FROM STDIN (ENCODING 'nothing')", "22023"),
        ("COPY t FROM STDIN (NULL 'a', DEFAULT 'a')", "0A000"),
        ("COPY t TO STDOUT (HEADER match)", "0A000"),
        ("COPY t TO ''", "22023"),
    ] {
        let data = [Value::Bytea(b"1\n".to_vec())];
        let params = if sql.contains("FROM STDIN") { &data[..] } else { &[] };
        let r = if sql.contains("STDOUT") { s.query(sql, params).map(|r| r.count() as u64) } else { s.execute(sql, params) };
        assert_eq!(failed(r).0, code, "{sql}");
    }
}

#[test]
fn files() {
    let dir = Dir::new("files");
    let path = dir.file("base.jdt");
    let db = Db::open(&path).unwrap();
    let s = db.session();
    s.execute("CREATE TABLE t (id int PRIMARY KEY, v text)", &[]).unwrap();
    s.execute("INSERT INTO t SELECT i, 'wartość ' || i FROM generate_series(1, 20000) i", &[]).unwrap();
    let file = dir.file("t.csv");
    assert_eq!(s.execute(&format!("COPY t TO '{file}' CSV HEADER"), &[]).unwrap(), 20000);
    assert_eq!(s.execute("COPY (SELECT * FROM t WHERE id <= 3) TO $1 CSV HEADER", &[file.as_str().into()]).unwrap(), 3, "istniejący plik jest zastępowany");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "id,v\n1,wartość 1\n2,wartość 2\n3,wartość 3\n");
    s.execute(&format!("COPY t TO '{file}'"), &[]).unwrap();
    let mut tx = s.begin().unwrap();
    tx.execute("TRUNCATE t", &[]).unwrap();
    assert_eq!(tx.execute(&format!("COPY t FROM '{file}'"), &[]).unwrap(), 20000);
    assert_eq!(tx.execute(&format!("COPY (DELETE FROM t WHERE id > 5 RETURNING id) TO '{file}'"), &[]).unwrap(), 19995);
    tx.commit().unwrap();
    assert_eq!(all(&s, "SELECT count(*), max(v) FROM t"), "5|wartość 5");

    let missing = dir.file("missing.csv");
    assert_eq!(failed(s.execute(&format!("COPY t FROM '{missing}'"), &[])).0, "58P01");
    for way in ["FROM", "TO"] {
        assert_eq!(failed(s.execute(&format!("COPY t {way} '{}'", dir.0.display()), &[])).0, "42809", "katalog zamiast pliku");
    }
    // pliki bazy są nietykalne
    for sql in [format!("COPY t TO '{path}'"), format!("COPY t FROM '{path}'"), format!("COPY t TO '{path}-wal'")] {
        assert!(["42809", "42501"].contains(&failed(s.execute(&sql, &[])).0.as_str()), "{sql}");
    }
    db.check_integrity().unwrap();
}

#[test]
fn server_directory_limits_files() {
    let dir = Dir::new("server");
    let outside = Dir::new("outside");
    let db = Db::memory().unwrap();
    let s = db.session();
    s.handle().confine_to(dir.0.clone());
    s.execute("CREATE TABLE t (id int)", &[]).unwrap();
    s.execute("INSERT INTO t VALUES (1), (2)", &[]).unwrap();
    assert_eq!(s.execute("COPY t TO 'a.txt'", &[]).unwrap(), 2);
    assert_eq!(s.execute("COPY t FROM 'a.txt'", &[]).unwrap(), 2);
    assert_eq!(failed(s.execute("COPY t TO 'a.txt'", &[])).0, "58P02", "na serwerze nie zastępujemy plików");
    s.execute("RESET ALL", &[]).unwrap();
    let mut tx = s.begin().unwrap();
    assert_eq!(failed(tx.execute("COPY t TO '../b.txt'", &[])).0, "42501");
    drop(tx);
    for path in [outside.file("b.txt"), "../b.txt".into(), "x/../../b.txt".into()] {
        assert_eq!(failed(s.execute(&format!("COPY t TO '{path}'"), &[])).0, "42501", "{path}");
        assert_eq!(failed(s.execute(&format!("COPY t FROM '{path}'"), &[])).0, "42501", "{path}");
    }
}

/// Losowe teksty przechodzą przez `COPY TO` i `COPY FROM` bez zmian, w każdym formacie i z dziwnymi opcjami.
#[test]
fn random_texts_survive_a_round_trip() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let pieces = ["a", "\\", "\"", "'", ",", "\t", "\n", "\r", "\\N", "\\.", "ż", "|", " ", "N", ".", "\u{b}", "\u{8}", "\\x41"];
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("CREATE TABLE a (id int PRIMARY KEY, x text, y text)", &[]).unwrap();
    s.execute("CREATE TABLE b (LIKE a)", &[]).unwrap();
    s.execute("CREATE TABLE a1 (x text)", &[]).unwrap();
    s.execute("CREATE TABLE b1 (x text)", &[]).unwrap();
    for i in 0..3000 {
        let mut text = || match next(8) {
            0 => Value::Null,
            n => Value::Text((1..n).map(|_| pieces[next(pieces.len() as u64) as usize]).collect()),
        };
        let (x, y) = (text(), text());
        s.execute("INSERT INTO a1 VALUES ($1)", std::slice::from_ref(&x)).unwrap();
        s.execute("INSERT INTO a VALUES ($1, $2, $3)", &[i.into(), x, y]).unwrap();
    }
    for options in ["", "(DELIMITER ',')", "(NULL '')", "CSV", "CSV HEADER", "(FORMAT csv, FORCE_QUOTE *)", "(FORMAT csv, QUOTE '''', ESCAPE '\\')", "(FORMAT csv, DELIMITER '|', NULL 'N')", "(FORMAT csv, ESCAPE 'a')"] {
        for (from, to) in [("a", "b"), ("a1", "b1")] {
            // zwykły tekst z NULL-em zapisanym jako '' nie odróżnia go od pustego napisu
            let lossy = options == "(NULL '')";
            let (text, n) = dump(&s, &format!("COPY {from} TO STDOUT {options}")).unwrap();
            assert_eq!(n, 3000);
            s.execute(&format!("TRUNCATE {to}"), &[]).unwrap();
            let options = options.replace(", FORCE_QUOTE *", "");
            assert_eq!(load(&s, &format!("COPY {to} FROM STDIN {options}"), &text).unwrap(), 3000, "{options}");
            let list = if from == "a" { "id, x, y" } else { "x" };
            let list = if lossy { list.replace('x', "nullif(x, '')").replace('y', "nullif(y, '')") } else { list.into() };
            let diff = all(&s, &format!("SELECT * FROM (SELECT {list} FROM {from} EXCEPT ALL SELECT {list} FROM {to}) d LIMIT 3"));
            assert_eq!(diff, "", "{from} {options}");
        }
    }
    db.check_integrity().unwrap();
}

/// Dowolne bajty i opcje dają wiersze albo zwykły błąd SQL, nigdy panikę; po błędzie tabela jest nietknięta.
#[test]
fn random_bytes_never_panic() {
    let mut seed = 0x1234_5678_9ABC_DEF1u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("CREATE TABLE t (id int, x text DEFAULT 'd', y date)", &[]).unwrap();
    let options = [
        "",
        "CSV",
        "(FORMAT csv, HEADER match)",
        "(DELIMITER ',', NULL '')",
        "(FORMAT csv, QUOTE '''', ESCAPE '\\', DEFAULT 'D')",
        "(DEFAULT 'D', HEADER 2)",
        "(ON_ERROR ignore)",
        "(ON_ERROR set_null, FORMAT csv)",
        "(FORMAT csv, FORCE_NOT_NULL *, FORCE_NULL (x))",
    ];
    let bytes = b"0123\t\t,,\n\n\r\\\\.\"\"'DNxb-\0\xc3\xb3\xff ";
    let mut loaded = 0;
    for _ in 0..20_000 {
        let data: Vec<u8> = (0..next(30)).map(|_| bytes[next(bytes.len())]).collect();
        let columns = ["", "(x)", "(x)", "(id, x)"][next(4)];
        let sql = format!("COPY t {columns} FROM STDIN {}", options[next(options.len())]);
        match s.execute(&sql, &[Value::Bytea(data.clone())]) {
            Ok(n) => {
                assert_eq!(all(&s, "SELECT count(*) FROM t"), n.to_string(), "{sql} {data:?}");
                loaded += n;
                s.execute("TRUNCATE t", &[]).unwrap();
            }
            Err(Error::Sql(e)) => assert!(!e.code.starts_with("XX"), "{sql} {data:?}: {e:?}"),
            Err(e) => panic!("{sql} {data:?}: {e}"),
        }
        assert_eq!(all(&s, "SELECT count(*) FROM t"), "0");
    }
    assert!(loaded > 500, "{loaded}");
}
