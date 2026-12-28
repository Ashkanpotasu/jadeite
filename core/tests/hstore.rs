//! Testy rozszerzenia `hstore` (0.15.0, 27e3): tekst, funkcje, operatory, rzutowania, indeksy B-drzewo/GIN/GiST-jako-GIN,
//! `populate_record`/`#=`, indeksowanie `h['k']`, schematy, zależności oraz losowy test modelowy wobec `BTreeMap`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::{Db, Options, Value};

fn temp(name: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("jadeite-hstore-{}-{name}-{n}.jdt", std::process::id()))
}

fn remove(p: &std::path::Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(format!("{}-wal", p.display()));
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    let rs = db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rs.map(|r| {
        let r = r.unwrap_or_else(|e| panic!("{sql}: {e}"));
        r.values()
            .iter()
            .map(|v| match v {
                Value::Null => "NULL".into(),
                Value::Boolean(b) => if *b { "t" } else { "f" }.into(),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join("|")
    })
    .collect()
}

fn err_code(db: &Db, sql: &str) -> String {
    match db.query(sql, &[]) {
        Err(e) => e.sqlstate().to_string(),
        Ok(mut rs) => match rs.next() {
            Some(Err(e)) => e.sqlstate().to_string(),
            _ => panic!("expected error for: {sql}"),
        },
    }
}

fn exec_err_code(db: &Db, sql: &str) -> String {
    match db.execute(sql, &[]) {
        Err(e) => e.sqlstate().to_string(),
        Ok(_) => panic!("expected error for: {sql}"),
    }
}

#[test]
fn hstore_parsing_formatting_and_ordering() {
    let db = Db::memory().unwrap();
    assert_eq!(exec_err_code(&db, "CREATE TABLE early (h hstore)"), "42704");
    db.execute("CREATE EXTENSION hstore", &[]).unwrap();

    // Puste, cytowanie, znaki specjalne, NULL vs "NULL", przecinek na końcu, duplikaty
    assert_eq!(rows(&db, "SELECT ''::hstore, '   '::hstore"), ["|"]);
    assert_eq!(rows(&db, r#"SELECT 'a=>1, b=>2'::hstore"#), [r#""a"=>"1", "b"=>"2""#]);
    assert_eq!(rows(&db, r#"SELECT 'a=>1,'::hstore"#), [r#""a"=>"1""#]);
    assert_eq!(rows(&db, r#"SELECT 'a=>NULL, b=>null, c=>"NULL", d=>\NULL, NULL=>1'::hstore"#), [r#""a"=>NULL, "b"=>NULL, "c"=>"NULL", "d"=>NULL, "NULL"=>"1""#]);
    assert_eq!(rows(&db, r#"SELECT ',a=>1'::hstore"#), [r#"",a"=>"1""#]);
    assert_eq!(rows(&db, r#"SELECT '"a\"b"=>"c\\d", "e,f"=>"g=>h"'::hstore"#), [r#""a\"b"=>"c\\d", "e,f"=>"g=>h""#]);
    assert_eq!(rows(&db, r#"SELECT 'a=>1, a=>2'::hstore"#), [r#""a"=>"1""#]);
    assert_eq!(rows(&db, r#"SELECT 'aa=>1, b=>2, a=>3'::hstore"#), [r#""a"=>"3", "b"=>"2", "aa"=>"1""#]);

    // Błędy składni i znak zero
    for bad in [
        "SELECT 'a'::hstore",
        "SELECT '=>1'::hstore",
        "SELECT 'a=>'::hstore",
        "SELECT 'a=>1, , b=>2'::hstore",
        "SELECT '\"unclosed=>1'::hstore",
        r#"SELECT 'a=>1\'::hstore"#,
        "SELECT 'a=>1 x'::hstore",
    ] {
        assert_eq!(err_code(&db, bad), "42601", "{bad}");
    }
    // Parametr z bajtem zero jest odrzucany kodem 22021
    assert_eq!(db.query("SELECT hstore($1, '1')", &[Value::Text("a\0".into())]).map(|_| ()).unwrap_err().sqlstate(), "22021");

    // Brak operatorów `<`, `<=`, `>`, `>=` (42883) i porządek B+drzewa `hstore_cmp` w `ORDER BY`
    for bad_cmp in [
        "SELECT ''::hstore < 'a=>1'::hstore",
        "SELECT 'a=>1'::hstore <= 'a=>2'::hstore",
        "SELECT 'a=>1'::hstore > 'a=>2'::hstore",
        "SELECT 'a=>1'::hstore >= 'a=>2'::hstore",
        "SELECT 'a=>1'::hstore BETWEEN ''::hstore AND 'b=>1'::hstore",
    ] {
        assert_eq!(err_code(&db, bad_cmp), "42883", "{bad_cmp}");
    }
    assert_eq!(rows(&db, "SELECT 'a=>1'::hstore = 'a=>1, a=>1'::hstore"), ["t"]);
    assert_eq!(
        rows(&db, "SELECT h FROM (VALUES ('a=>NULL'::hstore), ('a=>1'::hstore), (''::hstore), ('b=>0'::hstore), ('aa=>0'::hstore)) t(h) ORDER BY h"),
        ["", r#""a"=>NULL"#, r#""a"=>"1""#, r#""aa"=>"0""#, r#""b"=>"0""#]
    );
}

#[test]
fn hstore_functions_operators_casts_and_records() {
    let db = Db::memory().unwrap();
    db.execute("CREATE EXTENSION hstore", &[]).unwrap();

    // Konstruktory
    assert_eq!(rows(&db, "SELECT hstore('a', '1'), hstore('a', NULL), hstore(NULL::text, '1'), tconvert('k', 'v'), tconvert(NULL::text, 'v')"), [
        r#""a"=>"1""#.to_string() + r#"|"a"=>NULL|NULL|"k"=>"v"|NULL"#,
    ]);
    assert_eq!(rows(&db, "SELECT hstore(ARRAY['a', '1', 'b', NULL]), hstore(ARRAY[['a', '1'], ['b', '2']])"), [
        r#""a"=>"1", "b"=>NULL|"a"=>"1", "b"=>"2""#,
    ]);
    assert_eq!(rows(&db, "SELECT hstore(ARRAY['a', 'b'], ARRAY['1', NULL]), hstore(ARRAY['a', 'b'], NULL)"), [
        r#""a"=>"1", "b"=>NULL|"a"=>NULL, "b"=>NULL"#,
    ]);
    assert_eq!(rows(&db, "SELECT hstore(ARRAY[]::text[])"), [""]);
    assert_eq!(err_code(&db, "SELECT hstore(ARRAY['a'])"), "2202E");
    assert_eq!(err_code(&db, "SELECT hstore(ARRAY[NULL, '1'])"), "22004");
    assert_eq!(err_code(&db, "SELECT hstore(ARRAY['a', 'b'], ARRAY['1'])"), "2202E");
    assert_eq!(err_code(&db, "SELECT hstore(ARRAY[NULL::text], ARRAY['1'])"), "22004");

    // Operatory i funkcje
    assert_eq!(rows(&db, "SELECT 'a=>1, b=>NULL, c=>3'::hstore -> 'a', 'a=>1, b=>NULL'::hstore -> 'b', 'a=>1'::hstore -> 'z'"), ["1|NULL|NULL"]);
    assert_eq!(rows(&db, "SELECT 'a=>1, b=>2, c=>NULL'::hstore -> ARRAY['a', 'c', 'z']"), ["{1,NULL,NULL}"]);
    assert_eq!(rows(&db, "SELECT 'a=>1, b=>2'::hstore || 'b=>9, c=>3'::hstore"), [r#""a"=>"1", "b"=>"9", "c"=>"3""#]);
    assert_eq!(rows(&db, "SELECT 'a=>1, b=>NULL'::hstore ? 'b', 'a=>1'::hstore ? 'z', exist('a=>1', 'a'), isexists('a=>1', 'z')"), ["t|f|t|f"]);
    assert_eq!(rows(&db, "SELECT 'a=>1, b=>NULL'::hstore ?| ARRAY['z', 'b'], 'a=>1, b=>NULL'::hstore ?& ARRAY['a', 'b'], 'a=>1'::hstore ?& ARRAY['a', 'z']"), ["t|t|f"]);
    assert_eq!(rows(&db, "SELECT defined('a=>1, b=>NULL', 'a'), defined('a=>1, b=>NULL', 'b'), isdefined('a=>1, b=>NULL', 'z')"), ["t|f|f"]);
    assert_eq!(rows(&db, "SELECT 'a=>1, b=>NULL, c=>3'::hstore @> 'b=>NULL'::hstore, 'b=>NULL'::hstore <@ 'a=>1, b=>NULL'::hstore, 'a=>1'::hstore @> 'a=>2'::hstore"), ["t|t|f"]);
    assert_eq!(rows(&db, "SELECT 'a=>1, b=>2, c=>3'::hstore - 'b'::text, 'a=>1, b=>2, c=>3'::hstore - ARRAY['a', 'c'], 'a=>1, b=>2, c=>NULL'::hstore - 'a=>1, b=>9, c=>NULL'::hstore"), [
        r#""a"=>"1", "c"=>"3"|"b"=>"2"|"b"=>"2""#,
    ]);
    assert_eq!(rows(&db, "SELECT delete('a=>1, b=>2'::hstore, 'a'), delete('a=>1, b=>2'::hstore, ARRAY['b']), delete('a=>1, b=>2'::hstore, 'a=>1'::hstore)"), [
        r#""b"=>"2"|"a"=>"1"|"b"=>"2""#,
    ]);
    assert_eq!(rows(&db, "SELECT slice('a=>1, b=>2, c=>3'::hstore, ARRAY['c', 'a', 'z'])"), [r#""a"=>"1", "c"=>"3""#]);
    assert_eq!(rows(&db, "SELECT akeys('a=>1, b=>NULL'::hstore), avals('a=>1, b=>NULL'::hstore)"), ["{a,b}|{1,NULL}"]);
    assert_eq!(rows(&db, "SELECT %% 'a=>1, b=>NULL'::hstore, %# 'a=>1, b=>NULL'::hstore, hstore_to_array('a=>1'::hstore), hstore_to_matrix('a=>1'::hstore)"), [
        "{a,1,b,NULL}|{{a,1},{b,NULL}}|{a,1}|{{a,1}}",
    ]);
    assert_eq!(rows(&db, "SELECT k FROM skeys('a=>1, b=>2'::hstore) k ORDER BY k"), ["a", "b"]);
    assert_eq!(rows(&db, "SELECT v FROM svals('a=>1, b=>NULL'::hstore) v ORDER BY v NULLS LAST"), ["1", "NULL"]);
    assert_eq!(rows(&db, "SELECT key, value FROM each('a=>1, b=>NULL'::hstore) ORDER BY key"), ["a|1", "b|NULL"]);
    assert_eq!(rows(&db, "SELECT (each('a=>1, b=>NULL'::hstore)).key, (each('a=>1, b=>NULL'::hstore)).value"), ["a|1", "b|NULL"]);

    // Rzutowania i JSON
    assert_eq!(rows(&db, "SELECT 'a=>1, b=>NULL, c=>t, d=>f'::hstore::json, 'a=>1, b=>NULL'::hstore::jsonb"), [
        r#"{"a": "1", "b": null, "c": "t", "d": "f"}|{"a": "1", "b": null}"#,
    ]);
    assert_eq!(rows(&db, "SELECT to_json('a=>1, b=>NULL'::hstore), to_jsonb('a=>1, b=>NULL'::hstore)"), [
        r#"{"a": "1", "b": null}|{"a": "1", "b": null}"#,
    ]);
    // `hstore_to_json_loose` zachowuje zapis JSON ze spacjami PostgreSQL w kolejności par `(długość, bajty)`
    assert_eq!(rows(&db, "SELECT hstore_to_json_loose('n=>42, f=>3.5, bt=>t, bf=>f, s=>012, nil=>NULL')"), [
        r#"{"f": 3.5, "n": 42, "s": "012", "bf": false, "bt": true, "nil": null}"#,
    ]);
    // Porównanie JSON bezpośrednio (bez zależności od kolejności kluczy w jsonb)
    assert_eq!(rows(&db, r#"SELECT hstore_to_jsonb_loose('n=>42, bt=>t, bf=>f, nil=>NULL') = '{"n":42,"bt":true,"bf":false,"nil":null}'::jsonb"#), ["t"]);

    // hstore(record), populate_record, #= i sprawdzanie domen
    db.execute("CREATE DOMAIN pos_i AS int CHECK (VALUE > 0)", &[]).unwrap();
    db.execute("CREATE TYPE item_t AS (id int, name text, flag boolean, qty pos_i)", &[]).unwrap();
    db.execute("CREATE TABLE items (id int PRIMARY KEY, name text, flag boolean, pad char(4))", &[]).unwrap();
    db.execute("INSERT INTO items VALUES (1, 'ok', true, 'ab')", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT hstore(i) -> 'flag', hstore(i) -> 'pad', hstore(i) -> 'name' FROM items i"), ["t|ab  |ok"]);
    assert_eq!(rows(&db, "SELECT (populate_record(NULL::item_t, 'id=>5, name=>pen, flag=>t, qty=>3'::hstore)).name, (populate_record(ROW(1, 'old', false, 2)::item_t, 'name=>new'::hstore)).id"), ["pen|1"]);
    assert_eq!(rows(&db, "SELECT (populate_record(ROW(1, 'old', false, 2)::item_t, 'name=>NULL'::hstore)).name"), ["NULL"]);
    assert_eq!(rows(&db, "SELECT (populate_record(ROW(1, 'old', false, 2)::item_t, NULL::hstore)).name"), ["old"]);
    assert_eq!(err_code(&db, "SELECT populate_record(NULL::item_t, 'qty=>-1'::hstore)"), "23514");
    assert_eq!(rows(&db, "SELECT id, name, qty FROM populate_record(NULL::item_t, 'id=>7, name=>book, qty=>2'::hstore)"), ["7|book|2"]);
    assert_eq!(rows(&db, "SELECT a, b FROM populate_record(NULL::record, 'a=>10, b=>hi'::hstore) AS (a int, b text)"), ["10|hi"]);
    assert_eq!(rows(&db, "SELECT (ROW(1, 'old', false, 2)::item_t #= 'name=>new, qty=>9'::hstore).name, (ROW(1, 'old', false, 2)::item_t #= 'name=>new, qty=>9'::hstore).qty"), ["new|9"]);
}

#[test]
fn hstore_subscripts_indexes_schemas_and_plpgsql() {
    let db = Db::memory().unwrap();
    db.execute("CREATE EXTENSION hstore", &[]).unwrap();
    db.execute("CREATE DOMAIN req_h AS hstore CHECK (VALUE OPERATOR(public.?) 'k')", &[]).unwrap();
    db.execute("CREATE TABLE docs (id int PRIMARY KEY, h hstore, r req_h, hs hstore[])", &[]).unwrap();
    db.execute("CREATE INDEX docs_h_gin ON docs USING gin (h)", &[]).unwrap();
    db.execute("CREATE INDEX docs_h_bt ON docs USING btree (h btree_hstore_ops)", &[]).unwrap();
    db.execute("CREATE INDEX docs_h_gist ON docs USING gist (h gist_hstore_ops(siglen = 64))", &[]).unwrap();

    db.execute("INSERT INTO docs (id, h, r, hs) VALUES (1, 'k=>1, a=>hello', 'k=>ok', ARRAY['x=>1'::hstore, 'y=>2'::hstore])", &[]).unwrap();
    db.execute("INSERT INTO docs (id, h['k'], h['b'], r) VALUES (2, 'two', 'beta', 'k=>yes')", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id, h['k'], h['missing'], (hs[1])['x'] FROM docs ORDER BY id"), ["1|1|NULL|1", "2|two|NULL|NULL"]);
    db.execute("UPDATE docs SET h['k'] = 'updated', h['c'] = NULL WHERE id = 1", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT h['k'], h ? 'c', h['c'] FROM docs WHERE id = 1"), ["updated|t|NULL"]);
    assert_eq!(exec_err_code(&db, "UPDATE docs SET h[NULL] = 'x' WHERE id = 1"), "22004");
    assert_eq!(err_code(&db, "SELECT h['a':'b'] FROM docs"), "0A000");
    db.execute("UPDATE docs SET r['x'] = 'v' WHERE id = 1", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT r['x'], r['k'] FROM docs WHERE id = 1"), ["v|ok"]);
    assert_eq!(err_code(&db, "SELECT h['a']['b'] FROM docs"), "0A000");

    // Dodajemy wiersze, żeby planer wybrał indeks GIN zamiast skanu całej 2-wierszowej tabeli
    db.execute("INSERT INTO docs (id, h, r) SELECT g, hstore('fill' || g, g::text), 'k=>ok' FROM generate_series(10, 80) g", &[]).unwrap();

    // EXPLAIN potwierdza użycie indeksu GIN dla ?, ?|, ?&, @>, <@, =
    for cond in [
        "h ? 'b'",
        "h ?| ARRAY['b', 'z']",
        "h ?& ARRAY['k', 'b']",
        "h @> 'k=>two'::hstore",
        "'k=>two'::hstore <@ h",
        "h = 'k=>two, b=>beta'::hstore",
    ] {
        let plan = rows(&db, &format!("EXPLAIN SELECT id FROM docs WHERE {cond}")).join("\n");
        assert!(plan.contains("Bitmap Index Scan") || plan.contains("docs_h_bt"), "{cond}: {plan}");
    }

    // EXCLUDE USING gist (h WITH =)
    db.execute("CREATE TABLE uniq_h (id int PRIMARY KEY, h hstore, EXCLUDE USING gist (h WITH =))", &[]).unwrap();
    db.execute("INSERT INTO uniq_h VALUES (1, 'a=>1')", &[]).unwrap();
    assert_eq!(exec_err_code(&db, "INSERT INTO uniq_h VALUES (2, 'a=>1')"), "23P01");

    // PL/pgSQL z indeksowaniem h['k']
    db.execute(
        "CREATE FUNCTION hs_set(x hstore, k text, v text) RETURNS hstore LANGUAGE plpgsql AS $$ BEGIN x[k] := v; RETURN x; END $$",
        &[],
    )
    .unwrap();
    assert_eq!(rows(&db, "SELECT hs_set('a=>1'::hstore, 'b', '2')"), [r#""a"=>"1", "b"=>"2""#]);

    // Przeniesienie schematu z widokiem i sprawdzaniem używającym przeciążonych `->` i `-`
    db.execute("CREATE VIEW doc_v AS SELECT id, h -> 'k' AS k, h - 'b'::text AS trimmed FROM docs", &[]).unwrap();
    db.execute("CREATE SCHEMA ext", &[]).unwrap();
    db.execute("ALTER EXTENSION hstore SET SCHEMA ext", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id, k FROM doc_v WHERE id <= 2 ORDER BY id"), ["1|updated", "2|two"]);
    assert_eq!(exec_err_code(&db, "DROP EXTENSION hstore"), "2BP01");
    db.execute("DROP EXTENSION hstore CASCADE", &[]).unwrap();
    assert_eq!(err_code(&db, "SELECT ''::hstore"), "42704");
    db.check_integrity().unwrap();
}

#[test]
fn hstore_random_model_with_indexes_and_reopen() {
    struct Rng(u64);
    impl Rng {
        fn next(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    let rounds = env("JADEITE_HSTORE_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 60 } else { 200 });
    let mut rng = Rng(env("JADEITE_HSTORE_SEED").unwrap_or(2703) | 1);
    let keys = ["a", "b", "aa", "k,1", "q\"w", "e\\f"];
    let vals = [None, Some(""), Some("1"), Some("NULL"), Some("x y"), Some("a\"b")];
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let lit = |m: &BTreeMap<String, Option<String>>| {
        let body = m
            .iter()
            .map(|(k, v)| match v {
                None => format!("\"{}\"=>NULL", esc(k)),
                Some(s) => format!("\"{}\"=>\"{}\"", esc(k), esc(s)),
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("'{}'::hstore", body.replace('\'', "''"))
    };

    let path = temp("model");
    remove(&path);
    let mut db = Db::open_with(&path, Options { cache_pages: 16, ..Options::default() }).unwrap();
    db.execute("CREATE EXTENSION hstore", &[]).unwrap();
    db.execute("CREATE TABLE m (id int PRIMARY KEY, h hstore)", &[]).unwrap();
    db.execute("CREATE INDEX m_gin ON m USING gin (h)", &[]).unwrap();
    db.execute("CREATE INDEX m_bt ON m USING btree (h)", &[]).unwrap();

    let mut model: BTreeMap<i32, Option<BTreeMap<String, Option<String>>>> = BTreeMap::new();
    for step in 0..rounds {
        let id = rng.next(25) as i32;
        match rng.next(4) {
            0 => {
                let n = rng.next(5);
                let mut map = BTreeMap::new();
                for _ in 0..n {
                    map.insert(keys[rng.next(keys.len())].to_string(), vals[rng.next(vals.len())].map(str::to_string));
                }
                let sql = format!("INSERT INTO m VALUES ({id}, {}) ON CONFLICT (id) DO UPDATE SET h = EXCLUDED.h", lit(&map));
                db.execute(&sql, &[]).unwrap();
                model.insert(id, Some(map));
            }
            1 => {
                db.execute(&format!("DELETE FROM m WHERE id = {id}"), &[]).unwrap();
                model.remove(&id);
            }
            2 => {
                let k = keys[rng.next(keys.len())];
                let v = vals[rng.next(vals.len())];
                let v_sql = v.map_or("NULL".into(), |s| format!("'{}'", s.replace('\'', "''")));
                db.execute(&format!("UPDATE m SET h['{k}'] = {v_sql} WHERE id = {id}"), &[]).unwrap();
                if let Some(slot) = model.get_mut(&id) {
                    let map = slot.get_or_insert_with(BTreeMap::new);
                    map.insert(k.to_string(), v.map(str::to_string));
                }
            }
            _ => {
                db.execute(&format!("INSERT INTO m VALUES ({id}, NULL) ON CONFLICT (id) DO UPDATE SET h = NULL"), &[]).unwrap();
                model.insert(id, None);
            }
        }
        // Zapytania przez GIN
        let k1 = keys[rng.next(keys.len())];
        let k2 = keys[rng.next(keys.len())];
        let want_exist: Vec<String> = model.iter().filter(|(_, m)| m.as_ref().is_some_and(|m| m.contains_key(k1))).map(|(id, _)| id.to_string()).collect();
        assert_eq!(rows(&db, &format!("SELECT id FROM m WHERE h ? '{k1}' ORDER BY id")), want_exist, "step {step} exist {k1}");
        let want_all: Vec<String> = model.iter().filter(|(_, m)| m.as_ref().is_some_and(|m| m.contains_key(k1) && m.contains_key(k2))).map(|(id, _)| id.to_string()).collect();
        assert_eq!(rows(&db, &format!("SELECT id FROM m WHERE h ?& ARRAY['{k1}', '{k2}'] ORDER BY id")), want_all, "step {step} all {k1},{k2}");
        if step % 30 == 29 {
            db.check_integrity().unwrap();
            drop(db);
            db = Db::open_with(&path, Options { cache_pages: 16, ..Options::default() }).unwrap();
        }
    }
    db.check_integrity().unwrap();
    drop(db);
    remove(&path);
}
