//! Deleting objects for good, undoing it while the server still keeps
//! them, and erasing their data once that can't be undone anymore.

use notekpr_core::protocol::{
    INDEX_OBJECT_ID, ObjectEventKind, PurgedItem, comments_note, comments_object,
};

use crate::access;
use crate::auth::Principal;
use crate::db;
use crate::error::{AppError, AppResult, bad};
use crate::hub::{Control, VaultEvent};
use crate::repo;
use crate::state::AppState;

use super::{storage_changed, validate_object_id};

/// Delete an object for good (e.g. emptying the trash): the vault's owner
/// and admins only, so an editor can't destroy what others wrote (they move
/// things to the trash). It is gone for everyone at once — its content and
/// comments aren't served, writes to it are refused, the people it was
/// shared with lose it (for good: an undo doesn't share it again) — but the
/// server keeps its data for `purge_undo_days`, during which [`restore`]
/// undoes it; [`erase_expired`] deletes it after. Meanwhile its document key
/// still moves on with every rotation of the vault's key, so an undo never
/// brings back a key a removed member knew. Repeated while it can be undone,
/// it changes nothing.
pub async fn purge(
    state: &AppState,
    who: &Principal,
    vault_id: &str,
    object_id: &str,
) -> AppResult<i64> {
    validate_object_id(object_id)?;
    if object_id == INDEX_OBJECT_ID {
        return Err(bad("the vault index cannot be deleted"));
    }
    if comments_note(object_id).is_some() {
        return Err(bad("comments go with their note"));
    }
    access::require_admin(&state.db, vault_id, &who.user_id).await?;
    let _w = state.write_lock.lock().await?;
    let now = db::now();
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    // Re-checked in the transaction: the role may have changed meanwhile.
    access::require_admin(&mut *tx, vault_id, &who.user_id).await?;
    let was_full = state.instance.vault_full(&mut *tx, vault_id).await?;
    let row: Option<(Option<i64>, Option<i64>)> =
        sqlx::query_as("SELECT purged_seq, erased_at FROM objects WHERE vault_id = ? AND id = ?")
            .bind(vault_id)
            .bind(object_id)
            .fetch_optional(&mut *tx)
            .await?;
    match row {
        Some((None, None)) => {}
        Some((Some(seq), None)) => return Ok(seq),
        _ => return Err(AppError::NotFound),
    }
    let seq: i64 = sqlx::query_scalar(
        "UPDATE vaults SET head_seq = head_seq + 1, updated_at = ? WHERE id = ? RETURNING head_seq",
    )
    .bind(now)
    .bind(vault_id)
    .fetch_one(&mut *tx)
    .await?;
    let recipients: Vec<String> = sqlx::query_scalar(
        "SELECT user_id FROM object_shares WHERE vault_id = ? AND object_id = ?",
    )
    .bind(vault_id)
    .bind(object_id)
    .fetch_all(&mut *tx)
    .await?;
    // Its shares end now; members keep the note's key (wrapped under the
    // vault key, user_id '') for an undo.
    for q in [
        "DELETE FROM object_shares WHERE vault_id = ? AND object_id = ?",
        "DELETE FROM object_keys WHERE vault_id = ? AND object_id = ? AND user_id <> ''",
    ] {
        sqlx::query(q)
            .bind(vault_id)
            .bind(object_id)
            .execute(&mut *tx)
            .await?;
    }
    // They know its key, which an undo would bring back: it is rotated then.
    if !recipients.is_empty() {
        repo::shares::set_rotation_pending(&mut *tx, vault_id, object_id).await?;
    }
    // Its comments go with it (clients drop them with the note).
    let comments = comments_object(object_id);
    let undo_days = state.instance.settings().purge_undo_days;
    for o in [object_id, comments.as_str()] {
        sqlx::query(
            "UPDATE objects SET purged_at = ?, purged_seq = ?, restored_seq = NULL WHERE vault_id = ? AND id = ?",
        )
        .bind(now)
        .bind(seq)
        .bind(vault_id)
        .bind(o)
        .execute(&mut *tx)
        .await?;
        if undo_days == 0 {
            erase(&mut tx, vault_id, o, now).await?;
        }
    }
    tx.commit().await?;
    state.hub.publish(
        vault_id,
        VaultEvent::Purged {
            object_id: object_id.to_string(),
            seq,
        },
    );
    storage_changed(state, vault_id, was_full).await;
    for u in recipients {
        state.hub.control(
            &u,
            Control::RevokeObject(vault_id.to_string(), object_id.to_string()),
        );
        state.hub.control(
            &u,
            Control::User(notekpr_core::protocol::UserEventKind::SharesChanged),
        );
    }
    db::audit(
        &state.db,
        Some(&who.user_id),
        None,
        Some(vault_id),
        "object.purge",
        Some(object_id),
        serde_json::json!({}),
    )
    .await;
    Ok(seq)
}

