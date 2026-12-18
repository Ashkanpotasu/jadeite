//! Testy awarii: ten sam deterministyczny zestaw transakcji jest uruchamiany wielokrotnie
//! na symulowanym dysku, za każdym razem z „wyrwaniem wtyczki” przy kolejnej operacji zapisu
//! (1., 2., …, N.). Po każdej awarii baza musi się otworzyć, przejść `check_integrity`
//! i zawierać dokładnie stan po jakimś zatwierdzonym commicie:
//! * `SyncMode::Full` – po ostatnim zakończonym commicie (albo po tym, który był w toku),
//! * `SyncMode::Normal` – po którymkolwiek z zatwierdzonych (ostatnie mogą przepaść),
//! * z `synchronous_commit` zmienianym między transakcjami – nie starszy niż po ostatnim commicie, który czekał na dysk.
//!
//! Dodatkowo odtwarzanie po awarii samo jest przerywane drugą awarią.

use std::collections::BTreeMap;

use crate::storage::sim::SimDisk;
use crate::{Db, Options, SyncMode};

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn open(disk: &SimDisk, sync: SyncMode) -> crate::Result<Db> {
    open_with(disk, sync, None)
}

fn open_with(disk: &SimDisk, sync: SyncMode, password: Option<&str>) -> crate::Result<Db> {
    // mały cache: duże transakcje wypychają niezatwierdzone strony do WAL
    let password = password.map(Into::into);
    Db::open_storage(disk.file(0), disk.file(1), Options { cache_pages: 8, sync, password, ..Options::default() })
}

/// Historia: stany po kolejnych udanych commitach i stan commitu, który był w toku.
#[derive(Default)]
struct History {
    committed: Vec<Model>,
    in_flight: Option<Model>,
    /// Numer w `committed`, od którego wzwyż musi być stan po awarii: ostatni commit czekający na dysk.
    durable: usize,
}

impl History {
    fn new() -> History {
        History { committed: vec![Model::new()], ..History::default() }
    }

    fn allows(&self, state: &Model) -> bool {
        self.committed[self.durable..].contains(state) || Some(state) == self.in_flight.as_ref()
    }
}

