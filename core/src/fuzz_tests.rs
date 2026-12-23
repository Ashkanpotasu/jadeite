//! Fuzzing plików (0.10.0, 22i): WAL, nagłówek bazy, blok klucza i segmenty archiwum PITR, zwykłe i zaszyfrowane.
//! Strony drzew psuje `tests/corruption.rs`; tu chodzi o to, co jest czytane, zanim w ogóle powstanie baza.
//!
//! Dwa rodzaje psucia:
//! - **surowe** (sumy kontrolne zostają złe): baza ma się otworzyć w stanie po którejś z zatwierdzonych transakcji albo zgłosić błąd,
//! - **z naprawioną sumą**: treść może być dowolna, ale nic nie może spanikować, zapętlić się ani zapisać pliku wielkości dysku.
//!
//! `JADEITE_FILE_ROUNDS` i `JADEITE_FILE_SEED` jak w innych testach losowych.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use crate::crypto::{KEY_PAGE, SEALED_PAGE};
use crate::page::{PAGE_SIZE, get_u32, get_u64, put_u32, put_u64, seal};
use crate::wal::{FRAME_HDR, SEGMENT_HDR, WAL_HDR, chain, seed};
use crate::{Db, Error, Options, Password, RestoreOptions, SyncMode, Until, Value, prune_archive, restore};

const TXS: i64 = 12;
/// Najwięcej, ile może urosnąć plik bazy: prawdziwy ma kilkadziesiąt stron.
const MAX_FILE: u64 = 64 << 20;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        ((self.0.wrapping_mul(0x2545F4914F6CDD1D) >> 16) % n.max(1) as u64) as usize
    }
    /// Liczba, na której łatwo się pomylić.
    fn number(&mut self) -> u64 {
        let small = self.below(40) as u64;
        [0, 1, small, 1 << 20, 1 << 31, u32::MAX.into(), 1 << 40, (1 << 52) - 1, i64::MAX as u64, 1 << 63, u64::MAX - 2, u64::MAX - 1, u64::MAX][self.below(13)]
    }
}

/// Katalog usuwany na końcu testu.
struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("jadeite-files-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wal_of(p: &Path) -> PathBuf {
    PathBuf::from(format!("{}-wal", p.display()))
}

fn options(password: Option<&str>) -> Options {
    Options { sync: SyncMode::Normal, cache_pages: 16, password: password.map(Password::from), ..Options::default() }
}

/// Transakcja `i` dopisuje wiersz `i`, zwiększa licznik i zmienia dużą wartość, więc stan po każdej jest do rozpoznania.
fn work(db: &Db, from: i64, to: i64) {
    for i in from..=to {
        let mut tx = db.begin().unwrap();
        tx.execute("INSERT INTO t VALUES ($1, repeat('x', $1::int * 40))", &[Value::BigInt(i)]).unwrap();
        tx.execute("UPDATE counter SET n = n + 1", &[]).unwrap();
        tx.put(b"big", &vec![i as u8; 9000 + i as usize]).unwrap();
        if i % 4 == 0 {
            tx.query(&format!("SELECT pg_create_restore_point('p{i}')"), &[]).unwrap().for_each(drop);
        }
        tx.commit().unwrap();
    }
}

fn create(db: &Db) {
    db.execute("CREATE TABLE t (id BIGINT PRIMARY KEY, pad TEXT)", &[]).unwrap();
    db.execute("CREATE INDEX t_pad ON t (length(pad))", &[]).unwrap();
    db.execute("CREATE TABLE counter (n BIGINT)", &[]).unwrap();
    db.execute("INSERT INTO counter VALUES (0)", &[]).unwrap();
}

/// Baza musi być w stanie po którejś transakcji (`None` = nie powstała jeszcze nawet tabela).
fn state(db: &Db) -> Result<Option<i64>, Error> {
    db.check_integrity()?;
    let one = |sql: &str| -> Result<i64, Error> { Ok(db.query(sql, &[])?.next().unwrap()?[0].to_string().parse().unwrap()) };
    let n = match one("SELECT coalesce(max(n), 0) FROM counter") {
        Err(e) if e.sqlstate() == "42P01" => return Ok(None),
        n => n?,
    };
    assert_eq!(one("SELECT count(*) FROM t")?, n, "rows do not match the counter");
    assert_eq!(one("SELECT coalesce(max(id), 0) FROM t")?, n);
    let big = db.get(b"big")?;
    assert_eq!(big.map(|b| (b[0] as i64, b.len() as i64)), (n > 0).then_some((n, 9000 + n)));
    Ok(Some(n))
}

