//! Rozszerzenie `pg_trgm` (0.15.0, 27e2): podobieństwo tekstów, operatory, progi i indeks `gin_trgm_ops`.

use jadeite::{Db, Options, Session, Value};

fn run(s: &mut Session, sql: &str) {
    s.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn all(s: &mut Session, list: &[&str]) {
    list.iter().for_each(|sql| run(s, sql));
}

fn try_rows(s: &Session, sql: &str) -> Result<Vec<String>, String> {
    let read = || -> jadeite::Result<Vec<String>> {
        s.query(sql, &[])?
            .map(|r| Ok(r?.values().iter().map(|v| if v.is_null() { "NULL".into() } else { v.to_string() }).collect::<Vec<_>>().join("|")))
            .collect()
    };
    read().map_err(|e| format!("{} {e}", e.sqlstate()))
}

fn rows(s: &Session, sql: &str) -> Vec<String> {
    try_rows(s, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn one(s: &Session, sql: &str) -> String {
    let r = rows(s, sql);
    assert_eq!(r.len(), 1, "{sql}: {r:?}");
    r[0].clone()
}

#[track_caller]
fn fails(s: &mut Session, sql: &str, code: &str, message: &str) {
    let e = if sql.starts_with("SELECT") { try_rows(s, sql).expect_err(sql) } else { s.execute(sql, &[]).map_err(|e| format!("{} {e}", e.sqlstate())).expect_err(sql) };
    assert!(e.starts_with(code) && e.contains(message), "{sql}: {e}");
}

fn plan(s: &Session, sql: &str) -> String {
    rows(s, &format!("EXPLAIN {sql}")).join("\n")
}

fn env(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 20) % n as u64) as usize
    }

    fn one<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }

    fn many(&mut self, list: &[&str], most: usize) -> String {
        (0..self.below(most + 1)).map(|_| self.one(list)).collect()
    }
}

#[test]
fn exists_only_after_create() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    run(s, "CREATE TABLE t (id int PRIMARY KEY, w text)");
    fails(s, "SELECT similarity('a', 'b')", "42883", "similarity");
    fails(s, "SELECT 'a'::text % 'b'::text", "42883", "text % text");
    fails(s, "CREATE INDEX t_w ON t USING gin (w gin_trgm_ops)", "42704", "gin_trgm_ops");
    fails(s, "CREATE INDEX t_w ON t USING gist (w gist_trgm_ops)", "42704", "gist_trgm_ops");
    run(s, "CREATE EXTENSION pg_trgm");
    assert_eq!(one(s, "SELECT similarity('word', 'two words'), 'word' % 'two words', 'word' <-> 'two words', 7 % 4"), "0.36363637|true|0.6363636|3");
    assert_eq!(one(s, "SELECT 'word' <% 'two words', 'two words' %> 'word', 'word' <<-> 'two words', 'two words' <->> 'word'"), "true|true|0.19999999|0.19999999");
    assert_eq!(one(s, "SELECT 'word' <<% 'two words', 'two words' %>> 'word', 'word' <<<-> 'two words', 'two words' <->>> 'word'"), "true|true|0.4285714|0.4285714");
    assert_eq!(one(s, "SELECT show_trgm('Łoś 1'), show_trgm('--')"), "{\"  1\",\"  ł\",\" 1 \",\" ło\",\"oś \",łoś}|{}");
    assert_eq!(one(s, "SELECT count(*) FROM pg_depend WHERE refobjid = (SELECT oid FROM pg_extension WHERE extname = 'pg_trgm') AND classid = 'pg_operator'::regclass"), "10");
    assert_eq!(one(s, "SELECT opcname, opcdefault FROM pg_opclass WHERE opcname LIKE '%trgm%'"), "gin_trgm_ops|false");
    db.check_integrity().unwrap();
    run(s, "DROP EXTENSION pg_trgm");
    fails(s, "SELECT 'a' % 'b'", "42725", "%");
    assert_eq!(one(s, "SELECT count(*) FROM pg_operator WHERE oid > 16383"), "0");
    db.check_integrity().unwrap();
}