/// Zawsze ten sam ciąg operacji (stałe ziarno). Kończy się błędem, gdy dysk „padnie”.
/// `switch`: wartość `synchronous_commit` ustawiana w dwóch na trzy transakcje; reszta ma tryb bazy.
fn workload(disk: &SimDisk, open: &dyn Fn(&SimDisk) -> crate::Result<Db>, switch: Option<&str>, h: &mut History) -> crate::Result<()> {
    let mut rng = Rng(0x5EED);
    let db = open(disk)?;
    let mut model = Model::new();
    // Czytelnik ze starym snapshotem, trzymany przez kilka checkpointów: checkpoint nie może
    // nadpisać stron, które on widzi, ani wyczyścić WAL, dopóki czytelnik żyje.
    let mut old_reader = None;
    // Klucze `a..`, których dalej zmienia tylko część cofana do savepointu: ich liście nie są potem nadpisywane,
    // więc porzucona ramka w WAL zepsułaby je po awarii.
    let mut next = model.clone();
    let mut tx = db.begin()?;
    for i in 0..40u8 {
        let (key, val) = (format!("a{i:02}").into_bytes(), vec![i; 150]);
        tx.put(&key, &val)?;
        next.insert(key, val);
    }
    h.in_flight = Some(next.clone());
    tx.commit()?;
    h.in_flight = None;
    h.committed.push(next.clone());
    let database = db.pager.sync_mode() == SyncMode::Full;
    if database {
        h.durable = h.committed.len() - 1;
    }
    model = next;
    for t in 0..40 {
        if t == 10 {
            old_reader = Some((db.read(), model.clone()));
        }
        if t == 25 {
            let (reader, seen) = old_reader.take().unwrap();
            assert_eq!(reader.iter().map(|r| r.unwrap()).collect::<Model>(), seen, "snapshot changed");
        }
        let mut next = model.clone();
        let mut tx = db.begin()?;
        // Co trzecia transakcja: savepoint, sporo zmian (przy cache 8 stron trafiają do WAL) i powrót do niego.
        // Porzucone ramki zostają w WAL za miejscem savepointu – po awarii nie mogą wejść do bazy.
        if t % 3 == 1 {
            tx.savepoint("sp")?;
            for i in 0..12u8 {
                tx.put(format!("k{:02}", i * 3).as_bytes(), &vec![i ^ 0xA5; 3_000])?;
                tx.delete(format!("k{:02}", i * 3 + 1).as_bytes())?;
            }
            for i in 0..40u8 {
                tx.put(format!("a{i:02}").as_bytes(), &[t as u8; 150])?;
            }
            tx.rollback_to("sp")?;
        }
        for _ in 0..1 + rng.below(14) {
            let key = format!("k{:02}", rng.below(40)).into_bytes();
            if rng.below(4) == 0 {
                tx.delete(&key)?;
                next.remove(&key);
            } else {
                let len = if rng.below(6) == 0 { 1_000 + rng.below(11_000) } else { rng.below(200) };
                // co trzecia wartość daje się skompresować, reszta (losowa) nie
                let val: Vec<u8> = if rng.below(3) == 0 {
                    (0..len).map(|i| (i as u8) ^ (t as u8)).collect()
                } else {
                    (0..len).map(|_| rng.next() as u8).collect()
                };
                tx.put(&key, &val)?;
                next.insert(key, val);
            }
        }
        if rng.below(5) == 0 {
            tx.rollback();
            continue;
        }
        let mut waits = database;
        if let Some(value) = switch.filter(|_| t % 3 != 0) {
            tx.execute(&format!("SET LOCAL synchronous_commit = {value}"), &[])?;
            waits = value == "on";
        }
        h.in_flight = Some(next.clone());
        tx.commit()?;
        h.in_flight = None;
        h.committed.push(next.clone());
        assert!(contents(&db) == next, "a finished commit is not visible");
        model = next;
        if waits {
            h.durable = h.committed.len() - 1;
        }
        if t % 5 == 4 {
            db.checkpoint()?;
            h.durable = h.committed.len() - 1;
        }
    }
    drop(old_reader); // czytelnik pożycza bazę – musi zniknąć przed jej zamknięciem
    db.close()
}

fn contents(db: &Db) -> Model {
    db.iter().map(|r| r.unwrap()).collect()
}

/// Zwraca liczbę awarii, po których zniknął ostatni zakończony commit.
fn crash_at_every_write(sync: SyncMode, password: Option<&str>, switch: Option<&str>) -> usize {
    let open = |disk: &SimDisk| open_with(disk, sync, password);
    // Przebieg bez awarii: ile operacji zapisu robi cały scenariusz?
    let disk = SimDisk::new(2);
    let mut full = History::default();
    workload(&disk, &open, switch, &mut full).unwrap();
    let total = disk.ops();
    assert!(total > 60, "scenario too small: {total} writes");
    eprintln!("{sync:?}: {total} crash points");
    let reopened = open(&disk).unwrap();
    assert_eq!(contents(&reopened), *full.committed.last().unwrap());
    drop(reopened);

    let mut lost = 0;
    for n in 1..=total {
        let disk = SimDisk::new(2);
        let mut h = History::new();
        disk.crash_after(n);
        assert!(workload(&disk, &open, switch, &mut h).is_err(), "crash point {n} not reached");
        disk.crash(n);

        // Druga awaria w trakcie odtwarzania (w co trzecim przypadku).
        if n % 3 == 0 {
            disk.crash_after(1 + n % 7);
            let _ = open(&disk);
            disk.crash(n.wrapping_mul(31));
        }

        let db = open(&disk).unwrap_or_else(|e| panic!("crash point {n}: reopen failed: {e}"));
        db.check_integrity().unwrap_or_else(|e| panic!("crash point {n}: integrity: {e}"));
        let state = contents(&db);
        assert!(h.allows(&state), "crash point {n}: recovered state is not a committed state ({} keys)", state.len());
        lost += usize::from(Some(&state) != h.committed.last() && Some(&state) != h.in_flight.as_ref());

        // Baza po odtworzeniu działa normalnie.
        db.put(b"after-crash", b"ok").unwrap();
        db.close().unwrap();
        let db = open(&disk).unwrap();
        assert_eq!(db.get(b"after-crash").unwrap(), Some(b"ok".to_vec()));
        db.check_integrity().unwrap();
    }
    lost
}

