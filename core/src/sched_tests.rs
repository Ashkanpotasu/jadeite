//! Testy deterministyczne: kilka wątków pod planistą (`sync::sched`), udawany zegar i symulowany dysk, który w losowej chwili pada.
//!
//! Jedno ziarno = jeden dokładnie powtarzalny przebieg. Gdy test padnie, wypisuje ziarno; `JADEITE_SCHED_SEED=<ziarno>` uruchamia
//! tylko ten przebieg, a `JADEITE_SCHED_ROUNDS=<n>` – więcej przebiegów niż zwykle.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::storage::sim::SimDisk;
use crate::sync::sched;
use crate::sql::SessionHandle;
use crate::{Db, Error, Options, SyncMode, Value};

type Model = BTreeMap<Vec<u8>, Vec<u8>>;
type Task<'a> = Box<dyn FnOnce() + Send + 'a>;

struct Rng(u64);
impl Rng {
    fn new(seed: u64, stream: u64) -> Rng {
        Rng((seed ^ stream.wrapping_mul(0xD6E8_FEB8_6659_FD93)).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 16) % n
    }
}

fn env(name: &str) -> Option<u64> {
    std::env::var(name).ok().map(|v| v.parse().expect("a number"))
}

/// Uruchamia `test` dla kolejnych ziaren, a przy błędzie mówi, które je powtórzy.
fn seeds(rounds: u64, test: impl Fn(u64) + Sync) {
    if let Some(seed) = env("JADEITE_SCHED_SEED") {
        return test(seed);
    }
    let rounds = env("JADEITE_SCHED_ROUNDS").unwrap_or(if cfg!(debug_assertions) { rounds / 10 } else { rounds });
    let next = AtomicU64::new(0);
    // przebiegi są niezależne, a w każdym działa naraz jeden wątek
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(2, |n| n.get().div_ceil(2)) {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, SeqCst);
                    if seed >= rounds {
                        return;
                    }
                    if let Err(e) = catch_unwind(AssertUnwindSafe(|| test(seed))) {
                        next.store(rounds, SeqCst);
                        eprintln!("failed; run again with JADEITE_SCHED_SEED={seed}");
                        resume_unwind(e);
                    }
                }
            });
        }
    });
}

fn open(disk: &SimDisk, sync: SyncMode, cache_pages: usize) -> crate::Result<Db> {
    open_with(disk, sync, cache_pages, false)
}

fn open_with(disk: &SimDisk, sync: SyncMode, cache_pages: usize, concurrent_writes: bool) -> crate::Result<Db> {
    Db::open_storage(disk.file(0), disk.file(1), Options { cache_pages, sync, concurrent_writes, ..Options::default() })
}

// ---------------------------------------------------------------- klucz–wartość: snapshoty i trwałość

/// Co wolno zobaczyć: `states[n]` to treść bazy po `n`-tym commicie (numer leży też w bazie pod kluczem `n`).
#[derive(Default)]
struct World {
    states: Mutex<Vec<Model>>,
    /// Najwyższy commit, który już wrócił do wołającego.
    acked: AtomicU64,
    /// Najwyższy commit, który ktoś zobaczył w snapshocie.
    seen: AtomicU64,
}

const VERSION: &[u8] = b"n";

fn version(m: &Model) -> u64 {
    m.get(VERSION).map_or(0, |v| u64::from_le_bytes(v[..].try_into().unwrap()))
}

impl World {
    /// Treść bazy jest dokładnie stanem po którymś commicie; zwraca jego numer.
    fn check(&self, content: &Model, who: &str) -> u64 {
        let n = version(content);
        let states = self.states.lock().unwrap();
        assert!(states.get(n as usize) == Some(content), "{who}: not the state after commit {n}");
        n
    }
}

fn collect(iter: crate::Iter<'_>) -> crate::Result<Model> {
    iter.collect()
}

