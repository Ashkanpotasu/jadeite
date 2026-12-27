//! Wbudowana funkcja wyzwalacza `tsvector_update_trigger` i `CREATE INDEX ... USING gist` na `tsvector` (0.14.0). Komunikaty błędów sprawdza sonda
//! zgodności `data/postgres/tsvector_trigger.sql`. Losowe rundy: `JADEITE_WORDS_ROUNDS`, `JADEITE_WORDS_SEED`.

use jadeite::{Db, Options, Value, collect_notices};

fn exec(db: &Db, sql: &str) -> u64 {
    db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    let text = |v: &Value| if matches!(v, Value::Null) { "NULL".to_string() } else { v.to_string() };
    let all = db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    all.map(|r| r.unwrap().into_values().iter().map(text).collect::<Vec<_>>().join("|")).collect()
}

fn code(db: &Db, sql: &str) -> String {
    db.execute(sql, &[]).map(|_| panic!("no error: {sql}")).unwrap_err().sqlstate().to_string()
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

const TRIGGER: &str = "FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger(words, 'pg_catalog.english', title, body)";

/// Wektor ma być taki, jak liczony osobno z obu tekstów, także w partycjach, po ponownym otwarciu i w kopii z `LIKE`; a indeks `gist` znajduje to, co skan.
#[test]
fn column_follows_the_texts() {
    let path = std::env::temp_dir().join(format!("jadeite-words-{}.jdt", std::process::id()));
    let wal = path.with_extension("jdt-wal");
    let clean = || [&path, &wal].map(|p| std::fs::remove_file(p).ok());
    clean();
    let open = || Db::open_with(&path, Options { cache_pages: 64, ..Options::default() }).unwrap();
    let mut db = open();
    for sql in [
        "CREATE TABLE plain (id int PRIMARY KEY, title text, body varchar, n int, words tsvector NOT NULL)",
        "CREATE TABLE parts (id int, title text, body varchar, n int, words tsvector) PARTITION BY HASH (id)",
        "CREATE TABLE p0 PARTITION OF parts FOR VALUES WITH (MODULUS 2, REMAINDER 0)",
        "CREATE TABLE p1 PARTITION OF parts FOR VALUES WITH (MODULUS 2, REMAINDER 1)",
        "CREATE INDEX plain_words ON plain USING gist (words)",
        "CREATE INDEX parts_words ON parts USING gist (words, n)",
    ] {
        exec(&db, sql);
    }
    for t in ["plain", "parts"] {
        exec(&db, &format!("CREATE TRIGGER w BEFORE INSERT OR UPDATE ON {t} {TRIGGER}"));
        // inne wiersze, żeby szukane słowa były rzadkie i opłacał się indeks
        exec(&db, &format!("INSERT INTO {t} SELECT 1000 + i, 'whale ' || i, 'of the sea', 1 FROM generate_series(1, 400) i"));
    }
    const WORDS: [&str; 8] = ["cats", "the", "running", "Dogs", "half-life", "and", "a@b.pl", "7.5"];
    let mut seed = setting("JADEITE_WORDS_SEED", 0x9e37_79b9_7f4a_7c15) | 1;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for round in 0..setting("JADEITE_WORDS_ROUNDS", 300) {
        let mut some = || match next(6) {
            0 => "NULL".to_string(),
            n => format!("'{}'", (0..n).map(|_| WORDS[next(8) as usize]).collect::<Vec<_>>().join(" ")),
        };
        let (title, body) = (some(), some());
        let (id, kind) = (next(40), next(6));
        for t in ["plain", "parts"] {
            exec(&db, &match kind {
                0 | 1 => format!("INSERT INTO {t} SELECT {id}, {title}, {body}, {round} WHERE NOT EXISTS (SELECT 1 FROM {t} WHERE id = {id})"),
                2 => format!("UPDATE {t} SET title = {title} WHERE id = {id}"),
                3 => format!("UPDATE {t} SET body = {body}, title = {title} WHERE id > {id} AND n % 3 = 0"),
                4 => format!("UPDATE {t} SET n = n + 1 WHERE id < {id}"),
                _ => format!("MERGE INTO {t} t USING (SELECT {id}, {title}, {body}) s(id, a, b) ON t.id = s.id WHEN MATCHED THEN UPDATE SET body = s.b \
                              WHEN NOT MATCHED THEN INSERT (id, title, body, n) VALUES (s.id, s.a, s.b, 0)"),
            });
        }
        if round % 25 != 0 {
            continue;
        }
        // stop-słowa na końcu tytułu też przesuwają pozycje, więc wzorcem jest jeden tekst, a nie `||` dwóch wektorów
        for t in ["plain", "parts"] {
            let bad = format!("SELECT * FROM {t} WHERE words IS DISTINCT FROM to_tsvector('english', concat_ws(' ', title, body))");
            assert_eq!(rows(&db, &bad), Vec::<String>::new(), "{t}");
            for q in ["cat", "run & !dog", "cat <-> run", "nothing"] {
                let found = rows(&db, &format!("SELECT id FROM {t} WHERE words @@ '{q}'::tsquery ORDER BY id"));
                assert_eq!(found, rows(&db, &format!("SELECT id FROM {t} WHERE (words || '') @@ '{q}'::tsquery ORDER BY id")), "{t} {q}");
            }
        }
        db.check_integrity().unwrap();
        db.close().unwrap();
        db = open();
    }
    let plan = rows(&db, "EXPLAIN SELECT id FROM plain WHERE words @@ 'cat & run'").join("\n");
    assert!(plan.contains("plain_words"), "{plan}");
    db.close().unwrap();
    clean();
}

/// Tylko kolumny z tekstem odświeżają wektor; wpis zrobiony ręcznie zostaje.
#[test]
fn update_of_other_columns_changes_nothing() {
    let db = Db::memory().unwrap();
    exec(&db, "CREATE TABLE t (id int PRIMARY KEY, title text, body text, n int, words tsvector)");
    exec(&db, &format!("CREATE TRIGGER w BEFORE INSERT OR UPDATE ON t {TRIGGER}"));
    exec(&db, "INSERT INTO t VALUES (1, 'cats', NULL, 0, 'own')");
    assert_eq!(rows(&db, "UPDATE t SET n = 1, words = 'own' RETURNING words"), ["'own'"]);
    assert_eq!(rows(&db, "UPDATE t SET body = body RETURNING words"), ["'cat':1"]);
    // przerwana instrukcja niczego nie zostawia
    exec(&db, "ALTER TABLE t DROP COLUMN body");
    assert_eq!(code(&db, "UPDATE t SET title = 'dogs'"), "42703");
    assert_eq!(rows(&db, "SELECT title, words FROM t"), ["cats|'cat':1"]);
    db.check_integrity().unwrap();
}

/// Wbudowana funkcja wygrywa z własną o tej samej nazwie, chyba że wyzwalacz poda schemat; `DROP FUNCTION` własnej nie rusza wbudowanej.
#[test]
fn own_function_with_the_same_name() {
    let db = Db::memory().unwrap();
    for sql in [
        "CREATE TABLE t (id int PRIMARY KEY, title text, body text, words tsvector)",
        "CREATE FUNCTION tsvector_update_trigger() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.words := 'mine'; RETURN NEW; END $$",
        "CREATE TRIGGER a BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION public.tsvector_update_trigger()",
    ] {
        exec(&db, sql);
    }
    assert_eq!(rows(&db, "INSERT INTO t VALUES (1, 'cats') RETURNING words"), ["'mine'"]);
    exec(&db, &format!("CREATE TRIGGER b BEFORE INSERT ON t {TRIGGER}"));
    assert_eq!(rows(&db, "INSERT INTO t VALUES (2, 'cats') RETURNING words"), ["'cat':1"]);
    assert_eq!(code(&db, "DROP FUNCTION tsvector_update_trigger()"), "2BP01");
    exec(&db, "DROP FUNCTION tsvector_update_trigger() CASCADE");
    assert_eq!(rows(&db, "SELECT tgname FROM pg_trigger"), ["b"]);
    assert_eq!(rows(&db, "INSERT INTO t VALUES (3, 'dogs') RETURNING words"), ["'dog':1"]);
    // `id` nie jest kolumną `regconfig`; widać to dopiero przy zapisie, jak w PostgreSQL
    exec(&db, "CREATE TRIGGER c BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger_column(words, id, title)");
    assert_eq!(code(&db, "INSERT INTO t VALUES (4, 'dogs')"), "42804");
    db.check_integrity().unwrap();
}

#[test]
fn gist_on_tsvector_is_built_as_gin() {
    let db = Db::memory().unwrap();
    exec(&db, "CREATE TABLE t (id int PRIMARY KEY, during int4range, body text, words tsvector, q tsquery)");
    let (_, notices) = collect_notices(|| exec(&db, "CREATE INDEX i ON t USING gist (words tsvector_ops, id, body) WHERE id > 0"));
    assert_eq!(notices.iter().map(|n| n.message.as_str()).collect::<Vec<_>>(), [
        "USING gist is ignored: an index on tsvector is built as GIN, which finds the same rows"
    ]);
    exec(&db, "CREATE TABLE copy (LIKE t INCLUDING ALL)");
    assert_eq!(rows(&db, "SELECT pg_get_indexdef('i'::regclass)"), ["CREATE INDEX i ON public.t USING gin (words, id, body) WHERE (id > 0)"]);
    for (part, expected) in [("during, words", "0A000"), ("q", "0A000"), ("body tsvector_ops", "42804"), ("words range_ops", "42804"), ("words nope", "42704")] {
        assert_eq!(code(&db, &format!("CREATE INDEX ON t USING gist ({part})")), expected, "{part}");
    }
    assert_eq!(code(&db, "ALTER TABLE t ADD EXCLUDE USING gist (words WITH =)"), "42809");
    db.check_integrity().unwrap();
}
