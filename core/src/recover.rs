//! Offline recovery of damaged Jadeite database files (`.jdt`, step `29d`).
//!
//! Creates a brand-new verified database file without modifying the damaged source file or its WAL.
//! Tolerant traversal salvages surviving key-value entries, SQL catalog metadata, and table rows,
//! and rebuilds every secondary index (B-tree, `UNIQUE`, GIN, GiST, HNSW) from scratch.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use crate::sync::atomic::{AtomicU64, Ordering};

use crate::btree;
use crate::crypto::{self, Cipher, Layout, Password};
use crate::error::{Error, Result};
use crate::page::{OFF_TYPE, PAGE_SIZE, PageBuf, PageId, PageMap, PageType, get_u64};
use crate::pager::{Header, read_key_block};
use crate::storage::{FileStorage, Storage, sync_parent_dir};
use crate::{Db, Encryption, Options, SyncMode, wal, wal_path};

/// Maximum number of individual warning messages kept in [`Recovered::warnings`].
const MAX_WARNINGS: usize = 1000;
/// Number of KV entries committed per batch transaction during recovery.
const KV_BATCH: usize = 1024;
/// Byte budget per batch transaction during recovery (avoids OOM on large BLOB values).
const BATCH_BYTES: usize = 16 * 1024 * 1024;
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

/// Options for [`recover`].
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct RecoverOptions {
    /// Password for the source database file when it is encrypted.
    pub password: Option<Password>,
    /// Encryption mode for the recovered target file. Defaults to [`Encryption::Same`].
    pub encryption: Encryption,
}

impl Default for RecoverOptions {
    fn default() -> RecoverOptions {
        RecoverOptions::new()
    }
}

impl RecoverOptions {
    /// Creates default recovery options (unencrypted source, target keeps source encryption).
    pub fn new() -> RecoverOptions {
        RecoverOptions { password: None, encryption: Encryption::Same }
    }

    /// Sets the password used to unlock an encrypted source database.
    #[must_use]
    pub fn password(mut self, password: impl Into<Password>) -> RecoverOptions {
        self.password = Some(password.into());
        self
    }

    /// Sets the encryption mode for the recovered target database.
    #[must_use]
    pub fn encryption(mut self, encryption: Encryption) -> RecoverOptions {
        self.encryption = encryption;
        self
    }
}

/// Summary returned by [`recover`].
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recovered {
    /// Number of SQL tables recovered (including partitioned parent tables).
    pub tables: u64,
    /// Number of SQL table rows recovered.
    pub rows: u64,
    /// Number of SQL table rows skipped because their cells, overflow chains, or encoding were damaged.
    pub rows_skipped: u64,
    /// Number of key-value entries recovered (`Db::put`/`Db::get`).
    pub kv_entries: u64,
    /// Number of key-value entries skipped due to corruption.
    pub kv_skipped: u64,
    /// Number of unique damaged pages encountered in the source file.
    pub damaged_pages: u64,
    /// Human-readable warnings describing any data loss, fallback scans, or dropped/rebuilt objects.
    pub warnings: Vec<String>,
}

impl Recovered {
    /// Dopisuje ostrzeżenie z limitem [`MAX_WARNINGS`], żeby ogromne uszkodzenia nie zjadły pamięci.
    pub(crate) fn warn(&mut self, msg: impl Into<String>) {
        if self.warnings.len() < MAX_WARNINGS {
            self.warnings.push(msg.into());
        } else if self.warnings.len() == MAX_WARNINGS {
            self.warnings.push("further warnings omitted".into());
        }
    }
}

/// Co wiadomo o drzewie klucz–wartość źródła po jego przejściu.
#[derive(Default)]
pub(crate) struct KvTree {
    pub visited: HashSet<PageId>,
    /// Drzewo straciło węzeł albo nie wiadomo, gdzie się zaczyna.
    pub open: bool,
}

/// Obraz uszkodzonego pliku źródłowego (tylko do odczytu) z opcjonalną nakładką poprawnych ramek WAL.
pub(crate) struct SourceImage {
    file: FileStorage,
    wal: Option<FileStorage>,
    layout: Layout,
    wal_pages: PageMap<u64>,
    physical_pages: u64,
    pub(crate) header: Option<Header>,
    damaged: HashSet<PageId>,
}

