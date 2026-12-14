//! CRDT document model (yrs, binary-compatible with Yjs update format v1).
//!
//! Every vault has exactly two kinds of objects:
//!
//! * the **index** (object id [`INDEX_OBJECT_ID`]): a map of entry id → entry
//!   (path, kind, timestamps). Renames, moves, folder creation and trash are
//!   CRDT map edits, so they merge offline like everything else.
//! * one **note** object per Markdown document, holding the source text in a
//!   single `Y.Text`. Markdown stays the canonical representation.
//!
//! Attachments are entries in the index whose bytes live in encrypted blobs.
//! The Personal storage's index (the quick notes' vault) also holds the
//! person's saved shapes (another root map, [`crate::library`]); a release that doesn't know a root map
//! leaves it alone and keeps it in what it encodes.
//!
//! [`INDEX_OBJECT_ID`]: crate::protocol::INDEX_OBJECT_ID

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use yrs::updates::decoder::Decode;
use yrs::{
    Any, Doc, GetString, Map, MapPrelim, MapRef, Out, ReadTxn, StateVector, Text, TextRef,
    Transact, Update,
};

use crate::textdiff::{self, Edit};
use crate::{order, paths};

/// Transaction origin used for edits made by the local user.
pub const LOCAL_ORIGIN: &str = "local";
/// Transaction origin used when integrating updates received from elsewhere.
/// Everything else (local edits, undo/redo) is reported as a local update.
pub const REMOTE_ORIGIN: &str = "remote";
const NOTE_TEXT: &str = "content";
const INDEX_FILES: &str = "files";
const INDEX_LIBRARY: &str = "library";

#[derive(Debug, thiserror::Error)]
pub enum DocError {
    #[error("invalid CRDT update: {0}")]
    BadUpdate(String),
}

pub type Result<T> = std::result::Result<T, DocError>;

/// Collects the binary updates produced by local transactions.
#[derive(Clone, Default)]
struct LocalUpdates(Arc<Mutex<Vec<Vec<u8>>>>);

impl LocalUpdates {
    fn attach(&self, doc: &Doc) {
        let sink = self.0.clone();
        doc.observe_update_v1("notekpr-local", move |txn, e| {
            if !is_remote(txn.origin()) {
                sink.lock().unwrap().push(e.update.clone());
            }
        })
        .expect("observer registration on a fresh doc");
    }

    fn take(&self) -> Option<Vec<u8>> {
        let mut v = std::mem::take(&mut *self.0.lock().unwrap());
        match v.len() {
            0 => None,
            1 => v.pop(),
            _ => Some(
                yrs::merge_updates_v1(v.iter().map(|u| u.as_slice())).expect("merging own updates"),
            ),
        }
    }
}

/// Revisions come from one counter for every document, so a document
/// replaced by another (a snapshot loaded, say) never repeats one.
static REVISIONS: AtomicU64 = AtomicU64::new(1);

/// A number that changes with every change to a document, local or remote:
/// what was worked out from it is stale when the number differs.
#[derive(Clone)]
struct Revision(Arc<AtomicU64>);

impl Default for Revision {
    fn default() -> Self {
        Revision(Arc::new(AtomicU64::new(
            REVISIONS.fetch_add(1, Ordering::Relaxed),
        )))
    }
}

