//! Indeks `gist` na figurach (0.15.0, 27b): warunki, `ORDER BY ... <-> punkt LIMIT`, `EXCLUDE`. Losowe testy porównują tabelę z indeksem z taką samą
//! bez niego: `JADEITE_SPATIAL_ROUNDS` i `JADEITE_SPATIAL_SEED`.

use jadeite::{Db, Error, Value};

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
    if !["SELECT", "WITH", "EXPLAIN"].iter().any(|w| sql.starts_with(w)) {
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

fn plan(db: &Db, sql: &str) -> String {
    rows(db, &format!("EXPLAIN {sql}")).join("\n")
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn one<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len() as u64) as usize]
    }
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Rodzaj danych jednej rundy: skala współrzędnych i rozmiarów.
#[derive(Clone, Copy)]
struct Data {
    scale: f64,
    size: f64,
    /// Współrzędne na siatce, więc dużo figur dokładnie się dotyka.
    grid: bool,
}

impl Data {
    fn random(rng: &mut Rng) -> Data {
        let scale = [1.0, 100.0, 1e-5, 1e7, 1e13][rng.below(5) as usize];
        Data { scale, size: scale / [2.0, 20.0, 1000.0][rng.below(3) as usize], grid: rng.below(2) == 0 }
    }

    fn number(&self, rng: &mut Rng) -> f64 {
        match rng.below(400) {
            0 => f64::INFINITY,
            1 => f64::NEG_INFINITY,
            2 => f64::NAN,
            3 => 1e60,
            4..20 => 0.0,
            _ => self.plain(rng),
        }
    }

    fn plain(&self, rng: &mut Rng) -> f64 {
        let x = rng.below(2001) as f64 / 1000.0 - 1.0;
        let x = if self.grid { (x * 10.0).round() / 10.0 } else { x };
        // odrobinę za granicą, ale jeszcze w tolerancji operatorów
        let nudge = if rng.below(10) == 0 { [9e-7, -9e-7, 1.1e-6][rng.below(3) as usize] } else { 0.0 };
        x * self.scale + nudge
    }

    fn length(&self, rng: &mut Rng) -> f64 {
        match rng.below(20) {
            0 => 0.0,
            1 => self.scale,
            _ => self.size * rng.below(1000) as f64 / 1000.0,
        }
    }

    fn point(&self, rng: &mut Rng) -> String {
        format!("({},{})", self.number(rng), self.number(rng))
    }

    fn figure(&self, ty: &str, rng: &mut Rng) -> String {
        let (x, y) = (self.number(rng), self.number(rng));
        match ty {
            "point" => format!("({x},{y})"),
            "box" => format!("({x},{y}),({},{})", x + self.length(rng), y + self.length(rng)),
            "circle" => format!("<({x},{y}),{}>", self.length(rng)),
            _ => {
                let n = 1 + rng.below(5);
                let points: Vec<_> = (0..n).map(|_| format!("({},{})", x + self.length(rng), y + self.length(rng))).collect();
                format!("({})", points.join(","))
            }
        }
    }
}

const TYPES: [&str; 4] = ["point", "box", "polygon", "circle"];

/// Losowy warunek na kolumnie `f` typu `ty`.
fn condition(ty: &str, data: &Data, rng: &mut Rng) -> String {
    let (op, other) = match ty {
        "point" => match rng.below(4) {
            0 => ("<@", rng.one(&["box", "polygon", "circle"])),
            1 => ("~=", "point"),
            _ => (rng.one(&["<<", ">>", "<<|", "|>>", "<^", ">^"]), "point"),
        },
        "box" if rng.below(6) == 0 => ("@>", "point"),
        _ => (rng.one(&["&&", "&&", "@>", "<@", "~=", "<<", ">>", "&<", "&>", "<<|", "|>>", "&<|", "|&>"]), ty),
    };
    let value = data.figure(other, rng);
    let flipped = match op {
        "<@" => "@>",
        "@>" => "<@",
        op => op,
    };
    if rng.below(4) == 0 { format!("'{value}'::{other} {flipped} f") } else { format!("f {op} '{value}'::{other}") }
}