#[test]
fn thresholds() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    run(s, "CREATE EXTENSION pg_trgm");
    let similar = "SELECT 'kot' % 'kotek', 'kot' <% 'kotek', 'kot' <<% 'kotek', show_limit()";
    assert_eq!(one(s, similar), "true|true|false|0.3");
    assert_eq!(one(s, "SELECT set_limit(0.5), show_limit()"), "0.5|0.5");
    assert_eq!(one(s, similar), "false|true|false|0.5");
    assert_eq!(one(s, "SHOW pg_trgm.similarity_threshold"), "0.5");
    all(s, &["SET pg_trgm.word_similarity_threshold = 0.9", "SET pg_trgm.strict_word_similarity_threshold TO 0.2", "SET TIME ZONE 'Europe/Warsaw'"]);
    assert_eq!(one(s, similar), "false|false|true|0.5");
    // zmiana strefy nie kasuje progów, a progi strefy
    assert_eq!(one(s, "SELECT '2026-07-01 12:00Z'::timestamptz::text"), "2026-07-01 14:00:00+02");
    all(s, &["RESET TIME ZONE"]);
    assert_eq!(one(s, similar), "false|false|true|0.5");
    fails(s, "SET pg_trgm.similarity_threshold = 1.5", "22023", "1.5 is outside the valid range for parameter \"pg_trgm.similarity_threshold\" (0 .. 1)");
    fails(s, "SELECT set_limit(2)", "22023", "2 is outside the valid range");
    fails(s, "SET pg_trgm.other = 1", "42602", "pg_trgm.other");
    // druga sesja ma swoje
    assert_eq!(one(&db.session(), similar), "true|true|false|0.3");
    run(s, "RESET ALL");
    assert_eq!(one(s, similar), "true|true|false|0.3");
    {
        let mut tx = s.begin().unwrap();
        tx.execute("SET LOCAL pg_trgm.similarity_threshold = 0.6", &[]).unwrap();
        assert_eq!(tx.query("SELECT 'kot' % 'kotek'", &[]).unwrap().next().unwrap().unwrap()[0], Value::Boolean(false));
        tx.commit().unwrap();
    }
    assert_eq!(one(s, similar), "true|true|false|0.3");
    // bez sesji obowiązują wartości domyślne
    assert_eq!(db.query("SELECT 'kot' % 'kotek', show_limit()", &[]).unwrap().next().unwrap().unwrap()[0], Value::Boolean(true));
}

