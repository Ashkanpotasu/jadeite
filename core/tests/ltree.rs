//! Testy rozszerzenia `ltree` (0.15.0, 27e4): tekst, funkcje, wszystkie 25 operatorów,
//! indeksy B-drzewo / GiST-jako-GIN (`gist_ltree_ops`, `gist__ltree_ops`), `EXCLUDE`, domeny,
//! schematy, zależności, PL/pgSQL oraz losowy test modelowy wobec `BTreeMap`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use jadeite::{Db, Options, Value};

fn temp(name: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("jadeite-ltree-{}-{name}-{n}.jdt", std::process::id()))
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
fn ltree_parsing_formatting_and_ordering() {
    let db = Db::memory().unwrap();
    assert_eq!(exec_err_code(&db, "CREATE TABLE early (p ltree)"), "42704");
    db.execute("CREATE EXTENSION ltree", &[]).unwrap();

    // Puste ścieżki, Unicode, myślniki, podkreślniki
    assert_eq!(rows(&db, "SELECT ''::ltree, 'Top.Science.Astronomy'::ltree, 'foo-bar.baz_1.ąęć'::ltree"), ["|Top.Science.Astronomy|foo-bar.baz_1.ąęć"]);
    assert_eq!(rows(&db, "SELECT ''::lquery, 'Top.*{1,2}.sport*@'::lquery, '!a|b%.c*{,3}'::lquery, 'a{1,1}'::lquery"), ["|Top.*{1,2}.sport@*|!a|b%.c*{,3}|a{1}"]);
    assert_eq!(rows(&db, "SELECT 'Europe & Russia* & !Transportation'::ltxtquery"), ["Europe & Russia* & !Transportation"]);
    assert_eq!(rows(&db, "SELECT 'a & (b | c)'::ltxtquery, 'foo_bar@%*'::ltxtquery"), ["a & ( b | c )|foo_bar%@*"]);

    // Limit długości etykiety (1000 znaków OK, 1001 → 42622) i przepełnienie kwantyfikatora (54000)
    let ok_label = "a".repeat(1000);
    let too_long = "a".repeat(1001);
    assert_eq!(rows(&db, &format!("SELECT nlevel('{ok_label}'::ltree)")), ["1"]);
    assert_eq!(err_code(&db, &format!("SELECT '{too_long}'::ltree")), "42622");
    assert_eq!(err_code(&db, "SELECT 'a{99999}'::lquery"), "54000");

    // Błędy składni
    for bad in [
        "SELECT '.a'::ltree",
        "SELECT 'a.'::ltree",
        "SELECT 'a..b'::ltree",
        "SELECT 'a b'::ltree",
        "SELECT 'a/b'::ltree",
        "SELECT 'a..b'::lquery",
        "SELECT 'a{2,1}'::lquery",
        "SELECT 'a{}'::lquery",
        "SELECT ''::ltxtquery",
        "SELECT '   '::ltxtquery",
        "SELECT 'a &'::ltxtquery",
        "SELECT '(a'::ltxtquery",
    ] {
        assert_eq!(err_code(&db, bad), "42601", "{bad}");
    }

    // lquery i ltxtquery nie mają `=` ani `ORDER BY` (42883)
    for bad in [
        "SELECT 'a'::lquery = 'a'::lquery",
        "SELECT 'a'::ltxtquery = 'a'::ltxtquery",
        "SELECT 'a'::lquery ORDER BY 1",
        "SELECT 'a'::ltxtquery ORDER BY 1",
    ] {
        assert_eq!(err_code(&db, bad), "42883", "{bad}");
    }

    // Porządek B+drzewa `ltree_compare`
    assert_eq!(
        rows(&db, "SELECT p FROM (VALUES ('b'::ltree), ('a.c'::ltree), ('ab'::ltree), ('a.b'::ltree), (''::ltree), ('a'::ltree), ('a.b.c'::ltree)) t(p) ORDER BY p"),
        ["", "a", "a.b", "a.b.c", "a.c", "ab", "b"]
    );
    assert_eq!(rows(&db, "SELECT 'a.b'::ltree < 'a.b.c'::ltree, 'a.c'::ltree < 'ab'::ltree, 'a.b'::ltree BETWEEN 'a'::ltree AND 'a.c'::ltree"), ["t|t|t"]);
}

