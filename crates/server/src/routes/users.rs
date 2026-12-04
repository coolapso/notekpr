//! Finding people to share with and fetching their public keys.

use axum::Json;
use axum::extract::{Path, Query, State};
use notekpr_core::protocol::{AccountPqKeys, PublicAccountKey, PublicUser, UserDirectory};
use serde::Deserialize;

use crate::auth::Principal;
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::repo;
use crate::state::AppState;

pub async fn account_key(db: &Db, user_id: &str) -> AppResult<Option<PublicAccountKey>> {
    repo::users::account_key(db, user_id).await
}

pub async fn public_user(db: &Db, user_id: &str) -> AppResult<PublicUser> {
    repo::users::public(db, user_id)
        .await?
        .ok_or(AppError::NotFound)
}

#[derive(Deserialize)]
pub struct SearchQuery {
    q: String,
}

/// Whom the apps suggest when sharing: people the caller already shares a
/// vault or a note with (with the `search` directory: anyone) matching the
/// query, plus the caller's own agents. Anyone else is invited by their
/// full address (§5.6). Never lists vaults or any content.
pub async fn search(
    State(state): State<AppState>,
    who: Principal,
    Query(q): Query<SearchQuery>,
) -> AppResult<Json<Vec<PublicUser>>> {
    who.require_human()?;
    let term = q.q.trim().to_lowercase();
    if term.chars().count() < 2 {
        return Ok(Json(vec![]));
    }
    let like = format!(
        "{}%",
        term.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    // With each, whether to show their address: never to someone a note
    // is shared with, of the people of its vault (`search_known`).
    let found: Vec<(String, bool)> = match state.instance.settings().user_directory {
        UserDirectory::Search => repo::users::search(&state.db, &who.user_id, &term, &like)
            .await?
            .into_iter()
            .map(|id| (id, true))
            .collect(),
        UserDirectory::Private | UserDirectory::Other => {
            repo::users::search_known(&state.db, &who.user_id, &term, &like).await?
        }
    };
    let mut out = Vec::with_capacity(found.len());
    for (id, with_address) in found {
        let mut user = public_user(&state.db, &id).await?;
        if !with_address {
            user.email = None;
        }
        out.push(user);
    }
    Ok(Json(out))
}

/// Public profile and key of a user the caller may interact with: themselves,
/// anyone sharing a vault with them, their own agents, or (with the search
/// directory) any active human.
pub async fn get_user(
    State(state): State<AppState>,
    who: Principal,
    Path(id): Path<String>,
) -> AppResult<Json<PublicUser>> {
    let seen = visible(&state, &who, &id).await?;
    let mut user = public_user(&state.db, &id).await?;
    // People connected only through an individually shared note get the
    // name and key needed to work together, not the e-mail address.
    if !seen.with_address {
        user.email = None;
    }
    Ok(Json(user))
}

/// Someone's post-quantum keys (#77, #78), for whoever sees their account
/// key ([`get_user`]), or through an invitation they accepted to a vault
/// the caller owns (its owners' apps add them, sealing them its key);
/// `404` otherwise, and while they have none.
pub async fn pq_keys(
    State(state): State<AppState>,
    who: Principal,
    Path(id): Path<String>,
) -> AppResult<Json<AccountPqKeys>> {
    if visible(&state, &who, &id).await.is_err()
        && !repo::invitations::accepted_for_owner(&state.db, &who.user_id, &id, crate::db::now())
            .await?
    {
        return Err(AppError::NotFound);
    }
    Ok(Json(
        repo::users::pq_keys(&state.db, &id)
            .await?
            .ok_or(AppError::NotFound)?,
    ))
}

/// How the caller may see someone ([`visible`]).
struct Seen {
    /// Their e-mail address too.
    with_address: bool,
}

/// Whether the caller may see someone's profile and keys: themselves,
/// anyone sharing a vault or a note with them, their own agents, or (with
/// the search directory) any active human. `404` otherwise.
async fn visible(state: &AppState, who: &Principal, id: &str) -> AppResult<Seen> {
    let target = repo::users::principal(&state.db, id)
        .await?
        .ok_or(AppError::NotFound)?;
    let shares_vault = repo::users::share_a_vault(&state.db, &who.user_id, id).await?;
    // People connected through an individually shared note.
    let shares_note = repo::users::share_a_note(&state.db, &who.user_id, id).await?;
    let own_agent = target.owner_id.as_deref() == Some(who.user_id.as_str());
    let searchable = target.kind == "human"
        && !target.disabled
        && who.is_human()
        && state.instance.settings().user_directory == UserDirectory::Search;
    let allowed = id == who.user_id || shares_vault || shares_note || own_agent || searchable;
    if !allowed {
        return Err(AppError::NotFound);
    }
    Ok(Seen {
        with_address: id == who.user_id || shares_vault || own_agent || searchable,
    })
}
