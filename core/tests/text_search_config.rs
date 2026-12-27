//! Własne konfiguracje i słowniki pełnego tekstu, kolumny `regconfig` i funkcje `ts_*` (0.14.0, 26g).

use jadeite::{Db, Session};
use std::path::{Path, PathBuf};

fn run(s: &mut Session, sql: &str) {
    s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn all(s: &mut Session, list: &[&str]) {
    list.iter().for_each(|sql| run(s, sql));
}

fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    let rows = s.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows.map(|r| {
        let r = r.unwrap_or_else(|e| panic!("{sql}: {e}"));
        r.values().iter().map(|v| if v.is_null() { "NULL".into() } else { v.to_string() }).collect::<Vec<_>>().join("|")
    })
    .collect()
}

fn one(s: &mut Session, sql: &str) -> String {
    let r = rows(s, sql);
    assert_eq!(r.len(), 1, "{sql}: {r:?}");
    r[0].clone()
}

#[track_caller]
fn fails(s: &mut Session, sql: &str, code: &str, message: &str) {
    let e = if sql.starts_with("SELECT") {
        s.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map(drop).expect_err(sql)
    } else {
        s.execute(sql, &[]).expect_err(sql)
    };
    assert!(e.sqlstate() == code && e.to_string().contains(message), "{sql}: {} {e}", e.sqlstate());
}

/// Słowniki trzech rodzajów i konfiguracja `c1`, która z nich korzysta.
const SETUP: &[&str] = &[
    "CREATE TEXT SEARCH DICTIONARY pl (TEMPLATE = simple, StopWordList = 'i, oraz, ale')",
    "CREATE TEXT SEARCH DICTIONARY syn (TEMPLATE = synonym, SynonymList = 'postgres pgsql, indices index*, pg pgsql')",
    "CREATE TEXT SEARCH DICTIONARY th (TEMPLATE = thesaurus, ThesaurusList = 'supernovae stars : sn, one two three : *123', Dictionary = english_stem)",
    "CREATE TEXT SEARCH CONFIGURATION c1 (COPY = english)",
    "ALTER TEXT SEARCH CONFIGURATION c1 ALTER MAPPING FOR asciiword, word WITH syn, th, pl",
];

#[test]
fn dictionaries_and_mappings() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, SETUP);
    assert_eq!(
        one(s, "SELECT to_tsvector('c1', 'Supernovae stars i indices oraz one two four ale postgres')"),
        "'four':7 'index':3 'one':5 'pgsql':9 'sn':1 'two':6"
    );
    assert_eq!(one(s, "SELECT to_tsvector('c1', 'one two three')"), "'123':1");
    assert_eq!(one(s, "SELECT to_tsquery('c1', 'indices & oraz'), plainto_tsquery('c1', 'supernovae stars foo')"), "'index':*|'sn' & 'foo'");
    assert_eq!(rows(s, "SELECT token, dictionaries, dictionary, lexemes FROM ts_debug('c1', 'indices oraz') WHERE alias <> 'blank'"), [
        "indices|{syn,th,pl}|syn|{index}",
        "oraz|{syn,th,pl}|pl|{}",
    ]);
    // `Accept = false`: nieznane słowo idzie do następnego słownika
    all(s, &[
        "CREATE TEXT SEARCH DICTIONARY few (TEMPLATE = pg_catalog.simple, StopWordList = 'cats', Accept = false)",
        "CREATE TEXT SEARCH CONFIGURATION c2 (PARSER = default)",
    ]);
    assert_eq!(one(s, "SELECT to_tsvector('c2', 'cats dogs 12')"), "");
    run(s, "ALTER TEXT SEARCH CONFIGURATION c2 ADD MAPPING FOR asciiword WITH few, english_stem");
    assert_eq!(one(s, "SELECT to_tsvector('c2', 'cats dogs 12'), ts_lexize('few', 'cats'), ts_lexize('few', 'x')"), "'dog':2|{}|NULL");
    run(s, "ALTER TEXT SEARCH CONFIGURATION c2 ALTER MAPPING REPLACE few WITH pl");
    assert_eq!(one(s, "SELECT to_tsvector('c2', 'cats i')"), "'cats':1");
    fails(s, "ALTER TEXT SEARCH CONFIGURATION c2 DROP MAPPING FOR int", "42704", "");
    all(s, &["ALTER TEXT SEARCH CONFIGURATION c2 DROP MAPPING IF EXISTS FOR int", "ALTER TEXT SEARCH CONFIGURATION c2 DROP MAPPING FOR asciiword"]);
    assert_eq!(one(s, "SELECT to_tsvector('c2', 'cats')"), "");
    // stemmer z własną listą
    run(s, "CREATE TEXT SEARCH DICTIONARY st (TEMPLATE = snowball, Language = english, StopWordList = 'cats')");
    assert_eq!(one(s, "SELECT ts_lexize('st', 'cats'), ts_lexize('st', 'the'), ts_lexize('st', 'dogs')"), "{}|{the}|{dog}");
    run(s, "ALTER TEXT SEARCH DICTIONARY st (StopWordList)");
    assert_eq!(one(s, "SELECT ts_lexize('st', 'cats')"), "{cat}");
    db.check_integrity().unwrap();
}