/// Po awarii błędy są w porządku; bez niej żadna operacja nie ma prawa się nie udać.
fn stop(disk: &SimDisk, e: Error) {
    assert!(disk.is_down(), "unexpected error: {e}");
}

fn writer(db: &Db, w: &World, rng: &mut Rng) -> crate::Result<()> {
    for _ in 0..6 {
        let known = w.acked.load(SeqCst).max(w.seen.load(SeqCst));
        let mut tx = db.begin()?;
        let mut m = collect(tx.iter())?;
        let n = w.check(&m, "writer");
        assert!(n >= known, "writer starts from commit {n}, but {known} was already known");
        let mut change = |tx: &mut crate::Transaction<'_>, m: &mut Model| -> crate::Result<()> {
            for _ in 0..1 + rng.below(12) {
                let key = format!("k{:02}", rng.below(30)).into_bytes();
                if rng.below(4) == 0 {
                    assert_eq!(tx.delete(&key)?, m.remove(&key).is_some());
                } else {
                    let len = [20, 300, 3_000, 12_000][rng.below(4) as usize];
                    let value: Vec<u8> = (0..len).map(|i| (i * 7 + n + rng.below(3)) as u8).collect();
                    tx.put(&key, &value)?;
                    m.insert(key, value);
                }
            }
            Ok(())
        };
        change(&mut tx, &mut m)?;
        if n.is_multiple_of(3) {
            tx.savepoint("s")?;
            change(&mut tx, &mut m.clone())?;
            tx.rollback_to("s")?;
        }
        if n % 5 == 4 && w.acked.load(SeqCst).is_multiple_of(2) {
            tx.rollback();
            continue;
        }
        tx.put(VERSION, &(n + 1).to_le_bytes())?;
        m.insert(VERSION.to_vec(), (n + 1).to_le_bytes().to_vec());
        {
            let mut states = w.states.lock().unwrap();
            states.truncate(n as usize + 1);
            states.push(m);
        }
        tx.commit()?;
        w.acked.fetch_max(n + 1, SeqCst);
        let own = db.get(VERSION)?.map_or(0, |v| u64::from_le_bytes(v[..].try_into().unwrap()));
        assert!(own > n, "own commit {} is not visible yet: {own}", n + 1);
    }
    Ok(())
}

fn reader(db: &Db, w: &World, rng: &mut Rng) -> crate::Result<()> {
    for _ in 0..8 {
        let confirmed = w.acked.load(SeqCst);
        let known = confirmed.max(w.seen.load(SeqCst));
        let r = db.read();
        let first = collect(r.iter())?;
        let n = w.check(&first, "reader");
        assert!(n >= known, "new snapshot shows commit {n}, but {known} was already known (confirmed: {confirmed})");
        w.seen.fetch_max(n, SeqCst);
        for _ in 0..rng.below(4) {
            sched::yield_point();
            assert!(collect(r.iter())? == first, "a snapshot has changed");
        }
        r.check_integrity()?;
    }
    Ok(())
}

