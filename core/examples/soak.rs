//! Długa próba pod obciążeniem (30e): kilka wątków zapisuje, czyta i sprząta, a proces jest zabijany w losowych chwilach.
//!
//! `cargo run --release --example soak -- <katalog> <minuty> [ziarno] [encrypted] [concurrent] [archive] [small] [steady]`
//!
//! Proces nadrzędny uruchamia ten sam program jako robotnika, po losowym czasie zabija go, otwiera bazę i sprawdza:
//! - pełną spójność pliku i indeksów,
//! - że jest każda transakcja, o której robotnik zdążył powiedzieć „zatwierdzona”,
//! - że żadna nie jest widoczna w połowie (stan konta = suma przelewów),
//! - przy `archive`: że kopia i archiwum WAL odtwarzają ten sam stan.
//!
//! `steady` = robotnik działa po kilka minut, żeby było widać, czy rośnie pamięć albo plik. Zabicie procesu nie gubi tego, co system
//! ma w swoim buforze, więc utratę zasilania sprawdzają tylko testy na symulowanym dysku (`crash_tests.rs`).
//! Pisze bardzo dużo: przy wielogodzinnych przebiegach podaj katalog na dysku w pamięci RAM.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use jadeite::{Db, Error, Options, RestoreOptions, Session, SyncMode, Value, restore};

const ACCOUNTS: u64 = 200;
const WRITERS: u64 = 4;
const TOTAL: i64 = ACCOUNTS as i64 * 1000;
const WORDS: [&str; 12] = ["alfa", "beta", "gamma", "delta", "kot", "pies", "dom", "las", "rzeka", "most", "okno", "stół"];

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

struct Setup {
    dir: PathBuf,
    flags: Vec<String>,
}

