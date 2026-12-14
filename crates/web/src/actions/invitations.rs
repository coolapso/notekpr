//! Invitations to a vault or a note: sending, cancelling, accepting and
//! declining them.

use super::*;

// ------------------------------------------------------------------ invitations

/// Whom to invite (docs/protocol.md §5.6).
#[derive(Clone, Debug)]
pub enum InviteTo {
    /// Someone suggested: a person this one shares with already (or, with
    /// a searchable directory, anyone found by name).
    User(PublicUser),
    /// Anyone, by their full address.
    Email(String),
}

impl InviteTo {
    pub fn label(&self) -> String {
        match self {
            InviteTo::User(u) => u.display_name.clone(),
            InviteTo::Email(a) => a.trim().to_lowercase(),
        }
    }
}

/// Invite someone to the vault or, with `note`, to that note alone (which
/// starts being shared: it gets a fresh key; `with_comments`: its comments
/// so far go with it once they're in). They accept or decline; once they
/// accepted, an owner's app adds them.
pub async fn invite(
    vault: &str,
    note: Option<&str>,
    to: &InviteTo,
    role: Role,
    with_comments: bool,
) -> Result<(), String> {
    if let Some(n) = note {
        ensure_note_key(vault, n).await?;
    }
    let hybrid = step(state::pq::takes_hybrid)?;
    let req = step(|c| {
        let invitee = match to {
            InviteTo::User(u) => notekpr_core::invitation::Invitee::User(&u.id),
            InviteTo::Email(a) => notekpr_core::invitation::Invitee::Email(a),
        };
        notekpr_sync::members::invitation(
            c.account.as_ref()?,
            &c.user_id,
            vault,
            note,
            invitee,
            role,
            with_comments,
            util::now_ms(),
            hybrid,
        )
    })
    .ok_or("That isn't an e-mail address.")?;
    api::post::<_, SentInvitation>(&format!("/vaults/{vault}/invitations"), &req)
        .await
        .map_err(|e| e.message)?;
    state::refresh_invitations().await;
    success(format!(
        "Invited {}. They get access once they accept.",
        to.label()
    ));
    Ok(())
}

/// Cancel an invitation to a vault one owns (or to one of its notes).
pub async fn cancel_invitation(vault: &str, id: &str) {
    if let Err(e) = api::delete(&format!("/vaults/{vault}/invitations/{id}")).await {
        error(e.message);
    }
    state::refresh_invitations().await;
}

/// Accept an invitation, signed with our key — the key its owners' apps
/// give us the vault's (or the note's) key under. Its inviter's key is
/// trusted from now on, as when sharing with someone the first time.
pub async fn accept_invitation(inv: &ReceivedInvitation) {
    let hybrid = match step(state::pq::takes_hybrid) {
        Ok(h) => h,
        Err(e) => {
            error(e);
            return;
        }
    };
    // Ours on the server before an acceptance with a second half.
    if hybrid && let Err(e) = state::pq::publish().await {
        error(e);
        return;
    }
    // The inviter's post-quantum keys, if pinned: a second half of their
    // signature must check out with them (#79).
    let inviter_pq = state::pq::pinned_keys(&inv.from).await;
    let signature = step(|c| {
        let key = inv.verified_inviter(inviter_pq.as_ref())?;
        let pinned = c.prefs.pins.get(&inv.from.id).cloned();
        let sig = notekpr_sync::members::acceptance(
            c.account.as_ref()?,
            &c.user_id,
            inv,
            pinned.as_deref(),
            inviter_pq.as_ref(),
            hybrid,
        )?;
        if engine::check_pin(&mut c.prefs.pins, &inv.from.id, &key.fingerprint()) == PinStatus::New
        {
            state::save_prefs(c);
        }
        Some(sig)
    });
    let Some((signature, pq_signature)) = signature else {
        error(format!(
            "This invitation isn't signed with the key {} had before: it can't be accepted. Ask them, and tell your administrator.",
            inv.from.display_name
        ));
        return;
    };
    match api::post::<_, ()>(
        &format!("/invitations/{}/accept", inv.id),
        &AcceptInvitationRequest {
            signature,
            pq_signature,
        },
    )
    .await
    {
        Ok(()) => info(format!(
            "Accepted. You're in as soon as {}'s app adds you — at once if they're online.",
            inv.from.display_name
        )),
        Err(e) => error(e.message),
    }
    state::refresh_invitations().await;
}

/// Decline an invitation: whoever sent it isn't told.
pub async fn decline_invitation(id: &str) {
    if let Err(e) = api::post_empty::<()>(&format!("/invitations/{id}/decline")).await {
        error(e.message);
    }
    state::refresh_invitations().await;
}
