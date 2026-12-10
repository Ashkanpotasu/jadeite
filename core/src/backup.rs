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
use std::path::{Path, PathBuf};

use crate::crypto::{self, Cipher, Layout};
use crate::error::{Error, Result};
use crate::page::PAGE_SIZE;
use crate::{BackupOptions, Db, Encryption, storage, wal_path};

/// Ile stron zbieramy przed jednym zapisem do pliku.
const BATCH: usize = 256;

pub(crate) fn backup(db: &Db, path: &Path, options: BackupOptions) -> Result<()> {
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
    let file = OpenOptions::new().write(true).create(true).truncate(true).open(partial)?;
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
