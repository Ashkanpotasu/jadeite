//! Warstwa dostępu do „dysku”. Pager i WAL nie znają `std::fs::File`, tylko trait [`Storage`]
//! (w Javie: interfejs). Dzięki temu w testach można podstawić symulowany dysk, który
//! „wyrywa wtyczkę” w dowolnym momencie zapisu (moduł `sim`).

use std::fs::{File, OpenOptions};
#[cfg(not(windows))]
use std::fs::TryLockError;
use std::io;
use std::path::Path;

use crate::error::{Error, Result};

/// Plik o dostępie swobodnym. Metody przyjmują `&self`, bo wiele wątków czyta naraz
/// (odczyt/zapis pod offsetem – `pread`/`pwrite` – jest bezpieczny wątkowo).
pub(crate) trait Storage: Send + Sync {
    /// Czyta dokładnie `buf.len()` bajtów od `off` (koniec pliku = błąd).
    fn read_at(&self, buf: &mut [u8], off: u64) -> io::Result<()>;
    fn write_at(&self, buf: &[u8], off: u64) -> io::Result<()>;
    /// Utrwala wszystkie wcześniejsze zapisy (fsync). Dopiero po nim dane przetrwają awarię zasilania.
    fn sync(&self) -> io::Result<()>;
    fn size(&self) -> io::Result<u64>;
    fn set_len(&self, len: u64) -> io::Result<()>;
    /// Czy dane leżą w pamięci procesu, a nie na dysku.
    fn in_memory(&self) -> bool {
        false
    }
}

/// Prawdziwy plik na dysku.
pub(crate) struct FileStorage {
    file: File,
}

impl FileStorage {
    /// Otwiera lub tworzy plik. `lock` = blokada na wyłączność (dla pliku bazy).
    pub fn open(path: &Path, lock: bool) -> Result<FileStorage> {
        let existed = path.exists();
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        if lock {
            // Dwie instancje piszące do jednego pliku = pewne uszkodzenie.
            lock_exclusive(&file)?;
        }
        if !existed {
            sync_parent_dir(path)?;
        }
        Ok(FileStorage { file })
    }

    /// Otwiera istniejący plik tylko do odczytu (np. kopię zapasową przy odtwarzaniu).
    pub fn open_read(path: &Path) -> Result<FileStorage> {
        Ok(FileStorage { file: File::open(path)? })
    }
}

/// Blokada na wyłączność: drugie otwarcie tej samej bazy (w tym albo innym procesie) daje `Error::Locked`.
/// Na Linuksie i macOS to blokada „umowna” (`flock`): nie przeszkadza w czytaniu pliku, np. przy kopiowaniu.
#[cfg(not(windows))]
fn lock_exclusive(file: &File) -> Result<()> {
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(TryLockError::WouldBlock) => Err(Error::Locked),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Na Windowsie blokada zakresu jest „twarda”: zablokowanych bajtów nie przeczyta nikt inny, nawet ten sam proces
/// przez drugi uchwyt. `File::try_lock` blokuje cały plik, więc otwartej bazy nie dałoby się skopiować ani przejrzeć.
/// Jak SQLite blokujemy więc jeden bajt daleko za końcem pliku – działa to jak na Linuksie i macOS: chroni przed
/// drugim otwarciem, nie przed czytaniem. Właściciel blokady czyta i pisze bez ograniczeń (także gdyby plik kiedyś
/// dorósł do tego bajtu). Blokadę zdejmuje zamknięcie uchwytu, także gdy proces zginie.
#[cfg(windows)]
fn lock_exclusive(file: &File) -> Result<()> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    /// `OVERLAPPED` z API Windows: tu tylko przesunięcie początku blokady.
    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: *mut c_void,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LockFileEx(file: *mut c_void, flags: u32, reserved: u32, len_low: u32, len_high: u32, overlapped: *mut Overlapped) -> i32;
    }
    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 1;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 2;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    const LOCK_OFFSET: u64 = 1 << 62;

    let mut overlapped = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: LOCK_OFFSET as u32,
        offset_high: (LOCK_OFFSET >> 32) as u32,
        event: std::ptr::null_mut(),
    };
    // SAFETY: uchwyt należy do żywego `file`; `overlapped` żyje do końca wywołania, a plik jest otwarty bez
    // FILE_FLAG_OVERLAPPED, więc wywołanie jest synchroniczne i system nie sięga do `overlapped` po powrocie.
    let ok = unsafe {
        LockFileEx(file.as_raw_handle(), LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY, 0, 1, 0, &mut overlapped)
    };
    if ok != 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(ERROR_LOCK_VIOLATION) { Err(Error::Locked) } else { Err(e.into()) }
}

