//! Fuzzing SQL i PL/pgSQL: instrukcje z naszych testów i z plików zgodności z PostgreSQL, losowo popsute (słowa usunięte, zamienione,
//! wklejone z innej instrukcji, dziwne znaki, skrajne liczby, głębokie nawiasy) i wykonane w bazie w pamięci.
//!
//! Każda instrukcja musi skończyć się wynikiem albo zwykłym błędem. Test łapie: panikę, przepełnienie stosu, instrukcję, której nie da się
//! przerwać, pozycję błędu poza tekstem, inny opis kolumn niż wynik, inny wynik tego samego zapytania zapisanego jako widok oraz bazę
//! uszkodzoną po serii zmian. Nic tu nie sprawdza, czy sam wynik jest dobry; od tego są testy zgodności i `differential.rs`.
//!
//! `JADEITE_FUZZ_ROUNDS` i `JADEITE_FUZZ_SEED` jak w `corruption.rs`; `JADEITE_FUZZ_LOG=<plik>` zapisuje każdą instrukcję przed
//! wykonaniem (przepełnienie stosu kończy cały proces, więc inaczej nie wiadomo, na czym).

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jadeite::{Db, Error, Interrupt, Options, Session, Value};

/// Po tym czasie instrukcja jest przerywana (mutacja łatwo robi z małej liczby wierszy miliard).
const LIMIT: Duration = Duration::from_millis(100);
/// Ile najdłużej może trwać reakcja na przerwanie (z zapasem na wolne i zajęte maszyny CI).
const PATIENCE: Duration = Duration::from_secs(20);

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        ((self.0.wrapping_mul(0x2545F4914F6CDD1D) >> 16) % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

// ---------------------------------------------------------------- materiał

/// Słowa, od których zaczynają się instrukcje; inne napisy z kodu testów to nie SQL.
const STARTS: &[&str] = &[
    "SELECT", "WITH", "VALUES", "INSERT", "UPDATE", "DELETE", "MERGE", "TRUNCATE", "CREATE", "ALTER", "DROP", "COMMENT", "REFRESH", "REINDEX", "VACUUM", "EXPLAIN", "CALL", "DO", "SET", "RESET",
    "SHOW",
];

/// Wzorzec dla `format!` (`{kind}`, `{}` poza napisem SQL), a nie gotowa instrukcja.
fn is_template(text: &str) -> bool {
    text.split('{').skip(1).any(|part| part.split_once('}').is_some_and(|(name, _)| name.len() > 2 && name.chars().all(|c| c.is_ascii_lowercase() || c == '_')))
        || text.contains(" {}")
        || text.contains("{} ")
}

/// Napisy z kodu testu w Ruście: jedna lista na każdą funkcję, w kolejności z pliku (czyli zwykle w kolejności wykonania).
fn rust_strings(source: &str) -> Vec<Vec<String>> {
    let mut out = vec![Vec::new()];
    let mut rest = source;
    while let Some(i) = rest.find(['"', '\n', '\'', '/']) {
        let (at, tail) = rest.split_at(i);
        if let Some(line) = tail.strip_prefix('\n') {
            rest = line;
            if rest.starts_with("fn ") || rest.starts_with("#[test]") {
                out.push(Vec::new());
            }
        } else if tail.starts_with("//") {
            rest = &tail[tail.find('\n').unwrap_or(tail.len())..];
        } else if let Some(after) = tail.strip_prefix("'\"'") {
            rest = after;
        } else if !tail.starts_with('"') {
            rest = &tail[1..];
        } else {
            let hashes = at.len() - at.trim_end_matches('#').len();
            let raw = at.trim_end_matches('#').ends_with('r');
            let mut text = String::new();
            let mut chars = tail[1..].char_indices();
            let mut end = tail.len();
            while let Some((k, c)) = chars.next() {
                let after = &tail[1 + k + c.len_utf8()..];
                if c == '"' && (!raw || after.starts_with(&"#".repeat(hashes))) {
                    end = 1 + k + 1 + if raw { hashes } else { 0 };
                    break;
                }
                if c == '\\' && !raw {
                    match chars.next().map(|x| x.1) {
                        Some('n') => text.push('\n'),
                        Some('t') => text.push('\t'),
                        Some('\n') => {
                            let skip = after.trim_start().len();
                            while chars.as_str().len() > skip {
                                chars.next();
                            }
                        }
                        Some(x) => text.push(x),
                        None => {}
                    }
                } else {
                    text.push(c);
                }
            }
            let first = text.trim_start().split(|c: char| !c.is_ascii_alphabetic()).next().unwrap().to_uppercase();
            if STARTS.contains(&first.as_str()) && text.contains(' ') && !is_template(&text) {
                out.last_mut().unwrap().push(text);
            }
            rest = &tail[end..];
        }
    }
    out.retain(|l| l.len() > 1);
    out
}

/// Ciągi instrukcji, które mają sens po kolei (tabela, wiersze, zapytania).
fn corpus() -> Vec<Vec<String>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let read = |dir: &Path, ext: &str| -> Vec<(String, String)> {
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == ext)).collect();
        files.sort();
        files.into_iter().map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&p).unwrap())).collect()
    };
    let mut out = Vec::new();
    for (name, text) in read(&root, "rs") {
        if name != "fuzz.rs" {
            out.extend(rust_strings(&text));
        }
    }
    for (_, text) in read(&root.join("data/postgres"), "sql") {
        let statements = text.contains("-- mode: statements");
        let lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("--"));
        let lines: Vec<String> = lines.map(|l| if statements { l.to_string() } else { format!("SELECT {l}") }).collect();
        if statements {
            out.push(lines);
        } else {
            out.extend(lines.chunks(40).map(<[String]>::to_vec));
        }
    }
    assert!(out.len() > 300, "the corpus was not found");
    out
}

