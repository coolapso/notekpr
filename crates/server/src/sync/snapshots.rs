//! Snapshots: storing a compaction of an object, and its history.

use notekpr_core::memberlog;
use notekpr_core::protocol::{
    CreateSnapshotRequest, REJECT_UNSIGNED, Snapshot, SnapshotInfo, comments_note, comments_object,
};
use sqlx::Row;

use crate::access;
use crate::auth::Principal;
use crate::db::{self, Db};
use crate::error::{AppError, AppResult, bad, conflict};
use crate::hub::VaultEvent;
use crate::repo;
use crate::state::AppState;

use super::{
    NotePositions, check_payload_key, head_seq, not_purged, note_positions, row_snapshot,
    shown_snapshot, signature_problem, storage_changed, validate_object_id, vault_key_epoch,
    write_access,
};

/// Store a client-produced compaction of an object. Updates covered by the
/// *previous* snapshot are pruned, so one generation of updates always remains
/// as a safety net against a bad snapshot.
pub async fn create_snapshot(
    state: &AppState,
    who: &Principal,
    vault_id: &str,
    object_id: &str,
    req: CreateSnapshotRequest,
) -> AppResult<SnapshotInfo> {
    let CreateSnapshotRequest {
        snapshot_id,
        covers_seq,
        payload,
        signature,
        carries,
    } = req;
    let snapshot_id = snapshot_id.as_str();
    validate_object_id(object_id)?;
    if comments_note(object_id).is_some() {
        // Each comment keeps its author's signature: never compacted.
        return Err(bad("comments have no snapshots"));
    }
    if !db::valid_id(snapshot_id) {
        return Err(bad("invalid snapshot id"));
    }
    if payload.is_empty() {
        return Err(bad("empty payload"));
    }
    let settings = state.instance.settings();
    if payload.len() as u64 > settings.max_snapshot_bytes() {
        return Err(AppError::TooLarge);
    }
    let _w = state.write_lock.lock().await?;
    let member = access::member_role_opt(&state.db, vault_id, &who.user_id).await?;
    let is_member = member.is_some();
    write_access(&state.db, member, vault_id, object_id, &who.user_id).await?;
    if is_member {
        let head = head_seq(&state.db, vault_id).await?;
        if covers_seq < 1 || covers_seq > head {
            return Err(bad("covers_seq out of range"));
        }
    } else if covers_seq != 0 {
        // They don't know the vault's sequence numbers (module docs): what
        // they store covers none of its log, so it never stands in for
        // updates in a catch-up.
        return Err(bad("covers_seq is 0 for someone the note is shared with"));
    }
    let obj: Option<(Option<i64>, Option<i64>)> =
        sqlx::query_as("SELECT purged_at, key_epoch FROM objects WHERE vault_id = ? AND id = ?")
            .bind(vault_id)
            .bind(object_id)
            .fetch_optional(&state.db)
            .await?;
    let Some((None, key_epoch)) = obj else {
        return Err(AppError::NotFound);
    };
    check_payload_key(
        vault_key_epoch(&state.db, vault_id).await?,
        key_epoch,
        &payload,
    )?;
    // Clients snapshot a note after many updates or when an editing session
    // ends; a cooldown per author and note keeps anyone from flooding the
    // history and pushing real revisions out of retention.
    let last: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(created_at) FROM snapshots WHERE vault_id = ? AND object_id = ? AND author_id = ?",
    )
    .bind(vault_id)
    .bind(object_id)
    .bind(&who.user_id)
    .fetch_one(&state.db)
    .await?;
    let now = db::now();
    if last.is_some_and(|t| now - t < settings.snapshot_cooldown_ms()) {
        return Err(AppError::RateLimited);
    }
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    state.instance.require_room(&mut *tx, vault_id).await?;
    let covers_pos = insert_snapshot(
        &mut tx,
        settings.snapshot_retention,
        &who.user_id,
        vault_id,
        object_id,
        snapshot_id,
        covers_seq,
        &payload,
        signature.as_deref(),
        now,
        carries,
    )
    .await?;
    tx.commit().await?;
    // One carrying changes the log doesn't have goes to everyone now.
    if carries {
        state.hub.publish(
            vault_id,
            VaultEvent::Snapshot {
                snapshot: Snapshot {
                    id: snapshot_id.to_string(),
                    object_id: object_id.to_string(),
                    covers_seq,
                    author_id: who.user_id.clone(),
                    payload: payload.clone(),
                    created_at: now,
                    signature: signature.clone(),
                },
                covers_pos,
            },
        );
    }
    state.hub.publish(
        vault_id,
        VaultEvent::SnapshotCreated {
            object_id: object_id.to_string(),
            snapshot_id: snapshot_id.to_string(),
            covers_seq,
            covers_pos,
        },
    );
    storage_changed(state, vault_id, false).await;
    Ok(SnapshotInfo {
        id: snapshot_id.to_string(),
        object_id: object_id.to_string(),
        covers_seq,
        author_id: who.user_id.clone(),
        created_at: now,
        size: payload.len() as i64,
    })
}