#[test]
fn ltree_functions_and_operators() {
    let db = Db::memory().unwrap();
    db.execute("CREATE EXTENSION ltree", &[]).unwrap();

    // Funkcje drzewiaste
    assert_eq!(rows(&db, "SELECT nlevel(''::ltree), nlevel('Top.Child1.Child2'::ltree)"), ["0|3"]);
    assert_eq!(rows(&db, "SELECT subltree('Top.Child1.Child2'::ltree, 1, 2), subpath('Top.Child1.Child2'::ltree, 0, 2), subpath('Top.Child1.Child2'::ltree, 1)"), ["Child1|Top.Child1|Child1.Child2"]);
    assert_eq!(rows(&db, "SELECT subpath('Top.Child1.Child2'::ltree, -2, 1), subpath('Top.Child1.Child2'::ltree, 0, -1)"), ["Child1|Top.Child1"]);
    assert_eq!(err_code(&db, "SELECT subpath('Top.Child1.Child2'::ltree, 3)"), "22023");
    assert_eq!(err_code(&db, "SELECT subpath('Top.Child1.Child2'::ltree, 3, 0)"), "22023");
    assert_eq!(err_code(&db, "SELECT subltree('a.b'::ltree, 2, 2)"), "22023");
    assert_eq!(err_code(&db, "SELECT subpath('a.b'::ltree, -5, 1)"), "22023");
    assert_eq!(rows(&db, "SELECT index('0.1.2.3.5.4.5.6.8.5.6.8'::ltree, '5.6'::ltree), index('0.1.2.3.5.4.5.6.8.5.6.8'::ltree, '5.6'::ltree, 7), index('a.b'::ltree, ''::ltree)"), ["6|9|-1"]);
    assert_eq!(rows(&db, "SELECT index('a.b.c.b.c'::ltree, 'b.c'::ltree, -2), text2ltree('a.b'), ltree2text('a.b'::ltree)"), ["3|a.b|a.b"]);
    assert_eq!(rows(&db, "SELECT lca('1.2.3'::ltree, '1.2.3.4'::ltree), lca('1.2.3'::ltree, '1.2.5'::ltree, '1.2.8'::ltree)"), ["1.2|1.2"]);
    assert_eq!(rows(&db, "SELECT lca('a.b.1'::ltree, 'a.b.2'::ltree, 'a.b.3'::ltree, 'a.b.4'::ltree, 'a.b.5'::ltree, 'a.b.6'::ltree, 'a.b.7'::ltree, 'a.b.8'::ltree)"), ["a.b"]);
    assert_eq!(rows(&db, "SELECT lca(ARRAY['1.2.3'::ltree, '1.2.4'::ltree]), lca(ARRAY[]::ltree[])"), ["1.2|NULL"]);
    assert_eq!(err_code(&db, "SELECT lca(ARRAY['1.2'::ltree, NULL])"), "22004");
    assert_eq!(rows(&db, "SELECT lca('1'::ltree, '1.2'::ltree)"), [""]);

    // Operatory na `ltree`
    assert_eq!(rows(&db, "SELECT 'Top.Science'::ltree @> 'Top.Science.Astronomy'::ltree, 'Top.Science.Astronomy'::ltree <@ 'Top.Science'::ltree, 'Top'::ltree @> 'Top'::ltree, 'Top.A'::ltree @> 'Top.B'::ltree"), ["t|t|t|f"]);
    assert_eq!(rows(&db, "SELECT 'Top.Science.Astronomy'::ltree ~ 'Top.*{1,2}.Astro*'::lquery, 'Top.*{1,2}.Astro*'::lquery ~ 'Top.Science.Astronomy'::ltree"), ["t|t"]);
    assert_eq!(rows(&db, "SELECT 'Top.Science.foo_bar_baz'::ltree ~ 'Top.*.foo_bar%'::lquery, 'Top.Science.foo_barbaz'::ltree ~ 'Top.*.foo_bar%'::lquery"), ["t|f"]);
    assert_eq!(rows(&db, "SELECT 'foo1_bar2_baz'::ltree ~ '*.foo_bar%*'::lquery, 'foo1_br2_baz'::ltree ~ '*.foo_bar%*'::lquery, 'Top.Sport'::ltree ~ 'Top.!music.sport@'::lquery"), ["t|f|f"]);
    assert_eq!(rows(&db, "SELECT 'Top.Science.Music'::ltree ? ARRAY['Top.Sport'::lquery, 'Top.*.music@'::lquery], ARRAY['Top.No'::lquery] ? 'Top.Science'::ltree"), ["t|f"]);
    assert_eq!(err_code(&db, "SELECT 'Top.Science.Music'::ltree ? ARRAY['Top.Sport'::lquery, NULL]"), "22004");
    assert_eq!(rows(&db, "SELECT 'Top.Europe.Russia_East'::ltree @ 'Europe & Russia*% & !Transport'::ltxtquery, 'Europe & !Russia*'::ltxtquery @ 'Top.Europe.Russia'::ltree"), ["t|f"]);
    assert_eq!(rows(&db, "SELECT 'a.b'::ltree || 'c.d'::ltree, 'a.b'::ltree || 'c.d'::text, 'a'::text || 'b.c'::ltree"), ["a.b.c.d|a.b.c.d|a.b.c"]);

    // Operatory na `ltree[]` (elementy NULL → 22004 jak w PG 19) i wyodrębnianie (`?@>`, `?<@`, `?~`, `?@`)
    let arr = "ARRAY['Top.Science.Bio'::ltree, 'Top.Sport.Tennis'::ltree, 'Top.Science'::ltree]";
    assert_eq!(err_code(&db, "SELECT ARRAY['Top.Science.Bio'::ltree, NULL] @> 'Top.Science.Bio.Cell'::ltree"), "22004");
    assert_eq!(err_code(&db, "SELECT 'Top.Science.Bio.Cell'::ltree <@ ARRAY['Top.Science.Bio'::ltree, NULL]"), "22004");
    assert_eq!(err_code(&db, "SELECT ARRAY['Top.Science.Bio'::ltree, NULL] <@ 'Top.Sport'::ltree"), "22004");
    assert_eq!(err_code(&db, "SELECT 'Top.Sport'::ltree @> ARRAY['Top.Science.Bio'::ltree, NULL]"), "22004");
    assert_eq!(rows(&db, &format!("SELECT {arr} @> 'Top.Science.Bio.Cell'::ltree, 'Top.Science.Bio.Cell'::ltree <@ {arr}")), ["t|t"]);
    assert_eq!(rows(&db, &format!("SELECT {arr} <@ 'Top.Sport'::ltree, 'Top.Sport'::ltree @> {arr}")), ["t|t"]);
    assert_eq!(rows(&db, &format!("SELECT {arr} ~ '*.tenn*@'::lquery, '*.tenn*@'::lquery ~ {arr}")), ["t|t"]);
    assert_eq!(rows(&db, &format!("SELECT {arr} ? ARRAY['*.golf'::lquery, '*.Bio'::lquery], ARRAY['*.golf'::lquery] ? {arr}")), ["t|f"]);
    assert_eq!(rows(&db, &format!("SELECT {arr} @ 'tennis@ & !golf'::ltxtquery, 'tennis@ & !golf'::ltxtquery @ {arr}")), ["t|t"]);
    assert_eq!(rows(&db, &format!("SELECT {arr} ?@> 'Top.Science.Bio.Cell'::ltree, {arr} ?<@ 'Top.Sport'::ltree, {arr} ?~ '*.tenn*@'::lquery, {arr} ?@ 'tennis@'::ltxtquery")), [
        "Top.Science.Bio|Top.Sport.Tennis|Top.Sport.Tennis|Top.Sport.Tennis",
    ]);
    assert_eq!(rows(&db, &format!("SELECT {arr} ?@> 'Missing'::ltree")), ["NULL"]);
}