#[test]
fn crash_at_every_write_full_sync() {
    assert_eq!(crash_at_every_write(SyncMode::Full, None, None), 0);
}

#[test]
fn crash_at_every_write_normal_sync() {
    assert!(crash_at_every_write(SyncMode::Normal, None, None) > 0);
}

/// `synchronous_commit` zmieniane między transakcjami: commit z `off` może zniknąć, commit czekający na dysk – nigdy.
#[test]
fn crash_at_every_write_mixed_synchronous_commit() {
    assert!(crash_at_every_write(SyncMode::Full, None, Some("off")) > 0);
    crash_at_every_write(SyncMode::Normal, None, Some("on"));
}

#[test]
fn crash_at_every_write_encrypted() {
    crash_at_every_write(SyncMode::Full, Some("tajne"), None);
    crash_at_every_write(SyncMode::Normal, Some("tajne"), None);
}

/// Awaria w dowolnej chwili zmiany hasła: działa dokładnie jedno z haseł, a dane są całe.
#[test]
fn password_change_is_atomic_at_every_crash_point() {
    let sync = SyncMode::Full;
    let mut seen = [0, 0];
    for seed in 1..8 {
        for n in 1.. {
            let disk = SimDisk::new(2);
            let db = open_with(&disk, sync, Some("old")).unwrap();
            db.put(b"a", b"1").unwrap();
            // czytelnik wstrzymuje zwykły checkpoint, ale nie zapis bloku klucza
            let reader = (n % 2 == 0).then(|| db.read());
            db.put(b"a", b"2").unwrap();
            disk.crash_after(n);
            let finished = db.change_password("new").is_ok();
            drop(reader);
            drop(db);
            disk.crash(n * 100 + seed);
            let works = ["old", "new"].map(|p| match open_with(&disk, sync, Some(p)) {
                Ok(db) => {
                    assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));
                    db.check_integrity().unwrap();
                    true
                }
                Err(e) => {
                    assert!(matches!(e, crate::Error::WrongPassword), "crash point {n}: {e}");
                    false
                }
            });
            assert!(works[0] != works[1], "crash point {n}: {works:?}");
            assert!(works[1] || !finished, "crash point {n}: old password after a finished change");
            seen[usize::from(works[1])] += 1;
            if finished {
                break;
            }
        }
    }
    assert!(seen[0] > 5 && seen[1] > 5, "{seen:?}");
}