fn key_value_round(seed: u64, sync: SyncMode) -> u64 {
    let mut rng = Rng::new(seed, 1);
    let disk = SimDisk::new(2);
    let w = World::default();
    w.states.lock().unwrap().push(Model::new());
    let cache = [4, 16, 200][rng.below(3) as usize];
    let db = open(&disk, sync, cache).unwrap();
    if rng.below(4) == 0 {
        // więcej stron niż mieści cache, więc odczyty idą też z WAL-a i pliku
        let mut tx = db.begin().unwrap();
        let mut m = Model::from([(VERSION.to_vec(), 1u64.to_le_bytes().to_vec())]);
        m.extend((0..400).map(|i| (format!("k{i:02}").into_bytes(), vec![i as u8; 700])));
        m.iter().for_each(|(k, v)| tx.put(k, v).unwrap());
        tx.commit().unwrap();
        db.checkpoint().unwrap();
        w.states.lock().unwrap().push(m);
        w.acked.store(1, SeqCst);
    }
    match rng.below(4) {
        0 => {}
        1 => disk.crash_after(1 + rng.below(250)),
        _ => disk.crash_at_sync(1 + rng.below(12)),
    }
    let (d, disk_ref, w_ref) = (&db, &disk, &w);
    let mut tasks: Vec<Task> = Vec::new();
    for i in 0..2 + rng.below(2) {
        tasks.push(Box::new(move || writer(d, w_ref, &mut Rng::new(seed, 10 + i)).unwrap_or_else(|e| stop(disk_ref, e))));
    }
    for i in 0..1 + rng.below(2) {
        tasks.push(Box::new(move || reader(d, w_ref, &mut Rng::new(seed, 20 + i)).unwrap_or_else(|e| stop(disk_ref, e))));
    }
    // częste krótkie odczyty: ktoś mógłby zobaczyć commit, który potem przepadnie
    tasks.push(Box::new(move || {
        for _ in 0..40 {
            match d.get(VERSION) {
                Ok(v) => w_ref.seen.fetch_max(v.map_or(0, |v| u64::from_le_bytes(v[..].try_into().unwrap())), SeqCst),
                Err(e) => return stop(disk_ref, e),
            };
        }
    }));
    tasks.push(Box::new(move || {
        for _ in 0..3 {
            if let Err(e) = d.checkpoint().and_then(|()| d.check_integrity().map(drop)) {
                return stop(disk_ref, e);
            }
        }
    }));
    let trace = sched::run(seed, tasks);
    drop(db); // checkpoint przy zamykaniu też może trafić na awarię
    let down = disk.is_down();
    disk.cancel_crash();
    if down {
        disk.crash(seed | 1);
    }
    let db = open(&disk, sync, 16).unwrap();
    db.check_integrity().unwrap();
    let n = w.check(&collect(db.iter()).unwrap(), "after reopening");
    if sync == SyncMode::Full || !down {
        let known = w.acked.load(SeqCst).max(w.seen.load(SeqCst));
        assert!(n >= known, "commit {known} was visible or confirmed, but only {n} survived");
    }
    trace
}

#[test]
fn snapshots_and_durability_full_sync() {
    seeds(1500, |seed| {
        key_value_round(seed, SyncMode::Full);
    });
}

#[test]
fn snapshots_and_durability_normal_sync() {
    seeds(1500, |seed| {
        key_value_round(seed, SyncMode::Normal);
    });
}

/// Bez tego ziarno niczego by nie powtórzyło.
#[test]
fn the_same_seed_gives_the_same_run() {
    for seed in 0..6 {
        assert_eq!(key_value_round(seed, SyncMode::Full), key_value_round(seed, SyncMode::Full), "seed {seed}");
    }
    assert_ne!(key_value_round(1, SyncMode::Full), key_value_round(2, SyncMode::Full));
}

// ---------------------------------------------------------------- SQL: blokady wierszy, schemat i awarie

const ACCOUNTS: i64 = 4;
const START: i64 = 100;

/// Połączenie JDBC w READ COMMITTED: blokady wierszy w bloku sesji, zapis w transakcji rdzenia.
struct Conn<'a> {
    db: &'a Db,
    handle: SessionHandle,
}

