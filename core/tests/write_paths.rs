//! Ten sam wiersz zapisany każdą drogą musi dać to samo (audyt 0.11.0): treść tabeli, dziennik wyzwalaczy i kod błędu. Drogi mają osobny kod
//! (`INSERT`, plan `INSERT` z pamięci, `COPY`, `MERGE`, `ON CONFLICT`, `UPDATE` w miejscu, `UPDATE ... FROM`...), więc łatwo dopisać sprawdzenie
//! tylko w jednej. **Nową drogę zapisu wierszy dopisz tutaj.** `JADEITE_PATHS_ROUNDS` i `JADEITE_PATHS_SEED` jak w innych testach losowych.

use jadeite::{Db, Error, ImportOptions, Value};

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
    fn chance(&mut self, n: usize) -> bool {
        self.next(n) == 0
    }
}

/// Kolumny zapisywane przez test; `id` jest kluczem głównym albo zwykłą kolumną z indeksem UNIQUE.
const COLUMNS: [&str; 6] = ["id", "a", "s", "m", "q", "x"];

fn schema(rng: &mut Rng) -> Vec<String> {
    let mut out: Vec<String> = [
        "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')",
        "CREATE DOMAIN pos AS int CHECK (VALUE > 0)",
        "CREATE TYPE pair AS (p pos, m mood)",
        "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
        "CREATE TYPE span AS RANGE (subtype = pos)",
        "CREATE TABLE parent (id int PRIMARY KEY)",
        "INSERT INTO parent VALUES (1), (2), (3)",
        "CREATE TABLE spans (id int, r int4range, PRIMARY KEY (id, r WITHOUT OVERLAPS))",
        "INSERT INTO spans VALUES (1, '(,2)'), (1, '[2,)'), (2, '[1,2]'), (3, '(,1)')",
        "CREATE TABLE journal (n int GENERATED ALWAYS AS IDENTITY, line text)",
        "CREATE FUNCTION f(int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT $1 % 3'",
    ]
    .map(String::from)
    .into();
    let mut parts = vec![
        rng.pick(&["id int PRIMARY KEY", "id int NOT NULL UNIQUE", "id int NOT NULL UNIQUE DEFERRABLE INITIALLY DEFERRED"]).to_string(),
        rng.pick(&["a int", "a int NOT NULL", "a int CHECK (a <> 4)", "a int REFERENCES parent", "a bigint", "a int REFERENCES parent DEFERRABLE INITIALLY DEFERRED"]).into(),
        rng.pick(&["s text", "s text COLLATE ci", "s varchar(3)", "s char(4)", "s text COLLATE \"pl-x-icu\""]).into(),
        rng.pick(&["m mood", "m mood NOT NULL", "m text"]).into(),
        rng.pick(&["q pos", "q int", "q numeric(4,1)", "q pos NOT NULL"]).into(),
        rng.pick(&["x int[]", "x jsonb", "x text", "x pair", "x pair UNIQUE", "x inet UNIQUE", "x macaddr8 UNIQUE", "x money UNIQUE", "x xml", "x point", "x polygon", "x box, EXCLUDE USING gist (a WITH =, x WITH &&)", "x polygon, EXCLUDE USING gist (x WITH &&) DEFERRABLE INITIALLY DEFERRED", "x timetz", "x int4range", "x int4range UNIQUE", "x span UNIQUE", "x span, EXCLUDE USING gist (a WITH =, x WITH &&)", "x int4range, EXCLUDE USING gist (a WITH =, x WITH &&)", "x int4range, EXCLUDE USING gist (x WITH &&) WHERE (q > 1) DEFERRABLE INITIALLY DEFERRED",
            "x int4range, UNIQUE (a, x WITHOUT OVERLAPS)", "x int4range, UNIQUE (id, x WITHOUT OVERLAPS) DEFERRABLE INITIALLY DEFERRED", "x int4range, FOREIGN KEY (a, PERIOD x) REFERENCES spans"]).into(),
    ];
    for (part, n) in [
        ("g int GENERATED ALWAYS AS (a * 2 + 1) STORED", 2),
        ("h text GENERATED ALWAYS AS (upper(s)) STORED UNIQUE", 6),
        ("v int NOT NULL GENERATED ALWAYS AS (coalesce(a, 0) - 1)", 3),
        ("w text GENERATED ALWAYS AS (s || '!') VIRTUAL CHECK (w <> 'b!')", 3),
        ("d int DEFAULT 7", 2),
        ("e int DEFAULT f(5)", 4),
        ("UNIQUE NULLS NOT DISTINCT (a, s)", 3),
        ("UNIQUE (s, m)", 3),
        ("CHECK (f(a::int) < 2 OR q IS NOT NULL)", 3),
        ("CHECK (length(s) < 4 OR a IS NULL)", 4),
    ] {
        if rng.chance(n) {
            parts.push(part.into());
        }
    }
    out.push(format!("CREATE TABLE t ({})", parts.join(", ")));
    for (sql, n) in [
        ("CREATE INDEX ON t (a DESC, s)", 2),
        ("CREATE INDEX ON t (lower(s)) INCLUDE (m)", 3),
        ("CREATE INDEX ON t USING gin (a, s, m, (q + 1))", 3),
        ("CREATE INDEX ON t USING gist (a, point(id, a)) WHERE q > 0", 4),
        ("CREATE UNIQUE INDEX ON t (f(a::int), m) WHERE q IS NULL", 4),
        ("ALTER TABLE t ADD CONSTRAINT nv CHECK (a IS DISTINCT FROM 2) NOT VALID", 4),
    ] {
        if rng.chance(n) {
            out.push(sql.into());
        }
    }
    if rng.chance(3) {
        out.push("CREATE FUNCTION bt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.a = 3 THEN RETURN NULL; END IF; NEW.s := NEW.s || 'z'; RETURN NEW; END $$".into());
        out.push("CREATE TRIGGER b BEFORE INSERT OR UPDATE ON t FOR EACH ROW EXECUTE FUNCTION bt()".into());
    }
    if rng.chance(2) {
        out.push(
            "CREATE FUNCTION lg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO journal (line) VALUES (TG_OP || coalesce(OLD::text, '-') || coalesce(NEW::text, '-')); RETURN NULL; END $$"
                .into(),
        );
        out.push("CREATE TRIGGER z AFTER INSERT OR UPDATE ON t FOR EACH ROW EXECUTE FUNCTION lg()".into());
    }
    out
}

