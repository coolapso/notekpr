//! Plaintext file mirror: keeps `DIR/<vault name>/<vault path>` in sync with
//! the encrypted replicas, in both directions.
//!
//! **Remote → disk.** When a note changes, its file is replaced atomically —
//! but only if the file still matches what was last written or read. If it
//! was edited locally in the meantime, the local edit is ingested first and
//! the merged text written afterwards.
//!
//! **Disk → CRDT.** A file changed by an external editor is never copied over
//! the document. Each note keeps its last few *base* versions (CRDT state +
//! text hash): what we wrote to disk, and what we last read from it. When a
//! file changes, the base whose text is closest to the file — the version the
//! editor most likely loaded — is forked into a fresh document (new client
//! id), the textual diff `base → file` is applied there, and the resulting
//! update is merged into the live document. Remote edits made after that base
//! are therefore preserved, never overwritten.
//!
//! New files create entries; deleted files move entries to the trash
//! (recoverable) — in the quick notes, which keep no trash, they are deleted
//! for good; a delete plus a create of identical content within a short
//! window is a rename. The quick notes' folder is flat and holds at most as
//! many notes as they may: other new files wait on disk, as do new
//! drawings (`.drawing` files) while their vault holds as many as it may.
//! Dotfiles, editor swap/backup files and our own
//! temporary files are ignored. Change detection compares size + mtime and
//! falls back to content hashes, so our own writes are recognised.
//!
//! **Saved shapes.** With the Personal storage comes [`SHAPES_FILE`] at the
//! top level, Excalidraw's library file: written when the shapes change,
//! and an edit of it merged in shape by shape against what it last held
//! ([`sync_shapes`]). A file that isn't a library is left alone, and one
//! deleted is written again: neither removes any shape.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use notekpr_core::b64;
use notekpr_core::doc::{EntryKind, NoteDoc};
use notekpr_core::{paths, textdiff};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, watch};

use crate::folder_claim::{self, FolderClaim};
use crate::fsutil;
use crate::hub::{Hub, HubEvent};
use crate::ui;
use crate::vault::{Vault, apply_edits_chunked, content_hash, fork_note};

mod disk;
mod names;
mod shapes;

pub(crate) use names::{Fold, disk_path};
pub use names::{
    is_case_insensitive, is_ignored_name, is_safe_vault_path, is_safe_vault_path_for,
    is_unicode_insensitive, is_windows_safe_name, sanitize_dir_name,
};

use disk::{
    DiskState, Node, Replaced, Scanned, Stat, dir_ident, disk_state, now_ns, prune_empty_parents,
    remove_if_unchanged, replace_if_unchanged, scan_dir, stat,
};
use names::{assign_disk_paths, conflict_name, fold_key};
use shapes::sync_shapes;

/// Versions kept per note for base selection.
const MAX_BASES: usize = 4;
/// A file that disappears and reappears elsewhere within this window is a move.
pub const RENAME_WINDOW: Duration = Duration::from_millis(1500);
const DEBOUNCE: Duration = Duration::from_millis(300);
const REMOTE_DEBOUNCE: Duration = Duration::from_millis(150);
const FULL_SCAN_EVERY: Duration = Duration::from_secs(30);
/// Scan interval while the directory cannot be watched.
const POLL_EVERY: Duration = Duration::from_secs(5);
/// Files whose mtime is this close to when we recorded them are re-hashed,
/// since a same-size edit within the timestamp granularity is invisible to stat.
const RACY_NS: i64 = 2_000_000_000;
/// Temporary files of ours older than this are leftovers of a crash.
const STALE_TEMP_AGE: Duration = Duration::from_secs(60);
/// More than this many mirrored files of a vault missing at the same time —
/// and more than half of them — looks like a moved or unmounted folder, not
/// like deletions: nothing is trashed until confirmed.
pub const MASS_DELETE_MIN_FILES: usize = 10;
/// In the quick notes, deleting a file deletes the note for good: more than
/// this many missing at once are held the same way, however few they are.
pub const QUICK_MASS_DELETE_MIN_FILES: usize = 3;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Base {
    #[serde(with = "b64")]
    state: Vec<u8>,
    hash: String,
    /// Read from disk (saved by an editor) rather than written by us.
    #[serde(default)]
    read: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct FileRecord {
    /// Vault path the file was written to / read from.
    path: String,
    /// Where the file is, relative to the vault folder, if not at `path`: on
    /// a case-insensitive file system, entries whose paths differ only in
    /// case get distinct names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disk: Option<String>,
    kind: EntryKind,
    /// Hash of the content last written or ingested.
    hash: String,
    size: u64,
    mtime_ns: i64,
    checked_ns: i64,
    #[serde(default)]
    bases: Vec<Base>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct MirrorState {
    root: PathBuf,
    dir_name: String,
    #[serde(default)]
    files: BTreeMap<String, FileRecord>,
    /// Explicit folder entries materialised as directories: id -> path.
    #[serde(default)]
    folders: BTreeMap<String, String>,
    /// The saved shapes' file ([`SHAPES_FILE`]), kept with the Personal
    /// storage's state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shapes: Option<ShapesRecord>,
}

/// The saved shapes' file, at the mirror's top level beside the vault
/// folders (not in `Quick notes/`, whose files must be linked by a note):
/// Excalidraw's library file, as account exports have it.
pub const SHAPES_FILE: &str = notekpr_core::account_export::SAVED_SHAPES_FILE;

/// What the mirror knows of the saved shapes' file.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct ShapesRecord {
    /// Hash of the content last written or read.
    hash: String,
    size: u64,
    mtime_ns: i64,
    checked_ns: i64,
    /// The library's entries when the file was last written
    /// ([`shapes_fingerprint`]): while they stay so, there's nothing to
    /// write. Empty: check.
    #[serde(default)]
    entries: String,
    /// The shapes as the file held them when last written or read, by id
    /// (each one's JSON, without its id): what an edit of the file is
    /// merged against.
    #[serde(default)]
    base: BTreeMap<String, serde_json::Value>,
}

struct MirrorVault {
    dir: PathBuf,
    state: MirrorState,
    dirty: bool,
    /// Recorded files missing on disk, and since when (rename detection).
    missing_since: BTreeMap<String, Instant>,
    /// Deletions are held: too many files (or the whole folder) vanished.
    held: bool,
    /// What the file system ignores when comparing names.
    fold: Fold,
    warned: BTreeSet<String>,
    /// Notes renamed on disk in this pass: people they're shared with get
    /// the new name once the vault is released.
    renamed: Vec<String>,
}

/// What one reconciliation pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub ingested: usize,
    pub created: usize,
    pub renamed: usize,
    pub trashed: usize,
    pub written: usize,
    pub removed: usize,
    pub conflicts: usize,
    /// Missing files *not* moved to the trash because too many vanished at
    /// once (see [`MASS_DELETE_MIN_FILES`]).
    pub held: usize,
    /// Missing files that are written again ([`MirrorOptions::restore_missing`]).
    pub restored: usize,
}

impl Report {
    fn add(&mut self, o: Report) {
        self.ingested += o.ingested;
        self.created += o.created;
        self.renamed += o.renamed;
        self.trashed += o.trashed;
        self.written += o.written;
        self.removed += o.removed;
        self.conflicts += o.conflicts;
        self.held += o.held;
        self.restored += o.restored;
    }

    pub fn local_changes(&self) -> usize {
        self.ingested + self.created + self.renamed + self.trashed
    }

    pub fn is_empty(&self) -> bool {
        *self == Report::default()
    }
}

/// Which remote changes to write out.
#[derive(Debug, Clone)]
pub enum Scope {
    All,
    Objects(BTreeSet<String>),
}

/// How the mirror treats files that vanished in bulk.
#[derive(Debug, Clone, Copy, Default)]
pub struct MirrorOptions {
    /// Move them to the trash anyway (the user confirmed the deletion).
    pub allow_mass_delete: bool,
    /// Write them again from the replica (and re-create a missing mirror
    /// directory), instead of holding.
    pub restore_missing: bool,
    /// Treat the mirror directory as case-insensitive (`None` = detect).
    #[doc(hidden)]
    pub case_insensitive: Option<bool>,
    /// Treat it as ignoring how accents are written (`None` = detect).
    #[doc(hidden)]
    pub unicode_insensitive: Option<bool>,
    /// Take the folder although its `.notekpr-folder` names a keeper
    /// notekpr doesn't know here (`--take-over`).
    pub take_over: bool,
}

pub struct Mirror {
    hub: Arc<Hub>,
    root: PathBuf,
    /// The folder is this profile's while the mirror runs.
    claim: Arc<FolderClaim>,
    /// Why it stopped for good: nothing more is written, and `run` ends.
    stopped: Option<String>,
    vaults: BTreeMap<String, MirrorVault>,
    warned: BTreeSet<String>,
    opts: MirrorOptions,
    /// What the mirror directory ignores when comparing names.
    fold: Fold,
}

