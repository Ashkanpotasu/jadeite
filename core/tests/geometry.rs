//! Typy geometryczne (0.15.0, 27a): kolumny, części figur, operatory i zgodność z tym, co mówi o nich `pg_operator`.
//! Rundy i ziarno: `JADEITE_GEOMETRY_ROUNDS`, `JADEITE_GEOMETRY_SEED`.

use jadeite::{Db, Error, Geometry, Point, Value};
use std::path::PathBuf;

const TYPES: [&str; 7] = ["point", "lseg", "path", "box", "polygon", "line", "circle"];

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
    let rows = db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>())?;
    Ok(rows.iter().map(|r| r.values().iter().map(text).collect::<Vec<_>>().join("|")).collect())
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    try_rows(db, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn one(db: &Db, expr: &str) -> String {
    rows(db, &format!("SELECT {expr}")).remove(0)
}

fn code(db: &Db, sql: &str) -> String {
    let r = if sql.starts_with("SELECT") { try_rows(db, sql).map(drop) } else { db.execute(sql, &[]).map(drop) };
    r.expect_err(sql).sqlstate().to_string()
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    /// Małe liczby, żeby figury często się stykały, nachodziły na siebie i były równe.
    fn number(&mut self) -> f64 {
        [0.0, 1.0, 2.0, 3.0, 5.0, -1.0, -2.5, 0.5, 4.0, 10.0][self.below(10)]
    }

    fn points(&mut self, n: usize) -> String {
        (0..n).map(|_| format!("({},{})", self.number(), self.number())).collect::<Vec<_>>().join(",")
    }

    fn figure(&mut self, ty: &str) -> String {
        let n = 1 + self.below(5);
        match ty {
            "point" => self.points(1),
            "lseg" => format!("[{}]", self.points(2)),
            "box" => self.points(2),
            "path" if self.below(2) == 0 => format!("[{}]", self.points(n)),
            "path" | "polygon" => format!("({})", self.points(n)),
            "line" => format!("{{{},{},{}}}", self.number(), 1 + self.below(3), self.number()),
            _ => format!("<{},{}>", self.points(1), self.below(5)),
        }
    }
}

fn env(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

/// Komutator i zaprzeczenie z `pg_operator` naprawdę nimi są, a wartości przechodzą przez tabelę bez zmian.
#[test]
fn operators_agree_with_the_catalog() {
    let db = db(&[]);
    let list = "(600, 601, 602, 603, 604, 628, 718)";
    let sql = format!(
        "SELECT o.oprname, o.oprleft::regtype, o.oprright::regtype, c.oprname, n.oprname FROM pg_operator o LEFT JOIN pg_operator c ON c.oid = o.oprcom \
         LEFT JOIN pg_operator n ON n.oid = o.oprnegate WHERE o.oprleft IN {list} AND o.oprright IN {list}"
    );
    let ops: Vec<Vec<String>> = rows(&db, &sql).iter().map(|r| r.split('|').map(String::from).collect()).collect();
    // znak `?||` i podobne mają w sobie `|`, więc granice wyznaczają nazwy typów
    let ops: Vec<[String; 5]> = ops
        .iter()
        .map(|w| {
            let l = w.iter().position(|x| TYPES.contains(&x.as_str())).unwrap();
            let rest = w[l + 2..].join("|");
            let (com, neg) = rest.rsplit_once('|').unwrap();
            [w[..l].join("|"), w[l].clone(), w[l + 1].clone(), com.into(), neg.into()]
        })
        .collect();
    assert!(ops.len() > 130, "{}", ops.len());
    assert!(ops.iter().any(|o| o[0] == "?||" && o[3] == "?||"), "{ops:?}");
    let mut rng = Rng(env("JADEITE_GEOMETRY_SEED").unwrap_or(0x2715));
    for _ in 0..env("JADEITE_GEOMETRY_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 10 } else { 60 }) {
        for [op, l, r, com, neg] in &ops {
            let (a, b) = (format!("'{}'::{l}", rng.figure(l)), format!("'{}'::{r}", rng.figure(r)));
            let got = match try_rows(&db, &format!("SELECT {a} {op} {b}")) {
                Ok(r) => r[0].clone(),
                // dzielenie przez punkt (0,0)
                Err(e) if e.sqlstate() == "22012" && op == "/" => continue,
                Err(e) => panic!("{a} {op} {b}: {e}"),
            };
            // `path + path` ma w PostgreSQL wpisany komutator, choć łączy ścieżki po kolei
            if com != "NULL" && !(op == "+" && l == "path") {
                let other = one(&db, &format!("{b} {com} {a}"));
                let near = |x: &str, y: &str| matches!((x.parse::<f64>(), y.parse::<f64>()), (Ok(x), Ok(y)) if (x - y).abs() < 1e-9);
                // punkt przecięcia bywa liczony z drugiej strony, więc ostatnie cyfry mogą się różnić
                let point = matches!(op.as_str(), "#");
                assert!(got == other || near(&got, &other) || point && (got == "NULL") == (other == "NULL"), "{a} {op} {b}: {got}, {com}: {other}");
            }
            if neg != "NULL" {
                assert_ne!(got, one(&db, &format!("{a} {neg} {b}")), "{a} {op} {b}, {neg}");
            }
            if op == "<->" && matches!((l.as_str(), r.as_str()), ("box", "box") | ("polygon", "polygon")) {
                assert!(got.parse::<f64>().unwrap() >= 0.0);
            }
            // co leży w środku, to jest w odległości zero (poza ścieżką: tam liczy się odległość od samej linii)
            if op == "@>" && r == "point" && l != "path" && got == "true" {
                let far: f64 = one(&db, &format!("{a} <-> {b}")).parse().unwrap();
                assert!(far <= 1.1e-6, "{a} @> {b}, but {far}");
            }
        }
    }
}

#[test]
fn values_survive_storage() {
    let path = std::env::temp_dir().join(format!("jadeite-geometry-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut rng = Rng(77);
    let mut expected = Vec::new();
    {
        let db = Db::open(&path).unwrap();
        run(&db, &["CREATE TABLE t (id int PRIMARY KEY, point point, lseg lseg, path path, box box, polygon polygon, line line, circle circle, list box[])"]);
        for id in 0..200 {
            let values: Vec<String> = TYPES.iter().map(|t| if rng.below(8) == 0 { "NULL".into() } else { format!("'{}'", rng.figure(t)) }).collect();
            let list = format!("'{{{};NULL}}'", rng.figure("box"));
            db.execute(&format!("INSERT INTO t VALUES ({id}, {}, {list})", values.join(", ")), &[]).unwrap();
            let shown: Vec<_> = TYPES.iter().zip(&values).map(|(t, v)| one(&db, &format!("{v}::{t}"))).collect();
            expected.push(format!("{id}|{}|{}", shown.join("|"), one(&db, &format!("{list}::box[]"))));
        }
        db.check_integrity().unwrap();
    }
    let db = Db::open(&path).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(rows(&db, "SELECT * FROM t ORDER BY id"), expected);
    drop(db);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

#[test]
fn parts_can_be_read_and_changed() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, p point, b box, l line, a point[])",
        "INSERT INTO t VALUES (1, '(1,2)', '(3,3),(0,0)', '{1,2,3}', '{\"(1,2)\"}')",
        "UPDATE t SET p[0] = 5, p[1] = 6, b[1] = point(-1, -1), l[2] = 9, a[2] = '(7,7)'",
    ]);
    assert_eq!(rows(&db, "SELECT p, b, l, a, p[0], b[0], (b[1])[0], a[1], (a[2])[1] FROM t"), [
        "(5,6)|(3,3),(-1,-1)|{1,2,9}|{\"(1,2)\",\"(7,7)\"}|5|(3,3)|-1|(1,2)|7"
    ]);
    run(&db, &["INSERT INTO t (id, p) VALUES (2, NULL)", "UPDATE t SET p[0] = 1", "UPDATE t SET p[1] = NULL"]);
    assert_eq!(rows(&db, "SELECT p FROM t ORDER BY id"), ["(1,6)", "NULL"]);
    for (sql, expected) in [
        ("UPDATE t SET p[2] = 1", "2202E"),
        ("UPDATE t SET p[0:1] = p", "0A000"),
        ("SELECT p[0:1] FROM t", "0A000"),
        ("SELECT (circle(p, 1))[0] FROM t", "42804"),
    ] {
        assert_eq!(code(&db, sql), expected, "{sql}");
    }
    run(&db, &["CREATE FUNCTION f(p point) RETURNS point LANGUAGE plpgsql AS 'BEGIN p[0] := p[1] * 2; RETURN p; END'"]);
    assert_eq!(one(&db, "f('(1,4)')"), "(8,4)");
}

/// `=` figur ma tolerancję i patrzy na pole, więc żadna droga (IN, JOIN, CASE) nie może porównywać bajtów.
#[test]
fn equality_is_the_operator_everywhere() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, c circle, s lseg)",
        "INSERT INTO t VALUES (1, '<(1,1),2>', '[(0,0),(1,1)]'), (2, '<(9,9),2.0000000001>', '[(0,0),(1.0000000001,1)]'), (3, '<(1,1),3>', '[(1,1),(0,0)]'), (4, NULL, NULL)",
    ]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE c = '<(0,0),2>' ORDER BY id"), ["1", "2"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE c IN ('<(0,0),2>', '<(0,0),7>') ORDER BY id"), ["1", "2"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE c IN (SELECT circle '<(5,5),2>') ORDER BY id"), ["1", "2"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE c NOT IN (SELECT circle '<(5,5),2>') ORDER BY id"), ["3"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE c = ANY (ARRAY[circle '<(5,5),2>']) ORDER BY id"), ["1", "2"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE CASE c WHEN '<(5,5),2>' THEN true END ORDER BY id"), ["1", "2"]);
    assert_eq!(rows(&db, "SELECT a.id, b.id FROM t a JOIN t b ON a.c = b.c ORDER BY 1, 2"), ["1|1", "1|2", "2|1", "2|2", "3|3"]);
    assert_eq!(rows(&db, "SELECT a.id, b.id FROM t a JOIN t b USING (s) ORDER BY 1, 2"), ["1|1", "1|2", "2|1", "2|2", "3|3"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE c > ALL (SELECT circle '<(5,5),2>') ORDER BY id"), ["3"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE c BETWEEN '<(0,0),2>' AND '<(0,0),2.5>' ORDER BY id"), ["1", "2"]);
    assert_eq!(one(&db, "lseg '[(0,0),(3,4)]' < lseg '[(0,0),(0,9)]'"), "true");
    for sql in ["SELECT DISTINCT c FROM t", "SELECT c FROM t ORDER BY c", "SELECT c FROM t GROUP BY c", "SELECT max(c) FROM t", "SELECT c FROM t EXCEPT SELECT c FROM t",
        "SELECT point '(1,2)' = point '(1,2)'"]
    {
        assert_eq!(code(&db, sql), "42883", "{sql}");
    }
    assert_eq!(code(&db, "SELECT id FROM t WHERE s BETWEEN s AND s"), "0A000");
}