/// Insert a snapshot, prune the update generation covered by the previous
/// snapshot, and apply revision retention (the newest carrying snapshot is
/// kept too: it holds what the log doesn't). Runs inside the caller's
/// transaction. Returns how far it covers in the note's positions (module
/// docs).
#[allow(clippy::too_many_arguments)]
pub async fn insert_snapshot(
    tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>,
    retention: u32,
    author_id: &str,
    vault_id: &str,
    object_id: &str,
    snapshot_id: &str,
    covers_seq: i64,
    payload: &[u8],
    signature: Option<&[u8]>,
    now: i64,
    carries: bool,
) -> AppResult<i64> {
    let signer = repo::users::account_key(&mut **tx, author_id)
        .await?
        .and_then(|k| k.verify().ok());
    let required = repo::vaults::signed_from(&mut **tx, vault_id).await?;
    if let Some((code, message)) =
        signature_problem(required, signer.as_ref(), signature, |k, sig| {
            memberlog::verify_snapshot(k, vault_id, object_id, covers_seq, payload, sig)
        })
    {
        return Err(if code == REJECT_UNSIGNED {
            conflict(message)
        } else {
            bad(message)
        });
    }
    let size = payload.len() as i64;
    let prev: Option<i64> = sqlx::query_scalar(
        "SELECT covers_seq FROM snapshots WHERE vault_id = ? AND object_id = ? ORDER BY covers_seq DESC LIMIT 1",
    )
    .bind(vault_id)
    .bind(object_id)
    .fetch_optional(&mut **tx)
    .await?;
    let head: i64 = sqlx::query_scalar("SELECT head_seq FROM vaults WHERE id = ?")
        .bind(vault_id)
        .fetch_one(&mut **tx)
        .await?;
    // The last position of the note's updates (and comments) it covers. Its
    // pruned updates are covered by an earlier snapshot, which knows theirs.
    let covers_pos: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(p), 0) FROM (
            SELECT MAX(pos) AS p FROM updates
             WHERE vault_id = ? AND (object_id = ? OR object_id = ?) AND seq <= ?
            UNION ALL
            SELECT MAX(covers_pos) FROM snapshots
             WHERE vault_id = ? AND object_id = ? AND covers_seq <= ?)",
    )
    .bind(vault_id)
    .bind(object_id)
    .bind(comments_object(object_id))
    .bind(covers_seq)
    .bind(vault_id)
    .bind(object_id)
    .bind(covers_seq)
    .fetch_one(&mut **tx)
    .await?;
    let created_pos = note_positions(&mut **tx, vault_id, object_id).await?.head;
    let r = sqlx::query(
        "INSERT INTO snapshots (id, vault_id, object_id, covers_seq, author_id, payload, size, created_at, signature, carries, created_head, covers_pos, created_pos)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(snapshot_id)
    .bind(vault_id)
    .bind(object_id)
    .bind(covers_seq)
    .bind(author_id)
    .bind(payload)
    .bind(size)
    .bind(now)
    .bind(signature)
    .bind(carries)
    .bind(head)
    .bind(covers_pos)
    .bind(created_pos)
    .execute(&mut **tx)
    .await;
    if let Err(sqlx::Error::Database(e)) = &r
        && e.is_unique_violation()
    {
        return Err(conflict("snapshot id already exists"));
    }
    r?;
    if let Some(prev) = prev
        && covers_seq > prev
    {
        sqlx::query("DELETE FROM updates WHERE vault_id = ? AND object_id = ? AND seq <= ?")
            .bind(vault_id)
            .bind(object_id)
            .bind(prev)
            .execute(&mut **tx)
            .await?;
    }
    // Revision history retention: keep the newest N snapshots.
    sqlx::query(
        "DELETE FROM snapshots WHERE vault_id = ? AND object_id = ? AND id NOT IN (
            SELECT id FROM snapshots WHERE vault_id = ? AND object_id = ?
            ORDER BY covers_seq DESC, created_at DESC LIMIT ?)
          AND id NOT IN (
            SELECT id FROM snapshots WHERE vault_id = ? AND object_id = ? AND carries = 1
            ORDER BY created_head DESC, created_at DESC LIMIT 1)",
    )
    .bind(vault_id)
    .bind(object_id)
    .bind(vault_id)
    .bind(object_id)
    .bind(retention.max(2))
    .bind(vault_id)
    .bind(object_id)
    .execute(&mut **tx)
    .await?;
    Ok(covers_pos)
}

