use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use super::{EngineError, KemKeys, Result};
use crate::crypto::{CryptoError, Purpose};
use crate::doc::Picture;
use crate::keys::{
    self, AccountPq, AccountPublic, AccountSecret, VaultKey, VaultKeyring, wrap_vault_key,
};
use crate::memberlog;
use crate::protocol::*;
use crate::random_id;

// ---------------------------------------------------------------- shared notes

/// Plaintext metadata of an individually shared note (what recipients see,
/// since they cannot read the vault index).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct ObjectMeta {
    pub title: String,
    /// The note's icon (see [`crate::doc::Entry::icon`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Or its picture (see [`crate::doc::Entry::picture`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
}

impl ObjectMeta {
    pub fn titled(title: &str) -> Self {
        ObjectMeta {
            title: title.to_string(),
            icon: None,
            picture: None,
        }
    }

    /// What recipients see of a note's index entry.
    pub fn of(e: &crate::doc::Entry) -> Self {
        ObjectMeta {
            title: e.title().to_string(),
            icon: e.icon.clone(),
            picture: e.picture.clone(),
        }
    }

    pub fn encrypt(&self, doc_ring: &VaultKeyring, object_id: &str) -> Result<Vec<u8>> {
        Ok(doc_ring.encrypt(
            Purpose::ObjectMeta,
            object_id,
            &serde_json::to_vec(self).expect("serializable"),
        )?)
    }

    pub fn decrypt(doc_ring: &VaultKeyring, object_id: &str, ct: &[u8]) -> Result<Self> {
        let pt = doc_ring.decrypt(Purpose::ObjectMeta, object_id, ct)?;
        let mut m: Self = serde_json::from_slice(&pt)
            .map_err(|e| EngineError::Invalid(format!("note metadata: {e}")))?;
        // Any writer of the note sets it: only a valid one is shown.
        m.icon = m
            .icon
            .and_then(|i| crate::doc::clean_icon(&i).ok().flatten());
        m.picture = m.picture.filter(|p| p.fits(Picture::ENTRY));
        Ok(m)
    }
}

/// Document keyrings of a vault's shared notes, for vault members (from the
/// vault keys response). Notes whose keys cannot be unwrapped are skipped.
pub fn object_keyrings(
    vault_ring: &VaultKeyring,
    r: &VaultKeysResponse,
) -> HashMap<String, VaultKeyring> {
    let mut rings: HashMap<String, VaultKeyring> = HashMap::new();
    for e in &r.objects {
        if let Ok(k) =
            keys::unwrap_doc_key_for_vault(vault_ring, &e.object_id, e.epoch, &e.envelope)
        {
            rings
                .entry(e.object_id.clone())
                .or_insert_with(|| VaultKeyring::new(vault_ring.vault_id()))
                .insert(e.epoch, k);
        }
    }
    for (oid, ring) in rings.iter_mut() {
        let chain: BTreeMap<u32, Vec<u8>> = r
            .object_chain
            .iter()
            .filter(|c| &c.object_id == oid)
            .map(|c| (c.epoch, c.link.clone()))
            .collect();
        let _ = ring.fill_from_chain_with(&chain, &keys::object_scope(vault_ring.vault_id(), oid));
    }
    rings
}

/// A vault member's keyring of one note (from `GET …/objects/{o}/keys`):
/// `None` if the answer has no keys for members (older servers: reload the
/// whole vault's keys instead).
pub fn object_keyring_for_member(
    vault_ring: &VaultKeyring,
    r: &ObjectKeysResponse,
) -> Option<VaultKeyring> {
    let mut ring = VaultKeyring::new(vault_ring.vault_id());
    for e in &r.member_envelopes {
        if let Ok(k) =
            keys::unwrap_doc_key_for_vault(vault_ring, &r.object_id, e.epoch, &e.envelope)
        {
            ring.insert(e.epoch, k);
        }
    }
    ring.current_epoch()?;
    let chain: BTreeMap<u32, Vec<u8>> = r.chain.iter().map(|c| (c.epoch, c.link.clone())).collect();
    let _ = ring.fill_from_chain_with(
        &chain,
        &keys::object_scope(vault_ring.vault_id(), &r.object_id),
    );
    Some(ring)
}

/// Who signed giving `user_id` the newest key of a note shared with them:
/// an owner of its vault, as the server says (older servers don't: then
/// `None`, and it was the vault's owner).
pub fn grant_signer<'a>(r: &'a ObjectKeysResponse, user_id: &str) -> Option<&'a str> {
    r.envelopes
        .iter()
        .filter(|e| e.user_id == user_id)
        .max_by_key(|e| e.epoch)?
        .signed_by
        .as_deref()
}