// ---------------------------------------------------------------- mutacje

/// Podział na „słowa”: nazwy, liczby, napisy, pojedyncze znaki i odstępy. Złączone dają z powrotem tekst.
fn tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        let run = |f: fn(char) -> bool| rest.find(|c| !f(c)).unwrap_or(rest.len());
        let n = if c.is_whitespace() {
            run(char::is_whitespace)
        } else if c.is_alphanumeric() || c == '_' {
            run(|c| c.is_alphanumeric() || c == '_' || c == '.')
        } else if c == '\'' {
            rest[1..].find('\'').map_or(rest.len(), |i| i + 2)
        } else if rest.starts_with("$$") {
            2
        } else if "<>=!|&@#?-+*/%~:".contains(c) {
            run(|c| "<>=!|&@#?-+*/%~:".contains(c))
        } else {
            c.len_utf8()
        };
        let (token, tail) = rest.split_at(n);
        out.push(token);
        rest = tail;
    }
    out
}

const WORDS: &[&str] = &[
    "0", "-1", "1", "2", "32768", "2147483647", "-2147483648", "9223372036854775807", "-9223372036854775808", "9223372036854775808", "1e308", "1e-400", "0.5",
    "99999999999999999999999999999999999999.9", "NULL", "''", "'x'", "'{}'", "'[]'", "'NaN'", "'infinity'", "'2024-02-30'", "'294276-12-31'", "'4714-11-24 BC'", "true", "B'101'",
    "DISTINCT", "NOT", "AND", "OR", "IN", "IS", "LIKE", "BETWEEN", "CASE WHEN true THEN 1 END", "OVER ()", "FILTER (WHERE true)", "GROUP BY 1", "ORDER BY 1 DESC", "LIMIT 1", "OFFSET 1",
    "UNION ALL SELECT 1", "LATERAL", "WITH", "RECURSIVE", "RETURNING *", "FOR UPDATE", "ON CONFLICT DO NOTHING", "CASCADE", "COLLATE \"C\"", "AS", "*", ",", "(", ")", "[", "]", "[1]", "[1:2]", ".", ";", ":",
    "::text", "::int", "::int[]", "::jsonb", "::numeric(5,2)", "::date", "::timestamptz", "::interval", "::vector", "::bytea", "::char(3)", "::tsvector", "$1", "$2", "$$", "--", "/*", "*/", "\"", "'", "\\",
    "BEGIN", "END", "LOOP", "END LOOP;", "EXIT;", "RETURN", "RETURN NEXT", "IF true THEN", "END IF;", "EXCEPTION WHEN OTHERS THEN", "RAISE NOTICE '%', 1;", "PERFORM 1;", "EXECUTE 'SELECT 1'", "INTO", "DECLARE", "x int := 1;", "NEW", "OLD", "TG_OP",
    "CONCURRENTLY", "INHERITS", "NO INHERIT", "WITHOUT OVERLAPS", "PERIOD", "USING gin", "USING gist", "USING hnsw", "SET work_mem = '64kB'", "REFRESH MATERIALIZED VIEW CONCURRENTLY", "VACUUM", "REINDEX", "OPERATOR(public.&&)",
    "::hstore", "::ltree", "::lquery", "::ltxtquery", "::point", "::box", "::polygon", "::circle", "::money", "::xml", "::inet", "::macaddr", "::int4range", "::oid", "::regclass",
];

