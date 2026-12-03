//! Service administration: accounts, usage statistics, vaults' storage
//! limits, the instance settings (`instance.rs`) and admin clients
//! (`admin_clients.rs`). Administrators — people with the admin role, and
//! admin clients, each limited to its scopes ([`Admin`]) — gain no access to
//! any vault or its keys: of a vault they see its id, owner and size.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use notekpr_core::protocol::{
    AdminClientInfo, AdminPublicLink, AdminScope, AdminSettings, AdminStats, AdminUpdateUser,
    AdminUpdateVault, AdminUser, AdminVault, Allowance, CreateAdminClient, CreatedAdminToken,
    InstanceSettingsUpdate, ObjectEventKind, PrincipalKind, UpdateAdminClient, UserEventKind,
};
use serde::Deserialize;

use crate::admin_clients;
use crate::apps::OLDEST_APP_VERSION;
use crate::auth::Admin;
use crate::db;
use crate::error::{AppError, AppResult, bad, forbidden};
use crate::hub::{Control, VaultEvent};
use crate::person_limits;
use crate::repo;
use crate::routes::me::notify_user;
use crate::state::AppState;
use crate::sync::storage_changed;

#[derive(Deserialize)]
pub struct UsersQuery {
    /// Only the account with this e-mail address (any case).
    email: Option<String>,
    /// Only the account signing in with this OIDC identity, written as in
    /// `NOTEKPR_ADMINS`: `issuer|subject`, or `dev:<name>` in development mode.
    identity: Option<String>,
    /// Only people the limits per person refused, or who were suspended, in
    /// the last 24 hours: the most refused first.
    #[serde(default)]
    limited: bool,
}

/// An audit entry by an administrator (the admin client's name in its details).
async fn audit(
    state: &AppState,
    admin: &Admin,
    user_id: Option<&str>,
    action: &str,
    target: Option<&str>,
    mut details: serde_json::Value,
) {
    if let (Some(name), Some(d)) = (admin.client_name(), details.as_object_mut()) {
        d.insert("admin_client".into(), name.into());
    }
    db::audit(
        &state.db,
        Some(admin.actor_id()),
        user_id,
        None,
        action,
        target,
        details,
    )
    .await;
}

pub async fn users(
    State(state): State<AppState>,
    admin: Admin,
    Query(q): Query<UsersQuery>,
) -> AppResult<Json<Vec<AdminUser>>> {
    admin.require(AdminScope::Read)?;
    let identity = match q.identity.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(i) => Some(match i.strip_prefix("dev:") {
            Some(name) => (notekpr_core::protocol::DEV_ISSUER, name),
            None => i
                .split_once('|')
                .ok_or_else(|| bad("identity must be issuer|subject"))?,
        }),
    };
    let email = q.email.as_deref().map(str::trim).filter(|e| !e.is_empty());
    let mut users = repo::users::admin_list(&state.db, email, identity).await?;
    let people = state.instance.people();
    let now = db::now();
    for u in &mut users {
        u.refused = people.refused(&u.id);
    }
    if q.limited {
        let since = now - 24 * 3600 * 1000;
        users.retain(|u| u.refused.any() || u.suspended_until.is_some_and(|t| t > since));
        users.sort_by_key(|u| std::cmp::Reverse(u.refused.requests + u.refused.writes));
    }
    // Shown only while it lasts.
    for u in &mut users {
        u.suspended_until = u.suspended_until.filter(|t| *t > now);
    }
    Ok(Json(users))
}

