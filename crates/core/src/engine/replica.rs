use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use super::{EngineError, Result, VaultMeta};
#[cfg(doc)]
use super::{share_from, shared_objects};
use crate::comments::{self, CommentLog, Signed};
use crate::crypto::{CryptoError, Purpose};
use crate::doc::{IndexDoc, NoteDoc};
use crate::keys::{self, AccountPublic, VaultKeyring};
use crate::memberlog;
use crate::protocol::*;
use crate::random_id;

// ---------------------------------------------------------------- vault replica

/// A local update not yet acknowledged by the server.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pending {
    pub client_update_id: String,
    pub object_id: String,
    /// Plaintext CRDT update (re-encrypted with the current epoch on retry).
    pub update: Vec<u8>,
}

#[derive(Default, Debug, Clone)]
pub struct Applied {
    /// Objects whose content changed.
    pub objects: BTreeSet<String>,
    pub index_changed: bool,
    pub purged: BTreeSet<String>,
    /// Objects whose deletion for good was undone: fetch their changes
    /// again and apply them with [`VaultReplica::apply_restored`].
    pub restored: BTreeSet<String>,
    /// Notes whose comments changed.
    pub comments: BTreeSet<String>,
}

impl Applied {
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
            && !self.index_changed
            && self.purged.is_empty()
            && self.restored.is_empty()
            && self.comments.is_empty()
    }

    pub fn merge(&mut self, o: Applied) {
        self.objects.extend(o.objects);
        self.index_changed |= o.index_changed;
        self.purged.extend(o.purged);
        self.restored.extend(o.restored);
        self.comments.extend(o.comments);
    }
}

/// Updates since the last snapshot after which a client should compact.
pub const COMPACT_AFTER: u32 = 200;

/// Content received before we had the key to read it (e.g. a note just got
/// its own key, or the vault key was rotated, and the update arrived before
/// the new key). Kept and replayed by [`VaultReplica::retry_deferred`] once the
/// keys are refreshed, so nothing is skipped.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Deferred {
    Update(Update),
    Snapshot(Snapshot),
}

pub(super) const MAX_DEFERRED: usize = 20_000;

/// True if the error means "we don't hold this key yet" (refresh keys and retry).
pub fn missing_key(e: &EngineError) -> bool {
    matches!(e, EngineError::Crypto(CryptoError::MissingEpoch(_)))
}

/// Local replica of one vault: keys, index, notes and sync bookkeeping.
pub struct VaultReplica {
    pub id: String,
    pub role: Role,
    pub keyring: VaultKeyring,
    pub meta: VaultMeta,
    pub index: IndexDoc,
    pub notes: HashMap<String, NoteDoc>,
    /// Highest sequence number applied (see protocol §6).
    pub seq: i64,
    /// Highest `head_seq` ever reported by the server (rollback detection).
    pub max_head_seen: i64,
    pub since_snapshot: HashMap<String, u32>,
    pub pending: Vec<Pending>,
    /// Objects permanently deleted on the server.
    pub purged: BTreeSet<String>,
    /// Objects whose deletion for good was undone, by the sequence number
    /// of the undo, until their content is fetched again and applied
    /// ([`apply_restored`](Self::apply_restored)). Like [`dropped`](Self::dropped),
    /// `seq` never moves past them before: a catch-up after a reload or a
    /// lost connection delivers the undo again, and the fetch is retried.
    pub restoring: BTreeMap<i64, String>,
    /// Document keyrings of individually shared notes (object id → keys).
    /// Content of these notes is encrypted with their own key instead of the vault key.
    pub doc_keys: HashMap<String, VaultKeyring>,
    /// False when we only have access to individually shared notes of this
    /// vault, not to the vault itself.
    pub member: bool,
    /// Notes shared with someone individually (see [`shared_objects`]).
    /// Every note may have a document key; only these are shared.
    pub shared: BTreeSet<String>,
    /// For those: the first document key epoch the people they're shared
    /// with have (see [`share_from`]).
    pub share_from: HashMap<String, u32>,
    /// Comments on notes (note id → its records), from the notes' comments
    /// objects (`c_<note id>`, docs/comments.md).
    pub comments: HashMap<String, CommentLog>,
    /// Received items waiting for a key we don't have yet.
    pub deferred: Vec<Deferred>,
    /// Updates that could not even be deferred (queue full): sequence number
    /// and object. `seq` never moves past the first of them, so the next
    /// catch-up fetches them again instead of skipping them for good. (With
    /// the object: notes shared with us count in positions of their own,
    /// so two of a vault can have the same number.)
    pub dropped: BTreeSet<(i64, String)>,
    /// Who may author content here, from the vault's verified membership
    /// log (`None`: not checked, e.g. no log, or a recipient's replica).
    /// Set it with [`VaultReplica::set_authors`].
    pub authors: Option<memberlog::Authors>,
    /// Content whose author our copy of the log doesn't know (or knows with
    /// another key): perhaps the log moved on. Kept until the log is
    /// reloaded ([`VaultReplica::needs_log`]); updates also stay in
    /// `dropped`, so the cursor never passes them before that.
    pub unverified: Vec<Deferred>,
}