/// Jedna instrukcja SQL = jedna transakcja; tabele rosną (podział stałego korzenia), maleją,
/// są usuwane i tworzone na nowo.
fn sql_script() -> Vec<String> {
    let insert = |table: &str, from: u64, to: u64| {
        let rows: Vec<String> =
            (from..to).map(|i| format!("({}, '{}')", i * 37 % 1009, "x".repeat((i * 97 % 400) as usize))).collect();
        format!("INSERT INTO {table} VALUES {}", rows.join(","))
    };
    let big = format!("INSERT INTO b VALUES (5000, '{}')", "y".repeat(9000));
    vec![
        "CREATE TABLE a (id INT PRIMARY KEY, v TEXT, s INT GENERATED ALWAYS AS IDENTITY UNIQUE)".into(),
        insert("a", 0, 60),
        "CREATE INDEX a_v ON a (v)".into(),
        "CREATE TABLE b (id INT, v TEXT)".into(), // bez klucza głównego
        insert("b", 0, 30),
        big,
        "UPDATE a SET id = id + 2000 WHERE id < 500".into(),
        "DELETE FROM a WHERE id > 600".into(),
        "DROP TABLE b".into(),
        "CREATE TABLE b (id INT PRIMARY KEY, v TEXT)".into(),
        insert("b", 100, 150),
        "DROP INDEX a_v".into(),
        "CREATE TABLE c (id INT PRIMARY KEY, a_id INT REFERENCES b ON DELETE CASCADE)".into(),
        format!("INSERT INTO c VALUES {}", (100..140).map(|i| format!("({i}, {})", i * 37 % 1009)).collect::<Vec<_>>().join(",")),
        "ALTER TABLE b ADD COLUMN extra INT DEFAULT 7".into(),
        "DELETE FROM b WHERE id < 500".into(),
        "ALTER TABLE b DROP COLUMN extra".into(),
        "DROP TABLE c".into(),
        "DELETE FROM a".into(),
        insert("a", 7, 20),
        "DROP TABLE a, b".into(),
    ]
}

/// Zawartość wszystkich tabel (`None` = tabela nie istnieje).
fn sql_state(db: &Db) -> Vec<Option<Vec<String>>> {
    let dump = |t| {
        let rows = db.query(&format!("SELECT * FROM {t} ORDER BY id"), &[]).ok()?;
        Some(rows.map(|r| format!("{:?}", r.unwrap().values())).collect())
    };
    vec![dump("a"), dump("b"), dump("c")]
}

#[test]
fn sql_statements_are_atomic_at_every_crash_point() {
    let script = sql_script();
    let run = |disk: &SimDisk, states: &mut Vec<_>| -> crate::Result<()> {
        let db = open(disk, SyncMode::Full)?;
        states.push(sql_state(&db));
        for (i, sql) in script.iter().enumerate() {
            db.execute(sql, &[])?;
            states.push(sql_state(&db));
            if i % 4 == 3 {
                db.checkpoint()?;
            }
        }
        db.close()
    };
    let disk = SimDisk::new(2);
    let mut expected = Vec::new();
    run(&disk, &mut expected).unwrap();
    let total = disk.ops();
    assert!(total > 40, "scenario too small: {total} writes");
    for n in 1..=total {
        let disk = SimDisk::new(2);
        let mut done = Vec::new();
        disk.crash_after(n);
        assert!(run(&disk, &mut done).is_err());
        disk.crash(n);
        let db = open(&disk, SyncMode::Full).unwrap_or_else(|e| panic!("crash point {n}: reopen failed: {e}"));
        db.check_integrity().unwrap_or_else(|e| panic!("crash point {n}: integrity: {e}"));
        // ostatnia zakończona instrukcja albo ta, która była w toku
        let last = done.len().saturating_sub(1);
        let state = sql_state(&db);
        assert!(expected[last..].iter().take(2).any(|s| *s == state), "crash point {n}: statement applied partially");
        db.execute("CREATE TABLE after_crash (id INT)", &[]).unwrap();
        db.check_integrity().unwrap();
    }
}