impl Conn<'_> {
    /// Blokuje wiersz konta i oddaje jego stan.
    fn lock(&self, id: i64) -> crate::Result<i64> {
        let s = self.db.attach(&self.handle);
        s.open_block();
        let mut rows = s.lock_rows("SELECT balance FROM account WHERE id = $1 FOR UPDATE", &[Value::BigInt(id)])?.expect("a row lock is enough");
        let row = rows.next().expect("the account exists")?;
        Ok(row[0].as_i64().expect("a number"))
    }

    fn end(&self) {
        self.db.attach(&self.handle).close_block(true);
    }

    /// Przelew liczony w aplikacji z zablokowanych wierszy; zgubiona zmiana zepsułaby zgodność stanów z dziennikiem.
    fn transfer(&self, from: i64, to: i64, amount: i64, confirmed: &AtomicU64) -> crate::Result<()> {
        let (a, b) = (self.lock(from)?, self.lock(to)?);
        let s = self.db.attach(&self.handle);
        let mut tx = s.begin_concurrent()?;
        for (id, balance) in [(from, a - amount), (to, b + amount)] {
            assert_eq!(tx.execute("UPDATE account SET balance = $1 WHERE id = $2", &[Value::BigInt(balance), Value::BigInt(id)])?, 1);
        }
        log(&mut tx, from, to, amount)?;
        tx.commit()?;
        confirmed.fetch_add(1, SeqCst);
        Ok(())
    }
}

fn log(tx: &mut crate::Transaction<'_>, from: i64, to: i64, amount: i64) -> crate::Result<()> {
    tx.execute("INSERT INTO log (source, target, amount) VALUES ($1, $2, $3)", &[from, to, amount].map(Value::BigInt)).map(drop)
}

/// Stany kont zgadzają się z dziennikiem przelewów, także czytanym przez indeks. Zwraca liczbę przelewów.
fn check_books(r: &crate::ReadTransaction<'_>) -> crate::Result<u64> {
    let numbers = |sql: &str| -> crate::Result<Vec<i64>> {
        r.query(sql, &[])?.map(|row| row.map(|row| row[0].as_i64().expect("a number"))).collect()
    };
    let balances = numbers("SELECT balance FROM account ORDER BY id")?;
    for (i, balance) in balances.iter().enumerate() {
        let id = i as i64 + 1;
        let sum = numbers(&format!(
            "SELECT (coalesce((SELECT sum(amount) FROM log WHERE target = {id}), 0) - coalesce((SELECT sum(amount) FROM log WHERE source = {id}), 0))::bigint"
        ))?;
        assert_eq!(*balance, START + sum[0], "account {id}");
    }
    assert_eq!(balances.len() as i64, ACCOUNTS);
    Ok(numbers("SELECT count(*) FROM log")?[0] as u64)
}

/// Kod błędu, który aplikacja ma prawo dostać bez awarii: zakleszczenie albo zbyt długie czekanie.
fn expected(e: &Error) -> bool {
    matches!(e.sqlstate(), "40P01" | "55P03")
}