/// Funkcje o nazwach typów nie zasłaniają funkcji i kolumn użytkownika.
#[test]
fn names_still_belong_to_the_user() {
    let db = db(&[
        "CREATE TABLE path (point int PRIMARY KEY, line text, box int, circle int)",
        "INSERT INTO path (point, line, box) VALUES (1, 'x', 2)",
        "CREATE FUNCTION area(a int, b int) RETURNS int LANGUAGE sql AS 'SELECT a * b'",
        "CREATE FUNCTION box(a text) RETURNS text LANGUAGE sql AS 'SELECT a || a'",
    ]);
    assert_eq!(rows(&db, "SELECT point, line, box, path.circle, area(point, box), box(line) FROM path"), ["1|x|2|NULL|2|xx"]);
    assert_eq!(one(&db, "area(box '(1,1),(0,0)')"), "1");
}

#[test]
fn stored_expressions_and_parameters() {
    let db = db(&[
        "CREATE TABLE t (id int PRIMARY KEY, p point DEFAULT point(1, 1), b box GENERATED ALWAYS AS (box(p)) STORED, x float8 GENERATED ALWAYS AS (p[0]) VIRTUAL, CHECK (p <-> '(0,0)' < 100))",
        "CREATE INDEX i ON t ((p <-> point '(0,0)'))",
        "CREATE VIEW v AS SELECT id, p + '(1,1)' AS q FROM t WHERE p <@ box '(5,5),(0,0)'",
        "INSERT INTO t (id) VALUES (1)",
    ]);
    let p = Value::from(Geometry::Point(Point::new(3.0, 4.0)));
    db.execute("INSERT INTO t (id, p) VALUES ($1, $2)", &[Value::Integer(2), p.clone()]).unwrap();
    assert_eq!(code(&db, "INSERT INTO t (id, p) VALUES (3, '(100,1)')"), "23514");
    assert_eq!(rows(&db, "SELECT * FROM t ORDER BY id"), ["1|(1,1)|(1,1),(1,1)|1", "2|(3,4)|(3,4),(3,4)|3"]);
    assert_eq!(rows(&db, "SELECT * FROM v ORDER BY id"), ["1|(2,2)", "2|(4,5)"]);
    assert_eq!(rows(&db, "SELECT id FROM t WHERE p <-> point '(0,0)' > 4"), ["2"]);
    let found: Vec<_> = db.query("SELECT id FROM t WHERE p ~= $1", &[p]).unwrap().map(|r| r.unwrap()[0].clone()).collect();
    assert_eq!(found, [Value::Integer(2)]);
    db.check_integrity().unwrap();
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/format31_geometry.jdt")
}

