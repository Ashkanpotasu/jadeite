//! Test zgodności z prawdziwym PostgreSQL: wyrażenia z `tests/data/postgres/*.sql` i wyniki, które dał na nich PostgreSQL
//! (`*.expected`, liczone przez zadanie CI `postgres` – opis w `tests/data/postgres/README.md`).

use std::path::{Path, PathBuf};

use jadeite::{Db, Error, Session, Value};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/postgres")
}

fn format_rows(rows: Result<Vec<Vec<Value>>, Error>) -> String {
    let text = |v: &Value| match v {
        Value::Null => "<NULL>".into(),
        Value::Boolean(b) => if *b { "t" } else { "f" }.into(),
        v => v.to_string(),
    };
    match rows {
        // jak `psql -A -t`: wiersze w osobnych liniach, kolumny oddzielone kreską
        Ok(rows) => {
            let lines: Vec<String> = rows.iter().map(|r| r.iter().map(text).collect::<Vec<_>>().join("|")).collect();
            lines.join("\n").replace('\\', "\\\\").replace('\n', "\\n").replace('\t', "\\t")
        }
        Err(e) => format!("ERROR {}", Error::sqlstate(&e)),
    }
}

/// Wynik tak, jak go zapisuje `scripts/pg-expected.py` (tekst z `psql`).
fn result(session: &Session, expr: &str) -> String {
    let all = |sql: String| -> Result<Vec<Vec<Value>>, Error> {
        session.query(&sql, &[])?.map(|row| row.map(|r| r.values().to_vec())).collect()
    };
    // wartość wypisana poza zapytaniem jest zawsze w UTC, więc tekst w strefie sesji musi policzyć samo zapytanie
    let rows = all(format!("SELECT {expr}")).and_then(|rows| match &rows[..] {
        [row] if matches!(row[0], Value::Timestamptz(_) | Value::Array(_) | Value::Range(_) | Value::Multirange(_)) && row.len() == 1 => all(format!("SELECT (SELECT {expr})::text")),
        _ => Ok(rows),
    });
    format_rows(rows)
}

/// Kilka instrukcji rozdzielonych `;;`: jedna transakcja, jak przy `psql -c 'a; b'`. Wyniki idą jeden pod drugim.
fn statements_result(session: &Session, parts: &str) -> String {
    let mut tx = session.begin().unwrap();
    let mut out = Vec::new();
    for stmt in parts.split(";; ") {
        let rows = session.describe(stmt).and_then(|i| {
            // o wyniku `EXECUTE` decyduje przygotowana instrukcja
            let reads = i.returns_rows || i.executes() && tx.describe_for_ffi(stmt, &[])?.columns.is_some_and(|c| !c.is_empty());
            match reads {
                true => tx.query(stmt, &[]).map(|r| format_rows(r.map(|row| row.map(|x| x.values().to_vec())).collect())),
                false => tx.execute(stmt, &[]).map(|_| String::new()),
            }
        });
        match rows {
            Ok(r) if r.starts_with("ERROR ") => return r,
            Ok(r) if r.is_empty() => {}
            Ok(r) => out.push(r),
            Err(e) => return format!("ERROR {}", e.sqlstate()),
        }
    }
    tx.commit().map_or_else(|e| format!("ERROR {}", e.sqlstate()), |()| out.join("\\n"))
}

