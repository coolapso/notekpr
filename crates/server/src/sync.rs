//! The per-vault encrypted log: ordered updates, compacted snapshots, purges
//! and their undoing.
//!
//! The server cannot read any payload. It only enforces who may append, keeps
//! the log ordered (one sequence counter per vault), makes retries idempotent
//! (`client_update_id`), and prunes updates that are covered by snapshots.
//!
//! **Positions.** People a single note is shared with never see the vault's
//! sequence numbers: those would tell them how much happens in the rest of
//! the vault. Each note numbers its own updates and its comments' (`pos`,
//! the last one given in `objects.pos_head` of the note), and they are told
//! positions counted from where sharing started (`objects.pos_base`): an
//! update's `seq` is its position, a snapshot's `covers_seq` how far it
//! covers, `head_seq` the note's last position. Vault members get sequence
//! numbers as always.

use notekpr_core::keys::AccountPublic;
use notekpr_core::protocol::{
    INDEX_OBJECT_ID, REJECT_BAD_SIGNATURE, REJECT_UNSIGNED, Snapshot, Update, comments_note,
};
use sqlx::Row;

use crate::access;
use crate::db::{self, Db};
use crate::error::{AppError, AppResult, bad, forbidden};
use crate::hub::VaultEvent;
use crate::state::AppState;

mod purge;
mod push;
mod read;
mod snapshots;

pub use purge::{erase_expired, purge, purged_items, restore};
pub use push::{PushOutcome, push};
pub use read::{changes_since, object_state};
pub use snapshots::{create_snapshot, get_snapshot, insert_snapshot, list_snapshots};

pub const MAX_BATCH: usize = 500;
/// Largest comment record (an update of a note's comments object).
pub const MAX_COMMENT_BYTES: usize = 64 * 1024;
pub const DEFAULT_PAGE: i64 = 1000;
pub const MAX_PAGE: i64 = 5000;
/// Upper bound for the update payloads in one page of changes.
pub const PAGE_BYTES: usize = 16 << 20;

fn row_update(r: &sqlx::sqlite::SqliteRow) -> Update {
    Update {
        object_id: r.get("object_id"),
        seq: r.get("seq"),
        author_id: r.get("author_id"),
        payload: r.get("payload"),
        created_at: r.get("created_at"),
        signature: r.get("signature"),
    }
}

fn row_snapshot(r: &sqlx::sqlite::SqliteRow) -> Snapshot {
    Snapshot {
        id: r.get("id"),
        object_id: r.get("object_id"),
        covers_seq: r.get("covers_seq"),
        author_id: r.get("author_id"),
        payload: r.get("payload"),
        created_at: r.get("created_at"),
        signature: r.get("signature"),
    }
}

pub async fn head_seq(db: &Db, vault_id: &str) -> AppResult<i64> {
    sqlx::query_scalar("SELECT head_seq FROM vaults WHERE id = ?")
        .bind(vault_id)
        .fetch_optional(db)
        .await?
        .ok_or(AppError::NotFound)
}

/// Where a note's own numbering stands (module docs, *Positions*): where
/// sharing last started and the last position given. A note's comments
/// count with the note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotePositions {
    pub base: i64,
    pub head: i64,
}

impl NotePositions {
    /// A position as the people the note is shared with are told it.
    pub fn shown(self, pos: i64) -> i64 {
        (pos - self.base).max(0)
    }

    /// Their last position.
    pub fn shown_head(self) -> i64 {
        self.shown(self.head)
    }

    /// A position they name (`since`, a snapshot's `covers_seq`), as stored.
    pub fn stored(self, shown: i64) -> i64 {
        self.base.saturating_add(shown.max(0))
    }
}

pub async fn note_positions(
    db: impl sqlx::SqliteExecutor<'_>,
    vault_id: &str,
    object_id: &str,
) -> AppResult<NotePositions> {
    let note = comments_note(object_id).unwrap_or(object_id);
    let row: Option<(i64, i64)> =
        sqlx::query_as("SELECT pos_base, pos_head FROM objects WHERE vault_id = ? AND id = ?")
            .bind(vault_id)
            .bind(note)
            .fetch_optional(db)
            .await?;
    let (base, head) = row.ok_or(AppError::NotFound)?;
    Ok(NotePositions { base, head })
}

/// Give the next position in an object's note (the note itself for its
/// comments), as an update of it is stored. Inside the storing transaction.
async fn next_position(
    db: impl sqlx::SqliteExecutor<'_>,
    vault_id: &str,
    object_id: &str,
) -> AppResult<i64> {
    let note = comments_note(object_id).unwrap_or(object_id);
    Ok(sqlx::query_scalar(
        "UPDATE objects SET pos_head = pos_head + 1 WHERE vault_id = ? AND id = ? RETURNING pos_head",
    )
    .bind(vault_id)
    .bind(note)
    .fetch_optional(db)
    .await?
    // Comments need their note (`access::comment_access`); without it
    // nobody it could be shared with is told this one.
    .unwrap_or(0))
}

/// A snapshot row (with `covers_pos`) as someone the note is shared with
/// is told it: in positions, and without its signature, which signs the
/// vault's sequence number (they could find it by trying them all). Their
/// apps don't check the signatures of what members store (they don't have
/// the vault's membership log).
fn shown_snapshot(r: &sqlx::sqlite::SqliteRow, p: NotePositions) -> Snapshot {
    Snapshot {
        covers_seq: p.shown(r.get("covers_pos")),
        signature: None,
        ..row_snapshot(r)
    }
}

pub fn validate_object_id(id: &str) -> AppResult<()> {
    if id == INDEX_OBJECT_ID || db::valid_id(id) {
        Ok(())
    } else {
        Err(bad("invalid object id"))
    }
}