impl Setup {
    fn has(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn open(&self, path: &Path, sync: SyncMode, archive: bool) -> Result<Db, Error> {
        let mut o = Options::new().sync(sync).concurrent_writes(self.has("concurrent"));
        if self.has("encrypted") {
            o = o.password("soak");
        }
        if self.has("small") {
            o = o.cache_pages(256);
        }
        if archive {
            o = o.wal_archive(self.file("archive"));
        }
        Db::open_with(path, o)
    }
}

fn int(db: &Db, sql: &str) -> i64 {
    db.query(sql, &[]).and_then(|mut r| r.next().unwrap()).unwrap_or_else(|e| panic!("{sql}: {e}"))[0].as_i64().unwrap()
}

/// Błędy, które przy kilku piszących są zwykłą odpowiedzią bazy.
fn expected(e: &Error) -> bool {
    matches!(e, Error::Busy) || ["40P01", "55P03", "55006"].contains(&e.sqlstate())
}

fn create(db: &Db) {
    for sql in [
        "CREATE TABLE accounts (id int PRIMARY KEY, balance bigint NOT NULL, folded bigint NOT NULL)",
        "CREATE TABLE ledger (w int, n bigint, src int NOT NULL REFERENCES accounts, dst int NOT NULL REFERENCES accounts, amount bigint NOT NULL, PRIMARY KEY (w, n))",
        "CREATE INDEX ledger_src ON ledger (src)",
        "CREATE INDEX ledger_dst ON ledger (dst) INCLUDE (amount)",
        "CREATE TABLE progress (w int PRIMARY KEY, n bigint NOT NULL)",
        "CREATE TABLE docs (id int PRIMARY KEY, body text NOT NULL, code text UNIQUE, tags text[], v vector(8), data bytea, size int)",
        "CREATE INDEX docs_words ON docs USING gin (to_tsvector('simple', body))",
        "CREATE INDEX docs_tags ON docs USING gin (tags)",
        "CREATE INDEX docs_v ON docs USING hnsw (v vector_l2_ops) WITH (m = 6, ef_construction = 24)",
        "CREATE TABLE scratch (id int PRIMARY KEY, t text)",
    ] {
        db.execute(sql, &[]).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db.execute("INSERT INTO accounts SELECT g, 1000, 1000 FROM generate_series(0, $1) g", &[Value::BigInt(ACCOUNTS as i64 - 1)]).unwrap();
    db.execute("INSERT INTO progress SELECT g, 0 FROM generate_series(0, $1) g", &[Value::BigInt(WRITERS as i64 - 1)]).unwrap();
}

/// Przelew z wpisem do dziennika i numerem ostatniej operacji wątku, wszystko w jednej transakcji.
fn transfer(s: &Session<'_>, concurrent: bool, w: u64, n: i64, rng: &mut Rng) -> Result<bool, Error> {
    let mut tx = if concurrent { s.begin_concurrent()? } else { s.begin()? };
    let (src, dst, amount) = (rng.below(ACCOUNTS) as i32, rng.below(ACCOUNTS) as i32, rng.below(50) as i64);
    let (w, src, dst, amount) = (Value::Integer(w as i32), Value::Integer(src), Value::Integer(dst), Value::BigInt(amount));
    tx.execute("UPDATE accounts SET balance = balance - $2 WHERE id = $1", &[src.clone(), amount.clone()])?;
    if rng.below(8) == 0 {
        tx.savepoint("s")?;
        tx.execute("UPDATE accounts SET balance = balance + 1000000 WHERE id = $1", std::slice::from_ref(&dst))?;
        tx.rollback_to("s")?;
    }
    if rng.below(20) == 0 {
        std::thread::sleep(Duration::from_millis(rng.below(4)));
    }
    tx.execute("UPDATE accounts SET balance = balance + $2 WHERE id = $1", &[dst.clone(), amount.clone()])?;
    tx.execute("INSERT INTO ledger VALUES ($1, $2, $3, $4, $5)", &[w.clone(), Value::BigInt(n), src, dst, amount])?;
    tx.execute("UPDATE progress SET n = $2 WHERE w = $1", &[w, Value::BigInt(n)])?;
    if rng.below(25) == 0 {
        tx.rollback();
        return Ok(false);
    }
    tx.commit()?;
    Ok(true)
}

fn document(s: &Session<'_>, rng: &mut Rng) -> Result<(), Error> {
    let id = Value::Integer(rng.below(1500) as i32);
    if rng.below(3) == 0 {
        return s.execute("DELETE FROM docs WHERE id = $1", &[id]).map(drop);
    }
    let body: Vec<&str> = (0..5 + rng.below(20)).map(|_| WORDS[rng.below(12) as usize]).collect();
    let size = match rng.below(40) {
        0 => rng.below(400_000),
        1..=6 => rng.below(9000),
        _ => rng.below(200),
    } as usize;
    let (a, b) = (rng.below(256) as u8, rng.below(256) as u8);
    let data = (0..size).map(|i| (i as u8).wrapping_mul(a) ^ b).collect();
    let v = format!("[{}]", (0..8).map(|_| rng.below(100).to_string()).collect::<Vec<_>>().join(","));
    s.execute(
        "INSERT INTO docs VALUES ($1, $2, 'c' || $1, string_to_array($2, ' '), $3::vector, $4, $5)
         ON CONFLICT (id) DO UPDATE SET body = excluded.body, tags = excluded.tags, v = excluded.v, data = excluded.data, size = excluded.size",
        &[id, Value::Text(body.join(" ")), Value::Text(v), Value::Bytea(data), Value::Integer(size as i32)],
    )
    .map(drop)
}

/// Przenosi stare wpisy dziennika do kont, żeby baza nie rosła bez końca.
fn fold(s: &Session<'_>) -> Result<(), Error> {
    let mut tx = s.begin()?;
    tx.execute(
        "WITH old AS (DELETE FROM ledger l USING progress p WHERE l.w = p.w AND l.n <= p.n - 1500 RETURNING l.src, l.dst, l.amount),
              moves AS (SELECT src AS id, -amount AS a FROM old UNION ALL SELECT dst, amount FROM old)
         UPDATE accounts c SET folded = c.folded + m.a FROM (SELECT id, sum(a)::bigint AS a FROM moves GROUP BY id) m WHERE m.id = c.id",
        &[],
    )?;
    tx.commit()
}

fn upkeep(db: &Db, s: &Session<'_>, setup: &Setup, rng: &mut Rng) -> Result<(), Error> {
    let run = |sql: &str| s.execute(sql, &[]).map(drop);
    match rng.below(12) {
        0 => run("VACUUM"),
        1 => db.checkpoint(),
        2 => run("REINDEX TABLE docs"),
        3 => run("DROP INDEX IF EXISTS docs_size").and_then(|()| run("CREATE INDEX CONCURRENTLY docs_size ON docs (size, id DESC)")),
        4 => run("DROP INDEX CONCURRENTLY IF EXISTS docs_size"),
        5 => run("TRUNCATE scratch").and_then(|()| run("INSERT INTO scratch SELECT g, repeat('x', 100) FROM generate_series(1, 5000) g")),
        // dwie osobne transakcje: zabity między nimi zostawia kolumnę
        6 => run("ALTER TABLE scratch ADD COLUMN IF NOT EXISTS extra int DEFAULT 7").and_then(|()| run("ALTER TABLE scratch DROP COLUMN extra")),
        7 if !setup.has("archive") => {
            let path = setup.file("copy.jdt");
            let _ = std::fs::remove_file(&path);
            db.backup_to(&path)
        }
        _ => fold(s),
    }
}

/// Odczyty na jednym obrazie bazy: pieniędzy jest zawsze tyle samo, a zapytania przelewane na dysk dają dobrą kolejność.
fn look(db: &Db, s: &Session<'_>, rng: &mut Rng) -> Result<(), Error> {
    match rng.below(4) {
        0 => {
            let r = db.read();
            let one = |sql: &str| r.query(sql, &[]).and_then(|mut rows| rows.next().unwrap()).map(|row| row[0].as_i64().unwrap());
            assert_eq!(one("SELECT sum(balance)::bigint FROM accounts")?, TOTAL, "suma kont");
            assert_eq!(one(WRONG)?, 0, "konta niezgodne z dziennikiem");
        }
        1 => {
            let mut last = (i32::MIN, i64::MIN);
            for row in s.query("SELECT l.w, l.n, r.amount FROM ledger l JOIN (SELECT w, n, amount FROM ledger) r ON r.w = l.w AND r.n = l.n ORDER BY l.w, l.n", &[])? {
                let row = row?;
                let (Value::Integer(w), Some(n)) = (&row[0], row[1].as_i64()) else { panic!("typy") };
                assert!((*w, n) > last, "zła kolejność złączenia: {last:?} przed {w}, {n}");
                last = (*w, n);
            }
        }
        2 => {
            let word = WORDS[rng.below(12) as usize];
            for row in s.query("SELECT body, tags @> ARRAY[$1] FROM docs WHERE to_tsvector('simple', body) @@ to_tsquery('simple', $1)", &[word.into()])? {
                let row = row?;
                assert!(row[0].to_string().contains(word) && row[1] == Value::Boolean(true), "{word}: {}", row[0]);
            }
        }
        _ => {
            let v = format!("[{}]", (0..8).map(|_| rng.below(100).to_string()).collect::<Vec<_>>().join(","));
            s.query("SELECT id FROM docs ORDER BY v <-> $1::vector LIMIT 10", &[Value::Text(v)])?.try_for_each(|r| r.map(drop))?;
        }
    }
    Ok(())
}

const WRONG: &str = "SELECT count(*) FROM accounts c WHERE balance <> folded
    - coalesce((SELECT sum(amount) FROM ledger WHERE src = c.id), 0) + coalesce((SELECT sum(amount) FROM ledger WHERE dst = c.id), 0)";

fn worker(setup: &Setup, seed: u64) {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        hook(p);
        std::process::exit(3);
    }));
    let sync = if seed.is_multiple_of(3) { SyncMode::Normal } else { SyncMode::Full };
    let db = setup.open(&setup.file("soak.jdt"), sync, setup.has("archive")).unwrap_or_else(|e| panic!("otwarcie: {e}"));
    let out = Mutex::new(std::io::stdout());
    let done = AtomicU64::new(0);
    std::thread::scope(|scope| {
        for w in 0..WRITERS {
            let (db, out, done) = (&db, &out, &done);
            let mut rng = Rng((seed ^ (w + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15)) | 1);
            scope.spawn(move || {
                let s = db.session();
                let mut n = int(db, &format!("SELECT n FROM progress WHERE w = {w}")) + 1;
                loop {
                    let result = match rng.below(4) {
                        0 => document(&s, &mut rng),
                        _ => transfer(&s, setup.has("concurrent"), w, n, &mut rng).map(|committed| {
                            if committed {
                                let mut out = out.lock().unwrap();
                                writeln!(out, "{w} {n}").and_then(|()| out.flush()).unwrap();
                                n += 1;
                                done.fetch_add(1, Ordering::Relaxed);
                            }
                        }),
                    };
                    result.or_else(|e| if expected(&e) { Ok(()) } else { Err(e) }).unwrap_or_else(|e| panic!("zapis: {e}"));
                    if rng.below(4) == 0 {
                        std::thread::sleep(Duration::from_millis(rng.below(6)));
                    }
                }
            });
        }
        for r in 0..3u64 {
            let db = &db;
            let mut rng = Rng((seed ^ (r + 100).wrapping_mul(0x9E37_79B9_7F4A_7C15)) | 1);
            scope.spawn(move || {
                let s = db.session();
                s.execute("SET work_mem = '64kB'", &[]).unwrap();
                loop {
                    match r {
                        0 => upkeep(db, &s, setup, &mut rng),
                        _ => look(db, &s, &mut rng),
                    }
                    .or_else(|e| if expected(&e) { Ok(()) } else { Err(e) })
                    .unwrap_or_else(|e| panic!("wątek {r}: {e}"));
                    std::thread::sleep(Duration::from_millis(if r == 0 { rng.below(700) } else { rng.below(60) }));
                }
            });
        }
    });
}

