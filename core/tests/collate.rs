//! `COLLATE` (0.8.0, krok 20c): sortowania ICU, porównania bez wielkości liter, zapis w pliku.

use jadeite::{Db, Error, SqlError, Value};

struct Temp {
    db: Option<Db>,
    path: std::path::PathBuf,
}

impl Temp {
    fn new(name: &str, setup: &[&str]) -> Temp {
        let path = std::env::temp_dir().join(format!("jadeite-collate-{name}-{}.jdt", std::process::id()));
        let mut t = Temp { db: None, path };
        t.clean();
        t.db = Some(Db::open(&t.path).unwrap());
        for sql in setup {
            t.run(sql);
        }
        t
    }

    fn clean(&self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(format!("{}-wal", self.path.display()));
    }

    fn db(&self) -> &Db {
        self.db.as_ref().unwrap()
    }

    fn reopen(&mut self) {
        self.db = None;
        self.db = Some(Db::open(&self.path).unwrap());
    }

    fn run(&self, sql: &str) {
        self.db().execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
        self.db().check_integrity().unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    fn show(&self, sql: &str) -> String {
        let rows = self.db().query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>());
        let rows = rows.unwrap_or_else(|e| panic!("{sql}: {e}"));
        let rows: Vec<String> =
            rows.iter().map(|r| r.values().iter().map(Value::to_string).collect::<Vec<_>>().join("|")).collect();
        rows.join(" ")
    }

    fn fetch(&self, sql: &str) -> Result<Vec<jadeite::Row>, Error> {
        if sql.starts_with("SELECT") || sql.starts_with("WITH") {
            self.db().query(sql, &[])?.collect()
        } else {
            self.db().execute(sql, &[]).map(|_| Vec::new())
        }
    }

    fn error(&self, sql: &str) -> SqlError {
        match self.fetch(sql) {
            Err(Error::Sql(e)) => *e,
            other => panic!("{sql}: {other:?}"),
        }
    }

    /// Wszystkie niezgodności naraz – łatwiej zobaczyć wspólną przyczynę.
    fn check(&self, cases: &[(&str, &str)]) {
        let mut bad = String::new();
        for (sql, want) in cases {
            let got = match self.fetch(sql) {
                Ok(rows) => rows
                    .iter()
                    .map(|r| r.values().iter().map(Value::to_string).collect::<Vec<_>>().join("|"))
                    .collect::<Vec<_>>()
                    .join(" "),
                Err(Error::Sql(e)) => format!("{} {}", e.code, e.message),
                Err(e) => e.to_string(),
            };
            if got != *want {
                bad.push_str(&format!("{sql}\n   want {want}\n   got  {got}\n"));
            }
        }
        assert!(bad.is_empty(), "\n{bad}");
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        self.db = None;
        self.clean();
    }
}

const CI: &str = "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)";
const AI: &str = "CREATE COLLATION ai (provider = icu, locale = 'und-u-ks-level1', deterministic = false)";

