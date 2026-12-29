//! Dziedziczenie tabel (0.15.0, 27c): `INHERITS`, `ONLY`, scalanie kolumn i warunków, zmiany schematu, które schodzą do dzieci.

use jadeite::{Db, Error, Value, collect_notices};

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
    let reads = ["SELECT", "WITH", "EXPLAIN", "TABLE"].iter().any(|w| sql.starts_with(w)) || sql.contains(" RETURNING ");
    if !reads {
        return db.execute(sql, &[]).map(|n| vec![n.to_string()]);
    }
    let rows = db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>())?;
    Ok(rows.iter().map(|r| r.values().iter().map(text).collect::<Vec<_>>().join("|")).collect())
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    try_rows(db, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn error(db: &Db, sql: &str) -> String {
    match try_rows(db, sql) {
        Err(Error::Sql(e)) => format!("{} {}{}", e.code, e.message, e.detail.iter().map(|s| format!(" / {s}")).collect::<String>()),
        other => panic!("expected an SQL error for {sql}, got {other:?}"),
    }
}

fn notices(db: &Db, sql: &str) -> Vec<String> {
    let (r, list) = collect_notices(|| db.execute(sql, &[]));
    r.unwrap_or_else(|e| panic!("{sql}: {e}"));
    list.into_iter().map(|n| n.message).collect()
}

/// Kolumny tabeli ze znacznikami: `*` NOT NULL, `^` tylko odziedziczona.
fn columns(db: &Db, table: &str) -> String {
    let sql = format!(
        "SELECT attname || CASE WHEN attnotnull THEN '*' ELSE '' END || CASE WHEN attislocal THEN '' ELSE '^' END || attinhcount
         FROM pg_attribute WHERE attrelid = '{table}'::regclass AND attnum > 0 ORDER BY attnum"
    );
    rows(db, sql.trim()).join(" ")
}

const CITIES: &[&str] = &[
    "CREATE TABLE cities (name text, population real, elevation int)",
    "CREATE TABLE capitals (state char(2) UNIQUE NOT NULL) INHERITS (cities)",
    "INSERT INTO cities VALUES ('Las Vegas', 2.583E+5, 2174), ('Mariposa', 1200, 1953)",
    "INSERT INTO capitals VALUES ('Sacramento', 3.694E+5, 30, 'CA'), ('Madison', 1.913E+5, 845, 'WI')",
];

#[test]
fn parent_shows_rows_of_its_children() {
    let db = db(CITIES);
    assert_eq!(rows(&db, "SELECT name, elevation FROM cities WHERE elevation > 500 ORDER BY 1"), ["Las Vegas|2174", "Madison|845", "Mariposa|1953"]);
    assert_eq!(rows(&db, "SELECT name FROM ONLY cities WHERE elevation > 500 ORDER BY 1"), ["Las Vegas", "Mariposa"]);
    assert_eq!(rows(&db, "SELECT name FROM ONLY (cities) ORDER BY 1"), ["Las Vegas", "Mariposa"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM cities*"), ["4"]);
    assert_eq!(rows(&db, "SELECT c.tableoid::regclass, c.name FROM cities c WHERE c.elevation > 500 ORDER BY 2"), ["cities|Las Vegas", "capitals|Madison", "cities|Mariposa"]);
    assert_eq!(rows(&db, "SELECT p.relname, c.name FROM cities c, pg_class p WHERE c.tableoid = p.oid AND c.elevation < 1000 ORDER BY 2"), ["capitals|Madison", "capitals|Sacramento"]);
    assert_eq!(rows(&db, "SELECT * FROM cities WHERE name = 'Madison'"), ["Madison|191300|845"]);
    assert_eq!(rows(&db, "SELECT * FROM cities WHERE tableoid = 'capitals'::regclass ORDER BY name"), ["Madison|191300|845", "Sacramento|369400|30"]);
    assert_eq!(rows(&db, "SELECT c FROM cities c WHERE name = 'Madison'"), ["(Madison,191300,845)"]);
    assert_eq!(rows(&db, "SELECT * FROM capitals ORDER BY state"), ["Sacramento|369400|30|CA", "Madison|191300|845|WI"]);
    // złączenie rodziny z samą sobą i podzapytanie
    assert_eq!(rows(&db, "SELECT a.name, b.name FROM cities a JOIN capitals b ON a.elevation = b.elevation ORDER BY 1"), ["Madison|Madison", "Sacramento|Sacramento"]);
    assert_eq!(rows(&db, "SELECT name FROM cities c WHERE EXISTS (SELECT 1 FROM ONLY cities x WHERE x.name = c.name) ORDER BY 1"), ["Las Vegas", "Mariposa"]);
    assert_eq!(error(&db, "SELECT state FROM cities"), "42703 column \"state\" does not exist");
    db.check_integrity().unwrap();
}

#[test]
fn changes_reach_children_and_keep_their_columns() {
    let db = db(CITIES);
    assert_eq!(rows(&db, "UPDATE cities SET elevation = elevation + 1 WHERE elevation < 1000 RETURNING tableoid::regclass, name, elevation"), ["capitals|Sacramento|31", "capitals|Madison|846"]);
    assert_eq!(rows(&db, "SELECT * FROM capitals ORDER BY state"), ["Sacramento|369400|31|CA", "Madison|191300|846|WI"]);
    assert_eq!(rows(&db, "UPDATE ONLY cities SET elevation = 0"), ["2"]);
    assert_eq!(rows(&db, "SELECT name FROM cities WHERE elevation = 0 ORDER BY 1"), ["Las Vegas", "Mariposa"]);
    // INSERT i COPY zawsze do nazwanej tabeli
    run(&db, &["INSERT INTO cities VALUES ('Reno', 1, 2)"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM ONLY cities"), ["3"]);
    assert_eq!(rows(&db, "DELETE FROM cities WHERE name IN ('Reno', 'Madison') RETURNING name"), ["Reno", "Madison"]);
    assert_eq!(rows(&db, "SELECT name FROM capitals"), ["Sacramento"]);
    assert_eq!(
        rows(&db, "MERGE INTO cities c USING (VALUES ('Sacramento', 5), ('Nowe', 6)) v(n, e) ON c.name = v.n WHEN MATCHED THEN UPDATE SET elevation = v.e WHEN NOT MATCHED THEN INSERT (name, elevation) VALUES (v.n, v.e)"),
        ["2"]
    );
    assert_eq!(rows(&db, "SELECT tableoid::regclass, name, elevation FROM cities WHERE elevation IN (5, 6) ORDER BY 3"), ["capitals|Sacramento|5", "cities|Nowe|6"]);
    run(&db, &["TRUNCATE ONLY cities"]);
    assert_eq!(rows(&db, "SELECT name FROM cities"), ["Sacramento"]);
    run(&db, &["TRUNCATE cities"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM capitals"), ["0"]);
    db.check_integrity().unwrap();
}

#[test]
fn several_parents_are_merged() {
    let db = db(&["CREATE TABLE a (id int NOT NULL, s text DEFAULT 'a', CONSTRAINT pos CHECK (id > 0))", "CREATE TABLE b (s text, n int CHECK (n < 100) NO INHERIT, id int)"]);
    assert_eq!(
        notices(&db, "CREATE TABLE c (z int, id int DEFAULT 7, CONSTRAINT pos CHECK (id > 0)) INHERITS (a, b)"),
        [
            "merging multiple inherited definitions of column \"s\"",
            "merging multiple inherited definitions of column \"id\"",
            "moving and merging column \"id\" with inherited definition",
            "merging constraint \"pos\" with inherited definition",
        ]
    );
    assert_eq!(columns(&db, "c"), "id*2 s^2 n^1 z0");
    assert_eq!(rows(&db, "INSERT INTO c (z, n) VALUES (1, 500) RETURNING *"), ["7|a|500|1"]);
    assert_eq!(error(&db, "INSERT INTO c (id) VALUES (-1)"), "23514 new row for relation \"c\" violates check constraint \"pos\" / Failing row contains (-1, a, null, null).");
    assert_eq!(rows(&db, "SELECT * FROM b"), ["a|500|7"]);
    // romb: wiersz widać raz
    run(&db, &["CREATE TABLE d () INHERITS (c, a)", "INSERT INTO d VALUES (9, 'd', 1, 2)"]);
    assert_eq!(rows(&db, "SELECT * FROM a ORDER BY id"), ["7|a", "9|d"]);
    assert_eq!(rows(&db, "UPDATE a SET id = id + 1"), ["2"]);
    assert_eq!(rows(&db, "SELECT conname, conislocal, coninhcount FROM pg_constraint WHERE conrelid = 'd'::regclass AND contype = 'c'"), ["pos|f|2"].map(|s| s.replace("|f|", "|false|")));
    assert_eq!(rows(&db, "SELECT inhrelid::regclass, inhparent::regclass, inhseqno FROM pg_inherits ORDER BY 1, 3"), ["c|a|1", "c|b|2", "d|c|1", "d|a|2"]);

    for (sql, e) in [
        ("CREATE TABLE x (id text) INHERITS (a)", "42804 column \"id\" has a type conflict / integer versus text"),
        ("CREATE TABLE x (s text COLLATE \"pl-x-icu\") INHERITS (a)", "42P21 column \"s\" has a collation conflict / \"default\" versus \"pl-x-icu\""),
        ("CREATE TABLE x () INHERITS (a, a)", "42P07 relation \"a\" would be inherited from more than once"),
        ("CREATE TABLE x () INHERITS (nie)", "42P01 relation \"nie\" does not exist"),
        ("CREATE TABLE x (CONSTRAINT pos CHECK (id > 5)) INHERITS (a)", "42710 constraint \"pos\" for relation \"x\" already exists"),
        ("CREATE TABLE x (id int GENERATED ALWAYS AS (1) STORED) INHERITS (a)", "42611 child column \"id\" specifies generation expression"),
        ("CREATE TABLE x () INHERITS (a) PARTITION BY LIST (id)", "42P17 cannot create partitioned table as inheritance child"),
    ] {
        assert_eq!(error(&db, sql), e, "{sql}");
    }
    run(&db, &["CREATE TABLE e (s text DEFAULT 'e')"]);
    assert_eq!(error(&db, "CREATE TABLE x () INHERITS (a, e)"), "42611 column \"s\" inherits conflicting default values");
    run(&db, &["CREATE TABLE x (s text DEFAULT 'x') INHERITS (a, e)"]);
    let s = db.session();
    s.execute("CREATE TEMP TABLE tp (id int)", &[]).unwrap();
    let error = |sql: &str| s.execute(sql, &[]).unwrap_err().to_string();
    assert!(error("CREATE TEMP TABLE x2 () INHERITS (a)").starts_with("a temporary table cannot inherit from permanent table \"a\""));
    assert!(error("CREATE TABLE x2 () INHERITS (tp)").starts_with("cannot inherit from temporary relation \"tp\""));
    s.execute("CREATE TEMP TABLE tc () INHERITS (tp)", &[]).unwrap();
    s.execute("INSERT INTO tc VALUES (1)", &[]).unwrap();
    assert_eq!(s.query("SELECT * FROM tp", &[]).unwrap().count(), 1);
    drop(s);
    db.check_integrity().unwrap();
}

#[test]
fn schema_changes_follow_the_family() {
    let db = db(&[
        "CREATE TABLE a (id int PRIMARY KEY, s text)",
        "CREATE TABLE b (x int, z int) INHERITS (a)",
        "CREATE TABLE c (z int) INHERITS (b)",
        "INSERT INTO a VALUES (1, 'a')",
        "INSERT INTO b VALUES (1, 'b', 5)",
        "INSERT INTO c VALUES (3, 'c', 6, 7)",
    ]);
    assert_eq!(columns(&db, "b"), "id*^1 s^1 x0 z0");
    run(&db, &["ALTER TABLE a ADD COLUMN n int NOT NULL DEFAULT 4 CHECK (n > 3)", "ALTER TABLE b ALTER COLUMN x SET NOT NULL"]);
    assert_eq!(columns(&db, "c"), "id*^1 s^1 x*^1 z1 n*^1");
    assert_eq!(rows(&db, "SELECT * FROM c"), ["3|c|6|7|4"]);
    assert_eq!(error(&db, "UPDATE a SET n = 1 WHERE id = 3").split(" / ").next().unwrap(), "23514 new row for relation \"c\" violates check constraint \"a_n_check\"");
    assert_eq!(notices(&db, "ALTER TABLE a ADD COLUMN x int"), ["merging definition of column \"x\" for child \"b\""]);
    assert_eq!(rows(&db, "SELECT id, x FROM a ORDER BY 1, 2"), ["1|5", "1|NULL", "3|6"]);
    run(&db, &["ALTER TABLE a RENAME COLUMN s TO t", "ALTER TABLE a ALTER COLUMN x TYPE bigint", "ALTER TABLE a ALTER COLUMN t SET DEFAULT 'q'", "ALTER TABLE a RENAME TO aa", "ALTER TABLE b RENAME TO bb"]);
    assert_eq!(rows(&db, "SELECT table_name, column_name FROM information_schema.columns WHERE data_type = 'bigint' AND table_schema = 'public' ORDER BY 1"), ["aa|x", "bb|x", "c|x"]);
    assert_eq!(rows(&db, "INSERT INTO c (id, x) VALUES (4, 1) RETURNING t, n"), ["q|4"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM aa"), ["4"]);
    for (sql, e) in [
        ("ALTER TABLE c DROP COLUMN id", "42P16 cannot drop inherited column \"id\""),
        ("ALTER TABLE c RENAME COLUMN z TO y", "42P16 cannot rename inherited column \"z\""),
        ("ALTER TABLE bb ALTER COLUMN id TYPE bigint", "42P16 cannot alter inherited column \"id\""),
        ("ALTER TABLE c ALTER COLUMN x DROP NOT NULL", "42P16 cannot drop inherited constraint \"c_x_not_null\" of relation \"c\""),
        ("ALTER TABLE c DROP CONSTRAINT a_n_check", "42P16 cannot drop inherited constraint \"a_n_check\" of relation \"c\""),
        ("ALTER TABLE ONLY aa ADD COLUMN w int", "42P16 column must be added to child tables too"),
        ("ALTER TABLE ONLY aa ADD CHECK (id > 0)", "42P16 constraint must be added to child tables too"),
        ("ALTER TABLE ONLY aa RENAME COLUMN t TO w", "42P16 inherited column \"t\" must be renamed in child tables too"),
        ("ALTER TABLE ONLY aa ALTER COLUMN id TYPE bigint", "42P16 type of inherited column \"id\" must be changed in child tables too"),
        ("DROP TABLE aa", "2BP01 cannot drop table aa because other objects depend on it / table bb depends on table aa"),
        ("ALTER TABLE aa INHERIT c", "42P07 circular inheritance not allowed / \"c\" is already a child of \"aa\"."),
        ("ALTER TABLE c INHERIT bb", "42P07 relation \"bb\" would be inherited from more than once"),
        ("ALTER TABLE aa ADD COLUMN g int GENERATED ALWAYS AS IDENTITY", "42P16 cannot recursively add identity column to table that has child tables"),
    ] {
        assert_eq!(error(&db, sql), e, "{sql}");
    }
    // `z` w `c` jest też jej własna, a `x` – tylko po `bb`
    run(&db, &["ALTER TABLE bb DROP COLUMN z", "ALTER TABLE ONLY aa ADD CHECK (id < 2) NO INHERIT", "ALTER TABLE ONLY aa DROP COLUMN x"]);
    assert_eq!(columns(&db, "c"), "id*^1 t^1 x*^1 z0 n*^1");
    assert_eq!(columns(&db, "bb"), "id*^1 t^1 x*0 n*^1");
    run(&db, &["ALTER TABLE bb DROP COLUMN x", "ALTER TABLE aa DROP CONSTRAINT a_n_check", "ALTER TABLE aa ALTER COLUMN n DROP NOT NULL"]);
    assert_eq!(columns(&db, "c"), "id*^1 t^1 z0 n^1");
    assert_eq!(rows(&db, "UPDATE aa SET n = NULL WHERE id = 3"), ["1"]);
    run(&db, &["DROP TABLE aa CASCADE"]);
    assert_eq!(error(&db, "SELECT 1 FROM c"), "42P01 relation \"c\" does not exist");
    db.check_integrity().unwrap();
}

#[test]
fn inherit_and_no_inherit() {
    let db = db(&[
        "CREATE TABLE p (id int NOT NULL, s text, CONSTRAINT k CHECK (id > 0))",
        "CREATE TABLE q (s text, extra date, id int, CONSTRAINT k CHECK (id > 1))",
        "INSERT INTO p VALUES (1, 'p')",
    ]);
    assert_eq!(error(&db, "ALTER TABLE q INHERIT p"), "42804 column \"id\" in child table \"q\" must be marked NOT NULL");
    run(&db, &["ALTER TABLE q ALTER COLUMN id SET NOT NULL"]);
    assert_eq!(error(&db, "ALTER TABLE q INHERIT p"), "42804 child table \"q\" has different definition for check constraint \"k\"");
    run(&db, &["ALTER TABLE q DROP CONSTRAINT k"]);
    assert_eq!(error(&db, "ALTER TABLE q INHERIT p"), "42804 child table is missing constraint \"k\"");
    run(&db, &["ALTER TABLE q ADD CONSTRAINT k CHECK ((id > 0))", "ALTER TABLE q INHERIT p", "INSERT INTO q VALUES ('q', '2026-12-28', 2)", "CREATE INDEX ON q (s)", "CREATE VIEW v AS SELECT id, s FROM p"]);
    // inna kolejność kolumn
    assert_eq!(rows(&db, "SELECT * FROM p ORDER BY id"), ["1|p", "2|q"]);
    assert_eq!(rows(&db, "SELECT id FROM p WHERE s = 'q'"), ["2"]);
    assert_eq!(rows(&db, "UPDATE v SET s = s || '!' RETURNING *"), ["1|p!", "2|q!"]);
    assert_eq!(rows(&db, "SELECT * FROM q"), ["q!|2026-12-28|2"]);
    assert_eq!(rows(&db, "INSERT INTO v VALUES (5, 'v') RETURNING id"), ["5"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM ONLY p"), ["2"]);
    assert_eq!(columns(&db, "q"), "s1 extra0 id*1");
    run(&db, &["ALTER TABLE q NO INHERIT p"]);
    assert_eq!(error(&db, "ALTER TABLE q NO INHERIT p"), "42P01 relation \"p\" is not a parent of relation \"q\"");
    assert_eq!(rows(&db, "SELECT count(*) FROM p"), ["2"]);
    assert_eq!(columns(&db, "q"), "s0 extra0 id*0");
    run(&db, &["DROP TABLE p CASCADE", "INSERT INTO q VALUES ('z', NULL, 9)"]);
    db.check_integrity().unwrap();
}

#[test]
fn constraints_triggers_and_keys_belong_to_one_table() {
    let db = db(&[
        "CREATE TABLE p (id int PRIMARY KEY, n int)",
        "CREATE TABLE c () INHERITS (p)",
        "CREATE TABLE log (line text)",
        "CREATE FUNCTION note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO log VALUES (TG_TABLE_NAME || ' ' || TG_WHEN || ' ' || TG_OP || ' ' || TG_LEVEL); RETURN COALESCE(NEW, OLD); END $$",
        "CREATE TRIGGER pr BEFORE UPDATE ON p FOR EACH ROW EXECUTE FUNCTION note()",
        "CREATE TRIGGER ps AFTER UPDATE ON p EXECUTE FUNCTION note()",
        "CREATE TRIGGER cr AFTER UPDATE OR DELETE ON c FOR EACH ROW EXECUTE FUNCTION note()",
        "CREATE TRIGGER cs AFTER UPDATE ON c EXECUTE FUNCTION note()",
        "INSERT INTO p VALUES (1, 1)",
        // klucz główny rodzica nie obejmuje dzieci
        "INSERT INTO c VALUES (1, 2), (1, 3), (2, 4)",
        "CREATE TABLE r (p_id int REFERENCES p)",
        "INSERT INTO r VALUES (1)",
    ]);
    assert_eq!(error(&db, "INSERT INTO r VALUES (2)"), "23503 insert or update on table \"r\" violates foreign key constraint \"r_p_id_fkey\" / Key (p_id)=(2) is not present in table \"p\".");
    assert_eq!(rows(&db, "UPDATE p SET n = n + 1 WHERE n < 3"), ["2"]);
    assert_eq!(rows(&db, "SELECT line FROM log ORDER BY 1"), ["c AFTER UPDATE ROW", "p AFTER UPDATE STATEMENT", "p BEFORE UPDATE ROW"]);
    assert_eq!(rows(&db, "DELETE FROM p WHERE n > 2"), ["3"]);
    assert_eq!(error(&db, "DELETE FROM p WHERE id = 1").split(" / ").next().unwrap(), "23503 update or delete on table \"p\" violates foreign key constraint \"r_p_id_fkey\" on table \"r\"");
    db.check_integrity().unwrap();
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn pick<'a>(&mut self, list: &'a [String]) -> &'a str {
        &list[self.below(list.len())]
    }
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Tabela i wszyscy jej potomkowie, według katalogu.
fn family(db: &Db, table: &str) -> Vec<String> {
    let sql = format!(
        "WITH RECURSIVE f(o) AS (SELECT '{table}'::regclass::oid UNION SELECT inhrelid FROM pg_inherits JOIN f ON inhparent = o) SELECT relname FROM f JOIN pg_class c ON c.oid = o"
    );
    rows(db, &sql)
}

fn names(db: &Db, table: &str) -> Vec<String> {
    rows(db, &format!("SELECT column_name FROM information_schema.columns WHERE table_name = '{table}' ORDER BY ordinal_position"))
}

/// Losowe zmiany danych i schematu. Instrukcja na całej rodzinie musi dać to samo co `ONLY` na każdej jej tabeli w drugiej bazie, a w drugiej
/// nie ma indeksów, więc przy okazji sprawdza się też wybór drogi odczytu.
#[test]
fn families_match_separate_tables() {
    let rounds = setting("JADEITE_INHERIT_ROUNDS", if cfg!(debug_assertions) { 15 } else { 80 });
    let seed = setting("JADEITE_INHERIT_SEED", 1);
    let mut done = [0; 2];
    for round in 0..rounds {
        let mut rng = Rng((seed + round).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let (a, b) = (Db::memory().unwrap(), Db::memory().unwrap());
        let both = |sql: &str| {
            let (x, y) = (a.execute(sql, &[]), b.execute(sql, &[]));
            assert_eq!(x.as_ref().err().map(ToString::to_string), y.err().map(|e| e.to_string()), "seed {}: {sql}", seed + round);
            x.is_ok()
        };
        both("CREATE SCHEMA side");
        both("CREATE TABLE side.log (line text)");
        both("CREATE FUNCTION note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO side.log VALUES (TG_TABLE_NAME || TG_NAME || TG_OP || OLD::text || coalesce(NEW::text, '')); RETURN COALESCE(NEW, OLD); END $$");
        both("CREATE TABLE t0 (a int, b text, c int DEFAULT 3)");
        let mut made = 1;
        for step in 0..70 {
            let at = |sql: &str| format!("seed {}, step {step}: {sql}", seed + round);
            let tables = rows(&a, "SELECT table_name FROM information_schema.tables WHERE table_schema = 'public' ORDER BY 1");
            if tables.is_empty() {
                break;
            }
            // najstarsza tabela ma zwykle najwięcej potomków
            let t = if rng.below(3) == 0 { tables[0].clone() } else { rng.pick(&tables).to_string() };
            let cols = names(&a, &t);
            let (x, y) = (cols.get(rng.below(cols.len().max(1))).cloned(), cols.get(rng.below(cols.len().max(1))).cloned());
            let (Some(x), Some(y)) = (x, y) else { continue };
            let only = ["", "", "ONLY "][rng.below(3)];
            let n = rng.below(6);
            // liczby trzymamy też w tekście, więc każda kolumna przyjmie każdą wartość
            let filter = match rng.below(6) {
                5 => format!("tableoid = '{}'::regclass", rng.pick(&tables)),
                0 => format!("{x}::text = '{n}'"),
                1 => format!("{x} = '{n}'"),
                2 => format!("{x} > '{n}' AND {y} IS NOT NULL"),
                3 => format!("{x} IN ('1', '{n}') OR {y} IS NULL"),
                _ => format!("{x} = '{n}' AND tableoid = '{}'::regclass", rng.pick(&tables)),
            };
            match rng.below(20) {
                0 | 1 if made < 9 => {
                    let mut parents = vec![t.clone()];
                    let other = rng.pick(&tables).to_string();
                    if rng.below(2) == 0 && other != t {
                        parents.push(other);
                    }
                    let own = ["", "z int", "a int NOT NULL DEFAULT 1", "b text DEFAULT '2', y text", "y int, CHECK (y < 5)"][rng.below(5)];
                    if both(&format!("CREATE TABLE t{made} ({own}) INHERITS ({})", parents.join(", "))) {
                        made += 1;
                    }
                }
                2 if rng.below(2) == 0 => {
                    both(&format!("CREATE TRIGGER g{} BEFORE UPDATE OR DELETE ON {t} FOR EACH ROW EXECUTE FUNCTION note()", rng.below(2)));
                }
                2 => {
                    a.execute(&format!("CREATE INDEX ON {t} ({x}, {y})"), &[]).ok();
                }
                3 => {
                    for t in &tables {
                        let own = names(&a, t).pop().unwrap_or_else(|| x.clone());
                        a.execute(&format!("CREATE INDEX ON {t} ({own})"), &[]).ok();
                    }
                }
                4 => {
                    both(&format!("ALTER TABLE {only}{t} ADD COLUMN {} {} {}", ["y", "z", "w", "v"][rng.below(4)], ["int", "text"][rng.below(2)], ["", "DEFAULT 4", "NOT NULL DEFAULT 2", "CHECK (a > 0)"][rng.below(4)]));
                }
                5 => {
                    both(&format!("ALTER TABLE {only}{t} DROP COLUMN {x}"));
                }
                6 => {
                    both(&format!("ALTER TABLE {only}{t} RENAME COLUMN {x} TO {}", ["y", "z", "w", "v"][rng.below(4)]));
                }
                7 => {
                    let what = ["SET NOT NULL", "DROP NOT NULL", "TYPE text", "SET DEFAULT 5", "DROP DEFAULT"][rng.below(5)];
                    both(&format!("ALTER TABLE {only}{t} ALTER COLUMN {x} {what}"));
                }
                8 => {
                    let no = ["", "NO "][rng.below(2)];
                    both(&format!("ALTER TABLE {t} {no}INHERIT {}", rng.pick(&tables)));
                }
                9 if rng.below(4) == 0 => {
                    both(&format!("DROP TABLE {t}{}", ["", " CASCADE"][rng.below(2)]));
                }
                9 => {
                    let other = rng.pick(&tables);
                    both(&format!("ALTER TABLE {only}{t} ADD CONSTRAINT k{} CHECK ({x} <> '{n}')", rng.below(3)));
                    both(&format!("ALTER TABLE {only}{other} DROP CONSTRAINT k{}", rng.below(3)));
                }
                10..=13 => {
                    let v = |rng: &mut Rng| if rng.below(7) == 0 { "NULL".to_string() } else { format!("'{}'", rng.below(6)) };
                    let (p, q) = (v(&mut rng), v(&mut rng));
                    let list = if x == y { format!("({x}) VALUES ({p})") } else { format!("({x}, {y}) VALUES ({p}, {q})") };
                    both(&format!("INSERT INTO {t} {list}"));
                }
                14..=16 => {
                    // zmiana całej rodziny wobec zmian każdej tabeli osobno
                    let source = if x == y { format!("(VALUES ('{n}')) s({x})") } else { format!("(VALUES ('{n}', '2')) s({x}, {y})") };
                    let sql = |t: &str| match rng.0 % 6 {
                        3 => format!("MERGE INTO {t} g USING {source} ON g.{x}::text = s.{x} WHEN MATCHED AND g.{y} IS NULL THEN DELETE WHEN MATCHED THEN UPDATE SET {y} = '3'"),
                        4 => format!("UPDATE {t} g SET {y} = '1' FROM {source} WHERE g.{x}::text = s.{x}"),
                        5 => format!("DELETE FROM {t} g USING {source} WHERE g.{x}::text = s.{x}"),
                        0 => format!("DELETE FROM {t} WHERE {filter}"),
                        1 => format!("UPDATE {t} SET {x} = {y}, {} WHERE {filter}", if x == y { "a = NULL" } else { "" }).replace(", a = NULL", "").replace(",  WHERE", " WHERE"),
                        _ => format!("UPDATE {t} SET {x} = '{n}' WHERE {filter}"),
                    };
                    let whole = sql(&format!("{only}{t}"));
                    let list = if only.is_empty() { family(&a, &t) } else { vec![t.clone()] };
                    let mut tx = b.begin().unwrap();
                    let apart: Result<u64, Error> = list.iter().map(|t| tx.execute(&sql(&format!("ONLY {t}")), &[])).sum();
                    match (a.execute(&whole, &[]), apart) {
                        (Ok(m), Ok(n)) => {
                            assert_eq!(m, n, "{}", at(&whole));
                            tx.commit().unwrap();
                            done[0] += usize::from(m > 0);
                        }
                        (Err(m), Err(n)) => {
                            assert_eq!(m.sqlstate(), n.sqlstate(), "{}: {m} / {n}", at(&whole));
                            tx.rollback();
                        }
                        (m, n) => panic!("{}: {m:?} / {n:?}", at(&whole)),
                    }
                }
                _ => {
                    let list = if only.is_empty() { family(&a, &t) } else { vec![t.clone()] };
                    let what = format!("{x}, {y}, tableoid::regclass::text");
                    let mut got = rows(&a, &format!("SELECT {what} FROM {only}{t} WHERE {filter}"));
                    let mut wanted: Vec<String> = list.iter().flat_map(|t| rows(&b, &format!("SELECT {what} FROM ONLY {t} WHERE {filter}"))).collect();
                    done[1] += usize::from(!got.is_empty());
                    got.sort();
                    wanted.sort();
                    assert_eq!(got, wanted, "{}", at(&filter));
                    let sorted = rows(&a, &format!("SELECT {x}, {y} FROM {only}{t} ORDER BY {x}, {y} LIMIT 4"));
                    let parts: Vec<String> = list.iter().map(|t| format!("SELECT {x} AS p, {y} AS q FROM ONLY {t}")).collect();
                    assert_eq!(sorted, rows(&b, &format!("SELECT * FROM ({}) u ORDER BY p, q LIMIT 4", parts.join(" UNION ALL "))), "{}", at(&t));
                    let joined = |db: &Db, t: &str, one: &str| rows(db, &format!("SELECT count(*) FROM {one} l JOIN {t} r ON l.{x} = r.{x}"));
                    let whole: String = format!("({})", parts.join(" UNION ALL "));
                    let on_b = rows(&b, &format!("SELECT count(*) FROM ONLY {t} l JOIN {whole} r ON l.{x} = r.p"));
                    assert_eq!(joined(&a, &format!("{only}{t}"), &format!("ONLY {t}")), on_b, "{}", at(&t));
                }
            }
            for t in rows(&a, "SELECT table_schema || '.' || table_name FROM information_schema.tables WHERE table_schema IN ('public', 'side')") {
                let mut all = [&a, &b].map(|db| rows(db, &format!("SELECT * FROM ONLY {t}")));
                all.iter_mut().for_each(|r| r.sort());
                assert_eq!(all[0], all[1], "{}", at(&t));
            }
            a.check_integrity().unwrap_or_else(|e| panic!("{}: {e}", at(&filter)));
        }
    }
    assert!(done.iter().all(|&n| n as u64 > rounds), "patterns stopped matching: {done:?}");
}

#[test]
fn changes_through_parent_and_child_wait_for_each_other() {
    for concurrent_writes in [false, true] {
        let db = Db::memory_with(jadeite::Options::new().concurrent_writes(concurrent_writes)).unwrap();
        run(&db, &["CREATE TABLE p (id int PRIMARY KEY, n int)", "CREATE TABLE c (z int, PRIMARY KEY (id)) INHERITS (p)", "INSERT INTO p VALUES (1, 0)", "INSERT INTO c VALUES (2, 0, 0), (3, 0, 0)"]);
        std::thread::scope(|s| {
            for table in ["p", "p", "c"] {
                let db = &db;
                s.spawn(move || {
                    let session = db.session();
                    for _ in 0..60 {
                        let mut tx = session.begin().unwrap();
                        tx.execute(&format!("UPDATE {table} SET n = n + 1 WHERE id = 2"), &[]).unwrap();
                        tx.execute(&format!("UPDATE {table} SET n = n + 1 WHERE id = 3"), &[]).unwrap();
                        tx.commit().unwrap();
                    }
                });
            }
        });
        assert_eq!(rows(&db, "SELECT * FROM c ORDER BY id"), ["2|180|0", "3|180|0"], "{concurrent_writes}");
        db.check_integrity().unwrap();
    }
}

#[test]
fn dump_with_inheritance_loads() {
    let dump = "CREATE TABLE public.p (\n    id integer NOT NULL,\n    s text DEFAULT 'a'::text,\n    CONSTRAINT pos CHECK ((id > 0))\n);\nALTER TABLE public.p OWNER TO postgres;\n\
        CREATE TABLE public.c (\n    z integer,\n    CONSTRAINT pos CHECK ((id > 0))\n)\nINHERITS (public.p);\nCREATE TABLE public.d (\n)\nINHERITS (public.c);\n\
        ALTER TABLE ONLY public.c ALTER COLUMN s SET DEFAULT 'c'::text;\nCOPY public.p (id, s) FROM stdin;\n1\tx\n\\.\nCOPY public.c (id, s, z) FROM stdin;\n2\ty\t5\n\\.\n\
        ALTER TABLE ONLY public.p\n    ADD CONSTRAINT p_pkey PRIMARY KEY (id);\nCREATE INDEX i ON public.c USING btree (z);\n";
    let db = Db::memory().unwrap();
    db.import_dump(dump.as_bytes(), jadeite::ImportOptions::default()).unwrap();
    assert_eq!(rows(&db, "SELECT * FROM p ORDER BY id"), ["1|x", "2|y"]);
    assert_eq!(rows(&db, "INSERT INTO c (id) VALUES (3) RETURNING s"), ["c"]);
    assert_eq!(columns(&db, "c"), "id*^1 s^1 z0");
    db.check_integrity().unwrap();
}

fn fixture() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format31_inherits.jdt")
}

/// Uruchamiane ręcznie, gdy zmienia się format: `cargo test --test inheritance write_format31 -- --ignored`.
#[test]
#[ignore = "writes tests/data/format31_inherits.jdt"]
fn write_format31_inherits() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    run(&db, &[
        "CREATE TABLE a (id int PRIMARY KEY, s text DEFAULT 'a', n int, CONSTRAINT pos CHECK (id > 0), CONSTRAINT own CHECK (n < 9) NO INHERIT)",
        "CREATE TABLE b (s text, z date)",
        "CREATE TABLE c (id int NOT NULL, w int, CONSTRAINT pos CHECK (id > 0)) INHERITS (a, b)",
        "CREATE TABLE d () INHERITS (c)",
        "ALTER TABLE ONLY a ALTER COLUMN n SET NOT NULL",
        "CREATE INDEX c_w ON c (w)",
        "INSERT INTO a VALUES (1, 'x', 1)",
        "INSERT INTO c VALUES (2, 'y', 20, '2026-12-28', 5)",
        "INSERT INTO d VALUES (3, 'z', NULL, NULL, 6)",
    ]);
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format31_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-inherits-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    for n in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert_eq!(rows(&db, "SELECT * FROM a ORDER BY id"), ["1|x|1", "2|y|20", "3|z|NULL"]);
        assert_eq!(rows(&db, "SELECT * FROM b WHERE z IS NOT NULL"), ["y|2026-12-28"]);
        assert_eq!(columns(&db, "c"), "id*1 s^2 n^1 z^1 w0");
        assert_eq!(columns(&db, "d"), "id*^1 s^1 n^1 z^1 w^1");
        assert!(error(&db, "INSERT INTO a VALUES (5, 'q', 9)").contains("\"own\""));
        assert!(error(&db, "INSERT INTO d VALUES (0)").contains("\"pos\""));
        assert!(error(&db, "ALTER TABLE a ALTER COLUMN n SET NOT NULL").starts_with("0A000"));
        run(&db, &["UPDATE a SET n = n WHERE id > 1", &format!("ALTER TABLE a ADD COLUMN more{n} int DEFAULT 1"), "VACUUM"]);
        run(&db, &[&format!("ALTER TABLE a DROP COLUMN more{n}")]);
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

#[test]
fn expression_cannot_change_only_in_the_parent() {
    let db = Db::memory().unwrap();
    run(&db, &[
        "CREATE TABLE a (id int, g int GENERATED ALWAYS AS (id * 2) STORED)",
        "CREATE TABLE b () INHERITS (a)",
        "CREATE TABLE p (id int, g int GENERATED ALWAYS AS (id * 2) STORED) PARTITION BY LIST (id)",
        "CREATE TABLE p1 PARTITION OF p DEFAULT",
    ]);
    for t in ["a", "p"] {
        let sql = format!("ALTER TABLE ONLY {t} ALTER COLUMN g DROP EXPRESSION");
        assert_eq!(error(&db, &sql), "0A000 ALTER TABLE / DROP EXPRESSION must be applied to child tables too");
    }
    // zmianę samego wyrażenia odrzucamy tylko przy partycjach
    let sql = "ALTER TABLE ONLY p ALTER COLUMN g SET EXPRESSION AS (id * 3)";
    assert_eq!(error(&db, sql), "0A000 ALTER TABLE / SET EXPRESSION must be applied to child tables too");
}

/// Kolumny `VIRTUAL` u dziecka liczą się z wyrażenia dziecka (także po `INHERIT` z inną kolejnością kolumn),
/// a własne kolumny wirtualne dziecka nie są wyliczane przy odczycie przez rodzica.
#[test]
fn virtual_columns_use_child_expressions() {
    let db = Db::memory().unwrap();
    run(&db, &[
        "CREATE TABLE p (a int, v int GENERATED ALWAYS AS (a * 2) VIRTUAL NOT NULL)",
        "CREATE TABLE c (b int, v int GENERATED ALWAYS AS (a * 3 + b) VIRTUAL, bad int GENERATED ALWAYS AS (1 / 0) VIRTUAL) INHERITS (p)",
        "CREATE TABLE d (b int, v int GENERATED ALWAYS AS (a * 5 + b) VIRTUAL NOT NULL, a int)",
        "ALTER TABLE d INHERIT p",
        "INSERT INTO p (a) VALUES (2)",
        "INSERT INTO c (a, b) VALUES (2, 1)",
        "INSERT INTO d (a, b) VALUES (2, 3)",
    ]);
    assert_eq!(rows(&db, "SELECT a, v FROM p ORDER BY v"), ["2|4", "2|7", "2|13"]);
    assert_eq!(rows(&db, "SELECT a, v FROM p WHERE v = 7"), ["2|7"]);
    assert_eq!(rows(&db, "SELECT x.k, p.a, p.v FROM (VALUES (1), (2)) x(k) LEFT JOIN p ON x.k = 2 ORDER BY x.k, p.v"), ["1|NULL|NULL", "2|2|4", "2|2|7", "2|2|13"]);
    assert_eq!(rows(&db, "UPDATE p SET a = a + 1 RETURNING a, v, old.v, new.v"), ["3|6|4|6", "3|10|7|10", "3|18|13|18"]);
    assert_eq!(error(&db, "UPDATE p SET a = NULL").split(' ').next().unwrap(), "23502");
    assert_eq!(rows(&db, "DELETE FROM p WHERE v = 10 RETURNING a, v, old.v"), ["3|10|10"]);
    db.check_integrity().unwrap();
}
