//! Opis instrukcji bez jej wykonania (`describe`): typy parametrów i kolumny wyniku (w JDBC `getParameterMetaData`, `getMetaData`).

use jadeite::{Db, Value};

fn db() -> Db {
    let db = Db::memory().unwrap();
    for sql in [
        "CREATE TABLE t (id BIGINT PRIMARY KEY, a INT UNIQUE, s VARCHAR(20), n NUMERIC(10, 2), d DATE, ts TIMESTAMPTZ, j JSONB, l INT[], v VECTOR(3))",
        "CREATE TABLE src (id BIGINT PRIMARY KEY, q SMALLINT)",
        "CREATE VIEW w AS SELECT id, a AS num FROM t",
        "INSERT INTO t (id, a) VALUES (1, 1)",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    db
}

fn names(types: &[jadeite::DataType]) -> String {
    types.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(", ")
}

fn types(db: &Db, sql: &str) -> String {
    let params = vec![Value::Null; db.describe(sql).unwrap().params];
    db.read().describe_for_ffi(sql, &params).map_or_else(|e| format!("{} {e}", e.sqlstate()), |d| names(&d.params))
}

#[test]
fn types_come_from_the_context() {
    let db = db();
    let mut wrong = Vec::new();
    for (sql, expected) in [
        // porównania i warunki
        ("SELECT * FROM t WHERE id = $1 AND a > $2 AND $3 < d", "bigint, integer, date"),
        ("SELECT * FROM t WHERE a BETWEEN $1 AND $2 OR id IN ($3, $4)", "integer, integer, bigint, bigint"),
        ("SELECT * FROM t WHERE a = ANY ($1)", "integer[]"),
        ("SELECT * FROM t WHERE s LIKE $1 AND $2", "text, boolean"),
        ("SELECT * FROM t WHERE s LIKE ANY ($1) OR s !~ ALL ($2) OR $3 ILIKE ANY (ARRAY['a'])", "text[], text[], text"),
        ("SELECT * FROM t WHERE j @> ANY ($1) OR j ? ANY ($2) OR s LIKE ANY (SELECT s FROM t WHERE id = $3)", "jsonb[], text[], bigint"),
        ("INSERT INTO t (id, l[$1], l[2]) VALUES ($2, $3, $4)", "integer, bigint, integer, integer"),
        ("SELECT * FROM t WHERE (SELECT max(q) FROM src WHERE id = $1) = $2", "bigint, smallint"),
        ("SELECT * FROM t WHERE EXISTS (SELECT 1 FROM src WHERE src.id = t.id AND q = $1)", "smallint"),
        ("SELECT * FROM t JOIN src ON src.id = t.id AND q = $1 LIMIT $2 OFFSET $3", "smallint, bigint, bigint"),
        // działania i funkcje
        ("SELECT a + $1, n * $2, ts + $3, ts - $4 FROM t", "integer, numeric, interval, timestamp with time zone"),
        ("SELECT lower($1), substr(s, $2), date_trunc($3, ts), coalesce(a, $4) FROM t", "text, integer, text, integer"),
        ("SELECT j -> $1, j @> $2, j #> $3, l || $4, v <-> $5 FROM t", "text, jsonb, text[], integer[], vector"),
        ("SELECT CASE WHEN $1 THEN a ELSE $2 END, CASE a WHEN $3 THEN 1 END FROM t", "boolean, integer, integer"),
        ("SELECT $1::int, CAST($2 AS uuid), $3::numeric(5, 1)", "integer, uuid, numeric(5,1)"),
        ("SELECT * FROM generate_series(1, $1)", "integer"),
        // bez kontekstu: tekst; kontekst z innej części zapytania
        ("SELECT $1, $2 IS NULL, $3 = $4", "text, text, text, text"),
        ("SELECT 1 UNION SELECT $1", "integer"),
        ("SELECT $1 UNION ALL SELECT $2 UNION ALL SELECT a FROM t", "integer, integer"),
        ("VALUES ($1, 'x'), (1.5, $2)", "numeric, text"),
        ("SELECT * FROM (VALUES ($1), (2)) x (y) WHERE y > $2", "integer, integer"),
        ("WITH c AS (SELECT * FROM t WHERE id = $1) SELECT * FROM c WHERE a = $2", "bigint, integer"),
        ("WITH RECURSIVE r AS (SELECT 1 AS x UNION ALL SELECT x + $1 FROM r WHERE x < $2) SELECT * FROM r", "integer, integer"),
        // ten sam parametr dwa razy: decyduje pierwsze miejsce
        ("SELECT * FROM t WHERE id = $1 OR a = $1", "bigint"),
        ("SELECT * FROM w WHERE num = $1", "integer"),
        ("EXPLAIN SELECT * FROM t WHERE id = $1", "bigint"),
        ("EXPLAIN ANALYZE UPDATE t SET a = $1 WHERE id = $2", "integer, bigint"),
        ("EXPLAIN (COSTS off) INSERT INTO t (id, a) VALUES ($1, $2)", "bigint, integer"),
        // zmiany danych
        ("INSERT INTO t VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            "bigint, integer, character varying(20), numeric(10,2), date, timestamp with time zone, jsonb, integer[], vector(3)"),
        ("INSERT INTO t (a, id) VALUES ($1, $2), (DEFAULT, $3 + 1) RETURNING id + $4", "integer, bigint, integer, bigint"),
        ("INSERT INTO t (id, n) SELECT id, $1 FROM src WHERE q = $2", "numeric(10,2), smallint"),
        ("INSERT INTO t (id, a) VALUES ($1, 1) ON CONFLICT (id) DO UPDATE SET a = t.a + $2, s = $3 WHERE excluded.a < $4",
            "bigint, integer, character varying(20), integer"),
        ("INSERT INTO w (num, id) VALUES ($1, $2)", "integer, bigint"),
        ("UPDATE t SET s = $1, l[$2] = $3, a = a + $4 WHERE id = $5 RETURNING a * $6",
            "character varying(20), integer, integer, integer, bigint, integer"),
        ("UPDATE t SET a = src.q + $1 FROM src WHERE src.id = t.id AND q > $2", "smallint, smallint"),
        ("UPDATE w SET num = $1 WHERE id = $2", "integer, bigint"),
        ("DELETE FROM t WHERE d < $1", "date"),
        ("DELETE FROM t USING src WHERE src.id = t.id AND q = $1 RETURNING t.n + $2", "smallint, numeric"),
        ("MERGE INTO t USING src ON t.id = src.id AND q > $1 WHEN MATCHED AND a = $2 THEN UPDATE SET n = $3 \
          WHEN NOT MATCHED AND q = $4 THEN INSERT (id, d) VALUES (src.id, $5)",
            "smallint, integer, numeric(10,2), smallint, date"),
        ("WITH x AS (INSERT INTO t (id, a) VALUES ($1, $2) RETURNING a AS b) SELECT * FROM x WHERE b = $3", "bigint, integer, integer"),
        ("WITH x AS (DELETE FROM t WHERE id = $1 RETURNING a) INSERT INTO src (id, q) SELECT a, $2 FROM x WHERE a > $3", "bigint, smallint, integer"),
        ("WITH RECURSIVE x(i) AS (SELECT $1::int UNION ALL SELECT i + 1 FROM x WHERE i < $2) UPDATE t SET s = $3 FROM x WHERE id = i", "integer, integer, character varying(20)"),
        ("TRUNCATE t", ""),
        // błędy jak przy wykonaniu
        ("SELECT * FROM missing WHERE id = $1", "42P01 relation \"missing\" does not exist"),
        ("SELECT $1 + $2", "42725"),
    ] {
        let got = types(&db, sql);
        if got != expected && !(expected.len() == 5 && got.starts_with(expected)) && !(expected.starts_with("42P01") && got.starts_with("42P01")) {
            wrong.push(format!("{sql}\n   got: {got}\n  want: {expected}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_eq!(db.query("SELECT count(*) FROM t", &[]).unwrap().next().unwrap().unwrap()[0], Value::BigInt(1), "nothing was executed");
}

#[test]
fn given_values_decide_and_failed_description_leaves_no_trace() {
    let db = db();
    let r = db.read();
    let sql = "SELECT $1 + $2, $3 + a FROM t";
    assert!(r.describe_for_ffi(sql, &[Value::Null, Value::Null, Value::Null]).is_err());
    let t = r.describe_for_ffi(sql, &[Value::Double(1.0), Value::Null, Value::SmallInt(1)]).unwrap().params;
    assert_eq!(names(&t), "double precision, double precision, smallint");
    assert_eq!(r.describe_for_ffi(sql, &[]).unwrap_err().sqlstate(), "08P01");
    // zwykłe wykonanie w tym samym wątku nadal traktuje NULL jak NULL
    let row = db.query("SELECT $1::int IS NULL, a + $1 FROM t", &[Value::Null]).unwrap().next().unwrap().unwrap();
    assert_eq!(row.values(), [Value::Boolean(true), Value::Null]);
}

/// Opis zmiany danych nie czeka na pisarza, a w transakcji widzi jej zmiany schematu.
#[test]
fn describing_does_not_need_the_writer() {
    let db = db();
    let mut tx = db.begin().unwrap();
    assert_eq!(types(&db, "UPDATE t SET a = $1"), "integer");
    tx.execute("ALTER TABLE t ADD COLUMN u UUID", &[]).unwrap();
    assert_eq!(names(&tx.describe_for_ffi("UPDATE t SET u = $1", &[Value::Null]).unwrap().params), "uuid");
    assert!(types(&db, "UPDATE t SET u = $1").starts_with("42703"));
    assert!(tx.describe_for_ffi("UPDATE t SET zzz = $1", &[Value::Null]).is_err());
    assert_eq!(tx.execute("DELETE FROM t", &[]).unwrap_err().sqlstate(), "25P02");
}

/// Wyrażenie z literałami `'...'` zamienionymi na parametry i te literały. `None`, gdy nie ma czego zamieniać.
fn parametrize(expr: &str) -> Option<(String, Vec<String>)> {
    let (mut out, mut literals) = (String::new(), Vec::new());
    let mut rest = expr;
    while let Some(at) = rest.find('\'') {
        out += &rest[..at];
        let mut text = String::new();
        let mut tail = &rest[at + 1..];
        loop {
            let end = tail.find('\'')?;
            text += &tail[..end];
            tail = &tail[end + 1..];
            match tail.strip_prefix('\'') {
                Some(t) => {
                    text.push('\'');
                    tail = t;
                }
                None => break,
            }
        }
        literals.push(text);
        out += &format!("${}", literals.len());
        rest = tail;
    }
    (!literals.is_empty()).then(|| (out + rest, literals))
}

/// Wyrażenia z testu zgodności z PostgreSQL: wartość wykrytego typu w parametrze daje to samo co literał w tym miejscu.
#[test]
fn inferred_types_give_the_same_results_as_literals() {
    let db = Db::memory().unwrap();
    let show = |sql: &str, params: &[Value]| -> Result<String, String> {
        let rows = db.query(sql, params).and_then(|r| r.collect::<Result<Vec<_>, _>>()).map_err(|e| e.sqlstate().to_string())?;
        Ok(format!("{:?}", rows.iter().map(|r| r.values().to_vec()).collect::<Vec<_>>()))
    };
    let (mut checked, mut skipped, mut wrong) = (0, 0, Vec::new());
    for file in std::fs::read_dir("tests/data/postgres").unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_none_or(|e| e != "sql") {
            continue;
        }
        for line in std::fs::read_to_string(&path).unwrap().lines().filter(|l| !l.trim().is_empty() && !l.starts_with("--")) {
            let Some((expr, literals)) = parametrize(line.trim_end_matches(';')) else { continue };
            let sql = format!("SELECT {expr}");
            let nulls = vec![Value::Null; literals.len()];
            // sam pyta o typ, a parametr zawsze jakiś ma; `now` policzone wcześniej, w osobnej instrukcji, to inna chwila
            if expr.starts_with("pg_typeof(") || literals.iter().any(|l| l == "now") {
                skipped += 1;
                continue;
            }
            // `date '...'`, `E'...'` itp. nie mają postaci z parametrem
            let Ok(described) = db.read().describe_for_ffi(&sql, &nulls) else {
                skipped += 1;
                continue;
            };
            let types = &described.params;
            // `regconfig` nie ma własnej wartości, a `::bit` i `::character` bez długości znaczą długość 1
            if types.iter().any(|t| ["regconfig", "bit", "character", "character[]", "bit[]"].contains(&t.to_string().as_str())) {
                skipped += 1;
                continue;
            }
            let values: Result<Vec<Value>, _> = literals
                .iter()
                .zip(types)
                .map(|(l, t)| Ok::<_, jadeite::Error>(db.query(&format!("SELECT $1::{t}"), &[Value::Text(l.clone())])?.next().unwrap()?[0].clone()))
                .collect();
            let expected = show(&format!("SELECT {}", line.trim_end_matches(';')), &[]);
            let got = values.map_err(|e| e.sqlstate().to_string()).and_then(|v| show(&sql, &v));
            checked += 1;
            if got != expected {
                wrong.push(format!("{line}\n  types {}\n  literal   {expected:?}\n  parameter {got:?}", names(types)));
            }
        }
    }
    assert!(checked > 1000, "only {checked} checked, {skipped} skipped");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Opis podaje te same kolumny co wykonanie – także dla zmian danych, których nie wykonuje.
#[test]
fn described_columns_match_the_result() {
    let db = db();
    for sql in [
        "SELECT * FROM t",
        "SELECT t.*, src.q AS x, a + 1, count(*) OVER (), 'text' FROM t LEFT JOIN src USING (id)",
        "SELECT a, sum(n) AS total FROM t GROUP BY a ORDER BY 2",
        "SELECT 1 AS one UNION ALL SELECT 2.5",
        "VALUES (1, 'a')",
        "WITH RECURSIVE r AS (SELECT 1 AS x UNION ALL SELECT x + 1 FROM r WHERE x < 3) SELECT * FROM r",
        "SELECT * FROM w",
        "SELECT * FROM generate_series(1, 3) g",
        "SELECT gen_random_uuid(), now()",
        "EXPLAIN SELECT * FROM t",
        "SHOW TimeZone",
        "INSERT INTO t (id, s) VALUES (100, 'x') RETURNING *, upper(s) AS up",
        "INSERT INTO w (id) VALUES (101) RETURNING *",
        "INSERT INTO t (id) VALUES (100) ON CONFLICT (id) DO UPDATE SET a = 7 RETURNING a",
        "UPDATE t SET a = q FROM src WHERE src.id = t.id RETURNING t.id, q",
        "MERGE INTO t USING (VALUES (100)) v (k) ON t.id = v.k WHEN MATCHED THEN UPDATE SET a = 8 RETURNING merge_action(), t.a, k",
        "WITH d AS (DELETE FROM t WHERE id = 101 RETURNING id AS gone) SELECT gone, 1 AS n FROM d",
        "DELETE FROM t WHERE id = 100 RETURNING id, n",
    ] {
        let described = db.read().describe_for_ffi(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}")).columns;
        let rows = db.query(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert_eq!(described.as_deref(), Some(rows.columns()), "{sql}");
    }
    for sql in ["INSERT INTO t (id) VALUES (5)", "UPDATE t SET a = 1", "CREATE TABLE z (id INT)", "SET TIME ZONE 'UTC'", "SAVEPOINT s", ""] {
        assert_eq!(db.read().describe_for_ffi(sql, &[]).unwrap().columns, None, "{sql}");
    }
}