#[test]
fn expressions() {
    let t = Temp::new("expr", &[CI, AI, "CREATE TABLE w (id INT PRIMARY KEY, s TEXT)",
        "INSERT INTO w VALUES (1, 'zebra'), (2, 'Ala'), (3, 'ala'), (4, 'ćma'), (5, 'cma'), (6, 'żaba'), (7, 'łoś'), (8, 'los'), (9, 'Zebra'), (10, NULL)"]);
    t.check(&[
        ("SELECT 'a' = 'A' COLLATE ci", "true"),
        ("SELECT 'a' COLLATE ci <> 'A'", "false"),
        ("SELECT 'a' COLLATE \"C\" < 'B'", "false"),
        ("SELECT 'a' COLLATE \"en-x-icu\" < 'B'", "true"),
        ("SELECT 'e' = 'É' COLLATE ai, 'e' = 'É' COLLATE ci", "true|false"),
        ("SELECT 'a' COLLATE \"unicode\" = 'A'", "false"),
        ("SELECT 'a' COLLATE pg_catalog.\"pl-x-icu\" < 'B'", "true"),
        ("SELECT 'Ab' IN ('x', 'AB' COLLATE ci), 'b' COLLATE ci BETWEEN 'A' AND 'C'", "true|true"),
        ("SELECT greatest('a', 'B' COLLATE \"C\"), greatest('a', 'B' COLLATE \"en-x-icu\"), least('a' COLLATE \"en-x-icu\", 'B')", "a|B|a"),
        ("SELECT nullif('a', 'A' COLLATE ci) IS NULL, 'a' COLLATE ci IS DISTINCT FROM 'A'", "true|false"),
        ("SELECT CASE 'A' COLLATE ci WHEN 'a' THEN 1 ELSE 2 END", "1"),
        ("SELECT 'a' COLLATE ci = ANY (ARRAY['B', 'A']), 'a' COLLATE ci <> ALL (ARRAY['B', 'A'])", "true|false"),
        ("SELECT ARRAY['a'] COLLATE ci = ARRAY['A']", "true"),
        ("SELECT ('a' COLLATE ci, 1) = ('A', 1)", "true"),
        ("SELECT 'aBc' COLLATE ci LIKE 'A%c', 'aBc' COLLATE ci LIKE '_b_', 'abc' COLLATE ci LIKE 'ab'", "true|true|false"),
        ("SELECT id FROM w ORDER BY s COLLATE \"pl-x-icu\", id", "3 2 5 4 8 7 1 9 6 10"),
        ("SELECT id FROM w ORDER BY s COLLATE \"C\", id", "2 9 3 5 8 1 4 7 6 10"),
        ("SELECT id FROM w ORDER BY s COLLATE \"pl-x-icu\" DESC NULLS LAST, id LIMIT 3", "6 9 1"),
        ("SELECT count(DISTINCT s), count(DISTINCT s COLLATE ci), count(DISTINCT s COLLATE ai) FROM w", "9|7|5"),
        ("SELECT min(s COLLATE \"pl-x-icu\"), max(s COLLATE \"pl-x-icu\"), min(s), max(s) FROM w", "ala|żaba|Ala|żaba"),
        ("SELECT count(*) FROM w GROUP BY s COLLATE ci ORDER BY count(*) DESC, min(id) LIMIT 3", "2 2 1"),
        ("SELECT string_agg(s, ',' ORDER BY s COLLATE \"pl-x-icu\", id) FROM w WHERE id < 6", "ala,Ala,cma,ćma,zebra"),
        ("SELECT id, rank() OVER (ORDER BY s COLLATE ci) FROM w WHERE id < 4 ORDER BY id", "1|3 2|1 3|1"),
        ("SELECT id, count(*) OVER (PARTITION BY s COLLATE ci) FROM w WHERE id < 4 ORDER BY id", "1|1 2|2 3|2"),
        ("SELECT id FROM w WHERE s = 'ALA' COLLATE ci ORDER BY id", "2 3"),
        ("SELECT count(*) FROM w a JOIN w b ON a.s COLLATE ci = b.s", "13"),
        ("SELECT count(*) FROM w WHERE s COLLATE ci IN (SELECT upper(s) FROM w)", "9"),
        ("SELECT count(*) FROM (SELECT DISTINCT s COLLATE ci FROM w) x", "8"),
        ("SELECT replace('Hello' COLLATE \"en-x-icu\", 'l', 'L')", "HeLLo"),
        ("SELECT pg_typeof('a' COLLATE ci)", "42883 function pg_typeof(text) does not exist or is not supported"),
        // Błędy jak w PostgreSQL
        ("SELECT 1 COLLATE ci", "42804 collations are not supported by type integer"),
        ("SELECT 'a' COLLATE nope", "42704 collation \"nope\" for encoding \"UTF8\" does not exist"),
        ("SELECT 'a' COLLATE ci = 'b' COLLATE \"C\"", "42P21 collation mismatch between explicit collations \"ci\" and \"C\""),
        ("SELECT 'a' COLLATE ci ~ 'A'", "0A000 nondeterministic collations are not supported for regular expressions"),
    ]);
}

