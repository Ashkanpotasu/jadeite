//! Raporty (0.11.0, 23c): `ROLLUP`/`CUBE`/`GROUPING SETS`, `WITHIN GROUP`, `FETCH ... WITH TIES`, `EXCLUDE` i okna oparte na innych.
//! Pojedyncze wyniki i błędy porównuje z PostgreSQL plik `data/postgres/reports.sql`; tu są losowe prawa, widoki, parametry i plany.

use jadeite::{Db, Value};

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }
}

fn rows_with(db: &Db, sql: &str, params: &[Value]) -> Vec<String> {
    let rows = db.query(sql, params).and_then(|r| r.collect::<Result<Vec<_>, _>>()).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows.iter().map(|r| r.values().iter().map(Value::to_string).collect::<Vec<_>>().join("|")).collect()
}

fn rows(db: &Db, sql: &str) -> Vec<String> {
    rows_with(db, sql, &[])
}

fn sorted(db: &Db, sql: &str) -> Vec<String> {
    let mut out = rows(db, sql);
    out.sort();
    out
}

fn exec(db: &Db, sql: &str) {
    db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn code(db: &Db, sql: &str) -> String {
    let r = db.query(sql, &[]).and_then(|r| r.collect::<Result<Vec<_>, _>>());
    r.err().unwrap_or_else(|| panic!("{sql} should fail")).sqlstate().to_string()
}

/// Tabela z powtórzeniami i NULL-ami w każdej kolumnie.
fn table(db: &Db, rng: &mut Rng, n: usize) {
    exec(db, "CREATE TABLE t (id int PRIMARY KEY, a int, b text, c numeric, v int)");
    exec(db, "CREATE INDEX t_v ON t (v)");
    for id in 0..n {
        let a = rng.pick(&["NULL", "1", "2", "3"]);
        let b = rng.pick(&["NULL", "'x'", "'y'", "''"]);
        let c = rng.pick(&["NULL", "1", "1.0", "2.5"]);
        let v = if rng.below(8) == 0 { "NULL".to_string() } else { rng.below(12).to_string() };
        exec(db, &format!("INSERT INTO t VALUES ({id}, {a}, {b}, {c}, {v})"));
    }
}

/// Losowy element GROUP BY i zestawy, które ma dać (kolumny jako bity: a = 1, b = 2, c = 4).
fn group_item(rng: &mut Rng, depth: usize) -> (String, Vec<u8>) {
    const NAMES: [&str; 3] = ["a", "b", "c"];
    let unit = |rng: &mut Rng| {
        let i = rng.below(3);
        match rng.below(3) {
            0 => {
                let j = rng.below(3);
                (format!("({}, {})", NAMES[i], NAMES[j]), 1 << i | 1 << j)
            }
            _ => (NAMES[i].to_string(), 1u8 << i),
        }
    };
    match rng.below(if depth > 1 { 4 } else { 6 }) {
        0 | 1 => {
            let (text, set) = unit(rng);
            (text, vec![set])
        }
        2 => ("()".into(), vec![0]),
        kind @ (3 | 4) => {
            let units: Vec<(String, u8)> = (0..1 + rng.below(3)).map(|_| unit(rng)).collect();
            let list = units.iter().map(|u| u.0.as_str()).collect::<Vec<_>>().join(", ");
            let join = |chosen: &mut dyn Iterator<Item = &(String, u8)>| chosen.fold(0, |s, u| s | u.1);
            if kind == 3 {
                let sets = (0..=units.len()).map(|n| join(&mut units[..n].iter())).collect();
                (format!("ROLLUP ({list})"), sets)
            } else {
                let sets = (0..1usize << units.len()).map(|m| join(&mut units.iter().enumerate().filter(|(i, _)| m >> i & 1 == 1).map(|(_, u)| u))).collect();
                (format!("CUBE ({list})"), sets)
            }
        }
        _ => {
            let items: Vec<_> = (0..1 + rng.below(3)).map(|_| group_item(rng, depth + 1)).collect();
            let list = items.iter().map(|i| i.0.as_str()).collect::<Vec<_>>().join(", ");
            (format!("GROUPING SETS ({list})"), items.into_iter().flat_map(|i| i.1).collect())
        }
    }
}

#[test]
fn grouping_sets_match_separate_groupings() {
    for seed in 1..=60u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let db = Db::memory().unwrap();
        let n = [0, 1, 40][rng.below(3)];
        table(&db, &mut rng, n);
        for _ in 0..12 {
            // bez zestawu, w którym nie ma żadnej z kolumn, `a` byłoby błędem, dlatego pierwszy element ma je wszystkie
            let (mut text, mut sets) = ("CUBE (a, b, c)".to_string(), (0..8u8).collect::<Vec<_>>());
            for _ in 0..rng.below(3) {
                let (t, more) = group_item(&mut rng, 0);
                text = format!("{text}, {t}");
                sets = sets.iter().flat_map(|s| more.iter().map(move |m| s | m)).collect();
            }
            let distinct = rng.below(3) == 0;
            if distinct {
                sets.sort_unstable();
                sets.dedup();
            }
            let mut want = Vec::new();
            for s in sets {
                let col = |i: usize, name: &str, ty: &str| if s >> i & 1 == 1 { name.to_string() } else { format!("NULL::{ty}") };
                let keys: Vec<&str> = ["a", "b", "c"].into_iter().enumerate().filter(|(i, _)| s >> i & 1 == 1).map(|(_, n)| n).collect();
                let bits = (0..3).fold(0, |n, i| n << 1 | u8::from(s >> i & 1 == 0));
                let keys = if keys.is_empty() { "()".to_string() } else { keys.join(", ") };
                want.extend(rows(
                    &db,
                    &format!(
                        "SELECT {}, {}, {}, {bits}, count(*), sum(v), max(id), percentile_disc(0.5) WITHIN GROUP (ORDER BY v) FROM t GROUP BY {keys}",
                        col(0, "a", "int"),
                        col(1, "b", "text"),
                        col(2, "c", "numeric")
                    ),
                ));
            }
            want.sort();
            let sql = format!(
                "SELECT a, b, c, grouping(a, b, c), count(*), sum(v), max(id), percentile_disc(0.5) WITHIN GROUP (ORDER BY v) FROM t GROUP BY {}{text}",
                if distinct { "DISTINCT " } else { "" }
            );
            assert_eq!(sorted(&db, &sql), want, "seed {seed}: {sql}");
        }
    }
}