/// Indeks ma znaleźć dokładnie to, co odczyt całej tabeli.
#[test]
fn index_matches_full_scan() {
    let rounds = env("JADEITE_TRIGRAM_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 10 } else { 100 });
    let seed = env("JADEITE_TRIGRAM_SEED").unwrap_or(1);
    let mut r = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let db = Db::memory_with(Options { cache_pages: 64, ..Options::default() }).unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE EXTENSION pg_trgm",
        "CREATE EXTENSION citext",
        "CREATE TABLE a (id int PRIMARY KEY, w text, v varchar(60), n int, c citext)",
        "CREATE TABLE b (id int PRIMARY KEY, w text, v varchar(60), n int, c citext)",
        "CREATE INDEX a_w ON a USING gin (w gin_trgm_ops)",
        "CREATE INDEX a_wn ON a USING gin (v gin_trgm_ops, n)",
        "CREATE INDEX a_l ON a USING gin ((w || ' ' || v) gin_trgm_ops) WHERE n > 2",
        "CREATE INDEX a_c ON a USING gin (c gin_trgm_ops)",
        // wiersze, dla których indeks się opłaca
        "INSERT INTO a SELECT g, 'filler ' || md5(g::text), md5((g * 7)::text), g % 10, md5((g * 3)::text) FROM generate_series(1000, 3000) g",
        "INSERT INTO b SELECT * FROM a",
    ]);
    let letters = ["a", "b", "A", "ko", "kot", "Kot", "t", "ż", "Ż", "ſ", "s", "S", "ς", "Σ", "İ", "1", "_", " ", " ", "-", "i\u{307}", "\u{212a}", "k"];
    let patterns = ["a", "b", "ko", "kot", "Kot", "t", "ż", "ſ", "s", "S", "σ", "İ", "i\u{307}", "1", "%", "%", "_", "\\\\_", " ", "-", "K"];
    let atoms = [
        "a", "b", "kot", "Kot", "ż", "s", "S", "ſ", "K", ".", "[ab]", "[a-c]", "[^a]", "\\s", "\\w", "\\W", "\\m", "\\M", "\\y", "\\Y", "^", "$", " ", "-", "(kot|t)", "(a|)", "(?:ko)t",
        "[[:punct:]]", "[^[:alnum:]]", "(?=k)", "[ksS]", "1",
    ];
    let repeats = ["", "", "", "", "*", "+", "?", "{2}", "{1,2}", "{0}", "+?"];
    let mut used = 0;
    for round in 0..rounds {
        for _ in 0..3 {
            let (id, w, v, n, c) = (r.below(80), r.many(&letters, 7), r.many(&letters, 5), r.below(5), r.many(&letters, 4));
            let write = match r.below(5) {
                0 => format!("DELETE FROM # WHERE id = {id}"),
                1 => format!("UPDATE # SET w = '{w}' WHERE id = {id}"),
                _ => format!("INSERT INTO # VALUES ({id}, '{w}', '{v}', {n}, '{c}') ON CONFLICT (id) DO UPDATE SET w = excluded.w, v = excluded.v, n = excluded.n, c = excluded.c"),
            };
            for t in ["a", "b"] {
                run(s, &write.replacen('#', t, 1));
            }
        }
        if r.below(10) == 0 {
            run(s, &format!("SET pg_trgm.similarity_threshold = {}", [0.0, 0.1, 0.3, 0.7, 1.0][r.below(5)]));
            run(s, &format!("SET pg_trgm.word_similarity_threshold = {}", [0.0, 0.2, 0.6, 1.0][r.below(4)]));
            run(s, &format!("SET pg_trgm.strict_word_similarity_threshold = {}", [0.1, 0.5, 0.9][r.below(3)]));
        }
        let col = r.one(&["w", "v", "(w || ' ' || v)", "c"]);
        let text = r.many(&letters, 5);
        let like = r.many(&patterns, 6);
        let regex: String = (0..1 + r.below(5)).map(|_| format!("{}{}", r.one(&atoms), r.one(&repeats))).collect();
        let regex = if r.below(4) == 0 { format!("{regex}|{}", r.one(&atoms)) } else { regex };
        let mut conds = vec![
            format!("{col} = '{text}'"),
            format!("{col} LIKE E'{like}'"),
            format!("{col} ILIKE E'{like}'"),
            format!("{col} NOT LIKE E'%{like}%' AND id < 1000"),
            format!("{col} ~ '{regex}'"),
            format!("{col} ~* '{regex}'"),
            format!("{col} ~ '{regex}' OR {col} LIKE '%{text}'"),
        ];
        let plain = if col == "c" { "c::text" } else { col };
        for op in ["%", "<%", "%>", "<<%", "%>>"] {
            conds.push(format!("{plain} {op} '{text}'"));
            conds.push(format!("'{text}' {op} {plain}"));
        }
        for mut cond in conds {
            if r.below(3) == 0 {
                cond = format!("({cond}) AND n > 2");
            }
            let q = |t: &str| format!("SELECT id FROM {t} WHERE {cond} ORDER BY id");
            assert_eq!(try_rows(s, &q("a")), try_rows(s, &q("b")), "seed {seed}, round {round}: {cond}");
            used += usize::from(try_rows(s, &format!("EXPLAIN {}", q("a"))).is_ok_and(|p| p.join(" ").contains("Bitmap Index Scan")));
        }
        if round % 40 == 0 {
            db.check_integrity().unwrap();
        }
    }
    assert!(used as u64 > rounds * 3, "the index was used only {used} times");
    db.check_integrity().unwrap();
}