fn bank_round(seed: u64, sync: SyncMode) -> [u64; 3] {
    let mut rng = Rng::new(seed, 2);
    let disk = SimDisk::new(2);
    // co drugi przebieg: kilku piszących naraz
    let db = open_with(&disk, sync, [16, 200][rng.below(2) as usize], rng.below(2) == 0).unwrap();
    db.execute("CREATE TABLE account (id BIGINT PRIMARY KEY, balance BIGINT NOT NULL)", &[]).unwrap();
    db.execute("CREATE TABLE log (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, source BIGINT REFERENCES account, target BIGINT REFERENCES account, amount BIGINT)", &[])
        .unwrap();
    db.execute("INSERT INTO account SELECT g, $1 FROM generate_series(1, $2) g", &[Value::BigInt(START), Value::BigInt(ACCOUNTS)]).unwrap();
    db.checkpoint().unwrap(); // start ma przetrwać awarię także w trybie Normal
    if rng.below(2) == 0 {
        disk.crash_after(1 + rng.below(300));
    }
    let (confirmed, failed) = (AtomicU64::new(0), AtomicU64::new(0));
    let (d, disk_ref, ok, bad) = (&db, &disk, &confirmed, &failed);
    let mut tasks: Vec<Task> = Vec::new();
    for i in 0..3 {
        tasks.push(Box::new(move || {
            let mut rng = Rng::new(seed, 30 + i);
            let c = Conn { db: d, handle: SessionHandle::default() };
            for _ in 0..5 {
                let from = 1 + rng.below(ACCOUNTS as u64) as i64;
                let to = 1 + (from + rng.below(ACCOUNTS as u64 - 1) as i64) % ACCOUNTS;
                let amount = 1 + rng.below(20) as i64;
                let r = if rng.below(4) == 0 {
                    // bez blokad: cała zmiana w jednej transakcji piszącej
                    plain_transfer(d, from, to, amount, ok)
                } else {
                    c.transfer(from, to, amount, ok)
                };
                c.end();
                if let Err(e) = r {
                    if !expected(&e) {
                        return stop(disk_ref, e);
                    }
                    bad.fetch_add(1, SeqCst);
                }
            }
        }));
    }
    tasks.push(Box::new(move || {
        let mut rng = Rng::new(seed, 40);
        for i in 0..6 {
            let sql = match rng.below(7) {
                0 => "CREATE INDEX IF NOT EXISTS log_target ON log (target) INCLUDE (amount)".to_string(),
                1 => "DROP INDEX IF EXISTS log_target".into(),
                2 => format!("ALTER TABLE account ADD COLUMN extra{i} INT DEFAULT 7"),
                3 => "ALTER TABLE log ALTER COLUMN source SET NOT NULL".into(),
                4 => "VACUUM".into(),
                5 => "REINDEX TABLE log".into(),
                _ => "CREATE OR REPLACE VIEW big AS SELECT * FROM log WHERE amount > 10".into(),
            };
            if let Err(e) = d.execute(&sql, &[]).map_err(|e| e.add_context(&sql))
                && !expected(&e)
            {
                return stop(disk_ref, e);
            }
        }
    }));
    tasks.push(Box::new(move || {
        for _ in 0..6 {
            let known = ok.load(SeqCst);
            let r = d.read();
            match check_books(&r) {
                Ok(n) => assert!(n >= known, "{n} transfers visible, {known} confirmed"),
                Err(e) => return stop(disk_ref, e),
            }
        }
        if let Err(e) = d.checkpoint() {
            stop(disk_ref, e);
        }
    }));
    let trace = sched::run(seed, tasks);
    drop(db);
    let down = disk.is_down();
    disk.cancel_crash();
    if down {
        disk.crash(seed | 1);
    }
    let db = open(&disk, sync, 200).unwrap();
    db.check_integrity().unwrap();
    let n = check_books(&db.read()).unwrap();
    let confirmed = confirmed.load(SeqCst);
    if sync == SyncMode::Full || !down {
        // po awarii mogło przetrwać też kilka commitów, które nie zdążyły się potwierdzić
        assert!(n >= confirmed && n <= confirmed + if down { 3 } else { 0 }, "{n} transfers survived, {confirmed} confirmed");
    }
    db.execute("INSERT INTO log (source, target, amount) VALUES (1, 2, 0)", &[]).unwrap(); // numer z sekwencji nie powtarza się po awarii
    [trace, n, failed.load(SeqCst)]
}

fn plain_transfer(db: &Db, from: i64, to: i64, amount: i64, confirmed: &AtomicU64) -> crate::Result<()> {
    let s = db.session();
    let mut tx = s.begin_concurrent()?;
    for (id, change) in [(from, -amount), (to, amount)] {
        tx.execute("UPDATE account SET balance = balance + $1 WHERE id = $2", &[Value::BigInt(change), Value::BigInt(id)])?;
    }
    log(&mut tx, from, to, amount)?;
    tx.commit()?;
    confirmed.fetch_add(1, SeqCst);
    Ok(())
}

#[test]
fn transfers_with_row_locks_and_schema_changes() {
    let totals = [const { AtomicU64::new(0) }; 2];
    seeds(1500, |seed| {
        let [_, done, failed] = bank_round(seed, if seed % 3 == 0 { SyncMode::Normal } else { SyncMode::Full });
        totals[0].fetch_add(done, SeqCst);
        totals[1].fetch_add(failed, SeqCst);
    });
    eprintln!("{} transfers, {} refused", totals[0].load(SeqCst), totals[1].load(SeqCst));
    for seed in 0..12 {
        assert_eq!(bank_round(seed, SyncMode::Full), bank_round(seed, SyncMode::Full), "seed {seed}");
    }
}

