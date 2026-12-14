//! Reading the log: what changed since a sequence number (a catch-up) and
//! an object's current state.

use std::collections::HashMap;

use notekpr_core::protocol::{
    ChangesResponse, ObjectState, PurgedObject, RestoredObject, Snapshot, Update, comments_note,
    comments_object,
};
use sqlx::Row;

use crate::db::Db;
use crate::error::{AppError, AppResult, bad};

use super::{
    MAX_PAGE, PAGE_BYTES, head_seq, not_purged, note_positions, row_snapshot, row_update,
    shown_snapshot,
};

// Queries for people a single note is shared with keep only payloads
// encrypted with the key sharing started with or a later one: the envelope
// epoch (header bytes 2..5, big-endian) is at least the note's `share_from`.
// They get only those, never the note's history from before it was shared
// (under the vault key, or the note's earlier private keys).

/// Everything after `since`, optionally restricted to one object. Snapshots
/// (only when `include_snapshots`, i.e. on the first page) replace the
/// updates they cover. `doc_only`: for someone the note `object` is shared
/// with, who isn't a member ([`note_changes_since`]).
pub async fn changes_since(
    db: &Db,
    vault_id: &str,
    object: Option<&str>,
    since: i64,
    limit: i64,
    include_snapshots: bool,
    doc_only: bool,
) -> AppResult<ChangesResponse> {
    if doc_only {
        let note = object.ok_or_else(|| bad("which note?"))?;
        return note_changes_since(db, vault_id, note, since, limit, include_snapshots).await;
    }
    let head = head_seq(db, vault_id).await?;
    let mut snapshots = Vec::new();
    let mut covered: HashMap<String, i64> = HashMap::new();
    if include_snapshots {
        let rows = sqlx::query(
            "SELECT s.id, s.object_id, s.covers_seq, s.author_id, s.payload, s.created_at, s.signature
             FROM snapshots s
             JOIN objects o ON o.vault_id = s.vault_id AND o.id = s.object_id AND o.purged_at IS NULL
             WHERE s.vault_id = ? AND s.covers_seq > ? AND (? IS NULL OR s.object_id = ?)
               AND s.id = (SELECT s2.id FROM snapshots s2 WHERE s2.vault_id = s.vault_id AND s2.object_id = s.object_id
                           ORDER BY s2.covers_seq DESC, s2.created_at DESC LIMIT 1)",
        )
        .bind(vault_id)
        .bind(since)
        .bind(object)
        .bind(object)
        .fetch_all(db)
        .await?;
        for r in &rows {
            let s = row_snapshot(r);
            covered.insert(s.object_id.clone(), s.covers_seq);
            snapshots.push(s);
        }
    }
    // One note's changes include its comments.
    let comments = object
        .filter(|o| comments_note(o).is_none())
        .map(comments_object);
    // Objects deleted for good keep their updates while that can be undone;
    // they aren't served.
    let rows = sqlx::query(
        "SELECT object_id, seq, author_id, payload, created_at, signature FROM updates
         WHERE vault_id = ? AND seq > ? AND (? IS NULL OR object_id = ? OR object_id = ?)
           AND NOT EXISTS (SELECT 1 FROM objects gone WHERE gone.vault_id = updates.vault_id
                AND gone.id = updates.object_id AND gone.purged_at IS NOT NULL)
         ORDER BY seq LIMIT ?",
    )
    .bind(vault_id)
    .bind(since)
    .bind(object)
    .bind(object)
    .bind(&comments)
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    let mut has_more = rows.len() as i64 > limit;
    let mut last = since;
    let mut updates = Vec::with_capacity(rows.len());
    let mut bytes = 0usize;
    for r in rows.iter().take(limit as usize) {
        let u = row_update(r);
        // Pages are bounded in bytes too, so one page never holds thousands
        // of large updates; the rest follows on the next page.
        if !updates.is_empty() && bytes + u.payload.len() > PAGE_BYTES {
            has_more = true;
            break;
        }
        last = u.seq;
        if covered.get(&u.object_id).is_some_and(|c| u.seq <= *c) {
            continue;
        }
        bytes += u.payload.len();
        updates.push(u);
    }
    let next_since = if has_more { last } else { head };
    let upper = if has_more { last } else { head };
    // Snapshots carrying changes the log doesn't have, stored while the
    // log's head was within this page: every catch-up passes them once.
    let carried = sqlx::query(
        "SELECT s.id, s.object_id, s.covers_seq, s.author_id, s.payload, s.created_at, s.signature
         FROM snapshots s
         JOIN objects o ON o.vault_id = s.vault_id AND o.id = s.object_id AND o.purged_at IS NULL
         WHERE s.vault_id = ? AND s.carries = 1 AND s.created_head >= ? AND s.created_head <= ?
           AND (? IS NULL OR s.object_id = ?)
         ORDER BY s.created_head",
    )
    .bind(vault_id)
    .bind(since)
    .bind(upper)
    .bind(object)
    .bind(object)
    .fetch_all(db)
    .await?;
    for r in &carried {
        let s = row_snapshot(r);
        if !snapshots.iter().any(|x: &Snapshot| x.id == s.id) {
            snapshots.push(s);
        }
    }
    let purged = sqlx::query(
        "SELECT id, purged_seq FROM objects WHERE vault_id = ? AND purged_seq > ? AND purged_seq <= ? AND (? IS NULL OR id = ?)",
    )
        .bind(vault_id)
        .bind(since)
        .bind(upper)
        .bind(object)
        .bind(object)
        .fetch_all(db)
        .await?
        .iter()
        .map(|r| PurgedObject { object_id: r.get("id"), seq: r.get("purged_seq") })
        .collect();
    // Also from the start: a copy can have dropped the object without
    // having caught up yet (deleted for good from that copy).
    let restored = sqlx::query(
        "SELECT id, restored_seq FROM objects WHERE vault_id = ? AND restored_seq > ? AND restored_seq <= ? AND (? IS NULL OR id = ?)",
    )
        .bind(vault_id)
        .bind(since)
        .bind(upper)
        .bind(object)
        .bind(object)
        .fetch_all(db)
        .await?
        .iter()
        .map(|r| RestoredObject { object_id: r.get("id"), seq: r.get("restored_seq") })
        .collect();
    Ok(ChangesResponse {
        updates,
        snapshots,
        purged,
        restored,
        head_seq: head,
        has_more,
        next_since,
    })
}