/// Porównuje zapytanie na tabeli z indeksem i bez; zwraca, czy indeks został użyty.
fn same(db: &Db, sql: &str, context: &str) -> bool {
    let wanted = try_rows(db, &sql.replace("$t", "plain"));
    let found = try_rows(db, &sql.replace("$t", "indexed"));
    // skrajne liczby mogą przepełnić działanie w wierszu, do którego indeks nie sięga
    let Ok(wanted) = wanted else { return false };
    assert_eq!(found.unwrap_or_else(|e| panic!("{context}: {sql}: {e}")), wanted, "{context}: {sql}");
    plan(db, &sql.replace("$t", "indexed")).contains("ix")
}

#[test]
fn index_gives_the_same_rows_as_a_full_scan() {
    let (rounds, seed) = (env("JADEITE_SPATIAL_ROUNDS", 12), env("JADEITE_SPATIAL_SEED", 1));
    let (mut used, mut asked) = ([0; 2], [0; 2]);
    for round in 0..rounds {
        let mut rng = Rng((seed + round).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        (0..5).for_each(|_| _ = rng.next());
        let (ty, data) = (TYPES[((seed + round) % 4) as usize], Data::random(&mut rng));
        let context = format!("seed {} type {ty}", seed + round);
        let db = db(&[]);
        for t in ["plain", "indexed"] {
            run(&db, &[&format!("CREATE TABLE {t} (id int PRIMARY KEY, g int NOT NULL, f {ty}, pad text)")]);
        }
        // indeks: zwykły, na kilku częściach, częściowy albo na wyrażeniu; zakładany na pustej albo pełnej tabeli
        let kind = rng.below(4);
        let index = match kind {
            0 => "CREATE INDEX ix ON indexed USING gist (g, f)",
            1 => "CREATE INDEX ix ON indexed USING gist (f) WHERE g < 2",
            _ => "CREATE INDEX ix ON indexed USING gist (f)",
        };
        let scope = ["g = 1", "g = 1", "true", "true"][kind as usize];
        let early = rng.below(2) == 0;
        if early {
            run(&db, &[index]);
        }
        let change = |db: &Db, sql: &str| {
            for t in ["plain", "indexed"] {
                run(db, &[&sql.replace("$t", t)]);
            }
        };
        let count = 200 + rng.below(1200);
        let values: Vec<_> = (0..count)
            .map(|id| match rng.below(30) {
                0 => format!("({id}, {}, NULL, 'x')", rng.below(3)),
                _ => format!("({id}, {}, '{}', 'x')", rng.below(3), data.figure(ty, &mut rng)),
            })
            .collect();
        change(&db, &format!("INSERT INTO $t VALUES {}", values.join(", ")));
        if !early {
            run(&db, &[index]);
        }
        for step in 0..40 {
            if step % 10 == 9 {
                let (a, b) = (rng.below(count), rng.below(count));
                change(&db, &format!("UPDATE $t SET f = '{}', g = {} WHERE id BETWEEN {a} AND {}", data.figure(ty, &mut rng), rng.below(3), a + 5));
                change(&db, &format!("DELETE FROM $t WHERE id BETWEEN {b} AND {}", b + 20));
            }
            let mut filter = condition(ty, &data, &mut rng);
            if rng.below(4) == 0 {
                filter = format!("{filter} AND {}", condition(ty, &data, &mut rng));
            }
            asked[0] += 1;
            used[0] += usize::from(same(&db, &format!("SELECT id FROM $t WHERE {scope} AND {filter} ORDER BY id"), &context));
            // przy równych odległościach kolejność wierszy jest dowolna, więc porównujemy same odległości
            let (point, limit) = (data.point(&mut rng), [1, 3, 10, 50, 2000][rng.below(5) as usize]);
            let filter = match rng.below(4) {
                0 => format!(" AND {filter}"),
                1 => " AND id % 7 = 0".into(),
                _ => String::new(),
            };
            let distance = if rng.below(3) == 0 { format!("'{point}'::point <-> f") } else { format!("f <-> '{point}'::point") };
            asked[1] += 1;
            used[1] += usize::from(same(&db, &format!("SELECT {distance} AS d FROM $t WHERE {scope}{filter} ORDER BY {distance} LIMIT {limit}"), &context));
        }
        db.check_integrity().unwrap();
    }
    println!("index used: {used:?} of {asked:?}");
    assert!(used[0] * 4 > asked[0] && used[1] * 4 > asked[1], "index used: {used:?} of {asked:?}");
}

#[test]
fn exclusion_matches_a_full_scan() {
    let (rounds, seed) = (env("JADEITE_SPATIAL_ROUNDS", 12), env("JADEITE_SPATIAL_SEED", 1));
    let (mut accepted, mut refused) = (0, 0);
    for round in 0..rounds {
        let seed = seed + round;
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        (0..5).for_each(|_| _ = rng.next());
        let (ty, data) = (TYPES[(seed % 4) as usize], Data::random(&mut rng));
        let op = if ty == "point" || rng.below(4) == 0 { "~=" } else { "&&" };
        // druga część z zakresem: dwie rzeczy w tym samym miejscu, ale nie w tym samym czasie
        let timed = rng.below(3) == 0;
        let db = db(&[
            &format!("CREATE TABLE plain (id int PRIMARY KEY, k int, f {ty}, r int4range)"),
            &format!("CREATE TABLE t (id int PRIMARY KEY, k int, f {ty}, r int4range, EXCLUDE USING gist (k WITH =, f WITH {op}{}))", if timed { ", r WITH &&" } else { "" }),
        ]);
        for id in 0..80 {
            let (f, k, from) = (data.figure(ty, &mut rng), rng.one(&["1", "1", "2", "NULL"]), rng.below(50));
            let r = format!("int4range({from}, {})", from + 5);
            let old = if rng.below(5) == 0 { rows(&db, "SELECT id FROM plain ORDER BY id DESC LIMIT 1").pop() } else { None };
            let also = if timed { format!(" AND r && {r}") } else { String::new() };
            let clash = format!("SELECT count(*) FROM plain WHERE k = {k} AND f {op} '{f}'::{ty}{also} AND id <> {}", old.as_deref().unwrap_or("-1"));
            let Ok(clash) = try_rows(&db, &clash) else { continue };
            let write = |t: &str| match &old {
                Some(old) => format!("UPDATE {t} SET k = {k}, f = '{f}', r = {r} WHERE id = {old}"),
                None => format!("INSERT INTO {t} VALUES ({id}, {k}, '{f}', {r})"),
            };
            match try_rows(&db, &write("t")) {
                Ok(_) => {
                    assert_eq!(clash, ["0"], "seed {seed}: {}", write("t"));
                    run(&db, &[&write("plain")]);
                    accepted += 1;
                }
                Err(Error::Sql(e)) if e.code == "23P01" => {
                    assert_ne!(clash, ["0"], "seed {seed}: {}: {e:?}", write("t"));
                    refused += 1;
                }
                Err(e) => panic!("seed {seed}: {}: {e}", write("t")),
            }
        }
        db.check_integrity().unwrap();
        // szukanie najbliższych działa też na indeksie ograniczenia
        let near = |t: &str| rows(&db, &format!("SELECT f <-> '(0,0)'::point AS d FROM {t} WHERE k = 1 ORDER BY f <-> '(0,0)'::point LIMIT 5"));
        assert_eq!(near("t"), near("plain"), "seed {seed}");
    }
    assert!(accepted > rounds * 10 && refused > rounds, "{accepted}/{refused}");
}

#[test]
fn exclusion_messages_and_definitions() {
    let db = db(&[
        "CREATE TABLE stand (id int PRIMARY KEY, name text, place box, CONSTRAINT free EXCLUDE USING gist (place WITH &&))",
        "INSERT INTO stand VALUES (1, 'a', '(2,2),(0,0)'), (2, 'b', '(5,5),(3,3)'), (3, 'c', NULL), (4, 'd', NULL)",
        "CREATE TABLE f (p point, b box, g polygon, c circle, l lseg, s path, i line, n int, r int4range)",
    ]);
    assert_eq!(
        error(&db, "INSERT INTO stand VALUES (5, 'e', '(3,3),(1,1)')"),
        "23P01 conflicting key value violates exclusion constraint \"free\" / Key (place)=((3,3),(1,1)) conflicts with existing key (place)=((2,2),(0,0))."
    );
    run(&db, &["UPDATE stand SET place = place + point(0.5,0.5) WHERE id = 1", "INSERT INTO stand VALUES (5, 'e', '(9,9),(8,8)') ON CONFLICT DO NOTHING"]);
    assert_eq!(rows(&db, "INSERT INTO stand VALUES (6, 'f', '(9,9),(8,8)') ON CONFLICT DO NOTHING"), ["0"]);
    assert_eq!(rows(&db, "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'free'"), ["EXCLUDE USING gist (place WITH &&)"]);
    assert_eq!(rows(&db, "SELECT o.oprname, o.oprleft::regtype FROM pg_constraint c JOIN pg_operator o ON o.oid = ANY(c.conexclop) WHERE conname = 'free'"), ["&&|box"]);

    run(&db, &["CREATE INDEX i1 ON f USING gist (p, n)", "CREATE INDEX i2 ON f USING gist (b box_ops, c circle_ops, g poly_ops, r)", "CREATE INDEX i3 ON f USING gist (box(p, p + point(1,1)))"]);
    let class = "SELECT string_agg(c.opcname, ',' ORDER BY k.i) FROM pg_index x CROSS JOIN LATERAL unnest(x.indclass) WITH ORDINALITY AS k(oid, i) JOIN pg_opclass c ON c.oid = k.oid WHERE x.indexrelid = ";
    assert_eq!(rows(&db, &format!("{class}'i2'::regclass")), ["box_ops,circle_ops,poly_ops,range_ops"]);
    for (sql, wanted) in [
        ("CREATE INDEX ON f USING gist (l)", "42704 data type lseg has no default operator class for access method \"gist\""),
        ("CREATE INDEX ON f USING gist (s)", "42704 data type path has no default operator class for access method \"gist\""),
        ("CREATE INDEX ON f USING gist (i)", "42704 data type line has no default operator class for access method \"gist\""),
        ("CREATE INDEX ON f (p)", "42704 data type point has no default operator class for access method \"btree\""),
        ("CREATE INDEX ON f USING gist (p box_ops)", "42804 operator class \"box_ops\" does not accept data type point"),
        ("CREATE INDEX ON f USING gist (n point_ops)", "42804 operator class \"point_ops\" does not accept data type integer"),
        ("ALTER TABLE f ADD EXCLUDE USING gist (p WITH &&)", "42883 operator does not exist: point && point"),
        ("ALTER TABLE f ADD EXCLUDE USING gist (p WITH =)", "42883 operator does not exist: point = point"),
        ("ALTER TABLE f ADD EXCLUDE USING gist (n WITH ~=)", "42883 operator does not exist: integer ~= integer"),
        ("ALTER TABLE f ADD EXCLUDE USING gist (b WITH =)", "42809 operator =(box,box) is not a member of the operator family of this index / The exclusion operator must be related to the index operator class for the constraint."),
        ("ALTER TABLE f ADD EXCLUDE USING gist (b WITH <<|)", "42809 operator <<| is not commutative / Only commutative operators can be used in exclusion constraints."),
        ("ALTER TABLE f ADD EXCLUDE USING gist (l WITH =)", "42704 data type lseg has no default operator class for access method \"gist\""),
        ("CREATE TABLE w (p point, r int4range, UNIQUE (p, r WITHOUT OVERLAPS))", "42883 operator does not exist: point = point"),
        ("ALTER TABLE f ALTER c TYPE path USING NULL", "42704 data type path has no default operator class for access method \"gist\""),
    ] {
        let found = error(&db, sql);
        assert!(found == wanted || found.starts_with("42704") && sql.starts_with("CREATE TABLE w"), "{sql}: {found}");
    }
    run(&db, &[
        "INSERT INTO f (p, b, c, g, r, n) VALUES ('(1,1)', '(1,1),(0,0)', '<(0,0),1>', '((0,0))', '[1,2)', 1)",
        "DROP INDEX i3",
        "ALTER TABLE f ALTER p TYPE box",
        "ALTER TABLE f ADD CONSTRAINT x EXCLUDE USING gist (c WITH &&, r WITH &&) WHERE (n > 0) DEFERRABLE",
        "REINDEX TABLE f",
    ]);
    assert!(error(&db, "INSERT INTO f (c, r, n) VALUES ('<(1,1),0.5>', '[1,5)', 2)").contains("Key (c, r)=(<(1,1),0.5>, [1,5)) conflicts with existing key (c, r)=(<(0,0),1>, [1,2))."));
    run(&db, &["INSERT INTO f (c, r, n) VALUES ('<(1,1),0.5>', '[2,5)', 2), ('<(1,1),0.5>', '[1,5)', 0)"]);
    db.check_integrity().unwrap();
}

/// Punkty na siatce 100 × 100, id = 100x + y.
const GRID: &str = "INSERT INTO t SELECT x * 100 + y, x % 5, point(x, y) FROM generate_series(0, 99) x, generate_series(0, 99) y";

#[test]
fn queries_use_the_index() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, g int, p point)",
        GRID,
        "CREATE INDEX by_place ON t USING gist (p)",
        "CREATE TABLE city (id int PRIMARY KEY, at point)",
        "INSERT INTO city VALUES (1, '(10.1,10.2)'), (2, '(-5,-5)'), (3, '(1000,50.2)')",
    ]);
    for (sql, wanted) in [
        ("SELECT id FROM t WHERE p <@ box '(3.5,4.5),(2.5,3.5)'", vec!["304"]),
        ("SELECT id FROM t WHERE box '(3.5,4.5),(2.5,3.5)' @> p", vec!["304"]),
        ("SELECT id FROM t WHERE p <@ circle '<(50,50),1>' ORDER BY id", vec!["4950", "5049", "5050", "5051", "5150"]),
        ("SELECT id FROM t WHERE p ~= '(7,8)'", vec!["708"]),
        ("SELECT id FROM t WHERE p <@ polygon '((0,0),(1.5,0),(0,1.5))' ORDER BY id", vec!["0", "1", "100"]),
        ("SELECT id FROM t WHERE p << '(1,0)' AND p <<| '(0,2)' ORDER BY id", vec!["0", "1"]),
        ("SELECT id FROM t ORDER BY p <-> '(10.1,10.2)' LIMIT 3", vec!["1010", "1011", "1110"]),
        ("SELECT id, p <-> '(10.1,10.2)' AS d FROM t WHERE g = 1 AND id % 2 = 0 ORDER BY d LIMIT 1", vec!["1110|0.921954445729289"]),
        ("SELECT id FROM t WHERE p >> '(20,0)' ORDER BY '(0,0.2)' <-> p LIMIT 2", vec!["2100", "2101"]),
    ] {
        assert!(plan(&db, sql).contains("using by_place on t"), "{sql}: {}", plan(&db, sql));
        assert_eq!(rows(&db, sql), wanted, "{sql}");
    }
    // najbliższy dla każdego wiersza innej tabeli
    let each = "SELECT c.id, n.id FROM city c, LATERAL (SELECT id FROM t ORDER BY t.p <-> c.at LIMIT 1) n ORDER BY c.id";
    assert_eq!(rows(&db, each), ["1|1010", "2|0", "3|9950"]);
    assert_eq!(rows(&db, "SELECT c.id, (SELECT t.id FROM t ORDER BY t.p <-> c.at LIMIT 1) FROM city c ORDER BY 1"), ["1|1010", "2|0", "3|9950"]);
    // z parametrem, także z planu z pamięci
    for (x, id) in [(3.0, "300"), (70.0, "7000")] {
        let near = db.query("SELECT id FROM t ORDER BY p <-> point($1, 0) LIMIT 1", &[Value::Double(x)]).unwrap().next().unwrap().unwrap()[0].to_string();
        assert_eq!(near, id);
    }
    // figura, której odległość trzeba policzyć z wiersza, i wiersz bez wartości
    run(&db, &["CREATE TABLE area (id int PRIMARY KEY, b box)", "INSERT INTO area SELECT id, box(p, p + point(0.5, 0.5)) FROM t", "INSERT INTO area VALUES (-1, NULL)", "CREATE INDEX ON area USING gist (b)"]);
    for (x, id) in [(3.0, "300"), (70.0, "7000")] {
        let near = db.query("SELECT id FROM area ORDER BY b <-> point($1, 0) LIMIT 1", &[Value::Double(x)]).unwrap().next().unwrap().unwrap()[0].to_string();
        assert_eq!(near, id);
        let all = db.query("SELECT id FROM area ORDER BY b <-> point($1, 0) LIMIT 20000", &[Value::Double(x)]).unwrap().map(|r| r.unwrap()[0].to_string()).collect::<Vec<_>>();
        assert_eq!((all.len(), all[10_000].as_str()), (10_001, "-1"));
    }
    // bez LIMIT, malejąco i z NULL-em indeks nie pomaga, a wynik jest ten sam
    assert!(!plan(&db, "SELECT id FROM t ORDER BY p <-> '(0,0)'").contains("by_place"));
    assert_eq!(rows(&db, "SELECT id FROM t ORDER BY p <-> '(0,0)' DESC LIMIT 1"), ["9999"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM t WHERE p <@ NULL::box"), ["0"]);
    assert_eq!(rows(&db, "SELECT count(*) FROM (SELECT id FROM t ORDER BY p <-> NULL::point LIMIT 7) q"), ["7"]);
}

/// Wierszy bez wartości nie ma w indeksie, a należą na koniec wyniku.
#[test]
fn rows_without_a_value_come_last() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, g int, p point)",
        GRID,
        "UPDATE t SET p = NULL WHERE id >= 20 AND id % 2 = 0",
        "DELETE FROM t WHERE id > 20 AND id % 2 = 1",
        "CREATE INDEX by_place ON t USING gist (p)",
    ]);
    let sql = "SELECT id FROM t ORDER BY p <-> '(0,0)' LIMIT 23";
    assert!(plan(&db, sql).contains("by_place"));
    let wanted: Vec<String> = (0..20).chain([20, 22, 24]).map(|n| n.to_string()).collect();
    assert_eq!(rows(&db, sql), wanted);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE p IS NOT NULL ORDER BY p <-> '(0,0)' LIMIT 23"), wanted[..20]);
}

