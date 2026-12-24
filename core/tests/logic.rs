//! Prawa logiki SQL na losowych zapytaniach (audyt 0.10.0). `differential.rs` porównuje dwie drogi do tych samych wierszy, więc nie
//! widzi błędu wspólnego dla obu. Tutaj wzorcem są prawa, które muszą zachodzić zawsze:
//! - wiersze z `p`, `NOT p` i `p IS NULL` to razem dokładnie wszystkie wiersze (także dla agregatów, grup i DISTINCT),
//! - warunek w WHERE wybiera to samo, co policzony w liście SELECT,
//! - złączenia, `IN`, `EXISTS`, `ANY`, UNION i okna można zapisać na dwa sposoby,
//! - wiersz zamieniony na wartość, tekst albo JSON i z powrotem jest tym samym wierszem.
//!
//! `JADEITE_LOGIC_ROUNDS` i `JADEITE_LOGIC_SEED` jak w innych testach losowych.

use jadeite::{Db, Error};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Liczba sprawdzanych praw i tych, w których obie strony dały wiersze, a nie błąd danych.
static ASKED: AtomicUsize = AtomicUsize::new(0);
static COMPARED: AtomicUsize = AtomicUsize::new(0);

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.next(list.len())]
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Ty { Int, Num, Text, Date, Bool, Array }

/// Kolumny obu tabel; przy złączeniu nazwy mają kwalifikator `x.` albo `y.`.
const COLUMNS: &[(&str, Ty)] = &[
    ("a", Ty::Int), ("b", Ty::Int), ("n", Ty::Num), ("f", Ty::Num), ("s", Ty::Text), ("c", Ty::Text), ("d", Ty::Date), ("o", Ty::Bool), ("r", Ty::Array),
];

struct Gen<'a> {
    rng: &'a mut Rng,
    /// Kwalifikatory widocznych tabel (`""` = bez).
    tables: &'a [&'a str],
}

