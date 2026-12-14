use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use anyhow::Context;
use sha2::{Digest, Sha256};
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};

pub type Db = SqlitePool;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

pub async fn connect(path: &Path) -> anyhow::Result<Db> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("creating data directory {}", dir.display()))?;
    }
    let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(15))
        // What's deleted or replaced is overwritten in the file, not left
        // in a free page: keys sealed with X25519 alone among them, once
        // sealed again (#77). The write-ahead log keeps the old pages until
        // a checkpoint ([`checkpoint`]).
        .pragma("secure_delete", "ON");
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .min_connections(1)
        // Pinged before it's handed out, which also runs a rollback still
        // queued from a transaction dropped on an error: only then does
        // `ended_transaction_left_open` see where it stands.
        .test_before_acquire(true)
        .before_acquire(|conn, _| Box::pin(async move { Ok(!ended_transaction_left_open(conn)) }))
        .connect_with(opts)
        .await
        .with_context(|| format!("opening database {}", path.display()))?;
    Ok(pool)
}

/// One try at copying the write-ahead log into the database and emptying
/// it (`wal_checkpoint(TRUNCATE)`), so pages replaced before (with
/// `secure_delete`, their old content) are gone from both. On a connection
/// that doesn't wait: a reader on an older snapshot, or a write under way,
/// holds it back (`Ok(false)`, try again later) instead of the checkpoint
/// holding up every write while it waits for them. That connection is then
/// closed, not handed out again.
pub async fn checkpoint(db: &Db) -> anyhow::Result<bool> {
    let mut conn = db.acquire().await?;
    conn.close_on_drop();
    sqlx::query("PRAGMA busy_timeout = 0")
        .execute(&mut *conn)
        .await?;
    let done = sqlx::query_as::<_, (i64, i64, i64)>("PRAGMA wal_checkpoint(TRUNCATE)")
        .fetch_one(&mut *conn)
        .await;
    Ok(match done {
        Ok((busy, _log, _copied)) => busy == 0,
        Err(sqlx::Error::Database(e)) if e.message().contains("locked") => false,
        Err(e) => return Err(e.into()),
    })
}

/// On some errors (an I/O error, a full disk) SQLite ends the transaction
/// itself. sqlx still counts it open, and its rollback then fails, so it
/// keeps counting: every later `BEGIN` on that connection would fail ("at
/// non-zero transaction depth"), until the server restarted. Such a
/// connection is closed instead of used again (the pool opens another).
fn ended_transaction_left_open(conn: &sqlx::SqliteConnection) -> bool {
    use sqlx::Connection;
    let open = conn.is_in_transaction();
    if open {
        tracing::warn!("closing a database connection left inside a transaction that had ended");
    }
    open
}

/// Run migrations, taking an automatic backup first if an existing database
/// is about to be upgraded.
pub async fn migrate(db: &Db, path: &Path) -> anyhow::Result<()> {
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success = 1")
            .fetch_all(db)
            .await
            .unwrap_or_default();
    let pending = MIGRATOR
        .iter()
        .filter(|m| !applied.contains(&m.version))
        .count();
    if pending > 0 && !applied.is_empty() {
        let dir = path.parent().unwrap_or(Path::new(".")).join("backups");
        std::fs::create_dir_all(&dir)?;
        let out = dir.join(format!("pre-migration-{}.db", notekpr_core::now_ms()));
        backup_to(db, &out).await?;
        tracing::info!(backup = %out.display(), pending, "backed up database before migration");
    }
    MIGRATOR
        .run(db)
        .await
        .context("running database migrations")?;
    Ok(())
}

/// Consistent online copy of the whole database.
pub async fn backup_to(db: &Db, out: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(!out.exists(), "{} already exists", out.display());
    let p = out
        .to_str()
        .context("backup path must be valid UTF-8")?
        .replace('\'', "''");
    sqlx::query(sqlx::AssertSqlSafe(format!("VACUUM INTO '{p}'")))
        .execute(db)
        .await?;
    Ok(())
}