impl Revision {
    fn attach(&self, doc: &Doc) {
        let n = self.0.clone();
        doc.observe_update_v1("notekpr-revision", move |_, _| {
            n.store(REVISIONS.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
        })
        .expect("observer registration on a fresh doc");
    }

    fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

fn is_remote(origin: Option<&yrs::Origin>) -> bool {
    origin.is_some_and(|o| o.as_ref() == REMOTE_ORIGIN.as_bytes())
}

fn decode(update: &[u8]) -> Result<Update> {
    check_plausible(update)?;
    Update::decode_v1(update).map_err(|e| DocError::BadUpdate(e.to_string()))
}

/// Refuse an update whose header claims more clients than its bytes could
/// hold. yrs reserves a hash table for the claimed count before reading
/// them, so a 7-byte update declaring a billion clients made it allocate and
/// initialise ~2 GB (found by fuzzing; any member could have crashed the
/// others' tabs). Each client entry takes at least three bytes (block
/// count, client id, clock).
fn check_plausible(update: &[u8]) -> Result<()> {
    let mut clients: u64 = 0;
    let mut used = 0;
    for (i, b) in update.iter().take(5).enumerate() {
        clients |= u64::from(b & 0x7f) << (7 * i);
        used = i + 1;
        if b & 0x80 == 0 {
            break;
        }
    }
    let rest = (update.len() - used) as u64;
    if clients > rest / 3 {
        return Err(DocError::BadUpdate(format!(
            "update declares {clients} clients in {} bytes",
            update.len()
        )));
    }
    Ok(())
}

fn apply(doc: &Doc, update: &[u8]) -> Result<()> {
    let u = decode(update)?;
    doc.transact_mut_with(REMOTE_ORIGIN)
        .apply_update(u)
        .map_err(|e| DocError::BadUpdate(e.to_string()))
}

/// Merge several updates (e.g. before encrypting a batch).
pub fn merge_updates(updates: &[Vec<u8>]) -> Result<Vec<u8>> {
    yrs::merge_updates_v1(updates.iter().map(|u| u.as_slice()))
        .map_err(|e| DocError::BadUpdate(e.to_string()))
}

/// A Markdown note.
pub struct NoteDoc {
    doc: Doc,
    text: TextRef,
    local: LocalUpdates,
    revision: Revision,
    undo: Option<yrs::UndoManager>,
}

impl Default for NoteDoc {
    fn default() -> Self {
        Self::new()
    }
}

impl NoteDoc {
    pub fn new() -> Self {
        let doc = Doc::new();
        let text = doc.get_or_insert_text(NOTE_TEXT);
        let local = LocalUpdates::default();
        local.attach(&doc);
        let revision = Revision::default();
        revision.attach(&doc);
        NoteDoc {
            doc,
            text,
            local,
            revision,
            undo: None,
        }
    }

    /// Build from a full state (snapshot) and/or a series of updates.
    pub fn from_updates<'a>(updates: impl IntoIterator<Item = &'a [u8]>) -> Result<Self> {
        let d = Self::new();
        for u in updates {
            d.apply_update(u)?;
        }
        Ok(d)
    }

    pub fn doc(&self) -> &Doc {
        &self.doc
    }

    /// Changes with every change to the note (its text, or a drawing's
    /// scene), local or remote; never the same for two documents.
    pub fn revision(&self) -> u64 {
        self.revision.get()
    }

    /// Apply a remote update. Idempotent: re-applying a known update is a no-op.
    pub fn apply_update(&self, update: &[u8]) -> Result<()> {
        apply(&self.doc, update)
    }

    pub fn text(&self) -> String {
        self.text.get_string(&self.doc.transact())
    }

    /// Text length in UTF-8 bytes.
    pub fn len(&self) -> usize {
        self.text.len(&self.doc.transact()) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Replace the content by diffing against the current text. Returns the
    /// resulting update, or `None` if nothing changed.
    pub fn set_text(&self, new: &str) -> Option<Vec<u8>> {
        let old = self.text();
        if old == new {
            return None;
        }
        self.apply_edits(&textdiff::diff(&old, new))
    }

    /// Apply a list of splices as one local transaction.
    pub fn apply_edits(&self, edits: &[Edit]) -> Option<Vec<u8>> {
        if edits.is_empty() {
            return None;
        }
        {
            let mut txn = self.doc.transact_mut_with(LOCAL_ORIGIN);
            for e in edits {
                match e {
                    Edit::Delete { at, len } => {
                        self.text.remove_range(&mut txn, *at as u32, *len as u32)
                    }
                    Edit::Insert { at, text } => self.text.insert(&mut txn, *at as u32, text),
                }
            }
        }
        self.take_local_update()
    }

    /// Delete `delete` bytes at `at` and insert `insert` there.
    pub fn splice(&self, at: usize, delete: usize, insert: &str) -> Option<Vec<u8>> {
        let mut edits = Vec::with_capacity(2);
        if delete > 0 {
            edits.push(Edit::Delete { at, len: delete });
        }
        if !insert.is_empty() {
            edits.push(Edit::Insert {
                at,
                text: insert.to_string(),
            });
        }
        self.apply_edits(&edits)
    }

    /// Updates produced locally since the last call (edits, undo, redo).
    pub fn take_local_update(&self) -> Option<Vec<u8>> {
        self.local.take()
    }

    /// Full state encoded as a single update (used for snapshots and caches).
    ///
    /// Never contains deleted text. The undo manager keeps deleted items
    /// alive in this document so they can be restored, and encoding them as
    /// they are would hand text the user deleted to whoever reads the result,
    /// e.g. people a note is shared with later. Re-encoding through a fresh
    /// document lets yrs garbage-collect them.
    pub fn encode_state(&self) -> Vec<u8> {
        let raw = self
            .doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        if self.undo.is_none() {
            return raw;
        }
        let fresh = Doc::new();
        match apply(&fresh, &raw) {
            Ok(()) => fresh
                .transact()
                .encode_state_as_update_v1(&StateVector::default()),
            Err(_) => {
                debug_assert!(false, "own state must re-apply");
                raw
            }
        }
    }

    pub fn state_vector(&self) -> StateVector {
        self.doc.transact().state_vector()
    }

    /// Everything the holder of `sv` is missing.
    pub fn encode_diff(&self, sv: &StateVector) -> Vec<u8> {
        self.doc.transact().encode_state_as_update_v1(sv)
    }

    /// Track local edits for undo/redo.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub fn enable_undo(&mut self) {
        self.enable_undo_with_clock(|| crate::now_ms() as u64);
    }

    /// Track local edits for undo/redo; `now_ms` groups edits made in quick succession.
    pub fn enable_undo_with_clock(&mut self, now_ms: impl Fn() -> u64 + Send + Sync + 'static) {
        let opts = yrs::undo::Options {
            capture_timeout_millis: 600,
            tracked_origins: Default::default(),
            capture_transaction: None,
            timestamp: Arc::new(now_ms),
            init_undo_stack: Vec::new(),
            init_redo_stack: Vec::new(),
        };
        let mut mgr = yrs::UndoManager::with_options(opts);
        mgr.expand_scope(&self.doc, &self.text);
        mgr.include_origin(LOCAL_ORIGIN);
        self.undo = Some(mgr);
    }

    /// Track local edits of a drawing (its elements, settings and pictures)
    /// for undo/redo, instead of a note's text.
    pub fn enable_drawing_undo_with_clock(
        &mut self,
        now_ms: impl Fn() -> u64 + Send + Sync + 'static,
    ) {
        let opts = yrs::undo::Options {
            // A gesture is one step: the app ends each with a boundary.
            capture_timeout_millis: 300,
            tracked_origins: Default::default(),
            capture_transaction: None,
            timestamp: Arc::new(now_ms),
            init_undo_stack: Vec::new(),
            init_redo_stack: Vec::new(),
        };
        let mut mgr = yrs::UndoManager::with_options(opts);
        for root in crate::drawing::roots(&self.doc) {
            mgr.expand_scope(&self.doc, &root);
        }
        mgr.include_origin(LOCAL_ORIGIN);
        self.undo = Some(mgr);
    }

    pub fn undo_enabled(&self) -> bool {
        self.undo.is_some()
    }

    /// End the current undo group so the next edit starts a new one.
    pub fn undo_boundary(&mut self) {
        if let Some(m) = &mut self.undo {
            m.reset();
        }
    }

    pub fn undo(&mut self) -> Option<Vec<u8>> {
        let m = self.undo.as_mut()?;
        if !m.undo_blocking() {
            return None;
        }
        self.take_local_update()
    }

    pub fn redo(&mut self) -> Option<Vec<u8>> {
        let m = self.undo.as_mut()?;
        if !m.redo_blocking() {
            return None;
        }
        self.take_local_update()
    }

    /// A position that survives concurrent edits (for cursors).
    pub fn sticky(&self, index: usize, assoc_after: bool) -> Option<yrs::StickyIndex> {
        use yrs::IndexedSequence;
        let assoc = if assoc_after {
            yrs::Assoc::After
        } else {
            yrs::Assoc::Before
        };
        self.text
            .sticky_index(&self.doc.transact(), index as u32, assoc)
    }

    pub fn resolve_sticky(&self, s: &yrs::StickyIndex) -> Option<usize> {
        s.get_offset(&self.doc.transact()).map(|o| o.index as usize)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    Note,
    Attachment,
    Folder,
    /// A drawing: its object holds elements, not text (see
    /// [`crate::drawing`]).
    Drawing,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EntryKind::Note => "note",
            EntryKind::Attachment => "attachment",
            EntryKind::Folder => "folder",
            EntryKind::Drawing => "drawing",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "note" => Some(Self::Note),
            "attachment" => Some(Self::Attachment),
            "folder" => Some(Self::Folder),
            "drawing" => Some(Self::Drawing),
            _ => None,
        }
    }
}

