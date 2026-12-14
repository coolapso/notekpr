//! The file primitives the mirror builds on: what is at a path, and
//! changing or removing a file only if nobody else did meanwhile.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use notekpr_core::paths;

use crate::folder_claim;
use crate::fsutil;
use crate::vault::content_hash;

use super::names::{conflict_name, is_ignored_name, is_safe_vault_path};
use super::{FileRecord, RACY_NS, ShapesRecord};

/// Identity of a directory (device, inode), to notice it being replaced.
/// `Some(_)` while it exists.
pub(super) fn dir_ident(p: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(p).ok().filter(|m| m.is_dir())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        Some((0, 0))
    }
}

pub(super) fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// What `stat` saw. `ino` and `ctime_ns` (Unix) make a replaced or rewritten
/// file visible even when size and mtime happen to match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stat {
    pub(super) size: u64,
    pub(super) mtime_ns: i64,
    ino: u64,
    ctime_ns: i64,
}

impl Stat {
    fn of(m: &std::fs::Metadata) -> Stat {
        #[cfg(unix)]
        let (ino, ctime_ns) = {
            use std::os::unix::fs::MetadataExt;
            (m.ino(), m.ctime() * 1_000_000_000 + m.ctime_nsec())
        };
        #[cfg(not(unix))]
        let (ino, ctime_ns) = (0, 0);
        Stat {
            size: m.len(),
            mtime_ns: m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as i64)
                .unwrap_or(0),
            ino,
            ctime_ns,
        }
    }
}

/// What is at a path, without following a final symlink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Node {
    File(Stat),
    Missing,
    /// A symlink, directory or special file: never read, written or deleted.
    Other,
}

pub(super) fn stat(path: &Path) -> std::io::Result<Node> {
    use std::io::ErrorKind;
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(Node::File(Stat::of(&m))),
        Ok(_) => Ok(Node::Other),
        // A parent directory replaced by a file is as good as missing.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(Node::Missing)
        }
        Err(e) => Err(e),
    }
}

pub(super) enum DiskState {
    Missing,
    /// Replaced by a symlink, directory or special file.
    NotAFile,
    /// Content as recorded; the stat taken before any read.
    Unchanged(Stat),
    /// Changed content, and the stat taken *before* it was read.
    Modified(Vec<u8>, Stat),
}

/// What a record remembers of its file, for [`disk_state`].
pub(super) trait Seen {
    /// Hash, size, mtime and when it was checked.
    fn seen(&self) -> (&str, u64, i64, i64);
    fn set_stat(&mut self, st: Stat);
}

impl Seen for FileRecord {
    fn seen(&self) -> (&str, u64, i64, i64) {
        (&self.hash, self.size, self.mtime_ns, self.checked_ns)
    }
    fn set_stat(&mut self, st: Stat) {
        FileRecord::set_stat(self, st)
    }
}

impl Seen for ShapesRecord {
    fn seen(&self) -> (&str, u64, i64, i64) {
        (&self.hash, self.size, self.mtime_ns, self.checked_ns)
    }
    fn set_stat(&mut self, st: Stat) {
        self.size = st.size;
        self.mtime_ns = st.mtime_ns;
        self.checked_ns = now_ns();
    }
}

/// Compare the file with its record (cheap stat first, then content).
pub(super) fn disk_state(path: &Path, rec: &mut impl Seen) -> std::io::Result<DiskState> {
    let st = match stat(path)? {
        Node::File(st) => st,
        Node::Missing => return Ok(DiskState::Missing),
        Node::Other => return Ok(DiskState::NotAFile),
    };
    let (hash, size, mtime_ns, checked_ns) = rec.seen();
    let racy = checked_ns - mtime_ns < RACY_NS;
    if st.size == size && st.mtime_ns == mtime_ns && !racy {
        return Ok(DiskState::Unchanged(st));
    }
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(DiskState::Missing),
        Err(e) => return Err(e),
    };
    if content_hash(&data) == hash {
        rec.set_stat(st);
        return Ok(DiskState::Unchanged(st));
    }
    Ok(DiskState::Modified(data, st))
}