/// Document keyring of a note shared with us individually.
/// With `owner` (the key of the owner who signed it, as an owner proof
/// shows and pinned, and their post-quantum keys if the proof gives them):
/// only the newest key given to us is used, and only if that owner signed
/// giving it to us — with both halves where their post-quantum keys are
/// known (#79); older ones follow from the key chain. So a server can't
/// hand us a key of its own. Without: every envelope as is (tests, older
/// owners).
pub fn object_keyring_for_recipient(
    account: &AccountSecret,
    user_id: &str,
    vault_id: &str,
    r: &ObjectKeysResponse,
    owner: Option<(&AccountPublic, Option<&AccountPq>)>,
) -> Result<VaultKeyring> {
    let scope = keys::object_scope(vault_id, &r.object_id);
    let mut ring = VaultKeyring::new(vault_id);
    let mine: Vec<&KeyEnvelope> = r
        .envelopes
        .iter()
        .filter(|e| e.user_id == user_id)
        .collect();
    match owner {
        None => {
            for e in &mine {
                ring.insert(
                    e.epoch,
                    keys::unwrap_vault_key(account, &e.envelope, &scope, e.epoch, user_id)?,
                );
            }
        }
        Some((owner, pq)) => {
            if let Some(e) = mine.iter().max_by_key(|e| e.epoch) {
                let k = keys::unwrap_vault_key(account, &e.envelope, &scope, e.epoch, user_id)?;
                let confirmed = e.signature.as_deref().is_some_and(|sig| {
                    memberlog::verify_note_grant(
                        owner,
                        pq.map(|p| p.ml_dsa_public.as_slice()),
                        vault_id,
                        &r.object_id,
                        user_id,
                        e.epoch,
                        &k,
                        sig,
                        e.pq_signature.as_deref(),
                    )
                });
                if !confirmed {
                    return Err(EngineError::UnconfirmedKey);
                }
                ring.insert(e.epoch, k);
            }
        }
    }
    if ring.current_epoch().is_none() {
        return Err(EngineError::Invalid(
            "no key has been shared with you for this note".into(),
        ));
    }
    let chain: BTreeMap<u32, Vec<u8>> = r.chain.iter().map(|c| (c.epoch, c.link.clone())).collect();
    ring.fill_from_chain_with(&chain, &scope)?;
    Ok(ring)
}

/// A new note's own document key (R2): private (only vault members get it,
/// wrapped under the vault key), registered before the note's first content
/// is uploaded, so nothing of it is ever encrypted with the vault key itself.
pub fn new_document_key(
    vault_ring: &VaultKeyring,
    object_id: &str,
    title: &str,
) -> Result<(VaultKeyring, ObjectKeyUpdate)> {
    first_document_key(vault_ring, object_id, title, None, true)
}

/// A private document key for a note whose content so far is under the vault
/// key (moving older notes to their own key, e.g. when compacting them):
/// `state` and `covers_seq` as for [`start_sharing`].
pub fn adopt_document_key(
    vault_ring: &VaultKeyring,
    object_id: &str,
    title: &str,
    state: &[u8],
    covers_seq: i64,
) -> Result<(VaultKeyring, ObjectKeyUpdate)> {
    first_document_key(
        vault_ring,
        object_id,
        title,
        Some((state, covers_seq)),
        true,
    )
}

fn first_document_key(
    vault_ring: &VaultKeyring,
    object_id: &str,
    title: &str,
    state: Option<(&[u8], i64)>,
    private: bool,
) -> Result<(VaultKeyring, ObjectKeyUpdate)> {
    let dk = VaultKey::generate();
    let epoch = keys::FIRST_DOC_EPOCH;
    let mut ring = VaultKeyring::new(vault_ring.vault_id());
    ring.insert(epoch, dk.clone());
    let snapshot = match state {
        Some((state, covers_seq)) => Some(CreateSnapshotRequest {
            snapshot_id: random_id(),
            covers_seq,
            payload: ring.encrypt(Purpose::Snapshot, object_id, state)?,
            signature: None,
            carries: false,
        }),
        None => None,
    };
    let req = ObjectKeyUpdate {
        epoch,
        vault_envelope: keys::wrap_doc_key_for_vault(vault_ring, object_id, epoch, &dk)?,
        chain_link: None,
        envelopes: vec![],
        encrypted_meta: ObjectMeta::titled(title).encrypt(&ring, object_id)?,
        snapshot,
        private,
        without: vec![],
        kind: ObjectKind::Note,
    };
    Ok((ring, req))
}

/// Start sharing a note that already has its own (private) document key: a
/// fresh epoch *without* a chain link to the earlier ones, so recipients can
/// never decrypt what was written before, and a snapshot of the note's full
/// state under it so they can read the current content. Vault members keep
/// every epoch (each is wrapped under the vault key).
pub fn start_sharing_keyed(
    vault_ring: &VaultKeyring,
    doc_ring: &VaultKeyring,
    object_id: &str,
    meta: &ObjectMeta,
    state: &[u8],
    covers_seq: i64,
) -> Result<(VaultKeyring, ObjectKeyUpdate)> {
    let epoch = doc_ring
        .current_epoch()
        .ok_or(CryptoError::MissingEpoch(0))?
        + 1;
    let dk = VaultKey::generate();
    let mut next = doc_ring.clone();
    next.insert(epoch, dk.clone());
    let req = ObjectKeyUpdate {
        epoch,
        vault_envelope: keys::wrap_doc_key_for_vault(vault_ring, object_id, epoch, &dk)?,
        chain_link: None,
        envelopes: vec![],
        encrypted_meta: meta.encrypt(&next, object_id)?,
        snapshot: Some(CreateSnapshotRequest {
            snapshot_id: random_id(),
            covers_seq,
            payload: next.encrypt(Purpose::Snapshot, object_id, state)?,
            signature: None,
            carries: false,
        }),
        private: false,
        without: vec![],
        kind: ObjectKind::Note,
    };
    Ok((next, req))
}