/// One note's part of the log for someone it is shared with who isn't a
/// member: its updates and its comments' from where sharing started, after
/// position `since`, all numbered in positions (module docs).
async fn note_changes_since(
    db: &Db,
    vault_id: &str,
    object: &str,
    since: i64,
    limit: i64,
    include_snapshots: bool,
) -> AppResult<ChangesResponse> {
    let limit = limit.clamp(1, MAX_PAGE);
    let note = comments_note(object).unwrap_or(object);
    let comments = comments_object(note);
    let p = note_positions(db, vault_id, note).await?;
    let since = since.max(0);
    let from = p.stored(since);
    let mut snapshots = Vec::new();
    let mut covered = None;
    if include_snapshots {
        // The newest one they may read. From the start, always: it holds
        // everything from before sharing started, which no update gives.
        let row = sqlx::query(
            "SELECT s.id, s.object_id, s.covers_seq, s.covers_pos, s.author_id, s.payload, s.created_at, s.signature
             FROM snapshots s
             JOIN objects o ON o.vault_id = s.vault_id AND o.id = s.object_id AND o.purged_at IS NULL
             WHERE s.vault_id = ? AND s.object_id = ? AND substr(s.payload, 2, 4) >= o.share_from
             ORDER BY s.covers_seq DESC, s.created_at DESC LIMIT 1",
        )
        .bind(vault_id)
        .bind(note)
        .fetch_optional(db)
        .await?;
        if let Some(r) = row.filter(|r| since == 0 || r.get::<i64, _>("covers_pos") > from) {
            covered = Some(r.get::<i64, _>("covers_seq"));
            snapshots.push(shown_snapshot(&r, p));
        }
    }
    let rows = sqlx::query(
        "SELECT object_id, seq, pos, author_id, payload, created_at, signature FROM updates
         WHERE vault_id = ? AND (object_id = ? OR object_id = ?) AND pos > ?
           AND substr(payload, 2, 4) >= (SELECT ob.share_from FROM objects ob
                WHERE ob.vault_id = updates.vault_id AND ob.id = ?)
           AND NOT EXISTS (SELECT 1 FROM objects gone WHERE gone.vault_id = updates.vault_id
                AND gone.id = updates.object_id AND gone.purged_at IS NOT NULL)
         ORDER BY pos LIMIT ?",
    )
    .bind(vault_id)
    .bind(note)
    .bind(&comments)
    .bind(from)
    .bind(note)
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    let mut has_more = rows.len() as i64 > limit;
    let mut last = from;
    let mut updates = Vec::with_capacity(rows.len());
    let mut bytes = 0usize;
    for r in rows.iter().take(limit as usize) {
        let u = row_update(r);
        if !updates.is_empty() && bytes + u.payload.len() > PAGE_BYTES {
            has_more = true;
            break;
        }
        let pos: i64 = r.get("pos");
        last = pos;
        // The snapshot covers the note's updates up to its sequence number.
        if u.object_id == note && covered.is_some_and(|c| u.seq <= c) {
            continue;
        }
        bytes += u.payload.len();
        updates.push(Update {
            seq: p.shown(pos),
            ..u
        });
    }
    let upper = if has_more { last } else { p.head };
    let carried = sqlx::query(
        "SELECT s.id, s.object_id, s.covers_seq, s.covers_pos, s.author_id, s.payload, s.created_at, s.signature
         FROM snapshots s
         JOIN objects o ON o.vault_id = s.vault_id AND o.id = s.object_id AND o.purged_at IS NULL
         WHERE s.vault_id = ? AND s.object_id = ? AND s.carries = 1
           AND s.created_pos >= ? AND s.created_pos <= ?
           AND substr(s.payload, 2, 4) >= o.share_from
         ORDER BY s.created_pos",
    )
    .bind(vault_id)
    .bind(note)
    .bind(from)
    .bind(upper)
    .fetch_all(db)
    .await?;
    for r in &carried {
        let s = shown_snapshot(r, p);
        if !snapshots.iter().any(|x: &Snapshot| x.id == s.id) {
            snapshots.push(s);
        }
    }
    // A note deleted for good, or brought back, is shared with nobody: no
    // `purged` or `restored` for them.
    Ok(ChangesResponse {
        updates,
        snapshots,
        purged: vec![],
        restored: vec![],
        head_seq: p.shown_head(),
        has_more,
        next_since: p.shown(upper),
    })
}