/// Dzieli tabelę na partycje, jeśli jej ograniczenia na to pozwalają (każde unikalne musi zawierać klucz podziału).
fn partition(rng: &mut Rng, schema: &mut Vec<String>) -> bool {
    let at = schema.iter().position(|s| s.starts_with("CREATE TABLE t ")).unwrap();
    let (by, bounds) = match rng.next(4) {
        0 => ("RANGE (id)", ["FROM (MINVALUE) TO (3)", "FROM (3) TO (6)"]),
        1 => ("LIST (id)", ["IN (1, 2, 5)", "IN (3, 6)"]),
        2 => ("RANGE (a, id)", ["FROM (MINVALUE, 0) TO (2, 3)", "FROM (2, 3) TO (3, MAXVALUE)"]),
        _ => ("HASH (id)", ["WITH (MODULUS 2, REMAINDER 0)", "WITH (MODULUS 2, REMAINDER 1)"]),
    };
    let mut new = schema.clone();
    new[at] += &format!(" PARTITION BY {by}");
    let mut parts = vec![format!("CREATE TABLE t1 PARTITION OF t FOR VALUES {}", bounds[0]), format!("CREATE TABLE t2 PARTITION OF t FOR VALUES {}", bounds[1])];
    if !by.starts_with("HASH") {
        parts.push("CREATE TABLE t3 PARTITION OF t DEFAULT".into());
    }
    // partycje przed indeksami i wyzwalaczami albo po nich
    let place = if rng.chance(2) { at + 1 } else { new.len() };
    new.splice(place..place, parts);
    let db = Db::memory().unwrap();
    for sql in &new {
        if let Err(e) = db.execute(sql, &[]) {
            assert_eq!(e.sqlstate(), "0A000", "{sql}: {e}");
            return false;
        }
    }
    *schema = new;
    true
}

