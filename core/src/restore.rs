//! Odtwarzanie do chwili (point-in-time recovery, PITR, faza 8e).
//!
//! Kopia zapasowa (`backup_to`) zapamiętuje w nagłówku numer ostatniej transakcji i linię bazy.
//! Baza z [`Options::wal_archive`](crate::Options::wal_archive) przed każdym czyszczeniem WAL-a
//! kopiuje jego zatwierdzone ramki do katalogu archiwum (segmenty `*.jdtwal`, `wal.rs`). Odtworzenie
//! = kopia zapasowa + ramki kolejnych transakcji z archiwum, aż do wybranego celu ([`Until`]).
//!
//! WAL trzyma pełne obrazy stron, więc „zastosowanie transakcji” to zapis jej stron w nowym pliku
//! (strony zaszyfrowanej bazy są przepisywane bez ponownego szyfrowania). Wynik powstaje w
//! `<cel>-partial` i dopiero po fsync dostaje docelową nazwę – przerwane odtwarzanie nie zostawia
//! pliku, który wygląda na gotową bazę. Odtworzona baza dostaje nową linię: jej dalsze segmenty
//! nie pomieszają się z segmentami bazy, z której powstała (jak „timeline” w PostgreSQL).

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::crypto::{self, Cipher, KEY_PAGE, Layout, Password};
use crate::error::{Error, Result};
use crate::page::{PAGE_SIZE, PageId, verify};
use crate::pager::{Header, point_name};
use crate::storage::{FileStorage, Storage, sync_parent_dir};
use crate::wal::{FLAG_COMMIT, FLAG_POINT, POINT_PAGE, SEGMENT_EXT, SEGMENT_HDR, Segment, SegmentFrames};

/// Target point for point-in-time recovery.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum Until {
    /// Apply all transactions from the archive.
    #[default]
    Latest,
    /// Stop at the last transaction committed at or before this time.
    Time(SystemTime),
    /// Stop after applying this commit number (inclusive; see [`Db::last_commit`](crate::Db::last_commit)).
    Commit(u64),
    /// Stop before the transaction that created the named restore point (`SELECT pg_create_restore_point('name')`).
    /// When multiple restore points share the name, the first one after the backup is used.
    Point(String),
}

/// Options for [`restore`].
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct RestoreOptions {
    /// Starting backup file produced by [`Db::backup_to`](crate::Db::backup_to) or [`Db::backup_with`](crate::Db::backup_with).
    pub backup: PathBuf,
    /// WAL archive directory configured via [`Options::wal_archive`](crate::Options::wal_archive).
    pub archive: PathBuf,
    /// Recovery target. Defaults to [`Until::Latest`].
    pub until: Until,
    /// Password for the backup file when it is encrypted.
    pub password: Option<Password>,
}

impl RestoreOptions {
    /// Creates restore options from a backup file and WAL archive directory.
    pub fn new(backup: impl Into<PathBuf>, archive: impl Into<PathBuf>) -> RestoreOptions {
        RestoreOptions {
            backup: backup.into(),
            archive: archive.into(),
            until: Until::Latest,
            password: None,
        }
    }

    /// Sets the recovery target.
    #[must_use]
    pub fn until(mut self, until: Until) -> RestoreOptions {
        self.until = until;
        self
    }

    /// Sets the password for an encrypted backup file.
    #[must_use]
    pub fn password(mut self, password: impl Into<Password>) -> RestoreOptions {
        self.password = Some(password.into());
        self
    }
}

/// Summary returned by [`restore`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    /// Commit number of the last transaction in the restored database (see [`Db::last_commit`](crate::Db::last_commit)).
    pub commit: u64,
    /// Commit timestamp of the last applied transaction, or `None` if no archived transactions were applied.
    pub time: Option<SystemTime>,
    /// Number of transactions replayed from the WAL archive.
    pub applied: u64,
}

