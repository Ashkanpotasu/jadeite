//! Własne typy zakresów (0.14.0, 26f2): `CREATE TYPE ... AS RANGE`.

use jadeite::{Db, Error, Value};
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

#[test]
fn columns_functions_and_metadata() {
    let db = db(&[
        "CREATE TYPE span AS RANGE (subtype = time)",
        "CREATE TYPE textrange AS RANGE (subtype = text, collation = \"C\", multirange_type_name = texts)",
        "CREATE TABLE shift (id int PRIMARY KEY, t span, m span_multirange, n textrange[] DEFAULT ARRAY[textrange('a', 'c')], EXCLUDE USING gist (t WITH &&))",
        "INSERT INTO shift (id, t, m) VALUES (1, '[08:00,12:00)', '{[8:00,9:00),[9:00,10:00)}'), (2, span('12:00', '16:30', '[]'), '{}'), (3, 'empty', NULL)",
    ]);
    assert_eq!(rows(&db, "SELECT * FROM shift ORDER BY t"), [
        "3|empty|NULL|{\"[a,c)\"}",
        "1|[08:00:00,12:00:00)|{[08:00:00,10:00:00)}|{\"[a,c)\"}",
        "2|[12:00:00,16:30:00]|{}|{\"[a,c)\"}",
    ]);
    assert_eq!(rows(&db, "SELECT id FROM shift WHERE t @> time '16:30'"), ["2"]);
    assert_eq!(error(&db, "INSERT INTO shift VALUES (4, '[11:00,12:00]')"), "23P01 conflicting key value violates exclusion constraint \"shift_t_excl\" / \
        Key (t)=([11:00:00,12:00:00]) conflicts with existing key (t)=([08:00:00,12:00:00)).");
    assert_eq!(rows(&db, "SELECT lower(t), upper_inc(t), pg_typeof(t), pg_typeof(m), range_merge(t, '[20:00,21:00)') FROM shift WHERE id = 2"),
        ["12:00:00|true|span|span_multirange|[12:00:00,21:00:00)"]);
    assert_eq!(rows(&db, "SELECT range_agg(t), range_intersect_agg(t) FROM shift WHERE id < 3"), ["{[08:00:00,16:30:00]}|empty"]);
    // konstruktory: też w FROM, z tablicy, jako rzutowanie jednego literału
    assert_eq!(rows(&db, "SELECT * FROM textrange('a', 'b') x, unnest(texts(textrange('c', 'd'), textrange('x', NULL))) y"), ["[a,b)|[c,d)", "[a,b)|[x,)"]);
    assert_eq!(rows(&db, "SELECT texts(), texts(VARIADIC ARRAY[textrange('a', 'b')]), textrange('[a,b]'), texts('{[a,b]}')"), ["{}|{[a,b)}|[a,b]|{[a,b]}"]);
    assert!(error(&db, "SELECT textrange('a')::int").starts_with("22P02 malformed range literal"));
    assert_eq!(error(&db, "SELECT textrange(1, 2)"), "42883 function textrange(integer, integer) does not exist or is not supported");
    assert!(error(&db, "SELECT textrange('a', 'b') && span('1:00', '2:00')").starts_with("42883 operator does not exist: textrange && span"));
    assert_eq!(rows(&db, "SELECT udt_name, data_type FROM information_schema.columns WHERE table_name = 'shift'"),
        ["int4|integer", "span|USER-DEFINED", "span_multirange|USER-DEFINED", "_textrange|ARRAY"]);
    assert_eq!(rows(&db, "SELECT rngtypid::regtype, rngsubtype::regtype, rngmultitypid::regtype, rngcollation::regcollation FROM pg_range WHERE rngtypid > 16383::oid ORDER BY 1::text"),
        ["span|time without time zone|span_multirange|-", "textrange|text|texts|\"C\""]);
    db.check_integrity().unwrap();
}

#[test]
fn type_names_of_results() {
    let db = db(&["CREATE TYPE span AS RANGE (subtype = time)", "CREATE TABLE t (a span, b span_multirange, c span[])"]);
    let rows = db.query("SELECT a, b, c FROM t", &[]).unwrap();
    let names: Vec<String> = rows.columns().iter().map(|c| rows.type_name(c.data_type)).collect();
    assert_eq!(names, ["span", "span_multirange", "span[]"]);
}