fn verify(db: &Db, acked: &[i64]) {
    db.check_integrity().unwrap_or_else(|e| panic!("spójność: {e}"));
    assert_eq!(int(db, "SELECT sum(balance)::bigint FROM accounts"), TOTAL, "suma kont");
    assert_eq!(int(db, WRONG), 0, "konta niezgodne z dziennikiem");
    for (w, &n) in acked.iter().enumerate() {
        let stored = int(db, &format!("SELECT n FROM progress WHERE w = {w}"));
        assert!(stored >= n, "zgubiona zatwierdzona transakcja: wątek {w}, potwierdzona {n}, w bazie {stored}");
        assert!(stored <= n + 1, "wątek {w}: w bazie {stored}, a potwierdzona {n}");
        let gaps = format!("SELECT count(*) - (max(n) - min(n) + 1) FROM ledger WHERE w = {w}");
        assert!(stored == 0 || int(db, &gaps) == 0, "dziura w dzienniku wątku {w}");
        assert!(stored == 0 || int(db, &format!("SELECT max(n) FROM ledger WHERE w = {w}")) == stored, "dziennik wątku {w} bez ostatniego wpisu");
    }
    assert_eq!(int(db, "SELECT count(*) FROM docs WHERE length(data) <> size OR code <> 'c' || id"), 0, "dokumenty");
}