#[test]
fn excluded_frame_rows_match_model() {
    for seed in 1..=40u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let db = Db::memory().unwrap();
        exec(&db, "CREATE TABLE w (id int PRIMARY KEY, p int, k int)");
        let mut data: Vec<(i64, i64, i64)> = (0..1 + rng.below(25) as i64).map(|id| (rng.below(2) as i64, rng.below(6) as i64, id)).collect();
        for (p, k, id) in &data {
            exec(&db, &format!("INSERT INTO w VALUES ({id}, {p}, {k})"));
        }
        data.sort_unstable();
        for _ in 0..25 {
            let (mode, exclude) = (rng.pick(&["ROWS", "GROUPS", "RANGE"]), rng.pick(&["CURRENT ROW", "GROUP", "TIES", "NO OTHERS"]));
            // przesunięcie względem bieżącego wiersza, grupy albo wartości; `None` = bez granicy
            let edge = |rng: &mut Rng| if rng.below(4) == 0 { None } else { Some(rng.below(5) as i64 - 2) };
            let (from, to) = (edge(&mut rng), edge(&mut rng));
            if matches!((from, to), (Some(f), Some(t)) if f > t) {
                continue;
            }
            let text = |e: Option<i64>, open: &str| match e {
                None => format!("UNBOUNDED {open}"),
                Some(0) => "CURRENT ROW".into(),
                Some(n) if n < 0 => format!("{} PRECEDING", -n),
                Some(n) => format!("{n} FOLLOWING"),
            };
            let sql = format!(
                "SELECT id, coalesce(array_agg(id) OVER w, '{{}}'), count(*) OVER w, sum(k) OVER w, first_value(id) OVER w, last_value(id) OVER w, nth_value(id, 2) OVER w
                 FROM w WINDOW w AS (PARTITION BY p ORDER BY k {mode} BETWEEN {} AND {} EXCLUDE {exclude}) ORDER BY p, k, id",
                text(from, "PRECEDING"),
                text(to, "FOLLOWING")
            );
            let mut want = Vec::new();
            for &(p, k, id) in &data {
                let part: Vec<_> = data.iter().filter(|r| r.0 == p).collect();
                let groups: Vec<i64> = part.iter().map(|r| r.1).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
                let place = |r: &(i64, i64, i64)| match mode {
                    "ROWS" => part.iter().position(|x| x.2 == r.2).unwrap() as i64,
                    "GROUPS" => groups.iter().position(|g| *g == r.1).unwrap() as i64,
                    _ => r.1,
                };
                let here = place(&(p, k, id));
                let left: Vec<i64> = part
                    .iter()
                    .filter(|r| from.is_none_or(|f| place(r) >= here + f) && to.is_none_or(|t| place(r) <= here + t))
                    .filter(|r| match exclude {
                        "CURRENT ROW" => r.2 != id,
                        "GROUP" => r.1 != k,
                        "TIES" => r.1 != k || r.2 == id,
                        _ => true,
                    })
                    .map(|r| r.2)
                    .collect();
                let show = |v: Option<&i64>| v.map_or("NULL".into(), i64::to_string);
                let sum = left.iter().map(|i| data.iter().find(|r| r.2 == *i).unwrap().1).reduce(|a, b| a + b);
                let list = left.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
                want.push(format!("{id}|{{{list}}}|{}|{}|{}|{}|{}", left.len(), show(sum.as_ref()), show(left.first()), show(left.last()), show(left.get(1))));
            }
            assert_eq!(rows(&db, &sql), want, "seed {seed}: {sql}");
        }
    }
}