impl VaultReplica {
    pub fn new(id: &str, role: Role, keyring: VaultKeyring, meta: VaultMeta) -> Self {
        VaultReplica {
            id: id.to_string(),
            role,
            keyring,
            meta,
            index: IndexDoc::new(),
            notes: HashMap::new(),
            seq: 0,
            max_head_seen: 0,
            since_snapshot: HashMap::new(),
            pending: Vec::new(),
            purged: BTreeSet::new(),
            restoring: BTreeMap::new(),
            doc_keys: HashMap::new(),
            shared: BTreeSet::new(),
            share_from: HashMap::new(),
            member: true,
            comments: HashMap::new(),
            deferred: Vec::new(),
            dropped: BTreeSet::new(),
            authors: None,
            unverified: Vec::new(),
        }
    }

    /// Replica for someone who can only access individually shared notes.
    pub fn for_shared_notes(vault_id: &str) -> Self {
        let mut r = VaultReplica::new(
            vault_id,
            Role::Viewer,
            VaultKeyring::new(vault_id),
            VaultMeta::default(),
        );
        r.member = false;
        r
    }

    pub fn can_write(&self) -> bool {
        self.role.can_write()
    }

    /// Whether a note is shared with someone individually.
    pub fn is_shared_object(&self, object_id: &str) -> bool {
        self.shared.contains(object_id)
    }

    /// Keyring used to encrypt new content of an object. A note's comments
    /// use the note's key.
    pub fn ring_for(&self, object_id: &str) -> &VaultKeyring {
        let keyed = comments_note(object_id).unwrap_or(object_id);
        self.doc_keys.get(keyed).unwrap_or(&self.keyring)
    }

    /// What an object is to the server: a drawing if its index entry says
    /// so, else a note (the index and comments too). Sent with what creates
    /// the object ([`ObjectKeyUpdate::kind`], [`PushUpdate::kind`]).
    pub fn object_kind(&self, object_id: &str) -> ObjectKind {
        match self.index.get(object_id) {
            Some(e) if e.kind == crate::doc::EntryKind::Drawing => ObjectKind::Drawing,
            _ => ObjectKind::Note,
        }
    }

    /// Encrypt content of an object with the right key (document key if shared).
    pub fn encrypt_object(
        &self,
        purpose: Purpose,
        object_id: &str,
        plaintext: &[u8],
    ) -> Result<Vec<u8>> {
        Ok(self
            .ring_for(object_id)
            .encrypt(purpose, object_id, plaintext)?)
    }