#[test]
fn columns_and_keys() {
    let mut t = Temp::new("cols", &[CI,
        "CREATE TABLE u (login TEXT COLLATE ci PRIMARY KEY, email VARCHAR(50) COLLATE ci UNIQUE, n INT, plain TEXT)",
        "INSERT INTO u VALUES ('Anna', 'Anna@X.org', 1, 'a'), ('bob', 'bob@x.org', 2, 'B'), ('CELINA', NULL, 3, 'c')",
    ]);
    for round in 0..2 {
        t.check(&[
            ("SELECT login FROM u WHERE login = 'ANNA'", "Anna"),
            ("SELECT login FROM u WHERE email = 'ANNA@x.ORG'", "Anna"),
            ("SELECT login FROM u ORDER BY login", "Anna bob CELINA"),
            ("SELECT login FROM u ORDER BY login DESC LIMIT 1", "CELINA"),
            ("SELECT login FROM u ORDER BY login COLLATE \"C\"", "Anna CELINA bob"),
            ("SELECT login FROM u WHERE login > 'ANNA' ORDER BY login", "bob CELINA"),
            ("SELECT login FROM u WHERE login > 'ANNA' COLLATE \"C\" ORDER BY login", "Anna bob CELINA"),
            ("SELECT login FROM u WHERE login = 'ANNA' COLLATE \"C\"", ""),
            ("SELECT login FROM u WHERE login IN ('BOB', 'celina') ORDER BY login", "bob CELINA"),
            ("SELECT login FROM u WHERE login LIKE 'C%'", "CELINA"),
            ("SELECT login FROM u WHERE login LIKE 'c%'", "CELINA"),
            ("INSERT INTO u VALUES ('ANNA', NULL, 0, '')", "23505 duplicate key value violates unique constraint \"u_pkey\""),
            ("INSERT INTO u VALUES ('x', 'BOB@x.org', 0, '')", "23505 duplicate key value violates unique constraint \"u_email_key\""),
            ("SELECT login FROM u WHERE plain = 'b'", ""),
            // sortowanie z kolumny wygrywa z domyślnym drugiej kolumny
            ("SELECT login FROM u WHERE login = plain || 'nna'", "Anna"),
        ]);
        if round == 0 {
            t.reopen();
        }
    }
    t.run("INSERT INTO u VALUES ('ANNA', 'new@x', 9, 'z') ON CONFLICT (login) DO UPDATE SET n = u.n + excluded.n");
    assert_eq!(t.show("SELECT login, email, n FROM u WHERE login = 'anna'"), "Anna|Anna@X.org|10");
    t.run("UPDATE u SET login = 'anna' WHERE login = 'ANNA'");
    assert_eq!(t.show("SELECT login, n FROM u ORDER BY login"), "anna|10 bob|2 CELINA|3");
    t.run("UPDATE u SET login = upper(login), email = upper(email)");
    assert_eq!(t.show("SELECT login, email FROM u ORDER BY email"), "ANNA|ANNA@X.ORG BOB|BOB@X.ORG CELINA|NULL");
    t.run("MERGE INTO u USING (VALUES ('anna', 1), ('dorota', 2)) s(l, n) ON u.login = s.l \
           WHEN MATCHED THEN UPDATE SET n = s.n WHEN NOT MATCHED THEN INSERT (login, n) VALUES (s.l, s.n)");
    assert_eq!(t.show("SELECT login, n FROM u ORDER BY login"), "ANNA|1 BOB|2 CELINA|3 dorota|2");
    t.run("DELETE FROM u WHERE login = 'Dorota'");
    t.run("VACUUM");
    t.run("REINDEX TABLE u");
    t.reopen();
    assert_eq!(t.show("SELECT login FROM u WHERE email = 'bob@X.ORG'"), "BOB");
    // zmiana sortowania przepisuje tabelę; bez COLLATE wraca domyślne, jak w PostgreSQL
    t.run("ALTER TABLE u ALTER COLUMN email TYPE TEXT");
    assert_eq!(t.show("SELECT count(*) FROM u WHERE email = 'bob@x.org'"), "0");
    t.run("INSERT INTO u VALUES ('e', 'bob@x.org', 5, '')");
    assert_eq!(t.error("ALTER TABLE u ALTER COLUMN email TYPE TEXT COLLATE ci").code, "23505");
    t.run("ALTER TABLE u ALTER COLUMN plain TYPE TEXT COLLATE ci, ADD COLUMN extra TEXT COLLATE ci DEFAULT 'Q'");
    assert_eq!(t.show("SELECT count(*) FROM u WHERE plain = 'A' AND extra = 'q'"), "1");
}