/// Tekst zakresu chwil zależy od strefy sesji, tak jak przy `tstzrange`.
#[test]
fn time_zone_of_the_session() {
    let db = db(&[
        "CREATE DOMAIN moment AS timestamptz",
        "CREATE TYPE tzspan AS RANGE (subtype = timestamptz)",
        "CREATE TYPE dspan AS RANGE (subtype = moment)",
        "CREATE TABLE t (w tzspan, d dspan)",
        "INSERT INTO t VALUES ('[2026-07-01 00:00,2026-08-01)', '[2026-07-01 00:00,2026-08-01)')",
    ]);
    for bad in ["(w::text)", "((tzspan_multirange(w))::text)", "(d::text)", "(date(upper(w)))"] {
        assert!(error(&db, &format!("CREATE INDEX i ON t ({bad})")).starts_with("42P17"), "{bad}");
    }
    let s = db.session();
    s.execute("SET TIME ZONE 'Europe/Warsaw'", &[]).unwrap();
    let got: Vec<_> = s.query("SELECT w, d FROM t WHERE w @> timestamptz '2026-07-01 02:00'", &[]).unwrap().map(|r| r.unwrap()).collect();
    assert_eq!(got.len(), 1);
    let got: Vec<_> = s.query("SELECT w::text || d::text FROM t", &[]).unwrap().map(|r| r.unwrap()[0].to_string()).collect();
    assert_eq!(got, ["[\"2026-07-01 02:00:00+02\",\"2026-08-01 02:00:00+02\")".repeat(2)]);
    for bad in [
        "ALTER TABLE t ADD x tzspan DEFAULT '[2026-07-01,)'",
        "ALTER TABLE t ADD x dspan DEFAULT '[2026-07-01,)'",
        "ALTER TABLE t ADD x tzspan DEFAULT tzspan('2026-07-01', NULL)",
        "CREATE VIEW v AS SELECT w && '{[2026-07-01,)}'::tzspan_multirange AS o FROM t",
        "CREATE VIEW v AS SELECT w && '[today,)'::tzspan AS o FROM t",
    ] {
        assert_eq!(s.execute(bad, &[]).map_err(|e| e.sqlstate().to_string()), Err("0A000".into()), "{bad}");
    }
    s.execute("ALTER TABLE t ADD x tzspan DEFAULT '[2026-07-01 00:00+00,)'", &[]).unwrap();
}

#[test]
fn definition_errors() {
    let db = db(&[
        "CREATE TYPE r AS RANGE (subtype = int)", "CREATE DOMAIN d AS int", "CREATE FUNCTION f(int) RETURNS int LANGUAGE sql AS 'SELECT 1'",
        "CREATE FUNCTION diff(text, text) RETURNS float8 LANGUAGE sql AS 'SELECT 1.0::float8'",
    ]);
    for (options, code) in [
        ("x AS RANGE (collation = \"C\")", "42601 type attribute \"subtype\" is required"),
        ("x AS RANGE (subtype = int, nope = 1)", "42601 type attribute \"nope\" not recognized"),
        ("x AS RANGE (subtype = int, subtype = int)", "42601 conflicting or redundant options"),
        ("x AS RANGE (subtype = nope)", "42704 type \"nope\" does not exist"),
        ("x AS RANGE (subtype = json)", "42704 data type json has no default operator class for access method \"btree\""),
        ("x AS RANGE (subtype = int, collation = \"C\")", "42809 range collation specified but subtype does not support collation"),
        ("x AS RANGE (subtype = int, subtype_opclass = text_ops)", "42804 operator class \"text_ops\" does not accept data type integer"),
        ("x AS RANGE (subtype = int, canonical = f)", "42P17 cannot specify a canonical function without a pre-created shell type"),
        ("x AS RANGE (subtype = int, subtype_diff = nope)", "42883 function nope(integer, integer) does not exist"),
        ("x AS RANGE (subtype = text, subtype_diff = diff)", "42P17 range subtype diff function diff(text, text) must be immutable"),
        ("x AS RANGE (subtype = int, multirange_type_name = d)", "42710 type \"d\" already exists"),
        ("x AS RANGE (subtype = int, multirange_type_name = x)", "42710 type \"x\" already exists"),
        ("r AS RANGE (subtype = int)", "42710 type \"r\" already exists"),
        ("r_multirange AS RANGE (subtype = int)", "42710 type \"r_multirange\" already exists"),
        ("f AS RANGE (subtype = int)", "42723 a function named \"f\" already exists in schema \"public\" / A range type also creates constructor functions with its own name."),
    ] {
        assert_eq!(error(&db, &format!("CREATE TYPE {options}")), code, "{options}");
    }
    for name in ["r", "r_multirange"] {
        assert_eq!(error(&db, &format!("CREATE FUNCTION {name}(a text) RETURNS int LANGUAGE sql AS 'SELECT 1'")),
            format!("42723 function \"{name}\" already exists as a constructor of the range type"));
    }
    assert!(error(&db, "ALTER FUNCTION f(int) RENAME TO r").starts_with("42723"));
    assert!(error(&db, "ALTER TYPE r RENAME TO f").starts_with("42723"));
    // nieudana instrukcja nie zostawia połowy typu
    assert_eq!(rows(&db, "SELECT count(*) FROM pg_type WHERE typtype IN ('r', 'm') AND oid > 16383::oid"), ["2"]);
    run(&db, &["CREATE TYPE ok AS RANGE (subtype = float8, subtype_diff = float8mi)", "CREATE TYPE d2 AS RANGE (subtype = d, subtype_opclass = int4_ops)"]);
}