/// Live entries that may be mirrored (safe paths), by id.
fn mirrored_entries(v: &Vault) -> BTreeMap<String, (String, notekpr_core::doc::Entry)> {
    v.paths()
        .into_iter()
        .filter(|(p, _)| is_safe_vault_path(p))
        .map(|(p, e)| (e.id.clone(), (p, e)))
        .collect()
}

/// Marker in each vault folder naming the vault it mirrors, so a folder left
/// behind by a deleted or left vault is never imported into another one.
const VAULT_MARKER: &str = ".notekpr-vault";

/// The vault a folder mirrors, by its marker.
pub(crate) fn vault_marker(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join(VAULT_MARKER))
        .ok()
        .map(|s| s.trim().to_string())
}

/// Make `dir` the folder of the vault `vault_id`, files and all: the first
/// sync into its parent adopts it and takes in what is in it (`setup`
/// moving notes into a vault).
pub fn mark_vault_folder(dir: &Path, vault_id: &str) -> std::io::Result<()> {
    fsutil::write_atomic(
        &dir.join(VAULT_MARKER),
        format!("{vault_id}\n").as_bytes(),
        true,
    )
}

/// The vault folders below a mirror directory that mirror one of `vault_ids`
/// (by their `.notekpr-vault` marker). Folders without a marker (or of
/// other vaults) are never included.
pub fn mirrored_folders(root: &Path, vault_ids: &BTreeSet<String>) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return vec![];
    };
    let mut out: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .filter(|d| vault_marker(d).is_some_and(|id| vault_ids.contains(&id)))
        .collect();
    out.sort();
    out
}

/// Whether a directory contains anything the mirror would sync.
fn has_mirrorable_content(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|rd| {
        rd.filter_map(|e| e.ok())
            .any(|e| e.file_name().to_str().is_none_or(|n| !is_ignored_name(n)))
    })
}

/// `p` made absolute, with its longest existing ancestor canonicalised (works
/// for paths that do not exist).
pub fn resolve_lenient(p: &Path) -> PathBuf {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut base = abs.as_path();
    let mut rest = Vec::new();
    while base.symlink_metadata().is_err() {
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                base = parent;
            }
            _ => return abs,
        }
    }
    let mut out = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
    for n in rest.iter().rev() {
        out.push(n);
    }
    out
}

async fn stored_state(v: &crate::session::SharedVault) -> Result<Option<MirrorState>> {
    let g = v.lock().await;
    Ok(g.store().load_aux("mirror")?.and_then(|b| {
        serde_json::from_slice(&b)
            .map_err(|e| tracing::warn!("mirror state unreadable: {e}"))
            .ok()
    }))
}

// ---------------------------------------------------------------- pure helpers

/// Character-level edit cost (bytes deleted + inserted).
fn char_cost(from: &str, to: &str) -> usize {
    textdiff::diff(from, to)
        .iter()
        .map(|e| match e {
            textdiff::Edit::Delete { len, .. } => *len,
            textdiff::Edit::Insert { text, .. } => text.len(),
        })
        .sum()
}

/// Line-level edit cost (lines deleted + inserted). Edits by different people
/// usually touch different lines, so going from a base that already contains
/// a remote edit to the editor's file costs at least the lines of that edit —
/// unlike a character diff, which may cheaply "align" two unrelated lines.
fn line_cost(from: &str, to: &str) -> usize {
    use similar::{Algorithm, DiffOp, capture_diff_slices};
    let a: Vec<&str> = from.split_inclusive('\n').collect();
    let b: Vec<&str> = to.split_inclusive('\n').collect();
    capture_diff_slices(Algorithm::Myers, &a, &b)
        .iter()
        .map(|op| match *op {
            DiffOp::Equal { .. } => 0,
            DiffOp::Delete { old_len, .. } => old_len,
            DiffOp::Insert { new_len, .. } => new_len,
            DiffOp::Replace {
                old_len, new_len, ..
            } => old_len + new_len,
        })
        .sum()
}

/// Index of the base text the editor most likely started from: the fewest
/// changed lines to reach `disk`, then the fewest changed bytes; ties go to
/// the newest (highest index). `bases` is ordered oldest first.
pub fn choose_base(bases: &[String], disk: &str) -> Option<usize> {
    let mut best: Option<(usize, (usize, usize))> = None;
    for (i, b) in bases.iter().enumerate() {
        let c = (line_cost(b, disk), char_cost(b, disk));
        if best.is_none_or(|(_, bc)| c <= bc) {
            best = Some((i, c));
        }
    }
    best.map(|(i, _)| i)
}

/// Remember a version of the file. `read` = it was read from disk (the
/// editor saved it), otherwise we wrote it.
fn push_base(rec: &mut FileRecord, state: Vec<u8>, hash: &str, read: bool) {
    let mut read = read;
    if let Some(last) = rec.bases.last()
        && last.hash == hash
    {
        // Same text: the editor has it if either version says so.
        read |= last.read;
        rec.bases.pop();
    }
    rec.bases.push(Base {
        state,
        hash: hash.to_string(),
        read,
    });
    let excess = rec.bases.len().saturating_sub(MAX_BASES);
    rec.bases.drain(..excess);
}

/// The bases an editor can have started from: the newest version it saved
/// (read from disk), and what we wrote after that (it may have reloaded
/// those). Anything older is history it has moved past — a file equal to
/// such a version is a deliberate revert (undo, `git checkout`), and must be
/// diffed against what the editor saved last, not treated as "no change".
fn candidate_bases(bases: &[Base]) -> &[Base] {
    let from = bases.iter().rposition(|b| b.read).unwrap_or(0);
    &bases[from..]
}

/// What the folder holds for a note or drawing: its text, or the drawing as
/// a `.drawing` file (Excalidraw's JSON, the pictures inside).
fn file_text(v: &Vault, id: &str, kind: EntryKind) -> String {
    match kind {
        EntryKind::Drawing => v.drawing_file(id),
        _ => v.note_text(id),
    }
}

/// Apply an external edit of a note or drawing relative to the best base.
/// Returns the state of the fork (a valid base for what is on disk now).
fn ingest_note(v: &mut Vault, id: &str, rec: &FileRecord, disk: &str) -> Result<Vec<u8>> {
    match rec.kind {
        EntryKind::Drawing => ingest_drawing(v, id, rec, disk),
        _ => ingest_text(v, id, rec, disk),
    }
}

/// A drawing read from its file in the folder; `None` if it isn't one (yet:
/// an editor may be halfway through saving).
fn drawing_from_file(text: &str) -> Option<notekpr_draw::scene::Scene> {
    let mut ids = notekpr_draw::restore::Ids::new(now_ns() as u64);
    notekpr_draw::file::read_drawing(text, &mut ids)
        .ok()
        .map(|d| d.scene)
}

/// [`ingest_note`] for a drawing: what changed between the base and the
/// file, element by element and property by property, is applied to the
/// drawing — changes made elsewhere meanwhile stay.
fn ingest_drawing(v: &mut Vault, id: &str, rec: &FileRecord, disk: &str) -> Result<Vec<u8>> {
    let live_state = v
        .replica
        .notes
        .entry(id.to_string())
        .or_default()
        .encode_state();
    let Some(scene) = drawing_from_file(disk) else {
        bail!("a .drawing file in the folder is not a drawing (any more); it is not synced");
    };
    // Pictures new in the file become files of the vault.
    let current = v.drawing(id);
    let path = v
        .paths()
        .into_iter()
        .find(|(_, e)| e.id == id)
        .map_or_else(String::new, |(p, _)| p);
    let scene = v.adopt_pictures(&path, &scene, Some(&current))?;
    if current == scene {
        return Ok(live_state);
    }
    // The base sharing the most elements with the file is the one the
    // editor started from.
    let mut candidates: Vec<NoteDoc> = candidate_bases(&rec.bases)
        .iter()
        .filter_map(|b| fork_note(&b.state).ok())
        .collect();
    let shared = |doc: &NoteDoc| {
        let base = doc.drawing().scene();
        scene
            .elements
            .iter()
            .filter(|e| base.element(e.id()) == Some(*e))
            .count()
    };
    let best = (0..candidates.len()).max_by_key(|&i| (shared(&candidates[i]), i));
    let fork = match best {
        Some(i) => candidates.swap_remove(i),
        None => fork_note(&live_state)?,
    };
    let updates = fork.drawing().set_scene_split(&scene, v.update_budget());
    v.merge_note_updates(id, updates)?;
    Ok(fork.encode_state())
}

/// [`ingest_note`] for a note.
fn ingest_text(v: &mut Vault, id: &str, rec: &FileRecord, disk: &str) -> Result<Vec<u8>> {
    let live_state = v
        .replica
        .notes
        .entry(id.to_string())
        .or_default()
        .encode_state();
    if v.note_text(id) == disk {
        return Ok(live_state);
    }
    let mut candidates: Vec<NoteDoc> = candidate_bases(&rec.bases)
        .iter()
        .filter_map(|b| fork_note(&b.state).ok())
        .collect();
    let texts: Vec<String> = candidates.iter().map(|f| f.text()).collect();
    let fork = match choose_base(&texts, disk) {
        Some(i) => candidates.swap_remove(i),
        None => fork_note(&live_state)?,
    };
    let base_text = fork.text();
    // A huge edit (a big paste) becomes several updates the server accepts.
    let updates = apply_edits_chunked(&fork, &textdiff::diff(&base_text, disk), v.update_budget());
    v.merge_note_updates(id, updates)?;
    Ok(fork.encode_state())
}