impl SourceImage {
    fn open(source: &Path, password: Option<&Password>, stats: &mut Recovered) -> Result<SourceImage> {
        if !source.exists() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("source database {} does not exist", source.display()),
            )));
        }
        let file = FileStorage::open_read(source)?;
        let size = file.size()?;
        let wal_file_path = wal_path(source);
        let mut wal_file_opt = None;
        let mut wal_key_block: Option<PageBuf> = None;
        let mut wal_page_len: Option<usize> = None;
        if wal_file_path.exists() {
            match FileStorage::open_read(&wal_file_path) {
                Ok(wf) => {
                    if let Ok((kb, pl)) = wal::scan_key_block(&wf) {
                        wal_key_block = kb;
                        wal_page_len = pl;
                    }
                    wal_file_opt = Some(wf);
                }
                Err(e) => stats.warn(format!("could not open WAL file: {e}")),
            }
        }

        let mut key_buf = Box::new([0u8; PAGE_SIZE]);
        let (encrypted, key_from_wal) = if let Some(kb) = wal_key_block {
            *key_buf = kb;
            (true, true)
        } else {
            (read_key_block(&file, &mut key_buf)?, false)
        };
        if !encrypted {
            if wal_page_len == Some(crypto::SEALED_PAGE) {
                return Err(Error::Corruption("encrypted database key block is damaged".into()));
            }
            if password.is_some() {
                return Err(Error::NotEncrypted);
            }
        }
        let layout = if encrypted {
            if key_from_wal {
                stats.warn("using committed encryption key block from WAL");
            }
            Layout::Encrypted(Box::new(Cipher::unlock(&key_buf, password)?))
        } else {
            Layout::Plain
        };
        let page_len = layout.page_len();
        let data_bytes = if encrypted { size.saturating_sub(crypto::page_offset(page_len, 0)) } else { size };
        let physical_pages = data_bytes / page_len as u64;

        let mut wal = None;
        let mut wal_pages = PageMap::default();
        if let Some(wf) = wal_file_opt {
            match wal::scan_committed(&wf, page_len) {
                Ok((pages, had_damage)) => {
                    if had_damage {
                        stats.warn("WAL file was damaged; only the intact committed prefix was applied");
                    }
                    wal_pages = pages;
                    wal = Some(wf);
                }
                Err(e) => stats.warn(format!("could not read WAL file: {e}")),
            }
        }
        let mut img = SourceImage {
            file,
            wal,
            layout,
            wal_pages,
            physical_pages,
            header: None,
            damaged: HashSet::new(),
        };

        // Odczytaj stronę 0 (nagłówek bazy) – jeśli jest uszkodzona, SQL przejdzie do awaryjnego skanu pliku.
        let mut hdr_buf = Box::new([0u8; PAGE_SIZE]);
        match img.read_page(0, &mut hdr_buf) {
            Ok(()) => match Header::decode(&hdr_buf) {
                Ok(h) => {
                    img.header = Some(h);
                }
                Err(e) => {
                    img.damaged.insert(0);
                    stats.warn(format!("header page 0 is invalid ({e}); using fallback catalog scan"));
                }
            },
            Err(e) => {
                img.damaged.insert(0);
                stats.warn(format!("header page 0 is unreadable ({e}); using fallback catalog scan"));
            }
        }
        Ok(img)
    }

    pub(crate) fn is_encrypted(&self) -> bool {
        matches!(self.layout, Layout::Encrypted(_))
    }

    pub(crate) fn has_data_pages(&self) -> bool {
        self.physical_pages > 1 || self.wal_pages.keys().any(|&id| id > 0)
    }

    pub(crate) fn scan_page_ids(&self) -> Vec<PageId> {
        // za końcem według nagłówka leżą tylko strony transakcji, której nikt nie zatwierdził
        let end = self.header.map_or(u64::MAX, |h| h.page_count);
        let mut ids: Vec<PageId> = (1..self.physical_pages.min(end)).collect();
        for &id in self.wal_pages.keys() {
            if id >= self.physical_pages && id != 0 && id < end {
                ids.push(id);
            }
        }
        ids
    }

    pub(crate) fn damaged_count(&self) -> usize {
        self.damaged.len()
    }

    /// Czyta stronę (najpierw z zatwierdzonej ramki WAL, w razie błędu z pliku głównego).
    /// Błąd (lub zła suma CRC32C) oznacza uszkodzoną lub brakującą stronę i dopisuje `id` do zbioru `damaged`.
    pub(crate) fn read_page(&mut self, id: PageId, dst: &mut PageBuf) -> Result<()> {
        if let Some(&wal_off) = self.wal_pages.get(&id)
            && let Some(wf) = &self.wal
            && self.layout.read(wf, wal_off, id, dst).is_ok()
            && crate::page::verify(dst, id)
        {
            return Ok(());
        }
        if id >= self.physical_pages {
            self.damaged.insert(id);
            return Err(Error::Corruption(format!("page {id} is beyond end of file")));
        }
        let off = crypto::page_offset(self.layout.page_len(), id);
        match self.layout.read(&self.file, off, id, dst) {
            Ok(()) if crate::page::verify(dst, id) => Ok(()),
            Ok(()) => {
                self.damaged.insert(id);
                Err(Error::Corruption(format!("page {id} checksum mismatch")))
            }
            Err(e) => {
                self.damaged.insert(id);
                Err(e)
            }
        }
    }

    /// Próba odczytu strony dla spekulacyjnego skanu awaryjnego: rejestruje uszkodzenie tylko dla stron fizycznych pliku.
    pub(crate) fn try_read_for_scan(&mut self, id: PageId, dst: &mut PageBuf) -> Result<()> {
        if let Some(&wal_off) = self.wal_pages.get(&id)
            && let Some(wf) = &self.wal
            && self.layout.read(wf, wal_off, id, dst).is_ok()
            && crate::page::verify(dst, id)
        {
            return Ok(());
        }
        if id >= self.physical_pages {
            return Err(Error::Corruption(format!("page {id} is beyond end of file")));
        }
        let off = crypto::page_offset(self.layout.page_len(), id);
        match self.layout.read(&self.file, off, id, dst) {
            Ok(()) if crate::page::verify(dst, id) => Ok(()),
            Ok(()) => {
                self.damaged.insert(id);
                Err(Error::Corruption(format!("page {id} checksum mismatch")))
            }
            Err(e) => {
                self.damaged.insert(id);
                Err(e)
            }
        }
    }

    /// Odpornie zbiera strony z listy wolnych (żeby skan awaryjny nie wskrzeszał usuniętych liści katalogu).
    pub(crate) fn freelist_pages(&mut self) -> HashSet<PageId> {
        let mut out = HashSet::new();
        let Some(h) = self.header else { return out };
        let mut id = h.freelist_head;
        let mut buf = Box::new([0u8; PAGE_SIZE]);
        while id != 0 && out.insert(id) {
            if self.read_page(id, &mut buf).is_err() || buf[OFF_TYPE] != PageType::FreeList as u8 {
                break;
            }
            id = get_u64(&*buf, 8);
        }
        out
    }
}

