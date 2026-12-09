//! Test zgodności z prawdziwym PostgreSQL: wyrażenia z `tests/data/postgres/*.sql` i wyniki, które dał na nich PostgreSQL
//! (`*.expected`, liczone przez zadanie CI `postgres` – opis w `tests/data/postgres/README.md`).

use std::path::{Path, PathBuf};

use jadeite::{Db, Error, Value};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/postgres")
}

/// Wynik tak, jak go zapisuje `scripts/pg-expected.py` (tekst z `psql`).
fn result(db: &Db, expr: &str) -> String {
    let first = db.query(&format!("SELECT {expr}"), &[]).and_then(|rows| {
        let mut rows = rows;
        match rows.next() {
            Some(row) => Ok(row?[0].clone()),
            None => Ok(Value::Null),
        }
    });
    match first {
        Ok(Value::Null) => "<NULL>".into(),
        Ok(Value::Boolean(b)) => if b { "t" } else { "f" }.into(),
        Ok(v) => v.to_string().replace('\\', "\\\\").replace('\n', "\\n").replace('\t', "\\t"),
        Err(e) => format!("ERROR {}", Error::sqlstate(&e)),
    }
}

/// Świadome różnice (`*.differences`): `wyrażenie<TAB>wynik w Jadeite`, linie `#` to opis powodu.
fn differences(sql: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(sql.with_extension("differences")) else { return Vec::new() };
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .map(|(e, r)| (e.to_string(), r.to_string()))
        .collect()
}

/// Wyrażenia z pliku `.sql` (bez pustych linii i komentarzy).
fn expressions(sql: &Path) -> Vec<String> {
    std::fs::read_to_string(sql)
        .unwrap()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("--"))
        .map(String::from)
        .collect()
}

#[test]
fn results_match_postgres() {
    let path = std::env::temp_dir().join(format!("jadeite-postgres-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_file_name(format!("{}-wal", path.file_name().unwrap().to_string_lossy())));
    let db = Db::open(&path).unwrap();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "sql"))
        .collect();
    files.sort();
    let mut failures = Vec::new();
    let mut checked = 0;
    for sql in files {
        let expected = sql.with_extension("expected");
        let Ok(text) = std::fs::read_to_string(&expected) else {
            eprintln!("{}: brak wyników z PostgreSQL – uruchom zadanie CI `postgres` (README.md)", sql.display());
            continue;
        };
        let pairs: Vec<(&str, &str)> = text.lines().filter_map(|l| l.split_once('\t')).collect();
        let stored: Vec<&str> = pairs.iter().map(|p| p.0).collect();
        assert_eq!(
            expressions(&sql),
            stored,
            "{}: wyrażenia różnią się od {} – policz wyniki ponownie (README.md)",
            sql.display(),
            expected.display()
        );
        let known = differences(&sql);
        for (e, _) in &known {
            assert!(stored.contains(&e.as_str()), "{}: różnica dla wyrażenia spoza pliku: {e}", sql.display());
        }
        for (expr, want) in pairs {
            checked += 1;
            let got = result(&db, expr);
            let ours = known.iter().find(|k| k.0 == expr).map(|k| k.1.as_str());
            if let Some(ours) = ours {
                // różnica zapisana świadomie; gdy PostgreSQL zacznie dawać to samo, wpis jest zbędny
                assert_ne!(ours, want, "{expr}: wpis w .differences zgodny z PostgreSQL – usuń go");
                if got != ours {
                    failures.push(format!("{expr}\n    zapisana różnica: {ours}\n    Jadeite:          {got}"));
                }
            } else if got != want {
                failures.push(format!("{expr}\n    PostgreSQL: {want}\n    Jadeite:    {got}"));
            }
        }
    }
    drop(db);
    let _ = std::fs::remove_file(&path);
    assert!(failures.is_empty(), "{} z {checked} wyników inne niż w PostgreSQL:\n{}", failures.len(), failures.join("\n"));
}