impl FileRecord {
    /// Location of the file relative to the vault folder.
    fn disk(&self) -> &str {
        self.disk.as_deref().unwrap_or(&self.path)
    }

    fn set_stat(&mut self, st: Stat) {
        self.size = st.size;
        self.mtime_ns = st.mtime_ns;
        self.checked_ns = now_ns();
    }
}

impl MirrorVault {
    fn record_stat(&mut self, id: &str, path: &Path) {
        if let (Some(rec), Ok(Node::File(st))) = (self.state.files.get_mut(id), stat(path)) {
            rec.set_stat(st);
        }
        self.dirty = true;
    }

    fn warn_once(&mut self, key: &str, msg: &str) {
        if self.warned.insert(key.to_string()) {
            ui::warn(msg);
        }
    }

    /// One entry could not be processed: say so (once) and carry on with the
    /// others. The path is only logged at debug level.
    fn entry_failed(&mut self, vault_name: &str, key: &str, e: &anyhow::Error) {
        tracing::debug!(entry = key, "mirror: skipped an entry: {e:#}");
        self.warn_once(
            &format!("err:{key}"),
            &format!(
                "vault '{vault_name}': a file could not be synced and was skipped ({e:#}); \
                 NOTEKPR_LOG=debug shows which"
            ),
        );
    }

    fn key(&self, p: &str) -> String {
        fold_key(self.fold, p)
    }

    /// Whether `q` is taken: by a live entry (`live_keys`, folded), by a
    /// recorded file, or on disk (anything at all is there).
    fn taken(&self, q: &str, live_keys: &BTreeSet<String>) -> bool {
        let k = self.key(q);
        live_keys.contains(&k)
            || self.state.files.values().any(|r| self.key(r.disk()) == k)
            || disk_path(&self.dir, q).map_or(true, |p| p.symlink_metadata().is_ok())
    }
}

/// Pass step 1 for one recorded file: modified, missing or replaced?
fn ingest_record(
    mv: &mut MirrorVault,
    v: &mut Vault,
    id: &str,
    writable: bool,
    touched: &mut BTreeSet<String>,
    report: &mut Report,
) -> Result<()> {
    let Some(mut rec) = mv.state.files.get(id).cloned() else {
        return Ok(());
    };
    let path = disk_path(&mv.dir, rec.disk())?;
    match disk_state(&path, &mut rec)? {
        DiskState::Unchanged(_) => {
            mv.missing_since.remove(id);
        }
        DiskState::Missing => {
            mv.missing_since
                .entry(id.to_string())
                .or_insert_with(Instant::now);
            return Ok(());
        }
        DiskState::NotAFile => {
            // Not a deletion: the note is kept, the path is just not synced.
            mv.missing_since.remove(id);
            mv.warn_once(
                &format!("notfile:{id}"),
                &format!(
                    "vault '{}': a synced file was replaced by a symlink, folder or special file; it is not \
                     synced any more (the note itself is kept)",
                    v.name()
                ),
            );
            return Ok(());
        }
        DiskState::Modified(data, st) => {
            mv.missing_since.remove(id);
            if !writable {
                mv.warn_once(
                    &format!("ro:{id}"),
                    &format!(
                        "vault '{}' is read-only for you; a local edit to one of its files is kept on disk but \
                         not synced",
                        v.name()
                    ),
                );
                return Ok(());
            }
            // Edited here while trashed or deleted elsewhere: `write_remote`
            // keeps the file (and the edit) instead of deleting it.
            if !v.entry(id).is_some_and(|e| e.is_live()) {
                return Ok(());
            }
            let hash = content_hash(&data);
            match rec.kind {
                EntryKind::Note | EntryKind::Drawing => {
                    let Ok(text) = String::from_utf8(data) else {
                        mv.warn_once(
                            &format!("utf8:{id}"),
                            "a Markdown file is not valid UTF-8; it is not synced",
                        );
                        return Ok(());
                    };
                    let base_state = ingest_note(v, id, &rec, &text)?;
                    push_base(&mut rec, base_state, &hash, true);
                }
                EntryKind::Attachment => {
                    // Blobs are immutable: a new version is a new entry
                    // (the previous one goes to the trash).
                    let res = v.add_attachment(&rec.path, &data, None)?;
                    mv.state.files.remove(id);
                    rec.hash = hash;
                    rec.set_stat(st);
                    mv.state.files.insert(res.id.clone(), rec);
                    mv.dirty = true;
                    touched.insert(res.id);
                    report.ingested += 1;
                    return Ok(());
                }
                EntryKind::Folder => return Ok(()),
            }
            rec.hash = hash;
            rec.set_stat(st);
            touched.insert(id.to_string());
            report.ingested += 1;
        }
    }
    if mv.state.files.get(id) != Some(&rec) {
        mv.state.files.insert(id.to_string(), rec);
        mv.dirty = true;
    }
    Ok(())
}

/// Pass step 2 for one unknown file: a rename of a missing file, or new.
fn ingest_new_file(
    mv: &mut MirrorVault,
    v: &mut Vault,
    path: &str,
    st: Stat,
    max_attachment: u64,
    touched: &mut BTreeSet<String>,
    report: &mut Report,
) -> Result<()> {
    let full = disk_path(&mv.dir, path)?;
    let data = match std::fs::read(&full) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).context("reading a new file"),
    };
    let hash = content_hash(&data);
    let is_note = paths::is_note(path);
    // A .drawing file becomes a drawing (anything else by that name, or
    // one in the quick notes, which hold notes, stays a file).
    let drawing = if paths::is_drawing(path) && !v.is_quick_notes() {
        std::str::from_utf8(&data).ok().and_then(drawing_from_file)
    } else {
        None
    };
    let kind = if is_note {
        EntryKind::Note
    } else if drawing.is_some() {
        EntryKind::Drawing
    } else {
        EntryKind::Attachment
    };
    let moved = mv
        .missing_since
        .keys()
        .find(|id| {
            mv.state
                .files
                .get(*id)
                .is_some_and(|r| r.hash == hash && r.kind == kind)
        })
        .cloned();
    if let Some(id) = moved
        && v.entry(&id).is_some_and(|e| e.is_live())
    {
        match v.move_path(&id, path, false) {
            Ok(new_path) => {
                mv.missing_since.remove(&id);
                if let Some(r) = mv.state.files.get_mut(&id) {
                    r.disk = (new_path != path).then(|| path.to_string());
                    r.path = new_path;
                    r.set_stat(st);
                }
                mv.dirty = true;
                mv.renamed.push(id.clone());
                touched.insert(id);
                report.renamed += 1;
                return Ok(());
            }
            Err(e) => tracing::debug!("rename not applied: {e:#}"),
        }
    }
    // The quick notes are flat, hold a limited number of notes and keep
    // files only for the notes linking to them: other files wait on disk
    // (tried again on every pass).
    if v.is_quick_notes() {
        if !notekpr_core::quick::is_top_level(path) {
            mv.warn_once(
                "quick:folders",
                "quick notes have no folders: files in folders inside 'Quick notes' are not synced",
            );
            return Ok(());
        }
        if is_note && let Err(e) = v.require_room() {
            mv.warn_once(
                &format!("quick:full:{path}"),
                &format!("{e:#} A new file in 'Quick notes' is synced once there's room."),
            );
            return Ok(());
        }
        if !is_note && v.require_linked(path).is_err() {
            mv.warn_once(
                &format!("quick:unlinked:{path}"),
                "quick notes keep files only for their notes: a file in 'Quick notes' is synced once a quick note links to it",
            );
            return Ok(());
        }
    }
    // A vault holds so many drawings: a new one waits on disk until there's
    // room (tried again on every pass).
    if drawing.is_some()
        && !v.is_quick_notes()
        && let Err(e) = v.require_drawing_room()
    {
        mv.warn_once(
            &format!("drawings:full:{path}"),
            &format!("{e:#} '{path}' is synced once there's room."),
        );
        return Ok(());
    }
    let (r, state) = if let Some(scene) = &drawing {
        let r = v.create_drawing(path, scene)?;
        let state = v
            .replica
            .notes
            .get(&r.id)
            .map(|n| n.encode_state())
            .unwrap_or_default();
        (r, Some(state))
    } else if is_note {
        let Ok(text) = String::from_utf8(data) else {
            mv.warn_once(
                &format!("utf8:{path}"),
                "a Markdown file is not valid UTF-8; it is not synced",
            );
            return Ok(());
        };
        let r = v.create_note(path, &text)?;
        let state = v
            .replica
            .notes
            .get(&r.id)
            .map(|n| n.encode_state())
            .unwrap_or_default();
        (r, Some(state))
    } else {
        if data.len() as u64 > max_attachment {
            mv.warn_once(
                &format!("big:{path}"),
                &format!(
                    "a file is larger than the server limit ({max_attachment} bytes); not synced"
                ),
            );
            return Ok(());
        }
        (v.add_attachment(path, &data, None)?, None)
    };
    let mut rec = FileRecord {
        disk: (r.path != path).then(|| path.to_string()),
        path: r.path.clone(),
        kind,
        hash: hash.clone(),
        size: st.size,
        mtime_ns: st.mtime_ns,
        checked_ns: now_ns(),
        bases: vec![],
    };
    if let Some(s) = state {
        push_base(&mut rec, s, &hash, true);
    }
    mv.state.files.insert(r.id.clone(), rec);
    mv.dirty = true;
    touched.insert(r.id);
    report.created += 1;
    Ok(())
}

