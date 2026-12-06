//! Testy awarii: ten sam deterministyczny zestaw transakcji jest uruchamiany wielokrotnie
//! na symulowanym dysku, za każdym razem z „wyrwaniem wtyczki” przy kolejnej operacji zapisu
//! (1., 2., …, N.). Po każdej awarii baza musi się otworzyć, przejść `check_integrity`
//! i zawierać dokładnie stan po jakimś zatwierdzonym commicie:
//! * `SyncMode::Full` – po ostatnim zakończonym commicie (albo po tym, który był w toku),
//! * `SyncMode::Normal` – po którymkolwiek z zatwierdzonych (ostatnie mogą przepaść).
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
    // mały cache: duże transakcje wypychają niezatwierdzone strony do WAL
    Db::open_storage(disk.file(0), disk.file(1), Options { cache_pages: 8, sync, ..Options::default() })
}

/// Historia: stany po kolejnych udanych commitach i stan commitu, który był w toku.
#[derive(Default)]
struct History {
    committed: Vec<Model>,
    in_flight: Option<Model>,
}

/// Zawsze ten sam ciąg operacji (stałe ziarno). Kończy się błędem, gdy dysk „padnie”.
fn workload(disk: &SimDisk, sync: SyncMode, h: &mut History) -> crate::Result<()> {
    let mut rng = Rng(0x5EED);
    let db = open(disk, sync)?;
    let mut model = Model::new();
    // Czytelnik ze starym snapshotem, trzymany przez kilka checkpointów: checkpoint nie może
    // nadpisać stron, które on widzi, ani wyczyścić WAL, dopóki czytelnik żyje.
    let mut old_reader = None;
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
        for _ in 0..1 + rng.below(14) {
            let key = format!("k{:02}", rng.below(40)).into_bytes();
            if rng.below(4) == 0 {
                tx.delete(&key)?;
                next.remove(&key);
            } else {
                let len = if rng.below(6) == 0 { 1_000 + rng.below(11_000) } else { rng.below(200) };
                let val: Vec<u8> = (0..len).map(|i| (i as u8) ^ (t as u8)).collect();
                tx.put(&key, &val)?;
                next.insert(key, val);
            }
        }
        if rng.below(5) == 0 {
            tx.rollback();
            continue;
        }
        h.in_flight = Some(next.clone());
        tx.commit()?;
        h.in_flight = None;
        h.committed.push(next.clone());
        model = next;
        if t % 5 == 4 {
            db.checkpoint()?;
        }
    }
    drop(old_reader); // czytelnik pożycza bazę – musi zniknąć przed jej zamknięciem
    db.close()
}

fn contents(db: &Db) -> Model {
    db.iter().map(|r| r.unwrap()).collect()
}

fn crash_at_every_write(sync: SyncMode) {
    // Przebieg bez awarii: ile operacji zapisu robi cały scenariusz?
    let disk = SimDisk::new(2);
    let mut full = History::default();
    workload(&disk, sync, &mut full).unwrap();
    let total = disk.ops();
    assert!(total > 100, "scenario too small: {total} writes");
    eprintln!("{sync:?}: {total} crash points");
    let reopened = open(&disk, sync).unwrap();
    assert_eq!(contents(&reopened), *full.committed.last().unwrap());
    drop(reopened);

    for n in 1..=total {
        let disk = SimDisk::new(2);
        let mut h = History { committed: vec![Model::new()], in_flight: None };
        disk.crash_after(n);
        assert!(workload(&disk, sync, &mut h).is_err(), "crash point {n} not reached");
        disk.crash(n);

        // Druga awaria w trakcie odtwarzania (w co trzecim przypadku).
        if n % 3 == 0 {
            disk.crash_after(1 + n % 7);
            let _ = open(&disk, sync);
            disk.crash(n.wrapping_mul(31));
        }

        let db = open(&disk, sync).unwrap_or_else(|e| panic!("crash point {n}: reopen failed: {e}"));
        db.check_integrity().unwrap_or_else(|e| panic!("crash point {n}: integrity: {e}"));
        let state = contents(&db);
        let ok = match sync {
            SyncMode::Full => {
                Some(&state) == h.committed.last() || Some(&state) == h.in_flight.as_ref()
            }
            SyncMode::Normal => h.committed.contains(&state) || Some(&state) == h.in_flight.as_ref(),
        };
        assert!(ok, "crash point {n}: recovered state is not a committed state ({} keys)", state.len());

        // Baza po odtworzeniu działa normalnie.
        db.put(b"after-crash", b"ok").unwrap();
        db.close().unwrap();
        let db = open(&disk, sync).unwrap();
        assert_eq!(db.get(b"after-crash").unwrap(), Some(b"ok".to_vec()));
        db.check_integrity().unwrap();
    }
}

#[test]
fn crash_at_every_write_full_sync() {
    crash_at_every_write(SyncMode::Full);
}

#[test]
fn crash_at_every_write_normal_sync() {
    crash_at_every_write(SyncMode::Normal);
}