/// Zapisane wyrażenia wołają konstruktor po nazwie typu, więc zmiana nazwy albo schematu musi je poprawić.
#[test]
fn renaming_and_dropping() {
    let db = db(&[
        "CREATE SCHEMA s",
        "CREATE TYPE s.r AS RANGE (subtype = text)",
        "CREATE TABLE t (id int PRIMARY KEY, a s.r DEFAULT s.r('a', 'b'), m s.r_multirange GENERATED ALWAYS AS (s.r_multirange(a)) STORED, CHECK (a <@ s.r('a', 'zz')))",
        "CREATE INDEX i ON t ((a * s.r('a', 'c')))",
        "CREATE VIEW v AS SELECT id, s.r(lower(a), 'x') AS w FROM t",
        "INSERT INTO t (id) VALUES (1)",
        "ALTER TYPE s.r RENAME TO \"New r\"",
        "ALTER TYPE s.r_multirange SET SCHEMA public",
        "INSERT INTO t (id) VALUES (2)",
        "ALTER SCHEMA s RENAME TO z",
        "INSERT INTO t (id) VALUES (3)",
        "ALTER TYPE z.\"New r\" SET SCHEMA public",
        "INSERT INTO t (id) VALUES (4)",
        "ALTER TYPE r_multirange RENAME TO rs",
        "INSERT INTO t (id) VALUES (5)",
    ]);
    assert_eq!(rows(&db, "SELECT count(*), min(m::text) FROM t WHERE a * \"New r\"('a', 'c') = '[a,b)'"), ["5|{[a,b)}"]);
    assert_eq!(rows(&db, "SELECT DISTINCT w FROM v"), ["[a,x)"]);
    assert_eq!(rows(&db, "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE contype = 'c'"), ["CHECK ((a <@ public.\"New r\"('a', 'zz')))"]);
    db.check_integrity().unwrap();
    let list = "2BP01 cannot drop type \"New r\" because other objects depend on it";
    assert!(error(&db, "DROP TYPE \"New r\"").starts_with(list), "{}", error(&db, "DROP TYPE \"New r\""));
    assert_eq!(error(&db, "DROP TYPE rs"), "2BP01 cannot drop type rs because type \"New r\" requires it");
    run(&db, &["DROP TYPE \"New r\" CASCADE"]);
    assert_eq!(rows(&db, "SELECT * FROM t"), ["1", "2", "3", "4", "5"]);
    assert_eq!(error(&db, "SELECT * FROM v"), "42P01 relation \"v\" does not exist");
    assert_eq!(rows(&db, "SELECT count(*) FROM pg_range WHERE rngtypid > 16383::oid"), ["0"]);
    db.check_integrity().unwrap();
}