/// Write step a for one recorded entry that is gone (trashed, removed) or
/// became a folder: remove the file, unless it was edited locally.
fn remove_gone(
    mv: &mut MirrorVault,
    v: &mut Vault,
    id: &str,
    writable: bool,
    touched: &mut BTreeSet<String>,
    report: &mut Report,
) -> Result<()> {
    let Some(mut rec) = mv.state.files.get(id).cloned() else {
        return Ok(());
    };
    let path = disk_path(&mv.dir, rec.disk())?;
    let state = disk_state(&path, &mut rec)?;
    mv.state.files.remove(id);
    mv.dirty = true;
    mv.missing_since.remove(id);
    let edited = match state {
        DiskState::Missing | DiskState::NotAFile => return Ok(()),
        DiskState::Unchanged(_) => {
            if remove_if_unchanged(&path, &rec.hash)? {
                prune_empty_parents(&path, &mv.dir);
                report.removed += 1;
                return Ok(());
            }
            // Saved at the last moment: it stays (and becomes a new note).
            None
        }
        DiskState::Modified(data, _) => Some(data),
    };
    // Edited here while trashed elsewhere: keep the edit in the (trashed)
    // note and leave the file in place, where the next scan re-creates it as
    // a new note.
    if let Some(data) = edited
        && writable
        && matches!(rec.kind, EntryKind::Note | EntryKind::Drawing)
        && v.entry(id).is_some()
        && let Ok(text) = String::from_utf8(data)
    {
        ingest_note(v, id, &rec, &text)?;
        touched.insert(id.to_string());
    }
    mv.warn_once(
        &format!("trashed:{id}"),
        "a file you edited locally was deleted or moved to the trash elsewhere; your copy is kept",
    );
    report.conflicts += 1;
    Ok(())
}

/// Write step b for one entry: follow a move or rename done elsewhere.
#[allow(clippy::too_many_arguments)]
fn apply_move(
    mv: &mut MirrorVault,
    v: &mut Vault,
    id: &str,
    target: &str,
    target_disk: &str,
    live_keys: &BTreeSet<String>,
    writable: bool,
    touched: &mut BTreeSet<String>,
    report: &mut Report,
) -> Result<()> {
    let Some(rec) = mv.state.files.get(id) else {
        return Ok(());
    };
    if rec.path == target && rec.disk() == target_disk {
        return Ok(());
    }
    let mut rec = rec.clone();
    if rec.path == target {
        // Not moved, but its file is shared with another entry whose path
        // differs only in case (recorded before case-insensitivity was
        // handled): leave that file to the other entry and write this one
        // afresh under its own name.
        mv.state.files.remove(id);
        mv.dirty = true;
        return Ok(());
    }
    let old = disk_path(&mv.dir, rec.disk())?;
    let new = disk_path(&mv.dir, target_disk)?;
    // A rename that only changes case is the same file on a case-insensitive
    // file system: nothing is "in the way".
    if mv.key(rec.disk()) != mv.key(target_disk) {
        let recorded = mv
            .state
            .files
            .iter()
            .any(|(other, r)| other != id && mv.key(r.disk()) == mv.key(target_disk));
        match stat(&new)? {
            Node::Missing => {}
            Node::File(_) if !recorded => {
                // An unknown local file is in the way: keep it as a conflict copy.
                let copy = conflict_name(target_disk, |q| mv.taken(q, live_keys));
                std::fs::rename(&new, disk_path(&mv.dir, &copy)?)
                    .context("keeping a conflicting local file")?;
                ui::warn(&format!(
                    "vault '{}': a local file was in the way of a note moved elsewhere; it was kept as a \
                     conflict copy next to it",
                    v.name()
                ));
                report.conflicts += 1;
            }
            // Another synced file or a folder is in the way: try again later.
            _ => return Ok(()),
        }
    }
    match disk_state(&old, &mut rec)? {
        DiskState::Missing | DiskState::NotAFile => {
            // Written afresh at the new place by step c.
            mv.state.files.remove(id);
        }
        state => {
            if let DiskState::Modified(data, _) = state
                && writable
                && matches!(rec.kind, EntryKind::Note | EntryKind::Drawing)
                && let Ok(text) = String::from_utf8(data)
            {
                let hash = content_hash(text.as_bytes());
                let base = ingest_note(v, id, &rec, &text)?;
                push_base(&mut rec, base, &hash, true);
                rec.hash = hash;
                touched.insert(id.to_string());
            }
            if let Some(parent) = new.parent() {
                fsutil::create_private_dir(parent)?;
            }
            std::fs::rename(&old, &new).context("moving a mirrored file")?;
            prune_empty_parents(&old, &mv.dir);
            rec.path = target.to_string();
            rec.disk = (target_disk != target).then(|| target_disk.to_string());
            mv.state.files.insert(id.to_string(), rec);
            mv.record_stat(id, &new);
            report.renamed += 1;
        }
    }
    mv.dirty = true;
    Ok(())
}

/// Write step c for an explicit folder.
fn write_folder(mv: &mut MirrorVault, id: &str, p: &str) -> Result<()> {
    let path = disk_path(&mv.dir, p)?;
    if stat(&path)? == Node::Missing {
        // Deleted here: reading the disk takes it to the trash once what
        // was in it went.
        if mv.state.folders.get(id).map(String::as_str) == Some(p) {
            return Ok(());
        }
        fsutil::create_private_dir(&path)?;
    }
    if path.is_dir() && mv.state.folders.get(id).map(String::as_str) != Some(p) {
        mv.state.folders.insert(id.to_string(), p.to_string());
        mv.dirty = true;
    }
    Ok(())
}

/// Write step c for a note: bring the file up to date with the document,
/// merging a local edit first if there is one.
#[allow(clippy::too_many_arguments)]
fn write_note(
    mv: &mut MirrorVault,
    v: &mut Vault,
    id: &str,
    kind: EntryKind,
    p: &str,
    disk: &str,
    live_keys: &BTreeSet<String>,
    writable: bool,
    touched: &mut BTreeSet<String>,
    report: &mut Report,
) -> Result<()> {
    let path = disk_path(&mv.dir, disk)?;
    let text = file_text(v, id, kind);
    let hash = content_hash(text.as_bytes());
    let Some(mut rec) = mv.state.files.get(id).cloned() else {
        // Not written yet. A file already there is adopted if identical,
        // otherwise kept as a conflict copy.
        let written_before = report.written;
        match stat(&path)? {
            Node::Other => {
                mv.warn_once(
                    &format!("notfile:{id}"),
                    &format!(
                        "vault '{}': a symlink, folder or special file is where a note would be written; the \
                         note is not mirrored",
                        v.name()
                    ),
                );
                return Ok(());
            }
            Node::File(_) => {
                let data = std::fs::read(&path)?;
                if content_hash(&data) != hash {
                    let copy = conflict_name(disk, |q| mv.taken(q, live_keys));
                    std::fs::rename(&path, disk_path(&mv.dir, &copy)?)
                        .context("keeping a conflicting local file")?;
                    ui::warn(&format!(
                        "vault '{}': a local file differed from the synced document at the same path; it was \
                         kept as a conflict copy next to it",
                        v.name()
                    ));
                    report.conflicts += 1;
                    if replace_if_unchanged(&path, text.as_bytes(), None)? != Replaced::Written {
                        return Ok(());
                    }
                    report.written += 1;
                }
            }
            Node::Missing => {
                if replace_if_unchanged(&path, text.as_bytes(), None)? != Replaced::Written {
                    return Ok(());
                }
                report.written += 1;
            }
        }
        // An identical file that was already there is adopted: read, not written.
        let adopted = report.written == written_before;
        let state = v
            .replica
            .notes
            .get(id)
            .map(|n| n.encode_state())
            .unwrap_or_default();
        let mut rec = FileRecord {
            path: p.to_string(),
            disk: (disk != p).then(|| disk.to_string()),
            kind,
            hash: hash.clone(),
            size: 0,
            mtime_ns: 0,
            checked_ns: 0,
            bases: vec![],
        };
        push_base(&mut rec, state, &hash, adopted);
        mv.state.files.insert(id.to_string(), rec);
        mv.record_stat(id, &path);
        return Ok(());
    };
    // A move that step b could not apply yet: the file at `disk` is not ours.
    if rec.path != p || rec.disk() != disk || rec.hash == hash {
        return Ok(());
    }
    let expected = match disk_state(&path, &mut rec)? {
        // Deleted locally; ingest() trashes it.
        DiskState::Missing | DiskState::NotAFile => return Ok(()),
        DiskState::Modified(data, st) => {
            if !writable {
                return Ok(());
            }
            let Ok(disk_text) = String::from_utf8(data) else {
                return Ok(());
            };
            let disk_hash = content_hash(disk_text.as_bytes());
            let base = ingest_note(v, id, &rec, &disk_text)?;
            push_base(&mut rec, base, &disk_hash, true);
            rec.hash = disk_hash;
            rec.set_stat(st);
            touched.insert(id.to_string());
            report.ingested += 1;
            st
        }
        DiskState::Unchanged(st) => st,
    };
    let text = file_text(v, id, kind);
    let hash = content_hash(text.as_bytes());
    let state = v
        .replica
        .notes
        .get(id)
        .map(|n| n.encode_state())
        .unwrap_or_default();
    if hash != rec.hash {
        match replace_if_unchanged(&path, text.as_bytes(), Some(expected))? {
            Replaced::Written => {}
            Replaced::Changed => {
                // Changed under us: the next pass ingests it.
                mv.state.files.insert(id.to_string(), rec);
                mv.dirty = true;
                return Ok(());
            }
            Replaced::Recovered(data) => {
                // An editor saved into the old file at the very last moment:
                // merge that save (written out by the next pass).
                if writable && let Ok(saved) = String::from_utf8(data) {
                    let saved_hash = content_hash(saved.as_bytes());
                    let base = ingest_note(v, id, &rec, &saved)?;
                    push_base(&mut rec, base, &saved_hash, true);
                    touched.insert(id.to_string());
                    report.ingested += 1;
                }
            }
        }
        rec.hash = hash.clone();
        report.written += 1;
    }
    push_base(&mut rec, state, &hash, false);
    mv.state.files.insert(id.to_string(), rec);
    mv.record_stat(id, &path);
    Ok(())
}

