//! Pliki tymczasowe na dane, które nie mieszczą się w pamięci (`sql::spill`, `blob`).

use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::{Error, Result};
use crate::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(1);

/// Czy ten proces posprzątał już po zabitych (`sweep`).
static SWEPT: AtomicBool = AtomicBool::new(false);

/// Młodszy pusty plik może właśnie powstawać w innym procesie.
const STALE: Duration = Duration::from_secs(3600);

/// Tworzy pusty plik `jadeite-<kind>-<pid>-<numer>.tmp` w katalogu tymczasowym, dostępny tylko dla właściciela.
///
/// System kasuje go sam, gdy proces się kończy, nawet zabity: na Uniksie plik traci nazwę od razu (dane żyją, póki jest otwarty),
/// a na Windowsie ma znacznik „usuń przy zamknięciu”. Testy jednostkowe zaglądają do pliku po nazwie, więc im zostaje.
/// Na Uniksie zabicie między utworzeniem a skasowaniem nazwy zostawia pusty plik; usuwa go później `sweep` z innego procesu.
pub(crate) fn create(kind: &str) -> Result<(File, PathBuf)> {
    let (dir, pid) = (std::env::temp_dir(), std::process::id());
    if cfg!(unix) && !SWEPT.swap(true, Ordering::Relaxed) {
        sweep(&dir);
    }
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

/// Usuwa puste pliki tymczasowe zostawione przez zabite procesy. Rusza tylko zwykłe, puste pliki o naszej nazwie, starsze niż
/// `STALE`, a błędy pomija: sprzątanie nie może zepsuć zapytania. Żywemu procesowi nie szkodzi, bo na Uniksie otwarty plik działa bez nazwy.
fn sweep(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(is_ours) {
            continue;
        }
        // `DirEntry::metadata` nie idzie za dowiązaniem, więc cudzy link o takiej nazwie nie jest „zwykłym plikiem”.
        let Ok(meta) = entry.metadata() else { continue };
        let old = meta.modified().ok().and_then(|m| m.elapsed().ok()).is_some_and(|age| age > STALE);
        if meta.is_file() && meta.len() == 0 && old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Czy to nazwa nadana przez `create`: `jadeite-<spill|blob>-<pid>-<numer szesnastkowo>.tmp`.
fn is_ours(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("jadeite-").and_then(|n| n.strip_suffix(".tmp")) else { return false };
    let mut parts = rest.split('-');
    let (kind, pid, number) = (parts.next(), parts.next(), parts.next());
    matches!(kind, Some("spill" | "blob"))
        && pid.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_hexdigit()))
        && parts.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn sweep_removes_only_old_empty_files_of_ours() {
        let dir = std::env::temp_dir().join(format!("jadeite-sweep-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let put = |name: &str, content: &str, age: u64| {
            let path = dir.join(name);
            std::fs::write(&path, content).unwrap();
            let file = OpenOptions::new().write(true).open(&path).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        };
        let old = 2 * STALE.as_secs();
        put("jadeite-spill-123-1.tmp", "", old);
        put("jadeite-blob-4567-ff.tmp", "", old);
        let kept = [
            ("jadeite-spill-123-2.tmp", "", 60),     // świeży: może właśnie powstaje
            ("jadeite-spill-123-3.tmp", "x", old),   // z danymi
            ("jadeite-other-123-4.tmp", "", old),    // nie nasz rodzaj
            ("jadeite-spill-abc-5.tmp", "", old),    // to nie numer procesu
            ("jadeite-spill-123.tmp", "", old),
            ("jadeite-spill-123-6-7.tmp", "", old),
            ("jadeite-spill-123-.tmp", "", old),
            ("jadeite-spill-123-8.tmp.bak", "", old),
            ("my-jadeite-spill-123-9.tmp", "", old),
            ("other.tmp", "", old),
        ];
        for (name, content, age) in kept {
            put(name, content, age);
        }
        std::fs::create_dir(dir.join("jadeite-spill-123-a.tmp")).unwrap();

        sweep(&dir);

        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        let mut expected: Vec<String> = kept.iter().map(|(name, ..)| (*name).to_string()).collect();
        expected.push("jadeite-spill-123-a.tmp".to_string());
        expected.sort();
        assert_eq!(left, expected);
        sweep(&dir.join("missing")); // brak katalogu nie jest błędem
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn created_names_are_recognized() {
        let (file, path) = create("spill").unwrap();
        assert!(is_ours(path.file_name().unwrap().to_str().unwrap()));
        drop(file);
        let _ = std::fs::remove_file(path);
    }
}