/// Wynik całej instrukcji SQL w trybie `-- mode: statements`.
fn statement_result(session: &Session, stmt: &str) -> String {
    if stmt.contains(";; ") {
        return statements_result(session, stmt);
    }
    // `COPY` z plikami: w PostgreSQL leżą w /tmp serwera, u nas w katalogu tymczasowym (na Windowsie /tmp nie ma)
    let local = stmt.replace("'/tmp/", &format!("'{}/", std::env::temp_dir().display()));
    let stmt = if stmt.starts_with("COPY") { local.as_str() } else { stmt };
    let info = match session.describe(stmt) {
        Ok(i) => i,
        Err(e) => return format!("ERROR {}", Error::sqlstate(&e)),
    };
    if info.returns_rows {
        let rows = session.query(stmt, &[]).and_then(|r| r.map(|row| row.map(|x| x.values().to_vec())).collect::<Result<Vec<_>, _>>());
        if let (true, Ok(rows)) = (stmt.starts_with("COPY"), &rows) {
            // `psql` wypisuje dane z STDOUT tak, jak przyszły
            let data: Vec<u8> = rows.iter().flat_map(|r| r[0].as_bytes().unwrap()).copied().collect();
            let text = String::from_utf8(data).unwrap();
            return text.strip_suffix('\n').unwrap_or(&text).replace('\\', "\\\\").replace('\n', "\\n").replace('\t', "\\t");
        }
        format_rows(rows)
    } else if info.call() {
        match session.call(stmt, &[]) {
            Ok(Some(rows)) => format_rows(rows.map(|row| row.map(|x| x.values().to_vec())).collect()),
            Ok(None) => String::new(),
            Err(e) => format!("ERROR {}", Error::sqlstate(&e)),
        }
    } else {
        match session.execute(stmt, &[]) {
            Ok(_) => String::new(),
            Err(e) => format!("ERROR {}", Error::sqlstate(&e)),
        }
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

/// Ustawienia sesji z dyrektyw przed instrukcją.
#[derive(Clone, Default)]
struct Setup {
    search_path: Option<String>,
    role: Option<String>,
}

/// Baza na instrukcje jednego pliku: w pamięci, a przy linii `-- files: tsearch_data` na dysku, obok kopii katalogu z listami słów
/// (te same pliki skrypt `pg-expected.py` kopiuje do PostgreSQL).
fn probe(sql: &Path) -> (Db, Option<PathBuf>) {
    if !std::fs::read_to_string(sql).unwrap().lines().any(|l| l.trim() == "-- files: tsearch_data") {
        return (Db::memory().unwrap(), None);
    }
    let home = std::env::temp_dir().join(format!("jadeite-postgres-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("tsearch_data")).unwrap();
    for file in std::fs::read_dir(dir().join("tsearch_data")).unwrap() {
        let file = file.unwrap();
        std::fs::copy(file.path(), home.join("tsearch_data").join(file.file_name())).unwrap();
    }
    (Db::open(home.join("probe.jdt")).unwrap(), Some(home))
}

fn remove_probe((db, home): (Db, Option<PathBuf>)) {
    drop(db);
    if let Some(home) = home {
        std::fs::remove_dir_all(home).unwrap();
    }
}

/// Wyrażenia albo instrukcje z pliku `.sql` (bez pustych linii i komentarzy), każde ze strefą i `search_path`
/// z ostatnich linii `-- timezone: ...` oraz `-- search_path: ...`; `-- role: ...` działa tak samo i trafia do `Setup`.
fn expressions(sql: &Path) -> (bool, Vec<(String, Setup, String)>) {
    let content = std::fs::read_to_string(sql).unwrap();
    let statement_mode = content.lines().map(str::trim).find(|l| !l.is_empty()) == Some("-- mode: statements");
    let mut zone = "UTC".to_string();
    let mut setup = Setup::default();
    let mut out = Vec::new();
    for line in content.lines().map(str::trim) {
        if let Some(z) = line.strip_prefix("-- timezone: ") {
            zone = z.to_string();
        } else if let Some(sp) = line.strip_prefix("-- search_path: ") {
            let sp = sp.trim();
            setup.search_path = (!sp.eq_ignore_ascii_case("default")).then(|| sp.to_string());
        } else if let Some(role) = line.strip_prefix("-- role: ") {
            setup.role = (role != "default").then(|| role.to_string());
        } else if !line.is_empty() && !line.starts_with("--") {
            out.push((zone.clone(), setup.clone(), line.to_string()));
        }
    }
    (statement_mode, out)
}

fn apply_session(session: &Session, zone: &str, setup: &Setup) {
    session.execute("RESET ROLE", &[]).unwrap();
    session.execute(&format!("SET TIME ZONE '{zone}'"), &[]).unwrap();
    match &setup.search_path {
        Some(sp) => session.execute(&format!("SET search_path = {sp}"), &[]).unwrap(),
        None => session.execute("RESET search_path", &[]).unwrap(),
    };
    if let Some(role) = &setup.role {
        session.execute(&format!("SET ROLE {role}"), &[]).unwrap();
    }
}

#[test]
fn results_match_postgres() {
    // w debug ramki są wielokrotnie większe, więc rekurencja z plików `.sql` nie mieści się na stosie wątku testu (2 MiB)
    let stack = if cfg!(debug_assertions) { 16 << 20 } else { 2 << 20 };
    let done = std::thread::Builder::new().stack_size(stack).spawn(compare_all).unwrap().join();
    if let Err(panic) = done {
        std::panic::resume_unwind(panic);
    }
}

fn compare_all() {
    let path = std::env::temp_dir().join(format!("jadeite-postgres-{}.jdt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_file_name(format!("{}-wal", path.file_name().unwrap().to_string_lossy())));
    let db = Db::open(&path).unwrap();
    // te same sortowania tworzy w PostgreSQL zadanie CI `postgres`
    for (name, locale, deterministic) in [("jd_ci", "und-u-ks-level2", false), ("jd_ai", "und-u-ks-level1", false), ("jd_num", "und-u-kn", true)] {
        let sql = format!("CREATE COLLATION {name} (provider = icu, locale = '{locale}', deterministic = {deterministic})");
        db.execute(&sql, &[]).unwrap();
    }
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
        let (statement_mode, ours) = expressions(&sql);
        let Ok(text) = std::fs::read_to_string(&expected) else {
            eprintln!("{}: brak wyników z PostgreSQL – uruchom zadanie CI `postgres` (README.md)", sql.display());
            if statement_mode {
                let own = probe(&sql);
                for (zone, setup, stmt) in &ours {
                    let session = own.0.session();
                    apply_session(&session, zone, setup);
                    let _ = statement_result(&session, stmt);
                }
                remove_probe(own);
            }
            continue;
        };
        let pairs: Vec<(&str, &str)> = text.lines().filter_map(|l| l.split_once('\t')).collect();
        let stored: Vec<&str> = pairs.iter().map(|p| p.0).collect();
        assert_eq!(
            ours.iter().map(|e| e.2.as_str()).collect::<Vec<_>>(),
            stored,
            "{}: wyrażenia różnią się od {} – policz wyniki ponownie (README.md)",
            sql.display(),
            expected.display()
        );
        let known = differences(&sql);
        for (e, _) in &known {
            assert!(stored.contains(&e.as_str()), "{}: różnica dla wyrażenia spoza pliku: {e}", sql.display());
        }
        let own = statement_mode.then(|| probe(&sql));
        let target = own.as_ref().map_or(&db, |o| &o.0);
        let mut session = target.session();
        for ((zone, setup, _), (expr, want)) in ours.iter().zip(pairs) {
            checked += 1;
            if statement_mode {
                session = target.session(); // jak w `psql`: każda linia to nowe połączenie, więc bez cudzych tabel tymczasowych
            }
            apply_session(&session, zone, setup);
            let got = if statement_mode { statement_result(&session, expr) } else { result(&session, expr) };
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
        drop(session);
        own.into_iter().for_each(remove_probe);
    }
    drop(db);
    let _ = std::fs::remove_file(&path);
    assert!(failures.is_empty(), "{} z {checked} wyników inne niż w PostgreSQL:\n{}", failures.len(), failures.join("\n"));
}
