//! Kopia zapasowa działającej bazy (backup online).
//!
//! Kopia powstaje ze snapshotu czytelnika (MVCC), więc odpowiada stanowi z jednej chwili,
//! a w tym czasie inni mogą dalej czytać i pisać. Strony są czytane z pominięciem cache,
//! sprawdzane (suma kontrolna, podpis) i zapisywane w postaci wybranej dla kopii – stąd przy
//! okazji można bazę zaszyfrować, odszyfrować albo wymienić klucz danych.
//!
//! Kopia trafia najpierw do pliku `<cel>-partial`, po fsync dostaje docelową nazwę. Przerwana
//! kopia nigdy nie wygląda więc jak gotowa baza. Istniejący plik docelowy nie jest nadpisywany.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use crate::sync::Mutex;

use crate::crypto::{self, Cipher, Layout};
use crate::error::{Error, Result, sql_err};
use crate::page::PAGE_SIZE;
use crate::{BackupOptions, Db, Encryption, interrupt, storage, wal_path};

/// Ile stron zbieramy przed jednym zapisem do pliku.
const BATCH: usize = 256;

/// Cele kopii robionych teraz w tym procesie. Dwie kopie do jednego pliku pisałyby do tego samego `-partial` i dałyby mieszankę
/// dwóch stanów bazy. Pilnowanie w procesie wystarczy: plik bazy i tak może mieć otwarty tylko jeden.
static RUNNING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

struct Target(PathBuf);

impl Target {
    fn claim(path: &Path) -> Result<Target> {
        let mut key = std::path::absolute(path)?;
        if let (Some(dir), Some(name)) = (key.parent(), key.file_name())
            && let Ok(dir) = dir.canonicalize()
        {
            key = dir.join(name);
        }
        if cfg!(any(windows, target_os = "macos")) {
            key = key.to_string_lossy().to_lowercase().into(); // te systemy zwykle nie rozróżniają wielkości liter w nazwach
        }
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if running.contains(&key) {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("another backup to {} is in progress", path.display()),
            )));
        }
        running.push(key.clone());
        Ok(Target(key))
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        RUNNING.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| *k != self.0);
    }
}

/// Ścieżka kopii ograniczona do katalogu serwera `root` (bezwzględnego), jak `JadeiteServer.confine` dla nazw baz:
/// najpierw sam tekst (`..`), potem dowiązania – najgłębszy istniejący przodek musi naprawdę leżeć w katalogu.
pub(crate) fn confine(root: &Path, path: &Path) -> Result<PathBuf> {
    let escape = || sql_err("42501", format!("the path escapes the server directory: {}", path.display()));
    let mut target = PathBuf::new();
    for part in root.join(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                target.pop();
            }
            part => target.push(part),
        }
    }
    if !target.starts_with(root) || target == root {
        return Err(escape());
    }
    let real_root = root.canonicalize()?;
    for file in [&target, &partial_path(&target)] {
        let existing = file.ancestors().find(|p| p.symlink_metadata().is_ok()).ok_or_else(escape)?;
        // błąd = dowiązanie donikąd
        if !existing.canonicalize().is_ok_and(|real| real.starts_with(&real_root)) {
            return Err(escape());
        }
    }
    Ok(target)
}

