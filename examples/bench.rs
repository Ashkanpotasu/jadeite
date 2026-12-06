//! cargo run --release --example bench
use std::time::Instant;

use jadeite::{Db, Options};

const N: u64 = 1_000_000;

fn rate(label: &str, n: u64, start: Instant) {
    let s = start.elapsed().as_secs_f64();
    println!("{label:<34} {:>8.2} s  {:>12.0} op/s", s, n as f64 / s);
}

fn shuffle(v: &mut [u64]) {
    let mut x = 0x2545F4914F6CDD1Du64;
    for i in (1..v.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.swap(i, (x % (i as u64 + 1)) as usize);
    }
}

fn main() -> jadeite::Result<()> {
    let dir = std::env::temp_dir();
    let opts = Options { cache_pages: 32_768 }; // 128 MiB
    let value = [0x5Au8; 100];

    // 1. sekwencyjne klucze (np. auto-increment ID)
    let p1 = dir.join("jadeite-bench-seq.jdt");
    let _ = std::fs::remove_file(&p1);
    let mut db = Db::open_with(&p1, opts.clone())?;
    let t = Instant::now();
    for i in 0..N {
        db.put(&i.to_be_bytes(), &value)?;
    }
    db.flush()?;
    rate("insert sekwencyjny (+flush)", N, t);

    // 2. losowe klucze
    let p2 = dir.join("jadeite-bench-rand.jdt");
    let _ = std::fs::remove_file(&p2);
    let mut keys: Vec<u64> = (0..N).collect();
    shuffle(&mut keys);
    let mut db2 = Db::open_with(&p2, opts.clone())?;
    let t = Instant::now();
    for k in &keys {
        db2.put(&k.to_be_bytes(), &value)?;
    }
    db2.flush()?;
    rate("insert losowy (+flush)", N, t);

    shuffle(&mut keys);
    let t = Instant::now();
    for k in &keys {
        assert!(db2.get(&k.to_be_bytes())?.is_some());
    }
    rate("get losowy (dane w cache)", N, t);

    let t = Instant::now();
    let mut n = 0;
    for item in db2.iter() {
        item?;
        n += 1;
    }
    assert_eq!(n, N);
    rate("pełny skan", N, t);

    let stats = db2.check_integrity()?;
    println!(
        "\nlosowe: głębokość {}, liście {}, wypełnienie {:.0}%, plik {:.1} MiB",
        stats.depth,
        stats.leaf_pages,
        stats.leaf_fill * 100.0,
        (stats.total_pages * jadeite::PAGE_SIZE as u64) as f64 / 1048576.0
    );
    let s1 = db.check_integrity()?;
    println!(
        "sekwencyjne: głębokość {}, wypełnienie {:.0}%, plik {:.1} MiB",
        s1.depth,
        s1.leaf_fill * 100.0,
        (s1.total_pages * jadeite::PAGE_SIZE as u64) as f64 / 1048576.0
    );

    drop(db);
    drop(db2);
    let _ = std::fs::remove_file(&p1);
    let _ = std::fs::remove_file(&p2);
    Ok(())
}