#[test]
fn indexes() {
    let t = Temp::new("idx", &[CI,
        "CREATE TABLE p (id INT PRIMARY KEY, s TEXT, c TEXT COLLATE \"pl-x-icu\")",
        "INSERT INTO p SELECT g, CASE WHEN g % 2 = 0 THEN 'Name' ELSE 'name' END || g % 500, 'x' || g FROM generate_series(1, 2000) g",
        "CREATE INDEX p_ci ON p (s COLLATE ci)",
    ]);
    let plan = |sql: &str| t.show(&format!("EXPLAIN {sql}"));
    let ci = "SELECT id FROM p WHERE s = 'NAME7' COLLATE ci";
    assert!(plan(ci).contains("p_ci"), "{}", plan(ci));
    assert_eq!(t.show(&format!("{ci} ORDER BY id")), "7 507 1007 1507");
    assert!(!plan("SELECT id FROM p WHERE s = 'name7'").contains("p_ci"));
    assert_eq!(t.show("SELECT count(*) FROM p WHERE s = 'NAME7'"), "0");
    let sorted = "SELECT id FROM p ORDER BY s COLLATE ci LIMIT 2";
    assert!(plan(sorted).contains("p_ci"), "{}", plan(sorted));
    assert!(!plan("SELECT id FROM p ORDER BY s LIMIT 2").contains("p_ci"));
    t.run("CREATE INDEX p_s ON p (s)");
    assert!(plan("SELECT id FROM p WHERE s = 'name7'").contains("p_s"));
    assert!(plan(ci).contains("p_ci"));
    // dwa deterministyczne sortowania mają tę samą równość, ale nie kolejność
    t.run("CREATE INDEX p_c ON p (c)");
    assert!(plan("SELECT id FROM p WHERE c = 'x7' COLLATE \"C\"").contains("p_c"));
    assert_eq!(t.show("SELECT id FROM p WHERE c = 'x7' COLLATE \"C\""), "7");
    assert!(!plan("SELECT id FROM p ORDER BY c COLLATE \"C\" LIMIT 2").contains("p_c"));
    assert!(!plan("SELECT id FROM p WHERE c < 'x1' COLLATE \"C\"").contains("p_c"));
    t.run("CREATE INDEX p_like ON p (c COLLATE \"C\")");
    assert_eq!(t.show("SELECT count(*) FROM p WHERE c LIKE 'x199%'"), "11");
    assert_eq!(t.error("CREATE UNIQUE INDEX q ON p (s COLLATE ci)").code, "23505");
    assert_eq!(t.error("CREATE INDEX q ON p (id COLLATE ci)").code, "42804");
    t.run("CREATE UNIQUE INDEX p_u ON p ((s || id) COLLATE ci)");
    t.run("INSERT INTO p VALUES (3001, 'NAME1', 'x')");
    assert_eq!(t.error("INSERT INTO p VALUES (1, 'x', 'x')").code, "23505");
}

