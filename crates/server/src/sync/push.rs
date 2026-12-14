//! Appending updates to the log.

use std::collections::HashMap;

use notekpr_core::memberlog;
use notekpr_core::protocol::{
    INDEX_OBJECT_ID, ObjectKind, PushResult, PushUpdate, REJECT_PURGED, REJECT_STALE_KEY,
    REJECT_TOO_LARGE, RejectedUpdate, Update, comments_note,
};

use crate::access;
use crate::auth::Principal;
use crate::db;
use crate::error::{AppError, AppResult, bad};
use crate::hub::VaultEvent;
use crate::repo;
use crate::state::AppState;

use super::{
    MAX_BATCH, MAX_COMMENT_BYTES, NotePositions, check_payload_key, head_seq, next_position,
    note_positions, signature_problem, storage_changed, validate_object_id, vault_key_epoch,
    write_access,
};

pub struct PushOutcome {
    pub results: Vec<PushResult>,
    /// Retries of updates that were already stored (not broadcast again).
    pub duplicates: Vec<PushResult>,
    /// Updates refused one by one; the rest of the batch was stored.
    pub rejected: Vec<RejectedUpdate>,
    pub head_seq: i64,
}

fn rejected(u: &PushUpdate, code: &str, message: &str) -> RejectedUpdate {
    RejectedUpdate {
        client_update_id: u.client_update_id.clone(),
        object_id: u.object_id.clone(),
        code: code.to_string(),
        message: message.to_string(),
    }
}