/// Duża transakcja zapisująca >256 nowych stron wprost do pliku bazy (17c) musi być atomowa
/// przy awarii w dowolnym punkcie zapisu (zwykła, `Normal`, zaszyfrowana) i nie psuć aktywnego snapshotu.
#[test]
fn direct_write_is_atomic_at_every_crash_point() {
    for (sync, password) in [
        (SyncMode::Full, None),
        (SyncMode::Normal, None),
        (SyncMode::Full, Some("tajne")),
    ] {
        let open = |disk: &SimDisk| {
            let password = password.map(Into::into);
            Db::open_storage(disk.file(0), disk.file(1), Options { cache_pages: 512, sync, password, ..Default::default() })
        };
        let run = |disk: &SimDisk, h: &mut History| -> crate::Result<()> {
            let db = open(disk)?;
            let mut model = Model::new();
            // 1. Mała transakcja początkowa (istniejące strony przed bezpośrednim zapisem)
            let mut next = model.clone();
            let mut tx = db.begin()?;
            for i in 0u32..20 {
                let (k, v) = (format!("old-{i:02}").into_bytes(), vec![i as u8; 100]);
                tx.put(&k, &v)?;
                next.insert(k, v);
            }
            h.in_flight = Some(next.clone());
            tx.commit()?;
            h.in_flight = None;
            h.committed.push(next.clone());
            model = next;

            // Aktywny czytelnik sprzed dużej transakcji nie może zobaczyć jej nowych stron
            let reader = db.read();
            let seen = model.clone();

            // 2. Duża transakcja: ~320 nowych stron (> DIRECT_WRITE_MIN = 256) + zmiana starego klucza
            let mut next = model.clone();
            let mut tx = db.begin()?;
            tx.put(b"old-00", b"updated")?;
            next.insert(b"old-00".to_vec(), b"updated".to_vec());
            for i in 0u32..320 {
                let (k, v) = (format!("big-{i:04}").into_bytes(), vec![(i & 0xff) as u8; 3_000]);
                tx.put(&k, &v)?;
                next.insert(k, v);
            }
            h.in_flight = Some(next.clone());
            tx.commit()?;
            h.in_flight = None;
            h.committed.push(next.clone());
            model = next;

            // Czytelnik wciąż widzi stary stan, a nowy odczyt widzi wszystkie nowe klucze
            assert_eq!(reader.iter().map(|r| r.unwrap()).collect::<Model>(), seen);
            drop(reader);

            // 3. Modyfikacja części świeżo zapisanych stron przed checkpointem, potem checkpoint
            let mut next = model.clone();
            let mut tx = db.begin()?;
            for i in (0u32..40).step_by(2) {
                let k = format!("big-{i:04}").into_bytes();
                tx.delete(&k)?;
                next.remove(&k);
            }
            h.in_flight = Some(next.clone());
            tx.commit()?;
            h.in_flight = None;
            h.committed.push(next.clone());
            db.close()
        };

        let disk = SimDisk::new(2);
        let mut full = History::default();
        run(&disk, &mut full).unwrap();
        let total = disk.ops();
        assert!(total >= 15, "scenario too small: {total} writes");

        for n in 1..=total {
            let disk = SimDisk::new(2);
            let mut h = History::new();
            disk.crash_after(n);
            assert!(run(&disk, &mut h).is_err(), "crash point {n} not reached");
            disk.crash(n * 7 + 1);
            if n % 3 == 0 {
                disk.crash_after(1 + n % 5);
                let _ = open(&disk);
                disk.crash(n * 31 + 3);
            }
            let db = open(&disk).unwrap_or_else(|e| panic!("{sync:?} crash {n}: reopen: {e}"));
            db.check_integrity().unwrap_or_else(|e| panic!("{sync:?} crash {n}: integrity: {e}"));
            let state = contents(&db);
            let ok = match sync {
                SyncMode::Full => Some(&state) == h.committed.last() || Some(&state) == h.in_flight.as_ref(),
                SyncMode::Normal => h.committed.contains(&state) || Some(&state) == h.in_flight.as_ref(),
            };
            assert!(ok, "{sync:?} crash {n}: inconsistent recovered state ({} keys)", state.len());
            db.put(b"after-direct-crash", b"ok").unwrap();
            db.close().unwrap();
        }
    }
}