/// Current state of one object: latest snapshot plus the updates after it.
/// `doc_only`: for someone the note is shared with, in positions.
pub async fn object_state(
    db: &Db,
    vault_id: &str,
    object_id: &str,
    doc_only: bool,
) -> AppResult<ObjectState> {
    if doc_only {
        return note_state(db, vault_id, object_id).await;
    }
    let head = head_seq(db, vault_id).await?;
    let purged: Option<Option<i64>> =
        sqlx::query_scalar("SELECT purged_at FROM objects WHERE vault_id = ? AND id = ?")
            .bind(vault_id)
            .bind(object_id)
            .fetch_optional(db)
            .await?;
    match purged {
        None => {
            return Ok(ObjectState {
                object_id: object_id.to_string(),
                snapshot: None,
                updates: vec![],
                head_seq: head,
            });
        }
        Some(Some(_)) => return Err(AppError::NotFound),
        Some(None) => {}
    }
    let snapshot = sqlx::query(
        "SELECT id, object_id, covers_seq, author_id, payload, created_at, signature FROM snapshots
         WHERE vault_id = ? AND object_id = ? ORDER BY covers_seq DESC, created_at DESC LIMIT 1",
    )
    .bind(vault_id)
    .bind(object_id)
    .fetch_optional(db)
    .await?
    .map(|r| row_snapshot(&r));
    let after = snapshot.as_ref().map(|s| s.covers_seq).unwrap_or(0);
    let updates = sqlx::query(
        "SELECT object_id, seq, author_id, payload, created_at, signature FROM updates
         WHERE vault_id = ? AND object_id = ? AND seq > ? ORDER BY seq",
    )
    .bind(vault_id)
    .bind(object_id)
    .bind(after)
    .fetch_all(db)
    .await?
    .iter()
    .map(row_update)
    .collect();
    Ok(ObjectState {
        object_id: object_id.to_string(),
        snapshot,
        updates,
        head_seq: head,
    })
}

/// [`object_state`] for someone the note is shared with: only what they may
/// read, in positions.
async fn note_state(db: &Db, vault_id: &str, object_id: &str) -> AppResult<ObjectState> {
    not_purged(db, vault_id, object_id).await?;
    let p = note_positions(db, vault_id, object_id).await?;
    let note = comments_note(object_id).unwrap_or(object_id);
    let snapshot = sqlx::query(
        "SELECT s.id, s.object_id, s.covers_seq, s.covers_pos, s.author_id, s.payload, s.created_at, s.signature
         FROM snapshots s JOIN objects o ON o.vault_id = s.vault_id AND o.id = s.object_id
         WHERE s.vault_id = ? AND s.object_id = ? AND substr(s.payload, 2, 4) >= o.share_from
         ORDER BY s.covers_seq DESC, s.created_at DESC LIMIT 1",
    )
    .bind(vault_id)
    .bind(object_id)
    .fetch_optional(db)
    .await?;
    let after = snapshot
        .as_ref()
        .map(|r| r.get("covers_seq"))
        .unwrap_or(0i64);
    let updates = sqlx::query(
        "SELECT object_id, seq, pos, author_id, payload, created_at, signature FROM updates
         WHERE vault_id = ? AND object_id = ? AND seq > ?
           AND substr(payload, 2, 4) >= (SELECT ob.share_from FROM objects ob
                WHERE ob.vault_id = updates.vault_id AND ob.id = ?)
         ORDER BY seq",
    )
    .bind(vault_id)
    .bind(object_id)
    .bind(after)
    .bind(note)
    .fetch_all(db)
    .await?
    .iter()
    .map(|r| Update {
        seq: p.shown(r.get("pos")),
        ..row_update(r)
    })
    .collect();
    Ok(ObjectState {
        object_id: object_id.to_string(),
        snapshot: snapshot.map(|r| shown_snapshot(&r, p)),
        updates,
        head_seq: p.shown_head(),
    })
}
