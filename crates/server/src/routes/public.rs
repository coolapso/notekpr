//! Public links (docs/protocol.md §5.7): a note anyone with its link reads,
//! as an encrypted copy the server can't read. Owners make and end links;
//! only the owner who made one puts up its copies and files; anyone reads
//! them, without signing in. (Administrators' take-downs: `admin.rs`.)

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use notekpr_core::protocol::{
    CreatePublicLink, ObjectEventKind, PublicCopyResponse, PublicCopyUpdate, PublicLinkInfo,
    PublicLinksResponse,
};
use notekpr_core::public as links;

use crate::access;
use crate::auth::Principal;
use crate::blobs::Stored;
use crate::db;
use crate::error::{AppError, AppResult, bad, conflict, forbidden};
use crate::repo;
use crate::routes::shares::{check_object, publish};
use crate::state::AppState;
use crate::sync::{self, storage_changed};

/// The largest `key_envelope` (64 bytes of keys, sealed).
const MAX_ENVELOPE_BYTES: usize = 256;
/// The most files one copy names.
const MAX_FILES: usize = 1000;

fn public_notes_on(state: &AppState) -> AppResult<()> {
    if state.instance.settings().public_notes {
        Ok(())
    } else {
        Err(forbidden("this server doesn't allow public notes"))
    }
}

/// `POST /vaults/{v}/objects/{o}/public`: an owner makes a note public.
pub async fn create(
    State(state): State<AppState>,
    who: Principal,
    Path((v, o)): Path<(String, String)>,
    Json(req): Json<CreatePublicLink>,
) -> AppResult<(StatusCode, Json<PublicLinkInfo>)> {
    who.require_human()?;
    check_object(&o)?;
    access::require_owner(&state.db, &v, &who.user_id).await?;
    access::require_shareable(&state.db, &v).await?;
    public_notes_on(&state)?;
    let vk: [u8; 32] = req
        .verify_key
        .as_slice()
        .try_into()
        .map_err(|_| bad("invalid verify_key"))?;
    if !links::valid_link_id(&req.id) || links::link_id(&vk) != req.id {
        return Err(bad("the link's id is derived from its verify_key"));
    }
    if req.key_envelope.is_empty() || req.key_envelope.len() > MAX_ENVELOPE_BYTES {
        return Err(bad("invalid key_envelope"));
    }
    let info = {
        let _w = state.write_lock.lock().await?;
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        access::require_owner(&mut *tx, &v, &who.user_id).await?;
        match repo::public::object_kind(&mut *tx, &v, &o).await? {
            Some((_, Some(_))) | None => return Err(AppError::NotFound),
            Some((kind, None)) if kind != "note" => {
                return Err(bad("only notes can be made public"));
            }
            Some(_) => {}
        }
        if repo::public::has_editors(&mut *tx, &v, &o, db::now()).await? {
            return Err(conflict(
                "a note shared on its own with someone who can edit it can't be public",
            ));
        }
        if repo::public::ended(&mut *tx, &req.id).await? {
            return Err(conflict("this link was used before: make a new one"));
        }
        let now = db::now();
        let new = repo::public::insert(
            &mut *tx,
            &req.id,
            &v,
            &o,
            &req.verify_key,
            &req.key_envelope,
            &who.user_id,
            now,
        )
        .await?;
        if !new {
            return Err(conflict("the note has a public link already"));
        }
        db::audit(
            &mut *tx,
            Some(&who.user_id),
            None,
            Some(&v),
            "public_link_made",
            Some(&o),
            serde_json::json!({}),
        )
        .await;
        let l = repo::public::get(&mut *tx, &req.id)
            .await?
            .ok_or(AppError::NotFound)?;
        let info = repo::public::info(&mut *tx, l, true).await?;
        tx.commit().await?;
        info
    };
    publish(&state, &v, &o, ObjectEventKind::PublicChanged);
    Ok((StatusCode::CREATED, Json(info)))
}