#[test]
fn partitions_are_merged_by_distance() {
    let db = db(&[
        "CREATE TABLE t (id int, g int, p point) PARTITION BY HASH (id)",
        "CREATE TABLE t0 PARTITION OF t FOR VALUES WITH (MODULUS 3, REMAINDER 0)",
        "CREATE TABLE t1 PARTITION OF t FOR VALUES WITH (MODULUS 3, REMAINDER 1)",
        "CREATE TABLE t2 PARTITION OF t FOR VALUES WITH (MODULUS 3, REMAINDER 2)",
        "CREATE INDEX by_place ON t USING gist (p)",
        GRID,
    ]);
    let sql = "SELECT id FROM t ORDER BY p <-> '(0,0.1)' LIMIT 6";
    assert!(plan(&db, sql).contains("Merge Append"), "{}", plan(&db, sql));
    assert_eq!(rows(&db, sql), ["0", "1", "100", "101", "2", "200"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE p <@ box '(1,1),(0,0)' ORDER BY id"), ["0", "1", "100", "101"]);
    db.check_integrity().unwrap();
}

fn fixture() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format31_geometry_index.jdt")
}

/// Uruchamiane ręcznie, gdy zmienia się format: `cargo test --test geometry_index write_format31 -- --ignored`.
#[test]
#[ignore]
fn write_format31_geometry_index() {
    let _ = std::fs::remove_file(fixture());
    let db = Db::open(fixture()).unwrap();
    run(&db, &[
        "CREATE TABLE t (id int PRIMARY KEY, g int, p point, b box, c circle, y polygon, r int4range, CONSTRAINT x EXCLUDE USING gist (g WITH =, b WITH &&, r WITH &&),
            CONSTRAINT same EXCLUDE USING gist (p WITH ~=) DEFERRABLE)",
        "INSERT INTO t SELECT n, n % 3, point(n - 50, n / 7.0), box(point(n, n), point(n + n % 9, n + 0.5)), circle(point(-n, n), n / 10.0), polygon(box(point(n, 0), point(n + 1, n))), int4range(n, n + 2)
            FROM generate_series(1, 100) n",
        "INSERT INTO t VALUES (101, 1, '(NaN,1)', '(Infinity,5),(1,-Infinity)', '<(1e300,0),1e300>', '((NaN,1),(2,3))', '[900,)'), (102, 1, NULL, NULL, NULL, NULL, NULL)",
        "CREATE INDEX i_p ON t USING gist (p)",
        "CREATE INDEX i_b ON t USING gist (g, b)",
        "CREATE INDEX i_c ON t USING gist (c) WHERE g > 0",
        "CREATE INDEX i_y ON t USING gist (y)",
    ]);
    db.check_integrity().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format31_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-geometry-index-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    for _ in 0..2 {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert!(error(&db, "INSERT INTO t (id, g, b, r) VALUES (200, 1, '(10,10),(9,9)', '[10,20)')").contains("\"x\""));
        assert!(error(&db, "INSERT INTO t (id, p) VALUES (200, '(-49,0.14285714285714285)')").contains("\"same\""));
        assert_eq!(rows(&db, "SELECT id FROM t WHERE p <@ circle '<(0,7),1.1>' ORDER BY id"), ["49", "50", "51"]);
        assert_eq!(rows(&db, "SELECT id FROM t ORDER BY p <-> '(-49,0)' LIMIT 2"), ["1", "2"]);
        assert_eq!(rows(&db, "SELECT id FROM t WHERE g = 1 AND b && box '(4,4),(3.9,3.9)' ORDER BY id"), ["4", "101"]);
        let holding = rows(&db, "SELECT id FROM t WHERE g > 0 AND c @> '(-50,50)'::point ORDER BY id");
        assert_eq!(holding, rows(&db, "SELECT id FROM t WHERE g > 0 AND coalesce(c) @> '(-50,50)'::point ORDER BY id"));
        assert!(holding.contains(&"50".to_string()));
        run(&db, &["INSERT INTO t (id, p) VALUES (200, '(0,0)')", "DELETE FROM t WHERE id = 200", "REINDEX TABLE t", "VACUUM"]);
        db.check_integrity().unwrap();
        db.close().unwrap();
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}