#[test]
fn ties_match_rank() {
    for seed in 1..=40u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let db = Db::memory().unwrap();
        table(&db, &mut rng, 60);
        for _ in 0..20 {
            // `v` ma indeks (czytanie po kolei), `c` nie ma (sortowanie)
            let (key, dir) = (rng.pick(&["v", "c", "a, v"]), rng.pick(&["", " DESC", " NULLS FIRST"]));
            let (n, skip) = (rng.below(20), rng.below(10));
            let filter = rng.pick(&["true", "v > 3", "id < 20", "false"]);
            let got = sorted(&db, &format!("SELECT {key} FROM t WHERE {filter} ORDER BY {key}{dir} OFFSET {skip} FETCH FIRST {n} ROWS WITH TIES"));
            let mut want = sorted(
                &db,
                &format!(
                    "SELECT {key} FROM (SELECT *, rank() OVER (ORDER BY {key}{dir}) AS r, row_number() OVER (ORDER BY {key}{dir}) AS n FROM t WHERE {filter}) x
                     WHERE n > {skip} AND r <= {skip} + {n}"
                ),
            );
            if n == 0 {
                want.clear(); // nie ma ostatniego wiersza, więc nie ma też równych mu
            }
            assert_eq!(got, want, "seed {seed}: {key}{dir} {filter} {skip} {n}");
        }
    }
}