#[test]
fn wrong_definitions() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, SETUP);
    for (sql, code) in [
        ("CREATE TEXT SEARCH DICTIONARY pl (TEMPLATE = simple)", "23505"),
        ("CREATE TEXT SEARCH CONFIGURATION c1 (COPY = english)", "23505"),
        ("CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = nope)", "42704"),
        ("CREATE TEXT SEARCH DICTIONARY x (StopWords = a)", "42P17"),
        ("CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = simple, Foo = 1)", "22023"),
        ("CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = simple, StopWords = '../x')", "22023"),
        ("CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = simple, StopWords = brak)", "F0000"),
        ("CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = snowball, Language = klingon)", "42704"),
        ("CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = ispell, DictFile = a, AffFile = a)", "F0000"),
        ("CREATE TEXT SEARCH CONFIGURATION x (COPY = nope)", "42704"),
        ("CREATE TEXT SEARCH CONFIGURATION x (COPY = english, PARSER = default)", "42601"),
        ("CREATE TEXT SEARCH CONFIGURATION x", "42601"),
        ("ALTER TEXT SEARCH CONFIGURATION c1 ADD MAPPING FOR word WITH simple", "23505"),
        ("ALTER TEXT SEARCH CONFIGURATION c1 ALTER MAPPING FOR nope WITH simple", "22023"),
        ("ALTER TEXT SEARCH CONFIGURATION c1 ALTER MAPPING FOR word WITH nope", "42704"),
        ("ALTER TEXT SEARCH CONFIGURATION nope RENAME TO x", "42704"),
        ("ALTER TEXT SEARCH CONFIGURATION english RENAME TO x", "0A000"),
        ("COMMENT ON TEXT SEARCH CONFIGURATION english IS 'x'", "0A000"),
        ("DROP TEXT SEARCH CONFIGURATION nope", "42704"),
        ("DROP TEXT SEARCH DICTIONARY syn", "2BP01"),
        ("CREATE TEXT SEARCH PARSER p (START = a)", "0A000"),
        ("CREATE TEXT SEARCH TEMPLATE t (LEXIZE = a)", "0A000"),
        ("CREATE TABLE r (c regclass)", "0A000"),
    ] {
        fails(s, sql, code, "");
    }
    run(s, "DROP TEXT SEARCH CONFIGURATION IF EXISTS nope, nope.x");
    db.check_integrity().unwrap();
}