/// Write an attachment that was downloaded (outside the vault lock).
fn write_download(
    mv: &mut MirrorVault,
    id: &str,
    p: &str,
    disk: &str,
    data: &[u8],
    report: &mut Report,
) -> Result<()> {
    let path = disk_path(&mv.dir, disk)?;
    let hash = content_hash(data);
    match stat(&path)? {
        Node::Other => return Ok(()),
        Node::File(_) => {
            let current = std::fs::read(&path)?;
            if content_hash(&current) != hash {
                let copy = conflict_name(disk, |q| mv.taken(q, &BTreeSet::new()));
                std::fs::rename(&path, disk_path(&mv.dir, &copy)?)
                    .context("keeping a conflicting local file")?;
                report.conflicts += 1;
                if replace_if_unchanged(&path, data, None)? != Replaced::Written {
                    return Ok(());
                }
                report.written += 1;
            }
        }
        Node::Missing => {
            if replace_if_unchanged(&path, data, None)? != Replaced::Written {
                return Ok(());
            }
            report.written += 1;
        }
    }
    mv.state.files.insert(
        id.to_string(),
        FileRecord {
            path: p.to_string(),
            disk: (disk != p).then(|| disk.to_string()),
            kind: EntryKind::Attachment,
            hash,
            size: 0,
            mtime_ns: 0,
            checked_ns: 0,
            bases: vec![],
        },
    );
    mv.record_stat(id, &path);
    Ok(())
}

impl Mirror {
    /// Prepare the mirror for every vault open on the hub.
    pub async fn new(hub: Arc<Hub>, root: &Path) -> Result<Mirror> {
        Self::with_options(hub, root, MirrorOptions::default()).await
    }

    /// [`Mirror::new`] with options. A mirror directory that is missing
    /// although files were mirrored into it before (moved, renamed, an
    /// unmounted drive) is not re-created — every note would look deleted —
    /// unless `restore_missing` asks for a fresh copy.
    /// Mirror into `root`, taking it for this profile first
    /// ([`FolderClaim::take`]).
    pub async fn with_options(hub: Arc<Hub>, root: &Path, opts: MirrorOptions) -> Result<Mirror> {
        Mirror::open(hub, root, opts, None).await
    }

    /// Mirror into the folder `claim` holds (taken before, by `setup` or
    /// the desktop app).
    pub async fn with_claim(
        hub: Arc<Hub>,
        claim: Arc<FolderClaim>,
        opts: MirrorOptions,
    ) -> Result<Mirror> {
        let root = claim.root().to_path_buf();
        Mirror::open(hub, &root, opts, Some(claim)).await
    }