/// Kopia i archiwum WAL dają tę samą bazę; potem nowa kopia i czyste archiwum.
fn check_archive(setup: &Setup, db: &Db, acked: &[i64]) {
    let (backup, archive, restored) = (setup.file("backup.jdt"), setup.file("archive"), setup.file("restored.jdt"));
    db.checkpoint().unwrap();
    if backup.exists() {
        for file in [restored.clone(), setup.file("restored.jdt-wal")] {
            let _ = std::fs::remove_file(file);
        }
        let mut o = RestoreOptions::new(&backup, &archive);
        if setup.has("encrypted") {
            o = o.password("soak");
        }
        let r = restore(&restored, o).unwrap_or_else(|e| panic!("odtwarzanie: {e}"));
        assert_eq!(r.commit, db.last_commit(), "odtworzona do innej transakcji");
        let copy = setup.open(&restored, SyncMode::Normal, false).unwrap();
        verify(&copy, acked);
        drop(copy);
        std::fs::remove_file(&backup).unwrap();
    }
    db.backup_to(&backup).unwrap();
    jadeite::prune_archive(&archive, &backup, setup.has("encrypted").then(|| "soak".into())).unwrap();
}

fn memory_mb(pid: u32) -> u64 {
    let out = Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).output();
    out.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok()).unwrap_or(0) / 1024
}