/// One file-tree entry of a vault.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub id: String,
    pub path: String,
    pub kind: EntryKind,
    pub created: i64,
    pub modified: i64,
    pub trashed: Option<i64>,
    /// When it was deleted for good (emptying the trash): the server keeps
    /// its data for a while, so this can still be undone (back to the
    /// trash) until then. Such entries show nowhere but in the trash's list
    /// of what was deleted for good; the entry goes once the server let go
    /// of the data.
    #[serde(default)]
    pub purged: Option<i64>,
    pub size: Option<u64>,
    pub mime: Option<String>,
    /// A note's or folder's icon, usually an emoji ([`clean_icon`]).
    #[serde(default)]
    pub icon: Option<String>,
    /// Or a picture as its icon ([`Picture::ENTRY`]). It takes the icon's
    /// place in the index, so an entry has one or the other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
    /// Its place among its siblings when put there by hand
    /// ([`order`](crate::order)).
    #[serde(default)]
    pub order: Option<String>,
}

/// Longest icon (of a vault, note or folder), in characters: one emoji can
/// be several.
pub const MAX_ICON_CHARS: usize = 16;

/// An icon as stored: trimmed, without control characters. `Ok(None)` for
/// a blank one; `Err` if longer than [`MAX_ICON_CHARS`].
pub fn clean_icon(icon: &str) -> std::result::Result<Option<String>, String> {
    let icon: String = icon.trim().chars().filter(|c| !c.is_control()).collect();
    if icon.chars().count() > MAX_ICON_CHARS {
        return Err("an icon is one emoji or a few characters".into());
    }
    Ok((!icon.is_empty()).then_some(icon))
}

