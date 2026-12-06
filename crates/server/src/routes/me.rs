//! The signed-in principal: profile, account keys, recovery envelope, private prefs.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use notekpr_core::crypto;
use notekpr_core::keys::AccountPublic;
use notekpr_core::protocol::{
    AccountPqKeys, AccountSetupRequest, AuditEntry, BindDeviceRequest, MeResponse, ObjectEventKind,
    PrefsBlob, PutPrefsRequest, RecoveryEnvelope, RecoveryUpdate, SessionInfo, UserEventKind,
    VaultEventKind,
};

use crate::auth::{self, Principal};
use crate::db;
use crate::error::{AppError, AppResult, bad, conflict, forbidden};
use crate::hub::{Control, VaultEvent};
use crate::repo;
use crate::routes::users::account_key;
use crate::state::AppState;

const MAX_PREFS_BYTES: usize = 512 * 1024;

/// Everything the caller can read, encrypted as stored, for offline
/// decryption with `notekpr recover` (see docs).
pub async fn export(
    State(state): State<AppState>,
    who: Principal,
) -> AppResult<Json<notekpr_core::protocol::EncryptedExport>> {
    Ok(Json(
        crate::export::user_export(&state.db, &state.blobs, &who.user_id).await?,
    ))
}

/// Delete one's own account (people; agents are deleted by their owner):
/// the vaults only they own go for everyone, with everything in them —
/// refused while other people are in one of those (`409`): it is made
/// someone else's too, or deleted, first. They leave the others, whose
/// owners' apps then renew the keys they held, as for notes shared with
/// them. Their agents go too. Signing in again makes
/// a new account.
pub async fn delete_account(
    State(state): State<AppState>,
    who: Principal,
) -> AppResult<StatusCode> {
    who.require_human()?;
    // Who to tell is read in the same transaction as the delete.
    let (owned, joined, notes, connections) = {
        let _w = state.write_lock.lock().await?;
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        let kept = repo::vaults::last_owner_of_shared(&mut *tx, &who.user_id).await?;
        if !kept.is_empty() {
            return Err(conflict(format!(
                "you are the last owner of {} vault(s) other people are in: make someone else an owner of each, or delete them, first",
                kept.len()
            )));
        }
        // Vaults they share ownership of stay, with the other owners.
        repo::vaults::hand_over_all(&mut *tx, &who.user_id).await?;
        let mut owned = Vec::new();
        for v in repo::vaults::ids_owned(&mut *tx, &who.user_id).await? {
            let members = repo::vaults::member_ids(&mut *tx, &v).await?;
            let recipients = repo::shares::in_vault(&mut *tx, &v).await?;
            owned.push((v, members, recipients));
        }
        // The person and their agents: what they belong to elsewhere, and
        // their connections to close.
        let mut holders = vec![who.user_id.clone()];
        holders.extend(repo::agents::ids(&mut *tx, &who.user_id).await?);
        let (mut joined, mut notes, mut connections) = (Vec::new(), Vec::new(), Vec::new());
        for h in &holders {
            for v in repo::vaults::ids_of_member(&mut *tx, h).await? {
                if !owned.iter().any(|(o, _, _)| *o == v) {
                    joined.push((h.clone(), v));
                }
            }
            for (v, o) in repo::shares::of_user(&mut *tx, h).await? {
                notes.push((h.clone(), v, o));
            }
            for s in repo::sessions::unrevoked_ids(&mut *tx, h).await? {
                connections.push((h.clone(), s));
            }
            // The keys they held are renewed by the owners' apps.
            repo::vaults::set_rotation_pending_for_holder(&mut *tx, h).await?;
            repo::shares::set_rotation_pending_for_holder(&mut *tx, h).await?;
        }
        repo::users::delete_person(&mut *tx, &who.user_id).await?;
        tx.commit().await?;
        (owned, joined, notes, connections)
    };
    for (v, members, recipients) in owned {
        for (u, o) in recipients {
            state.hub.control(&u, Control::RevokeObject(v.clone(), o));
            notify_user(&state, &u, UserEventKind::SharesChanged);
        }
        state
            .hub
            .publish(&v, VaultEvent::Event(VaultEventKind::Deleted));
        for m in members.into_iter().filter(|m| *m != who.user_id) {
            state.hub.control(&m, Control::RevokeVault(v.clone()));
            notify_user(&state, &m, UserEventKind::VaultsChanged);
        }
    }
    for (h, v) in joined {
        state.hub.control(&h, Control::RevokeVault(v.clone()));
        state
            .hub
            .publish(&v, VaultEvent::Event(VaultEventKind::MembersChanged));
    }
    for (h, v, o) in notes {
        state
            .hub
            .control(&h, Control::RevokeObject(v.clone(), o.clone()));
        crate::routes::shares::publish(&state, &v, &o, ObjectEventKind::SharesChanged);
    }
    for (h, s) in connections {
        state.hub.control(&h, Control::SessionRevoked(s));
    }
    // (No audit entry: the account it would name is gone.)
    tracing::info!("an account was deleted by its owner");
    Ok(StatusCode::NO_CONTENT)
}