/// `DELETE /vaults/{v}/objects/{o}/public`: any owner turns it off.
pub async fn delete(
    State(state): State<AppState>,
    who: Principal,
    Path((v, o)): Path<(String, String)>,
) -> AppResult<StatusCode> {
    access::require_owner(&state.db, &v, &who.user_id).await?;
    {
        let _w = state.write_lock.lock().await?;
        let was_full = state.instance.vault_full(&state.db, &v).await?;
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        access::require_owner(&mut *tx, &v, &who.user_id).await?;
        let l = repo::public::of_note(&mut *tx, &v, &o)
            .await?
            .ok_or(AppError::NotFound)?;
        repo::public::delete(&mut *tx, &l.id).await?;
        db::audit(
            &mut *tx,
            Some(&who.user_id),
            None,
            Some(&v),
            "public_link_ended",
            Some(&o),
            serde_json::json!({}),
        )
        .await;
        tx.commit().await?;
        storage_changed(&state, &v, was_full).await;
    }
    publish(&state, &v, &o, ObjectEventKind::PublicChanged);
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /vaults/{v}/public`: the vault's public notes, for its members.
pub async fn list(
    State(state): State<AppState>,
    who: Principal,
    Path(v): Path<String>,
) -> AppResult<Json<PublicLinksResponse>> {
    access::member_role(&state.db, &v, &who.user_id).await?;
    let mut out = Vec::new();
    for l in repo::public::of_vault(&state.db, &v).await? {
        let maker = l.created_by == who.user_id;
        out.push(repo::public::info(&state.db, l, maker).await?);
    }
    Ok(Json(PublicLinksResponse { links: out }))
}

/// The link `id`, if `who` made it and is still an owner of its vault:
/// `404` for anyone outside the vault, `403` for its other members. `conn`:
/// the database, or a write's transaction (checked again there).
async fn made_by(
    conn: &mut sqlx::SqliteConnection,
    id: &str,
    who: &Principal,
) -> AppResult<repo::public::Link> {
    if !links::valid_link_id(id) {
        return Err(AppError::NotFound);
    }
    let l = repo::public::get(&mut *conn, id)
        .await?
        .ok_or(AppError::NotFound)?;
    let role = access::member_role(&mut *conn, &l.vault_id, &who.user_id).await?;
    if l.created_by != who.user_id || !role.can_manage() {
        return Err(forbidden("only whoever made the link puts up its copies"));
    }
    Ok(l)
}

/// [`made_by`], on a connection of its own.
async fn made_by_now(state: &AppState, id: &str, who: &Principal) -> AppResult<repo::public::Link> {
    let mut conn = state.db.acquire().await?;
    made_by(&mut conn, id, who).await
}

/// `PUT /public/{id}/files/{file}`: one of a copy's files, by its maker.
pub async fn put_file(
    State(state): State<AppState>,
    who: Principal,
    Path((id, file)): Path<(String, String)>,
    body: Bytes,
) -> AppResult<StatusCode> {
    if !links::valid_file_id(&file) {
        return Err(bad("invalid file id"));
    }
    if body.is_empty() {
        return Err(bad("empty file"));
    }
    if body.len() as u64 > state.instance.settings().max_attachment_bytes() + 1024 {
        return Err(AppError::TooLarge);
    }
    if links::file_id(&body) != file {
        return Err(bad("a file's id is the BLAKE3 hash of its bytes"));
    }
    let l = made_by_now(&state, &id, &who).await?;
    public_notes_on(&state)?;
    state.instance.require_room(&state.db, &l.vault_id).await?;
    let size = body.len() as u64;
    let staged = state
        .blobs
        .stage_public(&l.vault_id, &id, &file, body)
        .await?;
    let stored = {
        let _w = state.write_lock.lock().await?;
        // Re-checked under the write lock: the bytes may live outside the
        // database (as for attachments).
        let checked = async {
            made_by_now(&state, &id, &who).await?;
            state.instance.require_room(&state.db, &l.vault_id).await
        };
        match checked.await {
            Ok(()) => state.blobs.commit(&staged, &who.user_id).await,
            Err(e) => Err(e),
        }
    };
    if !matches!(stored, Ok(Stored::Created)) {
        state.blobs.discard(staged).await;
    }
    match stored? {
        Stored::AlreadyThere => Ok(StatusCode::OK),
        Stored::Created => {
            metrics::counter!("notekpr_public_file_bytes_total").increment(size);
            storage_changed(&state, &l.vault_id, false).await;
            Ok(StatusCode::CREATED)
        }
    }
}

/// `PUT /public/{id}/copy`: a new copy, by the link's maker.
pub async fn put_copy(
    State(state): State<AppState>,
    who: Principal,
    Path(id): Path<String>,
    Json(req): Json<PublicCopyUpdate>,
) -> AppResult<StatusCode> {
    let l = made_by_now(&state, &id, &who).await?;
    public_notes_on(&state)?;
    if req.copy.len() as u64 > state.instance.settings().max_snapshot_bytes() {
        return Err(AppError::TooLarge);
    }
    links::verify_copy(&id, &l.verify_key, &req.copy, &req.signature)
        .map_err(|_| bad("the copy's signature doesn't check out with the link's key"))?;
    let mut files = req.files.clone();
    files.sort();
    files.dedup();
    if files.len() > MAX_FILES || !files.iter().all(|f| links::valid_file_id(f)) {
        return Err(bad("invalid files"));
    }
    if req.covers_seq < 0 || req.covers_seq > sync::head_seq(&state.db, &l.vault_id).await? {
        return Err(bad("covers_seq is beyond the vault's log"));
    }
    state.instance.require_room(&state.db, &l.vault_id).await?;
    {
        let _w = state.write_lock.lock().await?;
        let was_full = state.instance.vault_full(&state.db, &l.vault_id).await?;
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        made_by(&mut tx, &id, &who).await?;
        let missing = repo::public::missing_files(&mut *tx, &id, &files).await?;
        if !missing.is_empty() {
            return Err(conflict(format!("files missing: {}", missing.join(", "))));
        }
        let now = db::now();
        if !repo::public::set_copy(
            &mut *tx,
            &id,
            &req.copy,
            &req.signature,
            req.covers_seq,
            now,
        )
        .await?
        {
            return Err(conflict("a copy covering more is stored: reload it"));
        }
        repo::public::delete_files_except(&mut *tx, &id, &files).await?;
        tx.commit().await?;
        storage_changed(&state, &l.vault_id, was_full).await;
    }
    publish(
        &state,
        &l.vault_id,
        &l.object_id,
        ObjectEventKind::PublicChanged,
    );
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /public/{id}`: the copy, for anyone with the link (no account).
pub async fn read(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<PublicCopyResponse>> {
    if !links::valid_link_id(&id) || !state.instance.settings().public_notes {
        return Err(AppError::NotFound);
    }
    let l = repo::public::get(&state.db, &id)
        .await?
        .ok_or(AppError::NotFound)?;
    let (copy, signature, updated_at) = repo::public::copy(&state.db, &id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(Json(PublicCopyResponse {
        id,
        verify_key: l.verify_key,
        copy,
        signature,
        updated_at,
    }))
}

/// `GET /public/{id}/files/{file}`: one of its files, for anyone.
pub async fn read_file(
    State(state): State<AppState>,
    Path((id, file)): Path<(String, String)>,
) -> AppResult<Response> {
    if !links::valid_link_id(&id)
        || !links::valid_file_id(&file)
        || !state.instance.settings().public_notes
    {
        return Err(AppError::NotFound);
    }
    let (size, body) = state.blobs.get_public(&id, &file).await?;
    let mut resp = body.into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment"),
    );
    // Named by its hash, so it never changes.
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400, immutable"),
    );
    Ok(resp)
}