    async fn open(
        hub: Arc<Hub>,
        root: &Path,
        opts: MirrorOptions,
        claim: Option<Arc<FolderClaim>>,
    ) -> Result<Mirror> {
        if root.symlink_metadata().is_err() && !opts.restore_missing {
            let want = resolve_lenient(root);
            for v in hub.vaults() {
                if let Some(s) = stored_state(&v).await?
                    && s.root == want
                    && !s.files.is_empty()
                {
                    bail!(
                        "the mirror directory {} is missing, but notes were mirrored into it before (moved, \
                         renamed or not mounted?). Nothing was changed. Put it back and start again; to write a \
                         fresh copy there instead, add --restore-missing",
                        root.display()
                    );
                }
            }
        }
        fsutil::create_private_dir(root)?;
        let root = root
            .canonicalize()
            .with_context(|| format!("resolving {}", root.display()))?;
        // Nothing in the folder is read or written before it is this
        // profile's.
        let claim = match claim {
            Some(c) if c.root() == root => c,
            Some(c) => bail!(
                "the folder taken ({}) isn't the one to mirror ({})",
                c.root().display(),
                root.display()
            ),
            None => {
                let store = &hub.session.profiles;
                Arc::new(FolderClaim::take(
                    &root,
                    store,
                    &folder_claim::cli_label(store.name()),
                    opts.take_over,
                )?)
            }
        };
        // (Left over from writing the saved shapes' file.)
        fsutil::remove_stale_temp_files(&root, 1, STALE_TEMP_AGE);
        let fold = Fold {
            case: match opts.case_insensitive {
                Some(f) => f,
                None => is_case_insensitive(&root)
                    .with_context(|| format!("checking {}", root.display()))?,
            },
            unicode: match opts.unicode_insensitive {
                Some(f) => f,
                None => is_unicode_insensitive(&root)
                    .with_context(|| format!("checking {}", root.display()))?,
            },
        };
        tracing::debug!(?fold, "mirror: what the directory ignores in names");
        let mut m = Mirror {
            hub,
            root,
            claim,
            stopped: None,
            vaults: BTreeMap::new(),
            warned: BTreeSet::new(),
            opts,
            fold,
        };
        m.attach_all().await;
        Ok(m)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn set_options(&mut self, opts: MirrorOptions) {
        self.opts = opts;
    }

    /// Directory of a vault's files.
    pub fn vault_dir(&self, vault_id: &str) -> Option<&Path> {
        self.vaults.get(vault_id).map(|m| m.dir.as_path())
    }

    /// Attach a vault; a vault that cannot be mirrored is reported (once) and
    /// skipped, it does not stop the others.
    /// Mirror every open vault, the quick notes first: the folder named
    /// after them is theirs.
    async fn attach_all(&mut self) {
        if let Some(q) = self.hub.quick_notes().await {
            let id = q.lock().await.id().to_string();
            self.attach_or_warn(&id).await;
        }
        for id in self.hub.vault_ids() {
            self.attach_or_warn(&id).await;
        }
    }

    async fn attach_or_warn(&mut self, vault_id: &str) {
        if let Err(e) = self.attach(vault_id).await
            && self.warned.insert(format!("attach:{vault_id}"))
        {
            ui::warn(&format!("mirror: vault {vault_id} is not mirrored: {e:#}"));
        }
    }

    async fn attach(&mut self, vault_id: &str) -> Result<()> {
        if self.vaults.contains_key(vault_id) {
            return Ok(());
        }
        let Some(v) = self.hub.get(vault_id) else {
            return Ok(());
        };
        if !self.root.is_dir() {
            bail!("the mirror directory is missing");
        }
        let stored = stored_state(&v).await?;
        let name = v.lock().await.name().to_string();
        // Vault folders must differ even ignoring case where the file system
        // does ("Notes" and "notes" would share one folder), and from the
        // saved shapes' file.
        let taken: BTreeSet<String> = self
            .vaults
            .values()
            .map(|m| fold_key(self.fold, &m.state.dir_name))
            .chain([fold_key(self.fold, SHAPES_FILE)])
            .collect();
        let state = match stored {
            Some(s)
                if s.root == self.root && !taken.contains(&fold_key(self.fold, &s.dir_name)) =>
            {
                s
            }
            _ => {
                let dir_name = self.fresh_dir_name(&name, vault_id, &taken)?;
                MirrorState {
                    root: self.root.clone(),
                    dir_name,
                    ..MirrorState::default()
                }
            }
        };
        let dir = disk_path(&self.root, &state.dir_name)?;
        // A vault folder that vanished is not re-created (that would make
        // every note look deleted): the passes hold and report it instead.
        if state.files.is_empty() || dir.is_dir() || self.opts.restore_missing {
            fsutil::create_private_dir(&dir)?;
            fsutil::remove_stale_temp_files(&dir, 64, STALE_TEMP_AGE);
            if vault_marker(&dir).as_deref() != Some(vault_id)
                && let Err(e) = mark_vault_folder(&dir, vault_id)
            {
                tracing::debug!("mirror: cannot write the vault marker: {e}");
            }
        }
        self.vaults.insert(
            vault_id.to_string(),
            MirrorVault {
                dir,
                state,
                dirty: true,
                missing_since: BTreeMap::new(),
                held: false,
                fold: self.fold,
                warned: BTreeSet::new(),
                renamed: Vec::new(),
            },
        );
        Ok(())
    }

    /// Folder name for a vault without mirror state (first sync, or the state
    /// was lost). A folder that already holds files not mirrored for *this*
    /// vault — left behind by a deleted or left vault with the same name, or
    /// someone else's files — is never adopted: its files would be imported
    /// into this vault. A suffixed name is used instead.
    fn fresh_dir_name(
        &self,
        name: &str,
        vault_id: &str,
        taken: &BTreeSet<String>,
    ) -> Result<String> {
        let base = sanitize_dir_name(name, vault_id);
        let short = &vault_id[..vault_id.len().min(6)];
        for n in 1..100 {
            let cand = match n {
                1 => base.clone(),
                2 => format!("{base} ({short})"),
                k => format!("{base} ({short}) {}", k - 1),
            };
            if taken.contains(&fold_key(self.fold, &cand)) {
                continue;
            }
            let d = disk_path(&self.root, &cand)?;
            let foreign =
                has_mirrorable_content(&d) && vault_marker(&d).as_deref() != Some(vault_id);
            if foreign {
                continue;
            }
            if n > 1 {
                ui::status(&format!(
                    "mirror: vault '{name}' goes into the folder '{cand}' ('{base}' already holds other files, \
                     which are left alone)"
                ));
            }
            return Ok(cand);
        }
        bail!("no free folder name for vault '{name}' in the mirror directory")
    }

    /// The mirror directory itself vanished while running (unmounted, moved):
    /// say so once and do nothing until it is back.
    fn root_missing(&mut self) -> bool {
        if self.root.is_dir() {
            if self.warned.remove("root-missing") {
                ui::status(&format!(
                    "mirror: {} is back; syncing files again",
                    self.root.display()
                ));
            }
            return false;
        }
        if self.warned.insert("root-missing".into()) {
            ui::warn(&format!(
                "the mirror directory {} disappeared (moved, renamed or unmounted?). Nothing is deleted or \
                 written while it is gone; put it back to resume",
                self.root.display()
            ));
        }
        true
    }

    /// Before anything in the folder is read or written: still the folder
    /// taken (not another made under its name), and the vault's folder not
    /// another Markdown folder. If not, the mirror stops for good.
    fn still_ours(&mut self, vault_dir: Option<&Path>) -> Result<()> {
        if self.stopped.is_none() && !self.claim.holds() {
            self.stopped = Some(format!(
                "{} was replaced by another folder of that name while being kept in sync: start again to keep \
                 the new one",
                self.root.display()
            ));
        }
        if self.stopped.is_none()
            && let Some(d) = vault_dir.filter(|d| folder_claim::holds_marker(d))
        {
            self.stopped = Some(format!(
                "{} holds a {} (another Markdown folder) inside {}: stopped, before touching either. Move it \
                 out, then start again",
                d.display(),
                folder_claim::MARKER,
                self.root.display()
            ));
        }
        match &self.stopped {
            Some(why) => bail!("{why}"),
            None => Ok(()),
        }
    }

    async fn save_state(&mut self, vault_id: &str) -> Result<()> {
        let (Some(mv), Some(v)) = (self.vaults.get_mut(vault_id), self.hub.get(vault_id)) else {
            return Ok(());
        };
        if !mv.dirty {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&mv.state)?;
        v.lock().await.store().save_aux("mirror", &bytes)?;
        mv.dirty = false;
        Ok(())
    }

    /// Full two-way pass over every vault: ingest disk changes, write remote
    /// changes, then pick up anything created along the way (conflict
    /// copies). With `final_pass`, pending deletions are applied immediately.
    /// A vault that fails is reported and does not stop the others.
    pub async fn reconcile_all(&mut self, final_pass: bool) -> Result<Report> {
        let mut total = Report::default();
        self.attach_all().await;
        let ids: Vec<String> = self.vaults.keys().cloned().collect();
        for id in ids {
            match self.reconcile_vault(&id, final_pass).await {
                Ok(r) => total.add(r),
                Err(_) if self.stopped.is_some() => break,
                Err(e) => ui::warn(&format!("mirror: {e:#}")),
            }
        }
        if let Some(why) = &self.stopped {
            bail!("{why}");
        }
        Ok(total)
    }

    async fn reconcile_vault(&mut self, id: &str, final_pass: bool) -> Result<Report> {
        let mut r = self.ingest(id, false).await?;
        r.add(self.write_remote(id, &Scope::All).await?);
        let second = self.ingest(id, final_pass).await?;
        r.add(second);
        r.held = second.held;
        r.add(self.write_remote(id, &Scope::All).await?);
        self.save_state(id).await?;
        Ok(r)
    }

    /// Disk → CRDT for one vault.
    pub async fn ingest(&mut self, vault_id: &str, final_pass: bool) -> Result<Report> {
        let mut report = Report::default();
        let vault_dir = self.vaults.get(vault_id).map(|m| m.dir.clone());
        self.still_ours(vault_dir.as_deref())?;
        if self.root_missing() {
            return Ok(report);
        }
        let Some(shared) = self.hub.get(vault_id) else {
            return Ok(report);
        };
        let opts = self.opts;
        let root = self.root.clone();
        // Never ask the network while holding the vault lock.
        let max_attachment = self.hub.limits().await.max_attachment_bytes;
        let Some(mv) = self.vaults.get_mut(vault_id) else {
            return Ok(report);
        };
        let Scanned {
            files: disk,
            empty_dirs,
            nested,
        } = scan_dir(&mv.dir);
        if let Some(n) = nested {
            let why = format!(
                "{} holds a {} (another Markdown folder) inside {}: stopped, before touching either. Move it out, \
                 then start again",
                n.display(),
                folder_claim::MARKER,
                self.root.display()
            );
            self.stopped = Some(why.clone());
            bail!(why);
        }
        let mut v = shared.lock().await;
        let name = v.name().to_string();
        let writable = !self.hub.read_only && v.require_writable().is_ok();
        let mut touched: BTreeSet<String> = BTreeSet::new();
        let live = v.paths();
        // Disk paths that belong to a recorded file, or to a live entry not
        // written yet (write_remote adopts or resolves what is there).
        let assigned = assign_disk_paths(&mirrored_entries(&v), &mv.state.files, mv.fold);
        let claimed: BTreeSet<String> = mv
            .state
            .files
            .values()
            .map(|r| mv.key(r.disk()))
            .chain(assigned.values().map(|d| mv.key(d)))
            .collect();

        // 1. Recorded files: modified or missing?
        let ids: Vec<String> = mv.state.files.keys().cloned().collect();
        for id in &ids {
            if let Err(e) = ingest_record(mv, &mut v, id, writable, &mut touched, &mut report) {
                mv.entry_failed(&name, id, &e);
            }
        }

        // 2. New files: renames (same content as a missing file) or creations.
        let mut new_files: Vec<(String, Stat)> = disk
            .iter()
            .filter(|(p, _)| !claimed.contains(&mv.key(p)))
            .map(|(p, s)| (p.clone(), *s))
            .collect();
        // Notes first: a file in the quick notes needs a note linking to it.
        new_files.sort_by_key(|(p, _)| !paths::is_note(p));
        if writable {
            for (path, st) in new_files {
                if let Err(e) = ingest_new_file(
                    mv,
                    &mut v,
                    &path,
                    st,
                    max_attachment,
                    &mut touched,
                    &mut report,
                ) {
                    mv.entry_failed(&name, &path, &e);
                }
            }
        }

        // 3. Missing long enough (or final pass): move to the trash — unless
        // so many vanished at once that it looks like a moved or unmounted
        // folder rather than deletions (never applied without confirmation,
        // not even in a final pass).
        let total = mv.state.files.len();
        let missing = mv.missing_since.len();
        let dir_gone = total > 0 && !mv.dir.is_dir();
        let quick = v.is_quick_notes();
        let many = if quick {
            missing > QUICK_MASS_DELETE_MIN_FILES
        } else {
            missing > MASS_DELETE_MIN_FILES && missing * 2 > total
        };
        let mass = missing > 0 && (dir_gone || many);
        let mut expired: Vec<String> = mv
            .missing_since
            .iter()
            .filter(|(_, t)| final_pass || t.elapsed() >= RENAME_WINDOW)
            .map(|(id, _)| id.clone())
            .collect();
        if opts.restore_missing && missing > 0 {
            // Forget them all: write_remote writes them again.
            for id in std::mem::take(&mut mv.missing_since).into_keys() {
                mv.state.files.remove(&id);
                report.restored += 1;
            }
            mv.dirty = true;
            mv.held = false;
            expired.clear();
        } else if mass && !opts.allow_mass_delete {
            if !mv.held {
                let what = if dir_gone {
                    format!("its folder {} is gone", mv.dir.display())
                } else {
                    format!("{missing} of {total} mirrored files disappeared at once")
                };
                let (nothing, gone) = if quick {
                    ("Nothing was deleted", "deletes those quick notes for good")
                } else {
                    ("Nothing was moved to the trash", "moves them to the trash")
                };
                ui::warn(&format!(
                    "vault '{name}': {what}. {nothing}. If the folder was moved, renamed or \
                     unmounted, put it back. If you deleted the files on purpose, stop `notekpr sync` and run \
                     `notekpr sync --once --allow-mass-delete` ({gone}), or \
                     `--restore-missing` to get the files back"
                ));
            }
            mv.held = true;
            report.held = missing;
            expired.clear();
        } else if mv.held {
            mv.held = false;
            ui::status(&format!(
                "vault '{name}': the missing files are back; deletions are synced again"
            ));
        }
        for id in expired {
            mv.missing_since.remove(&id);
            if writable && v.entry(&id).is_some_and(|e| e.is_live()) {
                if let Err(e) = v.trash_id(&id) {
                    mv.entry_failed(&name, &id, &e);
                    continue;
                }
                report.trashed += 1;
                touched.insert(id.clone());
            }
            // Read-only vaults: forgetting the record makes write_remote restore the file.
            mv.state.files.remove(&id);
            mv.dirty = true;
        }

        // 4. Explicit folders: new empty directories, removed folder entries.
        if writable && !mv.held && mv.dir.is_dir() {
            for d in &empty_dirs {
                let dk = mv.key(d);
                let known = mv.state.folders.values().any(|p| mv.key(p) == dk)
                    || live.keys().any(|p| {
                        let pk = mv.key(p);
                        pk == dk || paths::is_within(&pk, &dk)
                    });
                if !known && let Ok(id) = v.create_folder(d) {
                    mv.state.folders.insert(id.clone(), d.clone());
                    mv.dirty = true;
                    touched.insert(id);
                    report.created += 1;
                }
            }
            let gone: Vec<(String, String)> = mv
                .state
                .folders
                .iter()
                .filter(|(_, p)| disk_path(&mv.dir, p).is_ok_and(|d| !d.is_dir()))
                .map(|(id, p)| (id.clone(), p.clone()))
                .collect();
            for (id, p) in gone {
                // What's in it goes to the trash first (or comes back): until
                // then the folder stays, and isn't made again on disk.
                if !opts.restore_missing && v.paths().keys().any(|q| paths::is_within(q, &p)) {
                    continue;
                }
                mv.state.folders.remove(&id);
                mv.dirty = true;
                // Restoring: written again.
                if opts.restore_missing {
                    continue;
                }
                if v.entry(&id).is_some_and(|e| e.is_live()) {
                    // With what's left in it that a newer release added (not
                    // on disk: this one doesn't know its kind).
                    if let Err(e) = v.trash_path(&p) {
                        mv.entry_failed(&name, &id, &e);
                        continue;
                    }
                    report.trashed += 1;
                    touched.insert(id);
                }
            }
        }

        // 5. With the Personal storage: the saved shapes' file, edited here.
        let mut shapes_changed = false;
        if v.is_quick_notes() {
            match sync_shapes(mv, &root, &mut v, writable, false) {
                Ok(done) => {
                    shapes_changed = done.ingested;
                    report.ingested += usize::from(done.ingested);
                }
                Err(e) => mv.entry_failed(&name, SHAPES_FILE, &e),
            }
        }

        let changed = !touched.is_empty() || shapes_changed;
        if changed {
            v.save()?;
        }
        let quick = v.is_quick_notes();
        drop(v);
        let renamed = std::mem::take(&mut mv.renamed);
        if changed {
            self.hub
                .local_changed(vault_id, touched.into_iter().collect(), true)
                .await;
        }
        // The quick notes keep no trash: what was deleted goes for good.
        if quick
            && report.trashed > 0
            && let Err(e) = crate::ops::purge_deleted_quick_notes(&self.hub).await
        {
            ui::warn(&format!("quick notes: {e:#}"));
        }
        for id in renamed {
            if let Err(e) = crate::note_shares::refresh_meta(&self.hub.session, &shared, &id).await
            {
                ui::warn(&format!("{e:#}"));
            }
        }
        if report.local_changes() > 0 {
            ui::status(&format!(
                "vault '{name}': {} local edit(s), {} new, {} moved, {} {}",
                report.ingested,
                report.created,
                report.renamed,
                report.trashed,
                if quick { "deleted" } else { "trashed" }
            ));
        }
        Ok(report)
    }

    /// CRDT → disk for one vault.
    pub async fn write_remote(&mut self, vault_id: &str, scope: &Scope) -> Result<Report> {
        let mut report = Report::default();
        let vault_dir = self.vaults.get(vault_id).map(|m| m.dir.clone());
        self.still_ours(vault_dir.as_deref())?;
        if self.root_missing() {
            return Ok(report);
        }
        let Some(shared) = self.hub.get(vault_id) else {
            return Ok(report);
        };
        let restore = self.opts.restore_missing;
        let root = self.root.clone();
        let Some(mv) = self.vaults.get_mut(vault_id) else {
            return Ok(report);
        };
        if !mv.dir.is_dir() {
            // A vault folder that vanished is not re-created behind the
            // user's back (ingest holds its deletions and says why).
            if !mv.state.files.is_empty() && !restore {
                return Ok(report);
            }
            fsutil::create_private_dir(&mv.dir)?;
        }
        let mut downloads: Vec<(String, String, String)> = Vec::new();
        let mut touched: BTreeSet<String> = BTreeSet::new();
        let name;
        let mut shapes_changed = false;
        {
            let mut v = shared.lock().await;
            if v.read_only.is_some() {
                return Ok(report);
            }
            name = v.name().to_string();
            let writable = !self.hub.read_only && v.require_writable().is_ok();
            let mut live: BTreeMap<String, (String, notekpr_core::doc::Entry)> = BTreeMap::new();
            for (p, e) in v.paths() {
                if !is_safe_vault_path(&p) {
                    mv.warn_once(
                        &format!("unsafe:{}", e.id),
                        &format!(
                            "vault '{name}' contains an entry with a hidden or unsupported path; it is not mirrored"
                        ),
                    );
                    continue;
                }
                live.insert(e.id.clone(), (p, e));
            }
            let live_keys: BTreeSet<String> = live.values().map(|(p, _)| mv.key(p)).collect();

            // a. Entries that are gone (trashed, removed) or became folders.
            let gone: Vec<String> = mv
                .state
                .files
                .keys()
                .filter(|id| {
                    live.get(*id)
                        .is_none_or(|(_, e)| e.kind == EntryKind::Folder)
                })
                .cloned()
                .collect();
            for id in gone {
                if let Err(e) = remove_gone(mv, &mut v, &id, writable, &mut touched, &mut report) {
                    mv.entry_failed(&name, &id, &e);
                }
            }

            // Where each entry lives on disk (distinct even ignoring case).
            let assigned = assign_disk_paths(&live, &mv.state.files, mv.fold);
            let disk_of = |id: &str, p: &String| assigned.get(id).unwrap_or(p).clone();

            // b. Moves/renames done elsewhere.
            for (id, (p, _)) in &live {
                if let Err(e) = apply_move(
                    mv,
                    &mut v,
                    id,
                    p,
                    &disk_of(id, p),
                    &live_keys,
                    writable,
                    &mut touched,
                    &mut report,
                ) {
                    mv.entry_failed(&name, id, &e);
                }
            }

            // c. Content.
            for (id, (p, e)) in &live {
                let in_scope = match scope {
                    Scope::All => true,
                    Scope::Objects(set) => set.contains(id) || !mv.state.files.contains_key(id),
                };
                if !in_scope {
                    continue;
                }
                let res = match e.kind {
                    EntryKind::Folder => write_folder(mv, id, p),
                    EntryKind::Attachment => {
                        if !mv.state.files.contains_key(id) {
                            downloads.push((id.clone(), p.clone(), disk_of(id, p)));
                        }
                        Ok(())
                    }
                    EntryKind::Note | EntryKind::Drawing => write_note(
                        mv,
                        &mut v,
                        id,
                        e.kind,
                        p,
                        &disk_of(id, p),
                        &live_keys,
                        writable,
                        &mut touched,
                        &mut report,
                    ),
                };
                if let Err(err) = res {
                    mv.entry_failed(&name, id, &err);
                }
            }

            // d. Folder entries removed elsewhere: drop their directory if empty.
            let live_folders: BTreeSet<&String> = live
                .iter()
                .filter(|(_, (_, e))| e.kind == EntryKind::Folder)
                .map(|(id, _)| id)
                .collect();
            let stale: Vec<(String, String)> = mv
                .state
                .folders
                .iter()
                .filter(|(id, _)| !live_folders.contains(id))
                .map(|(i, p)| (i.clone(), p.clone()))
                .collect();
            for (id, p) in stale {
                mv.state.folders.remove(&id);
                mv.dirty = true;
                if let Ok(d) = disk_path(&mv.dir, &p)
                    && std::fs::remove_dir(&d).is_ok()
                {
                    prune_empty_parents(&d, &mv.dir);
                    report.removed += 1;
                }
            }

            // e. With the Personal storage: the saved shapes' file.
            if v.is_quick_notes() {
                match sync_shapes(mv, &root, &mut v, writable, true) {
                    Ok(done) => {
                        shapes_changed = done.ingested;
                        report.ingested += usize::from(done.ingested);
                        report.written += usize::from(done.written);
                    }
                    Err(e) => mv.entry_failed(&name, SHAPES_FILE, &e),
                }
            }
            if !touched.is_empty() || shapes_changed {
                v.save()?;
            }
        }

        // Attachments are downloaded without holding the vault lock.
        for (id, p, disk) in downloads {
            let data = match self.hub.session.attachment(&shared, &id).await {
                Ok(d) => d,
                Err(e) => {
                    tracing::debug!("attachment not available yet: {e:#}");
                    continue;
                }
            };
            if let Err(e) = write_download(mv, &id, &p, &disk, &data, &mut report) {
                mv.entry_failed(&name, &id, &e);
            }
        }

        if !touched.is_empty() || shapes_changed {
            self.hub
                .local_changed(vault_id, touched.into_iter().collect(), true)
                .await;
        }
        let written = report.written + report.removed + report.renamed;
        if written > 0 {
            ui::status(&format!(
                "vault '{name}': {} file(s) updated, {} moved, {} removed",
                report.written, report.renamed, report.removed
            ));
        }
        Ok(report)
    }

    /// Start (or restart) watching the mirror directory. On failure (the
    /// inotify watch limit, an unsupported file system, the directory is
    /// gone) the mirror keeps working by scanning every few seconds.
    fn watch_root(&mut self, watcher: &mut Option<notify::RecommendedWatcher>) -> bool {
        use notify::{RecursiveMode, Watcher};
        let Some(w) = watcher.as_mut() else {
            return false;
        };
        if !self.root.is_dir() {
            return false;
        }
        let _ = w.unwatch(&self.root);
        match w.watch(&self.root, RecursiveMode::Recursive) {
            Ok(()) => {
                if self.warned.remove("watch") {
                    ui::status("mirror: watching the directory for changes again");
                }
                true
            }
            Err(e) => {
                self.watch_failed(&e.to_string());
                false
            }
        }
    }

    fn watch_failed(&mut self, e: &str) {
        if self.warned.insert("watch".into()) {
            ui::warn(&format!(
                "mirror: cannot watch {} for changes ({e}); scanning it every {}s instead. On Linux, raising \
                 fs.inotify.max_user_watches usually helps",
                self.root.display(),
                POLL_EVERY.as_secs()
            ));
        }
    }

    async fn local_pass(&mut self) {
        for id in self.vaults.keys().cloned().collect::<Vec<_>>() {
            if let Err(e) = self.ingest(&id, false).await {
                ui::warn(&format!("mirror: {e:#}"));
            }
            if let Err(e) = self
                .write_remote(&id, &Scope::Objects(BTreeSet::new()))
                .await
            {
                ui::warn(&format!("mirror: {e:#}"));
            }
            if let Err(e) = self.save_state(&id).await {
                ui::warn(&format!("mirror: saving the mirror state: {e:#}"));
            }
        }
    }

    /// Watch the directory and the hub until `shutdown`.
    pub async fn run(mut self, mut shutdown: watch::Receiver<bool>) -> Result<()> {
        let (tx, mut fs_rx) = mpsc::unbounded_channel::<std::result::Result<(), String>>();
        let mut watcher =
            match notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
                Ok(ev) => {
                    let relevant = ev.paths.iter().any(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| !is_ignored_name(n))
                    });
                    if relevant && !matches!(ev.kind, notify::EventKind::Access(_)) {
                        let _ = tx.send(Ok(()));
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                }
            }) {
                Ok(w) => Some(w),
                Err(e) => {
                    self.watch_failed(&e.to_string());
                    None
                }
            };
        let mut watching = self.watch_root(&mut watcher);
        let mut watched = dir_ident(&self.root);
        let mut events = self.hub.subscribe();
        // Close the gap between the caller's initial pass and the watch starting.
        if let Err(e) = self.reconcile_all(false).await {
            ui::warn(&format!("mirror: {e:#}"));
        }
        let mut full = tokio::time::interval(FULL_SCAN_EVERY);
        full.tick().await;
        let mut poll = tokio::time::interval(POLL_EVERY);
        poll.tick().await;
        let mut pending_remote: BTreeMap<String, Scope> = BTreeMap::new();
        let mut remote_deadline: Option<tokio::time::Instant> = None;
        let mut deletion_check = tokio::time::interval(RENAME_WINDOW);
        loop {
            if let Some(why) = self.stopped.clone() {
                for id in self.vaults.keys().cloned().collect::<Vec<_>>() {
                    let _ = self.save_state(&id).await;
                }
                bail!("{why}");
            }
            let remote_sleep = async {
                match remote_deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                Some(change) = fs_rx.recv() => {
                    if let Err(e) = change {
                        // Events may be missing from now on: scan instead.
                        self.watch_failed(&e);
                        watching = false;
                        continue;
                    }
                    tracing::debug!("mirror: file system change");
                    tokio::time::sleep(DEBOUNCE).await;
                    while let Ok(Ok(())) = fs_rx.try_recv() {}
                    self.local_pass().await;
                }
                ev = events.recv() => match ev {
                    Ok(HubEvent::Changed { vault_id, objects, index_changed, purged, .. }) => {
                        let entry = pending_remote.entry(vault_id).or_insert_with(|| Scope::Objects(BTreeSet::new()));
                        if index_changed || !purged.is_empty() {
                            *entry = Scope::All;
                        } else if let Scope::Objects(set) = entry {
                            set.extend(objects);
                        }
                        remote_deadline.get_or_insert_with(|| tokio::time::Instant::now() + REMOTE_DEBOUNCE);
                    }
                    Ok(HubEvent::VaultAdded { vault_id }) => {
                        self.attach_or_warn(&vault_id).await;
                        pending_remote.insert(vault_id, Scope::All);
                        remote_deadline.get_or_insert_with(|| tokio::time::Instant::now() + REMOTE_DEBOUNCE);
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        for id in self.vaults.keys() {
                            pending_remote.insert(id.clone(), Scope::All);
                        }
                        remote_deadline.get_or_insert_with(tokio::time::Instant::now);
                    }
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                },
                _ = remote_sleep => {
                    remote_deadline = None;
                    for (id, scope) in std::mem::take(&mut pending_remote) {
                        if let Err(e) = self.write_remote(&id, &scope).await {
                            ui::warn(&format!("mirror: {e:#}"));
                        }
                        if let Err(e) = self.save_state(&id).await {
                            ui::warn(&format!("mirror: saving the mirror state: {e:#}"));
                        }
                    }
                }
                _ = deletion_check.tick() => {
                    // Held vaults (mass disappearance) are re-checked by the full scan.
                    let has_missing = self.vaults.values().any(|m| !m.held && !m.missing_since.is_empty());
                    if has_missing {
                        for id in self.vaults.keys().cloned().collect::<Vec<_>>() {
                            if let Err(e) = self.ingest(&id, false).await {
                                ui::warn(&format!("mirror: {e:#}"));
                            }
                            let _ = self.save_state(&id).await;
                        }
                    }
                }
                _ = poll.tick() => {
                    if !watching {
                        watching = self.watch_root(&mut watcher);
                        watched = dir_ident(&self.root);
                        self.local_pass().await;
                    }
                }
                _ = full.tick() => {
                    // Another folder by that name isn't the one taken: it
                    // may be someone else's.
                    let _ = self.still_ours(None);
                    // The directory may have been removed and re-created
                    // (remounted): its old watch is gone.
                    let ident = dir_ident(&self.root);
                    if ident.is_none() {
                        watching = false;
                    } else if !watching || ident != watched {
                        watching = self.watch_root(&mut watcher);
                        watched = ident;
                    }
                    if let Err(e) = self.reconcile_all(false).await {
                        ui::warn(&format!("mirror: {e:#}"));
                    }
                }
                _ = shutdown.changed() => {
                    for id in self.vaults.keys().cloned().collect::<Vec<_>>() {
                        let _ = self.save_state(&id).await;
                    }
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