impl Gen<'_> {
    fn column(&mut self, ty: Ty) -> String {
        let list: Vec<&str> = COLUMNS.iter().filter(|c| c.1 == ty).map(|c| c.0).collect();
        format!("{}{}", self.tables[self.rng.next(self.tables.len())], list[self.rng.next(list.len())])
    }

    fn constant(&mut self, ty: Ty) -> String {
        match ty {
            Ty::Int => self.rng.pick(&["0", "1", "2", "3", "-1", "7", "NULL::int", "2147483648"]),
            Ty::Num => self.rng.pick(&["0", "1.5", "2.0", "-0.5", "3", "1e0::float8", "NULL::numeric"]),
            Ty::Text => self.rng.pick(&["'a'", "'b'", "'ab'", "''", "'B'", "NULL::text", "'a%'"]),
            Ty::Date => self.rng.pick(&["DATE '2024-01-01'", "DATE '2024-02-29'", "NULL::date"]),
            Ty::Bool => self.rng.pick(&["true", "false", "NULL::boolean"]),
            Ty::Array => self.rng.pick(&["'{1,2}'::int[]", "'{}'::int[]", "ARRAY[1, NULL]", "NULL::int[]"]),
        }
        .to_string()
    }

    /// Wyrażenie, które nigdy nie zgłasza błędu.
    fn value(&mut self, ty: Ty, depth: usize) -> String {
        match self.rng.next(if depth == 0 { 5 } else { 10 }) {
            0..=3 => return self.column(ty),
            4 => return self.constant(ty),
            5 => return format!("coalesce({}, {})", self.value(ty, depth - 1), self.value(ty, depth - 1)),
            6 => return format!("CASE WHEN {} THEN {} ELSE {} END", self.condition(depth - 1), self.value(ty, depth - 1), self.value(ty, depth - 1)),
            7 => return format!("nullif({}, {})", self.value(ty, depth - 1), self.value(ty, depth - 1)),
            _ => {}
        }
        let d = depth - 1;
        match ty {
            Ty::Int => match self.rng.next(5) {
                0 => format!("({} + {})", self.column(ty), self.rng.next(5)),
                1 => format!("abs({})", self.column(ty)),
                2 => format!("length({})", self.value(Ty::Text, d)),
                3 => format!("({} % 3)", self.column(ty)),
                _ => format!("cardinality({})", self.value(Ty::Array, d)),
            },
            Ty::Num => format!("({} {} {})", self.value(ty, d), self.rng.pick(&["+", "-"]), self.column(Ty::Int)),
            Ty::Text => match self.rng.next(3) {
                0 => format!("upper({})", self.value(ty, d)),
                1 => format!("({} || {})", self.value(ty, d), self.value(ty, d)),
                _ => format!("({})::text", self.column(Ty::Int)),
            },
            Ty::Date => format!("({} + {} % 5)", self.value(ty, d), self.column(Ty::Int)),
            Ty::Bool => format!("({})", self.condition(d)),
            Ty::Array => format!("({} || {})", self.value(ty, d), self.column(Ty::Int)),
        }
    }

    fn condition(&mut self, depth: usize) -> String {
        if depth > 0 {
            let d = depth - 1;
            match self.rng.next(8) {
                0 | 1 => return format!("({} AND {})", self.condition(d), self.condition(d)),
                2 | 3 => return format!("({} OR {})", self.condition(d), self.condition(d)),
                4 => return format!("NOT ({})", self.condition(d)),
                5 => return format!("({}) IS {}{}", self.condition(d), self.rng.pick(&["", "NOT "]), self.rng.pick(&["TRUE", "FALSE", "NULL"])),
                _ => {}
            }
        }
        let ty = [Ty::Int, Ty::Int, Ty::Num, Ty::Text, Ty::Date, Ty::Bool, Ty::Array][self.rng.next(7)];
        let not = if self.rng.next(3) == 0 { "NOT " } else { "" };
        match self.rng.next(9) {
            0..=2 => {
                let op = self.rng.pick(&["=", "<>", "<", "<=", ">", ">="]);
                format!("{} {op} {}", self.value(ty, depth), self.value(ty, depth))
            }
            3 => format!("{} IS {not}NULL", self.value(ty, depth)),
            4 => format!("{} IS {not}DISTINCT FROM {}", self.value(ty, depth), self.value(ty, depth)),
            5 => format!("{} {not}BETWEEN {} AND {}", self.value(ty, depth), self.value(ty, 0), self.value(ty, 0)),
            6 => {
                let list: Vec<String> = (0..1 + self.rng.next(4)).map(|_| if self.rng.next(4) == 0 { self.value(ty, 0) } else { self.constant(ty) }).collect();
                format!("{} {not}IN ({})", self.value(ty, depth), list.join(", "))
            }
            7 => format!("{} {not}LIKE {}", self.value(Ty::Text, depth), self.rng.pick(&["'a%'", "'%b'", "'_'", "''", "NULL", "'%'"])),
            _ => match self.rng.next(3) {
                0 => format!("{} = {} ({})", self.value(Ty::Int, depth), self.rng.pick(&["ANY", "ALL"]), self.value(Ty::Array, depth)),
                1 => format!("{} {} {}", self.value(Ty::Array, depth), self.rng.pick(&["@>", "<@", "&&"]), self.value(Ty::Array, depth)),
                _ => self.value(Ty::Bool, depth),
            },
        }
    }
}

/// Posortowane wiersze jako teksty; `None`, gdy zapytanie zgłosiło błąd danych (np. przekroczenie zakresu).
fn rows(db: &Db, sql: &str) -> Option<Vec<String>> {
    let result: jadeite::Result<Vec<String>> = db.query(sql, &[]).and_then(|rows| {
        let show = |v: &jadeite::Value| if v.is_null() { "∅".to_string() } else { v.to_string() };
        rows.map(|r| r.map(|r| r.values().iter().map(show).collect::<Vec<_>>().join("|"))).collect()
    });
    match result {
        Ok(mut list) => {
            list.sort();
            Some(list)
        }
        Err(Error::Sql(e)) if e.code.starts_with("22") => None,
        Err(e) => panic!("{sql}\n  {e}"),
    }
}

fn create(db: &Db, rng: &mut Rng) {
    for (name, extra) in [("x", ""), ("y", ", UNIQUE (b, a, id)")] {
        db.execute(&format!("CREATE TABLE {name} (id int PRIMARY KEY, a int, b int, n numeric, f float8, s text, c varchar(5), d date, o boolean, r int[]{extra})"), &[]).unwrap();
        for id in 0..rng.next(14) {
            let mut g = Gen { rng, tables: &[""] };
            let mut list = vec![id.to_string()];
            for (column, ty) in COLUMNS {
                let mut v = g.constant(*ty);
                if v == "2147483648" {
                    v = "7".into();
                }
                list.push(if *column == "c" { format!("{v}::varchar(5)") } else { v });
            }
            db.execute(&format!("INSERT INTO {name} VALUES ({})", list.join(", ")), &[]).unwrap();
        }
    }
    for sql in ["CREATE INDEX ON x (a)", "CREATE INDEX ON x (s, b DESC)", "CREATE INDEX ON y (n) WHERE o", "CREATE INDEX ON y USING gin (r)", "CREATE INDEX ON x ((a + 1))"] {
        if rng.next(2) == 0 {
            db.execute(sql, &[]).unwrap();
        }
    }
}