/// Lista z pliku jest czytana raz, przy `CREATE` i `ALTER`; potem baza jej nie potrzebuje.
#[test]
fn lists_from_files() {
    let dir = std::env::temp_dir().join(format!("jadeite-words-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tsearch_data")).unwrap();
    let words = |name: &str, text: &str| std::fs::write(dir.join("tsearch_data").join(name), text).unwrap();
    words("moje.stop", "raz\nDwa\n");
    words("moje.syn", "pg pgsql\nindices index*\n");
    words("moje.ths", "# komentarz\nsupernovae stars : sn\n");
    words("zle.stop", "a\n");
    std::fs::write(dir.join("tsearch_data/bajty.stop"), [0xff, 0xfe, b'\n']).unwrap();
    let path = dir.join("db.jdt");
    let read = "SELECT ts_lexize('m', 'Raz'), ts_lexize('m', 'dwa'), ts_lexize('m', 'trzy'), ts_lexize('y', 'pg'), to_tsvector('c', 'supernovae stars raz')";
    {
        let db = Db::open(&path).unwrap();
        let s = &mut db.session();
        all(s, &[
            "CREATE TEXT SEARCH DICTIONARY m (TEMPLATE = simple, StopWords = moje)",
            "CREATE TEXT SEARCH DICTIONARY y (TEMPLATE = synonym, Synonyms = moje)",
            "CREATE TEXT SEARCH DICTIONARY t (TEMPLATE = thesaurus, DictFile = moje, Dictionary = simple)",
            "CREATE TEXT SEARCH CONFIGURATION c (COPY = simple)",
            "ALTER TEXT SEARCH CONFIGURATION c ALTER MAPPING FOR asciiword WITH t, m",
        ]);
        fails(s, "CREATE TEXT SEARCH DICTIONARY x (TEMPLATE = simple, StopWords = bajty)", "22021", "");
        assert_eq!(one(s, read), "{}|{}|{trzy}|{pgsql}|'sn':1");
    }
    std::fs::remove_dir_all(dir.join("tsearch_data")).unwrap();
    {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        let s = &mut db.session();
        assert_eq!(one(s, read), "{}|{}|{trzy}|{pgsql}|'sn':1");
        // zmiana innej opcji nie czyta pliku od nowa, zmiana listy tak
        run(s, "ALTER TEXT SEARCH DICTIONARY m (Accept = false)");
        assert_eq!(one(s, "SELECT ts_lexize('m', 'raz'), ts_lexize('m', 'trzy')"), "{}|NULL");
        fails(s, "ALTER TEXT SEARCH DICTIONARY m (StopWords = zle)", "F0000", "");
        assert_eq!(one(s, "SELECT dictinitoption FROM pg_ts_dict WHERE dictname = 'm'"), "stopwords = 'moje', accept = 'false'");
        db.backup_to(dir.join("copy.jdt")).unwrap();
        run(s, "DROP TEXT SEARCH CONFIGURATION c");
        run(s, "DROP TEXT SEARCH DICTIONARY m, t, y");
        db.check_integrity().unwrap();
    }
    let copy = Db::open(dir.join("copy.jdt")).unwrap();
    assert_eq!(one(&mut copy.session(), "SELECT ts_lexize('m', 'raz'), to_tsvector('c', 'supernovae stars')"), "{}|'sn':1");
    copy.check_integrity().unwrap();
    drop(copy);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn stored_expressions_follow_the_configuration() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, SETUP);
    all(s, &[
        "CREATE TABLE d (id int PRIMARY KEY, lang regconfig, body text, v tsvector GENERATED ALWAYS AS (to_tsvector('c1', body)) STORED)",
        "INSERT INTO d VALUES (1, 'c1', 'indices oraz pg'), (2, 'english', 'running cats')",
        "CREATE INDEX di ON d USING gin (to_tsvector(lang, body))",
        "CREATE INDEX dj ON d (lang)",
        "CREATE VIEW vw AS SELECT id, to_tsvector('c1', body) @@ 'pgsql' AS hit FROM d",
        "CREATE TABLE chk (b text CHECK (to_tsvector('c1', b) @@ 'pgsql'), q tsquery DEFAULT to_tsquery('c1', 'pg'), c regconfig DEFAULT 'c1')",
        "CREATE SCHEMA o",
        "ALTER TEXT SEARCH CONFIGURATION c1 RENAME TO \"Dziwna nazwa\"",
    ]);
    assert_eq!(rows(s, "SELECT * FROM vw ORDER BY id"), ["1|true", "2|false"]);
    assert_eq!(rows(s, "SELECT lang, to_tsvector(lang, body) FROM d ORDER BY id"), ["\"Dziwna nazwa\"|'index':1 'pgsql':3", "english|'cat':2 'run':1"]);
    run(s, "ALTER TEXT SEARCH CONFIGURATION \"Dziwna nazwa\" SET SCHEMA o");
    assert_eq!(rows(s, "SELECT id FROM d WHERE to_tsvector(lang, body) @@ 'pgsql'"), ["1"]);
    assert_eq!(one(s, "SELECT id FROM d WHERE lang = 'o.\"Dziwna nazwa\"'::regconfig"), "1");
    assert_eq!(rows(s, "INSERT INTO chk (b) VALUES ('pg') RETURNING *"), ["pg|'pgsql'|o.\"Dziwna nazwa\""]);
    fails(s, "INSERT INTO chk (b) VALUES ('cats')", "23514", "");
    // zmiana słownika nie przelicza zapisanych wierszy, ale nowe liczy po nowemu, a indeksy zostają zgodne
    run(s, "ALTER TEXT SEARCH DICTIONARY pl (StopWordList = 'cats')");
    run(s, "INSERT INTO d VALUES (3, 'o.\"Dziwna nazwa\"', 'oraz cats')");
    assert_eq!(one(s, "SELECT v FROM d WHERE id = 3"), "'oraz':1");
    assert_eq!(rows(s, "SELECT id FROM d WHERE to_tsvector(lang, body) @@ 'oraz' ORDER BY id"), ["1", "3"]);
    db.check_integrity().unwrap();
    fails(s, "DROP TEXT SEARCH CONFIGURATION o.\"Dziwna nazwa\"", "2BP01", "view vw");
    // wiersze z numerem usuniętej konfiguracji zepsułyby indeks
    fails(s, "DROP TEXT SEARCH CONFIGURATION o.\"Dziwna nazwa\" CASCADE", "2BP01", "because an index uses it");
    all(s, &["DROP INDEX di", "DROP TEXT SEARCH CONFIGURATION o.\"Dziwna nazwa\" CASCADE"]);
    fails(s, "SELECT * FROM vw", "42P01", "");
    assert_eq!(rows(s, "INSERT INTO chk (b) VALUES ('cats') RETURNING *"), ["cats|NULL|NULL"]);
    assert_eq!(rows(s, "SELECT id FROM d WHERE lang = 'english'::regconfig"), ["2"]);
    db.check_integrity().unwrap();
}

