//! Device enrollment and removal.
//!
//! A new device registers its public key as *pending*. It becomes active once
//! someone holding the account secret (an existing device, or the new device
//! itself after entering the recovery key) uploads the account secret
//! encrypted to that device key, together with an account signature over the
//! device's id and public key. The server verifies that signature, so a
//! session alone (e.g. a stolen OIDC login) cannot enroll a device.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use notekpr_core::crypto;
use notekpr_core::protocol::{
    ActivateDeviceRequest, DeviceEnvelope, DeviceInfo, DeviceKemRequest, DeviceRegistration,
    RenameRequest, UserEventKind,
};

use crate::auth::Principal;
use crate::db;
use crate::error::{AppError, AppResult, bad, conflict, forbidden};
use crate::hub::Control;
use crate::repo;
use crate::routes::me::{insert_device, notify_user};
use crate::routes::users::account_key;
use crate::state::AppState;

pub async fn list(
    State(state): State<AppState>,
    who: Principal,
) -> AppResult<Json<Vec<DeviceInfo>>> {
    who.require_human()?;
    Ok(Json(
        repo::devices::list(&state.db, &who.user_id, who.device_id.as_deref()).await?,
    ))
}

pub async fn register(
    State(state): State<AppState>,
    who: Principal,
    Json(reg): Json<DeviceRegistration>,
) -> AppResult<StatusCode> {
    who.require_human()?;
    if !db::valid_id(&reg.device_id) {
        return Err(bad("invalid device id"));
    }
    if account_key(&state.db, &who.user_id).await?.is_none() {
        return Err(conflict("set up account keys first"));
    }
    let pending = repo::devices::count_pending(&state.db, &who.user_id).await?;
    if pending >= 10 {
        return Err(conflict(
            "too many pending devices; approve or remove some first",
        ));
    }
    {
        let _w = state.write_lock.lock().await?;
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        insert_device(&mut tx, &who.user_id, &reg, None, None, db::now()).await?;
        repo::sessions::bind_device(&mut *tx, &who.session_id, &reg.device_id).await?;
        tx.commit().await?;
    }
    db::audit(
        &state.db,
        Some(&who.user_id),
        Some(&who.user_id),
        None,
        "device.register",
        Some(&reg.device_id),
        serde_json::json!({ "name": super::me::device_name(&reg.name) }),
    )
    .await;
    notify_user(&state, &who.user_id, UserEventKind::DevicePending);
    Ok(StatusCode::CREATED)
}

pub async fn envelope(
    State(state): State<AppState>,
    who: Principal,
    Path(id): Path<String>,
) -> AppResult<Json<DeviceEnvelope>> {
    who.require_human()?;
    let (status, envelope) = repo::devices::envelope(&state.db, &id, &who.user_id)
        .await?
        .ok_or(AppError::DeviceRevoked)?;
    match status.as_str() {
        "active" => Ok(Json(DeviceEnvelope {
            account_envelope: envelope.ok_or_else(|| {
                AppError::Internal(anyhow::anyhow!("active device without an envelope"))
            })?,
        })),
        "pending" => Err(conflict("device is waiting for approval")),
        _ => Err(AppError::DeviceRevoked),
    }
}