/// Wartość kolumny jako literał SQL.
fn value(rng: &mut Rng, column: &str) -> &'static str {
    match column {
        "id" => rng.pick(&["1", "2", "3", "4", "5", "6", "7", "8", "9", "NULL"]),
        "a" => rng.pick(&["1", "2", "3", "4", "0", "NULL", "2147483647"]),
        "s" => rng.pick(&["'a'", "'A'", "'b'", "''", "'ż'", "NULL", "'abcd'", "'x '", "E'\\t\\\\N'"]),
        "m" => rng.pick(&["'ok'", "'sad'", "'happy'", "NULL", "'ok'"]),
        "q" => rng.pick(&["1", "5", "0", "NULL", "9999", "2"]),
        _ => rng.pick(&["'[1,2]'", "'{1,2}'", "NULL", "'{}'", "'(1,ok)'", "'(0,)'", "'(,sad)'", "'empty'", "'(,2]'", "'((1,1),(2,2))'", "'((1.5,1),(3,3))'"]),
    }
}

type Row = Vec<&'static str>;

fn row(rng: &mut Rng) -> Row {
    COLUMNS.iter().map(|c| value(rng, c)).collect()
}

/// Wartość literału SQL (`None` = NULL).
fn plain(literal: &str) -> Option<String> {
    match literal {
        "NULL" => None,
        s if s.starts_with("E'") => Some(s[2..s.len() - 1].replace("\\t", "\t").replace("\\\\", "\\")),
        s => Some(s.trim_matches('\'').to_string()),
    }
}

fn copy_line(row: &Row) -> String {
    let field = |l: &&str| plain(l).map_or("\\N".into(), |s| s.replace('\\', "\\\\").replace('\t', "\\t"));
    row.iter().map(field).collect::<Vec<_>>().join("\t") + "\n"
}

fn csv_line(row: &Row) -> String {
    let field = |l: &&str| plain(l).map_or(String::new(), |s| format!("\"{}\"", s.replace('"', "\"\"")));
    row.iter().map(field).collect::<Vec<_>>().join(",") + "\n"
}

fn lists(rows: &[Row]) -> String {
    rows.iter().map(|r| format!("({})", r.join(", "))).collect::<Vec<_>>().join(", ")
}

/// Stan bazy po zapisie albo kod błędu.
fn state(db: &Db, done: jadeite::Result<()>) -> String {
    let code = match done {
        Ok(()) => "ok".to_string(),
        Err(Error::Sql(e)) => {
            assert!(!e.code.starts_with("XX") && !e.code.starts_with("42") && e.code != "0A000", "unexpected error {}: {}", e.code, e.message);
            // dwie złe stałe (także sprzeczne z domeną) w jednym wierszu: która będzie pierwsza, też zależy od drogi
            if e.code.starts_with("22") || e.message.contains("domain pos") { "22...".into() } else { e.code.to_string() }
        }
        Err(e) => panic!("{e}"),
    };
    db.check_integrity().unwrap();
    let mut out = code;
    for sql in ["SELECT * FROM t ORDER BY id", "SELECT line FROM journal ORDER BY n"] {
        for r in db.query(sql, &[]).unwrap() {
            out += &format!("\n  {:?}", r.unwrap().values());
        }
    }
    out
}