const STORED: &str = "1|(1,2)|[(0,0),(1,1)]|[(1,2),(3,4)]|(3,3),(0,0)|((0,0),(4,0),(0,4))|{1,-1,0.5}|<(1,2),3>|{(1,1),(0,0);NULL}";

#[test]
#[ignore = "writes tests/data/format31_geometry.jdt"]
fn write_format31_geometry() {
    assert!(!fixture().exists(), "remove the old file first");
    let db = Db::open(fixture()).unwrap();
    run(&db, &[
        "CREATE TABLE t (id int PRIMARY KEY, p point, s lseg, h path, b box, g polygon, l line, c circle, a box[])",
        "CREATE INDEX i ON t ((p[0]))",
        "INSERT INTO t VALUES (1, '(1,2)', '[(0,0),(1,1)]', '[(1,2),(3,4)]', '(0,0),(3,3)', '((0,0),(4,0),(0,4))', '{1,-1,0.5}', '<(1,2),3>', '{(1,1),(0,0);NULL}')",
    ]);
    db.close().unwrap();
    let _ = std::fs::remove_file(format!("{}-wal", fixture().display()));
}

#[test]
fn format31_file_opens() {
    let path = std::env::temp_dir().join(format!("jadeite-format31-geometry-{}.jdt", std::process::id()));
    std::fs::copy(fixture(), &path).unwrap();
    {
        let db = Db::open(&path).unwrap();
        db.check_integrity().unwrap();
        assert_eq!(rows(&db, "SELECT * FROM t WHERE p[0] = 1"), [STORED]);
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}

/// Krotek z figurami nie da się porównać: `=` z tolerancją nie należy do żadnej kolejności.
#[test]
fn rows_with_figures_cannot_be_compared() {
    let db = db(&["CREATE TABLE t (id int, c circle)", "INSERT INTO t VALUES (1, '<(0,0),1>')"]);
    for cond in ["(c, id) = (c, id)", "(c, id) <> (c, id)", "(c, id) < (c, id)", "(c, id) IN ((c, id))", "(c, id) IN (SELECT c, id FROM t)"] {
        assert_eq!(code(&db, &format!("SELECT {cond} FROM t")), "0A000", "{cond}");
    }
    assert_eq!(rows(&db, "SELECT id FROM t WHERE c = '<(5,5),1>' AND id = 1"), ["1"]);
}

/// Plik zapisany przez 0.14.0, w którym `point`, `path` i `box` to typy użytkownika. Nazwa bez schematu dalej znaczy tam te typy: w opisach tabel,
/// w treści funkcji i w zapytaniach.
#[test]
fn user_types_from_before_the_built_in_ones_keep_their_names() {
    let path = std::env::temp_dir().join(format!("jadeite-user-types-{}.jdt", std::process::id()));
    std::fs::copy(fixture().with_file_name("format30_user_types.jdt"), &path).unwrap();
    let db = Db::open(&path).unwrap();
    let one = |sql: &str| rows(&db, sql).remove(0);
    assert_eq!(one("SELECT id, p, q, b, bs, f, g FROM t"), "1|(1,2)|/a|a|{a}|(3,4)|7");
    assert_eq!(one("SELECT * FROM v"), "1|1|3|(5,6)|a|b");
    db.execute("INSERT INTO t (id, q, f) VALUES (2, '/b', ROW(5, 6)::point)", &[]).unwrap();
    assert_eq!(code(&db, "INSERT INTO t (id, b) VALUES (3, 'b')"), "23514");
    assert_eq!(code(&db, "INSERT INTO t (id, f) VALUES (3, ROW(9, 9))"), "23514");
    assert_eq!(code(&db, "INSERT INTO app.u VALUES (1, ROW(0, 0))"), "23514");
    assert_eq!(one("SELECT f(ROW(1, 2)::point), f(p, '/x'::path), g(4) FROM t WHERE id = 2"), "11|11|(4,4)");
    // typ wbudowany ma pełną nazwę, także obok typu użytkownika
    db.execute("CREATE TABLE two (a pg_catalog.point DEFAULT '(1,2)'::pg_catalog.point, b point DEFAULT ROW(3,4)::point)", &[]).unwrap();
    db.execute("INSERT INTO two DEFAULT VALUES", &[]).unwrap();
    assert_eq!(one("SELECT * FROM two"), "(1,2)|(3,4)");
    // `line` nikt nie zajął
    assert_eq!(one("SELECT '{1,2,3}'::line"), "{1,2,3}");
    for sql in ["CREATE TYPE circle AS (r int)", "CREATE DOMAIN circle AS int", "CREATE TYPE lseg AS ENUM ('a')", "ALTER TYPE point RENAME TO polygon"] {
        assert_eq!(code(&db, sql), "0A000", "{sql}");
    }
    db.check_integrity().unwrap();
    // po zmianie nazwy `point` znaczy już typ wbudowany, a zapisane teksty idą za typem
    for sql in ["ALTER TYPE point RENAME TO spot", "ALTER TYPE box RENAME TO kind", "ALTER DOMAIN path RENAME TO file"] {
        db.execute(sql, &[]).unwrap();
    }
    assert_eq!(one("SELECT * FROM v WHERE id = 2"), "2|1|3|(5,6)|a|b");
    db.execute("INSERT INTO t (id, q, f) VALUES (4, '/d', ROW(5, 6))", &[]).unwrap();
    assert_eq!(code(&db, "INSERT INTO t (id, b) VALUES (5, 'b')"), "23514");
    assert_eq!(one("SELECT '(1,2)'::point + '(1,1)'"), "(2,3)");
    db.check_integrity().unwrap();
    db.close().unwrap();
    let db = Db::open(&path).unwrap();
    assert_eq!(rows(&db, "SELECT count(*) FROM t"), ["3"]);
    drop(db);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
}