pub async fn me(State(state): State<AppState>, who: Principal) -> AppResult<Json<MeResponse>> {
    let user = auth::user_info(&state, &who.user_id).await?;
    let key = account_key(&state.db, &who.user_id).await?;
    let has_recovery = repo::users::has_recovery(&state.db, &who.user_id).await?;
    let expires_at = repo::sessions::expires_at(&state.db, &who.session_id).await?;
    Ok(Json(MeResponse {
        user,
        account_key: key,
        has_recovery,
        session: SessionInfo {
            id: who.session_id,
            kind: who.session_kind,
            device_id: who.device_id,
            expires_at,
        },
    }))
}

fn key32(b: &[u8], what: &str) -> AppResult<[u8; 32]> {
    b.try_into()
        .map_err(|_| bad(format!("{what} must be 32 bytes")))
}

/// One-time account key setup. Humans also register their first device and a
/// recovery envelope; nothing here is readable by the server.
pub async fn setup_account_key(
    State(state): State<AppState>,
    who: Principal,
    Json(req): Json<AccountSetupRequest>,
) -> AppResult<StatusCode> {
    if req.key.user_id != who.user_id {
        return Err(bad("key belongs to a different user"));
    }
    if req.key.key_version != 1 {
        return Err(bad("initial key_version must be 1"));
    }
    let public = req
        .key
        .verify()
        .map_err(|_| bad("invalid account key signature"))?;
    if let Some(pq) = &req.pq_keys {
        check_pq_keys(pq, &who.user_id, &public)?;
    }
    if who.is_human() {
        if req
            .recovery_envelope
            .as_ref()
            .is_none_or(|r| r.is_empty() || r.len() > 4096)
        {
            return Err(bad("a recovery envelope is required"));
        }
        let Some(dev) = &req.device else {
            return Err(bad("the first device must be registered"));
        };
        if !db::valid_id(&dev.registration.device_id) {
            return Err(bad("invalid device id"));
        }
        let dev_pub = key32(&dev.registration.enc_public, "device key")?;
        if !super::wrapped_key_fits(&dev.account_envelope) {
            return Err(bad("invalid envelope"));
        }
        // A second half (#79) is checked with the post-quantum keys that
        // come with it.
        let ml_dsa = match (&dev.pq_signature, &req.pq_keys) {
            (None, _) => None,
            (Some(_), Some(pq)) => Some(pq.ml_dsa_public.as_slice()),
            (Some(_), None) => return Err(bad("publish your post-quantum keys first")),
        };
        match &dev.registration.kem_public {
            // A device with a KEM key is approved with it, and its box is
            // sealed to it (#77).
            Some(kem) => {
                public
                    .verify_device_approval_v2(
                        &who.user_id,
                        &dev.registration.device_id,
                        &dev_pub,
                        kem,
                        ml_dsa,
                        &dev.approval_signature,
                        dev.pq_signature.as_deref(),
                    )
                    .map_err(|_| bad("invalid device approval signature"))?;
                if crypto::hpke_version(&dev.account_envelope) != Ok(crypto::HPKE_VERSION_KEM) {
                    return Err(bad("the envelope must be sealed to the device's KEM key"));
                }
            }
            None => public
                .verify_device_approval(
                    &who.user_id,
                    &dev.registration.device_id,
                    &dev_pub,
                    ml_dsa,
                    &dev.approval_signature,
                    dev.pq_signature.as_deref(),
                )
                .map_err(|_| bad("invalid device approval signature"))?,
        }
    }
    let _w = state.write_lock.lock().await?;
    let now = db::now();
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    if repo::users::has_account_key(&mut *tx, &who.user_id).await? {
        return Err(conflict("account keys are already set up"));
    }
    repo::users::insert_account_key(&mut *tx, &req.key, req.recovery_envelope.as_deref(), now)
        .await?;
    if let Some(pq) = &req.pq_keys {
        // A new account: nothing stored before.
        repo::users::set_pq_keys(&mut tx, pq, now).await?;
    }
    if let Some(dev) = &req.device
        && who.is_human()
    {
        let kem_approval = dev
            .registration
            .kem_public
            .as_ref()
            .map(|_| dev.approval_signature.as_slice());
        insert_device(
            &mut tx,
            &who.user_id,
            &dev.registration,
            Some(&dev.account_envelope),
            kem_approval,
            now,
        )
        .await?;
        repo::sessions::bind_device(&mut *tx, &who.session_id, &dev.registration.device_id).await?;
    }
    tx.commit().await?;
    db::audit(
        &state.db,
        Some(&who.user_id),
        Some(&who.user_id),
        None,
        "account.keys_created",
        None,
        // Whether the approval had its second half (#79): until it's
        // required (#84), what tells whether apps send it.
        serde_json::json!({
            "hybrid": req.device.as_ref().is_some_and(|d| d.pq_signature.is_some())
        }),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

/// A device name as stored and shown: trimmed, no control characters, at
/// most 100 characters.
pub fn device_name(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect()
}

/// Register a device, active with `envelope` (and, for a device with a
/// KEM key, `kem_approval`: the approval covering it, already checked).
pub async fn insert_device(
    tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>,
    user_id: &str,
    reg: &notekpr_core::protocol::DeviceRegistration,
    envelope: Option<&[u8]>,
    kem_approval: Option<&[u8]>,
    now: i64,
) -> AppResult<()> {
    if reg.enc_public.len() != 32 {
        return Err(bad("device key must be 32 bytes"));
    }
    if let Some(kem) = &reg.kem_public {
        crypto::check_kem_public(kem).map_err(|_| bad("invalid KEM key"))?;
    }
    let name = device_name(&reg.name);
    let name = if name.is_empty() {
        "Unnamed device".to_string()
    } else {
        name
    };
    if repo::devices::insert(
        &mut **tx,
        &reg.device_id,
        user_id,
        &name,
        &reg.enc_public,
        reg.kem_public.as_deref(),
        envelope,
        kem_approval,
        now,
    )
    .await?
    {
        Ok(())
    } else {
        Err(conflict("device id already registered"))
    }
}

/// Check an account's post-quantum keys against its stored Ed25519 key
/// (every signature, the suite, the keys' form).
fn check_pq_keys(pq: &AccountPqKeys, user_id: &str, account: &AccountPublic) -> AppResult<()> {
    if pq.user_id != user_id {
        return Err(bad("keys belong to a different user"));
    }
    pq.verify(account)
        .map(|_| ())
        .map_err(|_| bad("invalid post-quantum keys or signatures"))
}

/// An account's post-quantum keys (#77, #78), published once by the first
/// of its apps that upgrades (people and agents). They're derived from the
/// account secret, so its apps always publish the same ones: those again
/// are taken, others refused (`409`).
pub async fn put_pq_keys(
    State(state): State<AppState>,
    who: Principal,
    Json(req): Json<AccountPqKeys>,
) -> AppResult<StatusCode> {
    let key = account_key(&state.db, &who.user_id)
        .await?
        .ok_or_else(|| conflict("set up account keys first"))?;
    let public = key
        .verify()
        .map_err(|e| AppError::Internal(anyhow::anyhow!("stored key invalid: {e}")))?;
    check_pq_keys(&req, &who.user_id, &public)?;
    {
        let _w = state.write_lock.lock().await?;
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        match repo::users::set_pq_keys(&mut tx, &req, db::now()).await? {
            repo::users::PqSet::Stored => tx.commit().await?,
            repo::users::PqSet::Same => return Ok(StatusCode::NO_CONTENT),
            repo::users::PqSet::Other => {
                return Err(conflict("other post-quantum keys are in place"));
            }
        }
    }
    db::audit(
        &state.db,
        Some(&who.user_id),
        Some(&who.user_id),
        None,
        "account.pq_keys",
        None,
        serde_json::json!({}),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_recovery(
    State(state): State<AppState>,
    who: Principal,
) -> AppResult<Json<RecoveryEnvelope>> {
    who.require_human()?;
    let env = repo::users::recovery_envelope(&state.db, &who.user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(Json(RecoveryEnvelope {
        recovery_envelope: env,
    }))
}

pub async fn put_recovery(
    State(state): State<AppState>,
    who: Principal,
    Json(req): Json<RecoveryUpdate>,
) -> AppResult<StatusCode> {
    who.require_human()?;
    if req.recovery_envelope.is_empty() || req.recovery_envelope.len() > 4096 {
        return Err(bad("invalid recovery envelope"));
    }
    let key = account_key(&state.db, &who.user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let public: AccountPublic = key
        .verify()
        .map_err(|e| AppError::Internal(anyhow::anyhow!("stored key invalid: {e}")))?;
    let ml_dsa = super::ml_dsa_if_signed(&state, &who.user_id, req.pq_signature.as_deref()).await?;
    let (ml_dsa, pq) = (ml_dsa.as_deref(), req.pq_signature.as_deref());
    match req.version {
        Some(v) => public.verify_recovery_update_v2(
            &who.user_id,
            v,
            &req.recovery_envelope,
            ml_dsa,
            &req.signature,
            pq,
        ),
        None => public.verify_recovery_update(
            &who.user_id,
            &req.recovery_envelope,
            ml_dsa,
            &req.signature,
            pq,
        ),
    }
    .map_err(|_| forbidden("invalid signature"))?;
    // Versions only go up: an older signed update can't be replayed.
    if req.version.is_some_and(|v| v > i64::MAX as u64)
        || !repo::users::set_recovery_envelope(
            &state.db,
            &who.user_id,
            &req.recovery_envelope,
            req.version,
            db::now(),
        )
        .await?
    {
        return Err(conflict(
            "a newer recovery key is in place; update the app or retry",
        ));
    }
    db::audit(
        &state.db,
        Some(&who.user_id),
        Some(&who.user_id),
        None,
        "account.recovery_rotated",
        None,
        serde_json::json!({ "hybrid": req.pq_signature.is_some() }),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_prefs(
    State(state): State<AppState>,
    who: Principal,
) -> AppResult<Json<PrefsBlob>> {
    Ok(Json(
        match repo::users::prefs(&state.db, &who.user_id).await? {
            Some((ciphertext, version)) => PrefsBlob {
                ciphertext: Some(ciphertext),
                version,
            },
            None => PrefsBlob {
                ciphertext: None,
                version: 0,
            },
        },
    ))
}

/// Optimistic concurrency: `expected_version` must match the stored version.
pub async fn put_prefs(
    State(state): State<AppState>,
    who: Principal,
    Json(req): Json<PutPrefsRequest>,
) -> AppResult<Json<PrefsBlob>> {
    if req.ciphertext.len() > MAX_PREFS_BYTES {
        return Err(AppError::TooLarge);
    }
    let _w = state.write_lock.lock().await?;
    let current = repo::users::prefs_version(&state.db, &who.user_id)
        .await?
        .unwrap_or(0);
    if current != req.expected_version {
        return Err(conflict("preferences were changed elsewhere"));
    }
    let version = current + 1;
    repo::users::put_prefs(&state.db, &who.user_id, &req.ciphertext, version, db::now()).await?;
    Ok(Json(PrefsBlob {
        ciphertext: Some(req.ciphertext),
        version,
    }))
}

/// Label the current session with the device it runs on (shown in device lists).
pub async fn bind_session_device(
    State(state): State<AppState>,
    who: Principal,
    Json(req): Json<BindDeviceRequest>,
) -> AppResult<StatusCode> {
    who.require_human()?;
    // One transaction: a device removed meanwhile has already had its
    // sessions revoked, so binding to it now would escape that.
    let _w = state.write_lock.lock().await?;
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    let owner = repo::devices::owner_unless_revoked(&mut *tx, &req.device_id).await?;
    if owner.as_deref() != Some(who.user_id.as_str()) {
        return Err(AppError::DeviceRevoked);
    }
    repo::sessions::bind_device(&mut *tx, &who.session_id, &req.device_id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn my_audit(
    State(state): State<AppState>,
    who: Principal,
) -> AppResult<Json<Vec<AuditEntry>>> {
    Ok(Json(repo::audit::for_user(&state.db, &who.user_id).await?))
}

pub fn notify_user(state: &AppState, user_id: &str, kind: UserEventKind) {
    state.hub.control(user_id, Control::User(kind));
}