const CHARS: &[char] = &['\0', '\u{1}', '\u{7f}', 'é', 'ß', 'İ', '\u{301}', '\u{200d}', '😀', '\u{fffd}', '\u{10ffff}', '\u{a0}', '\'', '"', '\\', '%', '$', '\r', '٣'];

/// Jedna losowa zmiana. `donor` – instrukcja, z której można coś wkleić.
fn mutate(sql: &str, donor: &str, rng: &mut Rng) -> String {
    let t = tokens(sql);
    if t.is_empty() {
        return donor.to_string();
    }
    let i = rng.below(t.len());
    let d = tokens(donor);
    let word = |rng: &mut Rng| if d.is_empty() || rng.below(2) == 0 { (*rng.pick(WORDS)).to_string() } else { (*rng.pick(&d)).to_string() };
    let join = |parts: &[&str]| parts.concat();
    match rng.below(14) {
        0 | 1 => join(&[&t[..i], &t[i + 1..]].concat()),
        2 => {
            // odcinek usunięty albo powtórzony
            let j = i + rng.below((t.len() - i).min(12)) + 1;
            if rng.below(2) == 0 { join(&[&t[..i], &t[j..]].concat()) } else { join(&[&t[..j], &t[i..]].concat()) }
        }
        3 | 4 => format!("{}{}{}", join(&t[..i]), word(rng), join(&t[i + 1..])),
        5 | 6 => format!("{} {} {}", join(&t[..i]), word(rng), join(&t[i..])),
        7 => {
            let mut t = t.clone();
            let j = rng.below(t.len());
            t.swap(i, j);
            join(&t)
        }
        8 => {
            // początek jednej instrukcji, koniec drugiej
            let j = rng.below(d.len().max(1));
            format!("{} {}", join(&t[..i]), join(&d[j.min(d.len())..]))
        }
        9 => {
            // cała druga instrukcja jako podzapytanie
            format!("{} ({}) {}", join(&t[..i]), donor.trim_end_matches(';'), join(&t[i + 1..]))
        }
        10 | 11 => {
            // środek napisu to często też SQL albo wartość z własną składnią
            let strings: Vec<usize> = (0..t.len()).filter(|&i| t[i].len() > 2 && t[i].starts_with('\'') && t[i].ends_with('\'')).collect();
            let Some(&i) = (!strings.is_empty()).then(|| rng.pick(&strings)) else { return characters(sql, rng) };
            let inner = &t[i][1..t[i].len() - 1];
            let inner = if inner.contains(' ') && rng.below(2) == 0 { mutate(inner, donor, rng) } else { characters(inner, rng) };
            format!("{}'{}'{}", join(&t[..i]), inner.replace('\'', "''"), join(&t[i + 1..]))
        }
        12 => {
            let n = [2, 20, 99, 101, 3000][rng.below(5)];
            let (open, close) = *rng.pick(&[("(", ")"), ("-", ""), ("NOT ", ""), ("ARRAY[", "]"), ("(SELECT ", ")"), ("CASE WHEN true THEN ", " END"), ("abs(", ")"), ("coalesce(1,", ")")]);
            format!("{} {}{}{} {}", join(&t[..i]), open.repeat(n), t[i], close.repeat(n), join(&t[i + 1..]))
        }
        _ => characters(sql, rng),
    }
}

/// Zmiana pojedynczego znaku (granice zawsze między znakami, bo SQL to poprawny tekst UTF-8).
fn characters(s: &str, rng: &mut Rng) -> String {
    let mut c: Vec<char> = s.chars().collect();
    let i = rng.below(c.len() + 1);
    match rng.below(4) {
        0 if i < c.len() => {
            c.remove(i);
        }
        1 if i < c.len() => c[i] = *rng.pick(CHARS),
        2 => c.truncate(i),
        _ => c.insert(i, *rng.pick(CHARS)),
    }
    c.into_iter().collect()
}

// ---------------------------------------------------------------- wykonanie

type Rows = Vec<Vec<Value>>;