#[test]
fn columns_of_regconfig() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE TEXT SEARCH CONFIGURATION c1 (COPY = simple)",
        "CREATE TABLE d (id int PRIMARY KEY, lang regconfig NOT NULL DEFAULT 'c1', body text, v tsvector, a regconfig[], w regdictionary)",
        "CREATE TRIGGER tg BEFORE INSERT OR UPDATE ON d FOR EACH ROW EXECUTE FUNCTION tsvector_update_trigger_column(v, lang, body)",
        "INSERT INTO d (id, body, a, w) VALUES (1, 'the Cats', '{english,c1}', 'english_stem')",
        "INSERT INTO d (id, lang, body) VALUES (2, 'english', 'the Cats')",
    ]);
    assert_eq!(rows(s, "SELECT * FROM d ORDER BY id"), ["1|c1|the Cats|'cats':2 'the':1|{english,c1}|english_stem", "2|english|the Cats|'cat':2|NULL|NULL"]);
    // jak w PostgreSQL: wektor jest liczony od nowa dopiero, gdy instrukcja zmienia kolumnę z tekstem
    assert_eq!(rows(s, "UPDATE d SET lang = 'english' WHERE id = 1 RETURNING v, a[1]"), ["'cats':2 'the':1|english"]);
    assert_eq!(rows(s, "UPDATE d SET body = body WHERE id = 1 RETURNING v"), ["'cat':2"]);
    fails(s, "INSERT INTO d (id, lang) VALUES (3, 'nope')", "42704", "\"nope\" does not exist");
    fails(s, "DROP TEXT SEARCH CONFIGURATION c1", "2BP01", "default value for column lang");
    all(s, &[
        "CREATE TABLE k (c regconfig PRIMARY KEY)",
        "INSERT INTO k VALUES ('english'), ('simple')",
        "CREATE INDEX ON k USING gin (c)",
        "CREATE INDEX ON k USING gist (c)",
        "CREATE TABLE h (c regconfig) PARTITION BY LIST (c)",
        "CREATE TABLE h1 PARTITION OF h FOR VALUES IN ('english')",
        "INSERT INTO h VALUES ('english')",
        "CREATE VIEW v AS SELECT 'english'::regconfig AS c",
    ]);
    assert_eq!(rows(s, "SELECT min(c), max(c) = 'english'::regconfig, pg_typeof(max(c)) FROM k"), ["3748|true|oid"]);
    assert_eq!(rows(s, "SELECT DISTINCT max(c) OVER () = 'english'::regconfig FROM k"), ["true"]);
    fails(s, "INSERT INTO k VALUES ('english')", "23505", "Key (c)=(english)");
    fails(s, "INSERT INTO h VALUES ('simple')", "23514", "");
    assert_eq!(rows(s, "SELECT k.c, h.tableoid::regclass FROM k JOIN h USING (c) JOIN v USING (c)"), ["english|h1"]);
    // rzutowanie tekstu zależy od ścieżki sesji
    fails(s, "CREATE INDEX ON d (to_tsvector(body::regconfig, body))", "42P17", "");
    db.check_integrity().unwrap();
}

