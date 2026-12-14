use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::{EngineError, KemKeys, ObjectMeta, Result, VaultMeta, rotate_object_key};
use crate::crypto::CryptoError;
use crate::keys::{self, AccountSecret, Recipient, VaultKey, VaultKeyring, wrap_vault_key};
use crate::memberlog;
use crate::protocol::*;
use crate::random_id;

// ---------------------------------------------------------------- vault keys

/// A new vault: its first key wrapped to ourselves (to our KEM key if
/// `kem` has it), and the first entry of its membership log (signed at
/// `now`, ms). With `hybrid` (the server takes hybrid signatures, #79) the
/// log starts with our post-quantum keys, and its entries are signed with
/// both halves.
pub fn new_vault(
    account: &AccountSecret,
    user_id: &str,
    meta: &VaultMeta,
    now: i64,
    kem: &KemKeys,
    hybrid: bool,
) -> Result<(CreateVaultRequest, VaultKeyring)> {
    let id = random_id();
    let key = VaultKey::generate();
    let mut ring = VaultKeyring::new(&id);
    ring.insert(1, key.clone());
    let enc_public = account.public().enc_public;
    let envelope = wrap_vault_key(&key, &id, 1, user_id, kem.recipient(user_id, &enc_public)?)?;
    let owner = memberlog::LogMember::new(user_id, Role::Owner, &account.public())
        .with_pq(hybrid.then(|| account.pq_public()));
    let log_entry = memberlog::LogEntry::sign_as(
        account,
        user_id,
        &id,
        None,
        memberlog::LogBody::Create {
            owner,
            key_commit: memberlog::key_commitment(&id, 1, &key),
        },
        now,
        hybrid,
    );
    // Signed changes only, from its start.
    let signed_from_start = memberlog::LogEntry::sign_as(
        account,
        user_id,
        &id,
        Some(&log_entry),
        memberlog::LogBody::RequireSigned { from_seq: 0 },
        now,
        hybrid,
    );
    let req = CreateVaultRequest {
        id: id.clone(),
        encrypted_meta: meta.encrypt(&ring)?,
        key_envelope: KeyEnvelope {
            user_id: user_id.to_string(),
            epoch: 1,
            envelope,
            signature: None,
            signed_by: None,
            pq_signature: None,
        },
        log_entry: Some(log_entry),
        signed_from_start: Some(signed_from_start),
        kind: Default::default(),
    };
    Ok((req, ring))
}

pub fn keyring_from_response(
    account: &AccountSecret,
    user_id: &str,
    vault_id: &str,
    r: &VaultKeysResponse,
) -> Result<VaultKeyring> {
    let mut ring = VaultKeyring::new(vault_id);
    for e in &r.envelopes {
        if e.user_id != user_id {
            continue;
        }
        ring.insert(
            e.epoch,
            keys::unwrap_vault_key(account, &e.envelope, vault_id, e.epoch, user_id)?,
        );
    }
    if ring.current_epoch().is_none() {
        return Err(EngineError::Invalid(
            "no key has been shared with you for this vault yet".into(),
        ));
    }
    let chain: BTreeMap<u32, Vec<u8>> = r.chain.iter().map(|c| (c.epoch, c.link.clone())).collect();
    ring.fill_from_chain(&chain)?;
    Ok(ring)
}

/// Wrap the current vault key for `user` after verifying their key
/// signature: to their KEM key if `kem` has it.
pub fn share_envelope(
    ring: &VaultKeyring,
    user: &PublicUser,
    kem: &KemKeys,
) -> Result<KeyEnvelope> {
    let key = user
        .account_key
        .as_ref()
        .ok_or_else(|| EngineError::Invalid("user has not set up encryption yet".into()))?;
    if key.user_id != user.id {
        return Err(EngineError::Invalid(
            "key does not belong to this user".into(),
        ));
    }
    let public = key.verify()?;
    let (epoch, vk) = ring.current().ok_or(CryptoError::MissingEpoch(0))?;
    Ok(KeyEnvelope {
        user_id: user.id.clone(),
        epoch,
        envelope: wrap_vault_key(
            vk,
            ring.vault_id(),
            epoch,
            &user.id,
            kem.recipient(&user.id, &public.enc_public)?,
        )?,
        signature: None,
        signed_by: None,
        pq_signature: None,
    })
}

/// Envelopes for members who are missing the current key (and have keys
/// now), to their KEM keys where `kem` has them; none for those it refuses.
pub fn missing_grants(
    ring: &VaultKeyring,
    members: &[MemberInfo],
    kem: &KemKeys,
) -> Vec<KeyEnvelope> {
    members
        .iter()
        .filter(|m| !m.has_current_key && m.user.account_key.is_some())
        .filter_map(|m| share_envelope(ring, &m.user, kem).ok())
        .collect()
}

/// Move the vault to a new epoch for the given (remaining) members, sealed
/// to their KEM keys where `kem` has them (callers leave out whom it
/// refuses, as they do changed keys; else this fails). The new key is
/// inserted into `ring` so subsequent writes use it.
pub fn rotate(
    ring: &mut VaultKeyring,
    members: &[MemberInfo],
    meta: &VaultMeta,
    kem: &KemKeys,
) -> Result<RotateKeysRequest> {
    let (epoch, old) = {
        let (e, k) = ring.current().ok_or(CryptoError::MissingEpoch(0))?;
        (e, k.clone())
    };
    let new_epoch = epoch + 1;
    let new = VaultKey::generate();
    let mut envelopes = Vec::new();
    for m in members {
        let Some(k) = &m.user.account_key else {
            continue;
        };
        let public = k.verify()?;
        envelopes.push(KeyEnvelope {
            user_id: m.user.id.clone(),
            epoch: new_epoch,
            envelope: wrap_vault_key(
                &new,
                ring.vault_id(),
                new_epoch,
                &m.user.id,
                kem.recipient(&m.user.id, &public.enc_public)?,
            )?,
            signature: None,
            signed_by: None,
            pq_signature: None,
        });
    }
    let chain_link = keys::encrypt_chain_link(&new, new_epoch, &old, ring.vault_id());
    let mut next = ring.clone();
    next.insert(new_epoch, new);
    let encrypted_meta = meta.encrypt(&next)?;
    *ring = next;
    Ok(RotateKeysRequest {
        new_epoch,
        chain_link,
        encrypted_meta,
        envelopes,
        objects: vec![],
        log_entry: None,
        without: vec![],
    })
}