/// Recovers surviving key-value entries, SQL schema, and table rows from a damaged database file
/// at `source` into a brand-new, integrity-checked database file at `target`.
///
/// The source file and its WAL file are opened read-only and are never modified.
/// Fails with `AlreadyExists` if `target` or its WAL file already exists.
/// Secondary indexes (B-tree, `UNIQUE`, GIN, GiST, HNSW) are rebuilt from scratch from surviving rows.
pub fn recover(source: impl AsRef<Path>, target: impl AsRef<Path>, options: RecoverOptions) -> Result<Recovered> {
    let source = source.as_ref();
    let target = target.as_ref();
    for p in [target.to_path_buf(), wal_path(target)] {
        if p.exists() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("recovery target {} already exists", p.display()),
            )));
        }
    }

    let mut stats = Recovered::default();
    let mut img = SourceImage::open(source, options.password.as_ref(), &mut stats)?;

    let target_opts = match options.encryption {
        Encryption::Same => {
            if img.is_encrypted() {
                let pw = options.password.clone().ok_or(Error::WrongPassword)?;
                Options::new().password(pw).sync(SyncMode::Normal)
            } else {
                Options::new().sync(SyncMode::Normal)
            }
        }
        Encryption::None => Options::new().sync(SyncMode::Normal),
        Encryption::Password(pw) => Options::new().password(pw).sync(SyncMode::Normal),
    };

    let partial = unique_temp_path(target, source);
    let partial_wal = wal_path(&partial);

    let result = (|| {
        let db = Db::open_with(&partial, target_opts)?;

        // 1. Odzyskaj drzewo klucz-wartość (gdy nagłówek podaje korzeń).
        let mut kv = KvTree::default();
        match img.header.map(|h| h.root) {
            Some(0) => {}
            Some(kv_root) => {
                let mut batch: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(KV_BATCH);
                let mut batch_bytes = 0usize;
                let mut flush_err: Option<Error> = None;
                let mut kv_entries = 0u64;
                let walk = btree::walk_tolerant(
                    kv_root,
                    &mut |id, dst| img.read_page(id, dst),
                    &mut |k, v| {
                        if flush_err.is_some() {
                            return;
                        }
                        batch_bytes = batch_bytes.saturating_add(k.len()).saturating_add(v.len());
                        batch.push((k, v));
                        if batch.len() >= KV_BATCH || batch_bytes >= BATCH_BYTES {
                            let r = (|| {
                                let mut tx = db.begin()?;
                                for (bk, bv) in batch.drain(..) {
                                    tx.put(&bk, &bv)?;
                                    kv_entries += 1;
                                }
                                tx.commit()
                            })();
                            batch_bytes = 0;
                            if let Err(e) = r {
                                flush_err = Some(e);
                            }
                        }
                    },
                    &mut kv.visited,
                );
                kv.open = walk.lost_subtree;
                if let Some(e) = flush_err {
                    return Err(e);
                }
                if !batch.is_empty() {
                    let mut tx = db.begin()?;
                    for (bk, bv) in batch.drain(..) {
                        tx.put(&bk, &bv)?;
                        kv_entries += 1;
                    }
                    tx.commit()?;
                }
                stats.kv_entries = kv_entries;
                stats.kv_skipped = walk.skipped_entries;
                if walk.damaged_pages > 0 || walk.skipped_entries > 0 {
                    stats.warn(format!(
                        "key-value tree had {} damaged page(s) and {} skipped entr{}",
                        walk.damaged_pages,
                        walk.skipped_entries,
                        if walk.skipped_entries == 1 { "y" } else { "ies" }
                    ));
                }
            }
            None => {
                kv.open = true;
                stats.warn("key-value root is unknown because header page 0 is damaged; its entries are searched for in the whole file");
            }
        }

        // 2. Odzyskaj katalog SQL, tabele, wiersze oraz przebuduj wszystkie indeksy.
        crate::sql::recover::recover_sql(&mut img, &db, &kv, &mut stats)?;

        stats.damaged_pages = img.damaged_count() as u64;

        // 3. Gwarancja: odzyskany plik musi przejść pełną weryfikację spójności.
        db.check_integrity()?;
        db.close()?;
        let _ = fs::remove_file(&partial_wal);
        fs::rename(&partial, target)?;
        sync_parent_dir(target)?;
        Ok(stats)
    })();

    if result.is_err() {
        let _ = fs::remove_file(&partial);
        let _ = fs::remove_file(&partial_wal);
    }
    result
}

/// Zwraca unikalną ścieżkę tymczasową w katalogu `target`, która nigdy nie koliduje z plikiem źródłowym ani jego WAL-em.
fn unique_temp_path(target: &Path, source: &Path) -> PathBuf {
    let src_abs = std::path::absolute(source).ok();
    let src_wal_abs = std::path::absolute(wal_path(source)).ok();
    let pid = std::process::id();
    loop {
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let mut s = target.as_os_str().to_owned();
        s.push(format!("-recover-{pid}-{seq:x}.tmp"));
        let candidate = PathBuf::from(s);
        let cand_wal = wal_path(&candidate);
        let cand_abs = std::path::absolute(&candidate).ok();
        let cand_wal_abs = std::path::absolute(&cand_wal).ok();
        let collides_src = (cand_abs.is_some() && (cand_abs == src_abs || cand_abs == src_wal_abs))
            || (cand_wal_abs.is_some() && (cand_wal_abs == src_abs || cand_wal_abs == src_wal_abs));
        if !collides_src && !candidate.exists() && !cand_wal.exists() {
            return candidate;
        }
    }
}