/// `PREPARE` i `EXECUTE`: tekst jest wykonywany drugi raz, już jako zapamiętana instrukcja.
fn prepared(db: &Db, sql: &str) -> jadeite::Result<()> {
    let s = db.session();
    s.execute(&format!("PREPARE p AS {sql}"), &[])?;
    s.execute("EXECUTE p", &[]).map(drop)
}

fn inserts(db: &Db, path: usize, rows: &[Row]) -> Option<jadeite::Result<()>> {
    let names = COLUMNS.join(", ");
    let run = |sql: String, params: &[Value]| Some(db.execute(&sql, params).map(drop));
    let query = |sql: String| Some(db.query(&sql, &[]).and_then(|mut rows| rows.try_for_each(|r| r.map(drop))));
    let copy = |options: &str, data: String| run(format!("COPY t ({names}) FROM STDIN {options}"), &[Value::Text(data)]);
    match path {
        0 => run(format!("INSERT INTO t ({names}) VALUES {}", lists(rows)), &[]),
        1 => copy("", rows.iter().map(copy_line).collect()),
        2 => copy("WITH (FORMAT csv)", rows.iter().map(csv_line).collect()),
        3 => {
            let sql = format!("COPY t ({names}) FROM stdin;\n{}\\.\n", rows.iter().map(copy_line).collect::<String>());
            Some(db.import_dump(sql.as_bytes(), ImportOptions::default()).map(drop))
        }
        4 => run(format!("DO $$ BEGIN INSERT INTO t ({names}) VALUES {}; END $$", lists(rows)), &[]),
        5 => run(format!("WITH c AS (SELECT 1) INSERT INTO t ({names}) VALUES {} RETURNING t, old", lists(rows)), &[]),
        6 => query(format!("WITH c AS (INSERT INTO t ({names}) VALUES {} RETURNING *) SELECT count(*) FROM c", lists(rows))),
        10 => Some(prepared(db, &format!("INSERT INTO t ({names}) VALUES {} RETURNING id", lists(rows)))),
        _ if rows.len() > 1 => None,
        7 => run(format!("INSERT INTO t ({names}) SELECT {}", rows[0].join(", ")), &[]),
        8 => {
            let on = "MERGE INTO t USING (SELECT 1) one ON false WHEN NOT MATCHED THEN INSERT";
            run(format!("{on} ({names}) VALUES ({})", rows[0].join(", ")), &[])
        }
        _ => {
            db.execute("CREATE VIEW v AS SELECT * FROM t", &[]).unwrap();
            run(format!("INSERT INTO v ({names}) VALUES {}", lists(rows)), &[])
        }
    }
}

/// Zmiana wiersza o kluczu `id` na wartości `new` (bez samego klucza albo z nim).
fn updates(db: &Db, path: usize, id: &str, from: usize, new: &Row) -> Option<jadeite::Result<()>> {
    let run = |sql: String| Some(db.execute(&sql, &[]).map(drop));
    let query = |sql: String| Some(db.query(&sql, &[]).and_then(|mut rows| rows.try_for_each(|r| r.map(drop))));
    let names = &COLUMNS[from..];
    let new = &new[from..];
    let set: Vec<String> = names.iter().zip(new).map(|(c, v)| format!("{c} = {v}")).collect();
    let set = set.join(", ");
    match path {
        0 => run(format!("UPDATE t SET {set} WHERE id = {id}")),
        1 => run(format!("UPDATE t SET {set} FROM (VALUES ({id})) s(i) WHERE t.id = s.i")),
        2 => run(format!("UPDATE t SET ({}) = ROW({}) WHERE id = {id} RETURNING old, new", names.join(", "), new.join(", "))),
        3 => run(format!("MERGE INTO t USING (VALUES ({id})) s(i) ON t.id = s.i WHEN MATCHED THEN UPDATE SET {set}")),
        4 => run(format!("DO $$ BEGIN UPDATE t SET {set} WHERE id = {id}; END $$")),
        5 => query(format!("WITH c AS (UPDATE t SET {set} WHERE id = {id} RETURNING *) SELECT count(*) FROM c")),
        6 => run(format!("UPDATE t SET {set} WHERE id + 0 = {id}")),
        7 => Some(prepared(db, &format!("UPDATE t SET {set} WHERE id = {id}"))),
        8 => {
            let body = format!("OPEN c; FETCH c INTO r; IF FOUND THEN UPDATE t SET {set} WHERE CURRENT OF c; ELSE UPDATE t SET {set} WHERE id = {id}; END IF;");
            let done = db.execute(&format!("DO $$ DECLARE c CURSOR FOR SELECT * FROM t WHERE id = {id}; r record; BEGIN {body} END $$"), &[]);
            // kursor wskazuje wiersz tylko w tabeli ze zwykłym kluczem głównym
            if matches!(&done, Err(e) if e.sqlstate() == "0A000") { None } else { Some(done.map(drop)) }
        }
        _ => {
            db.execute("CREATE VIEW v AS SELECT * FROM t WHERE id > 0", &[]).unwrap();
            run(format!("UPDATE v SET {set} WHERE id = {id}"))
        }
    }
}

