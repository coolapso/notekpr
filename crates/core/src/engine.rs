//! Platform-independent client logic shared by the browser app, the CLI and
//! the agent gateway. No I/O happens here: callers move the
//! request/response types over HTTP or WebSocket and feed results back in.

mod accounts;
mod replica;
mod sharing;
mod vault_keys;

pub use accounts::{
    AccountBootstrap, PinStatus, approve_device, bootstrap_account, bootstrap_agent,
    check_approved_account, check_pin, new_device, pq_keys, published_account, rotate_recovery,
    upgrade_device, verification_code,
};
pub use replica::{
    Applied, COMPACT_AFTER, Deferred, DrawingPointer, Pending, Presence, VaultReplica, missing_key,
};
pub use sharing::{
    ObjectMeta, adopt_document_key, grant_signer, new_document_key, object_keyring_for_member,
    object_keyring_for_recipient, object_keyrings, object_share_envelope, rotate_object_key,
    start_sharing, start_sharing_keyed,
};
pub use vault_keys::{
    keyring_from_response, missing_grants, new_vault, note_keys_to_reseal, reseal_note_keys,
    reseal_vault_keys, rotate, rotate_with_notes, share_envelope, share_from, shared_objects,
    vault_keys_to_reseal,
};

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::comments::CommentError;
use crate::crypto::CryptoError;
use crate::doc::{DocError, Picture};
use crate::keys::{AccountPq, AccountSecret, Recipient, VaultKeyring};
use crate::memberlog;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error(transparent)]
    Doc(#[from] DocError),
    #[error("{0}")]
    Invalid(String),
    /// Content whose author can't be confirmed (R3): refused, not applied.
    #[error(transparent)]
    Author(#[from] memberlog::AuthorError),
    /// A shared note's key without the owner's grant signature (yet): not
    /// used. The owner's app signs it the next time it opens the vault.
    #[error("the note's key isn't confirmed by its owner yet; they need to open the app once")]
    UnconfirmedKey,
    /// Someone whose post-quantum keys we pinned is shown without them (or
    /// with others): treated like a changed key, nothing is sealed to them
    /// (#77). Not with X25519 alone either: that's what a server hiding
    /// their keys would want.
    #[error("this person's post-quantum keys are missing or changed")]
    KemKeyMissing(String),
    #[error(transparent)]
    Comment(#[from] CommentError),
}

pub type Result<T> = std::result::Result<T, EngineError>;

/// Plaintext vault metadata (stored encrypted in `encrypted_meta`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct VaultMeta {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// A short text identifying the vault, usually one emoji
    /// ([`VaultMeta::set_icon`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// A small picture identifying the vault ([`Picture::VAULT`]), shown
    /// instead of `icon`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
}

impl VaultMeta {
    pub fn named(name: &str) -> Self {
        VaultMeta {
            name: name.to_string(),
            ..Default::default()
        }
    }

    /// Set the icon, or clear it with a blank one ([`crate::doc::clean_icon`]).
    pub fn set_icon(&mut self, icon: &str) -> Result<()> {
        self.icon = crate::doc::clean_icon(icon).map_err(EngineError::Invalid)?;
        Ok(())
    }

    pub fn encrypt(&self, ring: &VaultKeyring) -> Result<Vec<u8>> {
        Ok(ring.encrypt_meta(&serde_json::to_vec(self).expect("serializable"))?)
    }

    pub fn decrypt(ring: &VaultKeyring, ct: &[u8]) -> Result<Self> {
        let pt = ring.decrypt_meta(ct)?;
        serde_json::from_slice(&pt)
            .map_err(|e| EngineError::Invalid(format!("vault metadata: {e}")))
    }
}

// ---------------------------------------------------------------- whom keys are sealed to

/// The KEM keys keys are sealed to (#77): people's, each checked with their
/// pinned account key and pinned in turn (`notekpr_sync::pq`), by user id;
/// and the people pinned with one who are shown without it (or with
/// another), to whom nothing is sealed. Everyone else gets a version 1 box,
/// as before.
#[derive(Clone, Debug, Default)]
pub struct KemKeys {
    keys: BTreeMap<String, Vec<u8>>,
    /// Their post-quantum keys whole, where known (#79): what an owner's
    /// app writes into a membership log for them.
    pq: BTreeMap<String, AccountPq>,
    refused: BTreeSet<String>,
}

impl KemKeys {
    /// Nobody's (every box with X25519): a server not taking KEM keys yet.
    pub fn none() -> Self {
        Self::default()
    }

    /// Someone's KEM key, already checked with their pinned account key and
    /// pinned.
    pub fn insert(&mut self, user_id: &str, kem_public: Vec<u8>) {
        self.refused.remove(user_id);
        self.keys.insert(user_id.to_string(), kem_public);
    }

    /// Someone's post-quantum keys, already checked with their pinned
    /// account key and pinned: their KEM key is sealed to.
    pub fn insert_pq(&mut self, user_id: &str, pq: AccountPq) {
        self.insert(user_id, pq.kem_public.clone());
        self.pq.insert(user_id.to_string(), pq);
    }

    /// One's own (derived from the account secret: nothing to check).
    pub fn insert_own(&mut self, user_id: &str, account: &AccountSecret) {
        self.insert_pq(user_id, account.pq_public());
    }

    /// Someone's post-quantum keys, as checked ([`Self::insert_pq`]).
    pub fn pq(&self, user_id: &str) -> Option<&AccountPq> {
        self.pq.get(user_id)
    }

    /// Someone pinned with a KEM key who is shown without it, or with
    /// another: nothing is sealed to them.
    pub fn refuse(&mut self, user_id: &str) {
        self.keys.remove(user_id);
        self.pq.remove(user_id);
        self.refused.insert(user_id.to_string());
    }

    pub fn has(&self, user_id: &str) -> bool {
        self.keys.contains_key(user_id)
    }

    /// Whether nothing may be sealed to them ([`Self::refuse`]): apps leave
    /// them out as they do someone whose account key changed.
    pub fn refuses(&self, user_id: &str) -> bool {
        self.refused.contains(user_id)
    }

    /// Whom to seal a key for `user_id` to: their KEM key, else their X25519
    /// key — unless they're refused.
    pub fn recipient<'a>(&'a self, user_id: &str, x25519: &'a [u8; 32]) -> Result<Recipient<'a>> {
        if self.refused.contains(user_id) {
            return Err(EngineError::KemKeyMissing(user_id.to_string()));
        }
        Ok(match self.keys.get(user_id) {
            Some(kem) => Recipient::Kem(kem),
            None => Recipient::X25519(x25519),
        })
    }
}

#[cfg(test)]
mod tests;