#[test]
fn names_follow_the_search_path() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE SCHEMA a",
        "CREATE SCHEMA b",
        "CREATE TEXT SEARCH CONFIGURATION a.c (COPY = simple)",
        "CREATE TEXT SEARCH CONFIGURATION b.c (COPY = english)",
        "SET search_path = a",
        "CREATE FUNCTION f(n text) RETURNS text LANGUAGE sql AS 'SELECT to_tsvector(''c'', ''cats'')::text || to_tsvector(n::regconfig, ''cats'')::text || n::regconfig::text'",
        "CREATE FUNCTION h(n text) RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN to_tsvector('c', 'cats')::text || to_tsvector(n::regconfig, 'cats')::text; END $$",
    ]);
    assert_eq!(one(s, "SELECT to_tsvector('c', 'cats'), 'c'::regconfig, 'b.c'::regconfig, f('c'), h('c')"), "'cats':1|c|b.c|'cats':1'cats':1c|'cats':1'cats':1");
    assert_eq!(rows(s, "SELECT to_tsvector(x::regconfig, 'cats') FROM (VALUES ('c'), ('b.c')) v(x)"), ["'cats':1", "'cat':1"]);
    run(s, "SET search_path = b, a");
    assert_eq!(one(s, "SELECT to_tsvector('c', 'cats'), 'c'::regconfig, 'a.c'::regconfig, f('c'), h('c')"), "'cat':1|c|a.c|'cat':1'cat':1c|'cat':1'cat':1");
    // widok pamięta to, co znaczyła nazwa przy tworzeniu
    all(s, &["CREATE VIEW public.v AS SELECT to_tsvector('c', 'cats') x", "SET search_path = a"]);
    assert_eq!(one(s, "SELECT x FROM public.v"), "'cat':1");
    // a nazwa, która jest dopiero danymi, znaczy to, co w sesji czytającej widok
    run(s, "CREATE VIEW public.late AS SELECT to_tsvector(x::regconfig, 'cats') AS w FROM (VALUES ('c'), ('b.c')) v(x)");
    assert_eq!(rows(s, "SELECT w FROM public.late"), ["'cats':1", "'cat':1"]);
    run(s, "SET search_path = b, a");
    assert_eq!(rows(s, "SELECT w FROM public.late"), ["'cat':1", "'cat':1"]);
    all(s, &["DROP VIEW public.late", "SET search_path = a"]);
    fails(s, "DROP SCHEMA b", "2BP01", "text search configuration b.c");
    all(s, &["DROP SCHEMA b CASCADE", "ALTER SCHEMA a RENAME TO aa", "SET search_path = aa", "CREATE TEXT SEARCH CONFIGURATION simple (COPY = english)"]);
    fails(s, "SELECT x FROM public.v", "42P01", "");
    // nazwa wbudowana wygrywa bez schematu
    assert_eq!(one(s, "SELECT to_tsvector('simple', 'cats'), to_tsvector('aa.simple', 'cats'), 'aa.simple'::regconfig"), "'cats':1|'cat':1|aa.simple");
    db.check_integrity().unwrap();
}

#[test]
fn default_configuration_of_the_session() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, SETUP);
    let q = "SELECT to_tsvector('indices the'), get_current_ts_config()";
    assert_eq!(one(s, "SHOW default_text_search_config"), "pg_catalog.english");
    assert_eq!(one(s, q), "'indic':1|english");
    fails(s, "SET default_text_search_config = 'nope'", "22023", "");
    run(s, "SET default_text_search_config = 'c1'");
    assert_eq!(one(s, q), "'index':1 'the':2|c1");
    assert_eq!(one(s, "SELECT 'indices'::text @@ 'index'::tsquery"), "true");
    assert_eq!(one(&mut db.session(), q), "'indic':1|english");
    run(s, "SET default_text_search_config = 'simple'");
    assert_eq!(one(s, q), "'indices':1 'the':2|simple");
    run(s, "RESET default_text_search_config");
    assert_eq!(one(s, q), "'indic':1|english");
    fails(s, "CREATE TABLE t (b text, v tsvector GENERATED ALWAYS AS (to_tsvector(b)) STORED)", "42P17", "");
}