#[test]
fn ordered_sets_match_plain_queries() {
    for seed in 1..=40u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let db = Db::memory().unwrap();
        let n = rng.below(40);
        table(&db, &mut rng, n);
        for _ in 0..10 {
            let (p, x) = (rng.pick(&["0", "0.1", "0.25", "0.5", "0.77", "1"]), rng.below(14));
            let disc = format!("SELECT min(v) FROM (SELECT v, cume_dist() OVER (ORDER BY v) AS d FROM t WHERE v IS NOT NULL) q WHERE d >= {p}");
            assert_eq!(rows(&db, &format!("SELECT percentile_disc({p}) WITHIN GROUP (ORDER BY v) FROM t")), rows(&db, &disc), "seed {seed}: {p}");
            let mode = "SELECT v FROM (SELECT v, count(*) AS n FROM t WHERE v IS NOT NULL GROUP BY v) q ORDER BY n DESC, v DESC LIMIT 1";
            let got = rows(&db, "SELECT mode() WITHIN GROUP (ORDER BY v DESC) FROM t");
            assert_eq!(got, rows(&db, &format!("SELECT ({mode})")), "seed {seed}");
            let place = format!(
                "SELECT count(*) FILTER (WHERE v < {x}) + 1, count(DISTINCT v) FILTER (WHERE v < {x}) + 1,
                        coalesce(count(*) FILTER (WHERE v < {x})::float8 / nullif(count(*), 0), 0), (count(*) FILTER (WHERE v <= {x}) + 1)::float8 / (count(*) + 1) FROM t"
            );
            let w = "WITHIN GROUP (ORDER BY v)";
            let got = rows(&db, &format!("SELECT rank({x}) {w}, dense_rank({x}) {w}, percent_rank({x}) {w}, cume_dist({x}) {w} FROM t"));
            assert_eq!(got, rows(&db, &place), "seed {seed}: {x}");
        }
        // mediana wprost: średnia z dwóch środkowych
        let median = "SELECT avg(v)::float8 FROM (SELECT v, row_number() OVER (ORDER BY v) AS n, count(*) OVER () AS c FROM t WHERE v IS NOT NULL) q WHERE n IN ((c + 1) / 2, (c + 2) / 2)";
        assert_eq!(rows(&db, "SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY v) FROM t"), rows(&db, median), "seed {seed}");
    }
}

#[test]
fn reports_live_in_views() {
    let db = Db::memory().unwrap();
    exec(&db, "CREATE TABLE s (id int PRIMARY KEY, region text, product text, amount int)");
    exec(&db, "INSERT INTO s VALUES (1, 'N', 'a', 10), (2, 'N', 'b', 20), (3, 'S', 'a', 30), (4, 'S', 'a', 30)");
    exec(&db, "CREATE VIEW v AS SELECT region, sum(amount) AS total, grouping(region) AS g FROM s GROUP BY ROLLUP (region, (product, region))");
    exec(&db, "CREATE VIEW m AS SELECT region, percentile_cont(0.5) WITHIN GROUP (ORDER BY amount) AS med FROM s GROUP BY ALL region");
    exec(&db, "CREATE VIEW f AS SELECT id, amount FROM s ORDER BY amount DESC FETCH FIRST 1 ROW WITH TIES");
    exec(&db, "CREATE VIEW o AS SELECT id, sum(amount) OVER (w ORDER BY id ROWS UNBOUNDED PRECEDING EXCLUDE CURRENT ROW) AS before FROM s WINDOW w AS (PARTITION BY region)");
    exec(&db, "CREATE MATERIALIZED VIEW c AS SELECT region, count(*) FROM s GROUP BY CUBE (region)");
    exec(&db, "ALTER TABLE s RENAME COLUMN region TO area");
    exec(&db, "ALTER TABLE s RENAME COLUMN amount TO qty");
    assert_eq!(rows(&db, "SELECT * FROM v ORDER BY g, region, total"), ["N|10|0", "N|20|0", "N|30|0", "S|60|0", "S|60|0", "NULL|90|1"]);
    assert_eq!(rows(&db, "SELECT * FROM m ORDER BY 1"), ["N|15", "S|30"]);
    assert_eq!(rows(&db, "SELECT * FROM f ORDER BY 1"), ["3|30", "4|30"]);
    assert_eq!(rows(&db, "SELECT * FROM o ORDER BY 1"), ["1|NULL", "2|10", "3|NULL", "4|30"]);
    assert_eq!(rows(&db, "SELECT * FROM c ORDER BY 1"), ["N|2", "S|2", "NULL|4"]);
    // widok z grupowaniem nie przyjmuje zapisu, także gdy lista jest pusta
    exec(&db, "CREATE VIEW e AS SELECT 1 AS one FROM s GROUP BY ()");
    assert_eq!(db.execute("DELETE FROM e", &[]).unwrap_err().sqlstate(), "55000");
    db.check_integrity().unwrap();
}