fn collect(rows: jadeite::Rows<'_>) -> Result<Rows, Error> {
    let mut out = Vec::new();
    for row in rows {
        out.push(row?.values().to_vec());
        if out.len() > 20_000 {
            break; // wystarczy
        }
    }
    Ok(out)
}

/// Zapytania, które mają prawo dać co innego jako widok: czas, `LIMIT` bez kolejności i katalog (widać w nim sam widok; `schema_to_xml`
/// i `database_to_xml` czytałyby go bez końca).
fn unstable(sql: &str) -> bool {
    let s = sql.to_lowercase();
    ["shuffle", "sample", "random", "now", "current", "localtime", "clock", "limit", "fetch", "information_schema", "pg_", "schema_to_xml", "database_to_xml", "today", "tomorrow", "yesterday", "allballs"].iter().any(|w| s.contains(w))
}

/// Funkcja podająca się za `IMMUTABLE`, choć jej wynik się zmienia: indeks na niej ma prawo rozjechać się z tabelą (tak samo w PostgreSQL).
fn lies(sql: &str) -> bool {
    let s = sql.to_lowercase();
    s.contains("immutable") && (unstable(&s) || ["from", "nextval", "random", "execute", "perform"].iter().any(|w| s.contains(w)))
}

fn sorted(rows: &Rows) -> Vec<String> {
    let mut out: Vec<String> = rows.iter().map(|r| format!("{r:?}")).collect();
    out.sort();
    out
}

fn check_error(sql: &str, e: &Error) {
    if let Error::Sql(e) = e {
        assert_eq!(e.code.len(), 5, "SQLSTATE {:?}", e.code);
        if let Some(p) = e.position {
            assert!(p <= sql.chars().count() + 1, "position {p} is outside the text");
        }
    }
    assert!(!matches!(e, Error::Corruption(_)), "corruption reported: {e}");
}

fn execute(session: &Session<'_>, sql: &str) -> Result<(), Error> {
    let info = session.describe(sql)?;
    if info.call() {
        return session.call(sql, &[])?.map_or(Ok(()), |r| collect(r).map(drop));
    }
    if !info.returns_rows {
        return session.execute(sql, &[]).map(drop);
    }
    let rows = session.query(sql, &[])?;
    let columns: Vec<_> = rows.columns().iter().map(|c| (c.name.clone(), c.data_type)).collect();
    if let Ok(d) = session.read().describe_for_ffi(sql, &[]) {
        let described: Vec<_> = d.columns.iter().flatten().map(|c| (c.name.clone(), c.data_type)).collect();
        assert!(described.is_empty() || described == columns, "described {described:?}, got {columns:?}");
    }
    let rows = collect(rows)?;
    if rows.len() >= 500 || unstable(sql) {
        return Ok(());
    }
    // losowość i funkcje zmieniające dane: drugie wykonanie daje co innego albo błąd
    let same = session.query(sql, &[]).and_then(collect).is_ok_and(|again| sorted(&rows) == sorted(&again));
    if same && session.execute(&format!("CREATE VIEW fuzz_view AS {sql}"), &[]).is_ok() {
        let again = session.query("SELECT * FROM fuzz_view", &[]).and_then(collect);
        session.execute("DROP VIEW fuzz_view", &[])?;
        match again {
            Ok(again) => assert_eq!(sorted(&rows), sorted(&again), "the view gives other rows"),
            Err(e) => assert_eq!(e.sqlstate(), "57014", "the view fails: {e}"),
        }
    }
    Ok(())
}

thread_local! {
    static PANIC: RefCell<String> = const { RefCell::new(String::new()) };
    static CAUGHT: Cell<bool> = const { Cell::new(false) };
}

/// `None` = panika; jej treść jest w `PANIC`. Panika poza tą funkcją to błąd samego testu, więc jest wypisywana od razu.
fn caught<R>(f: impl FnOnce() -> R) -> Option<R> {
    CAUGHT.set(true);
    let r = catch_unwind(AssertUnwindSafe(f)).ok();
    CAUGHT.set(false);
    r
}