// ---------------------------------------------------------------- SQL: skompresowany GIN, CREATE INDEX CONCURRENTLY i awarie

const ARTICLES: i64 = 30;
const WORDS: &[&str] = &["alpha", "beta", "gamma", "delta"];
const TAGS: &[&str] = &["hot", "news", "tech", "rust"];

fn expected_gin(e: &Error) -> bool {
    matches!(e.sqlstate(), "40P01" | "55P03" | "40001" | "23505" | "42P07" | "42704" | "55000")
}

/// Sprawdza, czy na spójnym snapshocie oba indeksy GIN dają dokładnie ten sam zbiór wierszy co pełny skan tabeli.
fn check_gin_snapshot(r: &crate::ReadTransaction<'_>) -> crate::Result<(usize, usize)> {
    use std::collections::BTreeSet;
    let mut want_alpha = BTreeSet::new();
    let mut want_hot = BTreeSet::new();
    for row in r.query("SELECT id, body, tags FROM article ORDER BY id", &[])? {
        let row = row?;
        let id = row[0].as_i64().expect("id");
        let body = match &row[1] {
            Value::Text(s) => s.as_str(),
            _ => panic!("expected text body"),
        };
        if body.split_whitespace().any(|w| w == "alpha") {
            want_alpha.insert(id);
        }
        if let Value::Array(arr) = &row[2]
            && arr.elements().iter().any(|v| matches!(v, Value::Text(s) if s == "hot"))
        {
            want_hot.insert(id);
        }
    }
    let collect_ids = |sql: &str| -> crate::Result<BTreeSet<i64>> {
        r.query(sql, &[])?.map(|row| row.map(|row| row[0].as_i64().expect("id"))).collect()
    };
    let got_alpha = collect_ids("SELECT id FROM article WHERE to_tsvector('simple', body) @@ to_tsquery('simple', 'alpha') ORDER BY id")?;
    let got_hot = collect_ids("SELECT id FROM article WHERE tags @> ARRAY['hot'] ORDER BY id")?;
    assert_eq!(got_alpha, want_alpha, "GIN tsvector index diverges from table scan");
    assert_eq!(got_hot, want_hot, "GIN text[] index diverges from table scan");
    Ok((got_alpha.len(), got_hot.len()))
}

