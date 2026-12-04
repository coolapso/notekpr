//! A person's devices: public keys, approval status and the account secret
//! encrypted to each active device.

use notekpr_core::protocol::{DeviceInfo, DeviceStatus};
use sqlx::{Row, SqliteExecutor};

use crate::error::AppResult;

/// A user's devices that are not revoked; `current` marks the caller's.
pub async fn list(
    db: impl SqliteExecutor<'_>,
    user_id: &str,
    current: Option<&str>,
) -> AppResult<Vec<DeviceInfo>> {
    let rows = sqlx::query(
        "SELECT id, name, status, enc_public, kem_public, created_at, approved_at, last_seen_at FROM devices
         WHERE user_id = ? AND status != 'revoked' ORDER BY created_at",
    )
    .bind(user_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            let id: String = r.get("id");
            DeviceInfo {
                current: current == Some(id.as_str()),
                id,
                name: r.get("name"),
                status: DeviceStatus::parse(r.get("status")).unwrap_or(DeviceStatus::Pending),
                enc_public: r.get("enc_public"),
                created_at: r.get("created_at"),
                approved_at: r.get("approved_at"),
                last_seen_at: r.get("last_seen_at"),
                kem_public: r.get("kem_public"),
            }
        })
        .collect())
}

pub async fn count_pending(db: impl SqliteExecutor<'_>, user_id: &str) -> AppResult<i64> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM devices WHERE user_id = ? AND status = 'pending'")
            .bind(user_id)
            .fetch_one(db)
            .await?,
    )
}

/// Register a device: active (approved at `now`) if `envelope` is given,
/// pending otherwise. `kem_approval`: the approval covering `kem_public`,
/// for a device active at once. `Ok(false)` if the device id is taken.
#[allow(clippy::too_many_arguments)]
pub async fn insert(
    db: impl SqliteExecutor<'_>,
    id: &str,
    user_id: &str,
    name: &str,
    enc_public: &[u8],
    kem_public: Option<&[u8]>,
    envelope: Option<&[u8]>,
    kem_approval: Option<&[u8]>,
    now: i64,
) -> AppResult<bool> {
    let status = if envelope.is_some() {
        "active"
    } else {
        "pending"
    };
    super::inserted(
        sqlx::query(
            "INSERT INTO devices (id, user_id, name, enc_public, kem_public, kem_approval, status, account_envelope, created_at, approved_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(user_id)
        .bind(name)
        .bind(enc_public)
        .bind(kem_public)
        .bind(kem_approval)
        .bind(status)
        .bind(envelope)
        .bind(now)
        .bind(envelope.map(|_| now))
        .execute(db)
        .await,
    )
}

/// The account a device belongs to, unless it was revoked.
pub async fn owner_unless_revoked(
    db: impl SqliteExecutor<'_>,
    device_id: &str,
) -> AppResult<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT user_id FROM devices WHERE id = ? AND status != 'revoked'")
            .bind(device_id)
            .fetch_optional(db)
            .await?,
    )
}

/// `(status, account envelope)` of one of the user's devices.
pub async fn envelope(
    db: impl SqliteExecutor<'_>,
    id: &str,
    user_id: &str,
) -> AppResult<Option<(String, Option<Vec<u8>>)>> {
    Ok(
        sqlx::query_as("SELECT status, account_envelope FROM devices WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .fetch_optional(db)
            .await?,
    )
}

/// `(status, public key, KEM public key)` of one of the user's devices.
pub async fn public_key(
    db: impl SqliteExecutor<'_>,
    id: &str,
    user_id: &str,
) -> AppResult<Option<(String, Vec<u8>, Option<Vec<u8>>)>> {
    Ok(sqlx::query_as(
        "SELECT status, enc_public, kem_public FROM devices WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(db)
    .await?)
}

/// Activate a pending device; `kem_approval`: the approval covering its
/// KEM key, if it has one.
pub async fn activate(
    db: impl SqliteExecutor<'_>,
    id: &str,
    envelope: &[u8],
    kem_approval: Option<&[u8]>,
    now: i64,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE devices SET status = 'active', account_envelope = ?, kem_approval = ?, approved_at = ? WHERE id = ?",
    )
    .bind(envelope)
    .bind(kem_approval)
    .bind(now)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// What became of a device's upgrade ([`set_kem`]).
#[derive(Debug, PartialEq, Eq)]
pub enum KemSet {
    /// Stored, with the new envelope (also when the same key was stored
    /// before: a retry).
    Done,
    /// The device has another KEM key already.
    Other,
    /// No such active device of the user's.
    NotActive,
}

/// Upgrade an active device (#77): its KEM key, the approval covering it
/// and the account secret sealed to it, together. The same key again is
/// taken (a retry); a different one isn't.
pub async fn set_kem(
    tx: &mut sqlx::SqliteConnection,
    id: &str,
    user_id: &str,
    kem_public: &[u8],
    kem_approval: &[u8],
    envelope: &[u8],
) -> AppResult<KemSet> {
    let row: Option<(String, Option<Vec<u8>>)> =
        sqlx::query_as("SELECT status, kem_public FROM devices WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
    match row {
        Some((status, _)) if status != "active" => return Ok(KemSet::NotActive),
        None => return Ok(KemSet::NotActive),
        Some((_, Some(stored))) if stored != kem_public => return Ok(KemSet::Other),
        Some(_) => {}
    }
    sqlx::query(
        "UPDATE devices SET kem_public = ?, kem_approval = ?, account_envelope = ? WHERE id = ?",
    )
    .bind(kem_public)
    .bind(kem_approval)
    .bind(envelope)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    Ok(KemSet::Done)
}

/// Rename one of the user's devices that isn't revoked; rows affected.
pub async fn rename(
    db: impl SqliteExecutor<'_>,
    id: &str,
    user_id: &str,
    name: &str,
) -> AppResult<u64> {
    Ok(sqlx::query(
        "UPDATE devices SET name = ? WHERE id = ? AND user_id = ? AND status != 'revoked'",
    )
    .bind(name)
    .bind(id)
    .bind(user_id)
    .execute(db)
    .await?
    .rows_affected())
}

/// Revoke one of the user's devices and drop its envelope; rows affected.
pub async fn revoke(
    db: impl SqliteExecutor<'_>,
    id: &str,
    user_id: &str,
    now: i64,
) -> AppResult<u64> {
    Ok(sqlx::query(
        "UPDATE devices SET status = 'revoked', account_envelope = NULL, revoked_at = ?
         WHERE id = ? AND user_id = ? AND status != 'revoked'",
    )
    .bind(now)
    .bind(id)
    .bind(user_id)
    .execute(db)
    .await?
    .rows_affected())
}

pub async fn touch(db: impl SqliteExecutor<'_>, id: &str, now: i64) -> AppResult<()> {
    sqlx::query("UPDATE devices SET last_seen_at = ? WHERE id = ?")
        .bind(now)
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}