#[test]
fn plans_use_the_index() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE EXTENSION pg_trgm",
        "CREATE TABLE t (id int PRIMARY KEY, w text, n int)",
        "INSERT INTO t SELECT g, 'row ' || md5(g::text), g FROM generate_series(1, 5000) g",
        "INSERT INTO t VALUES (6000, 'Zażółć gęślą jaźń', 1), (6001, 'the quick brown fox', 2), (6002, 'foxes are quick', 3)",
        "CREATE INDEX t_w ON t USING gin (w gin_trgm_ops)",
    ]);
    for (cond, found) in [
        ("w LIKE '%quick%'", "6001,6002"),
        ("w LIKE '%quick br%'", "6001"),
        ("w ILIKE '%GĘŚLĄ%'", "6000"),
        ("w LIKE 'the q%'", "6001"),
        ("w ~ '(quick|slow) (brown|red)'", "6001"),
        ("w ~* 'GĘ.*JAŹ[nń]$'", "6000"),
        ("w ~ 'qui[bc]k\\s+b'", "6001"),
        ("w % 'quick fox'", "6001,6002"),
        ("'quic' <% w OR w = 'foxes are quick'", "6001,6002"),
        ("w %>> 'brown'", "6001"),
        ("w = 'foxes are quick'", "6002"),
    ] {
        let sql = format!("SELECT id FROM t WHERE {cond} ORDER BY id");
        let p = plan(s, &sql);
        assert!(p.contains("Bitmap Index Scan using t_w"), "{sql}: {p}");
        assert_eq!(rows(s, &sql).join(","), found, "{sql}");
    }
    // z takiego wzorca nie wynika żadna trójka, więc indeks nic nie da
    for cond in ["w LIKE '%ab%'", "w ~ '.*'", "w ~ 'quick|.'", "NOT w % 'quick'", "w NOT LIKE '%quick%'", "'the quick brown fox' LIKE w"] {
        let p = plan(s, &format!("SELECT id FROM t WHERE {cond}"));
        assert!(p.contains("Seq Scan"), "{cond}: {p}");
    }
    // próg 0 spełnia każdy wiersz, a plan z pamięci nie może o tym zapomnieć
    let count = |s: &Session| one(s, "SELECT count(*) FROM t WHERE w % 'quick fox'");
    assert_eq!(count(s), "2");
    run(s, "SET pg_trgm.similarity_threshold = 0");
    assert_eq!(count(s), "5003");
    run(s, "SET pg_trgm.similarity_threshold = 0.99");
    assert_eq!(count(s), "0");
    run(s, "RESET pg_trgm.similarity_threshold");
    assert_eq!(count(s), "2");
    assert_eq!(rows(s, "SELECT id FROM t ORDER BY w <-> 'quick brown', id LIMIT 2"), ["6001", "6002"]);
    // z parametrem i w złączeniu
    let param = s.query("SELECT id FROM t WHERE w % $1", &[Value::Text("quick fox".into())]).unwrap().count();
    assert_eq!(param, 2);
    assert_eq!(one(s, "SELECT count(*) FROM t a JOIN t b ON a.w % b.w WHERE b.id = 6002 AND a.id > 5999"), "2");
}