fn file_mb(p: &Path) -> u64 {
    std::fs::metadata(p).map_or(0, |m| m.len() >> 20)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("soak <katalog> <minuty> [ziarno] [encrypted] [concurrent] [archive] [small] [steady]");
        std::process::exit(2);
    }
    let seed: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
    let setup = Setup { dir: PathBuf::from(&args[0]), flags: args[2..].to_vec() };
    if args[1] == "worker" {
        return worker(&setup, seed);
    }
    let end = Instant::now() + Duration::from_secs(60 * args[1].parse::<u64>().expect("minuty"));
    std::fs::create_dir_all(setup.file("archive")).unwrap();
    let path = setup.file("soak.jdt");
    assert!(!path.exists(), "{} już istnieje", path.display());
    create(&setup.open(&path, SyncMode::Full, setup.has("archive")).unwrap());

    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut acked = vec![0i64; WRITERS as usize];
    let (mut round, mut commits) = (0u64, 0u64);
    while Instant::now() < end {
        round += 1;
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg(&setup.dir)
            .arg("worker")
            .arg((seed * 1_000_000 + round).to_string())
            .args(&setup.flags)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pipe = BufReader::new(child.stdout.take().unwrap());
        let start = acked.clone();
        let reader = std::thread::spawn(move || {
            let mut last = start;
            let mut count = 0;
            for line in pipe.lines() {
                // ostatnia linia może być ucięta w połowie; wtedy nie mówi niczego pewnego
                let Ok(line) = line else { break };
                if let Some((w, n)) = line.split_once(' ')
                    && let (Ok(w), Ok(n)) = (w.parse::<usize>(), n.parse::<i64>())
                    && n == last[w] + 1
                {
                    last[w] = n;
                    count += 1;
                }
            }
            (last, count)
        });
        // z archiwum krócej, bo między porządkami zbiera się w nim każda zapisana strona
        let life = Duration::from_millis(match (setup.has("steady"), setup.has("archive")) {
            (true, _) => 240_000 + rng.below(120_000),
            (_, true) => 20 + rng.below(3000),
            _ => 20 + rng.below(6000),
        });
        let born = Instant::now();
        let (mut peak, mut early) = (Vec::new(), None);
        while born.elapsed() < life {
            std::thread::sleep(Duration::from_millis(5).min(life));
            if let Some(status) = child.try_wait().unwrap() {
                early = Some(status);
                break;
            }
            if born.elapsed().as_secs() / 30 >= peak.len() as u64 && setup.has("steady") {
                peak.push(memory_mb(child.id()));
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        let (last, count) = reader.join().unwrap();
        // stan zaraz po zabiciu, na wypadek gdyby sprawdzenie coś znalazło
        for ext in ["", "-wal"] {
            let _ = std::fs::copy(setup.file(&format!("soak.jdt{ext}")), setup.file(&format!("killed.jdt{ext}")));
        }
        if let Some(status) = early {
            println!("runda {round}: robotnik skończył sam: {status}");
            std::process::exit(1);
        }
        let result = std::panic::catch_unwind(|| {
            let db = setup.open(&path, SyncMode::Full, setup.has("archive")).unwrap_or_else(|e| panic!("otwarcie po zabiciu: {e}"));
            verify(&db, &last);
            if setup.has("archive") && round.is_multiple_of(2) {
                check_archive(&setup, &db, &last);
            }
            (0..WRITERS).map(|w| int(&db, &format!("SELECT n FROM progress WHERE w = {w}"))).collect::<Vec<_>>()
        });
        let Ok(stored) = result else {
            println!("runda {round}: BŁĄD; pliki sprzed sprawdzenia: {}", setup.file("killed.jdt").display());
            std::process::exit(1);
        };
        acked = stored;
        commits += count;
        if round.is_multiple_of(50) || setup.has("steady") {
            println!("runda {round}: {commits} przelewów, plik {} MiB, pamięć robotnika {peak:?} MiB", file_mb(&path));
        }
    }
    println!("koniec: {round} rund, {commits} przelewów, bez błędów, plik {} MiB", file_mb(&path));
}