pub(crate) fn backup(db: &Db, path: &Path, options: BackupOptions) -> Result<()> {
    let _target = Target::claim(path)?; // przed sprawdzeniem, czy plik istnieje: trzymany aż do zmiany nazwy
    for p in [path.to_path_buf(), wal_path(path)] {
        if p.exists() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("backup target {} already exists", p.display()),
            )));
        }
    }
    let pager = &db.pager;
    // Kopia z tym samym szyfrowaniem zapamiętuje linię bazy (do odtwarzania z archiwum WAL), więc baza
    // musi ją mieć zapisaną; kopia z innym szyfrowaniem dostaje nową – ramki archiwum do niej nie pasują.
    let same = matches!(options.encryption, Encryption::Same);
    if same {
        pager.ensure_lineage()?;
    }
    let lineage = if same { None } else { Some(crate::pager::random_lineage()?) };
    // Postać stron w kopii i jej blok klucza.
    let fresh;
    let (layout, key_block) = match options.encryption {
        Encryption::Same => (pager.layout(), pager.key_block()),
        Encryption::None => (&Layout::Plain, None),
        Encryption::Password(password) => {
            let cipher = Cipher::generate()?;
            let block = cipher.key_block(&password)?; // wolne (Argon2id) – przed snapshotem
            fresh = Layout::Encrypted(Box::new(cipher));
            (&fresh, Some(block))
        }
    };
    let partial = partial_path(path);
    let result = write_copy(db, &partial, layout, key_block.as_deref(), lineage).and_then(|()| {
        std::fs::rename(&partial, path)?;
        Ok(storage::sync_parent_dir(path)?)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

pub(crate) fn partial_path(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push("-partial");
    PathBuf::from(p)
}

fn write_copy(db: &Db, partial: &Path, layout: &Layout, key_block: Option<&[u8; PAGE_SIZE]>, lineage: Option<u64>) -> Result<()> {
    // Pozostałość po przerwanej kopii jest zastępowana.
    let file = OpenOptions::new().write(true).create(true).truncate(true).open(partial).map_err(|e| {
        Error::Io(io::Error::new(e.kind(), format!("cannot create {}: {e}", partial.display())))
    })?;
    let page_len = layout.page_len();
    if let Some(block) = key_block {
        // dwie kopie bloku klucza, jak w pliku bazy
        write_all_at(&file, &[&block[..], &block[..]].concat(), 0)?;
    }
    let snapshot = db.pager.snapshot();
    let mut batch = Vec::with_capacity(BATCH * page_len);
    let mut batch_start = 0;
    let mut out = vec![0u8; page_len];
    // Nagłówek z numerem ostatniej transakcji snapshotu (w pliku bywa starszy – patrz `Header::commit`).
    let mut header = *snapshot.header();
    if let Some(l) = lineage {
        header.lineage = l;
    }
    let mut header_page = Box::new([0u8; PAGE_SIZE]);
    header.encode(&mut header_page);
    snapshot.each_page(|id, page| {
        interrupt::check()?; // `BACKUP TO` da się anulować jak każdą instrukcję
        if batch.is_empty() {
            batch_start = id;
        }
        layout.encode(id, if id == 0 { &header_page } else { page }, &mut out)?;
        batch.extend_from_slice(&out);
        if batch.len() == BATCH * page_len {
            write_all_at(&file, &batch, crypto::page_offset(page_len, batch_start))?;
            batch.clear();
        }
        Ok(())
    })?;
    if !batch.is_empty() {
        write_all_at(&file, &batch, crypto::page_offset(page_len, batch_start))?;
    }
    drop(snapshot);
    file.sync_all()?;
    Ok(())
}

fn write_all_at(file: &File, buf: &[u8], off: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.write_all_at(buf, off)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let (mut buf, mut off) = (buf, off);
        while !buf.is_empty() {
            let n = file.seek_write(buf, off)?;
            buf = &buf[n..];
            off += n as u64;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confined_paths_stay_in_the_server_directory() {
        let base = std::env::temp_dir().join(format!("jadeite-confine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("server");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(base.join("server-other")).unwrap();
        let ok = |p: &str| confine(&root, Path::new(p)).unwrap();
        assert_eq!(ok("a.jdt"), root.join("a.jdt"));
        assert_eq!(ok("./sub/../sub/a.jdt"), root.join("sub").join("a.jdt"));
        assert_eq!(ok("new/a.jdt"), root.join("new").join("a.jdt"));
        assert_eq!(confine(&root, &root.join("a.jdt")).unwrap(), root.join("a.jdt"));
        let outside = base.join("evil.jdt");
        for p in ["../evil.jdt", "sub/../../evil.jdt", "../server-other/a.jdt", ".", "", "sub/..", outside.to_str().unwrap()] {
            assert_eq!(confine(&root, Path::new(p)).unwrap_err().sqlstate(), "42501", "{p}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&base, root.join("link")).unwrap();
            symlink(base.join("missing"), root.join("dangling.jdt")).unwrap();
            symlink(base.join("missing"), root.join("b.jdt-partial")).unwrap();
            symlink(root.join("sub"), root.join("inside")).unwrap();
            for p in ["link/evil.jdt", "link/new/evil.jdt", "dangling.jdt", "b.jdt"] {
                assert_eq!(confine(&root, Path::new(p)).unwrap_err().sqlstate(), "42501", "{p}");
            }
            ok("inside/a.jdt");
        }
        std::fs::remove_dir_all(&base).unwrap();
    }
}