/// A small picture as an icon, of a vault ([`Picture::VAULT`]) or of a note
/// or folder ([`Picture::ENTRY`]): a raster image clients make from what was
/// chosen — a square, encoded again, so it is never the original file.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Picture {
    pub mime: String,
    #[serde(with = "crate::b64")]
    pub data: Vec<u8>,
}

/// How large a [`Picture`] may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PictureSize {
    /// Its side in pixels: apps make it no larger.
    pub side: u32,
    /// Its encoded size, which everyone checks.
    pub bytes: usize,
}

impl Picture {
    /// A vault's, in its metadata (which the server keeps under 16 KiB).
    pub const VAULT: PictureSize = PictureSize {
        side: 128,
        bytes: 8 * 1024,
    };
    /// A note's or folder's, in the vault's index with its entry: every
    /// member's app holds the whole index, so these stay small.
    pub const ENTRY: PictureSize = PictureSize {
        side: 64,
        bytes: 4 * 1024,
    };
    /// Raster types only.
    pub const TYPES: [&'static str; 3] = ["image/webp", "image/png", "image/jpeg"];

    pub fn new(mime: &str, data: Vec<u8>, size: PictureSize) -> std::result::Result<Self, String> {
        let p = Picture {
            mime: mime.to_string(),
            data,
        };
        if !p.fits(size) {
            return Err(format!(
                "a picture must be a WebP, PNG or JPEG image of at most {} KiB",
                size.bytes / 1024
            ));
        }
        Ok(p)
    }

    /// Checked before showing one too: whoever set it chose what is stored.
    pub fn fits(&self, size: PictureSize) -> bool {
        Self::TYPES.contains(&self.mime.as_str())
            && !self.data.is_empty()
            && self.data.len() <= size.bytes
    }

    /// As a `data:` URL, to show it.
    pub fn data_url(&self) -> String {
        format!(
            "data:{};base64,{}",
            self.mime,
            crate::b64::encode(&self.data)
        )
    }

    /// A short name for it, the same on every device: the same picture
    /// given to two entries has the same one.
    pub fn id(&self) -> String {
        use sha2::Digest;
        let mut h = sha2::Sha256::new();
        h.update(self.mime.as_bytes());
        h.update([0]);
        h.update(&self.data);
        h.finalize()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// As an entry's `icon` holds it: a map (an icon that is text is a
    /// string).
    fn to_any(&self) -> Any {
        Any::Map(Arc::new(HashMap::from([
            ("mime".to_string(), Any::from(self.mime.as_str())),
            (
                "data".to_string(),
                Any::Buffer(Arc::from(self.data.as_slice())),
            ),
        ])))
    }

    /// One an entry's `icon` holds, if it is a valid one.
    fn from_any(a: &Any) -> Option<Self> {
        let Any::Map(m) = a else { return None };
        let (Some(Any::String(mime)), Some(Any::Buffer(data))) = (m.get("mime"), m.get("data"))
        else {
            return None;
        };
        Picture::new(mime, data.to_vec(), Picture::ENTRY).ok()
    }
}

impl Entry {
    /// A note's or drawing's name: its file name without `.md` or
    /// `.drawing`.
    pub fn title(&self) -> &str {
        match self.kind {
            EntryKind::Drawing => paths::drawing_title(&self.path),
            _ => paths::title(&self.path),
        }
    }

    pub fn is_live(&self) -> bool {
        self.trashed.is_none() && self.purged.is_none()
    }

    /// In the trash: trashed, not deleted for good.
    pub fn in_trash(&self) -> bool {
        self.trashed.is_some() && self.purged.is_none()
    }
}

/// The vault index document.
pub struct IndexDoc {
    doc: Doc,
    files: MapRef,
    /// The saved shapes (only the Personal storage's holds any): item id →
    /// the item as JSON ([`crate::library`]).
    library: MapRef,
    local: LocalUpdates,
    revision: Revision,
}

impl Default for IndexDoc {
    fn default() -> Self {
        Self::new()
    }
}

fn any_str(v: Option<Out>) -> Option<String> {
    match v? {
        Out::Any(Any::String(s)) => Some(s.to_string()),
        _ => None,
    }
}

fn any_num(v: Option<Out>) -> Option<f64> {
    match v? {
        Out::Any(Any::Number(yrs::any::Number::Float(n))) => Some(n),
        Out::Any(Any::Number(yrs::any::Number::Int(n))) => Some(n as f64),
        _ => None,
    }
}

impl IndexDoc {
    pub fn new() -> Self {
        let doc = Doc::new();
        let files = doc.get_or_insert_map(INDEX_FILES);
        let library = doc.get_or_insert_map(INDEX_LIBRARY);
        let local = LocalUpdates::default();
        local.attach(&doc);
        let revision = Revision::default();
        revision.attach(&doc);
        IndexDoc {
            doc,
            files,
            library,
            local,
            revision,
        }
    }

    pub fn from_updates<'a>(updates: impl IntoIterator<Item = &'a [u8]>) -> Result<Self> {
        let d = Self::new();
        for u in updates {
            d.apply_update(u)?;
        }
        Ok(d)
    }

    pub fn apply_update(&self, update: &[u8]) -> Result<()> {
        apply(&self.doc, update)
    }

    pub fn encode_state(&self) -> Vec<u8> {
        self.doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default())
    }