/// Czyta i zmienia bazę z dowolną treścią; wynik jest obojętny.
fn exercise(db: &Db) {
    let _ = db.check_integrity();
    let _ = db.query("SELECT * FROM t WHERE length(pad) > 100", &[]).map(|r| r.take(1000).for_each(drop));
    let _ = db.execute("INSERT INTO t VALUES (100, 'new')", &[]);
    let _ = db.put(b"other", &[1; 5000]);
    let _ = db.checkpoint();
    let _ = (db.get(b"big"), db.last_commit());
    let _ = db.begin().and_then(|tx| tx.commit());
}

/// Zmienia, wycina, powtarza albo dopisuje bajty; sumy kontrolne zostają takie, jakie były.
fn damage(b: &mut Vec<u8>, rng: &mut Rng) {
    for _ in 0..1 + rng.below(3) {
        // co czwarte trafienie w początek pliku, bo tam są nagłówki
        let at = if rng.below(4) == 0 { rng.below(64) } else { rng.below(b.len()) }.min(b.len().saturating_sub(1));
        let most = [1, 8, 5000][rng.below(3)];
        let n = 1 + rng.below(most);
        let end = (at + n).min(b.len());
        match rng.below(5) {
            0 if at < b.len() => b[at] ^= 1 << rng.below(8),
            1 => b[at..end].fill([0, 0xff][rng.below(2)]),
            2 => b.truncate(at),
            3 => drop(b.drain(at..end)),
            _ => {
                let part = b[at..end].to_vec();
                b.splice(at..at, part);
            }
        }
    }
}

/// Psuje ramki (WAL albo segment archiwum) i liczy od nowa ich sumy łańcuchowe.
fn damage_frames(b: &mut Vec<u8>, start: usize, page_len: usize, rng: &mut Rng) {
    let size = FRAME_HDR + page_len;
    let mut frames: Vec<Vec<u8>> = b[start..].chunks_exact(size).map(<[u8]>::to_vec).collect();
    if frames.is_empty() {
        return;
    }
    let salt = get_u64(&frames[0], 16);
    for _ in 0..1 + rng.below(3) {
        let i = rng.below(frames.len());
        let f = &mut frames[i];
        match rng.below(8) {
            0 => put_u64(f, 0, rng.number()),
            1 => put_u32(f, 8, [0, 1, 2, 3, 4, u32::MAX][rng.below(6)]),
            2 => put_u64(f, 24, rng.number()),
            3 => put_u64(f, 32, rng.number()),
            4 => {
                let (at, v, id) = (FRAME_HDR + rng.below(page_len - 8), rng.number(), get_u64(f, 0));
                put_u64(f, at, v);
                if page_len == PAGE_SIZE && rng.below(2) == 0 {
                    let page: &mut [u8; PAGE_SIZE] = (&mut f[FRAME_HDR..]).try_into().unwrap();
                    seal(page, id);
                }
            }
            5 if frames.len() > 1 => drop(frames.remove(i)),
            6 => {
                let copy = frames[i].clone();
                frames.insert(rng.below(frames.len()), copy);
            }
            _ => {
                let j = rng.below(frames.len());
                frames.swap(i, j);
            }
        }
    }
    b.truncate(start);
    let mut crc = seed(salt);
    for f in &mut frames {
        crc = chain(crc, f);
        put_u32(f, 12, crc);
        b.extend_from_slice(f);
    }
}

/// Psuje pola nagłówka bazy (strona 0) albo bloku klucza; suma jest poprawna.
fn damage_header(b: &mut [u8], encrypted: bool, rng: &mut Rng) {
    let copies = if encrypted { 2 } else { 1 };
    let mut page: [u8; PAGE_SIZE] = b[..PAGE_SIZE].try_into().unwrap();
    for _ in 0..1 + rng.below(2) {
        match rng.below(3) {
            0 => page[4 + rng.below(140)] = rng.below(256) as u8,
            1 => {
                let v = rng.number();
                put_u64(&mut page, 8 * (2 + rng.below(9)), v);
            }
            _ => put_u32(&mut page, 4 * (4 + rng.below(18)), [0, 1, 7, 26, 27, 4096, u32::MAX][rng.below(7)]),
        }
    }
    if encrypted {
        // Argon2 z dużymi (choć dozwolonymi) parametrami liczyłby się minutami
        for (at, max) in [(32, 64), (36, 2), (40, 2)] {
            if get_u32(&page, at) <= 0x10_0000 {
                let v = get_u32(&page, at).min(max);
                put_u32(&mut page, at, v);
            }
        }
    }
    seal(&mut page, if encrypted { KEY_PAGE } else { 0 });
    for i in 0..copies {
        // czasem psuje się tylko jedna kopia bloku klucza
        if i == 0 || rng.below(2) == 0 {
            b[i * PAGE_SIZE..(i + 1) * PAGE_SIZE].copy_from_slice(&page);
        }
    }
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().map_or(default, |v| v.parse().expect("a number"))
}