    /// Decrypt content of an object; the header epoch selects vault or document key.
    pub fn decrypt_object(
        &self,
        purpose: Purpose,
        object_id: &str,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>> {
        let epoch = crate::crypto::sym_epoch(ciphertext)?;
        let ring = if keys::is_doc_epoch(epoch) {
            self.doc_keys
                .get(comments_note(object_id).unwrap_or(object_id))
                .ok_or(CryptoError::MissingEpoch(epoch))?
        } else {
            &self.keyring
        };
        Ok(ring.decrypt(purpose, object_id, ciphertext)?)
    }

    fn apply_plain(
        &mut self,
        object_id: &str,
        plain: &[u8],
        seq: i64,
        epoch: u32,
    ) -> Result<Applied> {
        let mut a = Applied::default();
        if let Some(note) = comments_note(object_id) {
            return self.apply_comment(note, plain, Some(seq), epoch);
        }
        if object_id == INDEX_OBJECT_ID {
            self.index.apply_update(plain)?;
            a.index_changed = true;
        } else {
            if self.purged.contains(object_id) {
                return Ok(a);
            }
            self.notes
                .entry(object_id.to_string())
                .or_default()
                .apply_update(plain)?;
            a.objects.insert(object_id.to_string());
        }
        Ok(a)
    }

    /// Keep content we can't decrypt yet; false if there is no room.
    fn defer(&mut self, d: Deferred) -> bool {
        if self.deferred.len() < MAX_DEFERRED {
            self.deferred.push(d);
            true
        } else {
            false
        }
    }

    /// Move the sequence cursor forward, but never past an update that was
    /// dropped because it couldn't be kept (see [`VaultReplica::dropped`]),
    /// or an undone deletion whose content isn't back yet
    /// ([`VaultReplica::restoring`]).
    fn advance(&mut self, seq: i64) {
        self.seq = self.seq.max(seq);
        let first = [
            self.dropped.first().map(|(seq, _)| seq),
            self.restoring.keys().next(),
        ]
        .into_iter()
        .flatten()
        .min();
        if let Some(&first) = first {
            self.seq = self.seq.min(first - 1);
        }
    }

    /// Whether everything of this object that arrived is applied: none of
    /// it waits for a key or for the membership log.
    pub fn is_complete(&self, object_id: &str) -> bool {
        !self.object_incomplete(object_id)
            && !self.unverified.iter().any(|d| match d {
                Deferred::Update(u) => u.object_id == object_id,
                Deferred::Snapshot(s) => s.object_id == object_id,
            })
    }

    /// Whether some content of this object is still waiting for a key; its
    /// local state then lacks changes that `seq` already counts.
    fn object_incomplete(&self, object_id: &str) -> bool {
        self.dropped.iter().any(|(_, o)| o == object_id)
            || self.restoring.values().any(|o| o == object_id)
            || self.deferred.iter().any(|d| match d {
                Deferred::Update(u) => u.object_id == object_id,
                Deferred::Snapshot(s) => s.object_id == object_id,
            })
    }

    pub fn apply_snapshot(&mut self, s: &Snapshot) -> Result<Applied> {
        self.apply_snapshot_checked(s, false)
    }

    fn apply_snapshot_checked(&mut self, s: &Snapshot, recheck: bool) -> Result<Applied> {
        if let Some(a) = &self.authors
            && let Err(e) = a.check_snapshot(
                &s.object_id,
                s.covers_seq,
                &s.author_id,
                &s.payload,
                s.signature.as_deref(),
            )
        {
            if !recheck && e.may_be_outdated() && self.unverified.len() < MAX_DEFERRED {
                self.unverified.push(Deferred::Snapshot(s.clone()));
            }
            return Err(e.into());
        }
        let plain = match self.decrypt_object(Purpose::Snapshot, &s.object_id, &s.payload) {
            Ok(p) => p,
            Err(e) => {
                if missing_key(&e) {
                    self.defer(Deferred::Snapshot(s.clone()));
                }
                return Err(e);
            }
        };
        if comments_note(&s.object_id).is_some() {
            return Err(EngineError::Invalid("comments have no snapshots".into()));
        }
        let a = self.apply_plain(&s.object_id, &plain, s.covers_seq, 0)?;
        self.since_snapshot.insert(s.object_id.clone(), 0);
        Ok(a)
    }

    /// Apply a server update. Always applied (CRDT merges are idempotent), so
    /// out-of-order delivery can never drop content. Updates we cannot read
    /// yet are deferred (see [`Deferred`]).
    pub fn apply_update(&mut self, u: &Update) -> Result<Applied> {
        self.apply_update_checked(u, false)
    }

    fn apply_update_checked(&mut self, u: &Update, recheck: bool) -> Result<Applied> {
        if let Some(a) = &self.authors
            && let Err(e) = a.check_update(
                &u.object_id,
                u.seq,
                &u.author_id,
                &u.payload,
                u.signature.as_deref(),
            )
        {
            if !recheck && e.may_be_outdated() && self.unverified.len() < MAX_DEFERRED {
                // Until the log is reloaded: the cursor stops before it.
                self.unverified.push(Deferred::Update(u.clone()));
                self.dropped.insert((u.seq, u.object_id.clone()));
            } else {
                // Refused for good (unsigned, or checked against a fresh log).
                self.dropped.remove(&(u.seq, u.object_id.clone()));
            }
            self.advance(u.seq);
            return Err(e.into());
        }
        let plain = match self.decrypt_object(Purpose::Update, &u.object_id, &u.payload) {
            Ok(p) => p,
            Err(e) => {
                if missing_key(&e) && !self.defer(Deferred::Update(u.clone())) {
                    self.dropped.insert((u.seq, u.object_id.clone()));
                }
                self.advance(u.seq);
                return Err(e);
            }
        };
        self.dropped.remove(&(u.seq, u.object_id.clone()));
        self.advance(u.seq);
        let epoch = crate::crypto::sym_epoch(&u.payload).unwrap_or(0);
        let a = self.apply_plain(&u.object_id, &plain, u.seq, epoch)?;
        if comments_note(&u.object_id).is_none() {
            *self.since_snapshot.entry(u.object_id.clone()).or_default() += 1;
        }
        Ok(a)
    }

    /// Whether some received content waits for a fresh copy of the vault's
    /// membership log (reload it, then call [`set_authors`](Self::set_authors)).
    pub fn needs_log(&self) -> bool {
        !self.unverified.is_empty()
    }

    /// Use who may author content from a (re)loaded log, and check the
    /// content that waited for it once more; what fails now is refused.
    pub fn set_authors(
        &mut self,
        authors: Option<memberlog::Authors>,
    ) -> (Applied, Vec<EngineError>) {
        self.authors = authors;
        let mut all = Applied::default();
        let mut errors = Vec::new();
        for d in std::mem::take(&mut self.unverified) {
            let r = match &d {
                Deferred::Snapshot(s) => self.apply_snapshot_checked(s, true),
                Deferred::Update(u) => self.apply_update_checked(u, true),
            };
            match r {
                Ok(a) => all.merge(a),
                Err(e) => errors.push(e),
            }
        }
        (all, errors)
    }

    /// Whether some received content is waiting for keys (refresh them, then
    /// call [`retry_deferred`](Self::retry_deferred)).
    pub fn needs_keys(&self) -> bool {
        !self.deferred.is_empty()
    }

    /// Replay deferred content after keys were refreshed.
    pub fn retry_deferred(&mut self) -> (Applied, Vec<EngineError>) {
        let mut all = Applied::default();
        let mut errors = Vec::new();
        for d in std::mem::take(&mut self.deferred) {
            let r = match &d {
                Deferred::Snapshot(s) => self.apply_snapshot(s),
                Deferred::Update(u) => self.apply_update(u),
            };
            match r {
                Ok(a) => all.merge(a),
                Err(e) => errors.push(e),
            }
        }
        (all, errors)
    }

    pub fn apply_purge(&mut self, object_id: &str, seq: i64) -> Applied {
        // A note's comments go with it.
        self.comments
            .remove(comments_note(object_id).unwrap_or(object_id));
        self.notes.remove(object_id);
        self.since_snapshot.remove(object_id);
        self.pending.retain(|p| p.object_id != object_id);
        self.purged.insert(object_id.to_string());
        self.dropped.retain(|(_, o)| o != object_id);
        self.restoring.retain(|_, o| o != object_id);
        self.advance(seq);
        let mut a = Applied::default();
        a.purged.insert(object_id.to_string());
        a
    }

    /// Deleting an object for good was undone (at `seq`): it is back, but
    /// its content has to be fetched again — this replica dropped it, or
    /// (a stored copy reloaded, say) may not have it all. Until
    /// [`apply_restored`](Self::apply_restored) and
    /// [`restored`](Self::restored), the object counts as incomplete and
    /// `seq` stays before the undo.
    pub fn apply_restore(&mut self, object_id: &str, seq: i64) -> Applied {
        self.purged.remove(object_id);
        self.restoring.insert(seq, object_id.to_string());
        self.advance(seq);
        let mut a = Applied::default();
        a.restored.insert(object_id.to_string());
        a
    }

    /// Apply one page of a restored object's changes, fetched from the
    /// start (`GET …/objects/{o}/changes?since=0`; it holds the note's
    /// comments too). Anything else in the page is left alone, and the
    /// cursor doesn't move past what the vault's own stream delivered.
    pub fn apply_restored(
        &mut self,
        object_id: &str,
        page: &ChangesResponse,
    ) -> (Applied, Vec<EngineError>) {
        let mut all = Applied::default();
        let mut errors = Vec::new();
        let ours = |o: &str| comments_note(o).unwrap_or(o) == object_id;
        let waiting = |r: &Self| r.deferred.len() + r.unverified.len();
        for s in page.snapshots.iter().filter(|s| ours(&s.object_id)) {
            let before = waiting(self);
            match self.apply_snapshot(s) {
                Ok(a) => all.merge(a),
                Err(_) if waiting(self) > before => {}
                Err(e) => errors.push(e),
            }
        }
        for u in page.updates.iter().filter(|u| ours(&u.object_id)) {
            let before = waiting(self);
            match self.apply_update(u) {
                Ok(a) => all.merge(a),
                Err(_) if waiting(self) > before => {}
                Err(e) => errors.push(e),
            }
        }
        (all, errors)
    }

    /// Every page of a restored object's changes was applied (or it is gone
    /// again, `404`): the cursor may move past its undo.
    pub fn restored(&mut self, object_id: &str) {
        let last = self
            .restoring
            .iter()
            .filter(|(_, o)| *o == object_id)
            .map(|(s, _)| *s)
            .max();
        self.restoring.retain(|_, o| o != object_id);
        if let Some(s) = last {
            self.advance(s);
        }
    }

    /// Apply one catch-up page. Decryption failures of individual items are
    /// collected rather than aborting, so one bad ciphertext cannot hide the rest.
    /// Items that only wait for a key or a fresh membership log aren't errors:
    /// they are kept and replayed ([`Deferred`], [`VaultReplica::needs_keys`]).
    pub fn apply_changes(&mut self, ch: &ChangesResponse) -> (Applied, Vec<EngineError>) {
        let mut all = Applied::default();
        let mut errors = Vec::new();
        let waiting = |r: &Self| r.deferred.len() + r.unverified.len();
        for s in &ch.snapshots {
            let before = waiting(self);
            match self.apply_snapshot(s) {
                Ok(a) => all.merge(a),
                Err(_) if waiting(self) > before => {}
                Err(e) => errors.push(e),
            }
        }
        for u in &ch.updates {
            let before = waiting(self);
            match self.apply_update(u) {
                Ok(a) => all.merge(a),
                Err(_) if waiting(self) > before => {}
                Err(e) => errors.push(e),
            }
        }
        // Deleted for good and undone, in the order they happened.
        let mut gone: Vec<(i64, &str, bool)> = ch
            .purged
            .iter()
            .map(|p| (p.seq, p.object_id.as_str(), false))
            .chain(
                ch.restored
                    .iter()
                    .map(|r| (r.seq, r.object_id.as_str(), true)),
            )
            .collect();
        gone.sort();
        for (seq, object_id, back) in gone {
            all.merge(if back {
                self.apply_restore(object_id, seq)
            } else {
                self.apply_purge(object_id, seq)
            });
        }
        self.advance(ch.next_since.min(ch.head_seq));
        self.observe_head(ch.head_seq);
        (all, errors)
    }

    /// Record the server's head; returns true if it went backwards (possible
    /// rollback or restore from backup).
    pub fn observe_head(&mut self, head: i64) -> bool {
        let rolled_back = head < self.max_head_seen;
        self.max_head_seen = self.max_head_seen.max(head);
        rolled_back
    }

    /// The server delivered everything up to `head` (WebSocket `synced`).
    pub fn synced(&mut self, head: i64) -> bool {
        let rb = self.observe_head(head);
        self.advance(head);
        rb
    }

    /// Record and encrypt a local change for sending.
    pub fn local_change(&mut self, object_id: &str, update: Vec<u8>) -> Result<PushUpdate> {
        let client_update_id = random_id();
        let payload = self.encrypt_object(Purpose::Update, object_id, &update)?;
        self.pending.push(Pending {
            client_update_id: client_update_id.clone(),
            object_id: object_id.to_string(),
            update,
        });
        Ok(PushUpdate {
            object_id: object_id.to_string(),
            client_update_id,
            payload,
            signature: None,
            kind: self.object_kind(object_id),
        })
    }

    /// All unacknowledged updates, encrypted with the current epoch.
    pub fn pending_pushes(&self) -> Result<Vec<PushUpdate>> {
        self.pending
            .iter()
            .map(|p| {
                Ok(PushUpdate {
                    object_id: p.object_id.clone(),
                    client_update_id: p.client_update_id.clone(),
                    payload: self.encrypt_object(Purpose::Update, &p.object_id, &p.update)?,
                    signature: None,
                    kind: self.object_kind(&p.object_id),
                })
            })
            .collect()
    }

    /// Mark pushed updates as stored. `in_order` is true for WebSocket acks,
    /// which arrive in log order and so also advance `seq`; REST responses can
    /// overtake other clients' updates still in flight and must not.
    pub fn ack(&mut self, results: &[PushResult], in_order: bool) {
        for r in results {
            if let Some(i) = self
                .pending
                .iter()
                .position(|p| p.client_update_id == r.client_update_id)
            {
                let p = self.pending.remove(i);
                if let Some(note) = comments_note(&p.object_id) {
                    // Stored (under the key it was just sent with): it
                    // gets its place in the log.
                    let epoch = self.ring_for(&p.object_id).current_epoch().unwrap_or(0);
                    let _ = self.apply_comment(note, &p.update, Some(r.seq), epoch);
                } else {
                    *self.since_snapshot.entry(p.object_id).or_default() += 1;
                }
            }
            if in_order {
                self.advance(r.seq);
            }
        }
    }

    /// Objects that have accumulated enough updates to be worth compacting.
    /// Only vault members compact: their stream covers every object, so `seq`
    /// is a valid `covers_seq` for any of them.
    pub fn compaction_candidates(&self) -> Vec<String> {
        if !self.can_write() || !self.member {
            return vec![];
        }
        self.since_snapshot
            .iter()
            .filter(|(o, n)| {
                **n >= COMPACT_AFTER
                    && !self.pending.iter().any(|p| &p.object_id == *o)
                    && !self.object_incomplete(o)
            })
            .map(|(o, _)| o.clone())
            .collect()
    }

    /// Encrypted snapshot of an object's full state covering `self.seq`.
    /// Refused while some of the object's content waits for a key: the
    /// snapshot would claim to cover changes it doesn't contain, and the
    /// server would then drop them.
    pub fn snapshot_request(&self, object_id: &str) -> Result<CreateSnapshotRequest> {
        if comments_note(object_id).is_some() {
            return Err(EngineError::Invalid("comments have no snapshots".into()));
        }
        if self.object_incomplete(object_id) {
            return Err(EngineError::Invalid(
                "some changes of this note are still waiting for a key".into(),
            ));
        }
        let state = if object_id == INDEX_OBJECT_ID {
            self.index.encode_state()
        } else {
            self.notes
                .get(object_id)
                .ok_or_else(|| EngineError::Invalid("unknown object".into()))?
                .encode_state()
        };
        Ok(CreateSnapshotRequest {
            snapshot_id: random_id(),
            covers_seq: self.seq,
            payload: self.encrypt_object(Purpose::Snapshot, object_id, &state)?,
            signature: None,
            carries: false,
        })
    }

    pub fn snapshot_created(&mut self, object_id: &str) {
        self.since_snapshot.insert(object_id.to_string(), 0);
    }

    pub fn note(&self, id: &str) -> Option<&NoteDoc> {
        self.notes.get(id)
    }

    /// Add a received or stored comment record (the plaintext of an update
    /// of the note's comments object), encrypted with key `epoch`.
    fn apply_comment(
        &mut self,
        note_id: &str,
        plain: &[u8],
        seq: Option<i64>,
        epoch: u32,
    ) -> Result<Applied> {
        let mut a = Applied::default();
        if self.purged.contains(note_id) || self.purged.contains(&comments_object(note_id)) {
            return Ok(a);
        }
        let signed = Signed::from_payload(plain)?;
        if self
            .comments
            .entry(note_id.to_string())
            .or_default()
            .insert(signed, seq, epoch)?
        {
            a.comments.insert(note_id.to_string());
        }
        Ok(a)
    }

    /// A note's comments as kept in a local copy (`None`: it has none).
    pub fn comments_state(&self, note_id: &str) -> Option<Vec<u8>> {
        self.comments
            .get(note_id)
            .filter(|l| !l.is_empty())
            .map(CommentLog::to_bytes)
    }

    /// Restore a note's comments kept with [`VaultReplica::comments_state`].
    pub fn restore_comments(&mut self, note_id: &str, state: &[u8]) -> Result<()> {
        self.comments
            .insert(note_id.to_string(), CommentLog::from_bytes(state)?);
        Ok(())
    }

    /// Show a queued (not acknowledged) comment record of a local copy again.
    pub fn restore_pending_comment(&mut self, p: &Pending) -> Result<()> {
        let note = comments_note(&p.object_id)
            .ok_or_else(|| EngineError::Invalid("not a comment".into()))?
            .to_string();
        self.apply_comment(&note, &p.update, None, 0).map(|_| ())
    }

    /// Send a comment record (signed by its author, [`Signed::sign`]) on
    /// note `note_id`; it shows at once, marked as not stored yet.
    pub fn local_comment(&mut self, note_id: &str, signed: &Signed) -> Result<PushUpdate> {
        let payload = signed.to_payload();
        self.comments
            .entry(note_id.to_string())
            .or_default()
            .insert(signed.clone(), None, 0)?;
        self.local_change(&comments_object(note_id), payload)
    }

    /// Whether people note `note_id` is shared with can read content under
    /// key `epoch` (the note's own keys from where sharing started).
    fn readable_by_recipients(&self, note_id: &str, epoch: u32) -> bool {
        self.share_from
            .get(note_id)
            .is_some_and(|from| keys::is_doc_epoch(epoch) && epoch >= *from)
    }

    /// When a note is shared with its existing comments: send again, under
    /// the note's own key, the comments people it's shared with can't read
    /// yet. Their authors' signatures still hold (they cover the content).
    pub fn carry_comments(&mut self, note_id: &str) -> Result<Vec<PushUpdate>> {
        if !self.shared.contains(note_id) || !self.share_from.contains_key(note_id) {
            return Err(EngineError::Invalid(
                "the note isn't shared (as far as the keys we have say)".into(),
            ));
        }
        let payloads: Vec<Vec<u8>> = self
            .comments
            .get(note_id)
            .map(|log| {
                log.entries()
                    .iter()
                    .filter(|e| e.seq.is_some() && !self.readable_by_recipients(note_id, e.epoch))
                    .map(|e| e.signed.to_payload())
                    .collect()
            })
            .unwrap_or_default();
        let object = comments_object(note_id);
        payloads
            .into_iter()
            .map(|p| self.local_change(&object, p))
            .collect()
    }

    /// Every stored comment record to send again after the server lost
    /// some (a rollback), as `(object, plaintext)`. For shared notes only
    /// what people they're shared with can read already: the rest stays the
    /// members' (and the server refuses it under older keys).
    pub fn comments_to_resend(&self) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        for (note, log) in &self.comments {
            let shared = self.shared.contains(note);
            for e in log.entries().iter().filter(|e| e.seq.is_some()) {
                if !shared || self.readable_by_recipients(note, e.epoch) {
                    out.push((comments_object(note), e.signed.to_payload()));
                }
            }
        }
        out
    }