#[test]
fn index_definitions() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE SCHEMA ext",
        "CREATE EXTENSION pg_trgm SCHEMA ext",
        "CREATE TABLE t (id int PRIMARY KEY, w text, ch char(5), r int4range)",
        "CREATE INDEX t_1 ON t USING gin (w ext.gin_trgm_ops, id)",
        "CREATE INDEX t_2 ON t USING gist (w ext.gist_trgm_ops(siglen = 64), id)",
        "INSERT INTO t VALUES (1, 'abc'), (2, 'abd')",
    ]);
    assert_eq!(rows(s, "SELECT indexdef FROM pg_indexes WHERE indexname LIKE 't_%' ORDER BY 1"), [
        "CREATE INDEX t_1 ON public.t USING gin (w gin_trgm_ops, id)",
        "CREATE INDEX t_2 ON public.t USING gin (w gin_trgm_ops, id)",
        "CREATE UNIQUE INDEX t_pkey ON public.t USING btree (id)",
    ]);
    for (sql, code, message) in [
        ("CREATE INDEX x ON t USING gin (id gin_trgm_ops)", "42804", "does not accept data type integer"),
        ("CREATE INDEX x ON t USING gin (ch gin_trgm_ops)", "42804", "does not accept data type character"),
        ("CREATE INDEX x ON t USING gist (id gist_trgm_ops)", "42804", "does not accept data type integer"),
        ("CREATE INDEX x ON t USING gin (w gist_trgm_ops)", "42704", "access method \"gin\""),
        ("CREATE INDEX x ON t USING gist (w gin_trgm_ops)", "42704", "access method \"gist\""),
        ("CREATE INDEX x ON t (w gin_trgm_ops)", "42704", "access method \"btree\""),
        ("CREATE INDEX x ON t USING gist (w gist_trgm_ops(siglen = 5000))", "22023", "value 5000 out of bounds for option \"siglen\""),
        ("CREATE INDEX x ON t USING gist (w gist_trgm_ops(len = 5))", "22023", "unrecognized parameter \"len\""),
        ("CREATE INDEX x ON t USING gist (w gist_trgm_ops, r)", "0A000", "together with ranges"),
        ("ALTER TABLE t ALTER COLUMN w TYPE int USING 1", "42804", "gin_trgm_ops"),
    ] {
        fails(s, sql, code, message);
    }
    run(s, "ALTER TABLE t ADD CONSTRAINT once EXCLUDE USING gist (w gist_trgm_ops WITH =)");
    fails(s, "INSERT INTO t VALUES (3, 'abc')", "23P01", "once");
    all(s, &["ALTER TABLE t ALTER COLUMN w TYPE varchar(20)", "CREATE TABLE like_t (LIKE t INCLUDING ALL)", "VACUUM", "REINDEX TABLE t"]);
    db.check_integrity().unwrap();
}