fn rounds() -> std::ops::Range<u64> {
    let first = env("JADEITE_FILE_SEED", 0);
    first..first + env("JADEITE_FILE_ROUNDS", 100)
}

fn check(what: &str, seed: u64, f: impl FnOnce()) {
    if catch_unwind(AssertUnwindSafe(f)).is_err() {
        panic!("{what}, seed {seed}");
    }
}

fn small(path: &Path) {
    let len = std::fs::metadata(path).map_or(0, |m| m.len());
    assert!(len <= MAX_FILE, "the file has grown to {len} bytes");
}

#[test]
fn damaged_wal_and_header() {
    for password in [None, Some("secret")] {
        let dir = Dir::new(&format!("open-{}", password.is_some()));
        let path = dir.file("a.jdt");
        // plik bazy ze środka pracy, a reszta tylko w WAL-u (kopia plików otwartej bazy = stan po zabiciu procesu)
        let db = Db::open_with(&path, options(password)).unwrap();
        create(&db);
        work(&db, 1, TXS / 2);
        db.checkpoint().unwrap();
        work(&db, TXS / 2 + 1, TXS);
        let (base, wal) = (std::fs::read(&path).unwrap(), std::fs::read(wal_of(&path)).unwrap());
        drop(db);
        assert!(wal.len() > 20 * PAGE_SIZE);
        let page_len = if password.is_some() { SEALED_PAGE } else { PAGE_SIZE };
        let mut states = std::collections::HashSet::new();
        for seed in rounds() {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let (mut b, mut w) = (base.clone(), wal.clone());
            let kind = rng.below(5);
            match kind {
                0 | 1 => damage(&mut w, &mut rng),
                2 => damage_frames(&mut w, WAL_HDR as usize, page_len, &mut rng),
                3 => damage_header(&mut b, password.is_some(), &mut rng),
                _ => damage(&mut b, &mut rng),
            }
            let name = ["raw damage to the WAL", "raw damage to the WAL", "resealed WAL", "resealed header", "raw damage to the file"][kind];
            check(name, seed, || {
                if kind >= 3 && rng.below(2) == 0 {
                    w.clear(); // inaczej WAL zwykle naprawia nagłówek
                }
                std::fs::write(&path, &b).unwrap();
                std::fs::write(wal_of(&path), &w).unwrap();
                match Db::open_with(&path, options(password)) {
                    Ok(db) if kind <= 1 => {
                        // zła suma tylko skraca WAL; w bazie zostaje stan z chwili checkpointu albo nowszy
                        let n = state(&db).unwrap();
                        states.insert(n);
                        assert!((Some(TXS / 2)..=Some(TXS)).contains(&n), "state {n:?}");
                        work(&db, n.unwrap() + 1, n.unwrap() + 2);
                        drop(db);
                        let db = Db::open_with(&path, options(password)).unwrap();
                        assert_eq!(state(&db).unwrap(), n.map(|n| n + 2));
                    }
                    Ok(db) => exercise(&db),
                    // psucie samego WAL-a bez naprawiania sum nigdy nie odcina od danych z pliku bazy
                    Err(e) => assert!(kind > 1, "cannot open: {e}"),
                }
                small(&path);
                small(&wal_of(&path));
            });
        }
        assert!(states.len() > 3, "every damaged WAL gives the same state");
    }
}