#[test]
fn inspecting_functions() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    assert_eq!(rows(s, "SELECT * FROM ts_debug('english', 'The a@b.pl')"), [
        "asciiword|Word, all ASCII|The|{english_stem}|english_stem|{}",
        "blank|Space symbols| |{}|NULL|NULL",
        "email|Email address|a@b.pl|{simple}|simple|{a@b.pl}",
    ]);
    assert_eq!(one(s, "SELECT ts_debug('running')"), "(asciiword,\"Word, all ASCII\",running,{english_stem},english_stem,{run})");
    assert_eq!(rows(s, "SELECT * FROM ts_parse('default', 'foo 12') WITH ORDINALITY"), ["1|foo|1", "12| |2", "22|12|3"]);
    assert_eq!(rows(s, "SELECT * FROM ts_parse(3722, 'foo')"), ["1|foo"]);
    assert_eq!(rows(s, "SELECT * FROM ts_token_type('default') LIMIT 2"), ["1|asciiword|Word, all ASCII", "2|word|Word, all letters"]);
    assert_eq!(one(s, "SELECT ts_lexize('english_stem', 'stars'), ts_lexize('english_stem', 'a'), ts_lexize('simple', 'ABC')"), "{star}|{}|{abc}");
    fails(s, "SELECT * FROM ts_parse('nope', 'foo 12')", "42704", "");
    fails(s, "SELECT ts_lexize('nope', 'stars')", "42704", "");
    let stat = "SELECT * FROM ts_stat('SELECT to_tsvector(''simple'', x) FROM (VALUES (''a b a''), (''b c''), (NULL)) v(x)')";
    assert_eq!(rows(s, stat), ["a|1|2", "b|2|2", "c|1|1"]);
    assert_eq!(rows(s, "SELECT * FROM ts_stat(weights => 'a', query => 'SELECT ''a:1A,2B c:3''::tsvector')"), ["a|1|1"]);
    fails(s, "SELECT * FROM ts_stat('SELECT 1')", "22023", "must return one tsvector column");
    fails(s, "SELECT * FROM ts_stat('DELETE FROM x')", "0A000", "");
}

#[test]
fn rewriting_queries() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    assert_eq!(one(s, "SELECT ts_rewrite('a & b & c', 'a & c', 'x | y'), ts_rewrite('a & b', 'a', ''), ts_rewrite('a', 'a', '')"), "'b' & ( 'x' | 'y' )|'b'|");
    assert_eq!(one(s, "SELECT ts_rewrite('a <-> b & !c', 'a <-> b', 'q')"), "'q' & !'c'");
    all(s, &["CREATE TABLE al (t tsquery, s tsquery)", "INSERT INTO al VALUES ('a', 'c'), ('b', 'd|e'), (NULL, 'x'), ('q', NULL)"]);
    assert_eq!(one(s, "SELECT ts_rewrite('a & b', 'SELECT t, s FROM al')"), "'c' & ( 'd' | 'e' )");
    fails(s, "SELECT ts_rewrite('a & b', 'SELECT t FROM al')", "22023", "must return two tsquery columns");
    // zapytanie podane tekstem czyta bazę, więc wynik nie może zostać w pamięci planów
    run(s, "UPDATE al SET s = 'z' WHERE t = 'a'");
    assert_eq!(one(s, "SELECT ts_rewrite('a & b', 'SELECT t, s FROM al')"), "'z' & ( 'd' | 'e' )");
}