/// Shared notes accept only content encrypted with their current document
/// key; other notes only vault-key content. The key epoch is in the
/// (authenticated, but not secret) ciphertext header.
/// Content must be encrypted with the current key: the note's own key for
/// individually shared notes, otherwise the vault's current key. Anything
/// older is refused with `stale_key` (the client reloads keys and
/// re-encrypts), so after a key rotation nobody keeps writing content that
/// removed members could still read.
pub fn check_payload_key(
    vault_epoch: i64,
    object_key_epoch: Option<i64>,
    payload: &[u8],
) -> AppResult<()> {
    use notekpr_core::keys::is_doc_epoch;
    let epoch =
        notekpr_core::crypto::sym_epoch(payload).map_err(|_| bad("malformed ciphertext"))?;
    match object_key_epoch {
        Some(cur) if !is_doc_epoch(epoch) || (epoch as i64) < cur => Err(AppError::StaleKey(
            "this note now has its own key; reload keys and encrypt with it".into(),
        )),
        Some(cur) if (epoch as i64) > cur => Err(bad("unknown document key epoch")),
        Some(_) => Ok(()),
        None if is_doc_epoch(epoch) => Err(bad("document key used for a note that is not shared")),
        None if (epoch as i64) < vault_epoch => Err(AppError::StaleKey(
            "the vault has a new key; reload keys and encrypt with it".into(),
        )),
        None if (epoch as i64) > vault_epoch => Err(bad("unknown vault key epoch")),
        None => Ok(()),
    }
}

async fn vault_key_epoch(db: impl sqlx::SqliteExecutor<'_>, vault_id: &str) -> AppResult<i64> {
    sqlx::query_scalar("SELECT key_epoch FROM vaults WHERE id = ?")
        .bind(vault_id)
        .fetch_optional(db)
        .await?
        .ok_or(AppError::NotFound)
}

/// May `who` write to `object_id`? Vault editors/owners, or people the note
/// is shared with as editor; for a note's comments, see
/// [`access::comment_access`].
async fn write_access(
    db: &Db,
    member: Option<notekpr_core::protocol::Role>,
    vault_id: &str,
    object_id: &str,
    user_id: &str,
) -> AppResult<()> {
    if let Some(note) = comments_note(object_id) {
        return access::comment_access(db, member, vault_id, note, user_id).await;
    }
    match member {
        Some(r) if r.can_write() => Ok(()),
        Some(_) => Err(forbidden("viewers cannot modify this vault")),
        None => match access::share_role(db, vault_id, object_id, user_id).await? {
            Some(r) if r.can_write() => Ok(()),
            Some(_) => Err(forbidden("this note is shared with you read-only")),
            None => Err(AppError::NotFound),
        },
    }
}

/// Why content can't be stored for its signature, if so: unsigned where the
/// vault requires signatures, or not signed with the author's account key.
/// (Clients check authorship themselves; this keeps honest servers clean.)
pub fn signature_problem(
    signed_from: Option<i64>,
    signer: Option<&AccountPublic>,
    signature: Option<&[u8]>,
    verify: impl Fn(&AccountPublic, &[u8]) -> bool,
) -> Option<(&'static str, &'static str)> {
    match signature {
        None if signed_from.is_some() => Some((
            REJECT_UNSIGNED,
            "this vault requires signed changes; update the app",
        )),
        None => None,
        Some(sig) if signer.is_some_and(|k| verify(k, sig)) => None,
        Some(_) => Some((
            REJECT_BAD_SIGNATURE,
            "the signature doesn't match your account key",
        )),
    }
}

/// `NotFound` for an object deleted for good (its data may still be kept,
/// for an undo).
async fn not_purged(db: &Db, vault_id: &str, object_id: &str) -> AppResult<()> {
    let purged: Option<Option<i64>> =
        sqlx::query_scalar("SELECT purged_at FROM objects WHERE vault_id = ? AND id = ?")
            .bind(vault_id)
            .bind(object_id)
            .fetch_optional(db)
            .await?;
    match purged {
        Some(Some(_)) => Err(AppError::NotFound),
        _ => Ok(()),
    }
}

/// Tell a vault's subscribers (also people a note of it is shared with)
/// when a write filled it or made room in it; `was_full`: before the write.
/// Called after the commit, under the write lock, so that these messages
/// keep the order of the writes.
pub async fn storage_changed(state: &AppState, vault_id: &str, was_full: bool) {
    match state.instance.vault_full(&state.db, vault_id).await {
        Ok(full) if full != was_full => {
            state.hub.publish(vault_id, VaultEvent::Storage { full });
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("could not tell whether a vault is full: {e}"),
    }
}

/// Measure the database ([`Instance::refresh_storage`]) and, when that
/// fills the server or makes room on it, tell every vault's subscribers.
/// Takes the write lock, so that these messages keep the order of the
/// writes. Returns the bytes in use.
///
/// [`Instance::refresh_storage`]: crate::instance::Instance::refresh_storage
pub async fn check_storage(state: &AppState) -> AppResult<u64> {
    let _w = state.write_lock.lock().await?;
    let was_full = state.instance.storage_full();
    let used = state.instance.refresh_storage(&state.db).await?;
    if state.instance.storage_full() != was_full {
        server_storage_changed(state).await?;
    }
    Ok(used)
}

/// After the server's storage filled or has room again: how each vault is
/// now (full while the server is, else by its own limit). Under the write
/// lock.
pub async fn server_storage_changed(state: &AppState) -> AppResult<()> {
    for (vault_id, full) in state.instance.every_vault_full(&state.db).await? {
        state.hub.publish(&vault_id, VaultEvent::Storage { full });
    }
    Ok(())
}