    /// A note's comment threads (see [`comments::threads`]). `known_key`
    /// gives authors' keys beyond the vault's membership log (e.g. pinned
    /// ones, for people a note is shared with); `is_owner` whether a user
    /// owns the vault.
    pub fn comment_threads(
        &self,
        note_id: &str,
        known_key: impl Fn(&str) -> Option<AccountPublic>,
        is_owner: impl Fn(&str) -> bool,
    ) -> Vec<comments::Thread> {
        let Some(log) = self.comments.get(note_id) else {
            return Vec::new();
        };
        comments::threads(
            log,
            |e| {
                let author = &e.record.author;
                let mut keys: Vec<AccountPublic> = self
                    .authors
                    .as_ref()
                    .map(|a| {
                        a.comment_keys(note_id, author)
                            .into_iter()
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                keys.extend(known_key(author));
                if keys.is_empty() {
                    return Some(comments::Trust::Unknown);
                }
                keys.iter()
                    .any(|k| e.signed.verify(k, &self.id, note_id))
                    .then_some(comments::Trust::Verified)
            },
            is_owner,
        )
    }

    /// What search sees of a note or drawing: a note's text, the texts in a
    /// drawing.
    pub fn searchable_text(&self, id: &str) -> String {
        let is_drawing = self
            .index
            .get(id)
            .is_some_and(|e| e.kind == crate::doc::EntryKind::Drawing);
        match self.notes.get(id) {
            Some(d) if is_drawing => d.drawing().text(),
            _ => self.note_text(id),
        }
    }

    pub fn note_text(&self, id: &str) -> String {
        self.notes.get(id).map(|n| n.text()).unwrap_or_default()
    }

    /// Decrypt a historical snapshot into note text.
    pub fn decrypt_revision(&self, s: &Snapshot) -> Result<String> {
        let plain = self.decrypt_object(Purpose::Snapshot, &s.object_id, &s.payload)?;
        Ok(NoteDoc::from_updates([plain.as_slice()])?.text())
    }

    /// A drawing as a stored version (snapshot) has it.
    pub fn decrypt_drawing_revision(&self, s: &Snapshot) -> Result<notekpr_draw::scene::Scene> {
        let plain = self.decrypt_object(Purpose::Snapshot, &s.object_id, &s.payload)?;
        Ok(NoteDoc::from_updates([plain.as_slice()])?.drawing().scene())
    }

    pub fn encrypt_attachment(&self, attachment_id: &str, data: &[u8]) -> Result<Vec<u8>> {
        Ok(self
            .keyring
            .encrypt(Purpose::Attachment, attachment_id, data)?)
    }

    pub fn decrypt_attachment(&self, attachment_id: &str, data: &[u8]) -> Result<Vec<u8>> {
        Ok(self
            .keyring
            .decrypt(Purpose::Attachment, attachment_id, data)?)
    }

    pub fn encrypt_awareness(&self, object_id: &str, data: &[u8]) -> Result<Vec<u8>> {
        self.encrypt_object(Purpose::Awareness, object_id, data)
    }

    pub fn decrypt_awareness(&self, object_id: &str, data: &[u8]) -> Result<Vec<u8>> {
        self.decrypt_object(Purpose::Awareness, object_id, data)
    }
}

/// Plaintext presence record, encrypted with purpose `Awareness`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Presence {
    pub name: String,
    pub color: String,
    /// Note being viewed, if any.
    pub object_id: Option<String>,
    /// Cursor as (anchor, head) UTF-8 byte offsets.
    pub cursor: Option<(usize, usize)>,
    pub at: i64,
    /// On a drawing: where the pointer is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer: Option<DrawingPointer>,
    /// On a drawing: the elements selected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
}

/// Someone's pointer on a drawing, in the drawing's coordinates.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct DrawingPointer {
    pub x: f64,
    pub y: f64,
    /// They point with the laser…
    #[serde(default)]
    pub laser: bool,
    /// …held down (it draws a trail).
    #[serde(default)]
    pub down: bool,
}