/// Nowy plik istnieje trwale dopiero po fsync katalogu, w którym leży (wpis w katalogu).
#[cfg(unix)]
pub(crate) fn sync_parent_dir(path: &Path) -> io::Result<()> {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
pub(crate) fn sync_parent_dir(_path: &Path) -> io::Result<()> {
    Ok(()) // Windows nie pozwala otworzyć katalogu jak pliku; NTFS utrwala metadane sam
}

impl Storage for FileStorage {
    #[cfg(unix)]
    fn read_at(&self, buf: &mut [u8], off: u64) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        self.file.read_exact_at(buf, off)
    }

    #[cfg(unix)]
    fn write_at(&self, buf: &[u8], off: u64) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        self.file.write_all_at(buf, off)
    }

    #[cfg(windows)]
    fn read_at(&self, mut buf: &mut [u8], mut off: u64) -> io::Result<()> {
        use std::os::windows::fs::FileExt;
        while !buf.is_empty() {
            let n = self.file.seek_read(buf, off)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            buf = &mut buf[n..];
            off += n as u64;
        }
        Ok(())
    }

    #[cfg(windows)]
    fn write_at(&self, mut buf: &[u8], mut off: u64) -> io::Result<()> {
        use std::os::windows::fs::FileExt;
        while !buf.is_empty() {
            let n = self.file.seek_write(buf, off)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            buf = &buf[n..];
            off += n as u64;
        }
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        // Na macOS to F_FULLFSYNC (dane naprawdę na nośniku, ~4 ms); zwykły fsync tam nie wystarcza.
        self.file.sync_data()
    }

    fn size(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.file.set_len(len)
    }
}

/// „Plik” w pamięci – baza w pamięci ([`crate::Db::memory`]). Bajty leżą w kawałkach po 1 MiB, więc
/// wzrost nie kopiuje całości (jak `Vec` przy podwojeniu), a nowe kawałki są zerami (`calloc` – system
/// daje strony dopiero przy pierwszym zapisie). `sync` nic nie robi: nie ma czego utrwalać.
pub(crate) struct MemStorage {
    inner: crate::sync::RwLock<Mem>,
}

#[derive(Default)]
struct Mem {
    chunks: Vec<Box<[u8]>>,
    len: u64,
}

const CHUNK: usize = 1 << 20;

impl MemStorage {
    pub fn new() -> MemStorage {
        MemStorage { inner: crate::sync::RwLock::new(Mem::default()) }
    }
}

/// Pętla po kawałkach dla zakresu `off..off + len`: `(numer kawałka, początek w nim, długość, początek w buforze)`.
fn chunk_spans(off: u64, len: usize) -> impl Iterator<Item = (usize, usize, usize, usize)> {
    let mut done = 0;
    std::iter::from_fn(move || {
        if done == len {
            return None;
        }
        let pos = off + done as u64;
        let (idx, start) = ((pos / CHUNK as u64) as usize, (pos % CHUNK as u64) as usize);
        let n = (CHUNK - start).min(len - done);
        let span = (idx, start, n, done);
        done += n;
        Some(span)
    })
}

impl Storage for MemStorage {
    fn in_memory(&self) -> bool {
        true
    }

    fn read_at(&self, buf: &mut [u8], off: u64) -> io::Result<()> {
        let mem = self.inner.read().unwrap_or_else(|e| e.into_inner());
        if off.checked_add(buf.len() as u64).is_none_or(|end| end > mem.len) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        for (idx, start, n, at) in chunk_spans(off, buf.len()) {
            buf[at..at + n].copy_from_slice(&mem.chunks[idx][start..start + n]);
        }
        Ok(())
    }

    fn write_at(&self, buf: &[u8], off: u64) -> io::Result<()> {
        let end = off.checked_add(buf.len() as u64).ok_or(io::ErrorKind::InvalidInput)?;
        let mut mem = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let need = end.div_ceil(CHUNK as u64) as usize;
        while mem.chunks.len() < need {
            mem.chunks.push(vec![0u8; CHUNK].into_boxed_slice());
        }
        for (idx, start, n, at) in chunk_spans(off, buf.len()) {
            mem.chunks[idx][start..start + n].copy_from_slice(&buf[at..at + n]);
        }
        mem.len = mem.len.max(end);
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        Ok(())
    }