    pub fn take_local_update(&self) -> Option<Vec<u8>> {
        self.local.take()
    }

    /// Changes with every change to the index, local or remote; never the
    /// same for two documents. What was worked out from its entries (paths,
    /// link targets) is stale when it differs.
    pub fn revision(&self) -> u64 {
        self.revision.get()
    }

    fn read_entry<T: ReadTxn>(&self, txn: &T, id: &str, m: &MapRef) -> Option<Entry> {
        let path = any_str(m.get(txn, "path"))?;
        let kind = EntryKind::parse(&any_str(m.get(txn, "kind"))?)?;
        let created = any_num(m.get(txn, "created")).unwrap_or(0.0) as i64;
        Some(Entry {
            id: id.to_string(),
            path,
            kind,
            created,
            modified: any_num(m.get(txn, "modified"))
                .map(|n| n as i64)
                .unwrap_or(created),
            trashed: any_num(m.get(txn, "trashed")).map(|n| n as i64),
            purged: any_num(m.get(txn, "purged")).map(|n| n as i64),
            size: any_num(m.get(txn, "size")).map(|n| n as u64),
            mime: any_str(m.get(txn, "mime")),
            // Anyone who can write sets it: only a valid one is shown.
            icon: any_str(m.get(txn, "icon")).and_then(|i| clean_icon(&i).ok().flatten()),
            picture: match m.get(txn, "icon") {
                Some(Out::Any(a)) => Picture::from_any(&a),
                _ => None,
            },
            order: any_str(m.get(txn, "order")).filter(|k| order::valid_key(k)),
        })
    }