/// Jedna seria: instrukcje z jednego ciągu, część popsuta, na wspólnej bazie.
fn series(corpus: &[Vec<String>], seed: u64, log: Option<&Mutex<std::fs::File>>) -> Result<(usize, usize), String> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let db = Db::memory_with(Options::new().busy_timeout(Duration::from_secs(1))).unwrap();
    let session = db.session();
    // Zmutowane `BACKUP TO 'x'` zapisałoby plik gdziekolwiek; katalog, którego nie ma, zamienia każdą kopię w błąd.
    session.handle().confine_to(std::env::temp_dir().join("jadeite-fuzz-no-such-directory"));
    let source = rng.pick(corpus);
    let start = if rng.below(2) == 0 { 0 } else { rng.below(source.len()) };
    let mut done = Vec::new();
    let mut succeeded = 0;
    for original in source.iter().skip(start).take(60) {
        let mut sql = original.clone();
        // bez tabel i wierszy reszta serii niczego by nie sprawdziła
        let setup = ["CREATE", "INSERT", "ALTER"].iter().any(|w| sql.starts_with(w)) && rng.below(4) > 0;
        for _ in 0..if setup { 0 } else { [0, 1, 1, 1, 2, 4][rng.below(6)] } {
            let list = rng.pick(corpus);
            let other: &String = rng.pick(list);
            sql = mutate(&sql, other, &mut rng);
        }
        if sql.len() > 100_000 {
            continue;
        }
        if let Some(log) = log {
            let mut f = log.lock().unwrap();
            writeln!(f, "{seed}\t{sql:?}").and_then(|()| f.flush()).unwrap();
        }
        let begin = Instant::now();
        let r = caught(|| {
            let r = Arc::new(Interrupt::default()).run(Some(LIMIT), || execute(&session, &sql));
            if let Err(e) = &r {
                check_error(&sql, e);
            }
            r.is_ok()
        });
        let took = begin.elapsed();
        done.push(sql);
        succeeded += usize::from(r == Some(true));
        if r.is_none() {
            return Err(format!("{}\n  seed {seed}, statement: {:?}", PANIC.take(), done.last().unwrap()));
        }
        if took > PATIENCE {
            return Err(format!("not interrupted for {took:?}\n  seed {seed}, statement: {:?}", done.last().unwrap()));
        }
    }
    match caught(|| db.check_integrity()) {
        Some(Ok(_)) => Ok((done.len(), succeeded)),
        Some(Err(_)) if done.iter().any(|s| lies(s)) => Ok((done.len(), succeeded)),
        Some(Err(e)) => Err(format!("damaged database: {e}\n  seed {seed}, statements: {done:#?}")),
        None => Err(format!("{}\n  seed {seed}, in check_integrity after {done:#?}", PANIC.take())),
    }
}

fn env(name: &str) -> Option<u64> {
    std::env::var(name).ok().map(|v| v.parse().expect("a number"))
}

#[test]
fn broken_statements_give_errors_not_panics() {
    let corpus = corpus();
    let rounds = env("JADEITE_FUZZ_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 300 } else { 3000 });
    let first = env("JADEITE_FUZZ_SEED").unwrap_or(0);
    let log = std::env::var_os("JADEITE_FUZZ_LOG").map(|p| Mutex::new(std::fs::File::create(p).unwrap()));
    std::panic::set_hook(Box::new(|info| {
        if CAUGHT.get() {
            PANIC.set(info.to_string());
        } else {
            eprintln!("{info}");
        }
    }));
    let (next, total, good) = (AtomicU64::new(first), AtomicU64::new(0), AtomicU64::new(0));
    let failures = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().div_ceil(2));
    std::thread::scope(|s| {
        for _ in 0..threads {
            // stos jak zwykły wątek aplikacji w Javie (w debug ramki są kilka razy większe)
            let stack = if cfg!(debug_assertions) { 16 << 20 } else { 1 << 20 };
            let worker = || loop {
                let seed = next.fetch_add(1, Ordering::Relaxed);
                if seed >= first + rounds {
                    return;
                }
                match series(&corpus, seed, log.as_ref()) {
                    Ok((n, ok)) => {
                        total.fetch_add(n as u64, Ordering::Relaxed);
                        good.fetch_add(ok as u64, Ordering::Relaxed);
                    }
                    Err(e) => failures.lock().unwrap().push(e),
                }
            };
            std::thread::Builder::new().stack_size(stack).spawn_scoped(s, worker).unwrap();
        }
    });
    drop(std::panic::take_hook());
    let failures = failures.into_inner().unwrap();
    let (total, good) = (total.into_inner(), good.into_inner());
    eprintln!("{total} statements, {good} successful");
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n\n"));
    assert!(good * 5 > total, "too few statements get past the parser: {good} of {total}");
}