#[test]
fn ltree_indexes_domains_schemas_and_plpgsql() {
    let db = Db::memory().unwrap();
    db.execute("CREATE EXTENSION ltree", &[]).unwrap();
    db.execute("CREATE DOMAIN top_lt AS ltree CHECK (VALUE OPERATOR(public.<@) 'Top'::ltree)", &[]).unwrap();
    db.execute("CREATE TABLE nodes (id int PRIMARY KEY, p ltree, d top_lt, arr ltree[])", &[]).unwrap();
    db.execute("CREATE INDEX nodes_p_bt ON nodes USING btree (p ltree_ops)", &[]).unwrap();
    db.execute("CREATE INDEX nodes_p_gist ON nodes USING gist (p gist_ltree_ops(siglen = 64))", &[]).unwrap();
    db.execute("CREATE INDEX nodes_arr_gist ON nodes USING gist (arr gist__ltree_ops(siglen = 64))", &[]).unwrap();
    db.execute("CREATE INDEX nodes_arr_gin ON nodes USING gin (arr)", &[]).unwrap();
    assert_eq!(exec_err_code(&db, "CREATE INDEX bad_gin ON nodes USING gin (p)"), "42704");
    assert_eq!(exec_err_code(&db, "CREATE INDEX bad_gin2 ON nodes USING gin (p gist_ltree_ops)"), "42704");

    db.execute("INSERT INTO nodes VALUES (1, 'Top.Science.Astronomy', 'Top.Science', ARRAY['Top.Science'::ltree, 'Lib.Physics'::ltree])", &[]).unwrap();
    db.execute("INSERT INTO nodes VALUES (2, 'Top.Sport.Tennis', 'Top.Sport', ARRAY['Top.Sport.Tennis'::ltree])", &[]).unwrap();
    db.execute("INSERT INTO nodes SELECT g, ('Top.Fill.Item' || g)::ltree, 'Top.Fill', ARRAY[('Other.N' || g)::ltree] FROM generate_series(10, 90) g", &[]).unwrap();

    // EXPLAIN potwierdza użycie indeksów `gist_ltree_ops` / `gist__ltree_ops` (zbudowanych jako GIN)
    for cond in [
        "p <@ 'Top.Science'::ltree",
        "p @> 'Top.Science.Astronomy.Stars'::ltree",
        "'Top.Science'::ltree @> p",
        "p = 'Top.Sport.Tennis'::ltree",
        "p ~ 'Top.Science.Astro*'::lquery",
        "'Top.Science.Astro*'::lquery ~ p",
        "p ? ARRAY['Top.Sport.Tennis'::lquery, 'Top.Music.*'::lquery]",
        "p @ 'Science & Astronomy'::ltxtquery",
        "'Science & Astronomy'::ltxtquery @ p",
    ] {
        let plan = rows(&db, &format!("EXPLAIN SELECT id FROM nodes WHERE {cond}")).join("\n");
        assert!(plan.contains("nodes_p_gist") || plan.contains("nodes_p_bt"), "{cond}: {plan}");
    }
    for cond in [
        "arr @> 'Top.Science.Bio'::ltree",
        "arr <@ 'Top.Sport'::ltree",
        "arr ~ 'Lib.Phys*'::lquery",
        "arr @ 'Tennis'::ltxtquery",
    ] {
        let plan = rows(&db, &format!("EXPLAIN SELECT id FROM nodes WHERE {cond}")).join("\n");
        assert!(plan.contains("nodes_arr_gist"), "{cond}: {plan}");
    }

    // EXCLUDE USING gist (p WITH =)
    db.execute("CREATE TABLE uniq_p (id int PRIMARY KEY, p ltree, EXCLUDE USING gist (p WITH =))", &[]).unwrap();
    db.execute("INSERT INTO uniq_p VALUES (1, 'Top.A')", &[]).unwrap();
    assert_eq!(exec_err_code(&db, "INSERT INTO uniq_p VALUES (2, 'Top.A')"), "23P01");

    // PL/pgSQL
    db.execute(
        "CREATE FUNCTION under_top(x ltree) RETURNS boolean LANGUAGE plpgsql AS $$ BEGIN RETURN x <@ 'Top'::ltree; END $$",
        &[],
    )
    .unwrap();
    assert_eq!(rows(&db, "SELECT under_top('Top.A'::ltree), under_top('Bot.A'::ltree)"), ["t|f"]);

    // Przeniesienie schematu z widokiem i sprawdzaniem używającym operatorów rozszerzenia
    db.execute("CREATE VIEW node_v AS SELECT id, p FROM nodes WHERE p <@ 'Top.Science'::ltree", &[]).unwrap();
    db.execute("CREATE SCHEMA ext", &[]).unwrap();
    db.execute("ALTER EXTENSION ltree SET SCHEMA ext", &[]).unwrap();
    assert_eq!(rows(&db, "SELECT id, p FROM node_v"), ["1|Top.Science.Astronomy"]);
    assert_eq!(exec_err_code(&db, "DROP EXTENSION ltree"), "2BP01");
    db.execute("DROP EXTENSION ltree CASCADE", &[]).unwrap();
    assert_eq!(err_code(&db, "SELECT 'a.b'::ltree"), "42704");
    db.check_integrity().unwrap();
}