    /// All entries, including trashed ones, sorted by path.
    pub fn entries(&self) -> Vec<Entry> {
        let txn = self.doc.transact();
        let mut out: Vec<Entry> = self
            .files
            .iter(&txn)
            .filter_map(|(id, v)| match v {
                Out::YMap(m) => self.read_entry(&txn, id, &m),
                _ => None,
            })
            .collect();
        out.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then(a.created.cmp(&b.created))
                .then(a.id.cmp(&b.id))
        });
        out
    }

    pub fn get(&self, id: &str) -> Option<Entry> {
        let txn = self.doc.transact();
        match self.files.get(&txn, id)? {
            Out::YMap(m) => self.read_entry(&txn, id, &m),
            _ => None,
        }
    }

    /// Live entry at exactly `path`, preferring the oldest one if there are duplicates.
    pub fn find_by_path(&self, path: &str) -> Option<Entry> {
        self.entries()
            .into_iter()
            .find(|e| e.is_live() && e.path == path)
    }

    /// Unique display paths for live entries. Concurrent offline creation can
    /// produce two entries with the same path; the older keeps it and later ones
    /// get a numeric suffix. Nothing is renamed in the shared state, so this
    /// never causes edit wars between clients.
    pub fn resolved_paths(&self) -> BTreeMap<String, Entry> {
        let mut taken: HashMap<String, ()> = HashMap::new();
        let mut out = BTreeMap::new();
        let mut live: Vec<Entry> = self.entries().into_iter().filter(|e| e.is_live()).collect();
        live.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then(a.created.cmp(&b.created))
                .then(a.id.cmp(&b.id))
        });
        for e in live {
            let p = paths::unique(&e.path, |p| taken.contains_key(p));
            taken.insert(p.clone(), ());
            out.insert(p, e);
        }
        out
    }

    fn mutate(&self, f: impl FnOnce(&mut yrs::TransactionMut)) -> Option<Vec<u8>> {
        {
            let mut txn = self.doc.transact_mut_with(LOCAL_ORIGIN);
            f(&mut txn);
        }
        self.take_local_update()
    }

    fn entry_map<T: ReadTxn>(&self, txn: &T, id: &str) -> Option<MapRef> {
        match self.files.get(txn, id)? {
            Out::YMap(m) => Some(m),
            _ => None,
        }
    }

    /// Insert a new entry. `now` is Unix milliseconds.
    pub fn create(&self, id: &str, path: &str, kind: EntryKind, now: i64) -> Option<Vec<u8>> {
        self.create_with(id, path, kind, now, None, None)
    }

    pub fn create_with(
        &self,
        id: &str,
        path: &str,
        kind: EntryKind,
        now: i64,
        size: Option<u64>,
        mime: Option<&str>,
    ) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            let mut fields: HashMap<String, Any> = HashMap::new();
            fields.insert("path".into(), Any::from(path));
            fields.insert("kind".into(), Any::from(kind.as_str()));
            fields.insert("created".into(), Any::from(now as f64));
            fields.insert("modified".into(), Any::from(now as f64));
            if let Some(s) = size {
                fields.insert("size".into(), Any::from(s as f64));
            }
            if let Some(m) = mime {
                fields.insert("mime".into(), Any::from(m));
            }
            let prelim: MapPrelim = fields
                .into_iter()
                .map(|(k, v)| (k, yrs::In::from(v)))
                .collect();
            self.files.insert(txn, id, prelim);
        })
    }

    /// Rename or move an entry. An order key only means something among
    /// siblings, so one moved to another folder loses it.
    pub fn rename(&self, id: &str, new_path: &str, now: i64) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            if let Some(m) = self.entry_map(txn, id) {
                let old = any_str(m.get(txn, "path")).unwrap_or_default();
                if paths::parent(&old) != paths::parent(new_path) {
                    m.remove(txn, "order");
                }
                m.try_update(txn, "path", new_path);
                m.try_update(txn, "modified", now as f64);
            }
        })
    }

    /// Every entry as `(id, path, live)` — also those of kinds this release
    /// doesn't know (a newer one added them): left out of
    /// [`entries`](Self::entries), they still hold their folders, move and go
    /// to the trash with them.
    fn all_paths(&self) -> Vec<(String, String, bool)> {
        let txn = self.doc.transact();
        self.files
            .iter(&txn)
            .filter_map(|(id, v)| {
                let Out::YMap(m) = v else { return None };
                let path = any_str(m.get(&txn, "path"))?;
                let live = m.get(&txn, "trashed").is_none() && m.get(&txn, "purged").is_none();
                Some((id.to_string(), path, live))
            })
            .collect()
    }

    /// [`all_paths`](Self::all_paths) at `folder` or in it.
    fn within(&self, folder: &str) -> Vec<(String, String, bool)> {
        self.all_paths()
            .into_iter()
            .filter(|(_, path, _)| path == folder || paths::is_within(path, folder))
            .collect()
    }

    /// An entry of a kind a newer release added, as that release writes it.
    #[cfg(test)]
    pub(crate) fn create_unknown_kind(&self, id: &str, path: &str) {
        self.mutate(|txn| {
            let prelim: MapPrelim = [
                ("path".to_string(), yrs::In::from(Any::from(path))),
                ("kind".to_string(), yrs::In::from(Any::from("board"))),
                ("created".to_string(), yrs::In::from(Any::from(1.0))),
            ]
            .into_iter()
            .collect();
            self.files.insert(txn, id, prelim);
        });
    }

    /// Whether `folder` holds entries of kinds this release doesn't know
    /// (see [`within`](Self::within)).
    pub fn holds_unknown(&self, folder: &str) -> bool {
        let known: HashSet<String> = self.entries().into_iter().map(|e| e.id).collect();
        self.within(folder)
            .into_iter()
            .any(|(id, _, live)| live && !known.contains(&id))
    }

    /// Rename a folder: moves every entry beneath it (and the folder entry
    /// itself, which loses its order key if it moves to another folder).
    pub fn rename_folder(&self, old_folder: &str, new_folder: &str, now: i64) -> Option<Vec<u8>> {
        let moves: Vec<(String, String)> = self
            .within(old_folder)
            .into_iter()
            .map(|(id, path, _)| {
                let rest = &path[old_folder.len()..];
                (id, format!("{new_folder}{rest}"))
            })
            .collect();
        if moves.is_empty() {
            return None;
        }
        self.mutate(|txn| {
            let moved_away = paths::parent(old_folder) != paths::parent(new_folder);
            for (id, p) in &moves {
                if let Some(m) = self.entry_map(txn, id) {
                    if moved_away && p == new_folder {
                        m.remove(txn, "order");
                    }
                    m.try_update(txn, "path", p.as_str());
                    m.try_update(txn, "modified", now as f64);
                }
            }
        })
    }

    /// Record that an entry's content changed (drives "recent" sorting).
    pub fn touch(&self, id: &str, now: i64, size: Option<u64>) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            if let Some(m) = self.entry_map(txn, id) {
                m.try_update(txn, "modified", now as f64);
                if let Some(s) = size {
                    m.try_update(txn, "size", s as f64);
                }
            }
        })
    }

    /// Soft delete; recoverable from the trash.
    pub fn trash(&self, id: &str, now: i64) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            if let Some(m) = self.entry_map(txn, id) {
                m.try_update(txn, "trashed", now as f64);
            }
        })
    }

    /// Trash a folder and everything in it.
    pub fn trash_folder(&self, folder: &str, now: i64) -> Option<Vec<u8>> {
        let ids: Vec<String> = self
            .within(folder)
            .into_iter()
            .filter(|(_, _, live)| *live)
            .map(|(id, _, _)| id)
            .collect();
        self.trash_all(ids.iter().map(String::as_str), now)
    }

    /// Trash several entries in one change.
    pub fn trash_all<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a str>,
        now: i64,
    ) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            for id in ids {
                if let Some(m) = self.entry_map(txn, id) {
                    m.try_update(txn, "trashed", now as f64);
                }
            }
        })
    }

    /// Set an entry's icon (cleaned with [`clean_icon`] first), or remove it
    /// with `None`; either replaces a picture. Not a change of its content:
    /// `modified` stays.
    pub fn set_icon(&self, id: &str, icon: Option<&str>) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            if let Some(m) = self.entry_map(txn, id) {
                match icon {
                    Some(i) => {
                        m.try_update(txn, "icon", i);
                    }
                    None => {
                        m.remove(txn, "icon");
                    }
                }
            }
        })
    }

    /// Give an entry a picture as its icon. It takes the icon's place, so
    /// it replaces an icon, and setting or removing an icon replaces it —
    /// also in apps from before pictures, which show none. One larger than
    /// [`Picture::ENTRY`] isn't stored.
    pub fn set_picture(&self, id: &str, picture: &Picture) -> Option<Vec<u8>> {
        if !picture.fits(Picture::ENTRY) {
            return None;
        }
        self.mutate(|txn| {
            if let Some(m) = self.entry_map(txn, id) {
                m.try_update(txn, "icon", picture.to_any());
            }
        })
    }

    /// Set or remove (`None`) the order keys of entries ([`order`]); invalid
    /// keys are skipped. Not a change of their content: `modified` stays.
    pub fn set_order<'a>(
        &self,
        keys: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    ) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            for (id, key) in keys {
                let Some(m) = self.entry_map(txn, id) else {
                    continue;
                };
                match key {
                    Some(k) if order::valid_key(k) => {
                        m.try_update(txn, "order", k);
                    }
                    Some(_) => {}
                    None => {
                        m.remove(txn, "order");
                    }
                }
            }
        })
    }

    /// Take an entry out of the trash. Not one deleted for good: its data is
    /// gone from the server, or held there only for [`unmark_purged`].
    ///
    /// [`unmark_purged`]: Self::unmark_purged
    pub fn restore(&self, id: &str) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            if let Some(m) = self.entry_map(txn, id)
                && m.get(txn, "purged").is_none()
            {
                m.remove(txn, "trashed");
            }
        })
    }

    /// Mark trashed entries deleted for good (their data was purged on the
    /// server, which keeps it a while, see [`Entry::purged`]). `now` is Unix
    /// milliseconds.
    pub fn mark_purged<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a str>,
        now: i64,
    ) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            for id in ids {
                if let Some(m) = self.entry_map(txn, id) {
                    if m.get(txn, "trashed").is_none() {
                        m.try_update(txn, "trashed", now as f64);
                    }
                    m.try_update(txn, "purged", now as f64);
                }
            }
        })
    }

    /// Undoing a deletion for good: the entry is back in the trash.
    pub fn unmark_purged(&self, id: &str) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            if let Some(m) = self.entry_map(txn, id) {
                m.remove(txn, "purged");
            }
        })
    }

    /// Permanently remove an entry from the index (after its data was purged).
    pub fn remove(&self, id: &str) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            self.files.remove(txn, id);
        })
    }

    /// The saved shapes as kept: (item id, the item's JSON); values
    /// that aren't text are skipped. [`crate::library`] reads them.
    pub fn library_entries(&self) -> Vec<(String, String)> {
        let txn = self.doc.transact();
        self.library
            .iter(&txn)
            .filter_map(|(id, v)| match v {
                Out::Any(Any::String(s)) => Some((id.to_string(), s.to_string())),
                _ => None,
            })
            .collect()
    }

    /// Add a library item (its JSON), or replace the one kept under `id`.
    /// One value: concurrent changes of the same item keep one of them.
    pub fn put_library_entry(&self, id: &str, json: &str) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            self.library.insert(txn, id, json);
        })
    }

    /// Remove library items (those not there are skipped).
    pub fn remove_library_entries<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> Option<Vec<u8>> {
        self.mutate(|txn| {
            for id in ids {
                self.library.remove(txn, id);
            }
        })
    }

    /// Folders: explicit folder entries plus every parent of a live entry
    /// (of any kind, see [`all_paths`](Self::all_paths)).
    pub fn folders(&self) -> Vec<String> {
        let mut set = std::collections::BTreeSet::new();
        for e in self.entries().into_iter().filter(|e| e.is_live()) {
            if e.kind == EntryKind::Folder {
                set.insert(e.path.clone());
            }
        }
        for (_, path, _) in self.all_paths().into_iter().filter(|(_, _, live)| *live) {
            let mut p = paths::parent(&path);
            while !p.is_empty() {
                set.insert(p.to_string());
                p = paths::parent(p);
            }
        }
        set.into_iter().collect()
    }
}

#[cfg(test)]
mod tests;