/// [`rotate`], and move every note's document key to a new epoch wrapped
/// under the new vault key (removed members knew the old ones). `notes` are
/// the notes' keyrings with their metadata and current recipients. Returns the
/// notes' new keyrings, to use once the server accepted the rotation.
pub fn rotate_with_notes(
    ring: &mut VaultKeyring,
    members: &[MemberInfo],
    meta: &VaultMeta,
    notes: &[(String, &VaultKeyring, ObjectMeta, Vec<PublicUser>)],
    kem: &KemKeys,
) -> Result<(RotateKeysRequest, HashMap<String, VaultKeyring>)> {
    // The notes' keys first: nothing changes in `ring` if one fails.
    let mut next_ring = ring.clone();
    let mut req = rotate(&mut next_ring, members, meta, kem)?;
    let mut rings = HashMap::new();
    for (object_id, doc_ring, meta, recipients) in notes {
        let (next, update) =
            rotate_object_key(&next_ring, doc_ring, object_id, meta, recipients, kem)?;
        req.objects.push(ObjectKeyChange {
            object_id: object_id.clone(),
            update,
        });
        rings.insert(object_id.clone(), next);
    }
    *ring = next_ring;
    Ok((req, rings))
}

/// The notes of a vault that are shared with someone individually, from its
/// keys response (servers before per-note keys: those with a document key).
/// Where sharing started for each shared note of a vault keys response.
pub fn share_from(r: &VaultKeysResponse) -> HashMap<String, u32> {
    r.share_from.iter().map(|(k, v)| (k.clone(), *v)).collect()
}

pub fn shared_objects(r: &VaultKeysResponse) -> BTreeSet<String> {
    match &r.shared {
        Some(list) => list.iter().cloned().collect(),
        None => r.objects.iter().map(|e| e.object_id.clone()).collect(),
    }
}

// ---------------------------------------------------------------- one's own boxes, sealed again (#77)

fn sealed_with_x25519(envelope: &[u8]) -> bool {
    envelope.first() == Some(&crate::crypto::HPKE_VERSION)
}

/// Whether some of one's own boxes in a vault's keys are still sealed with
/// X25519 alone.
pub fn vault_keys_to_reseal(user_id: &str, r: &VaultKeysResponse) -> bool {
    r.envelopes
        .iter()
        .any(|e| e.user_id == user_id && sealed_with_x25519(&e.envelope))
}

/// Whether some of one's own boxes of a note shared with one are still
/// sealed with X25519 alone.
pub fn note_keys_to_reseal(user_id: &str, r: &ObjectKeysResponse) -> bool {
    r.envelopes
        .iter()
        .any(|e| e.user_id == user_id && sealed_with_x25519(&e.envelope))
}

/// Every one of one's own boxes of a vault's keys still sealed with X25519
/// alone, opened and sealed again to one's KEM key, for `PUT
/// /vaults/{v}/keys/own`; `None` if there are none. Each new box is opened
/// again before it's sent.
pub fn reseal_vault_keys(
    account: &AccountSecret,
    user_id: &str,
    vault_id: &str,
    r: &VaultKeysResponse,
) -> Result<Option<OwnKeysRequest>> {
    reseal(account, user_id, vault_id, &r.envelopes)
}

/// [`reseal_vault_keys`] for a note shared with one (`PUT
/// /vaults/{v}/objects/{o}/keys/own`). The owners' grant signatures stay
/// valid: they sign the key, not the box.
pub fn reseal_note_keys(
    account: &AccountSecret,
    user_id: &str,
    vault_id: &str,
    r: &ObjectKeysResponse,
) -> Result<Option<OwnKeysRequest>> {
    reseal(
        account,
        user_id,
        &keys::object_scope(vault_id, &r.object_id),
        &r.envelopes,
    )
}

fn reseal(
    account: &AccountSecret,
    user_id: &str,
    scope: &str,
    envelopes: &[KeyEnvelope],
) -> Result<Option<OwnKeysRequest>> {
    let kem = account.pq_public().kem_public;
    let mut out = Vec::new();
    for e in envelopes
        .iter()
        .filter(|e| e.user_id == user_id && sealed_with_x25519(&e.envelope))
    {
        let key = keys::unwrap_vault_key(account, &e.envelope, scope, e.epoch, user_id)?;
        let sealed = wrap_vault_key(&key, scope, e.epoch, user_id, Recipient::Kem(&kem))?;
        let back = keys::unwrap_vault_key(account, &sealed, scope, e.epoch, user_id)?;
        if back.0 != key.0 {
            return Err(EngineError::Invalid(
                "a key sealed again didn't open to itself".into(),
            ));
        }
        out.push(OwnKeyEnvelope {
            epoch: e.epoch,
            envelope: sealed,
        });
    }
    Ok((!out.is_empty()).then_some(OwnKeysRequest { envelopes: out }))
}