/// What [`scan_dir`] found.
pub(super) struct Scanned {
    pub(super) files: BTreeMap<String, Stat>,
    pub(super) empty_dirs: BTreeSet<String>,
    /// A folder below holding a `.notekpr-folder`: another Markdown
    /// folder, which this one must never reach into.
    pub(super) nested: Option<PathBuf>,
}

/// Files (and empty directories) below `dir`, by vault path.
pub(super) fn scan_dir(dir: &Path) -> Scanned {
    let mut files = BTreeMap::new();
    let mut nonempty: BTreeSet<String> = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    let walker = walkdir::WalkDir::new(dir)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| e.file_name().to_str().is_some_and(|n| !is_ignored_name(n)));
    for e in walker.filter_map(|e| e.ok()) {
        let Ok(rel) = e.path().strip_prefix(dir) else {
            continue;
        };
        let Some(rel) = rel
            .to_str()
            .map(|s| s.replace(std::path::MAIN_SEPARATOR, "/"))
        else {
            continue;
        };
        if !is_safe_vault_path(&rel) {
            continue;
        }
        let ft = e.file_type();
        if ft.is_dir() {
            if folder_claim::holds_marker(e.path()) {
                return Scanned {
                    files,
                    empty_dirs: BTreeSet::new(),
                    nested: Some(e.into_path()),
                };
            }
            dirs.insert(rel);
        } else if ft.is_file()
            && let Ok(Node::File(st)) = stat(e.path())
        {
            let mut p = paths::parent(&rel);
            while !p.is_empty() {
                nonempty.insert(p.to_string());
                p = paths::parent(p);
            }
            files.insert(rel, st);
        }
    }
    let empty_dirs = dirs.into_iter().filter(|d| !nonempty.contains(d)).collect();
    Scanned {
        files,
        empty_dirs,
        nested: None,
    }
}

/// Outcome of [`replace_if_unchanged`].
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Replaced {
    Written,
    /// The file changed since it was observed; it was left alone (the next
    /// pass ingests it).
    Changed,
    /// Written, but an editor wrote into the old file in the instant between
    /// the last check and the rename: this is what it wrote (to be ingested).
    /// Unix only ([`replace_with_hook`] keeps the old file open there).
    #[cfg_attr(not(unix), allow(dead_code))]
    Recovered(Vec<u8>),
}

/// Replace `path` atomically, unless it changed since `expected` was observed
/// (`None` = it must not exist). `expected` must be a stat taken *before* the
/// content it describes was read. The check is repeated right before the
/// rename; an in-place write that still slips in is recovered from the old
/// file (Unix).
pub(super) fn replace_if_unchanged(
    path: &Path,
    data: &[u8],
    expected: Option<Stat>,
) -> Result<Replaced> {
    replace_with_hook(path, data, expected, || {})
}

/// [`replace_if_unchanged`] with a hook that runs between the final check and
/// the rename (tests simulate a racing editor there).
fn replace_with_hook(
    path: &Path,
    data: &[u8],
    expected: Option<Stat>,
    after_check: impl FnOnce(),
) -> Result<Replaced> {
    let unchanged = |n: Node| match (n, expected) {
        (Node::Missing, None) => true,
        (Node::File(a), Some(b)) => a == b,
        _ => false,
    };
    if !unchanged(stat(path)?) {
        return Ok(Replaced::Changed);
    }
    if let Some(parent) = path.parent() {
        fsutil::create_private_dir(parent)?;
    }
    // Keep the old file open: if an editor writes into it after our last
    // check, its content is still readable after the rename.
    #[cfg(unix)]
    let old = expected.and_then(|_| std::fs::File::open(path).ok());
    let written = fsutil::write_atomic_if(path, data, true, || {
        let ok = unchanged(stat(path)?);
        if ok {
            after_check();
        }
        Ok(ok)
    })
    .with_context(|| "writing a mirrored file")?;
    if !written {
        return Ok(Replaced::Changed);
    }
    #[cfg(unix)]
    if let (Some(mut f), Some(exp)) = (old, expected)
        && let Ok(m) = f.metadata()
    {
        let now = Stat::of(&m);
        // (The rename itself changes the old file's ctime, not its content.)
        if now.size != exp.size || now.mtime_ns != exp.mtime_ns {
            use std::io::{Read, Seek};
            let mut buf = Vec::new();
            if f.seek(std::io::SeekFrom::Start(0)).is_ok() && f.read_to_end(&mut buf).is_ok() {
                return Ok(Replaced::Recovered(buf));
            }
        }
    }
    Ok(Replaced::Written)
}

