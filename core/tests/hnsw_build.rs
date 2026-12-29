//! Testy szybkiej, równoległej budowy indeksów HNSW (0.16.0, krok 28b).

use std::sync::Arc;
use std::time::Duration;

use jadeite::{Db, Error, Interrupt, Options, Value, Vector};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
    }
}

fn rand_vec(rng: &mut Rng, dim: usize) -> Value {
    Value::Vector(Vector::new((0..dim).map(|_| rng.unit()).collect()).unwrap())
}

fn err_code(e: Error) -> String {
    match e {
        Error::Sql(s) => s.code.to_string(),
        other => other.sqlstate().into(),
    }
}

#[test]
fn build_reindex_vacuum_and_spill() {
    let db = Db::memory().unwrap();
    let s = db.session();
    s.execute("CREATE TABLE emb (id integer PRIMARY KEY, tag integer, v vector(64))", &[]).unwrap();
    let mut rng = Rng(0x1234_5678_9ABC_DEF0);
    {
        let mut tx = db.begin().unwrap();
        for i in 0..800i32 {
            tx.execute("INSERT INTO emb VALUES ($1, $2, $3)", &[i.into(), (i % 4).into(), rand_vec(&mut rng, 64)]).unwrap();
        }
        tx.commit().unwrap();
    }

    let q = rand_vec(&mut rng, 64);
    let exact: Vec<String> = s
        .query("SELECT id FROM emb ORDER BY v <-> $1 LIMIT 10", std::slice::from_ref(&q))
        .unwrap()
        .map(|r| r.unwrap().values()[0].to_string())
        .collect();

    // Równoległa budowa w pamięci (domyślne maintenance_work_mem = 64MB)
    s.execute("CREATE INDEX emb_v ON emb USING hnsw (v vector_l2_ops) WITH (m = 16, ef_construction = 64)", &[]).unwrap();
    db.check_integrity().unwrap();
    s.execute("SET hnsw.ef_search = 100", &[]).unwrap();
    let got: Vec<String> = s
        .query("SELECT id FROM emb ORDER BY v <-> $1 LIMIT 10", std::slice::from_ref(&q))
        .unwrap()
        .map(|r| r.unwrap().values()[0].to_string())
        .collect();
    let hits = got.iter().filter(|id| exact.contains(id)).count();
    assert!(hits >= 6, "low recall after parallel build: {hits}/10");

    // REINDEX i budowa częściowa / na wyrażeniu
    s.execute("REINDEX INDEX emb_v", &[]).unwrap();
    s.execute("CREATE INDEX emb_part ON emb USING hnsw (v vector_cosine_ops) WHERE tag = 0", &[]).unwrap();
    s.execute("CREATE INDEX emb_expr ON emb USING hnsw ((v) vector_ip_ops) WITH (m = 8, ef_construction = 32)", &[]).unwrap();
    db.check_integrity().unwrap();

    // Przelew RAM -> DiskTail przy małym maintenance_work_mem = 1MB (1000 x vector(512) > 1MB)
    let big = Db::memory().unwrap();
    let bs = big.session();
    bs.execute("SET maintenance_work_mem = '1MB'", &[]).unwrap();
    bs.execute("CREATE TABLE emb_big (id integer PRIMARY KEY, v vector(512))", &[]).unwrap();
    {
        let mut tx = big.begin().unwrap();
        for i in 0..800i32 {
            tx.execute("INSERT INTO emb_big VALUES ($1, $2)", &[i.into(), rand_vec(&mut rng, 512)]).unwrap();
        }
        tx.commit().unwrap();
    }
    bs.execute("CREATE INDEX emb_big_v ON emb_big USING hnsw (v vector_l2_ops) WITH (m = 8, ef_construction = 32)", &[]).unwrap();
    big.check_integrity().unwrap();
    bs.execute("DELETE FROM emb_big WHERE id % 2 = 0", &[]).unwrap();
    bs.execute("VACUUM emb_big", &[]).unwrap();
    big.check_integrity().unwrap();
}

#[test]
fn build_overflow_and_encrypted_db() {
    let dir = std::env::temp_dir().join(format!("jadeite-hnsw-enc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("enc.jdt");

    let opts = Options { password: Some("hnsw-secret".into()), ..Options::default() };
    let db = Db::open_with(&path, opts).unwrap();
    let mut rng = Rng(0xCAFE_BABE_1122_3344);
    db.execute("CREATE TABLE ov (id integer PRIMARY KEY, v vector(2000))", &[]).unwrap();
    {
        let mut tx = db.begin().unwrap();
        for i in 0..32i32 {
            tx.execute("INSERT INTO ov VALUES ($1, $2)", &[i.into(), rand_vec(&mut rng, 2000)]).unwrap();
        }
        tx.commit().unwrap();
    }
    db.execute("CREATE INDEX ov_v ON ov USING hnsw (v vector_l2_ops) WITH (m = 4, ef_construction = 16)", &[]).unwrap();
    db.check_integrity().unwrap();

    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn build_can_be_interrupted() {
    let db = Db::memory().unwrap();
    let mut rng = Rng(0xDEAD_BEEF_0102_0304);
    db.execute("CREATE TABLE ti (id integer PRIMARY KEY, v vector(128))", &[]).unwrap();
    {
        let mut tx = db.begin().unwrap();
        for i in 0..1500i32 {
            tx.execute("INSERT INTO ti VALUES ($1, $2)", &[i.into(), rand_vec(&mut rng, 128)]).unwrap();
        }
        tx.commit().unwrap();
    }

    let tok = Arc::new(Interrupt::default());
    tok.cancel();
    let e = tok.run(None, || db.execute("CREATE INDEX ti_v ON ti USING hnsw (v vector_l2_ops)", &[])).unwrap_err();
    assert_eq!(err_code(e), "57014");

    let tok = Arc::new(Interrupt::default());
    let e = tok
        .run(Some(Duration::from_millis(2)), || db.execute("CREATE INDEX ti_v ON ti USING hnsw (v vector_l2_ops) WITH (m = 16, ef_construction = 128)", &[]))
        .unwrap_err();
    assert_eq!(err_code(e), "57014");
    db.check_integrity().unwrap();
}