fn gin_round(seed: u64, sync: SyncMode) -> u64 {
    let mut rng = Rng::new(seed, 5);
    let disk = SimDisk::new(2);
    let concurrent_writes = rng.below(2) == 0;
    let cache = [16, 200][rng.below(2) as usize];
    let db = open_with(&disk, sync, cache, concurrent_writes).unwrap();
    db.execute("CREATE TABLE article (id BIGINT PRIMARY KEY, body TEXT NOT NULL, tags TEXT[])", &[]).unwrap();
    db.execute("CREATE INDEX article_v ON article USING gin (to_tsvector('simple', body))", &[]).unwrap();
    db.execute("CREATE INDEX article_tags ON article USING gin (tags)", &[]).unwrap();
    for id in 1..=ARTICLES {
        let w1 = WORDS[(id as usize) % WORDS.len()];
        let w2 = WORDS[(id as usize + 1) % WORDS.len()];
        let t1 = TAGS[(id as usize) % TAGS.len()];
        let t2 = TAGS[(id as usize + 2) % TAGS.len()];
        db.execute(
            "INSERT INTO article VALUES ($1, $2, ARRAY[$3, $4])",
            &[Value::BigInt(id), Value::Text(format!("{w1} {w2} item{id}")), Value::Text(t1.into()), Value::Text(t2.into())],
        )
        .unwrap();
    }
    db.checkpoint().unwrap();
    match rng.below(4) {
        0 | 1 => {}
        2 => disk.crash_after(1 + rng.below(280)),
        _ => disk.crash_at_sync(1 + rng.below(10)),
    }
    let (d, disk_ref) = (&db, &disk);
    let mut tasks: Vec<Task> = Vec::new();
    let writers = 2 + rng.below(2);
    for i in 0..writers {
        tasks.push(Box::new(move || {
            let mut rng = Rng::new(seed, 50 + i);
            let s = d.session();
            for _ in 0..6 {
                let id = 1 + rng.below((ARTICLES + 10) as u64) as i64;
                let w1 = WORDS[rng.below(WORDS.len() as u64) as usize];
                let w2 = WORDS[rng.below(WORDS.len() as u64) as usize];
                let t1 = TAGS[rng.below(TAGS.len() as u64) as usize];
                let r = (|| -> crate::Result<()> {
                    let mut tx = s.begin_concurrent()?;
                    match rng.below(3) {
                        0 => {
                            tx.execute(
                                "INSERT INTO article VALUES ($1, $2, ARRAY[$3]) ON CONFLICT (id) DO UPDATE SET body = EXCLUDED.body, tags = EXCLUDED.tags",
                                &[Value::BigInt(id), Value::Text(format!("{w1} {w2}")), Value::Text(t1.into())],
                            )?;
                        }
                        1 => {
                            tx.execute(
                                "UPDATE article SET body = $2, tags = ARRAY[$3] WHERE id = $1",
                                &[Value::BigInt(id), Value::Text(format!("{w1} {w2}")), Value::Text(t1.into())],
                            )?;
                        }
                        _ => {
                            tx.execute("DELETE FROM article WHERE id = $1", &[Value::BigInt(id)])?;
                        }
                    }
                    tx.commit()
                })();
                if let Err(e) = r
                    && !expected_gin(&e)
                {
                    return stop(disk_ref, e);
                }
            }
        }));
    }
    tasks.push(Box::new(move || {
        let mut rng = Rng::new(seed, 70);
        for _ in 0..6 {
            let sql = match rng.below(6) {
                0 => "VACUUM",
                1 => "REINDEX INDEX article_v",
                2 => "CREATE INDEX CONCURRENTLY IF NOT EXISTS article_body ON article (body)",
                3 => "DROP INDEX CONCURRENTLY IF EXISTS article_body",
                4 => "CREATE INDEX CONCURRENTLY IF NOT EXISTS article_gin2 ON article USING gin (tags)",
                _ => "DROP INDEX CONCURRENTLY IF EXISTS article_gin2",
            };
            if let Err(e) = d.execute(sql, &[]).map_err(|e| e.add_context(sql))
                && !expected_gin(&e)
            {
                return stop(disk_ref, e);
            }
        }
    }));
    tasks.push(Box::new(move || {
        for _ in 0..5 {
            let r = d.read();
            if let Err(e) = check_gin_snapshot(&r).and_then(|_| r.check_integrity().map(drop)) {
                return stop(disk_ref, e);
            }
        }
        if let Err(e) = d.checkpoint() {
            stop(disk_ref, e);
        }
    }));
    let trace = sched::run(seed, tasks);
    drop(db);
    let down = disk.is_down();
    disk.cancel_crash();
    if down {
        disk.crash(seed | 1);
    }
    let db = open(&disk, sync, 200).unwrap();
    db.check_integrity().unwrap();
    check_gin_snapshot(&db.read()).unwrap();
    trace
}

#[test]
fn gin_and_concurrent_indexes_under_crash() {
    seeds(1000, |seed| {
        gin_round(seed, if seed % 3 == 0 { SyncMode::Normal } else { SyncMode::Full });
    });
    for seed in 0..6 {
        assert_eq!(gin_round(seed, SyncMode::Full), gin_round(seed, SyncMode::Full), "seed {seed}");
    }
}
