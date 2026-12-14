//! Invitations to a vault or a single note (docs/protocol.md §5.6).
//!
//! Sharing with someone is an invitation: they accept it, then an owner's
//! app adds them — wraps the vault's (or the note's) key to their account
//! key and signs them into the membership log. The server keeps the
//! invitations, but it can't make one, nor accept one for somebody:
//!
//! * the owner who invites signs it ([`sign`]): the vault, the note, whom
//!   (an account, or an e-mail address as typed), the role and when;
//! * the person invited signs their acceptance ([`sign_acceptance`]) with
//!   their account key — the key the owner's app then wraps to.
//!
//! An owner's app adds someone only after [`check_accepted`]: the
//! invitation signed by someone the vault's verified log has as an owner,
//! with the key it pinned for them, not older than [`MAX_AGE_MS`], accepted
//! by that very account (one invited by account) with a key that verifies
//! and that the app hasn't pinned differently.
//!
//! Both signatures are hybrid (#79): an ML-DSA-87 half over the same
//! statement beside the Ed25519 one. An owner's app requires both halves of
//! the invitation where the log has the inviter's post-quantum keys, and of
//! the acceptance with the person's own (which then go into the log).
//!
//! The signed bytes are `crypto::statement`s, never JSON.

use crate::crypto;
use crate::keys::{self, AccountPq, AccountPublic, AccountSecret, HybridSignature};
use crate::memberlog::LogState;
use crate::protocol::{PublicUser, ReceivedInvitation, Role, SentInvitation};

const INVITE_DOMAIN: &str = "notekpr/v1/sig/invitation";
const ACCEPT_DOMAIN: &str = "notekpr/v1/sig/invitation-accept";

const DAY_MS: i64 = 24 * 3600 * 1000;

/// The most days an instance may let an invitation wait.
pub const MAX_DAYS: u32 = 90;

/// The oldest invitation an owner's app still completes: whatever the
/// server says of its expiry, it can't bring back one cancelled long ago.
pub const MAX_AGE_MS: i64 = MAX_DAYS as i64 * DAY_MS;

/// How far an invitation's time may be from the server's (clocks differ).
pub const CLOCK_SKEW_MS: i64 = DAY_MS;

/// Whom an invitation is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invitee<'a> {
    /// An account the inviter knows (they share with them already, or found
    /// them in the directory).
    User(&'a str),
    /// Whoever has this address, as [`normalize_email`] makes it.
    Email(&'a str),
}

impl Invitee<'_> {
    fn parts(&self) -> [&[u8]; 2] {
        match self {
            Invitee::User(id) => [b"user", id.as_bytes()],
            Invitee::Email(a) => [b"email", a.as_bytes()],
        }
    }
}

/// An e-mail address as invitations keep it: trimmed and lowercased, or
/// `None` if it isn't one (one `@`, something on both sides, no spaces, at
/// most 254 characters).
pub fn normalize_email(s: &str) -> Option<String> {
    let a = s.trim().to_lowercase();
    let (local, domain) = a.split_once('@')?;
    let ok = !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && a.len() <= 254
        && !a.chars().any(|c| c.is_whitespace() || c.is_control());
    ok.then_some(a)
}

/// What an invitation says, as its inviter signs it.
#[derive(Clone, Copy, Debug)]
pub struct Terms<'a> {
    pub id: &'a str,
    pub vault_id: &'a str,
    /// A single note; `None`: the vault.
    pub object_id: Option<&'a str>,
    pub invited_by: &'a str,
    pub invitee: Invitee<'a>,
    pub role: &'a Role,
    /// When the inviter's app made it (ms).
    pub created_at: i64,
    /// A note's comments so far go with it, to everyone it is shared with
    /// (docs/comments.md §5): the owner's app that adds them carries them.
    pub with_comments: bool,
}

impl Terms<'_> {
    fn parts(&self) -> Vec<&[u8]> {
        let [kind, whom] = self.invitee.parts();
        let (what, object): (&[u8], &[u8]) = match self.object_id {
            Some(o) => (b"note", o.as_bytes()),
            None => (b"vault", b""),
        };
        let comments: &[u8] = if self.with_comments {
            b"with comments"
        } else {
            b""
        };
        vec![
            self.id.as_bytes(),
            self.vault_id.as_bytes(),
            what,
            object,
            self.invited_by.as_bytes(),
            kind,
            whom,
            self.role.as_str().as_bytes(),
            comments,
        ]
    }

    fn statement(&self) -> Vec<u8> {
        let at = self.created_at.to_be_bytes();
        let mut parts = self.parts();
        parts.push(&at);
        crypto::statement(INVITE_DOMAIN, &parts)
    }

    fn acceptance(&self, user_id: &str) -> Vec<u8> {
        let at = self.created_at.to_be_bytes();
        let mut parts = self.parts();
        parts.push(&at);
        parts.push(user_id.as_bytes());
        crypto::statement(ACCEPT_DOMAIN, &parts)
    }
}