/// Verify a backup and install it as the database at `target`. The current
/// database (if any) is moved aside and its path returned. Stop the server first.
pub async fn restore_from(
    target: &Path,
    from: &Path,
) -> anyhow::Result<Option<std::path::PathBuf>> {
    anyhow::ensure!(from.exists(), "{} does not exist", from.display());
    {
        let pool = connect(from).await.context("opening backup")?;
        let check: String = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_one(&pool)
            .await?;
        anyhow::ensure!(check == "ok", "backup failed integrity check: {check}");
        let versions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .context("file is not a notekpr database backup")?;
        anyhow::ensure!(versions > 0, "file is not a notekpr database backup");
        pool.close().await;
    }
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut aside = None;
    if target.exists() {
        let a = target.with_extension(format!("db.pre-restore-{}", now()));
        std::fs::rename(target, &a)?;
        for ext in ["db-wal", "db-shm"] {
            let side = target.with_extension(ext);
            if side.exists() {
                std::fs::rename(&side, format!("{}-{}", a.display(), ext))?;
            }
        }
        aside = Some(a);
    }
    std::fs::copy(from, target)?;
    // Bring the restored database up to this binary's schema.
    let pool = connect(target).await?;
    migrate(&pool, target).await?;
    pool.close().await;
    Ok(aside)
}

pub fn now() -> i64 {
    notekpr_core::now_ms()
}

pub fn sha256(data: &[u8]) -> Vec<u8> {
    Sha256::digest(data).to_vec()
}

fn random<const N: usize>() -> [u8; N] {
    notekpr_core::crypto::random_bytes::<N>()
}

/// New opaque bearer secret. Returns `(secret, sha256(secret))`; only the hash is stored.
pub fn new_secret(prefix: &str) -> (String, Vec<u8>) {
    let s = format!(
        "{prefix}{}",
        data_encoding::BASE64URL_NOPAD.encode(&random::<32>())
    );
    let h = sha256(s.as_bytes());
    (s, h)
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// RFC 8628 §6.1: short, unambiguous, consonants only; every character
/// equally likely (lookups are rate-limited and codes expire).
pub fn new_user_code() -> String {
    const ALPHABET: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ";
    // Accept only bytes below the largest multiple of the alphabet size.
    let limit = 256 - 256 % ALPHABET.len();
    let mut chars = String::with_capacity(9);
    while chars.len() < 8 {
        for b in random::<16>() {
            if (b as usize) < limit && chars.len() < 8 {
                chars.push(ALPHABET[b as usize % ALPHABET.len()] as char);
            }
        }
    }
    format!("{}-{}", &chars[..4], &chars[4..])
}

/// Identifiers chosen by clients (vault, object, device, attachment ids).
pub fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Best-effort audit entry (see [`crate::repo::audit::record`]).
pub use crate::repo::audit::record as audit;

/// Readiness probe: can the database answer a query?
pub async fn ping(db: &Db) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(db)
        .await
        .is_ok()
}

#[cfg(test)]
mod user_code_tests {
    #[test]
    fn user_codes_use_the_whole_alphabet_evenly_and_keep_their_shape() {
        let mut counts = std::collections::HashMap::new();
        for _ in 0..2000 {
            let c = super::new_user_code();
            assert_eq!(c.len(), 9);
            assert_eq!(&c[4..5], "-");
            for ch in c.chars().filter(|c| *c != '-') {
                assert!("BCDFGHJKLMNPQRSTVWXZ".contains(ch));
                *counts.entry(ch).or_insert(0usize) += 1;
            }
        }
        // 16000 draws over 20 letters: about 800 each.
        assert_eq!(counts.len(), 20);
        assert!(
            counts.values().all(|n| (600..1000).contains(n)),
            "{counts:?}"
        );
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    /// A transaction SQLite ended itself (here behind sqlx's back, as an
    /// I/O error mid-transaction does) doesn't leave its connection refusing
    /// every later transaction.
    #[tokio::test]
    async fn a_transaction_sqlite_ended_leaves_no_connection_stuck() {
        let dir = tempfile::tempdir().unwrap();
        let db = connect(&dir.path().join("t.db")).await.unwrap();
        {
            let mut tx = db.begin_with("BEGIN IMMEDIATE").await.unwrap();
            sqlx::query("ROLLBACK").execute(&mut *tx).await.unwrap();
            // Dropped: sqlx's own rollback fails, there being none to end.
        }
        // Back in the pool, the only connection there.
        while db.num_idle() < db.size() as usize {
            tokio::task::yield_now().await;
        }
        assert_eq!(db.size(), 1);
        for _ in 0..3 {
            let tx = db.begin_with("BEGIN IMMEDIATE").await.unwrap();
            tx.commit().await.unwrap();
        }
    }
}

#[cfg(test)]
mod migration_tests;