pub async fn update_user(
    State(state): State<AppState>,
    admin: Admin,
    Path(id): Path<String>,
    Json(req): Json<AdminUpdateUser>,
) -> AppResult<Json<serde_json::Value>> {
    let allowances = req.vault_allowance.is_some()
        || req.agent_allowance.is_some()
        || req.quick_note_allowance.is_some()
        || req.quick_notes_storage_allowance.is_some()
        || req.rate_allowance.is_some()
        || req.write_allowance.is_some();
    if req.disabled.is_some() || allowances || req.suspended_until.is_some() {
        admin.require(AdminScope::Accounts)?;
    }
    if req.rate_allowance == Some(Allowance::Max(0)) {
        return Err(bad("rate_allowance is at least 1"));
    }
    if req.is_admin.is_some() {
        admin.require(AdminScope::Admins)?;
        if state.config.adminless {
            return Err(bad(
                "this instance has no administrators among its people (--adminless)",
            ));
        }
    }
    if let Admin::Person { who, .. } = &admin
        && id == who.user_id
        && (req.disabled == Some(true) || req.is_admin == Some(false))
    {
        return Err(bad("you cannot disable or demote yourself"));
    }
    if let Admin::Person { who, .. } = &admin
        && id == who.user_id
        && req.suspended_until.is_some_and(|t| t > db::now())
    {
        return Err(bad("you cannot suspend yourself"));
    }
    {
        let _w = state.write_lock.lock().await?;
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        let Some((kind, disabled)) = repo::users::kind_and_disabled(&mut *tx, &id).await? else {
            return Err(AppError::NotFound);
        };
        let person = PrincipalKind::parse(&kind) == Some(PrincipalKind::Human);
        if allowances && !person {
            return Err(bad(
                "only people have allowances; agents count for their owner",
            ));
        }
        if req.suspended_until.is_some() && !person {
            return Err(bad(
                "only people are suspended; agents are with their owner",
            ));
        }
        // Enabling an account counts against the accounts limit like a new one.
        if person && disabled && req.disabled == Some(false) {
            state.instance.check_new_person(&mut tx).await?;
        }
        if let Some(d) = req.disabled {
            repo::users::set_disabled(&mut *tx, &id, d).await?;
        }
        if let Some(a) = req.is_admin {
            repo::users::set_admin(&mut *tx, &id, a).await?;
        }
        if let Some(a) = req.vault_allowance {
            repo::users::set_vault_allowance(&mut *tx, &id, a).await?;
        }
        if let Some(a) = req.agent_allowance {
            repo::users::set_agent_allowance(&mut *tx, &id, a).await?;
        }
        if let Some(a) = req.quick_note_allowance {
            repo::users::set_quick_note_allowance(&mut *tx, &id, a).await?;
        }
        if let Some(a) = req.rate_allowance {
            repo::users::set_rate_allowance(&mut *tx, &id, a).await?;
        }
        if let Some(a) = req.write_allowance {
            repo::users::set_write_allowance(&mut *tx, &id, a).await?;
        }
        // Their quick notes may fill up or have room again.
        let mut quick_notes = None;
        if let Some(a) = req.quick_notes_storage_allowance {
            if let Some(q) = repo::vaults::quick_notes_of(&mut *tx, &id).await? {
                quick_notes = Some((state.instance.vault_full(&mut *tx, &q).await?, q));
            }
            repo::users::set_quick_notes_storage_allowance(&mut *tx, &id, a).await?;
        }
        // A disabled account's sessions end with it, and its agents stop
        // too (authentication checks the owner): their live connections
        // close right away. In this transaction, under the write lock: a
        // server taking over from this one can't miss it (`writer.rs`).
        let (mut sessions, mut agent_sessions) = (Vec::new(), Vec::new());
        if req.disabled == Some(true) {
            sessions = repo::sessions::revoke_for_user(&mut *tx, &id, db::now()).await?;
            agent_sessions = repo::sessions::unrevoked_of_agents(&mut *tx, &id).await?;
        }
        tx.commit().await?;
        for s in sessions {
            state.hub.control(&id, Control::SessionRevoked(s));
        }
        for (agent, s) in agent_sessions {
            state.hub.control(&agent, Control::SessionRevoked(s));
        }
        if let Some((was_full, q)) = quick_notes {
            storage_changed(&state, &q, was_full).await;
        }
    }
    // Their live connections (and their agents') count with the new limits
    // at once.
    if req.rate_allowance.is_some() || req.write_allowance.is_some() {
        let agents = repo::agents::ids(&state.db, &id).await?;
        for who in std::iter::once(id.clone()).chain(agents) {
            state.hub.control(&who, Control::LimitsChanged);
        }
    }
    if let Some(until) = req.suspended_until {
        let mut details = serde_json::json!({});
        if let (Some(name), Some(d)) = (admin.client_name(), details.as_object_mut()) {
            d.insert("admin_client".into(), name.into());
        }
        person_limits::suspend(&state, &id, until, Some((admin.actor_id(), details))).await?;
    }
    // Their apps reload their quick notes' limit.
    if req.quick_note_allowance.is_some() {
        notify_user(&state, &id, UserEventKind::VaultsChanged);
    }
    audit(
        &state,
        &admin,
        Some(&id),
        "admin.update_user",
        Some(&id),
        serde_json::json!({
            "disabled": req.disabled,
            "is_admin": req.is_admin,
            "vault_allowance": req.vault_allowance,
            "agent_allowance": req.agent_allowance,
            "quick_note_allowance": req.quick_note_allowance,
            "quick_notes_storage_allowance": req.quick_notes_storage_allowance,
            "rate_allowance": req.rate_allowance,
            "write_allowance": req.write_allowance,
            "suspended_until": req.suspended_until,
        }),
    )
    .await;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct VaultsQuery {
    /// Only the vault with this id (people find it in its settings).
    id: Option<String>,
    /// Only the vaults this account owns.
    owner: Option<String>,
}

/// Vaults by size, the largest first (at most `ADMIN_LIST_MAX`): their id,
/// owner and size, never a name or anything in them.
pub async fn vaults(
    State(state): State<AppState>,
    admin: Admin,
    Query(q): Query<VaultsQuery>,
) -> AppResult<Json<Vec<AdminVault>>> {
    admin.require(AdminScope::Read)?;
    Ok(Json(
        repo::vaults::admin_list(&state.db, given(&q.id), given(&q.owner)).await?,
    ))
}

/// A query parameter, unless empty.
fn given(s: &Option<String>) -> Option<&str> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// Give a vault its own storage limit or drawings limit (or the
/// instance's again). Its subscribers learn at once if that fills it or
/// makes room; its members' apps reload its drawings limit. Not someone's
/// quick notes (`404`): their limit is the person's (`update_user`).
pub async fn update_vault(
    State(state): State<AppState>,
    admin: Admin,
    Path(id): Path<String>,
    Json(req): Json<AdminUpdateVault>,
) -> AppResult<Json<serde_json::Value>> {
    admin.require(AdminScope::Accounts)?;
    if req.storage_allowance.is_none() && req.drawing_allowance.is_none() {
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    {
        let _w = state.write_lock.lock().await?;
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        let was_full = state.instance.vault_full(&mut *tx, &id).await?;
        if let Some(a) = req.storage_allowance
            && repo::vaults::set_storage_allowance(&mut *tx, &id, a).await? == 0
        {
            return Err(AppError::NotFound);
        }
        if let Some(a) = req.drawing_allowance
            && repo::vaults::set_drawing_allowance(&mut *tx, &id, a).await? == 0
        {
            return Err(AppError::NotFound);
        }
        tx.commit().await?;
        if req.storage_allowance.is_some() {
            storage_changed(&state, &id, was_full).await;
        }
    }
    // Drawings waiting for room may have it now.
    if req.drawing_allowance.is_some() {
        for member in repo::vaults::member_ids(&state.db, &id).await? {
            notify_user(&state, &member, UserEventKind::VaultsChanged);
        }
    }
    audit(
        &state,
        &admin,
        None,
        "admin.update_vault",
        Some(&id),
        serde_json::json!({
            "storage_allowance": req.storage_allowance,
            "drawing_allowance": req.drawing_allowance,
        }),
    )
    .await;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `GET /admin/public/{id}`: a public link someone reported (by the id in
/// its address; the apps never send the part after `#`): whose it is, never
/// what it says (docs/protocol.md §9).
pub async fn public_link(
    State(state): State<AppState>,
    admin: Admin,
    Path(id): Path<String>,
) -> AppResult<Json<AdminPublicLink>> {
    admin.require(AdminScope::Read)?;
    if !notekpr_core::public::valid_link_id(&id) {
        return Err(AppError::NotFound);
    }
    Ok(Json(
        repo::public::for_admin(&state.db, &id)
            .await?
            .ok_or(AppError::NotFound)?,
    ))
}

/// `DELETE /admin/public/{id}`: take a public link down — ended as when its
/// owner turns it off, and recorded in its vault's activity log.
pub async fn take_down_public_link(
    State(state): State<AppState>,
    admin: Admin,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    admin.require(AdminScope::Accounts)?;
    if !notekpr_core::public::valid_link_id(&id) {
        return Err(AppError::NotFound);
    }
    let l = {
        let _w = state.write_lock.lock().await?;
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        let l = repo::public::get(&mut *tx, &id)
            .await?
            .ok_or(AppError::NotFound)?;
        let was_full = state.instance.vault_full(&mut *tx, &l.vault_id).await?;
        repo::public::delete(&mut *tx, &id).await?;
        // For the vault's owners and admins: by an administrator, not
        // which one.
        db::audit(
            &mut *tx,
            None,
            None,
            Some(&l.vault_id),
            "public_link_taken_down",
            Some(&l.object_id),
            serde_json::json!({}),
        )
        .await;
        tx.commit().await?;
        storage_changed(&state, &l.vault_id, was_full).await;
        l
    };
    state.hub.publish(
        &l.vault_id,
        VaultEvent::Object {
            object_id: l.object_id.clone(),
            event: ObjectEventKind::PublicChanged,
        },
    );
    audit(
        &state,
        &admin,
        None,
        "admin.take_down_public_link",
        Some(&id),
        serde_json::json!({ "vault_id": l.vault_id }),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn stats(State(state): State<AppState>, admin: Admin) -> AppResult<Json<AdminStats>> {
    admin.require(AdminScope::Read)?;
    Ok(Json(repo::stats::admin_stats(&state.db).await?))
}

pub async fn settings(
    State(state): State<AppState>,
    admin: Admin,
) -> AppResult<Json<AdminSettings>> {
    admin.require(AdminScope::Read)?;
    let storage_bytes = crate::sync::check_storage(&state).await?;
    Ok(Json(AdminSettings {
        settings: state.instance.settings(),
        read_only: state.instance.read_only(),
        storage_bytes,
        storage_full: state.instance.storage_full(),
        build_oldest_app_version: OLDEST_APP_VERSION.to_string(),
    }))
}

pub async fn update_settings(
    State(state): State<AppState>,
    admin: Admin,
    Json(req): Json<InstanceSettingsUpdate>,
) -> AppResult<Json<AdminSettings>> {
    admin.require(AdminScope::Settings)?;
    // Under the write lock: once read-only mode is on, no write that began
    // before is still landing.
    let settings = {
        let _w = state.write_lock.lock().await?;
        let old = state.instance.settings();
        let was_full = state.instance.storage_full();
        let settings = state.instance.update(&state.db, &req).await?;
        // Public notes allowed again: copies may have gone stale meanwhile,
        // so each link shows nothing until its maker's apps put up a new
        // one (docs/protocol.md §5.7); they hear it from `public_changed`.
        if !old.public_notes && settings.public_notes {
            for (vault_id, object_id) in repo::public::forget_copies(&state.db).await? {
                state.hub.publish(
                    &vault_id,
                    VaultEvent::Object {
                        object_id,
                        event: ObjectEventKind::PublicChanged,
                    },
                );
            }
        }
        if state.instance.storage_full() != was_full {
            crate::sync::server_storage_changed(&state).await?;
        } else if !was_full {
            // Vaults on a default limit it fills or frees.
            for (vault_id, full) in state.instance.storage_flips(&state.db, &old).await? {
                state.hub.publish(&vault_id, VaultEvent::Storage { full });
            }
        }
        settings
    };
    tracing::info!(read_only = ?state.instance.read_only(), "instance settings changed");
    // Apps reload their quick notes' limit.
    if req.quick_notes_per_user.is_some() {
        for owner in repo::vaults::quick_notes_owners(&state.db).await? {
            notify_user(&state, &owner, UserEventKind::VaultsChanged);
        }
    }
    // And their vaults' drawings limit: drawings waiting for room may have
    // it now.
    if req.drawings_per_vault.is_some() {
        for member in repo::vaults::regular_members(&state.db).await? {
            notify_user(&state, &member, UserEventKind::VaultsChanged);
        }
    }
    audit(
        &state,
        &admin,
        None,
        "admin.update_settings",
        None,
        serde_json::json!({ "change": req }),
    )
    .await;
    Ok(Json(AdminSettings {
        settings,
        read_only: state.instance.read_only(),
        storage_bytes: repo::settings::used_bytes(&state.db).await?,
        storage_full: state.instance.storage_full(),
        build_oldest_app_version: OLDEST_APP_VERSION.to_string(),
    }))
}

// ------------------------------------------------------------ admin clients

pub async fn clients(
    State(state): State<AppState>,
    admin: Admin,
) -> AppResult<Json<Vec<AdminClientInfo>>> {
    admin.require(AdminScope::Read)?;
    Ok(Json(repo::admin_clients::list(&state.db).await?))
}

/// Managing a client takes the `clients` scope and every scope the client
/// has: nobody hands out, or takes from others, more than they have.
async fn manageable(state: &AppState, admin: &Admin, id: &str) -> AppResult<String> {
    admin.require(AdminScope::Clients)?;
    let (name, scopes) = repo::admin_clients::get(&state.db, id)
        .await?
        .ok_or(AppError::NotFound)?;
    if !admin.covers(&scopes) {
        return Err(forbidden("this admin client has scopes you don't have"));
    }
    Ok(name)
}

pub async fn create_client(
    State(state): State<AppState>,
    admin: Admin,
    Json(req): Json<CreateAdminClient>,
) -> AppResult<(StatusCode, Json<CreatedAdminToken>)> {
    admin.require(AdminScope::Clients)?;
    let scopes = admin_clients::normalize(&req.scopes);
    if !admin.covers(&scopes) {
        return Err(forbidden("you can't give scopes you don't have"));
    }
    let made = {
        let _w = state.write_lock.lock().await?;
        admin_clients::create(&state.db, &req.name, &scopes, Some(admin.actor_id())).await?
    };
    audit(
        &state,
        &admin,
        None,
        "admin.create_client",
        Some(&made.client.id),
        serde_json::json!({ "name": made.client.name, "scopes": scopes }),
    )
    .await;
    Ok((StatusCode::CREATED, Json(made)))
}

pub async fn update_client(
    State(state): State<AppState>,
    admin: Admin,
    Path(id): Path<String>,
    Json(req): Json<UpdateAdminClient>,
) -> AppResult<Json<AdminClientInfo>> {
    let name = manageable(&state, &admin, &id).await?;
    if let Some(scopes) = &req.scopes {
        let scopes = admin_clients::normalize(scopes);
        if !admin.covers(&scopes) {
            return Err(forbidden("you can't give scopes you don't have"));
        }
        repo::admin_clients::set_scopes(&state.db, &id, &scopes).await?;
        audit(
            &state,
            &admin,
            None,
            "admin.update_client",
            Some(&id),
            serde_json::json!({ "name": name, "scopes": scopes }),
        )
        .await;
    }
    Ok(Json(admin_clients::info(&state.db, &id).await?))
}

pub async fn delete_client(
    State(state): State<AppState>,
    admin: Admin,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    let name = manageable(&state, &admin, &id).await?;
    repo::admin_clients::delete(&state.db, &id).await?;
    audit(
        &state,
        &admin,
        None,
        "admin.delete_client",
        Some(&id),
        serde_json::json!({ "name": name }),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn create_token(
    State(state): State<AppState>,
    admin: Admin,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<CreatedAdminToken>)> {
    let name = manageable(&state, &admin, &id).await?;
    let made = admin_clients::new_token(&state.db, &id).await?;
    audit(
        &state,
        &admin,
        None,
        "admin.create_token",
        Some(&id),
        serde_json::json!({ "name": name }),
    )
    .await;
    Ok((StatusCode::CREATED, Json(made)))
}

pub async fn delete_token(
    State(state): State<AppState>,
    admin: Admin,
    Path((id, token_id)): Path<(String, String)>,
) -> AppResult<StatusCode> {
    let name = manageable(&state, &admin, &id).await?;
    if repo::admin_clients::delete_token(&state.db, &id, &token_id).await? == 0 {
        return Err(AppError::NotFound);
    }
    audit(
        &state,
        &admin,
        None,
        "admin.delete_token",
        Some(&id),
        serde_json::json!({ "name": name }),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}