fn database(schema: &[String], rows: &[Row]) -> Db {
    let db = Db::memory().unwrap();
    for sql in schema {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}\n  {e}"));
    }
    for r in rows {
        // wiersze początkowe, które się nie nadają, po prostu odpadają
        let _ = db.execute(&format!("INSERT INTO t ({}) VALUES ({})", COLUMNS.join(", "), r.join(", ")), &[]);
    }
    db
}

#[test]
fn every_write_path_gives_the_same_result() {
    let env = |name: &str| std::env::var(name).ok().map(|v| v.parse::<u64>().expect("a number"));
    let first = env("JADEITE_PATHS_SEED").unwrap_or(1);
    let rounds = env("JADEITE_PATHS_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 60 } else { 500 });
    let (mut good, mut bad, mut split) = (0, 0, 0);
    for seed in first..first + rounds {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut schema = schema(&mut rng);
        if rng.chance(2) && partition(&mut rng, &mut schema) {
            split += 1;
        }
        let start: Vec<Row> = (0..rng.next(6)).map(|_| row(&mut rng)).collect();
        let new: Vec<Row> = (0..if rng.chance(2) { 1 } else { 1 + rng.next(4) }).map(|_| row(&mut rng)).collect();
        let (id, from) = (rng.pick(&["1", "2", "3", "5"]), usize::from(!rng.chance(4)));
        for (kind, paths) in [("insert", 11), ("update", 10)] {
            let mut wanted = None;
            for path in 0..paths {
                let db = database(&schema, &start);
                let done = if kind == "insert" { inserts(&db, path, &new) } else { updates(&db, path, id, from, &new[0]) };
                let Some(done) = done else { continue };
                let mut got = state(&db, done);
                if !got.starts_with("ok") && new.len() > 1 && kind == "insert" {
                    // kilka złych wierszy: który błąd wyjdzie pierwszy, zależy od tego, kiedy czytane są stałe
                    got.replace_range(..5, "error");
                }
                match &wanted {
                    None => {
                        *if got.starts_with("ok") { &mut good } else { &mut bad } += 1;
                        wanted = Some(got);
                    }
                    Some(w) => assert_eq!(
                        *w, got,
                        "seed {seed}: {kind} path 0 (left) and {path} (right) differ\n  schema:\n    {}\n  start: {start:?}\n  new: {new:?}, id {id}, columns from {from}",
                        schema.join(";\n    ")
                    ),
                }
            }
        }
    }
    println!("{split} partitioned tables");
    assert!(split > 0 || rounds < 50, "no partitioned table was tried");
    println!("{good} successful changes, {bad} refused");
    assert!(good > rounds / 3 && bad > rounds / 3, "{good} successful, {bad} refused: the test is not balanced");
}
