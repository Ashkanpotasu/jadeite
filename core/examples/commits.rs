//! Trwałe commity z wielu wątków: ile na sekundę i jak długo czeka najwolniejszy procent.
//!
//! `cargo run --release --example commits [katalog]`. Mierzy dysk, na którym leży katalog (domyślnie tymczasowy), więc w `tmpfs` nic nie pokaże.
//! Obciążenia: `short` = jeden `put` w autocommit, `held` = zapis, 1 ms przerwy i drugi zapis w tej samej transakcji.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use jadeite::{Db, Options, SyncMode};

fn run(dir: &std::path::Path, sync: SyncMode, threads: u64, held: bool) -> (f64, f64) {
    let path = dir.join(format!("jadeite-commits-{}.jdt", std::process::id()));
    let db = Db::open_with(&path, Options { sync, ..Options::default() }).unwrap();
    let mut tx = db.begin().unwrap();
    (0..10_000u64).for_each(|k| tx.put(&k.to_be_bytes(), &[1; 100]).unwrap());
    tx.commit().unwrap();
    let stop = AtomicBool::new(false);
    let start = Instant::now();
    let mut times: Vec<Duration> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads)
            .map(|t| {
                let (db, stop) = (&db, &stop);
                s.spawn(move || {
                    let (mut times, mut n) = (Vec::new(), t);
                    while !stop.load(Ordering::Relaxed) {
                        n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                        let key = ((n >> 33) % 10_000).to_be_bytes();
                        let begin = Instant::now();
                        if held {
                            let mut tx = db.begin().unwrap();
                            tx.put(&key, &[2; 100]).unwrap();
                            std::thread::sleep(Duration::from_millis(1));
                            tx.put(&key, &[3; 100]).unwrap();
                            tx.commit().unwrap();
                        } else {
                            db.put(&key, &[2; 100]).unwrap();
                        }
                        times.push(begin.elapsed());
                    }
                    times
                })
            })
            .collect();
        std::thread::sleep(Duration::from_secs(2));
        stop.store(true, Ordering::Relaxed);
        workers.into_iter().flat_map(|w| w.join().unwrap()).collect()
    });
    let rate = times.len() as f64 / start.elapsed().as_secs_f64();
    times.sort_unstable();
    let slow = times[times.len() * 99 / 100].as_secs_f64() * 1e3;
    drop(db);
    std::fs::remove_file(&path).unwrap();
    let _ = std::fs::remove_file(path.with_extension("jdt-wal"));
    (rate, slow)
}

fn main() {
    let dir = std::env::args().nth(1).map_or_else(std::env::temp_dir, Into::into);
    println!("{:<8}{:<8}{:>8}{:>14}{:>12}", "sync", "load", "threads", "commits/s", "p99 ms");
    for (name, sync) in [("full", SyncMode::Full), ("normal", SyncMode::Normal)] {
        for held in [false, true] {
            for threads in [1, 2, 8, 32] {
                let (rate, slow) = run(&dir, sync, threads, held);
                println!("{name:<8}{:<8}{threads:>8}{rate:>14.0}{slow:>12.2}", if held { "held" } else { "short" });
            }
        }
    }
}