/// Give a note its own document key so it can be shared without the vault
/// key. `state` is the note's full CRDT state; it is re-encrypted as a
/// snapshot under the new key so recipients can read the current content.
/// `covers_seq` must cover every update of this note the caller has applied.
pub fn start_sharing(
    vault_ring: &VaultKeyring,
    object_id: &str,
    meta: &ObjectMeta,
    state: &[u8],
    covers_seq: i64,
) -> Result<(VaultKeyring, ObjectKeyUpdate)> {
    let dk = VaultKey::generate();
    let epoch = keys::FIRST_DOC_EPOCH;
    let mut ring = VaultKeyring::new(vault_ring.vault_id());
    ring.insert(epoch, dk.clone());
    let req = ObjectKeyUpdate {
        epoch,
        vault_envelope: keys::wrap_doc_key_for_vault(vault_ring, object_id, epoch, &dk)?,
        chain_link: None,
        envelopes: vec![],
        encrypted_meta: meta.encrypt(&ring, object_id)?,
        snapshot: Some(CreateSnapshotRequest {
            snapshot_id: random_id(),
            covers_seq,
            payload: ring.encrypt(Purpose::Snapshot, object_id, state)?,
            signature: None,
            carries: false,
        }),
        private: false,
        without: vec![],
        kind: ObjectKind::Note,
    };
    Ok((ring, req))
}

/// New document key epoch for the given (remaining) recipients, e.g. after
/// removing someone or after the vault key itself was rotated: sealed to
/// their KEM keys where `kem` has them.
pub fn rotate_object_key(
    vault_ring: &VaultKeyring,
    doc_ring: &VaultKeyring,
    object_id: &str,
    meta: &ObjectMeta,
    recipients: &[PublicUser],
    kem: &KemKeys,
) -> Result<(VaultKeyring, ObjectKeyUpdate)> {
    let (epoch, old) = doc_ring.current().ok_or(CryptoError::MissingEpoch(0))?;
    let new_epoch = epoch + 1;
    let nk = VaultKey::generate();
    let scope = keys::object_scope(vault_ring.vault_id(), object_id);
    let mut envelopes = Vec::new();
    for u in recipients {
        let Some(k) = &u.account_key else { continue };
        if k.user_id != u.id {
            return Err(EngineError::Invalid(
                "key does not belong to this user".into(),
            ));
        }
        let public = k.verify()?;
        envelopes.push(KeyEnvelope {
            user_id: u.id.clone(),
            epoch: new_epoch,
            envelope: wrap_vault_key(
                &nk,
                &scope,
                new_epoch,
                &u.id,
                kem.recipient(&u.id, &public.enc_public)?,
            )?,
            signature: None,
            signed_by: None,
            pq_signature: None,
        });
    }
    let mut next = doc_ring.clone();
    next.insert(new_epoch, nk.clone());
    let req = ObjectKeyUpdate {
        epoch: new_epoch,
        vault_envelope: keys::wrap_doc_key_for_vault(vault_ring, object_id, new_epoch, &nk)?,
        chain_link: Some(keys::encrypt_chain_link(&nk, new_epoch, old, &scope)),
        envelopes,
        encrypted_meta: meta.encrypt(&next, object_id)?,
        snapshot: None,
        private: false,
        without: vec![],
        kind: ObjectKind::Note,
    };
    Ok((next, req))
}

/// Wrap a shared note's current document key for one more person (to their
/// KEM key if `kem` has it).
pub fn object_share_envelope(
    doc_ring: &VaultKeyring,
    object_id: &str,
    user: &PublicUser,
    kem: &KemKeys,
) -> Result<KeyEnvelope> {
    let key = user
        .account_key
        .as_ref()
        .ok_or_else(|| EngineError::Invalid("this person has not set up encryption yet".into()))?;
    if key.user_id != user.id {
        return Err(EngineError::Invalid(
            "key does not belong to this user".into(),
        ));
    }
    let public = key.verify()?;
    let (epoch, dk) = doc_ring.current().ok_or(CryptoError::MissingEpoch(0))?;
    let scope = keys::object_scope(doc_ring.vault_id(), object_id);
    Ok(KeyEnvelope {
        user_id: user.id.clone(),
        epoch,
        envelope: wrap_vault_key(
            dk,
            &scope,
            epoch,
            &user.id,
            kem.recipient(&user.id, &public.enc_public)?,
        )?,
        signature: None,
        signed_by: None,
        pq_signature: None,
    })
}