/// Restores a database from a backup and WAL archive up to `options.until` into a new file at `target`.
///
/// Fails with `AlreadyExists` if `target` or its WAL file already exists, `NotFound` if the archive
/// has a gap or ends before the requested target, and [`Error::Corruption`] if a segment is damaged.
pub fn restore(target: impl AsRef<Path>, options: RestoreOptions) -> Result<Restored> {
    let target = target.as_ref();
    for p in [target.to_path_buf(), crate::wal_path(target)] {
        if p.exists() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("restore target {} already exists", p.display()),
            )));
        }
    }
    let (layout, header) = read_backup(&options.backup, options.password.as_ref())?;
    let segments = segments(&options.archive, header.lineage, layout.page_len(), header.commit)?;
    let partial = crate::backup::partial_path(target);
    let result = (|| {
        fs::copy(&options.backup, &partial)?;
        let out = FileStorage::open(&partial, false)?;
        let restored = replay(&out, &layout, &header, &segments, &options.until)?;
        // nagłówek: numer ostatniej transakcji i nowa linia
        let mut buf = Box::new([0u8; PAGE_SIZE]);
        layout.read(&out, crypto::page_offset(layout.page_len(), 0), 0, &mut buf)?;
        let mut h = Header::decode(&buf)?;
        h.commit = restored.commit;
        h.lineage = crate::pager::random_lineage()?;
        h.encode(&mut buf);
        let mut raw = vec![0u8; layout.page_len()];
        layout.encode(0, &buf, &mut raw)?;
        crypto::write_raw(&out, 0, &raw)?;
        let target_len = crypto::page_offset(layout.page_len(), h.page_count);
        if out.size()? > target_len {
            out.set_len(target_len)?;
        }
        out.sync()?;
        drop(out);
        fs::rename(&partial, target)?;
        sync_parent_dir(target)?;
        Ok(restored)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

/// Removes archived WAL segments that are no longer needed to restore from `backup` or any newer backup of the same lineage.
/// Segments belonging to other lineages are preserved. Returns the number of deleted files.
pub fn prune_archive(archive: impl AsRef<Path>, backup: impl AsRef<Path>, password: Option<Password>) -> Result<u64> {
    let (_, header) = read_backup(backup.as_ref(), password.as_ref())?;
    let mut removed = 0;
    for (path, s) in list(archive.as_ref())? {
        if s.lineage == header.lineage && s.last <= header.commit {
            fs::remove_file(&path)?;
            removed += 1;
        }
    }
    if removed > 0 {
        sync_parent_dir(&archive.as_ref().join("x"))?;
    }
    Ok(removed)
}

/// Postać stron i nagłówek kopii zapasowej.
fn read_backup(path: &Path, password: Option<&Password>) -> Result<(Layout, Header)> {
    let file = FileStorage::open_read(path)?;
    let mut buf = Box::new([0u8; PAGE_SIZE]);
    let encrypted = file.size()? >= 2 * PAGE_SIZE as u64 && {
        file.read_at(&mut buf[..], 0)?;
        crypto::is_key_block(&buf)
    };
    let layout = if encrypted { Layout::Encrypted(Box::new(Cipher::unlock(&buf, password)?)) } else { Layout::Plain };
    if file.size()? < crypto::page_offset(layout.page_len(), 1) {
        return Err(Error::Corruption("file too short to be a database".into()));
    }
    layout.read(&file, crypto::page_offset(layout.page_len(), 0), 0, &mut buf)?;
    let header = Header::decode(&buf)?;
    if header.lineage == 0 {
        return Err(Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has no position in the WAL archive (made by a version before format 17)", path.display()),
        )));
    }
    Ok((layout, header))
}