#[test]
fn relations() {
    let mut t = Temp::new("rel", &[CI,
        "CREATE TABLE d (code TEXT COLLATE ci PRIMARY KEY, name TEXT)",
        "CREATE TABLE e (id INT PRIMARY KEY, dep TEXT COLLATE ci REFERENCES d ON UPDATE CASCADE ON DELETE CASCADE)",
        "INSERT INTO d VALUES ('IT', 'x'), ('Hr', 'y')",
        "INSERT INTO e VALUES (1, 'it'), (2, 'It'), (3, 'HR'), (4, NULL)",
        "CREATE VIEW v AS SELECT dep AS x, count(*) AS n FROM e GROUP BY dep",
        "CREATE MATERIALIZED VIEW m AS SELECT DISTINCT dep FROM e",
        "CREATE VIEW w AS SELECT id, dep COLLATE \"C\" AS dep FROM e",
    ]);
    assert_eq!(t.error("INSERT INTO e VALUES (5, 'nope')").code, "23503");
    assert_eq!(t.error("CREATE TABLE f (dep TEXT REFERENCES d)").code, "42P21");
    t.reopen();
    t.check(&[
        ("SELECT e.id, d.code FROM e JOIN d ON e.dep = d.code ORDER BY e.id", "1|IT 2|IT 3|Hr"),
        ("SELECT e.id, d.code FROM d JOIN e ON e.dep = d.code ORDER BY e.id", "1|IT 2|IT 3|Hr"),
        ("SELECT n FROM v WHERE x = 'IT'", "2"),
        ("SELECT count(*) FROM m WHERE dep = 'IT'", "1"),
        ("SELECT count(*) FROM w WHERE dep = 'it'", "1"),
        ("SELECT count(*) FROM (SELECT dep FROM e UNION SELECT code FROM d) q", "3"),
        ("SELECT count(*) FROM (SELECT dep FROM e INTERSECT SELECT code FROM d) q", "2"),
        ("SELECT count(*) FROM (SELECT dep FROM e EXCEPT SELECT code FROM d) q", "1"),
        ("SELECT count(*) FROM (SELECT dep FROM e UNION ALL SELECT code FROM d) q WHERE dep = 'IT'", "3"),
        ("WITH q AS (SELECT dep FROM e) SELECT count(*) FROM q a JOIN q b ON a.dep = b.dep", "5"),
        ("SELECT dep FROM e UNION SELECT dep FROM w", "42P21 collation mismatch between implicit collations \"ci\" and \"C\""),
        ("SELECT 1 FROM e JOIN w ON e.dep = w.dep", "42P22 could not determine which collation to use for string comparison"),
        ("SELECT count(*) FROM e JOIN w ON e.dep = w.dep COLLATE ci", "5"),
        ("WITH RECURSIVE r AS (SELECT 'a' COLLATE ci AS x UNION SELECT upper(x) FROM r) SELECT count(*) FROM r", "1"),
        ("SELECT count(*) FROM e WHERE EXISTS (SELECT 1 FROM d WHERE d.code = e.dep)", "3"),
        ("SELECT count(*) FROM e LEFT JOIN d USING (dep)", "42703 column \"dep\" specified in USING clause does not exist"),
    ]);
    t.run("UPDATE d SET code = 'ITT' WHERE code = 'it'");
    assert_eq!(t.show("SELECT id, dep FROM e ORDER BY id"), "1|ITT 2|ITT 3|HR 4|NULL");
    t.run("DELETE FROM d WHERE code = 'hr'");
    assert_eq!(t.show("SELECT id FROM e ORDER BY id"), "1 2 4");
    t.run("REFRESH MATERIALIZED VIEW m");
    assert_eq!(t.show("SELECT count(*) FROM m"), "2");
}