/// Undo deleting an object for good, while the server still keeps it: it
/// is back for everyone, with its history and comments, though shared with
/// nobody. The vault's owner and admins only, as deleting it.
pub async fn restore(
    state: &AppState,
    who: &Principal,
    vault_id: &str,
    object_id: &str,
) -> AppResult<i64> {
    validate_object_id(object_id)?;
    if object_id == INDEX_OBJECT_ID || comments_note(object_id).is_some() {
        return Err(AppError::NotFound);
    }
    access::require_admin(&state.db, vault_id, &who.user_id).await?;
    let _w = state.write_lock.lock().await?;
    let now = db::now();
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    access::require_admin(&mut *tx, vault_id, &who.user_id).await?;
    let row: Option<(Option<i64>, Option<i64>, bool)> = sqlx::query_as(
        "SELECT purged_at, erased_at, rotation_pending FROM objects WHERE vault_id = ? AND id = ?",
    )
    .bind(vault_id)
    .bind(object_id)
    .fetch_optional(&mut *tx)
    .await?;
    let rotation_pending = match row {
        Some((Some(at), None, pending))
            if at >= now - state.instance.settings().purge_undo_ms() =>
        {
            pending
        }
        _ => return Err(AppError::NotFound),
    };
    // It counts again: in its vault's size, and a drawing among its
    // vault's drawings.
    state.instance.require_room(&mut *tx, vault_id).await?;
    state
        .instance
        .check_drawing_back(&mut tx, vault_id, object_id)
        .await?;
    let seq: i64 = sqlx::query_scalar(
        "UPDATE vaults SET head_seq = head_seq + 1, updated_at = ? WHERE id = ? RETURNING head_seq",
    )
    .bind(now)
    .bind(vault_id)
    .fetch_one(&mut *tx)
    .await?;
    let comments = comments_object(object_id);
    for o in [object_id, comments.as_str()] {
        sqlx::query(
            "UPDATE objects SET purged_at = NULL, purged_seq = NULL, restored_seq = ? WHERE vault_id = ? AND id = ?",
        )
        .bind(seq)
        .bind(vault_id)
        .bind(o)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    state.hub.publish(
        vault_id,
        VaultEvent::Restored {
            object_id: object_id.to_string(),
            seq,
        },
    );
    storage_changed(state, vault_id, false).await;
    // It was shared when deleted: the owner's apps rotate its key now.
    if rotation_pending {
        crate::routes::shares::publish(state, vault_id, object_id, ObjectEventKind::SharesChanged);
    }
    db::audit(
        &state.db,
        Some(&who.user_id),
        None,
        Some(vault_id),
        "object.restore",
        Some(object_id),
        serde_json::json!({}),
    )
    .await;
    Ok(seq)
}

/// What of a vault was deleted for good and can still be undone (notes and
/// attachments), newest first.
pub async fn purged_items(state: &AppState, vault_id: &str) -> AppResult<Vec<PurgedItem>> {
    let keep = state.instance.settings().purge_undo_ms();
    let since = db::now() - keep;
    let notes: Vec<(String, i64)> = sqlx::query_as(
        "SELECT id, purged_at FROM objects
         WHERE vault_id = ? AND purged_at >= ? AND erased_at IS NULL
           AND id <> 'index' AND substr(id, 1, 2) <> 'c_'",
    )
    .bind(vault_id)
    .bind(since)
    .fetch_all(&state.db)
    .await?;
    let files = state.blobs.purged_since(vault_id, since).await?;
    let mut out: Vec<PurgedItem> = notes
        .into_iter()
        .map(|n| (n, false))
        .chain(files.into_iter().map(|f| (f, true)))
        .map(|((id, purged_at), attachment)| PurgedItem {
            id,
            attachment,
            purged_at,
            kept_until: purged_at + keep,
        })
        .collect();
    out.sort_by(|a, b| b.purged_at.cmp(&a.purged_at).then(a.id.cmp(&b.id)));
    Ok(out)
}

/// Delete an object's data for real (it was purged): its log, history,
/// keys; the row stays, so the purge is still reported to catch-ups and
/// writes to it are refused.
async fn erase(
    tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>,
    vault_id: &str,
    object_id: &str,
    now: i64,
) -> AppResult<()> {
    for q in [
        "DELETE FROM updates WHERE vault_id = ? AND object_id = ?",
        "DELETE FROM snapshots WHERE vault_id = ? AND object_id = ?",
        "DELETE FROM object_shares WHERE vault_id = ? AND object_id = ?",
        "DELETE FROM object_keys WHERE vault_id = ? AND object_id = ?",
        "DELETE FROM object_key_chain WHERE vault_id = ? AND object_id = ?",
    ] {
        sqlx::query(q)
            .bind(vault_id)
            .bind(object_id)
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query(
        "UPDATE objects SET erased_at = ?, key_epoch = NULL, encrypted_meta = NULL, share_from = NULL
         WHERE vault_id = ? AND id = ?",
    )
    .bind(now)
    .bind(vault_id)
    .bind(object_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Most objects [`erase_expired`] erases in one transaction.
const ERASE_BATCH: i64 = 200;

/// Delete for real what was deleted for good longer ago than the undo
/// period: objects (in batches) and attachments. Returns how many.
pub async fn erase_expired(state: &AppState) -> AppResult<u64> {
    let now = db::now();
    let before = now - state.instance.settings().purge_undo_ms();
    let mut n = 0;
    loop {
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        let due: Vec<(String, String)> = sqlx::query_as(
            "SELECT vault_id, id FROM objects
             WHERE purged_at IS NOT NULL AND erased_at IS NULL AND purged_at < ? LIMIT ?",
        )
        .bind(before)
        .bind(ERASE_BATCH)
        .fetch_all(&mut *tx)
        .await?;
        for (v, o) in &due {
            erase(&mut tx, v, o, now).await?;
        }
        tx.commit().await?;
        n += due.len() as u64;
        if (due.len() as i64) < ERASE_BATCH {
            break;
        }
    }
    Ok(n + state.blobs.erase_purged_before(before).await?)
}