/// Append encrypted updates. Duplicate `client_update_id`s return the original
/// sequence number without appending again, so clients can retry safely.
/// An update that can't be stored on its own merits (too large, for a purged
/// object, under an outdated key, a new object without room: a note in full
/// quick notes, a drawing in a vault holding as many as it may) is refused
/// alone and listed in `rejected`; the others are stored. Malformed requests and missing access
/// still fail the whole push.
pub async fn push(
    state: &AppState,
    who: &Principal,
    vault_id: &str,
    updates: Vec<PushUpdate>,
    origin_conn: u64,
) -> AppResult<PushOutcome> {
    if updates.is_empty() {
        // Nothing to store: the head for members, nothing else for anyone
        // (not even whether the vault exists).
        let member = access::member_role_opt(&state.db, vault_id, &who.user_id).await?;
        return Ok(PushOutcome {
            results: vec![],
            duplicates: vec![],
            rejected: vec![],
            head_seq: match member {
                Some(_) => head_seq(&state.db, vault_id).await?,
                None => 0,
            },
        });
    }
    if updates.len() > MAX_BATCH {
        return Err(bad(format!("at most {MAX_BATCH} updates per request")));
    }
    let max = state.instance.settings().max_update_bytes() as usize;
    for u in &updates {
        validate_object_id(&u.object_id)?;
        if u.client_update_id.is_empty() || u.client_update_id.len() > 64 {
            return Err(bad("invalid client_update_id"));
        }
        if u.payload.is_empty() {
            return Err(bad("empty payload"));
        }
    }
    let mut refused = Vec::new();
    let updates: Vec<PushUpdate> = updates
        .into_iter()
        .filter(|u| {
            let limit = if comments_note(&u.object_id).is_some() {
                MAX_COMMENT_BYTES.min(max)
            } else {
                max
            };
            let ok = u.payload.len() <= limit;
            if !ok {
                refused.push(rejected(
                    u,
                    REJECT_TOO_LARGE,
                    "larger than the server's update limit",
                ));
            }
            ok
        })
        .collect();
    // Access is checked under the write lock, so a push can't land after
    // the writer was removed (membership changes take the same lock).
    let _w = state.write_lock.lock().await?;
    // Checked here for WebSocket pushes (REST ones are refused before):
    // under the lock, so nothing lands after read-only mode began.
    state.instance.require_writable()?;
    let member = access::member_role_opt(&state.db, vault_id, &who.user_id).await?;
    if member.is_none() && head_seq(&state.db, vault_id).await.is_err() {
        return Err(AppError::NotFound);
    }
    let objects: std::collections::BTreeSet<&str> =
        updates.iter().map(|u| u.object_id.as_str()).collect();
    for o in objects {
        write_access(&state.db, member.clone(), vault_id, o, &who.user_id).await?;
    }
    let signer = repo::users::account_key(&state.db, &who.user_id)
        .await?
        .and_then(|k| k.verify().ok());
    let now = db::now();
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    let vault_epoch = vault_key_epoch(&mut *tx, vault_id).await?;
    let signed_from = repo::vaults::signed_from(&mut *tx, vault_id).await?;
    // What new objects may still be made: quick notes and drawings are
    // limited.
    let mut room = state.instance.new_objects(&mut tx, vault_id).await?;
    let mut results = Vec::with_capacity(updates.len());
    let mut duplicates = Vec::new();
    let mut fresh: Vec<(Update, String, i64)> = Vec::new();
    // Checked before the first new update: retries of stored ones are fine.
    let mut room_checked = false;
    // Someone a note is shared with (not a member) is answered in that
    // note's positions (module docs); the notes they wrote to, for the head.
    let shown = |p: NotePositions, seq: i64, pos: i64| {
        if member.is_some() { seq } else { p.shown(pos) }
    };
    let mut notes: HashMap<String, NotePositions> = HashMap::new();
    for u in updates {
        let note = comments_note(&u.object_id)
            .unwrap_or(&u.object_id)
            .to_string();
        let p = match (&member, notes.get(&note)) {
            (Some(_), _) => NotePositions { base: 0, head: 0 },
            (None, Some(p)) => *p,
            (None, None) => {
                let p = note_positions(&mut *tx, vault_id, &note).await?;
                notes.insert(note.clone(), p);
                p
            }
        };
        let existing: Option<(i64, i64)> = sqlx::query_as(
            "SELECT seq, pos FROM updates WHERE vault_id = ? AND client_update_id = ?",
        )
        .bind(vault_id)
        .bind(&u.client_update_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((seq, pos)) = existing {
            let r = PushResult {
                client_update_id: u.client_update_id,
                seq: shown(p, seq, pos),
            };
            duplicates.push(r.clone());
            results.push(r);
            continue;
        }
        let obj: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT purged_at, key_epoch FROM objects WHERE vault_id = ? AND id = ?",
        )
        .bind(vault_id)
        .bind(&u.object_id)
        .fetch_optional(&mut *tx)
        .await?;
        // A note's comments use the note's key.
        let key_epoch = match comments_note(&u.object_id) {
            Some(note) => sqlx::query_scalar::<_, Option<i64>>(
                "SELECT key_epoch FROM objects WHERE vault_id = ? AND id = ?",
            )
            .bind(vault_id)
            .bind(note)
            .fetch_optional(&mut *tx)
            .await?
            .flatten(),
            None => obj.and_then(|o| o.1),
        };
        if let Some((code, message)) = signature_problem(
            signed_from,
            signer.as_ref(),
            u.signature.as_deref(),
            |k, sig| memberlog::verify_update(k, vault_id, &u.object_id, &u.payload, sig),
        ) {
            refused.push(rejected(&u, code, message));
            continue;
        }
        match check_payload_key(vault_epoch, key_epoch, &u.payload) {
            Ok(()) => {}
            Err(AppError::StaleKey(m)) => {
                refused.push(rejected(&u, REJECT_STALE_KEY, &m));
                continue;
            }
            Err(e) => return Err(e),
        }
        if !room_checked && !matches!(obj, Some((Some(_), _))) {
            state.instance.require_room(&mut *tx, vault_id).await?;
            room_checked = true;
        }
        match obj.map(|o| o.0) {
            Some(Some(_)) => {
                refused.push(rejected(
                    &u,
                    REJECT_PURGED,
                    "the note was permanently deleted",
                ));
                continue;
            }
            Some(None) => {
                sqlx::query("UPDATE objects SET updated_at = ? WHERE vault_id = ? AND id = ?")
                    .bind(now)
                    .bind(vault_id)
                    .bind(&u.object_id)
                    .execute(&mut *tx)
                    .await?;
            }
            None => {
                // The index and comments are what they are, whatever is said.
                let kind =
                    if u.object_id == INDEX_OBJECT_ID || comments_note(&u.object_id).is_some() {
                        ObjectKind::Note
                    } else {
                        u.kind
                    };
                if let Err(no) = state
                    .instance
                    .admit(&mut tx, &mut room, &u.object_id, kind)
                    .await?
                {
                    refused.push(rejected(&u, no.code, &no.message));
                    continue;
                }
                sqlx::query(
                    "INSERT INTO objects (vault_id, id, created_by, created_at, updated_at, kind) VALUES (?, ?, ?, ?, ?, ?)",
                )
                .bind(vault_id)
                .bind(&u.object_id)
                .bind(&who.user_id)
                .bind(now)
                .bind(now)
                .bind(kind.as_str())
                .execute(&mut *tx)
                .await?;
            }
        }
        let seq: i64 =
            sqlx::query_scalar("UPDATE vaults SET head_seq = head_seq + 1, updated_at = ? WHERE id = ? RETURNING head_seq")
                .bind(now)
                .bind(vault_id)
                .fetch_one(&mut *tx)
                .await?;
        let pos = next_position(&mut *tx, vault_id, &u.object_id).await?;
        if let Some(p) = notes.get_mut(&note) {
            p.head = pos;
        }
        sqlx::query(
            "INSERT INTO updates (vault_id, seq, object_id, client_update_id, author_id, device_id, payload, created_at, signature, pos)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(vault_id)
        .bind(seq)
        .bind(&u.object_id)
        .bind(&u.client_update_id)
        .bind(&who.user_id)
        .bind(&who.device_id)
        .bind(&u.payload)
        .bind(now)
        .bind(&u.signature)
        .bind(pos)
        .execute(&mut *tx)
        .await?;
        results.push(PushResult {
            client_update_id: u.client_update_id.clone(),
            seq: shown(p, seq, pos),
        });
        fresh.push((
            Update {
                object_id: u.object_id,
                seq,
                author_id: who.user_id.clone(),
                payload: u.payload,
                created_at: now,
                signature: u.signature,
            },
            u.client_update_id,
            pos,
        ));
    }
    let head: i64 = match member {
        Some(_) => {
            sqlx::query_scalar("SELECT head_seq FROM vaults WHERE id = ?")
                .bind(vault_id)
                .fetch_one(&mut *tx)
                .await?
        }
        None => notes.values().map(|p| p.shown_head()).max().unwrap_or(0),
    };
    tx.commit().await?;
    metrics::counter!("notekpr_updates_total").increment(fresh.len() as u64);
    let stored = !fresh.is_empty();
    for (update, client_update_id, pos) in fresh {
        state.hub.publish(
            vault_id,
            VaultEvent::Update {
                update,
                client_update_id,
                origin_conn,
                pos,
            },
        );
    }
    if stored {
        storage_changed(state, vault_id, false).await;
    }
    Ok(PushOutcome {
        results,
        duplicates,
        rejected: refused,
        head_seq: head,
    })
}