#[test]
fn parameters_and_plans() {
    let db = Db::memory().unwrap();
    exec(&db, "CREATE TABLE s (id int PRIMARY KEY, k int, amount int)");
    exec(&db, "INSERT INTO s SELECT g, g % 3, g * 10 FROM generate_series(1, 9) g");
    let median = "SELECT k, percentile_cont($1) WITHIN GROUP (ORDER BY amount) FROM s GROUP BY ROLLUP (k) ORDER BY k";
    for (p, want) in [(0.0, ["0|30", "1|10", "2|20", "NULL|10"]), (1.0, ["0|90", "1|70", "2|80", "NULL|90"]), (0.5, ["0|60", "1|40", "2|50", "NULL|50"])] {
        assert_eq!(rows_with(&db, median, &[Value::Double(p)]), want);
    }
    let first = "SELECT id FROM s ORDER BY k FETCH FIRST $1 ROWS WITH TIES";
    for (n, want) in [(1, 3), (3, 3), (4, 6), (0, 0)] {
        assert_eq!(rows_with(&db, first, &[Value::BigInt(n)]).len(), want);
    }
    assert_eq!(rows_with(&db, first, &[Value::Null]).len(), 9);
    // podzapytanie skorelowane: argument percentyla z zewnętrznego wiersza
    let outer = "SELECT x.id, (SELECT percentile_disc(x.id / 9.0) WITHIN GROUP (ORDER BY y.amount) FROM s y) FROM s x WHERE x.id < 4 ORDER BY 1";
    assert_eq!(rows(&db, outer), ["1|10", "2|20", "3|30"]);
    let plan = rows(&db, "EXPLAIN SELECT k, count(*) FROM s GROUP BY CUBE (k)");
    assert!(plan[0].contains("MixedAggregate"), "{plan:?}");
}

/// Nazwy agregatów z `WITHIN GROUP` nie są zajęte: funkcja użytkownika sprzed 0.11.0 działa dalej.
#[test]
fn own_functions_keep_their_names() {
    let db = Db::memory().unwrap();
    exec(&db, "CREATE FUNCTION mode(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1'");
    exec(&db, "CREATE FUNCTION percentile_disc(x int, y int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * y'");
    assert_eq!(rows(&db, "SELECT mode(1), percentile_disc(2, 3), mode() WITHIN GROUP (ORDER BY g) FROM (VALUES (5), (5), (6)) v(g)"), ["2|6|5"]);
}

#[test]
fn limits() {
    let db = Db::memory().unwrap();
    exec(&db, "CREATE TABLE t (a int, b int)");
    let list = |n: usize| (0..n).map(|i| format!("a + {i}")).collect::<Vec<_>>().join(", ");
    assert_eq!(code(&db, &format!("SELECT 1 FROM t GROUP BY CUBE ({})", list(13))), "54011");
    assert_eq!(code(&db, &format!("SELECT 1 FROM t GROUP BY CUBE ({}), CUBE (a)", list(12))), "54001");
    assert_eq!(rows(&db, &format!("SELECT count(*) FROM (SELECT 1 FROM t GROUP BY CUBE ({})) x", list(12))), ["1"]);
    let nested = format!("{}a{}", "GROUPING SETS (".repeat(200), ")".repeat(200));
    assert_eq!(code(&db, &format!("SELECT 1 FROM t GROUP BY {nested}")), "54001");
    assert_eq!(code(&db, &format!("SELECT grouping({}) FROM t GROUP BY a", vec!["a"; 32].join(", "))), "54023");
}