pub async fn activate(
    State(state): State<AppState>,
    who: Principal,
    Path(id): Path<String>,
    Json(req): Json<ActivateDeviceRequest>,
) -> AppResult<StatusCode> {
    who.require_human()?;
    if !super::wrapped_key_fits(&req.account_envelope) {
        return Err(bad("invalid envelope"));
    }
    let key = account_key(&state.db, &who.user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let public = key
        .verify()
        .map_err(|e| AppError::Internal(anyhow::anyhow!("stored key invalid: {e}")))?;
    let ml_dsa = super::ml_dsa_if_signed(&state, &who.user_id, req.pq_signature.as_deref()).await?;
    let _w = state.write_lock.lock().await?;
    // Checked and activated in one transaction, so a removal in between
    // can't be undone by the activation.
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    let (status, dev_pub, kem_public) = repo::devices::public_key(&mut *tx, &id, &who.user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if status != "pending" {
        return Err(conflict("device is not pending"));
    }
    let dev_pub: [u8; 32] = dev_pub
        .as_slice()
        .try_into()
        .map_err(|_| bad("bad stored device key"))?;
    // A device with a KEM key is approved with it, and gets a box sealed
    // to it (#77).
    match &kem_public {
        Some(kem) => {
            public
                .verify_device_approval_v2(
                    &who.user_id,
                    &id,
                    &dev_pub,
                    kem,
                    ml_dsa.as_deref(),
                    &req.signature,
                    req.pq_signature.as_deref(),
                )
                .map_err(|_| forbidden("invalid device approval signature"))?;
            if crypto::hpke_version(&req.account_envelope) != Ok(crypto::HPKE_VERSION_KEM) {
                return Err(bad("the envelope must be sealed to the device's KEM key"));
            }
        }
        None => public
            .verify_device_approval(
                &who.user_id,
                &id,
                &dev_pub,
                ml_dsa.as_deref(),
                &req.signature,
                req.pq_signature.as_deref(),
            )
            .map_err(|_| forbidden("invalid device approval signature"))?,
    }
    let kem_approval = kem_public.as_ref().map(|_| req.signature.as_slice());
    repo::devices::activate(
        &mut *tx,
        &id,
        &req.account_envelope,
        kem_approval,
        db::now(),
    )
    .await?;
    tx.commit().await?;
    drop(_w);
    db::audit(
        &state.db,
        Some(&who.user_id),
        Some(&who.user_id),
        None,
        "device.activate",
        Some(&id),
        serde_json::json!({ "by_device": who.device_id, "hybrid": req.pq_signature.is_some() }),
    )
    .await;
    notify_user(&state, &who.user_id, UserEventKind::DevicesChanged);
    Ok(StatusCode::NO_CONTENT)
}

/// A device's own upgrade (#77): its KEM key, the account's approval
/// covering it, and the account secret sealed to it, together; the box
/// sealed with X25519 alone is gone with it. Only from the device itself (a
/// session bound to it): anyone else gets `404`. The same key again is
/// taken (a retry after a lost answer); another one isn't.
pub async fn upgrade_kem(
    State(state): State<AppState>,
    who: Principal,
    Path(id): Path<String>,
    Json(req): Json<DeviceKemRequest>,
) -> AppResult<StatusCode> {
    who.require_human()?;
    if who.device_id.as_deref() != Some(id.as_str()) {
        return Err(AppError::NotFound);
    }
    crypto::check_kem_public(&req.kem_public).map_err(|_| bad("invalid KEM key"))?;
    if crypto::hpke_version(&req.account_envelope) != Ok(crypto::HPKE_VERSION_KEM)
        || !super::wrapped_key_fits(&req.account_envelope)
    {
        return Err(bad("the envelope must be sealed to the device's KEM key"));
    }
    let key = account_key(&state.db, &who.user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let public = key
        .verify()
        .map_err(|e| AppError::Internal(anyhow::anyhow!("stored key invalid: {e}")))?;
    let ml_dsa = super::ml_dsa_if_signed(&state, &who.user_id, req.pq_signature.as_deref()).await?;
    {
        let _w = state.write_lock.lock().await?;
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        let (_, dev_pub, _) = repo::devices::public_key(&mut *tx, &id, &who.user_id)
            .await?
            .ok_or(AppError::NotFound)?;
        let dev_pub: [u8; 32] = dev_pub
            .as_slice()
            .try_into()
            .map_err(|_| bad("bad stored device key"))?;
        public
            .verify_device_approval_v2(
                &who.user_id,
                &id,
                &dev_pub,
                &req.kem_public,
                ml_dsa.as_deref(),
                &req.approval_signature,
                req.pq_signature.as_deref(),
            )
            .map_err(|_| forbidden("invalid device approval signature"))?;
        match repo::devices::set_kem(
            &mut tx,
            &id,
            &who.user_id,
            &req.kem_public,
            &req.approval_signature,
            &req.account_envelope,
        )
        .await?
        {
            repo::devices::KemSet::Done => {}
            repo::devices::KemSet::Other => {
                return Err(conflict("this device has another KEM key already"));
            }
            repo::devices::KemSet::NotActive => return Err(AppError::DeviceRevoked),
        }
        tx.commit().await?;
    }
    // The X25519 box it replaced is overwritten in the file
    // (`secure_delete`); the write-ahead log keeps it until a checkpoint.
    state.checkpoint_soon();
    db::audit(
        &state.db,
        Some(&who.user_id),
        Some(&who.user_id),
        None,
        "device.upgrade",
        Some(&id),
        serde_json::json!({ "hybrid": req.pq_signature.is_some() }),
    )
    .await;
    notify_user(&state, &who.user_id, UserEventKind::DevicesChanged);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn rename(
    State(state): State<AppState>,
    who: Principal,
    Path(id): Path<String>,
    Json(req): Json<RenameRequest>,
) -> AppResult<StatusCode> {
    who.require_human()?;
    let name: String = req
        .name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    if name.is_empty() {
        return Err(bad("name must not be empty"));
    }
    if repo::devices::rename(&state.db, &id, &who.user_id, &name).await? == 0 {
        return Err(AppError::NotFound);
    }
    notify_user(&state, &who.user_id, UserEventKind::DevicesChanged);
    Ok(StatusCode::NO_CONTENT)
}

/// Remove a device: deletes its key envelope and revokes all of its sessions.
/// Data the device already decrypted cannot be revoked; for a compromised
/// device, rotate the keys of shared vaults afterwards.
pub async fn revoke(
    State(state): State<AppState>,
    who: Principal,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    who.require_human()?;
    let now = db::now();
    // Under the write lock, with closing its connections: a server taking
    // over from this one can't miss it (`writer.rs`).
    {
        let _w = state.write_lock.lock().await?;
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        if repo::devices::revoke(&mut *tx, &id, &who.user_id, now).await? == 0 {
            return Err(AppError::NotFound);
        }
        let sessions = repo::sessions::revoke_for_device(&mut *tx, &id, now).await?;
        tx.commit().await?;
        for s in sessions {
            state.hub.control(&who.user_id, Control::SessionRevoked(s));
        }
    }
    // Its box of the account secret is overwritten (`secure_delete`); the
    // write-ahead log keeps it until a checkpoint.
    state.checkpoint_soon();
    db::audit(
        &state.db,
        Some(&who.user_id),
        Some(&who.user_id),
        None,
        "device.revoke",
        Some(&id),
        serde_json::json!({}),
    )
    .await;
    notify_user(&state, &who.user_id, UserEventKind::DevicesChanged);
    Ok(StatusCode::NO_CONTENT)
}