/// The inviting owner's signature.
pub fn sign(inviter: &AccountSecret, terms: &Terms) -> Vec<u8> {
    inviter.sign(&terms.statement()).to_vec()
}

/// [`sign`] with both halves (#79).
pub fn sign_hybrid(inviter: &AccountSecret, terms: &Terms) -> HybridSignature {
    inviter.sign_hybrid(&terms.statement())
}

/// Check the inviter's signature with their account key and, where the
/// verifier knows it, their ML-DSA key (`ml_dsa`): then both halves are
/// required (`keys::verify_hybrid`).
pub fn verify(
    inviter: &AccountPublic,
    ml_dsa: Option<&[u8]>,
    terms: &Terms,
    signature: &[u8],
    pq_signature: Option<&[u8]>,
) -> bool {
    keys::verify_hybrid(inviter, ml_dsa, &terms.statement(), signature, pq_signature).is_ok()
}

/// The invited person's signature on accepting, as `user_id`.
pub fn sign_acceptance(account: &AccountSecret, terms: &Terms, user_id: &str) -> Vec<u8> {
    account.sign(&terms.acceptance(user_id)).to_vec()
}

/// [`sign_acceptance`] with both halves (#79).
pub fn sign_acceptance_hybrid(
    account: &AccountSecret,
    terms: &Terms,
    user_id: &str,
) -> HybridSignature {
    account.sign_hybrid(&terms.acceptance(user_id))
}

/// Check an acceptance as [`verify`] checks an invitation.
pub fn verify_acceptance(
    account: &AccountPublic,
    ml_dsa: Option<&[u8]>,
    terms: &Terms,
    user_id: &str,
    signature: &[u8],
    pq_signature: Option<&[u8]>,
) -> bool {
    keys::verify_hybrid(
        account,
        ml_dsa,
        &terms.acceptance(user_id),
        signature,
        pq_signature,
    )
    .is_ok()
}

impl SentInvitation {
    /// Its terms, as signed. `None` if it names nobody (or both kinds).
    pub fn terms(&self) -> Option<Terms<'_>> {
        Some(Terms {
            id: &self.id,
            vault_id: &self.vault_id,
            object_id: self.object_id.as_deref(),
            invited_by: &self.invited_by,
            invitee: invitee(
                self.user.as_ref().map(|u| u.id.as_str()),
                self.email.as_deref(),
            )?,
            role: &self.role,
            created_at: self.created_at,
            with_comments: self.with_comments,
        })
    }
}

impl ReceivedInvitation {
    /// Its terms, as signed. `None` if it names nobody (or both kinds).
    pub fn terms(&self) -> Option<Terms<'_>> {
        Some(Terms {
            id: &self.id,
            vault_id: &self.vault_id,
            object_id: self.object_id.as_deref(),
            invited_by: &self.from.id,
            invitee: invitee(self.user_id.as_deref(), self.email.as_deref())?,
            role: &self.role,
            created_at: self.created_at,
            with_comments: self.with_comments,
        })
    }

    /// The inviter's key, if their invitation verifies with it (their
    /// self-signed account key). Apps also check it against the key they
    /// pinned for them, if any. With the inviter's post-quantum keys
    /// (`pq`: as the app pinned them, #79), a second half the invitation
    /// carries must verify with them; one it lacks is still accepted (an
    /// invitation from before; refused once #84 is done).
    pub fn verified_inviter(&self, pq: Option<&AccountPq>) -> Option<AccountPublic> {
        let key = self.from.account_key.as_ref()?;
        if key.user_id != self.from.id {
            return None;
        }
        let key = key.verify().ok()?;
        let ml_dsa = pq
            .filter(|_| self.pq_signature.is_some())
            .map(|p| p.ml_dsa_public.as_slice());
        let terms = self.terms()?;
        verify(
            &key,
            ml_dsa,
            &terms,
            &self.signature,
            self.pq_signature.as_deref(),
        )
        .then_some(key)
    }
}

fn invitee<'a>(user: Option<&'a str>, email: Option<&'a str>) -> Option<Invitee<'a>> {
    match (user, email) {
        (Some(u), None) => Some(Invitee::User(u)),
        (None, Some(e)) => Some(Invitee::Email(e)),
        _ => None,
    }
}