#[test]
fn collation_objects() {
    let mut t = Temp::new("obj", &[CI,
        "CREATE COLLATION IF NOT EXISTS ci (provider = icu, locale = 'en')",
        "CREATE COLLATION pl FROM \"pl-x-icu\"",
        "CREATE COLLATION num (provider = icu, locale = 'en-u-kn')",
        "CREATE TABLE a (id INT PRIMARY KEY, s TEXT COLLATE ci, k TEXT COLLATE num)",
        "CREATE INDEX a_s ON a (s)",
        "INSERT INTO a VALUES (1, 'q', 'f10'), (2, 'Q', 'f9')",
        "CREATE VIEW av AS SELECT id FROM a WHERE s = 'Q'",
    ]);
    t.reopen();
    t.check(&[
        ("SELECT k FROM a ORDER BY k", "f9 f10"),
        ("SELECT id FROM av ORDER BY id", "1 2"),
        ("SELECT column_name, collation_name FROM information_schema.columns WHERE table_name = 'a' ORDER BY ordinal_position", "id|NULL s|ci k|num"),
        ("SELECT collation_name FROM information_schema.collations WHERE collation_schema = 'public' ORDER BY 1", "ci num pl"),
    ]);
    for (sql, code) in [
        ("CREATE COLLATION ci (provider = icu, locale = 'en')", "42710"),
        ("CREATE COLLATION bad (provider = icu, locale = 'en', deterministic = 5)", "42601"),
        ("CREATE COLLATION bad (provider = libc, locale = 'en_US')", "0A000"),
        ("CREATE COLLATION bad (foo = 1)", "42601"),
        ("CREATE TABLE bad (x INT COLLATE ci)", "42804"),
        ("CREATE TABLE bad (x TEXT COLLATE nope)", "42704"),
        ("DROP COLLATION nope", "42704"),
        ("DROP COLLATION ci", "2BP01"),
        ("DROP COLLATION \"pl-x-icu\"", "2BP01"),
    ] {
        assert_eq!(t.error(sql).code, code, "{sql}");
    }
    t.run("DROP COLLATION IF EXISTS nope");
    t.run("DROP COLLATION pl");
    assert_eq!(t.error("ALTER COLLATION num RENAME TO nn").code, "0A000");
    // rollback oddaje sortowanie
    let mut tx = t.db().begin().unwrap();
    tx.execute("CREATE COLLATION tmp (provider = icu, locale = 'de')", &[]).unwrap();
    tx.execute("DROP COLLATION num CASCADE", &[]).unwrap();
    tx.rollback();
    assert_eq!(t.error("SELECT 'a' COLLATE tmp").code, "42704");
    t.run("DROP COLLATION ci CASCADE");
    t.reopen();
    assert_eq!(t.show("SELECT column_name FROM information_schema.columns WHERE table_name = 'a'"), "id k");
    assert_eq!(t.error("SELECT * FROM av").code, "42P01");
}

/// Kaskada jednej tabeli zmienia następne; stary opis nie może ich potem nadpisać.
#[test]
fn drop_collation_cascades_across_tables() {
    let mut t = Temp::new("cascade", &[CI,
        "CREATE TABLE a (k TEXT COLLATE ci PRIMARY KEY, n INT)",
        "CREATE TABLE b (id INT PRIMARY KEY, k TEXT COLLATE ci REFERENCES a, d TEXT DEFAULT upper('x' COLLATE ci), CHECK (d COLLATE ci <> 'bad'))",
        "CREATE TABLE z (id INT PRIMARY KEY, k TEXT COLLATE ci, s TEXT)",
        "CREATE INDEX z_s ON z (s) WHERE s COLLATE ci = 'x'",
        "CREATE MATERIALIZED VIEW m AS SELECT k, id FROM z",
        "CREATE MATERIALIZED VIEW zz AS SELECT k FROM a",
        "INSERT INTO a VALUES ('x', 1)",
        "INSERT INTO b (id, k) VALUES (1, 'X')",
        "INSERT INTO z VALUES (1, 'q', 'x')",
        "DROP COLLATION ci CASCADE",
    ]);
    t.reopen();
    assert_eq!(t.show("SELECT table_name, column_name FROM information_schema.columns ORDER BY table_name, ordinal_position"),
        "a|n b|id b|d z|id z|s");
    t.run("INSERT INTO b VALUES (2, 'bad')");
    t.run("INSERT INTO b (id) VALUES (3)");
    assert_eq!(t.show("SELECT id, d FROM b ORDER BY id"), "1|X 2|bad 3|NULL");
    for m in ["m", "zz"] {
        assert_eq!(t.error(&format!("SELECT * FROM {m}")).code, "42P01");
    }
}

