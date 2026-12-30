//! Pliki tymczasowe na dane, które nie mieszczą się w pamięci (`sql::spill`, `blob`).

use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::path::PathBuf;

use crate::error::{Error, Result};
use crate::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(1);

/// Tworzy pusty plik `jadeite-<kind>-<pid>-<numer>.tmp` w katalogu tymczasowym, dostępny tylko dla właściciela.
///
/// System kasuje go sam, gdy proces się kończy, nawet zabity: na Uniksie plik traci nazwę od razu (dane żyją, póki jest otwarty),
/// a na Windowsie ma znacznik „usuń przy zamknięciu”. Testy jednostkowe zaglądają do pliku po nazwie, więc im zostaje.
pub(crate) fn create(kind: &str) -> Result<(File, PathBuf)> {
    let (dir, pid) = (std::env::temp_dir(), std::process::id());
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0400_0000); // FILE_FLAG_DELETE_ON_CLOSE
    loop {
        let path = dir.join(format!("jadeite-{kind}-{pid}-{:x}.tmp", NEXT.fetch_add(1, Ordering::Relaxed)));
        match options.open(&path) {
            Ok(file) => {
                if cfg!(all(unix, not(test))) {
                    let _ = std::fs::remove_file(&path);
                }
                return Ok((file, path));
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(Error::Io(e)),
        }
    }
}