#[test]
fn ltree_random_model_with_indexes_and_reopen() {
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
    let rounds = env("JADEITE_LTREE_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 60 } else { 200 });
    let mut rng = Rng(env("JADEITE_LTREE_SEED").unwrap_or(2704) | 1);
    let parts = ["top", "sci", "art", "bio", "foo_bar", "x-1"];
    let path_of = |labels: &[&str]| labels.join(".");
    let is_anc = |a: &str, b: &str| {
        if a.is_empty() {
            return true;
        }
        b == a || b.strip_prefix(a).is_some_and(|r| r.starts_with('.'))
    };

    let path = temp("model");
    remove(&path);
    let mut db = Db::open_with(&path, Options { cache_pages: 16, ..Options::default() }).unwrap();
    db.execute("CREATE EXTENSION ltree", &[]).unwrap();
    db.execute("CREATE TABLE t (id int PRIMARY KEY, p ltree, arr ltree[])", &[]).unwrap();
    db.execute("CREATE INDEX t_p_bt ON t USING btree (p)", &[]).unwrap();
    db.execute("CREATE INDEX t_p_gist ON t USING gist (p gist_ltree_ops)", &[]).unwrap();
    db.execute("CREATE INDEX t_arr_gist ON t USING gist (arr gist__ltree_ops)", &[]).unwrap();

    let mut model: BTreeMap<i32, Option<(String, Vec<String>)>> = BTreeMap::new();
    for step in 0..rounds {
        let id = rng.next(25) as i32;
        match rng.next(3) {
            0 => {
                let len = rng.next(4);
                let labels: Vec<&str> = (0..len).map(|_| parts[rng.next(parts.len())]).collect();
                let p = path_of(&labels);
                let n_arr = rng.next(3);
                let arr: Vec<String> = (0..n_arr)
                    .map(|_| {
                        let k = rng.next(3);
                        let ls: Vec<&str> = (0..k).map(|_| parts[rng.next(parts.len())]).collect();
                        path_of(&ls)
                    })
                    .collect();
                let arr_sql = if arr.is_empty() {
                    "ARRAY[]::ltree[]".to_string()
                } else {
                    format!("ARRAY[{}]", arr.iter().map(|s| format!("'{s}'::ltree")).collect::<Vec<_>>().join(", "))
                };
                let sql = format!("INSERT INTO t VALUES ({id}, '{p}', {arr_sql}) ON CONFLICT (id) DO UPDATE SET p = EXCLUDED.p, arr = EXCLUDED.arr");
                db.execute(&sql, &[]).unwrap();
                model.insert(id, Some((p, arr)));
            }
            1 => {
                db.execute(&format!("DELETE FROM t WHERE id = {id}"), &[]).unwrap();
                model.remove(&id);
            }
            _ => {
                db.execute(&format!("INSERT INTO t VALUES ({id}, NULL, NULL) ON CONFLICT (id) DO UPDATE SET p = NULL, arr = NULL"), &[]).unwrap();
                model.insert(id, None);
            }
        }
        let target_len = 1 + rng.next(2);
        let t_labels: Vec<&str> = (0..target_len).map(|_| parts[rng.next(parts.len())]).collect();
        let target = path_of(&t_labels);

        let want_desc: Vec<String> = model.iter().filter(|(_, v)| v.as_ref().is_some_and(|(p, _)| is_anc(&target, p))).map(|(id, _)| id.to_string()).collect();
        assert_eq!(rows(&db, &format!("SELECT id FROM t WHERE p <@ '{target}'::ltree ORDER BY id")), want_desc, "step {step} <@ {target}");

        let want_anc: Vec<String> = model.iter().filter(|(_, v)| v.as_ref().is_some_and(|(p, _)| is_anc(p, &target))).map(|(id, _)| id.to_string()).collect();
        assert_eq!(rows(&db, &format!("SELECT id FROM t WHERE p @> '{target}'::ltree ORDER BY id")), want_anc, "step {step} @> {target}");

        let want_arr: Vec<String> = model.iter().filter(|(_, v)| v.as_ref().is_some_and(|(_, a)| a.iter().any(|p| is_anc(&target, p)))).map(|(id, _)| id.to_string()).collect();
        assert_eq!(rows(&db, &format!("SELECT id FROM t WHERE arr <@ '{target}'::ltree ORDER BY id")), want_arr, "step {step} arr <@ {target}");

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