const FIXTURE: &[&str] = &[
    CI,
    "CREATE COLLATION pl FROM \"pl-x-icu\"",
    "CREATE TABLE u (login TEXT COLLATE ci PRIMARY KEY, name VARCHAR(30) COLLATE pl, tags TEXT[] COLLATE ci, plain TEXT)",
    "INSERT INTO u SELECT 'User' || g, CASE g % 4 WHEN 0 THEN 'ćma' WHEN 1 THEN 'Cma' WHEN 2 THEN 'żaba' ELSE 'zebra' END || g, ARRAY['T' || g % 3], 'P' || g FROM generate_series(1, 60) g",
    "CREATE INDEX u_name ON u (name, login DESC)",
    "CREATE UNIQUE INDEX u_plain ON u (plain COLLATE ci)",
    "CREATE INDEX u_tags ON u (tags)",
    "CREATE INDEX u_part ON u (name) WHERE login > 'USER3'",
    "CREATE TABLE e (id INT PRIMARY KEY, login TEXT COLLATE ci REFERENCES u ON UPDATE CASCADE)",
    "INSERT INTO e VALUES (1, 'USER7'), (2, 'user8')",
    "CREATE VIEW v AS SELECT login, name COLLATE ci AS name FROM u",
    "CREATE MATERIALIZED VIEW m AS SELECT name, tags FROM u WHERE login < 'user2'",
];

fn fixture_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format23.jdt")
}

/// Plik zapisany przez wersję z formatem 23. Pilnuje też, żeby nowa wersja ICU nie zmieniła po cichu kluczy w indeksach.
#[test]
fn format23_file_opens() {
    let mut t = Temp::new("format23", &[]);
    t.db = None;
    t.clean();
    let bytes = std::fs::read(fixture_path()).unwrap();
    assert_eq!(bytes[16..20], 23u32.to_le_bytes());
    std::fs::write(&t.path, bytes).unwrap();
    t.reopen();
    t.db().check_integrity().unwrap();
    for _ in 0..2 {
        t.check(&[
            ("SELECT plain FROM u WHERE login = 'USER12'", "P12"),
            ("SELECT login FROM u WHERE plain = 'p12' COLLATE ci", "User12"),
            ("SELECT name FROM u ORDER BY name LIMIT 2", "Cma1 Cma13"),
            ("SELECT name FROM u ORDER BY name DESC LIMIT 2", "żaba6 żaba58"),
            ("SELECT count(*) FROM u WHERE name >= 'ć' AND name < 'd'", "15"),
            ("SELECT count(*) FROM u WHERE tags = '{t1}'", "20"),
            ("SELECT login FROM v WHERE name = 'ĆMA4'", "User4"),
            ("SELECT count(*) FROM m WHERE tags = '{t2}'", "3"),
        ]);
        assert_eq!(t.error("INSERT INTO u VALUES ('USER5')").code, "23505");
        assert_eq!(t.error("INSERT INTO u (login, plain) VALUES ('x', 'p5')").code, "23505");
        t.run("REINDEX DATABASE");
        t.reopen();
    }
    t.run("UPDATE u SET login = 'Nowy' WHERE login = 'user7'");
    assert_eq!(t.show("SELECT login FROM e ORDER BY id"), "Nowy user8");
}

#[test]
#[ignore]
fn write_format23_fixture() {
    let path = fixture_path();
    let _ = std::fs::remove_file(&path);
    let db = Db::open(&path).unwrap();
    for sql in FIXTURE {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}