#[test]
fn texts_inside_json() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    assert_eq!(
        one(s, r#"SELECT to_tsvector('english', '{"a": "the fat cats", "b": ["dogs run", 5], "c": {"d": "hats"}}'::jsonb), to_tsvector('{"a": "the fat cats"}'::json)"#),
        "'cat':3 'dog':5 'fat':2 'hat':8 'run':6|'cat':3 'fat':2"
    );
    assert_eq!(
        one(s, r#"SELECT jsonb_to_tsvector('english', '{"cat": "The Fat Rats", "dog": 123, "x": true}'::jsonb, '["key","numeric","boolean"]')"#),
        "'123':9 'cat':5 'dog':7 'true':3 'x':1"
    );
    fails(s, r#"SELECT json_to_tsvector('{"a":1}', '{}')"#, "22023", "wrong flag type");
    fails(s, r#"SELECT json_to_tsvector('{"a":1}', '"foo"')"#, "22023", "wrong flag in flag array: \"foo\"");
    fails(s, r#"SELECT json_to_tsvector('{"a":1}', '[1]')"#, "22023", "not a string");
    assert_eq!(
        one(s, r#"SELECT ts_headline('english', '{"cat": "the \"fat\" cats", "n": [1, "cat"], "z": null}'::json, 'cat')"#),
        r#"{"cat":"the \"fat\" <b>cats</b>","n":[1,"<b>cat</b>"],"z":null}"#
    );
    assert_eq!(one(s, r#"SELECT ts_headline('{"z": "fat cats", "a": 1}'::jsonb, 'cat', 'StartSel=<, StopSel=>')"#), r#"{"a": 1, "z": "fat <cats>"}"#);
    // głęboki dokument nie może wyczerpać stosu
    let deep = format!("{}\"cats\"{}", "[".repeat(900), "]".repeat(900));
    assert_eq!(one(s, &format!("SELECT to_tsvector('english', '{deep}'::json), length(ts_headline('english', '{deep}'::json, 'cat')::text)")), "'cat':1|1813");
}

#[test]
fn owners_and_transactions() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, SETUP);
    all(s, &["CREATE ROLE r", "COMMENT ON TEXT SEARCH DICTIONARY pl IS 'polskie'", "SET ROLE r"]);
    fails(s, "DROP TEXT SEARCH CONFIGURATION c1", "42501", "must be owner of text search configuration c1");
    fails(s, "ALTER TEXT SEARCH DICTIONARY pl (StopWordList = 'x')", "42501", "must be owner");
    fails(s, "COMMENT ON TEXT SEARCH DICTIONARY pl IS 'x'", "42501", "must be owner");
    fails(s, "CREATE TEXT SEARCH CONFIGURATION x (COPY = simple)", "42501", "schema public");
    assert_eq!(one(s, "SELECT ts_lexize('pl', 'oraz')"), "{}");
    all(s, &["RESET ROLE", "ALTER TEXT SEARCH DICTIONARY pl OWNER TO r", "SET ROLE r", "ALTER TEXT SEARCH DICTIONARY pl (StopWordList = 'x')", "RESET ROLE"]);
    assert_eq!(one(s, "SELECT ts_lexize('pl', 'oraz'), obj_description(oid, 'pg_ts_dict'), pg_get_userbyid(dictowner) FROM pg_ts_dict WHERE dictname = 'pl'"), "{oraz}|polskie|r");
    fails(s, "DROP ROLE r", "2BP01", "");
    {
        let mut tx = s.begin().unwrap();
        let word = |tx: &mut jadeite::Transaction| tx.query("SELECT ts_lexize('pl', 'x')::text", &[]).unwrap().next().unwrap().unwrap()[0].to_string();
        tx.execute("SAVEPOINT p", &[]).unwrap();
        tx.execute("ALTER TEXT SEARCH DICTIONARY pl (StopWordList = 'y')", &[]).unwrap();
        assert_eq!(word(&mut tx), "{x}");
        tx.execute("ROLLBACK TO p", &[]).unwrap();
        assert_eq!(word(&mut tx), "{}");
        tx.execute("DROP TEXT SEARCH CONFIGURATION c1", &[]).unwrap();
        tx.rollback();
    }
    assert_eq!(one(s, "SELECT to_tsvector('c1', 'pg')"), "'pgsql':1");
    db.check_integrity().unwrap();
}

/// Losowe listy słów porównane z prostym modelem: najpierw synonimy, potem słowa pomijane, reszta małymi literami.
#[test]
fn random_word_lists_match_a_model() {
    let env = |name: &str, or: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let rounds = env("JADEITE_TEXT_ROUNDS", 60);
    let mut x = env("JADEITE_TEXT_SEED", 7).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut next = |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 11) as usize % n
    };
    const WORDS: [&str; 12] = ["ala", "ma", "kota", "żółw", "Ósmy", "a1", "the", "cats", "dom", "Łąka", "x", "źdźbło"];
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE TEXT SEARCH DICTIONARY sy (TEMPLATE = synonym, SynonymList = 'q q')",
        "CREATE TEXT SEARCH DICTIONARY st (TEMPLATE = simple)",
        "CREATE TEXT SEARCH CONFIGURATION c (COPY = simple)",
        "ALTER TEXT SEARCH CONFIGURATION c ALTER MAPPING FOR asciiword, word, numword WITH sy, st",
        "CREATE TABLE t (id int PRIMARY KEY, b text)",
        "CREATE INDEX i ON t USING gin (to_tsvector('c', b))",
    ]);
    for round in 0..rounds {
        let synonyms: Vec<(&str, &str)> = (0..1 + next(3)).map(|_| (WORDS[next(12)], WORDS[next(12)])).collect();
        let stops: Vec<&str> = (0..next(5)).map(|_| WORDS[next(12)]).collect();
        let list = synonyms.iter().map(|(a, b)| format!("{a} {b}")).collect::<Vec<_>>().join(", ");
        run(s, &format!("ALTER TEXT SEARCH DICTIONARY sy (SynonymList = '{list}')"));
        run(s, &format!("ALTER TEXT SEARCH DICTIONARY st (StopWordList = '{}')", stops.join(", ")));
        let text: Vec<&str> = (0..next(9)).map(|_| WORDS[next(12)]).collect();
        let mut expected: Vec<(String, Vec<usize>)> = Vec::new();
        for (i, w) in text.iter().enumerate() {
            let low = w.to_lowercase();
            let lexeme = match synonyms.iter().find(|(a, _)| a.to_lowercase() == low) {
                Some((_, b)) => b.to_lowercase(),
                None if stops.iter().any(|x| x.to_lowercase() == low) => continue,
                None => low,
            };
            match expected.iter_mut().find(|(l, _)| *l == lexeme) {
                Some((_, p)) => p.push(i + 1),
                None => expected.push((lexeme, vec![i + 1])),
            }
        }
        expected.sort();
        let shown = expected.iter().map(|(l, p)| format!("'{l}':{}", p.iter().map(usize::to_string).collect::<Vec<_>>().join(","))).collect::<Vec<_>>();
        let text = text.join(" ");
        assert_eq!(one(s, &format!("SELECT to_tsvector('c', '{text}')")), shown.join(" "), "round {round}: {list} / {stops:?} / {text}");
        // indeks jest budowany od nowa po każdej zmianie słownika
        run(s, &format!("INSERT INTO t VALUES ({round}, '{text}')"));
        let w = WORDS[next(12)];
        let hits = |s: &mut Session, table: &str| rows(s, &format!("SELECT id FROM {table} WHERE to_tsvector('c', b) @@ to_tsquery('simple', '{w}') ORDER BY id"));
        assert_eq!(hits(s, "t"), hits(s, "(SELECT * FROM t OFFSET 0) q"), "round {round}: {w}");
        db.check_integrity().unwrap();
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/format30_text_search.jdt")
}

/// Plik wzorcowy z konfiguracją i słownikami; uruchamiany ręcznie, raz na wersję formatu.
#[test]
#[ignore = "writes tests/data/format30_text_search.jdt"]
fn write_format30_text_search() {
    assert!(!fixture().exists(), "remove the old file first");
    let words = fixture().with_file_name("tsearch_data");
    std::fs::create_dir(&words).unwrap();
    std::fs::write(words.join("few.stop"), "raz\ndwa\n").unwrap();
    let db = Db::open(fixture()).unwrap();
    let s = &mut db.session();
    all(s, SETUP);
    all(s, &[
        "CREATE SCHEMA o",
        "CREATE TEXT SEARCH DICTIONARY o.few (TEMPLATE = simple, StopWords = few)",
        "COMMENT ON TEXT SEARCH DICTIONARY o.few IS 'from a file'",
        "CREATE TEXT SEARCH CONFIGURATION o.c2 (COPY = c1)",
        "ALTER TEXT SEARCH CONFIGURATION o.c2 ALTER MAPPING REPLACE pl WITH o.few",
        "CREATE TABLE d (id int PRIMARY KEY, lang regconfig DEFAULT 'o.c2', w regdictionary, body text)",
        "CREATE INDEX di ON d USING gin (to_tsvector(lang, body))",
        "INSERT INTO d (id, w, body) VALUES (1, 'o.few', 'raz indices pg')",
        "INSERT INTO d VALUES (2, 'english', 'simple', 'running cats')",
    ]);
    db.checkpoint().unwrap();
    std::fs::remove_dir_all(words).unwrap();
}

#[test]
fn format30_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-format30-text-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        let s = &mut db.session();
        assert_eq!(rows(s, "SELECT *, to_tsvector(lang, body) FROM d ORDER BY id"), [
            "1|o.c2|o.few|raz indices pg|'index':2 'pgsql':3",
            "2|english|simple|running cats|'cat':2 'run':1",
        ]);
        assert_eq!(rows(s, "SELECT id FROM d WHERE to_tsvector(lang, body) @@ 'pgsql'"), ["1"]);
        assert_eq!(one(s, "SELECT ts_lexize('o.few', 'dwa'), obj_description('o.few'::regdictionary, 'pg_ts_dict'), to_tsvector('c1', 'supernovae stars')"), "{}|from a file|'sn':1");
        fails(s, "DROP TEXT SEARCH DICTIONARY o.few", "2BP01", "o.c2");
    }
    std::fs::remove_file(&path).unwrap();
    let _ = std::fs::remove_file(path.with_extension("jdt-wal"));
}