/// Końce z innego typu użytkownika: warunki domeny, nowe etykiety `ENUM`, atrybuty typu złożonego.
#[test]
fn bounds_of_user_types() {
    let db = db(&[
        "CREATE DOMAIN pos AS int CHECK (VALUE > 0)",
        "CREATE TYPE posrange AS RANGE (subtype = pos)",
        "CREATE TYPE size AS ENUM ('s', 'm', 'l')",
        "CREATE TYPE sizes AS RANGE (subtype = size)",
        "CREATE TYPE pt AS (x int, y text)",
        "CREATE TYPE pts AS RANGE (subtype = pt)",
        "CREATE TABLE t (id int PRIMARY KEY, p posrange, s sizes UNIQUE, c pts, CHECK (s <> '[s,m)'), CHECK (s <> sizes('m', 'l')))",
        "CREATE INDEX ON t USING gist (s)",
        "INSERT INTO t VALUES (1, '[1,5]', '[m,l]', pts(ROW(1, 'a'), ROW(1, 'b')))",
    ]);
    let refused = "23514 value for domain pos violates check constraint \"pos_check\"";
    for sql in ["SELECT posrange(-1, 5)", "SELECT '[-1,5)'::posrange", "UPDATE t SET p = '(,0)'", "SELECT posmultirange(posrange(0, 1))", "SELECT '{[0,1)}'::posmultirange"] {
        assert_eq!(error(&db, sql), refused, "{sql}");
    }
    assert_eq!(rows(&db, "SELECT p @> 5::pos, upper(p), (lower(c)).y, c @> ROW(1, 'ab')::pt FROM t"), ["true|5|a|true"]);
    // etykieta przed innymi zmienia kolejność, więc indeksy są budowane od nowa
    run(&db, &["ALTER TYPE size ADD VALUE 'xs' BEFORE 's'", "INSERT INTO t (id, s) VALUES (2, '[xs,s)')", "ALTER TYPE size RENAME VALUE 'm' TO 'mid'"]);
    assert_eq!(rows(&db, "SELECT s FROM t ORDER BY s"), ["[xs,s)", "[mid,l]"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE s @> 'mid'::size"), ["1"]);
    for r in ["[s,mid)", "[mid,l)"] {
        assert!(error(&db, &format!("INSERT INTO t (id, s) VALUES (3, '{r}')")).starts_with("23514 new row for relation \"t\""));
    }
    run(&db, &["ALTER TYPE pt RENAME ATTRIBUTE y TO label"]);
    assert_eq!(rows(&db, "SELECT (upper(c)).label FROM t WHERE id = 1"), ["b"]);
    assert_eq!(error(&db, "ALTER TYPE pt ADD ATTRIBUTE z int"), "0A000 cannot alter type \"pt\" because range type pts uses it");
    assert!(error(&db, "DROP TYPE size").starts_with("2BP01"));
    run(&db, &["DROP TYPE size CASCADE", "DROP TYPE pt CASCADE", "DROP DOMAIN pos CASCADE"]);
    assert_eq!(rows(&db, "SELECT * FROM t ORDER BY id"), ["1", "2"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM pg_range WHERE rngtypid > 16383::oid"), ["0"]);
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
}

/// Punkty modelu; każdy ma swoją wartość w typie, rosnąco. Końcami zakresów są tylko nieparzyste, więc parzyste leżą między nimi.
const POINTS: usize = 27;

/// Typ końców i jego punkty.
struct Axis {
    name: &'static str,
    subtype: &'static str,
    values: Vec<String>,
}

fn axes() -> Vec<Axis> {
    let make = |name, subtype, f: &dyn Fn(usize) -> String| Axis { name, subtype, values: (0..POINTS).map(f).collect() };
    let letter = |i: usize| (b'a' + i as u8) as char;
    vec![
        make("ints", "int", &|i| (i as i64 * 3 - 40).to_string()),
        make("floats", "float8", &|i| match i {
            0 => "-Infinity".into(),
            25 => "Infinity".into(),
            26 => "NaN".into(),
            _ => format!("{}", i as f64 / 7.0 - 2.0),
        }),
        make("texts", "text, collation = \"C\"", &|i| if i < 13 { letter(i).to_uppercase().to_string() } else { letter(i).to_string() }),
        // w indeksie jest tylko początek tekstu, tu wspólny
        make("longs", "varchar", &|i| format!("the same beginning, {}", letter(i))),
        make("locals", "text, collation = \"en-x-icu\"", &|i| if i % 2 == 0 { letter(i / 2).to_string() } else { letter(i / 2).to_uppercase().to_string() }),
        make("labels", "label", &|i| format!("v{}", (i * 7) % 27)),
        make("pairs", "pair", &|i| if i % 3 == 2 { format!("({},)", i / 3) } else { format!("({},{})", i / 3, letter(i % 3)) }),
        make("lists", "int[]", &|i| if i % 2 == 0 { format!("{{{}}}", i / 2) } else { format!("{{{},NULL}}", i / 2) }),
        make("nested", "int4range", &|i| if i % 3 == 2 { format!("[{},)", i / 3) } else { format!("[{},{})", i / 3, i / 3 + 1 + i % 3) }),
        make("times", "timestamptz", &|i| format!("2026-03-{:02} 12:00+00", i + 1)),
        make("small", "small_pos", &|i| (i + 1).to_string()),
    ]
}

impl Axis {
    fn multi(&self) -> String {
        format!("{}_multirange", self.name)
    }

    /// Zakres jako wyrażenie i zbiór jego punktów.
    fn range(&self, rng: &mut Rng) -> (String, u32) {
        if rng.below(10) == 0 {
            return (format!("'empty'::{}", self.name), 0);
        }
        let (a, b) = (rng.below(13), rng.below(13));
        let (a, b) = (a.min(b), a.max(b));
        let (low, high) = (rng.below(8) > 0, rng.below(8) > 0);
        let (li, ui) = (rng.below(2) == 0, rng.below(2) == 0);
        let from = if low { 1 + 2 * a + usize::from(!li) } else { 0 };
        let to = if high { 1 + 2 * b + usize::from(ui) } else { POINTS };
        let bound = |on: bool, n: usize| if on { format!("'{}'", self.values[1 + 2 * n]) } else { "NULL".into() };
        let flags = format!("{}{}", if li { '[' } else { '(' }, if ui { ']' } else { ')' });
        (format!("{}({}, {}, '{flags}')", self.name, bound(low, a), bound(high, b)), (from..to).fold(0, |s, p| s | 1 << p))
    }

    fn multirange(&self, rng: &mut Rng) -> (String, u32) {
        let list: Vec<_> = (0..rng.below(4)).map(|_| self.range(rng)).collect();
        (format!("{}({})", self.multi(), list.iter().map(|r| r.0.as_str()).collect::<Vec<_>>().join(", ")), list.iter().fold(0, |s, r| s | r.1))
    }

    /// Zbiór punktów wartości, policzony samym `@>`.
    fn points(&self, db: &Db, sql: &str) -> u32 {
        let ty = self.subtype.split(',').next().unwrap();
        let sums = self.values.iter().enumerate().map(|(p, v)| format!("CASE WHEN x @> '{v}'::{ty} THEN {} ELSE 0 END", 1u32 << p)).collect::<Vec<_>>();
        rows(db, &format!("SELECT {} FROM (SELECT {sql}) s(x)", sums.join(" + ")))[0].parse().unwrap()
    }
}

/// Dla każdego typu końców: działania zgadzają się ze zbiorami punktów, a tabela z indeksami i `EXCLUDE` z tym samym modelem.
#[test]
fn every_subtype_matches_sets_of_points() {
    let env = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let rounds = env("JADEITE_USER_RANGE_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 25 } else { 150 });
    let mut rng = Rng(env("JADEITE_USER_RANGE_SEED").unwrap_or(1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let labels = (0..POINTS).map(|i| format!("'v{}'", (i * 7) % 27)).collect::<Vec<_>>().join(", ");
    let db = db(&[&format!("CREATE TYPE label AS ENUM ({labels})"), "CREATE TYPE pair AS (n int, s text)", "CREATE DOMAIN small_pos AS smallint CHECK (VALUE > 0)"]);
    for x in axes() {
        run(&db, &[
            &format!("CREATE TYPE {0} AS RANGE (subtype = {1}, multirange_type_name = {0}_multirange)", x.name, x.subtype),
            &format!("CREATE TABLE t (id int PRIMARY KEY, r {}, m {}, CONSTRAINT apart EXCLUDE USING gist (r WITH &&))", x.name, x.multi()),
            &format!("CREATE TABLE all_of (id int PRIMARY KEY, r {} UNIQUE, m {})", x.name, x.multi()),
            "CREATE INDEX ON all_of USING gist (r)", "CREATE INDEX ON all_of USING gist (m)", "CREATE INDEX ON all_of (m, r DESC)",
        ]);
        let (first, last) = (|s: u32| s.trailing_zeros(), |s: u32| 31 - s.leading_zeros());
        let mut kept: Vec<u32> = Vec::new();
        let mut stored: Vec<(u32, u32)> = Vec::new();
        for id in 0..rounds as usize {
            let value = |rng: &mut Rng, many: bool| if many { x.multirange(rng) } else { x.range(rng) };
            let (ka, kb) = (rng.below(2) == 0, rng.below(2) == 0);
            let ((a, sa), (b, sb)) = (value(&mut rng, ka), value(&mut rng, kb));
            assert_eq!(x.points(&db, &a), sa, "{a}");
            let some = sa != 0 && sb != 0;
            let want = [
                sb & !sa == 0,
                sa & !sb == 0,
                sa & sb != 0,
                some && last(sa) < first(sb),
                some && last(sb) < first(sa),
                some && last(sa) <= last(sb),
                some && first(sa) >= first(sb),
            ];
            let sql = format!("SELECT {}", ["@>", "<@", "&&", "<<", ">>", "&<", "&>"].map(|op| format!("{a} {op} {b}")).join(", "));
            assert_eq!(rows(&db, &sql)[0], want.map(|w| w.to_string()).join("|"), "{sql}");
            let (ma, mb) = (x.multirange(&mut rng), x.multirange(&mut rng));
            for (op, set) in [("+", ma.1 | mb.1), ("*", ma.1 & mb.1), ("-", ma.1 & !mb.1)] {
                let sql = format!("{} {op} {}", ma.0, mb.0);
                assert_eq!(x.points(&db, &sql), set, "{sql}");
                assert_eq!(rows(&db, &format!("SELECT ({sql})::text::{} = ({sql}) + '{{}}', isempty({sql})", x.multi())), [format!("true|{}", set == 0)], "{sql}");
            }
            // EXCLUDE odrzuca dokładnie to, co nachodzi na coś zapisanego
            let (r, set) = x.range(&mut rng);
            let clash = kept.iter().any(|k| k & set != 0);
            match try_rows(&db, &format!("INSERT INTO t VALUES ({id}, {r}, {})", ma.0)) {
                Ok(_) => assert!(!clash, "{r} should have been rejected"),
                Err(e) => assert!(clash && e.sqlstate() == "23P01", "{r}: {e}"),
            }
            if !clash {
                kept.push(set);
            } else if rng.below(6) == 0 {
                run(&db, &["DELETE FROM t"]);
                kept.clear();
            }
            // równe zbiory to równe wartości, więc UNIQUE widzi powtórzenia
            match try_rows(&db, &format!("INSERT INTO all_of VALUES ({}, {r}, {})", stored.len(), ma.0)) {
                Ok(_) => {
                    assert!(stored.iter().all(|s| s.0 != set), "{r} is already there");
                    stored.push((set, ma.1));
                }
                Err(e) => assert!(e.sqlstate() == "23505" && stored.iter().any(|s| s.0 == set), "{r}: {e}"),
            }
            if id % 5 == 0 {
                for (col, many) in [("r", false), ("m", true)] {
                    let of = |s: &(u32, u32)| if many { s.1 } else { s.0 };
                    let ids = |f: &dyn Fn(u32) -> bool| (0..stored.len()).filter(|i| f(of(&stored[*i]))).map(|i| i.to_string()).collect::<Vec<_>>();
                    let find = |cond: &str| rows(&db, &format!("SELECT id FROM all_of WHERE {cond} ORDER BY id"));
                    assert_eq!(find(&format!("{col} && {a}")), ids(&|s| s & sa != 0), "{col} && {a}");
                    assert_eq!(find(&format!("{col} @> {a}")), ids(&|s| sa & !s == 0), "{col} @> {a}");
                    assert_eq!(find(&format!("{col} <@ {a}")), ids(&|s| s & !sa == 0), "{col} <@ {a}");
                    if sa != 0 {
                        assert_eq!(find(&format!("{col} << {a}")), ids(&|s| s != 0 && last(s) < first(sa)), "{col} << {a}");
                    }
                    let p = rng.below(POINTS);
                    let point = format!("{col} @> '{}'::{}", x.values[p], x.subtype.split(',').next().unwrap());
                    assert_eq!(find(&point), ids(&|s| s >> p & 1 == 1), "{point}");
                }
            }
        }
        // kolejność z indeksu jest ta sama co z sortowania w pamięci
        assert_eq!(rows(&db, "SELECT r FROM all_of ORDER BY r"), rows(&db, "SELECT r FROM all_of ORDER BY coalesce(r)"), "{}", x.name);
        assert_eq!(rows(&db, "SELECT id FROM all_of ORDER BY m, r DESC"), rows(&db, "SELECT id FROM all_of ORDER BY coalesce(m), coalesce(r) DESC"), "{}", x.name);
        db.check_integrity().unwrap();
        run(&db, &["DROP TABLE t, all_of", &format!("DROP TYPE {}", x.name)]);
    }
}

// ---------------------------------------------------------------- zgodność pliku

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format30_user_ranges.jdt")
}

/// Plik wzorcowy z własnymi zakresami; uruchamiany ręcznie, raz na wersję formatu.
#[test]
#[ignore = "writes tests/data/format30_user_ranges.jdt"]
fn write_format30_user_ranges() {
    assert!(!fixture().exists(), "remove the old file first");
    let db = Db::open(fixture()).unwrap();
    run(&db, &[
        "CREATE SCHEMA s",
        "CREATE TYPE pair AS (n int, s text)",
        "CREATE TYPE textrange AS RANGE (subtype = text, collation = \"en-x-icu\", multirange_type_name = s.texts)",
        "CREATE TYPE s.pairs AS RANGE (subtype = pair)",
        "COMMENT ON TYPE textrange IS 'one'",
        "COMMENT ON TYPE s.texts IS 'many'",
        "CREATE TABLE t (r textrange PRIMARY KEY, m s.texts DEFAULT s.texts(textrange('a', 'B')), p s.pairs[], EXCLUDE USING gist (r WITH &&))",
        "CREATE INDEX i ON t (m)",
        "INSERT INTO t (r, p) VALUES ('[a,B)', ARRAY[s.pairs('(1,x)', NULL)]), ('empty', NULL)",
        "CREATE VIEW v AS SELECT textrange(lower(r), 'z') AS w FROM t",
    ]);
    db.close().unwrap();
}

#[test]
fn format30_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-format30-user-ranges-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(rows(&db, "SELECT * FROM t ORDER BY r"), ["empty|{[a,B)}|NULL", "[a,B)|{[a,B)}|{\"[\\\"(1,x)\\\",)\"}"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM t WHERE m = s.texts(textrange('a', 'B')) AND r @> 'b'::text"), ["1"]);
    assert!(error(&db, "INSERT INTO t (r) VALUES ('[A,b)')").starts_with("23P01 "));
    assert_eq!(rows(&db, "SELECT w FROM v ORDER BY w"), ["[a,z)", "(,z)"].map(String::from).into_iter().rev().collect::<Vec<_>>());
    assert_eq!(rows(&db, "SELECT obj_description('textrange'::regtype, 'pg_type'), obj_description('s.texts'::regtype, 'pg_type')"), ["one|many"]);
    run(&db, &["INSERT INTO t VALUES ('[c,d)')", "CREATE TYPE pairrange AS RANGE (subtype = pair)", "DROP TYPE textrange CASCADE"]);
    db.check_integrity().unwrap();
    db.close().unwrap();
    std::fs::remove_file(&path).unwrap();
}