/// Why an owner's app doesn't add someone who accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotAdded {
    /// Not accepted (yet).
    NotAccepted,
    /// For another vault than the log's.
    OtherVault,
    /// Names nobody, or both an account and an address.
    Malformed,
    /// Its inviter isn't an owner in the log (any more), or has no keys there.
    NotAnOwner,
    /// Its signature doesn't verify with the key the log pinned for its
    /// inviter.
    BadSignature,
    /// Older than [`MAX_AGE_MS`], or from the future.
    TooOld,
    /// Accepted by someone else than the account it invited.
    WrongPerson,
    /// The account that accepted has no key, or one that doesn't verify.
    BadKey,
    /// Their acceptance doesn't verify with their key.
    BadAcceptance,
    /// Their key isn't the one the app pinned for them: the owner compares
    /// fingerprints with them first.
    KeyChanged,
    /// A role invitations can't give (owners are made from members; notes
    /// are shared as editor or viewer), or one this release doesn't know.
    BadRole,
}

impl std::fmt::Display for NotAdded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            NotAdded::NotAccepted => "not accepted yet",
            NotAdded::OtherVault => "for another vault",
            NotAdded::Malformed => "malformed",
            NotAdded::NotAnOwner => "its inviter is no owner of the vault",
            NotAdded::BadSignature => "its signature doesn't verify",
            NotAdded::TooOld => "too old",
            NotAdded::WrongPerson => "accepted by someone it wasn't for",
            NotAdded::BadKey => "the account key of who accepted doesn't verify",
            NotAdded::BadAcceptance => "the acceptance isn't signed by who accepted",
            NotAdded::KeyChanged => "their key changed since it was pinned",
            NotAdded::BadRole => "a role invitations don't give",
        })
    }
}

/// Whether an invitation made at `created_at` (signed, but whatever its
/// signer chose) may still be completed at `now`: at most [`MAX_AGE_MS`]
/// old, and not from the future. Without overflowing for any time.
pub fn in_time(created_at: i64, now: i64) -> bool {
    created_at <= now.saturating_add(CLOCK_SKEW_MS) && now.saturating_sub(created_at) <= MAX_AGE_MS
}

/// May an owner's app add whoever accepted `inv`, on the vault's log as
/// verified just now, at `now` (ms)? `pinned`: the fingerprint the app
/// pinned for the person who accepted, if any; `accepter_pq`: their
/// post-quantum keys, as the app checked them (#79: the log's for them, or
/// the server's checked with their account key and pin). Both halves of
/// the invitation are required where the log has its inviter's
/// post-quantum keys, and of the acceptance with `accepter_pq`. Gives who
/// accepted and the key to wrap to (to pin, if nothing was).
pub fn check_accepted<'a>(
    log: &LogState,
    inv: &'a SentInvitation,
    now: i64,
    pinned: Option<&str>,
    accepter_pq: Option<&AccountPq>,
) -> Result<(&'a PublicUser, AccountPublic), NotAdded> {
    let accepted = inv.accepted.as_ref().ok_or(NotAdded::NotAccepted)?;
    if inv.vault_id != log.vault_id {
        return Err(NotAdded::OtherVault);
    }
    let terms = inv.terms().ok_or(NotAdded::Malformed)?;
    let role_ok = match inv.object_id {
        None => matches!(inv.role, Role::Admin | Role::Editor | Role::Viewer),
        Some(_) => matches!(inv.role, Role::Editor | Role::Viewer),
    };
    if !role_ok {
        return Err(NotAdded::BadRole);
    }
    let inviter = log
        .member(&inv.invited_by)
        .filter(|m| m.role == Role::Owner)
        .and_then(|m| m.public().ok().flatten())
        .ok_or(NotAdded::NotAnOwner)?;
    let inviter_ml_dsa = log.pq(&inv.invited_by).map(|p| p.ml_dsa_public.as_slice());
    if !verify(
        &inviter,
        inviter_ml_dsa,
        &terms,
        &inv.signature,
        inv.pq_signature.as_deref(),
    ) {
        return Err(NotAdded::BadSignature);
    }
    if !in_time(inv.created_at, now) {
        return Err(NotAdded::TooOld);
    }
    let user = &accepted.user;
    if let Invitee::User(id) = terms.invitee
        && id != user.id
    {
        return Err(NotAdded::WrongPerson);
    }
    let key = user
        .account_key
        .as_ref()
        .filter(|k| k.user_id == user.id)
        .ok_or(NotAdded::BadKey)?
        .verify()
        .map_err(|_| NotAdded::BadKey)?;
    if !verify_acceptance(
        &key,
        accepter_pq.map(|p| p.ml_dsa_public.as_slice()),
        &terms,
        &user.id,
        &accepted.signature,
        accepted.pq_signature.as_deref(),
    ) {
        return Err(NotAdded::BadAcceptance);
    }
    if pinned.is_some_and(|p| p != key.fingerprint()) {
        return Err(NotAdded::KeyChanged);
    }
    Ok((user, key))
}

#[cfg(test)]
mod tests;