    fn size(&self) -> io::Result<u64> {
        Ok(self.inner.read().unwrap_or_else(|e| e.into_inner()).len)
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        let mut mem = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if len < mem.len {
            // skracanie: zbędne kawałki oddajemy, a koniec ostatniego zerujemy (późniejsze wydłużenie
            // ma dać zera, jak w prawdziwym pliku)
            mem.chunks.truncate(len.div_ceil(CHUNK as u64) as usize);
            let tail = (len % CHUNK as u64) as usize;
            if tail != 0
                && let Some(last) = mem.chunks.last_mut()
            {
                last[tail..].fill(0);
            }
        } else {
            let need = len.div_ceil(CHUNK as u64) as usize;
            while mem.chunks.len() < need {
                mem.chunks.push(vec![0u8; CHUNK].into_boxed_slice());
            }
        }
        mem.len = len;
        Ok(())
    }
}

/// Symulowany dysk do testów awarii.
///
/// Każdy plik ma dwie wersje: „bieżącą” (to, co widzi program) i „trwałą” (to, co przetrwa
/// awarię). Zapisy trafiają do bieżącej i na listę niezsynchronizowanych; `sync` utrwala.
/// `crash` buduje nową trwałą wersję: każdy niezsynchronizowany zapis losowo przepada,
/// zostaje albo zostaje tylko jego początek (rozdarty zapis).
#[cfg(test)]
pub(crate) mod sim {
    use std::io;
    use std::sync::{Arc, Mutex};

    use super::Storage;
    use crate::sync::sched::yield_point;

    #[derive(Clone)]
    enum Op {
        Write(u64, Vec<u8>),
        SetLen(u64),
    }

    fn apply(data: &mut Vec<u8>, op: &Op) {
        match op {
            Op::Write(off, bytes) => {
                let (off, end) = (*off as usize, *off as usize + bytes.len());
                if data.len() < end {
                    data.resize(end, 0);
                }
                data[off..end].copy_from_slice(bytes);
            }
            Op::SetLen(len) => data.resize(*len as usize, 0),
        }
    }

    #[derive(Default)]
    struct SimFileState {
        current: Vec<u8>,
        durable: Vec<u8>,
        unsynced: Vec<Op>,
    }

    #[derive(Default)]
    struct DiskState {
        files: Vec<SimFileState>,
        ops: u64,
        crash_at: Option<u64>,
        /// Ile jeszcze `sync` do awarii (0 = nie zaplanowano).
        syncs_left: u64,
        crashed: bool,
    }

    impl DiskState {
        /// Liczy operację zapisu; w zaplanowanym momencie „wyrywa wtyczkę”.
        fn tick(&mut self) -> io::Result<()> {
            if self.crashed {
                return Err(crashed());
            }
            self.ops += 1;
            if self.crash_at == Some(self.ops) {
                self.crashed = true;
                return Err(crashed());
            }
            Ok(())
        }
    }

    fn crashed() -> io::Error {
        io::Error::other("simulated power loss")
    }

    #[derive(Clone, Default)]
    pub struct SimDisk(Arc<Mutex<DiskState>>);

    pub struct SimFile {
        disk: SimDisk,
        idx: usize,
    }

    impl SimDisk {
        pub fn new(files: usize) -> SimDisk {
            let disk = SimDisk::default();
            disk.0.lock().unwrap().files.resize_with(files, Default::default);
            disk
        }

        pub fn file(&self, idx: usize) -> Box<SimFile> {
            Box::new(SimFile { disk: self.clone(), idx })
        }

        /// Liczba operacji zapisu (write/sync/set_len) od początku.
        pub fn ops(&self) -> u64 {
            self.0.lock().unwrap().ops
        }

        /// Czy zasilanie już padło (dalej każda operacja zwraca błąd)?
        pub fn is_down(&self) -> bool {
            self.0.lock().unwrap().crashed
        }

        /// Odwołuje zaplanowaną awarię, która jeszcze nie zaszła.
        pub fn cancel_crash(&self) {
            let mut s = self.0.lock().unwrap();
            (s.crash_at, s.syncs_left) = (None, 0);
        }

        /// Awaria w chwili `n`-tego `sync` od teraz: wszystko jest już zapisane, ale jeszcze nietrwałe.
        pub fn crash_at_sync(&self, n: u64) {
            self.0.lock().unwrap().syncs_left = n;
        }

        /// Awaria przy `n`-tej kolejnej operacji zapisu (licząc od teraz, od 1).
        pub fn crash_after(&self, n: u64) {
            let mut s = self.0.lock().unwrap();
            s.crash_at = Some(s.ops + n);
        }