/// Kto używa rozszerzenia, ten je trzyma: indeks, zapisane wyrażenie z operatorem i widok.
#[test]
fn dependents_and_schemas() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &["CREATE SCHEMA ext", "CREATE EXTENSION pg_trgm", "CREATE TABLE t (id int PRIMARY KEY, w text)", "CREATE INDEX t_w ON t USING gin (w gin_trgm_ops)"]);
    fails(s, "DROP EXTENSION pg_trgm", "2BP01", "cannot drop extension pg_trgm");
    fails(s, "DROP OPERATOR % (text, text)", "2BP01", "extension pg_trgm requires it");
    fails(s, "DROP OPERATOR % (text, text) CASCADE", "2BP01", "extension pg_trgm requires it");
    fails(s, "DROP FUNCTION similarity_op CASCADE", "2BP01", "extension pg_trgm requires it");
    fails(s, "CREATE INDEX t_x ON t ((w OPERATOR(public.%) 'a'))", "42P17", "IMMUTABLE");
    fails(s, "CREATE INDEX t_x ON t ((w % 'a'))", "0A000", "must be written with its schema");
    all(s, &[
        "CREATE VIEW near AS SELECT id, w <-> 'kot' AS far, similarity(w, 'kot') AS s FROM t WHERE w % 'kot'",
        "CREATE TABLE c (w text CHECK (w OPERATOR(public.<->) 'pies' > 0.1), d real DEFAULT 'a' OPERATOR(public.<->) 'b')",
        "INSERT INTO t VALUES (1, 'kotek'), (2, 'pies')",
    ]);
    let near = "SELECT * FROM near";
    assert_eq!(rows(s, near), ["1|0.57142854|0.42857143"]);
    for to in ["ext", "public", "ext"] {
        run(s, &format!("ALTER EXTENSION pg_trgm SET SCHEMA {to}"));
        assert_eq!(rows(s, near), ["1|0.57142854|0.42857143"]);
        fails(s, "INSERT INTO c VALUES ('Pies')", "23514", "c_w_check");
        db.check_integrity().unwrap();
    }
    fails(s, "SELECT 'a'::text % 'b'::text", "42883", "text % text");
    assert_eq!(one(s, "SELECT 'a' OPERATOR(ext.%) 'a'"), "true");
    run(s, "ALTER SCHEMA ext RENAME TO other");
    assert_eq!(rows(s, near), ["1|0.57142854|0.42857143"]);
    fails(s, "INSERT INTO c VALUES ('Pies')", "23514", "c_w_check");
    fails(s, "DROP SCHEMA other", "2BP01", "extension pg_trgm depends on schema other");
    run(s, "DROP EXTENSION pg_trgm CASCADE");
    run(s, "INSERT INTO c VALUES ('Pies')");
    assert_eq!(one(s, "SELECT * FROM c"), "Pies|NULL");
    assert_eq!(one(s, "SELECT count(*) FROM pg_indexes WHERE indexname = 't_w'"), "0");
    fails(s, near, "42P01", "near");
    db.check_integrity().unwrap();
    // operator użytkownika na tym samym miejscu zostaje
    all(s, &["CREATE FUNCTION same(text, text) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT $1 = $2'", "CREATE OPERATOR % (LEFTARG = text, RIGHTARG = text, FUNCTION = same)"]);
    fails(s, "CREATE EXTENSION pg_trgm", "42723", "operator % already exists");
    assert_eq!(one(s, "SELECT 'kot' % 'kotek', 'a' % 'a'"), "false|true");
    db.check_integrity().unwrap();
}

/// Błędy `ESCAPE` i składanie `İ` w `LIKE` przez indeks `gin_trgm_ops`.
#[test]
fn like_escape_and_citext_fold_with_index() {
    let db = Db::memory().unwrap();
    let s = &mut db.session();
    all(s, &[
        "CREATE EXTENSION pg_trgm",
        "CREATE EXTENSION citext",
        "CREATE TABLE t (id int PRIMARY KEY, w text, c citext)",
        "INSERT INTO t SELECT g, 'filler ' || md5(g::text), md5((g * 3)::text) FROM generate_series(1, 2000) g",
        "INSERT INTO t VALUES (3000, 'abc', 'aİb'), (3001, 'xyz', 'ai\u{307}b')",
        "CREATE INDEX t_w ON t USING gin (w gin_trgm_ops)",
        "CREATE INDEX t_c ON t USING gin (c gin_trgm_ops)",
    ]);
    fails(s, "SELECT id FROM t WHERE w LIKE 'zzzz' ESCAPE 'ab'", "22019", "invalid escape string");
    assert_eq!(rows(s, "SELECT id FROM t WHERE c = 'aİb' ORDER BY id"), ["3000", "3001"]);
    assert_eq!(rows(s, "SELECT id FROM t WHERE c = 'ai\u{307}b' ORDER BY id"), ["3000", "3001"]);
    assert_eq!(rows(s, "SELECT id FROM t WHERE c LIKE 'aİb' ORDER BY id"), rows(s, "SELECT id FROM t WHERE c || '' LIKE 'aİb' ORDER BY id"));
    assert_eq!(rows(s, "SELECT id FROM t WHERE c LIKE 'ai\u{307}b' ORDER BY id"), rows(s, "SELECT id FROM t WHERE c || '' LIKE 'ai\u{307}b' ORDER BY id"));
    db.check_integrity().unwrap();
}