/// Zapytania po lewej razem mają dać te same wiersze, co te po prawej.
fn same(db: &Db, seed: u64, law: &str, left: &[String], right: &[String]) {
    let all = |list: &[String]| -> Option<Vec<String>> {
        let mut out = Vec::new();
        for sql in list {
            out.extend(rows(db, sql)?);
        }
        out.sort();
        Some(out)
    };
    ASKED.fetch_add(1, Relaxed);
    if let (Some(l), Some(r)) = (all(left), all(right)) {
        COMPARED.fetch_add(1, Relaxed);
        assert!(l == r, "seed {seed}, {law}\n{}\n  gives {l:?}\nbut\n{}\n  gives {r:?}", left.join(";\n"), right.join(";\n"));
    }
}

fn round(seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let db = Db::memory().unwrap();
    create(&db, &mut rng);
    let split = |p: &str| [p.to_string(), format!("NOT ({p})"), format!("({p}) IS NULL")];
    for _ in 0..12 {
        let p = Gen { rng: &mut rng, tables: &["x."] }.condition(3);
        let on = Gen { rng: &mut rng, tables: &["x.", "y."] }.condition(2);
        // `coalesce`, bo sama stała w GROUP BY i ORDER BY znaczy numer kolumny
        let key = format!("coalesce({}, NULL)", Gen { rng: &mut rng, tables: &["x."] }.value([Ty::Int, Ty::Text, Ty::Bool][seed as usize % 3], 1));
        let join = rng.pick(&["JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN"]);
        let from = if rng.next(2) == 0 { "x".to_string() } else { format!("x {join} y ON {on}") };
        let q = |select: &str, rest: &str| format!("SELECT {select} FROM {from} {rest}");
        let each = |select: &str, rest: &str| split(&p).map(|w| q(select, &format!("WHERE {w} {rest}"))).to_vec();

        same(&db, seed, "partition", &[q("*", "")], &each("*", ""));
        same(&db, seed, "WHERE against SELECT", &[q("count(*)", &format!("WHERE {p}"))], &[format!("SELECT count(*) FILTER (WHERE w) FROM ({}) t", q(&format!("{p} AS w"), ""))]);
        same(&db, seed, "WHERE against CASE", &[q("count(*)", &format!("WHERE {p}"))], &[q(&format!("coalesce(sum(CASE WHEN {p} THEN 1 ELSE 0 END), 0)"), "")]);
        let parts = |select: &str| each(select, "").join(" UNION ALL ");
        same(&db, seed, "aggregates of parts", &[q("count(*), sum(x.a), min(x.s), max(x.n), bool_or(x.o)", "")],
            &[format!("SELECT sum(c), sum(s), min(mi), max(ma), bool_or(o) FROM ({}) t", parts("count(*) AS c, sum(x.a) AS s, min(x.s) AS mi, max(x.n) AS ma, bool_or(x.o) AS o"))]);
        same(&db, seed, "DISTINCT", &[q(&format!("DISTINCT {key}"), "")], &[each(&key, "").join(" UNION ")]);
        same(&db, seed, "GROUP BY", &[q(&format!("{key}, count(*)"), "GROUP BY 1")], &[format!("SELECT k, sum(c) FROM ({}) t GROUP BY k", each(&format!("{key} AS k, count(*) AS c"), "GROUP BY 1").join(" UNION ALL "))]);
        let having = rng.pick(&["count(*) > 1", "max(x.a) = 2", "bool_and(x.o)", "min(x.s) < 'b'"]);
        same(&db, seed, "HAVING", &[q(&key, &format!("GROUP BY {key}"))], &split(having).map(|h| q(&key, &format!("GROUP BY {key} HAVING {h}"))));
        same(&db, seed, "window", &[q(&format!("{key}, count(*) OVER (PARTITION BY {key})"), "")],
            &[format!("SELECT t.k, g.c FROM ({}) t JOIN ({}) g ON t.k IS NOT DISTINCT FROM g.k", q(&format!("{key} AS k"), ""), q(&format!("{key} AS k, count(*) AS c"), "GROUP BY 1"))]);

        let inner = format!("SELECT x.id, y.id FROM x JOIN y ON {on}");
        same(&db, seed, "JOIN against WHERE", std::slice::from_ref(&inner), &[format!("SELECT x.id, y.id FROM x, y WHERE {on}")]);
        same(&db, seed, "JOIN against LATERAL", std::slice::from_ref(&inner), &[format!("SELECT x.id, l.id FROM x, LATERAL (SELECT y.id FROM y WHERE {on}) l")]);
        let only_x = format!("SELECT x.id, NULL::int FROM x WHERE NOT EXISTS (SELECT 1 FROM y WHERE {on})");
        let only_y = format!("SELECT NULL::int, y.id FROM y WHERE NOT EXISTS (SELECT 1 FROM x WHERE {on})");
        same(&db, seed, "LEFT JOIN", &[format!("SELECT x.id, y.id FROM x LEFT JOIN y ON {on}")], &[inner.clone(), only_x.clone()]);
        same(&db, seed, "RIGHT JOIN", &[format!("SELECT x.id, y.id FROM x RIGHT JOIN y ON {on}")], &[inner.clone(), only_y.clone()]);
        same(&db, seed, "FULL JOIN", &[format!("SELECT x.id, y.id FROM x FULL JOIN y ON {on}")], &[inner, only_x, only_y]);

        let ty = [Ty::Int, Ty::Num, Ty::Text, Ty::Date][rng.next(4)];
        let v = format!("coalesce({}, NULL)", Gen { rng: &mut rng, tables: &["x."] }.value(ty, 1));
        let w = Gen { rng: &mut rng, tables: &["y."] }.value(ty, 1);
        let cond = Gen { rng: &mut rng, tables: &["y."] }.condition(1);
        same(&db, seed, "IN against EXISTS", &[format!("SELECT x.id FROM x WHERE {v} IN (SELECT {w} FROM y WHERE {cond})")], &[format!("SELECT x.id FROM x WHERE EXISTS (SELECT 1 FROM y WHERE ({cond}) AND {v} = {w})")]);
        same(&db, seed, "NOT IN against ALL", &[format!("SELECT x.id FROM x WHERE {v} NOT IN (SELECT {w} FROM y WHERE {cond})")], &[format!("SELECT x.id FROM x WHERE {v} <> ALL (SELECT {w} FROM y WHERE {cond})")]);
        same(&db, seed, "ANY against EXISTS", &[format!("SELECT x.id FROM x WHERE {v} < ANY (SELECT {w} FROM y)")], &[format!("SELECT x.id FROM x WHERE EXISTS (SELECT 1 FROM y WHERE {v} < {w})")]);
        same(&db, seed, "scalar subquery against JOIN", &[format!("SELECT x.id, (SELECT count(*) FROM y WHERE {on}) FROM x")], &[format!("SELECT x.id, count(y.id) FROM x LEFT JOIN y ON {on} GROUP BY x.id")]);
        if ty != Ty::Num { // `numeric` z `double precision` daje inny typ wyniku, więc i inny tekst
            same(&db, seed, "EXCEPT and INTERSECT", &[format!("SELECT DISTINCT {v} AS k FROM x")],
                &[format!("SELECT {v} FROM x EXCEPT SELECT {w} FROM y"), format!("SELECT {v} FROM x INTERSECT SELECT {w} FROM y")]);
        }
        let limit = 1 + rng.next(5);
        same(&db, seed, "ORDER BY LIMIT against row_number", &[format!("SELECT x.id FROM x WHERE {p} ORDER BY {v} DESC NULLS LAST, x.id LIMIT {limit}")],
            &[format!("SELECT id FROM (SELECT x.id, row_number() OVER (ORDER BY {v} DESC NULLS LAST, x.id) AS nr FROM x WHERE {p}) t WHERE nr <= {limit}")]);

        // 0.11.0: wiersz jako wartość, JSON i zestawy grupowania
        let all = "SELECT x.* FROM x".to_string();
        let text = "id::text, a::text, b::text, n::text, f::text, s, c, d::text, o::text, r::text";
        let as_text = format!("SELECT {text} FROM x WHERE {p}");
        same(&db, seed, "row as a value", std::slice::from_ref(&all), &[format!("SELECT (q.v).* FROM (SELECT x AS v FROM x ORDER BY {v}) q")]);
        same(&db, seed, "row through text", std::slice::from_ref(&as_text), &[format!("SELECT {} FROM (SELECT (x::text)::x AS v FROM x WHERE {p}) q", text.split(", ").map(|c| {
            let (name, cast) = c.split_once("::").map_or((c, ""), |(n, _)| (n, "::text"));
            format!("(q.v).{name}{cast}")
        }).collect::<Vec<_>>().join(", "))]);
        same(&db, seed, "row through jsonb", std::slice::from_ref(&as_text), &[format!("SELECT {text} FROM jsonb_populate_recordset(NULL::x, (SELECT jsonb_agg(x) FROM x WHERE {p}))")]);
        same(&db, seed, "JSON_TABLE", &[format!("SELECT id, a, s, d, o FROM x WHERE {p}")],
            &[format!("SELECT j.* FROM (SELECT jsonb_agg(x) AS doc FROM x WHERE {p}) q, JSON_TABLE(q.doc, '$[*]' COLUMNS (id int, a int, s text, d date, o boolean)) j")]);
        same(&db, seed, "DISTINCT rows", &[format!("SELECT count(DISTINCT (x.a, x.s, x.r)) FROM x WHERE {p}")], &[format!("SELECT count(*) FROM (SELECT DISTINCT x.a, x.s, x.r FROM x WHERE {p}) q")]);
        same(&db, seed, "rows compared by columns", &["SELECT x.id, y.id FROM x JOIN y ON (x.a, x.s) IS NOT DISTINCT FROM (y.a, y.s)".to_string()],
            &["SELECT x.id, y.id FROM x JOIN y ON x.a IS NOT DISTINCT FROM y.a AND x.s IS NOT DISTINCT FROM y.s".to_string()]);
        let agg = "count(*), sum(x.a), min(x.s)";
        same(&db, seed, "CUBE", &[q(&format!("{key}, x.b, {agg}, grouping({key}, x.b)"), &format!("GROUP BY CUBE ({key}, x.b)"))], &[
            q(&format!("{key}, x.b, {agg}, 0"), &format!("GROUP BY {key}, x.b")), q(&format!("{key}, NULL::int, {agg}, 1"), &format!("GROUP BY {key}")),
            q(&format!("NULL, x.b, {agg}, 2"), "GROUP BY x.b"), q(&format!("NULL, NULL::int, {agg}, 3"), ""),
        ]);
        same(&db, seed, "WITH TIES against rank", &[format!("SELECT x.id FROM x WHERE {p} ORDER BY {v} DESC NULLS LAST FETCH FIRST {limit} ROWS WITH TIES")],
            &[format!("SELECT id FROM (SELECT x.id, rank() OVER (ORDER BY {v} DESC NULLS LAST) AS nr FROM x WHERE {p}) t WHERE nr <= {limit}")]);
        same(&db, seed, "EXCLUDE CURRENT ROW", &[format!("SELECT x.id, count(*) OVER w, coalesce(sum(x.b) OVER w, 0) FROM x WINDOW w AS (ORDER BY {v} ROWS UNBOUNDED PRECEDING EXCLUDE CURRENT ROW)")],
            &[format!("SELECT x.id, count(*) OVER w - 1, coalesce(sum(x.b) OVER w, 0) - coalesce(x.b, 0) FROM x WINDOW w AS (ORDER BY {v} ROWS UNBOUNDED PRECEDING)")]);
        same(&db, seed, "percentile_disc against row_number", &[format!("SELECT x.b, percentile_disc(0.5) WITHIN GROUP (ORDER BY x.a) FROM x WHERE {p} GROUP BY x.b HAVING count(x.a) > 0")],
            &[format!("SELECT b, a FROM (SELECT x.b, x.a, row_number() OVER (PARTITION BY x.b ORDER BY x.a) AS nr, count(*) OVER (PARTITION BY x.b) AS n FROM x WHERE ({p}) AND x.a IS NOT NULL) t WHERE nr = (n + 1) / 2")]);
    }
}

#[test]
fn laws_of_sql_hold_for_random_queries() {
    let env = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let rounds = env("JADEITE_LOGIC_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 15 } else { 300 });
    let first = env("JADEITE_LOGIC_SEED").unwrap_or(1);
    for seed in first..first + rounds {
        round(seed);
    }
    let (asked, compared) = (ASKED.load(Relaxed), COMPARED.load(Relaxed));
    assert!(compared * 10 > asked * 9, "only {compared} of {asked} comparisons were possible");
}