        /// Odcięcie zasilania: przeżywa tylko to, co trwałe, plus losowy podzbiór
        /// niezsynchronizowanych zapisów (niektóre rozdarte). Potem dysk znów działa.
        pub fn crash(&self, mut seed: u64) {
            let mut rnd = move || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed
            };
            let mut s = self.0.lock().unwrap();
            for f in &mut s.files {
                let mut data = f.durable.clone();
                for op in &f.unsynced {
                    match (rnd() % 3, op) {
                        (0, _) => {}                // zapis przepadł
                        (1, op) => apply(&mut data, op), // zapis dotarł
                        (_, Op::Write(off, bytes)) => {
                            let keep = (rnd() as usize) % (bytes.len() + 1); // rozdarty zapis
                            apply(&mut data, &Op::Write(*off, bytes[..keep].to_vec()));
                        }
                        (_, op) => apply(&mut data, op),
                    }
                }
                f.current = data.clone();
                f.durable = data;
                f.unsynced.clear();
            }
            s.crashed = false;
            (s.crash_at, s.syncs_left) = (None, 0);
        }
    }

    impl Storage for SimFile {
        fn read_at(&self, buf: &mut [u8], off: u64) -> io::Result<()> {
            yield_point();
            let s = self.disk.0.lock().unwrap();
            if s.crashed {
                return Err(crashed());
            }
            let data = &s.files[self.idx].current;
            let (off, end) = (off as usize, off as usize + buf.len());
            if end > data.len() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            buf.copy_from_slice(&data[off..end]);
            Ok(())
        }

        fn write_at(&self, buf: &[u8], off: u64) -> io::Result<()> {
            yield_point();
            let mut s = self.disk.0.lock().unwrap();
            s.tick()?;
            let f = &mut s.files[self.idx];
            let op = Op::Write(off, buf.to_vec());
            apply(&mut f.current, &op);
            f.unsynced.push(op);
            Ok(())
        }

        fn sync(&self) -> io::Result<()> {
            yield_point();
            let mut s = self.disk.0.lock().unwrap();
            if s.syncs_left > 0 {
                s.syncs_left -= 1;
                s.crashed |= s.syncs_left == 0;
            }
            s.tick()?;
            let f = &mut s.files[self.idx];
            f.durable = f.current.clone();
            f.unsynced.clear();
            Ok(())
        }

        fn size(&self) -> io::Result<u64> {
            let s = self.disk.0.lock().unwrap();
            if s.crashed {
                return Err(crashed());
            }
            Ok(s.files[self.idx].current.len() as u64)
        }

        fn set_len(&self, len: u64) -> io::Result<()> {
            yield_point();
            let mut s = self.disk.0.lock().unwrap();
            s.tick()?;
            let f = &mut s.files[self.idx];
            let op = Op::SetLen(len);
            apply(&mut f.current, &op);
            f.unsynced.push(op);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CHUNK, MemStorage, Storage};

    /// Losowe zapisy, odczyty i zmiany długości (także przez granice kawałków) porównane z `Vec<u8>`.
    #[test]
    fn mem_storage_matches_vec() {
        let mem = MemStorage::new();
        let mut model: Vec<u8> = Vec::new();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = |n: u64| {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            x.wrapping_mul(0x2545F4914F6CDD1D) % n
        };
        let span = 3 * CHUNK as u64;
        for step in 0..2_000u64 {
            match rnd(4) {
                0 | 1 => {
                    let off = rnd(span);
                    let len = rnd(10_000) as usize;
                    let bytes: Vec<u8> = (0..len).map(|i| (step as usize + i) as u8 | 1).collect();
                    mem.write_at(&bytes, off).unwrap();
                    let end = off as usize + len;
                    if model.len() < end {
                        model.resize(end, 0);
                    }
                    model[off as usize..end].copy_from_slice(&bytes);
                }
                2 => {
                    let len = rnd(span);
                    mem.set_len(len).unwrap();
                    model.resize(len as usize, 0);
                }
                _ => {
                    let off = rnd(span);
                    let len = rnd(10_000) as usize;
                    let mut buf = vec![0u8; len];
                    let r = mem.read_at(&mut buf, off);
                    if off as usize + len <= model.len() {
                        r.unwrap();
                        assert_eq!(buf, model[off as usize..off as usize + len]);
                    } else {
                        assert_eq!(r.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
                    }
                }
            }
            assert_eq!(mem.size().unwrap(), model.len() as u64);
        }
        // całość na końcu
        let mut all = vec![0u8; model.len()];
        mem.read_at(&mut all, 0).unwrap();
        assert_eq!(all, model);
        assert!(mem.read_at(&mut [0u8; 1], u64::MAX).is_err());
        assert!(mem.write_at(&[1], u64::MAX).is_err());
    }
}