/// Segmenty w katalogu (ścieżka, nagłówek); pliki o innej nazwie są pomijane.
fn list(dir: &Path) -> Result<Vec<(PathBuf, Segment)>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some(SEGMENT_EXT) {
            continue;
        }
        let mut h = [0u8; SEGMENT_HDR];
        fs::File::open(&path)?.read_exact(&mut h).map_err(|_| corrupt(&path, "short segment header"))?;
        let s = Segment::parse(&h).ok_or_else(|| corrupt(&path, "bad segment header"))?;
        out.push((path, s));
    }
    out.sort_by_key(|(p, s)| (s.lineage, s.first, s.last, p.clone()));
    Ok(out)
}

fn corrupt(path: &Path, what: &str) -> Error {
    Error::Corruption(format!("WAL archive segment {}: {what}", path.display()))
}

/// Segmenty linii kopii z transakcjami nowszymi niż `from`, rosnąco.
fn segments(dir: &Path, lineage: u64, page_len: usize, from: u64) -> Result<Vec<(PathBuf, Segment)>> {
    let mut out = Vec::new();
    for (path, s) in list(dir)? {
        if s.lineage != lineage || s.last < from {
            continue;
        }
        if s.page_len != page_len {
            return Err(corrupt(&path, "page size differs from the backup (other encryption)"));
        }
        out.push((path, s));
    }
    Ok(out)
}

/// Transakcja z segmentu: ramki stron i punkty przywracania.
struct Tx {
    pages: Vec<(PageId, Vec<u8>)>,
    points: Vec<String>,
    number: u64,
    time: i64,
}

fn replay(out: &dyn Storage, layout: &Layout, backup: &Header, segments: &[(PathBuf, Segment)], until: &Until) -> Result<Restored> {
    let mut cur = backup.commit;
    let (mut time, mut applied) = (None, 0);
    if let Until::Commit(n) = until
        && *n < cur
    {
        return Err(Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("transaction {n} is older than the backup (which ends at transaction {cur})"),
        )));
    }
    let mut done = matches!(until, Until::Commit(n) if *n == cur);
    let mut page = Box::new([0u8; PAGE_SIZE]);
    'segments: for (path, s) in segments {
        if done {
            break;
        }
        if s.first > cur + 1 {
            return Err(gap(cur, s.first));
        }
        let mut file = io::BufReader::with_capacity(1 << 20, fs::File::open(path)?);
        let mut h = [0u8; SEGMENT_HDR];
        file.read_exact(&mut h)?;
        let mut frames = SegmentFrames::new(s.salt);
        let mut frame = vec![0u8; s.frame_size()];
        let mut tx = Tx { pages: Vec::new(), points: Vec::new(), number: 0, time: 0 };
        let mut left = s.len / frame.len() as u64;
        while left > 0 {
            left -= 1;
            file.read_exact(&mut frame).map_err(|_| corrupt(path, "segment is shorter than its header says"))?;
            let f = frames.next(&frame).ok_or_else(|| corrupt(path, "frame checksum mismatch"))?;
            if f.flags & FLAG_POINT != 0 {
                if f.page != POINT_PAGE {
                    return Err(corrupt(path, "bad restore point frame"));
                }
                layout.decode(POINT_PAGE, f.raw, &mut page)?;
                tx.points.push(point_name(&page).ok_or_else(|| corrupt(path, "bad restore point name"))?);
            } else {
                if f.page != KEY_PAGE {
                    // strona jest sprawdzana teraz, a nie dopiero przy otwarciu odtworzonej bazy
                    layout.decode(f.page, f.raw, &mut page)?;
                    if !verify(&page, f.page) {
                        return Err(corrupt(path, &format!("checksum mismatch on page {}", f.page)));
                    }
                }
                tx.pages.push((f.page, f.raw.to_vec()));
            }
            if f.flags & FLAG_COMMIT == 0 {
                continue;
            }
            tx.number = f.commit.number;
            tx.time = f.commit.time;
            let t = std::mem::replace(&mut tx, Tx { pages: Vec::new(), points: Vec::new(), number: 0, time: 0 });
            if t.number < cur {
                continue; // już w kopii zapasowej (albo w poprzednim segmencie)
            }
            if t.number > cur + 1 {
                return Err(gap(cur, t.number));
            }
            if t.number == cur + 1 {
                // nowa transakcja – czy cel jest przed nią?
                let stop = match until {
                    Until::Latest => false,
                    // w mikrosekundach: czas z ramki to dane z dysku, a `SystemTime` (na Windowsie lata 1601–30828)
                    // mógłby go nie pomieścić
                    Until::Time(limit) => t.time > system_micros(*limit),
                    Until::Commit(n) => t.number > *n,
                    Until::Point(name) => t.points.iter().any(|p| p == name),
                };
                if stop {
                    done = true;
                    break 'segments;
                }
            }
            // `t.number == cur`: odświeżenie nagłówka (ten sam stan) – strony są te same, zapis niczego nie zmienia
            // nowe strony są dopisywane za końcem, każda w tej transakcji; większy numer zrobiłby plik wielkości petabajtów
            let end = out.size()? / s.page_len as u64 + 1 + t.pages.len() as u64;
            for (id, raw) in &t.pages {
                if *id >= end && *id != KEY_PAGE {
                    return Err(corrupt(path, &format!("page {id} is far beyond the end of the database")));
                }
                crypto::write_raw(out, *id, raw)?;
            }
            if t.number == cur + 1 {
                applied += 1;
                time = micros_time(t.time);
            }
            cur = t.number;
            if matches!(until, Until::Commit(n) if *n == cur) {
                done = true;
                break 'segments;
            }
        }
        if !tx.pages.is_empty() || !tx.points.is_empty() {
            return Err(corrupt(path, "segment ends inside a transaction"));
        }
    }
    if !done && !matches!(until, Until::Latest) {
        let what = match until {
            Until::Time(t) => format!("time {}+00", crate::sql::timestamp_text(system_micros(*t))),
            Until::Commit(n) => format!("transaction {n}"),
            Until::Point(name) => format!("restore point \"{name}\""),
            Until::Latest => unreachable!(),
        };
        // Do chwili: koniec archiwum po celu nie jest pewny (nowsze transakcje mogą jeszcze nie być w archiwum),
        // więc też błąd – jak w PostgreSQL („recovery ended before configured recovery target was reached”).
        return Err(Error::Io(io::Error::new(
            io::ErrorKind::NotFound,
            format!("WAL archive ends at transaction {cur} before reaching {what}"),
        )));
    }
    Ok(Restored { commit: cur, time, applied })
}