/// Remove now-empty parent directories of `path` up to (excluding) `stop`.
pub(super) fn prune_empty_parents(path: &Path, stop: &Path) {
    let mut cur = path.parent();
    while let Some(d) = cur {
        if d == stop || !d.starts_with(stop) || std::fs::remove_dir(d).is_err() {
            break;
        }
        cur = d.parent();
    }
}

/// Remove a file only if it still has the recorded content: it is first moved
/// aside (atomic), then checked, so an editor saving at that moment is never
/// lost — its version is put back instead. Returns whether it was removed.
pub(super) fn remove_if_unchanged(path: &Path, hash: &str) -> Result<bool> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let aside = fsutil::temp_path(dir);
    match std::fs::rename(path, &aside) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).context("removing a mirrored file"),
    }
    let same = std::fs::read(&aside).is_ok_and(|d| content_hash(&d) == hash);
    if same {
        std::fs::remove_file(&aside).context("removing a mirrored file")?;
        return Ok(true);
    }
    // Changed at the last moment: put it back, without clobbering a file
    // created there in the meantime.
    let back = std::fs::hard_link(&aside, path)
        .and_then(|_| std::fs::remove_file(&aside))
        .or_else(|_| match stat(path)? {
            Node::Missing => std::fs::rename(&aside, path),
            _ => Err(std::io::Error::other("a file was created in its place")),
        });
    if back.is_err() {
        // Last resort: keep it next to the original name as a conflict copy.
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            let copy = conflict_name(name, |q| dir.join(q).symlink_metadata().is_ok());
            std::fs::rename(&aside, dir.join(copy)).context("keeping a changed file")?;
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn st(p: &Path) -> Option<Stat> {
        match stat(p).unwrap() {
            Node::File(s) => Some(s),
            _ => None,
        }
    }

    #[test]
    fn replace_refuses_when_the_file_changed() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.md");
        std::fs::write(&p, "v1").unwrap();
        let seen = st(&p);
        // Changed after it was observed (an editor saved): left alone.
        std::thread::sleep(Duration::from_millis(5));
        std::fs::write(&p, "v1 + local").unwrap();
        assert_eq!(
            replace_if_unchanged(&p, b"remote", seen).unwrap(),
            Replaced::Changed
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "v1 + local");
        // Changed right before the rename: also left alone.
        let seen = st(&p);
        let r = replace_with_hook(&p, b"remote", seen, || {}).unwrap();
        assert_eq!(r, Replaced::Written);
        let seen = st(&p);
        let p2 = p.clone();
        let mut fired = false;
        let r = fsutil::write_atomic_if(&p, b"x", true, || {
            std::fs::write(&p2, "editor").unwrap();
            fired = true;
            Ok(st(&p2) == seen)
        })
        .unwrap();
        assert!(fired && !r);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "editor");
        // Must not exist: refuses when something appeared.
        assert_eq!(
            replace_if_unchanged(&p, b"x", None).unwrap(),
            Replaced::Changed
        );
        // Only temporary-file-free results.
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_in_place_save_racing_the_rename_is_recovered() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.md");
        std::fs::write(&p, "v1").unwrap();
        let seen = st(&p);
        let p2 = p.clone();
        // The editor writes into the old file after our last check.
        let r = replace_with_hook(&p, b"remote", seen, move || {
            use std::io::Write;
            std::thread::sleep(Duration::from_millis(5));
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&p2)
                .unwrap();
            f.write_all(b"v1 + saved at the last moment").unwrap();
        })
        .unwrap();
        assert_eq!(
            r,
            Replaced::Recovered(b"v1 + saved at the last moment".to_vec())
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "remote");
    }

    #[test]
    fn removal_keeps_a_file_saved_at_the_last_moment() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("n.md");
        std::fs::write(&p, "v1").unwrap();
        assert!(remove_if_unchanged(&p, &content_hash(b"v1")).unwrap());
        assert!(!p.exists());
        std::fs::write(&p, "v2").unwrap();
        assert!(!remove_if_unchanged(&p, &content_hash(b"v1")).unwrap());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "v2");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }
}