pub async fn list_snapshots(
    db: &Db,
    vault_id: &str,
    object_id: &str,
    doc_only: bool,
) -> AppResult<Vec<SnapshotInfo>> {
    not_purged(db, vault_id, object_id).await?;
    // For someone the note is shared with: those they may read, in positions.
    let p = match doc_only {
        true => note_positions(db, vault_id, object_id).await?,
        false => NotePositions { base: 0, head: 0 },
    };
    // Newest first. (Retention keeps the newest by `covers_seq`; what
    // people a note is shared with store covers none of the log.)
    Ok(sqlx::query(
        "SELECT id, object_id, covers_seq, covers_pos, author_id, created_at, size FROM snapshots
         WHERE vault_id = ? AND object_id = ? AND (? = 0 OR substr(payload, 2, 4) >= (SELECT ob.share_from FROM objects ob WHERE ob.vault_id = snapshots.vault_id AND ob.id = snapshots.object_id)) ORDER BY created_at DESC, covers_seq DESC",
    )
    .bind(vault_id)
    .bind(object_id)
    .bind(doc_only)
    .fetch_all(db)
    .await?
    .iter()
    .map(|r| SnapshotInfo {
        id: r.get("id"),
        object_id: r.get("object_id"),
        covers_seq: match doc_only {
            true => p.shown(r.get("covers_pos")),
            false => r.get("covers_seq"),
        },
        author_id: r.get("author_id"),
        created_at: r.get("created_at"),
        size: r.get("size"),
    })
    .collect())
}

pub async fn get_snapshot(
    db: &Db,
    vault_id: &str,
    object_id: &str,
    id: &str,
    doc_only: bool,
) -> AppResult<Snapshot> {
    not_purged(db, vault_id, object_id).await?;
    let row = sqlx::query(
        "SELECT id, object_id, covers_seq, covers_pos, author_id, payload, created_at, signature FROM snapshots
         WHERE vault_id = ? AND object_id = ? AND id = ? AND (? = 0 OR substr(payload, 2, 4) >= (SELECT ob.share_from FROM objects ob WHERE ob.vault_id = snapshots.vault_id AND ob.id = snapshots.object_id))",
    )
    .bind(vault_id)
    .bind(object_id)
    .bind(id)
    .bind(doc_only)
    .fetch_optional(db)
    .await?
    .ok_or(AppError::NotFound)?;
    Ok(match doc_only {
        true => shown_snapshot(&row, note_positions(db, vault_id, object_id).await?),
        false => row_snapshot(&row),
    })
}
