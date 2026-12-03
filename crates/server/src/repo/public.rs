//! Public links' rows (docs/protocol.md §5.7): the links, their copies, the
//! ids of those that ended, and their files' rows (bytes through
//! [`crate::blobs`]).

use notekpr_core::protocol::{AdminPublicLink, PublicLinkInfo};
use sqlx::{Row, SqliteExecutor};

use crate::error::AppResult;

/// A link as stored.
pub struct Link {
    pub id: String,
    pub vault_id: String,
    pub object_id: String,
    pub verify_key: Vec<u8>,
    pub key_envelope: Vec<u8>,
    pub created_by: String,
    pub created_at: i64,
    pub covers_seq: i64,
    pub updated_at: Option<i64>,
}

fn link(r: &sqlx::sqlite::SqliteRow) -> Link {
    Link {
        id: r.get("id"),
        vault_id: r.get("vault_id"),
        object_id: r.get("object_id"),
        verify_key: r.get("verify_key"),
        key_envelope: r.get("key_envelope"),
        created_by: r.get("created_by"),
        created_at: r.get("created_at"),
        covers_seq: r.get("covers_seq"),
        updated_at: r.get("updated_at"),
    }
}

/// `Ok(false)` if the note has a link already, or the id is taken.
#[allow(clippy::too_many_arguments)]
pub async fn insert(
    db: impl SqliteExecutor<'_>,
    id: &str,
    vault_id: &str,
    object_id: &str,
    verify_key: &[u8],
    key_envelope: &[u8],
    created_by: &str,
    now: i64,
) -> AppResult<bool> {
    super::inserted(
        sqlx::query(
            "INSERT INTO public_links (id, vault_id, object_id, verify_key, key_envelope, created_by, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(vault_id)
        .bind(object_id)
        .bind(verify_key)
        .bind(key_envelope)
        .bind(created_by)
        .bind(now)
        .execute(db)
        .await,
    )
}

/// Whether a link with this id ever existed (and ended).
pub async fn ended(db: impl SqliteExecutor<'_>, id: &str) -> AppResult<bool> {
    Ok(
        sqlx::query_scalar::<_, i64>("SELECT 1 FROM public_links_gone WHERE id = ?")
            .bind(id)
            .fetch_optional(db)
            .await?
            .is_some(),
    )
}

pub async fn get(db: impl SqliteExecutor<'_>, id: &str) -> AppResult<Option<Link>> {
    Ok(sqlx::query(
        "SELECT id, vault_id, object_id, verify_key, key_envelope, created_by, created_at, covers_seq, updated_at
         FROM public_links WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(db)
    .await?
    .map(|r| link(&r)))
}

/// The link of a note, if it has one.
pub async fn of_note(
    db: impl SqliteExecutor<'_>,
    vault_id: &str,
    object_id: &str,
) -> AppResult<Option<Link>> {
    Ok(sqlx::query(
        "SELECT id, vault_id, object_id, verify_key, key_envelope, created_by, created_at, covers_seq, updated_at
         FROM public_links WHERE vault_id = ? AND object_id = ?",
    )
    .bind(vault_id)
    .bind(object_id)
    .fetch_optional(db)
    .await?
    .map(|r| link(&r)))
}

/// A vault's links.
pub async fn of_vault(db: impl SqliteExecutor<'_>, vault_id: &str) -> AppResult<Vec<Link>> {
    Ok(sqlx::query(
        "SELECT id, vault_id, object_id, verify_key, key_envelope, created_by, created_at, covers_seq, updated_at
         FROM public_links WHERE vault_id = ? ORDER BY created_at, id",
    )
    .bind(vault_id)
    .fetch_all(db)
    .await?
    .iter()
    .map(link)
    .collect())
}

/// The ids of the files stored for a link.
pub async fn file_ids(db: impl SqliteExecutor<'_>, link_id: &str) -> AppResult<Vec<String>> {
    Ok(
        sqlx::query_scalar("SELECT id FROM public_files WHERE link_id = ? ORDER BY id")
            .bind(link_id)
            .fetch_all(db)
            .await?,
    )
}

/// What members see of a link; `maker`: also what only its maker gets.
pub async fn info(db: impl SqliteExecutor<'_>, l: Link, maker: bool) -> AppResult<PublicLinkInfo> {
    let files = if maker {
        Some(file_ids(db, &l.id).await?)
    } else {
        None
    };
    Ok(PublicLinkInfo {
        object_id: l.object_id,
        id: l.id,
        created_by: l.created_by,
        created_at: l.created_at,
        covers_seq: l.updated_at.map(|_| l.covers_seq),
        updated_at: l.updated_at,
        verify_key: maker.then_some(l.verify_key),
        key_envelope: maker.then_some(l.key_envelope),
        files,
    })
}

/// The stored copy: `(copy, signature, updated_at)`, if there is one.
pub async fn copy(
    db: impl SqliteExecutor<'_>,
    id: &str,
) -> AppResult<Option<(Vec<u8>, Vec<u8>, i64)>> {
    Ok(sqlx::query_as(
        "SELECT copy, signature, updated_at FROM public_links
         WHERE id = ? AND copy IS NOT NULL AND signature IS NOT NULL AND updated_at IS NOT NULL",
    )
    .bind(id)
    .fetch_optional(db)
    .await?)
}

/// Store a new copy if none stored covers more; whether it was stored.
pub async fn set_copy(
    db: impl SqliteExecutor<'_>,
    id: &str,
    copy: &[u8],
    signature: &[u8],
    covers_seq: i64,
    now: i64,
) -> AppResult<bool> {
    Ok(sqlx::query(
        "UPDATE public_links SET copy = ?, signature = ?, covers_seq = ?, updated_at = ?
         WHERE id = ? AND covers_seq <= ?",
    )
    .bind(copy)
    .bind(signature)
    .bind(covers_seq)
    .bind(now)
    .bind(id)
    .bind(covers_seq)
    .execute(db)
    .await?
    .rows_affected()
        > 0)
}

/// Delete the files of a link that aren't in `keep`.
pub async fn delete_files_except(
    db: impl SqliteExecutor<'_>,
    link_id: &str,
    keep: &[String],
) -> AppResult<u64> {
    let keep = serde_json::to_string(keep).unwrap_or_else(|_| "[]".into());
    Ok(sqlx::query(
        "DELETE FROM public_files WHERE link_id = ?
         AND id NOT IN (SELECT value FROM json_each(?))",
    )
    .bind(link_id)
    .bind(keep)
    .execute(db)
    .await?
    .rows_affected())
}

/// End a link; whether it was there.
pub async fn delete(db: impl SqliteExecutor<'_>, id: &str) -> AppResult<bool> {
    Ok(sqlx::query("DELETE FROM public_links WHERE id = ?")
        .bind(id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

/// Forget every link's copy (public notes allowed again): `(vault, note)`
/// of each link.
pub async fn forget_copies(db: impl SqliteExecutor<'_>) -> AppResult<Vec<(String, String)>> {
    Ok(sqlx::query_as(
        "UPDATE public_links SET copy = NULL, signature = NULL, updated_at = NULL
         RETURNING vault_id, object_id",
    )
    .fetch_all(db)
    .await?)
}

/// Whether a note may be shared on its own as an editor: not while it is
/// public.
pub async fn is_public(
    db: impl SqliteExecutor<'_>,
    vault_id: &str,
    object_id: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT 1 FROM public_links WHERE vault_id = ? AND object_id = ?",
    )
    .bind(vault_id)
    .bind(object_id)
    .fetch_optional(db)
    .await?
    .is_some())
}

// ---------------------------------------------------------------- files

/// A file's row, its bytes in the database. `Ok(false)` if it is there.
pub async fn insert_file(
    db: impl SqliteExecutor<'_>,
    link_id: &str,
    id: &str,
    vault_id: &str,
    data: &[u8],
    now: i64,
) -> AppResult<bool> {
    super::inserted(
        sqlx::query(
            "INSERT INTO public_files (link_id, id, vault_id, size, data, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(link_id)
        .bind(id)
        .bind(vault_id)
        .bind(data.len() as i64)
        .bind(data)
        .bind(now)
        .execute(db)
        .await,
    )
}

/// A file's row, its bytes a file in the file store (`key`).
pub async fn insert_stored_file(
    db: impl SqliteExecutor<'_>,
    link_id: &str,
    id: &str,
    vault_id: &str,
    size: usize,
    key: &str,
    now: i64,
) -> AppResult<bool> {
    super::inserted(
        sqlx::query(
            "INSERT INTO public_files (link_id, id, vault_id, size, data, file_key, created_at)
             VALUES (?, ?, ?, ?, X'', ?, ?)",
        )
        .bind(link_id)
        .bind(id)
        .bind(vault_id)
        .bind(size as i64)
        .bind(key)
        .bind(now)
        .execute(db)
        .await,
    )
}

/// Where a file's bytes are: its file in the file store, else the bytes.
pub async fn stored_file(
    db: impl SqliteExecutor<'_>,
    link_id: &str,
    id: &str,
) -> AppResult<Option<(Option<String>, Vec<u8>)>> {
    Ok(
        sqlx::query_as("SELECT file_key, data FROM public_files WHERE link_id = ? AND id = ?")
            .bind(link_id)
            .bind(id)
            .fetch_optional(db)
            .await?,
    )
}

/// Which of `ids` aren't stored for the link.
pub async fn missing_files(
    db: impl SqliteExecutor<'_>,
    link_id: &str,
    ids: &[String],
) -> AppResult<Vec<String>> {
    let want = serde_json::to_string(ids).unwrap_or_else(|_| "[]".into());
    Ok(sqlx::query_scalar(
        "SELECT value FROM json_each(?)
         WHERE value NOT IN (SELECT id FROM public_files WHERE link_id = ?)",
    )
    .bind(want)
    .bind(link_id)
    .fetch_all(db)
    .await?)
}

// ---------------------------------------------------------------- admin

/// A link for an administrator: whose it is and what it takes.
pub async fn for_admin(
    db: impl SqliteExecutor<'_>,
    id: &str,
) -> AppResult<Option<AdminPublicLink>> {
    let row = sqlx::query(
        "SELECT l.id, l.vault_id, l.object_id, l.created_by, l.created_at, l.updated_at,
                v.owner_id, u.display_name AS owner_name,
                COALESCE(length(l.copy), 0)
                  + COALESCE((SELECT SUM(size) FROM public_files f WHERE f.link_id = l.id), 0) AS size
         FROM public_links l
         JOIN vaults v ON v.id = l.vault_id
         JOIN users u ON u.id = v.owner_id
         WHERE l.id = ?",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| AdminPublicLink {
        id: r.get("id"),
        vault_id: r.get("vault_id"),
        object_id: r.get("object_id"),
        owner_id: r.get("owner_id"),
        owner_name: r.get("owner_name"),
        created_by: r.get("created_by"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
        size: r.get("size"),
    }))
}

pub async fn count(db: impl SqliteExecutor<'_>) -> AppResult<i64> {
    Ok(sqlx::query_scalar("SELECT COUNT(*) FROM public_links")
        .fetch_one(db)
        .await?)
}

/// What an object of a vault is (`note`, `drawing`) and whether it was
/// deleted for good.
pub async fn object_kind(
    db: impl SqliteExecutor<'_>,
    vault_id: &str,
    object_id: &str,
) -> AppResult<Option<(String, Option<i64>)>> {
    Ok(
        sqlx::query_as("SELECT kind, purged_at FROM objects WHERE vault_id = ? AND id = ?")
            .bind(vault_id)
            .bind(object_id)
            .fetch_optional(db)
            .await?,
    )
}

/// Whether a note is shared on its own with someone who can edit it, or
/// has an invitation to it as an editor that hasn't ended (`now`, ms).
pub async fn has_editors(
    db: impl SqliteExecutor<'_>,
    vault_id: &str,
    object_id: &str,
    now: i64,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT 1 FROM object_shares WHERE vault_id = ?1 AND object_id = ?2 AND role = 'editor'
         UNION ALL
         SELECT 1 FROM invitations WHERE vault_id = ?1 AND object_id = ?2 AND role = 'editor'
           AND state <> 'ended' AND expires_at > ?3
         LIMIT 1",
    )
    .bind(vault_id)
    .bind(object_id)
    .bind(now)
    .fetch_optional(db)
    .await?
    .is_some())
}