fn gap(cur: u64, next: u64) -> Error {
    Error::Io(io::Error::new(
        io::ErrorKind::NotFound,
        format!("WAL archive is missing transactions {}..{} (after transaction {cur})", cur + 1, next - 1),
    ))
}

/// Chwila z mikrosekund od 1970; `None`, gdy `SystemTime` tego systemu jej nie pomieści.
fn micros_time(us: i64) -> Option<SystemTime> {
    let d = Duration::from_micros(us.unsigned_abs());
    if us >= 0 { UNIX_EPOCH.checked_add(d) } else { UNIX_EPOCH.checked_sub(d) }
}

/// Mikrosekundy od 1970 zaokrąglone w dół (także przed 1970), nasycone na granicach `i64`. Dzięki zaokrągleniu
/// w dół `czas_ramki > system_micros(cel)` znaczy to samo co porównanie dokładnych chwil.
fn system_micros(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_micros()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_nanos().div_ceil(1000)).map_or(i64::MIN, |us| -us),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_conversions_round_down_and_never_panic() {
        for us in [i64::MIN, -1_000_001, -1, 0, 1, 1_765_000_000_000_000, i64::MAX] {
            if let Some(t) = micros_time(us) {
                assert_eq!(system_micros(t), us);
            }
        }
        // chwila między mikrosekundami – w dół, także przed 1970
        assert_eq!(system_micros(UNIX_EPOCH + Duration::from_nanos(1_500)), 1);
        assert_eq!(system_micros(UNIX_EPOCH - Duration::from_nanos(1_500)), -2);
    }
}