#[test]
fn damaged_archive() {
    for password in [None, Some("secret")] {
        let dir = Dir::new(&format!("archive-{}", password.is_some()));
        let archive = dir.file("archive");
        std::fs::create_dir(&archive).unwrap();
        let backup = dir.file("backup.jdt");
        let db = Db::open_with(dir.file("a.jdt"), Options { wal_archive: Some(archive.clone()), ..options(password) }).unwrap();
        create(&db);
        work(&db, 1, 2);
        db.backup_to(&backup).unwrap();
        for i in (3..=TXS).step_by(3) {
            work(&db, i, (i + 2).min(TXS));
            db.checkpoint().unwrap();
        }
        let last = db.last_commit();
        db.close().unwrap();
        let mut segments: Vec<(PathBuf, Vec<u8>)> =
            std::fs::read_dir(&archive).unwrap().map(|e| e.unwrap().path()).map(|p| (p.clone(), std::fs::read(p).unwrap())).collect();
        segments.sort();
        assert!(segments.len() > 3);
        let base = std::fs::read(&backup).unwrap();
        let page_len = if password.is_some() { SEALED_PAGE } else { PAGE_SIZE };
        let target = dir.file("restored.jdt");
        let mut restored = 0;
        for seed in rounds() {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            for (p, b) in &segments {
                std::fs::write(p, b).unwrap();
            }
            std::fs::write(&backup, &base).unwrap();
            let (path, bytes) = &segments[rng.below(segments.len())];
            let mut b = bytes.clone();
            let kind = rng.below(5);
            match kind {
                0 => damage(&mut b, &mut rng),
                1 => {
                    damage_frames(&mut b, SEGMENT_HDR, page_len, &mut rng);
                    let len = (b.len() - SEGMENT_HDR) as u64;
                    put_u64(&mut b, 48, len);
                }
                2 => {
                    let v = rng.number();
                    put_u64(&mut b, 8 * (2 + rng.below(5)), v);
                }
                3 => {
                    let mut h = base.clone();
                    damage_header(&mut h, password.is_some(), &mut rng);
                    std::fs::write(&backup, h).unwrap();
                }
                _ => std::fs::remove_file(path).unwrap(),
            }
            if kind != 0 {
                let crc = crc32c::crc32c(&b[0..56]);
                put_u32(&mut b, 56, crc);
            }
            if kind != 4 {
                std::fs::write(path, b).unwrap();
            }
            let until = match rng.below(5) {
                0 => Until::Commit(rng.number()),
                1 => Until::Commit(last.saturating_sub(rng.below(8) as u64)),
                2 => Until::Point("p8".into()),
                3 => Until::Time(std::time::SystemTime::now()),
                _ => Until::Latest,
            };
            let name = ["raw damage to a segment", "resealed segment", "resealed segment header", "resealed backup header", "missing segment"][kind];
            check(name, seed, || {
                let password = password.map(Password::from);
                let o = RestoreOptions { backup: backup.clone(), archive: archive.clone(), until, password: password.clone() };
                if restore(&target, o).is_ok() {
                    restored += 1;
                    small(&target);
                    let db = Db::open_with(&target, Options { password: password.clone(), ..options(None) });
                    match db {
                        Ok(db) if kind == 0 || kind == 4 => drop(state(&db).unwrap()),
                        Ok(db) => exercise(&db),
                        Err(e) => assert!(kind != 0 && kind != 4, "cannot open the restored database: {e}"),
                    }
                    small(&target);
                }
                let _ = std::fs::remove_file(&target);
                let _ = std::fs::remove_file(wal_of(&target));
                let partial = PathBuf::from(format!("{}-partial", target.display()));
                small(&partial);
                let _ = std::fs::remove_file(partial);
                let _ = prune_archive(&archive, &backup, password.as_ref());
            });
        }
        assert!(restored as u64 > rounds().count() as u64 / 10, "only {restored} restores succeeded");
    }
}

/// Liczby spoza rozsądnego zakresu, ale z poprawną sumą: znalezione przez testy wyżej, tu na stałe.
#[test]
fn numbers_out_of_range_are_rejected() {
    let dir = Dir::new("range");
    let path = dir.file("a.jdt");
    let db = Db::open_with(&path, options(None)).unwrap();
    create(&db);
    db.checkpoint().unwrap();
    work(&db, 1, 3);
    let (base, wal) = (std::fs::read(&path).unwrap(), std::fs::read(wal_of(&path)).unwrap());
    drop(db);
    let reopen = |at: usize, v: u64| {
        let start = WAL_HDR as usize;
        let mut w = wal[..start].to_vec();
        let frames = wal[start..].as_chunks::<{ FRAME_HDR + PAGE_SIZE }>().0;
        let mut crc = seed(get_u64(&frames[0], 16));
        for (i, f) in frames.iter().enumerate() {
            let mut f = f.to_vec();
            if i == frames.len() - 1 {
                put_u64(&mut f, at, v);
            }
            crc = chain(crc, &f);
            put_u32(&mut f, 12, crc);
            w.extend_from_slice(&f);
        }
        std::fs::write(&path, &base).unwrap();
        std::fs::write(wal_of(&path), &w).unwrap();
        let r = Db::open_with(&path, options(None));
        r.map(|db| db.last_commit())
    };
    let last = reopen(24, get_u64(&wal[wal.len() - FRAME_HDR - PAGE_SIZE..], 24)).unwrap();
    assert!(last > 3);
    // numer strony: baza nie może urosnąć do petabajtów
    for page in [1 << 40, (1 << 52) - 1, i64::MAX as u64] {
        let _ = reopen(0, page);
        small(&path);
    }
    // numer transakcji: następny już by się nie zmieścił
    assert!(matches!(reopen(24, u64::MAX), Err(Error::Corruption(_))));
    let mut h: [u8; PAGE_SIZE] = base[..PAGE_SIZE].try_into().unwrap();
    for at in [48, 64, 72] {
        let old = get_u64(&h, at);
        put_u64(&mut h, at, u64::MAX);
        seal(&mut h, 0);
        std::fs::write(&path, [&h[..], &base[PAGE_SIZE..]].concat()).unwrap();
        std::fs::write(wal_of(&path), b"").unwrap();
        assert!(matches!(Db::open_with(&path, options(None)), Err(Error::Corruption(_))), "field {at}");
        put_u64(&mut h, at, old);
    }
}