/// `VACUUM` (kompaktowanie i skrócenie pliku) musi być atomowy przy awarii w dowolnym momencie zapisu i `set_len`.
#[test]
fn vacuum_is_atomic_at_every_crash_point() {
    type RunState = (Vec<(i32, String)>, Model, u64);
    for (sync, password) in [(SyncMode::Full, None), (SyncMode::Full, Some("tajne"))] {
        let open = |disk: &SimDisk| open_with(disk, sync, password);
        let run = |disk: &SimDisk| -> crate::Result<RunState> {
            let db = open(disk)?;
            db.execute("CREATE TABLE t (id INT PRIMARY KEY, k INT, body TEXT)", &[])?;
            db.execute("CREATE INDEX t_k ON t (k)", &[])?;
            for i in 1..=60i32 {
                let body = format!("{i:04}-{}", "x".repeat(if i % 5 == 0 { 1_800 } else { 80 }));
                db.execute("INSERT INTO t VALUES ($1, $2, $3)", &[i.into(), (i % 7).into(), body.into()])?;
            }
            for i in 0..20u32 {
                db.put(format!("kv-{i:02}").as_bytes(), &vec![b'k'; if i % 4 == 0 { 2_500 } else { 40 }])?;
            }
            db.checkpoint()?;

            db.execute("DELETE FROM t WHERE id % 5 <> 0", &[])?;
            for i in 0..20u32 {
                if i % 5 != 0 {
                    db.delete(format!("kv-{i:02}").as_bytes())?;
                }
            }
            db.checkpoint()?;
            let vac_start = disk.ops();
            db.execute("VACUUM", &[])?;
            let rows = db
                .query("SELECT id, body FROM t ORDER BY id", &[])?
                .map(|r| r.map(|r| (r[0].as_i64().unwrap() as i32, r[1].as_str().unwrap().to_string())))
                .collect::<crate::Result<Vec<_>>>()?;
            let kv = contents(&db);
            db.close()?;
            Ok((rows, kv, vac_start))
        };

        let disk = SimDisk::new(2);
        let (want_rows, want_kv, vac_start) = run(&disk).unwrap();
        let total = disk.ops();
        assert!(total > vac_start + 5, "vacuum scenario too small: {vac_start} -> {total}");

        for n in (vac_start + 1)..=total {
            let disk = SimDisk::new(2);
            disk.crash_after(n);
            assert!(run(&disk).is_err(), "crash point {n} not reached");
            disk.crash(n * 13 + 5);
            if n % 3 == 0 {
                disk.crash_after(1 + n % 4);
                let _ = open(&disk);
                disk.crash(n * 29 + 7);
            }
            let db = open(&disk).unwrap_or_else(|e| panic!("{sync:?} vacuum crash {n}: reopen: {e}"));
            let stats = db.check_integrity().unwrap_or_else(|e| panic!("{sync:?} vacuum crash {n}: integrity: {e}"));
            assert_eq!(contents(&db), want_kv, "crash {n}: kv mismatch");
            let got_rows: Vec<(i32, String)> = db
                .query("SELECT id, body FROM t ORDER BY id", &[])
                .unwrap()
                .map(|r| r.map(|r| (r[0].as_i64().unwrap() as i32, r[1].as_str().unwrap().to_string())))
                .collect::<crate::Result<_>>()
                .unwrap();
            assert_eq!(got_rows, want_rows, "crash {n}: rows mismatch");
            let got_ix: Vec<i64> = db
                .query("SELECT id FROM t WHERE k >= 0 ORDER BY k, id", &[])
                .unwrap()
                .map(|r| r.map(|r| r[0].as_i64().unwrap()))
                .collect::<crate::Result<_>>()
                .unwrap();
            assert_eq!(got_ix.len(), want_rows.len(), "crash {n}: index count");
            let _ = stats;
            db.execute("VACUUM", &[]).unwrap();
            let stats = db.check_integrity().unwrap();
            assert_eq!(stats.free_pages, 0);
            db.close().unwrap();
        }
    }
}
